//! Read and write ordinary transactions in [hledger journals][journal].
//!
//! Each [`Transaction`] contains all its postings. To let hledger calculate
//! the balancing amount, leave one posting's amount unset. Buchfink preserves
//! the omission as `None`. If you supply every amount, each commodity must
//! balance exactly.
//!
//! ## Record a purchase
//!
//! ```
//! use buchfink::hledger::{Posting, Record, Transaction, Writer, amount::Amount};
//! use jiff::civil::date;
//! use rust_decimal::Decimal;
//!
//! let amount = Amount::with_commodity(Decimal::new(1230, 2), "EUR")?;
//! let postings = vec![
//!     Posting::with_amount("expenses:food", amount)?,
//!     Posting::new("assets:bank")?,
//! ];
//! let lunch = Transaction::new(date(2025, 3, 7), "Example Shop | lunch", postings);
//! let mut writer = Writer::new(Vec::new());
//! writer.write_record(&Record::Transaction(lunch))?;
//! let journal = writer.finish()?;
//! # assert_eq!(journal, b"2025-03-07 Example Shop | lunch\n    expenses:food  12.30 EUR\n    assets:bank\n");
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! The resulting journal looks like this:
//!
//! ```text
//! 2025-03-07 Example Shop | lunch
//!     expenses:food  12.30 EUR
//!     assets:bank
//! ```
//!
//! ## Read an existing journal
//!
//! [`Reader::records`] also yields standalone comments and blank lines. Keep
//! them when rewriting a journal, or match only [`Record::Transaction`] for
//! reporting. For example, to find payments to a particular payee:
//!
//! ```
//! use std::io::Read;
//! use buchfink::hledger::{Error, Reader, Record, Transaction};
//!
//! fn payments(source: impl Read, payee: &str) -> Result<Vec<Transaction>, Error> {
//!     let mut matches = Vec::new();
//!     for record in Reader::new(source).records() {
//!         if let Record::Transaction(tx) = record? && tx.payee() == payee {
//!             matches.push(tx);
//!         }
//!     }
//!     Ok(matches)
//! }
//! # let input = b"; Meals\n\n2025-03-07 Example Shop | lunch\n    expenses:food  12.30 EUR\n    assets:bank\n";
//! # let found = payments(&input[..], "Example Shop")?;
//! # assert_eq!(found.len(), 1);
//! # assert_eq!(found[0].note(), "lunch");
//! # assert!(found[0].postings[1].amount.is_none());
//! # Ok::<(), Error>(())
//! ```
//!
//! Buchfink handles a subset of hledger. Directives (including `include`),
//! virtual postings, costs, assertions, rules, expressions and posting date
//! overrides are unsupported. The reader never opens other files.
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

/// A journal item. Comments attached to a transaction or posting travel
/// with it rather than appearing as separate records.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Record {
    /// A complete transaction with its indented lines.
    Transaction(Transaction),
    /// Standalone comment. Include the leading `;` or `#` when creating one.
    Comment(String),
    /// A blank line outside a transaction.
    Blank,
}

/// Reconciliation status as written. A posting does not inherit the
/// transaction's status in this representation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Status {
    /// No explicit status.
    #[default]
    Unmarked,
    /// Pending (`!`).
    Pending,
    /// Cleared (`*`).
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

/// Comments attached to a transaction or posting. Supply the text without
/// a leading semicolon. Tags remain part of the text.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Comments {
    /// Same-line text, possibly empty.
    pub inline: Option<String>,
    /// Indented comment lines in order.
    pub continuation: Vec<String>,
}

/// A dated transaction with at least two postings.
///
/// Use [`Self::payee`] and [`Self::note`] to split the description. If the
/// description has no `|`, both methods return the entire description.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Transaction {
    /// Primary calendar date.
    pub date: Date,
    /// Optional second date, for example when the payment cleared.
    pub secondary_date: Option<SecondaryDate>,
    /// Transaction-level mark.
    pub status: Status,
    /// Optional reference such as a cheque number. Omit the parentheses.
    pub code: Option<String>,
    /// Entire description, including any payee/note separator.
    pub description: String,
    /// Header comments and tags.
    pub comments: Comments,
    /// Regular postings in source order.
    pub postings: Vec<Posting>,
}

impl Transaction {
    /// Creates an unmarked transaction. Pass `payee | note` as the description
    /// to make the two parts accessible separately. The [writer](Writer::write_record)
    /// checks the completed transaction, including its balance.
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

/// A regular account such as `assets:current account`. Use [`Posting`] to
/// set its amount, status and comments separately.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct AccountName(String);

/// The supplied name is malformed or requires unsupported journal syntax.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("invalid or unsupported account name")]
pub struct InvalidAccount;

impl AccountName {
    /// Returns [`InvalidAccount`] for empty or padded components, reserved
    /// syntax or repeated spaces. Single spaces within a name are fine.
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

/// One side of a transaction. The amount is signed: a debit is positive
/// and a credit is negative.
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
    /// Creates a posting for hledger to balance. Only one posting per
    /// transaction can omit its amount. Returns [`InvalidAccount`] for an
    /// unsupported [account name](AccountName::new).
    pub fn new(account: impl Into<String>) -> Result<Self, InvalidAccount> {
        Ok(Self {
            status: Status::Unmarked,
            account: AccountName::new(account)?,
            amount: None,
            comments: Comments::default(),
        })
    }

    /// Creates a posting with a signed amount. The same [account name
    /// checks](AccountName::new) apply as for [`Self::new`].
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

/// Reads a UTF-8 journal one transaction, comment or blank line at a time.
///
/// Supply full dates including the year. A single space inside an account
/// name is significant: `bank 10` is one name, while `bank  10` specifies
/// an amount. See [`Amount`] for decimal separators and commodity notation.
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
    /// Opens a journal. I/O and validation errors surface when iterating
    /// over [`Self::records`].
    pub fn new(source: R) -> Self {
        Self {
            source: BufReader::new(source),
            buffer: Vec::new(),
            line: 1,
            done: false,
        }
    }

    /// Yields owned records from the current position. The reader checks
    /// the whole transaction before returning it and stops on the first error.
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

/// Writes a UTF-8 journal. Amounts keep their notation, but indentation,
/// dates and line endings can change. Call [`Self::finish`] to flush it.
#[must_use = "call finish to flush the journal and check for errors"]
pub struct Writer<W: Write> {
    /// Sink that never retries a partially written record.
    output: Output<W>,
    /// First physical line of the next record.
    line: usize,
}

impl<W: Write> Writer<W> {
    /// Starts a journal in the supplied destination.
    pub fn new(sink: W) -> Self {
        Self {
            output: Output::new(sink),
            line: 1,
        }
    }

    /// Writes one journal item. Supply [`Record::Blank`] for a blank line.
    ///
    /// On [`Error::Invalid`], correct the record and try it again. On
    /// [`Error::Io`], discard the incomplete output.
    pub fn write_record(&mut self, record: &Record) -> Result<(), Error> {
        let line = self.line;
        let text = journal::encode(record, line)?;
        self.output
            .write_all(text.as_bytes())
            .map_err(|source| Error::Io { line, source })?;
        self.line += text.lines().count();
        Ok(())
    }

    /// Flushes the journal and returns the destination.
    pub fn finish(self) -> Result<W, Error> {
        self.output.finish().map_err(|source| Error::Io {
            line: self.line,
            source,
        })
    }
}
