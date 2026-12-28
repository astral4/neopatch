//! Detection of the host's first call of an import. Builds under Steam's wrapper are booted at that point.
//!
//! The code in a Steam release's executable is encrypted. The executable starts in a section added by the wrapper (`.bind`).
//! The code there asks Steam whether the player owns the game, decrypts the game's code in place, and jumps to the game's own entry point.
//! `DllMain` runs before this, so there is nothing to recognize or patch yet.
//!
//! We don't modify Steam's check and instead wait for the first import call made by the game's own code. The C runtime makes one
//! at the entry point, before any code of the game proper runs. No supported game has a TLS callback, which would run even earlier.
//!
//! - [`arm`] puts stubs in the slots of kernel32's imports. A stub forwards its call to what the slot held
//!   without changing the general registers or the flags.
//! - The first call by the host's own code removes the stubs and runs the boot. Other calls (e.g. by the wrapper or a tool) are
//!   only forwarded. A tool may have kept a stub as the function that it displaced, so stubs stay valid for the lifetime of the process.
//! - A tool may write to the import table before the first call. For example, thcrap does so before the wrapper runs,
//!   overwriting slots by name. These slots are left as the tool wrote them, and the remaining stubs still work.

use super::iat::write_slot;
use super::pass::{AttachTable, FirstCall, Pass};
use crate::fnptr::fn_ptr_to_raw;
use crate::modules::{Import, ImportSlot, ModuleRange, host_imports, host_range};
use std::arch::naked_asm;
use std::ffi::CStr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// The number of stubs. If a host has more eligible imports, then the rest are left as they are since any one stub is enough.
const STUBS: usize = 256;
/// The size of a stub in bytes. A stub consists of a 5-byte call and padding.
const STRIDE: usize = 8;

/// What a stub replaced.
struct Stubbed {
    slot: ImportSlot,
    /// What the slot held. The stub forwards its calls here.
    original: *mut (),
    name: &'static CStr,
}

// SAFETY: `original` is the address of a function, which every thread of the process may use.
unsafe impl Send for Stubbed {}
unsafe impl Sync for Stubbed {}

/// The state of an armed process. This is set before the first stub is put in a slot. Only `awaited` changes afterward.
struct Armed {
    /// The range of the host's image.
    image: ModuleRange,
    /// The range of the wrapper's section.
    wrapper: ModuleRange,
    /// What to run at the first call.
    then: fn(&Pass),
    /// Whether the first call has not arrived yet.
    awaited: AtomicBool,
    /// The import table as it was in `DllMain`.
    at_attach: AttachTable,
    /// What each stub replaced.
    stubbed: Vec<Stubbed>,
}

impl Armed {
    /// Whether a call that returns to `caller` was made by the host's own code;
    /// i.e. from the host's image outside of the wrapper's section.
    const fn fires(&self, caller: usize) -> bool {
        self.image.contains(caller) && !self.wrapper.contains(caller)
    }

    /// Removes the stubs and returns the pass for the host's first call, which is of `import` and returns to `caller`.
    /// Slots that no longer hold their stub are left as they are. Since the pass is only made here,
    /// the boot never runs while a removable stub is in place.
    ///
    /// The slots are counted as they were at the call. A slot that holds its original function is not counted.
    /// This happens if [`arm`] could not write to it or if a tool restored the function.
    ///
    /// # Safety
    ///
    /// This must be called during the host's first call, on the thread making it. No other thread may be running the host's code.
    unsafe fn disarm(&'static self, import: &'static CStr, caller: usize) -> Pass {
        let mut stubs = 0;
        let mut taken = 0;
        for (index, stubbed) in self.stubbed.iter().enumerate() {
            match stubbed.slot.held() {
                held if held == stubbed.original => {}
                held if held == stub(index) => {
                    stubs += 1;
                    // SAFETY: Nothing else calls through the slot, and it is not read by any of neopatch's threads.
                    _ = unsafe { write_slot(stubbed.slot, stubbed.original) };
                }
                _ => {
                    stubs += 1;
                    taken += 1;
                }
            }
        }
        let call = FirstCall { import, caller, stubs, taken };
        // SAFETY: This is during the host's first call, and the stubs have been removed.
        unsafe { Pass::at_first_call(call, &self.at_attach) }
    }
}

static ARMED: OnceLock<Armed> = OnceLock::new();

/// [`STUBS`] stubs that are [`STRIDE`] bytes apart, followed by their shared code.
///
/// A stub is a call to the shared code, so the address it pushes identifies the stub. The shared code saves the flags
/// and general registers, asks [`on_call`] where to forward the call, and returns to that address in place of the pushed one.
/// The function there sees the stack, registers, and flags as the host's call left them.
///
/// Floating-point and vector registers are not saved.
#[unsafe(naked)]
unsafe extern "custom" fn stubs() {
    naked_asm!(
        ".rept {stubs}",
        "call 2f",
        ".byte 0xcc, 0xcc, 0xcc",
        ".endr",
        "2:",
        "pushfd",
        "pushad",
        "cld",
        "mov ebp, esp",
        "and esp, -16",
        "sub esp, 8",
        "push dword ptr [ebp + 40]",
        "push dword ptr [ebp + 36]",
        "call {on_call}",
        "mov esp, ebp",
        "mov [esp + 36], eax",
        "popad",
        "popfd",
        "ret",
        stubs = const STUBS,
        on_call = sym on_call,
    )
}

/// The address of stub `index`.
fn stub(index: usize) -> *mut () {
    fn_ptr_to_raw(stubs).wrapping_byte_add(index * STRIDE)
}

/// Returns the address that a stub should forward its call to; i.e. what its slot held.
/// `pushed` is the address pushed by the stub, and `caller` is where the host's call returns to.
/// If this is the first call by the host's own code, then the stubs are removed and the function given to [`arm`] is run.
extern "C" fn on_call(pushed: usize, caller: usize) -> usize {
    let armed = ARMED.get().expect("a stub is in a slot only once the process is armed");
    // The address pushed by a stub is inside that stub.
    let stubbed = &armed.stubbed[(pushed - stub(0).addr()) / STRIDE];
    if armed.fires(caller) && armed.awaited.swap(false, Ordering::Relaxed) {
        // SAFETY: This is during the host's first call, on the thread making it.
        // `arm_host` requires that no other thread is running the host's code.
        (armed.then)(&unsafe { armed.disarm(stubbed.name, caller) });
    }
    stubbed.original.expose_provenance()
}

/// Functions that the wrapper calls through the host's import table instead of importing them itself.
/// Its header has a field for the slot of each (th20's uses `GetModuleHandleW` and `GetProcAddress`).
/// They do not get a stub so that the wrapper's calls do not pass through neopatch.
const BORROWED: [&str; 5] = [
    "GetModuleHandleA",
    "GetModuleHandleW",
    "LoadLibraryA",
    "LoadLibraryW",
    "GetProcAddress",
];

/// The name of `import` if it gets a stub. Returns `None` if it does not.
///
/// Stubs are for kernel32's functions because every game's C runtime makes its first call to one of them
/// (`GetVersionExA`, `GetStartupInfoA`, `GetStartupInfoW`, or `IsProcessorFeaturePresent`).
/// Other libraries' slots are left alone since tools and our own hooks look at them.
///
/// A stub hides its slot from tools that search for the address of the system's function. thcrap and thprac search by name,
/// but thcrap uses the address for functions that are imported by ordinal, so these do not get a stub.
fn stub_name(import: &Import) -> Option<&'static CStr> {
    import
        .name
        .filter(|_| import.is_from("kernel32.dll") && !import.is_any_of(&BORROWED))
}

/// Arms the host, which is under a wrapper whose section is `wrapper`. `then` is run at the first call
/// that the host's own code makes through a stub. It runs inside that call, on the same thread and outside of the loader's lock.
///
/// # Safety
///
/// This must be called once from `DllMain` before the host's first instruction.
/// The thread that makes the host's first call must then be the only one running the host's code.
pub(crate) unsafe fn arm_host(wrapper: ModuleRange, then: fn(&Pass)) {
    unsafe { arm(&host_imports(), wrapper, then) };
}

/// [`arm_host`] for a host whose imports are `imports`.
///
/// # Safety
///
/// This must be called once from `DllMain` before the host's first instruction.
/// The thread that makes the host's first call must then be the only one running the host's code.
/// Also, the slot of each import that gets a stub must hold a function.
unsafe fn arm(imports: &[Import], wrapper: ModuleRange, then: fn(&Pass)) {
    // Without the image's range, calls by the host's own code cannot be identified.
    let Some(image) = host_range() else { return };
    let stubbed = imports.iter().filter_map(|import| {
        let name = stub_name(import)?;
        Some(Stubbed {
            slot: import.slot,
            original: import.slot.held(),
            name,
        })
    });
    let stubbed = stubbed.take(STUBS).collect();
    let armed = ARMED.get_or_init(|| Armed {
        image,
        wrapper,
        then,
        awaited: AtomicBool::new(true),
        at_attach: AttachTable::read(imports),
        stubbed,
    });
    for (index, stubbed) in armed.stubbed.iter().enumerate() {
        // SAFETY: Nothing else calls through the slot, and it is not read by any of neopatch's threads.
        _ = unsafe { write_slot(stubbed.slot, stub(index)) };
    }
}

#[cfg(test)]
mod tests {
    use super::{ARMED, FirstCall, STRIDE, STUBS, arm, stub, stub_name, stubs};
    use crate::fnptr::{fn_ptr_to_raw, raw_to_fn_ptr};
    use crate::hooks::iat::rebind_slot;
    use crate::hooks::pass::Pass;
    use crate::modules::{Import, ImportSlot, ModuleRange, host_imports, host_section_at};
    use std::arch::{asm, naked_asm};
    use std::ffi::CStr;
    use std::ops::FnAddr as _;
    use std::ptr::{NonNull, null, null_mut};
    use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};
    use std::sync::nonpoison::Mutex;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MapViewOfFile, PAGE_READWRITE,
    };

    type Function = unsafe extern "system" fn(u32) -> u32;

    unsafe extern "system" fn double(x: u32) -> u32 {
        x * 2
    }

    unsafe extern "system" fn triple(x: u32) -> u32 {
        x * 3
    }

    unsafe extern "system" fn negate(x: u32) -> u32 {
        x.wrapping_neg()
    }

    unsafe extern "system" fn tool(x: u32) -> u32 {
        x + 1000
    }

    /// The slots of a fake import table. The first three get stubs. The wrapper borrows the fourth, and the last is another library's.
    static mut TABLE: [*mut (); 5] = [null_mut(); 5];
    const NAMES: [&CStr; 5] = [c"Double", c"Triple", c"Negate", c"GetProcAddress", c"Double"];
    const BORROWED: usize = 3;
    const ELSEWHERE: usize = 4;

    fn fake_slot(at: *mut *mut ()) -> ImportSlot {
        unsafe { ImportSlot::new(NonNull::new(at).unwrap()) }
    }

    fn slot_at(index: usize) -> ImportSlot {
        let table = &raw mut TABLE;
        fake_slot(unsafe { &raw mut (*table)[index] })
    }

    /// What slot `index` holds.
    fn held(index: usize) -> *mut () {
        slot_at(index).held()
    }

    fn table() -> Vec<Import> {
        let functions = [double, triple, negate, double, double];
        let import = |i| {
            unsafe { slot_at(i).as_ptr().write(fn_ptr_to_raw(functions[i])) };
            Import {
                library: if i == ELSEWHERE { c"USER32.dll" } else { c"KERNEL32.dll" },
                name: Some(NAMES[i]),
                slot: slot_at(i),
            }
        };
        (0..5).map(import).collect()
    }

    /// Calls through slot `index` as the host's code does.
    #[inline(never)]
    fn call(index: usize, x: u32) -> u32 {
        let function: Function = unsafe { raw_to_fn_ptr(held(index)) }.expect("the slot holds a function");
        unsafe { function(x) }
    }

    /// Calls through slot `index` as the wrapper's code does.
    // If this were inlined, then the call would not return to the wrapper's section.
    #[inline(never)]
    #[unsafe(link_section = ".bind")]
    fn call_from_wrapper(index: usize, x: u32) -> u32 {
        let function: Function = unsafe { raw_to_fn_ptr(held(index)) }.expect("the slot holds a function");
        unsafe { function(x) }
    }

    fn wrapper() -> ModuleRange {
        let section = host_section_at(call_from_wrapper.addr()).expect("the function is in a section");
        assert_eq!(&section.name, b".bind\0\0\0");
        section.range
    }

    /// The calls that the boot was run for.
    static FIRED: Mutex<Vec<FirstCall>> = Mutex::new(Vec::new());

    fn fired() -> usize {
        FIRED.lock().len()
    }

    /// A boot that hooks nothing.
    fn boot(pass: &Pass) {
        FIRED.lock().extend(pass.first_call());
    }

    /// A boot that hooks the first slot.
    fn boot_with_hook(pass: &Pass) {
        boot(pass);
        assert_eq!(pass.held_at_attach(slot_at(ELSEWHERE)), double.addr());
        assert_eq!(held(1).addr(), pass.held_at_attach(slot_at(1)));
        unsafe { rebind_slot(slot_at(0), fn_ptr_to_raw(negate)) };
    }

    #[test]
    fn first_call_by_host() {
        unsafe { arm(&table(), wrapper(), boot_with_hook) };
        assert!((0..3).all(|i| held(i) == stub(i)));
        let double = fn_ptr_to_raw(double);
        assert_eq!(held(BORROWED), double);
        assert_eq!(held(ELSEWHERE), double);

        // The table keeps what the slots held even if a tool takes one.
        let at_attach = &ARMED.get().unwrap().at_attach;
        assert_eq!(at_attach.held(slot_at(2)), Some(negate.addr()));
        unsafe { rebind_slot(slot_at(ELSEWHERE), fn_ptr_to_raw(tool)) };
        assert_eq!(at_attach.held(slot_at(ELSEWHERE)), Some(double.addr()));

        // Calls from the wrapper or outside of the image do not run the boot.
        assert_eq!(call_from_wrapper(1, 5), 15);
        assert_eq!(fired(), 0);
        let on_the_stack = 0u8;
        assert!(!ARMED.get().unwrap().fires((&raw const on_the_stack).addr()));

        // A tool takes a slot and keeps its stub.
        let kept: Function = unsafe { raw_to_fn_ptr(held(2)) }.unwrap();
        unsafe { rebind_slot(slot_at(2), fn_ptr_to_raw(tool)) };

        // The first call goes to the original function rather than the hook installed by the boot.
        assert_eq!(call(0, 5), 10);
        let [first] = FIRED.lock()[..] else {
            panic!("fired once")
        };
        assert_eq!((first.import, first.stubs, first.taken), (NAMES[0], 3, 1));
        assert_eq!(held(1), fn_ptr_to_raw(triple));
        assert_eq!(held(2), fn_ptr_to_raw(tool));

        assert_eq!(call(0, 5), 5u32.wrapping_neg());
        assert_eq!(call(1, 5), 15);
        assert_eq!(fired(), 1);
        assert_eq!(unsafe { kept(5) }, 5u32.wrapping_neg());
        assert_eq!(fired(), 1);
    }

    static THUNK_RUNS: AtomicUsize = AtomicUsize::new(0);
    static DISPLACED: [AtomicPtr<()>; 3] = [const { AtomicPtr::new(null_mut()) }; 3];

    macro_rules! thunk {
        ($name:ident, $index:literal) => {
            /// A tool's hook that counts its calls and jumps to what its slot held. The function there sees the host's return address.
            #[unsafe(naked)]
            unsafe extern "system" fn $name(_x: u32) -> u32 {
                naked_asm!(
                    "lock inc dword ptr [{runs}]",
                    "jmp dword ptr [{displaced} + {offset}]",
                    runs = sym THUNK_RUNS,
                    displaced = sym DISPLACED,
                    offset = const $index * 4,
                )
            }
        };
    }
    thunk!(thunk0, 0);
    thunk!(thunk1, 1);
    thunk!(thunk2, 2);

    #[test]
    fn tool_chaining_to_stubs() {
        unsafe { arm(&table(), wrapper(), boot) };
        let thunks = [thunk0, thunk1, thunk2];
        for (index, thunk) in thunks.into_iter().enumerate() {
            DISPLACED[index].store(held(index), Ordering::Relaxed);
            unsafe { rebind_slot(slot_at(index), fn_ptr_to_raw(thunk)) };
        }

        assert_eq!(call(0, 5), 10);
        assert_eq!((fired(), THUNK_RUNS.load(Ordering::Relaxed)), (1, 1));

        assert_eq!(call(1, 5), 15);
        assert_eq!(call(2, 5), 5u32.wrapping_neg());
        assert_eq!(call(0, 5), 10);
        assert_eq!((fired(), THUNK_RUNS.load(Ordering::Relaxed)), (1, 4));
    }

    #[test]
    fn registers_and_flags_through_stub() {
        #[unsafe(naked)]
        unsafe extern "custom" fn returns() {
            naked_asm!("ret")
        }

        // There is one import more than there are stubs. Only the import of the last stub has the second name.
        static mut SLOTS: [*mut (); STUBS + 1] = [null_mut(); STUBS + 1];

        let slot = |i| fake_slot(unsafe { (&raw mut SLOTS).cast::<*mut ()>().add(i) });

        let table: Vec<_> = (0..=STUBS)
            .map(|i| {
                unsafe { slot(i).as_ptr().write(fn_ptr_to_raw(returns)) };
                Import {
                    library: c"KERNEL32.dll",
                    name: Some(NAMES[usize::from(i == STUBS - 1)]),
                    slot: slot(i),
                }
            })
            .collect();
        unsafe { arm(&table, wrapper(), boot) };
        assert_eq!(slot(STUBS - 1).held(), stub(STUBS - 1));
        assert_eq!(slot(STUBS).held(), fn_ptr_to_raw(returns));

        for _ in 0..2 {
            let (eax, ecx, edx, ebx, flags): (u32, u32, u32, u32, u32);
            unsafe {
                asm!(
                    "stc",
                    "std",
                    "call {stubs} + {last}",
                    "pushfd",
                    "pop edi",
                    "cld",
                    stubs = sym stubs,
                    last = const (STUBS - 1) * STRIDE,
                    inout("eax") 0x1111_1111_u32 => eax,
                    inout("ecx") 0x2222_2222_u32 => ecx,
                    inout("edx") 0x3333_3333_u32 => edx,
                    inout("ebx") 0x4444_4444_u32 => ebx,
                    out("edi") flags,
                    // The boot runs inside the first call and may change any other caller-saved register.
                    clobber_abi("C"),
                );
            }
            assert_eq!(
                (eax, ecx, edx, ebx),
                (0x1111_1111, 0x2222_2222, 0x3333_3333, 0x4444_4444)
            );
            // The carry flag is bit 0 and the direction flag is bit 10.
            assert_eq!(flags & 0x401, 0x401);
            assert_eq!(fired(), 1);
        }
        assert_eq!(FIRED.lock()[0].import, NAMES[1]);
    }

    #[test]
    fn unwritable_slot() {
        const SIZE: usize = size_of::<*mut ()>();

        let mapping = unsafe { CreateFileMappingW(INVALID_HANDLE_VALUE, null(), PAGE_READWRITE, 0, 4, null()) };
        let writable = unsafe { MapViewOfFile(mapping, FILE_MAP_WRITE, 0, 0, SIZE) }.Value;
        let read_only = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, SIZE) }.Value;
        let read_only = fake_slot(read_only.cast());
        let triple = fn_ptr_to_raw(triple);
        unsafe { writable.cast::<*mut ()>().write(triple) };

        let mut imports = table();
        imports[1].slot = read_only;
        unsafe { arm(&imports, wrapper(), boot_with_hook) };
        assert_eq!(read_only.held(), triple);
        assert_eq!(held(0), stub(0));
        assert_eq!(held(2), stub(2));

        assert_eq!(call(0, 5), 10);
        let [first] = FIRED.lock()[..] else {
            panic!("fired once")
        };
        assert_eq!((first.stubs, first.taken), (2, 0));
        assert_eq!(held(2), fn_ptr_to_raw(negate));
        assert_eq!(read_only.held(), triple);
    }

    #[test]
    fn imports_with_stubs() {
        let named = |name| {
            host_imports()
                .into_iter()
                .find(|import| import.is_named(name))
                .expect("the test binary imports the function")
        };
        let virtual_protect = named("VirtualProtect");
        assert_eq!(stub_name(&virtual_protect), Some(c"VirtualProtect"));
        assert_eq!(stub_name(&Import { name: None, ..virtual_protect }), None);
        for name in ["GetProcAddress", "GetModuleHandleW", "CreateWindowExW"] {
            assert_eq!(stub_name(&named(name)), None, "{name}");
        }
    }
}
