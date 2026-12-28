//! Direct3D 8 translated to Direct3D 9Ex.
//!
//! D3D8 games don't import `d3d9.dll`, so it is loaded when the game calls `Direct3DCreate8` (see [`crate::d3d9::create_wrapped`]).
//! If the loaded copy lacks `Direct3DCreate9Ex`, then the game is told that Direct3D could not be created.
//! Their `Direct3DCreate8` call is rewritten to [`hook_direct3d_create8`], which never calls `d3d8.dll`.
//! Instead, it gives the game neopatch's own `IDirect3D8` on top of the same wrapped `IDirect3D9Ex` that D3D9 games get.
//! State reads back as the game wrote it.
//!
//! The generator puts each method of each D3D8 interface into one of three groups based on both versions' headers.
//! `forwarders.rs` lists them.
//!
//! - Translated ([`overrides`]): methods whose form differs in D3D9, and methods that take or return an object.
//! - Forwarded ([`crate::com::forward!`]): methods that exist in D3D9 with the same name and arguments.
//!   These jump straight to the D3D9 method. Most of the fixed-function pipeline is forwarded.
//! - Refused ([`refuse8`]): methods that fail and log their name once. These are for shaders (whose bytecode and declarations
//!   would have to be rewritten), cube and volume textures, additional swap chains, recorded state blocks,
//!   and changes of render target. The capabilities given to the game include none of these (see [`types::Caps8::from_9`]).
//!
//! Some deliberate differences from `d3d8.dll`:
//!
//! - `Reset` keeps all resources, state blocks, and state because a D3D9Ex device does. Only the index binding is cleared.
//! - Resources requested in the managed pool describe themselves as dynamic default-pool resources.
//! - A texture's level counts its own references, not the texture's.

mod forwarders;
mod overrides;
mod types;
mod wrapper;

use wrapper::new_d3d8;

use crate::d3d9::create_wrapped;
use crate::hooks::call_site::CallSiteImport;
use crate::render_entry::direct3d_creating;
use std::ffi::c_void;
use std::ptr::null_mut;
use tracing::info;

type Direct3DCreate8Fn = unsafe extern "system" fn(u32) -> *mut c_void;

/// The game's `Direct3DCreate8` import. Its call sites are rewritten to [`hook_direct3d_create8`].
/// A tool's hook on the import is bypassed, so the tool's device hooks do not apply.
pub(crate) static DIRECT3D_CREATE8: CallSiteImport<Direct3DCreate8Fn> =
    CallSiteImport::new("Direct3DCreate8", hook_direct3d_create8);

/// The replacement for the game's `Direct3DCreate8` call. Returns an `IDirect3D8` on top of a wrapped `IDirect3D9Ex`.
/// Returns null if Direct3D 9Ex cannot be created; the game then reports that Direct3D failed.
///
/// The SDK version (120 in th06/th07; 220 in th08 onward) identifies the `d3d8.dll` that the game was built for.
///
/// # Safety
///
/// This must only be called in place of `Direct3DCreate8`.
unsafe extern "system" fn hook_direct3d_create8(sdk_version: u32) -> *mut c_void {
    direct3d_creating();
    let Some(d3d9) = (unsafe { create_wrapped() }) else {
        return null_mut();
    };
    let wrapped = new_d3d8(d3d9);
    info!(
        kind = "d3d8_created",
        wrapper = format_args!("{wrapped:p}"),
        sdk_version,
    );
    wrapped.as_ptr()
}

/// Defines a refused method. It returns `$failure`, writes null to the `clears` pointers, and logs its name on the first call.
/// This is logged as an error because the game may not handle the failure.
macro_rules! refuse8 {
    ($name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty, $failure:expr, $method:literal $(clears [$($out:ident),+])? $(,)?) => {
        unsafe extern "system" fn $name(_this: *mut c_void $(, $arg: $ty)*) -> $ret {
            $($(
                if !$out.is_null() {
                    unsafe { *$out = ::std::ptr::null_mut() };
                }
            )+)?
            $crate::log_once! {
                ::tracing::error!(kind = "d3d8_method_refused", method = $method);
            }
            $failure
        }
    };
}

use refuse8;

#[cfg(test)]
mod tests;
