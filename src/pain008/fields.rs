//! Ordered fields, choices and lexical rules shared by both directions.

use std::iter::Peekable;

use jiff::civil::Date;
use rust_decimal::Decimal;

use super::{Amount, Version};
use crate::{
    code::{Country, Currency},
    iso20022::{Element, Timestamp, decimal, time::calendar_date},
};

crate::iso20022::fields::payment_fields!();

/// Resolves historical tag names in the selected schema.
pub(super) fn tag(name: &str, version: Version) -> &str {
    match (version.legacy(), name) {
        (true, "BICFI") => "BIC",
        (true, "AnyBIC") => "BICOrBEI",
        _ => name,
    }
}

/// Models a tagged union with one and only one child.
macro_rules! choice {
    ($(#[$meta:meta])* enum $type:ident {
        $($(#[$doc:meta])* $variant:ident($ty:ty) => $name:literal,)*
    }) => {
        $(#[$meta])*
        #[derive(Clone, Debug, Eq, PartialEq)]
        pub enum $type {
            $($(#[$doc])* $variant($ty),)*
        }

        impl Value for $type {
            fn decode(element: &Element, version: Version) -> fields::Result<Self> {
                element.check_container()?;
                let mut children = element.children();
                let child = children.next().ok_or("empty choice")?;
                if children.next().is_some() {
                    return Err("ambiguous choice");
                }
                fields::check_choice(element.name(), child)?;
                match child.name() {
                    $($name => Ok(Self::$variant(Value::decode(child, version)?)),)*
                    _ => Err("unsupported choice"),
                }
            }

            fn encode(&self, name: &str, version: Version) -> fields::Result<Element> {
                let mut element = Element::new(name);
                let child = match self {
                    $(Self::$variant(value) => value.encode($name, version)?,)*
                };
                fields::check_choice(name, &child)?;
                element.push(child);
                Ok(element)
            }
        }
    };
}

pub(super) use choice;

/// Applies the code length of the enclosing choice, not just its child tag.
pub(super) fn check_choice(name: &str, child: &Element) -> Result<()> {
    let max = match (name, child.name()) {
        ("LclInstrm", "Cd") => 35,
        (_, "Cd") => 4,
        ("Authstn", "Prtry") => 128,
        ("Rsn" | "OrgnlRsn", "Prtry") => 70,
        (_, "Prtry") => 35,
        _ => return Ok(()),
    };
    if child.scalar()?.chars().count() > max {
        return Err("code exceeds field limit");
    }
    Ok(())
}

/// Checks profile differences and cardinalities not expressed by the types.
pub(super) fn check_sequence(field: &Element, version: Version) -> Result<()> {
    field.check_container()?;
    for child in field.children() {
        match child.name() {
            "UETR" | "LEI" | "Prxy" | "TrckgDays" | "Rsn" | "OrgnlRsn" | "OrgnlTrckgDays"
                if version != Version::V00108 =>
            {
                return Err("field requires pain.008.001.08");
            }
            "SplmtryData" | "PreNtfctnId" | "PreNtfctnDt" | "FrstColltnDt" | "FnlColltnDt"
            | "Frqcy" | "OrgnlFrqcy" | "OrgnlFnlColltnDt"
                if version.legacy() =>
            {
                return Err("field not available in version 02");
            }
            "SeqTp" if version.legacy() && child.text() == Some("RPRE") => {
                return Err("sequence not available in version 02");
            }
            _ => (),
        }
    }
    let limit = |name, max| {
        if field.children().filter(|c| c.name() == name).count() > max {
            return Err("too many occurrences of repeated field");
        }
        Ok(())
    };
    match field.name() {
        "GrpHdr" => limit("Authstn", 2),
        "PmtTpInf" if version != Version::V00108 => limit("SvcLvl", 1),
        "DrctDbtTxInf" => {
            limit("RgltryRptg", 10)?;
            limit("RltdRmtInf", 10)
        }
        _ => Ok(()),
    }
}

impl Value for Element {
    fn decode(field: &Element, _: Version) -> Result<Self> {
        field.check_container()?;
        if field.name() == "Envlp" && field.children().count() != 1 {
            return Err("expected one supplementary payload");
        }
        Ok(field.clone())
    }

    fn encode(&self, name: &str, version: Version) -> Result<Element> {
        if self.name() != name {
            return Err("misplaced retained field");
        }
        Self::decode(self, version)
    }
}

/// Uses a single lexical check for typed input and user-constructed output.
macro_rules! scalar {
    ($type:ty, |$text:ident| $body:expr) => {
        impl Value for $type {
            fn decode(field: &Element, _: Version) -> Result<Self> {
                let $text = field.scalar()?;
                $body
            }

            fn encode(&self, name: &str, version: Version) -> Result<Element> {
                let field = Element::simple(name, self.to_string())?;
                Self::decode(&field, version)?;
                Ok(field)
            }
        }
    };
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

scalar!(Country, |text| text.parse());
scalar!(Currency, |text| text.parse());
scalar!(bool, |text| match text {
    "true" | "1" => Ok(true),
    "false" | "0" => Ok(false),
    _ => Err("invalid boolean"),
});
scalar!(u64, |text| {
    if text.len() > 15 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err("invalid transaction count");
    }
    text.parse().map_err(|_| "invalid transaction count")
});
scalar!(Date, |text| calendar_date(text));

/// Restricts magnitudes to plain unsigned decimals without losing scale.
fn magnitude(text: &str, scale: u32) -> Result<Decimal> {
    if text.starts_with('.') {
        return Err("missing integer part");
    }
    let value = decimal(text)?;
    if value.scale() > scale || value.mantissa() >= 1_000_000_000_000_000_000 {
        return Err("decimal outside field precision");
    }
    Ok(value)
}

scalar!(Decimal, |text| magnitude(text, 17));

impl Value for Amount {
    fn decode(field: &Element, _: Version) -> Result<Self> {
        field.check_attributes(1)?;
        Ok(Self {
            currency: field.attribute("Ccy").ok_or("missing currency")?.parse()?,
            value: magnitude(field.text().ok_or("invalid amount content")?, 5)?,
        })
    }

    fn encode(&self, name: &str, _: Version) -> Result<Element> {
        let text = self.value.to_string();
        magnitude(&text, 5)?;
        let mut element = Element::simple(name, text)?;
        element.set_currency(self.currency.as_str());
        Ok(element)
    }
}

/// Checks field widths and identifier shapes, not assignments or checksums.
fn check_text(name: &str, text: &str) -> Result<()> {
    let max = match name {
        "IBAN" if !crate::iso20022::fields::iban(text) => return Err("invalid IBAN syntax"),
        "BIC" | "BICFI" | "AnyBIC" | "BICOrBEI" => {
            if !matches!(text.len(), 8 | 11)
                || !text
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
                || !text.as_bytes()[4..6].iter().all(u8::is_ascii_uppercase)
            {
                return Err("invalid BIC syntax");
            }
            11
        }
        "TrckgDays" | "OrgnlTrckgDays"
            if text.len() != 2 || !text.bytes().all(|b| b.is_ascii_digit()) =>
        {
            return Err("invalid tracking days");
        }
        "Prtry" => 128,
        "ElctrncSgntr" => 1025,
        "PlcAndNm" => 350,
        "Nm" | "Ustrd" | "InstrForCdtrAgt" => 140,
        "UETR" if !crate::iso20022::fields::uetr(text) => return Err("invalid UETR"),
        "UETR" => 36,
        "LEI" if !crate::iso20022::fields::lei(text) => return Err("invalid LEI syntax"),
        _ => 35,
    };
    if text.trim().is_empty() || text.chars().count() > max {
        return Err("invalid text length");
    }
    Ok(())
}

impl Value for String {
    fn decode(field: &Element, _: Version) -> Result<Self> {
        let text = field.scalar()?;
        check_text(field.name(), text)?;
        Ok(text.to_owned())
    }

    fn encode(&self, name: &str, _: Version) -> Result<Element> {
        check_text(name, self)?;
        Element::simple(name, self.clone())
    }
}
