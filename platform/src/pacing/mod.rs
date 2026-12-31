//! The platform that the pacer runs on.
//!
//! - The game's call of its frame function is rewritten to a thunk that calls the function and then ends the tick.
//!   Therefore, the pacer waits after the frame is submitted and before the game reads window messages and input,
//!   so input is only as old as the frame's own work. The game's speed also does not depend on how many ticks are drawn.
//! - The device's presents go through the pacer (see [`present`]). A present that is not the first since a tick ended
//!   is a pacing point itself. This covers loops outside the frame function, and it keeps the game paced
//!   if another tool overwrites the frame call's rewrite.
//! - The game's reads of its frameskip setting are rewritten to follow the pacer's plan for drawing ticks (see [`frameskip`]).
//! - The pacer follows the game's replay state (see [`replay`]) and the refresh rate of the window's monitor.
//! - With the DXGI presenter, a present only submits its frame. The frame is shown at a pacing point or during its wait,
//!   once the GPU has drawn it and the presenter is ready for it.

mod frameskip;
mod replay;

pub(crate) use frameskip::{CaptureQueue, Frameskip, FrameskipRead, ScreenshotKey, undrawn_read_site};
pub(crate) use replay::{ImageStateLayout, InputWord, ObjectStateLayout, ReplayLayout, SharedFocus, SkipKey};

use frameskip::leave_answers;

use crate::clock::{Millis, Timer, frequency, millis, now};
use crate::d3d9::poll_in_flight;
use crate::fnptr::exposed_addr;
use crate::hooks::patch::Site;
use crate::screen::{monitor_rect, refresh_rate, window_monitor};
use crate::thread::{MainRefCell, MainToken};
use crate::window::main_hwnd;
use crate::{Hex, log_once};
use neopatch_policy::config::Framerate;
use neopatch_policy::pacer::{
    Drawing, Env, LogEvent, ModeChange, Pacer, Stats, end_tick as end_tick_pacer, present as present_pacer,
};
use neopatch_policy::replay::ReplayState;
use neopatch_policy::x86::patch::DirectCall;
use std::arch::naked_asm;
use std::num::NonZero;
use std::ptr::null_mut;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use tracing::{info, warn};
use windows_sys::Win32::Graphics::Gdi::HMONITOR;

/// The session's pacer and the state needed by its platform.
struct PacerHost {
    pacer: MainRefCell<Pacer>,
    timer: Timer,
    /// The location of the game's replay state. `None` for a game without replays.
    replay: Option<ReplayLayout>,
    frameskip: Frameskip,
}

/// The session's pacer. Empty until [`start`] is called and if the game is left unpatched.
static HOST: OnceLock<PacerHost> = OnceLock::new();

/// The pacer's platform on the render thread.
struct Platform<'a> {
    host: &'a PacerHost,
    tok: &'a mut MainToken,
}

impl Env for Platform<'_> {
    fn with_pacer<R>(&mut self, f: impl FnOnce(&mut Pacer) -> R) -> R {
        f(&mut self.host.pacer.borrow_mut(self.tok))
    }

    fn now(&mut self) -> i64 {
        now()
    }

    fn sleep_until(&mut self, deadline: i64) -> i64 {
        self.host.timer.sleep_until(deadline)
    }

    // Showing the frame may run the game's window procedure.
    fn poll_in_flight(&mut self) -> bool {
        poll_in_flight(self.tok)
    }

    fn replay(&mut self) -> ReplayState {
        self.host
            .replay
            .map_or(ReplayState::Unwatched, |layout| layout.state(self.tok))
    }

    fn resync_music(&mut self) {
        if let Some(layout) = self.host.replay {
            layout.resync_music(self.tok);
        }
    }

    fn refresh_rate(&mut self) -> NonZero<u32> {
        refresh_rate(display_monitor())
    }

    fn log(&mut self, event: LogEvent) {
        log(event);
    }
}

/// Logs a driver event.
fn log(event: LogEvent) {
    match event {
        LogEvent::ModeChanged(ModeChange { mode, target_fps }) => info!(
            kind = "replay_pacing",
            mode = ?mode,
            target_fps = target_fps.map_or(0, NonZero::get),
        ),
        LogEvent::Stats { stats, ended, target_fps } => report(&stats, ended, target_fps),
        LogEvent::DisplayRate { hz } => info!(
            kind = "display_rate",
            hz,
            monitor = %monitor_rect(display_monitor()),
        ),
        LogEvent::Nested { outer, inner } => log_once! {
            warn!(kind = "pacing_reentered", outer = ?outer, inner = ?inner);
        },
    }
}

/// Logs the statistics interval `stats`, which ended at `ended` with a rate of `target_fps`.
fn report(stats: &Stats, ended: i64, target_fps: Option<NonZero<u32>>) {
    let secs = millis(ended - stats.since) / 1000.;
    info!(
        kind = "pacing_stats",
        points = stats.points,
        elapsed_s = format_args!("{secs:.2}"),
        rate = format_args!("{:.2}", f64::from(stats.points) / secs),
        target_fps = target_fps.map_or(0, NonZero::get),
        presents = stats.presents,
        paced_presents = stats.paced_presents,
        late = stats.late.count(),
        late_max_ms = %Millis(stats.late.max()),
        work_mean_ms = %Millis(stats.work.mean()),
        work_max_ms = %Millis(stats.work.max()),
        wake_mean_us = format_args!("{:.1}", millis(stats.wake.mean()) * 1000.),
        wake_max_us = format_args!("{:.1}", millis(stats.wake.max()) * 1000.),
    );
}

/// The monitor that the game's frames are shown on.
fn display_monitor() -> HMONITOR {
    window_monitor(main_hwnd().unwrap_or(null_mut()))
}

/// Sets up the session's pacer. This should be called once, after the game's patches are applied.
pub(crate) fn start(framerate: &Framerate, replay: Option<ReplayLayout>, frameskip: Frameskip) {
    let host = PacerHost {
        pacer: MainRefCell::new(Pacer::new(frequency(), framerate.clone())),
        timer: Timer::new(),
        replay,
        frameskip,
    };
    drop(HOST.set(host));
    info!(
        kind = "pacing",
        frame_function = %Hex(FRAME_FUNCTION.load(Ordering::Relaxed)),
        draw_interval = framerate.draw_interval,
        screenshots = frameskip.screenshot_key.is_some(),
        captures = frameskip.captures.is_some(),
    );
}

/// Runs one present of the game's device. `submit` is told whether its frame is shown, then submits it.
/// This should be called once per present, and only after [`start`].
///
/// A present before the first pacing point or before the display's refresh rate is first read is always shown.
/// The former applies to games before th14, which present twice before their first tick ends.
pub(crate) fn present<R>(tok: &mut MainToken, submit: impl FnOnce(&mut MainToken, bool) -> R) -> R {
    let host = HOST.get().unwrap();
    present_pacer(&mut Platform { host, tok }, |env, shown| submit(env.tok, shown))
}

/// The address of the game's frame function. Set when the call to it is rewritten.
static FRAME_FUNCTION: AtomicUsize = AtomicUsize::new(0);

/// Calls the game's frame function, then ends the tick and returns the function's result.
/// Used for frame functions without stack arguments.
///
/// # Safety
///
/// This must only be reached through [`FrameCall::site`].
#[unsafe(naked)]
unsafe extern "custom" fn frame_thunk() {
    naked_asm!(
        "call dword ptr [{frame}]",
        "push eax",
        "call {end_tick}",
        "pop eax",
        "ret",
        frame = sym FRAME_FUNCTION,
        end_tick = sym end_tick,
    )
}

/// [`frame_thunk`] for a frame function that takes an object as its only stack argument and pops it. Used for th10–th13.
///
/// # Safety
///
/// This must only be reached through [`FrameCall::site`].
#[unsafe(naked)]
unsafe extern "custom" fn frame_thunk_stack_arg() {
    naked_asm!(
        "push dword ptr [esp + 4]",
        "call dword ptr [{frame}]",
        "push eax",
        "call {end_tick}",
        "pop eax",
        "ret 4",
        frame = sym FRAME_FUNCTION,
        end_tick = sym end_tick,
    )
}

/// Ends a tick and leaves the plan for the next one to the game's reads of its frameskip setting.
/// Ticks are only paced on the render thread.
extern "C" fn end_tick() {
    let Some(mut tok) = MainToken::current() else {
        log_once! {
            warn!(kind = "tick_off_render_thread");
        }
        return;
    };
    let host = HOST.get().unwrap();
    if let Some(drawing) = end_tick_pacer(&mut Platform { host, tok: &mut tok }) {
        leave_answers(drawing);
    }
}

/// Has the current tick drawn if it was planned to be skipped but the game needs it drawn. Returns the tick's new plan.
/// Ticks are only planned on the render thread, so this returns `None` on any other.
fn force_draw() -> Option<Drawing> {
    let tok = MainToken::current()?;
    let host = HOST.get()?;
    if !host.frameskip.needs_draw(&tok) {
        return None;
    }
    host.pacer.borrow_mut(&tok).force_draw()
}

/// The game's call of its frame function. Addresses assume that the image is at its preferred base.
#[derive(Clone, Copy)]
pub(crate) struct FrameCall {
    call: DirectCall,
    /// The thunk that the call is rewritten to.
    thunk: unsafe extern "custom" fn(),
}

impl FrameCall {
    /// A call at `at` to a frame function at `callee` without stack arguments.
    pub(crate) const fn registers(at: usize, callee: usize) -> Self {
        Self {
            call: DirectCall { at, callee },
            thunk: frame_thunk,
        }
    }

    /// A call at `at` to a frame function at `callee` that takes an object on the stack.
    pub(crate) const fn stack_arg(at: usize, callee: usize) -> Self {
        Self {
            call: DirectCall { at, callee },
            thunk: frame_thunk_stack_arg,
        }
    }

    /// The rewrite of the call to its thunk.
    pub(crate) fn site(self) -> Site {
        Site::thunked(
            self.call,
            exposed_addr(self.thunk),
            &FRAME_FUNCTION,
            "frame function call-site rewrite",
        )
    }
}

#[cfg(test)]
pub(crate) mod test_hooks {
    pub(crate) use super::frameskip::test_hooks::{count_read, test_read_draws};

    use super::frameskip::test_hooks::planned;
    use super::{display_monitor, end_tick};
    use crate::screen::refresh_rate;
    use neopatch_policy::pacer::Drawing;
    use std::num::NonZero;

    /// Ends a tick like the frame thunks do. Returns the plan for drawing the next tick.
    pub(crate) fn tick() -> Drawing {
        end_tick();
        planned()
    }

    /// The game rate with 8 ticks per refresh of the display.
    pub(crate) fn fps_for_8_ticks_per_refresh() -> Option<NonZero<u32>> {
        NonZero::new(refresh_rate(display_monitor()).get() * 8)
    }
}

#[cfg(test)]
mod tests {
    use super::{FRAME_FUNCTION, frame_thunk, frame_thunk_stack_arg};
    use crate::fnptr::exposed_addr;
    use std::arch::naked_asm;
    use std::mem::transmute;
    use std::sync::atomic::Ordering;

    /// A frame function with `this` in `ecx` and no stack arguments.
    unsafe extern "thiscall" fn fake_frame(this: *mut u32) -> i32 {
        unsafe { *this += 1 };
        0x1234_5678
    }

    /// A frame function that takes its object on the stack and pops it.
    unsafe extern "stdcall" fn fake_frame_stack_arg(this: *mut u32) -> i32 {
        unsafe { *this += 1 };
        0x1234_5678
    }

    /// Calls [`frame_thunk_stack_arg`] with `arg` on the stack. Returns how many bytes were left on the stack.
    #[unsafe(naked)]
    unsafe extern "C" fn stack_left_by_thunk(arg: *mut u32) -> i32 {
        naked_asm!(
            "push ebx",
            "mov ebx, esp",
            "push dword ptr [esp + 8]",
            "call {thunk}",
            "mov eax, ebx",
            "sub eax, esp",
            "mov esp, ebx",
            "pop ebx",
            "ret",
            thunk = sym frame_thunk_stack_arg,
        )
    }

    #[test]
    fn frame_thunk_calls() {
        // Both thunks are tested here because they share `FRAME_FUNCTION`.
        FRAME_FUNCTION.store(exposed_addr(fake_frame), Ordering::Relaxed);
        // SAFETY: The thunk passes `ecx` to the frame function and returns its `eax`, as required by `thiscall`.
        // This thread is not the render thread, so ending the tick does nothing.
        let thunk: unsafe extern "thiscall" fn(*mut u32) -> i32 = unsafe { transmute(frame_thunk as *const ()) };
        let mut calls = 0;
        for n in 1..=3 {
            assert_eq!(unsafe { thunk(&raw mut calls) }, 0x1234_5678);
            assert_eq!(calls, n);
        }

        FRAME_FUNCTION.store(exposed_addr(fake_frame_stack_arg), Ordering::Relaxed);
        // SAFETY: The thunk passes a copy of the stack argument to the frame function, returns its `eax`,
        // and pops the argument, as required by `stdcall`.
        let thunk: unsafe extern "stdcall" fn(*mut u32) -> i32 =
            unsafe { transmute(frame_thunk_stack_arg as *const ()) };
        let mut calls = 0;
        for n in 1..=3 {
            assert_eq!(unsafe { thunk(&raw mut calls) }, 0x1234_5678);
            assert_eq!(calls, n);
        }
        // SAFETY: The function makes the same call and restores the stack.
        assert_eq!(unsafe { stack_left_by_thunk(&raw mut calls) }, 0);
        assert_eq!(calls, 4);
    }
}
