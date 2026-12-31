//! Touhou 15 ~ Legacy of Lunatic Kingdom, `th15.exe` v1.00b.

use super::descriptor::{GameDescriptor, ModeSource};
use super::sites::{
    FULLSCREEN_CHECKBOX_LAYOUT, anm_z_site, color_choice_site, forced_dialog_site, hidden_dialog_site,
    joy_get_pos_ex_sites, stream_fade_init_site,
};
use crate::d3d9::DIRECT3D_CREATE9;
use crate::dialog::CREATE_DIALOG_PARAM_A;
use crate::game_addr::{GameAddr, ObjectField};
use crate::hooks::patch::Site;
use crate::pacing::{FrameCall, Frameskip, FrameskipRead, ObjectStateLayout, ReplayLayout, ScreenshotKey, SkipKey};
use crate::window::CREATE_WINDOW_EX_A;
use neopatch_policy::x86::patch::{ImportCall, PatchSite, Register};

pub(super) static DESCRIPTOR: GameDescriptor = GameDescriptor {
    id: "th15",
    version: "v1.00b",
    shift_jis_archive: None,
    sites,
    frame: FrameCall::registers(0x0047_1ab7, 0x0047_2790),
    replay: Some(ReplayLayout::Objects(REPLAY_STATE)),
    mode: ModeSource::Dialog(FULLSCREEN_CHECKBOX_LAYOUT),
    frameskip: Frameskip {
        setting: 0x004e_79c4,
        test: FrameskipRead::new(0x0047_28a6, Register::Ecx),
        count: FrameskipRead::new(0x0043_36c7, Register::Eax),
        screenshot_key: Some(ScreenshotKey::new(unsafe { GameAddr::new(0x004e_6d1c) })),
        captures: None,
    },
};

const REPLAY_STATE: ObjectStateLayout = ObjectStateLayout {
    mgr_mode: unsafe { ObjectField::new(0x004e_9bc4, 12) },
    run_flags: unsafe { ObjectField::new(0x004e_9a94, 0x90) },
    input_addr: unsafe { GameAddr::new(0x004e_6d10) },
    input_shoot_bit: 0x1,
    input_focus_bit: 0x8,
    skip_key: SkipKey::Bit(0x200),
    fast_forwarded: None,
};

fn sites() -> Vec<Site> {
    [core_sites(), dialog_sites(), input_sites()].concat()
}

const D3D_CREATE: ImportCall = ImportCall::Slot(0x004b_e2b0);

fn core_sites() -> Vec<Site> {
    sites![
        DIRECT3D_CREATE9.call_site(0x0047_158c, D3D_CREATE),
        DIRECT3D_CREATE9.call_site(0x0047_2e72, D3D_CREATE),
        CREATE_WINDOW_EX_A.call_site(0x0047_30cd, ImportCall::Slot(0x004b_e250)),
        PatchSite::replace(0x0047_27de, &[0x72, 0x08], &[0xeb, 0x4a], "UpdateFast skip"),
        const { PatchSite::unconditional(0x0047_1a86, &[0x74, 0x0c], "fast input latency #1") },
        const { PatchSite::unconditional(0x0047_1a9b, &[0x75, 0x15], "fast input latency #2") },
        PatchSite::replace(0x0045_ced2, &[0x75, 0x04], &[0xeb, 0x1d], "replay speed control skip"),
        color_choice_site(0x0047_354c, &[0x0f, 0x95, 0xc0]), // device init
        color_choice_site(0x0047_1b28, &[0x0f, 0x95, 0xc0]), // device reset
        anm_z_site!(0x0047_fed0, 0x454),
        stream_fade_init_site(0x0048_bc09),
    ]
}

fn dialog_sites() -> Vec<Site> {
    sites![
        forced_dialog_site(0x0047_15f2),
        hidden_dialog_site(0x0047_1620),
        CREATE_DIALOG_PARAM_A.call_site(0x0047_1619, ImportCall::Slot(0x004b_e230)),
    ]
}

fn input_sites() -> Vec<Site> {
    joy_get_pos_ex_sites(0x004b_e2a4, &[], &[0x0040_1a44, 0x0040_1a54, 0x0040_1b74, 0x0040_1e79])
}
