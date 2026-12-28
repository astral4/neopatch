//! The import tables of loaded modules.

use super::headers::nt_headers;
use super::host_module;
use std::ffi::CStr;
use std::mem::offset_of;
use std::ptr::NonNull;
use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::Diagnostics::Debug::IMAGE_DIRECTORY_ENTRY_IMPORT;
use windows_sys::Win32::System::SystemServices::{IMAGE_IMPORT_BY_NAME, IMAGE_IMPORT_DESCRIPTOR, IMAGE_ORDINAL_FLAG32};

/// The host executable's import slot for the function `import_name` (ASCII case-insensitive).
/// Returns `None` if the host does not import the function by name.
pub(crate) fn host_import_slot(import_name: &str) -> Option<ImportSlot> {
    let imports = host_imports();
    imports
        .iter()
        .find(|import| import.is_named(import_name))
        .map(|import| import.slot)
}

/// The host executable's imports.
pub(crate) fn host_imports() -> Vec<Import> {
    // SAFETY: The host executable is mapped for the lifetime of the process.
    unsafe { imports(host_module()) }
}

/// A slot in the import table of a module that stays loaded for the lifetime of the process.
/// It holds the address of a hook or imported function. It can be read at any time but may not be aligned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ImportSlot(NonNull<*mut ()>);

// SAFETY: Every thread of the process may read a slot. neopatch only writes to one while no other thread of its own reads it.
unsafe impl Send for ImportSlot {}
unsafe impl Sync for ImportSlot {}

impl ImportSlot {
    /// # Safety
    ///
    /// `at` must be the address of such a slot.
    pub(crate) const unsafe fn new(at: NonNull<*mut ()>) -> Self {
        Self(at)
    }

    /// The address of the slot as a pointer. Used for writing to it.
    pub(crate) const fn as_ptr(self) -> NonNull<*mut ()> {
        self.0
    }

    pub(crate) fn addr(self) -> usize {
        self.0.addr().get()
    }

    /// What the slot currently holds.
    pub(crate) fn held(self) -> *mut () {
        // SAFETY: The slot's module stays loaded.
        unsafe { self.0.read_unaligned() }
    }
}

/// An import of a module.
pub(crate) struct Import {
    /// The name of the library as specified in the import table.
    pub(crate) library: &'static CStr,
    /// The name of the function. `None` if it is imported by ordinal.
    pub(crate) name: Option<&'static CStr>,
    pub(crate) slot: ImportSlot,
}

impl Import {
    /// Whether this is an import of the function `name` (ASCII case-insensitive).
    pub(crate) fn is_named(&self, name: &str) -> bool {
        self.name
            .is_some_and(|found| found.to_bytes().eq_ignore_ascii_case(name.as_bytes()))
    }

    /// Whether this is an import of any of the functions in `names` (ASCII case-insensitive).
    pub(crate) fn is_any_of(&self, names: &[&str]) -> bool {
        names.iter().any(|name| self.is_named(name))
    }

    /// Whether this is an import from `library` (ASCII case-insensitive).
    pub(crate) fn is_from(&self, library: &str) -> bool {
        self.library.to_bytes().eq_ignore_ascii_case(library.as_bytes())
    }
}

/// The imports of `module` in the order of its import table.
///
/// # Safety
///
/// `module` must be null or the handle of a module that stays loaded for the lifetime of the process.
unsafe fn imports(module: HMODULE) -> Vec<Import> {
    let mut found = Vec::new();

    let (Some(base), Some(nt)) = (NonNull::new(module.cast::<u8>()), unsafe { nt_headers(module) }) else {
        return found;
    };
    let dir = nt.OptionalHeader.DataDirectory[IMAGE_DIRECTORY_ENTRY_IMPORT as usize];
    if dir.VirtualAddress == 0 || dir.Size == 0 {
        return found;
    }

    let text = |rva| unsafe { CStr::from_ptr(base.add(rva).cast().as_ptr()) };

    let mut next = unsafe { base.add(dir.VirtualAddress as usize) }.cast::<IMAGE_IMPORT_DESCRIPTOR>();
    loop {
        let library = unsafe { next.read_unaligned() };
        next = unsafe { next.add(1) };
        if library.Name == 0 {
            return found;
        }
        // The original first thunk contains the names' RVAs. The first thunk contains the slots, which the loader has filled in.
        // A library without the former is skipped since its imports have no names. The games' linker always writes it.
        let names = unsafe { library.Anonymous.OriginalFirstThunk };
        let slots = library.FirstThunk;
        if names == 0 || slots == 0 {
            continue;
        }
        let names = unsafe { base.add(names as usize) }.cast::<u32>();
        let slots = unsafe { base.add(slots as usize) }.cast::<*mut ()>();
        let library = text(library.Name as usize);
        for i in 0.. {
            let entry = unsafe { names.add(i).read_unaligned() };
            if entry == 0 {
                break;
            }
            found.push(Import {
                library,
                name: (entry & IMAGE_ORDINAL_FLAG32 == 0)
                    .then(|| text(entry as usize + offset_of!(IMAGE_IMPORT_BY_NAME, Name))),
                slot: unsafe { ImportSlot::new(slots.add(i)) },
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{host_import_slot, host_imports, imports};
    use crate::fnptr::fn_ptr_to_raw;
    use crate::modules::headers::made_headers;
    use std::ptr::{null_mut, write_unaligned};
    use windows_sys::Win32::Foundation::HMODULE;
    use windows_sys::Win32::System::Diagnostics::Debug::IMAGE_DATA_DIRECTORY;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows_sys::Win32::System::SystemServices::{
        IMAGE_IMPORT_DESCRIPTOR, IMAGE_IMPORT_DESCRIPTOR_0, IMAGE_ORDINAL_FLAG32,
    };
    use windows_sys::w;

    const LIBRARIES: u32 = 0x200;

    /// A fake image whose import table has three libraries. The image is never freed.
    /// Two functions are imported from the first library by name, and from the second, one by ordinal and one by name.
    /// The third library has no table of names.
    fn image() -> HMODULE {
        let words = made_headers(0x500, |nt| {
            nt.OptionalHeader.DataDirectory[1] = IMAGE_DATA_DIRECTORY { VirtualAddress: LIBRARIES, Size: 80 };
        });
        let base = Box::into_raw(words.into_boxed_slice()).cast::<u8>();
        let library = |lookup, name, first| IMAGE_IMPORT_DESCRIPTOR {
            Anonymous: IMAGE_IMPORT_DESCRIPTOR_0 { OriginalFirstThunk: lookup },
            Name: name,
            FirstThunk: first,
            ..Default::default()
        };

        let words_at = |at, values: &[_]| {
            for (i, value) in values.iter().enumerate() {
                unsafe { write_unaligned(base.add(at + i * 4).cast(), *value) };
            }
        };
        let put = |at, bytes: &[_]| unsafe { base.add(at).copy_from_nonoverlapping(bytes.as_ptr(), bytes.len()) };

        unsafe {
            let libraries = base.add(LIBRARIES as usize);
            write_unaligned(libraries.cast(), library(0x280, 0x300, 0x290));
            write_unaligned(libraries.add(20).cast(), library(0x2a0, 0x310, 0x2b0));
            write_unaligned(libraries.add(40).cast(), library(0, 0x320, 0x2c0));
        }
        // Each library's table of names and its slots.
        words_at(0x280, &[0x400, 0x410, 0]);
        words_at(0x290, &[0x1111_1111, 0x2222_2222, 0]);
        words_at(0x2a0, &[IMAGE_ORDINAL_FLAG32 | 7, 0x420, 0]);
        words_at(0x2b0, &[0x3333_3333, 0x4444_4444, 0]);
        words_at(0x2c0, &[0x5555_5555, 0]);
        put(0x300, b"ONE.dll\0");
        put(0x310, b"two.dll\0");
        put(0x320, b"three.dll\0");
        // Each name comes after a 2-byte hint.
        put(0x402, b"Alpha\0");
        put(0x412, b"Beta\0");
        put(0x422, b"Gamma\0");
        base.cast()
    }

    #[test]
    fn real_import() {
        let import = host_imports()
            .into_iter()
            .find(|import| import.is_named("getmodulehandlew"))
            .expect("the test binary imports GetModuleHandleW");
        assert!(import.is_from("kernel32.dll"));
        assert_eq!(import.name, Some(c"GetModuleHandleW"));
        assert_eq!(host_import_slot("GetModuleHandleW"), Some(import.slot));

        let kernel32 = unsafe { GetModuleHandleW(w!("kernel32.dll")) };
        let bound = unsafe { GetProcAddress(kernel32, c"GetModuleHandleW".as_ptr().cast()) }.unwrap();
        assert_eq!(import.slot.held(), fn_ptr_to_raw(bound));
        assert!(!host_imports().iter().any(|import| import.is_named("GetModuleHandle")));
    }

    #[test]
    fn import_table() {
        let module = image();
        let read: Vec<_> = unsafe { imports(module) }
            .into_iter()
            .map(|import| {
                (
                    import.library,
                    import.name,
                    import.slot.addr() - module.addr(),
                    import.slot.held().addr(),
                )
            })
            .collect();
        assert_eq!(
            read,
            [
                (c"ONE.dll", Some(c"Alpha"), 0x290, 0x1111_1111),
                (c"ONE.dll", Some(c"Beta"), 0x294, 0x2222_2222),
                (c"two.dll", None, 0x2b0, 0x3333_3333),
                (c"two.dll", Some(c"Gamma"), 0x2b4, 0x4444_4444),
            ]
        );

        assert!(unsafe { imports(null_mut()) }.is_empty());
    }
}
