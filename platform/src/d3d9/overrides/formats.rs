//! Formats of a planned device's surfaces.

use crate::d3d9::forwarders::{d3d9_CheckDeviceFormat, d3d9_GetAdapterDisplayMode};
use crate::d3d9::state::DepthRequest;
use crate::{Hex, log_once};
use std::ffi::c_void;
use std::iter::once;
use tracing::info;
use windows::Win32::Graphics::Direct3D9::{
    D3DDEVTYPE, D3DDISPLAYMODE, D3DFMT_A1R5G5B5, D3DFMT_A8R8G8B8, D3DFMT_D24S8, D3DFMT_R5G6B5, D3DFMT_UNKNOWN,
    D3DFMT_X1R5G5B5, D3DFMT_X8R8G8B8, D3DFORMAT, D3DRESOURCETYPE,
};
use windows::core::HRESULT;

/// `format`, or the default one if the game left the choice to the runtime.
pub(super) fn resolved_format(format: D3DFORMAT) -> D3DFORMAT {
    if format == D3DFMT_UNKNOWN {
        D3DFMT_X8R8G8B8
    } else {
        format
    }
}

/// The nearest 32-bit format to a 16-bit one, keeping alpha. Other formats are unchanged.
fn widened_format(format: D3DFORMAT) -> D3DFORMAT {
    match format {
        D3DFMT_R5G6B5 | D3DFMT_X1R5G5B5 => D3DFMT_X8R8G8B8,
        D3DFMT_A1R5G5B5 => D3DFMT_A8R8G8B8,
        other => other,
    }
}

/// The display format with the same color bits. Displays have no alpha, so `A8R8G8B8` becomes `X8R8G8B8`. Other formats are unchanged.
fn display_format(format: D3DFORMAT) -> D3DFORMAT {
    if format == D3DFMT_A8R8G8B8 {
        D3DFMT_X8R8G8B8
    } else {
        format
    }
}

/// The format of the game's back buffer for the format requested by the game.
/// This is always a 32-bit format because 16-bit display modes no longer exist.
///
/// The games are patched to ask for 32-bit color in fullscreen. In a window, they ask for the desktop's format,
/// which is never reported to be 16-bit (see [`d3d9_get_adapter_display_mode`]).
pub(super) fn target_format(requested: D3DFORMAT) -> D3DFORMAT {
    resolved_format(widened_format(requested))
}

/// The swap chain's format for the format requested by the game. This is [`target_format`] but without alpha in fullscreen.
pub(super) fn swap_chain_format(requested: D3DFORMAT, fullscreen: bool) -> D3DFORMAT {
    let format = target_format(requested);
    if fullscreen { display_format(format) } else { format }
}

/// `GetAdapterDisplayMode`, with a 16-bit format reported as the 32-bit format that is used in its place.
///
/// In a window, the games use the desktop's format for their back buffer and for surfaces that they copy to or from it.
/// Direct3D 8's `CopyRects` requires both formats to be equal, so a game must not see a format that its back buffer won't have.
/// Direct3D 8 games also reach this method.
pub(in crate::d3d9) unsafe extern "system" fn d3d9_get_adapter_display_mode(
    this: *mut c_void,
    adapter: u32,
    mode: *mut D3DDISPLAYMODE,
) -> HRESULT {
    let hr = unsafe { d3d9_GetAdapterDisplayMode(this, adapter, mode) };
    if hr.is_ok()
        && let Some(mode) = unsafe { mode.as_mut() }
    {
        mode.Format = widened_format(mode.Format);
    }
    hr
}

/// The depth formats to try for a request, in order.
pub(super) fn depth_candidates(d: DepthRequest) -> impl Iterator<Item = D3DFORMAT> {
    once(d.format).chain((d.format != D3DFMT_D24S8).then_some(D3DFMT_D24S8))
}

/// `CheckDeviceFormat`, with the adapter format replaced by its display format.
///
/// th14–th20 pass their back buffer format `A8R8G8B8` as the adapter format when checking `A8R8G8B8` textures.
/// Direct3D 9Ex refuses this adapter format.
pub(in crate::d3d9) unsafe extern "system" fn d3d9_check_device_format(
    this: *mut c_void,
    adapter: u32,
    devtype: D3DDEVTYPE,
    adapter_format: D3DFORMAT,
    usage: u32,
    resource_type: D3DRESOURCETYPE,
    check_format: D3DFORMAT,
) -> HRESULT {
    let used = display_format(adapter_format);
    let hr = unsafe { d3d9_CheckDeviceFormat(this, adapter, devtype, used, usage, resource_type, check_format) };
    if used != adapter_format {
        log_once! {
            info!(
                kind = "adapter_format_substituted",
                requested = adapter_format.0,
                used = used.0,
                usage = format_args!("{usage:#x}"),
                resource_type = resource_type.0,
                check_format = check_format.0,
                hr = %Hex(hr.0),
            );
        }
    }
    hr
}

#[cfg(test)]
mod tests {
    use super::{swap_chain_format, target_format, widened_format};
    use crate::com::fake::{Fake, fake};
    use crate::d3d9::failure::{D3DERR_INVALIDCALL, D3DERR_NOTAVAILABLE};
    use crate::d3d9::forwarders::D3D9_VTBL;
    use crate::d3d9::wrapper::new_d3d9;
    use std::ffi::c_void;
    use windows::Win32::Foundation::S_OK;
    use windows::Win32::Graphics::Direct3D9::{
        D3DDEVTYPE, D3DDEVTYPE_HAL, D3DDISPLAYMODE, D3DFMT_A1R5G5B5 as A1, D3DFMT_A8R8G8B8 as A8,
        D3DFMT_R5G6B5 as R565, D3DFMT_UNKNOWN as UNKNOWN, D3DFMT_X1R5G5B5 as X1, D3DFMT_X8R8G8B8 as X8, D3DFORMAT,
        D3DRESOURCETYPE, D3DRTYPE_TEXTURE, IDirect3D9Ex, IDirect3D9Ex_Vtbl,
    };
    use windows::core::{HRESULT, Interface as _};

    #[test]
    fn formats_for_request() {
        for (requested, target, fullscreen, widened) in [
            (R565, X8, X8, X8),
            (X1, X8, X8, X8),
            (A1, A8, X8, A8),
            (A8, A8, X8, A8),
            (X8, X8, X8, X8),
            (UNKNOWN, X8, X8, UNKNOWN),
        ] {
            let name = format!("{requested:?}");
            assert_eq!(target_format(requested), target, "{name}");
            assert_eq!(swap_chain_format(requested, false), target, "{name}");
            assert_eq!(swap_chain_format(requested, true), fullscreen, "{name}");
            assert_eq!(widened_format(requested), widened, "{name}");
        }
    }

    #[test]
    fn display_mode_without_16_bit_format() {
        const DESKTOP: D3DDISPLAYMODE = D3DDISPLAYMODE {
            Width: 1024,
            Height: 768,
            RefreshRate: 60,
            Format: X8,
        };

        /// Reports a different format for each adapter.
        unsafe extern "system" fn fake_mode(_: *mut c_void, adapter: u32, mode: *mut D3DDISPLAYMODE) -> HRESULT {
            let formats = [X8, R565, X1];
            unsafe { *mode = D3DDISPLAYMODE { Format: formats[adapter as usize], ..DESKTOP } };
            S_OK
        }

        let fake = Fake::new::<IDirect3D9Ex_Vtbl>(|vtbl| vtbl.base__.GetAdapterDisplayMode = fake_mode);
        // SAFETY: The wrapper takes ownership of the fake's one reference.
        let wrapped = new_d3d9(unsafe { IDirect3D9Ex::from_raw(fake.ptr()) }).as_ptr();
        for adapter in 0..3 {
            let mut mode = D3DDISPLAYMODE::default();
            let hr = unsafe { (D3D9_VTBL.GetAdapterDisplayMode)(wrapped, adapter, &raw mut mode) };
            assert_eq!((hr, mode), (S_OK, DESKTOP), "{adapter}");
        }
        assert_eq!(unsafe { (D3D9_VTBL.base__.Release)(wrapped) }, 0);
        assert_eq!(fake.refs(), 0);
    }

    /// Responds to the adapter format like Direct3D 9Ex does. This follows Wine's `d3d9_CheckDeviceFormat`.
    unsafe extern "system" fn fake_check_device_format(
        this: *mut c_void,
        adapter: u32,
        devtype: D3DDEVTYPE,
        adapter_format: D3DFORMAT,
        usage: u32,
        resource_type: D3DRESOURCETYPE,
        check_format: D3DFORMAT,
    ) -> HRESULT {
        let args = (adapter, devtype, adapter_format, usage, resource_type, check_format);
        unsafe { fake(this) }.record(format!("{args:?}"));
        match adapter_format {
            X8 | R565 | X1 => S_OK,
            UNKNOWN => D3DERR_INVALIDCALL,
            _ => D3DERR_NOTAVAILABLE,
        }
    }

    #[test]
    fn format_check_with_display_format() {
        let fake = Fake::new::<IDirect3D9Ex_Vtbl>(|vtbl| vtbl.base__.CheckDeviceFormat = fake_check_device_format);
        // SAFETY: The wrapper takes ownership of the fake's one reference.
        let wrapped = new_d3d9(unsafe { IDirect3D9Ex::from_raw(fake.ptr()) }).as_ptr();

        let check = |adapter_format| {
            let hr = unsafe {
                (D3D9_VTBL.CheckDeviceFormat)(wrapped, 1, D3DDEVTYPE_HAL, adapter_format, 0x200, D3DRTYPE_TEXTURE, A8)
            };
            (hr, fake.called())
        };
        let call_with = |adapter_format| {
            let args = (1, D3DDEVTYPE_HAL, adapter_format, 0x200, D3DRTYPE_TEXTURE, A8);
            vec![format!("{args:?}")]
        };

        assert_eq!(check(A8), (S_OK, call_with(X8)));
        for (format, result) in [
            (X8, S_OK),
            (R565, S_OK),
            (A1, D3DERR_NOTAVAILABLE),
            (UNKNOWN, D3DERR_INVALIDCALL),
        ] {
            assert_eq!(check(format), (result, call_with(format)), "{format:?}");
        }

        assert_eq!(unsafe { (D3D9_VTBL.base__.Release)(wrapped) }, 0);
        assert_eq!(fake.refs(), 0);
    }
}
