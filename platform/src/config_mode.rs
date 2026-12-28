//! Display mode selection for games without a startup dialog (th06–th09.5).
//!
//! These games read whether to use windowed mode or fullscreen from a byte of their configuration file.
//! We set the byte when the game creates Direct3D, which is after it loads its configuration and before it creates its window.
//! When the game saves its configuration, we restore the player's value first so the player's choice is kept if neopatch is removed.

use crate::Hex;
use crate::fnptr::exposed_addr;
use crate::game_addr::GameAddr;
use crate::hooks::patch::Site;
use crate::session::session;
use neopatch_policy::config::GameFacingMode;
use neopatch_policy::x86::patch::DirectCall;
use std::arch::naked_asm;
use std::sync::OnceLock;
use std::sync::atomic::AtomicUsize;
use tracing::info;

/// The location of the display mode in a game's configuration.
#[derive(Clone, Copy)]
pub(crate) struct ConfigMode {
    /// The byte for the display mode. 1 is windowed and 0 is fullscreen.
    pub(crate) windowed: GameAddr<u8>,
    /// The byte for the color depth in th06 and th07. 0 is 32-bit, 1 is 16-bit, and [`COLOR_UNCHOSEN`] is the initial value.
    ///
    /// These games only choose a depth while creating a fullscreen device, but they reject a saved configuration without one.
    /// The configuration would thus be reset on every launch if the game only ran in a window.
    /// We set the depth to 32-bit, which is also what the game chooses if the display supports it.
    pub(crate) unchosen_color: Option<GameAddr<u8>>,
    /// The call that saves the configuration to its file.
    pub(crate) save: DirectCall,
}

impl ConfigMode {
    /// The rewrite of the call that saves the configuration to [`save_thunk`].
    pub(crate) fn save_site(&self) -> Site {
        Site::thunked(
            self.save,
            exposed_addr(save_thunk),
            &SAVE_FUNCTION,
            "configuration save call-site rewrite",
        )
    }
}

/// The initial color depth in a game's configuration.
const COLOR_UNCHOSEN: u8 = 0xff;

/// Where the game's configuration keeps its display mode. Unset for a game with a startup dialog.
static CONFIG_MODE: OnceLock<ConfigMode> = OnceLock::new();

/// The player's value of the display mode byte. Read when [`apply`] is first called.
static PLAYER_VALUE: OnceLock<u8> = OnceLock::new();

/// Sets where the game's configuration keeps its display mode.
/// This should be called once at boot for a game without a startup dialog. Later calls have no effect.
pub(crate) fn install(mode: ConfigMode) {
    _ = CONFIG_MODE.set(mode);
}

/// Where to set the session's display mode and the value to set. Returns `None` for a game with a startup dialog.
fn planned() -> Option<(ConfigMode, u8)> {
    let windowed = session().config.display.mode.game_facing() == GameFacingMode::Windowed;
    Some((*CONFIG_MODE.get()?, windowed.into()))
}

/// Sets the display mode and color depth in the game's configuration. Does nothing for a game with a startup dialog.
/// This is called every time the game creates Direct3D. th07–th09.5 do so again when they recreate their device.
pub(crate) fn apply() {
    let Some((mode, wanted)) = planned() else {
        return;
    };
    let found = mode.windowed.read();
    let first = PLAYER_VALUE.set(found).is_ok();
    if found != wanted {
        // SAFETY: This is a byte of the game's configuration, which is only accessed by the game's main thread.
        // This is on that thread, inside the game's call of `Direct3DCreate8` or `Direct3DCreate9`.
        unsafe { mode.windowed.write(wanted) };
    }
    if first || found != wanted {
        info!(
            kind = "config_mode",
            windowed = wanted,
            found,
            addr = %Hex(mode.windowed.addr()),
        );
    }
    if let Some(color) = mode.unchosen_color
        && color.read() == COLOR_UNCHOSEN
    {
        // SAFETY: This is a byte of the game's configuration, which is only accessed by the game's main thread.
        // This is on that thread, inside the game's call of `Direct3DCreate8` or `Direct3DCreate9`.
        unsafe { color.write(0) };
        info!(kind = "config_color_chosen", color = 0, addr = %Hex(color.addr()));
    }
}

/// The address of the game's function that saves its configuration. Set when the call to it is rewritten.
static SAVE_FUNCTION: AtomicUsize = AtomicUsize::new(0);

/// Calls [`restore`], then jumps to the game's function that saves its configuration.
/// Registers and the stack are preserved, so this works with any arguments.
///
/// # Safety
///
/// This must only be reached through [`ConfigMode::save_site`].
#[unsafe(naked)]
unsafe extern "custom" fn save_thunk() {
    naked_asm!(
        "push eax",
        "push ecx",
        "push edx",
        "call {restore}",
        "pop edx",
        "pop ecx",
        "pop eax",
        "jmp dword ptr [{save}]",
        restore = sym restore,
        save = sym SAVE_FUNCTION,
    )
}

/// Restores the player's display mode before the game saves its configuration.
/// Does nothing if the byte no longer has the value set by [`apply`], since then the game has changed it.
extern "C" fn restore() {
    let (Some((mode, wanted)), Some(&original)) = (planned(), PLAYER_VALUE.get()) else {
        return;
    };
    let held = mode.windowed.read();
    let restored = held == wanted && held != original;
    if restored {
        // SAFETY: This is a byte of the game's configuration, which is only accessed by the game's main thread.
        // This is on that thread, inside the game's call of `Direct3DCreate8` or `Direct3DCreate9`.
        unsafe { mode.windowed.write(original) };
    }
    let windowed = if restored { original } else { held };
    info!(kind = "config_mode_saved", windowed, restored);
}
