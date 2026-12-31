//! The Direct3D 11 half of the presenter. Includes logic for the device on Direct3D 9's adapter,
//! the DXGI flip-model swap chain on the game's window, and the drawing of frames into its back buffer.
//!
//! `d3d11.dll` and `dxgi.dll` are loaded at runtime and not imported. This way, a `dxgi.dll` that a tool put beside the game
//! is passed over, and neither library is loaded for a device that cannot have a presenter (e.g. under Wine).

use super::bridge::Picture;
use super::query::QueryPoll;
use crate::clock::now;
use crate::d3d9::failure::{Failure, filled, made, note_failure};
use crate::d3d9::shaders::{INTEGER_PS, MAGNIFY_PS, MINIFY_PS, SCALE_VS};
use crate::d3d9::{FilterShaders, GPU_THREAD_PRIORITY};
use crate::fnptr::module_export;
use crate::size_u32;
use neopatch_policy::display::{NonEmptySize, Presentation, Sampling};
use std::ffi::c_void;
use std::ptr::null_mut;
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
};
use windows::Win32::Graphics::Direct3D9::IDirect3D9Ex;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_ASYNC_GETDATA_DONOTFLUSH, D3D11_BIND_CONSTANT_BUFFER, D3D11_BUFFER_DESC, D3D11_COMPARISON_NEVER,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CULL_NONE, D3D11_FILL_SOLID, D3D11_FILTER_MIN_MAG_MIP_LINEAR,
    D3D11_FILTER_MIN_MAG_MIP_POINT, D3D11_FLOAT32_MAX, D3D11_QUERY_DESC, D3D11_QUERY_EVENT, D3D11_RASTERIZER_DESC,
    D3D11_RENDER_TARGET_VIEW_DESC, D3D11_RENDER_TARGET_VIEW_DESC_0, D3D11_RTV_DIMENSION_TEXTURE2D, D3D11_SAMPLER_DESC,
    D3D11_SDK_VERSION, D3D11_TEX2D_RTV, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DEFAULT, D3D11_VIEWPORT, ID3D11Buffer,
    ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader, ID3D11Query, ID3D11RasterizerState, ID3D11RenderTargetView,
    ID3D11SamplerState, ID3D11Texture2D, ID3D11VertexShader,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
    DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_FEATURE_PRESENT_ALLOW_TEARING, DXGI_MWA_NO_ALT_ENTER, DXGI_MWA_NO_WINDOW_CHANGES, DXGI_PRESENT,
    DXGI_PRESENT_ALLOW_TEARING, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING, DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter1,
    IDXGIDevice1, IDXGIFactory2, IDXGIFactory5, IDXGISwapChain1,
};
use windows::core::{BOOL, GUID, HRESULT, Interface as _};
use windows_sys::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows_sys::w;

#[cfg(test)]
use super::query::query_done;
#[cfg(test)]
use super::test_hooks::{PRESENTS, READS, RESIZES};
#[cfg(test)]
use crate::d3d9::test_support::pixels_at;
#[cfg(test)]
use neopatch_policy::display::Size;
#[cfg(test)]
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};

/// `CreateDXGIFactory1`. The output only has this type if the GUID is that of `IDXGIFactory5`.
type CreateDxgiFactory1 = unsafe extern "system" fn(*const GUID, *mut Option<IDXGIFactory5>) -> HRESULT;
type D3D11CreateDevice = unsafe extern "system" fn(
    *mut c_void,
    D3D_DRIVER_TYPE,
    HMODULE,
    u32,
    *const D3D_FEATURE_LEVEL,
    u32,
    u32,
    *mut Option<ID3D11Device>,
    *mut D3D_FEATURE_LEVEL,
    *mut Option<ID3D11DeviceContext>,
) -> HRESULT;

const PRESENT_FLAGS: DXGI_PRESENT = DXGI_PRESENT_ALLOW_TEARING;
const CHAIN_FLAGS: DXGI_SWAP_CHAIN_FLAG = DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING;
const CHAIN_FORMAT: DXGI_FORMAT = DXGI_FORMAT_B8G8R8A8_UNORM;
const CHAIN_SRGB_FORMAT: DXGI_FORMAT = DXGI_FORMAT_B8G8R8A8_UNORM_SRGB;

/// The number of buffers for the swap chain. With 2, drawing a frame would have to wait whenever the system is late to replace the last one.
const BUFFERS: u32 = 3;

/// The number of presented frames that may wait to be shown before a present blocks.
const QUEUED_FRAMES: u32 = 2;

/// What a presenter needs from the system.
pub(super) struct System {
    create_device: D3D11CreateDevice,
    /// Direct3D 9's adapter. Surfaces can only be shared between devices of the same adapter,
    /// and Direct3D 11's default may be another one on machines with multiple (e.g. laptops).
    adapter: IDXGIAdapter1,
}

impl System {
    /// Searches for the D3D11 and DXGI libraries, support for presents with tearing, and DXGI's equivalent of `d3d`'s adapter `ordinal`.
    pub(super) fn find(d3d: &IDirect3D9Ex, ordinal: u32) -> Result<Self, Failure> {
        // Only the system's own libraries are loaded.
        // DXGI comes first because Direct3D 11 imports it and takes the one that is already loaded.
        let load = |name| unsafe { LoadLibraryExW(name, null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        let (dxgi, d3d11) = (load(w!("dxgi.dll")), load(w!("d3d11.dll")));
        // SAFETY: The exports with these names have these signatures. They transfer one reference to each object that they output.
        let make_factory = unsafe { module_export::<CreateDxgiFactory1>(dxgi, c"CreateDXGIFactory1") };
        let create_device = unsafe { module_export::<D3D11CreateDevice>(d3d11, c"D3D11CreateDevice") };
        let (Some(make_factory), Some(create_device)) = (make_factory, create_device) else {
            return Err(Failure::without_call("library"));
        };
        let iid = IDXGIFactory5::IID;
        let factory = Failure::of("factory", |factory| {
            unsafe { make_factory(&raw const iid, factory) }.ok()
        })?;
        if !allows_tearing(&factory) {
            return Err(Failure::without_call("tearing"));
        }
        let luid = Failure::at("luid", filled(|luid| unsafe { d3d.GetAdapterLUID(ordinal, luid) }))?;
        let adapter = Failure::at("adapter", unsafe { factory.EnumAdapterByLuid(luid) })?;
        Ok(Self { create_device, adapter })
    }
}

/// Whether the system and the driver support presents with tearing.
fn allows_tearing(factory: &IDXGIFactory5) -> bool {
    let mut allowed = BOOL::default();
    let asked = unsafe {
        factory.CheckFeatureSupport(
            DXGI_FEATURE_PRESENT_ALLOW_TEARING,
            (&raw mut allowed).cast(),
            size_u32::<BOOL>(),
        )
    };
    asked.is_ok() && allowed.as_bool()
}

/// The swap chain's first buffer as a render target.
struct Back {
    /// Writes values as they are.
    stored: [Option<ID3D11RenderTargetView>; 1],
    /// Encodes values to sRGB as they are written. Unlike other fully typed textures, buffers of a swap chain in a UNORM format
    /// may have such a view (see Microsoft's "Converting data for the color space").
    srgb: [Option<ID3D11RenderTargetView>; 1],
}

impl Back {
    /// Both views of `chain`'s first buffer.
    fn new(device: &ID3D11Device, chain: &IDXGISwapChain1) -> Result<Self, HRESULT> {
        let buffer: ID3D11Texture2D = unsafe { chain.GetBuffer(0) }?;
        let srgb = D3D11_RENDER_TARGET_VIEW_DESC {
            Format: CHAIN_SRGB_FORMAT,
            ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_RTV { MipSlice: 0 } },
        };
        let view = |desc| {
            made(|view| unsafe { device.CreateRenderTargetView(&buffer, desc, Some(view)) }).map(|view| [Some(view)])
        };
        Ok(Self {
            stored: view(None)?,
            srgb: view(Some(&raw const srgb))?,
        })
    }
}

/// What the scaler draws with.
struct Drawing {
    vs: ID3D11VertexShader,
    shaders: FilterShaders<ID3D11PixelShader>,
    linear: [Option<ID3D11SamplerState>; 1],
    point: [Option<ID3D11SamplerState>; 1],
    /// The shaders' constant buffer, which holds the plan's [`Sampling`].
    constants: [Option<ID3D11Buffer>; 1],
    raster: ID3D11RasterizerState,
}

impl Drawing {
    fn new(device: &ID3D11Device) -> Result<Self, Failure> {
        let vs = Failure::of("vertex_shader", |vs| unsafe {
            device.CreateVertexShader(&SCALE_VS, None, Some(vs))
        })?;

        let pixel_shader = |stage, code| {
            Failure::of(stage, |shader| unsafe {
                device.CreatePixelShader(code, None, Some(shader))
            })
        };
        let shaders = FilterShaders {
            integer: pixel_shader("integer_shader", &INTEGER_PS)?,
            magnify: pixel_shader("magnify_shader", &MAGNIFY_PS)?,
            minify: pixel_shader("minify_shader", &MINIFY_PS)?,
        };

        let sampler = |filter| {
            // Nothing beyond the picture's edge is sampled.
            let desc = D3D11_SAMPLER_DESC {
                Filter: filter,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MaxAnisotropy: 1,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                MaxLOD: D3D11_FLOAT32_MAX,
                ..Default::default()
            };
            Failure::of("sampler", |sampler| unsafe {
                device.CreateSamplerState(&raw const desc, Some(sampler))
            })
            .map(|sampler| [Some(sampler)])
        };
        let (linear, point) = (
            sampler(D3D11_FILTER_MIN_MAG_MIP_LINEAR)?,
            sampler(D3D11_FILTER_MIN_MAG_MIP_POINT)?,
        );

        let desc = D3D11_BUFFER_DESC {
            ByteWidth: size_u32::<Sampling>(),
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0.cast_unsigned(),
            ..Default::default()
        };
        let constants = Failure::of("constant_buffer", |buffer| unsafe {
            device.CreateBuffer(&raw const desc, None, Some(buffer))
        })
        .map(|buffer| [Some(buffer)])?;

        let desc = D3D11_RASTERIZER_DESC {
            FillMode: D3D11_FILL_SOLID,
            CullMode: D3D11_CULL_NONE,
            DepthClipEnable: true.into(),
            ..Default::default()
        };
        let raster = Failure::of("rasterizer", |raster| unsafe {
            device.CreateRasterizerState(&raw const desc, Some(raster))
        })?;

        Ok(Self { vs, shaders, linear, point, constants, raster })
    }
}

/// The Direct3D 11 device and its context.
// Direct3D 11 defers the destruction of released objects and keeps the ones that are bound to the context.
// So, dropping this unbinds everything and flushes. Anything made on the device and dropped earlier
// is then destroyed before the context and the device.
pub(super) struct Gpu {
    context: ID3D11DeviceContext,
    device: ID3D11Device,
}

impl Gpu {
    /// Creates a Direct3D 11 device on `system`'s adapter. Its feature level is at least 10_0.
    pub(super) fn new(system: &System) -> Result<Self, Failure> {
        // The shaders require at least 10_0.
        let levels = [D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_10_0];
        // The context is asked for afterward, so the call only outputs the device.
        let device = Failure::of("d3d11_device", |device| unsafe {
            (system.create_device)(
                system.adapter.as_raw(),
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT.0,
                levels.as_ptr(),
                levels.len().try_into().unwrap(),
                D3D11_SDK_VERSION,
                device,
                null_mut(),
                null_mut(),
            )
            .ok()
        })?;
        let context = Failure::at("d3d11_context", unsafe { device.GetImmediateContext() })?;
        Ok(Self { context, device })
    }

    pub(super) const fn device(&self) -> &ID3D11Device {
        &self.device
    }

    pub(super) const fn context(&self) -> &ID3D11DeviceContext {
        &self.context
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        unsafe {
            self.context.ClearState();
            self.context.Flush();
        }
    }
}

/// The Direct3D 11 half of a presenter. Includes the device and the DXGI swap chain that it draws frames into.
// `gpu` is the last field, so everything else here is destroyed when it is dropped.
// This frees the window for whatever uses it next; a window can only have one flip-model swap chain at a time.
pub(super) struct Scaler {
    /// `None` during a resize and after a failed resize.
    back: Option<Back>,
    chain: IDXGISwapChain1,
    size: NonEmptySize,
    /// The query for Direct3D 11's last read of a picture.
    read: ID3D11Query,
    /// The checks of `read`. `None` before the first present.
    reading: Option<QueryPoll>,
    drawing: Drawing,
    gpu: Gpu,
}

impl Scaler {
    /// Creates a flip-model swap chain of `size` on `hwnd`, and the shaders and states for scaling pictures into it.
    /// DXGI is told to ignore Alt+Enter and the window's messages.
    pub(super) fn new(gpu: Gpu, hwnd: HWND, size: NonEmptySize) -> Result<Self, Failure> {
        let drawing = Drawing::new(&gpu.device)?;
        let event = D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 };
        let read = Failure::of("event_query_11", |read| unsafe {
            gpu.device.CreateQuery(&raw const event, Some(read))
        })?;
        let dxgi_device = Failure::at("dxgi_device", gpu.device.cast::<IDXGIDevice1>())?;
        let adapter = Failure::at("dxgi_adapter", unsafe { dxgi_device.GetAdapter() })?;
        let factory = Failure::at("dxgi_factory", unsafe { adapter.GetParent::<IDXGIFactory2>() })?;

        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: size.w.get(),
            Height: size.h.get(),
            Format: CHAIN_FORMAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: BUFFERS,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: CHAIN_FLAGS.0.cast_unsigned(),
            ..Default::default()
        };
        let chain = Failure::at("swap_chain", unsafe {
            factory.CreateSwapChainForHwnd(&gpu.device, hwnd, &raw const desc, None, None)
        })?;

        // DXGI requires this to come after the swap chain's creation and to use the same factory.
        note_failure("MakeWindowAssociation", unsafe {
            factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER | DXGI_MWA_NO_WINDOW_CHANGES)
        });
        note_failure("SetMaximumFrameLatency", unsafe {
            dxgi_device.SetMaximumFrameLatency(QUEUED_FRAMES)
        });
        note_failure("SetGPUThreadPriority", unsafe {
            dxgi_device.SetGPUThreadPriority(GPU_THREAD_PRIORITY)
        });

        // If this fails, then the swap chain is released before `gpu`, which flushes.
        let back = Failure::at("back_buffer", Back::new(&gpu.device, &chain))?;

        Ok(Self {
            back: Some(back),
            chain,
            size,
            read,
            reading: None,
            drawing,
            gpu,
        })
    }

    pub(super) const fn gpu(&self) -> &Gpu {
        &self.gpu
    }

    /// The swap chain's size.
    pub(super) const fn size(&self) -> NonEmptySize {
        self.size
    }

    /// Draws `picture` into the back buffer at `p`'s blit rectangle with `p`'s filter. Does nothing if there is no back buffer.
    /// `p` must be planned for a framebuffer of the picture's size.
    pub(super) fn draw(&self, picture: &Picture, p: &Presentation) {
        const BLACK: [f32; 4] = [0., 0., 0., 1.];

        let (Some(back), context, drawing) = (&self.back, &self.gpu.context, &self.drawing) else {
            return;
        };
        #[expect(clippy::cast_precision_loss, reason = "coordinates are small enough to be exact")]
        let viewport = D3D11_VIEWPORT {
            TopLeftX: p.blit.x as f32,
            TopLeftY: p.blit.y as f32,
            Width: p.blit.w as f32,
            Height: p.blit.h as f32,
            MinDepth: 0.,
            MaxDepth: 1.,
        };
        let shader = drawing.shaders.get(p.filter);
        let (source, target, sampler) = if p.filter.blends() {
            (picture.decoded(context), &back.srgb, &drawing.linear)
        } else {
            (picture.stored(), &back.stored, &drawing.point)
        };
        unsafe {
            // A flip-model present unbinds the buffer, so it is bound for each frame.
            context.OMSetRenderTargets(Some(target), None);
            if p.has_bars() {
                // Uncovered areas are cleared to black because a flip-model back buffer holds an older frame or nothing.
                context.ClearRenderTargetView(target[0].as_ref(), &BLACK);
            }
            context.RSSetViewports(Some(&[viewport]));
            context.RSSetState(&drawing.raster);
            context.IASetInputLayout(None);
            context.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            let constants = &drawing.constants;
            context.UpdateSubresource(constants[0].as_deref(), 0, None, (&raw const p.sampling).cast(), 0, 0);
            context.VSSetConstantBuffers(0, Some(constants));
            context.PSSetConstantBuffers(0, Some(constants));
            context.VSSetShader(&drawing.vs, None);
            context.PSSetShader(shader, None);
            context.PSSetShaderResources(0, Some(source));
            context.PSSetSamplers(0, Some(sampler));
            context.Draw(3, 0);
            // The context must not keep a reference to the picture, which has Direct3D 11's last reference to the shared texture.
            context.PSSetShaderResources(0, Some(&[None]));
        }
    }

    /// Checks once whether Direct3D 11 is done with everything drawn before the last present, including the read of the picture.
    /// Returns an error if the device failed or the time limit is reached.
    pub(super) fn read_done(&mut self) -> Result<bool, HRESULT> {
        let Some(poll) = &mut self.reading else {
            return Ok(true);
        };
        poll.check(now(), |flush| ask(&self.read, &self.gpu.context, flush))
    }

    /// Waits until Direct3D 11 is done with everything drawn before the last present.
    #[cfg(test)]
    pub(super) fn wait_read(&self) {
        while !query_done(ask(&self.read, &self.gpu.context, true)).unwrap() {}
    }

    /// Marks everything drawn so far for [`Self::read_done`], then presents the back buffer.
    /// The present sends the mark to the GPU, so checks of it do not have to flush.
    pub(super) fn present(&mut self) -> HRESULT {
        self.reading = Some(QueryPoll::new(now()));
        unsafe { self.gpu.context.End(&self.read) };
        #[cfg(test)]
        if let Err(refusal) = PRESENTS.check() {
            return refusal;
        }
        // Tearing requires a sync interval of 0.
        unsafe { self.chain.Present(0, PRESENT_FLAGS) }
    }

    /// Resizes the swap chain's buffers to `size`. If this fails, then there is no back buffer and the swap chain can only be released.
    pub(super) fn resize(&mut self, size: NonEmptySize) -> Result<(), HRESULT> {
        // All references to the buffers must be dropped before resizing.
        unsafe { self.gpu.context.OMSetRenderTargets(None, None) };
        self.back = None;

        #[cfg(test)]
        RESIZES.check()?;

        unsafe {
            self.chain
                .ResizeBuffers(0, size.w.get(), size.h.get(), DXGI_FORMAT_UNKNOWN, CHAIN_FLAGS)
        }?;
        self.size = size;
        self.back = Some(Back::new(&self.gpu.device, &self.chain)?);
        Ok(())
    }

    /// The back buffer's pixels (`0xAARRGGBB`, row by row).
    #[cfg(test)]
    pub(super) fn read_back(&self) -> Vec<u32> {
        let back: ID3D11Texture2D = unsafe { self.chain.GetBuffer(0) }.unwrap();
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { back.GetDesc(&raw mut desc) };
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0.cast_unsigned();
        desc.MiscFlags = 0;
        let staging =
            made(|staging| unsafe { self.gpu.device.CreateTexture2D(&raw const desc, None, Some(staging)) }).unwrap();
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            self.gpu.context.CopyResource(&staging, &back);
            self.gpu
                .context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&raw mut mapped))
        }
        .unwrap();
        let size = Size { w: desc.Width, h: desc.Height };
        // SAFETY: A mapped texture's rows are `RowPitch` bytes apart, and each row holds `size.w` 4-byte pixels.
        let pixels = unsafe { pixels_at(mapped.pData.cast(), mapped.RowPitch as usize, size) };
        unsafe { self.gpu.context.Unmap(&staging, 0) };
        pixels
    }
}

/// The answer of `query` on `context`. This does not wait.
fn ask(query: &ID3D11Query, context: &ID3D11DeviceContext, flush: bool) -> HRESULT {
    #[cfg(test)]
    if let Err(not_yet) = READS.check() {
        return not_yet;
    }

    let flags = if flush { 0 } else { D3D11_ASYNC_GETDATA_DONOTFLUSH.0 };
    // This uses the vtable because the binding's method does not distinguish `S_FALSE` from other successes.
    unsafe { (context.vtable().GetData)(context.as_raw(), query.as_raw(), null_mut(), 0, flags.cast_unsigned()) }
}
