//! Frame pacing logic. All times are in clock ticks; i.e. units of the Windows performance counter.
//!
//! - A "tick" is one pass of the game's frame function: read input, run logic, draw and present.
//! - A "pacing point" is a waiting location: the end of each tick, and any present after the first since a tick ended.
//! - The "period" is the clock ticks per tick at the target rate; i.e. `freq / target_fps`.
//!
//! The schedule keeps track of two timelines.
//!
//! - "Deadlines" lie on a grid one period apart. A pacing point before its deadline waits for it. A point late by less than
//!   the "slack" (see below) proceeds at once, and the points after it skip their waits until the schedule catches up, so the rate holds.
//!   Lateness beyond the slack is dropped in whole periods rather than made up, which would advance the game several ticks
//!   before the player sees one. While the game keeps up, its points are exactly a period apart,
//!   so the long-run rate is `freq / period` regardless of scheduler jitter.
//!   - "Slack" is how late a point may come without periods being dropped. If every tick is drawn, the slack is one period; else
//!     (e.g. during replay fast-forward or with a drawing interval above 1) the time between two drawn frames, [`Cadence::drawing_period`].
//! - "Game time" works like a counter. Each pacing point moves it forward exactly one period regardless of how late the point is.
//!   Within a schedule, game time = start + n * period, where n counts the ticks that ran.
//!   The gate (see [`present_skip`]) uses game time to space frames shown. The clock is ahead after a late tick,
//!   so if the gate used the clock, then the next tick would look overdue and get shown too soon.
//!   Counting ticks means the number of ticks between shown frames remains constant.
//!
//! The schedule is free-running with no notion of the display's vblank. This is correct for exclusive fullscreen
//! with immediate presentation, where a frame always appears at the next scanline. However, in composited modes,
//! the phase against the compositor is random, costing up to one refresh interval.

mod driver;
mod present_skip;

#[cfg(test)]
mod fake;

pub use driver::{DriverCall, Env, LogEvent, end_tick, present};
pub use present_skip::Drawing;

use present_skip::{Cadence, FrameGate};

use crate::config::Framerate;
use crate::replay::{MusicResync, ReplayMode, ReplayState};
use crate::stats::{Tally, stats_due};
use std::mem::replace;
use std::num::NonZero;

/// A pacer schedule.
struct Schedule {
    /// The grid; `None` when pacing is off.
    grid: Option<Grid>,
    /// The game time of the last pacing point.
    game_time: i64,
}

/// A schedule's deadlines.
struct Grid {
    /// Clock ticks per tick. Always positive.
    period: i64,
    /// The next deadline.
    deadline: i64,
}

/// Whether a pacing point waits ([`Pacer::advance`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wait {
    /// Wait until this clock time (the deadline), then proceed.
    Until(i64),
    /// The deadline passed this many clock ticks ago; proceed immediately.
    Late(i64),
    /// Pacing is off, or this point starts the grid; proceed immediately.
    Free,
}

impl Schedule {
    /// A schedule at `target_fps` on a clock of `freq` ticks per second (`None` turns pacing off).
    /// The initial pacing point is at `now`.
    fn new(freq: NonZero<i64>, target_fps: Option<NonZero<u32>>, now: i64) -> Self {
        let grid = target_fps
            .and_then(|fps| tick_period(freq, fps))
            .map(|period| Grid { period, deadline: now + period });
        Self { grid, game_time: now }
    }

    /// Advances the schedule by one pacing point at `now`. The point's slack is `drawing_period`,
    /// which is the number of clock ticks between two drawn frames, or one period if `None`.
    fn advance(&mut self, now: i64, drawing_period: Option<i64>) -> Wait {
        let Some(grid) = &mut self.grid else {
            self.game_time = now;
            return Wait::Free;
        };
        let Grid { period, deadline } = *grid;
        // Game time advances regardless of how late the point is.
        self.game_time += period;
        // Periods beyond the slack are dropped.
        let late = now - deadline;
        let slack = drawing_period.unwrap_or(period);
        let dropped = if late < slack { 0 } else { (late - slack) / period + 1 };
        grid.deadline += (dropped + 1) * period;
        if late < 0 {
            Wait::Until(deadline)
        } else {
            Wait::Late(late)
        }
    }
}

/// The period at `target_fps` on a clock of `freq` ticks a second; i.e. clock ticks per tick, truncated to an integer.
/// Returns `None` if a tick would last less than one clock tick.
fn tick_period(freq: NonZero<i64>, target_fps: NonZero<u32>) -> Option<i64> {
    Some(freq.get() / i64::from(target_fps.get())).filter(|&period| period > 0)
}

/// Pacer statistics within an interval.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    /// The clock time when the interval started.
    pub since: i64,
    /// Number of pacing points in the interval.
    pub points: u32,
    /// Number of game presents in the interval, including ones dropped by the gate.
    pub presents: u32,
    /// Number of game presents that were pacing points.
    pub paced_presents: u32,
    /// Duration of one pass of the game's loop.
    pub work: Tally,
    /// How far each late point arrived past its deadline.
    pub late: Tally,
    /// How far each wait ended past its deadline.
    pub wake: Tally,
}

impl Stats {
    /// An interval starting at `now`.
    fn new(now: i64) -> Self {
        Self { since: now, ..Self::default() }
    }
}

/// A pacing point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Point {
    /// Waiting behavior.
    wait: Wait,
    /// The replay mode that this point changed to.
    mode_change: Option<ModeChange>,
    /// Whether to have the game resync its replay's music.
    resync_music: bool,
    /// The statistics interval ending at this point.
    finished_stats: Option<Stats>,
}

/// A change of replay mode at a pacing point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModeChange {
    /// The new mode.
    pub mode: ReplayMode,
    /// The new rate.
    pub target_fps: Option<NonZero<u32>>,
}

/// A game present.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Present {
    /// Whether its frame is shown.
    shown: bool,
    /// Whether it is a pacing point.
    paced: bool,
}

/// A session's pacing rules.
pub struct Pacer {
    freq: NonZero<i64>,
    /// The configured rates.
    framerate: Framerate,
    /// The current replay mode.
    mode: ReplayMode,
    /// Number of presents since a tick last ended.
    presents_since_tick: u32,
    /// Additional state from the first pacing point onward.
    running: Option<Running>,
    /// Frame spacing periods.
    cadence: Cadence,
    gate: FrameGate,
    /// The refresh rate of the display that the last frame was shown on. `None` before the first.
    refresh_hz: Option<NonZero<u32>>,
    /// Whether the replay's music is due to be put back in step.
    resync: MusicResync,
    /// The driver call in progress.
    in_progress: Option<DriverCall>,
}

/// Additional pacer state from the first pacing point onward.
struct Running {
    schedule: Schedule,
    /// The clock time of the ending of the last wait (or the ending of the last pacing point if it did not wait).
    resumed: i64,
    /// The current statistics interval.
    stats: Stats,
}

impl Pacer {
    /// A pacer using a clock of `freq` ticks per second and rates specified by `framerate`.
    #[must_use]
    pub fn new(freq: NonZero<i64>, framerate: Framerate) -> Self {
        Self {
            freq,
            mode: ReplayMode::Normal,
            presents_since_tick: 0,
            running: None,
            cadence: Cadence::default(),
            gate: FrameGate::new(),
            refresh_hz: None,
            resync: MusicResync::default(),
            framerate,
            in_progress: None,
        }
    }

    /// The target rate. Returns `None` if the rate is uncapped.
    const fn target_fps(&self) -> Option<NonZero<u32>> {
        self.mode.target_fps(&self.framerate)
    }

    /// Updates the frame spacing periods.
    fn update_cadence(&mut self) {
        self.cadence = Cadence::new(
            self.target_fps(),
            self.refresh_hz,
            self.freq,
            self.framerate.draw_interval,
        );
    }

    /// Updates the pacer state. The game's frame function has returned, so the tick is over.
    const fn tick_ended(&mut self) {
        self.presents_since_tick = 0;
    }

    /// Has the current tick drawn even though it was planned to be skipped. Its frame is still not shown.
    /// Returns the tick's new plan, or `None` if it was not planned to be skipped.
    pub fn force_draw(&mut self) -> Option<Drawing> {
        self.gate.force_draw()
    }

    /// Determine whether the game's present should have its frame shown and whether the present is a pacing point.
    /// This should be called once per present before it is submitted.
    fn present(&mut self) -> Present {
        self.presents_since_tick = self.presents_since_tick.saturating_add(1);
        let own = self.presents_since_tick < 2;
        let Some(running) = &mut self.running else {
            return Present { shown: true, paced: !own };
        };
        running.stats.presents += 1;
        if !own {
            running.stats.paced_presents += 1;
        }
        let shown = self
            .gate
            .admit(own, running.schedule.game_time, self.cadence.frame_period);
        Present { shown, paced: !own }
    }

    /// Sets the refresh rate of the display that a frame was just shown on. Returns whether it differs from the last one.
    fn set_refresh_rate(&mut self, hz: NonZero<u32>) -> bool {
        let new = self.refresh_hz.replace(hz) != Some(hz);
        if new {
            self.update_cadence();
        }
        new
    }

    /// Plans the drawing of the tick that starts now.
    fn plan(&mut self) -> Drawing {
        let Some(running) = &self.running else {
            return Drawing::LeftToGame;
        };
        self.gate.plan(running.schedule.game_time, self.cadence.drawing_period)
    }

    /// Processes one pacing point at `now` under the given replay state.
    fn advance(&mut self, now: i64, replay: ReplayState) -> Point {
        let mode = ReplayMode::new(replay);
        let mode_change = (mode != self.mode).then(|| {
            self.mode = mode;
            self.update_cadence();
            ModeChange { mode, target_fps: self.target_fps() }
        });
        let resync_music = self
            .resync
            .advance(self.target_fps() == self.framerate.game_fps, replay);
        let Some(running) = &mut self.running else {
            // The first pacing point starts the schedule and begins the first statistics interval.
            self.running = Some(Running {
                schedule: Schedule::new(self.freq, self.target_fps(), now),
                resumed: now,
                stats: Stats::new(now),
            });
            return Point {
                wait: Wait::Free,
                mode_change,
                resync_music,
                finished_stats: None,
            };
        };
        let wait = if let Some(change) = mode_change {
            // A new schedule starts with this point, which therefore does not wait.
            running.schedule = Schedule::new(self.freq, change.target_fps, now);
            Wait::Free
        } else {
            running.schedule.advance(now, self.cadence.drawing_period)
        };
        let interval = &mut running.stats;
        interval.points += 1;
        interval.work.add(now - running.resumed);
        if let Wait::Late(by) = wait {
            interval.late.add(by);
        }
        running.resumed = now;
        let finished_stats = stats_due(interval.since, now, self.freq).then(|| replace(interval, Stats::new(now)));
        Point { wait, mode_change, resync_music, finished_stats }
    }

    /// Records the wait for a pacing point (with `deadline`) ending at `woke`.
    fn woke(&mut self, deadline: i64, woke: i64) {
        let Some(running) = &mut self.running else {
            return;
        };
        running.stats.wake.add(woke - deadline);
        running.resumed = woke;
    }

    /// Begins the provided driver call. If another call is in progress, then that call is returned.
    const fn enter(&mut self, call: DriverCall) -> Result<(), DriverCall> {
        if let Some(outer) = self.in_progress {
            return Err(outer);
        }
        self.in_progress = Some(call);
        Ok(())
    }

    /// Ends the driver call in progress.
    const fn leave(&mut self) {
        self.in_progress = None;
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{FOCUS, FREQ, PERIOD, SHOOT, WATCHING, change_to, pacer_at};
    use super::{Drawing, Pacer, Point, Present, Schedule, Wait};
    use crate::config::Framerate;
    use crate::replay::{ReplayMode, ReplayState};
    use crate::stats::stats_due;
    use std::assert_matches;
    use std::num::NonZero;

    /// The period of a schedule at 500 fps.
    const FAST: i64 = 20_000;
    /// The time between two frames shown on a display showing 1 in 8 frames at the schedule.
    const DRAWING_PERIOD: Option<i64> = Some(8 * FAST);

    fn at_60(now: i64) -> Schedule {
        Schedule::new(FREQ, NonZero::new(60), now)
    }

    /// The game time of `pacer`'s last pacing point.
    fn game_time(pacer: &Pacer) -> i64 {
        let running = pacer.running.as_ref().expect("a pacing point");
        running.schedule.game_time
    }

    #[test]
    fn disabled_never_waits() {
        let mut s = Schedule::new(FREQ, None, 123);
        assert_eq!(s.advance(456, None), Wait::Free);
        assert_eq!(s.game_time, 456);

        let mut s = Schedule::new(FREQ, NonZero::new(u32::MAX), 123);
        assert_eq!(s.advance(456, None), Wait::Free);
    }

    #[test]
    fn pacing_points_lock_to_period() {
        let mut s = at_60(1_000);
        assert_eq!(s.game_time, 1_000);
        assert_eq!(s.advance(1_000 + 20_000, None), Wait::Until(1_000 + PERIOD));
        assert_eq!(s.advance(1_000 + PERIOD + 5_000, None), Wait::Until(1_000 + 2 * PERIOD));
    }

    #[test]
    fn grid_resync_after_late_pacing_point() {
        let mut s = at_60(0);
        assert_eq!(s.advance(PERIOD + 30_000, None), Wait::Late(30_000));
        assert_eq!(s.advance(PERIOD + 40_000, None), Wait::Until(2 * PERIOD));

        let mut s = at_60(0);
        assert_eq!(s.advance(PERIOD, None), Wait::Late(0));
        assert_eq!(s.advance(PERIOD + 1, None), Wait::Until(2 * PERIOD));
    }

    #[test]
    fn hitch_effect_on_deadlines_and_game_time() {
        const LATE: i64 = 400_000;

        let mut s = at_60(0);
        assert_eq!(s.advance(20_000, None), Wait::Until(PERIOD));
        assert_eq!(s.game_time, PERIOD);
        assert_eq!(s.advance(2 * PERIOD + LATE, None), Wait::Late(LATE));
        assert_eq!(s.game_time, 2 * PERIOD);
        assert_eq!(s.advance(2 * PERIOD + LATE + 10_000, None), Wait::Until(5 * PERIOD));
        assert_eq!(s.game_time, 3 * PERIOD);
        assert_eq!(s.advance(5 * PERIOD + 10_000, None), Wait::Until(6 * PERIOD));
        assert_eq!(s.game_time, 4 * PERIOD);
    }

    #[test]
    fn pacing_point_late_by_less_than_one_shown_frame() {
        let mut s = Schedule::new(FREQ, NonZero::new(500), 0);
        let mut now = FAST * 11 / 2;
        assert_eq!(s.advance(now, DRAWING_PERIOD), Wait::Late(FAST * 9 / 2));
        for late in [FAST * 15 / 4, FAST * 3, FAST * 9 / 4, FAST * 3 / 2, FAST * 3 / 4, 0] {
            now += FAST / 4;
            assert_eq!(s.advance(now, DRAWING_PERIOD), Wait::Late(late), "at {now}");
        }
        now += FAST / 4;
        assert_eq!(s.advance(now, DRAWING_PERIOD), Wait::Until(8 * FAST));
        assert_eq!(s.game_time, 8 * FAST);

        let mut s = Schedule::new(FREQ, NonZero::new(500), 0);
        assert_eq!(s.advance(FAST * 11 / 2, None), Wait::Late(FAST * 9 / 2));
        assert_eq!(s.advance(FAST * 23 / 4, None), Wait::Until(6 * FAST));
    }

    #[test]
    fn pacing_point_late_by_more_than_one_shown_frame() {
        let next_deadline = |late| {
            let mut s = Schedule::new(FREQ, NonZero::new(500), 0);
            assert_eq!(s.advance(FAST + late, DRAWING_PERIOD), Wait::Late(late));
            // The deadline is ahead of any point, so this point waits for it.
            match s.advance(0, DRAWING_PERIOD) {
                Wait::Until(deadline) => deadline,
                other => panic!("expected a wait, got {other:?}"),
            }
        };

        assert_eq!(next_deadline(8 * FAST - 1), 2 * FAST);
        assert_eq!(next_deadline(8 * FAST), 3 * FAST);
        assert_eq!(next_deadline(9 * FAST - 1), 3 * FAST);
        assert_eq!(next_deadline(9 * FAST), 4 * FAST);
        assert_eq!(next_deadline(20 * FAST + 5), 15 * FAST);
    }

    #[test]
    fn overrunning_ticks() {
        let made_up_after = |fps, drawing_period, ticks| {
            let mut s = Schedule::new(FREQ, NonZero::new(fps), 0);
            let period = FREQ.get() / i64::from(fps);
            let mut now = 0;
            for _ in 0..ticks {
                now += period * 3 / 2;
                assert_matches!(s.advance(now, drawing_period), Wait::Late(_), "at {now}");
            }
            let mut made_up = 0;
            loop {
                now += period / 10;
                match s.advance(now, drawing_period) {
                    Wait::Late(_) => made_up += 1,
                    Wait::Until(deadline) => {
                        assert!(deadline > now && deadline - now <= period);
                        break made_up;
                    }
                    Wait::Free => panic!("pacing is on"),
                }
            }
        };

        assert_eq!(made_up_after(60, None, 10), 0);

        let made_up = made_up_after(500, DRAWING_PERIOD, 1_000);
        assert!((1..=9).contains(&made_up), "{made_up}");
    }

    #[test]
    fn first_pacing_point() {
        const DEADLINE: i64 = 1_000 + PERIOD;
        const END: i64 = 1_000 + 10 * FREQ.get();
        const LATE: i64 = END - (DEADLINE + PERIOD);

        let mut p = pacer_at(60);
        assert_eq!(p.present(), Present { shown: true, paced: false });
        p.woke(500, 600);
        // A point that starts the grid does not wait, and its tick's game time is the pacing point's clock time.
        let free = Point {
            wait: Wait::Free,
            mode_change: None,
            resync_music: false,
            finished_stats: None,
        };
        assert_eq!(p.advance(1_000, ReplayState::Unwatched), free);
        assert_eq!(game_time(&p), 1_000);
        assert_eq!(
            p.advance(21_000, ReplayState::Unwatched),
            Point { wait: Wait::Until(DEADLINE), ..free }
        );
        assert_eq!(game_time(&p), DEADLINE);
        p.woke(DEADLINE, DEADLINE + 50);
        assert!(!stats_due(1_000, END - 1, FREQ) && stats_due(1_000, END, FREQ));

        let point = p.advance(END, ReplayState::Unwatched);
        assert_eq!(point.wait, Wait::Late(LATE));
        assert_eq!(point.mode_change, None);
        assert_eq!(game_time(&p), DEADLINE + PERIOD);
        let stats = point.finished_stats.expect("the interval ran its length");
        assert_eq!(
            (stats.since, stats.points, stats.presents, stats.paced_presents),
            (1_000, 2, 0, 0)
        );
        assert_eq!((stats.work.count(), stats.work.max()), (2, END - (DEADLINE + 50)));
        assert_eq!(stats.work.mean(), (20_000 + END - (DEADLINE + 50)) / 2);
        assert_eq!((stats.wake.count(), stats.wake.max()), (1, 50));
        assert_eq!((stats.late.count(), stats.late.max()), (1, LATE));

        assert_eq!(p.advance(END + 10_000, ReplayState::Unwatched).finished_stats, None);
        let stats = p
            .advance(2 * END, ReplayState::Unwatched)
            .finished_stats
            .expect("the interval ran its length");
        assert_eq!((stats.since, stats.points, stats.work.max()), (END, 2, END - 10_000));
    }

    #[test]
    fn replay_mode_change() {
        let mut p = pacer_at(60);
        assert_eq!(p.advance(0, WATCHING).mode_change, None);
        assert_eq!(p.target_fps(), NonZero::new(60));

        let slow = p.advance(10_000, FOCUS);
        assert_eq!(slow.mode_change, Some(change_to(ReplayMode::Slow, 30)));
        assert_eq!(slow.wait, Wait::Free);
        assert_eq!(p.target_fps(), NonZero::new(30));

        let held = p.advance(20_000, FOCUS);
        assert_eq!(held.mode_change, None);
        assert_eq!(held.wait, Wait::Until(10_000 + FREQ.get() / 30));

        let back = p.advance(30_000, ReplayState::Unwatched);
        assert_eq!(back.mode_change, Some(change_to(ReplayMode::Normal, 60)));
        assert_eq!(back.wait, Wait::Free);

        let skip = p.advance(40_000, SHOOT);
        assert_eq!(skip.mode_change, Some(change_to(ReplayMode::Skip, 240)));

        let mut p = pacer_at(60);
        let slow = Some(change_to(ReplayMode::Slow, 30));
        assert_eq!(
            p.advance(0, FOCUS),
            Point {
                wait: Wait::Free,
                mode_change: slow,
                resync_music: false,
                finished_stats: None
            }
        );
        assert_eq!(p.advance(10_000, FOCUS).wait, Wait::Until(FREQ.get() / 30));
    }

    #[test]
    fn pacing_point_music_resync() {
        let mut p = pacer_at(60);
        assert!(!p.advance(0, SHOOT).resync_music);

        let back = p.advance(10_000, WATCHING);
        assert_eq!(back.mode_change, Some(change_to(ReplayMode::Normal, 60)));
        assert!(back.resync_music);

        assert!(!p.advance(20_000, WATCHING).resync_music);
    }

    #[test]
    fn present_pacing_points() {
        let mut p = pacer_at(60);
        p.tick_ended();
        p.advance(0, ReplayState::Unwatched);

        assert!(!p.present().paced);
        assert!(p.present().paced);
        p.advance(1_000, ReplayState::Unwatched);
        assert!(p.present().paced);
        p.advance(2_000, ReplayState::Unwatched);

        p.tick_ended();
        p.advance(3_000, ReplayState::Unwatched);
        assert!(!p.present().paced);

        let stats = p
            .advance(10 * FREQ.get(), ReplayState::Unwatched)
            .finished_stats
            .expect("the interval ran its length");
        assert_eq!((stats.points, stats.presents, stats.paced_presents), (4, 4, 2));
    }

    #[test]
    fn pacing_point_slack() {
        let after_a_late_point = |replay, told| {
            let mut p = pacer_at(60);
            if told {
                p.set_refresh_rate(NonZero::new(60).unwrap());
            }
            p.advance(0, replay);
            let period = FREQ.get() / i64::from(p.target_fps().unwrap().get());
            assert_eq!(p.advance(period * 7 / 2, replay).wait, Wait::Late(period * 5 / 2));
            (p.advance(period * 7 / 2 + 10, replay).wait, period)
        };

        let (wait, period) = after_a_late_point(SHOOT, true);
        assert_eq!(wait, Wait::Late(period * 3 / 2 + 10));

        for (replay, told) in [(SHOOT, false), (ReplayState::Unwatched, true), (FOCUS, true)] {
            let (wait, period) = after_a_late_point(replay, told);
            assert_eq!(wait, Wait::Until(4 * period), "{replay:?} {told}");
        }
    }

    #[test]
    fn present_before_first_pacing_point() {
        let framerate = Framerate {
            game_fps: NonZero::new(480),
            ..Framerate::default()
        };
        let mut p = Pacer::new(FREQ, framerate);
        p.set_refresh_rate(NonZero::new(60).unwrap());
        assert!((0..3).all(|_| p.present().shown));

        assert_eq!(p.plan(), Drawing::LeftToGame);

        p.advance(0, ReplayState::Unwatched);
        assert!(p.present().shown);
        assert!(!p.present().shown);
    }
}
