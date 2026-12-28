//! The hidden window for Direct3D 9's own swap chain while DXGI presents into the game's window.
//!
//! A window can only have one flip-model swap chain, and not alongside a swap chain of another Direct3D version.
//! A Direct3D 9 device cannot exist without a swap chain, so it gets a dummy swap chain of 1 pixel
//! on a window that is never shown or presented to.

use crate::d3d9::failure::Failure;
use crate::modules::host_module;
use neopatch_policy::display::{NonEmptySize, Size};
use std::ptr::{null, null_mut};
use std::sync::LazyLock;
use windows::core::HRESULT;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, PostMessageW, RegisterClassW, WM_CLOSE, WNDCLASSW, WS_POPUP,
};
use windows_sys::core::PCWSTR;
use windows_sys::w;

/// The window class of dummy windows.
const CLASS: PCWSTR = w!("neopatch.dummy");

/// A top-level window that is never shown. It is created on the render thread and destroyed when dropped.
/// The game's message loop dispatches its messages.
pub(in crate::d3d9) struct DummyWindow {
    hwnd: HWND,
    /// The thread that created the window. Only this thread can destroy it.
    owner_tid: u32,
}

impl DummyWindow {
    /// The size of the window and its swap chain.
    // The size doesn't matter since the swap chain is unused, but Direct3D 9 interprets 0 as the size of the window's client area.
    pub(in crate::d3d9) const SIZE: NonEmptySize = NonEmptySize::new(Size { w: 1, h: 1 }).unwrap();

    /// Creates a hidden window.
    pub(in crate::d3d9) fn create() -> Result<Self, Failure> {
        // The class is registered once per process. If this fails, then creating the window fails as well unless the class already exists.
        static REGISTERED: LazyLock<u16> = LazyLock::new(|| {
            let class = WNDCLASSW {
                lpfnWndProc: Some(DefWindowProcW),
                hInstance: host_module(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            unsafe { RegisterClassW(&raw const class) }
        });

        _ = *REGISTERED;
        let (w, h) = Self::SIZE.get().to_i32();
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                CLASS,
                w!("neopatch"),
                WS_POPUP,
                0,
                0,
                w,
                h,
                null_mut(),
                null_mut(),
                host_module(),
                null(),
            )
        };
        if hwnd.is_null() {
            // The thread's last error must be read before another call overwrites it.
            Failure::at("dummy_window", Err(HRESULT::from_thread()))
        } else {
            Ok(Self { hwnd, owner_tid: unsafe { GetCurrentThreadId() } })
        }
    }

    pub(in crate::d3d9) const fn hwnd(&self) -> HWND {
        self.hwnd
    }
}

impl Drop for DummyWindow {
    /// Destroys the window. Other threads cannot destroy it, so they post `WM_CLOSE` instead,
    /// which makes the default procedure destroy it.
    fn drop(&mut self) {
        if self.owner_tid == unsafe { GetCurrentThreadId() } {
            unsafe { DestroyWindow(self.hwnd) };
        } else {
            unsafe { PostMessageW(self.hwnd, WM_CLOSE, 0, 0) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::DummyWindow;
    use crate::screen::client_size;
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsWindow, IsWindowVisible};

    #[test]
    fn dummy_window_lifetime() {
        let dummy = DummyWindow::create().unwrap();
        let hwnd = dummy.hwnd();

        assert_eq!(client_size(hwnd), Some(DummyWindow::SIZE.get()));
        assert_eq!(unsafe { IsWindowVisible(hwnd) }, 0);

        let other = DummyWindow::create().unwrap();
        assert_ne!(other.hwnd(), hwnd);

        drop(dummy);
        assert_eq!(unsafe { IsWindow(hwnd) }, 0);
        assert_ne!(unsafe { IsWindow(other.hwnd()) }, 0);
    }
}
