//! Touhou 16.5 ~ Violet Detector, `th165.exe` v1.00a.

use super::descriptor::GameDescriptor;
use super::sites::{
    anm_z_site, color_choice_site, joy_get_pos_ex_sites, skipped_dialog_jump_sites, stream_fade_init_site,
};
use crate::config_mode::{ConfigMode, SaveCalls};
use crate::d3d9::DIRECT3D_CREATE9;
use crate::game_addr::{GameAddr, ObjectField};
use crate::hooks::patch::Site;
use crate::pacing::{
    CaptureQueue, FrameCall, Frameskip, FrameskipRead, ObjectStateLayout, ReplayLayout, ScreenshotKey, SkipKey,
};
use crate::window::CREATE_WINDOW_EX_A;
use neopatch_policy::mode_byte::ModeEncoding;
use neopatch_policy::x86::patch::{ImportCall, PatchSite, Register};

pub(super) static DESCRIPTOR: GameDescriptor = GameDescriptor {
    id: "th165",
    version: "v1.00a",
    shift_jis_archive: None,
    sites,
    frame: FrameCall::registers(0x0046_04b0, 0x0046_0f50),
    replay: Some(ReplayLayout::Objects(REPLAY_STATE)),
    mode: CONFIG_MODE,
    frameskip: Frameskip {
        setting: 0x004b_3d04,
        test: FrameskipRead::new(0x0046_1052, Register::Eax),
        count: FrameskipRead::new(0x0046_11f3, Register::Eax),
        screenshot_key: Some(ScreenshotKey::new(unsafe { GameAddr::new(0x004b_0ffc) })),
        captures: Some(CaptureQueue {
            first: unsafe { ObjectField::new(0x004e_d88c, 0x20) },
            slots: 4,
        }),
    },
};

const CONFIG_MODE: ConfigMode = ConfigMode {
    encoding: ModeEncoding::ModeAndSize,
    byte: unsafe { GameAddr::new(0x004b_3d03) },
    unchosen_color: None,
    saves: SaveCalls::new::<4>(&[0x0045_3be4, 0x0046_0800], 0x0040_2200),
};

const REPLAY_STATE: ObjectStateLayout = ObjectStateLayout {
    mgr_mode: unsafe { ObjectField::new(0x004b_565c, 12) },
    run_flags: unsafe { ObjectField::new(0x004b_552c, 0x84) },
    input_addr: unsafe { GameAddr::new(0x004b_0ff0) },
    input_shoot_bit: 0x1,
    input_focus_bit: 0x8,
    skip_key: SkipKey::Bit(0x200),
    fast_forwarded: None,
};

fn sites() -> Vec<Site> {
    [
        core_sites(),
        result_panel_sites(),
        skipped_dialog_jump_sites(0x0045_fcaa),
        input_sites(),
    ]
    .concat()
}

fn core_sites() -> Vec<Site> {
    sites![
        DIRECT3D_CREATE9.call_site(0x0046_0037, ImportCall::Slot(0x0049_6264)),
        CREATE_WINDOW_EX_A.call_site(0x0046_1852, ImportCall::Slot(0x0049_6218)),
        PatchSite::replace(0x0046_0fa7, &[0x72, 0x18], &[0xeb, 0x51], "UpdateFast skip"),
        const { PatchSite::unconditional(0x0046_02bd, &[0x0f, 0x84], "fast input latency #1") },
        const { PatchSite::unconditional(0x0046_03b8, &[0x0f, 0x85], "fast input latency #2") },
        const { PatchSite::unconditional(0x0045_053c, &[0x74, 0x1e], "replay speed control skip") },
        color_choice_site(0x0046_1c5a, &[0x0f, 0x95, 0xc0]), // device init
        color_choice_site(0x0046_0523, &[0x0f, 0x95, 0xc0]), // device reset
        anm_z_site!(0x0046_d4ff, 0x448),
        stream_fade_init_site(0x0047_761d),
    ]
}

/// Skips two out-of-bounds writes by the game.
///
/// The result panel of a photo copies each row's fade and scale to the string of the row's number, which it finds by ID.
/// The first row, which is the photo's comment, has no number. The search for it ends past the strings, so the game writes past
/// the end of its text manager on every tick that shows the panel. The sites only write if the search found a string.
/// `ebx` is the address where a failed search ends. The game does not read the flags before setting them again.
fn result_panel_sites() -> Vec<Site> {
    sites![
        // `mov [ecx+0x113], al`, which stores the string's alpha
        splice!(
            0x0043_f1e5,
            "photo result row without a number: fade store skipped",
            [0x88, 0x81, 0x13, 0x01, 0x00, 0x00],
            before = ["cmp ecx, ebx", "je 2f"],
            after = ["2:"],
        ),
        // `movss [ecx+0x120], xmm0`, which stores the string's scale
        splice!(
            0x0043_f23a,
            "photo result row without a number: scale store skipped",
            [0xf3, 0x0f, 0x11, 0x81, 0x20, 0x01, 0x00, 0x00],
            before = ["cmp ecx, ebx", "je 2f"],
            after = ["2:"],
        ),
    ]
}

fn input_sites() -> Vec<Site> {
    joy_get_pos_ex_sites(0x0049_625c, &[0x0045_fbae], &[0x0040_16d5, 0x0045_4b82])
}
