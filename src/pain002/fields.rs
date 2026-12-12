//! Ordered fields, choices and profile-specific restrictions for status reports.

use std::iter::Peekable;

use jiff::civil::Date;
use rust_decimal::Decimal;

use super::{AccountId, Amount, Execution, Method, PaymentAmount, ReasonCode, Summary, Version};
use crate::{
    code::Currency,
    iso20022::{Element, Timestamp, decimal, time::calendar_date},
};

crate::iso20022::fields::payment_fields!();

impl Field for Summary {
    fn read<'a>(
        children: &mut Peekable<impl Iterator<Item = &'a Element>>,
        name: &str,
        version: Version,
    ) -> Result<Self> {
        Ok(Self {
            transaction_count: Field::read(children, "OrgnlNbOfTxs", version)?,
            control_sum: Field::read(children, "OrgnlCtrlSum", version)?,
            status: Field::read(children, name, version)?,
            reasons: Field::read(children, "StsRsnInf", version)?,
            by_status: Field::read(children, "NbOfTxsPerSts", version)?,
        })
    }

    fn append(&self, parent: &mut Element, name: &str, version: Version) -> Result<()> {
        self.transaction_count
            .append(parent, "OrgnlNbOfTxs", version)?;
        self.control_sum.append(parent, "OrgnlCtrlSum", version)?;
        self.status.append(parent, name, version)?;
        self.reasons.append(parent, "StsRsnInf", version)?;
        self.by_status.append(parent, "NbOfTxsPerSts", version)
    }
}

/// Defines the Rust model and both directions from the same field order.
macro_rules! sequence {
    ($(#[$meta:meta])* struct $type:ident {
        $($(#[$doc:meta])* $field:ident: $ty:ty => $name:literal,)*
    }) => {
        $(#[$meta])*
        #[derive(Clone, Eq, PartialEq)]
        pub struct $type {
            $($(#[$doc])* pub $field: $ty,)*
        }

        impl Value for $type {
            fn decode(field: &Element, version: Version) -> fields::Result<Self> {
                field.check_container()?;
                fields::profile(field, version)?;
                let mut children = field.children().peekable();
                let value = Self {
                    $($field: Field::read(&mut children, $name, version)?,)*
                };
                if children.next().is_some() {
                    return Err("unexpected, duplicate or out-of-order status report field");
                }
                Ok(value)
            }

            fn encode(&self, name: &str, version: Version) -> fields::Result<Element> {
                let mut field = Element::new(name);
                $(self.$field.append(&mut field, $name, version)?;)*
                fields::profile(&field, version)?;
                fields::required_for_output(&field, version)?;
                Ok(field)
            }
        }
    };
}

pub(super) use sequence;

/// Checks differences in the modeled sequences between the three schemas.
pub(super) fn profile(field: &Element, version: Version) -> Result<()> {
    if version == Version::V10 {
        return Ok(());
    }
    for child in field.children() {
        let name = child.name();
        if matches!(name, "OrgnlUETR" | "TrckrData" | "Prxy" | "Purp") {
            return Err("field requires a newer report version");
        }
        if version == Version::GermanV03 {
            let allowed = match field.name() {
                "GrpHdr" => matches!(name, "MsgId" | "CreDtTm"),
                "OrgnlGrpInfAndSts" | "OrgnlPmtInfAndSts" => {
                    !matches!(name, "OrgnlCreDtTm" | "NbOfTxsPerSts")
                }
                "StsRsnInf" => name != "AddtlInf",
                "TxInfAndSts" => !matches!(
                    name,
                    "ChrgsInf" | "AccptncDtTm" | "AcctSvcrRef" | "ClrSysRef"
                ),
                "OrgnlTxRef" => !matches!(
                    name,
                    "IntrBkSttlmAmt"
                        | "IntrBkSttlmDt"
                        | "ReqdColltnDt"
                        | "ReqdExctnDt"
                        | "SttlmInf"
                        | "DbtrAgtAcct"
                        | "CdtrAgtAcct"
                ),
                "DbtrAcct" | "CdtrAcct" => matches!(name, "Id" | "Ccy"),
                _ => true,
            };
            if !allowed {
                return Err("field outside German status report profile");
            }
        }
    }
    Ok(())
}

/// Do not generate abbreviated bank reports or invent missing identifiers.
pub(super) fn required_for_output(field: &Element, version: Version) -> Result<()> {
    match field.name() {
        "OrgnlGrpInfAndSts" => field.required("OrgnlMsgNmId")?,
        "OrgnlPmtInfAndSts" => field.required("OrgnlPmtInfId")?,
        "TxInfAndSts" if version == Version::GermanV03 => field.required("OrgnlTxRef")?,
        _ => return Ok(()),
    };
    Ok(())
}

/// Ancillary fields must not hide another report, status or account choice.
fn ancillary(parent: &Element, account_id: bool) -> Result<()> {
    for child in parent.children() {
        match child.name() {
            "Document" | "CstmrPmtStsRpt" | "GrpHdr" | "OrgnlGrpInfAndSts"
            | "OrgnlPmtInfAndSts" | "OrgnlMsgId" | "OrgnlMsgNmId" | "OrgnlCreDtTm" | "GrpSts"
            | "OrgnlPmtInfId" | "PmtInfSts" | "TxInfAndSts" | "StsId" | "OrgnlEndToEndId"
            | "OrgnlInstrId" | "OrgnlUETR" | "TxSts" | "OrgnlTxRef" | "CdtrAcct"
            | "NbOfTxsPerSts" | "OrgnlNbOfTxs" | "OrgnlCtrlSum" | "DtldSts" | "DtldNbOfTxs"
            | "DtldCtrlSum" | "StsRsnInf" | "AddtlInf" | "SplmtryData" | "Envlp" => {
                return Err("misplaced status report field");
            }
            "IBAN" if !account_id => return Err("misplaced account identifier"),
            "IBAN" => {
                choice(parent)?.scalar()?;
            }
            "Id" => {
                let account = matches!(
                    parent.name(),
                    "OrgnlCdtrAgtAcct"
                        | "OrgnlDbtrAcct"
                        | "OrgnlDbtrAgtAcct"
                        | "SttlmAcct"
                        | "InstgRmbrsmntAgtAcct"
                        | "InstdRmbrsmntAgtAcct"
                        | "ThrdRmbrsmntAgtAcct"
                );
                ancillary(child, account)?;
            }
            _ => ancillary(child, false)?,
        }
    }
    Ok(())
}

impl Value for Element {
    fn decode(field: &Element, _: Version) -> Result<Self> {
        field.check_container()?;
        ancillary(field, false)?;
        Ok(field.clone())
    }

    fn encode(&self, name: &str, version: Version) -> Result<Element> {
        if self.name() != name {
            return Err("misplaced retained field");
        }
        Self::decode(self, version)
    }
}

/// Checks scalar lengths and closed status vocabularies without trimming.
fn text(name: &str, value: &str, version: Version) -> Result<()> {
    let max = match name {
        "AddtlInf" => 105,
        "Nm" => 70,
        "OrgnlUETR" if crate::iso20022::fields::uetr(value) => 36,
        "OrgnlUETR" => return Err("invalid unique transaction reference"),
        "IBAN" if !crate::iso20022::fields::iban(value) => return Err("invalid IBAN syntax"),
        "GrpSts" | "PmtInfSts" | "TxSts" | "DtldSts" => {
            let valid = match version {
                Version::V10 => true,
                Version::GermanV03 => value == "RJCT",
                Version::V03 => {
                    matches!(
                        value,
                        "ACTC" | "RJCT" | "PDNG" | "ACCP" | "ACSP" | "ACSC" | "ACWC"
                    ) || matches!(name, "GrpSts" | "PmtInfSts") && matches!(value, "RCVD" | "PART")
                }
            };
            if !valid {
                return Err("unsupported status code for schema");
            }
            4
        }
        "Cd" => 4,
        _ => 35,
    };
    if value.trim().is_empty() || value.chars().count() > max {
        return Err("blank or overlong status report text");
    }
    Ok(())
}

impl Value for String {
    fn decode(field: &Element, version: Version) -> Result<Self> {
        let value = field.scalar()?;
        text(field.name(), value, version)?;
        Ok(value.into())
    }

    fn encode(&self, name: &str, version: Version) -> Result<Element> {
        text(name, self, version)?;
        Element::simple(name, self.clone())
    }
}

impl Value for u64 {
    fn decode(field: &Element, _: Version) -> Result<Self> {
        let value = field.scalar()?;
        if value.len() > 15 || !value.bytes().all(|b| b.is_ascii_digit()) {
            return Err("invalid transaction count");
        }
        value.parse().map_err(|_| "invalid transaction count")
    }

    fn encode(&self, name: &str, _: Version) -> Result<Element> {
        if *self >= 1_000_000_000_000_000 {
            return Err("transaction count exceeds 15 digits");
        }
        Element::simple(name, self.to_string())
    }
}

/// Checks decimal facets without rounding or stripping significant digits.
fn precision(value: Decimal, scale: u32) -> Result<()> {
    let normalized = value.normalize();
    if value.is_sign_negative()
        || normalized.scale() > scale
        || normalized.mantissa() >= 1_000_000_000_000_000_000
    {
        return Err("decimal outside status report range");
    }
    Ok(())
}

impl Value for Decimal {
    fn decode(field: &Element, _: Version) -> Result<Self> {
        let value = decimal(field.scalar()?)?;
        precision(value, 17)?;
        Ok(value)
    }

    fn encode(&self, name: &str, _: Version) -> Result<Element> {
        precision(*self, 17)?;
        Element::simple(name, self.to_string())
    }
}

impl Value for Currency {
    fn decode(field: &Element, _: Version) -> Result<Self> {
        field.scalar()?.parse()
    }

    fn encode(&self, name: &str, _: Version) -> Result<Element> {
        Element::simple(name, self.to_string())
    }
}

impl Value for Timestamp {
    fn decode(field: &Element, _: Version) -> Result<Self> {
        field.scalar()?.parse()
    }

    fn encode(&self, name: &str, _: Version) -> Result<Element> {
        self.validate()?;
        Element::simple(name, self.to_string())
    }
}

impl Value for Date {
    fn decode(field: &Element, _: Version) -> Result<Self> {
        calendar_date(field.scalar()?)
    }

    fn encode(&self, name: &str, _: Version) -> Result<Element> {
        if self.year() < 1 {
            return Err("invalid calendar year");
        }
        Element::simple(name, self.to_string())
    }
}

/// Requires exactly one alternative without attributes or mixed content.
fn choice(field: &Element) -> Result<&Element> {
    field.check_container()?;
    let mut children = field.children();
    match (children.next(), children.next()) {
        (Some(child), None) => Ok(child),
        _ => Err("expected one choice alternative"),
    }
}

/// Wraps an encoded alternative in its enclosing field.
fn wrap(name: &str, child: Element) -> Element {
    let mut field = Element::new(name);
    field.push(child);
    field
}

impl Value for Method {
    fn decode(field: &Element, version: Version) -> Result<Self> {
        match field.scalar()? {
            "TRF" => Ok(Self::Transfer),
            "DD" => Ok(Self::DirectDebit),
            "TRA" if version != Version::GermanV03 => Ok(Self::TransferWithAdvice),
            "CHK" if version != Version::GermanV03 => Ok(Self::Cheque),
            _ => Err("unsupported original payment method"),
        }
    }

    fn encode(&self, name: &str, version: Version) -> Result<Element> {
        let code = match self {
            Self::Transfer => "TRF",
            Self::DirectDebit => "DD",
            Self::TransferWithAdvice if version != Version::GermanV03 => "TRA",
            Self::Cheque if version != Version::GermanV03 => "CHK",
            _ => return Err("unsupported original payment method"),
        };
        Element::simple(name, code.into())
    }
}

impl Value for Execution {
    fn decode(field: &Element, version: Version) -> Result<Self> {
        if version != Version::V10 {
            return Date::decode(field, version).map(Self::Date);
        }
        let child = choice(field)?;
        match child.name() {
            "Dt" => Date::decode(child, version).map(Self::Date),
            "DtTm" => Timestamp::decode(child, version).map(Self::DateTime),
            _ => Err("invalid execution date choice"),
        }
    }

    fn encode(&self, name: &str, version: Version) -> Result<Element> {
        match (self, version) {
            (Self::Date(date), Version::V10) => Ok(wrap(name, date.encode("Dt", version)?)),
            (Self::Date(date), _) => date.encode(name, version),
            (Self::DateTime(time), Version::V10) => Ok(wrap(name, time.encode("DtTm", version)?)),
            _ => Err("execution time requires a newer report version"),
        }
    }
}

impl Value for ReasonCode {
    fn decode(field: &Element, version: Version) -> Result<Self> {
        let child = choice(field)?;
        match child.name() {
            "Cd" => String::decode(child, version).map(Self::Code),
            "Prtry" if version != Version::GermanV03 => {
                String::decode(child, version).map(Self::Proprietary)
            }
            _ => Err("invalid status reason choice"),
        }
    }

    fn encode(&self, name: &str, version: Version) -> Result<Element> {
        let child = match self {
            Self::Code(code) => code.encode("Cd", version)?,
            Self::Proprietary(code) if version != Version::GermanV03 => {
                code.encode("Prtry", version)?
            }
            _ => return Err("unsupported proprietary status reason"),
        };
        Ok(wrap(name, child))
    }
}

impl Value for AccountId {
    fn decode(field: &Element, version: Version) -> Result<Self> {
        let child = choice(field)?;
        match child.name() {
            "IBAN" => String::decode(child, version).map(Self::Iban),
            "Othr" if version != Version::GermanV03 => {
                child.required("Id")?.scalar()?;
                Element::decode(child, version).map(Self::Other)
            }
            _ => Err("invalid account identification choice"),
        }
    }

    fn encode(&self, name: &str, version: Version) -> Result<Element> {
        let child = match self {
            Self::Iban(iban) => iban.encode("IBAN", version)?,
            Self::Other(other) if version != Version::GermanV03 => {
                other.required("Id")?.scalar()?;
                other.encode("Othr", version)?
            }
            _ => return Err("unsupported account identifier"),
        };
        Ok(wrap(name, child))
    }
}

impl Amount {
    /// Applies currency and range restrictions in both directions.
    fn validate(&self, version: Version) -> Result<()> {
        if version == Version::GermanV03 {
            if self.currency != Currency::EUR
                || self.value < Decimal::new(1, 2)
                || self.value > Decimal::new(99_999_999_999, 2)
            {
                return Err("amount outside German status report profile");
            }
            precision(self.value, 2)
        } else {
            precision(self.value, 5)
        }
    }
}

impl Value for Amount {
    fn decode(field: &Element, version: Version) -> Result<Self> {
        field.check_attributes(1)?;
        let amount = Self {
            value: decimal(field.text().ok_or("expected monetary value")?)?,
            currency: field.attribute("Ccy").ok_or("missing currency")?.parse()?,
        };
        amount.validate(version)?;
        Ok(amount)
    }

    fn encode(&self, name: &str, version: Version) -> Result<Element> {
        self.validate(version)?;
        let mut field = Element::simple(name, self.value.to_string())?;
        field.set_currency(self.currency.as_str());
        Ok(field)
    }
}

impl Value for PaymentAmount {
    fn decode(field: &Element, version: Version) -> Result<Self> {
        let child = choice(field)?;
        match child.name() {
            "InstdAmt" => Amount::decode(child, version).map(Self::Instructed),
            "EqvtAmt" if version != Version::GermanV03 => {
                child.check_container()?;
                let mut fields = child.children().peekable();
                let amount = Field::read(&mut fields, "Amt", version)?;
                let transfer_currency = Field::read(&mut fields, "CcyOfTrf", version)?;
                if fields.next().is_some() {
                    return Err("unexpected equivalent amount field");
                }
                Ok(Self::Equivalent {
                    amount,
                    transfer_currency,
                })
            }
            _ => Err("invalid amount choice"),
        }
    }

    fn encode(&self, name: &str, version: Version) -> Result<Element> {
        let child = match self {
            Self::Instructed(amount) => amount.encode("InstdAmt", version)?,
            Self::Equivalent {
                amount,
                transfer_currency,
            } if version != Version::GermanV03 => {
                let mut field = Element::new("EqvtAmt");
                amount.append(&mut field, "Amt", version)?;
                transfer_currency.append(&mut field, "CcyOfTrf", version)?;
                field
            }
            _ => return Err("unsupported equivalent amount"),
        };
        Ok(wrap(name, child))
    }
}
