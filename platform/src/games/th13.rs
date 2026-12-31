//! Touhou 13 ~ Ten Desires, `th13.exe` v1.00c.

use super::descriptor::GameDescriptor;
use super::sites::{anm_z_site, color_choice_site, fade_init_site, joy_get_pos_ex_sites, skipped_dialog_site};
use crate::config_mode::{ConfigMode, SaveCalls};
use crate::d3d9::DIRECT3D_CREATE9;
use crate::game_addr::{GameAddr, ObjectField};
use crate::hooks::patch::Site;
use crate::pacing::{FrameCall, Frameskip, FrameskipRead, ObjectStateLayout, ReplayLayout, ScreenshotKey, SkipKey};
use crate::window::CREATE_WINDOW_EX_A;
use neopatch_policy::mode_byte::ModeEncoding;
use neopatch_policy::x86::patch::{ImportCall, PatchSite, Register};

pub(super) static DESCRIPTOR: GameDescriptor = GameDescriptor {
    id: "th13",
    version: "v1.00c",
    shift_jis_archive: None,
    sites,
    frame: FrameCall::stack_arg(0x0045_c607, 0x0045_d2f0),
    replay: Some(ReplayLayout::Objects(REPLAY_STATE)),
    mode: CONFIG_MODE,
    frameskip: Frameskip {
        setting: 0x004d_c890,
        test: FrameskipRead::new(0x0045_d419, Register::Ecx),
        count: FrameskipRead::new(0x0042_4a7b, Register::Ecx),
        screenshot_key: Some(ScreenshotKey::new(unsafe { GameAddr::new(0x004e_49fc) })),
        captures: None,
    },
};

const CONFIG_MODE: ConfigMode = ConfigMode {
    encoding: ModeEncoding::Mode,
    byte: unsafe { GameAddr::new(0x004d_c88f) },
    unchosen_color: None,
    saves: SaveCalls::new::<4>(&[0x0045_c993], 0x0047_2710),
};

const REPLAY_STATE: ObjectStateLayout = ObjectStateLayout {
    mgr_mode: unsafe { ObjectField::new(0x004c_22c8, 16) },
    run_flags: unsafe { ObjectField::new(0x004c_2194, 0x60) },
    input_addr: unsafe { GameAddr::new(0x004e_49f0) },
    input_shoot_bit: 0x1,
    input_focus_bit: 0x8,
    skip_key: SkipKey::Bit(0x200),
    fast_forwarded: None,
};

fn sites() -> Vec<Site> {
    [core_sites(), input_sites()].concat()
}

const D3D_CREATE: ImportCall = ImportCall::Slot(0x004a_2298);
const CREATE_WINDOW: ImportCall = ImportCall::Slot(0x004a_2244);

fn core_sites() -> Vec<Site> {
    sites![
        DIRECT3D_CREATE9.call_site(0x0045_c42f, D3D_CREATE),
        DIRECT3D_CREATE9.call_site(0x0045_da12, D3D_CREATE),
        CREATE_WINDOW_EX_A.call_site(0x0045_db76, CREATE_WINDOW), // fullscreen
        CREATE_WINDOW_EX_A.call_site(0x0045_dc06, CREATE_WINDOW), // windowed
        PatchSite::replace(0x0045_d334, &[0x75, 0x08], &[0xeb, 0x5b], "UpdateFast skip"),
        const { PatchSite::unconditional(0x0045_c5d7, &[0x74, 0x0c], "fast input latency #1") },
        const { PatchSite::unconditional(0x0045_c5eb, &[0x75, 0x15], "fast input latency #2") },
        PatchSite::replace(0x0044_8e6f, &[0x75, 0x04], &[0xeb, 0x1d], "replay speed control skip"),
        // The game uses a 16-bit back buffer in fullscreen if a configuration flag is set. This skips the test for it.
        const { PatchSite::unconditional(0x0045_dd25, &[0x74, 0x11], "32-bit color skip force-16-bit branch") },
        color_choice_site(0x0045_dd67, &[0x0f, 0x95, 0xc2]), // device init
        color_choice_site(0x0045_c692, &[0x0f, 0x95, 0xc0]), // device reset
        // `mov ebx, [ebx+0x570]`. The game keeps a copy of the translation at `[ebp-0x5c]`.
        anm_z_site!(
            0x0046_8fc9,
            [0x8b, 0x9b, 0x70, 0x05, 0x00, 0x00],
            before = ["fadd dword ptr [ebp - 0x5c]"]
        ),
        // This is the same fix as `stream_fade_init_site`, but the stream object is in `edi`.
        // The displaced instruction is `mov [edi+0x94], ecx`.
        fade_init_site!(0x0047_6504, "edi", 0x14, [0x89, 0x8f, 0x94, 0x00, 0x00, 0x00]),
        const { PatchSite::unconditional(0x0043_9f44, &[0x74, 0x1c], "F10 mode toggle skip") },
        skipped_dialog_site(0x0045_c389, 0x1c),
    ]
}

fn input_sites() -> Vec<Site> {
    joy_get_pos_ex_sites(0x004a_2290, &[0x0047_10c1], &[0x0047_11f7, 0x0047_1574])
}
