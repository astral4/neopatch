//! Touhou 12 ~ Undefined Fantastic Object, `th12.exe` v1.00b.

use super::descriptor::GameDescriptor;
use super::sites::{
    anm_z_site, color_choice_site, joy_get_pos_ex_sites, skipped_dialog_site, stream_7c_fade_init_site,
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
    id: "th12",
    version: "v1.00b",
    shift_jis_archive: None,
    sites,
    frame: FrameCall::stack_arg(0x0044_f8aa, 0x0045_03f0),
    replay: Some(ReplayLayout::Objects(REPLAY_STATE)),
    mode: CONFIG_MODE,
    frameskip: Frameskip {
        setting: 0x004c_eace,
        test: FrameskipRead::new(0x0045_04f1, Register::Ecx),
        count: FrameskipRead::new(0x0041_cc5c, Register::Ecx),
        screenshot_key: Some(ScreenshotKey::new(unsafe { GameAddr::new(0x004d_48c4) })),
        captures: None,
    },
};

const CONFIG_MODE: ConfigMode = ConfigMode {
    encoding: ModeEncoding::Mode,
    byte: unsafe { GameAddr::new(0x004c_eacd) },
    unchosen_color: None,
    saves: SaveCalls::new::<4>(&[0x0044_fd0e], 0x0046_3e80),
};

const REPLAY_STATE: ObjectStateLayout = ObjectStateLayout {
    mgr_mode: unsafe { ObjectField::new(0x004b_4518, 16) },
    run_flags: unsafe { ObjectField::new(0x004b_44e8, 0x60) },
    input_addr: unsafe { GameAddr::new(0x004d_48b8) },
    input_shoot_bit: 0x1,
    input_focus_bit: 0x8,
    skip_key: SkipKey::Bit(0x200),
    fast_forwarded: None,
};

fn sites() -> Vec<Site> {
    [core_sites(), input_sites()].concat()
}

const D3D_CREATE: ImportCall = ImportCall::Stub(0x0046_c6b6);
const CREATE_WINDOW: ImportCall = ImportCall::Slot(0x0049_8250);

fn core_sites() -> Vec<Site> {
    sites![
        DIRECT3D_CREATE9.call_site(0x0044_f6fc, D3D_CREATE),
        DIRECT3D_CREATE9.call_site(0x0045_0a42, D3D_CREATE),
        CREATE_WINDOW_EX_A.call_site(0x0045_0bb8, CREATE_WINDOW), // fullscreen
        CREATE_WINDOW_EX_A.call_site(0x0045_0c45, CREATE_WINDOW), // windowed
        PatchSite::replace(0x0045_0424, &[0x75, 0x08], &[0xeb, 0x43], "UpdateFast skip"),
        const { PatchSite::unconditional(0x0044_f87a, &[0x74, 0x0c], "fast input latency #1") },
        const { PatchSite::unconditional(0x0044_f88e, &[0x75, 0x15], "fast input latency #2") },
        const { PatchSite::unconditional(0x0043_c54f, &[0x74, 0x14], "replay speed control skip") },
        const { PatchSite::unconditional(0x0045_0d55, &[0x74, 0x11], "32-bit color skip force-16-bit branch") },
        color_choice_site(0x0045_0d97, &[0x0f, 0x95, 0xc2]), // device init
        color_choice_site(0x0044_f935, &[0x0f, 0x95, 0xc0]), // device reset
        // `fadd [ebx+0x444]`. The game keeps a copy of the translation at `[esp+0x48]`, which is 4 bytes further here.
        anm_z_site!(
            0x0045_ba6d,
            [0xd8, 0x83, 0x44, 0x04, 0x00, 0x00],
            after = ["fadd dword ptr [esp + 0x4c]"]
        ),
        stream_7c_fade_init_site(0x0046_6665),
        const { PatchSite::unconditional(0x0042_f064, &[0x74, 0x1c], "F10 mode toggle skip") },
        skipped_dialog_site(0x0044_f660, 0x1a),
    ]
}

fn input_sites() -> Vec<Site> {
    joy_get_pos_ex_sites(0x0049_829c, &[0x0046_29b4], &[0x0046_2ad7, 0x0046_2e14])
}
