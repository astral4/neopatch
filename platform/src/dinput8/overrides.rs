//! DirectInput methods that are not simply forwarded. `CreateDevice` wraps the created device,
//! `SetDataFormat` determines whether reads of the device's state fold the D-pad, and `GetDeviceState` folds it.
//!
//! The D-pad is folded if the device's data format has a stick at `lX` and `lY` and a hat at `rgdwPOV[0]`. This is the layout
//! of `c_dfDIJoystick` and `c_dfDIJoystick2` (e.g. th15 uses the latter). A pressed hat sets both axes to the ends
//! or the center of the range set by the game (`DIPROP_RANGE`), so the game sees the stick pushed all the way.

use super::forwarders::{dev_GetDeviceState, dev_GetProperty, dev_SetDataFormat, di_CreateDevice};
use super::wrapper::{DeviceWrapper, is_wide, new_device};
use crate::com::Wrapper as _;
use crate::{log_once, size_u32};
use neopatch_policy::pov::fold_pov;
use std::ffi::c_void;
use std::mem::offset_of;
use std::ptr::{NonNull, without_provenance};
use std::slice::from_raw_parts as slice_from_raw_parts;
use std::sync::atomic::Ordering;
use tracing::info;
use windows::Win32::Devices::HumanInterfaceDevice::{
    DIDATAFORMAT, DIDFT_AXIS, DIDFT_POV, DIJOYSTATE, DIJOYSTATE2, DIOBJECTDATAFORMAT, DIPH_BYOFFSET, DIPROPHEADER,
    DIPROPRANGE,
};
use windows::core::{GUID, HRESULT};

const LX: usize = offset_of!(DIJOYSTATE, lX);
const LY: usize = offset_of!(DIJOYSTATE, lY);
const POV0: usize = offset_of!(DIJOYSTATE, rgdwPOV);

const _: () = {
    assert!(LX == offset_of!(DIJOYSTATE2, lX));
    assert!(LY == offset_of!(DIJOYSTATE2, lY));
    assert!(POV0 == offset_of!(DIJOYSTATE2, rgdwPOV));
};

/// The number of bytes that a state read must cover to include the stick and the hat.
const STICK_AND_HAT_LEN: usize = POV0 + size_of::<u32>();

/// `DIPROP_RANGE`, which is `MAKEDIPROP(4)`. DirectInput interprets the value of the GUID pointer as the property's number.
/// The `windows` crate's constant is a GUID that contains 4, so its address would be interpreted as that of a real GUID.
const DIPROP_RANGE_PTR: usize = 4;

pub(super) unsafe extern "system" fn di_create_device(
    this: *mut c_void,
    guid: *const GUID,
    out: *mut *mut c_void,
    outer: *mut c_void,
) -> HRESULT {
    let hr = unsafe { di_CreateDevice(this, guid, out, outer) };
    // An aggregated device delegates to its outer object. A wrapper in between would break this.
    if hr.is_ok()
        && outer.is_null()
        && let Some(out) = unsafe { out.as_mut() }
        && let Some(real) = NonNull::new(*out)
    {
        *out = new_device(real, unsafe { is_wide(this) }).as_ptr();
        info!(
            kind = "dinput8_device_wrapped",
            guid = ?unsafe { guid.as_ref() },
            wrapper = format_args!("{:p}", *out),
        );
    }
    hr
}

pub(super) unsafe extern "system" fn device_set_data_format(this: *mut c_void, format: *mut DIDATAFORMAT) -> HRESULT {
    let hr = unsafe { dev_SetDataFormat(this, format) };
    if hr.is_err() {
        return hr;
    }
    // SAFETY: DirectInput accepted the format, so it is a valid `DIDATAFORMAT` whose `rgodf` has `dwNumObjs` entries.
    let Some(f) = (unsafe { format.as_ref() }) else {
        return hr;
    };
    let objects = if f.rgodf.is_null() {
        &[][..]
    } else {
        unsafe { slice_from_raw_parts(f.rgodf, f.dwNumObjs as usize) }
    };
    let folds = reads_stick_and_hat(objects);
    unsafe { DeviceWrapper::from_ptr(this) }
        .folds
        .store(folds, Ordering::Relaxed);
    info!(
        kind = "dinput8_data_format",
        wrapper = format_args!("{this:p}"),
        data_size = f.dwDataSize,
        objects = f.dwNumObjs,
        folds_dpad = folds,
    );
    hr
}

/// Whether a data format has axes at `lX` and `lY` and a hat at `rgdwPOV[0]`.
fn reads_stick_and_hat(objects: &[DIOBJECTDATAFORMAT]) -> bool {
    // The low byte of `dwType` is the object type.
    let has = |offset, kind| {
        objects
            .iter()
            .any(|o| o.dwOfs as usize == offset && o.dwType & 0xff & kind != 0)
    };
    has(LX, DIDFT_AXIS) && has(LY, DIDFT_AXIS) && has(POV0, DIDFT_POV)
}

pub(super) unsafe extern "system" fn device_get_device_state(
    this: *mut c_void,
    size: u32,
    data: *mut c_void,
) -> HRESULT {
    let hr = unsafe { dev_GetDeviceState(this, size, data) };
    if hr.is_ok()
        && !data.is_null()
        && size as usize >= STICK_AND_HAT_LEN
        && unsafe { DeviceWrapper::from_ptr(this) }.folds.load(Ordering::Relaxed)
    {
        // SAFETY: The real method filled `size` bytes at `data`, which include the stick and the hat.
        unsafe { fold_into_state(this, data.cast()) };
    }
    hr
}

/// Folds a pressed hat into the stick of a state that the device just wrote.
///
/// # Safety
///
/// `this` must be the live device wrapper whose device wrote `state`. `state` must have at least [`STICK_AND_HAT_LEN`] bytes.
unsafe fn fold_into_state(this: *mut c_void, state: *mut u8) {
    let pov = unsafe { state.add(POV0).cast::<u32>().read_unaligned() };
    let Some((x, y)) = fold_pov(pov) else {
        return;
    };
    let (x_range, y_range) = unsafe { (axis_range(this, LX), axis_range(this, LY)) };
    let lx = x.select(x_range.min, x_range.center(), x_range.max);
    let ly = y.select(y_range.min, y_range.center(), y_range.max);
    unsafe {
        state.add(LX).cast::<i32>().write_unaligned(lx);
        state.add(LY).cast::<i32>().write_unaligned(ly);
    }
    log_once! {
        info!(
            kind = "dpad_folded",
            source = "dinput",
            pov,
            x = lx,
            y = ly,
            x_range = format_args!("{}..{}", x_range.min, x_range.max),
            y_range = format_args!("{}..{}", y_range.min, y_range.max),
        );
    }
}

/// The range of an axis.
#[derive(Clone, Copy)]
struct AxisRange {
    min: i32,
    max: i32,
}

impl AxisRange {
    /// The range used if the device does not provide one.
    const UNKNOWN: Self = Self { min: i32::MIN, max: i32::MAX };

    const fn center(self) -> i32 {
        i32::midpoint(self.min, self.max)
    }
}

/// The range of the axis at `offset` in the device's data format.
///
/// # Safety
///
/// `this` must be a live device wrapper.
unsafe fn axis_range(this: *mut c_void, offset: usize) -> AxisRange {
    #[expect(clippy::cast_possible_truncation)]
    let mut range = DIPROPRANGE {
        diph: DIPROPHEADER {
            dwSize: size_u32::<DIPROPRANGE>(),
            dwHeaderSize: size_u32::<DIPROPHEADER>(),
            dwObj: offset as u32,
            dwHow: DIPH_BYOFFSET,
        },
        lMin: 0,
        lMax: 0,
    };
    let property = without_provenance(DIPROP_RANGE_PTR);
    let hr = unsafe { dev_GetProperty(this, property, &raw mut range.diph) };
    if hr.is_ok() && range.lMin < range.lMax {
        AxisRange { min: range.lMin, max: range.lMax }
    } else {
        AxisRange::UNKNOWN
    }
}

#[cfg(test)]
mod tests {
    use super::{LX, LY, POV0, reads_stick_and_hat};
    use crate::com::fake::Fake;
    use crate::dinput8::forwarders::DEVICE_VTBL;
    use crate::dinput8::wrapper::new_device;
    use crate::size_u32;
    use std::cell::Cell;
    use std::ffi::c_void;
    use std::mem::offset_of;
    use std::ptr::{null, null_mut};
    use windows::Win32::Devices::HumanInterfaceDevice::{
        DIDATAFORMAT, DIDFT_ABSAXIS, DIDFT_ANYINSTANCE, DIDFT_BUTTON, DIDFT_POV, DIJOYSTATE2, DIOBJECTDATAFORMAT,
        DIPROPHEADER, DIPROPRANGE, IDirectInputDevice8A, IDirectInputDevice8A_Vtbl, IDirectInputDevice8W,
    };
    use windows::Win32::Foundation::{E_NOINTERFACE, E_NOTIMPL, S_OK};
    use windows::core::{GUID, HRESULT, Interface as _};

    fn object(offset: usize, kind: u32) -> DIOBJECTDATAFORMAT {
        DIOBJECTDATAFORMAT {
            pguid: null(),
            dwOfs: u32::try_from(offset).unwrap(),
            dwType: kind | DIDFT_ANYINSTANCE,
            dwFlags: 0,
        }
    }

    fn joystick_objects() -> Vec<DIOBJECTDATAFORMAT> {
        vec![
            object(LX, DIDFT_ABSAXIS),
            object(LY, DIDFT_ABSAXIS),
            object(POV0, DIDFT_POV),
            object(offset_of!(DIJOYSTATE2, rgbButtons), DIDFT_BUTTON),
        ]
    }

    /// The position of the fake device's hat.
    #[thread_local]
    static POV: Cell<u32> = Cell::new(u32::MAX);

    /// The ranges of the fake device's x and y axes. `None` if it does not provide them.
    #[thread_local]
    static RANGES: Cell<Option<[(i32, i32); 2]>> = Cell::new(None);

    unsafe extern "system" fn fake_set_data_format(_: *mut c_void, _: *mut DIDATAFORMAT) -> HRESULT {
        S_OK
    }

    unsafe extern "system" fn fake_get_device_state(_: *mut c_void, size: u32, data: *mut c_void) -> HRESULT {
        assert_eq!(size as usize, size_of::<DIJOYSTATE2>());
        let state = DIJOYSTATE2 {
            lX: 123,
            lY: -456,
            lZ: 789,
            rgdwPOV: [POV.get(), u32::MAX, u32::MAX, u32::MAX],
            ..Default::default()
        };
        unsafe { data.cast::<DIJOYSTATE2>().write_unaligned(state) };
        S_OK
    }

    unsafe extern "system" fn fake_get_property(
        _: *mut c_void,
        property: *const GUID,
        header: *mut DIPROPHEADER,
    ) -> HRESULT {
        // `DIPROP_RANGE` is identified by the pointer's value.
        match RANGES.get() {
            Some(ranges) if property.addr() == 4 => {
                let range = unsafe { &mut *header.cast::<DIPROPRANGE>() };
                let axis = [LX, LY]
                    .iter()
                    .position(|&offset| offset == range.diph.dwObj as usize)
                    .expect("the range of an axis");
                (range.lMin, range.lMax) = ranges[axis];
                S_OK
            }
            _ => E_NOTIMPL,
        }
    }

    /// The fake does not support interfaces, so requests passed on by the wrapper fail.
    unsafe extern "system" fn fake_query_interface(_: *mut c_void, _: *const GUID, out: *mut *mut c_void) -> HRESULT {
        unsafe { *out = null_mut() };
        E_NOINTERFACE
    }

    /// Wraps a fake device with the methods called by the wrapper, sets its data format, and reads its state through the wrapper.
    /// Returns `(lX, lY, lZ)` and the fake's reference count after the wrapper was freed.
    fn read_through_device(
        wide: bool,
        pov: u32,
        ranges: Option<[(i32, i32); 2]>,
        mut objects: Vec<DIOBJECTDATAFORMAT>,
    ) -> ((i32, i32, i32), u32) {
        POV.set(pov);
        RANGES.set(ranges);
        let fake = Fake::new::<IDirectInputDevice8A_Vtbl>(|vtbl| {
            vtbl.base__.QueryInterface = fake_query_interface;
            vtbl.SetDataFormat = fake_set_data_format;
            vtbl.GetDeviceState = fake_get_device_state;
            vtbl.GetProperty = fake_get_property;
        });
        let wrapped = new_device(fake.non_null(), wide).as_ptr();
        let mut format = DIDATAFORMAT {
            dwSize: size_u32::<DIDATAFORMAT>(),
            dwObjSize: size_u32::<DIOBJECTDATAFORMAT>(),
            dwFlags: 0,
            dwDataSize: size_u32::<DIJOYSTATE2>(),
            dwNumObjs: u32::try_from(objects.len()).unwrap(),
            rgodf: objects.as_mut_ptr(),
        };
        assert_eq!(unsafe { (DEVICE_VTBL.SetDataFormat)(wrapped, &raw mut format) }, S_OK);
        let mut state = DIJOYSTATE2::default();
        let hr = unsafe { (DEVICE_VTBL.GetDeviceState)(wrapped, size_u32::<DIJOYSTATE2>(), (&raw mut state).cast()) };
        assert_eq!(hr, S_OK);

        // The wrapper only answers for its own version of the interface.
        let (ours, other) = if wide {
            (IDirectInputDevice8W::IID, IDirectInputDevice8A::IID)
        } else {
            (IDirectInputDevice8A::IID, IDirectInputDevice8W::IID)
        };
        let mut same = null_mut();
        let qi = unsafe { (DEVICE_VTBL.base__.QueryInterface)(wrapped, &raw const ours, &raw mut same) };
        assert_eq!(qi, S_OK);
        assert_eq!(same, wrapped);
        let mut real = wrapped;
        let qi = unsafe { (DEVICE_VTBL.base__.QueryInterface)(wrapped, &raw const other, &raw mut real) };
        assert_eq!(qi, E_NOINTERFACE);
        assert!(real.is_null());

        unsafe { (DEVICE_VTBL.base__.Release)(wrapped) };
        let left = unsafe { (DEVICE_VTBL.base__.Release)(wrapped) };
        assert_eq!(left, 0);
        ((state.lX, state.lY, state.lZ), fake.refs())
    }

    #[test]
    fn stick_and_hat_format() {
        assert!(reads_stick_and_hat(&joystick_objects()));

        let keys: Vec<_> = (0..256).map(|k| object(k, DIDFT_BUTTON)).collect();
        assert!(!reads_stick_and_hat(&keys));

        assert!(!reads_stick_and_hat(&joystick_objects()[..2]));
        let mut moved = joystick_objects();
        moved[2].dwOfs += 4;
        assert!(!reads_stick_and_hat(&moved));
    }

    #[test]
    #[rustfmt::skip]
    fn folded_device_state() {
        const UNFOLDED: (i32, i32, i32) = (123, -456, 789);

        let even = Some([(-1000, 1000); 2]);
        let keys = (0..64).map(|k| object(k, DIDFT_BUTTON)).collect();
        for (label, wide, pov, ranges, objects, read) in [
            ("right", false, 9000, even, joystick_objects(), (1000, 0, 789)),
            ("up-left", false, 31500, even, joystick_objects(), (-1000, -1000, 789)),
            ("down, separate axis ranges", false, 18000, Some([(0, 65535), (100, 900)]), joystick_objects(), (32767, 900, 789)),
            ("left, no ranges", false, 27000, None, joystick_objects(), (i32::MIN, 0, 789)),
            ("centered", false, u32::MAX, even, joystick_objects(), UNFOLDED),
            ("keys", false, 9000, even, keys, UNFOLDED),
            ("right, wide", true, 9000, even, joystick_objects(), (1000, 0, 789)),
        ] {
            let (state, references) = read_through_device(wide, pov, ranges, objects);
            assert_eq!(state, read, "{label}");
            assert_eq!(references, 0, "{label}");
        }
    }
}
