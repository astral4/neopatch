//! Checks of whether a device's query is done.

use crate::clock::clock_ticks;
use std::cmp::min;
use windows::Win32::Foundation::{ERROR_TIMEOUT, S_FALSE};
use windows::core::HRESULT;

/// How long checks do not flush, in milliseconds.
const FLUSH_AFTER_MS: i64 = 50;

/// The time limit in milliseconds. This guards against a hypothetical driver that neither finishes nor fails.
const LIMIT_MS: i64 = 10_000;

/// The most that the time between two checks counts for, in milliseconds.
const LONGEST_STEP_MS: i64 = 1_000;

/// The error of a device that is still not done at the time limit.
const SILENT: HRESULT = ERROR_TIMEOUT.to_hresult();

/// Whether a query's `answer` means that the device is done.
pub(super) fn query_done(answer: HRESULT) -> Result<bool, HRESULT> {
    if answer.is_err() {
        Err(answer)
    } else {
        Ok(answer != S_FALSE)
    }
}

/// Repeated checks of whether a device's query is done.
pub(super) struct QueryPoll {
    /// The time waited so far in clock ticks.
    waited: i64,
    /// The clock time of the last check, or of the start if there was none.
    checked: i64,
}

impl QueryPoll {
    /// Starts the time limit at the clock time `now`.
    pub(super) const fn new(now: i64) -> Self {
        Self { waited: 0, checked: now }
    }

    /// Checks once whether the device is done, at the clock time `now`.
    /// `ask` returns the answer of the device's query and is told whether to flush, which is only needed if the answer takes long.
    ///
    /// Returns the device's error if there is one, or [`SILENT`] if it is still not done at the time limit.
    pub(super) fn check(&mut self, now: i64, ask: impl FnOnce(bool) -> HRESULT) -> Result<bool, HRESULT> {
        self.waited += min(now - self.checked, clock_ticks(LONGEST_STEP_MS));
        self.checked = now;
        let done = query_done(ask(self.waited >= clock_ticks(FLUSH_AFTER_MS)))?;
        if !done && self.waited >= clock_ticks(LIMIT_MS) {
            return Err(SILENT);
        }
        Ok(done)
    }
}

#[cfg(test)]
mod tests {
    use super::{FLUSH_AFTER_MS, LIMIT_MS, QueryPoll, SILENT};
    use crate::clock::clock_ticks;
    use crate::d3d9::failure::D3DERR_DEVICELOST;
    use windows::Win32::Foundation::{S_FALSE, S_OK};
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED;
    use windows::core::HRESULT;

    const HOUR_MS: i64 = 3_600_000;

    #[test]
    fn answers_of_device() {
        for (answer, expected) in [
            (S_OK, Ok(true)),
            (HRESULT(2), Ok(true)),
            (S_FALSE, Ok(false)),
            (D3DERR_DEVICELOST, Err(D3DERR_DEVICELOST)),
            (DXGI_ERROR_DEVICE_REMOVED, Err(DXGI_ERROR_DEVICE_REMOVED)),
        ] {
            assert_eq!(QueryPoll::new(0).check(0, |_| answer), expected, "{answer:?}");
        }
    }

    #[test]
    fn silent_device() {
        let mut poll = QueryPoll::new(0);
        for ms in 1..LIMIT_MS {
            let done = poll.check(clock_ticks(ms), |flush| {
                assert_eq!(flush, ms >= FLUSH_AFTER_MS, "{ms}");
                S_FALSE
            });
            assert_eq!(done, Ok(false), "{ms}");
        }

        assert!(SILENT.is_err());
        assert_eq!(poll.check(clock_ticks(LIMIT_MS), |_| S_FALSE), Err(SILENT));
        assert_eq!(poll.check(clock_ticks(LIMIT_MS), |_| S_OK), Ok(true));
    }

    #[test]
    fn pause_between_checks() {
        for before in [0, 100] {
            let mut poll = QueryPoll::new(0);
            for ms in [before, before + HOUR_MS, before + HOUR_MS + 1] {
                assert_eq!(poll.check(clock_ticks(ms), |_| S_FALSE), Ok(false), "{ms}");
            }
        }
    }
}
