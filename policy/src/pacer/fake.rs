//! Utilities for pacer tests.

use super::{Env, LogEvent, ModeChange, Pacer};
use crate::config::Framerate;
use crate::replay::{HeldKeys, ReplayMode, ReplayState};
use std::cmp::max;
use std::mem::take;
use std::num::NonZero;

pub(super) const FREQ: NonZero<i64> = NonZero::new(10_000_000).unwrap();
pub(super) const PERIOD: i64 = FREQ.get() / 60;

/// A pacer on [`FREQ`] with normal play at `fps`.
pub(super) fn pacer_at(fps: u32) -> Pacer {
    let framerate = Framerate {
        game_fps: NonZero::new(fps),
        replay_skip_fps: NonZero::new(240),
        replay_slow_fps: NonZero::new(30),
        ..Framerate::default()
    };
    Pacer::new(FREQ, framerate)
}

const NOTHING: HeldKeys = HeldKeys { shoot: false, focus: false, skip: false };
pub(super) const WATCHING: ReplayState = ReplayState::Running(NOTHING);
pub(super) const FOCUS: ReplayState = ReplayState::Running(HeldKeys { focus: true, ..NOTHING });
pub(super) const SHOOT: ReplayState = ReplayState::Running(HeldKeys { shoot: true, ..NOTHING });

/// A change to the replay mode `mode` at `fps`.
pub(super) fn change_to(mode: ReplayMode, fps: u32) -> ModeChange {
    ModeChange { mode, target_fps: NonZero::new(fps) }
}

/// A driver operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Call {
    Now,
    /// A wait for a deadline.
    Sleep(i64),
    Poll,
    Replay,
    ResyncMusic,
    RefreshRate,
    TakeForcedDraw,
    Log(LogEvent),
    /// A present's submission of a frame indicating whether the frame was shown.
    Submit(bool),
}

/// A test platform.
pub(super) struct FakeEnv {
    pacer: Pacer,
    pub(super) clock: i64,
    pub(super) trace: Vec<Call>,
    pub(super) replay: ReplayState,
    display_hz: NonZero<u32>,
    pub(super) in_flight: u32,
    /// Whether the game forces the draw of the tick that ends next. Taken as the tick ends.
    pub(super) forced_draw: bool,
    /// Run once at the next look at the frame in flight.
    pub(super) on_poll: Option<fn(&mut FakeEnv)>,
}

impl FakeEnv {
    pub(super) fn new(pacer: Pacer) -> Self {
        Self {
            pacer,
            clock: 0,
            trace: Vec::new(),
            replay: ReplayState::default(),
            display_hz: NonZero::new(60).unwrap(),
            in_flight: 0,
            forced_draw: false,
            on_poll: None,
        }
    }

    pub(super) fn read_display(&mut self) {
        self.pacer.set_refresh_rate(self.display_hz);
    }

    pub(super) fn take_trace(&mut self) -> Vec<Call> {
        take(&mut self.trace)
    }
}

impl Env for FakeEnv {
    fn with_pacer<R>(&mut self, f: impl FnOnce(&mut Pacer) -> R) -> R {
        f(&mut self.pacer)
    }

    fn now(&mut self) -> i64 {
        self.trace.push(Call::Now);
        self.clock
    }

    fn sleep_until(&mut self, deadline: i64) -> i64 {
        self.trace.push(Call::Sleep(deadline));
        self.clock = max(self.clock, deadline);
        self.clock
    }

    fn poll_in_flight(&mut self) -> bool {
        self.trace.push(Call::Poll);
        if let Some(hook) = self.on_poll.take() {
            hook(self);
        }
        let x = self.in_flight > 0;
        self.in_flight = self.in_flight.saturating_sub(1);
        x
    }

    fn replay(&mut self) -> ReplayState {
        self.trace.push(Call::Replay);
        self.replay
    }

    fn resync_music(&mut self) {
        self.trace.push(Call::ResyncMusic);
    }

    fn refresh_rate(&mut self) -> NonZero<u32> {
        self.trace.push(Call::RefreshRate);
        self.display_hz
    }

    fn take_forced_draw(&mut self) -> bool {
        self.trace.push(Call::TakeForcedDraw);
        take(&mut self.forced_draw)
    }

    fn log(&mut self, event: LogEvent) {
        self.trace.push(Call::Log(event));
    }
}
