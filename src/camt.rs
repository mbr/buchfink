//! Read and write [camt.052.001.08](https://www.iso20022.org/standardsrepository/type/camt.052.001.08) account reports.
//!
//! Pass one XML document to [`Reader::new`]. A file can cover several
//! accounts. Each [`Record::Report`] identifies the account for the entries
//! that follow, up to [`Record::EndReport`].
//!
//! ## Find booked payments
//!
//! Check [`Entry::status`] before treating an entry as booked. One entry can
//! cover a batch of payments. Count the entry once; use its [details](Entry::details)
//! to find individual payment references and remittance text.
//!
//! ```
//! use std::io::Read;
//! use buchfink::camt::{AccountId, Entry, Error, Reader, Record, Status};
//!
//! fn booked_entries(source: impl Read, account: &AccountId) -> Result<Vec<Entry>, Error> {
//!     let mut reader = Reader::new(source)?;
//!     let mut selected = false;
//!     let mut entries = Vec::new();
//!     for record in reader.records() {
//!         match record? {
//!             Record::Report(report) => selected = &report.account.id == account,
//!             Record::Entry(entry) if selected && entry.status == Status::Booked => {
//!                 entries.push(*entry);
//!             }
//!             _ => {}
//!         }
//!     }
//!     Ok(entries)
//! }
//! # let input = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/camt.xml"));
//! # let id = AccountId::Iban("DE00000000000000000000".into());
//! # let entries = booked_entries(&input[..], &id)?;
//! # assert_eq!(entries.len(), 1);
//! # assert_eq!(entries[0].reference.as_deref(), Some("001"));
//! # Ok::<(), Error>(())
//! ```
//!
//! ## Edit a report
//!
//! Pass the header and every record to the [writer](Writer), including report
//! boundaries and supplementary data. If you change amounts or remove entries,
//! update the balances and totals yourself. Buchfink does not reconcile them.
//!
//! ```
//! use std::io::{Read, Write};
//! use buchfink::camt::{Error, Reader, Writer};
//!
//! fn annotate(source: impl Read, out: impl Write, note: String) -> Result<(), Error> {
//!     let mut reader = Reader::new(source)?;
//!     let mut header = reader.header().clone();
//!     header.additional_info = Some(note);
//!     let mut writer = Writer::new(out, &header)?;
//!     for record in reader.records() {
//!         writer.write_record(&record?)?;
//!     }
//!     writer.finish()?;
//!     Ok(())
//! }
//! # let input = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/camt.xml"));
//! # let mut output = Vec::new();
//! # annotate(&input[..], &mut output, "Updated".into())?;
//! # let mut reader = Reader::new(&output[..])?;
//! # assert_eq!(reader.header().additional_info.as_deref(), Some("Updated"));
//! # reader.records().collect::<Result<Vec<_>, _>>()?;
//! # Ok::<(), Error>(())
//! ```
//!
//! Keep the original file if you need an exact copy. Buchfink preserves
//! identifiers and [additional fields](element::Element), but can change XML
//! formatting and numeric spelling. Buchfink does not check account checksums,
//! external code lists or every constraint in the [ISO schema](https://www.iso20022.org/catalogue-messages/iso-20022-messages-archive?page=1).

use std::io::{self, Read, Write};

use jiff::{
    civil::{Date, DateTime},
    tz::Offset,
};
use rust_decimal::Decimal;
use thiserror::Error;

use self::{
    element::{Element, Input, Token},
    fields::{Value, sequence},
};
use crate::{
    code::{Country, Currency},
    output::Output,
};

pub mod element;
mod fields;
mod stream;

/// Expected namespace, useful when selecting a file version before reading.
pub const NAMESPACE: &str = "urn:iso:std:iso:20022:tech:xsd:camt.052.001.08";

/// Read or write failure. `record` counts [`Record`] values, including report
/// boundaries. Zero refers to the header, not the first entry.
#[derive(Debug, Error)]
pub enum Error {
    /// A malformed or unsupported record, including document framing.
    #[error("invalid camt.052 record {record}: {reason}")]
    Invalid {
        /// Current or next expected record.
        record: usize,
        /// Explanation independent of the financial data.
        reason: &'static str,
    },
    /// Input or output failed.
    #[error("camt.052 I/O failure at record {record}")]
    Io {
        /// Current or next expected record.
        record: usize,
        /// Original transport failure.
        #[source]
        source: io::Error,
    },
}

/// Reads one document without collecting all its entries. Each entry
/// includes its complete batch of underlying transactions.
///
/// The reader rejects DTDs, processing instructions, schema locations and
/// external entity references. It does not fetch external resources.
pub struct Reader<R: Read> {
    /// Buffered XML source.
    input: Input<R>,
    /// Common message metadata.
    header: Header,
    /// First tag following the report metadata.
    pending: Option<Token>,
    /// Document position, absent after EOF or a fatal error.
    state: Option<State>,
}

/// Writes one document to a byte stream. Finish the last report with
/// [`Record::EndReport`] before calling [`Self::finish`].
#[must_use = "call finish to close the document and flush the sink"]
pub struct Writer<W: Write> {
    /// Buffered output without implicit writes on drop.
    output: Output<W>,
    /// Current position in the message.
    state: State,
    /// Location for diagnostics.
    record: usize,
}

/// Position after the group header.
#[derive(Clone, Copy)]
enum State {
    /// At least one report is required.
    First,
    /// Entries or a report end may follow.
    Entries,
    /// Another report or the message trailer may follow.
    Between,
    /// Only supplementary data may follow.
    Trailer,
}

/// A report boundary, account entry or supplementary information.
/// When copying a file, pass these to the writer in the order you read them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Record {
    /// Opens a report, including balances and summary fields.
    Report(Box<Report>),
    /// One account movement, including any underlying transactions.
    Entry(Box<Entry>),
    /// Ends the current report. Use `None` if there is no closing note.
    EndReport(Option<String>),
    /// Additional bank data after all reports.
    Supplementary(Supplementary),
}

/// A time as reported by the bank. An absent offset does not mean UTC.
/// Use [`Self::local`] to get the bank's calendar date without converting it
/// to your machine's time zone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Timestamp {
    /// Wall-clock time as reported, without a UTC date shift.
    pub local: DateTime,
    /// UTC offset, if supplied. `Some(Offset::UTC)` means the time is in UTC.
    pub offset: Option<Offset>,
}

/// A bank may supply a calendar day without specifying a time. Match on
/// this value instead of assuming midnight.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DateChoice {
    /// Calendar day without time.
    Date(Date),
    /// Local time with optional UTC offset.
    DateTime(Timestamp),
}

/// An unsigned amount. Use [`Entry::direction`] to determine the sign.
/// The writer rejects negative values, more than 18 digits and more than
/// five decimal places rather than rounding.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Amount {
    /// Exact nonnegative amount.
    pub value: Decimal,
    /// Currency of this amount, which can differ from the account currency.
    pub currency: Currency,
}

/// Direction of the movement from the account holder's perspective.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CreditDebit {
    /// Funds credited to the account.
    Credit,
    /// Funds debited from the account.
    Debit,
}

/// Booking status. Match [`Self::Booked`] explicitly when computing booked totals.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Status {
    /// The bank has posted this entry to the account.
    Booked,
    /// The entry has not yet been booked.
    Pending,
    /// For information only.
    Information,
    /// Another ISO status. Do not assume it means booked.
    Other(String),
    /// Bank-defined status.
    Proprietary(String),
}

/// Balance classification or subtype.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BalanceCode {
    /// External balance code.
    Code(String),
    /// Bank-defined code.
    Proprietary(String),
}

/// Cash account identifier.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AccountId {
    /// IBAN as supplied. The codec checks its shape, not its checksum.
    Iban(String),
    /// Identification in another scheme.
    Other(OtherId),
}

/// Related party or financial institution.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PartyChoice {
    /// Customer or other non-agent party.
    Party(Party),
    /// Financial institution and optional branch.
    Agent(Agent),
}

/// Whether an account report is a copy, a duplicate, or both.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CopyIndicator {
    /// Copy of an original report.
    Copy,
    /// Duplicate of the original report.
    Duplicate,
    /// Duplicate of a copy.
    CopyDuplicate,
}

sequence! {
    /// Page information supplied by the bank. The reader does not retrieve
    /// subsequent pages or check that you have received them all.
    struct Pagination {
        /// Page number, up to five decimal digits.
        number: u64 => "PgNb",
        /// Whether this is the last page.
        last: bool => "LastPgInd",
    }
}

sequence! {
    /// Metadata shared by all reports in the document. For the meaning of
    /// individual fields, see the [ISO message definition report, section 2](https://www.iso20022.org/sites/default/files/documents/messages/mdr_part_2/ISO20022_MDRPart2_BankToCustomerCashManagement_2018_2019_v1_0.pdf).
    struct Header {
        /// Message identifier.
        message_id: String => "MsgId",
        /// Message creation time.
        created: Timestamp => "CreDtTm",
        /// Intended recipient.
        recipient: Option<Party> => "MsgRcpt",
        /// Message page information.
        pagination: Option<Pagination> => "MsgPgntn",
        /// Query to which this message responds.
        original_query: Option<Element> => "OrgnlBizQry",
        /// Additional message information.
        additional_info: Option<String> => "AddtlInf",
    }
}

sequence! {
    /// The account, reporting period and balances for the following entries.
    /// Read entries separately from [`Reader::records`] until [`Record::EndReport`].
    struct Report {
        /// Report identifier.
        id: String => "Id",
        /// Report page information.
        pagination: Option<Pagination> => "RptPgntn",
        /// Electronic sequence number, up to 18 digits.
        electronic_sequence: Option<u64> => "ElctrncSeqNb",
        /// Reporting sequence range.
        reporting_sequence: Option<Element> => "RptgSeq",
        /// Legal sequence number.
        legal_sequence: Option<u64> => "LglSeqNb",
        /// Report creation time.
        created: Option<Timestamp> => "CreDtTm",
        /// Covered reporting interval.
        period: Option<Period> => "FrToDt",
        /// Copy or duplicate indicator.
        copy_duplicate: Option<CopyIndicator> => "CpyDplctInd",
        /// Source of reporting.
        source: Option<Element> => "RptgSrc",
        /// Reported account.
        account: Account => "Acct",
        /// Related account.
        related_account: Option<Account> => "RltdAcct",
        /// Account interest blocks.
        interest: Vec<Element> => "Intrst",
        /// Balances in source order.
        balances: Vec<Balance> => "Bal",
        /// Bank-supplied totals, not recalculated on edits.
        summary: Option<Element> => "TxsSummry",
    }
}

sequence! {
    /// Reporting interval.
    struct Period {
        /// Start time.
        from: Timestamp => "FrDtTm",
        /// End time.
        to: Timestamp => "ToDtTm",
    }
}

sequence! {
    /// A cash account. Owner and servicer apply only to the report account.
    struct Account {
        /// Account identification choice.
        id: AccountId => "Id",
        /// Account classification.
        kind: Option<Element> => "Tp",
        /// Account currency, not necessarily every transaction's currency.
        currency: Option<Currency> => "Ccy",
        /// Account name.
        name: Option<String> => "Nm",
        /// Proxy identification.
        proxy: Option<Element> => "Prxy",
        /// Account owner.
        owner: Option<Party> => "Ownr",
        /// Account servicer.
        servicer: Option<Agent> => "Svcr",
    }
}

sequence! {
    /// Non-IBAN account identifier.
    struct OtherId {
        /// Identifier as supplied by the bank.
        id: String => "Id",
        /// Identification scheme.
        scheme: Option<Element> => "SchmeNm",
        /// Issuing entity.
        issuer: Option<String> => "Issr",
    }
}

sequence! {
    /// Balance type and optional subtype.
    struct BalanceType {
        /// Primary classification.
        code: BalanceCode => "CdOrPrtry",
        /// More specific classification.
        subtype: Option<BalanceCode> => "SubTp",
    }
}

sequence! {
    /// One balance for an account. Check `kind` and `date` before choosing a
    /// balance to display; a report can include several.
    struct Balance {
        /// Balance type and optional subtype.
        kind: BalanceType => "Tp",
        /// Credit lines included in the balance.
        credit_lines: Vec<Element> => "CdtLine",
        /// Balance magnitude.
        amount: Amount => "Amt",
        /// Credit or debit balance.
        direction: CreditDebit => "CdtDbtInd",
        /// Effective date or timestamp.
        date: DateChoice => "Dt",
        /// Availability details.
        availability: Vec<Element> => "Avlbty",
    }
}

sequence! {
    /// A movement on the reported account. Check `status` before including
    /// it in booked totals. `details` may be empty or describe many payments.
    struct Entry {
        /// Bank entry reference.
        reference: Option<String> => "NtryRef",
        /// Reported amount, not the sum of the transaction details.
        amount: Amount => "Amt",
        /// Direction on the reported account.
        direction: CreditDebit => "CdtDbtInd",
        /// Whether this reverses an earlier entry. Do not invert `direction` again.
        reversal: Option<bool> => "RvslInd",
        /// Booking status.
        status: Status => "Sts",
        /// When the bank recorded the entry, if supplied.
        booking_date: Option<DateChoice> => "BookgDt",
        /// When the amount takes effect for interest calculations.
        value_date: Option<DateChoice> => "ValDt",
        /// Account servicer's reference.
        servicer_reference: Option<String> => "AcctSvcrRef",
        /// Availability breakdown.
        availability: Vec<Element> => "Avlbty",
        /// Bank transaction classification.
        bank_code: BankCode => "BkTxCd",
        /// Commission waiver indicator.
        commission_waiver: Option<bool> => "ComssnWvrInd",
        /// Further message identification.
        information_indicator: Option<Element> => "AddtlInfInd",
        /// Amount and currency exchange details.
        amount_details: Option<AmountDetails> => "AmtDtls",
        /// Charges breakdown.
        charges: Option<Element> => "Chrgs",
        /// Technical channel.
        channel: Option<Element> => "TechInptChanl",
        /// Interest details.
        interest: Option<Element> => "Intrst",
        /// Card entry information.
        card: Option<Element> => "CardTx",
        /// Payment breakdown. The amounts here are part of the entry, not extra postings.
        details: Vec<Details> => "NtryDtls",
        /// Additional entry information.
        additional_info: Option<String> => "AddtlNtryInf",
    }
}

sequence! {
    /// Currency-specific amounts independent of the posted amount.
    #[derive(Default)]
    struct AmountDetails {
        /// Original instructed amount.
        instructed: Option<ExchangeAmount> => "InstdAmt",
        /// Transaction amount.
        transaction: Option<ExchangeAmount> => "TxAmt",
        /// Countervalue amount.
        countervalue: Option<ExchangeAmount> => "CntrValAmt",
        /// Announced posting amount.
        announced: Option<ExchangeAmount> => "AnncdPstngAmt",
        /// Additional bank-specific amounts.
        proprietary: Vec<Element> => "PrtryAmt",
    }
}

sequence! {
    /// Amount with optional currency exchange information.
    struct ExchangeAmount {
        /// Exact amount in its original currency.
        amount: Amount => "Amt",
        /// Exchange information including rates and quotation dates.
        exchange: Option<Element> => "CcyXchg",
    }
}

/// A bank transaction classification always contains at least one code.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BankCode {
    /// Only the ISO domain, family and sub-family.
    Domain(Domain),
    /// Only the bank's own code.
    Proprietary(ProprietaryCode),
    /// Both classifications for the same transaction.
    Both(Domain, ProprietaryCode),
}

impl BankCode {
    /// Returns the ISO classification, if supplied.
    pub fn domain(&self) -> Option<&Domain> {
        match self {
            Self::Domain(domain) | Self::Both(domain, _) => Some(domain),
            Self::Proprietary(_) => None,
        }
    }

    /// Returns the bank's own classification, if supplied.
    pub fn proprietary(&self) -> Option<&ProprietaryCode> {
        match self {
            Self::Proprietary(code) | Self::Both(_, code) => Some(code),
            Self::Domain(_) => None,
        }
    }
}

sequence! {
    /// ISO transaction domain.
    struct Domain {
        /// Domain code.
        code: String => "Cd",
        /// Family classification.
        family: Family => "Fmly",
    }
}

sequence! {
    /// ISO transaction family.
    struct Family {
        /// Family code.
        code: String => "Cd",
        /// Sub-family code.
        sub_family: String => "SubFmlyCd",
    }
}

sequence! {
    /// Bank-specific transaction classification.
    struct ProprietaryCode {
        /// Native code.
        code: String => "Cd",
        /// Code issuer.
        issuer: Option<String> => "Issr",
    }
}

sequence! {
    /// A group of payments contributing to an [`Entry`].
    #[derive(Default)]
    struct Details {
        /// Optional batch metadata.
        batch: Option<Batch> => "Btch",
        /// Underlying transactions in source order.
        transactions: Vec<Transaction> => "TxDtls",
    }
}

sequence! {
    /// Totals reported by the bank. The file may only include details for
    /// some payments, so `count` need not match the length of `transactions`.
    #[derive(Default)]
    struct Batch {
        /// Original message identifier.
        message_id: Option<String> => "MsgId",
        /// Payment information identifier.
        payment_info_id: Option<String> => "PmtInfId",
        /// Reported transaction count, up to 15 digits.
        count: Option<u64> => "NbOfTxs",
        /// Aggregate amount.
        total: Option<Amount> => "TtlAmt",
        /// Aggregate direction.
        direction: Option<CreditDebit> => "CdtDbtInd",
    }
}

sequence! {
    /// One payment within an entry. Look here for the parties, payment
    /// references and remittance information.
    #[derive(Default)]
    struct Transaction {
        /// Transaction identifiers.
        references: Option<References> => "Refs",
        /// Individual amount, possibly in another currency.
        amount: Option<Amount> => "Amt",
        /// Individual direction.
        direction: Option<CreditDebit> => "CdtDbtInd",
        /// Amount and currency exchange details.
        amount_details: Option<AmountDetails> => "AmtDtls",
        /// Availability details.
        availability: Vec<Element> => "Avlbty",
        /// Transaction classification.
        bank_code: Option<BankCode> => "BkTxCd",
        /// Transaction charges.
        charges: Option<Element> => "Chrgs",
        /// Transaction interest.
        interest: Option<Element> => "Intrst",
        /// Parties and their accounts.
        parties: Option<Parties> => "RltdPties",
        /// Related financial institutions.
        agents: Option<Element> => "RltdAgts",
        /// Local instrument code.
        local_instrument: Option<Element> => "LclInstrm",
        /// Payment purpose.
        purpose: Option<Element> => "Purp",
        /// Remittance locations.
        related_remittance: Vec<Element> => "RltdRmtInf",
        /// Remittance information.
        remittance: Option<Remittance> => "RmtInf",
        /// Related dates.
        dates: Option<Element> => "RltdDts",
        /// Related price.
        price: Option<Element> => "RltdPric",
        /// Related quantities.
        quantities: Vec<Element> => "RltdQties",
        /// Security identifier.
        instrument: Option<Element> => "FinInstrmId",
        /// Tax details.
        tax: Option<Element> => "Tax",
        /// Payment return details.
        return_info: Option<Element> => "RtrInf",
        /// Corporate action.
        corporate_action: Option<Element> => "CorpActn",
        /// Securities account.
        safekeeping_account: Option<Element> => "SfkpgAcct",
        /// Cash deposits.
        deposits: Vec<Element> => "CshDpst",
        /// Card details.
        card: Option<Element> => "CardTx",
        /// Additional transaction information.
        additional_info: Option<String> => "AddtlTxInf",
        /// Transaction-level extensions.
        supplementary: Vec<Supplementary> => "SplmtryData",
    }
}

sequence! {
    /// Identifiers for matching payments to other records. Keep them as
    /// text: leading zeros can be significant.
    #[derive(Default)]
    struct References {
        /// Message identifier.
        message_id: Option<String> => "MsgId",
        /// Servicer reference.
        servicer_reference: Option<String> => "AcctSvcrRef",
        /// Payment information identifier.
        payment_info_id: Option<String> => "PmtInfId",
        /// Instruction identifier.
        instruction_id: Option<String> => "InstrId",
        /// End-to-end identifier.
        end_to_end_id: Option<String> => "EndToEndId",
        /// Unique end-to-end transaction reference.
        uetr: Option<String> => "UETR",
        /// Transaction identifier.
        transaction_id: Option<String> => "TxId",
        /// Mandate identifier.
        mandate_id: Option<String> => "MndtId",
        /// Cheque number.
        cheque_number: Option<String> => "ChqNb",
        /// Clearing reference.
        clearing_reference: Option<String> => "ClrSysRef",
        /// Account owner's transaction identifier.
        owner_transaction_id: Option<String> => "AcctOwnrTxId",
        /// Servicer's transaction identifier.
        servicer_transaction_id: Option<String> => "AcctSvcrTxId",
        /// Market infrastructure reference.
        market_id: Option<String> => "MktInfrstrctrTxId",
        /// Processing identifier.
        processing_id: Option<String> => "PrcgId",
        /// Bank-specific references.
        proprietary: Vec<Element> => "Prtry",
    }
}

sequence! {
    /// Transaction party roles.
    #[derive(Default)]
    struct Parties {
        /// Initiating party.
        initiator: Option<PartyChoice> => "InitgPty",
        /// Debtor.
        debtor: Option<PartyChoice> => "Dbtr",
        /// Debtor's account.
        debtor_account: Option<Account> => "DbtrAcct",
        /// Ultimate debtor.
        ultimate_debtor: Option<PartyChoice> => "UltmtDbtr",
        /// Creditor.
        creditor: Option<PartyChoice> => "Cdtr",
        /// Creditor's account.
        creditor_account: Option<Account> => "CdtrAcct",
        /// Ultimate creditor.
        ultimate_creditor: Option<PartyChoice> => "UltmtCdtr",
        /// Trading party.
        trading_party: Option<PartyChoice> => "TradgPty",
        /// Additional bank-defined roles.
        proprietary: Vec<Element> => "Prtry",
    }
}

sequence! {
    /// Named party and identification details.
    #[derive(Default)]
    struct Party {
        /// Party name.
        name: Option<String> => "Nm",
        /// Postal address.
        address: Option<Element> => "PstlAdr",
        /// Organisation or private identification.
        identification: Option<Element> => "Id",
        /// Country of residence.
        country: Option<Country> => "CtryOfRes",
        /// Contact details.
        contact: Option<Element> => "CtctDtls",
    }
}

sequence! {
    /// Financial institution and optional branch.
    struct Agent {
        /// Bank details, including the BIC if supplied.
        institution: Institution => "FinInstnId",
        /// Branch identification.
        branch: Option<Element> => "BrnchId",
    }
}

sequence! {
    /// Financial institution identification.
    #[derive(Default)]
    struct Institution {
        /// Business identifier code.
        bic: Option<String> => "BICFI",
        /// Clearing system member.
        clearing_member: Option<Element> => "ClrSysMmbId",
        /// Legal entity identifier.
        lei: Option<String> => "LEI",
        /// Institution name.
        name: Option<String> => "Nm",
        /// Postal address.
        address: Option<Element> => "PstlAdr",
        /// Other institution identification.
        other: Option<Element> => "Othr",
    }
}

sequence! {
    /// Payment notes and invoice references. Check both fields: structured
    /// references may be present even when the free-text lines are empty.
    #[derive(Default)]
    struct Remittance {
        /// Individual free-text lines.
        unstructured: Vec<String> => "Ustrd",
        /// Structured documents and references.
        structured: Vec<StructuredRemittance> => "Strd",
    }
}

sequence! {
    /// Structured remittance with independently optional document details.
    #[derive(Default)]
    struct StructuredRemittance {
        /// Referred document identifiers, dates and line details.
        documents: Vec<Element> => "RfrdDocInf",
        /// Document amount breakdown.
        amounts: Option<Element> => "RfrdDocAmt",
        /// Creditor's payment reference.
        creditor_reference: Option<CreditorReference> => "CdtrRefInf",
        /// Invoice issuer.
        invoicer: Option<Party> => "Invcr",
        /// Invoice recipient.
        invoicee: Option<Party> => "Invcee",
        /// Tax remittance information.
        tax: Option<Element> => "TaxRmt",
        /// Garnishment remittance information.
        garnishment: Option<Element> => "GrnshmtRmt",
        /// Further remittance lines.
        additional_info: Vec<String> => "AddtlRmtInf",
    }
}

sequence! {
    /// Creditor reference and optional classification.
    #[derive(Default)]
    struct CreditorReference {
        /// Reference type and issuer.
        kind: Option<Element> => "Tp",
        /// Native reference.
        reference: Option<String> => "Ref",
    }
}

sequence! {
    /// Additional bank data, including namespaced payloads.
    struct Supplementary {
        /// Location to which the extra data applies.
        place: Option<String> => "PlcAndNm",
        /// Extension envelope and payload.
        envelope: Element => "Envlp",
    }
}

impl Header {
    /// Creates a group header without optional message metadata.
    pub fn new(message_id: String, created: Timestamp) -> Self {
        Self {
            message_id,
            created,
            recipient: None,
            pagination: None,
            original_query: None,
            additional_info: None,
        }
    }
}

impl Report {
    /// Creates a report for one account. Write it as [`Record::Report`] and
    /// close it with [`Record::EndReport`], even if it has no entries.
    pub fn new(id: String, account: Account) -> Self {
        Self {
            id,
            account,
            pagination: None,
            electronic_sequence: None,
            reporting_sequence: None,
            legal_sequence: None,
            created: None,
            period: None,
            copy_duplicate: None,
            source: None,
            related_account: None,
            interest: Vec::new(),
            balances: Vec::new(),
            summary: None,
        }
    }
}

impl Account {
    /// Identifies a cash account without inferring currency or ownership.
    pub fn new(id: AccountId) -> Self {
        Self {
            id,
            kind: None,
            currency: None,
            name: None,
            proxy: None,
            owner: None,
            servicer: None,
        }
    }
}

impl Entry {
    /// Creates an entry without dates or payment details. Use a nonnegative
    /// amount for both credits and debits.
    pub fn new(
        amount: Amount,
        direction: CreditDebit,
        status: Status,
        bank_code: BankCode,
    ) -> Self {
        Self {
            amount,
            direction,
            status,
            bank_code,
            reference: None,
            reversal: None,
            booking_date: None,
            value_date: None,
            servicer_reference: None,
            availability: Vec::new(),
            commission_waiver: None,
            information_indicator: None,
            amount_details: None,
            charges: None,
            channel: None,
            interest: None,
            card: None,
            details: Vec::new(),
            additional_info: None,
        }
    }
}
