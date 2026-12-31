//! Touhou 7 ~ Perfect Cherry Blossom, `th07.exe` v1.00b.

use super::descriptor::{GameDescriptor, ModeSource};
use super::sites::{color_choice_site, joy_get_pos_ex_sites, keyboard_reacquire_site};
use crate::config_mode::{ConfigMode, SaveCalls};
use crate::d3d8::DIRECT3D_CREATE8;
use crate::game_addr::GameAddr;
use crate::hooks::patch::Site;
use crate::pacing::{
    FrameCall, Frameskip, FrameskipRead, ImageStateLayout, InputWord, ReplayLayout, ScreenshotKey, SharedFocus,
};
use crate::window::CREATE_WINDOW_EX_A;
use neopatch_policy::mode_byte::ModeEncoding;
use neopatch_policy::x86::patch::{ImportCall, PatchSite, Register};

pub(super) static DESCRIPTOR: GameDescriptor = GameDescriptor {
    id: "th07",
    version: "v1.00b",
    shift_jis_archive: None,
    sites,
    frame: FrameCall::registers(0x0043_41f7, 0x0043_46e0),
    replay: Some(ReplayLayout::Image(REPLAY_STATE)),
    mode: ModeSource::Config(CONFIG_MODE),
    frameskip: Frameskip {
        setting: 0x0057_5a8b,
        test: FrameskipRead::new(0x0043_4908, Register::Eax),
        count: FrameskipRead::new(0x0043_90bd, Register::Eax),
        screenshot_key: Some(ScreenshotKey::Held {
            keys: HELD_KEYS,
            before: unsafe { GameAddr::new(0x004b_9e54) },
            bit: 0x800,
        }),
        captures: None,
    },
};

/// The keys held in the current tick.
const HELD_KEYS: GameAddr<u32> = unsafe { GameAddr::new(0x004b_9e4c) };

const CONFIG_MODE: ConfigMode = ConfigMode {
    encoding: ModeEncoding::Mode,
    byte: unsafe { GameAddr::new(0x0057_5a8a) },
    unchosen_color: Some(unsafe { GameAddr::new(0x0057_5a86) }),
    saves: SaveCalls::new::<4>(&[0x0043_4433], 0x0043_1540),
};

const REPLAY_STATE: ImageStateLayout = ImageStateLayout {
    state: unsafe { GameAddr::new(0x0057_5aa4) },
    flags: unsafe { GameAddr::new(0x0062_f648) },
    replay_bit: 0x8,
    paused: unsafe { GameAddr::new(0x0062_f64c) },
    input: InputWord::At(HELD_KEYS),
    shared_focus: Some(SharedFocus {
        count: unsafe { GameAddr::new(0x0049_fe1c) },
        from: 10,
    }),
};

fn sites() -> Vec<Site> {
    [core_sites(), loop_sites(), mode_sites(), input_sites()].concat()
}

const CREATE_WINDOW: ImportCall = ImportCall::Slot(0x0048_d1e8);

fn core_sites() -> Vec<Site> {
    sites![
        DIRECT3D_CREATE8.call_site(0x0043_4a45, ImportCall::Stub(0x0046_1a9c)),
        CREATE_WINDOW_EX_A.call_site(0x0043_4b24, CREATE_WINDOW), // fullscreen
        CREATE_WINDOW_EX_A.call_site(0x0043_4b8c, CREATE_WINDOW), // windowed
        const { PatchSite::unconditional(0x0043_4c24, &[0x75, 0x10], "32-bit color skip force-16-bit branch") },
        color_choice_site(0x0043_4c6f, &[0x75, 0x09]), // device init
    ]
}

/// Reorders the frame function from "draw -> tick -> wait -> present" to "tick -> draw -> present" so that each call runs one tick.
///
/// The game's own limiter never runs, so neopatch's pacer is the only wait source.
fn loop_sites() -> Vec<Site> {
    sites![
        // The function returned at once while another program was in the foreground (`WM_ACTIVATEAPP`).
        const { PatchSite::unconditional(0x0043_46f0, &[0x75, 0x07], "frame loop: runs while inactive") },
        // This jump went to the limiter if a tick had not been presented yet.
        PatchSite::nop(
            0x0043_4702,
            &[0x0f, 0x85, 0x18, 0x01, 0x00, 0x00],
            "frame loop: every call runs a tick",
        ),
        // This jump skipped the drawing if there were ticks left to skip. Now it is always taken.
        const { PatchSite::unconditional(0x0043_4718, &[0x7f, 0x74], "frame loop: no drawing before the tick") },
        // The drawing's last call, `EndScene`, is rewritten in fewer bytes to fit a jump to the present.
        PatchSite::replace(
            0x0043_477f,
            &[
                0x8b, 0x08, 0x8b, 0x15, 0x58, 0x59, 0x57, 0x00, 0x52, 0xff, 0x91, 0x8c, 0x00, 0x00, 0x00,
            ],
            &[
                0x50, 0x8b, 0x08, 0xff, 0x91, 0x8c, 0x00, 0x00, 0x00, 0xe9, 0x8b, 0x02, 0x00, 0x00, 0x90,
            ],
            "frame loop: present after the drawing",
        ),
        // The limiter's start becomes a jump to its draw test, past its clock.
        PatchSite::replace(
            0x0043_4820,
            &[0x0f, 0xb6, 0x05, 0x8a, 0x5a, 0x57, 0x00],
            &[0xe9, 0xe3, 0x00, 0x00, 0x00, 0x90, 0x90],
            "frame limiter skip",
        ),
        // If there are no ticks left to skip, then the draw test goes to the drawing instead of the present.
        PatchSite::replace(
            0x0043_491a,
            &[0xe9, 0xf9, 0x00, 0x00, 0x00],
            &[0xe9, 0xfb, 0xfd, 0xff, 0xff],
            "frame loop: drawing after the tick",
        ),
        // If there are ticks left to skip, then the draw test returns from the function instead of looping inside it.
        PatchSite::replace(
            0x0043_491f,
            &[0xe9, 0xe4, 0xfd, 0xff, 0xff],
            &[0xe9, 0x0d, 0x01, 0x00, 0x00],
            "frame loop: a skipped tick returns",
        ),
    ]
}

fn mode_sites() -> Vec<Site> {
    sites![
        PatchSite::replace(
            0x0045_69d8,
            &[0x75, 0x09],
            &[0xeb, 0x15],
            "Option menu mode entry skip (left)",
        ),
        PatchSite::replace(
            0x0045_6b7d,
            &[0x7c, 0x09],
            &[0xeb, 0x15],
            "Option menu mode entry skip (right)",
        ),
    ]
}

fn input_sites() -> Vec<Site> {
    let mut sites = joy_get_pos_ex_sites(0x0048_d220, &[], &[0x0043_02aa, 0x0043_042e, 0x0043_0a02]);
    sites.push(keyboard_reacquire_site(0x0043_0f03).into());
    sites
}
