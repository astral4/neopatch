//! Utilities shared by tests.

use crate::modules::host_module;
use crate::screen::Dpi;
use neopatch_policy::display::Rect;
use std::env::temp_dir;
use std::fs::remove_dir_all;
use std::mem::DropGuard;
use std::path::PathBuf;
use std::process::id as process_id;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, RegisterClassW, USER_DEFAULT_SCREEN_DPI, WNDCLASSW, WNDPROC,
};
use windows_sys::w;

/// The DPI of a monitor at 100%. A DPI-unaware window always has this DPI.
pub(crate) const DPI: Dpi = Dpi::new(USER_DEFAULT_SCREEN_DPI).unwrap();

/// A path in the temporary directory where nothing exists yet. A directory made there is deleted when the path is dropped.
pub(crate) fn scratch(name: &str) -> DropGuard<PathBuf, impl FnOnce(PathBuf)> {
    let path = temp_dir().join(format!("neopatch_{name}_{}", process_id()));
    // A failed test ends its process without dropping anything.
    drop(remove_dir_all(&path));
    DropGuard::new(path, |path| drop(remove_dir_all(path)))
}

/// Registers the window class `name` with the window procedure `procedure`.
pub(crate) fn register_class(name: *const u16, procedure: WNDPROC) {
    let class = WNDCLASSW {
        lpfnWndProc: procedure,
        lpszClassName: name,
        hInstance: host_module(),
        ..WNDCLASSW::default()
    };
    assert_ne!(unsafe { RegisterClassW(&raw const class) }, 0);
}

/// Creates a top-level window of the class `class`.
pub(crate) fn create_window(class: *const u16, ex_style: u32, style: u32, rect: Rect) -> HWND {
    let (w, h) = rect.size().to_i32();
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            class,
            w!("game"),
            style,
            rect.x,
            rect.y,
            w,
            h,
            null_mut(),
            null_mut(),
            host_module(),
            null(),
        )
    };
    assert!(!hwnd.is_null(), "a top-level window can be created");
    hwnd
}
