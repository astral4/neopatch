//! Touhou 20 ~ Fossilized Wonders, `th20.exe` v1.00a.

use super::descriptor::{GameDescriptor, ModeSource};
use super::sites::{
    TEN_RADIO_LAYOUT, color_choice_site, forced_dialog_site, hidden_dialog_site, joy_get_pos_ex_sites,
    topmost_skip_site,
};
use crate::d3d9::DIRECT3D_CREATE9;
use crate::dialog::CREATE_DIALOG_PARAM_W;
use crate::dinput8::DIRECT_INPUT8_CREATE;
use crate::game_addr::{GameAddr, ObjectField};
use crate::hooks::patch::Site;
use crate::pacing::{FrameCall, Frameskip, FrameskipRead, ObjectStateLayout, ReplayLayout, ScreenshotKey, SkipKey};
use crate::window::CREATE_WINDOW_EX_W;
use neopatch_policy::x86::patch::{ImportCall, PatchSite, Register};

pub(super) static DESCRIPTOR: GameDescriptor = GameDescriptor {
    id: "th20",
    version: "v1.00a",
    shift_jis_archive: None,
    sites,
    frame: FrameCall::registers(0x0041_eba3, 0x0041_9de0),
    replay: Some(ReplayLayout::Objects(REPLAY_STATE)),
    mode: ModeSource::Dialog(TEN_RADIO_LAYOUT),
    frameskip: Frameskip {
        setting: 0x005c_4f84,
        test: FrameskipRead::new(0x0041_9f35, Register::Eax),
        count: FrameskipRead::new(0x004a_bedd, Register::Ecx),
        screenshot_key: Some(ScreenshotKey::new(unsafe { GameAddr::new(0x005b_8e40) })),
        captures: None,
    },
};

const REPLAY_STATE: ObjectStateLayout = ObjectStateLayout {
    mgr_mode: unsafe { ObjectField::new(0x005c_60fc, 16) },
    run_flags: unsafe { ObjectField::new(0x005b_a828, 0xe8) },
    input_addr: unsafe { GameAddr::new(0x005b_88b0) },
    input_shoot_bit: 0x1,
    input_focus_bit: 0x8,
    skip_key: SkipKey::Ctrl { active: unsafe { GameAddr::new(0x005b_67c0) } },
    fast_forwarded: Some(unsafe { ObjectField::new(0x005c_60fc, 0x14) }),
};

fn sites() -> Vec<Site> {
    [core_sites(), mode_sites(), dialog_sites(), input_sites()].concat()
}

const CREATE_WINDOW: ImportCall = ImportCall::Slot(0x0056_c298);
const SET_WINDOW_POS_SLOT: usize = 0x0056_c22c;
const CREATE_DIALOG: ImportCall = ImportCall::Slot(0x0056_c230);

fn core_sites() -> Vec<Site> {
    sites![
        DIRECT3D_CREATE9.call_site(0x0041_c335, ImportCall::Stub(0x0054_066c)),
        CREATE_WINDOW_EX_W.call_site(0x0041_cecf, CREATE_WINDOW), // fullscreen
        CREATE_WINDOW_EX_W.call_site(0x0041_cf7f, CREATE_WINDOW), // windowed
        CREATE_WINDOW_EX_W.call_site(0x0041_cff6, CREATE_WINDOW), // borderless
        topmost_skip_site(0x0041_d476, SET_WINDOW_POS_SLOT),      // activation
        topmost_skip_site(0x0041_d496, SET_WINDOW_POS_SLOT),      // deactivation
        PatchSite::replace(0x0041_9e64, &[0x72, 0x09], &[0xeb, 0x65], "UpdateFast skip"),
        const { PatchSite::unconditional(0x0041_eb48, &[0x74, 0x20], "fast input latency #1") },
        const { PatchSite::unconditional(0x0041_eb71, &[0x75, 0x2b], "fast input latency #2") },
        // The speed function tests the skip and shoot keys separately, so there are two sites.
        // It still runs its music resync, which the pacer requests.
        PatchSite::nop(0x0050_824c, &[0x75, 0x42], "replay speed control skip"),
        const { PatchSite::unconditional(0x0050_828e, &[0x74, 0x2c], "replay speed control skip") },
        color_choice_site(0x0041_c4fc, &[0x75, 0x09]), // device init
        color_choice_site(0x0041_ec2d, &[0x75, 0x0c]), // device reset
    ]
}

fn mode_sites() -> Vec<Site> {
    sites![
        PatchSite::nop(0x004e_0006, &[0x74, 0x77], "Option menu mode change skip (left)"),
        PatchSite::nop(0x004e_0213, &[0x74, 0x72], "Option menu mode change skip (right)"),
    ]
}

fn dialog_sites() -> Vec<Site> {
    sites![
        forced_dialog_site(0x0041_aef2),
        hidden_dialog_site(0x0041_b1c7),
        CREATE_DIALOG_PARAM_W.call_site(0x0041_af4a, CREATE_DIALOG), // Japanese template
        CREATE_DIALOG_PARAM_W.call_site(0x0041_af77, CREATE_DIALOG), // English template
    ]
}

fn input_sites() -> Vec<Site> {
    // The game uses the wide DirectInput interface, which the proxy's export returns unwrapped.
    // Its call of `DirectInput8Create` is rewritten so that its devices are wrapped.
    let mut sites = joy_get_pos_ex_sites(0x0056_c2e4, &[], &[0x0042_0fb4, 0x0042_0fc4, 0x0042_07c2]);
    sites.push(DIRECT_INPUT8_CREATE.call_site(0x0042_0acf, ImportCall::Stub(0x0054_0660)));
    sites
}
