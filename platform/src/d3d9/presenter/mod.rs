//! The DXGI presenter. If the system supports it, frames of windowed and borderless devices go through a DXGI flip-model swap chain
//! presented with tearing instead of Direct3D 9's own swap chain. This excludes Wine, whose Direct3D 9 cannot share surfaces
//! and whose presents do not block. If the presenter fails later, then the device uses Direct3D 9's own swap chain.
//!
//! Direct3D 9Ex's flip model cannot tear. If Windows scans its swap chain out directly (as on some setups for a window
//! covering the monitor), then a present blocks while another frame is held for the next refresh.
//! This limits the game to the display's rate, and frames appear 1 to 2 refreshes after their present.
//! DXGI with tearing fixes this while also taking the same time as Direct3D 9's flip model when it doesn't block.
//!
//! The game keeps its Direct3D 9Ex device and its lockable owned target. Behind them:
//!
//! - Direct3D 9's swap chain is a dummy on a hidden window that is never presented to. See [`dummy_window`].
//! - Each frame is copied into one of two framebuffer-sized textures shared with Direct3D 11. See [`bridge`].
//! - Direct3D 11 draws the texture into the DXGI swap chain's back buffer and presents it. See [`scaler`].
//!
//! Direct3D 11 can only read a texture once Direct3D 9 has drawn the frame. Waiting for this in the present would add
//! the GPU's time to every tick. Instead, a present only sends its frame. The frame is in flight until Direct3D 9 is done with it
//! and it is shown. The pacer checks for this at every pacing point and while it waits for the next tick.
//! At most one frame is in flight, so the next present with a frame to send waits for Direct3D 9 if needed.
//!
//! - If the GPU keeps up, then frames appear as early as if the present had waited.
//! - If not, then ticks overlap the GPU's work on the previous frame, so the game only slows down if the GPU alone cannot keep the rate.
//! - A frame not drawn by the end of its tick's wait is shown at the next check. The previous frame stays on the screen
//!   during a long tick (e.g. a stage load).
//!
//! Direct3D 11 can fall behind even if the GPU keeps up, since its drawing waits for the system to release a buffer of the swap chain.
//! The game never waits for this. A frame is only shown once Direct3D 11 is done reading the last one, so little is ever queued.
//! If that takes until the next present, then the frame in flight is skipped in favor of the present's newer frame.

mod bridge;
mod dummy_window;
mod query;
mod scaler;

pub(super) use dummy_window::DummyWindow;

use bridge::Bridge;
use scaler::{Gpu, Scaler, System};

use super::failure::Failure;
use super::state::{EndedPresent, ShownFrame};
use crate::clock::now;
use crate::d3d9::device_window::DeviceWindow;
use crate::system::wine_version;
use neopatch_policy::display::{NonEmptySize, Presentation, Size};
use std::mem::swap;
use tracing::info;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D9::{D3DFORMAT, IDirect3D9Ex, IDirect3DDevice9Ex, IDirect3DSurface9};
use windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC;

/// The `kind` of the warning for a presenter that could not be created or kept.
pub(super) const PRESENTER_FAILED: &str = "presenter_failed";

/// What is needed to create a presenter for a device that does not exist yet.
pub(super) struct Prospect {
    system: System,
    /// The game's window, which the swap chain is created on.
    hwnd: HWND,
}

impl Prospect {
    /// Finds what is needed to create a presenter for a windowed device. Returns `None` and logs the reason if the device cannot have one.
    pub(super) fn find(d3d: &IDirect3D9Ex, ordinal: u32, window: DeviceWindow) -> Option<Self> {
        (|| {
            if wine_version().is_some() && !as_on_windows() {
                // Wine's Direct3D 9 cannot share surfaces, and its presents do not wait for a display.
                return Err(Failure::without_call("wine"));
            }
            let hwnd = window_for(window)?;
            let system = System::find(d3d, ordinal)?;
            Ok(Self { system, hwnd })
        })()
        .inspect_err(|failure| {
            info!(
                kind = "presenter_unused",
                stage = failure.stage,
                hr = failure.shown_hr()
            );
        })
        .ok()
    }
}

/// Whether a test has Wine treated as Windows. Always `false` outside of tests.
fn as_on_windows() -> bool {
    cfg_select! {
        test => test_level::at_least(test_level::AS_ON_WINDOWS),
        _ => false,
    }
}

/// The window for a presenter's swap chain. This is `window` if it is the game's window and belongs to the calling thread.
fn window_for(window: DeviceWindow) -> Result<HWND, Failure> {
    match window.on_owner_thread() {
        None => Err(Failure::without_call("window")),
        // DXGI calls could wait for the other thread's message loop, which may be waiting for the render thread.
        Some(false) => Err(Failure::without_call("window_thread")),
        Some(true) => Ok(HWND(window.hwnd())),
    }
}

/// A device's presenter.
// Fields are dropped in declaration order. The swap chain is dropped first, which frees the window for the Direct3D 9 side
// before anything on that side is dropped.
pub(super) struct Presenter {
    scaler: Scaler,
    /// Holds the frame in flight or takes the next one. Only Direct3D 9 uses this bridge.
    next: Bridge,
    /// Holds the last shown frame, if any. Only Direct3D 11 uses this bridge, and it may still be reading the frame.
    shown: Bridge,
    /// The window that the swap chain is on.
    hwnd: HWND,
    /// The frame in flight. A presenter dropped with a frame in flight never shows it.
    in_flight: Option<InFlight>,
}

/// A frame in flight; i.e. its copy was sent to Direct3D 9, and it has not been shown.
struct InFlight {
    frame: ShownFrame,
    /// Whether Direct3D 9 is done with the frame, which then only waits for Direct3D 11 to be done with the last one.
    drawn: bool,
}

/// The outcome of [`Presenter::land`].
pub(super) enum Landed {
    /// No frame is in flight.
    Nothing,
    /// Direct3D 9 is not done with the frame yet, or Direct3D 11 is not done with the last one.
    NotYet,
    /// Direct3D 11 was ready for the frame, so it drew the frame into the swap chain's back buffer and the swap chain was presented.
    Shown(EndedPresent),
}

impl Presenter {
    /// Creates a presenter for `dev`, whose own swap chain is already the dummy. The DXGI swap chain is created with `size`.
    /// The shared textures are for a framebuffer of `fb` and use `format`.
    pub(super) fn build(
        prospect: &Prospect,
        dev: &IDirect3DDevice9Ex,
        size: NonEmptySize,
        fb: Size,
        format: D3DFORMAT,
    ) -> Result<Self, Failure> {
        let gpu = Gpu::new(&prospect.system)?;
        let [next, shown] = link(dev, &gpu, fb, format)?;
        let mut opened = D3D11_TEXTURE2D_DESC::default();
        unsafe { next.picture.texture().GetDesc(&raw mut opened) };
        let feature_level = unsafe { gpu.device().GetFeatureLevel() };
        let scaler = Scaler::new(gpu, prospect.hwnd, size)?;
        info!(
            kind = "presenter",
            swap_chain = %size,
            feature_level = format_args!("{:#x}", feature_level.0),
            shared = %fb,
            shared_format = format.0,
            opened_format = opened.Format.0,
            opened_bind = format_args!("{:#x}", opened.BindFlags),
        );
        Ok(Self {
            scaler,
            next,
            shown,
            hwnd: prospect.hwnd,
            in_flight: None,
        })
    }

    /// The window that the swap chain is on.
    #[cfg(test)]
    pub(super) const fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Whether the presenter can be kept when the game resets the device, whose window is then `window`.
    /// This is the case if [`window_for`] still picks the window that the swap chain is on.
    pub(super) fn stays_on(&self, window: DeviceWindow) -> bool {
        window_for(window).is_ok_and(|hwnd| hwnd == self.hwnd)
    }

    /// The swap chain's size.
    pub(super) const fn size(&self) -> NonEmptySize {
        self.scaler.size()
    }

    /// Sends the frame in `rt`, the game's target on `dev`, to the GPU without waiting for it to be drawn.
    /// The frame, whose record is `frame`, is then in flight until it is shown (see [`Self::land`]), replaced by the next one, or given up.
    ///
    /// Returns the frame that this one replaced, which is never shown. Returns `Ok(None)` if no frame was in flight.
    /// Returns an error if the copy failed, which means that the presenter has failed.
    ///
    /// # Panics
    ///
    /// Panics if there is a frame in flight that was not found to be drawn.
    pub(super) fn send(
        &mut self,
        dev: &IDirect3DDevice9Ex,
        rt: &IDirect3DSurface9,
        frame: ShownFrame,
    ) -> Result<Option<ShownFrame>, Failure> {
        assert!(
            self.in_flight.as_ref().is_none_or(|f| f.drawn),
            "the frame in flight was not waited for"
        );
        Failure::at("copy", self.next.target.copy(dev, rt))?;
        let replaced = self.in_flight.replace(InFlight { frame, drawn: false });
        Ok(replaced.map(|f| f.frame))
    }

    /// Waits until Direct3D 9 is done with the frame in flight. Returns the number of clock ticks spent waiting,
    /// or `Ok(None)` if there was nothing to wait for. Returns an error if the device failed, which means that the presenter has failed.
    pub(super) fn wait_drawn(&mut self) -> Result<Option<i64>, Failure> {
        let Some(in_flight) = self.in_flight.as_mut().filter(|f| !f.drawn) else {
            return Ok(None);
        };
        let waited = Failure::at("query_9", self.next.target.wait())?;
        in_flight.drawn = true;
        Ok(waited)
    }

    /// Shows the frame in flight if Direct3D 9 is done with it and Direct3D 11 is done with the last one. If so,
    /// then Direct3D 11 draws it into the back buffer according to `presentation`, and the swap chain is presented. This does not wait.
    ///
    /// Checking on Direct3D 9 flushes it. Once the game has drawn its next frame, [`Self::wait_drawn`] must come first to avoid this.
    ///
    /// Returns an error if a device failed, which means that the presenter has failed. A failed present means the same,
    /// but it is returned in [`Landed::Shown`] since its frame still counts as shown.
    pub(super) fn land(&mut self, presentation: &Presentation) -> Result<Landed, Failure> {
        let Some(in_flight) = &mut self.in_flight else {
            return Ok(Landed::Nothing);
        };
        if !in_flight.drawn {
            in_flight.drawn = Failure::at("query_9", self.next.target.done())?;
        }
        if !(in_flight.drawn && Failure::at("query_11", self.scaler.read_done())?) {
            return Ok(Landed::NotYet);
        }
        let frame = in_flight.frame;
        self.in_flight = None;
        // Both devices are done with their bridge, so they trade them.
        swap(&mut self.next, &mut self.shown);
        self.scaler.draw(&self.shown.picture, presentation);
        let began = now();
        let code = self.scaler.present();
        Ok(Landed::Shown(EndedPresent { frame, code, began, ended: now() }))
    }

    /// Gives up the frame in flight, if any. It is never shown.
    pub(super) const fn give_up(&mut self) {
        self.in_flight = None;
    }

    /// The number of the frame in flight.
    #[cfg(test)]
    pub(super) fn in_flight(&self) -> Option<u64> {
        self.in_flight.as_ref().map(|f| f.frame.number)
    }

    /// Waits until Direct3D 11 is done reading the last shown frame.
    #[cfg(test)]
    pub(super) fn wait_read(&self) {
        self.scaler.wait_read();
    }

    /// The surfaces that Direct3D 9 copies frames into: the one for the frame in flight or the next one, then the last shown frame's.
    #[cfg(test)]
    pub(super) fn surfaces(&self) -> [&IDirect3DSurface9; 2] {
        [self.next.target.surface(), self.shown.target.surface()]
    }

    /// Resizes the swap chain to `size`, the window's new client area. If this fails, then the presenter can only be dropped.
    pub(super) fn resize(&mut self, size: NonEmptySize) -> Result<(), Failure> {
        Failure::at("resize_buffers", self.scaler.resize(size))
    }

    /// Recreates the bridges if a reset by the game changed the framebuffer's size (`fb`) or the shared format (`format`).
    pub(super) fn relink(&mut self, dev: &IDirect3DDevice9Ex, fb: Size, format: D3DFORMAT) -> Result<(), Failure> {
        if self.next.target.matches(fb, format) {
            return Ok(());
        }
        [self.next, self.shown] = link(dev, self.scaler.gpu(), fb, format)?;
        info!(kind = "presenter_relinked", shared = %fb, shared_format = format.0);
        Ok(())
    }
}

/// Creates the two bridges of a presenter. See [`Bridge::new`].
fn link(dev: &IDirect3DDevice9Ex, gpu: &Gpu, fb: Size, format: D3DFORMAT) -> Result<[Bridge; 2], Failure> {
    let bridge = || Bridge::new(dev, gpu, fb, format);
    Ok([bridge()?, bridge()?])
}

/// How far tests take a presenter under Wine, whose Direct3D 9 cannot share surfaces. A test sets the level before it creates a device.
#[cfg(test)]
pub(super) mod test_level {
    use std::sync::atomic::{AtomicU8, Ordering};

    static LEVEL: AtomicU8 = AtomicU8::new(AS_SHIPPED);

    /// Wine is detected, so no presenter is tried.
    pub(in crate::d3d9) const AS_SHIPPED: u8 = 0;
    /// A presenter is tried as on Windows, but the bridge fails because Wine does not provide a shared handle.
    pub(in crate::d3d9) const AS_ON_WINDOWS: u8 = 1;
    /// Like [`AS_ON_WINDOWS`], but if nothing is shared, then Direct3D 11 draws a picture of its own instead of the game's.
    /// Everything except for the sharing runs as on Windows.
    pub(in crate::d3d9) const UNLINKED: u8 = 2;

    pub(in crate::d3d9) fn set(level: u8) {
        LEVEL.store(level, Ordering::Relaxed);
    }

    pub(super) fn at_least(level: u8) -> bool {
        LEVEL.load(Ordering::Relaxed) >= level
    }
}

/// Answers and failures that a test injects into a presenter.
#[cfg(test)]
pub(super) mod test_hooks {
    use crate::d3d9::failure::D3DERR_DEVICELOST;
    use crate::d3d9::test_support::Refusal;
    use windows::Win32::Foundation::S_FALSE;
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_INVALID_CALL;
    use windows::core::HRESULT;

    /// Refuses presents of a presenter's swap chain.
    pub(in crate::d3d9) static PRESENTS: Refusal = Refusal::new(DXGI_ERROR_INVALID_CALL);
    /// Refuses copies of frames into a shared texture.
    pub(in crate::d3d9) static COPIES: Refusal = Refusal::new(D3DERR_DEVICELOST);
    /// Refuses resizes of a presenter's swap chain.
    pub(in crate::d3d9) static RESIZES: Refusal = Refusal::new(DXGI_ERROR_INVALID_CALL);
    /// Makes Direct3D 9 answer queries as documented for a lost device:
    /// `D3DERR_DEVICELOST` if the query flushes, and `S_FALSE` (not done) otherwise.
    pub(in crate::d3d9) static QUERIES: Refusal = Refusal::new(D3DERR_DEVICELOST);

    /// Makes Direct3D 9 answer that it is not done with the last copy.
    pub(in crate::d3d9) static DRAWING: Refusal = Refusal::new(S_FALSE);
    /// Makes Direct3D 11 answer that it is not done reading the last frame.
    pub(in crate::d3d9) static READS: Refusal = Refusal::new(S_FALSE);

    /// The answer to a Direct3D 9 query. Returns `None` if the device should answer by itself.
    pub(super) fn answer_of_direct3d_9(flush: bool) -> Option<HRESULT> {
        if let Err(not_yet) = DRAWING.check() {
            return Some(not_yet);
        }
        let lost = QUERIES.check().err()?;
        Some(if flush { lost } else { S_FALSE })
    }
}

#[cfg(test)]
mod tests;
