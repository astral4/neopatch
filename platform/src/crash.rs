//! Crash handling. Includes logic for a vectored exception handler, an unhandled exception filter, and minidumps.
//!
//! - The vectored handler sees every exception before any other handler does (the "first chance").
//! - The unhandled filter sees exceptions that nothing handled (the "last chance").
//!   The vectored handler reinstalls the filter during every exception because other code may replace it.
//!
//! Faults in neopatch's own code (including panics) are logged and dumped. Then, the process ends because neopatch's state
//! can no longer be trusted. Passing the fault on is not an option because it may be ignored; for example,
//! Wine ignores exceptions that leave a window procedure. Therefore, neopatch's code must never fault on purpose.
//!
//! Other faults are logged and passed on. They are only dumped at their last chance (except for heap corruption)
//! because dumping stalls the thread and the game may handle the fault.

use crate::Hex;
use crate::fnptr::{fn_ptr_to_raw, raw_to_fn_ptr};
use crate::log::{dump_dir, flush, record_fault};
use crate::modules::Location;
use crate::untrusted::read_stack_top;
use std::cell::Cell;
use std::fmt::Write as _;
use std::fs::File;
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::AsRawHandle as _;
use std::path::PathBuf;
use std::process::{abort, id as process_id};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use tracing::{debug, info, warn};
use windows_sys::Win32::Foundation::{
    DBG_CONTROL_BREAK, DBG_CONTROL_C, DBG_PRINTEXCEPTION_C, DBG_PRINTEXCEPTION_WIDE_C, EXCEPTION_ACCESS_VIOLATION,
    EXCEPTION_ARRAY_BOUNDS_EXCEEDED, EXCEPTION_BREAKPOINT, EXCEPTION_FLT_DENORMAL_OPERAND,
    EXCEPTION_FLT_DIVIDE_BY_ZERO, EXCEPTION_FLT_INVALID_OPERATION, EXCEPTION_FLT_OVERFLOW, EXCEPTION_FLT_UNDERFLOW,
    EXCEPTION_ILLEGAL_INSTRUCTION, EXCEPTION_IN_PAGE_ERROR, EXCEPTION_INT_DIVIDE_BY_ZERO,
    EXCEPTION_INVALID_DISPOSITION, EXCEPTION_INVALID_HANDLE, EXCEPTION_NONCONTINUABLE_EXCEPTION,
    EXCEPTION_PRIV_INSTRUCTION, EXCEPTION_SINGLE_STEP, EXCEPTION_STACK_OVERFLOW, NTSTATUS,
    STATUS_FATAL_USER_CALLBACK_EXCEPTION, STATUS_HEAP_CORRUPTION, STATUS_INVALID_CRUNTIME_PARAMETER,
    STATUS_STACK_BUFFER_OVERRUN,
};
use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS, MINIDUMP_EXCEPTION_INFORMATION,
    MiniDumpNormal, MiniDumpWithDataSegs, MiniDumpWithFullMemoryInfo, MiniDumpWithHandleData,
    MiniDumpWithIndirectlyReferencedMemory, MiniDumpWithProcessThreadData, MiniDumpWithThreadInfo,
    MiniDumpWithUnloadedModules, MiniDumpWriteDump, RaiseFailFastException, SetUnhandledExceptionFilter,
};
use windows_sys::Win32::System::SystemServices::{
    EXCEPTION_EXECUTE_FAULT, EXCEPTION_READ_FAULT, EXCEPTION_WRITE_FAULT,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId, Sleep, TerminateProcess};

#[cfg(not(panic = "immediate-abort"))]
use std::panic::set_hook;
#[cfg(not(panic = "immediate-abort"))]
use std::ptr::without_provenance_mut;
#[cfg(not(panic = "immediate-abort"))]
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, EXCEPTION_RECORD, RtlCaptureContext};

/// The name of the `const` identifier that matches `$v`, or `"?"` if none match.
macro_rules! match_named {
    ($v:expr, $($name:ident),* $(,)?) => {
        match $v {
            $($name => stringify!($name),)*
            _ => "?",
        }
    };
}

// VC++ runtime conventions.
const MS_VC_THREAD_NAME: NTSTATUS = 0x406d_1388_u32.cast_signed();
const MS_VC_CXX_EH: NTSTATUS = 0xe06d_7363_u32.cast_signed();

// These are native thread-locals because they must not allocate; the heap may be corrupt in a handler.
// `std::thread_local!` may allocate on some configurations.

/// Whether this thread is handling an exception. This prevents recursion if the handler itself faults.
/// It stays set after the last chance because the process is about to end.
#[thread_local]
static IN_HANDLER: Cell<bool> = Cell::new(false);

/// The last exception on this thread if the vectored handler fully logged it.
/// This prevents the unhandled filter from logging the same exception again.
#[thread_local]
static RECORDED_AT_FIRST_CHANCE: Cell<Option<ExceptionKey>> = Cell::new(None);

/// Whether a thread is writing a minidump. `MiniDumpWriteDump` is not thread-safe.
static DUMPING: AtomicBool = AtomicBool::new(false);

/// How long to wait for another thread's dump.
/// This is limited because the dumping thread may be blocked by a lock held by the waiting thread.
const DUMP_WAIT_MS: u32 = 5000;

type TopLevelFilter = unsafe extern "system" fn(*const EXCEPTION_POINTERS) -> i32;

/// The unhandled exception filter replaced by ours and called after it. Null if there is none.
static PREVIOUS_FILTER: AtomicPtr<()> = AtomicPtr::new(null_mut());

/// Installs the exception handlers and the panic hook.
pub(crate) fn install_handlers() {
    #[cfg(not(panic = "immediate-abort"))]
    install_panic_hook();
    // 1 makes our handler the first to be called.
    let veh = unsafe { AddVectoredExceptionHandler(1, Some(vectored_handler)) };
    if veh.is_null() {
        warn!(kind = "vectored_handler_install_failed");
    }
    let previous = keep_last_chance().unwrap_or(0);
    info!(kind = "unhandled_filter_installed", previous = %Hex(previous));
}

/// The exception code in minidumps of dev build panics.
#[cfg(not(panic = "immediate-abort"))]
const NEOPATCH_PANIC: NTSTATUS = 0xe04e_5021_u32.cast_signed();

/// Installs a panic hook that logs and dumps dev build panics.
// The dump uses a synthesized exception because a dump of the calling thread without one may have a broken stack.
#[cfg(not(panic = "immediate-abort"))]
fn install_panic_hook() {
    set_hook(Box::new(|info| {
        let location = info
            .location()
            .map_or_default(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()));
        let message = info.payload_as_str().map_or_else(|| info.to_string(), str::to_owned);
        record_fault(format_args!("kind=\"panic\" location={location:?} message={message:?}"));
        let mut ctx = CONTEXT::default();
        unsafe { RtlCaptureContext(&raw mut ctx) };
        let mut rec = EXCEPTION_RECORD {
            ExceptionCode: NEOPATCH_PANIC,
            ExceptionAddress: without_provenance_mut(ctx.Eip as usize),
            ..Default::default()
        };
        let pointers = EXCEPTION_POINTERS {
            ExceptionRecord: &raw mut rec,
            ContextRecord: &raw mut ctx,
        };
        unsafe { dump(&raw const pointers, "panic") };
        flush();
    }));
}

/// The handler that received an exception.
#[derive(Clone, Copy)]
enum ExceptionSource {
    Vectored,
    Unhandled,
}

impl ExceptionSource {
    fn label(self) -> &'static str {
        match self {
            Self::Vectored => "vectored",
            Self::Unhandled => "unhandled",
        }
    }

    /// Whether the exception may still be handled by other code.
    fn first_chance(self) -> bool {
        matches!(self, Self::Vectored)
    }
}

/// Identifies an exception across its first and last chance.
#[derive(Clone, Copy, PartialEq, Eq)]
struct ExceptionKey {
    /// The stack pointer. This distinguishes the exception from ones raised while handling it.
    esp: u32,
    /// The exception's address. This distinguishes the exception from earlier ones at the same stack depth.
    address: usize,
}

/// How to log an exception.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Report {
    /// Log the exception with its registers.
    Full,
    /// Refer to the vectored handler's full log of the exception.
    SeeFirstChance,
    /// Log a debug event for a debugger or runtime notification.
    Notification,
}

/// How to log the exception `key` in the handler `source`. `benign` indicates whether it is a notification.
/// An unhandled notification (e.g. an uncaught C++ exception) ends the process, so it is fully logged at its last chance.
fn report(source: ExceptionSource, key: ExceptionKey, benign: bool) -> Report {
    if source.first_chance() {
        if benign {
            RECORDED_AT_FIRST_CHANCE.set(None);
            Report::Notification
        } else {
            RECORDED_AT_FIRST_CHANCE.set(Some(key));
            Report::Full
        }
    } else if RECORDED_AT_FIRST_CHANCE.get() == Some(key) {
        Report::SeeFirstChance
    } else {
        Report::Full
    }
}

fn exception_name(code: NTSTATUS) -> &'static str {
    match_named!(
        code,
        EXCEPTION_ACCESS_VIOLATION,
        EXCEPTION_IN_PAGE_ERROR,
        EXCEPTION_BREAKPOINT,
        EXCEPTION_SINGLE_STEP,
        EXCEPTION_INVALID_HANDLE,
        EXCEPTION_ILLEGAL_INSTRUCTION,
        EXCEPTION_NONCONTINUABLE_EXCEPTION,
        EXCEPTION_INVALID_DISPOSITION,
        EXCEPTION_ARRAY_BOUNDS_EXCEEDED,
        EXCEPTION_FLT_DENORMAL_OPERAND,
        EXCEPTION_FLT_DIVIDE_BY_ZERO,
        EXCEPTION_FLT_INVALID_OPERATION,
        EXCEPTION_FLT_OVERFLOW,
        EXCEPTION_FLT_UNDERFLOW,
        EXCEPTION_INT_DIVIDE_BY_ZERO,
        EXCEPTION_PRIV_INSTRUCTION,
        EXCEPTION_STACK_OVERFLOW,
        STATUS_HEAP_CORRUPTION,
        STATUS_STACK_BUFFER_OVERRUN,
        STATUS_INVALID_CRUNTIME_PARAMETER,
        STATUS_FATAL_USER_CALLBACK_EXCEPTION,
        MS_VC_CXX_EH,
    )
}

/// Whether an exception is a debugger or runtime notification instead of a fault.
fn is_benign(code: NTSTATUS) -> bool {
    matches!(
        code,
        EXCEPTION_SINGLE_STEP
            | DBG_CONTROL_C
            | DBG_CONTROL_BREAK
            | DBG_PRINTEXCEPTION_C
            | DBG_PRINTEXCEPTION_WIDE_C
            | MS_VC_THREAD_NAME
            | MS_VC_CXX_EH,
    )
}

/// Why an exception in neopatch's own code ends the process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ending {
    Fault,
    /// An illegal instruction in a ship build, where panics compile to `ud2`.
    Panic,
}

/// Why this exception ends the process. Returns `None` if it was not raised by neopatch's own code.
unsafe fn ending(info: *const EXCEPTION_POINTERS) -> Option<Ending> {
    // This must be safe to call in a re-entered handler, so we only read the cached range of neopatch's image.
    let exc = unsafe { info.as_ref()?.ExceptionRecord.as_ref() }?;
    if is_benign(exc.ExceptionCode) || !Location::in_neopatch(exc.ExceptionAddress.addr()) {
        return None;
    }
    match exc.ExceptionCode {
        // With immediate-abort, a panic is just a trap instruction.
        EXCEPTION_ILLEGAL_INSTRUCTION if cfg!(panic = "immediate-abort") => Some(Ending::Panic),
        _ => Some(Ending::Fault),
    }
}

/// Logs an exception according to [`report`]. `panic` indicates whether the exception is a panic.
unsafe fn log_exception(info: *const EXCEPTION_POINTERS, source: ExceptionSource, panic: bool) {
    let Some(info) = (unsafe { info.as_ref() }) else {
        return;
    };
    let (Some(exc), Some(ctx)) = (unsafe { info.ExceptionRecord.as_ref() }, unsafe {
        info.ContextRecord.as_ref()
    }) else {
        return;
    };

    let code = exc.ExceptionCode;
    let address = exc.ExceptionAddress;
    let label = source.label();
    let key = ExceptionKey { esp: ctx.Esp, address: address.addr() };
    match report(source, key, is_benign(code)) {
        Report::Notification => {
            debug!(kind = "notification", code = %Hex(code), address = ?address);
            return;
        }
        Report::SeeFirstChance => {
            record_fault(format_args!(
                "msg=EXCEPTION ({label}): code={code:#010x} address={address:p}, recorded above at its first chance"
            ));
            return;
        }
        Report::Full => {}
    }

    let code_name = exception_name(code);
    let location = Location::of(address.addr());
    let mut msg = format!("EXCEPTION ({label}): code={code:#010x} ({code_name}) address={address:p} in={location}");
    if panic {
        msg.push_str(" cause=panic");
    }
    if code == EXCEPTION_ACCESS_VIOLATION {
        let info_arr = exc.ExceptionInformation;
        #[expect(clippy::cast_possible_truncation)]
        let access_type = info_arr[0] as u32;
        let bad_addr = info_arr[1];
        let access_name = match access_type {
            EXCEPTION_READ_FAULT => "read",
            EXCEPTION_WRITE_FAULT => "write",
            EXCEPTION_EXECUTE_FAULT => "DEP",
            _ => "?",
        };
        let _ = write!(msg, " access={access_name} bad_addr={bad_addr:#010x}");
    }
    let _ = write!(
        msg,
        "\nregisters: eax={:#010x} ebx={:#010x} ecx={:#010x} edx={:#010x}\
         \nregisters: esi={:#010x} edi={:#010x} ebp={:#010x} esp={:#010x}\
         \nregisters: eip={:#010x} eflags={:#010x}",
        ctx.Eax, ctx.Ebx, ctx.Ecx, ctx.Edx, ctx.Esi, ctx.Edi, ctx.Ebp, ctx.Esp, ctx.Eip, ctx.EFlags,
    );
    record_fault(format_args!("msg={msg}"));
    // If the bad address is the instruction pointer, then the fault was caused by a call or jump to it.
    // After a call, `[esp]` is the return address, which gives the call site.
    // This is read last so that the registers are already logged if this fails.
    if code == EXCEPTION_ACCESS_VIOLATION
        && exc.ExceptionInformation[1] == address.addr()
        && let Some(top) = read_stack_top(ctx.Esp)
    {
        let location = Location::of(top as usize);
        record_fault(format_args!(
            "msg=[esp]={top:#010x} in={location} (the return address if a call went to {address:p})"
        ));
    }
}

/// The exception's code. Returns `None` if there is no record.
unsafe fn code_of(info: *const EXCEPTION_POINTERS) -> Option<NTSTATUS> {
    Some(unsafe { info.as_ref()?.ExceptionRecord.as_ref() }?.ExceptionCode)
}

/// Whether Windows ends the process after an exception with `code` without calling the unhandled filter.
const fn skips_last_chance(code: NTSTATUS) -> bool {
    code == STATUS_HEAP_CORRUPTION
}

/// Handles an exception received by `source`. Returns `false` if this thread was already handling an exception.
unsafe fn handle_exception(info: *const EXCEPTION_POINTERS, source: ExceptionSource) -> bool {
    if IN_HANDLER.replace(true) {
        // This exception was raised by the handler, or this thread already had its last chance.
        // A fault in neopatch's code is not logged because logging may be what failed.
        if unsafe { ending(info) }.is_some() {
            unsafe { fail_fast(info) };
        }
        return false;
    }
    // This comes first so that our filter is installed even if the rest fails.
    // The replaced filter is logged last because doing so uses the heap.
    let displaced_by = source.first_chance().then(keep_last_chance).flatten();
    let ending = unsafe { ending(info) };
    unsafe { log_exception(info, source, ending == Some(Ending::Panic)) };
    if !source.first_chance() || ending.is_some() || unsafe { code_of(info) }.is_some_and(skips_last_chance) {
        unsafe { dump(info, source.label()) };
        if let Some(ending) = ending {
            record_fault(format_args!("kind=\"process_ending\" reason={ending:?}"));
        }
        flush();
        if ending.is_some() {
            unsafe { fail_fast(info) };
        }
    }
    if source.first_chance() {
        if let Some(filter) = displaced_by {
            info!(kind = "unhandled_filter_retaken", displaced_by = %Hex(filter));
        }
        IN_HANDLER.set(false);
    }
    true
}

/// Installs our unhandled exception filter and saves the replaced one to be called after it.
/// Returns the address of the replaced filter if it is new.
///
/// The game's C runtime may replace our filter after neopatch is loaded (e.g. in th15), as may other tools at any time.
fn keep_last_chance() -> Option<usize> {
    let replaced = unsafe { SetUnhandledExceptionFilter(Some(unhandled_filter)) }.map_or(null_mut(), fn_ptr_to_raw);
    if replaced == fn_ptr_to_raw(unhandled_filter) {
        // Still installed. Saving it would lose the filter we replaced.
        return None;
    }
    let last_saved = PREVIOUS_FILTER.swap(replaced, Ordering::Relaxed);
    (replaced != last_saved).then_some(replaced.addr())
}

/// Ends the process without running any handlers. The exit code is the exception's code.
unsafe fn fail_fast(info: *const EXCEPTION_POINTERS) -> ! {
    let (record, context) = match unsafe { info.as_ref() } {
        Some(i) => (i.ExceptionRecord.cast_const(), i.ContextRecord.cast_const()),
        None => (null(), null()),
    };
    unsafe { RaiseFailFastException(record, context, 0) };
    // The call above is not expected to return.
    let code = unsafe { code_of(info) }.unwrap_or(EXCEPTION_ILLEGAL_INSTRUCTION);
    unsafe { TerminateProcess(GetCurrentProcess(), code.cast_unsigned()) };
    // The call above is not expected to return. `abort` raises a fast fail, which is not passed to exception handlers.
    abort()
}

/// Writes a minidump and logs the outcome.
unsafe fn dump(info: *const EXCEPTION_POINTERS, label: &str) {
    let skipped = |reason| {
        record_fault(format_args!("kind=\"minidump_skipped\" reason=\"{reason}\""));
    };

    if !claim_dump_lock() {
        skipped("dump_in_progress");
        return;
    }
    let dump_path = unsafe { write_minidump(info, label) };
    DUMPING.store(false, Ordering::Release);
    if let Some(p) = dump_path {
        record_fault(format_args!("kind=\"minidump_written\" path={}", p.display()));
    } else {
        skipped("write_failed");
    }
}

/// Waits up to [`DUMP_WAIT_MS`] for other threads' dumps. Returns whether this thread can write a dump.
fn claim_dump_lock() -> bool {
    let mut waited = 0;
    while DUMPING.swap(true, Ordering::Acquire) {
        if waited >= DUMP_WAIT_MS {
            return false;
        }
        unsafe { Sleep(10) };
        waited += 10;
    }
    true
}

/// Writes a minidump to the session directory. Returns its path, or `None` on failure.
unsafe fn write_minidump(info: *const EXCEPTION_POINTERS, label: &str) -> Option<PathBuf> {
    let dir = dump_dir()?;
    let tid = unsafe { GetCurrentThreadId() };
    // The session ID keeps the name unique when the file is moved, since thread IDs can be the same across sessions.
    let session = dir.file_name()?.to_string_lossy();
    let path = dir.join(format!("neopatch_dump_{session}_{label}_tid{tid}.dmp"));

    let file = File::options()
        .write(true)
        .create(true)
        .truncate(true)
        .share_mode(0)
        .open(&path)
        .ok()?;

    let mdei = MINIDUMP_EXCEPTION_INFORMATION {
        ThreadId: tid,
        ExceptionPointers: info.cast_mut(),
        ClientPointers: 0,
    };
    // Dumps with `MiniDumpWithFullMemory` are very large. These flags are sufficient for windbg to find the faulting frame
    // and the start of each object that a stack or register points to. Wine ignores all of these flags.
    let dump_type = MiniDumpNormal
        | MiniDumpWithDataSegs
        | MiniDumpWithHandleData
        | MiniDumpWithUnloadedModules
        | MiniDumpWithIndirectlyReferencedMemory
        | MiniDumpWithProcessThreadData
        | MiniDumpWithFullMemoryInfo
        | MiniDumpWithThreadInfo;

    let process = unsafe { GetCurrentProcess() };
    let pid = process_id();
    let ok = unsafe {
        MiniDumpWriteDump(
            process,
            pid,
            file.as_raw_handle(),
            dump_type,
            &raw const mdei,
            null(),
            null(),
        )
    };
    (ok != 0).then_some(path)
}

/// The vectored handler. This preserves the thread's last error, which the interrupted code may read after handling the exception.
unsafe extern "system" fn vectored_handler(info: *mut EXCEPTION_POINTERS) -> i32 {
    let last_error = unsafe { GetLastError() };
    unsafe { handle_exception(info.cast_const(), ExceptionSource::Vectored) };
    unsafe { SetLastError(last_error) };
    EXCEPTION_CONTINUE_SEARCH
}

/// The unhandled exception filter. Calls the replaced filter after handling the exception.
/// If the replaced filter calls this one again, then this does nothing.
unsafe extern "system" fn unhandled_filter(info: *const EXCEPTION_POINTERS) -> i32 {
    if !unsafe { handle_exception(info, ExceptionSource::Unhandled) } {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    // SAFETY: The pointer is null or a filter returned by `SetUnhandledExceptionFilter`.
    match unsafe { raw_to_fn_ptr::<TopLevelFilter>(PREVIOUS_FILTER.load(Ordering::Relaxed)) } {
        None => EXCEPTION_CONTINUE_SEARCH,
        Some(previous) => unsafe { previous(info) },
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Ending, ExceptionKey, ExceptionSource, IN_HANDLER, Report, code_of, ending, report, skips_last_chance,
        vectored_handler,
    };
    use crate::modules::{host_module, our_dll_range, set_our_dll_handle};
    use std::ptr::{null, null_mut, without_provenance_mut};
    use std::thread::spawn;
    use windows_sys::Win32::Foundation::{
        EXCEPTION_ACCESS_VIOLATION, EXCEPTION_BREAKPOINT, EXCEPTION_ILLEGAL_INSTRUCTION, EXCEPTION_SINGLE_STEP,
        GetLastError, STATUS_HEAP_CORRUPTION, STATUS_STACK_BUFFER_OVERRUN, SetLastError,
    };
    use windows_sys::Win32::System::Diagnostics::Debug::{
        CONTEXT, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS, EXCEPTION_RECORD,
    };

    #[test]
    fn exceptions_ending_process() {
        // The test binary stands in for neopatch's image.
        set_our_dll_handle(host_module());
        let ours = our_dll_range().unwrap();
        let ending_at = |code, addr| {
            let mut record = EXCEPTION_RECORD {
                ExceptionCode: code,
                ExceptionAddress: without_provenance_mut(addr),
                ..Default::default()
            };
            let info = EXCEPTION_POINTERS {
                ExceptionRecord: &raw mut record,
                ContextRecord: null_mut(),
            };
            unsafe { ending(&raw const info) }
        };

        assert_eq!(
            ending_at(EXCEPTION_ACCESS_VIOLATION, ours.base + 0x10),
            Some(Ending::Fault)
        );
        // Illegal instructions are only panics in ship builds.
        assert_eq!(
            ending_at(EXCEPTION_ILLEGAL_INSTRUCTION, ours.base + 0x10),
            Some(Ending::Fault)
        );
        assert_eq!(ending_at(EXCEPTION_BREAKPOINT, ours.base + 0x10), Some(Ending::Fault));
        assert_eq!(ending_at(EXCEPTION_SINGLE_STEP, ours.base + 0x10), None);
        assert_eq!(ending_at(EXCEPTION_ACCESS_VIOLATION, ours.end), None);
        assert_eq!(unsafe { ending(null()) }, None);
    }

    #[test]
    fn vectored_handler_state_restoration() {
        const BEFORE: u32 = 0x00c0_ffee;

        let mut record = EXCEPTION_RECORD {
            ExceptionCode: EXCEPTION_ACCESS_VIOLATION,
            ExceptionAddress: without_provenance_mut(0x1000),
            ..Default::default()
        };
        let mut context = CONTEXT::default();
        let mut info = EXCEPTION_POINTERS {
            ExceptionRecord: &raw mut record,
            ContextRecord: &raw mut context,
        };
        unsafe { SetLastError(BEFORE) };
        assert_eq!(unsafe { vectored_handler(&raw mut info) }, EXCEPTION_CONTINUE_SEARCH);
        assert_eq!(unsafe { GetLastError() }, BEFORE);
        assert!(!IN_HANDLER.get());
    }

    #[test]
    fn exceptions_without_last_chance() {
        assert!(skips_last_chance(STATUS_HEAP_CORRUPTION));
        assert!(!skips_last_chance(EXCEPTION_ACCESS_VIOLATION));
        assert!(!skips_last_chance(STATUS_STACK_BUFFER_OVERRUN));

        let mut record = EXCEPTION_RECORD {
            ExceptionCode: STATUS_HEAP_CORRUPTION,
            ..Default::default()
        };
        let info = EXCEPTION_POINTERS {
            ExceptionRecord: &raw mut record,
            ContextRecord: null_mut(),
        };
        assert_eq!(unsafe { code_of(&raw const info) }, Some(STATUS_HEAP_CORRUPTION));
        assert_eq!(unsafe { code_of(null()) }, None);
    }

    #[test]
    fn reports_across_chances() {
        const FIRST: ExceptionSource = ExceptionSource::Vectored;
        const LAST: ExceptionSource = ExceptionSource::Unhandled;

        let fault = ExceptionKey { esp: 0x0019_da68, address: 0x774e_6dc3 };
        assert_eq!(report(FIRST, fault, false), Report::Full);
        assert_eq!(report(LAST, fault, false), Report::SeeFirstChance);

        assert_eq!(report(FIRST, fault, true), Report::Notification);
        assert_eq!(report(LAST, fault, true), Report::Full);

        let other = ExceptionKey { esp: 0x0019_d000, address: 0x774e_6dc3 };
        assert_eq!(report(FIRST, fault, false), Report::Full);
        assert_eq!(report(FIRST, other, false), Report::Full);
        assert_eq!(report(LAST, fault, false), Report::Full);
        assert_eq!(report(LAST, other, false), Report::SeeFirstChance);

        // Exceptions on other threads have no effect.
        assert_eq!(report(FIRST, fault, false), Report::Full);
        let elsewhere = spawn(move || report(FIRST, other, true));
        assert_eq!(elsewhere.join().unwrap(), Report::Notification);
        assert_eq!(report(LAST, fault, false), Report::SeeFirstChance);
    }
}
