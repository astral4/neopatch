//! The scaling pass for Direct3D 9's own swap chains. This draws the owned target's frame into the back buffer as planned.
//! If the pass cannot be created or a draw has failed, then presents use `StretchRect` instead of the pass.
//!
//! This is the only place where neopatch draws with the game's device. The game's targets and state are restored afterward.
//! Capture tools read render target 0 at the present.
//!
//! - A state block covers vertex stream 0 (which drawing from memory resets) and the states set by [`set_state`].
//!   It is recorded once, captured before each draw, and applied afterward.
//! - [`Rebound`] covers the render target and depth buffer, which cannot be held by state blocks.
//!   It also covers the viewport and scissor rectangle, which are reset upon setting a render target.
//!   The block does not record these two since they must also be restored after a ResetEx.

use super::FilterShaders;
use super::bindings::Rebound;
use super::failure::{Failure, filled};
use super::shaders::{INTEGER_PS9, MAGNIFY_PS9, MINIFY_PS9};
use crate::size_u32;
use neopatch_policy::display::{Filter, Presentation, Sampling};
use std::ptr::{null, null_mut};
use windows::Win32::Graphics::Direct3D9::{
    D3DCULL_NONE, D3DFILL_SOLID, D3DFORMAT, D3DFVF_TEX1, D3DFVF_TEXTUREFORMAT4, D3DFVF_XYZRHW, D3DPOOL_DEFAULT,
    D3DPT_TRIANGLESTRIP, D3DRENDERSTATETYPE, D3DRS_ALPHABLENDENABLE, D3DRS_ALPHATESTENABLE, D3DRS_CLIPPING,
    D3DRS_CLIPPLANEENABLE, D3DRS_COLORWRITEENABLE, D3DRS_CULLMODE, D3DRS_DITHERENABLE, D3DRS_FILLMODE, D3DRS_FOGENABLE,
    D3DRS_MULTISAMPLEANTIALIAS, D3DRS_MULTISAMPLEMASK, D3DRS_SCISSORTESTENABLE, D3DRS_SEPARATEALPHABLENDENABLE,
    D3DRS_SPECULARENABLE, D3DRS_SRGBWRITEENABLE, D3DRS_STENCILENABLE, D3DRS_TWOSIDEDSTENCILMODE, D3DRS_WRAP0,
    D3DRS_ZENABLE, D3DRS_ZWRITEENABLE, D3DRTYPE_SURFACE, D3DRTYPE_TEXTURE, D3DSAMP_ADDRESSU, D3DSAMP_ADDRESSV,
    D3DSAMP_MAGFILTER, D3DSAMP_MAXMIPLEVEL, D3DSAMP_MINFILTER, D3DSAMP_MIPFILTER, D3DSAMP_MIPMAPLODBIAS,
    D3DSAMP_SRGBTEXTURE, D3DTADDRESS_CLAMP, D3DTEXF_LINEAR, D3DTEXF_NONE, D3DTEXF_POINT, D3DTSS_TEXCOORDINDEX,
    D3DTSS_TEXTURETRANSFORMFLAGS, D3DTTFF_DISABLE, D3DUSAGE_QUERY_FILTER, D3DUSAGE_QUERY_SRGBREAD,
    D3DUSAGE_QUERY_SRGBWRITE, D3DUSAGE_RENDERTARGET, IDirect3DDevice9Ex, IDirect3DPixelShader9, IDirect3DStateBlock9,
    IDirect3DSurface9, IDirect3DTexture9,
};

/// A device's scaling pass.
pub(super) struct ScalePass {
    /// The owned target whose frames are drawn.
    rt: IDirect3DSurface9,
    /// The copy of the owned target sampled by the shaders.
    picture: IDirect3DTexture9,
    /// The only level of `picture`. Frames are copied into this.
    level: IDirect3DSurface9,
    shaders: FilterShaders<IDirect3DPixelShader9>,
    block: IDirect3DStateBlock9,
}

/// A corner of the picture's rectangle.
#[repr(C)]
struct Corner {
    x: f32,
    y: f32,
    z: f32,
    rhw: f32,
    /// What the pixel shaders interpolate at the corner.
    at: [f32; 4],
}

/// The vertex format of [`Corner`].
const FVF: u32 = D3DFVF_XYZRHW | D3DFVF_TEX1 | (D3DFVF_TEXTUREFORMAT4 << 16);

impl ScalePass {
    /// Creates the pass for `rt`, the owned target of `dev`.
    pub(super) fn new(dev: &IDirect3DDevice9Ex, rt: &IDirect3DSurface9) -> Result<Self, Failure> {
        let target = Failure::at("target_description", filled(|desc| unsafe { rt.GetDesc(desc) }))?;
        srgb_supported(dev, target.Format)?;
        let picture = Failure::of("texture", |picture| unsafe {
            dev.CreateTexture(
                target.Width,
                target.Height,
                1,
                D3DUSAGE_RENDERTARGET.cast_unsigned(),
                target.Format,
                D3DPOOL_DEFAULT,
                picture,
                null_mut(),
            )
        })?;
        let level = Failure::at("texture", unsafe { picture.GetSurfaceLevel(0) })?;

        #[cfg(test)]
        Failure::at("integer_shader", test_hooks::SHADERS.check())?;

        let shaders = FilterShaders {
            integer: Failure::at("integer_shader", unsafe { dev.CreatePixelShader(INTEGER_PS9.as_ptr()) })?,
            magnify: Failure::at("magnify_shader", unsafe { dev.CreatePixelShader(MAGNIFY_PS9.as_ptr()) })?,
            minify: Failure::at("minify_shader", unsafe { dev.CreatePixelShader(MINIFY_PS9.as_ptr()) })?,
        };
        // Recording a state block affects the whole device. The block is recorded on the render thread during the device's
        // creation or reset. A state set on another thread in the meantime would go into the block and not the device.
        // However, no supported game sets state on another thread.
        Failure::at("state_block", unsafe { dev.BeginStateBlock() })?;
        // This records which states are set; the values don't matter.
        set_state(dev, &picture, &shaders, Filter::Integer, &Sampling::default());
        // Drawing from memory resets vertex stream 0. On DXVK, a capture updates the stream's buffer and stride but not its offset,
        // so the block always restores an offset of 0. No supported game uses a different offset.
        _ = unsafe { dev.SetStreamSource(0, None, 0, 0) };
        let block = Failure::at("state_block", unsafe { dev.EndStateBlock() })?;
        Ok(Self { rt: rt.clone(), picture, level, shaders, block })
    }

    /// Draws the owned target's frame into `bb`, the swap chain's back buffer, at `p`'s blit rectangle with `p`'s filter.
    /// `p` must be planned for a framebuffer of the owned target's size.
    /// The game's targets and state are left unchanged even if this fails.
    ///
    /// # Safety
    ///
    /// `dev` must be the device that the pass was created on. `bb` must be one of its back buffers and have room for `p`'s blit rectangle.
    pub(super) unsafe fn draw(
        &self,
        dev: &IDirect3DDevice9Ex,
        bb: &IDirect3DSurface9,
        p: &Presentation,
    ) -> Result<(), Failure> {
        Failure::at("copy", unsafe {
            dev.StretchRect(&self.rt, null(), &self.level, null(), D3DTEXF_NONE)
        })?;
        Failure::at("capture", unsafe { self.block.Capture() })?;
        let bindings = Rebound::save(dev);
        let drawn = unsafe { self.draw_into(dev, bb, p) };
        bindings.restore(dev);
        let applied = Failure::at("apply", unsafe { self.block.Apply() });
        drawn.and(applied)
    }

    /// Draws the picture into `bb`.
    ///
    /// # Safety
    ///
    /// `bb` must be a back buffer of `dev` and have room for `p`'s blit rectangle.
    unsafe fn draw_into(
        &self,
        dev: &IDirect3DDevice9Ex,
        bb: &IDirect3DSurface9,
        p: &Presentation,
    ) -> Result<(), Failure> {
        // This resets the viewport and scissor rectangle to all of `bb` so only the corners place the picture.
        Failure::at("target", unsafe { dev.SetRenderTarget(0, bb) })?;
        Failure::at("target", unsafe { dev.SetDepthStencilSurface(None) })?;
        set_state(dev, &self.picture, &self.shaders, p.filter, &p.sampling);
        // The game ended its own scene before presenting.
        Failure::at("draw", unsafe { dev.BeginScene() })?;
        let drawn =
            unsafe { dev.DrawPrimitiveUP(D3DPT_TRIANGLESTRIP, 2, corners(p).as_ptr().cast(), size_u32::<Corner>()) };

        #[cfg(test)]
        let drawn = drawn.and(test_hooks::DRAWS.check().map_err(Into::into));

        let ended = unsafe { dev.EndScene() };
        Failure::at("draw", drawn.and(ended))
    }
}

/// The corners of `p`'s blit rectangle in strip order.
///
/// Direct3D 9 puts pixel centers at whole coordinates. The corners are moved up and left by half a pixel
/// so that the interpolated values are those of each pixel's center.
fn corners(p: &Presentation) -> [Corner; 4] {
    let corner = |x, y, at_x, at_y| Corner {
        x,
        y,
        z: 0.,
        rhw: 1.,
        at: p.sampling.at(at_x, at_y),
    };

    let (left, top, right, bottom) = p.blit.edges();
    #[expect(clippy::cast_precision_loss, reason = "values are small enough to be exact")]
    let [left, top, right, bottom] = [left, top, right, bottom].map(|edge| edge as f32 - 0.5);
    [
        corner(left, top, 0., 0.),
        corner(right, top, 1., 0.),
        corner(left, bottom, 0., 1.),
        corner(right, bottom, 1., 1.),
    ]
}

/// Checks whether `dev` can decode textures in the owned target's `format` from sRGB before filtering
/// and encode render targets in `format` to sRGB when writing. This also covers the back buffer:
/// both formats are 32-bit, and a device that supports sRGB for one supports it for the others.
fn srgb_supported(dev: &IDirect3DDevice9Ex, format: D3DFORMAT) -> Result<(), Failure> {
    let d3d = Failure::at("srgb_check", unsafe { dev.GetDirect3D() })?;
    let created = Failure::at(
        "srgb_check",
        filled(|created| unsafe { dev.GetCreationParameters(created) }),
    )?;
    let mode = Failure::at("srgb_check", filled(|mode| unsafe { dev.GetDisplayMode(0, mode) }))?;

    let check = |usage: i32, kind| unsafe {
        d3d.CheckDeviceFormat(
            created.AdapterOrdinal,
            created.DeviceType,
            mode.Format,
            usage.cast_unsigned(),
            kind,
            format,
        )
    };

    Failure::at(
        "srgb_read",
        check(D3DUSAGE_QUERY_SRGBREAD | D3DUSAGE_QUERY_FILTER, D3DRTYPE_TEXTURE),
    )?;
    Failure::at(
        "srgb_write",
        check(D3DUSAGE_RENDERTARGET | D3DUSAGE_QUERY_SRGBWRITE, D3DRTYPE_SURFACE),
    )
}

/// Render states that are the same for all filters. These keep the game's state (e.g. depth, blending, fog) from affecting the picture.
const RENDER_STATES: &[(D3DRENDERSTATETYPE, u32)] = &[
    (D3DRS_ZENABLE, 0),
    (D3DRS_ZWRITEENABLE, 0),
    (D3DRS_STENCILENABLE, 0),
    (D3DRS_TWOSIDEDSTENCILMODE, 0),
    (D3DRS_ALPHATESTENABLE, 0),
    (D3DRS_ALPHABLENDENABLE, 0),
    (D3DRS_SEPARATEALPHABLENDENABLE, 0),
    // Below Shader Model 3, fog is applied after the pixel shader. th06 leaves fog on unless it is turned off in its configuration.
    (D3DRS_FOGENABLE, 0),
    (D3DRS_SPECULARENABLE, 0),
    (D3DRS_SCISSORTESTENABLE, 0),
    (D3DRS_CLIPPLANEENABLE, 0),
    (D3DRS_CLIPPING, 1),
    (D3DRS_CULLMODE, D3DCULL_NONE.0.cast_unsigned()),
    (D3DRS_FILLMODE, D3DFILL_SOLID.0.cast_unsigned()),
    (D3DRS_COLORWRITEENABLE, 0xf),
    (D3DRS_DITHERENABLE, 0),
    (D3DRS_MULTISAMPLEANTIALIAS, 0),
    (D3DRS_MULTISAMPLEMASK, u32::MAX),
    (D3DRS_WRAP0, 0),
];

/// Sets the state for drawing `picture` with `filter`, with `sampling` in the pixel shaders' registers from c0.
/// Failed calls are ignored and only affect the picture.
fn set_state(
    dev: &IDirect3DDevice9Ex,
    picture: &IDirect3DTexture9,
    shaders: &FilterShaders<IDirect3DPixelShader9>,
    filter: Filter,
    sampling: &Sampling,
) {
    // A register holds 4 values.
    const REGISTERS: u32 = size_u32::<Sampling>() / size_u32::<[f32; 4]>();

    let shader = shaders.get(filter);
    let blends = filter.blends();
    let sampler = if blends { D3DTEXF_LINEAR } else { D3DTEXF_POINT };
    let samplers = [
        (D3DSAMP_ADDRESSU, D3DTADDRESS_CLAMP.0.cast_unsigned()),
        (D3DSAMP_ADDRESSV, D3DTADDRESS_CLAMP.0.cast_unsigned()),
        (D3DSAMP_MAGFILTER, sampler.0.cast_unsigned()),
        (D3DSAMP_MINFILTER, sampler.0.cast_unsigned()),
        (D3DSAMP_MIPFILTER, D3DTEXF_NONE.0.cast_unsigned()),
        (D3DSAMP_MAXMIPLEVEL, 0),
        (D3DSAMP_MIPMAPLODBIAS, 0),
        (D3DSAMP_SRGBTEXTURE, blends.into()),
    ];
    unsafe {
        for &(state, value) in RENDER_STATES {
            _ = dev.SetRenderState(state, value);
        }
        _ = dev.SetRenderState(D3DRS_SRGBWRITEENABLE, blends.into());
        for (state, value) in samplers {
            _ = dev.SetSamplerState(0, state, value);
        }
        _ = dev.SetTextureStageState(0, D3DTSS_TEXCOORDINDEX, 0);
        _ = dev.SetTextureStageState(0, D3DTSS_TEXTURETRANSFORMFLAGS, D3DTTFF_DISABLE.0.cast_unsigned());
        _ = dev.SetVertexShader(None);
        _ = dev.SetPixelShader(shader);
        _ = dev.SetPixelShaderConstantF(0, (&raw const *sampling).cast(), REGISTERS);
        _ = dev.SetFVF(FVF);
        _ = dev.SetTexture(0, picture);
    }
}

/// Failures that a test injects into the pass.
#[cfg(test)]
pub(super) mod test_hooks {
    use crate::d3d9::failure::D3DERR_INVALIDCALL;
    use crate::d3d9::test_support::Refusal;

    /// Refuses the pixel shaders, as on a device without `ps_2_0`.
    pub(in crate::d3d9) static SHADERS: Refusal = Refusal::new(D3DERR_INVALIDCALL);
    /// Refuses draws of the picture, by which time the game's targets and state have been replaced.
    pub(in crate::d3d9) static DRAWS: Refusal = Refusal::new(D3DERR_INVALIDCALL);
}

#[cfg(test)]
mod ps_2_0;
#[cfg(test)]
mod tests;
