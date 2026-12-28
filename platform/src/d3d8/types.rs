//! Direct3D 8 structures and constants, and conversion to and from Direct3D 9 equivalents.

use crate::d3d9::Layout;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D9::{
    D3DCAPS9, D3DDEVTYPE, D3DFORMAT, D3DMULTISAMPLE_TYPE, D3DPOOL, D3DPRESENT_INTERVAL_IMMEDIATE,
    D3DPRESENT_INTERVAL_ONE, D3DPRESENT_PARAMETERS, D3DRENDERSTATETYPE, D3DSAMP_ADDRESSU, D3DSAMP_ADDRESSV,
    D3DSAMP_ADDRESSW, D3DSAMP_BORDERCOLOR, D3DSAMP_MAGFILTER, D3DSAMP_MAXANISOTROPY, D3DSAMP_MAXMIPLEVEL,
    D3DSAMP_MINFILTER, D3DSAMP_MIPFILTER, D3DSAMP_MIPMAPLODBIAS, D3DSAMPLERSTATETYPE, D3DSURFACE_DESC, D3DSWAPEFFECT,
    D3DSWAPEFFECT_COPY,
};
use windows::core::BOOL;

/// `D3DSWAPEFFECT_COPY_VSYNC`. This only exists in Direct3D 8. This is a copy that waits for the vertical retrace even in a window.
const SWAP_EFFECT_COPY_VSYNC: u32 = 4;

/// Direct3D 8's `D3DPRESENT_PARAMETERS`. Unlike Direct3D 9's, this has no multisample quality,
/// and the presentation interval only applies to fullscreen.
#[repr(C)]
#[derive(Clone, Copy)]
#[expect(non_snake_case)]
pub(super) struct PresentParameters8 {
    BackBufferWidth: u32,
    BackBufferHeight: u32,
    BackBufferFormat: D3DFORMAT,
    BackBufferCount: u32,
    MultiSampleType: D3DMULTISAMPLE_TYPE,
    SwapEffect: u32,
    hDeviceWindow: HWND,
    Windowed: BOOL,
    EnableAutoDepthStencil: BOOL,
    AutoDepthStencilFormat: D3DFORMAT,
    Flags: u32,
    FullScreen_RefreshRateInHz: u32,
    FullScreen_PresentationInterval: u32,
}

const _: () = assert!(size_of::<PresentParameters8>() == 0x34);

impl PresentParameters8 {
    /// Converts the parameters to Direct3D 9's.
    ///
    /// [`SWAP_EFFECT_COPY_VSYNC`] becomes a copy with one present per refresh. Other windowed requests get the immediate interval:
    /// windows present immediately in Direct3D 8 and their interval must be 0, which means one present per refresh in Direct3D 9.
    pub(super) fn to_9(self) -> D3DPRESENT_PARAMETERS {
        let synced_copy = self.SwapEffect == SWAP_EFFECT_COPY_VSYNC;
        let interval = if synced_copy {
            D3DPRESENT_INTERVAL_ONE.cast_unsigned()
        } else if self.Windowed.as_bool() {
            D3DPRESENT_INTERVAL_IMMEDIATE.cast_unsigned()
        } else {
            self.FullScreen_PresentationInterval
        };
        D3DPRESENT_PARAMETERS {
            BackBufferWidth: self.BackBufferWidth,
            BackBufferHeight: self.BackBufferHeight,
            BackBufferFormat: self.BackBufferFormat,
            BackBufferCount: self.BackBufferCount,
            MultiSampleType: self.MultiSampleType,
            MultiSampleQuality: 0,
            SwapEffect: if synced_copy {
                D3DSWAPEFFECT_COPY
            } else {
                D3DSWAPEFFECT(self.SwapEffect.cast_signed())
            },
            hDeviceWindow: self.hDeviceWindow,
            Windowed: self.Windowed,
            EnableAutoDepthStencil: self.EnableAutoDepthStencil,
            AutoDepthStencilFormat: self.AutoDepthStencilFormat,
            Flags: self.Flags,
            FullScreen_RefreshRateInHz: self.FullScreen_RefreshRateInHz,
            PresentationInterval: interval,
        }
    }

    /// Copies the back buffer's size, format, and count from `pp9` after a successful creation or reset.
    /// The runtime fills these in if the game left them open, and the games read them back
    /// (e.g. th06 uses the format in its format checks).
    pub(super) const fn write_back(&mut self, pp9: &D3DPRESENT_PARAMETERS) {
        self.BackBufferWidth = pp9.BackBufferWidth;
        self.BackBufferHeight = pp9.BackBufferHeight;
        self.BackBufferFormat = pp9.BackBufferFormat;
        self.BackBufferCount = pp9.BackBufferCount;
    }
}

/// Direct3D 8's `D3DSURFACE_DESC`. Unlike Direct3D 9's, this has the surface's size in bytes but no multisample quality.
#[repr(C)]
#[expect(non_snake_case)]
pub(super) struct SurfaceDesc8 {
    Format: D3DFORMAT,
    Type: u32,
    Usage: u32,
    Pool: D3DPOOL,
    Size: u32,
    MultiSampleType: D3DMULTISAMPLE_TYPE,
    Width: u32,
    Height: u32,
}

const _: () = assert!(size_of::<SurfaceDesc8>() == 0x20);

impl SurfaceDesc8 {
    /// Converts a Direct3D 9 description. The pool and usage are those of the Direct3D 9 object. A resource requested
    /// in the managed pool is therefore described as dynamic and in the default pool, which is how it behaves when locked.
    pub(super) fn from_9(d: &D3DSURFACE_DESC) -> Self {
        Self {
            Format: d.Format,
            Type: d.Type.0.cast_unsigned(),
            Usage: d.Usage,
            Pool: d.Pool,
            Size: surface_bytes(d.Format, d.Width, d.Height),
            MultiSampleType: d.MultiSampleType,
            Width: d.Width,
            Height: d.Height,
        }
    }
}

/// The size of a surface in bytes. Compressed formats are counted in 4x4 blocks (see [`Layout`]).
/// Unknown formats are assumed to have 4 bytes per pixel, which is the maximum for any Direct3D 8 format.
fn surface_bytes(format: D3DFORMAT, width: u32, height: u32) -> u32 {
    match Layout::new(format, width, height) {
        Some(layout) => layout.bytes(),
        None => width.saturating_mul(height).saturating_mul(4),
    }
}

/// `D3DCAPS2_CANRENDERWINDOWED`. This only exists in Direct3D 8 since every Direct3D 9 device can render in a window.
const CAPS2_CAN_RENDER_WINDOWED: u32 = 0x0008_0000;
/// `D3DVS_VERSION(0, 0)` and `D3DPS_VERSION(0, 0)`; i.e. no programmable shaders.
const NO_VERTEX_SHADERS: u32 = 0xfffe_0000;
const NO_PIXEL_SHADERS: u32 = 0xffff_0000;

/// The bits that Direct3D 8 defines in each capability word (from the Direct3D 8 SDK's `d3d8caps.h`).
/// Only includes words where Direct3D 9 defines more bits or changed a bit's meaning.
mod defined {
    pub(super) const CAPS2: u32 = 0x3212_0002 | super::CAPS2_CAN_RENDER_WINDOWED;
    pub(super) const CAPS3: u32 = 0x8000_003f;
    pub(super) const PRIMITIVE_MISC: u32 = 0x0000_1ff6;
    /// Excludes line patterns and the integer depth bias, which have no effect (see [`super::KEPT_RENDER_STATES`]).
    pub(super) const RASTER: u32 = 0x00f7_b191;
    pub(super) const BLEND: u32 = 0x0000_1fff;
    /// Excludes cube and volume textures, which are refused.
    pub(super) const TEXTURE: u32 = 0x0000_45e7;
    pub(super) const TEXTURE_FILTER: u32 = 0x0703_0700;
    pub(super) const LINE: u32 = 0x0000_001f;
    pub(super) const STENCIL: u32 = 0x0000_00ff;
    pub(super) const VERTEX_PROCESSING: u32 = 0x0000_00fb;
}

/// Direct3D 8's `D3DCAPS8`. This consists of the first fields of Direct3D 9's structure followed by the largest pixel shader value,
/// which is elsewhere and has another name in Direct3D 9.
#[repr(C)]
#[derive(Default)]
#[expect(non_snake_case)]
pub(super) struct Caps8 {
    DeviceType: D3DDEVTYPE,
    AdapterOrdinal: u32,
    Caps: u32,
    Caps2: u32,
    Caps3: u32,
    PresentationIntervals: u32,
    CursorCaps: u32,
    DevCaps: u32,
    PrimitiveMiscCaps: u32,
    RasterCaps: u32,
    ZCmpCaps: u32,
    SrcBlendCaps: u32,
    DestBlendCaps: u32,
    AlphaCmpCaps: u32,
    ShadeCaps: u32,
    TextureCaps: u32,
    TextureFilterCaps: u32,
    CubeTextureFilterCaps: u32,
    VolumeTextureFilterCaps: u32,
    TextureAddressCaps: u32,
    VolumeTextureAddressCaps: u32,
    LineCaps: u32,
    MaxTextureWidth: u32,
    MaxTextureHeight: u32,
    MaxVolumeExtent: u32,
    MaxTextureRepeat: u32,
    MaxTextureAspectRatio: u32,
    MaxAnisotropy: u32,
    MaxVertexW: f32,
    GuardBandLeft: f32,
    GuardBandTop: f32,
    GuardBandRight: f32,
    GuardBandBottom: f32,
    ExtentsAdjust: f32,
    StencilCaps: u32,
    FVFCaps: u32,
    TextureOpCaps: u32,
    MaxTextureBlendStages: u32,
    MaxSimultaneousTextures: u32,
    VertexProcessingCaps: u32,
    MaxActiveLights: u32,
    MaxUserClipPlanes: u32,
    MaxVertexBlendMatrices: u32,
    MaxVertexBlendMatrixIndex: u32,
    MaxPointSize: f32,
    MaxPrimitiveCount: u32,
    MaxVertexIndex: u32,
    MaxStreams: u32,
    MaxStreamStride: u32,
    VertexShaderVersion: u32,
    MaxVertexShaderConst: u32,
    PixelShaderVersion: u32,
    MaxPixelShaderValue: f32,
}

const _: () = assert!(size_of::<Caps8>() == 0xd4);

impl Caps8 {
    /// Converts a device's capabilities. Bits that Direct3D 8 does not define (see [`defined`]) are cleared, as is everything
    /// that is refused or has no effect. A game that checks the capabilities first never calls a refused method.
    pub(super) fn from_9(c: &D3DCAPS9) -> Self {
        macro_rules! copied {
            ($($f:ident),* $(,)?) => {
                Self { $($f: c.$f,)* ..Self::default() }
            };
        }
        let mut caps = copied!(
            DeviceType,
            AdapterOrdinal,
            Caps,
            PresentationIntervals,
            CursorCaps,
            DevCaps,
            ZCmpCaps,
            AlphaCmpCaps,
            ShadeCaps,
            TextureAddressCaps,
            MaxTextureWidth,
            MaxTextureHeight,
            MaxTextureRepeat,
            MaxTextureAspectRatio,
            MaxAnisotropy,
            MaxVertexW,
            GuardBandLeft,
            GuardBandTop,
            GuardBandRight,
            GuardBandBottom,
            ExtentsAdjust,
            FVFCaps,
            TextureOpCaps,
            MaxTextureBlendStages,
            MaxSimultaneousTextures,
            MaxActiveLights,
            MaxUserClipPlanes,
            MaxVertexBlendMatrices,
            MaxVertexBlendMatrixIndex,
            MaxPointSize,
            MaxPrimitiveCount,
            MaxVertexIndex,
            MaxStreams,
            MaxStreamStride,
        );
        caps.Caps2 = c.Caps2 & defined::CAPS2 | CAPS2_CAN_RENDER_WINDOWED;
        caps.Caps3 = c.Caps3 & defined::CAPS3;
        caps.PrimitiveMiscCaps = c.PrimitiveMiscCaps & defined::PRIMITIVE_MISC;
        caps.RasterCaps = c.RasterCaps & defined::RASTER;
        caps.SrcBlendCaps = c.SrcBlendCaps & defined::BLEND;
        caps.DestBlendCaps = c.DestBlendCaps & defined::BLEND;
        caps.TextureCaps = c.TextureCaps & defined::TEXTURE;
        caps.TextureFilterCaps = c.TextureFilterCaps & defined::TEXTURE_FILTER;
        caps.LineCaps = c.LineCaps & defined::LINE;
        caps.StencilCaps = c.StencilCaps & defined::STENCIL;
        caps.VertexProcessingCaps = c.VertexProcessingCaps & defined::VERTEX_PROCESSING;
        caps.VertexShaderVersion = NO_VERTEX_SHADERS;
        caps.PixelShaderVersion = NO_PIXEL_SHADERS;
        caps
    }
}

/// Render states not present in Direct3D 9, with their initial values. The game's values are stored so that they can be read back.
/// The first four have no effect. The last is also passed to its equivalent in Direct3D 9, which is a device method.
pub(super) const KEPT_RENDER_STATES: [(u32, u32); 5] = [
    (10, 0), // D3DRS_LINEPATTERN
    (30, 0), // D3DRS_ZVISIBLE
    (40, 0), // D3DRS_EDGEANTIALIAS; th07–th09.5 set this to 0 on startup
    (47, 0), // D3DRS_ZBIAS; Direct3D 9's depth bias is a float in other units
    (PATCH_SEGMENTS, 1f32.to_bits()),
];

/// `D3DRS_PATCHSEGMENTS`. In Direct3D 9, this is the N-patch mode, which has a pair of device methods.
/// Under Wine, reading the mode does not return the value that was written.
pub(super) const PATCH_SEGMENTS: u32 = 164;

/// The Direct3D 9 equivalent of a Direct3D 8 render state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RenderState8 {
    /// The render state with the same number.
    Same(D3DRENDERSTATETYPE),
    /// There is no such render state. Contains the index into [`KEPT_RENDER_STATES`].
    Kept(usize),
    /// `D3DRS_SOFTWAREVERTEXPROCESSING`. In Direct3D 9, this has a pair of device methods.
    SoftwareVertexProcessing,
}

impl RenderState8 {
    pub(super) fn new(state: u32) -> Self {
        if state == 153 {
            return Self::SoftwareVertexProcessing;
        }
        KEPT_RENDER_STATES
            .iter()
            .position(|&(kept, _)| kept == state)
            .map_or(Self::Same(D3DRENDERSTATETYPE(state.cast_signed())), Self::Kept)
    }
}

/// The Direct3D 9 sampler state for a Direct3D 8 texture stage state.
/// Returns `None` if it is still a texture stage state, which then has the same number.
pub(super) const fn sampler_state(stage_state: u32) -> Option<D3DSAMPLERSTATETYPE> {
    Some(match stage_state {
        13 => D3DSAMP_ADDRESSU,
        14 => D3DSAMP_ADDRESSV,
        15 => D3DSAMP_BORDERCOLOR,
        16 => D3DSAMP_MAGFILTER,
        17 => D3DSAMP_MINFILTER,
        18 => D3DSAMP_MIPFILTER,
        19 => D3DSAMP_MIPMAPLODBIAS,
        20 => D3DSAMP_MAXMIPLEVEL,
        21 => D3DSAMP_MAXANISOTROPY,
        25 => D3DSAMP_ADDRESSW,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::{Caps8, PresentParameters8, RenderState8, SurfaceDesc8, sampler_state};
    use std::mem::offset_of;
    use std::ptr::null_mut;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Direct3D9::{
        D3DCAPS9, D3DFMT_A4R4G4B4, D3DFMT_D16, D3DFMT_DXT1, D3DFMT_DXT5, D3DFMT_R5G6B5, D3DFMT_UNKNOWN,
        D3DFMT_X8R8G8B8, D3DFMT_YUY2, D3DFORMAT, D3DMULTISAMPLE_NONE, D3DPOOL_DEFAULT, D3DPRESENT_INTERVAL_IMMEDIATE,
        D3DPRESENT_INTERVAL_ONE, D3DRENDERSTATETYPE, D3DRTYPE_SURFACE, D3DSAMP_ADDRESSW, D3DSAMP_MAGFILTER,
        D3DSURFACE_DESC, D3DSWAPEFFECT_COPY, D3DSWAPEFFECT_FLIP,
    };

    fn request(windowed: bool, swap_effect: u32, interval: u32) -> PresentParameters8 {
        PresentParameters8 {
            BackBufferWidth: 640,
            BackBufferHeight: 480,
            BackBufferFormat: D3DFMT_X8R8G8B8,
            BackBufferCount: 1,
            MultiSampleType: D3DMULTISAMPLE_NONE,
            SwapEffect: swap_effect,
            hDeviceWindow: HWND(null_mut()),
            Windowed: windowed.into(),
            EnableAutoDepthStencil: true.into(),
            AutoDepthStencilFormat: D3DFMT_D16,
            Flags: 1,
            FullScreen_RefreshRateInHz: if windowed { 0 } else { 60 },
            FullScreen_PresentationInterval: interval,
        }
    }

    #[test]
    fn present_parameters_conversion() {
        const IMMEDIATE: u32 = D3DPRESENT_INTERVAL_IMMEDIATE.cast_unsigned();
        const ONE: u32 = D3DPRESENT_INTERVAL_ONE.cast_unsigned();

        let pp9 = request(false, 2, ONE).to_9();
        assert_eq!(pp9.BackBufferWidth, 640);
        assert_eq!(pp9.BackBufferHeight, 480);
        assert_eq!(pp9.SwapEffect, D3DSWAPEFFECT_FLIP);
        assert_eq!(pp9.PresentationInterval, ONE);
        assert_eq!(pp9.FullScreen_RefreshRateInHz, 60);
        assert_eq!(pp9.AutoDepthStencilFormat, D3DFMT_D16);
        assert!(pp9.EnableAutoDepthStencil.as_bool());
        assert!(!pp9.Windowed.as_bool());
        assert_eq!(pp9.Flags, 1);
        assert_eq!(pp9.MultiSampleQuality, 0);

        let pp9 = request(true, 3, 0).to_9();
        assert_eq!(pp9.SwapEffect, D3DSWAPEFFECT_COPY);
        assert_eq!(pp9.PresentationInterval, IMMEDIATE);

        assert_eq!(request(false, 2, IMMEDIATE).to_9().PresentationInterval, IMMEDIATE);

        for windowed in [true, false] {
            let pp9 = request(windowed, 4, 0).to_9();
            assert_eq!(pp9.SwapEffect, D3DSWAPEFFECT_COPY);
            assert_eq!(pp9.PresentationInterval, ONE);
        }
    }

    #[test]
    fn present_parameters_write_back() {
        let mut pp8 = request(true, 3, 0);
        pp8.BackBufferWidth = 0;
        pp8.BackBufferHeight = 0;
        pp8.BackBufferFormat = D3DFMT_UNKNOWN;
        pp8.BackBufferCount = 0;
        let mut pp9 = pp8.to_9();
        pp9.BackBufferWidth = 640;
        pp9.BackBufferHeight = 480;
        pp9.BackBufferFormat = D3DFMT_X8R8G8B8;
        pp9.BackBufferCount = 1;

        // These must not be written back.
        pp9.SwapEffect = D3DSWAPEFFECT_FLIP;
        pp9.Flags = 0;
        pp8.write_back(&pp9);
        assert_eq!((pp8.BackBufferWidth, pp8.BackBufferHeight), (640, 480));
        assert_eq!(pp8.BackBufferFormat, D3DFMT_X8R8G8B8);
        assert_eq!(pp8.BackBufferCount, 1);
        assert_eq!(pp8.SwapEffect, 3);
        assert_eq!(pp8.Flags, 1);
    }

    #[test]
    fn caps_conversion() {
        let caps9 = D3DCAPS9 {
            AdapterOrdinal: 3,
            // Dynamic textures (both versions) and automatic mipmaps (Direct3D 9).
            Caps2: 0x6000_0000,
            // Fog and dithering (both versions), and scissor test and depth biases (Direct3D 9).
            RasterCaps: 0x0700_0181,
            StencilCaps: 0x1ff,
            TextureCaps: 0x0001_0800 | 0x4,
            CubeTextureFilterCaps: 0x300,
            VolumeTextureFilterCaps: 0x300,
            VolumeTextureAddressCaps: 0x7,
            MaxVolumeExtent: 256,
            TextureOpCaps: 0x40,
            MaxTextureWidth: 4096,
            MaxStreamStride: 255,
            VertexShaderVersion: 0xfffe_0300,
            MaxVertexShaderConst: 256,
            PixelShaderVersion: 0xffff_0300,
            PixelShader1xMaxValue: 8.,
            ..Default::default()
        };

        let caps = Caps8::from_9(&caps9);
        assert_eq!(caps.AdapterOrdinal, 3);
        assert_eq!(caps.MaxTextureWidth, 4096);
        assert_eq!(caps.TextureOpCaps, 0x40);
        assert_eq!(caps.MaxStreamStride, 255);
        assert_eq!(caps.Caps2, 0x2008_0000);
        assert_eq!(caps.RasterCaps, 0x181);
        assert_eq!(caps.StencilCaps, 0xff);
        assert_eq!(caps.TextureCaps, 0x4);
        assert_eq!(caps.CubeTextureFilterCaps, 0);
        assert_eq!(caps.VolumeTextureFilterCaps, 0);
        assert_eq!(caps.VolumeTextureAddressCaps, 0);
        assert_eq!(caps.MaxVolumeExtent, 0);
        assert_eq!(caps.VertexShaderVersion, 0xfffe_0000);
        assert_eq!(caps.PixelShaderVersion, 0xffff_0000);
        assert_eq!(caps.MaxVertexShaderConst, 0);
        assert!(caps.MaxPixelShaderValue.abs() < f32::EPSILON);

        assert_eq!(
            offset_of!(Caps8, PixelShaderVersion),
            offset_of!(D3DCAPS9, PixelShaderVersion)
        );
    }

    #[test]
    fn surface_desc_conversion() {
        let desc = |format, w, h| {
            SurfaceDesc8::from_9(&D3DSURFACE_DESC {
                Format: format,
                Type: D3DRTYPE_SURFACE,
                Usage: 1,
                Pool: D3DPOOL_DEFAULT,
                MultiSampleType: D3DMULTISAMPLE_NONE,
                MultiSampleQuality: 0,
                Width: w,
                Height: h,
            })
        };

        let d = desc(D3DFMT_X8R8G8B8, 640, 480);
        assert_eq!((d.Width, d.Height, d.Size), (640, 480, 640 * 480 * 4));
        assert_eq!((d.Type, d.Usage, d.Pool), (1, 1, D3DPOOL_DEFAULT));
        assert_eq!(desc(D3DFMT_R5G6B5, 256, 256).Size, 256 * 256 * 2);
        assert_eq!(desc(D3DFMT_A4R4G4B4, 3, 5).Size, 30);
        assert_eq!(desc(D3DFMT_YUY2, 4, 2).Size, 16);

        assert_eq!(desc(D3DFMT_DXT1, 256, 256).Size, 64 * 64 * 8);
        assert_eq!(desc(D3DFMT_DXT5, 5, 1).Size, 2 * 16);

        assert_eq!(desc(D3DFORMAT(0x7fff_0000), 2, 2).Size, 16);
    }

    #[test]
    fn state_conversion() {
        assert_eq!(RenderState8::new(40), RenderState8::Kept(2));
        assert_eq!(RenderState8::new(47), RenderState8::Kept(3));
        assert_eq!(RenderState8::new(153), RenderState8::SoftwareVertexProcessing);
        assert_eq!(RenderState8::new(164), RenderState8::Kept(4));

        // These are the states set by the games.
        for state in [7, 9, 14, 15, 19, 20, 22, 27, 28, 34, 60, 137, 140, 161] {
            assert_eq!(
                RenderState8::new(state),
                RenderState8::Same(D3DRENDERSTATETYPE(state.cast_signed()))
            );
        }

        assert_eq!(sampler_state(16), Some(D3DSAMP_MAGFILTER));
        assert_eq!(sampler_state(25), Some(D3DSAMP_ADDRESSW));
        for stage_state in [1, 2, 3, 4, 5, 6, 11, 22, 23, 24, 26, 27, 28] {
            assert_eq!(sampler_state(stage_state), None);
        }
    }
}
