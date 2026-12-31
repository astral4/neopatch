//! The bridges that carry frames from Direct3D 9 to Direct3D 11. Each is a framebuffer-sized render-target texture
//! that Direct3D 9Ex creates with a shared handle and Direct3D 11 opens. See [`Bridge`].
//!
//! Direct3D 9Ex shares surfaces without a lock and leaves synchronization to the application.
//! So, we check each device on the CPU with an event query, which is done once everything issued before it is done.
//! Direct3D 9 must be done before Direct3D 11 reads a texture, and Direct3D 11 must be done before Direct3D 9 writes one again.
//!
//! The copy does not wait for Direct3D 9; its query is checked later without holding up the game. These checks flush because an answer
//! and a lost device's error are only guaranteed for checks that do. However, the wait in the game's next present starts without flushing
//! because the game has drawn its next frame by then, and a flush would send that drawing to the GPU ahead of Direct3D 11's
//! read of this frame. Checks of Direct3D 11 also start without flushing because its present has already flushed.
//!
//! Only Direct3D 9 is waited for. As with Direct3D 9's own present, the game slows down instead of getting further ahead of the GPU.
//! A lost or removed device answers with an error, and a device that does not answer within the time limit counts as failed.
//! Both end the presenter.

use super::query::{QueryPoll, query_done};
use super::scaler::Gpu;
use crate::clock::now;
use crate::d3d9::failure::Failure;
use neopatch_policy::display::Size;
use std::hint::spin_loop;
use std::mem::DropGuard;
use std::ptr::{null, null_mut};
use windows::Win32::Foundation::HANDLE;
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
use super::test_hooks::{COPIES, answer_of_direct3d_9};
#[cfg(test)]
use super::test_level;
#[cfg(test)]
use crate::d3d9::test_support::pattern;
#[cfg(test)]
use windows::Win32::Graphics::Direct3D11::D3D11_SUBRESOURCE_DATA;

/// A texture that Direct3D 9 copies frames into and Direct3D 11 reads frames from.
// Fields are dropped in declaration order. Direct3D 11's end must be destroyed before Direct3D 9's is released,
// and Direct3D 11 only destroys what was released once it flushes.
pub(super) struct Bridge {
    pub(super) picture: Picture,
    /// Flushed when dropped.
    _context: DropGuard<ID3D11DeviceContext, fn(ID3D11DeviceContext)>,
    pub(super) target: Target9,
}

impl Bridge {
    /// Creates a bridge between `dev` and `gpu`'s device for a framebuffer of `fb`.
    /// Direct3D 9 shares a texture in `format`, and Direct3D 11 opens it.
    pub(super) fn new(dev: &IDirect3DDevice9Ex, gpu: &Gpu, fb: Size, format: D3DFORMAT) -> Result<Self, Failure> {
        let (target, shared) = Target9::create(dev, fb, format)?;
        // If this fails below, then variables are dropped in reverse order, which is the same order as for the fields.
        let context: DropGuard<_, fn(ID3D11DeviceContext)> = DropGuard::new(gpu.context().clone(), |context| unsafe {
            context.Flush();
        });
        let picture = match shared {
            Some(shared) => Picture::open(gpu.device(), shared)?,
            #[cfg(test)]
            None if test_level::at_least(test_level::UNLINKED) => Picture::own(gpu.device(), fb, &pattern(fb))?,
            // Direct3D 9 created the texture but did not share it. This happens under Wine.
            None => return Err(Failure::without_call("shared_handle")),
        };
        Ok(Self { picture, _context: context, target })
    }
}

/// The Direct3D 9 end of a bridge.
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
        #[cfg(test)]
        COPIES.check()?;

        let copied = unsafe { dev.StretchRect(rt, null(), &self.surface, null(), D3DTEXF_NONE) };
        _ = unsafe { self.done.Issue(D3DISSUE_END) };
        _ = self.get_data(true);
        copied
    }

    /// Whether Direct3D 9 is done with the last copy and everything before it. Returns the device's error if there is one.
    /// This flushes, so it should be called between the game's present and its next drawing, when the game has nothing to flush.
    pub(super) fn done(&self) -> Result<bool, HRESULT> {
        query_done(self.get_data(true))
    }

    /// Waits until Direct3D 9 is done with the last copy and everything before it. Returns the number of clock ticks spent waiting,
    /// or `None` if it was already done. Returns an error if the device failed or the time limit is reached.
    ///
    /// This is called after the game has drawn its next frame. There is no flush at first, which keeps that drawing off the GPU
    /// until Direct3D 11 has read this frame.
    pub(super) fn wait(&self) -> Result<Option<i64>, HRESULT> {
        let began = now();
        let mut poll = QueryPoll::new(began);
        let mut done = || poll.check(now(), |flush| self.get_data(flush));
        if done()? {
            return Ok(None);
        }
        while !done()? {
            // We spin because waits are short and a sleep's granularity is a large part of a tick.
            spin_loop();
        }
        Ok(Some(now() - began))
    }

    /// The answer of the last copy's query.
    /// Without a flush, the query is not guaranteed to ever answer anything but `S_FALSE`, even if the device is lost.
    fn get_data(&self, flush: bool) -> HRESULT {
        #[cfg(test)]
        if let Some(answer) = answer_of_direct3d_9(flush) {
            return answer;
        }
        let flags = if flush { D3DGETDATA_FLUSH } else { 0 };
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

/// The Direct3D 11 end of a bridge.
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
    fn open(device: &ID3D11Device, shared: HANDLE) -> Result<Self, Failure> {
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
