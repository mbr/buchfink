//! ISO 20022 `camt.052.001.08` bank-to-customer account reports.
//!
//! One reader or writer handles one XML `Document`, not a FinTS transport
//! stream. The group header is followed by one or more reports. Each report
//! streams as [`Record::Report`], zero or more [`Record::Entry`] records and
//! [`Record::EndReport`]. Message supplementary data comes last. Read to EOF
//! to check the closing elements and detect trailing data. Memory use depends
//! on the header, report metadata and largest individual entry (including
//! its batches), not on the number of entries or reports.
//!
//! This is a profile for intraday reports, not an XSD validator. It checks
//! the envelope, modeled sequences and choices, dates, currency syntax and
//! nonnegative amounts (18 digits, at most five fractional places). It does
//! not check external code lists, account checksums, totals, all text limits
//! or business rules. Less common fields are retained as [`Element`] trees;
//! unexpected fields in modeled sequences fail rather than disappearing.
//! Numeric counts and sequence numbers lose leading zeros. Identifiers keep
//! their spelling. Prefixes, comments and formatting can change. DTDs,
//! processing instructions, schema locations and external entity references
//! are rejected. Only `SplmtryData/Envlp` accepts foreign namespaces.
//! Dates are `YYYY-MM-DD`; timestamps include seconds and optionally up to
//! nine fractional digits and a `Z` or minute offset. No time zone is inferred.
//!
//! See the ISO [message definition], [MDR, section 2] and [schema archive]
//! (Bank-to-Customer Cash Management V08).
//!
//! [message definition]: https://www.iso20022.org/standardsrepository/type/camt.052.001.08
//! [MDR, section 2]: https://www.iso20022.org/sites/default/files/documents/messages/mdr_part_2/ISO20022_MDRPart2_BankToCustomerCashManagement_2018_2019_v1_0.pdf
//! [schema archive]: https://www.iso20022.org/catalogue-messages/iso-20022-messages-archive?page=1
//!
//! ```
//! use buchfink::camt::{Reader, Record, Status, Writer};
//!
//! # fn main() -> Result<(), buchfink::camt::Error> {
//! let input = br#"<Document xmlns="urn:iso:std:iso:20022:tech:xsd:camt.052.001.08">
//!   <BkToCstmrAcctRpt>
//!     <GrpHdr><MsgId>M</MsgId><CreDtTm>2025-03-01T10:00:00Z</CreDtTm></GrpHdr>
//!     <Rpt><Id>R</Id><Acct><Id><Othr><Id>A</Id></Othr></Id></Acct>
//!       <Ntry><Amt Ccy="EUR">2.10</Amt><CdtDbtInd>CRDT</CdtDbtInd>
//!         <Sts><Cd>PDNG</Cd></Sts><BkTxCd><Prtry><Cd>X</Cd></Prtry></BkTxCd>
//!       </Ntry>
//!     </Rpt>
//!   </BkToCstmrAcctRpt>
//! </Document>"#;
//! let mut reader = Reader::new(&input[..])?;
//! let mut writer = Writer::new(Vec::new(), reader.header())?;
//! for record in reader.records() {
//!     let mut record = record?;
//!     if let Record::Entry(entry) = &mut record {
//!         assert!(entry.status == Status::Pending);
//!         entry.additional_info = Some("A & B".into());
//!     }
//!     writer.write_record(&record)?;
//! }
//! let xml = writer.finish()?;
//! # Ok(())
//! # }
//! ```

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

/// The only supported document namespace.
pub const NAMESPACE: &str = "urn:iso:std:iso:20022:tech:xsd:camt.052.001.08";

/// Codec failure. Record numbers start at one; zero denotes the header.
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

/// Streams owned records after parsing the group header.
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

/// Writes one document, validating each record before buffering it.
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

/// One unit of streaming, in document order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Record {
    /// Opens a report, including balances and summary fields.
    Report(Box<Report>),
    /// One posting, not one row per underlying transaction.
    Entry(Box<Entry>),
    /// Closes the report with its optional `AddtlRptInf`.
    EndReport(Option<String>),
    /// One message-level `SplmtryData` block.
    Supplementary(Supplementary),
}

/// A local civil timestamp with the supplied offset, if any.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Timestamp {
    /// Wall-clock time as reported, without a UTC date shift.
    pub local: DateTime,
    /// Numeric UTC offset, including zero for `Z`.
    pub offset: Option<Offset>,
}

/// ISO date or date-time choice.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DateChoice {
    /// Calendar day without time.
    Date(Date),
    /// Local time with optional UTC offset.
    DateTime(Timestamp),
}

/// Magnitude and currency, independent of direction and reversal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Amount {
    /// Exact nonnegative amount.
    pub value: Decimal,
    /// Three uppercase ASCII letters.
    pub currency: Currency,
}

/// Account-relative movement.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CreditDebit {
    /// `CRDT`.
    Credit,
    /// `DBIT`.
    Debit,
}

/// Entry status, preserving the external versus proprietary choice.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Status {
    /// `BOOK`.
    Booked,
    /// `PDNG`.
    Pending,
    /// `INFO`.
    Information,
    /// Another external status code.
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
    /// International bank account number.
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
    /// Copy of an original report (`COPY`).
    Copy,
    /// Duplicate of the original report (`DUPL`).
    Duplicate,
    /// Duplicate of a copy (`CODU`).
    CopyDuplicate,
}

sequence! {
    /// Message or report page information (`Pagination1`).
    struct Pagination {
        /// Page number, up to five decimal digits.
        number: u64 => "PgNb",
        /// Whether this is the last page.
        last: bool => "LastPgInd",
    }
}

sequence! {
    /// Common group header (`GrpHdr`).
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
    /// Account report metadata preceding the first entry.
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
    /// Account balance at a particular date or time.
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
    /// A report entry (`Ntry`), including non-booked items.
    struct Entry {
        /// Bank entry reference.
        reference: Option<String> => "NtryRef",
        /// Reported amount, not the sum of the transaction details.
        amount: Amount => "Amt",
        /// Direction on the reported account.
        direction: CreditDebit => "CdtDbtInd",
        /// Whether this reverses a previous movement.
        reversal: Option<bool> => "RvslInd",
        /// Booking status.
        status: Status => "Sts",
        /// Booking date or timestamp, when available.
        booking_date: Option<DateChoice> => "BookgDt",
        /// Value date or timestamp, when available.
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
        /// Independent batch and transaction groups.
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
    /// One entry details group (`NtryDtls`).
    #[derive(Default)]
    struct Details {
        /// Optional batch metadata.
        batch: Option<Batch> => "Btch",
        /// Underlying transactions in source order.
        transactions: Vec<Transaction> => "TxDtls",
    }
}

sequence! {
    /// Batch metadata independent of the included transaction details.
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
    /// One transaction underlying an entry (`TxDtls`).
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
    /// Transaction references, not interpreted as numbers.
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
        /// Institution identification, including any `BICFI`.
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
    /// Remittance fields, without merging or trimming lines.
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
    /// Starts a report without optional metadata or balances.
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
    /// Creates an entry containing only the required fields.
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
