//! Frame skipping logic. Frames are skipped when the game runs faster than the display (e.g. during replay fast-forward)
//! or when the drawing interval is above 1.
//!
//! Ticks beyond the display's refresh rate are simulated, but their frames aren't shown. Showing them would slow the game down,
//! since presents have a cost and can block until the display refreshes on some setups.
//!
//! - While ticks are faster than the display, frames shown lie on a grid with a period of one refresh. If a whole number of ticks
//!   fits the display's rate, then frames shown are that many ticks apart. Otherwise, they are spread as evenly as the ticks allow.
//! - The grid uses game time (see [`crate::pacer`]). A present that blocks until the display refreshes makes its tick late,
//!   so if the grid used the clock, then the next frame would be due immediately and also block, limiting the game to one tick per refresh.
//! - Frames are only spaced if the rate is more than 1 Hz above the display's reported rate,
//!   since e.g. 59 Hz can be reported for a 59.94 Hz display.
//! - Frames that are not shown should not be drawn either, since drawing is most of a tick's cost.
//!   The gate plans the drawing of each tick before it runs, and the tick's present follows the plan.
//!   Some games (th08, th09, th09.5) present on every tick, even undrawn ones; those presents are dropped.
//! - The drawing interval multiplies the period between drawn frames. It replaces the games' own frameskip setting.
//! - Presents without a plan (e.g. the second present in a tick) are only spaced by the display.
//!   The drawing interval does not apply since the game has already drawn the frame.

use super::tick_period;
use std::mem::take;
use std::num::NonZero;

/// The number of clock ticks between frames shown. Returns `None` if every frame is shown.
/// Ticks run at `fps` (`None` if uncapped), the display's reported rate is `refresh_hz`, and the clock has `freq` ticks per second.
///
/// The display may be up to 1 Hz faster than reported, so its shortest refresh is `1 / (refresh_hz + 1)` seconds.
/// If a whole number of ticks lasts between that and `1 / refresh_hz` seconds, then the period is that many ticks
/// (e.g. 8 ticks for 480 fps at 60 Hz). Otherwise, the period is the shortest refresh.
fn frame_period(fps: Option<NonZero<u32>>, refresh_hz: NonZero<u32>, freq: NonZero<i64>) -> Option<i64> {
    let faster = refresh_hz.saturating_add(1);
    let shortest = freq.get() / i64::from(faster.get());
    let Some(fps) = fps else {
        return Some(shortest);
    };
    if fps <= faster {
        return None;
    }
    // The fewest ticks between frames shown such that the display is not outpaced.
    let ticks = fps.div_ceil(faster).get();
    // Whether the rate of frames shown is still at least the reported rate.
    let fits = u64::from(ticks) * u64::from(refresh_hz.get()) <= u64::from(fps.get());
    Some(if fits && let Some(period) = tick_period(freq, fps) {
        period * i64::from(ticks)
    } else {
        shortest
    })
}

/// The number of clock ticks between frames drawn at a drawing interval of `interval`. Returns `None` if every tick is drawn.
/// Ticks run at `fps` (`None` if uncapped), frames shown are `frame_period` apart, and the clock has `freq` ticks per second.
fn drawing_period(
    frame_period: Option<i64>,
    fps: Option<NonZero<u32>>,
    freq: NonZero<i64>,
    interval: NonZero<u8>,
) -> Option<i64> {
    let period = match frame_period {
        Some(period) => period,
        // Every frame is shown, so with an interval of 1 every tick is drawn.
        None if interval.get() == 1 => return None,
        // Otherwise, the interval counts ticks instead of frames. The period only fails to exist if the display's rate
        // is at least the clock's. Any interval would then be too short to skip a tick.
        None => tick_period(freq, fps?)?,
    };
    Some(period.saturating_mul(i64::from(interval.get())))
}

/// Frame spacing periods for a given tick rate and display.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Cadence {
    /// The number of clock ticks between frames shown. `None` if every frame is shown.
    pub(super) frame_period: Option<i64>,
    /// The number of clock ticks between frames drawn. `None` if every tick is drawn.
    pub(super) drawing_period: Option<i64>,
}

impl Cadence {
    /// The periods for ticks at `fps` (`None` if uncapped) on a display with a reported rate of `refresh_hz`.
    /// Frames are not spaced if the display has not been read (`None`).
    pub(super) fn new(
        fps: Option<NonZero<u32>>,
        refresh_hz: Option<NonZero<u32>>,
        freq: NonZero<i64>,
        interval: NonZero<u8>,
    ) -> Self {
        refresh_hz.map_or_else(Self::default, |hz| {
            let frame_period = frame_period(fps, hz, freq);
            Self {
                frame_period,
                drawing_period: drawing_period(frame_period, fps, freq, interval),
            }
        })
    }
}

/// A grid in game time that admits one frame per period.
struct FrameGrid {
    /// The game time when the next frame is due. `None` before the first frame.
    due: Option<i64>,
}

impl FrameGrid {
    const fn new() -> Self {
        Self { due: None }
    }

    /// Whether the frame of a tick at `game_time` is admitted. Admitting a frame advances the grid by `period`.
    fn admit(&mut self, game_time: i64, period: i64) -> bool {
        let shown = self.due.is_none_or(|due| game_time >= due);
        if shown {
            let due = self.due.unwrap_or(game_time);
            // A frame late by at least one period restarts the grid.
            let restart = game_time.saturating_sub(due) >= period;
            self.due = Some(if restart { game_time } else { due }.saturating_add(period));
        }
        shown
    }
}

/// The plan for drawing a tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drawing {
    /// Frames are not spaced, so the game draws the tick by itself.
    LeftToGame,
    /// The tick is drawn. Its frame stands for `ticks` ticks: itself and the undrawn ones before it.
    Drawn { ticks: NonZero<u32> },
    /// The tick is not drawn. If the game forces the draw, then its frame stands for `ticks` ticks:
    /// itself and the undrawn ones before it.
    Skipped { ticks: NonZero<u32> },
}

/// Decides which frames are drawn and shown in a session.
pub(super) struct FrameGate {
    grid: FrameGrid,
    /// Whether the current tick is planned to be drawn. Taken by the tick's first present.
    planned: Option<bool>,
    /// Number of undrawn ticks since the last drawn tick.
    undrawn: u32,
}

impl FrameGate {
    pub(super) const fn new() -> Self {
        Self { grid: FrameGrid::new(), planned: None, undrawn: 0 }
    }

    /// Plans the drawing of the tick at `game_time` before it runs. Frames drawn are spaced by `drawing_period`, or not at all if `None`.
    pub(super) fn plan(&mut self, game_time: i64, drawing_period: Option<i64>) -> Drawing {
        let ticks = NonZero::<u32>::MIN.saturating_add(self.undrawn);
        let Some(period) = drawing_period else {
            self.planned = None;
            return match take(&mut self.undrawn) {
                0 => Drawing::LeftToGame,
                // The game's own tick count kept increasing during undrawn ticks and may have wrapped. Drawing this tick resets the count.
                _ => Drawing::Drawn { ticks },
            };
        };
        let drawn = self.grid.admit(game_time, period);
        self.planned = Some(drawn);
        if drawn {
            self.undrawn = 0;
            Drawing::Drawn { ticks }
        } else {
            self.undrawn = ticks.get();
            Drawing::Skipped { ticks }
        }
    }

    /// Records that the game drew the last planned tick for a captured picture even though it was planned to be skipped.
    /// The tick's present still follows the plan.
    pub(super) const fn record_forced_draw(&mut self) {
        self.undrawn = 0;
    }

    /// Whether a present at `game_time` is shown. A tick's `own` present (i.e. its first) follows the tick's plan.
    /// Presents without a plan are spaced by `frame_period`, or all shown if `None`.
    pub(super) fn admit(&mut self, own: bool, game_time: i64, frame_period: Option<i64>) -> bool {
        if own && let Some(planned) = self.planned.take() {
            return planned;
        }
        frame_period.is_none_or(|period| self.grid.admit(game_time, period))
    }
}

#[cfg(test)]
mod tests {
    use super::{Cadence, Drawing, FrameGate, FrameGrid, drawing_period, frame_period};
    use crate::config::Framerate;
    use crate::pacer::fake::FakeEnv;
    use crate::pacer::{Pacer, end_tick};
    use std::num::NonZero;

    const FREQ: NonZero<i64> = NonZero::new(600_000).unwrap();
    const HZ: NonZero<u32> = NonZero::new(60).unwrap();
    /// The period at 60 fps.
    const PERIOD: i64 = FREQ.get() / 60;
    /// The period at 480 fps.
    const FAST: i64 = FREQ.get() / 480;
    /// The shortest refresh of a display reported at 60 Hz.
    const SHORTEST_REFRESH: i64 = FREQ.get() / 61;

    /// The [`frame_period`] at `fps` (0 if uncapped).
    fn shown_period(fps: u32, hz: u32) -> Option<i64> {
        frame_period(NonZero::new(fps), NonZero::new(hz).unwrap(), FREQ)
    }

    /// The [`drawing_period`] at `fps` (0 if uncapped).
    fn drawn_period(fps: u32, hz: u32, interval: u8) -> Option<i64> {
        drawing_period(
            shown_period(fps, hz),
            NonZero::new(fps),
            FREQ,
            NonZero::new(interval).unwrap(),
        )
    }

    /// The times in `times` when a new grid admits a frame.
    fn admitted(times: impl IntoIterator<Item = i64>, period: i64) -> Vec<i64> {
        let mut grid = FrameGrid::new();
        times.into_iter().filter(|&at| grid.admit(at, period)).collect()
    }

    /// Plans the tick at `game_time` on a 60 Hz display.
    fn plan(gate: &mut FrameGate, fps: u32, game_time: i64, interval: u8) -> Drawing {
        gate.plan(game_time, drawn_period(fps, 60, interval))
    }

    /// Whether a present at `game_time` is shown on a 60 Hz display.
    fn admit(gate: &mut FrameGate, fps: u32, own: bool, game_time: i64) -> bool {
        gate.admit(own, game_time, shown_period(fps, 60))
    }

    fn drawn(ticks: u32) -> Drawing {
        Drawing::Drawn { ticks: NonZero::new(ticks).unwrap() }
    }

    fn skipped(ticks: u32) -> Drawing {
        Drawing::Skipped { ticks: NonZero::new(ticks).unwrap() }
    }

    /// Plans `count` ticks starting from tick number `first`.
    /// Returns the number of each drawn tick and how many ticks its frame stands for.
    fn drawn_ticks(gate: &mut FrameGate, fps: u32, first: u64, count: u64, interval: u8) -> Vec<(u64, u32)> {
        let period = FREQ.get() / i64::from(fps);
        (first..first + count)
            .filter_map(|number| {
                let at = i64::try_from(number).unwrap() * period;
                match plan(gate, fps, at, interval) {
                    Drawing::Drawn { ticks } => Some((number, ticks.get())),
                    Drawing::Skipped { .. } => None,
                    Drawing::LeftToGame => panic!("frames are spaced"),
                }
            })
            .collect()
    }

    /// Paces `count` ticks at `fps` on a 60 Hz display. Each tick takes `work` clock ticks, and drawn ticks take `drawing` more.
    /// Returns the pacing points followed by a drawn tick and the clock time at the end.
    fn paced(fps: u32, interval: u8, count: usize, work: i64, drawing: i64) -> (Vec<usize>, i64) {
        let framerate = Framerate {
            game_fps: NonZero::new(fps),
            replay_skip_fps: None,
            replay_slow_fps: None,
            draw_interval: NonZero::new(interval).unwrap(),
        };
        let mut env = FakeEnv::new(Pacer::new(FREQ, framerate));
        env.read_display();
        let mut points = Vec::new();
        for point in 1..=count {
            let plan = end_tick(&mut env);
            env.clock += work;
            if let Some(Drawing::Drawn { .. }) = plan {
                points.push(point);
                env.clock += drawing;
            }
        }
        (points, env.clock)
    }

    fn evenly_spaced(points: &[usize], distance: usize) -> bool {
        points.windows(2).all(|pair| pair[1] - pair[0] == distance)
    }

    #[test]
    fn frame_period_of_whole_ticks() {
        for hz in [60, 59] {
            assert_eq!(shown_period(480, hz), Some(8 * FAST));
            assert_eq!(shown_period(240, hz), Some(PERIOD));
            assert_eq!(shown_period(120, hz), Some(PERIOD));
        }
        assert_eq!(shown_period(180, 60), Some(3 * (FREQ.get() / 180)));
    }

    #[test]
    fn frame_period_of_shortest_refresh() {
        assert_eq!(shown_period(62, 60), Some(SHORTEST_REFRESH));
        assert_eq!(shown_period(100, 60), Some(SHORTEST_REFRESH));
        assert_eq!(shown_period(240, 75), Some(FREQ.get() / 76));
        assert_eq!(shown_period(240, 144), Some(FREQ.get() / 145));
        assert_eq!(shown_period(0, 60), Some(SHORTEST_REFRESH));
    }

    #[test]
    fn no_frame_period_within_refresh_rate() {
        assert_eq!(shown_period(60, 60), None);
        assert_eq!(shown_period(61, 60), None);
        assert_eq!(shown_period(60, 59), None);
        assert_eq!(shown_period(30, 60), None);
        assert_eq!(shown_period(60, 144), None);
        assert_eq!(shown_period(144, 144), None);
    }

    #[test]
    fn frame_period_extremes() {
        assert_eq!(shown_period(u32::MAX, u32::MAX), None);
        assert_eq!(shown_period(u32::MAX, 60), Some(SHORTEST_REFRESH));
        assert_eq!(shown_period(0, u32::MAX), Some(0));
    }

    #[test]
    fn drawing_period_with_interval() {
        assert_eq!(drawn_period(480, 60, 2), Some(2 * PERIOD));
        assert_eq!(drawn_period(120, 60, 3), Some(3 * PERIOD));
        assert_eq!(drawn_period(62, 60, 2), Some(2 * SHORTEST_REFRESH));
        assert_eq!(drawn_period(0, 60, 3), Some(3 * SHORTEST_REFRESH));

        assert_eq!(drawn_period(60, 60, 2), Some(2 * PERIOD));
        assert_eq!(drawn_period(60, 144, 3), Some(3 * PERIOD));
        assert_eq!(drawn_period(30, 60, 3), Some(6 * PERIOD));

        assert_eq!(drawn_period(u32::MAX, u32::MAX, 3), None);
    }

    #[test]
    fn cadence_before_and_after_reading_display() {
        let cadence = |hz| Cadence::new(NonZero::new(480), hz, FREQ, NonZero::new(3).unwrap());
        assert_eq!(cadence(None), Cadence::default());
        assert_eq!(
            cadence(Some(HZ)),
            Cadence {
                frame_period: Some(PERIOD),
                drawing_period: Some(3 * PERIOD)
            }
        );
    }

    #[test]
    fn grid_admits_one_frame_per_period() {
        assert_eq!(admitted((0..=84).step_by(7), 20), [0, 21, 42, 63, 84]);
        assert_eq!(admitted((0..=100).step_by(3), 20), [0, 21, 42, 60, 81]);
        assert_eq!(admitted([0, 20, 39, 40], 20), [0, 20, 40]);
        // A frame late by at least one period restarts the grid.
        assert_eq!(admitted([0, 75, 80, 94, 95], 20), [0, 75, 95]);
        assert_eq!(admitted([0, 0, 1, 5], 0), [0, 0, 1, 5]);
    }

    #[test]
    fn ticks_within_refresh_rate() {
        let mut gate = FrameGate::new();
        for fps in [60, 30, 61] {
            assert_eq!(plan(&mut gate, fps, 0, 1), Drawing::LeftToGame);
            assert!(admit(&mut gate, fps, true, 0));
            assert!(admit(&mut gate, fps, false, 0));
        }
    }

    #[test]
    fn ticks_above_refresh_rate() {
        let mut gate = FrameGate::new();
        assert_eq!(
            drawn_ticks(&mut gate, 480, 0, 33, 1),
            [(0, 1), (8, 8), (16, 8), (24, 8), (32, 8)]
        );

        let mut gate = FrameGate::new();
        assert_eq!(drawn_ticks(&mut gate, 120, 0, 7, 1), [(0, 1), (2, 2), (4, 2), (6, 2)]);

        // No whole number of ticks fits the display's rate, so 1 in 62 ticks is skipped.
        let mut gate = FrameGate::new();
        let ticks = drawn_ticks(&mut gate, 62, 0, 62, 1);
        assert_eq!(ticks.len(), 61);
        assert!(ticks.iter().all(|&(_, ticks)| ticks <= 2), "{ticks:?}");
    }

    #[test]
    fn ticks_at_uncapped_rate() {
        let mut gate = FrameGate::new();
        assert_eq!(plan(&mut gate, 0, 100_000, 1), drawn(1));
        assert_eq!(plan(&mut gate, 0, 100_001, 1), skipped(1));
        assert_eq!(plan(&mut gate, 0, 100_000 + SHORTEST_REFRESH - 1, 1), skipped(2));
        assert_eq!(plan(&mut gate, 0, 100_000 + SHORTEST_REFRESH, 1), drawn(3));
        assert!(admit(&mut gate, 0, true, 100_000 + SHORTEST_REFRESH));
    }

    #[test]
    fn ticks_with_drawing_interval() {
        let mut gate = FrameGate::new();
        assert_eq!(drawn_ticks(&mut gate, 60, 0, 10, 3), [(0, 1), (3, 3), (6, 3), (9, 3)]);

        let mut gate = FrameGate::new();
        assert_eq!(drawn_ticks(&mut gate, 480, 0, 40, 2), [(0, 1), (16, 16), (32, 16)]);
        assert_eq!(plan(&mut gate, 480, 40 * FAST, 2), skipped(8));
        assert!(!admit(&mut gate, 480, true, 40 * FAST));
    }

    #[test]
    fn rate_change_with_drawing_interval() {
        let mut gate = FrameGate::new();
        assert_eq!(drawn_ticks(&mut gate, 60, 0, 3, 2), [(0, 1), (2, 2)]);
        // At 480 fps, tick 24 is one period at 60 fps after the last tick above.
        assert_eq!(drawn_ticks(&mut gate, 480, 24, 33, 2), [(32, 9), (48, 16)]);
    }

    #[test]
    fn frame_spacing_with_blocking_presents() {
        for drawing in [8_400, 2 * PERIOD] {
            let (points, _) = paced(480, 1, 80, 50, drawing);
            assert!(evenly_spaced(&points, 8), "{drawing} {points:?}");
        }
    }

    #[test]
    fn frame_spacing_with_slow_ticks() {
        let (points, ended) = paced(480, 1, 160, 3 * FAST, 0);
        assert!(evenly_spaced(&points, 8), "{points:?}");
        assert_eq!(ended, 160 * 3 * FAST);
    }

    #[test]
    fn rate_with_slow_drawn_ticks() {
        // 8 ticks take 7 periods, so the rate holds.
        let (points, ended) = paced(480, 1, 800, FAST / 2, 3 * FAST);
        assert!(evenly_spaced(&points, 8), "{points:?}");
        assert_eq!(ended, 799 * FAST + FAST / 2);

        // 8 ticks take 10 periods, so the game runs as fast as it can.
        let (_, ended) = paced(480, 1, 800, FAST / 2, 6 * FAST);
        assert_eq!(ended, 100 * 10 * FAST);

        // 3 ticks take 2.9 periods, so the rate holds. The last drawn tick is the 298th.
        let (work, drawing) = (PERIOD / 5, PERIOD * 23 / 10);
        let (points, ended) = paced(60, 3, 300, work, drawing);
        assert!(evenly_spaced(&points, 3), "{points:?}");
        assert_eq!(ended, 297 * PERIOD + 3 * work + drawing);
    }

    #[test]
    fn present_follows_plan() {
        let mut gate = FrameGate::new();
        assert_eq!(plan(&mut gate, 480, 0, 1), drawn(1));
        assert!(admit(&mut gate, 480, true, 0));
        assert_eq!(plan(&mut gate, 480, FAST, 1), skipped(1));
        assert!(!admit(&mut gate, 480, true, FAST));

        assert_eq!(drawn_ticks(&mut gate, 480, 3, 6, 1), [(8, 7)]);
        assert!(admit(&mut gate, 480, true, 8 * FAST));
        assert!(!admit(&mut gate, 480, false, 8 * FAST));
    }

    #[test]
    fn plan_only_applies_to_own_present() {
        let mut gate = FrameGate::new();
        assert!(admit(&mut gate, 480, false, 0));
        assert!(!admit(&mut gate, 480, false, FAST));

        assert_eq!(plan(&mut gate, 480, 8 * FAST, 1), drawn(1));
        assert!(!admit(&mut gate, 480, false, 9 * FAST));
        assert!(admit(&mut gate, 480, true, 9 * FAST));
        // The plan has been taken.
        assert!(!admit(&mut gate, 480, true, 9 * FAST));
        assert!(admit(&mut gate, 480, true, 16 * FAST));
    }

    #[test]
    fn presents_without_plan() {
        let mut gate = FrameGate::new();
        assert!((0..6).all(|n| admit(&mut gate, 60, n == 0, n * PERIOD)));
        let shown = |n: &_| admit(&mut gate, 480, false, 6 * PERIOD + n * FAST);
        assert_eq!((0..24).filter(shown).collect::<Vec<_>>(), [0, 8, 16]);

        // A second present in each tick is shown and does not affect the plan's grid.
        let mut gate = FrameGate::new();
        let drawn: Vec<_> = (0..7)
            .filter(|n| {
                let at = n * PERIOD;
                let drawn = matches!(plan(&mut gate, 60, at, 3), Drawing::Drawn { .. });
                assert_eq!(admit(&mut gate, 60, true, at), drawn);
                assert!(admit(&mut gate, 60, false, at));
                drawn
            })
            .collect();
        assert_eq!(drawn, [0, 3, 6]);
    }

    #[test]
    fn first_tick_after_spacing_ends() {
        let mut gate = FrameGate::new();
        assert_eq!(plan(&mut gate, 60, 0, 1), Drawing::LeftToGame);
        assert_eq!(plan(&mut gate, 480, 8 * FAST, 1), drawn(1));
        assert_eq!(plan(&mut gate, 480, 9 * FAST, 1), skipped(1));
        assert_eq!(plan(&mut gate, 480, 10 * FAST, 1), skipped(2));

        // There were undrawn ticks, so one tick is drawn before the game takes over.
        assert_eq!(plan(&mut gate, 60, 2 * PERIOD, 1), drawn(3));
        assert!(admit(&mut gate, 60, true, 2 * PERIOD));
        assert_eq!(plan(&mut gate, 60, 3 * PERIOD, 1), Drawing::LeftToGame);

        // There were no undrawn ticks.
        assert_eq!(plan(&mut gate, 480, 4 * PERIOD, 1), drawn(1));
        assert_eq!(plan(&mut gate, 60, 5 * PERIOD, 1), Drawing::LeftToGame);

        // The grid is unaffected by ticks left to the game.
        assert_eq!(plan(&mut gate, 480, 48 * FAST, 1), drawn(1));
        assert_eq!(plan(&mut gate, 60, 49 * FAST, 1), Drawing::LeftToGame);
        assert_eq!(plan(&mut gate, 480, 50 * FAST, 1), skipped(1));
        assert_eq!(plan(&mut gate, 480, 56 * FAST, 1), drawn(2));
    }

    #[test]
    fn forced_draw() {
        let mut gate = FrameGate::new();
        assert_eq!(drawn_ticks(&mut gate, 480, 0, 2, 1), [(0, 1)]);
        assert_eq!(plan(&mut gate, 480, 2 * FAST, 1), skipped(2));

        gate.record_forced_draw();
        assert!(!admit(&mut gate, 480, true, 2 * FAST));
        assert_eq!(drawn_ticks(&mut gate, 480, 3, 6, 1), [(8, 6)]);
    }
}
