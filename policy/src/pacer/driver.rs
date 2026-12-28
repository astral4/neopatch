//! The pacer's driver and entry points.

use super::{Drawing, ModeChange, Pacer, Present, Stats, Wait};
use crate::replay::ReplayState;
use std::hint::spin_loop;
use std::num::NonZero;

/// What the driver needs of the platform.
// The driver only reaches the pacer through `Self::with_pacer`.
// Every other method takes the env and returns plain data, so the platform is never called while the pacer is lent out.
pub trait Env {
    /// Lends the pacer to `f`. Returns the result of `f`.
    fn with_pacer<R>(&mut self, f: impl FnOnce(&mut Pacer) -> R) -> R;

    /// The current clock value.
    fn now(&mut self) -> i64;

    /// Waits until the clock reaches `deadline`. Returns the first clock value at or after `deadline`.
    fn sleep_until(&mut self, deadline: i64) -> i64;

    /// Shows the frame in flight if there is one and its drawing is done. Returns whether one is still in flight.
    /// This is called at each pacing point, and again while the point's deadline is ahead and a frame is in flight.
    fn poll_in_flight(&mut self) -> bool;

    /// The current replay state.
    fn replay(&mut self) -> ReplayState;

    /// Resyncs the game's music in a replay.
    fn resync_music(&mut self);

    /// The reported refresh rate of the display that the game's frames are shown on.
    fn refresh_rate(&mut self) -> NonZero<u32>;

    /// Whether the game forced the draw of the tick that just ended.
    fn take_forced_draw(&mut self) -> bool;

    /// Logs `event`.
    fn log(&mut self, event: LogEvent);
}

/// Driver log events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogEvent {
    /// A pacing point changed the replay mode.
    ModeChanged(ModeChange),
    /// A pacing point at the clock time `ended` ended a statistics interval where the rate was `target_fps`.
    Stats {
        stats: Stats,
        ended: i64,
        target_fps: Option<NonZero<u32>>,
    },
    /// A frame was shown on a display with the refresh rate `hz`, which differs from the last frame's.
    DisplayRate { hz: NonZero<u32> },
    /// The driver call `inner` arrived while `outer` was in progress.
    Nested { outer: DriverCall, inner: DriverCall },
}

/// A driver call in progress while the pacer is reached again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriverCall {
    /// The end of a tick ([`end_tick`]).
    EndTick,
    /// A present ([`present`]).
    Present,
}

/// The game's frame function has returned, so the tick is over. Returns the plan for drawing the next tick.
/// If another driver call is in progress, then the end of this tick is passed through, nothing is paced or planned,
/// a forced draw is taken at the end of the next tick, and `None` is returned.
pub fn end_tick(env: &mut impl Env) -> Option<Drawing> {
    if !enter(env, DriverCall::EndTick) {
        return None;
    }
    // A forced draw of a tick skipped by the plan also takes the undrawn ticks before it.
    let forced_draw = env.take_forced_draw();
    env.with_pacer(|p| p.tick_ended(forced_draw));
    pace(env);
    // The next tick starts now.
    let plan = env.with_pacer(Pacer::plan);
    env.with_pacer(Pacer::leave);
    Some(plan)
}

/// Runs the game's present function once. `submit` is told whether its frame is shown and submits it.
/// This should be called once per present. If another driver call is in progress, then this present is dropped,
/// `submit` is told its frame isn't shown, and nothing is counted or paced.
pub fn present<E: Env, R>(env: &mut E, submit: impl FnOnce(&mut E, bool) -> R) -> R {
    if !enter(env, DriverCall::Present) {
        return submit(env, false);
    }
    let Present { shown, paced } = env.with_pacer(Pacer::present);
    let result = submit(env, shown);
    if shown {
        // The rate is read for each frame because no event reliably reports a change. Under Wine, a change made outside the game
        // does not send messages to the window. On Windows, `WM_DISPLAYCHANGE` is only documented for resolution changes.
        let hz = env.refresh_rate();
        if env.with_pacer(|p| p.set_refresh_rate(hz)) {
            env.log(LogEvent::DisplayRate { hz });
        }
    }
    if paced {
        pace(env);
    }
    env.with_pacer(Pacer::leave);
    result
}

/// Begins the driver call `inner` and returns `true` if a call is not in progress; else returns `false`.
fn enter(env: &mut impl Env, inner: DriverCall) -> bool {
    match env.with_pacer(|p| p.enter(inner)) {
        Ok(()) => true,
        Err(outer) => {
            env.log(LogEvent::Nested { outer, inner });
            false
        }
    }
}

/// Process one pacing point, then its wait. The frame in flight is shown once its drawing is done.
fn pace(env: &mut impl Env) {
    let deadline = point(env);
    while env.poll_in_flight() && deadline.is_some_and(|deadline| env.now() < deadline) {
        spin_loop();
    }
    if let Some(deadline) = deadline {
        let woke = env.sleep_until(deadline);
        env.with_pacer(|p| p.woke(deadline, woke));
    }
}

/// Process one pacing point up to its wait. Returns the deadline to wait for.
/// Returns `None` if there is no deadline or it has already passed.
fn point(env: &mut impl Env) -> Option<i64> {
    let now = env.now();
    let replay = env.replay();
    let point = env.with_pacer(|p| p.advance(now, replay));
    if let Some(change) = point.mode_change {
        env.log(LogEvent::ModeChanged(change));
    }
    if point.resync_music {
        env.resync_music();
    }
    if let Some(stats) = point.finished_stats {
        let target_fps = env.with_pacer(|p| p.target_fps());
        env.log(LogEvent::Stats { stats, ended: now, target_fps });
    }
    match point.wait {
        Wait::Until(deadline) => Some(deadline),
        Wait::Late(_) | Wait::Free => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{Drawing, DriverCall, LogEvent, end_tick, present};
    use crate::pacer::fake::{Call, FREQ, FakeEnv, PERIOD, SHOOT, WATCHING, change_to, pacer_at};
    use crate::replay::ReplayMode;
    use std::num::NonZero;

    fn env() -> FakeEnv {
        env_at(60)
    }

    fn started() -> FakeEnv {
        let mut env = env();
        env.read_display();
        end_tick(&mut env);
        env.take_trace();
        env
    }

    /// [`env`] with normal play at `fps`.
    fn env_at(fps: u32) -> FakeEnv {
        FakeEnv::new(pacer_at(fps))
    }

    fn submit(env: &mut FakeEnv, shown: bool) {
        env.trace.push(Call::Submit(shown));
    }

    #[test]
    fn first_and_second_tick_end() {
        let mut env = env();
        assert_eq!(end_tick(&mut env), Some(Drawing::LeftToGame));
        assert_eq!(
            env.take_trace(),
            [Call::TakeForcedDraw, Call::Now, Call::Replay, Call::Poll]
        );

        env.clock = 20_000;
        end_tick(&mut env);
        assert_eq!(
            env.take_trace(),
            [
                Call::TakeForcedDraw,
                Call::Now,
                Call::Replay,
                Call::Poll,
                Call::Sleep(PERIOD)
            ]
        );
    }

    #[test]
    fn look_at_frame_in_flight() {
        let mut env = started();

        env.in_flight = 2;
        env.clock = 20_000;
        end_tick(&mut env);
        assert_eq!(
            env.take_trace(),
            [
                Call::TakeForcedDraw,
                Call::Now,
                Call::Replay,
                Call::Poll,
                Call::Now,
                Call::Poll,
                Call::Now,
                Call::Poll,
                Call::Sleep(PERIOD),
            ]
        );

        env.in_flight = 5;
        env.clock = 10 * PERIOD;
        end_tick(&mut env);
        assert_eq!(
            env.take_trace(),
            [Call::TakeForcedDraw, Call::Now, Call::Replay, Call::Poll]
        );
    }

    #[test]
    fn stats_write_and_wait_ordering() {
        let mut env = env_at(1);
        let freq = FREQ.get();
        for _ in 0..11 {
            end_tick(&mut env);
            env.clock += 10_000;
        }
        env.take_trace();
        let now = env.clock;
        end_tick(&mut env);
        let trace = env.take_trace();
        let [
            Call::TakeForcedDraw,
            Call::Now,
            Call::Replay,
            Call::Log(LogEvent::Stats { stats, ended, target_fps }),
            Call::Poll,
            Call::Sleep(deadline),
        ] = trace[..]
        else {
            panic!("{trace:?}");
        };
        assert_eq!(stats.since, 0);
        assert_eq!(stats.points, 11);
        assert_eq!(ended, now);
        assert_eq!(target_fps, NonZero::new(1));
        assert_eq!(deadline, 11 * freq);
    }

    #[test]
    fn replay_mode_change_and_music_resync_ordering() {
        let mut env = env();

        env.replay = SHOOT;
        end_tick(&mut env);
        assert_eq!(
            env.take_trace(),
            [
                Call::TakeForcedDraw,
                Call::Now,
                Call::Replay,
                Call::Log(LogEvent::ModeChanged(change_to(ReplayMode::Skip, 240))),
                Call::Poll,
            ]
        );

        env.replay = WATCHING;
        env.clock = 1_000;
        end_tick(&mut env);
        assert_eq!(
            env.take_trace(),
            [
                Call::TakeForcedDraw,
                Call::Now,
                Call::Replay,
                Call::Log(LogEvent::ModeChanged(change_to(ReplayMode::Normal, 60))),
                Call::ResyncMusic,
                Call::Poll,
            ]
        );

        env.clock = 2_000;
        end_tick(&mut env);
        assert!(!env.take_trace().contains(&Call::ResyncMusic));
    }

    #[test]
    fn undrawn_ticks_preceding_forced_draw() {
        let drawn = |t| Some(Drawing::Drawn { ticks: NonZero::new(t).unwrap() });
        let skipped = |t| Some(Drawing::Skipped { ticks: NonZero::new(t).unwrap() });

        let mut env = env_at(240);
        env.read_display();

        assert_eq!(end_tick(&mut env), drawn(1));
        assert_eq!(end_tick(&mut env), skipped(1));
        assert_eq!(end_tick(&mut env), skipped(2));

        env.forced_draw = true;
        assert_eq!(end_tick(&mut env), skipped(1));
        assert_eq!(end_tick(&mut env), drawn(2));
    }

    #[test]
    fn present_after_first_since_paced_tick() {
        let mut env = started();
        env.clock = 1_000;

        present(&mut env, submit);
        assert_eq!(env.take_trace(), [Call::Submit(true), Call::RefreshRate]);

        present(&mut env, submit);
        assert_eq!(
            env.take_trace(),
            [
                Call::Submit(true),
                Call::RefreshRate,
                Call::Now,
                Call::Replay,
                Call::Poll,
                Call::Sleep(PERIOD),
            ]
        );
    }

    #[test]
    fn present_while_looking_at_frame_in_flight() {
        let mut env = started();
        // Showing the frame runs the game's window procedure, which presents.
        env.on_poll = Some(|env| present(env, submit));
        env.clock = 1_000;

        assert_eq!(end_tick(&mut env), Some(Drawing::LeftToGame));
        assert_eq!(
            env.take_trace(),
            [
                Call::TakeForcedDraw,
                Call::Now,
                Call::Replay,
                Call::Poll,
                Call::Log(LogEvent::Nested {
                    outer: DriverCall::EndTick,
                    inner: DriverCall::Present,
                }),
                Call::Submit(false),
                Call::Sleep(PERIOD),
            ]
        );

        present(&mut env, submit);
        assert_eq!(env.take_trace(), [Call::Submit(true), Call::RefreshRate]);
    }

    #[test]
    fn call_while_present_in_progress() {
        let mut env = started();

        present(&mut env, |env, shown| {
            submit(env, shown);
            present(env, submit);
        });
        assert_eq!(
            env.take_trace(),
            [
                Call::Submit(true),
                Call::Log(LogEvent::Nested {
                    outer: DriverCall::Present,
                    inner: DriverCall::Present,
                }),
                Call::Submit(false),
                Call::RefreshRate
            ]
        );

        env.on_poll = Some(|env| assert_eq!(end_tick(env), None));
        env.clock = 1_000;
        present(&mut env, submit);
        assert_eq!(
            env.take_trace(),
            [
                Call::Submit(true),
                Call::RefreshRate,
                Call::Now,
                Call::Replay,
                Call::Poll,
                Call::Log(LogEvent::Nested {
                    outer: DriverCall::Present,
                    inner: DriverCall::EndTick,
                }),
                Call::Sleep(PERIOD),
            ]
        );
    }
}
