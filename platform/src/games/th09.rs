//! Touhou 9 ~ Phantasmagoria of Flower View, `th09.exe` v1.50a.

use super::descriptor::{GameDescriptor, ModeSource};
use super::sites::{color_choice_site, joy_get_pos_ex_sites};
use crate::config_mode::{ConfigMode, SaveCalls};
use crate::d3d8::DIRECT3D_CREATE8;
use crate::fnptr::{exposed_addr, raw_to_fn_ptr};
use crate::game_addr::{GameAddr, live};
use crate::hooks::patch::Site;
use crate::pacing::{FrameCall, Frameskip, FrameskipRead, ImageStateLayout, InputWord, ReplayLayout};
use crate::untrusted::read_string;
use crate::window::CREATE_WINDOW_EX_A;
use neopatch_policy::mode_byte::ModeEncoding;
use neopatch_policy::x86::patch::{DirectCall, ImportCall, PatchSite, Register};
use std::ptr::{with_exposed_provenance, with_exposed_provenance_mut};

pub(super) static DESCRIPTOR: GameDescriptor = GameDescriptor {
    id: "th09",
    version: "v1.50a",
    shift_jis_archive: None,
    sites,
    frame: FrameCall::registers(0x0042_e6a6, 0x0042_dc40),
    replay: Some(ReplayLayout::Image(REPLAY_STATE)),
    mode: ModeSource::Config(CONFIG_MODE),
    frameskip: Frameskip {
        setting: 0x004b_353a,
        test: FrameskipRead::new(0x0042_dcef, Register::Ecx),
        count: FrameskipRead::new(0x0043_16b6, Register::Eax),
        screenshot_key: None,
        captures: None,
    },
};

const CONFIG_MODE: ConfigMode = ConfigMode {
    encoding: ModeEncoding::Mode,
    byte: unsafe { GameAddr::new(0x004b_3539) },
    unchosen_color: None,
    saves: SaveCalls::new::<4>(&[0x0042_e876], 0x0042_c4e0),
};

const REPLAY_STATE: ImageStateLayout = ImageStateLayout {
    state: unsafe { GameAddr::new(0x004b_368c) },
    flags: unsafe { GameAddr::new(0x004a_7ec4) },
    replay_bit: 0x8,
    paused: unsafe { GameAddr::new(0x004a_7ecc) },
    input: InputWord::At(unsafe { GameAddr::new(0x004a_cf34) }),
    shared_focus: None,
};

fn sites() -> Vec<Site> {
    [core_sites(), mode_sites(), input_sites(), file_name_sites()].concat()
}

const CREATE_WINDOW: ImportCall = ImportCall::Slot(0x0048_e1fc);

fn core_sites() -> Vec<Site> {
    sites![
        DIRECT3D_CREATE8.call_site(0x0042_cd15, ImportCall::Stub(0x0044_e5ac)),
        CREATE_WINDOW_EX_A.call_site(0x0042_d56e, CREATE_WINDOW), // fullscreen
        CREATE_WINDOW_EX_A.call_site(0x0042_d5c2, CREATE_WINDOW), // windowed
        // The frame function returns without running a tick until its deadline. This skips its limiter, so every call runs a tick.
        // The clock value that the limiter has loaded is popped from the x87 stack.
        PatchSite::replace(
            0x0042_dc64,
            &[0x0f, 0x85, 0x0d, 0x01, 0x00, 0x00],
            &[0xdd, 0xd8, 0xeb, 0x25, 0x90, 0x90],
            "frame limiter skip",
        ),
        const { PatchSite::unconditional(0x0042_dddf, &[0x75, 0x10], "32-bit color skip force-16-bit branch") },
        color_choice_site(0x0042_de1f, &[0x0f, 0x95, 0xc1]), // device init
    ]
}

fn mode_sites() -> Vec<Site> {
    sites![
        PatchSite::replace(
            0x0042_7a14,
            &[0x75, 0x09],
            &[0xeb, 0x0f],
            "Option menu mode entry skip (left)",
        ),
        PatchSite::replace(
            0x0042_7c64,
            &[0x72, 0x08],
            &[0xeb, 0x0e],
            "Option menu mode entry skip (right)",
        ),
    ]
}

fn input_sites() -> Vec<Site> {
    joy_get_pos_ex_sites(0x0048_e23c, &[0x0042_c8f7], &[0x0042_b617, 0x0042_b786])
}

/// The game's function that joins its folder's name and a file's name.
/// It copies both into a static buffer without a bounds check and returns the buffer.
const JOIN_VA: usize = 0x0042_adc0;

/// The folder's name; i.e. the executable's path up to and including its last separator.
const FOLDER_NAME: GameAddr<u8> = unsafe { GameAddr::new(0x004a_cd08) };

/// The size of the join's buffer. The folder's name comes right after the buffer.
const JOINED_CAP: usize = 0x108;

/// The result for a name that does not fit. No file has an empty name.
const NO_NAME: &[u8; 1] = b"\0";

/// The rewrites of the join's three callers, which check, write, and read files outside the game's archive.
/// The join itself is not patched because thcrap rewrites its first instructions (`zun_strcat_stringlocs`).
fn file_name_sites() -> Vec<Site> {
    let guard = exposed_addr(guarded_join);
    let join = |at| DirectCall { at, callee: JOIN_VA };
    sites![
        join(0x0042_c4a2).rewrite(guard, "file name join call-site rewrite (file test)"),
        join(0x0042_c4e9).rewrite(guard, "file name join call-site rewrite (file write)"),
        join(0x0042_ca28).rewrite(guard, "file name join call-site rewrite (file read)"),
    ]
}

/// Calls the game's join if the name fits in its buffer. Otherwise, returns an empty name, so the game finds and writes no such file.
///
/// A join that does not fit overwrites the folder's name, which every later join uses. The game would then use other names
/// for its scores and configuration, or quit at startup because it has no configuration.
/// The first name joined is usually the executable's whole path, so this happens if the path is at least 136 bytes long.
/// Rejecting this name is harmless since the folder's name followed by a whole path never corresponds to a file.
///
/// # Safety
///
/// This must only be reached through [`file_name_sites`], where the argument is the file's name that the game gave its join.
unsafe extern "system" fn guarded_join(name: *const u8) -> *const u8 {
    type Join = unsafe extern "system" fn(*const u8) -> *const u8;

    if !join_fits(with_exposed_provenance(FOLDER_NAME.addr()), name) {
        return NO_NAME.as_ptr();
    }
    let join = unsafe { raw_to_fn_ptr::<Join>(with_exposed_provenance_mut(live(JOIN_VA))) }.unwrap();
    unsafe { join(name) }
}

/// Whether the folder's name and the file's name fit in the join's buffer together with a terminator.
/// Returns `false` if either cannot be read to its end within the buffer's size.
fn join_fits(folder: *const u8, name: *const u8) -> bool {
    match (read_string(folder, JOINED_CAP), read_string(name, JOINED_CAP)) {
        (Some(folder), Some(name)) => folder.len() + name.len() < JOINED_CAP,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{JOINED_CAP, join_fits};
    use std::ptr::null;

    /// A name of `len` bytes followed by a terminator.
    fn name(len: usize) -> Vec<u8> {
        let mut bytes = vec![b'n'; len];
        bytes.push(0);
        bytes
    }

    #[test]
    fn joined_name_length() {
        let folder = name(250);
        assert!(join_fits(folder.as_ptr(), name(13).as_ptr()));
        assert!(!join_fits(folder.as_ptr(), name(14).as_ptr()));
        assert!(join_fits(name(0).as_ptr(), name(JOINED_CAP - 1).as_ptr()));
        assert!(!join_fits(name(0).as_ptr(), name(JOINED_CAP).as_ptr()));
    }

    #[test]
    fn unreadable_names() {
        let folder = name(100);
        assert!(!join_fits(folder.as_ptr(), null()));
        assert!(!join_fits(null(), name(8).as_ptr()));
        // The folder's name was overwritten by a join that did not fit.
        assert!(!join_fits(name(JOINED_CAP + 40).as_ptr(), name(8).as_ptr()));
    }
}
