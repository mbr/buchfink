//! Reconcile payment initiation totals without buffering earlier groups.

use rust_decimal::Decimal;

use super::Error;

/// Running totals and the position of the next payment group.
#[derive(Clone, Copy)]
pub(crate) struct Progress {
    /// One-based payment group number for diagnostics.
    pub(crate) next: usize,
    /// Transactions left according to the header.
    remaining: u64,
    /// Requested control sum, if present.
    expected: Option<Decimal>,
    /// Accumulated magnitude when checking the header control sum.
    sum: Decimal,
}

impl Progress {
    /// Rejects an empty message before opening the writer.
    pub(crate) fn new(count: u64, expected: Option<Decimal>) -> Result<Self, Error> {
        if count == 0 {
            return Err(Error::Invalid {
                record: 0,
                reason: "empty payment message",
            });
        }
        Ok(Self {
            next: 1,
            remaining: count,
            expected,
            sum: Decimal::ZERO,
        })
    }

    /// Associates an error with the next expected group.
    pub(crate) fn invalid(&self, reason: &'static str) -> Error {
        Error::Invalid {
            record: self.next,
            reason,
        }
    }

    /// Checks the group before committing it to either stream.
    pub(crate) fn advance(
        mut self,
        declared: Option<u64>,
        control: Option<Decimal>,
        amounts: impl ExactSizeIterator<Item = Decimal>,
    ) -> Result<Self, Error> {
        let count = amounts.len() as u64;
        if count == 0 || count > self.remaining || declared.is_some_and(|n| n != count) {
            return Err(self.invalid("inconsistent transaction count"));
        }
        self.remaining -= count;
        if let Some(limit) = control.or(self.expected) {
            // Every partial sum is bounded by an 18-digit control sum. With
            // at most five fractional digits, addition cannot round.
            let mut sum = Decimal::ZERO;
            for amount in amounts {
                sum += amount;
                if sum > limit {
                    return Err(self.invalid("control sum exceeded"));
                }
            }
            if control.is_some_and(|expected| expected != sum) {
                return Err(self.invalid("inconsistent payment control sum"));
            }
            if let Some(expected) = self.expected {
                self.sum += sum;
                if self.sum > expected || (self.remaining == 0 && self.sum != expected) {
                    return Err(self.invalid("inconsistent message control sum"));
                }
            }
        }
        self.next += 1;
        Ok(self)
    }

    /// Requires every declared transaction and at least one group.
    pub(crate) fn finish(&self) -> Result<(), Error> {
        if self.remaining != 0 {
            return Err(self.invalid("missing payment group or transactions"));
        }
        Ok(())
    }
}
