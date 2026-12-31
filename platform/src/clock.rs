//! The clock and the pacer's timer.

use neopatch_policy::stats::stats_due as is_due;
use std::cmp::max;
use std::fmt::{Display, Formatter, Result as FmtResult};
use std::hint::spin_loop;
use std::num::NonZero;
use std::os::windows::io::{AsRawHandle as _, HandleOrNull, OwnedHandle};
use std::ptr::null;
use std::sync::LazyLock;
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE, SetWaitableTimer, TIMER_ALL_ACCESS,
    WaitForSingleObject,
};

/// The number of clock ticks per second. This is constant while the system runs.
pub(crate) fn frequency() -> NonZero<i64> {
    static FREQUENCY: LazyLock<NonZero<i64>> = LazyLock::new(|| {
        let mut freq = 0;
        unsafe { QueryPerformanceFrequency(&raw mut freq) };
        // This is documented to always succeed.
        NonZero::new(freq).unwrap()
    });
    *FREQUENCY
}

/// The current clock value.
pub(crate) fn now() -> i64 {
    let mut t = 0;
    unsafe { QueryPerformanceCounter(&raw mut t) };
    t
}

/// Converts clock ticks to milliseconds.
#[expect(clippy::cast_precision_loss)]
pub(crate) fn millis(ticks: i64) -> f64 {
    ticks as f64 * 1000. / frequency().get() as f64
}

/// Converts milliseconds to clock ticks.
pub(crate) fn clock_ticks(millis: i64) -> i64 {
    frequency().get() / 1000 * millis
}

/// A duration in clock ticks. Displayed in milliseconds with 3 decimal places.
pub(crate) struct Millis(pub(crate) i64);

impl Display for Millis {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        write!(f, "{:.3}", millis(self.0))
    }
}

/// Whether the statistics interval that started at `since` has ended by `now`.
pub(crate) fn stats_due(since: i64, now: i64) -> bool {
    is_due(since, now, frequency())
}

/// How early the timer in [`Timer::sleep_until`] is set to go off, in units of 100 ns. The remaining time is spent spinning.
///
/// This represents a margin of 1 ms.
const SAFETY_MARGIN_100NS: i64 = 10_000;

/// Converts clock ticks to units of 100 ns. Returns 0 for a negative duration.
fn ticks_to_100ns(ticks: i64) -> i64 {
    // This cannot overflow since the pacer waits for at most one period, which is 1 second at the lowest rate.
    max(ticks, 0) * 10_000_000 / frequency().get()
}

/// The pacer's timer.
pub(crate) struct Timer(OwnedHandle);

impl Timer {
    pub(crate) fn new() -> Self {
        let h =
            unsafe { CreateWaitableTimerExW(null(), null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS) };
        // SAFETY: The returned handle is either null or owned by the caller.
        let h = unsafe { HandleOrNull::from_raw_handle(h) };
        // The flag requires Windows 10 1803, which is the minimum supported version. Wine ignores it.
        Self(h.try_into().unwrap())
    }

    /// Waits until the clock reaches `target`. Returns the first clock value at or after `target`.
    ///
    /// This waits on the timer for most of the time and then spins.
    pub(crate) fn sleep_until(&self, target: i64) -> i64 {
        let timer = self.0.as_raw_handle();
        // A negative value is relative to the current time. The timer is not set if the deadline is within the margin.
        let due = SAFETY_MARGIN_100NS - ticks_to_100ns(target - now());
        // Waiting on a timer that was not set would never end.
        if due < 0 && unsafe { SetWaitableTimer(timer, &raw const due, 0, None, null(), 0) } != 0 {
            unsafe { WaitForSingleObject(timer, INFINITE) };
        }
        loop {
            let reading = now();
            if reading >= target {
                return reading;
            }
            spin_loop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Timer, clock_ticks, frequency, now, ticks_to_100ns};

    #[test]
    fn conversion_to_100ns() {
        assert_eq!(ticks_to_100ns(-5), 0);
        assert_eq!(ticks_to_100ns(frequency().get()), 10_000_000);
    }

    #[test]
    fn wait_until_deadline() {
        let timer = Timer::new();
        for ahead in [clock_ticks(10), -1] {
            let target = now() + ahead;
            let woke = timer.sleep_until(target);
            assert!(woke >= target, "{ahead}");
            assert!(now() >= woke, "{ahead}");
        }
    }
}
