//! Use the same country and currency codes in DATEV and CAMT records.
//!
//! Use [`Currency::EUR`] or [`Currency::USD`] directly. For other currencies,
//! call [`Currency::new`]. Both types check spelling, not whether a code is
//! currently assigned, so you can also read historical data.
//!
//! ```
//! use buchfink::code::{Country, Currency};
//!
//! let currency = Currency::new("CHF")?;
//! let country = Country::new("CH")?;
//! assert!(Currency::new("chf").is_err());
//! # Ok::<(), &'static str>(())
//! ```

use std::{fmt, str::FromStr};

/// Defines distinct fixed-width codes without allocating for each record.
macro_rules! code {
    ($(#[$doc:meta])* $name:ident, $size:literal, $error:literal) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Eq, Hash, Ord, PartialEq, PartialOrd)]
        pub struct $name([u8; $size]);

        impl $name {
            /// Returns an error for the wrong number of letters, lowercase
            /// letters or non-ASCII input. Whitespace is not trimmed.
            pub fn new(code: &str) -> Result<Self, &'static str> {
                let bytes: [u8; $size] = code.as_bytes().try_into().map_err(|_| $error)?;
                if !bytes.iter().all(u8::is_ascii_uppercase) {
                    return Err($error);
                }
                Ok(Self(bytes))
            }

            /// Returns the original spelling.
            pub fn as_str(&self) -> &str {
                str::from_utf8(&self.0).expect("ASCII code")
            }
        }

        impl FromStr for $name {
            type Err = &'static str;

            fn from_str(code: &str) -> Result<Self, Self::Err> {
                Self::new(code)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_tuple(stringify!($name)).field(&self.as_str()).finish()
            }
        }
    };
}

code! {
    /// A three-letter currency code, for example `EUR` or `USD`.
    Currency, 3, "expected a three-letter currency code"
}

impl Currency {
    /// Euro.
    pub const EUR: Self = Self(*b"EUR");
    /// US dollar.
    pub const USD: Self = Self(*b"USD");
}

code! {
    /// A two-letter country code, for example `DE`.
    Country, 2, "expected a two-letter country code"
}
