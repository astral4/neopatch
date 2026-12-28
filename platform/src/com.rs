//! Shared logic for COM wrappers.
//!
//! A wrapper is a `#[repr(C)]` struct whose first field is a [`Header`]. The module of each wrapped API adds its own fields after it.
//! Each reference held by a wrapper is a field that releases the reference when dropped, so dropping a wrapper frees everything.

use std::ffi::c_void;
use std::marker::PhantomData;
use std::mem::offset_of;
use std::ops::Deref;
use std::ptr::{NonNull, null_mut};
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use std::sync::nonpoison::Mutex;
use tracing::info;
use windows::Win32::Foundation::{E_NOINTERFACE, E_POINTER, S_OK};
use windows::core::{GUID, HRESULT, IUnknown_Vtbl, Interface};

/// A wrapper type.
///
/// # Safety
///
/// The type must be `#[repr(C)]` with a [`Header`] as its first field.
pub(crate) unsafe trait Wrapper {
    /// The log event's `kind` when a wrapper of this type is freed. `None` if this is not logged.
    const FREED: Option<&'static str>;
    /// The interfaces implemented by every wrapper of this type.
    const OURS: &'static [GUID];
    /// The interfaces to refuse instead of getting from the wrapped object.
    const HIDDEN: &'static [GUID] = &[];

    /// Whether this wrapper implements the interface `iid`. Types that can wrap several interfaces with the same layout
    /// also check for the one that this wrapper was created for.
    fn answers(&self, iid: &GUID) -> bool {
        Self::OURS.contains(iid)
    }

    /// The wrapper behind a pointer.
    ///
    /// # Safety
    ///
    /// `this` must be a live `Self` that outlives the returned reference.
    unsafe fn from_ptr<'a>(this: *mut c_void) -> &'a Self
    where
        Self: Sized,
    {
        unsafe { &*this.cast::<Self>() }
    }
}

/// Boxes a wrapper and returns the pointer to it. The wrapper is freed by [`release`].
pub(crate) fn boxed<W: Wrapper>(wrapper: W) -> NonNull<c_void> {
    Box::into_non_null(Box::new(wrapper)).cast()
}

/// Converts `interface` into a pointer that owns its reference, for a [`Header`] to take over.
pub(crate) fn into_non_null<I: Interface>(interface: I) -> NonNull<c_void> {
    // SAFETY: An interface's pointer is never null.
    unsafe { NonNull::new_unchecked(interface.into_raw()) }
}

/// The first fields of every wrapper.
#[repr(C)]
pub(crate) struct Header {
    vtbl: NonNull<c_void>,
    /// The wrapper's reference count.
    refs: AtomicU32,
    /// The wrapped object. The header owns one reference to it.
    inner: NonNull<c_void>,
}

impl Header {
    /// A header for a wrapper with one reference and the vtable `vtbl`. Takes over one reference to `inner`.
    pub(crate) const fn new(vtbl: NonNull<c_void>, inner: NonNull<c_void>) -> Self {
        Self { vtbl, refs: AtomicU32::new(1), inner }
    }

    /// The wrapped object's pointer. Used for borrowing it as a typed interface.
    pub(crate) const fn inner_slot(&self) -> &*mut c_void {
        // SAFETY: `NonNull<c_void>` has the layout of `*mut c_void`, and nothing can write through a shared reference.
        unsafe { &*(&raw const self.inner).cast::<*mut c_void>() }
    }

    /// Drops one reference to the wrapper. Returns the number of references left. The caller frees the wrapper at 0.
    fn drop_ref(&self) -> u32 {
        // The last reference may be dropped on any thread, which must then see every other thread's use of the wrapper.
        self.refs.fetch_sub(1, Ordering::AcqRel) - 1
    }

    /// Adds a reference to a wrapper that may be getting freed. Returns `false` if it is (i.e. if it has no references left).
    pub(crate) fn upgrade(&self) -> bool {
        self.refs
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| (n != 0).then_some(n + 1))
            .is_ok()
    }
}

impl Drop for Header {
    fn drop(&mut self) {
        let i = self.inner.as_ptr();
        // SAFETY: The header owns one reference to the live wrapped object, which is only released here.
        unsafe { ((*inner_vtbl::<IUnknown_Vtbl>(i)).Release)(i) };
    }
}

/// The offset of the wrapped object in a [`Header`].
pub(crate) const INNER_OFFSET: usize = offset_of!(Header, inner);

/// Defines a method that forwards to the wrapped object's method at `$slot` of the `windows` crate's `$vtbl`.
/// This replaces `this` on the stack with the wrapped object and jumps to its method, which returns directly to the caller.
macro_rules! forward {
    ($vis:vis $name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)?, $vtbl:ident, $($slot:ident).+ $(,)?) => {
        #[unsafe(naked)]
        $vis unsafe extern "system" fn $name(_this: *mut ::std::ffi::c_void $(, $arg: $ty)*) $(-> $ret)? {
            ::std::arch::naked_asm!(
                "mov eax, dword ptr [esp + 4]",
                "mov eax, dword ptr [eax + {inner}]",
                "mov dword ptr [esp + 4], eax",
                "mov eax, dword ptr [eax]",
                "jmp dword ptr [eax + {slot}]",
                inner = const $crate::com::INNER_OFFSET,
                slot = const ::std::mem::offset_of!($vtbl, $($slot).+),
            )
        }
    };
}

pub(crate) use forward;

/// The wrapped object of the wrapper `this`.
///
/// # Safety
///
/// `this` must be one of our wrappers.
pub(crate) unsafe fn inner(this: *mut c_void) -> *mut c_void {
    unsafe { (*this.cast::<Header>()).inner }.as_ptr()
}

/// The vtable of a COM object, viewed as `V`.
///
/// # Safety
///
/// `obj` must be a live COM object whose vtable is at least a `V`.
pub(crate) unsafe fn inner_vtbl<V>(obj: *mut c_void) -> *const V {
    unsafe { *obj.cast::<*const V>() }
}

/// `AddRef` for every wrapper.
///
/// # Safety
///
/// `this` must be a live wrapper.
pub(crate) unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
    unsafe { (*this.cast::<Header>()).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

/// `Release` for a wrapper of type `W`. Dropping the last reference frees the wrapper and releases every reference it holds.
///
/// # Safety
///
/// `this` must be a live `W` that was boxed.
pub(crate) unsafe extern "system" fn release<W: Wrapper>(this: *mut c_void) -> u32 {
    let n = unsafe { &*this.cast::<Header>() }.drop_ref();
    if n == 0 {
        drop(unsafe { Box::from_raw(this.cast::<W>()) });
        if let Some(kind) = W::FREED {
            info!(kind, wrapper = format_args!("{this:p}"));
        }
    }
    n
}

/// An owned reference to a wrapper of type `W`.
pub(crate) struct Ref<W: Wrapper>(NonNull<c_void>, PhantomData<W>);

impl<W: Wrapper> Ref<W> {
    /// Takes a new reference to `this`.
    ///
    /// # Safety
    ///
    /// `this` must be a live `W` that was boxed.
    pub(crate) unsafe fn new(this: *mut c_void) -> Self {
        unsafe { add_ref(this) };
        // SAFETY: A live wrapper is not null.
        Self(unsafe { NonNull::new_unchecked(this) }, PhantomData)
    }

    pub(crate) const fn as_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }
}

impl<W: Wrapper> Deref for Ref<W> {
    type Target = W;

    fn deref(&self) -> &W {
        // SAFETY: The wrapper is a live `W` for as long as this reference to it is held.
        unsafe { W::from_ptr(self.as_ptr()) }
    }
}

impl<W: Wrapper> Drop for Ref<W> {
    fn drop(&mut self) {
        unsafe { release::<W>(self.0.as_ptr()) };
    }
}

/// A weak reference to a wrapper of type `W`. The wrapper clears the slot when it is freed, which may happen on any thread.
pub(crate) struct WeakSlot<W: Wrapper> {
    ptr: AtomicPtr<c_void>,
    /// Held while taking a reference and while a freed wrapper clears the slot.
    /// This keeps the wrapper alive while its reference count is read.
    upgrade_lock: Mutex<()>,
    wrapper: PhantomData<fn() -> W>,
}

impl<W: Wrapper> WeakSlot<W> {
    pub(crate) const fn new() -> Self {
        Self {
            ptr: AtomicPtr::new(null_mut()),
            upgrade_lock: Mutex::new(()),
            wrapper: PhantomData,
        }
    }

    /// Puts `this` in the slot, replacing any other wrapper.
    ///
    /// # Safety
    ///
    /// `this` must be a live `W` that was boxed and that calls [`Self::clear_if`] when dropped.
    pub(crate) unsafe fn set(&self, this: *mut c_void) {
        // A thread that loads the pointer must also see the wrapper's header, which is read by `Self::upgrade`.
        self.ptr.store(this, Ordering::Release);
    }

    /// Empties the slot if it contains `this`. This must be called when `this` is being freed.
    pub(crate) fn clear_if(&self, this: *const W) {
        let _locked = self.upgrade_lock.lock();
        _ = self
            .ptr
            .compare_exchange(this.cast_mut().cast(), null_mut(), Ordering::Relaxed, Ordering::Relaxed);
    }

    /// Takes a reference to the wrapper in the slot. Returns `None` if the slot is empty or the wrapper is being freed.
    pub(crate) fn upgrade(&self) -> Option<Ref<W>> {
        let _locked = self.upgrade_lock.lock();
        let this = NonNull::new(self.as_ptr())?;
        // SAFETY: A wrapper in the slot is a boxed `W` that clears the slot under the lock before it is freed.
        unsafe { this.cast::<Header>().as_ref() }
            .upgrade()
            .then(|| Ref(this, PhantomData))
    }

    /// The wrapper in the slot, or null.
    pub(crate) fn as_ptr(&self) -> *mut c_void {
        self.ptr.load(Ordering::Acquire)
    }
}

/// `QueryInterface` for a wrapper of type `W`. Returns the wrapper itself for the interfaces it implements,
/// refuses [`Wrapper::HIDDEN`] interfaces, and asks the wrapped object for any other interface.
///
/// # Safety
///
/// `this` must be a live `W`. `riid` and `out` must be valid arguments for `QueryInterface`.
pub(crate) unsafe extern "system" fn query_interface<W: Wrapper>(
    this: *mut c_void,
    riid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    let own = unsafe { query_own_interface::<W>(this, riid, out) };
    if own != E_NOINTERFACE || W::HIDDEN.contains(unsafe { &*riid }) {
        return own;
    }
    let i = unsafe { inner(this) };
    unsafe { ((*inner_vtbl::<IUnknown_Vtbl>(i)).QueryInterface)(i, riid, out) }
}

/// `QueryInterface` for a wrapper whose wrapped object is from a different API (e.g. a Direct3D 8 object that wraps a Direct3D 9 one).
/// Returns the wrapper itself for the interfaces it implements and refuses any other interface.
///
/// # Safety
///
/// `this` must be a live `W`. `riid` and `out` must be valid arguments for `QueryInterface`.
pub(crate) unsafe extern "system" fn query_own_interface<W: Wrapper>(
    this: *mut c_void,
    riid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() || riid.is_null() {
        return E_POINTER;
    }
    if unsafe { W::from_ptr(this) }.answers(unsafe { &*riid }) {
        return unsafe { give(this, out, E_POINTER) };
    }
    unsafe { *out = null_mut() };
    E_NOINTERFACE
}

/// Writes the wrapper `object` to `out` with a new reference. Returns `null_out` if `out` is null.
///
/// # Safety
///
/// `object` must be a live wrapper. `out` must be null or writable.
pub(crate) unsafe fn give(object: *mut c_void, out: *mut *mut c_void, null_out: HRESULT) -> HRESULT {
    if out.is_null() {
        return null_out;
    }
    unsafe { add_ref(object) };
    unsafe { *out = object };
    S_OK
}

/// The number of references to the COM object `object` besides the caller's own.
/// This relies on the return value of `Release`, which is exact under Wine.
#[cfg(test)]
pub(crate) fn other_references<I: Interface>(object: &I) -> u32 {
    let raw = object.as_raw();
    // SAFETY: Every COM interface starts with `IUnknown`'s methods, and the reference taken is immediately released.
    let references = unsafe {
        let vtbl = inner_vtbl::<IUnknown_Vtbl>(raw);
        ((*vtbl).AddRef)(raw);
        ((*vtbl).Release)(raw)
    };
    references.saturating_sub(1)
}

/// Stand-ins for real COM objects in wrapper tests.
#[cfg(test)]
pub(crate) mod fake {
    use std::cell::{Cell, RefCell};
    use std::ffi::c_void;
    use std::mem::offset_of;
    use std::ptr::{NonNull, null_mut};
    use std::sync::atomic::{AtomicU32, Ordering};
    use windows::core::IUnknown_Vtbl;

    /// A stand-in for a COM object of any type.
    #[repr(C)]
    pub(crate) struct Fake {
        vtbl: NonNull<*const ()>,
        refs: AtomicU32,
        calls: RefCell<Vec<String>>,
        /// The object returned by methods that return one.
        pub(crate) gives: Cell<*mut c_void>,
    }

    impl Fake {
        /// A fake with one reference and a vtable of type `V`. The vtable has `AddRef`, `Release`, and the methods set by `fill`.
        /// Calling any other method fails the test.
        pub(crate) fn new<V>(fill: impl FnOnce(&mut V)) -> &'static Self {
            const WORD: usize = size_of::<*const ()>();
            const {
                assert!(size_of::<V>() >= size_of::<IUnknown_Vtbl>() && size_of::<V>().is_multiple_of(WORD));
                assert!(align_of::<V>() == align_of::<*const ()>());
            }

            let mut slots = vec![never_called as *const (); size_of::<V>() / WORD];
            slots[offset_of!(IUnknown_Vtbl, AddRef) / WORD] = fake_add_ref as *const ();
            slots[offset_of!(IUnknown_Vtbl, Release) / WORD] = fake_release as *const ();
            let vtbl = Box::into_non_null(slots.into_boxed_slice()).cast();
            // SAFETY: `V` is a COM vtable (i.e. a `#[repr(C)]` struct of only function pointers), so the slots are its fields in order.
            // Each slot has a function's address, and nothing else refers to the slots yet.
            fill(unsafe { vtbl.cast::<V>().as_mut() });
            Box::leak(Box::new(Self {
                vtbl,
                refs: AtomicU32::new(1),
                calls: RefCell::new(Vec::new()),
                gives: Cell::new(null_mut()),
            }))
        }

        /// A fake with one reference and only `AddRef` and `Release`.
        pub(crate) fn bare() -> &'static Self {
            Self::new::<IUnknown_Vtbl>(|_| {})
        }

        pub(crate) fn ptr(&self) -> *mut c_void {
            self.non_null().as_ptr()
        }

        pub(crate) fn non_null(&self) -> NonNull<c_void> {
            NonNull::from(self).cast()
        }

        pub(crate) fn refs(&self) -> u32 {
            self.refs.load(Ordering::Relaxed)
        }

        /// Records a call of one of the fake's methods.
        pub(crate) fn record(&self, call: String) {
            self.calls.borrow_mut().push(call);
        }

        /// Takes the calls recorded so far.
        pub(crate) fn called(&self) -> Vec<String> {
            self.calls.take()
        }
    }

    pub(crate) unsafe fn fake(this: *mut c_void) -> &'static Fake {
        unsafe { &*this.cast::<Fake>() }
    }

    unsafe extern "system" fn never_called() {
        unreachable!("a wrapper called a slot that the fake does not implement");
    }

    pub(crate) unsafe extern "system" fn fake_add_ref(this: *mut c_void) -> u32 {
        unsafe { fake(this) }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub(crate) unsafe extern "system" fn fake_release(this: *mut c_void) -> u32 {
        unsafe { fake(this) }.refs.fetch_sub(1, Ordering::Relaxed) - 1
    }
}

#[cfg(test)]
mod tests {
    use super::fake::Fake;
    use super::{Header, WeakSlot, Wrapper, add_ref, boxed, release};
    use std::ffi::c_void;
    use std::ptr::NonNull;
    use std::sync::atomic::Ordering;
    use windows::core::{GUID, IUnknown, Interface as _};

    static SLOT: WeakSlot<Thing> = WeakSlot::new();

    /// A wrapper that clears [`SLOT`] when freed.
    #[repr(C)]
    struct Thing {
        header: Header,
    }

    // SAFETY: The struct is `#[repr(C)]` and its first field is the header.
    unsafe impl Wrapper for Thing {
        const FREED: Option<&'static str> = Some("thing_freed");
        const OURS: &'static [GUID] = &[IUnknown::IID];
    }

    impl Drop for Thing {
        fn drop(&mut self) {
            SLOT.clear_if(self);
        }
    }

    /// A boxed [`Thing`] and the fake object it wraps, each with one reference.
    fn thing() -> (*mut c_void, &'static Fake) {
        let real = Fake::bare();
        let header = Header::new(NonNull::dangling(), real.non_null());
        (boxed(Thing { header }).as_ptr(), real)
    }

    #[test]
    fn weak_slot_of_live_wrapper() {
        let (thing, real) = thing();
        let count = || unsafe { &*thing.cast::<Header>() }.refs.load(Ordering::Relaxed);
        assert!(SLOT.upgrade().is_none());

        unsafe { SLOT.set(thing) };
        assert_eq!(count(), 1);
        let taken = SLOT.upgrade().expect("a live wrapper");
        assert_eq!(taken.as_ptr(), thing);
        assert_eq!(count(), 2);

        assert_eq!(unsafe { release::<Thing>(thing) }, 1);
        assert_eq!(real.refs(), 1);
        drop(taken);
        assert_eq!(real.refs(), 0);
        assert!(SLOT.as_ptr().is_null());
        assert!(SLOT.upgrade().is_none());
    }

    #[test]
    fn weak_slot_of_wrapper_being_freed() {
        let (thing, real) = thing();
        unsafe { SLOT.set(thing) };
        // This is the state between the count reaching 0 and the wrapper clearing the slot.
        assert_eq!(unsafe { &*thing.cast::<Header>() }.drop_ref(), 0);
        assert!(SLOT.upgrade().is_none());
        assert_eq!(SLOT.as_ptr(), thing);

        unsafe { add_ref(thing) };
        assert_eq!(unsafe { release::<Thing>(thing) }, 0);
        assert!(SLOT.as_ptr().is_null());
        assert_eq!(real.refs(), 0);
    }
}
