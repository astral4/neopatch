//! Replay pacing and music resync logic.

use crate::config::Framerate;
use std::mem::take;
use std::num::NonZero;

/// The held keys that affect a replay's rate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HeldKeys {
    pub shoot: bool,
    pub focus: bool,
    pub skip: bool,
}

impl HeldKeys {
    /// These keys without focus if it comes from a controller button that is both shoot and focus.
    ///
    /// The game sets focus once this button has been held for `from` ticks. `held_for` indicates how long it has been held.
    /// Holding the button in a replay should fast-forward, so its focus is ignored.
    #[must_use]
    pub const fn without_shared_focus(self, held_for: u16, from: u16) -> Self {
        let shared = self.shoot && held_for >= from;
        Self { focus: self.focus && !shared, ..self }
    }
}

/// A game's replay state at a pacing point.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReplayState {
    /// No replay is loaded.
    #[default]
    Unwatched,
    /// A replay is loaded but not running (e.g. the game is paused).
    Paused,
    /// A replay is running with these keys held.
    Running(HeldKeys),
}

impl ReplayState {
    /// The state of a game where a replay is loaded if `watched`.
    /// `paused` is only called if a replay is loaded, and `held` is only called if it is also not paused.
    #[must_use]
    pub fn new(watched: bool, paused: impl FnOnce() -> bool, held: impl FnOnce() -> HeldKeys) -> Self {
        if !watched {
            Self::Unwatched
        } else if paused() {
            Self::Paused
        } else {
            Self::Running(held())
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayMode {
    Normal,
    Skip,
    Slow,
}

impl ReplayMode {
    /// The mode for the given replay state. Focus requests slow motion. Shoot and skip request fast-forward.
    /// Focus takes priority over the others.
    pub(crate) const fn new(replay: ReplayState) -> Self {
        match replay {
            ReplayState::Running(k) if k.focus => Self::Slow,
            ReplayState::Running(k) if k.shoot || k.skip => Self::Skip,
            _ => Self::Normal,
        }
    }

    /// The mode's target rate. Returns `None` if the rate is uncapped.
    pub(crate) const fn target_fps(self, framerate: &Framerate) -> Option<NonZero<u32>> {
        match self {
            Self::Normal => framerate.game_fps,
            Self::Skip => framerate.replay_skip_fps,
            Self::Slow => framerate.replay_slow_fps,
        }
    }
}

/// Tracks whether a game's music should be resynced with its replay.
///
/// Music plays in real time, so it drifts from the replay at any rate other than that of normal play.
/// th17, th18, and th20 resync it when their own fast-forward ends, but neopatch replaces that fast-forward.
/// Instead, the pacer requests one resync when the replay is running at the normal rate again.
#[derive(Default)]
pub(crate) struct MusicResync {
    /// Whether the music has drifted since the last resync.
    due: bool,
}

impl MusicResync {
    /// Processes one pacing point under the given replay state. `normal` is whether the rate is that of normal play.
    /// Returns whether to resync the music now.
    pub(crate) fn advance(&mut self, normal: bool, replay: ReplayState) -> bool {
        match replay {
            ReplayState::Unwatched => {
                self.due = false;
                false
            }
            _ if !normal => {
                self.due = true;
                false
            }
            ReplayState::Running(_) => take(&mut self.due),
            ReplayState::Paused => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{HeldKeys, MusicResync, ReplayMode, ReplayState};

    const RUNNING: ReplayState = ReplayState::Running(HeldKeys { shoot: false, focus: false, skip: false });

    #[test]
    fn state_order() {
        let keys = HeldKeys { shoot: true, ..HeldKeys::default() };
        let unwatched = ReplayState::new(false, || unreachable!(), || unreachable!());
        assert_eq!(unwatched, ReplayState::Unwatched);
        let paused = ReplayState::new(true, || true, || unreachable!());
        assert_eq!(paused, ReplayState::Paused);
        assert_eq!(ReplayState::new(true, || false, || keys), ReplayState::Running(keys));
    }

    #[test]
    fn shared_focus() {
        let both = HeldKeys { shoot: true, focus: true, skip: true };
        let shoot = HeldKeys { focus: false, ..both };
        let focus = HeldKeys { shoot: false, ..both };

        // The game has not set focus for the button yet, so it comes from another key.
        assert_eq!(both.without_shared_focus(7, 8), both);
        assert_eq!(both.without_shared_focus(8, 8), shoot);
        assert_eq!(both.without_shared_focus(9, 8), shoot);
        assert_eq!(shoot.without_shared_focus(8, 8), shoot);
        assert_eq!(focus.without_shared_focus(8, 8), focus);
    }

    #[test]
    fn classification() {
        assert_eq!(ReplayMode::new(ReplayState::Unwatched), ReplayMode::Normal);
        assert_eq!(ReplayMode::new(ReplayState::Paused), ReplayMode::Normal);
        let running = |keys| ReplayMode::new(ReplayState::Running(keys));
        assert_eq!(running(HeldKeys::default()), ReplayMode::Normal);
        let both = HeldKeys { shoot: true, focus: true, ..HeldKeys::default() };
        assert_eq!(running(both), ReplayMode::Slow);
        let shoot = HeldKeys { shoot: true, ..HeldKeys::default() };
        assert_eq!(running(shoot), ReplayMode::Skip);
        let skip = HeldKeys { skip: true, ..HeldKeys::default() };
        assert_eq!(running(skip), ReplayMode::Skip);
        let skip_and_focus = HeldKeys { skip: true, focus: true, ..HeldKeys::default() };
        assert_eq!(running(skip_and_focus), ReplayMode::Slow);
    }

    #[test]
    fn music_resync_after_rate_change() {
        let (normal, other) = (true, false);
        let mut resync = MusicResync::default();
        assert!(!resync.advance(normal, RUNNING));
        assert!(!resync.advance(other, RUNNING));
        assert!(!resync.advance(other, RUNNING));
        assert!(resync.advance(normal, RUNNING));
        assert!(!resync.advance(normal, RUNNING));

        // A paused replay is not resynced until it runs again.
        assert!(!resync.advance(other, RUNNING));
        assert!(!resync.advance(normal, ReplayState::Paused));
        assert!(!resync.advance(normal, ReplayState::Paused));
        assert!(!resync.advance(other, RUNNING));
        assert!(resync.advance(normal, RUNNING));

        // A replay that ended is not resynced.
        assert!(!resync.advance(other, RUNNING));
        assert!(!resync.advance(normal, ReplayState::Unwatched));
        assert!(!resync.advance(normal, RUNNING));
    }
}
