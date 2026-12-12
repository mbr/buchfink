//! ISO calendar dates and local date-times with optional offsets.

use std::{
    fmt::{self, Display},
    str::FromStr,
};

use jiff::{civil::Date, fmt::temporal::DateTimeParser};

use super::Timestamp;

/// Restricts Jiff's more general parser to complete ISO calendar dates.
pub(crate) fn calendar_date(value: &str) -> Result<Date, &'static str> {
    let date: Date = value.parse().map_err(|_| "invalid calendar date")?;
    if date.year() < 1 || date.to_string() != value {
        return Err("expected YYYY-MM-DD");
    }
    Ok(date)
}

impl FromStr for Timestamp {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let invalid = "invalid ISO date-time";
        let (day, time) = value.split_once('T').ok_or(invalid)?;
        calendar_date(day)?;
        let (clock, zone) = time.split_at(time.find(['Z', '+', '-']).unwrap_or(time.len()));
        let (hms, fraction) = clock.split_once('.').unwrap_or((clock, "0"));
        if !matches!(hms.as_bytes(), [_, _, b':', _, _, b':', _, _])
            || hms.ends_with("60")
            || fraction.is_empty()
            || !fraction.bytes().all(|b| b.is_ascii_digit())
            || fraction.len() > 9
            || !matches!(
                zone.as_bytes(),
                [] | [b'Z'] | [b'+' | b'-', _, _, b':', _, _]
            )
        {
            return Err(invalid);
        }
        let pieces = DateTimeParser::new()
            .parse_pieces(value)
            .map_err(|_| invalid)?;
        let result = Self {
            local: pieces.date().to_datetime(pieces.time().ok_or(invalid)?),
            offset: pieces.to_numeric_offset(),
        };
        result.validate()?;
        Ok(result)
    }
}

impl Timestamp {
    /// Checks the XML Schema time zone range and minute precision.
    pub(crate) fn validate(self) -> Result<(), &'static str> {
        if self.local.year() < 1
            || self.offset.is_some_and(|offset| {
                offset.seconds().abs() > 14 * 3600 || offset.seconds() % 60 != 0
            })
        {
            return Err("date-time outside supported range");
        }
        Ok(())
    }
}

impl Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.local)?;
        if let Some(offset) = self.offset {
            let seconds = offset.seconds();
            let sign = if seconds < 0 { '-' } else { '+' };
            let minutes = seconds.abs() / 60;
            write!(f, "{sign}{:02}:{:02}", minutes / 60, minutes % 60)?;
        }
        Ok(())
    }
}
