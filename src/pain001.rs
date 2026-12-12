//! Read and write customer credit transfer initiations:
//! [pain.001.001.03](https://www.iso20022.org/standardsrepository/type/pain.001.001.03)
//! and [pain.001.001.09](https://www.iso20022.org/standardsrepository/type/pain.001.001.09).
//!
//! Each [`Record`] is a payment group with one debtor and one or more
//! [`Transaction`]s. Exhaust [`Reader::records`] to check the document trailer.
//! Keep the original bytes if you need an exact copy. The writer preserves
//! identifiers and [additional fields](Element), not XML formatting.
//!
//! ```
//! use std::io::{Read, Write};
//! use buchfink::pain001::{Error, Reader, Writer};
//!
//! fn request_batch_booking(source: impl Read, sink: impl Write) -> Result<(), Error> {
//!     let mut reader = Reader::new(source)?;
//!     let mut writer = Writer::new(sink, reader.version(), reader.header())?;
//!     for group in reader.records() {
//!         let mut group = group?;
//!         group.batch_booking = Some(true);
//!         writer.write_record(&group)?;
//!     }
//!     writer.finish()?;
//!     Ok(())
//! }
//! ```
//!
//! This profile supports instructed amounts, not equivalent amounts or
//! supplementary data. Use the original version when carrying opaque fields
//! through an edit. The codec checks modeled structure, not every XSD facet,
//! account checksums, external code lists or bank rules. Readers and writers
//! verify declared counts and control sums. Update them when editing payments.

use std::{
    io::{Read, Write},
    str::FromStr,
};

use jiff::civil::Date;
use rust_decimal::Decimal;

use self::fields::Value;
use crate::{
    code::{Country, Currency},
    iso20022::{
        Element, MessageReader, MessageWriter, Timestamp, fields::sequence, totals::Progress,
    },
};

mod fields;
mod stream;

crate::iso20022::format_error!("pain.001");

/// The XML namespace selects the layout of dates and bank identifiers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Version {
    /// `pain.001.001.03`, with a scalar date and `BIC`.
    V03,
    /// `pain.001.001.09`, with a date choice and `BICFI`.
    V09,
}

impl Version {
    /// Returns the full message namespace.
    pub const fn namespace(self) -> &'static str {
        match self {
            Self::V03 => "urn:iso:std:iso:20022:tech:xsd:pain.001.001.03",
            Self::V09 => "urn:iso:std:iso:20022:tech:xsd:pain.001.001.09",
        }
    }
}

impl FromStr for Version {
    type Err = ();

    fn from_str(namespace: &str) -> Result<Self, Self::Err> {
        [Self::V03, Self::V09]
            .into_iter()
            .find(|v| v.namespace() == namespace)
            .ok_or(())
    }
}

/// A document reader that buffers one payment group at a time.
pub struct Reader<R: Read> {
    /// Open message envelope.
    input: MessageReader<R>,
    /// Layout selected by the document root.
    version: Version,
    /// Group header common to all the payments.
    header: Header,
    /// Running totals, absent after failure or end of document.
    progress: Option<Progress>,
}

/// A document writer. Call [`Self::finish`] after the last group.
#[must_use = "call finish to close the document and flush the sink"]
pub struct Writer<W: Write> {
    /// Open message envelope.
    output: MessageWriter<W>,
    /// Layout selected when opening the document.
    version: Version,
    /// Totals committed to the destination.
    progress: Progress,
}

/// Requested execution day or time, without time zone conversion.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Execution {
    /// Calendar day.
    Date(Date),
    /// Exact time, available only in [`Version::V09`].
    DateTime(Timestamp),
}

/// Method of moving the funds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Method {
    /// Credit transfer (`TRF`).
    Transfer,
    /// Transfer with advice (`TRA`).
    TransferWithAdvice,
    /// Cheque (`CHK`).
    Cheque,
}

/// Requested processing priority.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Priority {
    /// Normal processing.
    Normal,
    /// Priority processing.
    High,
}

/// Responsibility for transaction charges.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChargeBearer {
    /// All charges paid by debtor.
    Debtor,
    /// All charges paid by creditor.
    Creditor,
    /// Charges shared by both parties.
    Shared,
    /// Charges follow the service level agreement.
    ServiceLevel,
}

/// A standard code or a bank-specific alternative.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Code {
    /// Value from an external code list.
    Standard(String),
    /// Proprietary value, not interchangeable with a standard code.
    Proprietary(String),
}

/// Amount instructed by the originator, without conversion or rounding.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Amount {
    /// Nonnegative value with up to 18 digits and five decimal places.
    pub value: Decimal,
    /// Currency of this payment, not necessarily the account currency.
    pub currency: Currency,
}

sequence! {
    /// Data common to all payment groups.
    struct Header {
        /// Sender's reference for the whole message.
        message_id: String => "MsgId",
        /// Message creation time.
        created: Timestamp => "CreDtTm",
        /// Authorization information supplied by the originator.
        authorizations: Vec<Element> => "Authstn",
        /// Declared number of transactions across all payment groups.
        transaction_count: u64 => "NbOfTxs",
        /// Declared total across all payment groups.
        control_sum: Option<Decimal> => "CtrlSum",
        /// Party initiating the payment.
        initiating_party: Party => "InitgPty",
        /// Institution forwarding the instructions.
        forwarding_agent: Option<Agent> => "FwdgAgt",
    }
}

sequence! {
    /// One payment information group (`PmtInf`).
    struct Record {
        /// Reference for this payment group.
        payment_id: String => "PmtInfId",
        /// Requested method of payment.
        method: Method => "PmtMtd",
        /// Request to book the group as one entry.
        batch_booking: Option<bool> => "BtchBookg",
        /// Declared count for this group only.
        transaction_count: Option<u64> => "NbOfTxs",
        /// Declared total for this group only.
        control_sum: Option<Decimal> => "CtrlSum",
        /// Payment characteristics requested for the group.
        payment_type: Option<PaymentType> => "PmtTpInf",
        /// Requested execution day or time.
        execution: Execution => "ReqdExctnDt",
        /// Pooling adjustment date.
        pooling_date: Option<Date> => "PoolgAdjstmntDt",
        /// Party paying the funds.
        debtor: Party => "Dbtr",
        /// Account to debit.
        debtor_account: Account => "DbtrAcct",
        /// Institution servicing the debtor's account.
        debtor_agent: Agent => "DbtrAgt",
        /// Account of the debtor's agent.
        debtor_agent_account: Option<Account> => "DbtrAgtAcct",
        /// Instructions to the debtor's agent.
        debtor_agent_instruction: Option<String> => "InstrForDbtrAgt",
        /// Party on whose behalf payment is made.
        ultimate_debtor: Option<Party> => "UltmtDbtr",
        /// Allocation of charges.
        charge_bearer: Option<ChargeBearer> => "ChrgBr",
        /// Account for charges.
        charges_account: Option<Account> => "ChrgsAcct",
        /// Institution servicing the charges account.
        charges_agent: Option<Agent> => "ChrgsAcctAgt",
        /// Individual transfer instructions, in document order.
        transactions: Vec<Transaction> => "CdtTrfTxInf",
    }
}

sequence! {
    /// One transfer instruction within a [`Record`].
    struct Transaction {
        "PmtId" {
            /// Reference for the instructed party.
            instruction_id: Option<String> => "InstrId",
            /// Originator's reference carried through to the beneficiary.
            end_to_end_id: String => "EndToEndId",
            /// Unique end-to-end transaction reference in [`Version::V09`].
            uetr: Option<String> => "UETR",
        }
        /// Characteristics requested for this transaction alone.
        payment_type: Option<PaymentType> => "PmtTpInf",
        /// Instructed amount.
        amount: Amount => "Amt",
        /// Exchange rate information.
        exchange_rate: Option<Element> => "XchgRateInf",
        /// Allocation of charges for this transaction.
        charge_bearer: Option<ChargeBearer> => "ChrgBr",
        /// Cheque instructions.
        cheque: Option<Element> => "ChqInstr",
        /// Party on whose behalf payment is made.
        ultimate_debtor: Option<Party> => "UltmtDbtr",
        /// First intermediary institution.
        intermediary_1: Option<Element> => "IntrmyAgt1",
        /// Account of the first intermediary.
        intermediary_account_1: Option<Element> => "IntrmyAgt1Acct",
        /// Second intermediary institution.
        intermediary_2: Option<Element> => "IntrmyAgt2",
        /// Account of the second intermediary.
        intermediary_account_2: Option<Element> => "IntrmyAgt2Acct",
        /// Third intermediary institution.
        intermediary_3: Option<Element> => "IntrmyAgt3",
        /// Account of the third intermediary.
        intermediary_account_3: Option<Element> => "IntrmyAgt3Acct",
        /// Institution servicing the creditor's account.
        creditor_agent: Option<Agent> => "CdtrAgt",
        /// Account of the creditor's agent.
        creditor_agent_account: Option<Account> => "CdtrAgtAcct",
        /// Beneficiary of this payment.
        creditor: Option<Party> => "Cdtr",
        /// Account to credit.
        creditor_account: Option<Account> => "CdtrAcct",
        /// Ultimate beneficiary.
        ultimate_creditor: Option<Party> => "UltmtCdtr",
        /// Instructions to the creditor's agent.
        creditor_agent_instructions: Vec<Element> => "InstrForCdtrAgt",
        /// Instructions to the debtor's agent.
        debtor_agent_instruction: Option<String> => "InstrForDbtrAgt",
        /// Purpose classification, distinct from remittance text.
        purpose: Option<Code> => "Purp",
        /// Regulatory reporting details.
        regulatory_reporting: Vec<Element> => "RgltryRptg",
        /// Tax details.
        tax: Option<Element> => "Tax",
        /// Locations of related remittance data.
        related_remittance: Vec<Element> => "RltdRmtInf",
        /// Remittance information for the creditor.
        remittance: Option<Remittance> => "RmtInf",
    }
}

impl Transaction {
    /// Creates a transfer instruction with its required reference and amount.
    pub fn new(end_to_end_id: impl Into<String>, amount: Amount) -> Self {
        Self {
            instruction_id: None,
            end_to_end_id: end_to_end_id.into(),
            uetr: None,
            payment_type: None,
            amount,
            exchange_rate: None,
            charge_bearer: None,
            cheque: None,
            ultimate_debtor: None,
            intermediary_1: None,
            intermediary_account_1: None,
            intermediary_2: None,
            intermediary_account_2: None,
            intermediary_3: None,
            intermediary_account_3: None,
            creditor_agent: None,
            creditor_agent_account: None,
            creditor: None,
            creditor_account: None,
            ultimate_creditor: None,
            creditor_agent_instructions: Vec::new(),
            debtor_agent_instruction: None,
            purpose: None,
            regulatory_reporting: Vec::new(),
            tax: None,
            related_remittance: Vec::new(),
            remittance: None,
        }
    }
}

sequence! {
    /// Payment classification at group or transaction level.
    #[derive(Default)]
    struct PaymentType {
        /// Instruction priority (`NORM` or `HIGH`).
        priority: Option<Priority> => "InstrPrty",
        /// Requested service levels. Version 03 permits at most one.
        service_levels: Vec<Code> => "SvcLvl",
        /// Clearing instrument.
        local_instrument: Option<Code> => "LclInstrm",
        /// High-level classification of the payment.
        category_purpose: Option<Code> => "CtgyPurp",
    }
}

sequence! {
    /// A customer, company or other non-bank party.
    #[derive(Default)]
    struct Party {
        /// Name as provided, without trimming.
        name: Option<String> => "Nm",
        /// Postal address.
        address: Option<Element> => "PstlAdr",
        /// Organization or personal identification.
        identification: Option<Element> => "Id",
        /// Country of residence.
        residence: Option<Country> => "CtryOfRes",
        /// Contact information.
        contact: Option<Element> => "CtctDtls",
    }
}

sequence! {
    /// Financial institution and optional branch.
    #[derive(Default)]
    struct Agent {
        "FinInstnId" {
            /// Business identifier code, written as `BIC` or `BICFI`.
            bic: Option<String> => "BIC",
            /// Clearing system member identifier.
            clearing_member: Option<Element> => "ClrSysMmbId",
            /// Legal entity identifier.
            lei: Option<String> => "LEI",
            /// Institution name.
            name: Option<String> => "Nm",
            /// Postal address.
            address: Option<Element> => "PstlAdr",
            /// Alternative institution identifier.
            other: Option<Element> => "Othr",
        }
        /// Branch identification.
        branch: Option<Element> => "BrnchId",
    }
}

/// Account identification, without interpreting a local identifier as an IBAN.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AccountId {
    /// International bank account number.
    Iban(String),
    /// Identification under another scheme.
    Other(OtherAccount),
}

sequence! {
    /// Non-IBAN account identifier and optional scheme details.
    struct OtherAccount {
        /// Identifier assigned under this scheme.
        id: String => "Id",
        /// Identification scheme.
        scheme: Option<Code> => "SchmeNm",
        /// Issuer of the identifier.
        issuer: Option<String> => "Issr",
    }
}

sequence! {
    /// A cash account and its optional attributes.
    struct Account {
        /// Account identifier.
        id: AccountId => "Id",
        /// Account classification.
        kind: Option<Code> => "Tp",
        /// Account denomination.
        currency: Option<Currency> => "Ccy",
        /// Account name.
        name: Option<String> => "Nm",
        /// Proxy account identification in [`Version::V09`].
        proxy: Option<Element> => "Prxy",
    }
}

impl Account {
    /// Creates an account identified by an IBAN alone.
    pub fn from_iban(iban: impl Into<String>) -> Self {
        Self {
            id: AccountId::Iban(iban.into()),
            kind: None,
            currency: None,
            name: None,
            proxy: None,
        }
    }

    /// Returns the unmodified IBAN, if this account uses one.
    pub fn iban(&self) -> Option<&str> {
        match &self.id {
            AccountId::Iban(iban) => Some(iban),
            AccountId::Other(_) => None,
        }
    }
}

sequence! {
    /// Remittance text and structured references supplied to the creditor.
    #[derive(Default)]
    struct Remittance {
        /// Unstructured lines in original order.
        unstructured: Vec<String> => "Ustrd",
        /// Structured blocks retained when editing the lines.
        structured: Vec<Element> => "Strd",
    }
}
