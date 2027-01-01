//! Utilities shared by tests.

use crate::modules::host_module;
use crate::screen::Dpi;
use neopatch_policy::display::Rect;
use std::env::temp_dir;
use std::fs::{File, remove_dir_all};
use std::mem::DropGuard;
use std::path::PathBuf;
use std::process::id as process_id;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, RegisterClassW, USER_DEFAULT_SCREEN_DPI, WNDCLASSW, WNDPROC,
};
use windows_sys::w;

/// The DPI of a monitor at 100%. A DPI-unaware window always has this DPI.
pub(crate) const DPI: Dpi = Dpi::new(USER_DEFAULT_SCREEN_DPI).unwrap();

/// The lock on the screen held by this process. The system releases it when the process ends.
static SCREEN: OnceLock<File> = OnceLock::new();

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

fn screen_file() -> File {
    let path = temp_dir().join("neopatch_test_screen.lock");
    File::options().create(true).read(true).append(true).open(path).unwrap()
}

/// Waits until no other test has a window, then keeps other tests from creating one until this process ends.
///
/// This is for tests that simulate input. Under Wine, if the pointer enters another test's window, then that test's desktop
/// becomes the input desktop, and simulated input from any other desktop is refused.
///
/// # Panics
///
/// Panics if the process has already created a window.
pub(crate) fn claim_screen() {
    // The file is stored before it is locked because this would wait forever for a lock already held by the process.
    let file = SCREEN.try_insert(screen_file()).expect("the process has no window yet");
    file.lock().unwrap();
}

/// Creates a top-level window of the class `class`. This waits while another test has claimed the screen.
pub(crate) fn create_window(class: *const u16, ex_style: u32, style: u32, rect: Rect) -> HWND {
    SCREEN.get_or_init(|| {
        let file = screen_file();
        file.lock_shared().unwrap();
        file
    });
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
