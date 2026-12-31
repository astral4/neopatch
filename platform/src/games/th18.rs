//! Touhou 18 ~ Unconnected Marketeers, `th18.exe` v1.00a.

use super::descriptor::GameDescriptor;
use super::sites::{
    anm_z_site, color_choice_site, joy_get_pos_ex_sites, skipped_dialog_call_site, stream_a8_fade_init_site,
    topmost_skip_site,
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
    id: "th18",
    version: "v1.00a",
    shift_jis_archive: None,
    sites,
    frame: FrameCall::registers(0x0047_1c5a, 0x0047_2dd0),
    replay: Some(ReplayLayout::Objects(REPLAY_STATE)),
    mode: CONFIG_MODE,
    frameskip: Frameskip {
        setting: 0x004c_d00c,
        test: FrameskipRead::new(0x0047_2ece, Register::Eax),
        count: FrameskipRead::new(0x0047_298b, Register::Eax),
        screenshot_key: Some(ScreenshotKey::new(unsafe { GameAddr::new(0x004c_a21c) })),
        captures: None,
    },
};

const CONFIG_MODE: ConfigMode = ConfigMode {
    encoding: ModeEncoding::ModeAndSize,
    byte: unsafe { GameAddr::new(0x004c_d00b) },
    unchosen_color: None,
    saves: SaveCalls::new::<4>(&[0x0045_61fc, 0x0047_2131], 0x0040_22a0),
};

const REPLAY_STATE: ObjectStateLayout = ObjectStateLayout {
    mgr_mode: unsafe { ObjectField::new(0x004c_f418, 12) },
    run_flags: unsafe { ObjectField::new(0x004c_f2e4, 0xb0) },
    input_addr: unsafe { GameAddr::new(0x004c_a210) },
    input_shoot_bit: 0x1,
    input_focus_bit: 0x8,
    skip_key: SkipKey::Ctrl { active: unsafe { GameAddr::new(0x0056_8c40) } },
    fast_forwarded: Some(unsafe { ObjectField::new(0x004c_f418, 0x10) }),
};

fn sites() -> Vec<Site> {
    [core_sites(), mode_sites(), input_sites()].concat()
}

const CREATE_WINDOW: ImportCall = ImportCall::Slot(0x004a_d230);
const SET_WINDOW_POS_SLOT: usize = 0x004a_d200;

fn core_sites() -> Vec<Site> {
    sites![
        DIRECT3D_CREATE9.call_site(0x0047_1634, ImportCall::Slot(0x004a_d288)),
        CREATE_WINDOW_EX_A.call_site(0x0047_3a9d, CREATE_WINDOW), // borderless
        CREATE_WINDOW_EX_A.call_site(0x0047_3ace, CREATE_WINDOW), // fullscreen and windowed
        topmost_skip_site(0x0047_22d8, SET_WINDOW_POS_SLOT),      // activation
        topmost_skip_site(0x0047_22ff, SET_WINDOW_POS_SLOT),      // deactivation
        PatchSite::replace(0x0047_2e25, &[0x72, 0x18], &[0xeb, 0x53], "UpdateFast skip"),
        const { PatchSite::unconditional(0x0047_1a9e, &[0x0f, 0x89], "fast input latency #1") },
        const { PatchSite::unconditional(0x0047_1c3e, &[0x75, 0x15], "fast input latency #2") },
        // The speed function still runs its music resync, which the pacer requests.
        PatchSite::nop(0x0046_1dd3, &[0x75, 0x3a], "replay speed control skip"),
        color_choice_site(0x0047_3ef3, &[0x0f, 0x95, 0xc0]), // device init
        color_choice_site(0x0047_1cc3, &[0x0f, 0x95, 0xc0]), // device reset
        skipped_dialog_call_site(0x0047_174d, 0x0047_4850),
        anm_z_site!(0x0048_00b2, 0x44c),
        stream_a8_fade_init_site(0x0048_a6bd),
    ]
}

fn mode_sites() -> Vec<Site> {
    sites![
        PatchSite::nop(0x0045_6c3f, &[0x74, 0x64], "Option menu mode change skip (left)"),
        PatchSite::nop(0x0045_6d65, &[0x74, 0x58], "Option menu mode change skip (right)"),
    ]
}

fn input_sites() -> Vec<Site> {
    joy_get_pos_ex_sites(0x004a_d278, &[0x0047_1664], &[])
}
