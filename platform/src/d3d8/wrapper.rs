//! Direct3D 8 wrapper objects.
//!
//! - [`D3d8`] wraps the Direct3D 9 wrapper that `Direct3DCreate9` would give to a game, and [`Device8`] wraps that wrapper's device.
//! - [`Resource8`] (a surface, texture, vertex buffer, or index buffer) wraps the real Direct3D 9 resource,
//!   which Direct3D 9 games get without a wrapper.
//!
//! As in Direct3D 8, each live resource holds a reference to its device. While the game holds a resource, every getter returns
//! the same Direct3D 8 object for it (see [`Device8::wrap`]). After it is fully released, a later getter creates a new object.

use super::forwarders::{
    D3D8_IIDS, D3D8_VTBL, DEVICE8_IIDS, DEVICE8_VTBL, INDEX_BUFFER8_IIDS, INDEX_BUFFER8_VTBL, SURFACE8_IIDS,
    SURFACE8_VTBL, TEXTURE8_IIDS, TEXTURE8_VTBL, VERTEX_BUFFER8_IIDS, VERTEX_BUFFER8_VTBL,
};
use super::types::KEPT_RENDER_STATES;
use crate::AddrMap;
use crate::com::{Header, Ref, Wrapper, boxed};
use std::collections::hash_map::Entry;
use std::ffi::c_void;
use std::marker::PhantomData;
use std::mem::offset_of;
use std::ptr::{NonNull, null_mut, with_exposed_provenance_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::nonpoison::{Mutex, MutexGuard};
use windows::Win32::Graphics::Direct3D9::{D3DSTATEBLOCKTYPE, IDirect3DStateBlock9};
use windows::core::{GUID, IUnknown, Interface as _};

/// The `IDirect3D8` given to the game.
#[repr(C)]
pub(super) struct D3d8 {
    header: Header,
}

// SAFETY: The struct is `#[repr(C)]` and its first field is the header.
unsafe impl Wrapper for D3d8 {
    const FREED: Option<&'static str> = Some("d3d8_wrapper_freed");
    const OURS: &'static [GUID] = D3D8_IIDS;
}

/// Wraps a Direct3D 9 wrapper (see [`crate::d3d9::create_wrapped`]) and takes over its reference.
pub(super) fn new_d3d8(d3d9: NonNull<c_void>) -> NonNull<c_void> {
    boxed(D3d8 {
        header: Header::new(NonNull::from_ref(&D3D8_VTBL).cast(), d3d9),
    })
}

/// A state block that the game refers to by token.
pub(super) struct Block {
    pub(super) token: u32,
    pub(super) state: IDirect3DStateBlock9,
    pub(super) kind: D3DSTATEBLOCKTYPE,
    /// The index binding when the block was created or last captured. Direct3D 9's block does not contain this.
    pub(super) indices: Indices,
}

/// The part of `SetIndices` that Direct3D 9 does not keep.
#[derive(Clone, Copy, Default)]
pub(super) struct Indices {
    /// Whether an index buffer is bound. If not, then an indexed draw does nothing in Direct3D 8 and fails in Direct3D 9.
    pub(super) bound: bool,
    /// The base vertex index. Direct3D 9 takes this in each indexed draw instead.
    pub(super) base_vertex: u32,
}

/// The parts of a device that are behind its lock. The only Direct3D call made while the lock is held is a state block's `AddRef`.
#[derive(Default)]
pub(super) struct Tables {
    pub(super) blocks: Vec<Block>,
    /// The last token given to the game; 0 before the first.
    /// Tokens count up from 1 and are never reused, so the token of a deleted block stays invalid.
    pub(super) last_token: u32,
    /// The live Direct3D 8 object of each Direct3D 9 object, both as addresses.
    /// An object removes its entry when it is freed.
    resources: AddrMap,
}

/// The `IDirect3DDevice8` given to the game. This wraps a Direct3D 9 device wrapper.
#[repr(C)]
pub(super) struct Device8 {
    header: Header,
    /// The object that created the device. Returned by `GetDirect3D`.
    pub(super) d3d8: Ref<D3d8>,
    tables: Mutex<Tables>,
    indices_bound: AtomicBool,
    base_vertex: AtomicU32,
    /// The values of [`super::types::KEPT_RENDER_STATES`].
    pub(super) kept_render_states: [AtomicU32; 5],
}

// SAFETY: The struct is `#[repr(C)]` and its first field is the header.
unsafe impl Wrapper for Device8 {
    const FREED: Option<&'static str> = Some("device8_wrapper_freed");
    const OURS: &'static [GUID] = DEVICE8_IIDS;
}

impl Drop for Device8 {
    /// State blocks that the game did not delete are released first because each holds a reference to the real device.
    /// The fields are then dropped in order: the header releases the Direct3D 9 device wrapper, followed by `d3d8`.
    fn drop(&mut self) {
        self.tables.get_mut().blocks.clear();
    }
}

impl Device8 {
    pub(super) fn tables(&self) -> MutexGuard<'_, Tables> {
        self.tables.lock()
    }

    pub(super) fn indices(&self) -> Indices {
        Indices {
            bound: self.indices_bound.load(Ordering::Relaxed),
            base_vertex: self.base_vertex.load(Ordering::Relaxed),
        }
    }

    pub(super) fn set_indices(&self, indices: Indices) {
        self.indices_bound.store(indices.bound, Ordering::Relaxed);
        self.base_vertex.store(indices.base_vertex, Ordering::Relaxed);
    }

    /// The Direct3D 8 object for the Direct3D 9 resource `real` on the device `this`. This takes over `real`'s reference.
    /// If the game already holds an object for `real`, then that object is returned with another reference.
    /// Otherwise, a new one is created with `flags` as its [`Resource8::internal_flags`]. Returns null if `real` is null.
    ///
    /// # Safety
    ///
    /// `this` must be a live device. `real` must be null or a live Direct3D 9 resource on that device of the kind that `K` wraps,
    /// with one reference that the caller can give away.
    pub(super) unsafe fn wrap<K: Kind>(this: *mut c_void, real: *mut c_void, flags: u32) -> *mut c_void {
        let Some(real) = NonNull::new(real) else {
            return null_mut();
        };
        let mut tables = unsafe { Self::from_ptr(this) }.tables();
        if let Some(&live) = tables.resources.get(&real.as_ptr().addr())
            && let live = with_exposed_provenance_mut::<c_void>(live)
            // SAFETY: An object is only freed after it is removed from the table, which happens under the lock.
            && unsafe { &*live.cast::<Header>() }.upgrade()
        {
            drop(tables);
            // The live object has its own reference to the resource, so the caller's is released.
            drop(unsafe { IUnknown::from_raw(real.as_ptr()) });
            return live;
        }
        let made = boxed(Resource8::<K> {
            header: Header::new(K::VTBL, real),
            device: unsafe { Ref::new(this) },
            internal_flags: flags,
            kind: PhantomData,
        })
        .as_ptr();
        tables.resources.insert(real.as_ptr().addr(), made.expose_provenance());
        made
    }
}

/// Wraps a Direct3D 9 device wrapper and takes over its reference. `d3d8` is the object that created it.
///
/// # Safety
///
/// `d3d8` must be a live [`D3d8`], and `device9` must be a Direct3D 9 device wrapper.
pub(super) unsafe fn new_device8(device9: NonNull<c_void>, d3d8: *mut c_void) -> NonNull<c_void> {
    boxed(Device8 {
        header: Header::new(NonNull::from_ref(&DEVICE8_VTBL).cast(), device9),
        d3d8: unsafe { Ref::new(d3d8) },
        tables: Mutex::default(),
        indices_bound: AtomicBool::new(false),
        base_vertex: AtomicU32::new(0),
        kept_render_states: KEPT_RENDER_STATES.map(|(_, start)| AtomicU32::new(start)),
    })
}

/// A kind of resource.
pub(super) trait Kind: 'static {
    /// The interfaces of the resource.
    const IIDS: &'static [GUID];
    /// The vtable of the resource.
    const VTBL: NonNull<c_void>;
}

pub(super) struct SurfaceKind;
pub(super) struct TextureKind;
pub(super) struct VertexBufferKind;
pub(super) struct IndexBufferKind;

impl Kind for SurfaceKind {
    const IIDS: &'static [GUID] = SURFACE8_IIDS;
    const VTBL: NonNull<c_void> = NonNull::from_ref(&SURFACE8_VTBL).cast();
}

impl Kind for TextureKind {
    const IIDS: &'static [GUID] = TEXTURE8_IIDS;
    const VTBL: NonNull<c_void> = NonNull::from_ref(&TEXTURE8_VTBL).cast();
}

impl Kind for VertexBufferKind {
    const IIDS: &'static [GUID] = VERTEX_BUFFER8_IIDS;
    const VTBL: NonNull<c_void> = NonNull::from_ref(&VERTEX_BUFFER8_VTBL).cast();
}

impl Kind for IndexBufferKind {
    const IIDS: &'static [GUID] = INDEX_BUFFER8_IIDS;
    const VTBL: NonNull<c_void> = NonNull::from_ref(&INDEX_BUFFER8_VTBL).cast();
}

pub(super) type Surface8 = Resource8<SurfaceKind>;
pub(super) type Texture8 = Resource8<TextureKind>;
pub(super) type VertexBuffer8 = Resource8<VertexBufferKind>;
pub(super) type IndexBuffer8 = Resource8<IndexBufferKind>;

/// A Direct3D 8 resource. This wraps the real Direct3D 9 one. All kinds have the same layout.
#[repr(C)]
pub(super) struct Resource8<K: Kind> {
    header: Header,
    /// The device that the resource was created on.
    device: Ref<Device8>,
    /// The flags that `d3d8.dll`'s surface object has at this offset. th08's statically linked D3DX8 reads the [`LOCKABLE`] bit
    /// to choose how to access the pixels of a surface that does not belong to a texture (according to `GetContainer`).
    /// This is 0 for everything except lockable surfaces.
    internal_flags: u32,
    kind: PhantomData<K>,
}

const _: () = assert!(offset_of!(Surface8, internal_flags) == 0x10);

/// The bit of a surface's `internal_flags` that means the surface can be locked directly.
pub(super) const LOCKABLE: u32 = 1 << 26;

// SAFETY: The struct is `#[repr(C)]` and its first field is the header.
unsafe impl<K: Kind> Wrapper for Resource8<K> {
    // Not logged because games create and free hundreds of these.
    const FREED: Option<&'static str> = None;
    const OURS: &'static [GUID] = K::IIDS;
}

impl<K: Kind> Drop for Resource8<K> {
    /// Removes the object from its device's table. A getter may have already replaced it with a new object (see [`Device8::wrap`]).
    /// The fields are then dropped in order, which releases the Direct3D 9 resource and then the device.
    fn drop(&mut self) {
        let this = (&raw const *self).addr();
        let real = self.header.inner_slot().addr();
        if let Entry::Occupied(entry) = self.device.tables().resources.entry(real)
            && *entry.get() == this
        {
            entry.remove();
        }
    }
}

/// The device that a resource of any kind was created on.
///
/// # Safety
///
/// `this` must be a live [`Resource8`].
pub(super) unsafe fn device_of(this: *mut c_void) -> *mut c_void {
    // All kinds have the same layout.
    unsafe { Surface8::from_ptr(this) }.device.as_ptr()
}
