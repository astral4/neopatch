//! Presents of planned devices.
//!
//! - The pacer decides whether a present is shown. A dropped present does nothing.
//! - For a shown present, the borderless popup is first put over its monitor again if needed.
//!   The swap chain of a windowed or borderless device then follows the window's client area  (see [`follow_client`]).
//! - The owned target's frame is then either drawn into Direct3D 9's own swap chain (see [`blit`]) and presented,
//!   or sent to the presenter (see [`send_to_presenter`]). The game's bindings and state are left unchanged.
//! - A frame sent to the presenter is in flight until its drawing is done and it is shown. The pacer checks on it at each pacing point
//!   and while waiting for the next tick (see [`poll_in_flight`]). The next present waits for it if needed.
//!   This way, the game's next tick does not have to wait for the GPU.
//! - If the presenter fails, then the window is given back to Direct3D 9 (see [`demote`]). A present that finds the failure
//!   still shows its frame, through Direct3D 9.

use super::create::{log_settled, set_tunables};
use super::ladder::{Attempt, Swap, attempts, run_ladder};
use super::params::back_buffer_size;
use super::pool::MANAGED_TRANSLATIONS;
use crate::clock::{Millis, millis, now, stats_due};
use crate::com::{WeakSlot, Wrapper as _};
use crate::d3d9::bindings::Rebound;
use crate::d3d9::failure::{D3DERR_DEVICELOST, Failure};
use crate::d3d9::presenter::{Landed, PRESENTER_FAILED};
use crate::d3d9::state::{
    Chain, DeviceState, EndedPresent, Interval, Output, Owned, Presents, Rung, Settled, ShownFrame,
};
use crate::d3d9::wrapper::{DeviceWrapper, real_device};
use crate::pacing::present;
use crate::thread::{MainRefCell, MainToken};
use crate::window::switch::follow_monitor;
use crate::{Hex, log_once};
use neopatch_policy::display::{NonEmptySize, Presentation};
use neopatch_policy::stats::Tally;
use std::ffi::c_void;
use std::mem::{replace, take};
use std::ptr::null;
use std::sync::atomic::Ordering;
use tracing::{info, warn};
use windows::Win32::Foundation::{HWND, RECT, S_OK};
use windows::Win32::Graphics::Direct3D9::{
    D3DBACKBUFFER_TYPE_MONO, D3DTEXF_LINEAR, D3DTEXF_POINT, IDirect3DDevice9Ex, IDirect3DSurface9,
};
use windows::Win32::Graphics::Gdi::RGNDATA;
use windows::core::{HRESULT, Interface as _};

/// Calls `PresentEx` without flags through the device's vtable.
/// The binding's method discards success codes (e.g. occluded or mode changed), which we want to log.
unsafe fn present_raw(
    dev: &IDirect3DDevice9Ex,
    src: *const RECT,
    dst: *const RECT,
    window: HWND,
    dirty: *const RGNDATA,
) -> HRESULT {
    unsafe { (dev.vtable().PresentEx)(dev.as_raw(), src, dst, window, dirty, 0) }
}

/// The result to return to the game. Every success becomes `S_OK` since plain Direct3D 9's `Present` has no other success code.
const fn for_game(raw: HRESULT) -> HRESULT {
    if raw.is_ok() { S_OK } else { raw }
}

/// `Present`. The game's arguments are only used for unplanned devices. For planned devices, flip model refuses them,
/// and they would describe the game's framebuffer instead of the swap chain.
pub(in crate::d3d9) unsafe extern "system" fn device_present(
    this: *mut c_void,
    src: *const RECT,
    dst: *const RECT,
    window: HWND,
    dirty: *const RGNDATA,
) -> HRESULT {
    let dev = unsafe { real_device(this) };
    let w = unsafe { DeviceWrapper::from_ptr(this) };
    let Some(state) = w.state() else {
        return for_game(unsafe { present_raw(dev, src, dst, window, dirty) });
    };
    let Some(mut tok) = MainToken::current() else {
        // This shows the real back buffer, which the game never drew into, without a blit or pacing. No supported game does this.
        log_once! {
            warn!(kind = "device_present_off_thread");
        }
        return for_game(unsafe { present_raw(dev, null(), null(), HWND::default(), null()) });
    };
    present(&mut tok, |tok, shown| {
        if !shown {
            return S_OK;
        }
        unsafe { present_once(tok, dev, this, state) }
    })
}

/// Processes one shown present. Returns the result for the game.
///
/// On the DXGI rung, the frame is sent to the presenter. If the presenter fails, then the device is demoted
/// and the frame is shown through Direct3D 9, like on the other rungs.
unsafe fn present_once(
    tok: &mut MainToken,
    dev: &IDirect3DDevice9Ex,
    this: *mut c_void,
    state: &MainRefCell<DeviceState>,
) -> HRESULT {
    // This comes before the swap chain follows the client area, so both happen for the same frame.
    follow_monitor(tok);
    state.borrow_mut(tok).presents.shown += 1;
    unsafe {
        match follow_client(tok, dev, state).and_then(|()| send_to_presenter(tok, dev, this, state)) {
            Ok(true) => return S_OK,
            Ok(false) => {}
            // The demotion sizes the new swap chain for the window.
            Err(failure) => demote(tok, dev, state, failure),
        }
        present_d3d9(tok, dev, state)
    }
}

/// Shows the frame through Direct3D 9's own swap chain. Returns the result for the game.
/// Returns `D3DERR_DEVICELOST` if the device is lost or its output is taken.
unsafe fn present_d3d9(tok: &mut MainToken, dev: &IDirect3DDevice9Ex, state: &MainRefCell<DeviceState>) -> HRESULT {
    let frame = {
        let mut st = state.borrow_mut(tok);
        let Some(rung @ Rung::D3d9(_)) = st.rung() else {
            return D3DERR_DEVICELOST;
        };
        ShownFrame {
            number: st.presents.shown,
            blit_ok: unsafe { st.blit_frame(dev) },
            rung,
            sent_at: None,
        }
    };
    let began = now();
    // The output is taken during the present, so a reset from the window's procedure is refused.
    let code = Output::change(tok, state, |_| unsafe {
        present_raw(dev, null(), null(), HWND::default(), null())
    })
    .unwrap_or(D3DERR_DEVICELOST);
    let present = EndedPresent { frame, code, began, ended: now() };
    state.borrow_mut(tok).presents.end(present);
    for_game(code)
}

/// Shows the previous frame if it is still in flight, waiting for its drawing if needed, then sends this frame to the presenter.
/// There is at most one frame in flight, so the game stays at most one frame ahead of the GPU.
///
/// On success, returns whether the frame was sent; this is `false` if the device is not on the DXGI rung.
/// Returns the presenter's failure on error.
unsafe fn send_to_presenter(
    tok: &mut MainToken,
    dev: &IDirect3DDevice9Ex,
    this: *mut c_void,
    state: &MainRefCell<DeviceState>,
) -> Result<bool, Failure> {
    show_in_flight(tok, state, true)?;
    let sent = state.borrow_mut(tok).send(dev)?;
    if sent {
        // SAFETY: `this` is a live wrapper, which clears the slot when it is dropped. See `clear_sender`.
        unsafe { LAST_SENDER.set(this) };
    }
    Ok(sent)
}

/// Shows the frame in flight if its drawing is done. If `wait` is `true`, then this waits for the drawing to finish.
/// Returns whether a frame is still in flight on success. Returns the presenter's failure on error.
///
/// If the presenter fails, then the frame never appears on the screen but still counts as shown, like for a failed `PresentEx`.
fn show_in_flight(tok: &mut MainToken, state: &MainRefCell<DeviceState>, wait: bool) -> Result<bool, Failure> {
    let presentation = state.borrow(tok).settled.presentation;
    let wait_began = wait.then(now);
    let landed = Output::change(tok, state, |output| match output {
        Output::Dxgi { presenter, .. } => presenter.land(&presentation, wait),
        Output::D3d9(_) | Output::Lost { .. } => Ok(Landed::Nothing),
    })
    .transpose()?;
    match landed {
        None | Some(Landed::Nothing) => Ok(false),
        Some(Landed::NotYet) => Ok(true),
        Some(Landed::Shown(present)) => {
            let mut st = state.borrow_mut(tok);
            if let Some(wait_began) = wait_began
                && present.code.is_ok()
                && let Some(interval) = &mut st.presents.interval
            {
                // This must be added before `end`, which may finish the interval.
                interval.blocked.add(present.ended - wait_began);
            }
            st.presents.end(present);
            Failure::at("present", present.code.map(|| false))
        }
    }
}

/// The device that last sent a frame to its presenter. Empty if there is none or if its wrapper has been dropped.
/// The slot does not hold a reference, so the game's last release still frees the device.
static LAST_SENDER: WeakSlot<DeviceWrapper> = WeakSlot::new();

/// Shows the frame in flight if its drawing is done. Returns whether one is still in flight.
///
/// If the presenter fails, then the device is demoted without telling the game.
/// If that fails too, then the game's next shown present reports a lost device.
pub(crate) fn poll_in_flight(tok: &mut MainToken) -> bool {
    // This reference keeps the device alive even if the game releases it during this call.
    let Some(sender) = LAST_SENDER.upgrade() else {
        return false;
    };
    let state = sender.state().expect("a device that sent a frame is planned");
    show_in_flight(tok, state, false).unwrap_or_else(|failure| {
        // SAFETY: `sender` is a reference to the wrapper.
        unsafe { demote(tok, real_device(sender.as_ptr()), state, failure) };
        false
    })
}

/// Clears [`LAST_SENDER`] if it is `w`, which is being freed.
pub(in crate::d3d9) fn clear_sender(w: &DeviceWrapper) {
    LAST_SENDER.clear_if(w);
}

/// The device that last sent a frame to its presenter. Returns null if there is none.
#[cfg(test)]
pub(in crate::d3d9) fn last_sender() -> *mut c_void {
    LAST_SENDER.as_ptr()
}

impl DeviceState {
    /// The rung of a windowed or borderless device and the size that its swap chain is now due to be resized to.
    /// This is the size of the window's client area. Returns `None` if it has not changed since the last call
    /// or if the swap chain has it already or cannot have it.
    fn due_follow(&mut self) -> Option<(Rung, NonEmptySize)> {
        let rung = self.rung().filter(|rung| rung.follows_window())?;
        let p = &self.settled.presentation;
        let client = self.window.client_size();
        let changed = replace(&mut self.follow.seen, client) != client;
        let follow = client.filter(|&client| changed && client != p.swap_chain);
        if follow.is_none() && self.follow.resets.count() > 0 {
            let resets = take(&mut self.follow.resets);
            info!(
                kind = "swap_chain_followed",
                resets = resets.count(),
                reset_mean_ms = %Millis(resets.mean()),
                reset_max_ms = %Millis(resets.max()),
                swap_chain = %p.swap_chain,
                blit = %p.blit,
                filter = ?p.filter,
                via = rung.label(),
            );
        }
        follow.map(|client| (rung, client))
    }

    /// Updates how frames are placed after the swap chain's size changed to `swap_chain`.
    fn place_in(&mut self, swap_chain: NonEmptySize) {
        self.settled = Settled::new(self.settled.targets, swap_chain);
    }

    /// The attempt ladder for taking the device off the DXGI rung.
    /// This is the ladder for a reset with the game's last parameters, except that no presenter is tried.
    fn demotion_ladder(&self) -> Vec<Attempt> {
        // The swap chain keeps its size if the window has no client area (e.g. it is minimized).
        let size = self
            .window
            .client_size()
            .unwrap_or(self.settled.presentation.swap_chain);
        attempts(
            &self.requested,
            Swap::Window(size),
            HWND(self.window.hwnd()),
            None,
            self.presents.flip_shown,
        )
    }
}

/// Resizes the swap chain of a windowed or borderless device to the window's client area if a size is due.
/// This is a `ResetEx` on the device's current rung, or a resize of the presenter's swap chain on the DXGI rung.
/// The game doesn't notice since it only uses the owned target. Returns the presenter's failure on error.
unsafe fn follow_client(
    tok: &mut MainToken,
    dev: &IDirect3DDevice9Ex,
    state: &MainRefCell<DeviceState>,
) -> Result<(), Failure> {
    let due = state.borrow_mut(tok).due_follow();
    match due {
        Some((Rung::Dxgi, client)) => follow_through_dxgi(tok, state, client),
        Some((Rung::D3d9(chain), client)) => {
            unsafe { follow_through_d3d9(tok, dev, state, chain, client) };
            Ok(())
        }
        None => Ok(()),
    }
}

/// Resets the device using `reset` without the game noticing. The tunables are set again and the game's bindings are restored.
/// `reset` returns the accepted attempt, or `None` if the device is lost.
///
/// Returns the accepted attempt. Returns `None` if the device is lost or its output is taken.
unsafe fn reset_unnoticed(
    tok: &mut MainToken,
    dev: &IDirect3DDevice9Ex,
    state: &MainRefCell<DeviceState>,
    reset: impl FnOnce(&mut Output) -> Option<Attempt>,
) -> Option<Attempt> {
    let rebound = Rebound::save(dev);
    let accepted = Output::change(tok, state, reset).flatten()?;
    set_tunables(dev);
    rebound.restore(dev);
    state.borrow_mut(tok).place_in(back_buffer_size(&accepted.pp));
    Some(accepted)
}

/// Resizes Direct3D 9's own swap chain to `client` with a `ResetEx` on `chain`, the device's current rung.
///
/// If the reset fails, then the device is reset back to its previous size and the system scales the picture to the window.
/// If that fails too, then the device is lost.
unsafe fn follow_through_d3d9(
    tok: &mut MainToken,
    dev: &IDirect3DDevice9Ex,
    state: &MainRefCell<DeviceState>,
    chain: Chain,
    client: NonEmptySize,
) {
    let (previous, requested, window) = {
        let st = state.borrow(tok);
        (st.settled.presentation.swap_chain, st.requested, HWND(st.window.hwnd()))
    };
    let rung = Rung::D3d9(chain);

    let attempt = |size| Attempt {
        rung,
        pp: rung.params(&requested, Swap::Window(size), window),
    };

    let began = now();
    let accepted = unsafe {
        reset_unnoticed(tok, dev, state, |output| {
            let mut accepted = attempt(client);
            if let Err(e) = output.reset_d3d9(dev, chain, &mut accepted.pp) {
                accepted = attempt(previous);
                let back = HRESULT::from(output.reset_d3d9(dev, chain, &mut accepted.pp));
                warn!(
                    kind = "swap_chain_follow_failed",
                    client = %client,
                    hr = %Hex(e.code().0),
                    swap_chain = %previous,
                    back_hr = %Hex(back.0),
                );
                if back.is_err() {
                    return None;
                }
            }
            Some(accepted)
        })
    };
    if accepted.is_some() {
        state.borrow_mut(tok).follow.resets.add(now() - began);
    }
}

/// Resizes the presenter's swap chain to `client`, the window's client area. Returns the presenter's failure on error.
fn follow_through_dxgi(
    tok: &mut MainToken,
    state: &MainRefCell<DeviceState>,
    client: NonEmptySize,
) -> Result<(), Failure> {
    // The resize does not affect a frame in flight, which is in the shared texture instead of the swap chain's buffers.
    let before = now();
    if Output::change(tok, state, |output| match output {
        Output::Dxgi { presenter, .. } => Some(presenter.resize(client)),
        Output::D3d9(_) | Output::Lost { .. } => None,
    })
    .flatten()
    .transpose()?
    .is_some()
    {
        let resize_ticks = now() - before;
        let mut st = state.borrow_mut(tok);
        st.place_in(client);
        st.follow.resets.add(resize_ticks);
    }
    Ok(())
}

/// Takes a device off the DXGI rung after its presenter failed with `failure`. The presenter is dropped and Direct3D 9 is reset
/// onto the window using the rungs without a presenter. The device never tries to create a presenter again.
/// The game doesn't notice since it still draws into its owned target and its bindings are restored.
///
/// If Direct3D 9 cannot take the window, then the device is lost (see [`Output::Lost`]).
unsafe fn demote(tok: &mut MainToken, dev: &IDirect3DDevice9Ex, state: &MainRefCell<DeviceState>, failure: Failure) {
    let ladder = state.borrow(tok).demotion_ladder();
    let accepted = unsafe {
        reset_unnoticed(tok, dev, state, |output| {
            failure.log(PRESENTER_FAILED);
            // A failed `ResetEx` leaves the device lost, in which case Direct3D 9Ex only documents another reset as valid.
            run_ladder("device_demote_attempt", ladder, |attempt| {
                let Rung::D3d9(chain) = attempt.rung else {
                    unreachable!("the demotion ladder has no DXGI rung");
                };
                Ok(output.reset_d3d9(dev, chain, &mut attempt.pp)?)
            })
            .ok()
            .map(|((), attempt)| attempt)
        })
    };
    let Some(Attempt { rung, .. }) = accepted else {
        return;
    };
    let settled = {
        let mut st = state.borrow_mut(tok);
        st.presents.new_run();
        st.settled
    };
    log_settled("device_demoted", None, rung, &settled);
}

/// Draws the frame in `owned`'s render target into the swap chain using the scaling pass.
/// If that fails, then the pass is dropped and [`stretch`] is used for this frame and later ones.
unsafe fn blit(dev: &IDirect3DDevice9Ex, owned: &mut Owned, p: &Presentation) -> Result<(), Failure> {
    let bb = Failure::at("back_buffer", unsafe {
        dev.GetBackBuffer(0, 0, D3DBACKBUFFER_TYPE_MONO)
    })?;
    let bars = if p.has_bars() {
        // The bars must be cleared for every frame since a flip-model back buffer contains an older frame.
        // Clearing the whole buffer only takes one call.
        Failure::at("fill", unsafe { dev.ColorFill(&bb, null(), 0xff00_0000) })
    } else {
        Ok(())
    };
    if let Some(pass) = &owned.pass {
        // SAFETY: The pass was created with the owned targets on this device, and `p` places the frame inside the back buffer.
        match unsafe { pass.draw(dev, &bb, p) } {
            Ok(()) => return bars,
            Err(failure) => {
                failure.log("scale_pass_failed");
                owned.pass = None;
            }
        }
    }
    unsafe { stretch(dev, &owned.rt, &bb, p) }.and(bars)
}

/// Copies the frame in `rt` into `bb` using `StretchRect`. This is only used without a scaling pass since results vary by driver.
unsafe fn stretch(
    dev: &IDirect3DDevice9Ex,
    rt: &IDirect3DSurface9,
    bb: &IDirect3DSurface9,
    p: &Presentation,
) -> Result<(), Failure> {
    let (left, top, right, bottom) = p.blit.edges();
    let dest = RECT { left, top, right, bottom };
    let filter = if p.filter.blends() {
        D3DTEXF_LINEAR
    } else {
        D3DTEXF_POINT
    };
    Failure::at("stretch", unsafe {
        dev.StretchRect(rt, null(), bb, &raw const dest, filter)
    })
}

impl DeviceState {
    /// Blits the owned target into Direct3D 9's own swap chain. Returns whether this succeeded.
    /// If there is no owned target (i.e. on the game's own request), then the game has already drawn into the swap chain.
    unsafe fn blit_frame(&mut self, dev: &IDirect3DDevice9Ex) -> bool {
        let Some(owned) = self.owned.as_mut() else {
            return true;
        };
        let blit = unsafe { blit(dev, owned, &self.settled.presentation) };
        // Each stage is only logged once per device.
        if let Err(failure) = blit
            && !self.presents.blit_warned.contains(&failure.stage)
        {
            self.presents.blit_warned.push(failure.stage);
            failure.log("blit_failed");
        }
        blit.is_ok()
    }
}

impl Presents {
    /// Records a present call. The first present of a run is logged and starts the first statistics interval,
    /// but it is not part of the interval.
    fn end(&mut self, present: EndedPresent) {
        let EndedPresent { frame, code, began, ended } = present;
        self.flip_shown |= frame.rung.is_flip_model() && code.is_ok();
        let Some(interval) = &mut self.interval else {
            // `blit_ok` is logged every time because `blit_failed` is only logged once and doesn't show whether the failure persists.
            info!(
                kind = "first_present",
                via = frame.rung.label(),
                blit_ok = frame.blit_ok,
                hr = %Hex(code.0),
                managed_translations = MANAGED_TRANSLATIONS.load(Ordering::Relaxed),
                present = frame.number,
            );
            self.interval = Some(Interval::new(present));
            return;
        };
        interval.time.add(ended - began);
        interval.gap.add(ended - interval.last.ended);
        if let Some(sent_at) = frame.sent_at {
            interval.flight_time.add(began - sent_at);
        }
        interval.last = present;
        if stats_due(interval.since, ended) {
            interval.log();
            *interval = Interval::new(present);
        }
    }

    /// Ends the current run of presents and logs its last statistics interval if that contains a present.
    pub(super) fn new_run(&mut self) {
        if let Some(interval) = self.interval.take()
            && interval.time.count() > 0
        {
            interval.log();
        }
    }
}

impl Interval {
    /// An interval starting after `last`.
    fn new(last: EndedPresent) -> Self {
        Self {
            since: last.ended,
            last,
            time: Tally::default(),
            gap: Tally::default(),
            flight_time: Tally::default(),
            blocked: Tally::default(),
            read_wait: Tally::default(),
        }
    }

    /// Logs the statistics. The interval must contain a present.
    fn log(&self) {
        let Self {
            since,
            last,
            time,
            gap,
            flight_time,
            blocked,
            read_wait,
        } = self;
        // A run is on one rung, so either all of its frames were sent to the presenter or none were.
        let sent = flight_time.count() > 0;
        let secs = millis(last.ended - since) / 1000.;
        info!(
            kind = "present_stats",
            presented = last.frame.number,
            presents = time.count(),
            elapsed_s = format_args!("{secs:.2}"),
            fps = format_args!("{:.2}", f64::from(time.count()) / secs),
            via = last.frame.rung.label(),
            blit_ok = last.frame.blit_ok,
            hr = %Hex(last.code.0),
            managed_translations = MANAGED_TRANSLATIONS.load(Ordering::Relaxed),
            present_mean_ms = %Millis(time.mean()),
            present_max_ms = %Millis(time.max()),
            gap_max_ms = %Millis(gap.max()),
            flight_mean_ms = sent.then(|| display(Millis(flight_time.mean()))),
            flight_max_ms = sent.then(|| display(Millis(flight_time.max()))),
            blocked = sent.then(|| blocked.count()),
            blocked_mean_ms = sent.then(|| display(Millis(blocked.mean()))),
            blocked_max_ms = sent.then(|| display(Millis(blocked.max()))),
            read_wait_mean_ms = sent.then(|| display(Millis(read_wait.mean()))),
            read_wait_max_ms = sent.then(|| display(Millis(read_wait.max()))),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::blit;
    use crate::clock::frequency;
    use crate::d3d9::scale_pass::ScalePass;
    use crate::d3d9::scale_pass::test_hooks::DRAWS;
    use crate::d3d9::state::{Chain, EndedPresent, Owned, Presents, Rung, ShownFrame};
    use crate::d3d9::test_support::{
        PICTURE, back_buffer, device, direct3d, game_window, owned_target, pattern, placed, read_target, tolerance,
        worst,
    };
    use neopatch_policy::config::Scaling;
    use neopatch_policy::display::{Filter, Size};
    use neopatch_policy::stats::Tally;
    use std::ptr::null;
    use windows::Win32::Foundation::{RECT, S_OK};
    use windows::Win32::Graphics::Direct3D9::{D3DBACKBUFFER_TYPE_MONO, D3DFMT_X8R8G8B8, D3DTEXF_LINEAR};
    use windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow;

    #[test]
    fn statistics_interval() {
        let mut presents = Presents::default();
        let mut end = |number, began, ended| {
            let frame = ShownFrame {
                number,
                blit_ok: true,
                rung: Rung::Dxgi,
                sent_at: Some(began - 5),
            };
            presents.end(EndedPresent { frame, code: S_OK, began, ended });
            let interval = presents.interval.as_ref().unwrap();
            assert_eq!(interval.last.frame.number, number);
            (interval.since, interval.time, interval.gap)
        };
        let tally = |durations: &[_]| {
            let mut tally = Tally::default();
            for &duration in durations {
                tally.add(duration);
            }
            tally
        };

        assert_eq!(end(1, 100, 110), (110, tally(&[]), tally(&[])));
        assert_eq!(end(2, 200, 230), (110, tally(&[30]), tally(&[120])));
        assert_eq!(end(3, 500, 510), (110, tally(&[30, 10]), tally(&[120, 280])));

        // The present that finishes an interval is not part of the next one, but the next gap starts at it.
        let due = 110 + 10 * frequency().get();
        assert_eq!(end(4, due - 1, due), (due, tally(&[]), tally(&[])));
        assert_eq!(end(5, due + 1, due + 7), (due, tally(&[6]), tally(&[7])));
    }

    #[test]
    fn rungs_that_follow_window() {
        for rung in [Rung::Dxgi, Rung::D3d9(Chain::FlipEx), Rung::D3d9(Chain::Blit)] {
            assert!(rung.follows_window(), "{rung:?}");
        }
        for rung in [Rung::D3d9(Chain::Exclusive), Rung::D3d9(Chain::Original)] {
            assert!(!rung.follows_window(), "{rung:?}");
        }
    }

    #[test]
    fn blit_with_and_without_scale_pass() {
        const SWAP: Size = Size { w: 160, h: 108 };

        let hwnd = game_window(SWAP);
        let dev = device(&direct3d(), hwnd, hwnd, SWAP);
        let source = pattern(PICTURE);
        let rt = owned_target(&dev, PICTURE, D3DFMT_X8R8G8B8, &source);
        let pass = ScalePass::new(&dev, &rt).unwrap();
        let mut owned = Owned { rt: rt.clone(), ds: None, pass: Some(pass) };
        let p = placed(SWAP, Scaling::Fit);
        assert_eq!(p.blit.x, 8);
        assert_eq!(p.filter, Filter::Magnify);

        let bb = unsafe { dev.GetBackBuffer(0, 0, D3DBACKBUFFER_TYPE_MONO) }.unwrap();

        // The back buffer starts out white to check that the bars are cleared.
        let blitted = |owned: &mut _| {
            unsafe { dev.ColorFill(&bb, null(), 0xffff_ffff) }.unwrap();
            unsafe { blit(&dev, owned, &p) }.unwrap();
            read_target(&dev, &bb, SWAP)
        };

        let drawn = blitted(&mut owned);
        let (gap, x, y) = worst(&drawn, &source, &p);
        assert!(gap <= tolerance(Filter::Magnify), "off by {gap} at {x},{y}");

        let stretched = back_buffer(&dev, SWAP);
        let (left, top, right, bottom) = p.blit.edges();
        let rect = RECT { left, top, right, bottom };
        unsafe { dev.StretchRect(&rt, null(), &stretched, &raw const rect, D3DTEXF_LINEAR) }.unwrap();
        let stretched = read_target(&dev, &stretched, SWAP);

        DRAWS.set(true);
        assert_eq!(blitted(&mut owned), stretched, "failed draw");
        assert!(owned.pass.is_none());

        DRAWS.set(false);
        assert_eq!(blitted(&mut owned), stretched, "no pass");

        unsafe { DestroyWindow(hwnd) };
    }
}
