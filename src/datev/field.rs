//! Field codecs shared by the reader and writer.

use jiff::civil::{Date, DateTime};
use rust_decimal::Decimal;

/// Errors acquire a line and field number at the row boundary.
pub(super) type Result<T> = std::result::Result<T, &'static str>;

/// A DATEV scalar, independent of delimiters and character encoding.
pub(super) trait Codec {
    /// Application representation.
    type Value;

    /// Whether this is a text field on the wire.
    fn quoted(&self) -> bool;

    /// Decodes an unescaped field.
    fn parse(&self, s: &str) -> Result<Self::Value>;

    /// Produces an unescaped field, checking all representability constraints.
    fn format(&self, value: &Self::Value) -> Result<String>;
}

/// Distinguishes absent values from explicit zeroes and flags.
pub(super) struct Optional<C>(pub C);

impl<C: Codec> Codec for Optional<C> {
    type Value = Option<C::Value>;

    fn quoted(&self) -> bool {
        self.0.quoted()
    }

    fn parse(&self, s: &str) -> Result<Self::Value> {
        if s.is_empty() {
            Ok(None)
        } else {
            self.0.parse(s).map(Some)
        }
    }

    fn format(&self, value: &Self::Value) -> Result<String> {
        match value {
            None => Ok(String::new()),
            Some(value) => self.0.format(value),
        }
    }
}

/// A quoted code whose type validates the spelling on construction.
pub(super) struct Quoted<T>(pub fn(&str) -> Result<T>);

impl<T: std::fmt::Display> Codec for Quoted<T> {
    type Value = T;

    fn quoted(&self) -> bool {
        true
    }

    fn parse(&self, s: &str) -> Result<T> {
        (self.0)(s)
    }

    fn format(&self, value: &T) -> Result<String> {
        Ok(value.to_string())
    }
}

/// Declares a closed set of wire codes and its field codec together.
/// The first spelling is canonical; any following aliases are read-only.
macro_rules! codes {
    ($(#[$doc:meta])* pub enum $name:ident, $codec:ident, $quoted:literal {
        $($(#[$variant_doc:meta])* $variant:ident = $code:literal $(| $alias:literal)*),+ $(,)?
    }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum $name {
            $($(#[$variant_doc])* $variant),+
        }

        #[doc = concat!("Wire codes for [`", stringify!($name), "`].")]
        struct $codec;

        impl $crate::datev::field::Codec for $codec {
            type Value = $name;

            fn quoted(&self) -> bool { $quoted }

            fn parse(&self, s: &str) -> $crate::datev::field::Result<Self::Value> {
                match s {
                    $($code $(| $alias)* => Ok($name::$variant),)+
                    _ => Err("invalid code"),
                }
            }

            fn format(&self, value: &Self::Value) -> $crate::datev::field::Result<String> {
                Ok(match value { $($name::$variant => $code,)+ }.to_owned())
            }
        }
    };
}

pub(super) use codes;

/// Tests a non-empty sequence of ASCII digits.
pub(super) fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// DATEV's expression notation defines word characters as ASCII only.
fn word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Lexical rules for identifiers and free text. Empty strings denote absence.
#[derive(Clone, Copy)]
pub(super) enum Rule {
    /// Quoted text with a character limit.
    Text(usize),
    /// Alphanumeric identifier, possibly including underscores.
    Word(usize),
    /// Batch designation, including date separators.
    Description,
    /// Cost centre with embedded spaces.
    CostCentre,
    /// Document reference with a restricted punctuation alphabet.
    Document,
    /// Fixed length uppercase code.
    Upper(usize),
    /// Country prefix and optional VAT identifier.
    VatId,
    /// Quoted numeric key, retaining leading zeros.
    Key(usize),
    /// Unquoted numeric identifier with inclusive width bounds.
    Digits(usize, usize),
    /// Nonzero numeric identifier of bounded length.
    Nonzero(usize),
}

impl Rule {
    /// Checks the non-empty case without converting numeric identifiers.
    fn valid(self, s: &str) -> bool {
        match self {
            Self::Text(max) => s.chars().count() <= max,
            Self::Word(max) => s.len() <= max && s.bytes().all(word),
            Self::Description => {
                s.chars().count() <= 30
                    && s.chars()
                        .all(|c| c.is_alphanumeric() || "_.-/ ".contains(c))
            }
            Self::CostCentre => s.len() <= 36 && s.bytes().all(|b| word(b) || b == b' '),
            Self::Document => {
                s.len() <= 36 && s.bytes().all(|b| word(b) || b"$&%*+-/".contains(&b))
            }
            Self::Upper(n) => s.len() == n && s.bytes().all(|b| b.is_ascii_uppercase()),
            Self::VatId => {
                s.len() <= 15
                    && s.get(..2).is_some_and(|p| Self::Upper(2).valid(p))
                    && s.bytes().all(|b| b.is_ascii_alphanumeric())
            }
            Self::Key(max) => digits(s) && s.len() <= max,
            Self::Digits(min, max) => digits(s) && (min..=max).contains(&s.len()),
            Self::Nonzero(max) => digits(s) && s.len() <= max && s.bytes().any(|b| b != b'0'),
        }
    }
}

impl Codec for Rule {
    type Value = String;

    fn quoted(&self) -> bool {
        !matches!(self, Self::Digits(..) | Self::Nonzero(_))
    }

    fn parse(&self, s: &str) -> Result<String> {
        if s.is_empty() || self.valid(s) {
            Ok(s.to_owned())
        } else {
            Err("invalid field syntax or length")
        }
    }

    fn format(&self, value: &String) -> Result<String> {
        self.parse(value)
    }
}

/// An unquoted binary flag.
pub(super) struct Flag;

impl Codec for Flag {
    type Value = bool;

    fn quoted(&self) -> bool {
        false
    }

    fn parse(&self, s: &str) -> Result<bool> {
        match s {
            "0" => Ok(false),
            "1" => Ok(true),
            _ => Err("expected 0 or 1"),
        }
    }

    fn format(&self, value: &bool) -> Result<String> {
        Ok(u8::from(*value).to_string())
    }
}

/// Account fields parameterized by the header's general ledger width.
pub(super) enum Account {
    /// A positive account number. Personal accounts have one more digit.
    Standard(u8),
    /// Field 101 requires at least four digits, except for DATEV's unused `0`.
    Advance(u8),
}

impl Codec for Account {
    type Value = u32;

    fn quoted(&self) -> bool {
        false
    }

    fn parse(&self, s: &str) -> Result<u32> {
        if matches!(self, Self::Advance(_)) && s == "0" {
            return Ok(0);
        }
        let widths = match *self {
            Self::Standard(width) => 1..=usize::from(width) + 1,
            Self::Advance(width) => 4..=usize::from(width),
        };
        if !widths.contains(&s.len()) || !digits(s) {
            return Err("invalid account number or width");
        }
        s.parse::<u32>()
            .ok()
            .filter(|&number| number != 0)
            .ok_or("expected a positive account number")
    }

    fn format(&self, value: &u32) -> Result<String> {
        let s = match self {
            Self::Advance(_) if *value != 0 => format!("{value:04}"),
            _ => value.to_string(),
        };
        self.parse(&s)?;
        Ok(s)
    }
}

/// A physical count, as distinct from a numeric identifier.
pub(super) struct Units;

impl Codec for Units {
    type Value = u32;

    fn quoted(&self) -> bool {
        false
    }

    fn parse(&self, s: &str) -> Result<u32> {
        if digits(s) && s.len() <= 8 {
            return s.parse().map_err(|_| "invalid unit count");
        }
        Err("expected one to eight digits")
    }

    fn format(&self, value: &u32) -> Result<String> {
        if *value > 99_999_999 {
            return Err("unit count too large");
        }
        Ok(value.to_string())
    }
}

/// Unsigned decimal layouts with exact, bounded scales.
#[derive(Clone, Copy)]
pub(super) enum Amount {
    /// Positive transaction or base amount.
    Turnover,
    /// Positive discount.
    Discount,
    /// Positive exchange rate.
    Rate,
    /// Tax percentage.
    Tax,
    /// EU origin and destination percentages use two integer digits.
    EuTax,
    /// Cost quantity.
    Quantity,
    /// Agricultural weight.
    Weight,
}

impl Amount {
    /// Returns integer width, minimum and maximum fractional width.
    fn widths(self) -> (usize, usize, usize) {
        match self {
            Self::Turnover => (10, 2, 2),
            Self::Discount | Self::Weight => (8, 2, 2),
            Self::Rate => (4, 2, 6),
            Self::Tax | Self::EuTax => (2, 2, 2),
            Self::Quantity => (12, 4, 4),
        }
    }

    /// Checks restrictions shared by textual and typed amounts.
    fn check(self, value: &Decimal) -> Result<()> {
        if value.is_sign_negative()
            || (value.is_zero() && matches!(self, Self::Turnover | Self::Rate | Self::Discount))
        {
            return Err("invalid amount sign or zero");
        }
        Ok(())
    }
}

impl Codec for Amount {
    type Value = Decimal;

    fn quoted(&self) -> bool {
        false
    }

    fn parse(&self, s: &str) -> Result<Decimal> {
        let (width, min, max) = self.widths();
        // DATEV's example also exports whole turnovers and quantities.
        let whole = match s.split_once(',') {
            Some((whole, part)) if digits(part) && (min..=max).contains(&part.len()) => whole,
            None if matches!(self, Self::Turnover | Self::Quantity) => s,
            _ => return Err("invalid decimal scale"),
        };
        if !digits(whole) || whole.len() > width {
            return Err("invalid decimal integer part");
        }
        let value = Decimal::from_str_exact(&s.replace(',', ".")).map_err(|_| "invalid decimal")?;
        self.check(&value)?;
        Ok(value)
    }

    fn format(&self, value: &Decimal) -> Result<String> {
        self.check(value)?;
        let (width, min, max) = self.widths();
        let scale = value.scale() as usize;
        if scale > max {
            return Err("excess decimal precision");
        }
        let precision = min.max(scale);
        let s = format!("{value:.precision$}");
        if s.len() > width + 1 + precision {
            return Err("decimal integer part too large");
        }
        let mut s = s.replace('.', ",");
        if matches!(self, Self::EuTax) && s.len() == 4 {
            s.insert(0, '0');
        }
        Ok(s)
    }
}

/// Four-digit municipal assessment year.
pub(super) struct Year;

impl Codec for Year {
    type Value = u16;

    fn quoted(&self) -> bool {
        false
    }

    fn parse(&self, s: &str) -> Result<u16> {
        if s.len() == 4
            && digits(s)
            && let Ok(year @ 2000..=2099) = s.parse()
        {
            return Ok(year);
        }
        Err("expected a year from 2000 to 2099")
    }

    fn format(&self, value: &u16) -> Result<String> {
        let s = value.to_string();
        self.parse(&s)?;
        Ok(s)
    }
}

/// Complete calendar dates, in metadata or booking order.
pub(super) enum Calendar {
    /// Year, month, day.
    Header,
    /// Day, month, year.
    Booking,
}

impl Calendar {
    /// Selects the order of the eight date digits.
    fn pattern(&self) -> &'static str {
        match self {
            Self::Header => "%Y%m%d",
            Self::Booking => "%d%m%Y",
        }
    }
}

impl Codec for Calendar {
    type Value = Date;

    fn quoted(&self) -> bool {
        false
    }

    fn parse(&self, s: &str) -> Result<Date> {
        if s.len() == 8
            && digits(s)
            && let Ok(date) = Date::strptime(self.pattern(), s)
            && (2000..=2099).contains(&date.year())
        {
            return Ok(date);
        }
        Err("invalid calendar date")
    }

    fn format(&self, value: &Date) -> Result<String> {
        if !(2000..=2099).contains(&value.year()) {
            return Err("date outside 2000-2099");
        }
        Ok(value.strftime(self.pattern()).to_string())
    }
}

/// Local export time at millisecond precision.
pub(super) struct Created;

impl Codec for Created {
    type Value = DateTime;

    fn quoted(&self) -> bool {
        false
    }

    fn parse(&self, s: &str) -> Result<DateTime> {
        if s.len() != 17 || !digits(s) || !s.starts_with("20") || &s[12..14] > "59" {
            return Err("invalid creation timestamp");
        }
        DateTime::strptime("%Y%m%d%H%M%S%f", s).map_err(|_| "invalid creation timestamp")
    }

    fn format(&self, value: &DateTime) -> Result<String> {
        if !(2000..=2099).contains(&value.year())
            || value.microsecond() != 0
            || value.nanosecond() != 0
        {
            return Err("timestamp outside 2000-2099 or finer than milliseconds");
        }
        Ok(value.strftime("%Y%m%d%H%M%S%3f").to_string())
    }
}
