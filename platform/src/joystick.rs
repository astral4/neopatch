//! D-pad input handling for winmm's `joyGetPosEx`.
//!
//! The games use `joyGetPosEx` for controllers that they do not read with DirectInput. For example, th15 uses it if DirectInput
//! did not find a controller at startup. If `[input] dpad` is on, then the hat is folded into the stick axes like in [`crate::dinput8`].

use crate::hooks::call_site::CallSiteHook;
use crate::session::session;
use crate::{log_once, size_u32};
use neopatch_policy::pov::{AxisFold, fold_pov};
use tracing::info;
use windows_sys::Win32::Media::Multimedia::{
    JOY_RETURNPOV, JOY_RETURNPOVCTS, JOY_RETURNX, JOY_RETURNY, JOYCAPS_HASPOV, JOYCAPSA, JOYERR_NOERROR, JOYINFOEX,
    joyGetDevCapsA, joyGetPosEx,
};

type JoyGetPosExFn = unsafe extern "system" fn(u32, *mut JOYINFOEX) -> u32;

/// The hook of the game's `joyGetPosEx` calls.
pub(crate) static JOY_GET_POS_EX: CallSiteHook<JoyGetPosExFn> =
    CallSiteHook::new("joyGetPosEx", joyGetPosEx, hook_joy_get_pos_ex);

/// The `joyGetPosEx` hook. Reads the controller and folds the hat into the stick axes if `[input] dpad` is on.
///
/// # Safety
///
/// This must only be called by the game in place of the real import, with the import's arguments.
unsafe extern "system" fn hook_joy_get_pos_ex(id: u32, info: *mut JOYINFOEX) -> u32 {
    let result = unsafe { JOY_GET_POS_EX.forward()(id, info) };
    if result == JOYERR_NOERROR
        && session().config.input.dpad
        // SAFETY: The real call succeeded with this pointer, so it is the caller's live `JOYINFOEX`.
        && let Some(info) = unsafe { info.as_mut() }
        && let Some(folds) = hat_folds(info)
    {
        fold_into_info(id, info, folds);
    }
    result
}

/// The stick positions for the hat. Returns `None` if the hat is centered or if `info` does not contain both the stick and the hat.
fn hat_folds(info: &JOYINFOEX) -> Option<(AxisFold, AxisFold)> {
    const POV: u32 = (JOY_RETURNPOV | JOY_RETURNPOVCTS).cast_unsigned();
    const STICK: u32 = (JOY_RETURNX | JOY_RETURNY).cast_unsigned();

    let carried =
        info.dwSize as usize >= size_of::<JOYINFOEX>() && info.dwFlags & POV != 0 && info.dwFlags & STICK == STICK;
    carried.then(|| fold_pov(info.dwPOV)).flatten()
}

/// Sets the stick in `info` to the position `(x, y)`. Does nothing if the device has no hat or its axis ranges are unknown.
fn fold_into_info(id: u32, info: &mut JOYINFOEX, (x, y): (AxisFold, AxisFold)) {
    let mut caps = JOYCAPSA::default();
    let result = unsafe { joyGetDevCapsA(id as usize, &raw mut caps, size_u32::<JOYCAPSA>()) };
    if result != JOYERR_NOERROR {
        return;
    }
    let Some((x_pos, y_pos)) = folded_position((x, y), &caps) else {
        return;
    };
    info.dwXpos = x_pos;
    info.dwYpos = y_pos;
    log_once! {
        // winmm's structures are packed, so their fields cannot be referenced.
        let (pov, x_min, x_max, y_min, y_max) = (info.dwPOV, caps.wXmin, caps.wXmax, caps.wYmin, caps.wYmax);
        info!(
            kind = "dpad_folded",
            source = "winmm",
            pov,
            x = x_pos,
            y = y_pos,
            x_range = format_args!("{x_min}..{x_max}"),
            y_range = format_args!("{y_min}..{y_max}"),
        );
    }
}

/// The stick's coordinates for the position `(x, y)` within the device's axis ranges.
/// Returns `None` if the device has no hat or if a range is empty or inverted.
///
/// On Windows, a device without a hat reads as if a hat were held up, though under Wine it reads as if one were centered.
fn folded_position((x, y): (AxisFold, AxisFold), caps: &JOYCAPSA) -> Option<(u32, u32)> {
    if caps.wCaps & JOYCAPS_HASPOV == 0 {
        return None;
    }
    let place = |fold: AxisFold, min, max| (min < max).then(|| fold.select(min, u32::midpoint(min, max), max));
    Some((place(x, caps.wXmin, caps.wXmax)?, place(y, caps.wYmin, caps.wYmax)?))
}

#[cfg(test)]
mod tests {
    use super::{folded_position, hat_folds};
    use crate::size_u32;
    use neopatch_policy::pov::AxisFold;
    use windows_sys::Win32::Media::Multimedia::{
        JOY_RETURNBUTTONS, JOY_RETURNX, JOY_RETURNY, JOYCAPS_HASPOV, JOYCAPSA, JOYINFOEX,
    };

    /// `JOY_RETURNALL` from `mmsystem.h`.
    const JOY_RETURNALL: i32 = 0xff;

    fn info(flags: i32, pov: u32) -> JOYINFOEX {
        JOYINFOEX {
            dwSize: size_u32::<JOYINFOEX>(),
            dwFlags: flags.cast_unsigned(),
            dwPOV: pov,
            ..Default::default()
        }
    }

    #[test]
    fn foldable_reads() {
        assert_eq!(
            hat_folds(&info(JOY_RETURNALL, 9000)),
            Some((AxisFold::High, AxisFold::Center))
        );
        assert_eq!(hat_folds(&info(JOY_RETURNALL, 0xffff)), None);

        let no_hat = JOY_RETURNX | JOY_RETURNY | JOY_RETURNBUTTONS;
        assert_eq!(hat_folds(&info(no_hat, 9000)), None);

        let mut short = info(JOY_RETURNALL, 9000);
        short.dwSize -= 4;
        assert_eq!(hat_folds(&short), None);
    }

    #[test]
    fn stick_position_in_device_range() {
        let caps = JOYCAPSA {
            wXmin: 0,
            wXmax: 65535,
            wYmin: 100,
            wYmax: 300,
            wCaps: JOYCAPS_HASPOV,
            ..Default::default()
        };
        assert_eq!(
            folded_position((AxisFold::High, AxisFold::Center), &caps),
            Some((65535, 200))
        );
        assert_eq!(folded_position((AxisFold::Low, AxisFold::Low), &caps), Some((0, 100)));

        let hatless = JOYCAPSA { wCaps: 0, ..caps };
        assert_eq!(folded_position((AxisFold::Center, AxisFold::Low), &hatless), None);

        let flat = JOYCAPSA { wXmax: 0, ..caps };
        assert_eq!(folded_position((AxisFold::High, AxisFold::Center), &flat), None);
    }
}
