//! Read and write customer direct debit initiations (`pain.008`).
//!
//! [`Reader`] reads the group header and then one [`Record`] per `PmtInf`,
//! including its transactions. Exhaust [`Reader::records`] to check the
//! document totals and closing tags. [`Writer`] checks the same constraints;
//! update declared counts and control sums when editing amounts or groups.
//!
//! ```
//! use buchfink::pain008::{Error, Reader, Writer};
//!
//! fn change_reference(input: &[u8]) -> Result<Vec<u8>, Error> {
//!     let mut reader = Reader::new(input)?;
//!     let mut writer = Writer::new(Vec::new(), reader.version(), reader.header())?;
//!     for group in reader.records() {
//!         let mut group = group?;
//!         group.payment_id = Some("Revised".into());
//!         writer.write_record(&group)?;
//!     }
//!     writer.finish()
//! }
//! ```
//!
//! This is an ordered, single-namespace profile, not an XSD validator. It
//! accepts abbreviated inventories without message or payment identifiers,
//! creation time, party details or debtor agent, including card transactions
//! without a mandate. Supply the fields required by the target scheme before
//! submitting a file. BIC tags must match the selected version.
//! Amounts are unsigned with up to 18 digits and
//! five fractional places. No currency conversion or rounding is performed.
//!
//! Additional data in [`Element`] fields is retained, not interpreted. This
//! includes transaction-level supplementary envelopes in the same namespace.
//! Message-level supplements, foreign namespaces and unknown fields in modeled
//! structures are unsupported. Rewriting preserves values, not XML spelling
//! or signatures. Protect the financial information in these values and their
//! debug output.
//!
//! See the [ISO 20022 message archive][iso], [German payment formats][dk]
//! and [Berlin Group SCC framework][scc].
//!
//! [iso]: https://www.iso20022.org/catalogue-messages/iso-20022-messages-archive
//! [dk]: https://www.ebics.de/de/datenformate
//! [scc]: https://berlin-group.org/standard/iso20022-sepa-card-clearing/

use std::{
    io::{Read, Write},
    str::FromStr,
};

use jiff::civil::Date;
use rust_decimal::Decimal;

use self::fields::{Value, choice};
use crate::{
    code::{Country, Currency},
    iso20022::{
        Element, MessageReader, MessageWriter, Timestamp, fields::sequence, totals::Progress,
    },
};

mod fields;
mod stream;

crate::iso20022::format_error!("pain.008");

/// The XML namespace and corresponding field vocabulary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Version {
    /// `pain.008.001.02`.
    V00102,
    /// `pain.008.001.08`.
    V00108,
    /// German `pain.008.002.02`.
    V00202,
    /// German `pain.008.003.02`.
    V00302,
    /// SEPA card clearing (`pain.008.002.04`).
    V00204,
}

impl Version {
    /// Returns the canonical `Document` namespace.
    pub const fn namespace(self) -> &'static str {
        match self {
            Self::V00102 => "urn:iso:std:iso:20022:tech:xsd:pain.008.001.02",
            Self::V00108 => "urn:iso:std:iso:20022:tech:xsd:pain.008.001.08",
            Self::V00202 => "urn:iso:std:iso:20022:tech:xsd:pain.008.002.02",
            Self::V00302 => "urn:iso:std:iso:20022:tech:xsd:pain.008.003.02",
            Self::V00204 => "urn:iso:std:iso:20022:tech:xsd:pain.008.002.04",
        }
    }

    /// Identifies the version 02 family, before the BIC tag changes.
    fn legacy(self) -> bool {
        matches!(self, Self::V00102 | Self::V00202 | Self::V00302)
    }
}

/// Namespace selection is exact; filenames and suffixes are not aliases.
const VERSIONS: [Version; 5] = [
    Version::V00102,
    Version::V00108,
    Version::V00202,
    Version::V00302,
    Version::V00204,
];

impl FromStr for Version {
    type Err = ();

    fn from_str(namespace: &str) -> Result<Self, Self::Err> {
        VERSIONS
            .into_iter()
            .find(|v| v.namespace() == namespace)
            .ok_or(())
    }
}

/// A reader positioned between payment groups, or at the end of the document.
pub struct Reader<R: Read> {
    /// Namespace-checked source.
    input: MessageReader<R>,
    /// Field vocabulary chosen by the document.
    version: Version,
    /// Message-wide information available before reading transactions.
    header: Header,
    /// Absent after the first error or end of input.
    progress: Option<Progress>,
}

/// A buffered writer for one message. Call [`Self::finish`] to close it.
#[must_use = "call finish to close the document and flush the sink"]
pub struct Writer<W: Write> {
    /// Destination with an open message envelope.
    output: MessageWriter<W>,
    /// Vocabulary for every payment group.
    version: Version,
    /// Totals committed to the destination.
    progress: Progress,
}

/// Declares a closed set of scalar ISO codes.
macro_rules! codes {
    ($(#[$meta:meta])* enum $type:ident {
        $($(#[$doc:meta])* $variant:ident => $text:literal,)*
    }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum $type {
            $($(#[$doc])* $variant,)*
        }

        impl Value for $type {
            fn decode(element: &Element, _: Version) -> fields::Result<Self> {
                match element.scalar()? {
                    $($text => Ok(Self::$variant),)*
                    _ => Err(concat!("unsupported ", stringify!($type), " code")),
                }
            }

            fn encode(&self, name: &str, _: Version) -> fields::Result<Element> {
                let code = match self { $(Self::$variant => $text,)* };
                Element::simple(name, code.into())
            }
        }
    };
}

codes! {
    /// Collection method (`PmtMtd`).
    enum Method {
        /// Direct debit.
        DirectDebit => "DD",
    }
}

codes! {
    /// Position in the sequence of collections on a mandate.
    enum Sequence {
        /// Initial collection.
        First => "FRST",
        /// Subsequent recurring collection.
        Recurring => "RCUR",
        /// Last collection.
        Final => "FNAL",
        /// Single non-recurring collection.
        OneOff => "OOFF",
        /// Second presentment.
        Representment => "RPRE",
    }
}

codes! {
    /// Party responsible for processing charges.
    enum ChargeBearer {
        /// All charges paid by debtor.
        Debtor => "DEBT",
        /// All charges paid by creditor.
        Creditor => "CRED",
        /// Charges shared between parties.
        Shared => "SHAR",
        /// Determined by service level.
        ServiceLevel => "SLEV",
    }
}

codes! {
    /// Requested processing priority.
    enum Priority {
        /// High priority.
        High => "HIGH",
        /// Normal processing.
        Normal => "NORM",
    }
}

choice! {
    /// An external code or a proprietary value, without conflating the two.
    enum Code {
        /// Value from the applicable external code list.
        Code(String) => "Cd",
        /// Value defined by the parties.
        Proprietary(String) => "Prtry",
    }
}

/// An instructed amount, in units of the stated currency.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Amount {
    /// Exact magnitude, retaining the supplied fractional scale.
    pub value: Decimal,
    /// Currency of the instruction.
    pub currency: Currency,
}

sequence! {
    /// Message-wide references, initiating party and expected totals.
    #[derive(Default)]
    struct Header {
        /// Identifier assigned by the initiating party.
        message_id: Option<String> => "MsgId",
        /// Creation time, preserving an absent UTC offset.
        created: Option<Timestamp> => "CreDtTm",
        /// Up to two authorisations.
        authorisations: Vec<Code> => "Authstn",
        /// Total number of individual transactions, not payment groups.
        transaction_count: u64 => "NbOfTxs",
        /// Sum of instructed magnitudes, irrespective of currencies.
        control_sum: Option<Decimal> => "CtrlSum",
        /// Party requesting collection.
        initiating_party: Option<Party> => "InitgPty",
        /// Intermediary forwarding the message.
        forwarding_agent: Option<Agent> => "FwdgAgt",
    }
}

sequence! {
    /// One payment information block and its ordered debit instructions.
    struct Record {
        /// Identifier for this group of collections.
        payment_id: Option<String> => "PmtInfId",
        /// Collection method.
        method: Method => "PmtMtd",
        /// Request a single booking for the batch.
        batch_booking: Option<bool> => "BtchBookg",
        /// Declared number of individual transactions in this group.
        transaction_count: Option<u64> => "NbOfTxs",
        /// Group control sum.
        control_sum: Option<Decimal> => "CtrlSum",
        /// Common processing instructions.
        payment_type: Option<PaymentType> => "PmtTpInf",
        /// Requested collection date.
        collection_date: Date => "ReqdColltnDt",
        /// Party collecting the funds.
        creditor: Option<Party> => "Cdtr",
        /// Account to credit.
        creditor_account: Account => "CdtrAcct",
        /// Institution servicing the creditor account.
        creditor_agent: Agent => "CdtrAgt",
        /// Account of the creditor agent.
        creditor_agent_account: Option<Account> => "CdtrAgtAcct",
        /// Ultimate recipient of the funds.
        ultimate_creditor: Option<Party> => "UltmtCdtr",
        /// Allocation of charges.
        charge_bearer: Option<ChargeBearer> => "ChrgBr",
        /// Account charged for processing.
        charges_account: Option<Account> => "ChrgsAcct",
        /// Institution servicing the charges account.
        charges_agent: Option<Agent> => "ChrgsAcctAgt",
        /// Creditor identification in the collection scheme.
        creditor_scheme: Option<Party> => "CdtrSchmeId",
        /// Nonempty debit instructions in document order.
        transactions: Vec<Transaction> => "DrctDbtTxInf",
    }
}

sequence! {
    /// Processing characteristics set on a group or transaction.
    #[derive(Default)]
    struct PaymentType {
        /// Requested priority.
        priority: Option<Priority> => "InstrPrty",
        /// Applicable service levels.
        service_levels: Vec<Code> => "SvcLvl",
        /// Collection instrument, such as `CORE`, `COR1`, `B2B` or `CARD`.
        instrument: Option<Code> => "LclInstrm",
        /// Position in the mandate sequence.
        sequence: Option<Sequence> => "SeqTp",
        /// High-level category of the payment.
        category_purpose: Option<Code> => "CtgyPurp",
    }
}

sequence! {
    /// One debit against a debtor, including any mandate and remittance data.
    struct Transaction {
        /// Transaction identifiers.
        payment_id: Option<PaymentId> => "PmtId",
        /// Transaction-specific processing instructions.
        payment_type: Option<PaymentType> => "PmtTpInf",
        /// Amount to collect.
        amount: Amount => "InstdAmt",
        /// Allocation of transaction charges.
        charge_bearer: Option<ChargeBearer> => "ChrgBr",
        /// Mandate and creditor details.
        debit: Option<DirectDebit> => "DrctDbtTx",
        /// Ultimate recipient.
        ultimate_creditor: Option<Party> => "UltmtCdtr",
        /// Institution servicing the debtor account.
        debtor_agent: Option<Agent> => "DbtrAgt",
        /// Account of the debtor agent.
        debtor_agent_account: Option<Account> => "DbtrAgtAcct",
        /// Party being debited.
        debtor: Option<Party> => "Dbtr",
        /// Account to debit.
        debtor_account: Option<Account> => "DbtrAcct",
        /// Party ultimately liable.
        ultimate_debtor: Option<Party> => "UltmtDbtr",
        /// Further instruction to the creditor agent.
        creditor_agent_instruction: Option<String> => "InstrForCdtrAgt",
        /// Economic purpose of the transaction.
        purpose: Option<Code> => "Purp",
        /// Reports for regulatory authorities.
        regulatory_reporting: Vec<Element> => "RgltryRptg",
        /// Tax information.
        tax: Option<Element> => "Tax",
        /// References to remittance information delivered separately.
        related_remittance: Vec<Element> => "RltdRmtInf",
        /// Reconciliation information.
        remittance: Option<Remittance> => "RmtInf",
        /// Additional transaction data, including card details.
        supplementary_data: Vec<SupplementaryData> => "SplmtryData",
    }
}

sequence! {
    /// References assigned to one transaction.
    struct PaymentId {
        /// Point-to-point reference.
        instruction_id: Option<String> => "InstrId",
        /// Reference carried through the payment chain.
        end_to_end_id: String => "EndToEndId",
        /// Unique end-to-end transaction reference.
        uetr: Option<String> => "UETR",
    }
}

sequence! {
    /// Transaction-level mandate, creditor and advance notification.
    #[derive(Default)]
    struct DirectDebit {
        /// Mandate authorising this collection.
        mandate: Option<Mandate> => "MndtRltdInf",
        /// Creditor identification specific to this transaction.
        creditor_scheme: Option<Party> => "CdtrSchmeId",
        /// Advance notification reference.
        notification_id: Option<String> => "PreNtfctnId",
        /// Date of advance notification.
        notification_date: Option<Date> => "PreNtfctnDt",
    }
}

sequence! {
    /// Details of the authority to collect, as reported by the creditor.
    #[derive(Default)]
    struct Mandate {
        /// Mandate reference.
        id: Option<String> => "MndtId",
        /// Date of signature.
        signed: Option<Date> => "DtOfSgntr",
        /// Indicates a change to the original mandate.
        amended: Option<bool> => "AmdmntInd",
        /// Original details when amending a mandate.
        amendment: Option<Box<Amendment>> => "AmdmntInfDtls",
        /// Electronic signature or signature reference.
        electronic_signature: Option<String> => "ElctrncSgntr",
        /// First permitted collection.
        first_collection: Option<Date> => "FrstColltnDt",
        /// Final permitted collection.
        final_collection: Option<Date> => "FnlColltnDt",
        /// Collection frequency.
        frequency: Option<Element> => "Frqcy",
        /// Reason for setting up the mandate.
        reason: Option<Code> => "Rsn",
        /// Two-digit tracking window, including leading zeroes.
        tracking_days: Option<String> => "TrckgDays",
    }
}

sequence! {
    /// Original mandate data supplied with an amendment.
    #[derive(Default)]
    struct Amendment {
        /// Previous mandate reference.
        mandate_id: Option<String> => "OrgnlMndtId",
        /// Previous creditor scheme identification.
        creditor_scheme: Option<Party> => "OrgnlCdtrSchmeId",
        /// Previous creditor institution.
        creditor_agent: Option<Agent> => "OrgnlCdtrAgt",
        /// Previous creditor institution account.
        creditor_agent_account: Option<Account> => "OrgnlCdtrAgtAcct",
        /// Previous debtor.
        debtor: Option<Party> => "OrgnlDbtr",
        /// Previous debtor account or change code.
        debtor_account: Option<Account> => "OrgnlDbtrAcct",
        /// Previous debtor institution or change code.
        debtor_agent: Option<Agent> => "OrgnlDbtrAgt",
        /// Previous debtor institution account.
        debtor_agent_account: Option<Account> => "OrgnlDbtrAgtAcct",
        /// Previous final collection date.
        final_collection: Option<Date> => "OrgnlFnlColltnDt",
        /// Previous frequency.
        frequency: Option<Element> => "OrgnlFrqcy",
        /// Previous setup reason.
        reason: Option<Code> => "OrgnlRsn",
        /// Previous tracking window.
        tracking_days: Option<String> => "OrgnlTrckgDays",
    }
}

sequence! {
    /// Remittance information in source order within each category.
    #[derive(Default)]
    struct Remittance {
        /// Free-form reconciliation text.
        unstructured: Vec<String> => "Ustrd",
        /// Structured invoices, creditor references and related information.
        structured: Vec<Element> => "Strd",
    }
}

sequence! {
    /// Transaction extension with an opaque payload.
    struct SupplementaryData {
        /// Location of the information being supplemented.
        place_and_name: Option<String> => "PlcAndNm",
        /// Envelope containing exactly one additional field.
        envelope: Element => "Envlp",
    }
}

sequence! {
    /// Party to a collection or holder of a scheme identifier.
    #[derive(Default)]
    struct Party {
        /// Name as supplied.
        name: Option<String> => "Nm",
        /// Postal address.
        address: Option<Element> => "PstlAdr",
        /// Identification of an organisation or individual.
        identification: Option<PartyId> => "Id",
        /// Country of residence.
        country: Option<Country> => "CtryOfRes",
        /// Contact details.
        contact: Option<Element> => "CtctDtls",
    }
}

choice! {
    /// Identification branch of a party or scheme participant.
    enum PartyId {
        /// Organisation identifiers.
        Organisation(Organisation) => "OrgId",
        /// Private identifiers, also used for SEPA creditor identifiers.
        Private(PrivateId) => "PrvtId",
    }
}

sequence! {
    /// Organisation references.
    #[derive(Default)]
    struct Organisation {
        /// Business identifier code.
        bic: Option<String> => "AnyBIC",
        /// Legal entity identifier.
        lei: Option<String> => "LEI",
        /// Other scheme-specific references.
        other: Vec<OtherId> => "Othr",
    }
}

sequence! {
    /// Private identification or SEPA creditor scheme data.
    #[derive(Default)]
    struct PrivateId {
        /// Birth details.
        birth: Option<Element> => "DtAndPlcOfBirth",
        /// Other scheme-specific references.
        other: Vec<OtherId> => "Othr",
    }
}

sequence! {
    /// An identifier in a named or implied scheme.
    struct OtherId {
        /// Identifier assigned by the issuer.
        id: String => "Id",
        /// Identification scheme.
        scheme: Option<Code> => "SchmeNm",
        /// Issuing entity.
        issuer: Option<String> => "Issr",
    }
}

sequence! {
    /// A cash account and optional descriptive information.
    struct Account {
        /// Account identifier.
        id: AccountId => "Id",
        /// Type of account.
        account_type: Option<Code> => "Tp",
        /// Account currency.
        currency: Option<Currency> => "Ccy",
        /// Account name.
        name: Option<String> => "Nm",
        /// Alternative addressing information.
        proxy: Option<Element> => "Prxy",
    }
}

choice! {
    /// An unambiguous account identifier.
    enum AccountId {
        /// IBAN, checked for syntax but not checksum.
        Iban(String) => "IBAN",
        /// Account reference in another scheme.
        Other(OtherId) => "Othr",
    }
}

sequence! {
    /// Financial institution and optional branch.
    #[derive(Default)]
    struct Agent {
        /// Servicing institution.
        institution: Institution => "FinInstnId",
        /// Branch details.
        branch: Option<Element> => "BrnchId",
    }
}

sequence! {
    /// Identification of a financial institution.
    #[derive(Default)]
    struct Institution {
        /// Business identifier code, `BIC` in version 02, otherwise `BICFI`.
        bic: Option<String> => "BICFI",
        /// Clearing system member identification.
        clearing_member: Option<Element> => "ClrSysMmbId",
        /// Legal entity identifier.
        lei: Option<String> => "LEI",
        /// Name of the institution.
        name: Option<String> => "Nm",
        /// Postal address.
        address: Option<Element> => "PstlAdr",
        /// Other identification, including `NOTPROVIDED` when used.
        other: Option<OtherId> => "Othr",
    }
}
