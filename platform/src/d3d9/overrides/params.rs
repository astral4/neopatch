//! Helpers for `D3DPRESENT_PARAMETERS`.

use super::formats::resolved_format;
use crate::d3d9::state::DepthRequest;
use crate::size_u32;
use neopatch_policy::display::{NonEmptySize, Size};
use windows::Win32::Graphics::Direct3D9::{
    D3DDISPLAYMODEEX, D3DFMT_UNKNOWN, D3DFORMAT, D3DPRESENT_PARAMETERS, D3DPRESENTFLAG_DISCARD_DEPTHSTENCIL,
    D3DSCANLINEORDERING_PROGRESSIVE, D3DSCANLINEORDERING_UNKNOWN,
};

pub(super) const DISPLAYMODEEX_SIZE: u32 = size_u32::<D3DDISPLAYMODEEX>();

/// The size of the framebuffer described by the game's own request, or `fallback` if the request does not specify one.
/// The runtime may have filled in `pp`. Planned parameters have the swap chain's size instead.
pub(super) fn framebuffer_size(pp: &D3DPRESENT_PARAMETERS, fallback: NonEmptySize) -> NonEmptySize {
    NonEmptySize::new(Size { w: pp.BackBufferWidth, h: pp.BackBufferHeight }).unwrap_or(fallback)
}

/// The size of the back buffer described by `pp`. At least 1x1.
pub(super) fn back_buffer_size(pp: &D3DPRESENT_PARAMETERS) -> NonEmptySize {
    NonEmptySize::at_least_1x1(Size { w: pp.BackBufferWidth, h: pp.BackBufferHeight })
}

/// The depth buffer requested by the game.
pub(super) fn depth_request(pp: &D3DPRESENT_PARAMETERS) -> Option<DepthRequest> {
    pp.EnableAutoDepthStencil.as_bool().then_some(DepthRequest {
        format: pp.AutoDepthStencilFormat,
        discard: pp.Flags & D3DPRESENTFLAG_DISCARD_DEPTHSTENCIL != 0,
    })
}

/// Fills in unspecified values of the game's parameters like the runtime does. No planned values (e.g. the swap chain's size)
/// are written, so the parameters still describe the framebuffer if the game reuses them for a reset.
pub(super) fn fill_like_runtime(pp: &mut D3DPRESENT_PARAMETERS, fb: NonEmptySize, format: D3DFORMAT) {
    if pp.BackBufferWidth == 0 || pp.BackBufferHeight == 0 {
        pp.BackBufferWidth = fb.w.get();
        pp.BackBufferHeight = fb.h.get();
    }
    if pp.BackBufferFormat == D3DFMT_UNKNOWN {
        pp.BackBufferFormat = format;
    }
    if pp.BackBufferCount == 0 {
        pp.BackBufferCount = 1;
    }
}

/// The display mode to pass along with the parameters. Direct3D 9Ex requires one for fullscreen and refuses one for windowed mode.
pub(super) fn display_mode(pp: &D3DPRESENT_PARAMETERS) -> Option<D3DDISPLAYMODEEX> {
    if pp.Windowed.as_bool() {
        return None;
    }
    // Games usually request a refresh rate of 0 (i.e. the default). In this case, the rate and scanline ordering are left to the runtime
    // since the desktop's rate may not be available at the game's size. According to Wine's tests, native Direct3D 9Ex accepts this,
    // though Wine's own implementation accepts any rate.
    let hz = pp.FullScreen_RefreshRateInHz;
    Some(D3DDISPLAYMODEEX {
        Size: DISPLAYMODEEX_SIZE,
        Width: pp.BackBufferWidth,
        Height: pp.BackBufferHeight,
        RefreshRate: hz,
        Format: resolved_format(pp.BackBufferFormat),
        ScanLineOrdering: if hz == 0 {
            D3DSCANLINEORDERING_UNKNOWN
        } else {
            D3DSCANLINEORDERING_PROGRESSIVE
        },
    })
}

#[cfg(test)]
mod tests {
    use super::display_mode;
    use windows::Win32::Graphics::Direct3D9::{
        D3DFMT_UNKNOWN, D3DFMT_X8R8G8B8, D3DPRESENT_PARAMETERS, D3DSCANLINEORDERING_PROGRESSIVE,
        D3DSCANLINEORDERING_UNKNOWN,
    };

    #[test]
    fn params_to_display_mode() {
        let request = |windowed: bool, hz| D3DPRESENT_PARAMETERS {
            BackBufferWidth: 640,
            BackBufferHeight: 480,
            BackBufferFormat: D3DFMT_UNKNOWN,
            Windowed: windowed.into(),
            FullScreen_RefreshRateInHz: hz,
            ..Default::default()
        };
        assert!(display_mode(&request(true, 0)).is_none());

        for (hz, ordering) in [
            (0, D3DSCANLINEORDERING_UNKNOWN),
            (60, D3DSCANLINEORDERING_PROGRESSIVE),
            (165, D3DSCANLINEORDERING_PROGRESSIVE),
        ] {
            let mode = display_mode(&request(false, hz)).expect("a fullscreen request's mode");
            assert_eq!(mode.Width, 640);
            assert_eq!(mode.Height, 480);
            assert_eq!(mode.RefreshRate, hz);
            assert_eq!(mode.ScanLineOrdering, ordering);
            assert_eq!(mode.Format, D3DFMT_X8R8G8B8);
        }
    }
}
