//! Process tunables.

use crate::hooks::iat::IatHook;
use crate::hooks::pass::Pass;
use crate::log_at;
use windows_sys::Win32::Graphics::Gdi::{HDC, VREFRESH};
use windows_sys::Win32::Media::{MMSYSERR_NOERROR, timeBeginPeriod};

static REAL_TIME_BEGIN_PERIOD: IatHook<unsafe extern "system" fn(u32) -> u32> = IatHook::new("timeBeginPeriod");

static REAL_TIME_END_PERIOD: IatHook<unsafe extern "system" fn(u32) -> u32> = IatHook::new("timeEndPeriod");

static REAL_GET_DEVICE_CAPS: IatHook<unsafe extern "system" fn(HDC, i32) -> i32> = IatHook::new("GetDeviceCaps");

extern "system" fn stub_time_period(_period: u32) -> u32 {
    MMSYSERR_NOERROR
}

unsafe extern "system" fn hook_get_device_caps(hdc: HDC, index: i32) -> i32 {
    if index == VREFRESH.cast_signed() {
        return 60;
    }
    unsafe { REAL_GET_DEVICE_CAPS.original()(hdc, index) }
}

/// Sets the timer resolution to 1 ms and makes the game see a refresh rate of 60 Hz.
///
/// If the resolution was set, then the game's own `timeBeginPeriod` and `timeEndPeriod` calls are ignored.
/// Requests are counted per process, so an unmatched `timeEndPeriod` call by the game would cancel ours.
/// The pacer's high-resolution timer doesn't depend on this resolution, but the game's own `Sleep` calls do.
///
/// th14–th17 read the refresh rate after creating or resetting the device. In exclusive fullscreen, which uses the desktop's refresh rate,
/// any value other than 60 makes them release the device and try the next size in a table. They accept any value in their second pass,
/// but this wastes several devices.
pub(crate) fn install(pass: &Pass) {
    let pin_ok = unsafe { timeBeginPeriod(1) } == MMSYSERR_NOERROR;
    // SAFETY: Each hook is declared with its import's type.
    let begin = pin_ok && unsafe { REAL_TIME_BEGIN_PERIOD.install(stub_time_period, pass) };
    let end = pin_ok && unsafe { REAL_TIME_END_PERIOD.install(stub_time_period, pass) };
    log_at!(pin_ok && begin == end => info / warn,
        kind = "timer_period_stubs",
        pin_ok,
        begin_period = begin,
        end_period = end,
    );
    unsafe { REAL_GET_DEVICE_CAPS.install(hook_get_device_caps, pass) };
}
