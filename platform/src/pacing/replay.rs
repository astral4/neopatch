//! Reads of the game's replay state.

use crate::fnptr::exposed_addr;
use crate::game_addr::{GameAddr, ObjectField};
use crate::hooks::patch::Site;
use crate::thread::MainToken;
use neopatch_policy::replay::{HeldKeys, ReplayState};
use neopatch_policy::x86::patch::DirectCall;
use std::arch::naked_asm;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL};

/// The location of a game's replay state.
#[derive(Clone, Copy)]
pub(crate) enum ReplayLayout {
    Objects(ObjectStateLayout),
    Image(ImageStateLayout),
}

impl ReplayLayout {
    /// The current replay state.
    pub(super) fn state(&self, tok: &MainToken) -> ReplayState {
        match self {
            Self::Objects(layout) => layout.read(tok),
            Self::Image(layout) => layout.read(),
        }
    }

    /// Makes the game resync its music with the replay. This does nothing if no replay is loaded or the game has no support for this.
    /// This sets the flag that the game's own fast-forward would set (see [`ObjectStateLayout::fast_forwarded`]).
    pub(super) fn resync_music(&self, tok: &MainToken) {
        if let Self::Objects(layout) = self
            && let Some(flag) = layout.fast_forwarded
            && layout.watched(tok)
        {
            // SAFETY: The game's own fast-forward writes the same value.
            unsafe { flag.write(tok, 1) };
        }
    }

    /// The rewrite of the game's call of its input function to [`input_thunk`].
    /// Returns `None` if the layout does not use [`InputWord::Returned`].
    pub(crate) fn input_call_site(&self) -> Option<Site> {
        let Self::Image(ImageStateLayout { input: InputWord::Returned(call), .. }) = self else {
            return None;
        };
        Some(Site::thunked(
            *call,
            exposed_addr(input_thunk),
            &INPUT_FUNCTION,
            "input function call-site rewrite",
        ))
    }
}

/// The replay manager's mode while a replay is being watched.
const VIEWER_MODE: i32 = 1;
/// The run object's flag for whether the game is paused.
const RUN_PAUSED_BIT: u32 = 0x10;

/// Layout of replay state in objects allocated by the game. Used for th09.5 onward.
/// Every game with this layout clears its pointer to an object before it frees the object.
#[derive(Clone, Copy)]
pub(crate) struct ObjectStateLayout {
    /// The replay manager's mode, which is [`VIEWER_MODE`] while a replay is being watched.
    pub(crate) mgr_mode: ObjectField<i32>,
    /// The flags of the object that runs a game or replay, which include [`RUN_PAUSED_BIT`].
    pub(crate) run_flags: ObjectField<u32>,
    /// The word with the held keys.
    pub(crate) input_addr: GameAddr<u32>,
    pub(crate) input_shoot_bit: u32,
    pub(crate) input_focus_bit: u32,
    pub(crate) skip_key: SkipKey,
    /// The replay manager's flag for whether the replay was fast-forwarded. If the flag is set at normal speed,
    /// then the game clears it and resyncs its music. `None` for games that do not resync their music.
    pub(crate) fast_forwarded: Option<ObjectField<u32>>,
}

impl ObjectStateLayout {
    /// Whether a replay is loaded.
    fn watched(&self, tok: &MainToken) -> bool {
        self.mgr_mode.read(tok) == Some(VIEWER_MODE)
    }

    /// Whether the loaded replay is paused. A replay without a run object counts as paused.
    fn paused(&self, tok: &MainToken) -> bool {
        self.run_flags.read(tok).is_none_or(|flags| flags & RUN_PAUSED_BIT != 0)
    }

    /// The held keys.
    fn held(&self) -> HeldKeys {
        let input = self.input_addr.read();
        HeldKeys {
            shoot: input & self.input_shoot_bit != 0,
            focus: input & self.input_focus_bit != 0,
            skip: self.skip_key.held(input),
        }
    }

    /// The current replay state.
    fn read(&self, tok: &MainToken) -> ReplayState {
        ReplayState::new(self.watched(tok), || self.paused(tok), || self.held())
    }
}

/// How to read the skip key.
#[derive(Clone, Copy)]
pub(crate) enum SkipKey {
    /// A bit of the game's input word.
    Bit(u32),
    /// The Ctrl key, read by neopatch. Used for th18 and th20, where the input word has a skip bit but nothing sets it.
    /// `active` is the low byte of the game's flag for whether its window is active. The game also ignores the keyboard if it is 0.
    Ctrl { active: GameAddr<u8> },
}

impl SkipKey {
    /// Whether the skip key is held, given the game's input word.
    fn held(self, input: u32) -> bool {
        match self {
            Self::Bit(bit) => input & bit != 0,
            Self::Ctrl { active } => active.read() != 0 && ctrl_held(),
        }
    }
}

/// Whether Ctrl is held according to the calling thread's key state, which follows the key messages that the thread has handled.
/// The render thread is the one that handles the game's messages.
fn ctrl_held() -> bool {
    (unsafe { GetKeyState(VK_CONTROL.into()) }) < 0
}

/// The supervisor's state while a game or replay is running.
const GAME_STATE: i32 = 2;
/// The shoot, focus, and skip (Ctrl) keys in the input word of games with an [`ImageStateLayout`].
const IMAGE_SHOOT_BIT: u32 = 0x1;
const IMAGE_FOCUS_BIT: u32 = 0x4;
const IMAGE_SKIP_BIT: u32 = 0x100;

/// Layout of replay state in the game's image. Used for th06–th09.
#[derive(Clone, Copy)]
pub(crate) struct ImageStateLayout {
    /// The supervisor's current state, which is [`GAME_STATE`] while a game or replay is running.
    pub(crate) state: GameAddr<i32>,
    /// The game manager's word that indicates whether a replay is playing.
    pub(crate) flags: GameAddr<u32>,
    /// The bits in `flags` that are set for a replay.
    /// In th07–th09, they stay set after returning to the title screen, so `state` must be checked as well.
    pub(crate) replay_bit: u32,
    /// The game manager's byte that is nonzero while the game is paused.
    pub(crate) paused: GameAddr<u8>,
    /// The word with the held keys.
    pub(crate) input: InputWord,
    /// Used for games where a controller button can be both shoot and focus (th06–th08).
    pub(crate) shared_focus: Option<SharedFocus>,
}

impl ImageStateLayout {
    /// Whether a replay is loaded.
    fn watched(&self) -> bool {
        self.state.read() == GAME_STATE && self.flags.read() & self.replay_bit != 0
    }

    /// The held keys.
    fn held(&self) -> HeldKeys {
        let input = match self.input {
            InputWord::At(word) => word.read(),
            InputWord::Returned(_) => RETURNED_INPUT.load(Ordering::Relaxed),
        };
        let keys = HeldKeys {
            shoot: input & IMAGE_SHOOT_BIT != 0,
            focus: input & IMAGE_FOCUS_BIT != 0,
            skip: input & IMAGE_SKIP_BIT != 0,
        };
        self.shared_focus.map_or(keys, |shared| {
            keys.without_shared_focus(shared.count.read(), shared.from)
        })
    }

    /// The current replay state.
    fn read(&self) -> ReplayState {
        ReplayState::new(self.watched(), || self.paused.read() != 0, || self.held())
    }
}

/// The location of the player's held keys during a replay.
#[derive(Clone, Copy)]
pub(crate) enum InputWord {
    /// A word in the game's image. Used for th07–th09.
    At(GameAddr<u32>),
    /// The return value of the game's input function, whose call is rewritten to [`input_thunk`].
    /// Used for th06, where the word in the image has the replay's shoot and focus keys instead of the player's.
    Returned(DirectCall),
}

/// A controller button for shoot that also becomes focus after being held for a while (see [`HeldKeys::without_shared_focus`]).
/// The game counts the ticks that the button has been held and sets the focus bit once `count` reaches `from`.
#[derive(Clone, Copy)]
pub(crate) struct SharedFocus {
    pub(crate) count: GameAddr<u16>,
    pub(crate) from: u16,
}

/// The address of the game's input function. Set when the call to it is rewritten.
static INPUT_FUNCTION: AtomicUsize = AtomicUsize::new(0);

/// The held keys last returned by the game's input function.
static RETURNED_INPUT: AtomicU32 = AtomicU32::new(0);

/// Calls the game's input function and stores its return value in [`RETURNED_INPUT`].
/// The function has no arguments and returns the held keys in `ax`. The thunk may change `ecx`, which is caller-saved.
///
/// # Safety
///
/// This must only be reached through [`ReplayLayout::input_call_site`].
#[unsafe(naked)]
unsafe extern "custom" fn input_thunk() {
    naked_asm!(
        "call dword ptr [{input}]",
        "movzx ecx, ax",
        "mov dword ptr [{returned}], ecx",
        "ret",
        input = sym INPUT_FUNCTION,
        returned = sym RETURNED_INPUT,
    )
}
