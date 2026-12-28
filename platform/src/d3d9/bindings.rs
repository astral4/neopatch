//! The render target, depth buffer, viewport, and scissor rectangle of a device.

use super::failure::{filled, note_failure};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D9::{D3DVIEWPORT9, IDirect3DDevice9Ex, IDirect3DSurface9};

/// Binds a render target and a depth buffer. If `ds` is `None`, then the current depth buffer is unbound.
pub(super) fn bind_targets(dev: &IDirect3DDevice9Ex, rt: Option<&IDirect3DSurface9>, ds: Option<&IDirect3DSurface9>) {
    if let Some(rt) = rt {
        note_failure("SetRenderTarget", unsafe { dev.SetRenderTarget(0, rt) });
    }
    note_failure("SetDepthStencilSurface", unsafe { dev.SetDepthStencilSurface(ds) });
}

/// Bindings that are changed by setting a render target or by a `ResetEx` to another back buffer size.
/// Direct3D 9Ex resets keep everything else. These are saved and restored around work that neopatch does on the game's device.
pub(super) struct Rebound {
    rt: Option<IDirect3DSurface9>,
    ds: Option<IDirect3DSurface9>,
    viewport: Option<D3DVIEWPORT9>,
    scissor: Option<RECT>,
}

impl Rebound {
    pub(super) fn save(dev: &IDirect3DDevice9Ex) -> Self {
        Self {
            rt: unsafe { dev.GetRenderTarget(0) }.ok(),
            ds: unsafe { dev.GetDepthStencilSurface() }.ok(),
            viewport: filled(|viewport| unsafe { dev.GetViewport(viewport) }).ok(),
            scissor: filled(|scissor| unsafe { dev.GetScissorRect(scissor) }).ok(),
        }
    }

    /// Restores the saved bindings.
    pub(super) fn restore(&self, dev: &IDirect3DDevice9Ex) {
        bind_targets(dev, self.rt.as_ref(), self.ds.as_ref());
        // The viewport and scissor rectangle come last since setting a render target resets them.
        if let Some(viewport) = self.viewport.as_ref() {
            note_failure("SetViewport", unsafe { dev.SetViewport(viewport) });
        }
        if let Some(scissor) = self.scissor.as_ref() {
            note_failure("SetScissorRect", unsafe { dev.SetScissorRect(scissor) });
        }
    }
}
