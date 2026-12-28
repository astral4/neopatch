//! The boot's pass.
//!
//! The boot runs in `DllMain` or, for a build under Steam's wrapper, inside the host's first call of an import.
//! A [`Pass`] is only made in these two places and cannot leave its thread, so any function that takes one runs during the boot.
//! At this point, no code of the game proper has run and no other thread is running the host's code,
//! so import slots and patch sites can be written safely.
//!
//! If the boot does not run in `DllMain`, then a tool may have already written to the import table.
//! (thcrap does so before the wrapper runs.) The pass therefore has a copy of the table from `DllMain` (see [`AttachTable`]).

use crate::AddrMap;
use crate::modules::{Import, ImportSlot};
use std::ffi::CStr;
use std::marker::PhantomData;

/// The first import call made by the host's own code.
#[derive(Clone, Copy)]
pub(crate) struct FirstCall {
    /// The import called.
    pub(crate) import: &'static CStr,
    /// The call's return address in the host's code.
    pub(crate) caller: usize,
    /// Number of stubbed slots, including ones where a tool has replaced the stub.
    pub(crate) stubs: usize,
    /// Number of stubbed slots where a tool has replaced the stub.
    pub(crate) taken: usize,
}

/// The address that each slot of the host's import table held in `DllMain`.
pub(super) struct AttachTable(AddrMap);

impl AttachTable {
    /// Reads what each slot of the host's `imports` currently holds.
    pub(super) fn read(imports: &[Import]) -> Self {
        let held = imports
            .iter()
            .map(|import| (import.slot.addr(), import.slot.held().addr()));
        Self(held.collect())
    }

    /// The address that `slot` held. Returns `None` if the slot is not in the table.
    pub(super) fn held(&self, slot: ImportSlot) -> Option<usize> {
        self.0.get(&slot.addr()).copied()
    }
}

/// A witness that the boot is running.
pub(crate) struct Pass {
    /// The host's first call and the import table as it was in `DllMain`. `None` if the pass was made in `DllMain`.
    late: Option<(FirstCall, &'static AttachTable)>,
    /// Keeps the pass on the thread that made it.
    st: PhantomData<*const ()>,
}

impl Pass {
    /// A pass in `DllMain`.
    ///
    /// # Safety
    ///
    /// This must be called during `DllMain`'s process attach, before the host's first instruction, for the only boot there.
    pub(crate) const unsafe fn in_dll_main() -> Self {
        Self { late: None, st: PhantomData }
    }

    /// A pass in `call`, the host's first call of an import. `at_attach` is the import table as it was in `DllMain`.
    ///
    /// # Safety
    ///
    /// This must be called during the host's first call of an import, on the thread making it, after the stubs have been removed.
    /// No other thread may be running the host's code.
    pub(super) const unsafe fn at_first_call(call: FirstCall, at_attach: &'static AttachTable) -> Self {
        Self { late: Some((call, at_attach)), st: PhantomData }
    }

    /// The host's first call of an import. Returns `None` if the pass was made in `DllMain`.
    pub(crate) fn first_call(&self) -> Option<FirstCall> {
        self.late.map(|(call, _)| call)
    }

    /// The address that the host's slot `slot` held in `DllMain`.
    pub(super) fn held_at_attach(&self, slot: ImportSlot) -> usize {
        self.late
            .and_then(|(_, at_attach)| at_attach.held(slot))
            .unwrap_or_else(|| slot.held().addr())
    }
}

/// A pass made during the host's first call, with the import table as it is now.
#[cfg(test)]
pub(super) fn late_pass() -> Pass {
    let at_attach = Box::leak(Box::new(AttachTable::read(&crate::modules::host_imports())));
    let call = FirstCall {
        import: c"GetVersionExA",
        caller: 0,
        stubs: 0,
        taken: 0,
    };
    unsafe { Pass::at_first_call(call, at_attach) }
}
