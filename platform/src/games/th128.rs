//! Touhou 12.8 ~ Fairy Wars, `th128.exe` v1.00a.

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
    id: "th128",
    version: "v1.00a",
    shift_jis_archive: None,
    sites,
    frame: FrameCall::stack_arg(0x0045_3d72, 0x0045_4bd0),
    replay: Some(ReplayLayout::Objects(REPLAY_STATE)),
    mode: CONFIG_MODE,
    frameskip: Frameskip {
        setting: 0x004d_304e,
        test: FrameskipRead::new(0x0045_4cf9, Register::Ecx),
        count: FrameskipRead::new(0x0041_fa7b, Register::Ecx),
        screenshot_key: Some(ScreenshotKey::new(unsafe { GameAddr::new(0x004d_b004) })),
        captures: None,
    },
};

const CONFIG_MODE: ConfigMode = ConfigMode {
    encoding: ModeEncoding::Mode,
    byte: unsafe { GameAddr::new(0x004d_304d) },
    unchosen_color: None,
    saves: SaveCalls::new::<4>(&[0x0045_4275], 0x0046_9ea0),
};

const REPLAY_STATE: ObjectStateLayout = ObjectStateLayout {
    mgr_mode: unsafe { ObjectField::new(0x004b_8a84, 16) },
    run_flags: unsafe { ObjectField::new(0x004b_8954, 0x60) },
    input_addr: unsafe { GameAddr::new(0x004d_aff8) },
    input_shoot_bit: 0x1,
    input_focus_bit: 0x8,
    skip_key: SkipKey::Bit(0x200),
    fast_forwarded: None,
};

fn sites() -> Vec<Site> {
    [core_sites(), input_sites()].concat()
}

const D3D_CREATE: ImportCall = ImportCall::Slot(0x0049_a298);
const CREATE_WINDOW: ImportCall = ImportCall::Slot(0x0049_a244);

fn core_sites() -> Vec<Site> {
    sites![
        DIRECT3D_CREATE9.call_site(0x0045_3b8b, D3D_CREATE),
        DIRECT3D_CREATE9.call_site(0x0045_52f2, D3D_CREATE),
        CREATE_WINDOW_EX_A.call_site(0x0045_5456, CREATE_WINDOW), // fullscreen
        CREATE_WINDOW_EX_A.call_site(0x0045_54e6, CREATE_WINDOW), // windowed
        PatchSite::replace(0x0045_4c14, &[0x75, 0x08], &[0xeb, 0x5b], "UpdateFast skip"),
        const { PatchSite::unconditional(0x0045_3d42, &[0x74, 0x0c], "fast input latency #1") },
        const { PatchSite::unconditional(0x0045_3d56, &[0x75, 0x15], "fast input latency #2") },
        const { PatchSite::unconditional(0x0044_204f, &[0x74, 0x14], "replay speed control skip") },
        const { PatchSite::unconditional(0x0045_55f9, &[0x74, 0x10], "32-bit color skip force-16-bit branch") },
        color_choice_site(0x0045_5639, &[0x0f, 0x95, 0xc2]), // device init
        color_choice_site(0x0045_3dfe, &[0x0f, 0x95, 0xc0]), // device reset
        // `fadd [ebx+0x478]`. The game keeps a copy of the translation at `[ebp-0x14]`.
        anm_z_site!(
            0x0046_0b24,
            [0xd8, 0x83, 0x78, 0x04, 0x00, 0x00],
            after = ["fadd dword ptr [ebp - 0x14]"]
        ),
        // This is the same fix as `stream_7c_fade_init_site`, but the stream object is in `edi` and is constructed in two places.
        // The displaced instructions are `mov [edi+0x60], eax` and `mov [edi+0x64], eax`.
        fade_init_site!(0x0046_d526, "edi", 0x14, [0x89, 0x47, 0x60, 0x89, 0x47, 0x64]),
        fade_init_site!(0x0046_ca40, "edi", 0x14, [0x89, 0x47, 0x60, 0x89, 0x47, 0x64]),
        const { PatchSite::unconditional(0x0043_36b4, &[0x74, 0x1c], "F10 mode toggle skip") },
        skipped_dialog_site(0x0045_3aeb, 0x1c),
    ]
}

fn input_sites() -> Vec<Site> {
    joy_get_pos_ex_sites(0x0049_a290, &[0x0046_8901], &[0x0046_8a37, 0x0046_8d74])
}
