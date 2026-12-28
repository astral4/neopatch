//! Logging for Direct3D call failures, and helpers for calls that output their result through a pointer.

use crate::Hex;
use tracing::field::{DisplayValue, display};
use tracing::warn;
use windows::Win32::Foundation::E_UNEXPECTED;
use windows::core::{HRESULT, Result as WinResult};

// The binding does not expose these `MAKE_D3DHRESULT` codes.
pub(crate) const D3DERR_NOTAVAILABLE: HRESULT = HRESULT(0x8876_086a_u32.cast_signed());
pub(crate) const D3DERR_INVALIDCALL: HRESULT = HRESULT(0x8876_086c_u32.cast_signed());
pub(super) const D3DERR_DEVICELOST: HRESULT = HRESULT(0x8876_0868_u32.cast_signed());
pub(super) const D3DERR_DEVICEREMOVED: HRESULT = HRESULT(0x8876_0870_u32.cast_signed());
pub(super) const D3DERR_DEVICEHUNG: HRESULT = HRESULT(0x8876_0874_u32.cast_signed());

/// Why an operation on a device failed.
#[derive(Clone, Copy, Debug)]
pub(super) struct Failure {
    /// The step that failed.
    pub(super) stage: &'static str,
    /// The error of the step's call. `None` if no call failed but the step could not proceed.
    hr: Option<HRESULT>,
}

impl Failure {
    /// The value of `result`. Returns the failure of `stage` if it is an error.
    pub(super) fn at<T>(stage: &'static str, result: Result<T, impl Into<HRESULT>>) -> Result<T, Self> {
        result.map_err(|e| Self { stage, hr: Some(e.into()) })
    }

    /// The object that `call` outputs. Returns the failure of `stage` if there is none.
    pub(super) fn of<T>(stage: &'static str, call: impl FnOnce(&mut Option<T>) -> WinResult<()>) -> Result<T, Self> {
        Self::at(stage, made(call))
    }

    /// The failure of `stage` without a failed call.
    pub(super) const fn without_call(stage: &'static str) -> Self {
        Self { stage, hr: None }
    }

    /// The error of the failed call for the log.
    pub(super) fn shown_hr(self) -> Option<DisplayValue<Hex<i32>>> {
        self.hr.map(|hr| display(Hex(hr.0)))
    }

    /// Logs the failure as a `kind` warning.
    pub(super) fn log(self, kind: &'static str) {
        warn!(kind, stage = self.stage, hr = self.shown_hr());
    }
}

/// Logs the failure of a call that neopatch makes on a device by itself. The device is still used.
pub(crate) fn note_failure(call: &'static str, result: WinResult<()>) {
    if let Err(failure) = Failure::at(call, result) {
        failure.log("device_call_failed");
    }
}

/// The object that `call` outputs through the pointer that it is given.
/// Returns `E_UNEXPECTED` if the call succeeds without outputting one.
pub(super) fn made<T>(call: impl FnOnce(&mut Option<T>) -> WinResult<()>) -> Result<T, HRESULT> {
    filled(call)?.ok_or(E_UNEXPECTED)
}

/// The value that `call` fills in through the pointer that it is given.
pub(crate) fn filled<T: Default>(call: impl FnOnce(&mut T) -> WinResult<()>) -> WinResult<T> {
    let mut value = T::default();
    call(&mut value).map(|()| value)
}
