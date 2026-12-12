//! Create [hledger amounts](https://hledger.org/journal.html#amounts) or
//! compare quantities independently of how they were written.

use std::{fmt, str::FromStr};

use rust_decimal::Decimal;

/// A signed quantity and optional commodity, with the original notation.
///
/// Use [`Self::with_commodity`] for a new posting or `Amount::from(decimal)`
/// for a bare number. Parse a journal literal to preserve its spelling.
/// A single comma or period is a decimal separator: `1,234` means `1.234`.
/// Values that cannot be represented exactly as [`Decimal`] are rejected.
///
/// Equality includes notation. To compare the economic amounts, check both
/// the quantity and the commodity:
///
/// ```
/// use buchfink::hledger::amount::Amount;
/// use rust_decimal::Decimal;
///
/// let imported: Amount = "EUR 12,30".parse()?;
/// let created = Amount::with_commodity(Decimal::new(1230, 2), "EUR")?;
/// assert_eq!(imported.quantity(), created.quantity());
/// assert_eq!(imported.commodity(), created.commodity());
/// assert_ne!(imported, created);
/// # Ok::<(), buchfink::hledger::amount::InvalidAmount>(())
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Amount {
    /// Validated literal, excluding surrounding whitespace.
    notation: String,
    /// Signed value, including fractional scale.
    quantity: Decimal,
    /// Commodity identity without syntactic quotes.
    commodity: Option<String>,
}

/// A malformed or unsupported amount literal.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("{0}")]
pub struct InvalidAmount(pub(super) &'static str);

impl Amount {
    /// Puts the symbol after the quantity and quotes it if needed. Pass the
    /// symbol itself, e.g. `Fund 1`, without surrounding quotes.
    /// Empty symbols, quotes, semicolons and control characters are rejected.
    pub fn with_commodity(quantity: Decimal, symbol: &str) -> Result<Self, InvalidAmount> {
        validate_symbol(symbol)?;
        let notation = if symbol.chars().all(simple) {
            format!("{quantity} {symbol}")
        } else {
            format!("{quantity} \"{symbol}\"")
        };
        Ok(Self {
            notation,
            quantity,
            commodity: Some(symbol.into()),
        })
    }

    /// Returns the exact signed quantity.
    pub fn quantity(&self) -> Decimal {
        self.quantity
    }

    /// Returns the unquoted commodity name, or `None` for a bare number.
    pub fn commodity(&self) -> Option<&str> {
        self.commodity.as_deref()
    }

    /// Returns the text that the journal writer will use for this amount.
    pub fn as_str(&self) -> &str {
        &self.notation
    }
}

impl From<Decimal> for Amount {
    fn from(quantity: Decimal) -> Self {
        Self {
            notation: quantity.to_string(),
            quantity,
            commodity: None,
        }
    }
}

impl fmt::Display for Amount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Amount {
    type Err = InvalidAmount;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.trim() != text {
            return Err(InvalidAmount("unexpected padding around amount"));
        }
        let (mut sign, mut rest) = take_sign(text);
        let mut commodity = None;
        if rest.starts_with('"') || rest.starts_with(simple) {
            let (symbol, tail) = take_symbol(rest)?;
            commodity = Some(symbol);
            rest = tail.trim_start_matches(' ');
            if sign.is_none() {
                (sign, rest) = take_sign(rest);
            }
        }
        let end = rest
            .find(|c: char| !c.is_ascii_digit() && !matches!(c, '.' | ',' | ' '))
            .unwrap_or(rest.len());
        let (number, tail) = rest.split_at(end);
        let mut quantity = parse_number(number.trim_end_matches(' '))?;
        if sign == Some('-') {
            quantity = -quantity;
        }
        let remainder = if !tail.is_empty() && commodity.is_none() {
            let (symbol, remainder) = take_symbol(tail)?;
            commodity = Some(symbol);
            remainder
        } else {
            tail
        };
        if !remainder.is_empty() {
            return Err(InvalidAmount("unexpected text after amount"));
        }
        Ok(Self {
            notation: text.into(),
            quantity,
            commodity: commodity.map(str::to_owned),
        })
    }
}

/// Consumes one optional sign and any space following it.
fn take_sign(text: &str) -> (Option<char>, &str) {
    if let Some(tail) = text.strip_prefix(['+', '-']) {
        (text.chars().next(), tail.trim_start_matches(' '))
    } else {
        (None, text)
    }
}

/// Recognises unquoted letters and common currency symbols.
fn simple(c: char) -> bool {
    c.is_alphabetic() || matches!(c, '$' | '\u{a2}'..='\u{a5}' | '\u{20a0}'..='\u{20c0}')
}

/// Rejects symbols that cannot safely be quoted in a posting.
fn validate_symbol(symbol: &str) -> Result<(), InvalidAmount> {
    if symbol.is_empty()
        || symbol.contains([';', '"'])
        || symbol
            .chars()
            .any(|c| c != ' ' && (c.is_control() || c.is_whitespace()))
    {
        return Err(InvalidAmount("invalid commodity symbol"));
    }
    Ok(())
}

/// Extracts a single commodity, leaving any annotations for rejection.
fn take_symbol(text: &str) -> Result<(&str, &str), InvalidAmount> {
    let (symbol, rest) = if let Some(quoted) = text.strip_prefix('"') {
        quoted
            .split_once('"')
            .ok_or(InvalidAmount("unclosed quoted commodity"))?
    } else {
        let rest = text.trim_start_matches(simple);
        (&text[..text.len() - rest.len()], rest)
    };
    validate_symbol(symbol)?;
    Ok((symbol, rest))
}

/// Interprets a lone point or comma as decimal, never as a group mark.
/// With both present, the last mark is decimal. Repeated identical marks
/// and spaces are accepted only in three-digit integer groups.
fn parse_number(number: &str) -> Result<Decimal, InvalidAmount> {
    let invalid = InvalidAmount("invalid decimal or digit grouping");
    // A leading comma can be part of a commodity in hledger.
    if number.starts_with(',') {
        return Err(invalid);
    }
    let decimal = match (number.rfind('.'), number.rfind(',')) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(i), None) | (None, Some(i)) if !number[..i].contains(['.', ',']) => Some(i),
        _ => None,
    };
    let (integer, fraction) = match decimal {
        Some(i) => (&number[..i], &number[i + 1..]),
        None => (number, ""),
    };
    if !fraction.bytes().all(|b| b.is_ascii_digit()) || (integer.is_empty() && fraction.is_empty())
    {
        return Err(invalid);
    }
    let mut digits = String::new();
    if let Some(group) = integer.chars().find(|c| !c.is_ascii_digit()) {
        if decimal.is_some_and(|i| number.as_bytes()[i] == group as u8) {
            return Err(invalid);
        }
        for (index, part) in integer.split(group).enumerate() {
            let width = if index == 0 { 1..=3 } else { 3..=3 };
            if !width.contains(&part.len()) || !part.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid);
            }
            digits.push_str(part);
        }
    } else {
        digits.push_str(integer);
    }
    if !fraction.is_empty() {
        digits.push('.');
        digits.push_str(fraction);
    }
    // Keep arbitrarily long zero padding out of the recursive decimal parser.
    let significant = digits.trim_start_matches('0');
    if significant.is_empty() {
        return Ok(Decimal::ZERO);
    }
    Decimal::from_str_exact(significant)
        .map_err(|_| InvalidAmount("amount exceeds decimal range or precision"))
}
