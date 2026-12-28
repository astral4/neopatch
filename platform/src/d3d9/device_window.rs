//! Logic for the window that a device is created for.

use crate::screen::{client_size, window_ex_style, window_style};
use crate::system::wine_version;
use crate::thread::MainToken;
use crate::window::switch::in_place;
use crate::window::{adopt_main, main_hwnd};
use neopatch_policy::display::NonEmptySize;
use std::process::id as process_id;
use tracing::{info, warn};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetWindowThreadProcessId, IsWindow, IsWindowVisible, SW_SHOW, SWP_NOACTIVATE, ShowWindow, ShowWindowAsync, WS_CHILD,
};

/// Whether `hwnd` is a live top-level window.
fn is_top_level(hwnd: HWND) -> bool {
    (unsafe { IsWindow(hwnd) }) != 0 && window_style(hwnd) & WS_CHILD == 0
}

/// The ID of the thread that owns `hwnd` if it is a top-level window of this process. Otherwise, returns `None`.
fn owner(hwnd: HWND) -> Option<u32> {
    if hwnd.is_null() {
        return None;
    }
    if !is_top_level(hwnd) {
        warn!(kind = "device_window_not_top_level", hwnd = format_args!("{hwnd:p}"));
        return None;
    }
    let mut pid = 0;
    let owner_tid = unsafe { GetWindowThreadProcessId(hwnd, &raw mut pid) };
    if pid != process_id() {
        warn!(kind = "device_window_foreign", hwnd = format_args!("{hwnd:p}"), pid);
        return None;
    }
    Some(owner_tid)
}

/// The window that Direct3D presents a device into. It is the game's window if it is a top-level window of this process.
/// Direct3D still presents into any other window, but its size is not read, it is not shown, and it does not get a presenter.
#[derive(Clone, Copy)]
pub(super) struct DeviceWindow {
    hwnd: HWND,
    /// The ID of the thread that owns the window. `None` if this is not the game's window.
    owner_tid: Option<u32>,
}

impl DeviceWindow {
    /// The window of a device with the focus window `focus` and the parameter `hDeviceWindow`. This is `hDeviceWindow`
    /// if there is one, else the focus window. The games pass their window as the focus window and leave `hDeviceWindow` null.
    pub(super) fn new(focus: HWND, device_window: HWND) -> Self {
        let hwnd = if device_window.is_null() { focus } else { device_window };
        Self { hwnd, owner_tid: owner(hwnd) }
    }

    pub(super) const fn hwnd(self) -> HWND {
        self.hwnd
    }

    /// Whether the calling thread owns the window. Returns `None` if this is not the game's window.
    ///
    /// On other threads, any call that sends a message to the window waits for the owner,
    /// which may itself be waiting for the render thread during device creation.
    pub(super) fn on_owner_thread(self) -> Option<bool> {
        self.owner_tid.map(|tid| tid == unsafe { GetCurrentThreadId() })
    }

    /// The size of the client area. Returns `None` if this is not the game's window,
    /// or if the size cannot be read or is empty (e.g. the window is minimized).
    pub(super) fn client_size(self) -> Option<NonEmptySize> {
        self.owner_tid?;
        client_size(self.hwnd).and_then(NonEmptySize::new)
    }

    /// Notes that a planned device is created for this window and makes it the main window if there is none.
    /// This does nothing unless it is the game's window.
    pub(super) fn note(self) {
        let hwnd = self.hwnd;
        if self.owner_tid.is_none() || main_hwnd() == Some(hwnd) {
            return;
        }
        adopt_main(hwnd);
        // If the creation hook did not shape the window (e.g. the game renders into another top-level window),
        // then the window keeps the game's shape. Its procedure is not hooked, so the window has none of the behavior
        // in `crate::window::switch` (e.g. th11–th20 can change their own display mode).
        warn!(
            kind = "device_window_unshaped",
            hwnd = format_args!("{hwnd:p}"),
            style = format_args!("{:#x}", window_style(hwnd)),
            ex_style = format_args!("{:#x}", window_ex_style(hwnd)),
            client = self.client_size().map(display),
        );
    }

    /// Has Wine drop the surface it made for the window's own drawing. This is called once Direct3D draws into the window.
    ///
    /// Wine keeps a window's GDI output in a surface, which it copies to the screen when the window's thread reads messages
    /// or when the window is exposed. It does not make a surface for a window that Direct3D draws into,
    /// but a window that already had one keeps it until its position is next updated.
    /// Until then, the surface can be copied over a frame. It is blank (white) unless the game drew into it.
    ///
    /// This does nothing if the calling thread does not own the window.
    pub(super) fn drop_gdi_surface(self, _tok: &mut MainToken) {
        if wine_version().is_some() && self.on_owner_thread() == Some(true) {
            in_place(self.hwnd, SWP_NOACTIVATE);
        }
    }

    /// Shows the game's window if it is hidden and Direct3D would have shown it. This is the case if the game requested fullscreen,
    /// since neopatch may have created a windowed device instead, or if the device is fullscreen.
    /// Native Direct3D 9Ex does not show the window for the first fullscreen device, but Wine and DXVK do.
    ///
    /// If the calling thread does not own the window, then the call is posted to avoid waiting for that thread's message loop.
    /// The window is shown once its thread handles messages. (Wine's own Direct3D uses a helper thread for the same reason.)
    pub(super) fn reveal(self, _tok: &mut MainToken, game_fullscreen: bool, device_fullscreen: bool) {
        let hwnd = self.hwnd;
        let Some(on_owner_thread) = self.on_owner_thread() else {
            return;
        };
        if !(game_fullscreen || device_fullscreen) || unsafe { IsWindowVisible(hwnd) } != 0 {
            return;
        }
        let posted = !on_owner_thread;
        if posted {
            unsafe { ShowWindowAsync(hwnd, SW_SHOW) };
        } else {
            unsafe { ShowWindow(hwnd, SW_SHOW) };
        }
        info!(
            kind = "device_window_revealed",
            hwnd = format_args!("{hwnd:p}"),
            game_fullscreen,
            device_fullscreen,
            posted,
        );
    }
}
