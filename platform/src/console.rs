//! Ctrl signal handling.

use crate::log::flush;
use crate::window::main_hwnd;
use std::cmp::max;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{Builder, sleep};
use std::time::Duration;
use tracing::{info, warn};
use windows_sys::Win32::Foundation::{GetLastError, STATUS_CONTROL_C_EXIT};
use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::System::Threading::{ExitProcess, GetCurrentProcess, TerminateProcess};
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
use windows_sys::core::BOOL;

const HANDLED: BOOL = 1;
const UNHANDLED: BOOL = 0;

/// How long a quit has to finish before another break ends the process.
const FORCE_AFTER_MS: u64 = 3000;

/// The `GetTickCount64` value when the game was asked to close. 0 before then.
static QUIT_REQUESTED_AT: AtomicU64 = AtomicU64::new(0);
/// Whether the process is already set to end after [`FORCE_AFTER_MS`].
static FORCE_ARMED: AtomicBool = AtomicBool::new(false);

/// Installs the console control handler. This should be called after logging is initialized.
pub(crate) fn install() {
    if unsafe { SetConsoleCtrlHandler(Some(handler), 1) } == 0 {
        warn!(kind = "console_ctrl_handler_install_failed");
    }
}

unsafe extern "system" fn handler(ctrl_type: u32) -> BOOL {
    if !matches!(ctrl_type, CTRL_C_EVENT | CTRL_BREAK_EVENT) {
        return UNHANDLED;
    }
    let now = unsafe { GetTickCount64() };
    match since_request(now) {
        None => request_close(ctrl_type, now),
        // The game is closing, so the process ends after the remaining time.
        Some(ms) if ms < FORCE_AFTER_MS => {
            let remaining_ms = FORCE_AFTER_MS - ms;
            if FORCE_ARMED.swap(true, Ordering::Relaxed) {
                info!(kind = "console_ctrl_force_already_armed", ctrl_type);
                return HANDLED;
            }
            info!(kind = "console_ctrl_force_armed", ctrl_type, remaining_ms);
            force_exit_after(ctrl_type, Duration::from_millis(remaining_ms))
        }
        Some(_) => force_exit(ctrl_type),
    }
}

/// Milliseconds from the close request to `now`. Returns `None` if there was no request.
fn since_request(now: u64) -> Option<u64> {
    match QUIT_REQUESTED_AT.load(Ordering::Relaxed) {
        0 => None,
        // Another thread may have stored a later time than `now`.
        at => Some(now.saturating_sub(at)),
    }
}

/// Asks the game to close through its window. If the game has no window yet, then it has nothing to save,
/// so the break is left to the system's default handler, which ends the process.
fn request_close(ctrl_type: u32, now: u64) -> BOOL {
    let Some(hwnd) = main_hwnd() else {
        info!(kind = "console_ctrl_no_window", ctrl_type);
        flush();
        return UNHANDLED;
    };
    let posted = unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) } != 0;
    let os_error = if posted { 0 } else { unsafe { GetLastError() } };
    // A failed post still counts as a request. The window may already be closing or its queue may be full.
    QUIT_REQUESTED_AT.store(max(now, 1), Ordering::Relaxed);
    if posted {
        info!(kind = "console_ctrl_close_posted", ctrl_type);
    } else {
        info!(kind = "console_ctrl_post_failed", ctrl_type, os_error);
    }
    HANDLED
}

/// Ends the process after `wait`. This waits on a separate thread because the system calls handlers while holding its console lock,
/// so waiting in the handler would block later breaks and any console function calls in the process.
/// The handler only waits if the thread could not be created.
fn force_exit_after(ctrl_type: u32, wait: Duration) -> BOOL {
    let spawned = Builder::new()
        .name("neopatch-console-force".into())
        // The default stack size is 2 MiB, but this thread only writes to the log.
        .stack_size(64 * 1024)
        .spawn(move || {
            sleep(wait);
            force_exit(ctrl_type);
        });
    match spawned {
        Ok(_) => HANDLED,
        Err(error) => {
            warn!(kind = "console_ctrl_force_thread_failed", ctrl_type, %error);
            sleep(wait);
            force_exit(ctrl_type)
        }
    }
}

/// Ends the process.
fn force_exit(ctrl_type: u32) -> ! {
    const CODE: u32 = STATUS_CONTROL_C_EXIT.cast_unsigned();

    let since_ms = since_request(unsafe { GetTickCount64() });
    warn!(kind = "console_ctrl_forced_exit", ctrl_type, since_ms);
    flush();
    unsafe { TerminateProcess(GetCurrentProcess(), CODE) };
    // The call above is not expected to return. This is how the system's default handler ends the process.
    unsafe { ExitProcess(CODE) }
}
