//! Touhou 14.3 ~ Impossible Spell Card, `th143.exe` v1.00a.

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
    id: "th143",
    version: "v1.00a",
    shift_jis_archive: None,
    sites,
    frame: FrameCall::registers(0x0046_e317, 0x0046_efe0),
    replay: Some(ReplayLayout::Objects(REPLAY_STATE)),
    mode: ModeSource::Dialog(FULLSCREEN_CHECKBOX_LAYOUT),
    frameskip: Frameskip {
        setting: 0x004e_49c4,
        test: FrameskipRead::new(0x0046_f0f6, Register::Ecx),
        count: FrameskipRead::new(0x0042_be9d, Register::Eax),
        screenshot_key: Some(ScreenshotKey::new(unsafe { GameAddr::new(0x004e_19dc) })),
        captures: None,
    },
};

const REPLAY_STATE: ObjectStateLayout = ObjectStateLayout {
    mgr_mode: unsafe { ObjectField::new(0x004e_6b98, 16) },
    run_flags: unsafe { ObjectField::new(0x004e_6a5c, 0x80) },
    input_addr: unsafe { GameAddr::new(0x004e_19d0) },
    input_shoot_bit: 0x1,
    input_focus_bit: 0x8,
    skip_key: SkipKey::Bit(0x200),
    fast_forwarded: None,
};

fn sites() -> Vec<Site> {
    [core_sites(), dialog_sites(), input_sites()].concat()
}

const D3D_CREATE: ImportCall = ImportCall::Slot(0x004b_82ac);

fn core_sites() -> Vec<Site> {
    sites![
        DIRECT3D_CREATE9.call_site(0x0046_ddec, D3D_CREATE),
        DIRECT3D_CREATE9.call_site(0x0046_f6c2, D3D_CREATE),
        CREATE_WINDOW_EX_A.call_site(0x0046_f91d, ImportCall::Slot(0x004b_824c)),
        PatchSite::replace(0x0046_f02e, &[0x72, 0x08], &[0xeb, 0x4a], "UpdateFast skip"),
        const { PatchSite::unconditional(0x0046_e2e6, &[0x74, 0x0c], "fast input latency #1") },
        const { PatchSite::unconditional(0x0046_e2fb, &[0x75, 0x15], "fast input latency #2") },
        PatchSite::replace(0x0045_5462, &[0x75, 0x04], &[0xeb, 0x1a], "replay speed control skip"),
        color_choice_site(0x0046_fd9c, &[0x0f, 0x95, 0xc0]), // device init
        color_choice_site(0x0046_e388, &[0x0f, 0x95, 0xc0]), // device reset
        // `movss [ebp-0x54], xmm3`.
        anm_z_site!(
            0x0047_c3c6,
            [0xf3, 0x0f, 0x11, 0x5d, 0xac],
            before = ["addss xmm3, dword ptr [esi + 0x458]"]
        ),
        stream_fade_init_site(0x0048_6729),
    ]
}

fn dialog_sites() -> Vec<Site> {
    sites![
        forced_dialog_site(0x0046_de52),
        hidden_dialog_site(0x0046_de80),
        CREATE_DIALOG_PARAM_A.call_site(0x0046_de79, ImportCall::Slot(0x004b_8284)),
    ]
}

fn input_sites() -> Vec<Site> {
    joy_get_pos_ex_sites(0x004b_82a0, &[], &[0x0040_1a94, 0x0040_1aa4, 0x0040_1bc4, 0x0040_1ec9])
}
