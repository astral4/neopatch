//! Hooks in the host's import table.
//!
//! An [`IatHook`] replaces the function in an import's slot. A tool that initializes after `DllMain` (e.g. thcrap) can take the slot,
//! and the hook is then no longer called.
//!
//! The boot of a build under Steam's wrapper runs after `DllMain`, so a tool may have already written to the import table.
//! If a slot no longer holds what it did in `DllMain`, then it counts as taken from the start and a yielding hook is not installed there.

use super::pass::Pass;
use super::watch::{Route, Watched};
use super::with_writable;
use crate::fnptr::{fn_ptr_to_raw, raw_to_fn_ptr};
use crate::modules::{ImportSlot, host_import_slot};
use std::marker::PhantomData;
use std::ops::FnPtr;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicPtr, Ordering};
use tracing::{info, warn};

/// A hook in the host's import table.
pub(crate) struct IatHook<F> {
    untyped: Untyped,
    /// The type of the import.
    function: PhantomData<F>,
}

/// The parts of an [`IatHook`] that do not depend on the function's type.
// This split allows `install` to be compiled only once.
struct Untyped {
    /// The import. Recorded once the hook is installed or has yielded.
    watched: Watched,
    /// The function that the hook replaced. Null until the hook is installed.
    original: AtomicPtr<()>,
}

impl<F: FnPtr + Send + Sync + 'static> IatHook<F> {
    /// A hook whose work is lost if a tool takes its slot.
    pub(crate) const fn new(name: &'static str) -> Self {
        Self::with(name, false)
    }

    /// A hook that yields to a tool that takes its slot.
    pub(crate) const fn yielding(name: &'static str) -> Self {
        Self::with(name, true)
    }

    const fn with(name: &'static str, yields: bool) -> Self {
        let untyped = Untyped {
            watched: Watched::new(name, Route::Slot { yields }),
            original: AtomicPtr::new(null_mut()),
        };
        Self { untyped, function: PhantomData }
    }

    /// The function that the hook replaced.
    ///
    /// # Panics
    ///
    /// Panics if the hook was never installed. The hook itself can always call this
    /// since the original function is stored before the slot is written.
    pub(crate) fn original(&self) -> F {
        // SAFETY: `install` took the function from the import's slot, so it has the import's type.
        unsafe { raw_to_fn_ptr(self.untyped.original.load(Ordering::Relaxed)) }
            .unwrap_or_else(|| panic!("import hook {:?} ran without an original", self.untyped.watched.name))
    }

    /// Writes `hook` to the host's import slot. Returns whether the hook was installed.
    ///
    /// If the boot runs after `DllMain`, then the slot may hold a tool's function. In this situation, a yielding hook is not installed
    /// and the slot is reported as taken. Any other hook is installed with the tool's function as its original.
    ///
    /// # Safety
    ///
    /// `F` must be the type of the import that the hook is named after.
    pub(crate) unsafe fn install(&'static self, hook: F, pass: &Pass) -> bool {
        unsafe { self.untyped.install(fn_ptr_to_raw(hook), pass) }
    }
}

impl Untyped {
    /// [`IatHook::install`] with the address of the hook.
    ///
    /// # Safety
    ///
    /// `hook` must be a function of the import's type.
    unsafe fn install(&'static self, hook: *mut (), pass: &Pass) -> bool {
        let name = self.watched.name;
        let Some(slot) = host_import_slot(name) else {
            return false;
        };
        let found = slot.held();
        let held = pass.held_at_attach(slot);
        if self.watched.yields() && found.addr() != held {
            // Recording the slot has it reported as taken.
            self.watched.record(Some((slot, held)));
            info!(kind = "iat_hook", name, status = "YIELDED");
            return false;
        }
        if found.is_null() {
            warn!(kind = "iat_hook", name, status = "NULL_SLOT");
            return false;
        }
        // If the hook was already installed, then the slot holds the hook itself, so the first original is kept.
        _ = self
            .original
            .compare_exchange(null_mut(), found, Ordering::Relaxed, Ordering::Relaxed);
        // SAFETY: During the pass, nothing calls through the slot, it is not read by any of neopatch's threads,
        // and no other memory is temporarily writable.
        if !unsafe { write_slot(slot, hook) } {
            warn!(kind = "iat_hook", name, status = "PROTECT_FAILED");
            return false;
        }
        self.watched.record(Some((slot, hook.addr())));
        true
    }
}

/// Writes `value` to `slot`. Returns whether the slot could be made writable.
///
/// # Safety
///
/// During this call, only the caller's own code may call through the slot, and it must not be read by any of neopatch's threads.
pub(super) unsafe fn write_slot(slot: ImportSlot, value: *mut ()) -> bool {
    let at = slot.as_ptr();
    unsafe { with_writable(at.cast().as_ptr(), size_of::<*mut ()>(), || at.write_unaligned(value)) }
}

/// Writes `value` to `slot` like a tool would.
///
/// # Safety
///
/// During this call, only the caller's own code may call through the slot, and it must not be read by any of neopatch's threads.
#[cfg(test)]
pub(crate) unsafe fn rebind_slot(slot: ImportSlot, value: *mut ()) {
    assert!(unsafe { write_slot(slot, value) }, "the import slot's protection opens");
}

#[cfg(test)]
mod tests {
    use super::{IatHook, rebind_slot};
    use crate::fnptr::{fn_ptr_to_raw, raw_to_fn_ptr};
    use crate::hooks::pass::{Pass, late_pass};
    use crate::hooks::watch::report_imports;
    use crate::modules::{ImportSlot, host_import_slot};
    use windows_sys::Win32::System::SystemInformation::GetTickCount;

    type GetTickCountFn = unsafe extern "system" fn() -> u32;

    unsafe extern "system" fn fake() -> u32 {
        7
    }

    unsafe extern "system" fn tool() -> u32 {
        9
    }

    // Each test runs in its own process (`panic-abort-tests`), so tests can write to the same slot.

    /// The slot that a hook of `GetTickCount` is written to.
    fn slot() -> ImportSlot {
        // This call makes the test binary import the function.
        unsafe { GetTickCount() };
        host_import_slot("GetTickCount").unwrap()
    }

    /// Calls what `slot` holds, like a game does.
    fn call(slot: ImportSlot) -> u32 {
        // A direct call of `GetTickCount` may use a different slot since libraries in the test binary can also import the function.
        unsafe { raw_to_fn_ptr::<GetTickCountFn>(slot.held()).unwrap()() }
    }

    fn pass() -> Pass {
        unsafe { Pass::in_dll_main() }
    }

    #[test]
    fn iat_hook() {
        static HOOK: IatHook<GetTickCountFn> = IatHook::new("GetTickCount");

        let slot = slot();
        let real = slot.held();

        assert!(unsafe { HOOK.install(fake, &pass()) });
        assert_eq!(call(slot), 7);
        assert_eq!(fn_ptr_to_raw(HOOK.original()), real);
        assert!(!HOOK.untyped.watched.report(false));

        unsafe { rebind_slot(slot, fn_ptr_to_raw(tool)) };
        assert!(HOOK.untyped.watched.report(false));
    }

    #[test]
    fn repeated_install() {
        static HOOK: IatHook<GetTickCountFn> = IatHook::new("GetTickCount");

        let slot = slot();
        let real = slot.held();
        assert!(unsafe { HOOK.install(fake, &pass()) });
        assert!(unsafe { HOOK.install(fake, &pass()) });
        assert_eq!(fn_ptr_to_raw(HOOK.original()), real);
        assert_eq!(report_imports(&[]), 0);
        unsafe { rebind_slot(slot, fn_ptr_to_raw(tool)) };
        assert_eq!(report_imports(&[]), 1);
    }

    #[test]
    fn install_for_missing_import() {
        static MISSING: IatHook<GetTickCountFn> = IatHook::new("NoSuchImport_xyz");

        assert!(!unsafe { MISSING.install(fake, &pass()) });
        assert!(!MISSING.untyped.watched.report(false));
    }

    #[test]
    fn late_install_over_tool() {
        static YIELDING: IatHook<GetTickCountFn> = IatHook::yielding("GetTickCount");
        static KEEPING: IatHook<GetTickCountFn> = IatHook::new("GetTickCount");

        let slot = slot();
        let tool = fn_ptr_to_raw(tool);
        let pass = late_pass();
        unsafe { rebind_slot(slot, tool) };

        assert!(!unsafe { YIELDING.install(fake, &pass) });
        assert_eq!(slot.held(), tool);
        assert_eq!(report_imports(&[]), 1);

        assert!(unsafe { KEEPING.install(fake, &pass) });
        assert_eq!(call(slot), 7);
        assert_eq!(fn_ptr_to_raw(KEEPING.original()), tool);
    }

    #[test]
    fn late_install_of_yielding_hook_without_tool() {
        static YIELDING: IatHook<GetTickCountFn> = IatHook::yielding("GetTickCount");

        let slot = slot();
        assert!(unsafe { YIELDING.install(fake, &late_pass()) });
        assert_eq!(call(slot), 7);
    }
}
