//! Touhou 17 ~ Wily Beast and Weakest Creature, `th17.exe` v1.00b.

use super::descriptor::{GameDescriptor, ModeSource};
use super::sites::{
    FULLSCREEN_CHECKBOX_LAYOUT, anm_z_site, color_choice_site, forced_dialog_site, hidden_dialog_site,
    joy_get_pos_ex_sites, stream_a8_fade_init_site,
};
use crate::d3d9::DIRECT3D_CREATE9;
use crate::dialog::CREATE_DIALOG_PARAM_A;
use crate::game_addr::{GameAddr, ObjectField};
use crate::hooks::patch::Site;
use crate::pacing::{FrameCall, Frameskip, FrameskipRead, ObjectStateLayout, ReplayLayout, ScreenshotKey, SkipKey};
use crate::window::CREATE_WINDOW_EX_A;
use neopatch_policy::x86::patch::{ImportCall, PatchSite, Register};

pub(super) static DESCRIPTOR: GameDescriptor = GameDescriptor {
    id: "th17",
    version: "v1.00b",
    shift_jis_archive: None,
    sites,
    frame: FrameCall::registers(0x0046_12d7, 0x0046_2190),
    replay: Some(ReplayLayout::Objects(REPLAY_STATE)),
    mode: ModeSource::Dialog(FULLSCREEN_CHECKBOX_LAYOUT),
    frameskip: Frameskip {
        setting: 0x004b_5cd4,
        test: FrameskipRead::new(0x0046_228e, Register::Eax),
        count: FrameskipRead::new(0x0046_1d6b, Register::Eax),
        screenshot_key: Some(ScreenshotKey::new(unsafe { GameAddr::new(0x004b_323c) })),
        captures: None,
    },
};

const REPLAY_STATE: ObjectStateLayout = ObjectStateLayout {
    mgr_mode: unsafe { ObjectField::new(0x004b_77d8, 12) },
    run_flags: unsafe { ObjectField::new(0x004b_76b0, 0x8c) },
    input_addr: unsafe { GameAddr::new(0x004b_3230) },
    input_shoot_bit: 0x1,
    input_focus_bit: 0x8,
    skip_key: SkipKey::Bit(0x200),
    fast_forwarded: Some(unsafe { ObjectField::new(0x004b_77d8, 0x14) }),
};

fn sites() -> Vec<Site> {
    [core_sites(), dialog_sites(), input_sites()].concat()
}

const CREATE_WINDOW: ImportCall = ImportCall::Slot(0x0049_a228);

fn core_sites() -> Vec<Site> {
    sites![
        DIRECT3D_CREATE9.call_site(0x0046_0f1c, ImportCall::Slot(0x0049_a280)),
        CREATE_WINDOW_EX_A.call_site(0x0046_2a92, CREATE_WINDOW), // fullscreen
        CREATE_WINDOW_EX_A.call_site(0x0046_2af9, CREATE_WINDOW), // windowed
        // After creating its window in windowed mode, the game resizes it for its own resolution, which would undo the configured size.
        PatchSite::replace(0x0046_2b04, &[0x51, 0x50], &[0xeb, 0x48], "window size fix-up skip"),
        PatchSite::replace(0x0046_21e5, &[0x72, 0x18], &[0xeb, 0x53], "UpdateFast skip"),
        const { PatchSite::unconditional(0x0046_119e, &[0x0f, 0x84], "fast input latency #1") },
        const { PatchSite::unconditional(0x0046_12bb, &[0x75, 0x15], "fast input latency #2") },
        // The speed function still runs its music resync, which the pacer requests.
        PatchSite::nop(0x0044_e633, &[0x75, 0x3a], "replay speed control skip"),
        color_choice_site(0x0046_2f5a, &[0x0f, 0x95, 0xc0]), // device init
        color_choice_site(0x0046_134a, &[0x0f, 0x95, 0xc0]), // device reset
        anm_z_site!(0x0046_e75f, 0x448),
        stream_a8_fade_init_site(0x0047_7dbd),
    ]
}

fn dialog_sites() -> Vec<Site> {
    sites![
        forced_dialog_site(0x0046_0b87),
        hidden_dialog_site(0x0046_0bb5),
        CREATE_DIALOG_PARAM_A.call_site(0x0046_0bae, ImportCall::Slot(0x0049_a238)),
    ]
}

fn input_sites() -> Vec<Site> {
    joy_get_pos_ex_sites(0x0049_a270, &[0x0046_0a7c], &[0x0040_170a, 0x0045_42ba])
}
