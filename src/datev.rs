//! Read DATEV exports and prepare files for import into DATEV.
//!
//! Pass a single CSV file to [`Reader::new`]. The [header] tells you
//! whether it contains [bookings] (Buchungsstapel 13) or [account labels]
//! (Kontenbeschriftungen 3). Both use header version 700.
//!
//! ## Look up account names
//!
//! A file can contain translations for the same account. This example
//! indexes only the German labels by account number.
//!
//! ```no_run
//! use std::{collections::HashMap, fs::File};
//! use buchfink::datev::{Language, Reader, Record};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let mut reader = Reader::new(File::open("DTVF_Kontenbeschriftungen.csv")?)?;
//! let mut labels = HashMap::new();
//! for record in reader.records() {
//!     let Record::AccountLabel(label) = record? else {
//!         return Err("expected account labels".into());
//!     };
//!     if label.language == Some(Language::German) {
//!         labels.insert(label.account, label.label);
//!     }
//! }
//! # Ok(()) }
//! ```
//!
//! ## Write a booking batch
//!
//! This debits account `1800` by EUR 12.34 and credits account
//! `10001`. Use a positive amount for either direction. The batch supplies
//! the currency and the header supplies the fiscal year.
//!
//! ```
//! use buchfink::code::Currency;
//! use buchfink::datev::{Record, Writer};
//! use buchfink::datev::booking::{Booking, DocumentDate, Side};
//! use buchfink::datev::header::{Batch, BookingType, Format, Header, ReportingPurpose};
//! use jiff::civil::date;
//! use rust_decimal::Decimal;
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let start = date(2024, 1, 1);
//! let batch = Batch {
//!     start,
//!     end: date(2024, 1, 31),
//!     description: "January".into(),
//!     initials: "AB".into(),
//!     booking_type: BookingType::Financial,
//!     purpose: ReportingPurpose::Independent,
//!     locked: true,
//!     currency: Currency::EUR,
//! };
//! let mut header = Header::new(
//!     Format::Bookings(batch),
//!     date(2024, 2, 1).at(9, 0, 0, 0),
//!     "1001", "1", start, 4,
//! );
//! header.chart = "04".into();
//!
//! let booking = Booking::new(
//!     Decimal::new(1234, 2),
//!     Side::Debit,
//!     1800,
//!     10001,
//!     DocumentDate::new(31, 1)?,
//! );
//!
//! let mut writer = Writer::new(Vec::new(), &header)?;
//! writer.write_record(&Record::from(booking))?;
//! let bytes = writer.finish()?;
//! # let mut reader = buchfink::datev::Reader::new(bytes.as_slice())?;
//! # let records = reader.records().collect::<Result<Vec<_>, _>>()?;
//! # let [Record::Booking(entry)] = records.as_slice() else { panic!("expected one booking") };
//! # assert_eq!(entry.document_date.resolve(start), Some(date(2024, 1, 31)));
//! # assert_eq!(reader.locked(), Some(true));
//! # Ok(()) }
//! ```
//!
//! ## Reuse an export
//!
//! [`Writer`] always produces `EXTF`, even if you read a `DTVF` file. Check
//! the creation time and [lock settings](Writer::locked) before reusing the
//! header. An export can lack information DATEV requires for import, so
//! [`Writer::write_record`] can reject a booking you just read.
//!
//! [header]: https://developer.datev.de/de/file-format/details/datev-format/format-description/header
//! [bookings]: https://developer.datev.de/de/file-format/details/datev-format/format-description/booking-batch
//! [account labels]: https://developer.datev.de/de/file-format/details/datev-format/format-description/gl-account-description

use std::io::{self, BufReader, Read, Write};

use thiserror::Error;

use self::{
    booking::Booking,
    field::{Optional, Rule::Text, codes},
    header::{Format, Header},
    wire::{Encoding, Row, read_line},
};
use crate::output::Output;

pub mod booking;
mod field;
pub mod header;
mod wire;

/// A DATEV validation or I/O error. Validation errors identify the field
/// without including its contents.
#[derive(Debug, Error)]
pub enum Error {
    /// A malformed or unrepresentable record.
    #[error("DATEV line {line}, field {column}: {reason}")]
    Invalid {
        /// One-based physical line, counting both header rows.
        line: usize,
        /// One-based field number. For a data row, look up `column - 1` in
        /// [`Format::columns`] if the column exists.
        column: usize,
        /// Static reason, independent of financial data.
        reason: &'static str,
    },
    /// The source or destination failed, possibly during the final flush.
    #[error("DATEV I/O failure at line {line}")]
    Io {
        /// Line being processed when the error surfaced.
        line: usize,
        /// Original failure.
        #[source]
        source: io::Error,
    },
}

impl Error {
    /// Locates a validation error in the original file.
    fn invalid(line: usize, column: usize, reason: &'static str) -> Self {
        Self::Invalid {
            line,
            column,
            reason,
        }
    }
}

/// Account label headings as exported by DATEV.
pub const LABEL_COLUMNS: [&str; 4] = [
    "Konto",
    "Kontobeschriftung",
    "SprachId",
    "Kontenbeschriftung lang",
];

codes! {
    /// Language of an account label. Both English variants round-trip unchanged.
    pub enum Language, LanguageCode, true {
        /// German (`de-DE`).
        German = "de-DE",
        /// English (`en-GB`).
        English = "en-GB",
        /// Alternate English spelling (`en-EN`).
        EnglishEn = "en-EN",
    }
}

/// A name for an account. Match [`Self::account`] against a booking's
/// `account` or `counter_account` in the same chart of accounts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AccountLabel {
    /// Positive account number, subject to the header's account width.
    pub account: u32,
    /// Short description, up to 40 characters.
    pub label: String,
    /// Language, if specified.
    pub language: Option<Language>,
    /// Extended description, up to 300 characters.
    pub long_label: String,
}

impl AccountLabel {
    /// Reads all four fields without falling back to a default language.
    fn parse(row: &Row, header: &Header) -> Result<Self, Error> {
        Ok(Self {
            account: row.get(1, header.account())?,
            label: row.get(2, Text(40))?,
            language: row.get(3, Optional(LanguageCode))?,
            long_label: row.get(4, Text(300))?,
        })
    }

    /// Validates and stages a complete master-data record.
    fn row(&self, line: usize, header: &Header) -> Result<Row, Error> {
        let mut row = Row::new(line, LABEL_COLUMNS.len());
        row.put(1, header.account(), &self.account)?;
        row.put(2, Text(40), &self.label)?;
        row.put(3, Optional(LanguageCode), &self.language)?;
        row.put(4, Text(300), &self.long_label)?;
        Ok(row)
    }
}

/// One booking or account label. A file contains only one of these variants.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Record {
    /// A financial or closing entry.
    Booking(Box<Booking>),
    /// An account master record.
    AccountLabel(AccountLabel),
}

impl From<Booking> for Record {
    fn from(value: Booking) -> Self {
        Self::Booking(Box::new(value))
    }
}

impl From<AccountLabel> for Record {
    fn from(value: AccountLabel) -> Self {
        Self::AccountLabel(value)
    }
}

/// Checks positional headings, allowing specific table-caption alternatives.
fn check_headings(format: &Format, row: &Row) -> Result<(), Error> {
    for (index, &expected) in format.columns().iter().enumerate() {
        let column = index + 1;
        let actual = row.value(column);
        if actual == expected {
            continue;
        }
        let alias = match (format, column) {
            (Format::AccountLabels, 2) => "Kontenbeschriftung",
            (Format::AccountLabels, 3) => "Sprach-ID",
            (Format::Bookings(_), 1) => "Umsatz",
            (Format::Bookings(_), 2) => "Soll-/Haben-Kennzeichen",
            (Format::Bookings(_), 5) => "Basisumsatz",
            (Format::Bookings(_), 6) => "WKZ Basisumsatz",
            (Format::Bookings(_), 21..=36) if actual == expected.replace(" - ", "-") => continue,
            (Format::Bookings(_), 37) => "KOST1-Kostenstelle",
            (Format::Bookings(_), 38) => "KOST2-Kostenstelle",
            (Format::Bookings(_), 39) => "KOST-Menge",
            (Format::Bookings(_), 40) => "EU-Mitgliedstaat u. UStID (Bestimmung)",
            (Format::Bookings(_), 45) => "BU 49 Hauptfunktiontyp",
            (Format::Bookings(_), 48..=87)
                if actual
                    .replace('\u{2013}', "-")
                    .replace(" - Inhalt ", "- Inhalt ")
                    == expected =>
            {
                continue;
            }
            (Format::Bookings(_), 98) => "EU-Mitgliedstaat (Anzahlungen)",
            (Format::Bookings(_), 103) => "Leerfeld",
            (Format::Bookings(_), 118) => "Generalumkehr",
            (Format::Bookings(_), 122) => "BVV-Position (Betriebsvermögensvergleich)",
            (Format::Bookings(_), 123) => "EU-Mitgliedstaat u. UStID (Ursprung)",
            _ => expected,
        };
        if actual != alias {
            return Err(row.error(column, "incorrect column heading"));
        }
    }
    Ok(())
}

/// Tracks the batch-wide effect of header 21 and booking 114 separately
/// from the original flags. An explicit row opt-out cannot unlock a batch.
struct Progress {
    /// Next data line.
    line: usize,
    /// Effective lock so far; absent for account files.
    locked: Option<bool>,
}

impl Progress {
    /// Starts immediately after both header lines.
    fn new(format: &Format) -> Self {
        Self {
            line: 3,
            locked: match format {
                Format::Bookings(batch) => Some(batch.locked),
                Format::AccountLabels => None,
            },
        }
    }

    /// Commits a single validated record.
    fn advance(&mut self, record: &Record) {
        if let Record::Booking(booking) = record
            && booking.locked != Some(false)
        {
            self.locked = Some(true);
        }
        self.line += 1;
    }
}

/// Reads a `DTVF` or `EXTF` file without loading all its records.
///
/// Pass the original bytes. The reader accepts Windows-1252 and UTF-8 with a
/// byte order mark (BOM). It also detects UTF-8 booking batches without a BOM.
/// For account labels without a BOM it assumes Windows-1252.
pub struct Reader<R> {
    /// Buffered underlying source.
    source: BufReader<R>,
    /// Reusable raw line storage.
    bytes: Vec<u8>,
    /// File-wide character set.
    encoding: Encoding,
    /// Validated metadata.
    header: Header,
    /// Position and accumulated lock status.
    progress: Progress,
    /// Fuses the reader on EOF or error, even across iterator instances.
    stopped: bool,
}

impl<R: Read> Reader<R> {
    /// Reads the header and column names. Unsupported versions and mismatched
    /// columns fail here. The reader checks data rows as you iterate over
    /// [`Self::records`].
    pub fn new(source: R) -> Result<Self, Error> {
        let mut source = BufReader::new(source);
        let mut metadata = Vec::new();
        let mut bytes = Vec::new();
        if !read_line(&mut source, 1, &mut metadata)? {
            return Err(Error::invalid(1, 1, "missing header"));
        }
        if !read_line(&mut source, 2, &mut bytes)? {
            return Err(Error::invalid(2, 1, "missing column headings"));
        }
        let (metadata, encoding) = if let Some(rest) = metadata.strip_prefix(b"\xef\xbb\xbf") {
            (rest, Encoding::Utf8)
        } else if !bytes.is_ascii() && str::from_utf8(&bytes).is_ok() {
            (metadata.as_slice(), Encoding::Utf8)
        } else {
            (metadata.as_slice(), Encoding::Windows)
        };
        let header = Header::parse(&Row::parse(1, metadata, encoding, header::COLUMNS.len())?)?;
        let headings = Row::parse(2, &bytes, encoding, header.format.columns().len())?;
        check_headings(&header.format, &headings)?;
        let progress = Progress::new(&header.format);
        Ok(Self {
            source,
            bytes,
            encoding,
            header,
            progress,
            stopped: false,
        })
    }

    /// Returns the file metadata. Use [`Self::locked`] for the lock status
    /// that also takes individual bookings into account.
    pub fn header(&self) -> &Header {
        &self.header
    }

    /// Returns whether the batch would be locked on import, or `None` for labels.
    /// A later booking can change `Some(false)` to `Some(true)`, so read all
    /// records successfully before relying on the result.
    pub fn locked(&self) -> Option<bool> {
        self.progress.locked
    }

    /// Yields owned records from the current position. Calling this again
    /// resumes where you stopped, unless a previous read returned an error.
    pub fn records(&mut self) -> impl Iterator<Item = Result<Record, Error>> + '_ {
        std::iter::from_fn(|| {
            if self.stopped {
                return None;
            }
            let next = self.next_record();
            self.stopped = !matches!(next, Ok(Some(_)));
            next.transpose()
        })
    }

    /// Reads, validates and accounts for a single data row.
    fn next_record(&mut self) -> Result<Option<Record>, Error> {
        let line = self.progress.line;
        if !read_line(&mut self.source, line, &mut self.bytes)? {
            return Ok(None);
        }
        let format = &self.header.format;
        let row = Row::parse(line, &self.bytes, self.encoding, format.columns().len())?;
        let record = match format {
            Format::Bookings(batch) => Record::from(Booking::parse(&row, &self.header, batch)?),
            Format::AccountLabels => Record::from(AccountLabel::parse(&row, &self.header)?),
        };
        self.progress.advance(&record);
        Ok(Some(record))
    }
}

/// Writes an `EXTF` file for import into DATEV. Use an `EXTF_*.CSV` filename.
///
/// Output is Windows-1252. Characters outside that encoding cause an error
/// rather than being replaced. Call [`Self::finish`] to flush the file.
#[must_use = "call finish to flush the DATEV file and recover the sink"]
pub struct Writer<W: Write> {
    /// Buffered output retired on transport failure.
    output: Output<W>,
    /// Snapshot of the file's metadata and validation context.
    header: Header,
    /// Reusable staging area for one complete line.
    bytes: Vec<u8>,
    /// Position and accumulated lock status.
    progress: Progress,
}

impl<W: Write> Writer<W> {
    /// Checks the header and starts a file of the selected [`Format`].
    /// The writer copies the supplied metadata except for the producer.
    /// Changing the original header later has no effect.
    pub fn new(sink: W, header: &Header) -> Result<Self, Error> {
        let mut writer = Self {
            output: Output::new(sink),
            header: header.clone(),
            bytes: Vec::new(),
            progress: Progress::new(&header.format),
        };
        writer.send(header.row()?)?;
        writer.send(Row::headings(header.format.columns()))?;
        Ok(writer)
    }

    /// Returns the lock status of the batch written so far, or `None` for labels.
    /// To request an unlocked batch, set [`header::Batch::locked`] to `false`
    /// and [`Booking::locked`] to `Some(false)` on **every** booking.
    pub fn locked(&self) -> Option<bool> {
        self.progress.locked
    }

    /// Writes one record of the kind selected by the header.
    ///
    /// The writer checks [import requirements](Booking), but cannot verify
    /// the client's accounts or tax settings. Start a new file after 99,999
    /// bookings. This limit does not apply to account labels.
    ///
    /// [`Error::Invalid`] leaves the output unchanged. On [`Error::Io`],
    /// discard the incomplete file.
    pub fn write_record(&mut self, record: &Record) -> Result<(), Error> {
        let line = self.progress.line;
        self.header.format.check_count(line)?;
        let row = match (&self.header.format, record) {
            (Format::Bookings(batch), Record::Booking(booking)) => {
                booking.row(line, &self.header, batch)?
            }
            (Format::AccountLabels, Record::AccountLabel(label)) => {
                label.row(line, &self.header)?
            }
            _ => return Err(Error::invalid(line, 1, "record does not match header")),
        };
        self.send(row)?;
        self.progress.advance(record);
        Ok(())
    }

    /// Encodes into scratch space before touching the buffered sink.
    fn send(&mut self, row: Row) -> Result<(), Error> {
        row.encode(&mut self.bytes)?;
        self.output
            .write_all(&self.bytes)
            .map_err(|source| Error::Io {
                line: row.line,
                source,
            })
    }

    /// Flushes the file and returns the destination. Check the result before
    /// handing the file to DATEV.
    pub fn finish(self) -> Result<W, Error> {
        self.output.finish().map_err(|source| Error::Io {
            line: self.progress.line - 1,
            source,
        })
    }
}
