//! Direct3D 9 wrapper objects.

use super::forwarders::{D3D9_VTBL, DEVICE_VTBL};
use super::overrides::clear_sender;
use super::state::DeviceState;
use crate::com::{Header, Ref, Wrapper, boxed, into_non_null};
use crate::thread::MainRefCell;
use std::ffi::c_void;
use std::ptr::NonNull;
use windows::Win32::Graphics::Direct3D9::{IDirect3D9, IDirect3D9Ex, IDirect3DDevice9, IDirect3DDevice9Ex};
use windows::core::{GUID, IUnknown, Interface as _};

#[cfg(test)]
use crate::com::fake::Fake;
#[cfg(test)]
use crate::com::release;

#[repr(C)]
pub(super) struct D3d9Wrapper {
    header: Header,
}

// SAFETY: The struct is `#[repr(C)]` and its first field is the header.
unsafe impl Wrapper for D3d9Wrapper {
    const FREED: Option<&'static str> = Some("d3d9_wrapper_freed");
    const OURS: &'static [GUID] = &[IUnknown::IID, IDirect3D9::IID];
    /// Hidden because a real pointer would bypass the wrapper.
    /// Also, D3DX9 checks for Direct3D 9Ex before calling `CreateTexture` and refuses `D3DPOOL_MANAGED` on a device that has it.
    const HIDDEN: &'static [GUID] = &[IDirect3D9Ex::IID];
}

#[repr(C)]
pub(super) struct DeviceWrapper {
    header: Header,
    /// The [`D3d9Wrapper`] that created this device. Returned by `GetDirect3D`.
    pub(super) d3d9: Ref<D3d9Wrapper>,
    /// The state of a planned device; i.e. one created on the render thread. `None` for any other device,
    /// which still gets a wrapper (for pool translation and hidden Ex interfaces) but presents as the game requested.
    state: Option<MainRefCell<DeviceState>>,
}

// SAFETY: The struct is `#[repr(C)]` and its first field is the header.
unsafe impl Wrapper for DeviceWrapper {
    const FREED: Option<&'static str> = Some("device_wrapper_freed");
    const OURS: &'static [GUID] = &[IUnknown::IID, IDirect3DDevice9::IID];
    /// See [`D3d9Wrapper::HIDDEN`].
    const HIDDEN: &'static [GUID] = &[IDirect3DDevice9Ex::IID];
}

impl Drop for DeviceWrapper {
    /// Releases what was created on the device before the device itself. The fields are then dropped in order:
    /// the real device, the wrapper that created it, and the state with its hidden window.
    fn drop(&mut self) {
        clear_sender(self);
        if let Some(state) = self.state.as_mut() {
            DeviceState::release(state);
        }
    }
}

impl DeviceWrapper {
    /// The device's state. Returns `None` if the device is unplanned.
    pub(super) const fn state(&self) -> Option<&MainRefCell<DeviceState>> {
        self.state.as_ref()
    }
}

/// Wraps a real `IDirect3D9Ex`, taking ownership of its reference.
pub(super) fn new_d3d9(real: IDirect3D9Ex) -> NonNull<c_void> {
    boxed(D3d9Wrapper {
        header: Header::new(NonNull::from_ref(&D3D9_VTBL).cast(), into_non_null(real)),
    })
}

/// Wraps a real device created by the wrapper `d3d9`, taking ownership of the device's reference.
/// `state` should be `Some` if the device is planned.
///
/// # Safety
///
/// `d3d9` must be a live `D3d9Wrapper`.
pub(super) unsafe fn new_device(
    real: IDirect3DDevice9Ex,
    d3d9: *mut c_void,
    state: Option<DeviceState>,
) -> NonNull<c_void> {
    boxed(DeviceWrapper {
        header: Header::new(NonNull::from_ref(&DEVICE_VTBL).cast(), into_non_null(real)),
        d3d9: unsafe { Ref::new(d3d9) },
        state: state.map(MainRefCell::new),
    })
}

/// An unplanned device wrapper for the fake device `real`, created by a wrapper for a fake factory.
/// Takes ownership of a reference to `real`.
#[cfg(test)]
pub(crate) fn unplanned_device(real: NonNull<c_void>) -> NonNull<c_void> {
    let factory = new_d3d9(unsafe { IDirect3D9Ex::from_raw(Fake::bare().ptr()) });
    let device = unsafe { new_device(IDirect3DDevice9Ex::from_raw(real.as_ptr()), factory.as_ptr(), None) };
    // The device now holds a reference to the factory.
    unsafe { release::<D3d9Wrapper>(factory.as_ptr()) };
    device
}

/// The real device of a device wrapper.
///
/// # Safety
///
/// `this` must be a live `DeviceWrapper`.
pub(super) unsafe fn real_device(this: *mut c_void) -> &'static IDirect3DDevice9Ex {
    let w = unsafe { DeviceWrapper::from_ptr(this) };
    // SAFETY: The header owns a reference to a real `IDirect3DDevice9Ex` for the wrapper's lifetime.
    unsafe { IDirect3DDevice9Ex::from_raw_borrowed(w.header.inner_slot()) }.unwrap()
}

/// The real `IDirect3D9Ex` of a wrapper.
///
/// # Safety
///
/// `this` must be a live `D3d9Wrapper`.
pub(super) unsafe fn real_d3d9(this: *mut c_void) -> &'static IDirect3D9Ex {
    let h = unsafe { &*this.cast::<Header>() };
    unsafe { IDirect3D9Ex::from_raw_borrowed(h.inner_slot()) }.unwrap()
}
