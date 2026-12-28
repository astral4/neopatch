//! Utilities for periodic statistics.

use std::cmp::max;
use std::num::NonZero;

/// The length of a statistics interval in seconds.
const INTERVAL_SECS: i64 = 10;

/// Whether the statistics interval that started at `since` has ended by `now`, on a clock of `freq` ticks per second.
#[must_use]
pub const fn stats_due(since: i64, now: i64, freq: NonZero<i64>) -> bool {
    now - since >= INTERVAL_SECS * freq.get()
}

/// The count, sum, and maximum of durations in clock ticks.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Tally {
    count: u32,
    sum: i64,
    max: i64,
}

impl Tally {
    pub fn add(&mut self, ticks: i64) {
        self.count += 1;
        self.sum += ticks;
        self.max = max(self.max, ticks);
    }

    #[must_use]
    pub const fn count(&self) -> u32 {
        self.count
    }

    /// The mean duration. Returns 0 if nothing was added.
    #[must_use]
    pub fn mean(&self) -> i64 {
        self.sum.checked_div(i64::from(self.count)).unwrap_or(0)
    }

    #[must_use]
    pub const fn max(&self) -> i64 {
        self.max
    }
}

#[cfg(test)]
mod tests {
    use super::{Tally, stats_due};
    use std::num::NonZero;

    #[test]
    fn interval_length() {
        let freq = NonZero::new(1_000).unwrap();
        assert!(!stats_due(500, 500 + 9_999, freq));
        assert!(stats_due(500, 500 + 10_000, freq));
    }

    #[test]
    fn tally_values() {
        let mut t = Tally::default();
        assert_eq!((t.count(), t.mean(), t.max()), (0, 0, 0));
        for v in [10, 40, 25] {
            t.add(v);
        }
        assert_eq!((t.count(), t.mean(), t.max()), (3, 25, 40));
    }
}
