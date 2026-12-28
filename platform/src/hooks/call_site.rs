//! Hooks for the game's imports that are the targets of rewritten call sites. These never write to the import's slot.
//!
//! - A [`CallSiteHook`] forwards to whatever the slot currently holds so a tool that took the slot still sees the call.
//!   thcrap's translated window title and dialogs depend on this. Since the hook is never in the slot,
//!   a tool that chains to the function it displaced (e.g. thprac's `joyGetPosEx` hook) does not call back into it.
//! - A [`CallSiteImport`] cannot forward through the slot (e.g. thcrap's `Direct3DCreate9` hook creates the object itself).
//!   A tool that takes the slot is bypassed and reported.
//!
//! A descriptor must rewrite every call path to the imports that it relies on.

use super::patch::Site;
use super::watch::{Route, Watched};
use crate::fnptr::{exposed_addr, raw_to_fn_ptr};
use neopatch_policy::x86::patch::{ImportCall, PatchSite};
use std::ops::FnPtr;

/// A hook for an import that is the target of rewritten call sites. It forwards to whatever the import's slot holds.
pub(crate) struct CallSiteHook<F> {
    /// The import. The game's slot is never written to.
    pub(crate) watched: Watched,
    /// neopatch's own import of the function, which no tool hooks. This is used if the game does not import the function.
    own: F,
    hook: F,
}

impl<F: FnPtr + Send + Sync + 'static> CallSiteHook<F> {
    pub(crate) const fn new(name: &'static str, own: F, hook: F) -> Self {
        let watched = Watched::new(name, Route::CallSites { forwards: true });
        Self { watched, own, hook }
    }

    /// A site that makes the import's `call` at `addr` call the hook instead. The import is watched once the site is applied.
    pub(crate) fn call_site(&'static self, addr: usize, call: ImportCall) -> Site {
        Site::watching(
            PatchSite::import_call(addr, call, exposed_addr(self.hook), self.watched.name),
            &self.watched,
        )
    }

    /// A site that makes the load of the import's `slot` at `addr` load the hook instead. The import is watched once the site is applied.
    pub(crate) fn load_site(&'static self, addr: usize, slot: usize) -> Site {
        Site::watching(
            PatchSite::slot_load(addr, slot, exposed_addr(self.hook), self.watched.name),
            &self.watched,
        )
    }

    /// The function that the hook should forward to. This is what the game's slot currently holds,
    /// or neopatch's own import if the game does not import the function.
    pub(crate) fn forward(&self) -> F {
        self.watched
            .now()
            .and_then(|now| unsafe { raw_to_fn_ptr(now) })
            .unwrap_or(self.own)
    }
}

/// A hook for an import that is the target of rewritten call sites.
/// It cannot forward through the import's slot, so a tool that takes the slot is bypassed.
pub(crate) struct CallSiteImport<F> {
    watched: Watched,
    hook: F,
}

impl<F: FnPtr + Send + Sync + 'static> CallSiteImport<F> {
    pub(crate) const fn new(name: &'static str, hook: F) -> Self {
        let watched = Watched::new(name, Route::CallSites { forwards: false });
        Self { watched, hook }
    }

    /// A site that makes the import's `call` at `addr` call the hook instead. The import is watched once the site is applied.
    pub(crate) fn call_site(&'static self, addr: usize, call: ImportCall) -> Site {
        Site::watching(
            PatchSite::import_call(addr, call, exposed_addr(self.hook), self.watched.name),
            &self.watched,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::CallSiteHook;
    use crate::fnptr::fn_ptr_to_raw;
    use crate::hooks::iat::rebind_slot;
    use crate::hooks::pass::{Pass, late_pass};
    use crate::modules::host_import_slot;
    use windows_sys::Win32::System::SystemInformation::GetTickCount64;

    type GetTickCount64Fn = unsafe extern "system" fn() -> u64;

    unsafe extern "system" fn fake() -> u64 {
        7
    }

    unsafe extern "system" fn tool() -> u64 {
        9
    }

    // Each test runs in its own process (`panic-abort-tests`), so tests can write to the same slots.
    #[test]
    fn call_site_hook_forwarding() {
        static HOOK: CallSiteHook<GetTickCount64Fn> = CallSiteHook::new("GetTickCount64", GetTickCount64, fake);

        let slot = host_import_slot("GetTickCount64").expect("the test binary imports the function");
        let real = slot.held();
        HOOK.watched.watch(&unsafe { Pass::in_dll_main() });
        assert_eq!(slot.held(), real);
        assert_eq!(fn_ptr_to_raw(HOOK.forward()), real);
        assert!(!HOOK.watched.report(true));

        unsafe { rebind_slot(slot, fn_ptr_to_raw(tool)) };
        assert_eq!(unsafe { HOOK.forward()() }, 9);
        assert!(HOOK.watched.report(true));

        unsafe { rebind_slot(slot, real) };
        assert!(!HOOK.watched.report(true));
    }

    #[test]
    fn call_site_hook_for_missing_import() {
        static HOOK: CallSiteHook<GetTickCount64Fn> = CallSiteHook::new("NoSuchImport_abc", fake, tool);

        HOOK.watched.watch(&unsafe { Pass::in_dll_main() });
        assert_eq!(unsafe { HOOK.forward()() }, 7);
        assert!(!HOOK.watched.report(false));
    }

    #[test]
    fn late_watch_after_tool() {
        static HOOK: CallSiteHook<GetTickCount64Fn> = CallSiteHook::new("GetTickCount64", GetTickCount64, fake);

        let slot = host_import_slot("GetTickCount64").expect("the test binary imports the function");
        let real = slot.held();
        let pass = late_pass();
        unsafe { rebind_slot(slot, fn_ptr_to_raw(tool)) };
        HOOK.watched.watch(&pass);
        assert!(HOOK.watched.report(true));
        assert_eq!(unsafe { HOOK.forward()() }, 9);

        unsafe { rebind_slot(slot, real) };
        assert!(!HOOK.watched.report(true));
    }
}
