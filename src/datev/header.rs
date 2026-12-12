//! Choose which records to write and identify the client and fiscal year.
//!
//! Use [`Format::Bookings`] with a [`Batch`] for journal entries or
//! [`Format::AccountLabels`] for account names. When reading, inspect
//! [`Reader::header`](super::Reader::header) before iterating.

use jiff::civil::{Date, DateTime};

use super::{
    Error, LABEL_COLUMNS, booking,
    field::{
        Account, Calendar, Created, Flag, Quoted,
        Rule::{Description, Digits, Text, Word},
        codes,
    },
    wire::Row,
};
use crate::code::Currency;

/// Header field names. For an error on line 1, use `COLUMNS.get(column - 1)`.
pub const COLUMNS: [&str; 31] = [
    "Kennzeichen",
    "Versionsnummer",
    "Formatkategorie",
    "Formatname",
    "Formatversion",
    "Erzeugt am",
    "Importiert",
    "Herkunft",
    "Exportiert von",
    "Importiert von",
    "Beraternummer",
    "Mandantennummer",
    "WJ-Beginn",
    "Sachkontenlänge",
    "Datum von",
    "Datum bis",
    "Bezeichnung",
    "Diktatkürzel",
    "Buchungstyp",
    "Rechnungslegungszweck",
    "Festschreibung",
    "WKZ",
    "Reserviert",
    "Derivatskennzeichen",
    "Reserviert",
    "Reserviert",
    "Sachkontenrahmen",
    "ID der Branchenlösung",
    "Reserviert",
    "Reserviert",
    "Anwendungsinformation",
];

codes! {
    /// Who created the input file. Buchfink always writes [`Producer::External`].
    pub enum Producer, ProducerCode, true {
        /// Export from a DATEV application (`DTVF`).
        Datev = "DTVF",
        /// Export from a third-party application (`EXTF`).
        External = "EXTF",
    }
}

codes! {
    /// Accounting phase of the batch.
    pub enum BookingType, TypeCode, false {
        /// Financial accounting.
        Financial = "1",
        /// Annual closing.
        YearEnd = "2",
    }
}

codes! {
    /// Reporting basis of the batch.
    pub enum ReportingPurpose, PurposeCode, false {
        /// Independent of reporting basis.
        Independent = "0",
        /// Tax accounts.
        Tax = "30",
        /// Cost accounting.
        Cost = "40",
        /// Commercial law.
        Commercial = "50",
        /// International financial reporting standards.
        Ifrs = "64",
    }
}

/// Settings shared by every booking in a batch.
///
/// Choose a period within the client's fiscal year. The writer rejects
/// bookings whose document dates fall outside this inclusive interval.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Batch {
    /// Inclusive first day of the posting period.
    pub start: Date,
    /// Inclusive last day of the posting period.
    pub end: Date,
    /// Batch designation.
    pub description: String,
    /// Operator initials.
    pub initials: String,
    /// Financial accounting or annual closing.
    pub booking_type: BookingType,
    /// Reporting basis.
    pub purpose: ReportingPurpose,
    /// Request a lock on import. Setting this to `false` is insufficient if
    /// any booking requests a lock. See [`Writer::locked`](super::Writer::locked).
    pub locked: bool,
    /// Base currency code, not inferred from the chart of accounts.
    pub currency: Currency,
}

/// Selects which kind of [`Record`](super::Record) belongs in a file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Format {
    /// Bookings for one posting period (Buchungsstapel).
    Bookings(Batch),
    /// Account names, optionally in multiple languages (Kontenbeschriftungen).
    AccountLabels,
}

impl Format {
    /// Returns the column names used by the writer for this record type.
    pub fn columns(&self) -> &'static [&'static str] {
        match self {
            Self::Bookings(_) => &booking::COLUMNS,
            Self::AccountLabels => &LABEL_COLUMNS,
        }
    }

    /// Returns the wire identity as a unit, never as independent settings.
    fn identity(&self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Bookings(_) => ("21", "Buchungsstapel", "13"),
            Self::AccountLabels => ("20", "Kontenbeschriftungen", "3"),
        }
    }

    /// Checks the booking import limit without imposing it on master data.
    pub(super) fn check_count(&self, line: usize) -> Result<(), Error> {
        if matches!(self, Self::Bookings(_)) && line - 2 > 99_999 {
            return Err(Error::invalid(line, 1, "more than 99999 bookings"));
        }
        Ok(())
    }
}

/// Metadata for one file. Use [`Self::new`] to start a new export or clone
/// a reader's header and update it. Leave unused text fields empty.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Header {
    /// Original producer. Changing this does not change the output format.
    pub producer: Producer,
    /// Record layout and, for bookings, posting period and lock policy.
    pub format: Format,
    /// Local time with millisecond precision, without a time zone.
    pub created_at: DateTime,
    /// Source program abbreviation (`Herkunft`).
    pub origin: String,
    /// Exporting operator.
    pub exported_by: String,
    /// Importing operator.
    pub imported_by: String,
    /// Consultant identifier, retaining leading zeros.
    pub consultant: String,
    /// Client identifier, retaining leading zeros.
    pub client: String,
    /// Pass this date to [`booking::DocumentDate::resolve`] to recover the
    /// calendar year of each booking.
    pub fiscal_year_start: Date,
    /// Client's [general ledger account width](https://apps.datev.de/help-center/documents/1071499),
    /// from four to eight digits. Personal accounts may have one extra digit.
    pub account_length: u8,
    /// Chart of accounts (`Sachkontenrahmen`), e.g. `04`.
    pub chart: String,
    /// Industry solution identifier.
    pub industry: String,
    /// Sending application's processing marker.
    pub application: String,
}

impl Header {
    /// Starts an export with the supplied client settings and creation time.
    ///
    /// Pass the consultant and client numbers as text to keep leading zeros.
    /// Use the start of the fiscal year, even for a single month's bookings.
    /// [`Writer::new`](super::Writer::new) validates the completed header.
    pub fn new(
        format: Format,
        created_at: DateTime,
        consultant: impl Into<String>,
        client: impl Into<String>,
        fiscal_year_start: Date,
        account_length: u8,
    ) -> Self {
        Self {
            producer: Producer::External,
            format,
            created_at,
            origin: String::new(),
            exported_by: String::new(),
            imported_by: String::new(),
            consultant: consultant.into(),
            client: client.into(),
            fiscal_year_start,
            account_length,
            chart: String::new(),
            industry: String::new(),
            application: String::new(),
        }
    }

    /// Selects the account field layout for this file.
    pub(super) fn account(&self) -> Account {
        Account::Standard(self.account_length)
    }

    /// Decodes the metadata before selecting the data-row schema.
    pub(super) fn parse(row: &Row) -> Result<Self, Error> {
        let producer = row.get(1, ProducerCode)?;
        if row.get(2, Digits(3, 3))? != "700" {
            return Err(row.error(2, "unsupported header version"));
        }
        let format = match row.get(3, Digits(2, 2))?.as_str() {
            "21" => Format::Bookings(Batch {
                start: row.get(15, Calendar::Header)?,
                end: row.get(16, Calendar::Header)?,
                description: row.get(17, Description)?,
                initials: row.get(18, Text(4))?,
                booking_type: row.get(19, TypeCode)?,
                purpose: row.get(20, PurposeCode)?,
                locked: row.get(21, Flag)?,
                currency: row.get(22, Quoted(Currency::new))?,
            }),
            "20" => {
                for i in 15..=22 {
                    if !row.value(i).is_empty() {
                        return Err(row.error(i, "batch field in master data"));
                    }
                }
                Format::AccountLabels
            }
            _ => return Err(row.error(3, "unsupported category")),
        };
        let (_, name, version) = format.identity();
        if row.get(4, Text(20))? != name {
            return Err(row.error(4, "incorrect format name"));
        }
        if row.get(5, Digits(1, 2))? != version {
            return Err(row.error(5, "unsupported format version"));
        }
        for i in [7, 23, 24, 25, 26, 29, 30] {
            if !row.value(i).is_empty() {
                return Err(row.error(i, "reserved field must be empty"));
            }
        }
        let header = Self {
            producer,
            format,
            created_at: row.get(6, Created)?,
            origin: row.get(8, Word(2))?,
            exported_by: row.get(9, Text(25))?,
            imported_by: row.get(10, Text(25))?,
            consultant: row.get(11, Digits(4, 7))?,
            client: row.get(12, Digits(1, 5))?,
            fiscal_year_start: row.get(13, Calendar::Header)?,
            account_length: row
                .get(14, Digits(1, 1))?
                .parse()
                .map_err(|_| row.error(14, "missing account length"))?,
            chart: row.get(27, Text(4))?,
            industry: row.get(28, Digits(1, 4))?,
            application: row.get(31, Text(16))?,
        };
        header.validate()?;
        Ok(header)
    }

    /// Checks identifiers and the posting window in both directions.
    fn validate(&self) -> Result<(), Error> {
        let invalid = |column, reason| Error::invalid(1, column, reason);
        if !matches!(self.consultant.parse::<u32>(), Ok(1001..=9_999_999)) {
            return Err(invalid(11, "consultant out of range"));
        }
        if !matches!(self.client.parse::<u32>(), Ok(1..=99_999)) {
            return Err(invalid(12, "client out of range"));
        }
        if !(4..=8).contains(&self.account_length) {
            return Err(invalid(14, "account length outside 4-8"));
        }
        if let Format::Bookings(batch) = &self.format {
            let start = self.fiscal_year_start;
            let in_year = |date: Date| {
                date >= start
                    && (date.year(), date.month(), date.day())
                        < (start.year() + 1, start.month(), start.day())
            };
            if !in_year(batch.start) {
                return Err(invalid(15, "period starts outside fiscal year"));
            }
            if batch.end < batch.start || !in_year(batch.end) {
                return Err(invalid(16, "invalid period end"));
            }
            if !matches!(batch.initials.len(), 0 | 2 | 4)
                || !batch.initials.bytes().all(|b| b.is_ascii_uppercase())
            {
                return Err(invalid(18, "invalid operator initials"));
            }
        }
        if !matches!(self.chart.len(), 0 | 2 | 4) || !self.chart.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(invalid(27, "invalid chart of accounts"));
        }
        Ok(())
    }

    /// Builds an external export; never claims DATEV provenance.
    pub(super) fn row(&self) -> Result<Row, Error> {
        self.validate()?;
        let mut row = Row::new(1, COLUMNS.len());
        let (category, name, version) = self.format.identity();
        row.put(1, ProducerCode, &Producer::External)?;
        row.put(2, Digits(3, 3), &"700".into())?;
        row.put(3, Digits(2, 2), &category.into())?;
        row.put(4, Text(20), &name.into())?;
        row.put(5, Digits(1, 2), &version.into())?;
        row.put(6, Created, &self.created_at)?;
        row.put(8, Word(2), &self.origin)?;
        row.put(9, Text(25), &self.exported_by)?;
        row.put(10, Text(25), &self.imported_by)?;
        row.put(11, Digits(4, 7), &self.consultant)?;
        row.put(12, Digits(1, 5), &self.client)?;
        row.put(13, Calendar::Header, &self.fiscal_year_start)?;
        row.put(14, Digits(1, 1), &self.account_length.to_string())?;
        if let Format::Bookings(batch) = &self.format {
            row.put(15, Calendar::Header, &batch.start)?;
            row.put(16, Calendar::Header, &batch.end)?;
            row.put(17, Description, &batch.description)?;
            row.put(18, Text(4), &batch.initials)?;
            row.put(19, TypeCode, &batch.booking_type)?;
            row.put(20, PurposeCode, &batch.purpose)?;
            row.put(21, Flag, &batch.locked)?;
            row.put(22, Quoted(Currency::new), &batch.currency)?;
        } else {
            for i in [17, 18, 22] {
                row.put(i, Text(0), &String::new())?;
            }
        }
        for i in [24, 30] {
            row.put(i, Text(0), &String::new())?;
        }
        row.put(27, Text(4), &self.chart)?;
        row.put(28, Digits(1, 4), &self.industry)?;
        row.put(31, Text(16), &self.application)?;
        Ok(row)
    }
}
