//! Touhou 14 ~ Double Dealing Character, `th14.exe` v1.00b.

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
    id: "th14",
    version: "v1.00b",
    shift_jis_archive: None,
    sites,
    frame: FrameCall::registers(0x0046_9a51, 0x0046_a720),
    replay: Some(ReplayLayout::Objects(REPLAY_STATE)),
    mode: ModeSource::Dialog(FULLSCREEN_CHECKBOX_LAYOUT),
    frameskip: Frameskip {
        setting: 0x004d_9154,
        test: FrameskipRead::new(0x0046_a836, Register::Ecx),
        count: FrameskipRead::new(0x0042_e5a7, Register::Eax),
        screenshot_key: Some(ScreenshotKey::new(unsafe { GameAddr::new(0x004d_6884) })),
        captures: None,
    },
};

const REPLAY_STATE: ObjectStateLayout = ObjectStateLayout {
    mgr_mode: unsafe { ObjectField::new(0x004d_b688, 16) },
    run_flags: unsafe { ObjectField::new(0x004d_b558, 0x80) },
    input_addr: unsafe { GameAddr::new(0x004d_6878) },
    input_shoot_bit: 0x1,
    input_focus_bit: 0x8,
    skip_key: SkipKey::Bit(0x200),
    fast_forwarded: None,
};

fn sites() -> Vec<Site> {
    [core_sites(), dialog_sites(), input_sites()].concat()
}

const D3D_CREATE: ImportCall = ImportCall::Slot(0x004b_12b0);

fn core_sites() -> Vec<Site> {
    sites![
        DIRECT3D_CREATE9.call_site(0x0046_952c, D3D_CREATE),
        DIRECT3D_CREATE9.call_site(0x0046_ae12, D3D_CREATE),
        CREATE_WINDOW_EX_A.call_site(0x0046_b0a3, ImportCall::Slot(0x004b_1254)),
        PatchSite::replace(0x0046_a76e, &[0x72, 0x08], &[0xeb, 0x4a], "UpdateFast skip"),
        const { PatchSite::unconditional(0x0046_9a20, &[0x74, 0x0c], "fast input latency #1") },
        const { PatchSite::unconditional(0x0046_9a35, &[0x75, 0x15], "fast input latency #2") },
        PatchSite::replace(0x0045_5e82, &[0x75, 0x04], &[0xeb, 0x1d], "replay speed control skip"),
        color_choice_site(0x0046_b498, &[0x0f, 0x95, 0xc3]), // device init
        color_choice_site(0x0046_9ab8, &[0x0f, 0x95, 0xc0]), // device reset
        // `movss [ebp-0x5c], xmm3`. The slot that this overwrites holds a copy of the position's z.
        anm_z_site!(
            0x0047_78f9,
            [0xf3, 0x0f, 0x11, 0x5d, 0xa4],
            before = ["addss xmm3, dword ptr [ebp - 0x5c]"]
        ),
        stream_fade_init_site(0x0048_14b9),
    ]
}

fn dialog_sites() -> Vec<Site> {
    sites![
        forced_dialog_site(0x0046_959f),
        hidden_dialog_site(0x0046_95cd),
        CREATE_DIALOG_PARAM_A.call_site(0x0046_95c6, ImportCall::Slot(0x004b_1230)),
    ]
}

fn input_sites() -> Vec<Site> {
    joy_get_pos_ex_sites(0x004b_12a4, &[], &[0x0040_17d4, 0x0040_17e4, 0x0040_1905, 0x0040_1bf4])
}
