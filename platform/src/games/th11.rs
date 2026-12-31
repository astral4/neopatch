//! Touhou 11 ~ Subterranean Animism, `th11.exe` v1.00a.

use super::descriptor::GameDescriptor;
use super::sites::{
    anm_z_site, color_choice_site, joy_get_pos_ex_sites, skipped_dialog_site, stream_7c_fade_init_site,
};
use crate::config_mode::{ConfigMode, SaveCalls};
use crate::d3d9::DIRECT3D_CREATE9;
use crate::game_addr::{GameAddr, ObjectField};
use crate::hooks::patch::Site;
use crate::pacing::{FrameCall, Frameskip, FrameskipRead, ObjectStateLayout, ReplayLayout, ScreenshotKey, SkipKey};
use crate::window::CREATE_WINDOW_EX_A;
use neopatch_policy::mode_byte::ModeEncoding;
use neopatch_policy::x86::patch::{ImportCall, PatchSite, Register};

pub(super) static DESCRIPTOR: GameDescriptor = GameDescriptor {
    id: "th11",
    version: "v1.00a",
    shift_jis_archive: None,
    sites,
    frame: FrameCall::stack_arg(0x0044_58a7, 0x0044_6420),
    replay: Some(ReplayLayout::Objects(REPLAY_STATE)),
    mode: CONFIG_MODE,
    frameskip: Frameskip {
        setting: 0x004c_3466,
        test: FrameskipRead::new(0x0044_6521, Register::Ecx),
        count: FrameskipRead::new(0x0041_9e7c, Register::Ecx),
        screenshot_key: Some(ScreenshotKey::new(unsafe { GameAddr::new(0x004c_92b4) })),
        captures: None,
    },
};

const CONFIG_MODE: ConfigMode = ConfigMode {
    encoding: ModeEncoding::Mode,
    byte: unsafe { GameAddr::new(0x004c_3465) },
    unchosen_color: None,
    saves: SaveCalls::new::<4>(&[0x0044_5d0a], 0x0045_8670),
};

const REPLAY_STATE: ObjectStateLayout = ObjectStateLayout {
    mgr_mode: unsafe { ObjectField::new(0x004a_8eb8, 16) },
    run_flags: unsafe { ObjectField::new(0x004a_8e88, 0x60) },
    input_addr: unsafe { GameAddr::new(0x004c_92a8) },
    input_shoot_bit: 0x1,
    input_focus_bit: 0x8,
    skip_key: SkipKey::Bit(0x200),
    fast_forwarded: None,
};

fn sites() -> Vec<Site> {
    [core_sites(), input_sites()].concat()
}

const D3D_CREATE: ImportCall = ImportCall::Stub(0x0045_f9b6);
const CREATE_WINDOW: ImportCall = ImportCall::Slot(0x0048_b250);

fn core_sites() -> Vec<Site> {
    sites![
        DIRECT3D_CREATE9.call_site(0x0044_570e, D3D_CREATE),
        DIRECT3D_CREATE9.call_site(0x0044_6ab2, D3D_CREATE),
        CREATE_WINDOW_EX_A.call_site(0x0044_6c28, CREATE_WINDOW), // fullscreen
        CREATE_WINDOW_EX_A.call_site(0x0044_6cb5, CREATE_WINDOW), // windowed
        PatchSite::replace(0x0044_6454, &[0x75, 0x08], &[0xeb, 0x43], "UpdateFast skip"),
        const { PatchSite::unconditional(0x0044_5877, &[0x74, 0x0c], "fast input latency #1") },
        const { PatchSite::unconditional(0x0044_588b, &[0x75, 0x15], "fast input latency #2") },
        const { PatchSite::unconditional(0x0043_6d5f, &[0x74, 0x14], "replay speed control skip") },
        const { PatchSite::unconditional(0x0044_6dc5, &[0x74, 0x11], "32-bit color skip force-16-bit branch") },
        color_choice_site(0x0044_6e07, &[0x0f, 0x95, 0xc2]), // device init
        color_choice_site(0x0044_5932, &[0x0f, 0x95, 0xc0]), // device reset
        // `mov ebx, [ebx+0x404]`. The game keeps a copy of the translation at `[esp+0x78]`, which is 4 bytes further here.
        anm_z_site!(
            0x0045_0f83,
            [0x8b, 0x9b, 0x04, 0x04, 0x00, 0x00],
            before = ["fadd dword ptr [esp + 0x7c]"]
        ),
        stream_7c_fade_init_site(0x0045_ad75),
        const { PatchSite::unconditional(0x0042_9094, &[0x74, 0x1c], "F10 mode toggle skip") },
        skipped_dialog_site(0x0044_5610, 0x1a),
    ]
}

fn input_sites() -> Vec<Site> {
    joy_get_pos_ex_sites(0x0048_b29c, &[0x0045_71a4], &[0x0045_72c7, 0x0045_7604])
}
