//! Touhou 8 ~ Imperishable Night, `th08.exe` v1.00d.

use super::descriptor::{GameDescriptor, ModeSource};
use super::sites::{color_choice_site, joy_get_pos_ex_sites};
use crate::config_mode::{ConfigMode, SaveCalls};
use crate::d3d8::DIRECT3D_CREATE8;
use crate::game_addr::GameAddr;
use crate::hooks::patch::Site;
use crate::pacing::{FrameCall, Frameskip, FrameskipRead, ImageStateLayout, InputWord, ReplayLayout, SharedFocus};
use crate::window::CREATE_WINDOW_EX_A;
use neopatch_policy::mode_byte::ModeEncoding;
use neopatch_policy::x86::patch::{ImportCall, PatchSite, Register};

pub(super) static DESCRIPTOR: GameDescriptor = GameDescriptor {
    id: "th08",
    version: "v1.00d",
    shift_jis_archive: None,
    sites,
    frame: FrameCall::registers(0x0044_1b15, 0x0044_1e70),
    replay: Some(ReplayLayout::Image(REPLAY_STATE)),
    mode: ModeSource::Config(CONFIG_MODE),
    frameskip: Frameskip {
        setting: 0x017c_e893,
        test: FrameskipRead::new(0x0044_1fa2, Register::Ecx),
        count: FrameskipRead::new(0x0044_6f6b, Register::Eax),
        screenshot_key: None,
        captures: None,
    },
};

const CONFIG_MODE: ConfigMode = ConfigMode {
    encoding: ModeEncoding::Mode,
    byte: unsafe { GameAddr::new(0x017c_e892) },
    unchosen_color: None,
    saves: SaveCalls::new::<4>(&[0x0044_1d4f], 0x0043_e8f0),
};

const REPLAY_STATE: ImageStateLayout = ImageStateLayout {
    state: unsafe { GameAddr::new(0x017c_e8b0) },
    flags: unsafe { GameAddr::new(0x0164_d0b4) },
    replay_bit: 0x8,
    paused: unsafe { GameAddr::new(0x0164_d0ba) },
    input: InputWord::At(unsafe { GameAddr::new(0x0164_d528) }),
    shared_focus: Some(SharedFocus {
        count: unsafe { GameAddr::new(0x0164_d51c) },
        from: 10,
    }),
};

fn sites() -> Vec<Site> {
    [core_sites(), mode_sites(), input_sites()].concat()
}

const CREATE_WINDOW: ImportCall = ImportCall::Slot(0x004b_4204);

fn core_sites() -> Vec<Site> {
    sites![
        DIRECT3D_CREATE8.call_site(0x0044_2208, ImportCall::Stub(0x0047_6cec)),
        CREATE_WINDOW_EX_A.call_site(0x0044_22e7, CREATE_WINDOW), // fullscreen
        CREATE_WINDOW_EX_A.call_site(0x0044_234f, CREATE_WINDOW), // windowed
        // The frame function returns without running a tick until its deadline. This jump skips its limiter so every call runs a tick.
        PatchSite::replace(
            0x0044_1ecf,
            &[0x0f, 0x8a, 0x6f, 0x01, 0x00, 0x00],
            &[0xe9, 0x28, 0x00, 0x00, 0x00, 0x90],
            "frame limiter skip",
        ),
        const { PatchSite::unconditional(0x0044_2512, &[0x75, 0x10], "32-bit color skip force-16-bit branch") },
        color_choice_site(0x0044_255e, &[0x75, 0x09]), // device init
    ]
}

fn mode_sites() -> Vec<Site> {
    sites![
        PatchSite::replace(
            0x0046_8d3a,
            &[0x75, 0x09],
            &[0xeb, 0x15],
            "Option menu mode entry skip (left)",
        ),
        PatchSite::replace(
            0x0046_91c2,
            &[0x7c, 0x09],
            &[0xeb, 0x15],
            "Option menu mode entry skip (right)",
        ),
    ]
}

fn input_sites() -> Vec<Site> {
    joy_get_pos_ex_sites(0x004b_423c, &[], &[0x0043_d0da, 0x0043_d15e, 0x0043_d822])
}
