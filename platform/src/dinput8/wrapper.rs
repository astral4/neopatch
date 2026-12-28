//! DirectInput wrapper objects.
//!
//! The same wrapper types are used for the ANSI and wide versions of an interface. Both versions have the same methods in the same order,
//! and the forwarders do not look at the arguments, so the vtables generated from the ANSI definitions also work for wide objects.
//! A wrapper only answers for the version it was created for.

use super::forwarders::{DEVICE_VTBL, DI_VTBL};
use crate::com::{Header, Wrapper, boxed};
use std::ffi::c_void;
use std::mem::offset_of;
use std::ptr::NonNull;
use std::sync::atomic::AtomicBool;
use windows::Win32::Devices::HumanInterfaceDevice::{
    IDirectInput8A_Vtbl, IDirectInput8W, IDirectInput8W_Vtbl, IDirectInputDevice8A, IDirectInputDevice8A_Vtbl,
    IDirectInputDevice8W, IDirectInputDevice8W_Vtbl,
};
use windows::core::{GUID, IUnknown, Interface as _};

// Both versions must have the same size and the same offsets of overridden methods.
const _: () = {
    assert!(size_of::<IDirectInput8A_Vtbl>() == size_of::<IDirectInput8W_Vtbl>());
    assert!(offset_of!(IDirectInput8A_Vtbl, CreateDevice) == offset_of!(IDirectInput8W_Vtbl, CreateDevice));
    assert!(size_of::<IDirectInputDevice8A_Vtbl>() == size_of::<IDirectInputDevice8W_Vtbl>());
    assert!(
        offset_of!(IDirectInputDevice8A_Vtbl, SetDataFormat) == offset_of!(IDirectInputDevice8W_Vtbl, SetDataFormat)
    );
    assert!(
        offset_of!(IDirectInputDevice8A_Vtbl, GetDeviceState) == offset_of!(IDirectInputDevice8W_Vtbl, GetDeviceState)
    );
    assert!(offset_of!(IDirectInputDevice8A_Vtbl, GetProperty) == offset_of!(IDirectInputDevice8W_Vtbl, GetProperty));
};

/// A wrapper of an `IDirectInput8A` or `IDirectInput8W`.
#[repr(C)]
pub(super) struct DiWrapper {
    header: Header,
    /// The interface of the wrapped object.
    interface: GUID,
}

// SAFETY: The struct is `#[repr(C)]` and its first field is the header.
unsafe impl Wrapper for DiWrapper {
    const FREED: Option<&'static str> = Some("dinput8_wrapper_freed");
    const OURS: &'static [GUID] = &[IUnknown::IID];

    /// Requests for the other version go to the real object, whose result is not wrapped.
    fn answers(&self, iid: &GUID) -> bool {
        Self::OURS.contains(iid) || *iid == self.interface
    }
}

/// A wrapper of an `IDirectInputDevice8A` or `IDirectInputDevice8W`.
#[repr(C)]
pub(super) struct DeviceWrapper {
    header: Header,
    /// The interface of the wrapped device.
    interface: GUID,
    /// Whether reads of the device's state fold the D-pad. This depends on the data format set by the game.
    pub(super) folds: AtomicBool,
}

// SAFETY: The struct is `#[repr(C)]` and its first field is the header.
unsafe impl Wrapper for DeviceWrapper {
    const FREED: Option<&'static str> = Some("dinput8_device_freed");
    const OURS: &'static [GUID] = &[IUnknown::IID];

    fn answers(&self, iid: &GUID) -> bool {
        Self::OURS.contains(iid) || *iid == self.interface
    }
}

/// Wraps `real` and takes over its reference. `interface` is `IDirectInput8A` or `IDirectInput8W`.
pub(super) fn new_direct_input(real: NonNull<c_void>, interface: GUID) -> NonNull<c_void> {
    boxed(DiWrapper {
        header: Header::new(NonNull::from_ref(&DI_VTBL).cast(), real),
        interface,
    })
}

/// Wraps a real device and takes over its reference. It is an `IDirectInputDevice8W` if `wide`, or else an `IDirectInputDevice8A`.
pub(super) fn new_device(real: NonNull<c_void>, wide: bool) -> NonNull<c_void> {
    boxed(DeviceWrapper {
        header: Header::new(NonNull::from_ref(&DEVICE_VTBL).cast(), real),
        interface: if wide {
            IDirectInputDevice8W::IID
        } else {
            IDirectInputDevice8A::IID
        },
        folds: AtomicBool::new(false),
    })
}

/// Whether `this` wraps the wide interface. Its devices are then also wide.
///
/// # Safety
///
/// `this` must be a live [`DiWrapper`].
pub(super) unsafe fn is_wide(this: *mut c_void) -> bool {
    unsafe { DiWrapper::from_ptr(this) }.interface == IDirectInput8W::IID
}
