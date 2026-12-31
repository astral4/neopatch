//! Touhou 16 ~ Hidden Star in Four Seasons, `th16.exe` v1.00a.

use super::descriptor::GameDescriptor;
use super::sites::{
    anm_z_site, color_choice_site, joy_get_pos_ex_sites, skipped_dialog_jump_sites, stream_fade_init_site,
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
    id: "th16",
    version: "v1.00a",
    shift_jis_archive: None,
    sites,
    frame: FrameCall::registers(0x0045_9fa3, 0x0045_ac50),
    replay: Some(ReplayLayout::Objects(REPLAY_STATE)),
    mode: CONFIG_MODE,
    frameskip: Frameskip {
        setting: 0x004c_12c4,
        test: FrameskipRead::new(0x0045_ad6a, Register::Eax),
        count: FrameskipRead::new(0x0042_63c6, Register::Eax),
        screenshot_key: Some(ScreenshotKey::new(unsafe { GameAddr::new(0x004a_50bc) })),
        captures: None,
    },
};

const CONFIG_MODE: ConfigMode = ConfigMode {
    encoding: ModeEncoding::ModeAndSize,
    byte: unsafe { GameAddr::new(0x004c_12c3) },
    unchosen_color: None,
    saves: SaveCalls::new::<4>(&[0x0045_a25f], 0x0040_2680),
};

const REPLAY_STATE: ObjectStateLayout = ObjectStateLayout {
    mgr_mode: unsafe { ObjectField::new(0x004a_6f08, 12) },
    run_flags: unsafe { ObjectField::new(0x004a_6dd4, 0x88) },
    input_addr: unsafe { GameAddr::new(0x004a_50b0) },
    input_shoot_bit: 0x1,
    input_focus_bit: 0x8,
    skip_key: SkipKey::Bit(0x200),
    fast_forwarded: None,
};

fn sites() -> Vec<Site> {
    [core_sites(), skipped_dialog_jump_sites(0x0045_9ae9), input_sites()].concat()
}

fn core_sites() -> Vec<Site> {
    sites![
        DIRECT3D_CREATE9.call_site(0x0045_9a84, ImportCall::Slot(0x0048_b25c)),
        CREATE_WINDOW_EX_A.call_site(0x0045_b4ba, ImportCall::Slot(0x0048_b210)),
        PatchSite::replace(0x0045_ac9d, &[0x72, 0x08], &[0xeb, 0x4b], "UpdateFast skip"),
        const { PatchSite::unconditional(0x0045_9f72, &[0x74, 0x0c], "fast input latency #1") },
        const { PatchSite::unconditional(0x0045_9f87, &[0x75, 0x15], "fast input latency #2") },
        const { PatchSite::unconditional(0x0044_8e62, &[0x74, 0x19], "replay speed control skip") },
        color_choice_site(0x0045_b8ba, &[0x0f, 0x95, 0xc0]), // device init
        color_choice_site(0x0045_a014, &[0x0f, 0x95, 0xc0]), // device reset
        anm_z_site!(0x0046_70ff, 0x448),
        stream_fade_init_site(0x0047_144d),
    ]
}

fn input_sites() -> Vec<Site> {
    joy_get_pos_ex_sites(0x0048_b250, &[], &[0x0040_1874, 0x0040_1884, 0x0040_1934, 0x0040_1c9c])
}
