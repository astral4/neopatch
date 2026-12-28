//! Touhou 12.5 ~ Double Spoiler, `th125.exe` v1.00a.

use super::descriptor::{GameDescriptor, ModeSource};
use super::sites::{
    FOUR_RADIO_LAYOUT, anm_z_site, color_choice_site, forced_dialog_site, joy_get_pos_ex_sites,
    stream_7c_fade_init_site,
};
use crate::d3d9::DIRECT3D_CREATE9;
use crate::dialog::DIALOG_BOX_PARAM_A;
use crate::fnptr::exposed_addr;
use crate::game_addr::{GameAddr, ObjectField};
use crate::hooks::patch::Site;
use crate::pacing::{CaptureQueue, FrameCall, Frameskip, FrameskipRead, ObjectStateLayout, ReplayLayout, SkipKey};
use crate::untrusted::read_string;
use crate::window::CREATE_WINDOW_EX_A;
use crate::{log_at, log_once};
use neopatch_policy::x86::patch::{DirectCall, ImportCall, PatchSite, Register};
use std::arch::naked_asm;
use std::ptr::null;
use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, MAX_PATH};
use windows_sys::Win32::Storage::FileSystem::CreateDirectoryA;

pub(super) static DESCRIPTOR: GameDescriptor = GameDescriptor {
    id: "th125",
    version: "v1.00a",
    own_file_names: false,
    sites,
    frame: FrameCall::stack_arg(0x0044_e327, 0x0044_f0d0),
    replay: Some(ReplayLayout::Objects(REPLAY_STATE)),
    mode: ModeSource::Dialog(FOUR_RADIO_LAYOUT),
    frameskip: Frameskip {
        setting: 0x004d_0eb6,
        test: FrameskipRead::new(0x0044_f1f9, Register::Edx),
        count: FrameskipRead::new(0x0041_ae5c, Register::Ecx),
        captures: Some(CaptureQueue {
            object: unsafe { GameAddr::new(0x004d_0cb4) },
            first: 0,
            slots: 4,
        }),
    },
};

const REPLAY_STATE: ObjectStateLayout = ObjectStateLayout {
    mgr_mode: unsafe { ObjectField::new(0x004b_68cc, 16) },
    run_flags: unsafe { ObjectField::new(0x004b_6898, 0x60) },
    input_addr: unsafe { GameAddr::new(0x004d_8da0) },
    input_shoot_bit: 0x1,
    input_focus_bit: 0x4,
    skip_key: SkipKey::Bit(0x80),
    fast_forwarded: None,
};

fn sites() -> Vec<Site> {
    [core_sites(), screenshot_sites(), dialog_sites(), input_sites()].concat()
}

const D3D_CREATE: ImportCall = ImportCall::Stub(0x0046_b1f6);
const CREATE_WINDOW: ImportCall = ImportCall::Slot(0x0049_7254);

fn core_sites() -> Vec<Site> {
    sites![
        DIRECT3D_CREATE9.call_site(0x0044_e179, D3D_CREATE),
        DIRECT3D_CREATE9.call_site(0x0044_f782, D3D_CREATE),
        CREATE_WINDOW_EX_A.call_site(0x0044_f8f8, CREATE_WINDOW), // fullscreen
        CREATE_WINDOW_EX_A.call_site(0x0044_f985, CREATE_WINDOW), // windowed
        PatchSite::replace(0x0044_f113, &[0x75, 0x08], &[0xeb, 0x5b], "UpdateFast skip"),
        const { PatchSite::unconditional(0x0044_e2f7, &[0x74, 0x0c], "fast input latency #1") },
        const { PatchSite::unconditional(0x0044_e30b, &[0x75, 0x15], "fast input latency #2") },
        const { PatchSite::unconditional(0x0043_c86c, &[0x74, 0x14], "replay speed control skip") },
        const { PatchSite::unconditional(0x0044_fa95, &[0x74, 0x11], "32-bit color skip force-16-bit branch") },
        color_choice_site(0x0044_fad7, &[0x0f, 0x95, 0xc2]), // device init
        color_choice_site(0x0044_e3b2, &[0x0f, 0x95, 0xc0]), // device reset
        // `fadd [ebx+0x44c]`. The game keeps a copy of the translation at `[esp+0x48]`, which is 4 bytes further here.
        anm_z_site!(
            0x0045_a973,
            [0xd8, 0x83, 0x4c, 0x04, 0x00, 0x00],
            after = ["fadd dword ptr [esp + 0x4c]"]
        ),
        stream_7c_fade_init_site(0x0046_6565),
        const { PatchSite::unconditional(0x0042_8c24, &[0x74, 0x1c], "F10 mode toggle skip") },
    ]
}

/// Fixes the game's screenshot key, which writes nothing as shipped. The game creates the `snapshot` folder beside its executable
/// but writes to the one in its save folder under `%APPDATA%`. The site creates the latter instead.
fn screenshot_sites() -> Vec<Site> {
    let mkdir = DirectCall { at: 0x0044_f56e, callee: 0x0046_c71d };
    sites![mkdir.rewrite(
        exposed_addr(screenshot_folder_trampoline),
        "screenshot folder made in the save folder"
    )]
}

fn dialog_sites() -> Vec<Site> {
    sites![
        forced_dialog_site(0x0044_e0d9),
        DIALOG_BOX_PARAM_A.call_site(0x0044_e0f1, ImportCall::Slot(0x0049_7208)),
    ]
}

fn input_sites() -> Vec<Site> {
    joy_get_pos_ex_sites(0x0049_72a0, &[0x0046_1d64], &[0x0046_1e87, 0x0046_21c4])
}

/// Replaces the call of `mkdir("snapshot")` in the screenshot routine with one of [`make_screenshot_folder`].
/// The folder's name is on the stack, and the save folder's path is at offset 0x29 of the routine's object in `edi`.
#[unsafe(naked)]
unsafe extern "custom" fn screenshot_folder_trampoline() {
    naked_asm!(
        "lea eax, [edi + 0x29]",
        "push dword ptr [esp + 4]",
        "push eax",
        "call {make}",
        "add esp, 8",
        "ret",
        make = sym make_screenshot_folder,
    )
}

/// Creates the folder `name` in the save folder. Returns 0 if the folder exists afterward and -1 otherwise, like `mkdir`.
///
/// The save folder's path ends in a separator, or is empty if the game saves beside its executable.
/// Both strings are in the game's code page and are passed to the system unchanged.
extern "C" fn make_screenshot_folder(save_folder: *const u8, name: *const u8) -> i32 {
    const CAP: usize = MAX_PATH as usize;

    let (Some(mut path), Some(name)) = (read_string(save_folder, CAP), read_string(name, CAP)) else {
        return -1;
    };
    path.extend_from_slice(&name);
    path.push(0);
    let made = unsafe { CreateDirectoryA(path.as_ptr(), null()) } != 0;
    let os_error = if made { 0 } else { unsafe { GetLastError() } };
    let exists = made || os_error == ERROR_ALREADY_EXISTS;
    log_once! {
        log_at!(exists => info / warn, kind = "screenshot_folder", made, os_error);
    }
    if exists { 0 } else { -1 }
}

#[cfg(test)]
mod tests {
    use super::make_screenshot_folder;
    use std::env::temp_dir;
    use std::fs::{create_dir, remove_dir};
    use std::process::id as process_id;

    #[test]
    fn screenshot_folder_creation() {
        let save_folder = temp_dir().join(format!("neopatch-th125-{}", process_id()));
        create_dir(&save_folder).unwrap();
        let name = c"snapshot".as_ptr().cast();
        let prefix = format!("{}\\\0", save_folder.display());
        assert_eq!(make_screenshot_folder(prefix.as_ptr(), name), 0);
        assert!(save_folder.join("snapshot").is_dir());
        assert_eq!(make_screenshot_folder(prefix.as_ptr(), name), 0);
        let missing = format!("{}\\missing\\\0", save_folder.display());
        assert_eq!(make_screenshot_folder(missing.as_ptr(), name), -1);
        remove_dir(save_folder.join("snapshot")).unwrap();
        remove_dir(&save_folder).unwrap();
    }
}
