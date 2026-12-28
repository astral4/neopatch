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
//! - Each frame is copied into a framebuffer-sized texture shared with Direct3D 11. See [`bridge`].
//! - Direct3D 11 draws the texture into the DXGI swap chain's back buffer and presents it. See [`scaler`].
//!
//! Direct3D 11 can only read the texture once Direct3D 9 has drawn the frame. Waiting for this in the present would add
//! the GPU's time to every tick. Instead, a present only sends its frame. The frame is in flight until Direct3D 9 is done with it
//! and it is shown. The pacer checks for this at every pacing point and while it waits for the next tick.
//! The next present with a frame to send waits for whatever is left.
//!
//! - If the GPU keeps up, then frames appear as early as if the present had waited.
//! - If not, then ticks overlap the GPU's work on the previous frame, so the game only slows down if the GPU alone cannot keep the rate.
//! - A frame not drawn by the end of its tick's wait is shown at the next check. The previous frame stays on the screen
//!   during a long tick (e.g. a stage load).
//!
//! There is one shared texture, so at most one frame is in flight. The game draws the next frame into its render target in the meantime.
//! Only the copy needs the texture to be free, so it waits for Direct3D 11 to finish reading the last frame.

mod bridge;
mod dummy_window;
mod scaler;

pub(super) use dummy_window::DummyWindow;

use super::failure::Failure;
use super::state::ShownFrame;
use crate::clock::now;
use crate::d3d9::device_window::DeviceWindow;
use crate::system::wine_version;
use bridge::{Picture, Target9};
use neopatch_policy::display::{NonEmptySize, Presentation, Size};
use scaler::{Gpu, Scaler, System};
use tracing::info;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D9::{D3DFORMAT, IDirect3D9Ex, IDirect3DDevice9Ex, IDirect3DSurface9};
use windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC;
use windows::core::HRESULT;

#[cfg(test)]
use crate::d3d9::test_support::pattern;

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
// Fields are dropped in declaration order. Everything on the Direct3D 11 side is dropped first,
// which frees the window for the Direct3D 9 side before everything on the Direct3D 9 side is dropped.
pub(super) struct Presenter {
    scaler: Scaler,
    target: Target9,
    /// The window that the swap chain is on.
    hwnd: HWND,
    turn: Turn,
}

/// Which device may use the shared texture. Direct3D 9 only writes the texture while it is free,
/// and Direct3D 11 only reads it once Direct3D 9 is done writing. A presenter dropped with a frame in flight never shows it.
enum Turn {
    /// Nothing is pending on the texture, so a frame can be sent.
    Free,
    /// This frame is in flight; i.e. its copy was sent to Direct3D 9, which may not be done yet.
    Flight(ShownFrame),
    /// Direct3D 11 may still be reading the last frame. The next frame's copy waits for this.
    Read,
}

/// The outcome of [`Presenter::land`].
pub(super) enum Landed {
    /// No frame is in flight.
    Nothing,
    /// Direct3D 9 is not done with the frame yet.
    NotYet,
    /// Direct3D 9 was done with the frame, so Direct3D 11 drew it into the swap chain's back buffer and the swap chain was presented.
    Shown {
        /// The frame's record.
        frame: ShownFrame,
        /// The result of the present call. An error means that the presenter has failed.
        code: HRESULT,
        /// The clock time when the present call started.
        began: i64,
        /// The clock time when the present call returned.
        ended: i64,
    },
}

impl Presenter {
    /// Creates a presenter for `dev`, whose own swap chain is already the dummy. The DXGI swap chain is created with `size`.
    /// The shared texture is for a framebuffer of `fb` and uses `format`.
    pub(super) fn build(
        prospect: &Prospect,
        dev: &IDirect3DDevice9Ex,
        size: NonEmptySize,
        fb: Size,
        format: D3DFORMAT,
    ) -> Result<Self, Failure> {
        let gpu = Gpu::new(&prospect.system)?;
        let (target, picture) = link(dev, &gpu, fb, format)?;
        let mut opened = D3D11_TEXTURE2D_DESC::default();
        unsafe { picture.texture().GetDesc(&raw mut opened) };
        let feature_level = unsafe { gpu.device().GetFeatureLevel() };
        let scaler = Scaler::new(gpu, prospect.hwnd, size, picture)?;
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
            target,
            hwnd: prospect.hwnd,
            turn: Turn::Free,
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
    /// The frame is then in flight until it is shown (see [`Self::land`]) or given up. The previous frame must no longer be in flight.
    /// `frame` creates the frame's record from the number of clock ticks spent waiting for Direct3D 11's read of the previous frame.
    ///
    /// Returns an error if the wait or the copy failed, which means that the presenter has failed.
    pub(super) fn send(
        &mut self,
        dev: &IDirect3DDevice9Ex,
        rt: &IDirect3DSurface9,
        frame: impl FnOnce(i64) -> ShownFrame,
    ) -> Result<(), Failure> {
        debug_assert!(!matches!(self.turn, Turn::Flight(_)), "one frame in flight at most");
        let began = now();
        // This comes before the copy, which sends this frame's drawing to the GPU and would queue it ahead of the read.
        if matches!(self.turn, Turn::Read) {
            Failure::at("wait_11", self.scaler.wait_read())?;
            self.turn = Turn::Free;
        }
        let waited = now() - began;
        Failure::at("copy", self.target.copy(dev, rt))?;
        self.turn = Turn::Flight(frame(waited));
        Ok(())
    }

    /// Checks once whether Direct3D 9 is done with the frame in flight, or waits until it is if `wait` is set.
    /// If it is done, then Direct3D 11 draws the frame into the back buffer according to `presentation`, and the swap chain is presented.
    ///
    /// Returns an error if the wait failed, which means that the presenter has failed and the frame is no longer in flight.
    /// A failed present means the same, but it is returned in [`Landed::Shown`] since its frame still counts as shown.
    pub(super) fn land(&mut self, presentation: &Presentation, wait: bool) -> Result<Landed, Failure> {
        let Turn::Flight(frame) = self.turn else {
            return Ok(Landed::Nothing);
        };
        let done = if wait {
            self.target.wait().map(|()| true)
        } else {
            self.target.done()
        };
        if matches!(done, Ok(false)) {
            return Ok(Landed::NotYet);
        }
        self.turn = Turn::Free;
        Failure::at("wait_9", done)?;
        self.scaler.draw(presentation);
        self.scaler.mark_read();
        self.turn = Turn::Read;
        let began = now();
        let code = self.scaler.present();
        Ok(Landed::Shown { frame, code, began, ended: now() })
    }

    /// Gives up the frame in flight, if any. It is never shown. The texture becomes free since Direct3D 11 was not told to read it.
    pub(super) fn give_up(&mut self) {
        if matches!(self.turn, Turn::Flight(_)) {
            self.turn = Turn::Free;
        }
    }

    /// The frame in flight.
    #[cfg(test)]
    pub(super) const fn in_flight(&self) -> Option<ShownFrame> {
        match self.turn {
            Turn::Flight(frame) => Some(frame),
            Turn::Free | Turn::Read => None,
        }
    }

    /// Resizes the swap chain to `size`, the window's new client area. If this fails, then the presenter can only be dropped.
    pub(super) fn resize(&mut self, size: NonEmptySize) -> Result<(), Failure> {
        Failure::at("resize_buffers", self.scaler.resize(size))
    }

    /// Recreates the bridge if a reset by the game changed the framebuffer's size (`fb`) or the shared format (`format`).
    pub(super) fn relink(&mut self, dev: &IDirect3DDevice9Ex, fb: Size, format: D3DFORMAT) -> Result<(), Failure> {
        if self.target.matches(fb, format) {
            return Ok(());
        }
        let (target, picture) = link(dev, self.scaler.gpu(), fb, format)?;
        // As when dropping the presenter, Direct3D 11's view of the old texture is destroyed before Direct3D 9's texture.
        self.scaler.replace_picture(picture);
        self.target = target;
        info!(kind = "presenter_relinked", shared = %fb, shared_format = format.0);
        Ok(())
    }
}

/// Creates the bridge between `dev` and `gpu`'s device for a framebuffer of `fb`.
/// Direct3D 9 shares a texture in `format`, and Direct3D 11 opens it.
fn link(dev: &IDirect3DDevice9Ex, gpu: &Gpu, fb: Size, format: D3DFORMAT) -> Result<(Target9, Picture), Failure> {
    let (target, shared) = Target9::create(dev, fb, format)?;
    let Some(shared) = shared else {
        #[cfg(test)]
        if test_level::at_least(test_level::UNLINKED) {
            return Ok((target, Picture::own(gpu.device(), fb, &pattern(fb))?));
        }
        // Direct3D 9 created the texture but did not share it. This happens under Wine.
        return Err(Failure::without_call("shared_handle"));
    };
    // If this fails, then Direct3D 11's end is already destroyed when `target` is dropped.
    let picture = gpu.open(shared)?;
    Ok((target, picture))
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

/// Failures that a test injects into a presenter.
#[cfg(test)]
pub(super) mod test_hooks {
    use crate::d3d9::failure::D3DERR_DEVICELOST;
    use crate::d3d9::test_support::Refusal;
    use windows::Win32::Foundation::S_FALSE;
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_INVALID_CALL;
    use windows::core::HRESULT;

    /// Refuses presents of a presenter's swap chain.
    pub(in crate::d3d9) static PRESENTS: Refusal = Refusal::new(DXGI_ERROR_INVALID_CALL);
    /// Refuses resizes of a presenter's swap chain.
    pub(in crate::d3d9) static RESIZES: Refusal = Refusal::new(DXGI_ERROR_INVALID_CALL);
    /// Makes Direct3D 9 answer queries as documented for a lost device:
    /// `D3DERR_DEVICELOST` if the query flushes, and `S_FALSE` (not done) otherwise.
    pub(in crate::d3d9) static QUERIES: Refusal = Refusal::new(D3DERR_DEVICELOST);

    /// The answer to a Direct3D 9 query. Returns `None` if the device should answer by itself.
    pub(super) fn answer_of_direct3d_9(flush: bool) -> Option<HRESULT> {
        let lost = QUERIES.check().err()?;
        Some(if flush { lost } else { S_FALSE })
    }
}

#[cfg(test)]
mod tests;
