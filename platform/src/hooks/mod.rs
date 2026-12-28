//! Interception primitives.
//!
//! There are two mechanisms, both of which are only written during the boot's pass (see [`pass`]).
//!
//! - Byte patches to the game's image (see [`patch`]). This includes rewritten call sites (see [`call_site`]),
//!   which are the main way for neopatch to get control since they survive tools that write to the import table.
//! - Import-table hooks (see [`iat`]), which such a tool can displace.
//!
//! There is no vtable interception. Direct3D and DirectInput are reached through wrapper objects instead.

pub(crate) mod call_site;
pub(crate) mod first_call;
pub(crate) mod iat;
pub(crate) mod pass;
pub(crate) mod patch;
pub(crate) mod watch;

use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// Makes `[addr, addr + len)` writable while `f` runs, then restores the original protection.
/// Returns `false` without calling `f` if the protection cannot be changed.
///
/// This also flushes the instruction cache for the range, which is only needed under x86 emulation (e.g. on ARM).
///
/// # Safety
///
/// `addr` and `len` must describe committed memory whose protection `VirtualProtect` can change to `PAGE_EXECUTE_READWRITE` and back.
/// All of its pages must have the same protection because `VirtualProtect` only reports that of the first page.
/// What `f` writes is the caller's responsibility.
///
/// This must not be called from `f` or from another thread in the meantime. Each call saves and restores the protection,
/// so two overlapping calls for one page may leave it writable or make it read-only during the other's write.
unsafe fn with_writable(addr: *mut u8, len: usize, f: impl FnOnce()) -> bool {
    let target = addr.cast();
    let mut saved = 0;
    // No guard is needed to restore the protection since a panic in `f` aborts the process.
    if unsafe { VirtualProtect(target, len, PAGE_EXECUTE_READWRITE, &raw mut saved) } == 0 {
        return false;
    }
    f();
    let mut tmp = 0;
    unsafe { VirtualProtect(target, len, saved, &raw mut tmp) };
    unsafe { FlushInstructionCache(GetCurrentProcess(), target, len) };
    true
}
