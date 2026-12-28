//! `dinput8.dll` proxy. This loads System32's `dinput8.dll` and forwards to its export.
//!
//! If `[input] dpad` is enabled in a booted session, then the DirectInput object that the game creates is wrapped (see [`wrapper`]).
//! Devices created through it are wrapped as well, so joystick reads fold the D-pad into the stick (see [`overrides`]).
//!
//! The export wraps the ANSI interface for any caller. Games up to th18.5 request this interface.
//! The wide interface (th19, th20) is only wrapped for the game's own call, which is rewritten to [`hook_direct_input8_create`].
//! This is because Wine's winmm joystick code also requests the wide interface from this proxy,
//! and its reads reach the game through `joyGetPosEx`, which already folds the D-pad (see [`crate::joystick`]).

mod forwarders;
mod overrides;
mod wrapper;

use wrapper::new_direct_input;

use crate::fnptr::module_export;
use crate::hooks::call_site::CallSiteHook;
use crate::session::booted;
use std::ffi::c_void;
use std::ptr::{NonNull, null_mut};
use std::sync::LazyLock;
use tracing::info;
use windows::Win32::Devices::HumanInterfaceDevice::{IDirectInput8A, IDirectInput8W};
use windows::core::{GUID as WinGUID, Interface as _};
use windows_sys::Win32::Foundation::{E_FAIL, HINSTANCE, MAX_PATH};
use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::core::{GUID, HRESULT};

type DirectInput8CreateFn =
    unsafe extern "system" fn(HINSTANCE, u32, *const GUID, *mut *mut c_void, *mut c_void) -> HRESULT;

static REAL: LazyLock<Option<DirectInput8CreateFn>> = LazyLock::new(load_system_dinput8);

/// The `DirectInput8Create` call of a game that requests the wide interface. The call site is rewritten to [`hook_direct_input8_create`].
///
/// The game imports this proxy's export, so the call reaches [`forward`] unless a tool has replaced the import slot.
/// Games that request the ANSI interface have no such site. Their import is not watched, and they call the export directly.
pub(crate) static DIRECT_INPUT8_CREATE: CallSiteHook<DirectInput8CreateFn> =
    CallSiteHook::new("DirectInput8Create", forward, hook_direct_input8_create);

/// The export. This forwards to the real `DirectInput8Create` and wraps the created `IDirectInput8A` if the session folds the D-pad.
/// Otherwise, the game gets the real object. Returns `E_FAIL` and sets `*out` to null if System32's export cannot be resolved.
///
/// # Safety
///
/// The pointer arguments must be valid according to the documentation of `DirectInput8Create`.
pub unsafe extern "system" fn forward(
    hinst: HINSTANCE,
    version: u32,
    riid: *const GUID,
    out: *mut *mut c_void,
    outer: *mut c_void,
) -> HRESULT {
    let Some(real) = *REAL else {
        // COM requires the out pointer to be null on failure.
        if let Some(out) = unsafe { out.as_mut() } {
            *out = null_mut();
        }
        return E_FAIL;
    };
    let hr = unsafe { real(hinst, version, riid, out, outer) };
    unsafe { wrap_created(hr, version, riid, out, outer, IDirectInput8A::IID) };
    hr
}

/// The replacement for the game's `DirectInput8Create` call. This calls the game's import slot and wraps the created `IDirectInput8W`.
///
/// # Safety
///
/// This must only be called by the game in place of the real import and with its arguments.
unsafe extern "system" fn hook_direct_input8_create(
    hinst: HINSTANCE,
    version: u32,
    riid: *const GUID,
    out: *mut *mut c_void,
    outer: *mut c_void,
) -> HRESULT {
    let hr = unsafe { DIRECT_INPUT8_CREATE.forward()(hinst, version, riid, out, outer) };
    unsafe { wrap_created(hr, version, riid, out, outer, IDirectInput8W::IID) };
    hr
}

/// Loads System32's `dinput8.dll`.
fn load_system_dinput8() -> Option<DirectInput8CreateFn> {
    // We use the full path because the bare name could refer to neopatch.
    let mut dir = [0; MAX_PATH as usize];
    let len = unsafe { GetSystemDirectoryW(dir.as_mut_ptr(), MAX_PATH) } as usize;
    if len == 0 || len >= dir.len() {
        return None;
    }
    let path: Vec<_> = dir[..len]
        .iter()
        .copied()
        .chain("\\dinput8.dll\0".encode_utf16())
        .collect();
    let dll = unsafe { LoadLibraryW(path.as_ptr()) };
    // SAFETY: The export with this name has this signature.
    unsafe { module_export(dll, c"DirectInput8Create") }
}

/// Wraps the object that `DirectInput8Create` wrote to `out` if the call succeeded, the session folds the D-pad,
/// and the requested interface is `wrapped`.
///
/// # Safety
///
/// The arguments must be those of the call that returned `hr`.
unsafe fn wrap_created(
    hr: HRESULT,
    version: u32,
    riid: *const GUID,
    out: *mut *mut c_void,
    outer: *mut c_void,
    wrapped: WinGUID,
) {
    // An aggregated object delegates to its outer object. A wrapper in between would break this.
    if hr >= 0
        && booted().is_some_and(|s| s.config.input.dpad)
        && outer.is_null()
        // SAFETY: Both crates' GUIDs have the same `#[repr(C)]` layout.
        && let Some(iid) = unsafe { riid.cast::<WinGUID>().as_ref() }
        && *iid == wrapped
        && let Some(out) = unsafe { out.as_mut() }
        && let Some(real) = NonNull::new(*out)
    {
        *out = new_direct_input(real, wrapped).as_ptr();
        info!(
            kind = "dinput8_wrapped",
            version = format_args!("{version:#x}"),
            wide = wrapped == IDirectInput8W::IID,
            wrapper = format_args!("{:p}", *out),
        );
    }
}
