//! The DPI awareness of the process and of the thread that creates the game's window.

use crate::log_at;
use tracing::info;
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use windows_sys::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    DPI_AWARENESS_PER_MONITOR_AWARE, DPI_AWARENESS_SYSTEM_AWARE, GetAwarenessFromDpiAwarenessContext,
    GetDpiAwarenessContextForProcess, GetThreadDpiAwarenessContext, SetProcessDpiAwarenessContext,
    SetThreadDpiAwarenessContext,
};

/// How the system handles monitor scales for the windows created by a thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DpiMode {
    /// Every monitor is reported to be at 100%. The system scales the window's picture to the monitor's scale, which blurs it.
    Unaware,
    /// Every monitor is reported to be at the system's scale, which is set at sign-in.
    /// The system scales the window's picture on monitors with another scale, which blurs it.
    System,
    /// Monitors are reported with their own scale. The window's frame keeps the scale it had at creation.
    PerMonitor,
    /// Monitors are reported with their own scale. The window's frame is redrawn at the scale of the monitor that the window is on.
    PerMonitorV2,
}

/// The mode of `context`. An invalid context counts as DPI unaware.
fn mode_of(context: DPI_AWARENESS_CONTEXT) -> DpiMode {
    let is_v2 = || unsafe { AreDpiAwarenessContextsEqual(context, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) } != 0;
    match unsafe { GetAwarenessFromDpiAwarenessContext(context) } {
        DPI_AWARENESS_SYSTEM_AWARE => DpiMode::System,
        DPI_AWARENESS_PER_MONITOR_AWARE if is_v2() => DpiMode::PerMonitorV2,
        DPI_AWARENESS_PER_MONITOR_AWARE => DpiMode::PerMonitor,
        _ => DpiMode::Unaware,
    }
}

/// The mode of the calling thread. This is the process' mode unless the thread was given its own.
fn thread_mode() -> DpiMode {
    mode_of(unsafe { GetThreadDpiAwarenessContext() })
}

/// The mode of the process, which its threads start in.
fn process_mode() -> DpiMode {
    mode_of(unsafe { GetDpiAwarenessContextForProcess(GetCurrentProcess()) })
}

/// Declares the process' context. Returns whether this succeeded. It fails if the process was already declared.
fn declare_process(context: DPI_AWARENESS_CONTEXT) -> bool {
    unsafe { SetProcessDpiAwarenessContext(context) != 0 }
}

/// Gives the calling thread its own context. Returns whether this succeeded.
fn declare_thread(context: DPI_AWARENESS_CONTEXT) -> bool {
    !unsafe { SetThreadDpiAwarenessContext(context) }.is_null()
}

/// Declares the process per-monitor v2 DPI aware. Window sizes and monitor rectangles are then in physical pixels.
/// This should be called at boot before the process has a window.
///
/// This has no effect if the process was already declared by a high-DPI override in the executable's compatibility properties
/// or by a library that ran earlier. [`settle_window_thread`] handles that case.
pub(crate) fn declare_process_dpi_awareness() {
    _ = declare_process(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    info!(kind = "dpi_awareness", mode = ?process_mode());
}

/// Sets the DPI mode of the calling thread, which is about to create the game's window.
///
/// The thread is declared per-monitor v2 aware regardless of any context it was given.
/// However, if both the process and the thread are DPI unaware, then the thread is left as is
/// because the player may have chosen this through a "System" override in the compatibility properties.
pub(super) fn settle_window_thread() {
    if process_mode() != DpiMode::Unaware || thread_mode() != DpiMode::Unaware {
        _ = declare_thread(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    // The mode is read from the thread because Wine reports per-monitor v2 windows as per-monitor v1.
    let mode = thread_mode();
    log_at!(mode == DpiMode::PerMonitorV2 => info / warn,
        kind = "window_dpi_awareness",
        mode = ?mode,
    );
}

#[cfg(test)]
mod tests {
    use super::{
        DpiMode, declare_process, declare_process_dpi_awareness, declare_thread, mode_of, settle_window_thread,
        thread_mode,
    };
    use crate::screen::{PlannedShape, monitor_dpi, plan, primary_monitor};
    use crate::session::Session;
    use neopatch_policy::config::{Config, Resolution};
    use std::ptr::{null_mut, without_provenance_mut};
    use std::thread::spawn;
    use windows_sys::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE as PER_MONITOR,
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 as PER_MONITOR_V2,
        DPI_AWARENESS_CONTEXT_SYSTEM_AWARE as SYSTEM_AWARE, DPI_AWARENESS_CONTEXT_UNAWARE as UNAWARE,
        DPI_AWARENESS_CONTEXT_UNAWARE_GDISCALED as UNAWARE_GDI_SCALED,
    };

    /// The calling thread's mode after [`settle_window_thread`].
    fn settled_mode() -> DpiMode {
        settle_window_thread();
        thread_mode()
    }

    /// The mode that a new thread starts in.
    fn new_thread_mode() -> DpiMode {
        spawn(thread_mode).join().unwrap()
    }

    #[test]
    fn dpi_modes_of_contexts() {
        for (context, mode) in [
            (UNAWARE, DpiMode::Unaware),
            (UNAWARE_GDI_SCALED, DpiMode::Unaware),
            (SYSTEM_AWARE, DpiMode::System),
            (PER_MONITOR, DpiMode::PerMonitor),
            (PER_MONITOR_V2, DpiMode::PerMonitorV2),
            // A system-aware context for a DPI of 144 (encoded from bit 8 onward).
            (without_provenance_mut(0x9011), DpiMode::System),
            (null_mut(), DpiMode::Unaware),
        ] {
            assert_eq!(mode_of(context), mode, "{context:?}");
        }
    }

    #[test]
    fn process_not_declared_first() {
        assert_eq!(thread_mode(), DpiMode::Unaware);
        declare_process_dpi_awareness();
        assert_eq!(thread_mode(), DpiMode::PerMonitorV2);
        assert_eq!(settled_mode(), DpiMode::PerMonitorV2);
        assert_eq!(new_thread_mode(), DpiMode::PerMonitorV2);
    }

    #[test]
    fn process_declared_system_aware_first() {
        assert!(declare_process(SYSTEM_AWARE));
        declare_process_dpi_awareness();
        assert_eq!(thread_mode(), DpiMode::System);
        assert_eq!(settled_mode(), DpiMode::PerMonitorV2);

        for context in [UNAWARE, PER_MONITOR] {
            assert!(declare_thread(context));
            assert_eq!(settled_mode(), DpiMode::PerMonitorV2, "{context:?}");
        }
        assert_eq!(new_thread_mode(), DpiMode::System);
    }

    #[test]
    fn process_declared_unaware_first() {
        assert!(declare_process(UNAWARE));
        declare_process_dpi_awareness();
        assert_eq!(settled_mode(), DpiMode::Unaware);
        assert_eq!(monitor_dpi(primary_monitor()).get(), 96);

        for context in [SYSTEM_AWARE, PER_MONITOR] {
            assert!(declare_thread(context));
            assert_eq!(settled_mode(), DpiMode::PerMonitorV2, "{context:?}");
        }
        assert_eq!(new_thread_mode(), DpiMode::Unaware);
    }

    #[test]
    fn thread_declared_unaware_first() {
        assert!(declare_thread(UNAWARE));
        declare_process_dpi_awareness();
        assert_eq!(thread_mode(), DpiMode::Unaware);
        assert_eq!(settled_mode(), DpiMode::PerMonitorV2);
        assert_eq!(new_thread_mode(), DpiMode::PerMonitorV2);
    }

    #[test]
    fn boot_on_another_thread() {
        // thprac starts the game suspended and first runs its own thread in it, so `DllMain` runs on that thread.
        assert!(declare_process(SYSTEM_AWARE));
        let booted_in = spawn(|| {
            declare_process_dpi_awareness();
            thread_mode()
        });
        assert_eq!(booted_in.join().unwrap(), DpiMode::System);

        let session = Session {
            config: Config::default(),
            resolution: Resolution::R640x480,
        };
        let planned = plan(&session).shape;
        assert_eq!(thread_mode(), DpiMode::PerMonitorV2);
        let dpi = monitor_dpi(primary_monitor());
        assert!(matches!(planned, PlannedShape::Window { sized_dpi, .. } if sized_dpi == dpi));
    }
}
