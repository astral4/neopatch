//! Utilities for Direct3D 9 tests.

use crate::d3d9::failure::{filled, made};
use crate::d3d9::shaders::MINIFY_PS9;
use crate::d3d9::try_create_ex;
use crate::test_support::create_window;
use neopatch_policy::config::Scaling;
use neopatch_policy::display::{Filter, NonEmptySize, Presentation, Rect, Size};
use std::cmp::max;
use std::ffi::c_void;
use std::iter::zip;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, Ordering};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct3D9::{
    D3D_SDK_VERSION, D3DBLEND_ONE, D3DBLEND_ZERO, D3DBLENDOP_REVSUBTRACT, D3DCMP_NEVER,
    D3DCREATE_HARDWARE_VERTEXPROCESSING, D3DCREATE_MULTITHREADED, D3DCULL_CW, D3DDEVTYPE_HAL, D3DFILL_WIREFRAME,
    D3DFMT_X8R8G8B8, D3DFOG_LINEAR, D3DFORMAT, D3DFVF_DIFFUSE, D3DFVF_TEX1, D3DFVF_XYZ, D3DMULTISAMPLE_NONE,
    D3DPOOL_DEFAULT, D3DPOOL_SYSTEMMEM, D3DPRESENT_INTERVAL_IMMEDIATE, D3DPRESENT_PARAMETERS, D3DRENDERSTATETYPE,
    D3DRS_ALPHABLENDENABLE, D3DRS_ALPHAFUNC, D3DRS_ALPHAREF, D3DRS_ALPHATESTENABLE, D3DRS_BLENDOP, D3DRS_CLIPPING,
    D3DRS_CLIPPLANEENABLE, D3DRS_COLORWRITEENABLE, D3DRS_CULLMODE, D3DRS_DESTBLEND, D3DRS_DITHERENABLE, D3DRS_FILLMODE,
    D3DRS_FOGCOLOR, D3DRS_FOGENABLE, D3DRS_FOGEND, D3DRS_FOGSTART, D3DRS_FOGTABLEMODE, D3DRS_FOGVERTEXMODE,
    D3DRS_LIGHTING, D3DRS_MULTISAMPLEMASK, D3DRS_SCISSORTESTENABLE, D3DRS_SEPARATEALPHABLENDENABLE, D3DRS_SHADEMODE,
    D3DRS_SPECULARENABLE, D3DRS_SRCBLEND, D3DRS_SRGBWRITEENABLE, D3DRS_STENCILENABLE, D3DRS_STENCILFUNC,
    D3DRS_TEXTUREFACTOR, D3DRS_WRAP0, D3DRS_WRAP1, D3DRS_ZENABLE, D3DRS_ZFUNC, D3DRS_ZWRITEENABLE, D3DSAMP_ADDRESSU,
    D3DSAMP_ADDRESSV, D3DSAMP_BORDERCOLOR, D3DSAMP_MAGFILTER, D3DSAMP_MINFILTER, D3DSAMP_MIPFILTER,
    D3DSAMP_MIPMAPLODBIAS, D3DSAMP_SRGBTEXTURE, D3DSAMPLERSTATETYPE, D3DSHADE_FLAT, D3DSWAPEFFECT_DISCARD,
    D3DTADDRESS_BORDER, D3DTADDRESS_WRAP, D3DTEXF_LINEAR, D3DTEXF_POINT, D3DTEXTURESTAGESTATETYPE, D3DTOP_DISABLE,
    D3DTSS_COLOROP, D3DTSS_TEXCOORDINDEX, D3DTSS_TEXTURETRANSFORMFLAGS, D3DTTFF_COUNT2, D3DTTFF_PROJECTED,
    D3DVIEWPORT9, D3DWRAPCOORD_0, D3DWRAPCOORD_1, IDirect3D9Ex, IDirect3DDevice9, IDirect3DDevice9Ex,
    IDirect3DSurface9,
};
use windows::core::{HRESULT, Interface};
use windows_sys::Win32::Foundation::HWND as RawHwnd;
use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
use windows_sys::Win32::UI::WindowsAndMessaging::{WS_POPUP, WS_VISIBLE};
use windows_sys::w;

/// A picture where every pixel differs, as rows of `0xFFRRGGBB`. Red increases to the right and green increases downward
/// to detect flips and shifts. Blue alternates between pixels to detect sampling at an offset of less than a pixel.
pub(super) fn pattern(size: Size) -> Vec<u32> {
    let step = |n, of| n * 255 / max(of - 1, 1);
    (0..size.h)
        .flat_map(|y| {
            (0..size.w).map(move |x| {
                let blue = if (x + y) % 2 == 0 { 0x40 } else { 0xc0 };
                0xff00_0000 | (step(x, size.w) << 16) | (step(y, size.h) << 8) | blue
            })
        })
        .collect()
}

/// An answer that a test injects into calls to Direct3D.
pub(super) struct Refusal {
    /// Number of calls left to refuse.
    left: AtomicU32,
    error: HRESULT,
}

impl Refusal {
    pub(super) const fn new(error: HRESULT) -> Self {
        Self { left: AtomicU32::new(0), error }
    }

    /// Refuses the next `count` calls instead of any others.
    pub(super) fn refuse_next(&self, count: u32) {
        self.left.store(count, Ordering::Relaxed);
    }

    /// Sets whether to refuse all calls.
    pub(super) fn set(&self, refused: bool) {
        self.refuse_next(if refused { u32::MAX } else { 0 });
    }

    /// Called before each of the calls. Returns the injected answer as an error if this one is refused.
    pub(super) fn check(&self) -> Result<(), HRESULT> {
        let left = self
            .left
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |left| left.checked_sub(1));
        if left.is_ok() { Err(self.error) } else { Ok(()) }
    }
}

/// A real `IDirect3D9Ex`.
pub(super) fn direct3d() -> IDirect3D9Ex {
    unsafe { LoadLibraryW(w!("d3d9.dll")) };
    unsafe { try_create_ex(D3D_SDK_VERSION) }.expect(
        "Direct3D 9Ex is not present (use EGL with the null driver, or try NEOPATCH_WINE_GRAPHICS=mac on macOS)",
    )
}

/// A visible top-level window with a client area of `size`.
pub(super) fn game_window(size: Size) -> RawHwnd {
    create_window(
        w!("STATIC"),
        0,
        WS_POPUP | WS_VISIBLE,
        Rect { x: 0, y: 0, w: size.w, h: size.h },
    )
}

/// A windowed Direct3D 9Ex device with the focus window `focus` and a swap chain of `size` on `window`.
pub(super) fn device(d3d: &IDirect3D9Ex, focus: RawHwnd, window: RawHwnd, size: Size) -> IDirect3DDevice9Ex {
    let mut pp = D3DPRESENT_PARAMETERS {
        BackBufferWidth: size.w,
        BackBufferHeight: size.h,
        BackBufferFormat: D3DFMT_X8R8G8B8,
        BackBufferCount: 1,
        SwapEffect: D3DSWAPEFFECT_DISCARD,
        hDeviceWindow: HWND(window),
        Windowed: true.into(),
        PresentationInterval: D3DPRESENT_INTERVAL_IMMEDIATE.cast_unsigned(),
        ..Default::default()
    };
    let flags = (D3DCREATE_HARDWARE_VERTEXPROCESSING | D3DCREATE_MULTITHREADED).cast_unsigned();
    made(|dev| unsafe { d3d.CreateDeviceEx(0, D3DDEVTYPE_HAL, HWND(focus), flags, &raw mut pp, null_mut(), dev) })
        .unwrap()
}

fn render_target(dev: &IDirect3DDevice9Ex, size: Size, format: D3DFORMAT, lockable: bool) -> IDirect3DSurface9 {
    made(|target| unsafe {
        dev.CreateRenderTarget(
            size.w,
            size.h,
            format,
            D3DMULTISAMPLE_NONE,
            0,
            lockable,
            target,
            null_mut(),
        )
    })
    .unwrap()
}

/// A black render target of `size` in place of a swap chain's back buffer.
pub(super) fn back_buffer(dev: &IDirect3DDevice9Ex, size: Size) -> IDirect3DSurface9 {
    let target = render_target(dev, size, D3DFMT_X8R8G8B8, false);
    unsafe { dev.ColorFill(&target, null(), 0xff00_0000) }.unwrap();
    target
}

/// Converts an sRGB-encoded channel (0 to 255) to light (0 to 1).
fn decode(c: f64) -> f64 {
    let v = c / 255.;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// Converts light (0 to 1) to an sRGB-encoded channel (0 to 255).
fn encode(l: f64) -> f64 {
    255. * if l <= 0.003_130_8 {
        l * 12.92
    } else {
        1.055 * l.powf(1. / 2.4) - 0.055
    }
}

/// The color channels of a `0xXXRRGGBB` pixel.
fn channels(pixel: u32) -> [f64; 3] {
    [16, 8, 0].map(|shift| f64::from((pixel >> shift) & 0xff))
}

/// The placement of a [`PICTURE`]-sized picture in a swap chain of size `swap`.
pub(super) fn placed(swap: Size, scaling: Scaling) -> Presentation {
    Presentation::new(
        NonEmptySize::new(swap).unwrap(),
        NonEmptySize::new(PICTURE).unwrap(),
        scaling,
    )
}

/// The expected pixel at `(x, y)` of a swap chain where the [`PICTURE`]-sized picture `source` is drawn into `blit`.
/// This is black outside of `blit`. Inside, it is the mean light of the texels covered by the pixel,
/// weighted by how much of the pixel each one covers. This applies to every [`Filter`].
fn expected(source: &[u32], blit: Rect, x: u32, y: u32) -> [f64; 3] {
    let fb = PICTURE;
    let (left, top, right, bottom) = blit.edges();
    let (px, py) = (i64::from(x), i64::from(y));
    if px < i64::from(left) || px >= i64::from(right) || py < i64::from(top) || py >= i64::from(bottom) {
        return [0.; 3];
    }

    let texel = |tx, ty| {
        // Samplers clamp coordinates to the picture.
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let at = |t: f64, side| t.clamp(0., f64::from(side - 1)) as usize;
        channels(source[at(ty, fb.h) * fb.w as usize + at(tx, fb.w)])
    };
    // The texels covered by a pixel along one axis, with the fraction of the pixel covered by each.
    let along = |at, start, side, span| {
        let per_pixel = f64::from(side) / f64::from(span);
        let from = (f64::from(at) - f64::from(start)) * per_pixel;
        let to = from + per_pixel;
        (0..)
            .map(move |i| from.floor() + f64::from(i))
            .take_while(move |&t| t < to)
            .map(move |t| (t, (f64::min(to, t + 1.) - f64::max(from, t)) / per_pixel))
    };

    let mut mean = [0.; 3];
    for (ty, wy) in along(y, top, fb.h, blit.h) {
        for (tx, wx) in along(x, left, fb.w, blit.w) {
            for (m, c) in zip(&mut mean, texel(tx, ty)) {
                *m += decode(c) * wx * wy;
            }
        }
    }
    mean.map(encode)
}

/// The largest channel difference between the pixels `shown` in a swap chain and the expected ones, and the position of that pixel.
pub(super) fn worst(shown: &[u32], source: &[u32], p: &Presentation) -> (f64, u32, u32) {
    let swap = p.swap_chain.get();
    assert_eq!(shown.len(), (swap.w * swap.h) as usize);
    let mut worst = (0., 0, 0);
    for y in 0..swap.h {
        for x in 0..swap.w {
            let want = expected(source, p.blit, x, y);
            let got = channels(shown[(y * swap.w + x) as usize]);
            let gap = (0..3).map(|i| (want[i] - got[i]).abs()).fold(0., f64::max);
            if gap > worst.0 {
                worst = (gap, x, y);
            }
        }
    }
    worst
}

/// The largest channel difference between the mean of the pixels `shown` in the blit's rectangle and the expected mean.
/// This is used for pictures below half the size, where the 4 taps of [`Filter::Minify`] don't reach every texel covered by a pixel.
fn brightness_gap(shown: &[u32], source: &[u32], p: &Presentation) -> f64 {
    let (left, top, right, bottom) = p.blit.edges();
    let mut got = [0.; 3];
    let mut want = [0.; 3];
    let mut count = 0.;
    for y in u32::try_from(top).unwrap_or(0)..u32::try_from(bottom).unwrap_or(0) {
        for x in u32::try_from(left).unwrap_or(0)..u32::try_from(right).unwrap_or(0) {
            let shown = channels(shown[(y * p.swap_chain.w.get() + x) as usize]);
            let wanted = expected(source, p.blit, x, y);
            for i in 0..3 {
                got[i] += shown[i];
                want[i] += wanted[i];
            }
            count += 1.;
        }
    }
    (0..3).map(|i| (got[i] - want[i]).abs() / count).fold(0., f64::max)
}

/// The size of the picture that scaling is checked on.
pub(super) const PICTURE: Size = Size { w: 64, h: 48 };

/// Swap chain sizes to draw the picture into, with the scaling and the expected filter.
const CASES: [(Size, Scaling, Filter); 15] = [
    (Size { w: 640, h: 480 }, Scaling::Fit, Filter::Integer),
    (Size { w: 64, h: 48 }, Scaling::Fit, Filter::Integer),
    // Different whole factors per axis.
    (Size { w: 128, h: 144 }, Scaling::Stretch, Filter::Integer),
    // Only one axis is scaled.
    (Size { w: 64, h: 72 }, Scaling::Stretch, Filter::Magnify),
    // Bars above and below.
    (Size { w: 700, h: 600 }, Scaling::Fit, Filter::Magnify),
    // Bars on all sides.
    (Size { w: 400, h: 400 }, Scaling::Integer, Filter::Integer),
    (Size { w: 300, h: 500 }, Scaling::Stretch, Filter::Magnify),
    // The same factors as 1280x960 and 640x480 on a 1080p display.
    (Size { w: 72, h: 54 }, Scaling::Fit, Filter::Magnify),
    (Size { w: 144, h: 108 }, Scaling::Fit, Filter::Magnify),
    // One axis grows while the other shrinks.
    (Size { w: 96, h: 40 }, Scaling::Stretch, Filter::Minify),
    // Off by 1 pixel per axis.
    (Size { w: 65, h: 49 }, Scaling::Stretch, Filter::Magnify),
    (Size { w: 63, h: 47 }, Scaling::Stretch, Filter::Minify),
    // Smaller than the picture, down to half the size.
    (Size { w: 53, h: 40 }, Scaling::Fit, Filter::Minify),
    (Size { w: 48, h: 36 }, Scaling::Fit, Filter::Minify),
    (Size { w: 32, h: 24 }, Scaling::Fit, Filter::Minify),
];

/// A swap chain below half the picture's size. Each pixel covers more texels than the 4 taps of [`Filter::Minify`] reach.
const BELOW_HALF: Size = Size { w: 24, h: 18 };

/// The largest allowed channel difference under `filter`.
pub(super) const fn tolerance(filter: Filter) -> f64 {
    // GPUs weight the texels of a linear tap in steps of 1/256, and `Filter::Minify` adds up 4 taps.
    // `Filter::Integer` must be exact except for rounding in our own arithmetic.
    match filter {
        Filter::Integer => 0.001,
        Filter::Magnify | Filter::Minify => 3.,
    }
}

/// Whether column `x` of [`lines`] is white.
const fn is_line(x: u32) -> bool {
    x % 8 == 3
}

/// A black picture of `size` with white columns that are 1 texel wide.
pub(super) fn lines(size: Size) -> Vec<u32> {
    let column = |x| if is_line(x) { 0xffff_ffff } else { 0xff00_0000 };
    (0..size.h).flat_map(|_| (0..size.w).map(column)).collect()
}

/// The light of each line of [`lines`] in the swap chain's middle row, as a fraction of the light expected for the line's width.
fn line_light(shown: &[u32], p: &Presentation) -> Vec<f64> {
    let (left, top, right, _) = p.blit.edges();
    let [left, top, right] = [left, top, right].map(i64::from);
    let row = top + i64::from(p.blit.h / 2);
    let scale = f64::from(p.blit.w) / f64::from(PICTURE.w);

    let pixel = |x| {
        let at = usize::try_from(row * i64::from(p.swap_chain.w.get()) + x).expect("on the swap chain");
        decode(channels(shown[at])[1])
    };

    (0..PICTURE.w)
        .filter(|&column| is_line(column))
        .map(|column| {
            let (from, to) = (f64::from(column) * scale, f64::from(column + 1) * scale);
            #[expect(clippy::cast_possible_truncation)]
            let (first, last) = (from.floor() as i64 - 1, to.ceil() as i64 + 1);
            let span = i64::max(left + first, left)..i64::min(left + last, right);
            span.map(pixel).sum::<f64>() / scale
        })
        .collect()
}

/// Checks a scaling implementation on the picture `source`. `draw` draws it as planned and returns the swap chain's pixels.
/// Every pixel must be within the filter's [`tolerance`] for all [`CASES`]. Below half the size, only the brightness is checked.
pub(super) fn check_picture(source: &[u32], mut draw: impl FnMut(&Presentation) -> Vec<u32>) {
    /// The largest allowed difference in the mean of a channel below half the size, where [`Filter::Minify`] is not exact.
    const BRIGHTNESS_ALLOWED: f64 = 3.;

    for (swap, scaling, filter) in CASES {
        let p = placed(swap, scaling);
        assert_eq!(p.filter, filter, "{swap} {scaling:?}");
        let (gap, x, y) = worst(&draw(&p), source, &p);
        assert!(
            gap <= tolerance(filter),
            "{swap} {scaling:?}: off by {gap} at {x},{y} of {}",
            p.blit
        );
    }
    let p = placed(BELOW_HALF, Scaling::Fit);
    let gap = brightness_gap(&draw(&p), source, &p);
    assert!(gap <= BRIGHTNESS_ALLOWED, "{BELOW_HALF}: brightness off by {gap}");
}

/// Checks that a scaling implementation averages light instead of stored values. `draw` draws [`lines`] as planned
/// and returns the swap chain's pixels. Every line must keep its light for all [`CASES`] regardless of its position.
pub(super) fn check_lines(mut draw: impl FnMut(&Presentation) -> Vec<u32>) {
    /// The largest allowed light difference. Blending stored values instead of light would lose up to half of a line's light.
    const LINE_LIGHT_ALLOWED: f64 = 0.03;

    for (swap, scaling, _) in CASES {
        let p = placed(swap, scaling);
        for (at, light) in line_light(&draw(&p), &p).into_iter().enumerate() {
            assert!(
                (light - 1.).abs() <= LINE_LIGHT_ALLOWED,
                "{swap} {scaling:?}: line {at} gives off {light:.3} of its light"
            );
        }
    }
}

/// A lockable render target of `size` and `format` that contains `pixels`. `P` must have the size of a pixel in `format`.
pub(super) fn owned_target<P: Copy>(
    dev: &IDirect3DDevice9Ex,
    size: Size,
    format: D3DFORMAT,
    pixels: &[P],
) -> IDirect3DSurface9 {
    assert_eq!(pixels.len(), (size.w * size.h) as usize);
    let rt = render_target(dev, size, format, true);
    let locked = filled(|locked| unsafe { rt.LockRect(locked, null(), 0) }).unwrap();
    let (bits, pitch) = (locked.pBits.cast::<u8>(), usize::try_from(locked.Pitch).unwrap());
    for (y, row) in pixels.chunks_exact(size.w as usize).enumerate() {
        // SAFETY: The rows of a locked surface are `pitch` bytes apart and each holds `size.w` pixels of the format.
        unsafe {
            row.as_ptr()
                .cast::<u8>()
                .copy_to_nonoverlapping(bits.add(y * pitch), size_of_val(row));
        };
    }
    unsafe { rt.UnlockRect() }.unwrap();
    rt
}

/// Reads the pixels of a locked or mapped surface in a 32-bit format as rows of `0xAARRGGBB`.
///
/// # Safety
///
/// `bits` must be readable for `size.h` rows that are `pitch` bytes apart, each with `size.w` 4-byte pixels.
pub(super) unsafe fn pixels_at(bits: *const u8, pitch: usize, size: Size) -> Vec<u32> {
    let (w, h) = (size.w as usize, size.h as usize);
    let mut pixels = Vec::with_capacity(w * h);
    for y in 0..h {
        // SAFETY: Guaranteed by the caller.
        let row = unsafe { bits.add(y * pitch) };
        pixels.extend((0..w).map(|x| u32::from_le_bytes(unsafe { row.add(x * 4).cast::<[u8; 4]>().read() })));
    }
    pixels
}

/// Reads the pixels of `surface`, a render target of `size` in `X8R8G8B8`.
pub(super) fn read_target(dev: &IDirect3DDevice9Ex, surface: &IDirect3DSurface9, size: Size) -> Vec<u32> {
    let plain = made(|plain| unsafe {
        dev.CreateOffscreenPlainSurface(size.w, size.h, D3DFMT_X8R8G8B8, D3DPOOL_SYSTEMMEM, plain, null_mut())
    })
    .unwrap();
    unsafe { dev.GetRenderTargetData(surface, &plain) }.unwrap();
    let locked = filled(|locked| unsafe { plain.LockRect(locked, null(), 0) }).unwrap();
    let pitch = usize::try_from(locked.Pitch).unwrap();
    // SAFETY: The rows of a locked surface are `pitch` bytes apart and each holds `size.w` 4-byte pixels.
    let pixels = unsafe { pixels_at(locked.pBits.cast(), pitch, size) };
    unsafe { plain.UnlockRect() }.unwrap();
    pixels
}

/// Sets states and bindings on `dev` that a game could leave behind and would affect a picture drawn with them.
/// All of them are far from their defaults. If `fog` is `true`, then the fog paints everything red.
/// The render target and depth buffer are unchanged.
pub(super) fn hostile(dev: &IDirect3DDevice9, fog: bool) {
    let f = |v: f32| v.to_bits();
    let render = [
        (D3DRS_ZENABLE, 1),
        (D3DRS_ZWRITEENABLE, 1),
        (D3DRS_ZFUNC, D3DCMP_NEVER.0.cast_unsigned()),
        (D3DRS_ALPHATESTENABLE, 1),
        (D3DRS_ALPHAREF, 0xff),
        (D3DRS_ALPHAFUNC, D3DCMP_NEVER.0.cast_unsigned()),
        (D3DRS_ALPHABLENDENABLE, 1),
        (D3DRS_SRCBLEND, D3DBLEND_ZERO.0.cast_unsigned()),
        (D3DRS_DESTBLEND, D3DBLEND_ONE.0.cast_unsigned()),
        (D3DRS_BLENDOP, D3DBLENDOP_REVSUBTRACT.0.cast_unsigned()),
        (D3DRS_SEPARATEALPHABLENDENABLE, 1),
        (D3DRS_FOGENABLE, fog.into()),
        (D3DRS_FOGCOLOR, 0xffff_0000),
        (D3DRS_FOGTABLEMODE, D3DFOG_LINEAR.0.cast_unsigned()),
        (D3DRS_FOGVERTEXMODE, D3DFOG_LINEAR.0.cast_unsigned()),
        // The fog ends before the picture's depth of 0, so it covers everything.
        (D3DRS_FOGSTART, f(-2.)),
        (D3DRS_FOGEND, f(-1.)),
        (D3DRS_STENCILENABLE, 1),
        (D3DRS_STENCILFUNC, D3DCMP_NEVER.0.cast_unsigned()),
        (D3DRS_SCISSORTESTENABLE, 1),
        (D3DRS_CLIPPLANEENABLE, 1),
        (D3DRS_CLIPPING, 0),
        (D3DRS_CULLMODE, D3DCULL_CW.0.cast_unsigned()),
        (D3DRS_FILLMODE, D3DFILL_WIREFRAME.0.cast_unsigned()),
        // Only `D3DCOLORWRITEENABLE_RED`.
        (D3DRS_COLORWRITEENABLE, 1),
        (D3DRS_SRGBWRITEENABLE, 1),
        (D3DRS_DITHERENABLE, 1),
        (D3DRS_SHADEMODE, D3DSHADE_FLAT.0.cast_unsigned()),
        (D3DRS_SPECULARENABLE, 1),
        (D3DRS_MULTISAMPLEMASK, 0),
        (D3DRS_WRAP0, D3DWRAPCOORD_0.cast_unsigned()),
        (D3DRS_WRAP1, (D3DWRAPCOORD_0 | D3DWRAPCOORD_1).cast_unsigned()),
        (D3DRS_LIGHTING, 1),
        (D3DRS_TEXTUREFACTOR, 0x1234_5678),
    ];
    let sampler = [
        (D3DSAMP_ADDRESSU, D3DTADDRESS_BORDER.0.cast_unsigned()),
        (D3DSAMP_ADDRESSV, D3DTADDRESS_WRAP.0.cast_unsigned()),
        (D3DSAMP_BORDERCOLOR, 0xffff_00ff),
        (D3DSAMP_MAGFILTER, D3DTEXF_POINT.0.cast_unsigned()),
        (D3DSAMP_MINFILTER, D3DTEXF_POINT.0.cast_unsigned()),
        (D3DSAMP_MIPFILTER, D3DTEXF_LINEAR.0.cast_unsigned()),
        (D3DSAMP_MIPMAPLODBIAS, f(2.)),
        (D3DSAMP_SRGBTEXTURE, 1),
    ];
    let stage = [
        (0, D3DTSS_COLOROP, D3DTOP_DISABLE.0.cast_unsigned()),
        (0, D3DTSS_TEXCOORDINDEX, 1),
        (1, D3DTSS_TEXCOORDINDEX, 0),
        (2, D3DTSS_TEXCOORDINDEX, 0),
        (
            0,
            D3DTSS_TEXTURETRANSFORMFLAGS,
            (D3DTTFF_COUNT2.0 | D3DTTFF_PROJECTED.0).cast_unsigned(),
        ),
    ];
    unsafe {
        for (state, value) in render {
            dev.SetRenderState(state, value).unwrap();
        }
        for (state, value) in sampler {
            dev.SetSamplerState(0, state, value).unwrap();
        }
        for (at, state, value) in stage {
            dev.SetTextureStageState(at, state, value).unwrap();
        }
    }
    bind_hostile(dev);
}

/// Binds textures, a vertex buffer, a shader, etc. for [`hostile`]. The viewport and scissor rectangle are far from the picture.
fn bind_hostile(dev: &IDirect3DDevice9) {
    let other =
        made(|other| unsafe { dev.CreateTexture(4, 4, 1, 0, D3DFMT_X8R8G8B8, D3DPOOL_DEFAULT, other, null_mut()) })
            .unwrap();
    let stream =
        made(|stream| unsafe { dev.CreateVertexBuffer(256, 0, 0, D3DPOOL_DEFAULT, stream, null_mut()) }).unwrap();
    let shader = unsafe { dev.CreatePixelShader(MINIFY_PS9.as_ptr()) }.unwrap();
    let viewport = D3DVIEWPORT9 {
        X: 3,
        Y: 4,
        Width: 5,
        Height: 6,
        MinZ: 0.25,
        MaxZ: 0.75,
    };
    let scissor = RECT { left: 1, top: 1, right: 2, bottom: 2 };
    let plane = [1f32, 0., 0., -1e6];
    let constant = [1f32, 2., 3., 4.];
    unsafe {
        dev.SetTexture(0, &other).unwrap();
        dev.SetTexture(1, &other).unwrap();
        // The offset is 0, as in all supported games. On DXVK, the scaling pass does not restore other offsets.
        dev.SetStreamSource(0, &stream, 0, 24).unwrap();
        dev.SetFVF(D3DFVF_XYZ | D3DFVF_DIFFUSE | D3DFVF_TEX1).unwrap();
        dev.SetPixelShader(&shader).unwrap();
        dev.SetPixelShaderConstantF(0, constant.as_ptr(), 1).unwrap();
        dev.SetClipPlane(0, plane.as_ptr()).unwrap();
        dev.SetViewport(&raw const viewport).unwrap();
        dev.SetScissorRect(&raw const scissor).unwrap();
    }
}

/// Every state of `dev` that a game can set and a draw can change. Objects are represented by their address.
fn snapshot(dev: &IDirect3DDevice9) -> Vec<(String, u64)> {
    let address = |raw: Option<*mut c_void>| raw.map_or(0, |p| p.addr() as u64);
    let mut out = Vec::new();
    unsafe {
        for state in 1..=209 {
            let mut value = 0xdead_beef;
            _ = dev.GetRenderState(D3DRENDERSTATETYPE(state), &raw mut value);
            out.push((format!("render state {state}"), value.into()));
        }
        for sampler in 0..16 {
            for state in 1..=13 {
                let mut value = 0xdead_beef;
                _ = dev.GetSamplerState(sampler, D3DSAMPLERSTATETYPE(state), &raw mut value);
                out.push((format!("sampler {sampler} state {state}"), value.into()));
            }
        }
        for stage in 0..8 {
            for state in 1..=32 {
                let mut value = 0xdead_beef;
                _ = dev.GetTextureStageState(stage, D3DTEXTURESTAGESTATETYPE(state), &raw mut value);
                out.push((format!("stage {stage} state {state}"), value.into()));
            }
        }
        let mut viewport = D3DVIEWPORT9::default();
        _ = dev.GetViewport(&raw mut viewport);
        let D3DVIEWPORT9 { X, Y, Width, Height, MinZ, MaxZ } = viewport;
        for (what, value) in [("x", X), ("y", Y), ("width", Width), ("height", Height)] {
            out.push((format!("viewport {what}"), value.into()));
        }
        out.push(("viewport min z".into(), MinZ.to_bits().into()));
        out.push(("viewport max z".into(), MaxZ.to_bits().into()));
        let mut scissor = RECT::default();
        _ = dev.GetScissorRect(&raw mut scissor);
        for (what, value) in [
            ("left", scissor.left),
            ("top", scissor.top),
            ("right", scissor.right),
            ("bottom", scissor.bottom),
        ] {
            out.push((format!("scissor {what}"), value.cast_unsigned().into()));
        }
        out.push((
            "render target 0".into(),
            address(dev.GetRenderTarget(0).ok().map(|s| s.as_raw())),
        ));
        out.push((
            "depth buffer".into(),
            address(dev.GetDepthStencilSurface().ok().map(|s| s.as_raw())),
        ));
        for stage in 0..16 {
            out.push((
                format!("texture {stage}"),
                address(dev.GetTexture(stage).ok().map(|t| t.as_raw())),
            ));
        }
        let (mut stream, mut offset, mut stride) = (None, 0, 0);
        _ = dev.GetStreamSource(0, &raw mut stream, &raw mut offset, &raw mut stride);
        out.push(("stream 0".into(), address(stream.as_ref().map(Interface::as_raw))));
        out.push(("stream 0 offset".into(), offset.into()));
        out.push(("stream 0 stride".into(), stride.into()));
        out.push((
            "vertex shader".into(),
            address(dev.GetVertexShader().ok().map(|s| s.as_raw())),
        ));
        out.push((
            "pixel shader".into(),
            address(dev.GetPixelShader().ok().map(|s| s.as_raw())),
        ));
        out.push((
            "vertex declaration".into(),
            address(dev.GetVertexDeclaration().ok().map(|d| d.as_raw())),
        ));
        let mut fvf = 0;
        _ = dev.GetFVF(&raw mut fvf);
        out.push(("vertex format".into(), fvf.into()));
        let mut constants = [0f32; 4 * 8];
        _ = dev.GetPixelShaderConstantF(0, constants.as_mut_ptr(), 8);
        for (i, c) in constants.iter().enumerate() {
            out.push((format!("pixel shader constant {}.{}", i / 4, i % 4), c.to_bits().into()));
        }
        let mut plane = [0f32; 4];
        _ = dev.GetClipPlane(0, plane.as_mut_ptr());
        for (i, c) in plane.iter().enumerate() {
            out.push((format!("clip plane 0.{i}"), c.to_bits().into()));
        }
    }
    out
}

/// The differences between two snapshots. Formatted as `name: before -> after`.
fn changes(before: &[(String, u64)], after: &[(String, u64)]) -> Vec<String> {
    assert_eq!(before.len(), after.len());
    zip(before, after)
        .filter(|(b, a)| b != a)
        .map(|((what, b), (_, a))| format!("{what}: {b:#x} -> {a:#x}"))
        .collect()
}

/// Runs `act` and checks that no state of `dev` has changed.
pub(super) fn unchanged_by<R>(dev: &IDirect3DDevice9, context: &str, act: impl FnOnce() -> R) -> R {
    let before = snapshot(dev);
    let result = act();
    let changed = changes(&before, &snapshot(dev));
    assert!(changed.is_empty(), "{context}: {changed:#?}");
    result
}
