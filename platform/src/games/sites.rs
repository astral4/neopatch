//! Patch sites shared by multiple games.

use crate::hooks::patch::Site;
use crate::joystick::JOY_GET_POS_EX;
use neopatch_policy::x86::patch::{DirectCall, ImportCall, PatchSite};
use std::iter::chain;

/// Removes a `SetWindowPos` call made by th18–th20 when the game is activated or deactivated.
/// These calls put the window in the topmost band or take it out, which is controlled by `[window] always_on_top` instead.
pub(super) fn topmost_skip_site(addr: usize, slot: usize) -> PatchSite {
    // The replacement is `add esp, 0x1c`, which pops the 7 arguments like the call would have.
    PatchSite::replace_slot_call(addr, slot, &[0x83, 0xc4, 0x1c, 0x90, 0x90, 0x90], "topmost skip")
}

/// Removes the instruction that sets the back buffer's format based on the color depth in the game's configuration.
/// The back buffer is then always 32-bit. Some games also have this instruction where they reset their device.
pub(super) fn color_choice_site<const N: usize>(addr: usize, choice: &[u8; N]) -> PatchSite {
    PatchSite::nop(addr, choice, "32-bit color ignore persistent choice")
}

/// Fixes a z coordinate computed by the AnmManager. The game adds an object's position (its matrix's translation)
/// to x and y but not to z. The extra instruction adds it.
///
/// In th15–th18.5, `$addr` is the `movss [ebp-0x64], xmm3` that stores the z coordinate,
/// and `$z` is the offset of the position's z in the object. Other games have different code there, so they give the splice itself.
macro_rules! anm_z_site {
    ($addr:expr, $z:literal) => {
        anm_z_site!(
            $addr,
            [0xf3, 0x0f, 0x11, 0x5d, 0x9c],
            before = [concat!("addss xmm3, dword ptr [esi + ", $z, "]")],
        )
    };
    ($addr:expr, $($splice:tt)+) => {
        splice!($addr, "AnmManager mode 5/7 z + matrix.tz", $($splice)+)
    };
}

pub(super) use anm_z_site;

/// Clears the fade state of a music stream after the displaced instructions of its constructor. See [`stream_fade_init_site`].
/// The stream object is in the register `$object`, and its fade state starts at `$fade`.
macro_rules! fade_init_site {
    ($addr:expr, $object:literal, $fade:literal, $displaced:tt) => {
        splice!(
            $addr,
            "music stream fade state initialized",
            $displaced,
            after = [
                concat!("mov dword ptr [", $object, " + ", $fade, "], 0"),
                concat!("mov dword ptr [", $object, " + ", $fade, " + 4], 0"),
                concat!("mov dword ptr [", $object, " + ", $fade, " + 8], 0"),
            ],
        )
    };
}

pub(super) use fade_init_site;

/// Initializes the fade state of the music stream in th14–th16.5.
///
/// The stream's constructors do not set the three fields of its fade state (a counter, a length, and a state).
/// The game reads them every tick until it plays the stream for the title screen a few seconds later.
/// Depending on the memory's previous contents, it may divide by a length of 0 and crash.
///
/// `addr` is the constructor's `mov [esi+0x94], eax`.
pub(super) fn stream_fade_init_site(addr: usize) -> PatchSite {
    fade_init_site!(addr, "esi", 0x14, [0x89, 0x86, 0x94, 0x00, 0x00, 0x00])
}

/// [`stream_fade_init_site`] for th17–th19. Their stream object has another field before the fade state.
/// `addr` is the constructor's `mov [esi+0x9c], eax`.
pub(super) fn stream_a8_fade_init_site(addr: usize) -> PatchSite {
    fade_init_site!(addr, "esi", 0x18, [0x89, 0x86, 0x9c, 0x00, 0x00, 0x00])
}

/// [`stream_fade_init_site`] for th11–12.5, which have a different stream object.
/// `addr` is the constructor's `mov [esi+0x60], eax` and `mov [esi+0x64], eax`. Nothing jumps to the second instruction.
pub(super) fn stream_7c_fade_init_site(addr: usize) -> PatchSite {
    fade_init_site!(addr, "esi", 0x14, [0x89, 0x46, 0x60, 0x89, 0x46, 0x64])
}

/// Makes the game never create its startup dialog. Used for th11–th13.
///
/// As shipped, the jump at `addr` goes to the dialog's creation if the configuration says to ask every time.
/// Otherwise, the game tests whether Alt is held. The jump now always goes `distance` bytes ahead, which is past the dialog.
pub(super) fn skipped_dialog_site(addr: usize, distance: u8) -> PatchSite {
    PatchSite::replace(addr, &[0x75, 0x07], &[0xeb, distance], "startup dialog skip")
}

/// [`skipped_dialog_site`] for th14–th17, where the dialog's code is too long for a short jump past it.
///
/// As shipped, the jump at `addr` goes to the dialog's creation if the configuration says to ask every time.
/// Otherwise, a second jump goes past the dialog if Alt is not held. The first one is now never taken and the second one always is.
pub(super) fn skipped_dialog_jump_sites(addr: usize) -> Vec<Site> {
    sites![
        PatchSite::nop(addr, &[0x75, 0x16], "startup dialog skip (ask every time)"),
        PatchSite::unconditional(addr + 0x12, &[0x0f, 0x84], "startup dialog skip (Alt)"),
    ]
}

/// [`skipped_dialog_site`] for th18–th20, which have a function at `callee` for the dialog that they only call at `at`.
/// It decides whether to create the dialog and returns nothing.
pub(super) fn skipped_dialog_call_site(at: usize, callee: usize) -> PatchSite {
    DirectCall { at, callee }.skip("startup dialog skip")
}

/// Fixes the keyboard staying unresponsive in th06 and th07 after another window had focus.
///
/// These games only reacquire their DirectInput keyboard if `GetDeviceState` returns `DIERR_INPUTLOST`.
/// However, if the device was lost while another window had focus, then reads fail with `DIERR_NOTACQUIRED`,
/// so the keyboard is never acquired again. Until then, they take their keys from a buffer that the failed read did not fill.
/// Since they also run without focus, they would act on those keys in the background.
pub(super) fn keyboard_reacquire_site(addr: usize) -> PatchSite {
    // The test of the result is replaced with the one from th08, which reacquires the keyboard after any error.
    PatchSite::replace(
        addr,
        &[0x1e, 0x00, 0x07, 0x80, 0x75],
        &[0x00, 0x00, 0x00, 0x00, 0x74],
        "keyboard acquired again after any failed read",
    )
}

/// The rewrites of a game's uses of `joyGetPosEx`. `loads` are the loads of the function's address from `slot` into a register,
/// and `calls` are the calls through `slot`.
///
/// Every game probes each controller ID at startup. The probe either has a call for each ID or loads the address once.
/// th06–th17 also call the function for the stick and then for the buttons if DirectInput did not find a controller.
/// th18–th20 also call it in the loop of their startup dialog, which is skipped. Only th19 lists this call since it has other callers.
pub(super) fn joy_get_pos_ex_sites(slot: usize, loads: &[usize], calls: &[usize]) -> Vec<Site> {
    let loads = loads.iter().map(|&addr| JOY_GET_POS_EX.load_site(addr, slot));
    let calls = calls
        .iter()
        .map(|&addr| JOY_GET_POS_EX.call_site(addr, ImportCall::Slot(slot)));
    chain(loads, calls).collect()
}
