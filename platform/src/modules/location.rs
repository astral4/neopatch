//! Identification of what an address belongs to.

use super::{host_range, our_dll_range};
use std::fmt::{Display, Formatter, Result as FmtResult, Write as _};
use std::ptr::{NonNull, null, null_mut, without_provenance};
use std::slice::from_raw_parts_mut as slice_from_raw_parts_mut;
use windows_sys::Wdk::Storage::FileSystem::{MEMORY_INFORMATION_CLASS, NtQueryVirtualMemory};
use windows_sys::Win32::Foundation::UNICODE_STRING;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_FREE, MEM_IMAGE, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualAlloc,
    VirtualFree, VirtualQuery,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// The memory pages that contain an address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pages {
    /// Whether the pages belong to an image, which is a program or library mapped from its file.
    /// This is not the case for heaps, stacks, and memory that a tool allocated for its own code.
    image: bool,
    /// The start of the pages' allocation. If the pages belong to an image, then this is its base address.
    allocation: usize,
}

/// The pages that contain `addr`. Returns `None` if nothing is allocated there.
///
/// This uses `VirtualQuery`, which does not take the loader's lock. This is necessary for the crash handler
/// since the fault may have been in the loader or another thread may hold the lock.
fn pages_at(addr: usize) -> Option<Pages> {
    const SIZE: usize = size_of::<MEMORY_BASIC_INFORMATION>();

    let mut info = MEMORY_BASIC_INFORMATION::default();
    if unsafe { VirtualQuery(without_provenance(addr), &raw mut info, SIZE) } == 0 || info.State == MEM_FREE {
        return None;
    }
    Some(Pages {
        image: info.State == MEM_COMMIT && info.Type == MEM_IMAGE,
        allocation: info.AllocationBase.addr(),
    })
}

/// `MemoryMappedFilenameInformation`, the information class of `NtQueryVirtualMemory` for the name of a mapped file.
const MEMORY_MAPPED_FILENAME_INFORMATION: MEMORY_INFORMATION_CLASS = 2;

/// Calls `then` with the file name (without the directory) of the image mapped at `base`.
/// The name is `None` if no file is mapped there or if memory for the name cannot be allocated.
///
/// This is used by the crash handler, so like [`pages_at`], it does not use the loader.
/// The name is stored in pages allocated for this call because the heap may be corrupted and there may be little stack left.
/// `GetMappedFileNameW` is not used since it copies the name through a `MAX_PATH` buffer on the stack, making it fail for longer paths.
fn with_mapped_file_name<R>(base: usize, then: impl FnOnce(Option<&[u16]>) -> R) -> R {
    // A `UNICODE_STRING`, the longest name it can describe (`u16::MAX` bytes), and a NUL.
    const WORDS: usize = size_of::<UNICODE_STRING>() / size_of::<u16>() + (1 << 15) + 1;
    const SIZE: usize = WORDS * size_of::<u16>();

    let pages = unsafe { VirtualAlloc(null(), SIZE, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) };
    let Some(first) = NonNull::new(pages.cast::<u16>()) else {
        return then(None);
    };
    // SAFETY: The pages were just committed, so they are zeroed, sufficiently aligned, and only used by this call.
    let buffer = unsafe { slice_from_raw_parts_mut(first.as_ptr(), WORDS) };
    let result = then(mapped_file_name(base, buffer));
    unsafe { VirtualFree(pages, 0, MEM_RELEASE) };
    result
}

/// The file name (without the directory) of the image mapped at `base`. `buffer` is used to store the result of the query.
fn mapped_file_name(base: usize, buffer: &mut [u16]) -> Option<&[u16]> {
    let status = unsafe {
        NtQueryVirtualMemory(
            GetCurrentProcess(),
            without_provenance(base),
            MEMORY_MAPPED_FILENAME_INFORMATION,
            buffer.as_mut_ptr().cast(),
            size_of_val(buffer),
            null_mut(),
        )
    };
    if status < 0 {
        return None;
    }
    let buffer = &*buffer;
    // SAFETY: A successful call writes a `UNICODE_STRING` to the start of the buffer.
    let name = unsafe { buffer.as_ptr().cast::<UNICODE_STRING>().read_unaligned() };
    // The string's characters are in the same buffer. The bounds are checked in case they are not.
    let start = name.Buffer.addr().checked_sub(buffer.as_ptr().addr())? / size_of::<u16>();
    let path = buffer.get(start..start + usize::from(name.Length) / size_of::<u16>())?;
    // The path is in the NT namespace (e.g. `\Device\HarddiskVolume3\...`, or `\??\C:\...` under Wine).
    path.rsplit(|&c| c == u16::from(b'\\'))
        .next()
        .filter(|file| !file.is_empty())
}

/// What an address belongs to and its offset from the start of that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Location {
    Neopatch {
        offset: usize,
    },
    Game {
        offset: usize,
    },
    /// Another image (e.g. a system library or a tool).
    Image {
        base: usize,
        offset: usize,
    },
    /// Memory outside of any image (e.g. a heap, a stack, or memory that a tool allocated for its own code).
    /// `base` is the start of the allocation.
    Allocation {
        base: usize,
        offset: usize,
    },
    /// Unallocated memory (e.g. the target of a call through a null pointer).
    Unmapped,
}

impl Location {
    /// The location of `addr`.
    pub(crate) fn of(addr: usize) -> Self {
        if let Some(r) = our_dll_range().filter(|r| r.contains(addr)) {
            return Self::Neopatch { offset: addr - r.base };
        }
        if let Some(r) = host_range().filter(|r| r.contains(addr)) {
            return Self::Game { offset: addr - r.base };
        }
        match pages_at(addr) {
            None => Self::Unmapped,
            Some(Pages { image: true, allocation: base }) => Self::Image { base, offset: addr - base },
            Some(Pages { image: false, allocation: base }) => Self::Allocation { base, offset: addr - base },
        }
    }

    /// Whether `addr` is in neopatch's image.
    pub(crate) fn in_neopatch(addr: usize) -> bool {
        our_dll_range().is_some_and(|r| r.contains(addr))
    }
}

impl Display for Location {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        match *self {
            Self::Neopatch { offset } => write!(f, "neopatch+{offset:#x}"),
            Self::Game { offset } => write!(f, "game+{offset:#x}"),
            Self::Image { base, offset } => {
                with_mapped_file_name(base, |name| match name {
                    Some(name) => char::decode_utf16(name.iter().copied())
                        .try_for_each(|c| f.write_char(c.unwrap_or(char::REPLACEMENT_CHARACTER))),
                    None => write!(f, "image@{base:#010x}"),
                })?;
                write!(f, "+{offset:#x}")
            }
            Self::Allocation { base, offset } => write!(f, "alloc@{base:#010x}+{offset:#x}"),
            Self::Unmapped => f.write_str("unmapped"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Location, Pages, pages_at, with_mapped_file_name};
    use crate::modules::host_module;
    use std::env::current_exe;
    use std::ops::FnAddr as _;
    use std::ptr::null;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
    };
    use windows_sys::w;

    fn code() {}

    fn file_name(base: usize) -> Option<String> {
        with_mapped_file_name(base, |name| name.map(String::from_utf16_lossy))
    }

    #[test]
    fn pages_and_file_names() {
        static DATA: u32 = 7;

        let exe = host_module().addr();
        let image = Some(Pages { image: true, allocation: exe });
        assert_eq!(pages_at(code.addr()), image);
        assert_eq!(pages_at((&raw const DATA).addr()), image);
        let own = current_exe().unwrap();
        let own = own.file_name().unwrap().to_string_lossy().into_owned();
        assert!(file_name(exe).is_some_and(|name| name.eq_ignore_ascii_case(&own)));

        let ntdll = unsafe { GetModuleHandleW(w!("ntdll.dll")) }.addr();
        assert_eq!(pages_at(ntdll + 0x1000), Some(Pages { image: true, allocation: ntdll }));
        assert!(file_name(ntdll).is_some_and(|name| name.eq_ignore_ascii_case("ntdll.dll")));

        let boxed = Box::new(0u32);
        assert!(pages_at((&raw const *boxed).addr()).is_some_and(|pages| !pages.image));
        assert_eq!(file_name((&raw const *boxed).addr()), None);

        let cave = unsafe { VirtualAlloc(null(), 0x1000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) };
        assert!(!cave.is_null());
        let in_cave = Some(Pages { image: false, allocation: cave.addr() });
        assert_eq!(pages_at(cave.addr() + 0x10), in_cave);
        assert_ne!(unsafe { VirtualFree(cave, 0, MEM_RELEASE) }, 0);

        // Nothing can be allocated in the first 64 KiB of the address space.
        assert_eq!(pages_at(0), None);
        assert_eq!(pages_at(0xfff0), None);
    }

    #[test]
    fn image_names() {
        let ntdll = unsafe { GetModuleHandleW(w!("ntdll.dll")) }.addr();
        let named = Location::Image { base: ntdll, offset: 0x6_6dc3 }.to_string();
        assert!(named.eq_ignore_ascii_case("ntdll.dll+0x66dc3"), "{named}");

        // Nothing can be allocated in the first 64 KiB of the address space.
        let unnamed = Location::Image { base: 0x8000, offset: 0x1234 };
        assert_eq!(unnamed.to_string(), "image@0x00008000+0x1234");
    }

    #[test]
    fn locations_of_addresses() {
        let ntdll = unsafe { GetModuleHandleW(w!("ntdll.dll")) }.addr();
        assert_eq!(
            Location::of(ntdll + 0x1234),
            Location::Image { base: ntdll, offset: 0x1234 }
        );

        let on_heap = Box::new(0u32);
        let on_heap = (&raw const *on_heap).addr();
        let Location::Allocation { base, offset } = Location::of(on_heap) else {
            panic!("the heap is not an image");
        };
        assert_eq!(base + offset, on_heap);

        assert_eq!(Location::of(0), Location::Unmapped);
    }
}
