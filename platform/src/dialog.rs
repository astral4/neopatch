//! Hooks for automatically dismissing the games' startup dialogs.
//!
//! Patch sites make the game always create its dialog through a hook here. Before the dialog is shown, the hook sets its controls
//! and sends the command of a click on its button. The game's own dialog procedure handles this like a click by the player:
//! it reads the controls, saves them to its configuration, and ends the dialog.
//!
//! The hook logic depends on how the game creates the dialog:
//!
//! - Modeless (th14–th20): `CreateDialogParamA` or `CreateDialogParamW`. Patch sites keep the dialog hidden.
//!   The hook creates the dialog and posts the command, which the game's message loop then delivers.
//! - Modal (th10–th13): `DialogBoxParamA`. The hook replaces the game's dialog procedure with [`modal_dialog_proc`],
//!   which sends the command once the game's procedure has handled `WM_INITDIALOG`.

use crate::game_addr::GameAddr;
use crate::hooks::call_site::CallSiteHook;
use crate::log_at;
use crate::session::session;
use neopatch_policy::dialog::{Answer, ControlId, DialogLayout};
use std::ops::FnAddr;
use std::sync::OnceLock;
use tracing::{info, warn};
use windows_sys::Win32::Foundation::{HMODULE, HWND, LPARAM, WPARAM};
use windows_sys::Win32::UI::Controls::{BST_CHECKED, BST_UNCHECKED, CheckDlgButton, CheckRadioButton};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BN_CLICKED, CreateDialogParamA, CreateDialogParamW, DLGPROC, DialogBoxParamA, PostMessageA, SendMessageA,
    WM_COMMAND, WM_INITDIALOG, WM_SHOWWINDOW,
};
use windows_sys::core::{PCSTR, PCWSTR};

/// The location of th10's "ask every time" setting, which is a bit in its configuration.
/// th10 always opens its dialog with the checkbox checked and saves the checkbox to this setting when the dialog ends,
/// so the hook must restore the checkbox from the setting first.
#[derive(Clone, Copy)]
pub(crate) struct ConfigBit {
    /// The configuration word that contains the bit. The game loads its configuration before it creates the dialog.
    pub(crate) word: GameAddr<u32>,
    pub(crate) bit: u32,
}

impl ConfigBit {
    /// Whether the setting is on.
    fn is_set(&self) -> bool {
        self.word.read() & self.bit != 0
    }
}

type CreateDialogParamAFn = unsafe extern "system" fn(HMODULE, PCSTR, HWND, DLGPROC, LPARAM) -> HWND;
type CreateDialogParamWFn = unsafe extern "system" fn(HMODULE, PCWSTR, HWND, DLGPROC, LPARAM) -> HWND;
type DialogBoxParamAFn = unsafe extern "system" fn(HMODULE, PCSTR, HWND, DLGPROC, LPARAM) -> isize;

pub(crate) static CREATE_DIALOG_PARAM_A: CallSiteHook<CreateDialogParamAFn> =
    CallSiteHook::new("CreateDialogParamA", CreateDialogParamA, hook_create_dialog_param_a);

pub(crate) static CREATE_DIALOG_PARAM_W: CallSiteHook<CreateDialogParamWFn> =
    CallSiteHook::new("CreateDialogParamW", CreateDialogParamW, hook_create_dialog_param_w);

pub(crate) static DIALOG_BOX_PARAM_A: CallSiteHook<DialogBoxParamAFn> =
    CallSiteHook::new("DialogBoxParamA", DialogBoxParamA, hook_dialog_box_param_a);

/// The layout of the game's startup dialog. Unset if the game has none.
static LAYOUT: OnceLock<DialogLayout<ConfigBit>> = OnceLock::new();

/// Sets the layout of the game's startup dialog. This should be called once at boot. Later calls have no effect.
pub(crate) fn install(layout: DialogLayout<ConfigBit>) {
    _ = LAYOUT.set(layout);
}

type DialogProc = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> isize;

/// The game's own procedure for the modal dialog handled by [`modal_dialog_proc`].
/// Set by [`hook_dialog_box_param_a`] before the dialog exists.
static GAME_PROC: OnceLock<DialogProc> = OnceLock::new();

/// The `CreateDialogParamA` hook. Creates the dialog, then dismisses it.
/// The call goes through the game's import slot, so tools that hook the slot still see it.
///
/// # Safety
///
/// This must only be called by the game in place of the real import, with the import's arguments.
unsafe extern "system" fn hook_create_dialog_param_a(
    hinst: HMODULE,
    template: PCSTR,
    parent: HWND,
    proc: DLGPROC,
    init_param: LPARAM,
) -> HWND {
    let hwnd = unsafe { CREATE_DIALOG_PARAM_A.forward()(hinst, template, parent, proc, init_param) };
    dismiss_created("create_dialog_param_a", hwnd, template.addr(), proc);
    hwnd
}

/// The `CreateDialogParamW` hook. Creates the dialog, then dismisses it.
/// The call goes through the game's import slot, so tools that hook the slot still see it.
///
/// # Safety
///
/// This must only be called by the game in place of the real import, with the import's arguments.
unsafe extern "system" fn hook_create_dialog_param_w(
    hinst: HMODULE,
    template: PCWSTR,
    parent: HWND,
    proc: DLGPROC,
    init_param: LPARAM,
) -> HWND {
    let hwnd = unsafe { CREATE_DIALOG_PARAM_W.forward()(hinst, template, parent, proc, init_param) };
    dismiss_created("create_dialog_param_w", hwnd, template.addr(), proc);
    hwnd
}

/// Dismisses a modeless dialog that was just created by the hook `kind`.
fn dismiss_created(kind: &'static str, hwnd: HWND, template_id: usize, proc: DLGPROC) {
    let proc_va = proc.map_or(0, FnAddr::addr);
    info!(
        kind,
        template = format_args!("{template_id:#x}"),
        proc = format_args!("{proc_va:#x}"),
        hwnd = format_args!("{hwnd:?}"),
    );
    if !hwnd.is_null() {
        dismiss(hwnd, true);
    }
}

/// The `DialogBoxParamA` hook. The dialog runs with [`modal_dialog_proc`] instead of the game's procedure.
/// The call goes through the game's import slot, so tools that hook the slot still see it.
///
/// # Safety
///
/// This must only be called by the game in place of the real import, with the import's arguments.
unsafe extern "system" fn hook_dialog_box_param_a(
    hinst: HMODULE,
    template: PCSTR,
    parent: HWND,
    proc: DLGPROC,
    init_param: LPARAM,
) -> isize {
    let template_id = template.addr();
    let proc_va = proc.map_or(0, FnAddr::addr);
    let passed = proc.map(|game_proc| {
        // The game always passes the same procedure, so a second call has nothing to set.
        _ = GAME_PROC.set(game_proc);
        let ours: DialogProc = modal_dialog_proc;
        ours
    });
    let result = unsafe { DIALOG_BOX_PARAM_A.forward()(hinst, template, parent, passed, init_param) };
    info!(
        kind = "dialog_box_param_a",
        template = format_args!("{template_id:#x}"),
        proc = format_args!("{proc_va:#x}"),
        result,
    );
    result
}

/// The modal dialog's procedure. Passes every message to the game's procedure and returns its result.
/// The dialog is dismissed once the game's procedure has handled `WM_INITDIALOG`, where it sets the controls itself.
/// The system then destroys the dialog before showing it.
unsafe extern "system" fn modal_dialog_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    let game_proc = GAME_PROC
        .get()
        .expect("the hook sets this before it uses the procedure");
    let handled = unsafe { game_proc(hwnd, msg, wparam, lparam) };
    match msg {
        WM_INITDIALOG => dismiss(hwnd, false),
        // The dismissal failed, so the game waits for a choice in its startup dialog.
        WM_SHOWWINDOW if wparam != 0 => warn!(kind = "dialog_shown"),
        _ => {}
    }
    handled
}

/// Sets the dialog's controls to the answer for the session and clicks the button that ends the dialog.
/// The click is posted if `post` is true; else it is sent. Modeless dialogs need a posted click
/// because their procedure uses a handle that the game only stores after the creation call returns.
fn dismiss(hwnd: HWND, post: bool) {
    let layout = LAYOUT.get().expect("a game with a dialog hook has a layout");
    let session = session();
    let mode = session.config.display.mode.game_facing();
    let resolution = session.resolution;
    let answer = layout.answer(mode, resolution, ConfigBit::is_set);
    let (radio_ok, checkbox_ok) = set_controls(&answer, hwnd);
    let command = click(answer.button);
    let message_ok = if post {
        Some(unsafe { PostMessageA(hwnd, WM_COMMAND, command, 0) })
    } else {
        unsafe { SendMessageA(hwnd, WM_COMMAND, command, 0) };
        None
    };
    log_at!(radio_ok && checkbox_ok != Some(false) && message_ok != Some(0) => info / warn,
        kind = "dialog_auto_dismissed",
        mode = ?mode,
        resolution = %resolution.size(),
        check_radio_button = radio_ok,
        checked = answer.checkbox.map(|checkbox| checkbox.checked),
        check_dlg_button = checkbox_ok,
        message_ok,
    );
}

/// Sets the dialog's controls to `answer`. Returns whether the radio button was selected (`true` if there is none)
/// and whether the checkbox was set (`None` if there is none).
fn set_controls(answer: &Answer, hwnd: HWND) -> (bool, Option<bool>) {
    let radio_ok = answer.radio.is_none_or(|radio| {
        (unsafe { CheckRadioButton(hwnd, radio.first.into(), radio.last.into(), radio.selected.into()) }) != 0
    });
    let checkbox_ok = answer
        .checkbox
        .map(|checkbox| (unsafe { CheckDlgButton(hwnd, checkbox.id.into(), check_state(checkbox.checked)) }) != 0);
    (radio_ok, checkbox_ok)
}

const fn check_state(checked: bool) -> u32 {
    if checked { BST_CHECKED } else { BST_UNCHECKED }
}

/// The `wParam` of a `WM_COMMAND` for a click on `button`.
const fn click(button: ControlId) -> WPARAM {
    ((BN_CLICKED << 16) | button as u32) as usize
}
