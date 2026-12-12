//! Read and write customer payment status reports (`pain.002`).
//!
//! [`Header`] covers both the reporting message and the original group.
//! Each [`Record`] is one original payment group, not one transaction. A
//! group-only report has no records. Drain [`Reader::records`] to validate
//! the entire document, including the closing tags and end of input.
//!
//! ```
//! use buchfink::pain002::{Error, Reader, Writer};
//!
//! fn copy_report(xml: &[u8]) -> Result<Vec<u8>, Error> {
//!     let mut reader = Reader::new(xml)?;
//!     let mut writer = Writer::new(Vec::new(), reader.version(), reader.header())?;
//!     for group in reader.records() {
//!         writer.write_record(&group?)?;
//!     }
//!     writer.finish()
//! }
//! ```
//!
//! The reader accepts abbreviated reports without `GrpHdr`, `OrgnlMsgNmId`
//! or `OrgnlPmtInfId`. Supply those fields before writing. Status codes are
//! reported verbatim; neither counts nor outcomes are inferred or reconciled.
//! The codec checks modeled sequences and choices but is not an XSD validator.
//! It retains ancillary details such as parties and remittance information as
//! [`Element`]s for same-version editing. Supplementary data and `AddtlInf`
//! outside status reasons are unsupported. The German profile accepts only
//! rejection statuses and requires `OrgnlTxRef` on output for each transaction.
//! Re-encoding preserves values, not XML spelling or signatures.
//!
//! See the [ISO 20022 message archive](https://www.iso20022.org/iso-20022-message-definitions-archive)
//! and [German banking specifications](https://www.ebics.de/de/datenformate).

use std::{
    io::{Read, Write},
    str::FromStr,
};

use jiff::civil::Date;
use rust_decimal::Decimal;

use self::fields::{Field, Value, sequence};
use crate::{
    code::Currency,
    iso20022::{Element, MessageReader, MessageWriter, Timestamp},
};

mod fields;

crate::iso20022::format_error!("pain.002");

/// The message inside `Document` in all supported versions.
const MESSAGE: &str = "CstmrPmtStsRpt";

/// XML namespaces accepted at the document root.
const NAMESPACES: &[&str] = &[
    Version::V03.namespace(),
    Version::GermanV03.namespace(),
    Version::V10.namespace(),
];

/// Payment status report schema selected by the document namespace.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Version {
    /// ISO `pain.002.001.03`.
    V03,
    /// German SEPA `pain.002.003.03`.
    GermanV03,
    /// ISO `pain.002.001.10`.
    V10,
}

impl Version {
    /// Returns the full namespace URI.
    pub const fn namespace(self) -> &'static str {
        match self {
            Self::V03 => "urn:iso:std:iso:20022:tech:xsd:pain.002.001.03",
            Self::GermanV03 => "urn:iso:std:iso:20022:tech:xsd:pain.002.003.03",
            Self::V10 => "urn:iso:std:iso:20022:tech:xsd:pain.002.001.10",
        }
    }
}

impl FromStr for Version {
    type Err = ();

    fn from_str(namespace: &str) -> Result<Self, Self::Err> {
        [Self::V03, Self::GermanV03, Self::V10]
            .into_iter()
            .find(|version| version.namespace() == namespace)
            .ok_or(())
    }
}

/// Message identification and aggregate status, preceding all payment groups.
#[derive(Clone, Eq, PartialEq)]
pub struct Header {
    /// Identification of the report itself, absent in abbreviated reports.
    pub report: Option<Report>,
    /// Identification and status of the message being reported on.
    pub original: Original,
}

sequence! {
    /// The reporting party's `GrpHdr`.
    struct Report {
        /// Identifier assigned to the report.
        message_id: String => "MsgId",
        /// Time the report was created.
        created: Timestamp => "CreDtTm",
        /// Initiator details.
        initiating_party: Option<Element> => "InitgPty",
        /// Forwarding institution.
        forwarding_agent: Option<Element> => "FwdgAgt",
        /// Debtor's institution.
        debtor_agent: Option<Element> => "DbtrAgt",
        /// Creditor's institution.
        creditor_agent: Option<Element> => "CdtrAgt",
    }
}

sequence! {
    /// The original message's `OrgnlGrpInfAndSts`.
    #[derive(Default)]
    struct Original {
        /// Identifier of the original message.
        message_id: String => "OrgnlMsgId",
        /// Original message definition, e.g. `pain.001.001.09`.
        message_name: Option<String> => "OrgnlMsgNmId",
        /// Creation time echoed from the original message.
        created: Option<Timestamp> => "OrgnlCreDtTm",
        /// Reported totals and outcome for the whole message.
        summary: Summary => "GrpSts",
    }
}

sequence! {
    /// One `OrgnlPmtInfAndSts`, possibly without individual outcomes.
    #[derive(Default)]
    struct Record {
        /// Original payment information identifier.
        payment_id: Option<String> => "OrgnlPmtInfId",
        /// Reported totals and outcome for this payment group.
        summary: Summary => "PmtInfSts",
        /// Transaction details in report order.
        transactions: Vec<Transaction> => "TxInfAndSts",
    }
}

/// Aggregate status at message or payment-group level.
#[derive(Clone, Default, Eq, PartialEq)]
pub struct Summary {
    /// Transaction count in the original submission.
    pub transaction_count: Option<u64>,
    /// Original control sum, without an implied currency.
    pub control_sum: Option<Decimal>,
    /// Explicit aggregate status, if given.
    pub status: Option<String>,
    /// Explanations in source order.
    pub reasons: Vec<Reason>,
    /// Breakdown as supplied, including zero counts and repeated codes.
    pub by_status: Vec<StatusCount>,
}

sequence! {
    /// One entry in a status distribution.
    struct StatusCount {
        /// Number of transactions with this status.
        count: u64 => "DtldNbOfTxs",
        /// Transaction status code.
        status: String => "DtldSts",
        /// Control sum for this status only.
        control_sum: Option<Decimal> => "DtldCtrlSum",
    }
}

sequence! {
    /// Reason information attached to one specific status level.
    #[derive(Default)]
    struct Reason {
        /// Party originating the reason.
        originator: Option<Element> => "Orgtr",
        /// Machine-readable explanation.
        code: Option<ReasonCode> => "Rsn",
        /// Free text, with line boundaries preserved.
        additional_information: Vec<String> => "AddtlInf",
    }
}

/// Distinguishes an external status reason code from a proprietary one.
#[derive(Clone, Eq, PartialEq)]
pub enum ReasonCode {
    /// External code list value.
    Code(String),
    /// Originator-defined value.
    Proprietary(String),
}

sequence! {
    /// Status, reasons and references for one original transaction.
    #[derive(Default)]
    struct Transaction {
        /// Identifier assigned to this status.
        status_id: Option<String> => "StsId",
        /// Original instruction identifier.
        instruction_id: Option<String> => "OrgnlInstrId",
        /// Original end-to-end identifier.
        end_to_end_id: Option<String> => "OrgnlEndToEndId",
        /// Original unique end-to-end transaction reference.
        uetr: Option<String> => "OrgnlUETR",
        /// Transaction status, independent of aggregate statuses.
        status: Option<String> => "TxSts",
        /// Transaction-specific explanations.
        reasons: Vec<Reason> => "StsRsnInf",
        /// Charges and their agents.
        charges: Vec<Element> => "ChrgsInf",
        /// Transaction tracking information.
        tracker: Option<Element> => "TrckrData",
        /// Time of acceptance by the servicing institution.
        accepted: Option<Timestamp> => "AccptncDtTm",
        /// Reference assigned by the account servicer.
        account_servicer_reference: Option<String> => "AcctSvcrRef",
        /// Reference assigned by the clearing system.
        clearing_system_reference: Option<String> => "ClrSysRef",
        /// Echoed details of the original transaction.
        original: Option<Box<Reference>> => "OrgnlTxRef",
    }
}

sequence! {
    /// Original payment details supplied by the reporting institution.
    #[derive(Default)]
    struct Reference {
        /// Amount settled between institutions.
        settlement_amount: Option<Amount> => "IntrBkSttlmAmt",
        /// Amount in the original instruction.
        amount: Option<PaymentAmount> => "Amt",
        /// Interbank settlement date.
        settlement_date: Option<Date> => "IntrBkSttlmDt",
        /// Collection date for direct debits.
        collection_date: Option<Date> => "ReqdColltnDt",
        /// Requested date or date and time in its original schema.
        execution_date: Option<Execution> => "ReqdExctnDt",
        /// Creditor scheme identifier.
        creditor_scheme: Option<Element> => "CdtrSchmeId",
        /// Settlement instructions.
        settlement: Option<Element> => "SttlmInf",
        /// Payment type information.
        payment_type: Option<Element> => "PmtTpInf",
        /// Payment method code.
        method: Option<Method> => "PmtMtd",
        /// Direct debit mandate information.
        mandate: Option<Element> => "MndtRltdInf",
        /// Structured or unstructured remittance information.
        remittance: Option<Element> => "RmtInf",
        /// Party ultimately owing the funds.
        ultimate_debtor: Option<Element> => "UltmtDbtr",
        /// Debtor party information.
        debtor: Option<Element> => "Dbtr",
        /// Debited account.
        debtor_account: Option<Account> => "DbtrAcct",
        /// Debtor's institution.
        debtor_agent: Option<Element> => "DbtrAgt",
        /// Account held by the debtor's institution.
        debtor_agent_account: Option<Account> => "DbtrAgtAcct",
        /// Creditor's institution.
        creditor_agent: Option<Element> => "CdtrAgt",
        /// Account held by the creditor's institution.
        creditor_agent_account: Option<Account> => "CdtrAgtAcct",
        /// Creditor party information.
        creditor: Option<Element> => "Cdtr",
        /// Credited account.
        creditor_account: Option<Account> => "CdtrAcct",
        /// Party ultimately entitled to the funds.
        ultimate_creditor: Option<Element> => "UltmtCdtr",
        /// Purpose of the payment.
        purpose: Option<Element> => "Purp",
    }
}

/// Payment method echoed in the original transaction reference.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Method {
    /// Credit transfer (`TRF`).
    Transfer,
    /// Direct debit (`DD`).
    DirectDebit,
    /// Transfer with advice (`TRA`).
    TransferWithAdvice,
    /// Cheque (`CHK`).
    Cheque,
}

/// Requested execution date or exact time in the original transfer.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Execution {
    /// Calendar day.
    Date(Date),
    /// Time of execution in [`Version::V10`].
    DateTime(Timestamp),
}

/// A nonnegative monetary value with its explicit currency.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Amount {
    /// Decimal amount without rounding.
    pub value: Decimal,
    /// Currency of this amount.
    pub currency: Currency,
}

/// The original payment's amount choice.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum PaymentAmount {
    /// Instructed amount.
    Instructed(Amount),
    /// Amount expressed in another currency.
    Equivalent {
        /// Equivalent value and denomination.
        amount: Amount,
        /// Currency to be transferred.
        transfer_currency: Currency,
    },
}

sequence! {
    /// One original account, distinct from any other party's account.
    struct Account {
        /// Account identification choice.
        id: AccountId => "Id",
        /// Type of account.
        kind: Option<Element> => "Tp",
        /// Currency in which the account is held.
        currency: Option<Currency> => "Ccy",
        /// Name of the account.
        name: Option<String> => "Nm",
        /// Proxy identification.
        proxy: Option<Element> => "Prxy",
    }
}

/// The exclusive alternatives for an original account identifier.
#[derive(Clone, Eq, PartialEq)]
pub enum AccountId {
    /// International bank account number.
    Iban(String),
    /// Another account identifier, with its scheme and issuer if supplied.
    Other(Element),
}

/// A streaming report reader retaining only the header between records.
pub struct Reader<R: Read> {
    /// Message parser at the next payment group.
    input: MessageReader<R>,
    /// Schema selected at the document root.
    version: Version,
    /// Both report-level fields.
    header: Header,
    /// Next one-based record, absent after failure or end of input.
    next: Option<usize>,
}

impl<R: Read> Reader<R> {
    /// Reads the envelope and original group information.
    pub fn new(reader: R) -> Result<Self, Error> {
        let mut input = MessageReader::new(reader, NAMESPACES, MESSAGE)?;
        let invalid = |reason| Error::Invalid { record: 0, reason };
        let version = input
            .namespace()
            .parse()
            .map_err(|()| invalid("unknown namespace"))?;
        let mut field = input.next_field(0)?;
        let report = if let Some(header) = field.as_ref().filter(|f| f.name() == "GrpHdr") {
            let report = Report::decode(header, version).map_err(invalid)?;
            field = input.next_field(0)?;
            Some(report)
        } else {
            None
        };
        let group = field
            .filter(|f| f.name() == "OrgnlGrpInfAndSts")
            .ok_or_else(|| invalid("expected original group information"))?;
        let original = Original::decode(&group, version).map_err(invalid)?;
        Ok(Self {
            input,
            version,
            header: Header { report, original },
            next: Some(1),
        })
    }

    /// Returns the schema declared by the document.
    pub fn version(&self) -> Version {
        self.version
    }

    /// Returns the report and original group information.
    pub fn header(&self) -> &Header {
        &self.header
    }

    /// Resumes at the next payment group. Errors and EOF are terminal.
    pub fn records(&mut self) -> impl Iterator<Item = Result<Record, Error>> {
        std::iter::from_fn(|| {
            let record = self.next.take()?;
            let field = match self.input.next_field(record) {
                Ok(field) => field?,
                Err(error) => return Some(Err(error.into())),
            };
            if field.name() != "OrgnlPmtInfAndSts" {
                return Some(Err(Error::Invalid {
                    record,
                    reason: "expected original payment group",
                }));
            }
            let result = Record::decode(&field, self.version)
                .map_err(|reason| Error::Invalid { record, reason });
            if result.is_ok() {
                self.next = Some(record + 1);
            }
            Some(result)
        })
    }
}

/// Writes one payment group at a time. Call [`Self::finish`] even when the
/// report only contains group-level information.
#[must_use = "call finish to close the document and flush the sink"]
pub struct Writer<W: Write> {
    /// Open report envelope.
    output: MessageWriter<W>,
    /// Schema for all records.
    version: Version,
    /// Next one-based record number.
    next: usize,
}

impl<W: Write> Writer<W> {
    /// Validates both header fields before opening the document.
    pub fn new(sink: W, version: Version, header: &Header) -> Result<Self, Error> {
        let invalid = |reason| Error::Invalid { record: 0, reason };
        let report = header
            .report
            .as_ref()
            .ok_or_else(|| invalid("missing group header"))?;
        let fields = [
            report.encode("GrpHdr", version).map_err(invalid)?,
            header
                .original
                .encode("OrgnlGrpInfAndSts", version)
                .map_err(invalid)?,
        ];
        let output = MessageWriter::new(sink, version.namespace(), MESSAGE, &fields)?;
        Ok(Self {
            output,
            version,
            next: 1,
        })
    }

    /// Validates and appends a complete payment group.
    pub fn write_record(&mut self, group: &Record) -> Result<(), Error> {
        let record = self.next;
        let field = group
            .encode("OrgnlPmtInfAndSts", self.version)
            .map_err(|reason| Error::Invalid { record, reason })?;
        self.output.write(record, &field)?;
        self.next += 1;
        Ok(())
    }

    /// Closes the message and flushes the sink.
    pub fn finish(self) -> Result<W, Error> {
        Ok(self.output.finish(self.next)?)
    }
}
