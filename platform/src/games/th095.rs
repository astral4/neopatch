//! Touhou 9.5 ~ Shoot the Bullet, `th095.exe` v1.02a.

use super::descriptor::{GameDescriptor, ModeSource};
use super::sites::{color_choice_site, joy_get_pos_ex_sites};
use crate::config_mode::{ConfigMode, SaveCalls};
use crate::d3d8::DIRECT3D_CREATE8;
use crate::game_addr::{GameAddr, ObjectField};
use crate::hooks::patch::Site;
use crate::pacing::{CaptureQueue, FrameCall, Frameskip, FrameskipRead, ObjectStateLayout, ReplayLayout, SkipKey};
use crate::window::CREATE_WINDOW_EX_A;
use neopatch_policy::mode_byte::ModeEncoding;
use neopatch_policy::x86::patch::{ImportCall, PatchSite, Register};

pub(super) static DESCRIPTOR: GameDescriptor = GameDescriptor {
    id: "th095",
    version: "v1.02a",
    shift_jis_archive: None,
    sites,
    frame: FrameCall::registers(0x0042_046f, 0x0042_0770),
    replay: Some(ReplayLayout::Objects(REPLAY_STATE)),
    mode: ModeSource::Config(CONFIG_MODE),
    frameskip: Frameskip {
        setting: 0x004c_483c,
        test: FrameskipRead::new(0x0042_0861, Register::Ecx),
        count: FrameskipRead::new(0x0042_3880, Register::Eax),
        screenshot_key: None,
        captures: Some(CaptureQueue {
            first: unsafe { ObjectField::new(0x004c_a1b8, 0xc) },
            slots: 1,
        }),
    },
};

const CONFIG_MODE: ConfigMode = ConfigMode {
    encoding: ModeEncoding::Mode,
    byte: unsafe { GameAddr::new(0x004c_483b) },
    unchosen_color: None,
    saves: SaveCalls::new::<4>(&[0x0042_06ad], 0x0041_ac50),
};

const REPLAY_STATE: ObjectStateLayout = ObjectStateLayout {
    mgr_mode: unsafe { ObjectField::new(0x004c_4e74, 0) },
    run_flags: unsafe { ObjectField::new(0x004b_dec8, 0xfc) },
    input_addr: unsafe { GameAddr::new(0x004b_e218) },
    // The shutter key (Z).
    input_shoot_bit: 0x2,
    input_focus_bit: 0x4,
    skip_key: SkipKey::Bit(0x100),
    fast_forwarded: None,
};

fn sites() -> Vec<Site> {
    [core_sites(), mode_sites(), input_sites()].concat()
}

const CREATE_WINDOW: ImportCall = ImportCall::Slot(0x0049_51fc);

fn core_sites() -> Vec<Site> {
    sites![
        DIRECT3D_CREATE8.call_site(0x0042_0b58, ImportCall::Stub(0x0045_83dc)),
        CREATE_WINDOW_EX_A.call_site(0x0042_0c47, CREATE_WINDOW), // fullscreen
        CREATE_WINDOW_EX_A.call_site(0x0042_0caf, CREATE_WINDOW), // windowed
        // The frame function returns without running a tick until its deadline. This jump skips its limiter, so every call runs a tick.
        PatchSite::replace(
            0x0042_07c3,
            &[0x0f, 0x8a, 0x3d, 0x01, 0x00, 0x00],
            &[0xe9, 0x28, 0x00, 0x00, 0x00, 0x90],
            "frame limiter skip",
        ),
        // The game uses a 16-bit back buffer if its options force it or if the configured color depth is 16-bit.
        // Both tests are skipped. The settings still apply to textures.
        const { PatchSite::unconditional(0x0042_0e6a, &[0x74, 0x10], "32-bit color skip force-16-bit branch") },
        color_choice_site(0x0042_0eb5, &[0x75, 0x09]), // device init
    ]
}

fn mode_sites() -> Vec<Site> {
    sites![
        PatchSite::replace(
            0x0044_fa60,
            &[0x2b, 0xd1],
            &[0x8b, 0xd1],
            "Option menu mode entry skip (left)",
        ),
        PatchSite::replace(
            0x0044_ffcc,
            &[0x2b, 0xc8],
            &[0x8b, 0xc8],
            "Option menu mode entry skip (right)",
        ),
    ]
}

fn input_sites() -> Vec<Site> {
    joy_get_pos_ex_sites(0x0049_5268, &[], &[0x0041_93ba, 0x0041_93ca, 0x0041_9477, 0x0041_995c])
}
