//! Ordered fields, choices and version-sensitive scalar encodings.

use std::iter::Peekable;

use jiff::civil::Date;
use rust_decimal::Decimal;

use super::{
    AccountId, Amount, ChargeBearer, Code, Execution, Method, OtherAccount, Priority, Version,
};
use crate::{
    code::{Country, Currency},
    iso20022::{Element, Timestamp, decimal, time::calendar_date},
};

crate::iso20022::fields::payment_fields!();

/// Resolves the institution identifier name in the selected layout.
pub(super) fn tag(name: &str, version: Version) -> &str {
    match (version, name) {
        (Version::V09, "BIC") => "BICFI",
        _ => name,
    }
}

/// Enforces constraints beyond the cardinalities in the Rust field types.
pub(super) fn check_sequence(field: &Element, version: Version) -> Result<()> {
    field.check_container()?;
    let count = |name| field.children().filter(|x| x.name() == name).count();
    match field.name() {
        "GrpHdr" if count("Authstn") > 2 => Err("too many authorizations"),
        "PmtInf" if count("CdtTrfTxInf") == 0 => Err("missing credit transfer transaction"),
        "PmtInf" if version == Version::V03 && count("InstrForDbtrAgt") != 0 => {
            Err("group instruction requires version 09")
        }
        "PmtTpInf" if version == Version::V03 && count("SvcLvl") > 1 => {
            Err("multiple service levels require version 09")
        }
        "CdtTrfTxInf" if count("RgltryRptg") > 10 || count("RltdRmtInf") > 10 => {
            Err("too many reporting or remittance fields")
        }
        "DbtrAcct" | "CdtrAcct" | "DbtrAgtAcct" | "CdtrAgtAcct" | "ChrgsAcct" => {
            if version == Version::V03 && count("Prxy") > 0 {
                return Err("account proxy requires version 09");
            }
            if let Some(name) = field.optional("Nm")?
                && name.scalar()?.chars().count() > 70
            {
                return Err("account name exceeds 70 characters");
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Prevents payment framing and references from hiding inside retained data.
fn check_retained(field: &Element) -> Result<()> {
    if matches!(
        field.name(),
        "Document"
            | "CstmrCdtTrfInitn"
            | "GrpHdr"
            | "PmtInf"
            | "CdtTrfTxInf"
            | "PmtId"
            | "EndToEndId"
            | "InstrId"
            | "MsgId"
            | "PmtInfId"
            | "Envlp"
            | "SplmtryData"
    ) {
        return Err("misplaced payment field or unsupported extension");
    }
    field.children().try_for_each(check_retained)
}

impl Value for Element {
    fn decode(field: &Element, _: Version) -> Result<Self> {
        field.check_container()?;
        check_retained(field)?;
        Ok(field.clone())
    }

    fn encode(&self, name: &str, version: Version) -> Result<Element> {
        if self.name() != name {
            return Err("misplaced retained field");
        }
        Self::decode(self, version)
    }
}

/// Accepts exactly one alternative without mixed content.
fn choice(field: &Element) -> Result<&Element> {
    field.check_container()?;
    let mut children = field.children();
    match (children.next(), children.next()) {
        (Some(child), None) => Ok(child),
        _ => Err("expected one choice"),
    }
}

/// Wraps an alternative in its choice element.
fn wrap(name: &str, child: Element) -> Element {
    let mut field = Element::new(name);
    field.push(child);
    field
}

/// Validates the institution identifier against its layout's BIC pattern.
fn valid_bic(bytes: &[u8], version: Version) -> bool {
    matches!(bytes.len(), 8 | 11)
        && bytes
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        && bytes[4..6].iter().all(u8::is_ascii_uppercase)
        && (version == Version::V09
            || (bytes[..4].iter().all(u8::is_ascii_uppercase)
                && !matches!(bytes[6], b'0' | b'1')
                && bytes[7] != b'O'))
}

/// Applies the same text limits to input and output without trimming values.
fn check_text(name: &str, value: &str, version: Version) -> Result<()> {
    let limit = match name {
        "UETR" | "LEI" if version == Version::V03 => return Err("identifier requires version 09"),
        "UETR" if !crate::iso20022::fields::uetr(value) => return Err("invalid UETR"),
        "UETR" => 36,
        "LEI" if !crate::iso20022::fields::lei(value) => {
            return Err("invalid legal entity identifier");
        }
        "Id" => 34,
        "Nm" | "Ustrd" | "InstrForDbtrAgt" => 140,
        "BIC" | "BICFI" if !valid_bic(value.as_bytes(), version) => {
            return Err("invalid institution identifier");
        }
        "IBAN" if !crate::iso20022::fields::iban(value) => return Err("invalid IBAN syntax"),
        _ => 35,
    };
    if value.trim().is_empty() || value.chars().count() > limit {
        return Err("invalid text length");
    }
    Ok(())
}

impl Value for String {
    fn decode(field: &Element, version: Version) -> Result<Self> {
        let value = field.scalar()?;
        check_text(field.name(), value, version)?;
        Ok(value.into())
    }

    fn encode(&self, name: &str, version: Version) -> Result<Element> {
        check_text(name, self, version)?;
        Element::simple(name, self.clone())
    }
}

/// Bidirectional mapping for closed ISO code lists.
macro_rules! codes {
    ($type:ty, $($code:literal => $variant:ident),+) => {
        impl Value for $type {
            fn decode(field: &Element, _: Version) -> Result<Self> {
                match field.scalar()? {
                    $($code => Ok(Self::$variant),)+
                    _ => Err("unknown payment code"),
                }
            }

            fn encode(&self, name: &str, _: Version) -> Result<Element> {
                let code = match self { $(Self::$variant => $code,)+ };
                Element::simple(name, code.into())
            }
        }
    };
}

codes!(Method, "TRF" => Transfer, "TRA" => TransferWithAdvice, "CHK" => Cheque);
codes!(Priority, "NORM" => Normal, "HIGH" => High);
codes!(ChargeBearer, "DEBT" => Debtor, "CRED" => Creditor, "SHAR" => Shared, "SLEV" => ServiceLevel);

impl Value for bool {
    fn decode(field: &Element, _: Version) -> Result<Self> {
        match field.scalar()? {
            "0" | "false" => Ok(false),
            "1" | "true" => Ok(true),
            _ => Err("invalid booking indicator"),
        }
    }

    fn encode(&self, name: &str, _: Version) -> Result<Element> {
        Element::simple(name, self.to_string())
    }
}

impl Value for u64 {
    fn decode(field: &Element, _: Version) -> Result<Self> {
        let text = field.scalar()?;
        if text.len() > 15 || !text.bytes().all(|b| b.is_ascii_digit()) {
            return Err("invalid transaction count");
        }
        text.parse().map_err(|_| "invalid transaction count")
    }

    fn encode(&self, name: &str, _: Version) -> Result<Element> {
        if *self >= 1_000_000_000_000_000 {
            return Err("transaction count exceeds 15 digits");
        }
        Element::simple(name, self.to_string())
    }
}

/// Checks the supported decimal profile without rescaling or rounding.
fn number(value: Decimal, scale: u32) -> Result<Decimal> {
    if value.is_sign_negative()
        || value.scale() > scale
        || value.mantissa() >= 1_000_000_000_000_000_000
    {
        return Err("amount outside supported range");
    }
    Ok(value)
}

/// Requires an integral part even for values below one currency unit.
fn amount(text: &str, scale: u32) -> Result<Decimal> {
    if text.starts_with('.') {
        return Err("missing integral part");
    }
    number(decimal(text)?, scale)
}

impl Value for Decimal {
    fn decode(field: &Element, _: Version) -> Result<Self> {
        amount(field.scalar()?, 17)
    }

    fn encode(&self, name: &str, _: Version) -> Result<Element> {
        Element::simple(name, number(*self, 17)?.to_string())
    }
}

impl Value for Amount {
    fn decode(field: &Element, _: Version) -> Result<Self> {
        let child = choice(field)?;
        if child.name() != "InstdAmt" {
            return Err("expected instructed amount");
        }
        child.check_attributes(1)?;
        Ok(Self {
            currency: child.attribute("Ccy").ok_or("missing currency")?.parse()?,
            value: amount(child.text().ok_or("missing amount")?, 5)?,
        })
    }

    fn encode(&self, name: &str, _: Version) -> Result<Element> {
        let mut child = Element::simple("InstdAmt", number(self.value, 5)?.to_string())?;
        child.set_currency(self.currency.as_str());
        Ok(wrap(name, child))
    }
}

/// The local instrument has a wider standard code than other choices.
fn check_code(name: &str, text: &str) -> Result<()> {
    if name != "LclInstrm" && text.chars().count() > 4 {
        return Err("standard code exceeds four characters");
    }
    Ok(())
}

impl Value for Code {
    fn decode(field: &Element, version: Version) -> Result<Self> {
        let child = choice(field)?;
        let text = String::decode(child, version)?;
        match child.name() {
            "Cd" => {
                check_code(field.name(), &text)?;
                Ok(Self::Standard(text))
            }
            "Prtry" => Ok(Self::Proprietary(text)),
            _ => Err("expected standard or proprietary code"),
        }
    }

    fn encode(&self, name: &str, version: Version) -> Result<Element> {
        let child = match self {
            Self::Standard(value) => {
                check_code(name, value)?;
                value.encode("Cd", version)?
            }
            Self::Proprietary(value) => value.encode("Prtry", version)?,
        };
        Ok(wrap(name, child))
    }
}

impl Value for AccountId {
    fn decode(field: &Element, version: Version) -> Result<Self> {
        let child = choice(field)?;
        match child.name() {
            "IBAN" => String::decode(child, version).map(Self::Iban),
            "Othr" => OtherAccount::decode(child, version).map(Self::Other),
            _ => Err("unsupported account identifier"),
        }
    }

    fn encode(&self, name: &str, version: Version) -> Result<Element> {
        let child = match self {
            Self::Iban(iban) => iban.encode("IBAN", version)?,
            Self::Other(other) => other.encode("Othr", version)?,
        };
        Ok(wrap(name, child))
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

impl Value for Country {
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

impl Value for Execution {
    fn decode(field: &Element, version: Version) -> Result<Self> {
        if version == Version::V03 {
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
        match (version, self) {
            (Version::V03, Self::Date(date)) => date.encode(name, version),
            (Version::V03, Self::DateTime(_)) => Err("execution time requires version 09"),
            (Version::V09, Self::Date(date)) => Ok(wrap(name, date.encode("Dt", version)?)),
            (Version::V09, Self::DateTime(time)) => Ok(wrap(name, time.encode("DtTm", version)?)),
        }
    }
}
