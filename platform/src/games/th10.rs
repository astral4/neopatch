//! Touhou 10 ~ Mountain of Faith, `th10.exe` v1.00a.

use super::descriptor::{GameDescriptor, ModeSource};
use super::sites::{anm_z_site, color_choice_site, fade_init_site, joy_get_pos_ex_sites};
use crate::d3d9::DIRECT3D_CREATE9;
use crate::dialog::{ConfigBit, DIALOG_BOX_PARAM_A};
use crate::game_addr::{GameAddr, ObjectField};
use crate::hooks::patch::Site;
use crate::pacing::{FrameCall, Frameskip, FrameskipRead, ObjectStateLayout, ReplayLayout, ScreenshotKey, SkipKey};
use crate::window::CREATE_WINDOW_EX_A;
use neopatch_policy::dialog::{AskEveryTimeBox, DialogLayout};
use neopatch_policy::x86::patch::{ImportCall, PatchSite, Register};

pub(super) static DESCRIPTOR: GameDescriptor = GameDescriptor {
    id: "th10",
    version: "v1.00a",
    shift_jis_archive: None,
    sites,
    frame: FrameCall::stack_arg(0x0043_8d31, 0x0043_9390),
    replay: Some(ReplayLayout::Objects(REPLAY_STATE)),
    mode: ModeSource::Dialog(DIALOG_LAYOUT),
    frameskip: Frameskip {
        setting: 0x0049_1d66,
        test: FrameskipRead::new(0x0043_947b, Register::Ecx),
        count: FrameskipRead::new(0x0041_366a, Register::Ecx),
        screenshot_key: Some(ScreenshotKey::Pressed {
            // The game keeps the newly pressed keys in the upper half of this word.
            keys: unsafe { GameAddr::new(0x0047_4e34) },
            bit: 0x0800_0000,
        }),
        captures: None,
    },
};

// The dialog's procedure always checks the "ask every time" box and saves its state when the dialog ends.
// Without `ask`, a dialog that neopatch forces open would turn the setting on.
const DIALOG_LAYOUT: DialogLayout<ConfigBit> = DialogLayout::ModeButtons {
    fullscreen: 0xc9,
    windowed: 0xcb,
    ask: AskEveryTimeBox {
        checkbox: 0xca,
        setting: ConfigBit {
            word: unsafe { GameAddr::new(0x0049_1d78) },
            bit: 0x100,
        },
    },
};

const REPLAY_STATE: ObjectStateLayout = ObjectStateLayout {
    mgr_mode: unsafe { ObjectField::new(0x0047_7838, 16) },
    run_flags: unsafe { ObjectField::new(0x0047_7810, 0x58) },
    input_addr: unsafe { GameAddr::new(0x0047_4e30) },
    input_shoot_bit: 0x1,
    input_focus_bit: 0x4,
    skip_key: SkipKey::Bit(0x100),
    fast_forwarded: None,
};

fn sites() -> Vec<Site> {
    [core_sites(), dialog_sites(), input_sites()].concat()
}

const D3D_CREATE: ImportCall = ImportCall::Stub(0x0045_2176);
const CREATE_WINDOW: ImportCall = ImportCall::Slot(0x0046_6238);

fn core_sites() -> Vec<Site> {
    sites![
        DIRECT3D_CREATE9.call_site(0x0043_8bc3, D3D_CREATE),
        DIRECT3D_CREATE9.call_site(0x0043_9702, D3D_CREATE),
        CREATE_WINDOW_EX_A.call_site(0x0043_97dc, CREATE_WINDOW), // fullscreen
        CREATE_WINDOW_EX_A.call_site(0x0043_982c, CREATE_WINDOW), // windowed
        // The frame function returns without running a tick until its deadline.
        // These sites skip that test and the loop that advances the deadline, so every call runs a tick.
        PatchSite::nop(
            0x0043_93b7,
            &[0x0f, 0x85, 0x6a, 0x01, 0x00, 0x00],
            "UpdateFast skip (the wait)",
        ),
        const { PatchSite::unconditional(0x0043_93c5, &[0x75, 0x22], "UpdateFast skip (the deadline)") },
        const { PatchSite::unconditional(0x0042_a401, &[0x74, 0x1a], "replay speed control skip") },
        const { PatchSite::unconditional(0x0043_98d4, &[0x74, 0x11], "32-bit color skip force-16-bit branch") },
        // A device reset reuses the parameters set here, so there is no second site.
        color_choice_site(0x0043_9916, &[0x0f, 0x95, 0xc1]), // device init
        // The z coordinate in mode 2 mistakenly uses the y of one of its terms. The operand becomes the term's z.
        PatchSite::replace(
            0x0044_343b,
            &[0xd9, 0x80, 0x50, 0x03, 0x00, 0x00],
            &[0xd9, 0x80, 0x54, 0x03, 0x00, 0x00],
            "AnmManager mode 2 y -> z",
        ),
        // `mov ebx, [ebx+0x35c]`. The game keeps a copy of the translation at `[esp+0x74]`, which is 4 bytes further here.
        anm_z_site!(
            0x0044_438e,
            [0x8b, 0x9b, 0x5c, 0x03, 0x00, 0x00],
            before = ["fadd dword ptr [esp + 0x78]"]
        ),
        // This is the same fix as `stream_fade_init_site` for th10's stream object, which has a different constructor.
        // The displaced instruction is `mov [esi+0x10], 1`.
        fade_init_site!(0x0044_d6cb, "esi", 0x14, [0xc7, 0x46, 0x10, 0x01, 0x00, 0x00, 0x00]),
    ]
}

fn dialog_sites() -> Vec<Site> {
    sites![
        // This jump skips the dialog unless the configuration says to ask every time.
        PatchSite::nop(0x0043_8b7b, &[0x74, 0x21], "force startup dialog"),
        DIALOG_BOX_PARAM_A.call_site(0x0043_8b8c, ImportCall::Slot(0x0046_6264)),
    ]
}

fn input_sites() -> Vec<Site> {
    joy_get_pos_ex_sites(0x0046_6280, &[0x0044_a0c4], &[0x0044_a1f7, 0x0044_a534])
}
