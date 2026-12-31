//! Display mode selection through the game's configuration.
//!
//! The games read their display mode from a byte of their configuration, which they load from a file. While a game runs,
//! the byte has the mode chosen in `neopatch.ini`. While the game saves its configuration, the byte has the player's own value,
//! so the player's choice is kept if neopatch is removed. A value set by the game itself is not saved. This is never the player's choice,
//! since patch sites skip the keys and menu options that change the mode, and the game does not receive the window messages that do.
//!
//! We first set the byte when the game creates Direct3D, which is after it loads its configuration and before it creates its window.
//! th11 onward also read the byte before that, but only the value that they read again for the window has an effect.

use crate::Hex;
use crate::fnptr::exposed_addr;
use crate::game_addr::GameAddr;
use crate::hooks::patch::Site;
use neopatch_policy::config::{GameFacingMode, Resolution};
use neopatch_policy::mode_byte::ModeEncoding;
use neopatch_policy::x86::patch::DirectCall;
use std::arch::naked_asm;
use std::sync::OnceLock;
use std::sync::atomic::AtomicUsize;
use tracing::info;

/// The location of the display mode in a game's configuration.
#[derive(Clone, Copy)]
pub(crate) struct ConfigMode {
    pub(crate) encoding: ModeEncoding,
    /// The byte for the display mode. In th20, this is the low byte of a 32-bit number.
    pub(crate) byte: GameAddr<u8>,
    /// The byte for the color depth in th06 and th07. 0 is 32-bit, 1 is 16-bit, and [`COLOR_UNCHOSEN`] is the initial value.
    ///
    /// The games choose a depth in the first session, but only from the code path for fullscreen.
    /// In windowed mode, the value stays as [`COLOR_UNCHOSEN`], which the game rejects when it loads the configuration again.
    /// We set the depth to 32-bit, which is also what the game chooses if the display supports it.
    pub(crate) unchosen_color: Option<GameAddr<u8>>,
    /// The calls that save the configuration to its file after the game creates Direct3D.
    pub(crate) saves: SaveCalls,
}

/// A game's calls of the function that saves its configuration. Addresses assume that the image is at its preferred base.
#[derive(Clone, Copy)]
pub(crate) struct SaveCalls {
    at: &'static [usize],
    callee: usize,
    /// The thunk that the calls are rewritten to.
    thunk: unsafe extern "custom" fn(),
}

impl SaveCalls {
    /// The calls at `at` to a function at `callee` that pops `POPPED` bytes of stack arguments.
    pub(crate) const fn new<const POPPED: usize>(at: &'static [usize], callee: usize) -> Self {
        Self { at, callee, thunk: save_thunk::<POPPED> }
    }

    /// The rewrites of the calls to their thunk.
    pub(crate) fn sites(self) -> impl Iterator<Item = Site> {
        self.at.iter().map(move |&at| {
            Site::thunked(
                DirectCall { at, callee: self.callee },
                exposed_addr(self.thunk),
                &SAVE_FUNCTION,
                "configuration save call-site rewrite",
            )
        })
    }
}

/// The initial color depth in a game's configuration.
const COLOR_UNCHOSEN: u8 = 0xff;

/// The display mode byte and the two values that it is switched between.
struct ModeByte {
    byte: GameAddr<u8>,
    /// See [`ConfigMode::unchosen_color`].
    unchosen_color: Option<GameAddr<u8>>,
    /// The value for the session's display mode.
    ours: u8,
    /// The player's value, which was in the byte before neopatch first changed it. Unset until [`apply`] is first called.
    players: OnceLock<u8>,
}

static MODE_BYTE: OnceLock<ModeByte> = OnceLock::new();

/// Sets where the game's configuration keeps its display mode, and the session's `display_mode` and `resolution`.
/// This should be called once at boot. Later calls have no effect.
pub(crate) fn install(mode: ConfigMode, display_mode: GameFacingMode, resolution: Resolution) {
    drop(MODE_BYTE.set(ModeByte {
        byte: mode.byte,
        unchosen_color: mode.unchosen_color,
        ours: mode.encoding.byte(display_mode, resolution),
        players: OnceLock::new(),
    }));
}

/// Sets a byte of the game's configuration. This must only be called inside one of the game's own calls.
fn set(byte: GameAddr<u8>, value: u8) {
    // SAFETY: The game's configuration is only accessed by the game's main thread, which this is on.
    unsafe { byte.write(value) };
}

/// Sets the display mode and color depth in the game's configuration.
/// This is called every time the game creates Direct3D. th07 onward do so again when they recreate their device.
///
/// # Panics
///
/// Panics if [`install`] was not called.
pub(crate) fn apply() {
    let mode = MODE_BYTE.get().unwrap();
    let found = mode.byte.read();
    let first = mode.players.set(found).is_ok();
    set(mode.byte, mode.ours);
    if first || found != mode.ours {
        info!(
            kind = "config_mode",
            value = mode.ours,
            found,
            addr = %Hex(mode.byte.addr()),
        );
    }
    if let Some(color) = mode.unchosen_color
        && color.read() == COLOR_UNCHOSEN
    {
        set(color, 0);
        info!(kind = "config_color_chosen", color = 0, addr = %Hex(color.addr()));
    }
}

/// The address of the game's function that saves its configuration. Set when the calls to it are rewritten.
static SAVE_FUNCTION: AtomicUsize = AtomicUsize::new(0);

/// The address that [`save_thunk`] returns to. Saves are never nested.
static SAVE_RETURN: AtomicUsize = AtomicUsize::new(0);

/// Calls the game's function that saves its configuration between [`before_save`] and [`after_save`],
/// or returns in its place if [`before_save`] says so. `POPPED` is the size of the stack arguments popped by the function.
/// It gets its register arguments unchanged, and its result is returned.
///
/// # Safety
///
/// This must only be reached through [`SaveCalls::sites`].
#[unsafe(naked)]
unsafe extern "custom" fn save_thunk<const POPPED: usize>() {
    naked_asm!(
        "pushad",
        "call {before_save}",
        "test al, al",
        // This does not change the flags.
        "popad",
        "jz 2f",
        // The function's stack arguments must directly follow its return address, so this thunk's own is moved out of the way.
        "pop dword ptr [{return}]",
        "call dword ptr [{save}]",
        "push dword ptr [{return}]",
        "pushad",
        "call {after_save}",
        "popad",
        "ret",
        "2:",
        "ret {popped}",
        before_save = sym before_save,
        after_save = sym after_save,
        return = sym SAVE_RETURN,
        save = sym SAVE_FUNCTION,
        popped = const POPPED,
    )
}

/// Restores the player's display mode before the game saves its configuration. Returns whether the game should save it.
/// This is `false` if the game has not created Direct3D, since then it may not have loaded its configuration.
extern "C" fn before_save() -> bool {
    let mode = MODE_BYTE.get().unwrap();
    let Some(&players) = mode.players.get() else {
        info!(kind = "config_save_skipped");
        return false;
    };
    let found = mode.byte.read();
    set(mode.byte, players);
    info!(kind = "config_mode_saved", value = players, found);
    true
}

/// Sets the session's display mode again after the game saved its configuration.
extern "C" fn after_save() {
    let mode = MODE_BYTE.get().unwrap();
    set(mode.byte, mode.ours);
}

#[cfg(test)]
mod tests {
    use super::{COLOR_UNCHOSEN, ConfigMode, SAVE_FUNCTION, SaveCalls, apply, install, save_thunk};
    use crate::fnptr::exposed_addr;
    use crate::game_addr::{GameAddr, static_va};
    use neopatch_policy::config::{GameFacingMode, Resolution};
    use neopatch_policy::mode_byte::ModeEncoding;
    use std::arch::asm;
    use std::sync::atomic::{AtomicU8, Ordering};

    /// The value for a window with a framebuffer of 1280x960.
    const OURS: u8 = 5;
    const PLAYERS: u8 = 9;
    const CHANGED: u8 = 1;

    /// The values of `eax`, `ecx`, and `edx` before the call in [`call_save_thunk`].
    const MARKS: [u32; 3] = [0xaaaa_aaaa, 0xcccc_cccc, 0xdddd_dddd];

    /// The display mode byte in a game's configuration.
    static BYTE: AtomicU8 = AtomicU8::new(0);

    /// The value of [`BYTE`] during the last save. `u8::MAX` if there was none.
    static SAVED: AtomicU8 = AtomicU8::new(u8::MAX);

    /// The color depth byte in a game's configuration.
    static COLOR: AtomicU8 = AtomicU8::new(COLOR_UNCHOSEN);

    /// Installs a configuration with [`BYTE`] and [`COLOR`] for a session with the mode [`OURS`].
    fn install_bytes() {
        let mode = ConfigMode {
            encoding: ModeEncoding::ModeAndSize,
            byte: unsafe { GameAddr::new(static_va(&BYTE)) },
            unchosen_color: Some(unsafe { GameAddr::new(static_va(&COLOR)) }),
            saves: SaveCalls::new::<0>(&[], 0),
        };
        install(mode, GameFacingMode::Windowed, Resolution::R1280x960);
    }

    fn save(data: u32, size: u32) -> u32 {
        SAVED.store(BYTE.load(Ordering::Relaxed), Ordering::Relaxed);
        data + size
    }

    /// A function that saves a configuration and pops its arguments.
    extern "stdcall" fn popping_save(data: u32, size: u32) -> u32 {
        save(data, size)
    }

    /// A function that saves a configuration and leaves its arguments to the caller.
    extern "C" fn plain_save(data: u32, size: u32) -> u32 {
        save(data, size)
    }

    /// Calls `save_thunk::<POPPED>` with the stack arguments 30 and 4.
    /// Returns how many bytes were left on the stack and the values of `eax`, `ecx`, and `edx`.
    fn call_save_thunk<const POPPED: usize>() -> (usize, [u32; 3]) {
        let (left, eax, ecx, edx);
        // SAFETY: The thunk only changes registers that `stdcall` functions may change. The stack is restored.
        unsafe {
            asm!(
                "mov edi, esp",
                "push 4",
                "push 30",
                "call {thunk}",
                "sub edi, esp",
                "add esp, edi",
                thunk = sym save_thunk::<POPPED>,
                out("edi") left,
                inout("eax") MARKS[0] => eax,
                inout("ecx") MARKS[1] => ecx,
                inout("edx") MARKS[2] => edx,
                clobber_abi("C"),
            );
        }
        (left, [eax, ecx, edx])
    }

    #[test]
    fn save_before_direct3d() {
        install_bytes();
        BYTE.store(PLAYERS, Ordering::Relaxed);
        SAVE_FUNCTION.store(exposed_addr(popping_save), Ordering::Relaxed);
        assert_eq!(call_save_thunk::<8>(), (0, MARKS));
        assert_eq!(call_save_thunk::<4>(), (4, MARKS));
        assert_eq!(call_save_thunk::<0>(), (8, MARKS));
        assert_eq!(SAVED.load(Ordering::Relaxed), u8::MAX);
        assert_eq!(BYTE.load(Ordering::Relaxed), PLAYERS);
    }

    #[test]
    fn save_with_players_mode() {
        install_bytes();
        BYTE.store(PLAYERS, Ordering::Relaxed);
        apply();
        let saves: [(_, _, fn() -> _); 2] = [
            (exposed_addr(popping_save), 0, call_save_thunk::<8>),
            (exposed_addr(plain_save), 8, call_save_thunk::<0>),
        ];
        for (function, expected_left, call) in saves {
            SAVE_FUNCTION.store(function, Ordering::Relaxed);
            for held in [OURS, CHANGED] {
                BYTE.store(held, Ordering::Relaxed);
                SAVED.store(u8::MAX, Ordering::Relaxed);
                let (left, [result, ..]) = call();
                assert_eq!((left, result), (expected_left, 34));
                assert_eq!(SAVED.load(Ordering::Relaxed), PLAYERS);
                assert_eq!(BYTE.load(Ordering::Relaxed), OURS);
            }
        }
    }

    #[test]
    fn mode_for_session() {
        const CHOSEN_COLOR: u8 = 1;

        install_bytes();
        for held in [PLAYERS, CHANGED, OURS] {
            BYTE.store(held, Ordering::Relaxed);
            apply();
            assert_eq!(BYTE.load(Ordering::Relaxed), OURS);
        }
        assert_eq!(COLOR.load(Ordering::Relaxed), 0);

        COLOR.store(CHOSEN_COLOR, Ordering::Relaxed);
        apply();
        assert_eq!(COLOR.load(Ordering::Relaxed), CHOSEN_COLOR);
    }
}
