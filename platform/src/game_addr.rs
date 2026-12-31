//! Utilities for fixed addresses in the game's memory.

use crate::modules::{host_range, in_host_image};
use crate::thread::MainToken;
use crate::{Hex, log_once};
use std::marker::PhantomData;
use std::num::NonZero;
use std::ptr::{read_volatile, with_exposed_provenance, with_exposed_provenance_mut, write_volatile};
use tracing::warn;

#[cfg(test)]
use std::ptr::from_ref;

/// The preferred image base of every supported game executable.
// This is not read from the image's header because Wine does not update `ImageBase` when it relocates an executable.
const PREFERRED_BASE: usize = 0x0040_0000;

/// How far the host executable is loaded from [`PREFERRED_BASE`].
/// Returns 0 if this is unknown, in which case accesses to the image are refused anyway.
pub(crate) fn host_slide() -> usize {
    host_range().map_or(0, |r| r.base.wrapping_sub(PREFERRED_BASE))
}

/// Where the address `va` is in the host executable. `va` assumes that the executable is at [`PREFERRED_BASE`].
pub(crate) fn live(va: usize) -> usize {
    va.wrapping_add(host_slide())
}

/// The address that `object` would have at [`PREFERRED_BASE`]. This is the inverse of [`live`] for a static of the test binary.
#[cfg(test)]
pub(crate) fn static_va<T>(object: &'static T) -> usize {
    from_ref(object).expose_provenance().wrapping_sub(host_slide())
}

/// The address of a `T` in the host executable's image.
pub(crate) struct GameAddr<T> {
    addr: NonZero<usize>,
    _t: PhantomData<fn() -> T>,
}

impl<T> Clone for GameAddr<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for GameAddr<T> {}

impl<T: Copy + Default> GameAddr<T> {
    /// # Safety
    ///
    /// In the targeted build of the game, `addr` must point to a value of layout `T` for the process's lifetime.
    /// Reads must not race with a write by another thread.
    ///
    /// # Panics
    ///
    /// Panics if `addr` is null or not aligned for `T`.
    pub(crate) const unsafe fn new(addr: usize) -> Self {
        assert!(
            addr.is_multiple_of(align_of::<T>()),
            "a game address is aligned for its type"
        );
        let addr = NonZero::new(addr).expect("a game address is never null");
        Self { addr, _t: PhantomData }
    }

    /// The address in the host executable as it is loaded.
    pub(crate) fn addr(self) -> usize {
        live(self.addr.get())
    }

    /// Reads the value. Returns `T::default()` if it is not entirely inside the host executable's image.
    pub(crate) fn read(self) -> T {
        let addr = self.addr();
        if !in_host_image(addr, size_of::<T>()) {
            log_once! {
                warn!(kind = "game_addr_read_skipped", addr = %Hex(addr));
            }
            return T::default();
        }
        unsafe { read_volatile(with_exposed_provenance(addr)) }
    }

    /// Writes the value. Does nothing if it is not entirely inside the host executable's image.
    ///
    /// # Safety
    ///
    /// The address must be writable data of the game, and no other thread may read or write it at the same time.
    pub(crate) unsafe fn write(self, value: T) {
        let addr = self.addr();
        if in_host_image(addr, size_of::<T>()) {
            unsafe { write_volatile(with_exposed_provenance_mut(addr), value) };
        }
    }
}

/// A `T` at a fixed offset in an object allocated by the game. The object is found through the game's pointer to it.
pub(crate) struct ObjectField<T> {
    object: GameAddr<Option<NonZero<usize>>>,
    offset: usize,
    _t: PhantomData<fn() -> T>,
}

impl<T> Clone for ObjectField<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for ObjectField<T> {}

impl<T: Copy> ObjectField<T> {
    /// # Safety
    ///
    /// In the targeted build of the game, `pointer` must be the address of a pointer. Whenever the render thread runs neopatch's code,
    /// the pointer must be null or point to a live object with a value of layout `T` at `offset`, which no other thread accesses.
    ///
    /// # Panics
    ///
    /// Panics if `pointer` is null or if either argument is not aligned for its type.
    pub(crate) const unsafe fn new(pointer: usize, offset: usize) -> Self {
        assert!(
            offset.is_multiple_of(align_of::<T>()),
            "an offset is aligned for its field's type"
        );
        // SAFETY: Guaranteed by the caller.
        let object = unsafe { GameAddr::new(pointer) };
        Self { object, offset, _t: PhantomData }
    }

    /// The field `bytes` after this one in the same object.
    ///
    /// # Safety
    ///
    /// The requirements of [`Self::new`] must hold for the resulting field.
    pub(crate) const unsafe fn byte_add(self, bytes: usize) -> Self {
        Self { offset: self.offset + bytes, ..self }
    }

    /// The address of the field. Returns `None` if there is no object.
    fn field(self) -> Option<*mut T> {
        let object = self.object.read()?;
        Some(with_exposed_provenance_mut(object.get().wrapping_add(self.offset)))
    }

    /// Reads the field. Returns `None` if there is no object.
    pub(crate) fn read(self, _tok: &MainToken) -> Option<T> {
        // SAFETY: This is the render thread, so the object is live as required by `Self::new`.
        self.field().map(|field| unsafe { read_volatile(field) })
    }

    /// Writes the field. Does nothing if there is no object.
    ///
    /// # Safety
    ///
    /// The game must be able to handle `value`.
    pub(crate) unsafe fn write(self, _tok: &MainToken, value: T) {
        if let Some(field) = self.field() {
            // SAFETY: This is the render thread, so the object is live as required by `Self::new`.
            unsafe { write_volatile(field, value) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::GameAddr;

    #[test]
    fn read_outside_image() {
        // This address is below the preferred base, so it is outside the image wherever the test binary is loaded.
        let outside = unsafe { GameAddr::<u32>::new(0x10) };
        assert_eq!(outside.read(), 0);
    }
}
