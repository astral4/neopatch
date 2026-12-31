//! Touhou 6 ~ the Embodiment of Scarlet Devil, `東方紅魔郷.exe` v1.02h.

use super::descriptor::{GameDescriptor, ModeSource};
use super::sites::{color_choice_site, joy_get_pos_ex_sites, keyboard_reacquire_site};
use crate::config_mode::{ConfigMode, SaveCalls};
use crate::d3d8::DIRECT3D_CREATE8;
use crate::game_addr::{GameAddr, live};
use crate::hooks::patch::Site;
use crate::modules::in_host_image;
use crate::pacing::{
    FrameCall, Frameskip, FrameskipRead, ImageStateLayout, InputWord, ReplayLayout, SharedFocus, undrawn_read_site,
};
use crate::untrusted::is_string;
use crate::window::CREATE_WINDOW_EX_A;
use neopatch_policy::mode_byte::ModeEncoding;
use neopatch_policy::x86::patch::{DirectCall, ImportCall, PatchSite, Register};
use std::ffi::CStr;
use std::ptr::with_exposed_provenance;

pub(super) static DESCRIPTOR: GameDescriptor = GameDescriptor {
    id: "th06",
    version: "v1.02h",
    shift_jis_archive: Some(ARCHIVE_NAME),
    sites,
    frame: FrameCall::registers(0x0042_04ff, 0x0042_06e0),
    replay: Some(ReplayLayout::Image(REPLAY_STATE)),
    mode: ModeSource::Config(CONFIG_MODE),
    frameskip: Frameskip {
        setting: 0x006c_6e4b,
        // No jump lands on the read's second instruction.
        test: FrameskipRead::cleared_al(0x0042_0709),
        count: FrameskipRead::new(0x0042_3f71, Register::Eax),
        screenshot_key: None,
        captures: None,
    },
};

/// The name of the first archive that the game loads (`紅魔郷IN.dat` in Shift-JIS). The game does not start without it.
const ARCHIVE_NAME: &CStr = c"\x8d\x67\x96\x82\x8b\xbdIN.dat";

const CONFIG_MODE: ConfigMode = ConfigMode {
    encoding: ModeEncoding::Mode,
    byte: unsafe { GameAddr::new(0x006c_6e4a) },
    unchosen_color: Some(unsafe { GameAddr::new(0x006c_6e46) }),
    saves: SaveCalls::new::<0>(&[0x0042_0661], 0x0041_e460),
};

const REPLAY_STATE: ImageStateLayout = ImageStateLayout {
    state: unsafe { GameAddr::new(0x006c_6ea0) },
    flags: unsafe { GameAddr::new(0x0069_bcbc) },
    replay_bit: u32::MAX,
    paused: unsafe { GameAddr::new(0x0069_d4bf) },
    input: InputWord::Returned(DirectCall { at: 0x0042_3361, callee: 0x0041_d820 }),
    shared_focus: Some(SharedFocus {
        count: unsafe { GameAddr::new(0x0069_d8f4) },
        from: 8,
    }),
};

fn sites() -> Vec<Site> {
    [core_sites(), loop_sites(), mode_sites(), input_sites()].concat()
}

const CREATE_WINDOW: ImportCall = ImportCall::Slot(0x0046_a1c8);

fn core_sites() -> Vec<Site> {
    sites![
        DIRECT3D_CREATE8.call_site(0x0042_0bd5, ImportCall::Stub(0x0043_ebac)),
        CREATE_WINDOW_EX_A.call_site(0x0042_0cb2, CREATE_WINDOW), // fullscreen
        CREATE_WINDOW_EX_A.call_site(0x0042_0d1a, CREATE_WINDOW), // windowed
        const { PatchSite::unconditional(0x0042_0eb1, &[0x75, 0x10], "32-bit color skip force-16-bit branch") },
        color_choice_site(0x0042_0f2b, &[0x75, 0x09]), // device init
        // No jump lands on the read's second instruction.
        undrawn_read_site(0x0040_4215, DESCRIPTOR.frameskip.setting),
    ]
}

/// Reorders the frame function from "draw -> tick -> wait -> present" to "tick -> draw -> present" so that each call runs one tick.
///
/// The game's own limiter never runs, so neopatch's pacer is the only wait source.
fn loop_sites() -> Vec<Site> {
    sites![
        // The function returned at once while another program was in the foreground (`WM_ACTIVATEAPP`).
        const { PatchSite::unconditional(0x0042_06f0, &[0x75, 0x07], "frame loop: runs while inactive") },
        // This jump went to the limiter if a tick had not been presented yet. Now it always goes to the tick.
        PatchSite::replace(
            0x0042_0703,
            &[0x0f, 0x85, 0x8b, 0x01, 0x00, 0x00],
            &[0xe9, 0x05, 0x01, 0x00, 0x00, 0x90],
            "frame loop: every call runs a tick",
        ),
        // If there are ticks left to skip, then the draw test returns from the function instead of going to the tick.
        PatchSite::replace(
            0x0042_071a,
            &[0x0f, 0x8f, 0xed, 0x00, 0x00, 0x00],
            &[0x0f, 0x8d, 0x20, 0x04, 0x00, 0x00],
            "frame loop: a skipped tick returns",
        ),
        // The drawing's last call, `SetTexture(0, NULL)`, is rewritten in fewer bytes to fit a jump to the present.
        PatchSite::replace(
            0x0042_07f9,
            &[
                0x8b, 0x0d, 0x20, 0x6d, 0x6c, 0x00, 0x8b, 0x11, 0xa1, 0x20, 0x6d, 0x6c, 0x00, 0x50, 0xff, 0x92, 0xf4,
                0x00, 0x00, 0x00,
            ],
            &[
                0xa1, 0x20, 0x6d, 0x6c, 0x00, 0x50, 0x8b, 0x08, 0xff, 0x91, 0xf4, 0x00, 0x00, 0x00, 0xe9, 0xff, 0x01,
                0x00, 0x00, 0x90,
            ],
            "frame loop: present after the drawing",
        ),
        // The limiter's start becomes a jump to where it sets the game's speed to 1 step per frame.
        PatchSite::replace(
            0x0042_0894,
            &[0x33, 0xc9, 0x8a, 0x0d, 0x4a, 0x6e, 0x6c, 0x00],
            &[0xe9, 0x4a, 0x00, 0x00, 0x00, 0x90, 0x90, 0x90],
            "frame loop: one step per tick",
        ),
        // After setting the speed, the limiter goes to the draw test instead of its clock.
        PatchSite::replace(
            0x0042_08ed,
            &[0x6a, 0x01, 0xff, 0x15, 0x50, 0xa2, 0x46, 0x00],
            &[0xe9, 0x17, 0xfe, 0xff, 0xff, 0x90, 0x90, 0x90],
            "frame limiter skip",
        ),
    ]
}

fn mode_sites() -> Vec<Site> {
    sites![
        PatchSite::replace(
            0x0043_9505,
            &[0x7f, 0x0a],
            &[0xeb, 0x1e],
            "Option menu mode entry skip (left)",
        ),
        PatchSite::nop(0x0043_9734, &[0x40], "Option menu mode entry skip (right)"),
    ]
}

fn input_sites() -> Vec<Site> {
    let mut sites = joy_get_pos_ex_sites(0x0046_a25c, &[], &[0x0041_cf7a, 0x0041_d002, 0x0041_d6cd]);
    sites.push(keyboard_reacquire_site(0x0041_dc58).into());
    sites
}

/// The address and value of the configuration's name (`東方紅魔郷.cfg` in Shift-JIS) in the game's configuration tool, `custom.exe`.
const TOOL_CFG_NAME_VA: usize = 0x0040_9140;
const TOOL_CFG_NAME: &[u8] = b"\x93\x8c\x95\xfb\x8d\x67\x96\x82\x8b\xbd.cfg";

/// The name of the game's archive if the host is the game's configuration tool. Returns `None` for any other host.
///
/// The tool also loads the DLL because it uses DirectInput for its controller settings.
/// It accesses the game's configuration by the same Shift-JIS name that the game uses, so it needs the same file name hooks
/// to find the same file outside a Japanese locale.
pub(crate) fn config_tool_archive() -> Option<&'static CStr> {
    let at = live(TOOL_CFG_NAME_VA);
    let is_tool =
        in_host_image(at, TOOL_CFG_NAME.len() + 1) && is_string(with_exposed_provenance::<u8>(at), TOOL_CFG_NAME);
    is_tool.then_some(ARCHIVE_NAME)
}
