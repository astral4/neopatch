//! Touhou 19 ~ Unfinished Dream of All Living Ghost, `th19.exe` v1.10c.

use super::descriptor::GameDescriptor;
use super::sites::{
    anm_z_site, color_choice_site, joy_get_pos_ex_sites, skipped_dialog_call_site, stream_a8_fade_init_site,
    topmost_skip_site,
};
use crate::config_mode::{ConfigMode, SaveCalls};
use crate::d3d9::DIRECT3D_CREATE9;
use crate::dinput8::DIRECT_INPUT8_CREATE;
use crate::game_addr::{GameAddr, ObjectField};
use crate::hooks::patch::Site;
use crate::pacing::{FrameCall, Frameskip, FrameskipRead, ScreenshotKey};
use crate::window::CREATE_WINDOW_EX_W;
use neopatch_policy::mode_byte::ModeEncoding;
use neopatch_policy::x86::patch::{ImportCall, PatchSite, Register};

pub(super) static DESCRIPTOR: GameDescriptor = GameDescriptor {
    id: "th19",
    version: "v1.10c",
    shift_jis_archive: None,
    sites,
    frame: FrameCall::registers(0x004b_777b, 0x004b_5fe0),
    replay: None,
    mode: CONFIG_MODE,
    frameskip: Frameskip {
        setting: 0x0062_bddc,
        test: FrameskipRead::new(0x004b_6136, Register::Eax),
        count: FrameskipRead::new(0x004b_6733, Register::Eax),
        screenshot_key: Some(ScreenshotKey::in_object(unsafe { ObjectField::new(0x005d_19a8, 0x10) })),
        captures: None,
    },
};

const CONFIG_MODE: ConfigMode = ConfigMode {
    encoding: ModeEncoding::ModeAndSize,
    byte: unsafe { GameAddr::new(0x0062_bddb) },
    unchosen_color: None,
    saves: SaveCalls::new::<0>(
        &[0x0040_1bf1, 0x0041_3c5f, 0x004b_7b75, 0x0051_aa7f, 0x0053_4664],
        0x004d_6df0,
    ),
};

fn sites() -> Vec<Site> {
    [core_sites(), mode_sites(), input_sites()].concat()
}

const D3D_CREATE: ImportCall = ImportCall::Slot(0x0057_b38c);
const CREATE_WINDOW: ImportCall = ImportCall::Slot(0x0057_b274);
const SET_WINDOW_POS_SLOT: usize = 0x0057_b298;

fn core_sites() -> Vec<Site> {
    sites![
        DIRECT3D_CREATE9.call_site(0x004b_5895, D3D_CREATE),
        DIRECT3D_CREATE9.call_site(0x004b_71a2, D3D_CREATE),
        CREATE_WINDOW_EX_W.call_site(0x004b_5298, CREATE_WINDOW), // fullscreen
        CREATE_WINDOW_EX_W.call_site(0x004b_531b, CREATE_WINDOW), // windowed
        CREATE_WINDOW_EX_W.call_site(0x004b_534c, CREATE_WINDOW), // borderless
        topmost_skip_site(0x004b_6a88, SET_WINDOW_POS_SLOT),      // activation
        topmost_skip_site(0x004b_6aac, SET_WINDOW_POS_SLOT),      // deactivation
        // The jump lands on the instruction that stores the tick's start time, which the function uses later.
        PatchSite::replace(0x004b_605a, &[0x72, 0x14], &[0xeb, 0x55], "UpdateFast skip"),
        const { PatchSite::unconditional(0x004b_7611, &[0x0f, 0x89], "fast input latency #1") },
        const { PatchSite::unconditional(0x004b_775f, &[0x75, 0x15], "fast input latency #2") },
        color_choice_site(0x004b_4bda, &[0x0f, 0x95, 0xc0]), // device init
        color_choice_site(0x004b_77e4, &[0x0f, 0x95, 0xc0]), // device reset
        skipped_dialog_call_site(0x004b_737c, 0x004b_4080),
        // `movss [ebp-0x94], xmm3`. `edi` points to the matrix.
        anm_z_site!(
            0x004c_7713,
            [0xf3, 0x0f, 0x11, 0x9d, 0x6c, 0xff, 0xff, 0xff],
            before = ["addss xmm3, dword ptr [edi + 0x38]"]
        ),
        stream_a8_fade_init_site(0x0040_7a1b),
    ]
}

fn mode_sites() -> Vec<Site> {
    sites![
        PatchSite::nop(0x0053_6e6b, &[0x74, 0x64], "Option menu mode change skip (left)"),
        PatchSite::nop(0x0053_6fa3, &[0x74, 0x50], "Option menu mode change skip (right)"),
    ]
}

fn input_sites() -> Vec<Site> {
    // The game uses the wide DirectInput interface, which the proxy's export returns unwrapped.
    // Its call of `DirectInput8Create` is rewritten so that its devices are wrapped.
    let mut sites = joy_get_pos_ex_sites(0x0057_b2d0, &[0x004b_7252, 0x004b_99d1], &[0x004b_7d6e]);
    sites.push(DIRECT_INPUT8_CREATE.call_site(0x004b_9480, ImportCall::Slot(0x0057_b000)));
    sites
}
