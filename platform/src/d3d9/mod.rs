//! Direct3D 9Ex wrapper objects.
//!
//! The game gets neopatch's own `IDirect3D9` and `IDirect3DDevice9`, which forward to real 9Ex objects and hide the Ex interfaces.
//! The device wrapper owns a framebuffer-sized render target that the game sees as its back buffer. The real swap chain follows
//! the display plan. If the system supports it, the frames of a windowed or borderless device go through a DXGI swap chain instead.
//!
//! `GetSwapChain` returns the real swap chain without a wrapper. Presenting through it skips the filtering and pacing.
//! While frames go through DXGI, it is a dummy on a hidden window, so nothing presented through it is shown.
//!
//! We don't import `Direct3DCreate9Ex` because Windows could not load neopatch at all if there were a plain Direct3D 9 `d3d9.dll`
//! beside the game. Instead, the boot looks for the name in the module's export table (see [`supports_ex`]),
//! and the entry point is resolved when the game creates Direct3D, outside of `DllMain`.
//!
//! The game's `Direct3DCreate9` call is rewritten to [`hook_direct3d_create9`]. This hook cannot chain to a tool's hook on the import
//! (e.g. thcrap's): such a hook works on the plain `IDirect3D9` returned by the real export, but the game must get the 9Ex wrapper,
//! so the tool's device hooks do not apply.

mod bindings;
mod device_window;
mod failure;
mod forwarders;
mod layout;
mod overrides;
mod presenter;
mod scale_pass;
mod shaders;
mod state;
pub(crate) mod wrapper;

pub(crate) use failure::{D3DERR_INVALIDCALL, D3DERR_NOTAVAILABLE, filled, note_failure};
pub(crate) use layout::{Layout, bytes_per_pixel};
pub(crate) use overrides::{lockable_back_buffer, poll_in_flight};

use failure::made;
use wrapper::new_d3d9;

use crate::Hex;
use crate::fnptr::module_export;
use crate::hooks::call_site::CallSiteImport;
use crate::modules::{exports_by_name, file_exports_by_name};
use crate::render_entry::direct3d_creating;
use neopatch_policy::display::Filter;
use std::ffi::c_void;
use std::path::Path;
use std::ptr::{NonNull, null_mut};
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use tracing::{error, info, warn};
use windows::Win32::Graphics::Direct3D9::{D3D_SDK_VERSION, IDirect3D9Ex};
use windows::core::HRESULT;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows_sys::w;

type Direct3DCreate9Fn = unsafe extern "system" fn(u32) -> *mut c_void;
type Direct3DCreate9ExFn = unsafe extern "system" fn(u32, *mut Option<IDirect3D9Ex>) -> HRESULT;

/// The pixel shader for each [`Filter`].
struct FilterShaders<S> {
    /// Takes one sample at the pixel's center. Used with the point sampler.
    integer: S,
    /// Averages the texels covered by a pixel with 1 tap. Used with the linear sampler.
    magnify: S,
    /// Averages the texels covered by a pixel with 4 taps. Used with the linear sampler.
    minify: S,
}

impl<S> FilterShaders<S> {
    const fn get(&self, filter: Filter) -> &S {
        match filter {
            Filter::Integer => &self.integer,
            Filter::Magnify => &self.magnify,
            Filter::Minify => &self.minify,
        }
    }
}

/// The GPU thread priority for both the game's Direct3D 9 device and the presenter's Direct3D 11 device. This is the highest priority.
const GPU_THREAD_PRIORITY: i32 = 7;

/// The `d3d9.dll` that the boot found to export `Direct3DCreate9Ex`. Null if there is none.
/// [`create_ex`] uses this module even if another one with the same name is loaded later.
static D3D9: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

/// Whether there is a `d3d9.dll` beside the game that is not a readable 32-bit library (e.g. a 64-bit one).
/// A load by name would find this file first, so [`create_wrapped`] loads the system's library instead.
static NOT_LIBRARY: AtomicBool = AtomicBool::new(false);

/// Whether the process' `d3d9.dll` supports Direct3D 9Ex.
///
/// This looks for `Direct3DCreate9Ex` in the export table of the loaded `d3d9.dll`. If none is loaded, then this reads the file
/// in `install_dir`, which a later load would find first (see [`create_wrapped`]). This only happens for Direct3D 8 games,
/// since Direct3D 9 games import the library. The system's own library always has the export.
///
/// This is safe in `DllMain` because nothing is resolved. `GetProcAddress` on a forwarded export would load the forwarder's target.
pub(crate) fn supports_ex(install_dir: &Path) -> bool {
    let module = unsafe { GetModuleHandleW(w!("d3d9.dll")) };
    if module.is_null() {
        let beside = install_dir.join("d3d9.dll");
        let exported = file_exports_by_name(&beside, b"Direct3DCreate9Ex");
        NOT_LIBRARY.store(exported.is_none() && beside.exists(), Ordering::Relaxed);
        return exported != Some(false);
    }
    // SAFETY: The handle is that of a loaded module, which stays loaded since the game imports it.
    let exported = unsafe { exports_by_name(module, b"Direct3DCreate9Ex") };
    if exported {
        D3D9.store(module, Ordering::Relaxed);
    }
    exported
}

/// Calls [`try_create_ex`] and logs an error. Returns `None` on failure, in which case the caller gives the game a null pointer
/// and the game reports that Direct3D failed. There is no fallback because the patches already applied assume a 9Ex device.
unsafe fn create_ex(sdk_version: u32) -> Option<IDirect3D9Ex> {
    let created = unsafe { try_create_ex(sdk_version) };
    if let Err(hr) = &created {
        error!(kind = "d3d9ex_create_failed", hr = %Hex(hr.0));
    }
    created.ok()
}

/// The `d3d9.dll` found by the boot, else the one loaded now. Null if there is neither.
fn mapped() -> *mut c_void {
    let found = D3D9.load(Ordering::Relaxed);
    if found.is_null() {
        unsafe { GetModuleHandleW(w!("d3d9.dll")) }
    } else {
        found
    }
}

/// Calls `Direct3DCreate9Ex` from the loaded `d3d9.dll`. Returns `D3DERR_NOTAVAILABLE` if there is no such library or export.
unsafe fn try_create_ex(sdk_version: u32) -> Result<IDirect3D9Ex, HRESULT> {
    // SAFETY: The export with this name has this signature. It transfers one reference to the object that it outputs.
    let create =
        unsafe { module_export::<Direct3DCreate9ExFn>(mapped(), c"Direct3DCreate9Ex") }.ok_or(D3DERR_NOTAVAILABLE)?;
    made(|d3d| unsafe { create(sdk_version, d3d) }.ok())
}

/// Creates a wrapped `IDirect3D9Ex` for the Direct3D 8 translation.
/// Direct3D 8 games don't import `d3d9.dll`, so it is loaded here if needed.
pub(crate) unsafe fn create_wrapped() -> Option<NonNull<c_void>> {
    if mapped().is_null() {
        let flags = if NOT_LIBRARY.load(Ordering::Relaxed) {
            warn!(kind = "d3d9_beside_skipped");
            LOAD_LIBRARY_SEARCH_SYSTEM32
        } else {
            0
        };
        unsafe { LoadLibraryExW(w!("d3d9.dll"), null_mut(), flags) };
    }
    unsafe { create_ex(D3D_SDK_VERSION) }.map(new_d3d9)
}

/// The game's `Direct3DCreate9` import. Each call is rewritten to call [`hook_direct3d_create9`].
pub(crate) static DIRECT3D_CREATE9: CallSiteImport<Direct3DCreate9Fn> =
    CallSiteImport::new("Direct3DCreate9", hook_direct3d_create9);

/// Replaces the game's calls of `Direct3DCreate9`. Returns a wrapped `IDirect3D9Ex` as an `IDirect3D9`,
/// or null if Direct3D 9Ex cannot be created.
///
/// # Safety
///
/// This must only be called in place of `Direct3DCreate9`.
unsafe extern "system" fn hook_direct3d_create9(sdk_version: u32) -> *mut c_void {
    direct3d_creating();
    let Some(d3d) = (unsafe { create_ex(sdk_version) }) else {
        return null_mut();
    };
    let wrapped = new_d3d9(d3d);
    info!(kind = "d3d9_created", wrapper = format_args!("{wrapped:p}"),);
    wrapped.as_ptr()
}

#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;
