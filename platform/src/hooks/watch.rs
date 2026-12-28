//! Logic for watching the game's imports for tools that take their slot in the host's import table.

use super::pass::Pass;
use crate::modules::{ImportSlot, Location, host_import_slot};
use crate::{Hex, log_at};
use std::ptr::eq as ptr_eq;
use std::sync::OnceLock;
use std::sync::nonpoison::Mutex;
use tracing::warn;

/// An import hooked by neopatch.
pub(crate) struct Watched {
    pub(super) name: &'static str,
    route: Route,
    /// The slot of the host's import table. Unset until it is recorded. `None` if the host does not import the function.
    slot: OnceLock<Option<Recorded>>,
}

/// How the game's calls of an import reach the hook.
#[derive(Clone, Copy)]
pub(super) enum Route {
    /// Through the slot, which holds the hook. A tool that takes the slot is called instead of the hook.
    /// If `yields`, then the tool does the hook's job in its own way.
    Slot { yields: bool },
    /// Through rewritten call sites. If `forwards`, then the hook calls what the slot holds, so a tool there is called as well.
    CallSites { forwards: bool },
}

#[derive(Clone, Copy)]
struct Recorded {
    at: ImportSlot,
    /// The address held by the slot if no tool has taken it.
    /// This is the hook if one was installed there; else what the slot held in `DllMain`.
    held: usize,
}

impl Watched {
    pub(super) const fn new(name: &'static str, route: Route) -> Self {
        Self { name, route, slot: OnceLock::new() }
    }

    /// Whether the hook yields to a tool that takes the slot.
    pub(super) const fn yields(&self) -> bool {
        matches!(self.route, Route::Slot { yields: true })
    }

    /// Records the slot and the address it holds if no tool has taken it, or `None` if the host does not import the function.
    /// Also registers the import for [`report_imports`]. Only the first call has an effect.
    pub(super) fn record(&'static self, found: Option<(ImportSlot, usize)>) {
        let recorded = found.map(|(at, held)| Recorded { at, held });
        if self.slot.set(recorded).is_ok() {
            REGISTRY.lock().push(self);
        }
    }

    /// Records the host's slot with what it held in `DllMain`. Several sites may have the same import,
    /// so only the first call has an effect. `pass` is the one in which the sites were written.
    pub(crate) fn watch(&'static self, pass: &Pass) {
        // This only avoids a lookup, since recording again has no effect.
        if self.slot.get().is_none() {
            self.record(host_import_slot(self.name).map(|slot| (slot, pass.held_at_attach(slot))));
        }
    }

    fn recorded(&self) -> Option<Recorded> {
        self.slot.get().copied().flatten()
    }

    /// What the slot currently holds. Returns `None` if no slot was recorded.
    pub(super) fn now(&self) -> Option<*mut ()> {
        self.recorded().map(|recorded| recorded.at.held())
    }

    /// Whether the game's calls reach the hook and whether they reach a tool that has taken the slot.
    /// `intact` indicates whether a rewritten call site of the import is still intact.
    const fn called(&self, intact: bool) -> (bool, bool) {
        match self.route {
            Route::Slot { .. } => (false, true),
            Route::CallSites { forwards } => (intact, forwards || !intact),
        }
    }

    /// Logs what a tool has done to the import since `DllMain`. Returns whether a tool has taken its slot.
    /// `intact` indicates whether a rewritten call site of the import is still intact.
    pub(super) fn report(&self, intact: bool) -> bool {
        let (hook_called, tool_called) = self.called(intact);
        let Some(Recorded { at, held }) = self.recorded() else {
            // If the game does not import the function, then the descriptor has rewritten a call to the wrong variant of it.
            // The hook calls neopatch's own import, past any tool's hook on the game's.
            if hook_called && tool_called {
                warn!(kind = "call_site_hook_import_missing", name = self.name);
            }
            return false;
        };
        let seen = at.held().addr();
        if seen == held {
            return false;
        }
        log_at!(self.yields() || (hook_called && tool_called) => info / warn,
            kind = "import_taken",
            name = self.name,
            seen = %Hex(seen),
            owner = %Location::of(seen),
            hook_called,
            tool_called,
        );
        true
    }
}

/// Every recorded import.
static REGISTRY: Mutex<Vec<&'static Watched>> = Mutex::new(Vec::new());

/// Logs what tools have done to every recorded import. Returns the number of imports whose slot was taken.
/// `intact` contains the imports of the rewritten call sites that are still intact.
pub(crate) fn report_imports(intact: &[&Watched]) -> usize {
    REGISTRY
        .lock()
        .iter()
        .filter(|import| import.report(intact.iter().any(|&watched| ptr_eq(watched, **import))))
        .count()
}

#[cfg(test)]
mod tests {
    use super::{REGISTRY, Route, Watched};
    use crate::hooks::pass::Pass;

    #[test]
    fn functions_called_by_route() {
        let called = |route, intact| Watched::new("import", route).called(intact);

        assert_eq!(called(Route::Slot { yields: false }, false), (false, true));
        assert_eq!(called(Route::Slot { yields: true }, false), (false, true));

        assert_eq!(called(Route::CallSites { forwards: true }, true), (true, true));
        assert_eq!(called(Route::CallSites { forwards: false }, true), (true, false));

        assert_eq!(called(Route::CallSites { forwards: true }, false), (false, true));
        assert_eq!(called(Route::CallSites { forwards: false }, false), (false, true));
    }

    #[test]
    fn repeated_watch() {
        static IMPORT: Watched = Watched::new("NoSuchImport_def", Route::CallSites { forwards: true });

        let pass = unsafe { Pass::in_dll_main() };
        IMPORT.watch(&pass);
        IMPORT.watch(&pass);
        assert_eq!(REGISTRY.lock().len(), 1);
    }
}
