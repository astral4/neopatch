//! The attempt ladder for a planned creation or reset.
//!
//! The rungs are DXGI (if a presenter can be tried), then the planned Direct3D 9 swap chains, then the game's own request.
//! The first accepted rung is used. Besides Direct3D 9 accepting the parameters, the DXGI rung requires a working presenter,
//! and every rung except the game's own request requires the owned targets.

use super::formats::swap_chain_format;
use crate::d3d9::failure::{D3DERR_DEVICEHUNG, D3DERR_DEVICELOST, D3DERR_DEVICEREMOVED};
use crate::d3d9::presenter::DummyWindow;
use crate::d3d9::state::{Chain, Rung};
use crate::{Hex, log_at};
use neopatch_policy::display::NonEmptySize;
use std::cmp::max;
use std::iter::chain;
use std::num::NonZero;
use tracing::warn;
use windows::Win32::Foundation::{E_UNEXPECTED, HWND, S_OK};
use windows::Win32::Graphics::Direct3D9::{
    D3DMULTISAMPLE_NONE, D3DPRESENT_INTERVAL_IMMEDIATE, D3DPRESENT_PARAMETERS, D3DPRESENTFLAG_DISCARD_DEPTHSTENCIL,
    D3DPRESENTFLAG_LOCKABLE_BACKBUFFER, D3DSWAPEFFECT_DISCARD, D3DSWAPEFFECT_FLIPEX,
};
use windows::core::HRESULT;

/// The current display mode of an adapter.
#[derive(Clone, Copy)]
pub(super) struct DesktopMode {
    pub(super) size: NonEmptySize,
    /// The real refresh rate. Some drivers report 0 or 1, but those values are never stored here.
    pub(super) hz: NonZero<u32>,
}

/// Where a planned swap chain shows its frames.
#[derive(Clone, Copy)]
pub(super) enum Swap {
    /// In a window. The swap chain has this size.
    Window(NonEmptySize),
    /// On the display in exclusive fullscreen. The swap chain has the display's mode.
    Display(DesktopMode),
}

impl Swap {
    /// The size of the swap chain.
    pub(super) const fn size(self) -> NonEmptySize {
        match self {
            Self::Window(size) => size,
            Self::Display(mode) => mode.size,
        }
    }
}

/// An attempt to create or reset a device on a rung.
pub(super) struct Attempt {
    pub(super) rung: Rung,
    /// The parameters to pass to Direct3D.
    pub(super) pp: D3DPRESENT_PARAMETERS,
}

impl Chain {
    /// The Direct3D 9 swap chains to try for `swap`, in order.
    /// `flipped` indicates that a device has shown a frame through a flip-model swap chain on its window.
    const fn ladder(swap: Swap, flipped: bool) -> &'static [Self] {
        match (swap, flipped) {
            (Swap::Display(_), _) => &[Self::Exclusive, Self::Original],
            (Swap::Window(_), false) => &[Self::FlipEx, Self::Blit, Self::Original],
            // If `flipped`, then Windows doesn't show anything presented by a copying swap chain.
            // However, every call succeeds, so the device would be stuck on its last frame without any error.
            (Swap::Window(_), true) => &[Self::FlipEx],
        }
    }
}

impl Rung {
    /// The parameters for `swap` on this rung, based on the ones `requested` by the game.
    /// Every rung presents immediately so that only the pacer decides when a frame is shown.
    ///
    /// `window` is the window that Direct3D presents into. A null device window is documented to mean the focus window,
    /// but it's unconfirmed on Windows whether a reset then moves the swap chain there from another window (e.g. the hidden one).
    ///
    /// On the DXGI rung, these are the parameters for Direct3D 9's dummy swap chain, so `swap` and `window` are the hidden window's.
    pub(super) fn params(self, requested: &D3DPRESENT_PARAMETERS, swap: Swap, window: HWND) -> D3DPRESENT_PARAMETERS {
        let mut pp = *requested;
        pp.PresentationInterval = D3DPRESENT_INTERVAL_IMMEDIATE.cast_unsigned();
        pp.hDeviceWindow = window;
        let (size, hz, fullscreen) = match swap {
            Swap::Window(size) => (size.get(), 0, false),
            Swap::Display(mode) => (mode.size.get(), mode.hz.get(), true),
        };
        let (swap_effect, back_buffers) = match self {
            Self::Dxgi => (D3DSWAPEFFECT_DISCARD, 1),
            // Flip model requires at least two back buffers.
            Self::D3d9(Chain::FlipEx) => (D3DSWAPEFFECT_FLIPEX, 2),
            Self::D3d9(Chain::Blit | Chain::Exclusive) => (D3DSWAPEFFECT_DISCARD, max(requested.BackBufferCount, 1)),
            Self::D3d9(Chain::Original) => {
                pp.BackBufferFormat = swap_chain_format(requested.BackBufferFormat, !requested.Windowed.as_bool());
                return pp;
            }
        };
        pp.BackBufferWidth = size.w;
        pp.BackBufferHeight = size.h;
        // The DXGI rung also uses this format to share frames with Direct3D 11.
        pp.BackBufferFormat = swap_chain_format(requested.BackBufferFormat, fullscreen);
        pp.Windowed = (!fullscreen).into();
        // These belong to the owned targets. Flip model refuses a lockable back buffer,
        // and the swap chain has no automatic depth buffer to discard.
        pp.Flags &= !(D3DPRESENTFLAG_LOCKABLE_BACKBUFFER | D3DPRESENTFLAG_DISCARD_DEPTHSTENCIL);
        pp.MultiSampleType = D3DMULTISAMPLE_NONE;
        pp.MultiSampleQuality = 0;
        pp.EnableAutoDepthStencil = false.into();
        pp.FullScreen_RefreshRateInHz = hz;
        pp.SwapEffect = swap_effect;
        pp.BackBufferCount = back_buffers;
        pp
    }
}

/// The attempt ladder for `swap`, which Direct3D presents into `window`. If a presenter can be tried,
/// then `hidden` is the hidden window that Direct3D 9 presents into on the DXGI rung; it must be `None` in exclusive fullscreen.
/// `flipped` indicates whether the device has shown a frame through flip model on its window.
pub(super) fn attempts(
    requested: &D3DPRESENT_PARAMETERS,
    swap: Swap,
    window: HWND,
    hidden: Option<HWND>,
    flipped: bool,
) -> Vec<Attempt> {
    let dxgi = hidden.map(|hidden| (Rung::Dxgi, Swap::Window(DummyWindow::SIZE), hidden));
    let d3d9 = Chain::ladder(swap, flipped)
        .iter()
        .map(|&chain| (Rung::D3d9(chain), swap, window));
    chain(dxgi, d3d9)
        .map(|(rung, swap, window)| Attempt { rung, pp: rung.params(requested, swap, window) })
        .collect()
}

/// Tries each attempt using `call`. Returns the first success, or the last error if every attempt fails.
/// Returns immediately if a device-state error is encountered.
pub(super) fn run_ladder<T>(
    kind: &'static str,
    ladder: Vec<Attempt>,
    mut call: impl FnMut(&mut Attempt) -> Result<T, HRESULT>,
) -> Result<(T, Attempt), HRESULT> {
    let mut last = E_UNEXPECTED;
    for mut attempt in ladder {
        let result = call(&mut attempt);
        let code = result.as_ref().err().copied().unwrap_or(S_OK);
        log_present_params(kind, attempt.rung.label(), &attempt.pp, code);
        match result {
            Ok(value) => return Ok((value, attempt)),
            Err(hr) if is_transient_device_error(hr) => {
                warn!(
                    kind = "device_ladder_aborted",
                    attempts = kind,
                    hr = %Hex(hr.0)
                );
                return Err(hr);
            }
            Err(hr) => last = hr,
        }
    }
    warn!(
        kind = "device_ladder_exhausted",
        attempts = kind,
        hr = %Hex(last.0)
    );
    Err(last)
}

/// Whether `hr` is about the state of the device rather than the parameters.
/// Another attempt would only repeat the mode switch and hide the error.
fn is_transient_device_error(hr: HRESULT) -> bool {
    matches!(hr, D3DERR_DEVICELOST | D3DERR_DEVICEREMOVED | D3DERR_DEVICEHUNG)
}

/// Logs the parameters and result of an attempt as `kind`.
pub(super) fn log_present_params(kind: &'static str, label: &str, pp: &D3DPRESENT_PARAMETERS, hr: HRESULT) {
    log_at!(hr.is_ok() => info / warn,
        kind = kind,
        attempt = label,
        hr = %Hex(hr.0),
        windowed = pp.Windowed.as_bool(),
        size = format_args!("{}x{}", pp.BackBufferWidth, pp.BackBufferHeight),
        format = pp.BackBufferFormat.0,
        swap_effect = pp.SwapEffect.0,
        back_buffers = pp.BackBufferCount,
        interval = format_args!("{:#x}", pp.PresentationInterval),
        refresh_hz = pp.FullScreen_RefreshRateInHz,
        flags = format_args!("{:#x}", pp.Flags),
    );
}

#[cfg(test)]
mod tests {
    use super::{Attempt, Chain, DesktopMode, Rung, Swap, attempts, run_ladder};
    use crate::d3d9::failure::{D3DERR_DEVICELOST, D3DERR_INVALIDCALL, D3DERR_NOTAVAILABLE};
    use crate::d3d9::overrides::params::back_buffer_size;
    use crate::d3d9::presenter::DummyWindow;
    use neopatch_policy::display::{NonEmptySize, Size};
    use std::iter::zip;
    use std::num::NonZero;
    use std::ptr::without_provenance_mut;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Direct3D9::{
        D3DFMT_A8R8G8B8 as A8, D3DFMT_D24S8, D3DFMT_R5G6B5 as R565, D3DFMT_X8R8G8B8 as X8, D3DFORMAT,
        D3DMULTISAMPLE_2_SAMPLES, D3DMULTISAMPLE_NONE, D3DPRESENT_INTERVAL_IMMEDIATE, D3DPRESENT_INTERVAL_ONE,
        D3DPRESENT_PARAMETERS, D3DPRESENTFLAG_DISCARD_DEPTHSTENCIL, D3DPRESENTFLAG_LOCKABLE_BACKBUFFER,
        D3DSWAPEFFECT_COPY, D3DSWAPEFFECT_DISCARD, D3DSWAPEFFECT_FLIPEX,
    };

    const SIZE: NonEmptySize = NonEmptySize::new(Size { w: 1280, h: 960 }).unwrap();
    const HZ: NonZero<u32> = NonZero::new(144).unwrap();

    const WINDOWED: Swap = Swap::Window(SIZE);
    const DISPLAY: Swap = Swap::Display(DesktopMode { size: SIZE, hz: HZ });
    const WINDOW: HWND = HWND(without_provenance_mut(0x1234));
    const HIDDEN: HWND = HWND(without_provenance_mut(0x5678));

    const FLIPEX: Rung = Rung::D3d9(Chain::FlipEx);
    const BLIT: Rung = Rung::D3d9(Chain::Blit);
    const EXCLUSIVE: Rung = Rung::D3d9(Chain::Exclusive);
    const ORIGINAL: Rung = Rung::D3d9(Chain::Original);

    const IMMEDIATE: u32 = D3DPRESENT_INTERVAL_IMMEDIATE.cast_unsigned();
    const OWNED_FLAGS: u32 = D3DPRESENTFLAG_LOCKABLE_BACKBUFFER | D3DPRESENTFLAG_DISCARD_DEPTHSTENCIL;

    fn request(windowed: bool, format: D3DFORMAT) -> D3DPRESENT_PARAMETERS {
        D3DPRESENT_PARAMETERS {
            BackBufferWidth: 640,
            BackBufferHeight: 480,
            BackBufferFormat: format,
            BackBufferCount: 0,
            MultiSampleType: D3DMULTISAMPLE_2_SAMPLES,
            SwapEffect: D3DSWAPEFFECT_COPY,
            Windowed: windowed.into(),
            EnableAutoDepthStencil: true.into(),
            AutoDepthStencilFormat: D3DFMT_D24S8,
            Flags: D3DPRESENTFLAG_LOCKABLE_BACKBUFFER | D3DPRESENTFLAG_DISCARD_DEPTHSTENCIL,
            FullScreen_RefreshRateInHz: if windowed { 0 } else { 60 },
            PresentationInterval: D3DPRESENT_INTERVAL_ONE.cast_unsigned(),
            ..Default::default()
        }
    }

    fn rungs(ladder: &[Attempt]) -> Vec<Rung> {
        ladder.iter().map(|attempt| attempt.rung).collect()
    }

    #[test]
    fn ladder_results() {
        // The accepted rung (or error) and the number of attempts made.
        let run = |results: [_; _]| {
            let ladder = attempts(&request(true, X8), WINDOWED, WINDOW, None, false);
            let mut count = 0;
            let result = run_ladder("test", ladder, |_| {
                count += 1;
                results[count - 1]
            });
            (result.map(|((), attempt)| attempt.rung), count)
        };

        let refused = Err(D3DERR_INVALIDCALL);
        assert_eq!(run([Ok(()), Ok(()), Ok(())]), (Ok(FLIPEX), 1));
        assert_eq!(run([refused, Ok(()), Ok(())]), (Ok(BLIT), 2));
        assert_eq!(
            run([refused, Err(D3DERR_DEVICELOST), Ok(())]),
            (Err(D3DERR_DEVICELOST), 2)
        );
        assert_eq!(
            run([refused, refused, Err(D3DERR_NOTAVAILABLE)]),
            (Err(D3DERR_NOTAVAILABLE), 3)
        );
    }

    #[test]
    fn windowed_ladder() {
        let ladder = attempts(&request(false, R565), WINDOWED, WINDOW, None, false);
        assert_eq!(rungs(&ladder), [FLIPEX, BLIT, ORIGINAL]);

        let flip = &ladder[0].pp;
        let blit = &ladder[1].pp;
        let original = &ladder[2].pp;

        assert_eq!(flip.SwapEffect, D3DSWAPEFFECT_FLIPEX);
        assert_eq!(flip.BackBufferCount, 2);
        assert!(flip.Windowed.as_bool());
        assert_eq!(flip.FullScreen_RefreshRateInHz, 0);

        assert_eq!(blit.SwapEffect, D3DSWAPEFFECT_DISCARD);
        assert_eq!(blit.BackBufferCount, 1);

        for planned in [flip, blit] {
            assert_eq!(back_buffer_size(planned), SIZE);
            assert_eq!(planned.BackBufferFormat, X8);
            assert_eq!(planned.Flags & OWNED_FLAGS, 0);
            assert_eq!(planned.MultiSampleType, D3DMULTISAMPLE_NONE);
            assert!(!planned.EnableAutoDepthStencil.as_bool());
            assert_eq!(planned.PresentationInterval, IMMEDIATE);
        }

        assert_eq!(original.BackBufferWidth, 640);
        assert_eq!(original.BackBufferHeight, 480);
        assert!(original.EnableAutoDepthStencil.as_bool());
        assert!(!original.Windowed.as_bool());
        assert_eq!(original.SwapEffect, D3DSWAPEFFECT_COPY);
        assert_eq!(original.FullScreen_RefreshRateInHz, 60);
        assert_eq!(original.BackBufferFormat, X8);
        assert_eq!(original.PresentationInterval, IMMEDIATE);

        assert!(ladder.iter().all(|a| a.pp.hDeviceWindow == WINDOW));
    }

    #[test]
    fn dxgi_ladder() {
        let ladder = attempts(&request(false, A8), WINDOWED, WINDOW, Some(HIDDEN), false);
        assert_eq!(rungs(&ladder), [Rung::Dxgi, FLIPEX, BLIT, ORIGINAL]);

        let dummy = &ladder[0].pp;
        assert_eq!(dummy.hDeviceWindow, HIDDEN);
        assert_eq!(back_buffer_size(dummy), DummyWindow::SIZE);
        assert!(dummy.Windowed.as_bool());
        assert_eq!(dummy.SwapEffect, D3DSWAPEFFECT_DISCARD);
        assert_eq!(dummy.BackBufferCount, 1);
        assert_eq!(dummy.BackBufferFormat, A8);
        assert_eq!(dummy.Flags & OWNED_FLAGS, 0);
        assert_eq!(dummy.MultiSampleType, D3DMULTISAMPLE_NONE);
        assert!(!dummy.EnableAutoDepthStencil.as_bool());
        assert_eq!(dummy.FullScreen_RefreshRateInHz, 0);
        assert_eq!(dummy.PresentationInterval, IMMEDIATE);

        let without_dxgi = attempts(&request(false, A8), WINDOWED, WINDOW, None, false);
        for (with, without) in zip(&ladder[1..], &without_dxgi) {
            assert_eq!(with.rung, without.rung);
            assert_eq!(with.pp, without.pp);
        }

        let ladder = attempts(&request(true, R565), WINDOWED, WINDOW, Some(HIDDEN), false);
        assert_eq!(ladder[0].rung, Rung::Dxgi);
        assert_eq!(ladder[0].pp.BackBufferFormat, X8);
    }

    #[test]
    fn ladder_after_flip_model() {
        let rungs = |swap, hidden, flipped| rungs(&attempts(&request(true, A8), swap, WINDOW, hidden, flipped));
        assert_eq!(rungs(WINDOWED, Some(HIDDEN), true), [Rung::Dxgi, FLIPEX]);
        assert_eq!(rungs(WINDOWED, None, true), [FLIPEX]);
        assert_eq!(rungs(WINDOWED, None, false), [FLIPEX, BLIT, ORIGINAL]);
        assert_eq!(rungs(DISPLAY, None, true), [EXCLUSIVE, ORIGINAL]);
    }

    #[test]
    fn fullscreen_ladder() {
        let ladder = attempts(&request(true, A8), DISPLAY, WINDOW, None, false);
        assert_eq!(rungs(&ladder), [EXCLUSIVE, ORIGINAL]);
        assert!(ladder.iter().all(|a| a.pp.PresentationInterval == IMMEDIATE));
        assert!(ladder.iter().all(|a| a.pp.hDeviceWindow == WINDOW));

        let planned = &ladder[0].pp;
        assert!(!planned.Windowed.as_bool());
        assert_eq!(back_buffer_size(planned), SIZE);
        assert_eq!(planned.SwapEffect, D3DSWAPEFFECT_DISCARD);
        assert_eq!(planned.FullScreen_RefreshRateInHz, 144);
        assert_eq!(planned.BackBufferFormat, X8);
    }
}
