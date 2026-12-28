//! Tests of the translation with fake Direct3D 9 objects.

use super::forwarders::{
    D3D8_VTBL, DEVICE8_VTBL, IID_IDIRECT3D_BASE_TEXTURE8, IID_IDIRECT3D_DEVICE8, IID_IDIRECT3D_TEXTURE8, SURFACE8_VTBL,
    TEXTURE8_VTBL,
};
use super::wrapper::{new_d3d8, new_device8};
use crate::com::fake::{Fake, fake, fake_add_ref, fake_release};
use crate::d3d9::wrapper::unplanned_device;
use crate::d3d9::{D3DERR_INVALIDCALL, D3DERR_NOTAVAILABLE};
use std::cell::Cell;
use std::cmp::min;
use std::ffi::c_void;
use std::ptr::{NonNull, dangling_mut, null, null_mut, with_exposed_provenance_mut};
use std::thread::spawn;
use windows::Win32::Foundation::{E_NOINTERFACE, S_OK};
use windows::Win32::Graphics::Direct3D9::{
    D3DBACKBUFFER_TYPE, D3DBACKBUFFER_TYPE_MONO, D3DFMT_A8R8G8B8, D3DFMT_INDEX16, D3DFORMAT, D3DPOOL_MANAGED,
    D3DPRESENT_PARAMETERS, D3DPRESENTFLAG_LOCKABLE_BACKBUFFER, D3DPRIMITIVETYPE, D3DPT_TRIANGLELIST, D3DRECT,
    D3DRENDERSTATETYPE, D3DSAMP_MAGFILTER, D3DSAMPLERSTATETYPE, D3DSBT_ALL, D3DSBT_PIXELSTATE, D3DSTATEBLOCKTYPE,
    D3DTEXTURESTAGESTATETYPE, IDirect3DBaseTexture9, IDirect3DDevice9_Vtbl, IDirect3DStateBlock9_Vtbl,
    IDirect3DSurface9_Vtbl, IDirect3DSwapChain9_Vtbl, IDirect3DTexture9_Vtbl,
};
use windows::core::{GUID, HRESULT, IUnknown, Interface as _};

/// The calls of a fake that was not called.
const NOTHING: [String; 0] = [];

/// Asserts that a call returned `S_OK`.
#[track_caller]
fn ok(hr: HRESULT) {
    assert_eq!(hr, S_OK);
}

unsafe extern "system" fn fake_clear(
    this: *mut c_void,
    count: u32,
    rects: *const D3DRECT,
    flags: u32,
    color: u32,
    z: f32,
    stencil: u32,
) -> HRESULT {
    unsafe { fake(this) }.record(format!(
        "Clear {count} {} {flags:#x} {color:#x} {z} {stencil}",
        !rects.is_null()
    ));
    HRESULT(0x0876_0001)
}

unsafe extern "system" fn fake_set_render_state(this: *mut c_void, state: D3DRENDERSTATETYPE, value: u32) -> HRESULT {
    unsafe { fake(this) }.record(format!("SetRenderState {} {value}", state.0));
    S_OK
}

unsafe extern "system" fn fake_set_sampler_state(
    this: *mut c_void,
    sampler: u32,
    kind: D3DSAMPLERSTATETYPE,
    value: u32,
) -> HRESULT {
    unsafe { fake(this) }.record(format!("SetSamplerState {sampler} {} {value}", kind.0));
    S_OK
}

unsafe extern "system" fn fake_set_texture_stage_state(
    this: *mut c_void,
    stage: u32,
    kind: D3DTEXTURESTAGESTATETYPE,
    value: u32,
) -> HRESULT {
    unsafe { fake(this) }.record(format!("SetTextureStageState {stage} {} {value}", kind.0));
    S_OK
}

unsafe extern "system" fn fake_set_indices(this: *mut c_void, buffer: *mut c_void) -> HRESULT {
    unsafe { fake(this) }.record(format!("SetIndices {}", !buffer.is_null()));
    S_OK
}

/// `GetIndices` of a device without a bound index buffer.
unsafe extern "system" fn fake_get_no_indices(_this: *mut c_void, out: *mut *mut c_void) -> HRESULT {
    unsafe { *out = null_mut() };
    S_OK
}

/// Fails if the stride is 0 like Direct3D 9's method.
unsafe extern "system" fn fake_draw_indexed_up(
    this: *mut c_void,
    _kind: D3DPRIMITIVETYPE,
    min: u32,
    vertices: u32,
    primitives: u32,
    _index_data: *const c_void,
    _index_format: D3DFORMAT,
    _vertex_data: *const c_void,
    stride: u32,
) -> HRESULT {
    unsafe { fake(this) }.record(format!("DrawIndexedPrimitiveUP {min} {vertices} {primitives} {stride}"));
    if stride == 0 { D3DERR_INVALIDCALL } else { S_OK }
}

unsafe extern "system" fn fake_draw_indexed(
    this: *mut c_void,
    _kind: D3DPRIMITIVETYPE,
    base: i32,
    min: u32,
    vertices: u32,
    start: u32,
    primitives: u32,
) -> HRESULT {
    unsafe { fake(this) }.record(format!(
        "DrawIndexedPrimitive {base} {min} {vertices} {start} {primitives}"
    ));
    S_OK
}

/// Returns the fake's `gives` object with another reference.
unsafe fn give(this: *mut c_void, out: *mut *mut c_void) -> HRESULT {
    let given = unsafe { fake(this) }.gives.get();
    if !given.is_null() {
        unsafe { fake_add_ref(given) };
    }
    unsafe { *out = given };
    S_OK
}

unsafe extern "system" fn fake_get_texture(this: *mut c_void, _stage: u32, out: *mut *mut c_void) -> HRESULT {
    unsafe { give(this, out) }
}

unsafe extern "system" fn fake_get_back_buffer(
    this: *mut c_void,
    _swap_chain: u32,
    _index: u32,
    _kind: D3DBACKBUFFER_TYPE,
    out: *mut *mut c_void,
) -> HRESULT {
    unsafe { give(this, out) }
}

/// The swap chain that the fake device's `GetSwapChain` returns on this thread. Null if there is none.
#[thread_local]
static SWAP_CHAIN: Cell<*mut c_void> = Cell::new(null_mut());

/// Whether the swap chain's back buffers are lockable according to its present parameters.
#[thread_local]
static SWAP_CHAIN_LOCKABLE: Cell<bool> = Cell::new(false);

unsafe extern "system" fn fake_get_swap_chain(_this: *mut c_void, _index: u32, out: *mut *mut c_void) -> HRESULT {
    let swap_chain = SWAP_CHAIN.get();
    unsafe { *out = swap_chain };
    if swap_chain.is_null() {
        return D3DERR_INVALIDCALL;
    }
    unsafe { fake_add_ref(swap_chain) };
    S_OK
}

unsafe extern "system" fn fake_get_present_parameters(_this: *mut c_void, pp: *mut D3DPRESENT_PARAMETERS) -> HRESULT {
    let flags = if SWAP_CHAIN_LOCKABLE.get() {
        D3DPRESENTFLAG_LOCKABLE_BACKBUFFER
    } else {
        0
    };
    unsafe { pp.write(D3DPRESENT_PARAMETERS { Flags: flags, ..Default::default() }) };
    S_OK
}

unsafe extern "system" fn fake_create_state_block(
    this: *mut c_void,
    _kind: D3DSTATEBLOCKTYPE,
    out: *mut *mut c_void,
) -> HRESULT {
    unsafe { give(this, out) }
}

unsafe extern "system" fn fake_get_surface_level(this: *mut c_void, _level: u32, out: *mut *mut c_void) -> HRESULT {
    unsafe { give(this, out) }
}

unsafe extern "system" fn fake_get_container(this: *mut c_void, riid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    assert_eq!(unsafe { *riid }, IDirect3DBaseTexture9::IID);
    let given = unsafe { fake(this) }.gives.get();
    if given.is_null() {
        return E_NOINTERFACE;
    }
    unsafe { give(this, out) }
}

unsafe extern "system" fn fake_level_count(this: *mut c_void) -> u32 {
    unsafe { fake(this) }.record("GetLevelCount".into());
    9
}

unsafe extern "system" fn fake_set_priority(this: *mut c_void, priority: u32) -> u32 {
    unsafe { fake(this) }.record(format!("SetPriority {priority}"));
    3
}

unsafe extern "system" fn fake_block_apply(this: *mut c_void) -> HRESULT {
    unsafe { fake(this) }.record("Apply".into());
    S_OK
}

unsafe extern "system" fn fake_block_capture(this: *mut c_void) -> HRESULT {
    unsafe { fake(this) }.record("Capture".into());
    S_OK
}

/// The device of the state blocks.
#[thread_local]
static BLOCKS_DEVICE: Cell<*mut c_void> = Cell::new(null_mut());

/// The lowest reference count that the device had when a block was released.
#[thread_local]
static BLOCKS_DEVICE_LEAST: Cell<u32> = Cell::new(u32::MAX);

/// Releases a state block and updates [`BLOCKS_DEVICE_LEAST`].
unsafe extern "system" fn fake_block_release(this: *mut c_void) -> u32 {
    let device = unsafe { fake(BLOCKS_DEVICE.get()) }.refs();
    BLOCKS_DEVICE_LEAST.set(min(BLOCKS_DEVICE_LEAST.get(), device));
    unsafe { fake_release(this) }
}

/// A Direct3D 8 device on top of the Direct3D 9 device `device9`.
fn device8_on(device9: NonNull<c_void>) -> *mut c_void {
    let d3d9 = Fake::bare();
    let d3d8 = new_d3d8(d3d9.non_null()).as_ptr();
    let device = unsafe { new_device8(device9, d3d8) }.as_ptr();
    // The device keeps the object that created it.
    assert_eq!(unsafe { (D3D8_VTBL.Release)(d3d8) }, 1);
    device
}

/// A Direct3D 8 device on top of an unplanned Direct3D 9 device wrapper, which is on top of a fake device.
/// Also returns the fake, whose methods are set by `fill`.
fn device8_over_wrapper(fill: impl FnOnce(&mut IDirect3DDevice9_Vtbl)) -> (*mut c_void, &'static Fake) {
    let device9 = Fake::new(fill);
    let wrapper = unplanned_device(device9.non_null());
    (device8_on(wrapper), device9)
}

/// A Direct3D 8 device directly on top of a fake Direct3D 9 device. Also returns the fake, whose methods are set by `fill`.
fn device8(fill: impl FnOnce(&mut IDirect3DDevice9_Vtbl)) -> (*mut c_void, &'static Fake) {
    let device9 = Fake::new(fill);
    (device8_on(device9.non_null()), device9)
}

fn texture9() -> &'static Fake {
    Fake::new::<IDirect3DTexture9_Vtbl>(|vtbl| {
        vtbl.base__.GetLevelCount = fake_level_count;
        vtbl.base__.base__.SetPriority = fake_set_priority;
        vtbl.GetSurfaceLevel = fake_get_surface_level;
    })
}

fn back_buffer_slots(vtbl: &mut IDirect3DDevice9_Vtbl) {
    vtbl.GetBackBuffer = fake_get_back_buffer;
    vtbl.GetSwapChain = fake_get_swap_chain;
}

#[test]
fn forwarded_methods() {
    let (device, device9) = device8(|vtbl| {
        vtbl.Clear = fake_clear;
        vtbl.GetTexture = fake_get_texture;
    });
    let rect = D3DRECT::default();
    let hr = unsafe { (DEVICE8_VTBL.Clear)(device, 1, &raw const rect, 3, 0xff20_3040, 0.5, 7) };
    assert_eq!(hr, HRESULT(0x0876_0001));
    assert_eq!(device9.called(), ["Clear 1 true 0x3 0xff203040 0.5 7"]);

    // These methods belong to base interfaces in Direct3D 9.
    let texture9 = texture9();
    device9.gives.set(texture9.ptr());
    let mut texture = null_mut();
    ok(unsafe { (DEVICE8_VTBL.GetTexture)(device, 0, &raw mut texture) });
    assert_eq!(unsafe { (TEXTURE8_VTBL.GetLevelCount)(texture) }, 9);
    assert_eq!(unsafe { (TEXTURE8_VTBL.SetPriority)(texture, 5) }, 3);
    assert_eq!(texture9.called(), ["GetLevelCount", "SetPriority 5"]);
    assert_eq!(unsafe { (TEXTURE8_VTBL.Release)(texture) }, 0);
    assert_eq!(unsafe { (DEVICE8_VTBL.Release)(device) }, 0);
}

#[test]
fn refused_methods() {
    let (device, _) = device8(|_| {});
    let mut cube = dangling_mut();
    let hr =
        unsafe { (DEVICE8_VTBL.CreateCubeTexture)(device, 64, 1, 0, D3DFMT_A8R8G8B8, D3DPOOL_MANAGED, &raw mut cube) };
    assert_eq!(hr, D3DERR_NOTAVAILABLE);
    assert!(cube.is_null());

    let mut target = dangling_mut();
    assert_eq!(
        unsafe { (DEVICE8_VTBL.GetRenderTarget)(device, &raw mut target) },
        D3DERR_NOTAVAILABLE
    );
    assert!(target.is_null());

    assert_eq!(unsafe { (DEVICE8_VTBL.BeginStateBlock)(device) }, D3DERR_NOTAVAILABLE);

    // This method returns a count.
    let d3d8 = new_d3d8(Fake::bare().non_null()).as_ptr();
    assert_eq!(unsafe { (D3D8_VTBL.GetAdapterModeCount)(d3d8, 0) }, 0);
    assert_eq!(unsafe { (D3D8_VTBL.Release)(d3d8) }, 0);
    assert_eq!(unsafe { (DEVICE8_VTBL.Release)(device) }, 0);
}

#[test]
fn query_interface() {
    let (device, _) = device8(|_| {});
    let mut out = null_mut();
    for iid in [IUnknown::IID, IID_IDIRECT3D_DEVICE8] {
        let hr = unsafe { (DEVICE8_VTBL.QueryInterface)(device, &raw const iid, &raw mut out) };
        assert_eq!(hr, S_OK);
        assert_eq!(out, device);
        assert_eq!(unsafe { (DEVICE8_VTBL.Release)(device) }, 1);
    }

    // The games' D3DX8 asks a device for this interface.
    let iid = IID_IDIRECT3D_BASE_TEXTURE8;
    let hr = unsafe { (DEVICE8_VTBL.QueryInterface)(device, &raw const iid, &raw mut out) };
    assert_eq!(hr, E_NOINTERFACE);
    assert!(out.is_null());
    assert_eq!(unsafe { (DEVICE8_VTBL.Release)(device) }, 0);
}

#[test]
fn resource_identity_and_lifetime() {
    let (device, device9) = device8(|vtbl| vtbl.GetTexture = fake_get_texture);
    let texture9 = texture9();
    device9.gives.set(texture9.ptr());

    let get = || {
        let mut texture = null_mut();
        let hr = unsafe { (DEVICE8_VTBL.GetTexture)(device, 0, &raw mut texture) };
        ok(hr);
        texture
    };

    let (first, second) = (get(), get());
    assert_eq!(first, second);

    // The test also holds a reference to the Direct3D 9 texture.
    assert_eq!(texture9.refs(), 2);
    assert_eq!(unsafe { (DEVICE8_VTBL.AddRef)(device) }, 3);
    assert_eq!(unsafe { (DEVICE8_VTBL.Release)(device) }, 2);

    let mut owner = null_mut();
    ok(unsafe { (TEXTURE8_VTBL.GetDevice)(first, &raw mut owner) });
    assert_eq!(owner, device);
    assert_eq!(unsafe { (DEVICE8_VTBL.Release)(device) }, 2);

    assert_eq!(unsafe { (TEXTURE8_VTBL.Release)(first) }, 1);
    assert_eq!(unsafe { (TEXTURE8_VTBL.Release)(second) }, 0);
    assert_eq!(texture9.refs(), 1);

    let again = get();
    assert_eq!(texture9.refs(), 2);
    assert_eq!(unsafe { (DEVICE8_VTBL.Release)(device) }, 1);
    assert_eq!(device9.refs(), 1, "the texture keeps the device");
    assert_eq!(unsafe { (TEXTURE8_VTBL.Release)(again) }, 0);
    assert_eq!(texture9.refs(), 1);
    assert_eq!(device9.refs(), 0);
}

#[test]
fn surface_container() {
    let surface = |container| {
        let s = Fake::new::<IDirect3DSurface9_Vtbl>(|vtbl| vtbl.GetContainer = fake_get_container);
        s.gives.set(container);
        s
    };

    let (device, device9) = device8(|vtbl| vtbl.GetTexture = fake_get_texture);
    let texture9 = texture9();

    device9.gives.set(texture9.ptr());
    let mut texture = null_mut();
    ok(unsafe { (DEVICE8_VTBL.GetTexture)(device, 0, &raw mut texture) });

    // This surface is a level of the texture.
    texture9.gives.set(surface(texture9.ptr()).ptr());
    let mut level = null_mut();
    ok(unsafe { (TEXTURE8_VTBL.GetSurfaceLevel)(texture, 0, &raw mut level) });
    let mut container = null_mut();
    for iid in [IID_IDIRECT3D_BASE_TEXTURE8, IID_IDIRECT3D_TEXTURE8] {
        let hr = unsafe { (SURFACE8_VTBL.GetContainer)(level, &raw const iid, &raw mut container) };
        assert_eq!(hr, S_OK);
        assert_eq!(container, texture);
        unsafe { (TEXTURE8_VTBL.Release)(texture) };
    }
    let iid = IID_IDIRECT3D_DEVICE8;
    let hr = unsafe { (SURFACE8_VTBL.GetContainer)(level, &raw const iid, &raw mut container) };
    assert_eq!(hr, E_NOINTERFACE);
    unsafe { (SURFACE8_VTBL.Release)(level) };

    // This surface does not belong to a texture.
    texture9.gives.set(surface(null_mut()).ptr());
    ok(unsafe { (TEXTURE8_VTBL.GetSurfaceLevel)(texture, 0, &raw mut level) });
    let iid = IID_IDIRECT3D_BASE_TEXTURE8;
    let hr = unsafe { (SURFACE8_VTBL.GetContainer)(level, &raw const iid, &raw mut container) };
    assert_eq!(hr, E_NOINTERFACE);
    let iid = IID_IDIRECT3D_DEVICE8;
    let hr = unsafe { (SURFACE8_VTBL.GetContainer)(level, &raw const iid, &raw mut container) };
    assert_eq!(hr, S_OK);
    assert_eq!(container, device);

    unsafe { (DEVICE8_VTBL.Release)(device) };
    unsafe { (SURFACE8_VTBL.Release)(level) };
    unsafe { (TEXTURE8_VTBL.Release)(texture) };
    assert_eq!(unsafe { (DEVICE8_VTBL.Release)(device) }, 0);
}

/// Games can get and release surfaces on loader threads and the main thread at the same time.
#[test]
fn concurrent_surface_release() {
    let (device, device9) = device8_over_wrapper(back_buffer_slots);
    let surface9 = Fake::new::<IDirect3DSurface9_Vtbl>(|_| {});
    device9.gives.set(surface9.ptr());
    let device = device.expose_provenance();
    let threads: Vec<_> = (0..4)
        .map(|_| {
            spawn(move || {
                let device = with_exposed_provenance_mut(device);
                for _ in 0..200_000 {
                    let mut surface = null_mut();
                    let kind = D3DBACKBUFFER_TYPE_MONO;
                    let hr = unsafe { (DEVICE8_VTBL.GetBackBuffer)(device, 0, kind, &raw mut surface) };
                    ok(hr);
                    unsafe { (SURFACE8_VTBL.Release)(surface) };
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().expect("a thread ended early");
    }
    // The test's own reference is left.
    assert_eq!(surface9.refs(), 1);
}

#[test]
fn back_buffer_lockable_flag() {
    let swap_chain =
        Fake::new::<IDirect3DSwapChain9_Vtbl>(|vtbl| vtbl.GetPresentParameters = fake_get_present_parameters);
    SWAP_CHAIN.set(swap_chain.ptr());
    for lockable in [false, true] {
        SWAP_CHAIN_LOCKABLE.set(lockable);
        let (device, device9) = device8_over_wrapper(back_buffer_slots);
        let surface9 = Fake::new::<IDirect3DSurface9_Vtbl>(|_| {});
        device9.gives.set(surface9.ptr());
        let mut surface = null_mut();
        ok(unsafe { (DEVICE8_VTBL.GetBackBuffer)(device, 0, D3DBACKBUFFER_TYPE_MONO, &raw mut surface) });
        // D3DX8 reads bit 26 of the word at this offset.
        let flags = unsafe { surface.byte_add(0x10).cast::<u32>().read() };
        assert_eq!(flags & 0x0400_0000 != 0, lockable);
        unsafe { (SURFACE8_VTBL.Release)(surface) };
        assert_eq!(unsafe { (DEVICE8_VTBL.Release)(device) }, 0);
        assert_eq!(surface9.refs(), 1);
    }

    assert_eq!(swap_chain.refs(), 1);
}

#[test]
fn state_blocks() {
    let (device, device9) = device8(|vtbl| {
        vtbl.CreateStateBlock = fake_create_state_block;
        vtbl.SetIndices = fake_set_indices;
        vtbl.DrawIndexedPrimitive = fake_draw_indexed;
    });
    let block9 = Fake::new::<IDirect3DStateBlock9_Vtbl>(|vtbl| {
        vtbl.base__.Release = fake_block_release;
        vtbl.Capture = fake_block_capture;
        vtbl.Apply = fake_block_apply;
    });
    device9.gives.set(block9.ptr());
    BLOCKS_DEVICE.set(device9.ptr());

    let draw = || unsafe { (DEVICE8_VTBL.DrawIndexedPrimitive)(device, D3DPT_TRIANGLELIST, 0, 4, 3, 2) };

    ok(draw());
    assert_eq!(device9.called(), NOTHING);

    // Any of our objects can act as the index buffer.
    let buffer = new_d3d8(Fake::bare().non_null()).as_ptr();
    ok(unsafe { (DEVICE8_VTBL.SetIndices)(device, buffer, 7) });

    let mut all = 0;
    let mut pixel = 0;
    let create = |kind, token: &mut _| unsafe { (DEVICE8_VTBL.CreateStateBlock)(device, kind, &raw mut *token) };
    ok(create(D3DSBT_ALL, &mut all));
    ok(create(D3DSBT_PIXELSTATE, &mut pixel));
    ok(unsafe { (DEVICE8_VTBL.SetIndices)(device, null_mut(), 0) });
    assert_eq!((all, pixel), (1, 2));
    device9.called();
    ok(draw());
    assert_eq!(device9.called(), NOTHING, "nothing bound");

    // Only a block of all state restores the index binding.
    ok(unsafe { (DEVICE8_VTBL.ApplyStateBlock)(device, pixel) });
    ok(draw());
    assert_eq!(device9.called(), NOTHING);
    ok(unsafe { (DEVICE8_VTBL.ApplyStateBlock)(device, all) });
    ok(draw());
    assert_eq!(device9.called(), ["DrawIndexedPrimitive 7 0 4 3 2"]);

    ok(unsafe { (DEVICE8_VTBL.SetIndices)(device, null_mut(), 0) });
    ok(unsafe { (DEVICE8_VTBL.CaptureStateBlock)(device, all) });
    ok(unsafe { (DEVICE8_VTBL.SetIndices)(device, buffer, 9) });
    ok(unsafe { (DEVICE8_VTBL.ApplyStateBlock)(device, all) });
    device9.called();
    ok(draw());
    assert_eq!(device9.called(), NOTHING);
    assert_eq!(block9.called(), ["Apply", "Apply", "Capture", "Apply"]);

    ok(unsafe { (DEVICE8_VTBL.ApplyStateBlock)(device, 0) });
    ok(unsafe { (DEVICE8_VTBL.DeleteStateBlock)(device, all) });
    for call in [
        DEVICE8_VTBL.ApplyStateBlock,
        DEVICE8_VTBL.CaptureStateBlock,
        DEVICE8_VTBL.DeleteStateBlock,
    ] {
        assert_eq!(unsafe { call(device, all) }, D3DERR_INVALIDCALL);
    }
    ok(create(D3DSBT_ALL, &mut all));
    assert_eq!(all, 3);

    // The device releases the remaining blocks before it releases the Direct3D 9 device.
    assert_eq!(block9.refs(), 3);
    assert_eq!(unsafe { (DEVICE8_VTBL.Release)(device) }, 0);
    assert_eq!(block9.refs(), 1);
    assert_eq!(BLOCKS_DEVICE_LEAST.get(), 1, "no block was released after the device");
    assert_eq!(unsafe { (D3D8_VTBL.Release)(buffer) }, 0);
}

/// This matches Wine's `test_draw_primitive` for d3d8, which passes on Windows.
#[test]
fn index_binding_after_draw_from_memory() {
    let (device, device9) = device8(|vtbl| {
        vtbl.SetIndices = fake_set_indices;
        vtbl.GetIndices = fake_get_no_indices;
        vtbl.DrawIndexedPrimitive = fake_draw_indexed;
        vtbl.DrawIndexedPrimitiveUP = fake_draw_indexed_up;
    });

    let draw = || unsafe { (DEVICE8_VTBL.DrawIndexedPrimitive)(device, D3DPT_TRIANGLELIST, 0, 4, 3, 2) };
    let draw_up = |stride| unsafe {
        (DEVICE8_VTBL.DrawIndexedPrimitiveUP)(
            device,
            D3DPT_TRIANGLELIST,
            0,
            4,
            2,
            null(),
            D3DFMT_INDEX16,
            null(),
            stride,
        )
    };

    let buffer = new_d3d8(Fake::bare().non_null()).as_ptr();
    ok(unsafe { (DEVICE8_VTBL.SetIndices)(device, buffer, 7) });

    // A failed draw does not change the binding.
    assert_eq!(draw_up(0), D3DERR_INVALIDCALL);
    device9.called();
    ok(draw());
    assert_eq!(device9.called(), ["DrawIndexedPrimitive 7 0 4 3 2"]);

    ok(draw_up(16));
    assert_eq!(device9.called(), ["DrawIndexedPrimitiveUP 0 4 2 16"]);
    ok(draw());
    assert_eq!(device9.called(), NOTHING);

    let mut bound = buffer;
    let mut base = 7;
    ok(unsafe { (DEVICE8_VTBL.GetIndices)(device, &raw mut bound, &raw mut base) });
    assert!(bound.is_null());
    assert_eq!(base, 0);
    assert_eq!(unsafe { (DEVICE8_VTBL.Release)(device) }, 0);
    assert_eq!(unsafe { (D3D8_VTBL.Release)(buffer) }, 0);
}

#[test]
fn moved_and_missing_states() {
    let (device, device9) = device8(|vtbl| {
        vtbl.SetRenderState = fake_set_render_state;
        vtbl.SetSamplerState = fake_set_sampler_state;
        vtbl.SetTextureStageState = fake_set_texture_stage_state;
    });

    // Direct3D 9 only has the first of these.
    ok(unsafe { (DEVICE8_VTBL.SetRenderState)(device, 27, 1) });
    ok(unsafe { (DEVICE8_VTBL.SetRenderState)(device, 40, 0) });
    ok(unsafe { (DEVICE8_VTBL.SetRenderState)(device, 47, 5) });
    assert_eq!(device9.called(), ["SetRenderState 27 1"]);
    let mut value = 99;
    ok(unsafe { (DEVICE8_VTBL.GetRenderState)(device, 47, &raw mut value) });
    assert_eq!(value, 5);

    // The initial value of patch segments is 1.
    ok(unsafe { (DEVICE8_VTBL.GetRenderState)(device, 164, &raw mut value) });
    assert_eq!(value, 1f32.to_bits());

    assert_eq!(
        unsafe { (DEVICE8_VTBL.GetRenderState)(device, 47, null_mut()) },
        D3DERR_INVALIDCALL
    );

    // Only the first of these is a sampler state in Direct3D 9.
    ok(unsafe { (DEVICE8_VTBL.SetTextureStageState)(device, 1, 16, 2) });
    ok(unsafe { (DEVICE8_VTBL.SetTextureStageState)(device, 1, 1, 4) });
    assert_eq!(
        device9.called(),
        [
            format!("SetSamplerState 1 {} 2", D3DSAMP_MAGFILTER.0),
            "SetTextureStageState 1 1 4".to_owned(),
        ]
    );

    assert_eq!(
        unsafe { (DEVICE8_VTBL.SetVertexShader)(device, 0xf000_0004) },
        D3DERR_INVALIDCALL
    );
    assert_eq!(unsafe { (DEVICE8_VTBL.SetPixelShader)(device, 1) }, D3DERR_INVALIDCALL);
    assert_eq!(
        unsafe { (DEVICE8_VTBL.CopyRects)(device, null_mut(), null(), 0, null_mut(), null()) },
        D3DERR_INVALIDCALL
    );
    assert_eq!(unsafe { (DEVICE8_VTBL.Release)(device) }, 0);
}
