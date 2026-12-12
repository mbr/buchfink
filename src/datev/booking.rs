//! Create and inspect individual bookings in a [DATEV batch](https://developer.datev.de/de/file-format/details/datev-format/format-description/booking-batch).
//!
//! Start with [`Booking::new`] and set only the optional fields you need.
//! [`Writer::write_record`](super::Writer::write_record) checks the booking
//! against the batch period, account width and currency.

use std::{fmt, str::FromStr};

use jiff::civil::Date;
use rust_decimal::Decimal;

use super::{
    Error,
    field::{
        Account, Amount, Calendar, Codec, Flag, Optional, Quoted,
        Rule::{CostCentre, Digits, Document, Key, Nonzero, Text, Upper, VatId, Word},
        Units, Year, codes, digits,
    },
    header::{Batch, Header},
    wire::Row,
};
use crate::code::{Country, Currency};

codes! {
    /// Direction relative to the account, not the counter-account.
    pub enum Side, SideCode, true {
        /// Debit `account` and credit `counter_account` (Soll).
        Debit = "S",
        /// Credit `account` and debit `counter_account` (Haben).
        Credit = "H",
    }
}

codes! {
    /// Dunning charge on an open item.
    pub enum DunningCharge, DunningCode, false {
        /// Interest on overdue payment.
        Interest = "31",
        /// Reminder fee.
        Fee = "40",
    }
}

codes! {
    /// VAT treatment overriding the client's default for this booking.
    pub enum Taxation, TaxationCode, true {
        /// VAT on payments received.
        CashBasis = "I",
        /// No VAT calculation.
        NoVatCalculation = "K",
        /// Flat-rate taxation, for example in agriculture or forestry.
        FlatRate = "P",
        /// VAT on agreed amounts, regardless of payment.
        AccrualBasis = "S",
    }
}

codes! {
    /// Payment method for municipal open items.
    pub enum PaymentMethod, PaymentCode, false {
        /// Collection by direct debit.
        DirectDebit = "1" | "01",
        /// Payment reminder.
        Reminder = "2" | "02",
        /// Payment.
        Payment = "3" | "03",
    }
}

codes! {
    /// Purchase category for a cash discount.
    pub enum DiscountType, DiscountCode, false {
        /// Purchase of goods.
        Goods = "1",
        /// Purchase of raw materials, auxiliary materials or operating supplies.
        MaterialsAndSupplies = "2",
    }
}

codes! {
    /// Booking type for advances and final invoices.
    pub enum AdvanceType, AdvanceCode, true {
        /// Advance payment request or progress invoice.
        AdvanceRequest = "AA",
        /// Receipt of an advance payment.
        AdvanceReceipt = "AG",
        /// Advance received and recorded as a liability.
        AdvanceLiability = "AV",
        /// Final invoice.
        FinalInvoice = "SR",
        /// Reclassification for the final invoice.
        FinalInvoiceTransfer = "SU",
        /// Payment received against the final invoice.
        FinalInvoiceReceipt = "SG",
        /// Other booking.
        Other = "SO",
    }
}

codes! {
    /// Position in the comparison of net business assets (BVV).
    pub enum NetAssetsPosition, NetAssetsCode, false {
        /// Capital adjustment.
        CapitalAdjustment = "1",
        /// Withdrawal or distribution in the current fiscal year.
        Withdrawal = "2",
        /// Contribution or capital injection in the current fiscal year.
        Contribution = "3",
        /// Transfer of a reserve under section 6b of the Income Tax Act.
        ReserveTransfer = "4",
        /// Reclassification without an assigned position.
        Reclassification = "5",
    }
}

codes! {
    /// General reversal marker, preserving both affirmative spellings.
    pub enum Reversal, ReversalCode, true {
        /// Not a reversal.
        No = "0",
        /// Numeric reversal code.
        Yes = "1",
        /// Letter reversal code.
        General = "G",
    }
}

/// The day and month on the supporting document. Use [`Self::resolve`]
/// with the file's fiscal year start to get a calendar date.
///
/// ```
/// use buchfink::datev::booking::DocumentDate;
/// use jiff::civil::date;
///
/// let fiscal_start = date(2023, 7, 1);
/// let day = DocumentDate::new(31, 1)?;
/// assert_eq!(day.resolve(fiscal_start), Some(date(2024, 1, 31)));
/// # Ok::<(), &'static str>(())
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DocumentDate {
    /// Day of month.
    day: i8,
    /// Month of year.
    month: i8,
}

impl DocumentDate {
    /// Constructs a day and month, permitting February 29 until the fiscal
    /// year is known.
    pub fn new(day: i8, month: i8) -> Result<Self, &'static str> {
        Date::new(2000, month, day).map_err(|_| "invalid day or month")?;
        Ok(Self { day, month })
    }

    /// Returns the day of the month.
    pub fn day(self) -> i8 {
        self.day
    }

    /// Returns the month of the year.
    pub fn month(self) -> i8 {
        self.month
    }

    /// Returns the first occurrence on or after `fiscal_year_start` within
    /// that fiscal year. Returns `None` if the date does not exist.
    pub fn resolve(self, fiscal_year_start: Date) -> Option<Date> {
        let next = (self.month, self.day) < (fiscal_year_start.month(), fiscal_year_start.day());
        Date::new(
            fiscal_year_start.year() + i16::from(next),
            self.month,
            self.day,
        )
        .ok()
    }
}

impl FromStr for DocumentDate {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.len() != 4 || !digits(s) {
            return Err("expected TTMM");
        }
        let day = s[..2].parse().map_err(|_| "invalid day")?;
        let month = s[2..].parse().map_err(|_| "invalid month")?;
        Self::new(day, month)
    }
}

impl fmt::Display for DocumentDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02}{:02}", self.day, self.month)
    }
}

/// Yearless date field.
struct DayMonth;

impl Codec for DayMonth {
    type Value = DocumentDate;

    fn quoted(&self) -> bool {
        false
    }

    fn parse(&self, s: &str) -> Result<DocumentDate, &'static str> {
        s.parse()
    }

    fn format(&self, value: &DocumentDate) -> Result<String, &'static str> {
        Ok(value.to_string())
    }
}

/// One piece of supporting information. Supply both strings or leave the
/// slot `None`. Empty slots do not change the positions of later items.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Information {
    /// Label for the value, up to 20 characters.
    pub kind: String,
    /// Value associated with the label, up to 210 characters.
    pub content: String,
}

/// Decodes a fixed number of adjacent type/content pairs.
fn read_pairs<const N: usize>(row: &Row, first: usize) -> Result<[Option<Information>; N], Error> {
    let mut pairs = std::array::from_fn(|_| None);
    for (i, pair) in pairs.iter_mut().enumerate() {
        let column = first + i * 2;
        let kind = row.get(column, Text(20))?;
        let content = row.get(column + 1, Text(210))?;
        match (kind.is_empty(), content.is_empty()) {
            (true, true) => (),
            (true, false) => return Err(row.error(column, "missing information type")),
            (false, true) => return Err(row.error(column + 1, "missing information content")),
            (false, false) => *pair = Some(Information { kind, content }),
        }
    }
    Ok(pairs)
}

/// Writes sparse information without compacting or silently dropping pairs.
fn write_pairs(row: &mut Row, first: usize, pairs: &[Option<Information>]) -> Result<(), Error> {
    let empty = String::new();
    for (i, pair) in pairs.iter().enumerate() {
        let column = first + i * 2;
        let (kind, content) = match pair {
            None => (&empty, &empty),
            Some(info) if info.kind.is_empty() => {
                return Err(row.error(column, "missing information type"));
            }
            Some(info) if info.content.is_empty() => {
                return Err(row.error(column + 1, "missing information content"));
            }
            Some(info) => (&info.kind, &info.content),
        };
        row.put(column, Text(20), kind)?;
        row.put(column + 1, Text(210), content)?;
    }
    Ok(())
}

/// Expands numbered headings with the exact spacing used in DATEV exports.
macro_rules! pair_names {
    ($names:ident, $first:literal, $kind:literal, $content:literal, $($n:literal),+) => {
        $(
            $names[$first - 1 + ($n - 1) * 2] = concat!($kind, $n);
            $names[$first + ($n - 1) * 2] = concat!($content, $n);
        )+
    };
}

/// Keeps field numbers, public types, column labels and both directions of
/// conversion together. Only the five mandatory fields need constructor args.
macro_rules! booking {
    (|$header:ident| required { $($(#[$required:meta])+ $n:literal $key:ident: $ty:ty, $label:literal, $codec:expr;)+ }
     optional { $($(#[$optional:meta])+ $i:literal $field:ident: $value:ty, $name:literal, $rule:expr;)+ }) => {
        /// Use `COLUMNS.get(column - 1)` to look up a booking error's column name.
        pub const COLUMNS: [&str; 125] = {
            let mut names = [""; 125];
            $(names[$n - 1] = $label;)+
            $(names[$i - 1] = $name;)+
            pair_names!(names, 21, "Beleginfo - Art ", "Beleginfo - Inhalt ",
                1, 2, 3, 4, 5, 6, 7, 8);
            pair_names!(names, 48, "Zusatzinformation - Art ", "Zusatzinformation- Inhalt ",
                1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20);
            let mut i = 0;
            while i < names.len() {
                assert!(!names[i].is_empty());
                i += 1;
            }
            names
        };

        /// One debit and its corresponding credit. Empty strings and `None`
        /// indicate missing values. An explicit zero or `false` can have a
        /// different meaning, especially for [`Self::locked`].
        ///
        /// When preparing a file for import, supply `partner_bank` and
        /// `mandate_reference` together. A `service_date` needs a `tax_period_date`,
        /// shareholder details need a `participant_number`, and tax key `49`
        /// needs a `bu49_type`. The writer never invents missing values.
        #[derive(Clone, Debug, Eq, PartialEq)]
        pub struct Booking {
            $($(#[$required])+ pub $key: $ty,)+
            $($(#[$optional])+ pub $field: $value,)+
            /// Supporting information from the source document.
            pub document_info: [Option<Information>; 8],
            /// Additional notes attached to this booking.
            pub additional_info: [Option<Information>; 20],
        }

        impl Booking {
            /// Creates a booking in the batch currency with no optional fields set.
            ///
            /// Supply a positive amount even for credits. Use `side` to choose
            /// which account to debit. Validation happens when you write.
            ///
            /// ```
            /// use buchfink::datev::booking::{Booking, DocumentDate, Side};
            /// use rust_decimal::Decimal;
            ///
            /// let mut payment = Booking::new(
            ///     Decimal::new(1234, 2),
            ///     Side::Debit,
            ///     1800,
            ///     10001,
            ///     DocumentDate::new(31, 1)?,
            /// );
            /// payment.document_1 = "INV-42".into();
            /// # Ok::<(), &'static str>(())
            /// ```
            pub fn new($($key: $ty),+) -> Self {
                Self { $($key,)+ $($field: Default::default(),)+
                    document_info: Default::default(), additional_info: Default::default() }
            }

            /// Decodes the complete schema and checks cross-field constraints.
            pub(super) fn parse(row: &Row, $header: &Header, batch: &Batch) -> Result<Self, Error> {
                let booking = Self {
                    $($key: row.get($n, $codec)?,)+
                    $($field: row.get($i, $rule)?,)+
                    document_info: read_pairs(row, 21)?,
                    additional_info: read_pairs(row, 48)?,
                };
                booking.validate(row.line, $header, batch)?;
                Ok(booking)
            }

            /// Prepares an importable row without mutating its source booking.
            pub(super) fn row(&self, line: usize, $header: &Header, batch: &Batch) -> Result<Row, Error> {
                self.validate(line, $header, batch)?;
                self.validate_import(line)?;
                let mut row = Row::new(line, COLUMNS.len());
                $(row.put($n, $codec, &self.$key)?;)+
                $(row.put($i, $rule, &self.$field)?;)+
                write_pairs(&mut row, 21, &self.document_info)?;
                write_pairs(&mut row, 48, &self.additional_info)?;
                Ok(row)
            }
        }
    };
}

booking! {
    |header| required {
        /// Positive amount, with at most two decimal places. Use `side` for direction.
        1 amount: Decimal, "Umsatz (ohne Soll/Haben-Kz)", Amount::Turnover;
        /// Whether `account` receives the debit or the credit.
        2 side: Side, "Soll/Haben-Kennzeichen", SideCode;
        /// Account number, without leading zeros.
        7 account: u32, "Konto", header.account();
        /// Account on the opposite side. Supply any tax key separately.
        8 counter_account: u32, "Gegenkonto (ohne BU-Schlüssel)", header.account();
        /// Date of the supporting document. Must fall within the batch period.
        10 document_date: DocumentDate, "Belegdatum", DayMonth;
    }
    optional {
        /// Currency of `amount`. `None` uses the batch currency.
        3 currency: Option<Currency>, "WKZ Umsatz", Optional(Quoted(Currency::new));
        /// Required for foreign currency bookings, along with `base_amount` and `base_currency`.
        4 exchange_rate: Option<Decimal>, "Kurs", Optional(Amount::Rate);
        /// Amount in the batch currency. Supply the conversion yourself.
        5 base_amount: Option<Decimal>, "Basis-Umsatz", Optional(Amount::Turnover);
        /// Must match the batch currency when `base_amount` is set.
        6 base_currency: Option<Currency>, "WKZ Basis-Umsatz", Optional(Quoted(Currency::new));
        /// DATEV tax key, kept as text to preserve leading zeros.
        9 tax_key: String, "BU-Schlüssel", Key(4);
        /// Invoice or document number used for matching open items.
        11 document_1: String, "Belegfeld 1", Document;
        /// Second document reference or open-item processing information.
        12 document_2: String, "Belegfeld 2", Document;
        /// Cash discount deducted from a payment.
        13 discount: Option<Decimal>, "Skonto", Optional(Amount::Discount);
        /// Booking description, up to 60 characters.
        14 text: String, "Buchungstext", Text(60);
        /// Exclude the open item from reminders or payment proposals.
        15 item_blocked: Option<bool>, "Postensperre", Optional(Flag);
        /// Address reference for a shared customer or supplier account.
        16 address_number: String, "Diverse Adressnummer", Word(9);
        /// Bank details reference for the business partner, not an account number.
        17 partner_bank: String, "Geschäftspartnerbank", Digits(1, 3);
        /// Charge added when following up on an overdue payment.
        18 dunning_code: Option<DunningCharge>, "Sachverhalt", Optional(DunningCode);
        /// Suppress interest on overdue payments.
        19 interest_blocked: Option<bool>, "Zinssperre", Optional(Flag);
        /// Reference to the original document. Supply quotes as-is, without CSV escaping.
        20 document_link: String, "Beleglink", Text(210);
        /// Primary cost centre for allocating this booking.
        37 cost_centre_1: String, "KOST1 - Kostenstelle", CostCentre;
        /// Second cost centre for allocating this booking.
        38 cost_centre_2: String, "KOST2 - Kostenstelle", CostCentre;
        /// Quantity in the unit configured for the cost centre.
        39 cost_quantity: Option<Decimal>, "Kost-Menge", Optional(Amount::Quantity);
        /// Destination country prefix and VAT identifier for EU transactions.
        40 destination_vat_id: String, "EU-Land u. UStID (Bestimmung)", VatId;
        /// VAT percentage in the destination country.
        41 destination_tax_rate: Option<Decimal>, "EU-Steuersatz (Bestimmung)", Optional(Amount::EuTax);
        /// VAT treatment to use instead of the client's default.
        42 taxation: Option<Taxation>, "Abw. Versteuerungsart", Optional(TaxationCode);
        /// Tax classification of the goods or services supplied.
        43 supply_case: String, "Sachverhalt L+L", Nonzero(3);
        /// Additional supply classification for the Austrian chart of accounts.
        44 supply_function: String, "Funktionsergänzung L+L", Nonzero(3);
        /// Tax function type required when using tax key `49`.
        45 bu49_type: String, "BU 49 Hauptfunktionstyp", Digits(1, 1);
        /// Main function number for tax key `49`.
        46 bu49_number: String, "BU 49 Hauptfunktionsnummer", Digits(1, 2);
        /// Additional function for tax key `49`.
        47 bu49_function: String, "BU 49 Funktionsergänzung", Digits(1, 3);
        /// Number of individual items for agricultural accounting.
        88 units: Option<u32>, "Stück", Optional(Units);
        /// Weight of the items for agricultural accounting.
        89 weight: Option<Decimal>, "Gewicht", Optional(Amount::Weight);
        /// Payment or collection method for a municipal open item.
        90 payment_method: Option<PaymentMethod>, "Zahlweise", Optional(PaymentCode);
        /// Municipal receivable classification.
        91 receivable_type: String, "Forderungsart", Word(10);
        /// Municipal assessment year (2000 to 2099), independent of the booking period.
        92 assessment_year: Option<u16>, "Veranlagungsjahr", Optional(Year);
        /// Due date assigned to a municipal receivable.
        93 assigned_due_date: Option<Date>, "Zugeordnete Fälligkeit", Optional(Calendar::Booking);
        /// Purchase category to which a cash discount applies.
        94 discount_type: Option<DiscountType>, "Skontotyp", Optional(DiscountCode);
        /// Order or project reference tying related payments together.
        95 order_number: String, "Auftragsnummer", Text(30);
        /// Role of this booking in an advance payment or final settlement.
        96 advance_type: Option<AdvanceType>, "Buchungstyp", Optional(AdvanceCode);
        /// Tax key for the eventual final invoice.
        97 advance_tax_key: String, "USt-Schlüssel (Anzahlungen)", Digits(1, 4);
        /// EU country for the eventual final invoice.
        98 advance_country: Option<Country>, "EU-Land (Anzahlungen)", Optional(Quoted(Country::new));
        /// Supply classification for the eventual final invoice.
        99 advance_supply_case: String, "Sachverhalt L+L (Anzahlungen)", Nonzero(3);
        /// VAT percentage for the eventual final invoice.
        100 advance_tax_rate: Option<Decimal>, "EU-Steuersatz (Anzahlungen)", Optional(Amount::Tax);
        /// Revenue account for the final invoice. `Some(0)` means explicitly unused.
        101 advance_revenue_account: Option<u32>, "Erlöskonto (Anzahlungen)", Optional(Account::Advance(header.account_length));
        /// Application that originally produced the booking. DATEV replaces this on import.
        102 origin: String, "Herkunft-Kz", Upper(2);
        /// DATEV's booking identifier. Leave empty for new bookings.
        103 booking_guid: String, "Buchungs GUID", Text(36);
        /// Date used for cost accounting.
        104 cost_date: Option<Date>, "KOST-Datum", Optional(Calendar::Booking);
        /// SEPA direct debit mandate reference. Supply `partner_bank` with it.
        105 mandate_reference: String, "SEPA-Mandatsreferenz", Text(35);
        /// Prevent a cash discount on this item.
        106 discount_blocked: Option<bool>, "Skontosperre", Optional(Flag);
        /// Shareholder name as registered in the client's master data.
        107 shareholder_name: String, "Gesellschaftername", Text(76);
        /// Official shareholder number, including any leading zeros.
        108 participant_number: String, "Beteiligtennummer", Digits(4, 4);
        /// Shareholder identification number.
        109 identification_number: String, "Identifikationsnummer", Text(11);
        /// Signatory reference for the shareholder.
        110 signatory_number: String, "Zeichnernummer", Text(20);
        /// End date of the payment or reminder block.
        111 blocked_until: Option<Date>, "Postensperre bis", Optional(Calendar::Booking);
        /// Description for the shareholder's separate balance sheet.
        112 special_balance_description: String, "Bezeichnung SoBil-Sachverhalt", Text(30);
        /// Whether a separate balance sheet booking was generated.
        113 special_balance: Option<bool>, "Kennzeichen SoBil-Buchung", Optional(Flag);
        /// `None` or `Some(true)` locks the entire batch on import.
        /// `Some(false)` cannot undo a lock requested elsewhere.
        114 locked: Option<bool>, "Festschreibung", Optional(Flag);
        /// Date of supply. Set `tax_period_date` as well when writing.
        115 service_date: Option<Date>, "Leistungsdatum", Optional(Calendar::Booking);
        /// Date assigning the booking to a tax period.
        116 tax_period_date: Option<Date>, "Datum Zuord. Steuerperiode", Optional(Calendar::Booking);
        /// Payment due date for the open item.
        117 due_date: Option<Date>, "Fälligkeit", Optional(Calendar::Booking);
        /// Marks a reversal without changing the amount's sign.
        118 reversal: Option<Reversal>, "Generalumkehr (GU)", Optional(ReversalCode);
        /// Explicit percentage for tax keys that allow a choice of rate.
        119 tax_rate: Option<Decimal>, "Steuersatz", Optional(Amount::Tax);
        /// Country associated with the selected tax rate.
        120 country: Option<Country>, "Land", Optional(Quoted(Country::new));
        /// Links payment provider transactions to the corresponding payout.
        121 settlement_reference: String, "Abrechnungsreferenz", Text(50);
        /// Classification for comparing net business assets.
        122 net_assets_position: Option<NetAssetsPosition>, "BVV-Position", Optional(NetAssetsCode);
        /// Origin country prefix and VAT identifier for EU transactions.
        123 origin_vat_id: String, "EU-Land u. UStID (Ursprung)", VatId;
        /// VAT percentage in the country of origin.
        124 origin_tax_rate: Option<Decimal>, "EU-Steuersatz (Ursprung)", Optional(Amount::EuTax);
        /// Override the default account for posting cash discounts.
        125 discount_account: Option<u32>, "Abw. Skontokonto", Optional(header.account());
    }
}

impl Booking {
    /// Validates relationships that must also hold for exported bookings.
    fn validate(&self, line: usize, header: &Header, batch: &Batch) -> Result<(), Error> {
        let invalid = |column, reason| Error::invalid(line, column, reason);
        let date = self
            .document_date
            .resolve(header.fiscal_year_start)
            .ok_or_else(|| invalid(10, "invalid document date for fiscal year"))?;
        if !(batch.start..=batch.end).contains(&date) {
            return Err(invalid(10, "document date outside batch period"));
        }
        if self.currency.is_some_and(|code| code != batch.currency) && self.exchange_rate.is_none()
        {
            return Err(invalid(4, "foreign currency requires exchange rate"));
        }
        if self.exchange_rate.is_some() && self.base_amount.is_none() {
            return Err(invalid(5, "exchange rate requires base amount"));
        }
        if self.base_amount.is_some() != self.base_currency.is_some() {
            return Err(invalid(
                if self.base_amount.is_none() { 5 } else { 6 },
                "incomplete base amount and currency",
            ));
        }
        if self
            .base_currency
            .is_some_and(|code| code != batch.currency)
        {
            return Err(invalid(6, "base currency differs from batch currency"));
        }
        Ok(())
    }

    /// DATEV specifies these dependencies for import. Its own exports can
    /// omit the companion fields; readers must not fabricate their values.
    fn validate_import(&self, line: usize) -> Result<(), Error> {
        let invalid = |column, reason| Error::invalid(line, column, reason);
        if self.partner_bank.is_empty() != self.mandate_reference.is_empty() {
            return Err(invalid(
                if self.partner_bank.is_empty() {
                    17
                } else {
                    105
                },
                "bank and mandate must occur together",
            ));
        }
        if self.service_date.is_some() && self.tax_period_date.is_none() {
            return Err(invalid(116, "service date requires tax period date"));
        }
        if self.participant_number.is_empty()
            && (!self.shareholder_name.is_empty()
                || !self.identification_number.is_empty()
                || !self.signatory_number.is_empty())
        {
            return Err(invalid(108, "missing shareholder participant number"));
        }
        if self.tax_key.trim_start_matches('0') == "49" && self.bu49_type.is_empty() {
            return Err(invalid(45, "missing BU 49 function type"));
        }
        Ok(())
    }
}
