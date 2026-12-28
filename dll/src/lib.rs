//! `dinput8.dll` proxy that boots neopatch on process attach and forwards `DirectInput8Create`.

use neopatch_platform::{boot, dinput8};
use std::ffi::c_void;
use windows_sys::Win32::Foundation::{HINSTANCE, HMODULE};
use windows_sys::Win32::System::SystemServices::{DLL_PROCESS_ATTACH, DLL_PROCESS_DETACH};
use windows_sys::core::{GUID, HRESULT};

#[unsafe(no_mangle)]
unsafe extern "system" fn DllMain(hinst: HINSTANCE, reason: u32, reserved: *mut c_void) -> i32 {
    match reason {
        DLL_PROCESS_ATTACH => unsafe { boot::attach(hinst as HMODULE) },
        // A non-null `reserved` indicates that the process is exiting.
        DLL_PROCESS_DETACH => boot::detach(!reserved.is_null()),
        _ => {}
    }
    1
}

#[unsafe(no_mangle)]
unsafe extern "system" fn DirectInput8Create(
    hinst: HINSTANCE,
    version: u32,
    riid: *const GUID,
    out: *mut *mut c_void,
    outer: *mut c_void,
) -> HRESULT {
    unsafe { dinput8::forward(hinst, version, riid, out, outer) }
}
