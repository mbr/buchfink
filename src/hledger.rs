//! A streaming subset of the [hledger journal format][journal].
//!
//! UTF-8 input uses spaces and tabs, with LF or CRLF line endings. Records
//! preserve top-level `#` and `;` comments and blank lines (which separate
//! preceding comments from transactions). A transaction starts in column
//! one with `YYYY-MM-DD` (also `/` or `.`, padding optional on month and
//! day). It can have a secondary date, status, code, description and
//! comments. Separate fields with whitespace. Codes must be nonempty and
//! cannot contain `)` or `;`.
//!
//! Each transaction needs at least two regular postings. One amount may be
//! omitted; it stays omitted. Otherwise each commodity must balance exactly,
//! without implied conversions. Posting marks are explicit, not inherited.
//!
//! Write account names with single internal spaces. As in hledger, **two**
//! spaces or tabs delimit the amount or comment; `bank 10` is one account
//! name. Account components cannot be empty or padded. Special syntax
//! characters such as `;`, `=`, `@`, braces and brackets are reserved.
//!
//! Amounts support prefix, suffix and quoted commodities, decimal points
//! or commas, and three-digit groups separated by spaces or the other
//! punctuation mark. A lone `,` or `.` is decimal. Write `0,5`, not `,5`.
//! Quantities must fit [`rust_decimal::Decimal`] exactly. See
//! [`amount::Amount`].
//!
//! Ordinary tags remain comment text. Posting date overrides, virtual
//! accounts, costs, assertions, expressions, exponents, partial primary
//! dates, rules and directives (including `include`) are unsupported.
//! No files or processes are consulted. Read to EOF to validate the input.
//! Output normalises dates, indentation, field padding and line endings.
//!
//! ```
//! use buchfink::hledger::{
//!     Posting, Reader, Record, Status, Transaction, Writer, amount::Amount,
//! };
//! use jiff::civil::date;
//! use rust_decimal::Decimal;
//!
//! let amount = Amount::with_commodity(Decimal::new(1230, 2), "EUR")?;
//! let postings = vec![
//!     Posting::with_amount("expenses:food", amount)?,
//!     Posting::new("assets:bank")?,
//! ];
//! let mut payment = Transaction::new(
//!     date(2025, 3, 7), "Example Shop | lunch", postings,
//! );
//! payment.status = Status::Cleared;
//! payment.code = Some("0007".into());
//! let record = Record::Transaction(payment);
//! let mut writer = Writer::new(Vec::new());
//! writer.write_record(&record)?;
//! let bytes = writer.finish()?;
//! let mut reader = Reader::new(bytes.as_slice());
//! let records = reader.records().collect::<Result<Vec<_>, _>>()?;
//! assert!(records == [record]);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! [journal]: https://hledger.org/journal.html#journal

use std::{
    fmt,
    io::{self, BufRead, BufReader, Read, Write},
    str::FromStr,
};

use jiff::civil::Date;

use self::amount::Amount;
use crate::output::Output;

pub mod amount;
mod journal;

/// One top-level entry, in source order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Record {
    /// A complete transaction with its indented lines.
    Transaction(Transaction),
    /// An unindented comment, including the leading `;` or `#`.
    Comment(String),
    /// A blank line outside a transaction.
    Blank,
}

/// An explicit reconciliation mark on a transaction or posting.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Status {
    /// No mark was written.
    #[default]
    Unmarked,
    /// Marked `!`.
    Pending,
    /// Marked `*`.
    Cleared,
}

/// A [secondary date](https://hledger.org/journal.html#secondary-dates).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SecondaryDate {
    /// An explicit year, month and day.
    Full(Date),
    /// A date relative to the primary date's year.
    MonthDay {
        /// Calendar month, starting at one.
        month: i8,
        /// Day of the month, starting at one.
        day: i8,
    },
}

/// Semicolon comments, excluding markers and one optional following space.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Comments {
    /// Same-line text, possibly empty.
    pub inline: Option<String>,
    /// Indented comment lines in order.
    pub continuation: Vec<String>,
}

/// An ordinary journal transaction, before amount inference.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Transaction {
    /// Primary calendar date.
    pub date: Date,
    /// Optional date after `=`.
    pub secondary_date: Option<SecondaryDate>,
    /// Transaction-level mark.
    pub status: Status,
    /// Text inside parentheses, preserving leading zeros.
    pub code: Option<String>,
    /// Entire description, including any payee/note separator.
    pub description: String,
    /// Header comments and tags.
    pub comments: Comments,
    /// Regular postings in source order.
    pub postings: Vec<Posting>,
}

impl Transaction {
    /// Constructs an unmarked transaction. The writer validates the entry.
    pub fn new(date: Date, description: impl Into<String>, postings: Vec<Posting>) -> Self {
        Self {
            date,
            secondary_date: None,
            status: Status::Unmarked,
            code: None,
            description: description.into(),
            comments: Comments::default(),
            postings,
        }
    }

    /// Returns the text before `|`, or the whole unsplit description.
    pub fn payee(&self) -> &str {
        self.description
            .split_once('|')
            .map_or(&self.description, |(payee, _)| payee.trim())
    }

    /// Returns the text after `|`, or the whole unsplit description.
    pub fn note(&self) -> &str {
        self.description
            .split_once('|')
            .map_or(&self.description, |(_, note)| note.trim())
    }
}

/// A colon-separated name of a regular account. An amount, posting mark,
/// comment or virtual account cannot be embedded in the name.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct AccountName(String);

/// The supplied name is malformed or requires unsupported journal syntax.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("invalid or unsupported account name")]
pub struct InvalidAccount;

impl AccountName {
    /// Validates each component before storing the account name.
    pub fn new(name: impl Into<String>) -> Result<Self, InvalidAccount> {
        let name = name.into();
        if name.starts_with(['!', '*', '#', '('])
            || name.contains([';', '[', ']', '=', '@', '{', '}'])
            || name
                .chars()
                .any(|c| c != ' ' && (c.is_control() || c.is_whitespace()))
            || name.contains("  ")
            || name
                .split(':')
                .any(|part| part.is_empty() || part.trim() != part)
        {
            return Err(InvalidAccount);
        }
        Ok(Self(name))
    }

    /// Returns the complete account path, including any parent names.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for AccountName {
    type Err = InvalidAccount;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Self::new(name)
    }
}

impl fmt::Display for AccountName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One real account movement.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Posting {
    /// Explicit posting mark, independent of the transaction mark.
    pub status: Status,
    /// Full colon-separated account name.
    pub account: AccountName,
    /// An explicit amount, or `None` when left for hledger to balance.
    pub amount: Option<Amount>,
    /// Posting comments and tags.
    pub comments: Comments,
}

impl Posting {
    /// Constructs an unmarked posting with an omitted amount.
    pub fn new(account: impl Into<String>) -> Result<Self, InvalidAccount> {
        Ok(Self {
            status: Status::Unmarked,
            account: AccountName::new(account)?,
            amount: None,
            comments: Comments::default(),
        })
    }

    /// Constructs an unmarked posting with an explicit amount.
    pub fn with_amount(account: impl Into<String>, amount: Amount) -> Result<Self, InvalidAccount> {
        Ok(Self {
            amount: Some(amount),
            ..Self::new(account)?
        })
    }
}

/// A journal error at a one-based physical line.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Invalid or unsupported journal data.
    #[error("hledger line {line}: {reason}")]
    Invalid {
        /// Offending line, or header for a transaction-wide failure.
        line: usize,
        /// Explanation independent of the record's contents.
        reason: &'static str,
    },
    /// Failure of the underlying stream.
    #[error("hledger I/O failure near line {line}")]
    Io {
        /// Line being read or next output record boundary.
        line: usize,
        /// Original error from the source or sink.
        #[source]
        source: io::Error,
    },
}

/// A UTF-8 journal reader with one line of lookahead.
pub struct Reader<R: Read> {
    /// Buffered input owned by this reader.
    source: BufReader<R>,
    /// Current physical line, empty when not yet fetched.
    buffer: Vec<u8>,
    /// One-based position of the current line.
    line: usize,
    /// Whether EOF or an error ended iteration.
    done: bool,
}

impl<R: Read> Reader<R> {
    /// Buffers a byte stream without reading ahead yet.
    pub fn new(source: R) -> Self {
        Self {
            source: BufReader::new(source),
            buffer: Vec::new(),
            line: 1,
            done: false,
        }
    }

    /// Yields owned records, stopping permanently after the first error.
    pub fn records(&mut self) -> impl Iterator<Item = Result<Record, Error>> + '_ {
        std::iter::from_fn(|| {
            if self.done {
                return None;
            }
            let result = self.read_record();
            if !matches!(result, Ok(Some(_))) {
                self.done = true;
            }
            result.transpose()
        })
    }

    /// Fetches the next line without consuming a possible record boundary.
    fn peek(&mut self) -> Result<Option<&[u8]>, Error> {
        let line = self.line;
        if self.buffer.is_empty() {
            let n = self
                .source
                .read_until(b'\n', &mut self.buffer)
                .map_err(|source| Error::Io { line, source })?;
            if n == 0 {
                self.done = true;
                return Ok(None);
            }
        }
        let bytes = match self.buffer.strip_suffix(b"\n") {
            Some(body) => body.strip_suffix(b"\r").unwrap_or(body),
            None => &self.buffer,
        };
        Ok(Some(bytes))
    }

    /// Retires a successfully parsed line.
    fn advance(&mut self) {
        self.buffer.clear();
        self.line += 1;
    }

    /// Reads one top-level entry and its indented continuation, if any.
    fn read_record(&mut self) -> Result<Option<Record>, Error> {
        let start = self.line;
        let Some(bytes) = self.peek()? else {
            return Ok(None);
        };
        let text = journal::decode(bytes, start)?;
        let record = if text.trim().is_empty() {
            Record::Blank
        } else if text.starts_with([';', '#']) {
            Record::Comment(text.into())
        } else {
            let mut transaction = journal::header(text, start)?;
            self.advance();
            loop {
                let line = self.line;
                let Some(bytes) = self.peek()? else { break };
                if !matches!(bytes.first(), Some(b' ' | b'\t')) {
                    break;
                }
                let text = journal::decode(bytes, line)?.trim_start();
                if text.is_empty() {
                    break;
                }
                journal::append(&mut transaction, text, line)?;
                self.advance();
            }
            journal::check_postings(&transaction.postings, start)?;
            return Ok(Some(Record::Transaction(transaction)));
        };
        self.advance();
        Ok(Some(record))
    }
}

/// Writes complete, validated journal records to a buffered sink.
#[must_use = "call finish to flush the journal and check for errors"]
pub struct Writer<W: Write> {
    /// Sink that never retries a partially written record.
    output: Output<W>,
    /// First physical line of the next record.
    line: usize,
}

impl<W: Write> Writer<W> {
    /// Buffers a byte sink.
    pub fn new(sink: W) -> Self {
        Self {
            output: Output::new(sink),
            line: 1,
        }
    }

    /// Validates and writes one entry, without inserting blank records.
    pub fn write_record(&mut self, record: &Record) -> Result<(), Error> {
        let line = self.line;
        let text = journal::encode(record, line)?;
        self.output
            .write_all(text.as_bytes())
            .map_err(|source| Error::Io { line, source })?;
        self.line += text.lines().count();
        Ok(())
    }

    /// Flushes the journal and returns the original sink.
    pub fn finish(self) -> Result<W, Error> {
        self.output.finish().map_err(|source| Error::Io {
            line: self.line,
            source,
        })
    }
}
