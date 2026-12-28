//! Device methods that are not simply forwarded.
//!
//! - Creation and reset try each rung of the attempt ladder. See [`create`].
//! - A present makes the swap chain follow the window's client area, then shows the frame or sends it to the presenter. See [`present`].
//! - `GetBackBuffer` returns the owned, framebuffer-sized render target.
//! - Methods that take a pool translate the managed pool, which Direct3D 9Ex lacks. See [`pool`].
//! - A format check replaces adapter formats refused by Direct3D 9Ex. See [`d3d9_check_device_format`].
//! - The adapter's display mode is never reported with a 16-bit format. See [`d3d9_get_adapter_display_mode`].
//!
//! The device state must not be borrowed during a call that may run the game's window procedure: `CreateDeviceEx`, `ResetEx`, `ShowWindow`,
//! `SetWindowPos`, `PresentEx`, and the presenter's calls that create, present, resize, or release its swap chain or hidden window.
//! Under Wine and on Windows, `PresentEx` and DXGI haven't been observed to send anything to the window, but we don't rely on this.

mod create;
mod formats;
mod ladder;
mod params;
mod pool;
mod present;

pub(crate) use present::poll_in_flight;

#[cfg(test)]
pub(super) use create::test_hooks;
#[cfg(test)]
pub(super) use present::last_sender;

pub(super) use create::{d3d9_create_device, device_reset};
pub(super) use formats::{d3d9_check_device_format, d3d9_get_adapter_display_mode};
pub(super) use pool::{device_create_texture, translate_pool};
pub(super) use present::{clear_sender, device_present};

use super::failure::{D3DERR_INVALIDCALL, filled};
use super::forwarders::dev_GetBackBuffer;
use super::wrapper::{DeviceWrapper, real_device};
use crate::com::{Wrapper as _, give};
use crate::thread::MainToken;
use std::ffi::c_void;
use windows::Win32::Foundation::S_OK;
use windows::Win32::Graphics::Direct3D9::{D3DBACKBUFFER_TYPE, D3DPRESENTFLAG_LOCKABLE_BACKBUFFER};
use windows::core::{HRESULT, Interface as _};

/// `GetBackBuffer`. See [`back_buffer`].
pub(super) unsafe extern "system" fn device_get_back_buffer(
    this: *mut c_void,
    swap_chain: u32,
    index: u32,
    kind: D3DBACKBUFFER_TYPE,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return D3DERR_INVALIDCALL;
    }
    unsafe { back_buffer(this, swap_chain, index, kind, out) }.0
}

/// Writes a reference to a back buffer to `out`. Returns whether it is the owned render target.
///
/// For back buffer 0 of swap chain 0, this is the owned render target, so the game and its overlays see a framebuffer-sized surface.
/// Otherwise, or if there is no owned target or this is not the render thread, this is the swap chain's own back buffer.
///
/// # Safety
///
/// `this` must be a live device wrapper. `out` must be writable.
unsafe fn back_buffer(
    this: *mut c_void,
    swap_chain: u32,
    index: u32,
    kind: D3DBACKBUFFER_TYPE,
    out: *mut *mut c_void,
) -> (HRESULT, bool) {
    if swap_chain == 0
        && index == 0
        && let Some(state) = unsafe { DeviceWrapper::from_ptr(this) }.state()
        && let Some(tok) = MainToken::current()
    {
        let st = state.borrow(&tok);
        if let Some(owned) = st.owned.as_ref() {
            unsafe { *out = owned.rt.clone().into_raw() };
            return (S_OK, true);
        }
    }
    (unsafe { dev_GetBackBuffer(this, swap_chain, index, kind, out) }, false)
}

/// Writes a reference to back buffer `index` of the device's swap chain to `out`. Returns whether the game can lock the back buffer.
/// The owned render target is always lockable. A swap chain's own back buffer is only lockable if the swap chain was created that way.
///
/// # Safety
///
/// `this` must be a live device wrapper. `out` must be writable.
pub(crate) unsafe fn lockable_back_buffer(
    this: *mut c_void,
    index: u32,
    kind: D3DBACKBUFFER_TYPE,
    out: *mut *mut c_void,
) -> (HRESULT, bool) {
    let get_pp = || {
        let swap_chain = unsafe { real_device(this).GetSwapChain(0) }?;
        filled(|pp| unsafe { swap_chain.GetPresentParameters(pp) })
    };

    let (hr, owned) = unsafe { back_buffer(this, 0, index, kind, out) };
    let lockable = owned || hr.is_ok() && get_pp().is_ok_and(|pp| pp.Flags & D3DPRESENTFLAG_LOCKABLE_BACKBUFFER != 0);
    (hr, lockable)
}

/// `GetDirect3D`. Returns the wrapper that created the device instead of the real object.
pub(super) unsafe extern "system" fn device_get_direct3d(this: *mut c_void, out: *mut *mut c_void) -> HRESULT {
    unsafe { give(DeviceWrapper::from_ptr(this).d3d9.as_ptr(), out, D3DERR_INVALIDCALL) }
}
