//! The bridge that carries frames from Direct3D 9 to Direct3D 11. This is a framebuffer-sized render-target texture
//! that Direct3D 9Ex creates with a shared handle and Direct3D 11 opens. See [`Target9`] and [`Picture`].
//!
//! Direct3D 9Ex shares surfaces without a lock and leaves synchronization to the application.
//! So, we wait for each device on the CPU with an event query, which is done once everything issued before it is done.
//! Direct3D 9 must be done before Direct3D 11 reads the texture, and Direct3D 11 must be done before Direct3D 9 writes it again.
//!
//! The copy does not wait for Direct3D 9; its query is checked later without holding up the game.
//! Most checks flush because an answer and a lost device's error are only guaranteed for checks that do.
//! However, the wait in the game's next present starts without flushing because the game has drawn its next frame by then,
//! and a flush would send that drawing to the GPU ahead of Direct3D 11's read of this frame.
//!
//! A wait lasts until the device answers or the time limit is reached. As with Direct3D 9's own present, the game slows down
//! instead of showing an unfinished frame. A lost or removed device answers with an error, which ends the wait and the presenter.

use crate::clock::{frequency, now};
use crate::d3d9::failure::Failure;
use neopatch_policy::display::Size;
use std::hint::spin_loop;
use std::ptr::{null, null_mut};
use windows::Win32::Foundation::{ERROR_TIMEOUT, HANDLE, S_FALSE};
use windows::Win32::Graphics::Direct3D9::{
    D3DFORMAT, D3DGETDATA_FLUSH, D3DISSUE_END, D3DPOOL_DEFAULT, D3DQUERYTYPE_EVENT, D3DTEXF_NONE,
    D3DUSAGE_RENDERTARGET, IDirect3DDevice9Ex, IDirect3DQuery9, IDirect3DSurface9, IDirect3DTexture9,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Device, ID3D11DeviceContext,
    ID3D11ShaderResourceView, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB, DXGI_FORMAT_B8G8R8X8_UNORM,
    DXGI_FORMAT_B8G8R8X8_UNORM_SRGB, DXGI_SAMPLE_DESC,
};
use windows::core::{HRESULT, Interface as _, Result as WinResult};

#[cfg(test)]
use super::test_hooks::answer_of_direct3d_9;
#[cfg(test)]
use windows::Win32::Graphics::Direct3D11::D3D11_SUBRESOURCE_DATA;

/// The time limit for a device to finish its work, in milliseconds.
/// This guards against a hypothetical driver that neither finishes nor fails, which would hang the game with nothing logged.
const SILENCE_LIMIT_MS: i64 = 10_000;

/// The error of a wait that reached the time limit of [`SILENCE_LIMIT_MS`].
const SILENT: HRESULT = ERROR_TIMEOUT.to_hresult();

/// How long [`Target9::wait`] checks without flushing, in milliseconds.
const FLUSH_AFTER_MS: i64 = 50;

/// Waits until the time limit is reached or `done`, the answer of a device's query, is not `S_FALSE`.
pub(super) fn wait_until(done: impl FnMut() -> HRESULT) -> Result<(), HRESULT> {
    wait_within(frequency().get() / 1000 * SILENCE_LIMIT_MS, done)
}

/// Whether a query's `answer` means that the device is done.
fn query_done(answer: HRESULT) -> Result<bool, HRESULT> {
    if answer.is_err() {
        Err(answer)
    } else {
        Ok(answer != S_FALSE)
    }
}

/// [`wait_until`] with a time limit of `limit` clock ticks.
fn wait_within(limit: i64, mut done: impl FnMut() -> HRESULT) -> Result<(), HRESULT> {
    let began = now();
    loop {
        // The clock is read before the query so that a thread suspended in between (e.g. by system sleep or a debugger)
        // checks again before giving up.
        let expired = now() - began >= limit;
        if query_done(done())? {
            return Ok(());
        }
        if expired {
            return Err(SILENT);
        }
        // We spin because waits are short and a sleep's granularity is a large part of a tick.
        spin_loop();
    }
}

/// The Direct3D 9 end of the bridge.
pub(super) struct Target9 {
    /// The texture's only level. Frames are copied into this.
    surface: IDirect3DSurface9,
    /// Held for `surface`.
    _texture: IDirect3DTexture9,
    /// The query for the last copy.
    done: IDirect3DQuery9,
    size: Size,
    format: D3DFORMAT,
}

impl Target9 {
    /// Creates a render-target texture on `dev` and returns it with its shared handle.
    /// The handle is `None` if Direct3D did not share the texture (e.g. under Wine).
    pub(super) fn create(
        dev: &IDirect3DDevice9Ex,
        size: Size,
        format: D3DFORMAT,
    ) -> Result<(Self, Option<HANDLE>), Failure> {
        let mut shared = HANDLE::default();
        let texture = Failure::of("shared_texture", |texture| unsafe {
            dev.CreateTexture(
                size.w,
                size.h,
                1,
                D3DUSAGE_RENDERTARGET.cast_unsigned(),
                format,
                D3DPOOL_DEFAULT,
                texture,
                &raw mut shared,
            )
        })?;
        let surface = Failure::at("shared_surface", unsafe { texture.GetSurfaceLevel(0) })?;
        let done = Failure::at("event_query_9", unsafe { dev.CreateQuery(D3DQUERYTYPE_EVENT) })?;
        let target = Self { surface, _texture: texture, done, size, format };
        Ok((target, (!shared.is_invalid() && !shared.0.is_null()).then_some(shared)))
    }

    /// Whether the texture has the given size and format.
    pub(super) fn matches(&self, size: Size, format: D3DFORMAT) -> bool {
        self.size == size && self.format == format
    }

    /// Copies the frame in `rt` into the texture, converting the format if needed.
    /// This sends the game's drawing and the copy to the GPU without waiting for them.
    pub(super) fn copy(&self, dev: &IDirect3DDevice9Ex, rt: &IDirect3DSurface9) -> WinResult<()> {
        let copied = unsafe { dev.StretchRect(rt, null(), &self.surface, null(), D3DTEXF_NONE) };
        _ = unsafe { self.done.Issue(D3DISSUE_END) };
        _ = self.get_data(D3DGETDATA_FLUSH);
        copied
    }

    /// Whether Direct3D 9 is done with the last copy and everything before it. Returns the device's error if there is one.
    /// This flushes, so it should be called between the game's present and its next drawing, when the game has nothing to flush.
    pub(super) fn done(&self) -> Result<bool, HRESULT> {
        query_done(self.get_data(D3DGETDATA_FLUSH))
    }

    /// Waits until Direct3D 9 is done with the last copy and everything before it.
    /// Returns the device's error if there is one, or [`SILENT`] if the time limit is reached.
    ///
    /// This is called after the game has drawn its next frame. There is no flush for the first [`FLUSH_AFTER_MS`],
    /// which keeps that drawing off the GPU until Direct3D 11 has read this frame.
    pub(super) fn wait(&self) -> Result<(), HRESULT> {
        let flush_from = now() + frequency().get() / 1000 * FLUSH_AFTER_MS;
        wait_until(|| {
            let flush = now() >= flush_from;
            self.get_data(if flush { D3DGETDATA_FLUSH } else { 0 })
        })
    }

    /// Checks the query with `flags`, which is `D3DGETDATA_FLUSH` or 0.
    /// Without a flush, the query is not guaranteed to ever answer anything but `S_FALSE`, even if the device is lost.
    fn get_data(&self, flags: u32) -> HRESULT {
        #[cfg(test)]
        if let Some(answer) = answer_of_direct3d_9(flags & D3DGETDATA_FLUSH != 0) {
            return answer;
        }
        let query = &self.done;
        // We use the vtable because the binding's method does not distinguish `S_FALSE` from other successes.
        unsafe { (query.vtable().GetData)(query.as_raw(), null_mut(), 0, flags) }
    }

    /// The surface that frames are copied into.
    #[cfg(test)]
    pub(super) const fn surface(&self) -> &IDirect3DSurface9 {
        &self.surface
    }
}

/// The sRGB format in the same family as `format`. (Direct3D 11 can copy textures between formats of a family.)
/// Returns `None` unless `format` is one of the two 32-bit formats that Direct3D 9 shares.
fn srgb_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match format {
        DXGI_FORMAT_B8G8R8X8_UNORM => Some(DXGI_FORMAT_B8G8R8X8_UNORM_SRGB),
        DXGI_FORMAT_B8G8R8A8_UNORM => Some(DXGI_FORMAT_B8G8R8A8_UNORM_SRGB),
        _ => None,
    }
}

/// The description of a `w` by `h` texture in `format` that is only sampled.
fn sampled(w: u32, h: u32, format: DXGI_FORMAT) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0.cast_unsigned(),
        ..Default::default()
    }
}

/// A view for sampling a texture.
type View = [Option<ID3D11ShaderResourceView>; 1];

/// The Direct3D 11 end of the bridge.
///
/// The shared texture can only be sampled as stored, since a view of a texture created in a fully typed format
/// must use that format (see Direct3D 11.3 Functional Specification, 5.1.6).
/// To sample a frame in linear space, it is first copied into a texture in the sRGB format.
pub(super) struct Picture {
    /// The view of `texture`.
    view: View,
    /// The shared texture.
    texture: ID3D11Texture2D,
    /// A texture for copies of `texture` in the sRGB format.
    srgb: ID3D11Texture2D,
    /// The view of `srgb`. Sampling it decodes to linear space.
    srgb_view: View,
}

impl Picture {
    /// Opens the texture that Direct3D 9 shares as `shared`.
    pub(super) fn open(device: &ID3D11Device, shared: HANDLE) -> Result<Self, Failure> {
        let texture = Failure::of("open_shared", |texture| unsafe {
            device.OpenSharedResource(shared, texture)
        })?;
        Self::new(device, texture)
    }

    /// The picture for `texture`, which belongs to `device`. This creates the sRGB texture and both views.
    fn new(device: &ID3D11Device, texture: ID3D11Texture2D) -> Result<Self, Failure> {
        let view_of = |texture, stage| {
            Failure::of(stage, |view| unsafe {
                device.CreateShaderResourceView(texture, None, Some(view))
            })
            .map(|view| [Some(view)])
        };

        let view = view_of(&texture, "shader_view")?;
        let mut opened = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&raw mut opened) };
        let format = srgb_format(opened.Format).ok_or(Failure::without_call("srgb_format"))?;
        let desc = sampled(opened.Width, opened.Height, format);
        let srgb = Failure::of("srgb_texture", |srgb| unsafe {
            device.CreateTexture2D(&raw const desc, None, Some(srgb))
        })?;
        let srgb_view = view_of(&srgb, "srgb_view")?;
        Ok(Self { view, texture, srgb, srgb_view })
    }

    /// The shared texture.
    pub(super) const fn texture(&self) -> &ID3D11Texture2D {
        &self.texture
    }

    /// The frame as stored. Used for scaling that does not blend texels.
    pub(super) const fn stored(&self) -> &View {
        &self.view
    }

    /// The frame decoded to linear space. Used for scaling that blends texels.
    /// This copies the frame into the sRGB texture, so the view shows the frame as of the last call.
    pub(super) fn decoded(&self, context: &ID3D11DeviceContext) -> &View {
        unsafe { context.CopyResource(&self.srgb, &self.texture) };
        &self.srgb_view
    }

    /// A picture of Direct3D 11's own that holds `pixels` (`0xXXRRGGBB`, row by row). Used where Direct3D 9 shares nothing.
    #[cfg(test)]
    pub(super) fn own(device: &ID3D11Device, size: Size, pixels: &[u32]) -> Result<Self, Failure> {
        assert_eq!(pixels.len(), (size.w * size.h) as usize);
        let desc = sampled(size.w, size.h, DXGI_FORMAT_B8G8R8X8_UNORM);
        let data = D3D11_SUBRESOURCE_DATA {
            pSysMem: pixels.as_ptr().cast(),
            SysMemPitch: size.w * 4,
            SysMemSlicePitch: 0,
        };
        let texture = Failure::of("own_texture", |texture| unsafe {
            device.CreateTexture2D(&raw const desc, Some(&raw const data), Some(texture))
        })?;
        Self::new(device, texture)
    }
}

#[cfg(test)]
mod tests {
    use super::{SILENT, wait_within};
    use crate::clock::{frequency, now};
    use crate::d3d9::failure::D3DERR_DEVICELOST;
    use std::hint::spin_loop;
    use windows::Win32::Foundation::{S_FALSE, S_OK};
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED;
    use windows::core::HRESULT;

    /// One second in clock ticks.
    fn second() -> i64 {
        frequency().get()
    }

    #[test]
    fn wait_until_done() {
        for done in [S_OK, HRESULT(2)] {
            for not_yet in [0, 1, 10_000] {
                let mut asked = 0;
                let ended = wait_within(second(), || {
                    asked += 1;
                    if asked <= not_yet { S_FALSE } else { done }
                });
                assert_eq!(ended, Ok(()), "{done:?}");
                assert_eq!(asked, not_yet + 1, "{done:?}");
            }
        }
    }

    #[test]
    fn wait_for_failed_device() {
        for error in [D3DERR_DEVICELOST, DXGI_ERROR_DEVICE_REMOVED] {
            for not_yet in [0, 3] {
                let mut asked = 0;
                let ended = wait_within(second(), || {
                    asked += 1;
                    if asked <= not_yet { S_FALSE } else { error }
                });
                assert_eq!(ended, Err(error));
                assert_eq!(asked, not_yet + 1);
            }
        }
    }

    #[test]
    fn wait_for_silent_device() {
        let limit = second() / 100;
        let began = now();
        let mut asked = 0u64;
        let ended = wait_within(limit, || {
            asked += 1;
            S_FALSE
        });
        assert_eq!(ended, Err(SILENT));
        assert!(SILENT.is_err());
        assert!(now() - began >= limit);
        assert!(asked > 1);
    }

    #[test]
    fn wait_with_suspended_thread() {
        let limit = second() / 100;
        for (later, expected) in [(S_OK, Ok(())), (S_FALSE, Err(SILENT))] {
            let mut asked = 0;
            let ended = wait_within(limit, || {
                asked += 1;
                if asked > 1 {
                    return later;
                }
                let suspended = now();
                while now() - suspended < limit {
                    spin_loop();
                }
                S_FALSE
            });
            assert_eq!(ended, expected);
            assert_eq!(asked, 2, "{later:?}");
        }
    }
}
