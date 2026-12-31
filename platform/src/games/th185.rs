//! Touhou 18.5 ~ 100th Black Market, `th185.exe` v1.00a.

use super::descriptor::{GameDescriptor, ModeSource};
use super::sites::{
    TEN_RADIO_LAYOUT, anm_z_site, color_choice_site, forced_dialog_site, hidden_dialog_site, joy_get_pos_ex_sites,
    stream_a8_fade_init_site, topmost_skip_site,
};
use crate::d3d9::DIRECT3D_CREATE9;
use crate::dialog::CREATE_DIALOG_PARAM_A;
use crate::game_addr::GameAddr;
use crate::hooks::patch::Site;
use crate::pacing::{FrameCall, Frameskip, FrameskipRead, ScreenshotKey};
use crate::window::CREATE_WINDOW_EX_A;
use neopatch_policy::x86::patch::{ImportCall, PatchSite, Register};

pub(super) static DESCRIPTOR: GameDescriptor = GameDescriptor {
    id: "th185",
    version: "v1.00a",
    shift_jis_archive: None,
    sites,
    frame: FrameCall::registers(0x0047_41e8, 0x0047_5290),
    replay: None,
    mode: ModeSource::Dialog(TEN_RADIO_LAYOUT),
    frameskip: Frameskip {
        setting: 0x004d_54dc,
        test: FrameskipRead::new(0x0047_537c, Register::Eax),
        count: FrameskipRead::new(0x0047_4e64, Register::Eax),
        screenshot_key: Some(ScreenshotKey::new(unsafe { GameAddr::new(0x004c_e400) })),
        captures: None,
    },
};

fn sites() -> Vec<Site> {
    [core_sites(), mode_sites(), dialog_sites(), input_sites()].concat()
}

const CREATE_WINDOW: ImportCall = ImportCall::Slot(0x004a_f228);
const SET_WINDOW_POS_SLOT: usize = 0x004a_f1f8;

fn core_sites() -> Vec<Site> {
    sites![
        DIRECT3D_CREATE9.call_site(0x0047_3bd9, ImportCall::Slot(0x004a_f280)),
        CREATE_WINDOW_EX_A.call_site(0x0047_5f5d, CREATE_WINDOW), // borderless
        CREATE_WINDOW_EX_A.call_site(0x0047_5f8e, CREATE_WINDOW), // fullscreen and windowed
        topmost_skip_site(0x0047_47b8, SET_WINDOW_POS_SLOT),      // activation
        topmost_skip_site(0x0047_47df, SET_WINDOW_POS_SLOT),      // deactivation
        PatchSite::replace(0x0047_52de, &[0x72, 0x08], &[0xeb, 0x42], "UpdateFast skip"),
        const { PatchSite::unconditional(0x0047_402c, &[0x0f, 0x89], "fast input latency #1") },
        const { PatchSite::unconditional(0x0047_41cc, &[0x75, 0x15], "fast input latency #2") },
        color_choice_site(0x0047_63b3, &[0x0f, 0x95, 0xc0]), // device init
        color_choice_site(0x0047_4251, &[0x0f, 0x95, 0xc0]), // device reset
        anm_z_site!(0x0048_2755, 0x44c),
        stream_a8_fade_init_site(0x0048_c07d),
    ]
}

fn mode_sites() -> Vec<Site> {
    sites![
        PatchSite::nop(0x0045_d562, &[0x74, 0x64], "Option menu mode change skip (left)"),
        PatchSite::nop(0x0045_d688, &[0x74, 0x58], "Option menu mode change skip (right)"),
    ]
}

fn dialog_sites() -> Vec<Site> {
    sites![
        forced_dialog_site(0x0047_6d52),
        hidden_dialog_site(0x0047_6f03),
        CREATE_DIALOG_PARAM_A.call_site(0x0047_6d97, ImportCall::Slot(0x004a_f238)),
    ]
}

fn input_sites() -> Vec<Site> {
    joy_get_pos_ex_sites(0x004a_f270, &[0x0047_3c09], &[0x0047_6f72])
}
