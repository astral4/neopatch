//! Utilities for loaded modules.

mod exports;
mod headers;
mod imports;
mod location;

pub(crate) use exports::{exports_by_name, file_exports_by_name};
pub(crate) use headers::{host_entry_point, host_image_stamp, host_section_at};
pub(crate) use imports::{Import, ImportSlot, host_import_slot, host_imports};
pub(crate) use location::Location;

use crate::size_u32;
use std::ptr::null;
use std::sync::{LazyLock, OnceLock};
use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::ProcessStatus::{GetModuleInformation, MODULEINFO};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// The address range `[base, end)` of a loaded module or one of its sections.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ModuleRange {
    pub(crate) base: usize,
    pub(crate) end: usize,
}

impl ModuleRange {
    pub(crate) const fn contains(&self, addr: usize) -> bool {
        addr >= self.base && addr < self.end
    }

    /// Whether this range contains all of `[addr, addr + len)`. Returns `false` if `len` is 0.
    const fn contains_span(&self, addr: usize, len: usize) -> bool {
        len != 0 && self.contains(addr) && len <= self.end - addr
    }
}

static OUR_DLL_RANGE: OnceLock<ModuleRange> = OnceLock::new();

/// Records the range of neopatch's image. `hinst` is the instance handle from `DllMain`.
pub(crate) fn set_our_dll_handle(hinst: HMODULE) {
    if let Some(range) = module_info(hinst) {
        let _ = OUR_DLL_RANGE.set(range);
    }
}

/// The range of neopatch's image. Returns `None` if [`set_our_dll_handle`] was not called.
pub(crate) fn our_dll_range() -> Option<ModuleRange> {
    OUR_DLL_RANGE.get().copied()
}

/// The handle of the host executable.
pub(crate) fn host_module() -> HMODULE {
    unsafe { GetModuleHandleW(null()) }
}

/// The range of the host executable's image. Returns `None` if it cannot be determined.
pub(crate) fn host_range() -> Option<ModuleRange> {
    static HOST_RANGE: LazyLock<Option<ModuleRange>> = LazyLock::new(|| module_info(host_module()));
    *HOST_RANGE
}

/// Whether the host executable's image contains all of `[addr, addr + len)`.
pub(crate) fn in_host_image(addr: usize, len: usize) -> bool {
    host_range().is_some_and(|r| r.contains_span(addr, len))
}

/// The range of the module `h`. Returns `None` if `h` is null or `GetModuleInformation` fails.
fn module_info(h: HMODULE) -> Option<ModuleRange> {
    const SIZE: u32 = size_u32::<MODULEINFO>();

    if h.is_null() {
        return None;
    }
    let mut info = MODULEINFO::default();
    if unsafe { GetModuleInformation(GetCurrentProcess(), h, &raw mut info, SIZE) } == 0 {
        return None;
    }
    let base = info.lpBaseOfDll.addr();
    Some(ModuleRange {
        base,
        end: base.wrapping_add(info.SizeOfImage as usize),
    })
}

#[cfg(test)]
mod tests {
    use super::ModuleRange;

    #[test]
    fn range_contents() {
        let r = ModuleRange { base: 0x1000, end: 0x2000 };
        assert!(r.contains(0x1000));
        assert!(!r.contains(0x2000));
        assert!(r.contains_span(0x1ff0, 0x10));
        assert!(!r.contains_span(0x1ff0, 0x11));
        assert!(!r.contains_span(0x1000, 0));
        assert!(!r.contains_span(usize::MAX, 2));
    }
}
