//! The translated Direct3D 8 methods; i.e. those that `forwarders.rs` neither forwards nor refuses.
//!
//! Each method calls the wrapped Direct3D 9 object through its vtable. For the factory and the device, this object is
//! neopatch's Direct3D 9 wrapper, which applies the plan and translates resource pools. For resources, it is the real Direct3D 9 object.
//! Objects passed in by the game are unwrapped (see [`arg`]), and objects returned to the game are wrapped (see [`Device8::wrap`]).

use super::forwarders::DEVICE8_IIDS;
use super::types::{Caps8, PATCH_SEGMENTS, PresentParameters8, RenderState8, SurfaceDesc8, sampler_state};
use super::wrapper::{
    Block, Device8, IndexBufferKind, Indices, Kind, LOCKABLE, SurfaceKind, TextureKind, VertexBufferKind, device_of,
    new_device8,
};
use crate::com::{Wrapper as _, give, inner, inner_vtbl};
use crate::d3d9::{D3DERR_INVALIDCALL, bytes_per_pixel, filled, lockable_back_buffer, note_failure};
use crate::{Hex, log_once};
use std::ffi::c_void;
use std::mem::DropGuard;
use std::ptr::{NonNull, copy_nonoverlapping, null, null_mut};
use std::slice::{from_raw_parts as slice_from_raw_parts, from_ref as slice_from_ref};
use std::sync::atomic::Ordering;
use tracing::{info, warn};
use windows::Win32::Foundation::{E_NOINTERFACE, E_UNEXPECTED, HWND, POINT, RECT, S_OK};
use windows::Win32::Graphics::Direct3D9::{
    D3DBACKBUFFER_TYPE, D3DDEVTYPE, D3DDISPLAYMODE, D3DFORMAT, D3DGAMMARAMP, D3DLOCK_READONLY, D3DLOCKED_RECT,
    D3DMULTISAMPLE_TYPE, D3DPOOL, D3DPOOL_DEFAULT, D3DPOOL_SYSTEMMEM, D3DPRIMITIVETYPE, D3DRASTER_STATUS,
    D3DRS_POINTSIZE_MIN, D3DSBT_ALL, D3DSTATEBLOCKTYPE, D3DSURFACE_DESC, D3DTEXF_NONE, D3DTEXTURESTAGESTATETYPE,
    IDirect3D9_Vtbl, IDirect3DBaseTexture9, IDirect3DDevice9_Vtbl, IDirect3DStateBlock9, IDirect3DSurface9_Vtbl,
    IDirect3DTexture9_Vtbl,
};
use windows::core::{BOOL, GUID, HRESULT, IUnknown, Interface as _, Result as WinResult};

/// The Direct3D 9 object behind one of our objects, and its vtable.
///
/// # Safety
///
/// `this` must be a live wrapper of an object whose vtable is at least a `V`.
unsafe fn real<V>(this: *mut c_void) -> (*mut c_void, &'static V) {
    let i = unsafe { inner(this) };
    (i, unsafe { &*inner_vtbl::<V>(i) })
}

/// The Direct3D 9 object behind a Direct3D 8 object passed in by the game. Returns null if `object` is null.
///
/// # Safety
///
/// `object` must be null or one of our live objects.
unsafe fn arg(object: *mut c_void) -> *mut c_void {
    if object.is_null() {
        object
    } else {
        unsafe { inner(object) }
    }
}

/// Gets a resource from Direct3D 9 with `make` and writes its Direct3D 8 object to `out`.
/// If `out` is null, then `make` is not called. If `make` fails, then `*out` is null.
unsafe fn hand_out<K: Kind>(
    device: *mut c_void,
    flags: u32,
    out: *mut *mut c_void,
    make: impl FnOnce(*mut *mut c_void) -> HRESULT,
) -> HRESULT {
    unsafe { hand_out_flagged::<K>(device, out, |resource| (make(resource), flags)) }
}

/// [`hand_out`], but `make` also returns the [`Resource8::internal_flags`](super::wrapper) of the resource.
unsafe fn hand_out_flagged<K: Kind>(
    device: *mut c_void,
    out: *mut *mut c_void,
    make: impl FnOnce(*mut *mut c_void) -> (HRESULT, u32),
) -> HRESULT {
    if out.is_null() {
        return D3DERR_INVALIDCALL;
    }
    unsafe { *out = null_mut() };
    let mut resource = null_mut();
    let (hr, flags) = make(&raw mut resource);
    if hr.is_ok() {
        unsafe { *out = Device8::wrap::<K>(device, resource, flags) };
    }
    hr
}

/// Has `get` fill in a Direct3D 9 structure and writes the result of `convert` to `out` if this succeeded.
/// If `out` is null, then `get` is not called.
unsafe fn write_converted<T9: Default, T8>(
    out: *mut T8,
    convert: fn(&T9) -> T8,
    get: impl FnOnce(*mut T9) -> HRESULT,
) -> HRESULT {
    if out.is_null() {
        return D3DERR_INVALIDCALL;
    }
    let mut value = T9::default();
    let hr = get(&raw mut value);
    if hr.is_ok() {
        unsafe { out.write(convert(&value)) };
    }
    hr
}

// ===== IDirect3D8 =====

pub(super) unsafe extern "system" fn d3d8_check_device_multi_sample_type(
    this: *mut c_void,
    adapter: u32,
    devtype: D3DDEVTYPE,
    format: D3DFORMAT,
    windowed: BOOL,
    kind: D3DMULTISAMPLE_TYPE,
) -> HRESULT {
    let (d3d, vt) = unsafe { real::<IDirect3D9_Vtbl>(this) };
    // D3D9 can also return the number of quality levels, which Direct3D 8 does not have.
    unsafe { (vt.CheckDeviceMultiSampleType)(d3d, adapter, devtype, format, windowed, kind, null_mut()) }
}

pub(super) unsafe extern "system" fn d3d8_get_device_caps(
    this: *mut c_void,
    adapter: u32,
    devtype: D3DDEVTYPE,
    caps: *mut Caps8,
) -> HRESULT {
    let (d3d, vt) = unsafe { real::<IDirect3D9_Vtbl>(this) };
    unsafe { write_converted(caps, Caps8::from_9, |c| (vt.GetDeviceCaps)(d3d, adapter, devtype, c)) }
}

/// Creates the device through the Direct3D 9 wrapper, which plans it like a Direct3D 9 game's.
/// Parameters filled in by the runtime are written back to the game's.
pub(super) unsafe extern "system" fn d3d8_create_device(
    this: *mut c_void,
    adapter: u32,
    devtype: D3DDEVTYPE,
    focus: HWND,
    flags: u32,
    pp: *mut PresentParameters8,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return D3DERR_INVALIDCALL;
    }
    unsafe { *out = null_mut() };
    let Some(pp8) = (unsafe { pp.as_mut() }) else {
        return D3DERR_INVALIDCALL;
    };
    let mut pp9 = pp8.to_9();
    let (d3d, vt) = unsafe { real::<IDirect3D9_Vtbl>(this) };
    let mut device9 = null_mut();
    let hr = unsafe { (vt.CreateDevice)(d3d, adapter, devtype, focus, flags, &raw mut pp9, &raw mut device9) };
    if hr.is_err() {
        return hr;
    }
    let device9 = NonNull::new(device9).unwrap();
    pp8.write_back(&pp9);
    // This is the only shared render state whose initial value differs. It is 1 in Direct3D 9 and 0 in Direct3D 8.
    let vt9 = unsafe { &*inner_vtbl::<IDirect3DDevice9_Vtbl>(device9.as_ptr()) };
    note_failure("SetRenderState(D3DRS_POINTSIZE_MIN)", unsafe {
        (vt9.SetRenderState)(device9.as_ptr(), D3DRS_POINTSIZE_MIN, 0f32.to_bits()).ok()
    });
    let device = unsafe { new_device8(device9, this) };
    info!(
        kind = "d3d8_device_created",
        wrapper = format_args!("{device:p}"),
        device9 = format_args!("{device9:p}"),
    );
    unsafe { *out = device.as_ptr() };
    hr
}

// ===== IDirect3DDevice8 =====

/// Direct3D 9Ex has no managed pool, so there is nothing to discard. This calls Direct3D 9's equivalent.
pub(super) unsafe extern "system" fn device8_resource_manager_discard_bytes(this: *mut c_void, _bytes: u32) -> HRESULT {
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    unsafe { (vt.EvictManagedResources)(dev) }
}

pub(super) unsafe extern "system" fn device8_get_direct3d(this: *mut c_void, out: *mut *mut c_void) -> HRESULT {
    unsafe { give(Device8::from_ptr(this).d3d8.as_ptr(), out, D3DERR_INVALIDCALL) }
}

pub(super) unsafe extern "system" fn device8_get_device_caps(this: *mut c_void, caps: *mut Caps8) -> HRESULT {
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    unsafe { write_converted(caps, Caps8::from_9, |c| (vt.GetDeviceCaps)(dev, c)) }
}

// Direct3D 9's versions of the next four methods take a swap chain. Direct3D 8 only has swap chain 0.

pub(super) unsafe extern "system" fn device8_get_display_mode(this: *mut c_void, mode: *mut D3DDISPLAYMODE) -> HRESULT {
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    unsafe { (vt.GetDisplayMode)(dev, 0, mode) }
}

/// Resets the device through the Direct3D 9 wrapper, which plans the reset like the creation.
/// State, resources, and state blocks are kept, unlike in Direct3D 8. Only the index binding is cleared as in Direct3D 8.
pub(super) unsafe extern "system" fn device8_reset(this: *mut c_void, pp: *mut PresentParameters8) -> HRESULT {
    let Some(pp8) = (unsafe { pp.as_mut() }) else {
        return D3DERR_INVALIDCALL;
    };
    let mut pp9 = pp8.to_9();
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    let hr = unsafe { (vt.Reset)(dev, &raw mut pp9) };
    if hr.is_err() {
        return hr;
    }
    pp8.write_back(&pp9);
    let device = unsafe { Device8::from_ptr(this) };
    note_failure("SetIndices(null)", unsafe { (vt.SetIndices)(dev, null_mut()).ok() });
    device.set_indices(Indices::default());
    hr
}

pub(super) unsafe extern "system" fn device8_get_back_buffer(
    this: *mut c_void,
    index: u32,
    kind: D3DBACKBUFFER_TYPE,
    out: *mut *mut c_void,
) -> HRESULT {
    // D3DX8 can lock the owned target. It can only lock the swap chain's back buffer if the swap chain allows it.
    let dev = unsafe { inner(this) };
    unsafe {
        hand_out_flagged::<SurfaceKind>(this, out, |surface| {
            let (hr, lockable) = lockable_back_buffer(dev, index, kind, surface);
            (hr, if lockable { LOCKABLE } else { 0 })
        })
    }
}

pub(super) unsafe extern "system" fn device8_get_raster_status(
    this: *mut c_void,
    status: *mut D3DRASTER_STATUS,
) -> HRESULT {
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    unsafe { (vt.GetRasterStatus)(dev, 0, status) }
}

pub(super) unsafe extern "system" fn device8_set_gamma_ramp(this: *mut c_void, flags: u32, ramp: *const D3DGAMMARAMP) {
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    unsafe { (vt.SetGammaRamp)(dev, 0, flags, ramp) };
}

pub(super) unsafe extern "system" fn device8_get_gamma_ramp(this: *mut c_void, ramp: *mut D3DGAMMARAMP) {
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    unsafe { (vt.GetGammaRamp)(dev, 0, ramp) };
}

pub(super) unsafe extern "system" fn device8_create_texture(
    this: *mut c_void,
    width: u32,
    height: u32,
    levels: u32,
    usage: u32,
    format: D3DFORMAT,
    pool: D3DPOOL,
    out: *mut *mut c_void,
) -> HRESULT {
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    unsafe {
        hand_out::<TextureKind>(this, 0, out, |texture| {
            (vt.CreateTexture)(dev, width, height, levels, usage, format, pool, texture, null_mut())
        })
    }
}

pub(super) unsafe extern "system" fn device8_create_vertex_buffer(
    this: *mut c_void,
    length: u32,
    usage: u32,
    fvf: u32,
    pool: D3DPOOL,
    out: *mut *mut c_void,
) -> HRESULT {
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    unsafe {
        hand_out::<VertexBufferKind>(this, 0, out, |buffer| {
            (vt.CreateVertexBuffer)(dev, length, usage, fvf, pool, buffer, null_mut())
        })
    }
}

pub(super) unsafe extern "system" fn device8_create_index_buffer(
    this: *mut c_void,
    length: u32,
    usage: u32,
    format: D3DFORMAT,
    pool: D3DPOOL,
    out: *mut *mut c_void,
) -> HRESULT {
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    unsafe {
        hand_out::<IndexBufferKind>(this, 0, out, |buffer| {
            (vt.CreateIndexBuffer)(dev, length, usage, format, pool, buffer, null_mut())
        })
    }
}

pub(super) unsafe extern "system" fn device8_create_render_target(
    this: *mut c_void,
    width: u32,
    height: u32,
    format: D3DFORMAT,
    multisample: D3DMULTISAMPLE_TYPE,
    lockable: BOOL,
    out: *mut *mut c_void,
) -> HRESULT {
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    let flags = if lockable.as_bool() { LOCKABLE } else { 0 };
    unsafe {
        hand_out::<SurfaceKind>(this, flags, out, |surface| {
            (vt.CreateRenderTarget)(
                dev,
                width,
                height,
                format,
                multisample,
                0,
                lockable,
                surface,
                null_mut(),
            )
        })
    }
}

/// Direct3D 8's image surfaces are lockable and cannot be render targets. These are off-screen plain surfaces in Direct3D 9.
pub(super) unsafe extern "system" fn device8_create_image_surface(
    this: *mut c_void,
    width: u32,
    height: u32,
    format: D3DFORMAT,
    out: *mut *mut c_void,
) -> HRESULT {
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    unsafe {
        hand_out::<SurfaceKind>(this, LOCKABLE, out, |surface| {
            (vt.CreateOffscreenPlainSurface)(dev, width, height, format, D3DPOOL_SYSTEMMEM, surface, null_mut())
        })
    }
}

unsafe fn surface_desc(surface9: *mut c_void) -> WinResult<D3DSURFACE_DESC> {
    filled(|desc| unsafe { ((*inner_vtbl::<IDirect3DSurface9_Vtbl>(surface9)).GetDesc)(surface9, desc) }.ok())
}

/// Whether `rect` is non-empty, inside the source, and inside the destination when moved to `at`.
fn fits(rect: &RECT, at: POINT, src: &D3DSURFACE_DESC, dst: &D3DSURFACE_DESC) -> bool {
    let (w, h) = (
        i64::from(rect.right) - i64::from(rect.left),
        i64::from(rect.bottom) - i64::from(rect.top),
    );
    w > 0
        && h > 0
        && rect.left >= 0
        && rect.top >= 0
        && i64::from(rect.right) <= i64::from(src.Width)
        && i64::from(rect.bottom) <= i64::from(src.Height)
        && at.x >= 0
        && at.y >= 0
        && i64::from(at.x) + w <= i64::from(dst.Width)
        && i64::from(at.y) + h <= i64::from(dst.Height)
}

/// `rect` moved to `at`. This must fit inside the destination.
const fn moved(rect: &RECT, at: POINT) -> RECT {
    RECT {
        left: at.x,
        top: at.y,
        right: at.x + (rect.right - rect.left),
        bottom: at.y + (rect.bottom - rect.top),
    }
}

/// Locks `rect` of a Direct3D 9 surface. The surface is unlocked when the result is dropped.
unsafe fn lock(
    surface: *mut c_void,
    rect: &RECT,
    flags: u32,
) -> WinResult<DropGuard<D3DLOCKED_RECT, impl FnOnce(D3DLOCKED_RECT) + use<>>> {
    let vt = unsafe { &*inner_vtbl::<IDirect3DSurface9_Vtbl>(surface) };
    let locked = filled(|locked| unsafe { (vt.LockRect)(surface, locked, rect, flags) }.ok())?;
    Ok(DropGuard::new(locked, move |_| {
        // Nothing can be done about a failed unlock.
        _ = unsafe { (vt.UnlockRect)(surface) };
    }))
}

/// Copies `rect` of `src` to `at` in `dst` by locking both surfaces. Both must have the given format.
unsafe fn copy_locked(src: *mut c_void, dst: *mut c_void, format: D3DFORMAT, rect: &RECT, at: POINT) -> WinResult<()> {
    let pixel = bytes_per_pixel(format).ok_or(D3DERR_INVALIDCALL)?;
    // A surface cannot be locked twice, so it cannot be copied onto itself.
    if src == dst {
        return Err(D3DERR_INVALIDCALL.into());
    }
    let width = (rect.right - rect.left).cast_unsigned() as usize * pixel as usize;
    let from = unsafe { lock(src, rect, D3DLOCK_READONLY.cast_unsigned()) }?;
    let to = unsafe { lock(dst, &moved(rect, at), 0) }?;
    for row in 0..(rect.bottom - rect.top) as isize {
        // SAFETY: Each lock covers the rectangle's rows, which are `pitch` bytes apart and at least `width` bytes long.
        unsafe {
            copy_nonoverlapping(
                from.pBits.cast::<u8>().offset(row * from.Pitch as isize),
                to.pBits.cast::<u8>().offset(row * to.Pitch as isize),
                width,
            );
        }
    }
    Ok(())
}

/// Copies one rectangle for `CopyRects`.
///
/// Direct3D 9 has a method for each direction between pools, but they have limits that `CopyRects` doesn't:
/// uploads need a destination in the default pool, downloads need a whole render target, and stretches refuse some pairs of textures.
/// If there is no method for the given pair or it fails, then both surfaces are locked and copied instead.
unsafe fn copy_rect(
    device9: *mut c_void,
    (src, sd): (*mut c_void, &D3DSURFACE_DESC),
    (dst, dd): (*mut c_void, &D3DSURFACE_DESC),
    rect: &RECT,
    at: POINT,
) -> HRESULT {
    let vt = unsafe { &*inner_vtbl::<IDirect3DDevice9_Vtbl>(device9) };
    let whole = rect.left == 0
        && rect.top == 0
        && rect.right.cast_unsigned() == sd.Width
        && rect.bottom.cast_unsigned() == sd.Height
        && (at.x, at.y) == (0, 0)
        && (sd.Width, sd.Height) == (dd.Width, dd.Height);
    let direct = match (sd.Pool, dd.Pool) {
        (D3DPOOL_SYSTEMMEM, D3DPOOL_DEFAULT) => {
            Some(unsafe { (vt.UpdateSurface)(device9, src, rect, dst, &raw const at) })
        }
        (D3DPOOL_DEFAULT, D3DPOOL_SYSTEMMEM) if whole => Some(unsafe { (vt.GetRenderTargetData)(device9, src, dst) }),
        (D3DPOOL_DEFAULT, D3DPOOL_DEFAULT) => {
            let to = moved(rect, at);
            Some(unsafe { (vt.StretchRect)(device9, src, rect, dst, &raw const to, D3DTEXF_NONE) })
        }
        _ => None,
    };
    match direct {
        Some(hr) if hr.is_ok() => hr,
        _ => unsafe { copy_locked(src, dst, sd.Format, rect, at) }.into(),
    }
}

/// Copies rectangles between two surfaces of the same format. If `rects` is null, then the whole source is copied
/// to the destination's top left corner. If `points` is null, then each rectangle is copied to the same position.
pub(super) unsafe extern "system" fn device8_copy_rects(
    this: *mut c_void,
    src8: *mut c_void,
    rects: *const RECT,
    count: u32,
    dst8: *mut c_void,
    points: *const POINT,
) -> HRESULT {
    if src8.is_null() || dst8.is_null() {
        return D3DERR_INVALIDCALL;
    }
    let (src, dst) = unsafe { (inner(src8), inner(dst8)) };
    let (Ok(sd), Ok(dd)) = (unsafe { surface_desc(src) }, unsafe { surface_desc(dst) }) else {
        return D3DERR_INVALIDCALL;
    };
    if sd.Format != dd.Format {
        return D3DERR_INVALIDCALL;
    }
    let device9 = unsafe { inner(this) };
    let whole = RECT {
        left: 0,
        top: 0,
        right: sd.Width.cast_signed(),
        bottom: sd.Height.cast_signed(),
    };
    let (rects, points) = if rects.is_null() {
        (slice_from_ref(&whole), null())
    } else {
        // SAFETY: The game passes an array of `count` rectangles.
        (unsafe { slice_from_raw_parts(rects, count as usize) }, points)
    };
    for (i, rect) in rects.iter().enumerate() {
        let at = if points.is_null() {
            POINT { x: rect.left, y: rect.top }
        } else {
            unsafe { *points.add(i) }
        };
        if !fits(rect, at, &sd, &dd) {
            return D3DERR_INVALIDCALL;
        }
        let hr = unsafe { copy_rect(device9, (src, &sd), (dst, &dd), rect, at) };
        if hr.is_err() {
            log_once! {
                warn!(
                    kind = "d3d8_copy_rects_failed",
                    hr = %Hex(hr.0),
                    format = sd.Format.0,
                    src_pool = sd.Pool.0,
                    src_usage = format_args!("{:#x}", sd.Usage),
                    dst_pool = dd.Pool.0,
                    dst_usage = format_args!("{:#x}", dd.Usage),
                );
            }
            return hr;
        }
    }
    S_OK
}

pub(super) unsafe extern "system" fn device8_update_texture(
    this: *mut c_void,
    src: *mut c_void,
    dst: *mut c_void,
) -> HRESULT {
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    unsafe { (vt.UpdateTexture)(dev, arg(src), arg(dst)) }
}

/// The result of setting a render state that is a device method in Direct3D 9. If that method failed
/// (e.g. on a device with fixed vertex processing), then this is only logged because it cannot fail in Direct3D 8.
fn moved_state(state: u32, value: u32, hr: HRESULT) -> HRESULT {
    if hr.is_err() {
        log_once! {
            warn!(kind = "d3d8_render_state_refused", state, value, hr = %Hex(hr.0));
        }
    }
    S_OK
}

pub(super) unsafe extern "system" fn device8_set_render_state(this: *mut c_void, state: u32, value: u32) -> HRESULT {
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    match RenderState8::new(state) {
        RenderState8::Same(state9) => unsafe { (vt.SetRenderState)(dev, state9, value) },
        RenderState8::Kept(i) => {
            unsafe { Device8::from_ptr(this) }.kept_render_states[i].store(value, Ordering::Relaxed);
            if state == PATCH_SEGMENTS {
                let hr = unsafe { (vt.SetNPatchMode)(dev, f32::from_bits(value)) };
                return moved_state(state, value, hr);
            }
            // 0 is the initial value of these states and has no effect on drawing.
            if value != 0 {
                log_once! {
                    warn!(
                        kind = "d3d8_render_state_not_translated",
                        state,
                        value,
                    );
                }
            }
            S_OK
        }
        RenderState8::SoftwareVertexProcessing => {
            let hr = unsafe { (vt.SetSoftwareVertexProcessing)(dev, (value != 0).into()) };
            moved_state(state, value, hr)
        }
    }
}

pub(super) unsafe extern "system" fn device8_get_render_state(this: *mut c_void, state: u32, out: *mut u32) -> HRESULT {
    if out.is_null() {
        return D3DERR_INVALIDCALL;
    }
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    let value = match RenderState8::new(state) {
        RenderState8::Same(state9) => return unsafe { (vt.GetRenderState)(dev, state9, out) },
        RenderState8::Kept(i) => unsafe { Device8::from_ptr(this) }.kept_render_states[i].load(Ordering::Relaxed),
        RenderState8::SoftwareVertexProcessing => unsafe { (vt.GetSoftwareVertexProcessing)(dev) }.as_bool().into(),
    };
    unsafe { *out = value };
    S_OK
}

/// The result for a token that does not refer to any of the device's state blocks.
fn unknown_token(method: &'static str, token: u32) -> HRESULT {
    log_once! {
        warn!(kind = "d3d8_state_block_unknown", method, token);
    }
    D3DERR_INVALIDCALL
}

/// Creates a state block of the given kind with the device's current state and returns a new token for it.
/// Direct3D 9 returns an object instead of a token.
pub(super) unsafe extern "system" fn device8_create_state_block(
    this: *mut c_void,
    kind: D3DSTATEBLOCKTYPE,
    token: *mut u32,
) -> HRESULT {
    if token.is_null() {
        return D3DERR_INVALIDCALL;
    }
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    let mut block = null_mut();
    let hr = unsafe { (vt.CreateStateBlock)(dev, kind, &raw mut block) };
    if hr.is_err() {
        return hr;
    }
    if block.is_null() {
        return E_UNEXPECTED;
    }
    // SAFETY: A successful call transfers one reference to an `IDirect3DStateBlock9`.
    let block = unsafe { IDirect3DStateBlock9::from_raw(block) };
    let device = unsafe { Device8::from_ptr(this) };
    let indices = device.indices();
    let mut tables = device.tables();
    let handed = tables.last_token.checked_add(1).unwrap();
    tables.last_token = handed;
    tables.blocks.push(Block { token: handed, state: block, kind, indices });
    unsafe { *token = handed };
    hr
}

/// The state block for `token`. This adds a reference so that the block can be used without holding the device's lock
/// and even if it is deleted in the meantime.
fn block_of(device: &Device8, token: u32) -> Option<(IDirect3DStateBlock9, D3DSTATEBLOCKTYPE, Indices)> {
    let tables = device.tables();
    let found = tables.blocks.iter().find(|b| b.token == token)?;
    Some((found.state.clone(), found.kind, found.indices))
}

/// Applies a state block. For token 0, this succeeds and does nothing. A block of all state also restores the index binding.
pub(super) unsafe extern "system" fn device8_apply_state_block(this: *mut c_void, token: u32) -> HRESULT {
    if token == 0 {
        return S_OK;
    }
    let device = unsafe { Device8::from_ptr(this) };
    let Some((block, kind, indices)) = block_of(device, token) else {
        return unknown_token("ApplyStateBlock", token);
    };
    let hr = unsafe { (block.vtable().Apply)(block.as_raw()) };
    if hr.is_ok() && kind == D3DSBT_ALL {
        device.set_indices(indices);
    }
    hr
}

pub(super) unsafe extern "system" fn device8_capture_state_block(this: *mut c_void, token: u32) -> HRESULT {
    let device = unsafe { Device8::from_ptr(this) };
    let Some((block, kind, _)) = block_of(device, token) else {
        return unknown_token("CaptureStateBlock", token);
    };
    let hr = unsafe { (block.vtable().Capture)(block.as_raw()) };
    if hr.is_ok() && kind == D3DSBT_ALL {
        let now = device.indices();
        if let Some(kept) = device.tables().blocks.iter_mut().find(|b| b.token == token) {
            kept.indices = now;
        }
    }
    hr
}

pub(super) unsafe extern "system" fn device8_delete_state_block(this: *mut c_void, token: u32) -> HRESULT {
    let device = unsafe { Device8::from_ptr(this) };
    let deleted = {
        let mut tables = device.tables();
        tables
            .blocks
            .iter()
            .position(|b| b.token == token)
            .map(|at| tables.blocks.swap_remove(at))
    };
    // The block is released after the lock is dropped because this is a Direct3D call.
    match deleted {
        Some(_) => S_OK,
        None => unknown_token("DeleteStateBlock", token),
    }
}

pub(super) unsafe extern "system" fn device8_get_texture(
    this: *mut c_void,
    stage: u32,
    out: *mut *mut c_void,
) -> HRESULT {
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    // Direct3D 9 succeeds and returns null if no texture is bound. There are only plain textures.
    unsafe { hand_out::<TextureKind>(this, 0, out, |texture| (vt.GetTexture)(dev, stage, texture)) }
}

pub(super) unsafe extern "system" fn device8_set_texture(
    this: *mut c_void,
    stage: u32,
    texture: *mut c_void,
) -> HRESULT {
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    unsafe { (vt.SetTexture)(dev, stage, arg(texture)) }
}

pub(super) unsafe extern "system" fn device8_get_texture_stage_state(
    this: *mut c_void,
    stage: u32,
    kind: u32,
    out: *mut u32,
) -> HRESULT {
    if out.is_null() {
        return D3DERR_INVALIDCALL;
    }
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    match sampler_state(kind) {
        Some(sampler) => unsafe { (vt.GetSamplerState)(dev, stage, sampler, out) },
        None => unsafe { (vt.GetTextureStageState)(dev, stage, D3DTEXTURESTAGESTATETYPE(kind.cast_signed()), out) },
    }
}

/// Some texture stage states are sampler states in Direct3D 9 (addressing, filtering, and mipmaps).
pub(super) unsafe extern "system" fn device8_set_texture_stage_state(
    this: *mut c_void,
    stage: u32,
    kind: u32,
    value: u32,
) -> HRESULT {
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    match sampler_state(kind) {
        Some(sampler) => unsafe { (vt.SetSamplerState)(dev, stage, sampler, value) },
        None => unsafe { (vt.SetTextureStageState)(dev, stage, D3DTEXTURESTAGESTATETYPE(kind.cast_signed()), value) },
    }
}

/// Direct3D 9 takes the base vertex index here instead of in `SetIndices`.
/// If no index buffer is bound, then Direct3D 8 succeeds and draws nothing, while Direct3D 9 fails.
pub(super) unsafe extern "system" fn device8_draw_indexed_primitive(
    this: *mut c_void,
    kind: D3DPRIMITIVETYPE,
    min_index: u32,
    vertices: u32,
    start_index: u32,
    primitives: u32,
) -> HRESULT {
    let indices = unsafe { Device8::from_ptr(this) }.indices();
    if !indices.bound {
        return S_OK;
    }
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    unsafe {
        (vt.DrawIndexedPrimitive)(
            dev,
            kind,
            indices.base_vertex.cast_signed(),
            min_index,
            vertices,
            start_index,
            primitives,
        )
    }
}

/// A successful draw from the game's memory leaves no index buffer bound in either version.
/// Additionally, in Direct3D 8, the base vertex index is set to 0. The stored binding is cleared to match.
pub(super) unsafe extern "system" fn device8_draw_indexed_primitive_up(
    this: *mut c_void,
    kind: D3DPRIMITIVETYPE,
    min_index: u32,
    vertices: u32,
    primitives: u32,
    index_data: *const c_void,
    index_format: D3DFORMAT,
    vertex_data: *const c_void,
    stride: u32,
) -> HRESULT {
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    let hr = unsafe {
        (vt.DrawIndexedPrimitiveUP)(
            dev,
            kind,
            min_index,
            vertices,
            primitives,
            index_data,
            index_format,
            vertex_data,
            stride,
        )
    };
    if hr.is_ok() {
        unsafe { Device8::from_ptr(this) }.set_indices(Indices::default());
    }
    hr
}

/// The largest vertex shader handle that is a vertex format.
/// Larger handles are for shaders from `CreateVertexShader`, which is refused, so they are always invalid.
const HIGHEST_VERTEX_FORMAT: u32 = 0xf000_0000;

fn unknown_shader(method: &'static str, handle: u32) -> HRESULT {
    log_once! {
        warn!(kind = "d3d8_shader_unknown", method, handle = %Hex(handle));
    }
    D3DERR_INVALIDCALL
}

/// In Direct3D 8, vertex formats are set as vertex shader handles.
pub(super) unsafe extern "system" fn device8_set_vertex_shader(this: *mut c_void, handle: u32) -> HRESULT {
    if handle > HIGHEST_VERTEX_FORMAT {
        return unknown_shader("SetVertexShader", handle);
    }
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    unsafe { (vt.SetFVF)(dev, handle) }
}

pub(super) unsafe extern "system" fn device8_get_vertex_shader(this: *mut c_void, handle: *mut u32) -> HRESULT {
    if handle.is_null() {
        return D3DERR_INVALIDCALL;
    }
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    unsafe { (vt.GetFVF)(dev, handle) }
}

/// Direct3D 9 also takes an offset.
pub(super) unsafe extern "system" fn device8_set_stream_source(
    this: *mut c_void,
    stream: u32,
    buffer: *mut c_void,
    stride: u32,
) -> HRESULT {
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    unsafe { (vt.SetStreamSource)(dev, stream, arg(buffer), 0, stride) }
}

pub(super) unsafe extern "system" fn device8_set_indices(
    this: *mut c_void,
    buffer: *mut c_void,
    base_vertex: u32,
) -> HRESULT {
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    let hr = unsafe { (vt.SetIndices)(dev, arg(buffer)) };
    if hr.is_ok() {
        unsafe { Device8::from_ptr(this) }.set_indices(Indices { bound: !buffer.is_null(), base_vertex });
    }
    hr
}

pub(super) unsafe extern "system" fn device8_get_indices(
    this: *mut c_void,
    out: *mut *mut c_void,
    base_vertex: *mut u32,
) -> HRESULT {
    if base_vertex.is_null() {
        return D3DERR_INVALIDCALL;
    }
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    let hr = unsafe { hand_out::<IndexBufferKind>(this, 0, out, |buffer| (vt.GetIndices)(dev, buffer)) };
    if hr.is_ok() {
        unsafe { *base_vertex = Device8::from_ptr(this).indices().base_vertex };
    }
    hr
}

/// The only valid handle is 0 (no shader) because `CreatePixelShader` is refused.
pub(super) unsafe extern "system" fn device8_set_pixel_shader(this: *mut c_void, handle: u32) -> HRESULT {
    if handle != 0 {
        return unknown_shader("SetPixelShader", handle);
    }
    let (dev, vt) = unsafe { real::<IDirect3DDevice9_Vtbl>(this) };
    unsafe { (vt.SetPixelShader)(dev, null_mut()) }
}

pub(super) unsafe extern "system" fn device8_get_pixel_shader(_this: *mut c_void, handle: *mut u32) -> HRESULT {
    if handle.is_null() {
        return D3DERR_INVALIDCALL;
    }
    unsafe { *handle = 0 };
    S_OK
}

// ===== Resources =====

/// The device that a surface, texture, or buffer was created on.
pub(super) unsafe extern "system" fn resource8_get_device(this: *mut c_void, out: *mut *mut c_void) -> HRESULT {
    unsafe { give(device_of(this), out, D3DERR_INVALIDCALL) }
}

/// Returns what a surface belongs to. This is the texture for a texture's level and the device for other surfaces.
///
/// The games' statically linked D3DX8 asks for the texture of each surface that it is about to read.
/// If there is none, then it assumes that it may lock the surface.
pub(super) unsafe extern "system" fn surface8_get_container(
    this: *mut c_void,
    riid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() || riid.is_null() {
        return D3DERR_INVALIDCALL;
    }
    unsafe { *out = null_mut() };
    let asked = unsafe { *riid };
    let device = unsafe { device_of(this) };
    let (surface, vt) = unsafe { real::<IDirect3DSurface9_Vtbl>(this) };
    let mut texture = null_mut();
    let hr = unsafe { (vt.GetContainer)(surface, &IDirect3DBaseTexture9::IID, &raw mut texture) };
    if hr.is_ok() && !texture.is_null() {
        if TextureKind::IIDS.contains(&asked) {
            unsafe { *out = Device8::wrap::<TextureKind>(device, texture, 0) };
            return S_OK;
        }
        // SAFETY: `GetContainer` transferred one reference to the texture, which is released here.
        drop(unsafe { IUnknown::from_raw(texture) });
        return E_NOINTERFACE;
    }
    if DEVICE8_IIDS.contains(&asked) {
        return unsafe { give(device, out, D3DERR_INVALIDCALL) };
    }
    E_NOINTERFACE
}

pub(super) unsafe extern "system" fn surface8_get_desc(this: *mut c_void, out: *mut SurfaceDesc8) -> HRESULT {
    let (surface, vt) = unsafe { real::<IDirect3DSurface9_Vtbl>(this) };
    unsafe { write_converted(out, SurfaceDesc8::from_9, |desc| (vt.GetDesc)(surface, desc)) }
}

pub(super) unsafe extern "system" fn texture8_get_level_desc(
    this: *mut c_void,
    level: u32,
    out: *mut SurfaceDesc8,
) -> HRESULT {
    let (texture, vt) = unsafe { real::<IDirect3DTexture9_Vtbl>(this) };
    unsafe { write_converted(out, SurfaceDesc8::from_9, |d| (vt.GetLevelDesc)(texture, level, d)) }
}

/// Returns a texture's level as a surface. The surface keeps the Direct3D 9 texture and the device alive. It has its own reference count.
pub(super) unsafe extern "system" fn texture8_get_surface_level(
    this: *mut c_void,
    level: u32,
    out: *mut *mut c_void,
) -> HRESULT {
    let (texture, vt) = unsafe { real::<IDirect3DTexture9_Vtbl>(this) };
    unsafe {
        hand_out::<SurfaceKind>(device_of(this), 0, out, |surface| {
            (vt.GetSurfaceLevel)(texture, level, surface)
        })
    }
}
