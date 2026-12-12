//! Shared field codecs for ordered ISO sequences and choices.

use std::iter::Peekable;

use super::{
    AccountId, Agent, Amount, BalanceCode, BankCode, CopyIndicator, CreditDebit, DateChoice,
    Domain, OtherId, Party, PartyChoice, ProprietaryCode, Status,
};
use crate::{
    code::{Country, Currency},
    iso20022::{Element, Timestamp, decimal, time::calendar_date},
};

/// Field errors acquire the record number at the stream boundary.
pub(super) type Result<T> = std::result::Result<T, &'static str>;

/// One element's contents, independent of occurrence count.
pub(super) trait Value: Sized {
    /// Decodes a named element.
    fn decode(field: &Element) -> Result<Self>;
    /// Produces a validated element in the enclosing sequence.
    fn encode(&self, name: &'static str) -> Result<Element>;
}

/// Ordered occurrence handling shared by all modeled sequences.
pub(super) trait Field: Sized {
    /// Consumes matching elements from the head of a sequence.
    fn read<'a>(
        fields: &mut Peekable<impl Iterator<Item = &'a Element>>,
        name: &'static str,
    ) -> Result<Self>;
    /// Appends all occurrences in source order.
    fn append(&self, parent: &mut Element, name: &'static str) -> Result<()>;
}

impl<T: Value> Field for T {
    fn read<'a>(
        fields: &mut Peekable<impl Iterator<Item = &'a Element>>,
        name: &'static str,
    ) -> Result<Self> {
        let field = fields
            .next_if(|item| item.name() == name)
            .ok_or("missing or out-of-order required field")?;
        Self::decode(field)
    }

    fn append(&self, parent: &mut Element, name: &'static str) -> Result<()> {
        parent.push(self.encode(name)?);
        Ok(())
    }
}

impl<T: Value> Field for Option<T> {
    fn read<'a>(
        fields: &mut Peekable<impl Iterator<Item = &'a Element>>,
        name: &'static str,
    ) -> Result<Self> {
        fields
            .next_if(|item| item.name() == name)
            .map(T::decode)
            .transpose()
    }

    fn append(&self, parent: &mut Element, name: &'static str) -> Result<()> {
        if let Some(item) = self {
            item.append(parent, name)?;
        }
        Ok(())
    }
}

impl<T: Value> Field for Vec<T> {
    fn read<'a>(
        fields: &mut Peekable<impl Iterator<Item = &'a Element>>,
        name: &'static str,
    ) -> Result<Self> {
        let mut items = Vec::new();
        while let Some(item) = fields.next_if(|item| item.name() == name) {
            items.push(T::decode(item)?);
        }
        Ok(items)
    }

    fn append(&self, parent: &mut Element, name: &'static str) -> Result<()> {
        for item in self {
            item.append(parent, name)?;
        }
        Ok(())
    }
}

/// Keeps the public model, reader and writer in the same XSD sequence order.
macro_rules! sequence {
    ($(#[$meta:meta])* struct $type:ident {
        $($(#[$doc:meta])* $field:ident: $ty:ty => $name:literal,)*
    }) => {
        $(#[$meta])*
        #[derive(Clone, Debug, Eq, PartialEq)]
        pub struct $type {
            $($(#[$doc])* pub $field: $ty,)*
        }

        impl Value for $type {
            fn decode(element: &Element) -> fields::Result<Self> {
                fields::check_sequence(element)?;
                let mut children = element.children().peekable();
                let result = Self {
                    $($field: fields::Field::read(&mut children, $name)?,)*
                };
                if children.next().is_some() {
                    return Err("unexpected, duplicate or out-of-order field");
                }
                Ok(result)
            }

            fn encode(&self, name: &'static str) -> fields::Result<Element> {
                let mut element = Element::new(name);
                $(fields::Field::append(&self.$field, &mut element, $name)?;)*
                fields::check_sequence(&element)?;
                Ok(element)
            }
        }
    };
}

pub(super) use sequence;

/// Checks constraints not expressed by individual field cardinalities.
pub(super) fn check_sequence(field: &Element) -> Result<()> {
    field.check_container()?;
    match field.name() {
        "RltdAcct" | "DbtrAcct" | "CdtrAcct"
            if field
                .children()
                .any(|child| matches!(child.name(), "Ownr" | "Svcr")) =>
        {
            Err("unexpected account owner or servicer")
        }
        "TxDtls" => limit_occurrences(field, "RltdRmtInf", 10),
        "Strd" => limit_occurrences(field, "AddtlRmtInf", 3),
        "Domn" | "Fmly" => limit_length(field, "Cd", 4),
        "Othr" => limit_length(field, "Id", 34),
        "Acct" | "RltdAcct" | "DbtrAcct" | "CdtrAcct" => limit_length(field, "Nm", 70),
        _ => Ok(()),
    }
}

/// Enforces a fixed upper bound on a repeated field.
fn limit_occurrences(parent: &Element, name: &str, max: usize) -> Result<()> {
    if parent.children().filter(|item| item.name() == name).count() > max {
        return Err("too many occurrences of repeated field");
    }
    Ok(())
}

/// Restricts a text tag whose length limit depends on the enclosing type.
fn limit_length(parent: &Element, name: &str, max: usize) -> Result<()> {
    if let Some(field) = parent.children().find(|field| field.name() == name)
        && text(field)?.chars().count() > max
    {
        return Err("text exceeds field limit");
    }
    Ok(())
}

impl Value for Element {
    fn decode(field: &Element) -> Result<Self> {
        if field.name() == "Envlp" {
            field.check_container()?;
            if field.children().count() != 1 {
                return Err("expected one supplementary payload");
            }
        }
        Ok(field.clone())
    }

    fn encode(&self, name: &'static str) -> Result<Element> {
        if self.name() != name {
            return Err("misplaced retained field");
        }
        Self::decode(self)
    }
}

/// Requires exactly one child with no adjacent data.
fn choice(field: &Element) -> Result<&Element> {
    field.check_container()?;
    let mut children = field.children();
    match (children.next(), children.next()) {
        (Some(child), None) => Ok(child),
        _ => Err("expected exactly one choice"),
    }
}

/// Wraps a single choice alternative.
fn wrap(name: &str, value: Element) -> Element {
    let mut field = Element::new(name);
    field.push(value);
    field
}

/// Rejects empty values and markup in simple fields.
fn text(field: &Element) -> Result<&str> {
    field.check_attributes(0)?;
    field
        .text()
        .filter(|value| !value.is_empty())
        .ok_or("expected nonempty simple text")
}

impl Value for Currency {
    fn decode(field: &Element) -> Result<Self> {
        Self::new(text(field)?)
    }

    fn encode(&self, name: &'static str) -> Result<Element> {
        Element::simple(name, self.to_string())
    }
}

impl Value for Country {
    fn decode(field: &Element) -> Result<Self> {
        Self::new(text(field)?)
    }

    fn encode(&self, name: &'static str) -> Result<Element> {
        Element::simple(name, self.to_string())
    }
}

impl Value for CopyIndicator {
    fn decode(field: &Element) -> Result<Self> {
        match text(field)? {
            "COPY" => Ok(Self::Copy),
            "DUPL" => Ok(Self::Duplicate),
            "CODU" => Ok(Self::CopyDuplicate),
            _ => Err("invalid copy or duplicate indicator"),
        }
    }

    fn encode(&self, name: &'static str) -> Result<Element> {
        let code = match self {
            Self::Copy => "COPY",
            Self::Duplicate => "DUPL",
            Self::CopyDuplicate => "CODU",
        };
        Element::simple(name, code.into())
    }
}

/// Restricts counters to the supported unsigned decimal spelling and width.
fn check_number(name: &str, value: &str) -> Result<()> {
    let width = match name {
        "PgNb" => 5,
        "NbOfTxs" => 15,
        "ElctrncSeqNb" | "LglSeqNb" => 18,
        _ => return Err("unsupported numeric field"),
    };
    if value.len() > width || !digits(value) {
        return Err("invalid count or sequence number");
    }
    Ok(())
}

impl Value for u64 {
    fn decode(field: &Element) -> Result<Self> {
        let value = text(field)?;
        check_number(field.name(), value)?;
        value.parse().map_err(|_| "integer out of range")
    }

    fn encode(&self, name: &'static str) -> Result<Element> {
        let value = self.to_string();
        check_number(name, &value)?;
        Element::simple(name, value)
    }
}

/// Recognizes unsigned numeric text without separators or exponents.
fn digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
}

/// Validates the lexical restrictions of the supported text fields.
fn check_text(name: &str, value: &str) -> Result<()> {
    let limit = match name {
        "IBAN" => {
            let bytes = value.as_bytes();
            if !(5..=34).contains(&bytes.len())
                || !bytes[..2].iter().all(u8::is_ascii_uppercase)
                || !bytes[2..4].iter().all(u8::is_ascii_digit)
                || !bytes[4..].iter().all(u8::is_ascii_alphanumeric)
            {
                return Err("invalid IBAN syntax");
            }
            34
        }
        "AddtlInf" | "AddtlRptInf" | "AddtlNtryInf" | "AddtlTxInf" => 500,
        "PlcAndNm" => 350,
        "Nm" | "Ustrd" | "AddtlRmtInf" => 140,
        "SubFmlyCd" => 4,
        "UETR" => 36,
        _ => 35,
    };
    if value.is_empty() || value.chars().count() > limit {
        return Err("invalid text length");
    }
    Ok(())
}

impl Value for String {
    fn decode(field: &Element) -> Result<Self> {
        let value = text(field)?;
        check_text(field.name(), value)?;
        Ok(value.into())
    }

    fn encode(&self, name: &'static str) -> Result<Element> {
        check_text(name, self)?;
        Element::simple(name, self.clone())
    }
}

impl Value for bool {
    fn decode(field: &Element) -> Result<Self> {
        match text(field)? {
            "true" | "1" => Ok(true),
            "false" | "0" => Ok(false),
            _ => Err("invalid boolean"),
        }
    }

    fn encode(&self, name: &'static str) -> Result<Element> {
        Element::simple(name, self.to_string())
    }
}

impl Value for CreditDebit {
    fn decode(field: &Element) -> Result<Self> {
        match text(field)? {
            "CRDT" => Ok(Self::Credit),
            "DBIT" => Ok(Self::Debit),
            _ => Err("invalid credit/debit indicator"),
        }
    }

    fn encode(&self, name: &'static str) -> Result<Element> {
        let value = match self {
            Self::Credit => "CRDT",
            Self::Debit => "DBIT",
        };
        Element::simple(name, value.into())
    }
}

impl Value for Status {
    fn decode(field: &Element) -> Result<Self> {
        let child = choice(field)?;
        match child.name() {
            "Cd" => match text(child)? {
                "BOOK" => Ok(Self::Booked),
                "PDNG" => Ok(Self::Pending),
                "INFO" => Ok(Self::Information),
                code if code.chars().count() <= 4 => Ok(Self::Other(code.into())),
                _ => Err("invalid external entry status"),
            },
            "Prtry" => String::decode(child).map(Self::Proprietary),
            _ => Err("invalid status choice"),
        }
    }

    fn encode(&self, name: &'static str) -> Result<Element> {
        let child = match self {
            Self::Booked => Element::simple("Cd", "BOOK".into())?,
            Self::Pending => Element::simple("Cd", "PDNG".into())?,
            Self::Information => Element::simple("Cd", "INFO".into())?,
            Self::Other(code) => code.encode("Cd")?,
            Self::Proprietary(code) => code.encode("Prtry")?,
        };
        let field = wrap(name, child);
        if Self::decode(&field)? != *self {
            return Err("ambiguous status code");
        }
        Ok(field)
    }
}

impl Value for BankCode {
    fn decode(field: &Element) -> Result<Self> {
        field.check_container()?;
        let mut children = field.children().peekable();
        let domain = Option::<Domain>::read(&mut children, "Domn")?;
        let proprietary = Option::<ProprietaryCode>::read(&mut children, "Prtry")?;
        if children.next().is_some() {
            return Err("unexpected, duplicate or out-of-order bank code");
        }
        match (domain, proprietary) {
            (Some(d), Some(p)) => Ok(Self::Both(d, p)),
            (Some(d), None) => Ok(Self::Domain(d)),
            (None, Some(p)) => Ok(Self::Proprietary(p)),
            (None, None) => Err("missing bank transaction classification"),
        }
    }

    fn encode(&self, name: &'static str) -> Result<Element> {
        let mut field = Element::new(name);
        if let Some(domain) = self.domain() {
            domain.append(&mut field, "Domn")?;
        }
        if let Some(code) = self.proprietary() {
            code.append(&mut field, "Prtry")?;
        }
        Ok(field)
    }
}

impl Value for BalanceCode {
    fn decode(field: &Element) -> Result<Self> {
        let child = choice(field)?;
        match child.name() {
            "Cd" if text(child)?.chars().count() <= 4 => String::decode(child).map(Self::Code),
            "Prtry" => String::decode(child).map(Self::Proprietary),
            _ => Err("invalid balance type choice"),
        }
    }

    fn encode(&self, name: &'static str) -> Result<Element> {
        let child = match self {
            Self::Code(code) if code.chars().count() <= 4 => code.encode("Cd")?,
            Self::Code(_) => return Err("invalid balance code"),
            Self::Proprietary(code) => code.encode("Prtry")?,
        };
        Ok(wrap(name, child))
    }
}

impl Value for AccountId {
    fn decode(field: &Element) -> Result<Self> {
        let child = choice(field)?;
        match child.name() {
            "IBAN" => String::decode(child).map(Self::Iban),
            "Othr" => OtherId::decode(child).map(Self::Other),
            _ => Err("invalid account identification choice"),
        }
    }

    fn encode(&self, name: &'static str) -> Result<Element> {
        Ok(wrap(
            name,
            match self {
                Self::Iban(id) => id.encode("IBAN")?,
                Self::Other(id) => id.encode("Othr")?,
            },
        ))
    }
}

impl Value for PartyChoice {
    fn decode(field: &Element) -> Result<Self> {
        let child = choice(field)?;
        match child.name() {
            "Pty" => Party::decode(child).map(Self::Party),
            "Agt" => Agent::decode(child).map(Self::Agent),
            _ => Err("invalid party choice"),
        }
    }

    fn encode(&self, name: &'static str) -> Result<Element> {
        Ok(wrap(
            name,
            match self {
                Self::Party(party) => party.encode("Pty")?,
                Self::Agent(agent) => agent.encode("Agt")?,
            },
        ))
    }
}

impl Amount {
    /// Applies the same magnitude and precision limits in both directions.
    fn validate(&self) -> Result<()> {
        if self.value.is_sign_negative()
            || self.value.scale() > 5
            || self.value.mantissa() >= 1_000_000_000_000_000_000
        {
            return Err("amount out of range or too precise");
        }
        Ok(())
    }
}

impl Value for Amount {
    fn decode(field: &Element) -> Result<Self> {
        field.check_attributes(1)?;
        let currency = field.attribute("Ccy").ok_or("missing currency")?;
        let value = field.text().ok_or("nested amount content")?;
        let amount = Self {
            currency: Currency::new(currency)?,
            value: decimal(value)?,
        };
        amount.validate()?;
        Ok(amount)
    }

    fn encode(&self, name: &'static str) -> Result<Element> {
        self.validate()?;
        let mut field = Element::simple(name, self.value.to_string())?;
        field.set_currency(self.currency.as_str());
        Ok(field)
    }
}

impl Value for Timestamp {
    fn decode(field: &Element) -> Result<Self> {
        text(field)?.parse()
    }

    fn encode(&self, name: &'static str) -> Result<Element> {
        self.validate()?;
        Element::simple(name, self.to_string())
    }
}

impl Value for DateChoice {
    fn decode(field: &Element) -> Result<Self> {
        let child = choice(field)?;
        match child.name() {
            "Dt" => calendar_date(text(child)?).map(Self::Date),
            "DtTm" => Timestamp::decode(child).map(Self::DateTime),
            _ => Err("invalid date choice"),
        }
    }

    fn encode(&self, name: &'static str) -> Result<Element> {
        let child = match self {
            Self::Date(date) if date.year() > 0 => Element::simple("Dt", date.to_string())?,
            Self::Date(_) => return Err("invalid calendar year"),
            Self::DateTime(time) => time.encode("DtTm")?,
        };
        Ok(wrap(name, child))
    }
}
