//! Translation of the managed pool, which Direct3D 9Ex lacks. Managed resources are created in the default pool instead,
//! and 2D textures are zeroed like managed ones are.

use crate::d3d9::Layout;
use crate::d3d9::failure::{Failure, filled};
use crate::d3d9::forwarders::dev_CreateTexture;
use crate::log_once;
use std::ffi::c_void;
use std::ptr::null;
use std::sync::atomic::{AtomicU32, Ordering};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D9::{
    D3DFORMAT, D3DPOOL, D3DPOOL_DEFAULT, D3DPOOL_MANAGED, D3DUSAGE_DEPTHSTENCIL, D3DUSAGE_DYNAMIC,
    D3DUSAGE_RENDERTARGET, IDirect3DTexture9,
};
use windows::core::{HRESULT, Interface as _};

/// Number of managed resources translated so far. Logged with the present statistics.
/// On Windows, this also shows whether texture loads by D3DX reached the wrapper (see `crate::d3d9::wrapper::D3d9Wrapper::HIDDEN`).
pub(super) static MANAGED_TRANSLATIONS: AtomicU32 = AtomicU32::new(0);

/// Translates the managed pool to the default pool. Resources become dynamic unless they are render targets or depth-stencil surfaces.
/// This is called by the generated forwarder of every device method that takes a usage and a pool.
pub(in crate::d3d9) fn translate_pool(usage: u32, pool: D3DPOOL) -> (u32, D3DPOOL) {
    if pool != D3DPOOL_MANAGED {
        return (usage, pool);
    }
    MANAGED_TRANSLATIONS.fetch_add(1, Ordering::Relaxed);
    let fixed = D3DUSAGE_RENDERTARGET.cast_unsigned() | D3DUSAGE_DEPTHSTENCIL.cast_unsigned();
    let usage = if usage & fixed == 0 {
        usage | D3DUSAGE_DYNAMIC.cast_unsigned()
    } else {
        usage
    };
    (usage, D3DPOOL_DEFAULT)
}

/// `CreateTexture`. Textures requested in the managed pool are also zeroed, since games rely on managed textures starting out empty.
pub(in crate::d3d9) unsafe extern "system" fn device_create_texture(
    this: *mut c_void,
    width: u32,
    height: u32,
    levels: u32,
    usage: u32,
    format: D3DFORMAT,
    pool: D3DPOOL,
    out: *mut *mut c_void,
    shared: *mut HANDLE,
) -> HRESULT {
    let hr = unsafe { dev_CreateTexture(this, width, height, levels, usage, format, pool, out, shared) };
    if hr.is_ok() && pool == D3DPOOL_MANAGED {
        // SAFETY: A successful call wrote the texture to `out`. Direct3D refuses a null `out`.
        if let Some(texture) = unsafe { IDirect3DTexture9::from_raw_borrowed(&*out) } {
            clear(texture);
        }
    }
    hr
}

/// Zeroes every level of a texture requested in the managed pool.
fn clear(texture: &IDirect3DTexture9) {
    for level in 0..unsafe { texture.GetLevelCount() } {
        if let Err(failure) = clear_level(texture, level) {
            log_once! {
                failure.log("managed_texture_not_cleared");
            }
        }
    }
}

/// Zeroes one level of `texture`. Fails if the format has no known [`Layout`].
fn clear_level(texture: &IDirect3DTexture9, level: u32) -> Result<(), Failure> {
    let desc = Failure::at(
        "level_description",
        filled(|desc| unsafe { texture.GetLevelDesc(level, desc) }),
    )?;
    let layout = Layout::new(desc.Format, desc.Width, desc.Height).ok_or(Failure::without_call("layout"))?;
    // The texture is dynamic and nothing has drawn from it yet, so this does not wait. We don't use a discarding lock because
    // under Wine on NVIDIA, an `R5G6B5` level written through one can show the old contents of the memory Wine recycled for it.
    let locked = Failure::at(
        "lock",
        filled(|locked| unsafe { texture.LockRect(level, locked, null(), 0) }),
    )?;
    let bits = locked.pBits.cast::<u8>();
    let pitch = locked.Pitch.cast_unsigned() as usize;
    for row in 0..layout.rows as usize {
        // SAFETY: The lock covers the level's rows, which are `pitch` bytes apart and at least `row_bytes` long.
        unsafe { bits.add(row * pitch).write_bytes(0, layout.row_bytes as usize) };
    }
    Failure::at("unlock", unsafe { texture.UnlockRect(level) })
}

#[cfg(test)]
mod tests {
    use super::{MANAGED_TRANSLATIONS, clear};
    use crate::com::fake::{Fake, fake};
    use crate::com::other_references;
    use crate::d3d9::Layout;
    use crate::d3d9::failure::{filled, made};
    use crate::d3d9::forwarders::DEVICE_VTBL;
    use crate::d3d9::test_support::{device, direct3d, game_window};
    use crate::d3d9::wrapper::unplanned_device;
    use neopatch_policy::display::Size;
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use std::slice::from_raw_parts as slice_from_raw_parts;
    use std::sync::atomic::Ordering;
    use windows::Win32::Foundation::{E_OUTOFMEMORY, HANDLE, S_OK};
    use windows::Win32::Graphics::Direct3D9::{
        D3DFMT_A4R4G4B4, D3DFMT_A8, D3DFMT_A8R8G8B8, D3DFMT_R5G6B5, D3DFMT_X8R8G8B8, D3DFORMAT, D3DLOCK_READONLY,
        D3DLOCKED_RECT, D3DPOOL, D3DPOOL_DEFAULT, D3DPOOL_MANAGED, D3DPOOL_SYSTEMMEM, D3DUSAGE_DYNAMIC,
        IDirect3DDevice9_Vtbl, IDirect3DDevice9Ex, IDirect3DTexture9, IDirect3DTexture9_Vtbl,
    };
    use windows::core::{HRESULT, IUnknown, Interface as _};

    const WINDOW: Size = Size { w: 64, h: 48 };

    /// Calls `f` with the start and length of each row of each level of `texture`, locked with `flags`.
    fn each_row(texture: &IDirect3DTexture9, flags: u32, mut f: impl FnMut(*mut u8, usize)) {
        for level in 0..unsafe { texture.GetLevelCount() } {
            let desc = filled(|desc| unsafe { texture.GetLevelDesc(level, desc) }).unwrap();
            let layout = Layout::new(desc.Format, desc.Width, desc.Height).expect("a format of known layout");
            let locked: D3DLOCKED_RECT =
                filled(|locked| unsafe { texture.LockRect(level, locked, null(), flags) }).unwrap();
            let bits = locked.pBits.cast::<u8>();
            let pitch = locked.Pitch.cast_unsigned() as usize;
            for row in 0..layout.rows as usize {
                f(unsafe { bits.add(row * pitch) }, layout.row_bytes as usize);
            }
            unsafe { texture.UnlockRect(level) }.unwrap();
        }
    }

    /// The bytes of each row of each level of `texture`.
    fn rows(texture: &IDirect3DTexture9) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        each_row(texture, D3DLOCK_READONLY.cast_unsigned(), |row, len| {
            out.push(unsafe { slice_from_raw_parts(row, len) }.to_vec());
        });
        out
    }

    /// Fills every level of `texture` with `byte`.
    fn fill(texture: &IDirect3DTexture9, byte: u8) {
        each_row(texture, 0, |row, len| unsafe { row.write_bytes(byte, len) });
    }

    /// A dynamic texture in the default pool.
    fn dynamic(dev: &IDirect3DDevice9Ex, (w, h): (u32, u32), levels: u32, format: D3DFORMAT) -> IDirect3DTexture9 {
        let usage = D3DUSAGE_DYNAMIC.cast_unsigned();
        made(|texture| unsafe { dev.CreateTexture(w, h, levels, usage, format, D3DPOOL_DEFAULT, texture, null_mut()) })
            .unwrap()
    }

    #[test]
    fn clear_texture_formats() {
        let d3d = direct3d();
        let hwnd = game_window(WINDOW);
        let dev = device(&d3d, hwnd, hwnd, WINDOW);
        // The odd width makes the pitch wider than a row in the smaller formats.
        // The `X8R8G8B8` case is what catches a discarding lock in `clear_level`; Wine reads the unused byte back as 0xff.
        for format in [
            D3DFMT_A8R8G8B8,
            D3DFMT_X8R8G8B8,
            D3DFMT_R5G6B5,
            D3DFMT_A4R4G4B4,
            D3DFMT_A8,
        ] {
            let texture = dynamic(&dev, (37, 13), 0, format);
            assert_eq!(unsafe { texture.GetLevelCount() }, 6, "{format:?}");
            fill(&texture, 0xa5);
            assert!(rows(&texture).iter().flatten().all(|&b| b == 0xa5), "{format:?}");
            clear(&texture);
            let rows = rows(&texture);
            assert_eq!(rows.len(), 13 + 6 + 3 + 1 + 1 + 1, "{format:?}");
            assert!(rows.iter().flatten().all(|&b| b == 0), "{format:?} was left {rows:x?}");
        }
    }

    /// Records the call and outputs a new reference to the texture in the fake's `gives`.
    /// Fails without writing to `out` if there is none.
    unsafe extern "system" fn fake_create_texture(
        this: *mut c_void,
        width: u32,
        height: u32,
        levels: u32,
        usage: u32,
        format: D3DFORMAT,
        pool: D3DPOOL,
        out: *mut *mut c_void,
        _shared: *mut HANDLE,
    ) -> HRESULT {
        let fake = unsafe { fake(this) };
        fake.record(format!("{width}x{height} {levels} {usage:#x} {} {}", format.0, pool.0));
        let given = fake.gives.get();
        let Some(texture) = (unsafe { IUnknown::from_raw_borrowed(&given) }) else {
            return E_OUTOFMEMORY;
        };
        unsafe { *out = texture.clone().into_raw() };
        S_OK
    }

    #[test]
    fn create_texture_by_pool() {
        let d3d = direct3d();
        let hwnd = game_window(WINDOW);
        let dev = device(&d3d, hwnd, hwnd, WINDOW);
        let device9 = Fake::new::<IDirect3DDevice9_Vtbl>(|vtbl| vtbl.CreateTexture = fake_create_texture);
        let wrapped = unplanned_device(device9.non_null()).as_ptr();
        let create = |usage, pool, out: &mut _| unsafe {
            (DEVICE_VTBL.CreateTexture)(wrapped, 16, 8, 1, usage, D3DFMT_A8R8G8B8, pool, out, null_mut())
        };
        // The calls made and the contents of the returned texture, which was filled with 0xa5.
        let create_filled = |usage, pool| {
            let made = dynamic(&dev, (16, 8), 1, D3DFMT_A8R8G8B8);
            fill(&made, 0xa5);
            device9.gives.set(made.as_raw());
            let mut out = null_mut();
            assert_eq!(create(usage, pool, &mut out), S_OK);
            assert_eq!(out, made.as_raw());
            // SAFETY: The call gave us a reference.
            let texture = unsafe { IDirect3DTexture9::from_raw(out) };
            assert_eq!(other_references(&texture), 1);
            (device9.called(), rows(&texture).concat())
        };
        let translations = || MANAGED_TRANSLATIONS.load(Ordering::Relaxed);
        let call = |s: &str| vec![s.to_owned()];

        assert_eq!(
            create_filled(0, D3DPOOL_MANAGED),
            (call("16x8 1 0x200 21 0"), vec![0; 512])
        );
        assert_eq!(translations(), 1);

        assert_eq!(
            create_filled(0x200, D3DPOOL_DEFAULT),
            (call("16x8 1 0x200 21 0"), vec![0xa5; 512])
        );
        assert_eq!(
            create_filled(0, D3DPOOL_SYSTEMMEM),
            (call("16x8 1 0x0 21 2"), vec![0xa5; 512])
        );
        assert_eq!(translations(), 1);

        // A failed call must not touch `out`. Any call on the fake texture would end the test.
        device9.gives.set(null_mut());
        let held = Fake::new::<IDirect3DTexture9_Vtbl>(|_| {}).ptr();
        let mut out = held;
        assert_eq!(create(0, D3DPOOL_MANAGED, &mut out), E_OUTOFMEMORY);
        assert_eq!(translations(), 2);
        assert_eq!(out, held);
        assert_eq!(device9.called(), call("16x8 1 0x200 21 0"));

        assert_eq!(unsafe { (DEVICE_VTBL.base__.Release)(wrapped) }, 0);
        assert_eq!(device9.refs(), 0);
    }

    /// Records the call and fails.
    unsafe extern "system" fn fake_create_vertex_buffer(
        this: *mut c_void,
        length: u32,
        usage: u32,
        fvf: u32,
        pool: D3DPOOL,
        _out: *mut *mut c_void,
        _shared: *mut HANDLE,
    ) -> HRESULT {
        unsafe { fake(this) }.record(format!("{length} {usage:#x} {fvf:#x} {}", pool.0));
        E_OUTOFMEMORY
    }

    #[test]
    fn create_managed_vertex_buffer() {
        let device9 = Fake::new::<IDirect3DDevice9_Vtbl>(|vtbl| vtbl.CreateVertexBuffer = fake_create_vertex_buffer);
        let wrapped = unplanned_device(device9.non_null()).as_ptr();
        let mut out = null_mut();
        let hr = unsafe {
            (DEVICE_VTBL.CreateVertexBuffer)(wrapped, 64, 0, 0x102, D3DPOOL_MANAGED, &raw mut out, null_mut())
        };
        assert_eq!(hr, E_OUTOFMEMORY);
        assert_eq!(device9.called(), ["64 0x200 0x102 0"]);
        assert_eq!(MANAGED_TRANSLATIONS.load(Ordering::Relaxed), 1);
        assert_eq!(unsafe { (DEVICE_VTBL.base__.Release)(wrapped) }, 0);
        assert_eq!(device9.refs(), 0);
    }
}
