//! Utilities for function pointers.

use std::ffi::CStr;
use std::mem::transmute_copy;
use std::ops::{FnAddr, FnPtr};
use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::LibraryLoader::GetProcAddress;

/// `raw` as the function pointer type `F`. Returns `None` if `raw` is null.
///
/// # Safety
///
/// `raw` must be null or the address of a function with `F`'s signature and calling convention.
/// It may also be a handle to such a function if the result is only passed back to the system.
pub(crate) unsafe fn raw_to_fn_ptr<F: FnPtr>(raw: *mut ()) -> Option<F> {
    if raw.is_null() {
        return None;
    }
    // SAFETY: Function pointers and data pointers have the same size here. Any value except null is valid for a function pointer.
    Some(unsafe { transmute_copy(&raw) })
}

/// The address of `f`, which is a function or a function pointer.
pub(crate) fn fn_ptr_to_raw<F: FnAddr>(f: F) -> *mut () {
    f.as_ptr().as_ptr().cast()
}

/// The address of `f` for code outside of Rust that calls it (e.g. the game's or the system's).
/// This exposes the pointer's provenance, unlike [`FnAddr::addr`].
pub(crate) fn exposed_addr<F: FnAddr>(f: F) -> usize {
    fn_ptr_to_raw(f).expose_provenance()
}

/// The export `name` of `module`. Returns `None` if `module` is null or has no such export.
///
/// # Safety
///
/// `F` must have the export's real signature.
pub(crate) unsafe fn module_export<F: FnPtr>(module: HMODULE, name: &CStr) -> Option<F> {
    if module.is_null() {
        return None;
    }
    let export = unsafe { GetProcAddress(module, name.as_ptr().cast()) }?;
    // SAFETY: The export has `F`'s signature per this function's contract.
    unsafe { raw_to_fn_ptr(fn_ptr_to_raw(export)) }
}

#[cfg(test)]
mod tests {
    use super::{fn_ptr_to_raw, raw_to_fn_ptr};
    use std::ptr::null_mut;

    extern "system" fn one() -> u32 {
        1
    }

    #[test]
    fn round_trip() {
        type F = unsafe extern "system" fn() -> u32;

        let raw = fn_ptr_to_raw(one);
        let back: F = unsafe { raw_to_fn_ptr(raw) }.unwrap();
        assert_eq!(unsafe { back() }, 1);

        assert!(unsafe { raw_to_fn_ptr::<F>(null_mut()) }.is_none());
    }
}
