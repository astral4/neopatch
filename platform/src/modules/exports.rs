//! The export tables of loaded modules and library files.

use super::ModuleRange;
use super::headers::nt_headers;
use std::fs::File;
use std::mem::DropGuard;
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::{AsRawHandle as _, HandleOrNull, OwnedHandle};
use std::path::Path;
use std::ptr::{null, read_unaligned};
use std::slice::from_raw_parts as slice_from_raw_parts;
use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ};
use windows_sys::Win32::System::Diagnostics::Debug::IMAGE_DIRECTORY_ENTRY_EXPORT;
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY, SEC_IMAGE, UnmapViewOfFile,
};
use windows_sys::Win32::System::SystemServices::IMAGE_EXPORT_DIRECTORY;

/// Whether `module` exports `name`.
///
/// This only reads the export table, so it can be called in `DllMain`. The module may come from anywhere
/// (e.g. a `d3d9.dll` in the game's folder), so every offset in the table is checked against the image's size.
/// An invalid or missing table counts as having no exports.
///
/// # Safety
///
/// `module` must be null or the handle of a loaded module.
pub(crate) unsafe fn exports_by_name(module: HMODULE, name: &[u8]) -> bool {
    let Some(nt) = (unsafe { nt_headers(module) }) else {
        return false;
    };
    let base = module.cast::<u8>().cast_const();
    let image = ModuleRange {
        base: 0,
        end: nt.OptionalHeader.SizeOfImage as usize,
    };

    // The address of the `len` bytes at `rva` if all of them are inside the image. An offset of 0 means "none".
    let span = |rva, len| {
        let rva = rva as usize;
        // SAFETY: The offset is inside the module's image.
        (rva != 0 && image.contains_span(rva, len)).then(|| unsafe { base.add(rva) })
    };

    let dir = nt.OptionalHeader.DataDirectory[IMAGE_DIRECTORY_ENTRY_EXPORT as usize];
    let Some(table) = span(dir.VirtualAddress, size_of::<IMAGE_EXPORT_DIRECTORY>()) else {
        return false;
    };
    let table: IMAGE_EXPORT_DIRECTORY = unsafe { read_unaligned(table.cast()) };
    let count = table.NumberOfNames as usize;
    let Some(names) = count
        .checked_mul(size_of::<u32>())
        .and_then(|len| span(table.AddressOfNames, len))
    else {
        return false;
    };
    (0..count).any(|i| {
        let rva: u32 = unsafe { read_unaligned(names.add(i * size_of::<u32>()).cast()) };
        // The terminator is included so that a longer name with the same prefix does not match.
        span(rva, name.len() + 1).is_some_and(|at| {
            let found = unsafe { slice_from_raw_parts(at, name.len() + 1) };
            found[..name.len()] == *name && found[name.len()] == 0
        })
    })
}

/// Whether the library file at `path` exports `name`. Returns `None` if the file cannot be opened or is not a 32-bit image.
///
/// The file is temporarily mapped as an image. This does not run its code or load its imports, so this can be called in `DllMain`
/// where the library itself cannot be loaded.
pub(crate) fn file_exports_by_name(path: &Path, name: &[u8]) -> Option<bool> {
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
        .open(path)
        .ok()?;
    // SAFETY: The returned handle is either null or owned by the caller.
    let mapping = unsafe {
        HandleOrNull::from_raw_handle(CreateFileMappingW(
            file.as_raw_handle(),
            null(),
            PAGE_READONLY | SEC_IMAGE,
            0,
            0,
            null(),
        ))
    };
    let mapping = OwnedHandle::try_from(mapping).ok()?;
    let view = unsafe { MapViewOfFile(mapping.as_raw_handle(), FILE_MAP_READ, 0, 0, 0) };
    if view.Value.is_null() {
        return None;
    }
    let view = DropGuard::new(view, |view| unsafe {
        UnmapViewOfFile(view);
    });
    // SAFETY: The view is of the image mapped above and is not unmapped until after this.
    unsafe { nt_headers(view.Value).map(|_| exports_by_name(view.Value, name)) }
}

#[cfg(test)]
mod tests {
    use super::{exports_by_name, file_exports_by_name};
    use crate::modules::headers::made_headers;
    use crate::modules::host_module;
    use crate::size_u32;
    use std::ffi::OsString;
    use std::mem::offset_of;
    use std::os::windows::ffi::OsStringExt as _;
    use std::path::PathBuf;
    use std::ptr::{null_mut, write_unaligned};
    use windows_sys::Win32::Foundation::{HMODULE, MAX_PATH};
    use windows_sys::Win32::System::Diagnostics::Debug::{IMAGE_DATA_DIRECTORY, IMAGE_NT_HEADERS32};
    use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
    use windows_sys::Win32::System::SystemServices::IMAGE_EXPORT_DIRECTORY;
    use windows_sys::w;

    #[test]
    fn exports_of_loaded_modules() {
        let kernel32 = unsafe { GetModuleHandleW(w!("kernel32.dll")) };
        assert!(!kernel32.is_null());
        assert!(unsafe { exports_by_name(kernel32, b"GetTickCount") });
        // This is forwarded to ntdll on some systems.
        assert!(unsafe { exports_by_name(kernel32, b"HeapAlloc") });
        assert!(!unsafe { exports_by_name(kernel32, b"GetTickCoun") });
        assert!(!unsafe { exports_by_name(kernel32, b"NoSuchExport_xyz") });

        // The test binary has no export table.
        assert!(!unsafe { exports_by_name(host_module(), b"GetTickCount") });
        assert!(!unsafe { exports_by_name(null_mut(), b"GetTickCount") });
    }

    #[test]
    fn exports_of_library_files() {
        let mut path = [0; MAX_PATH as usize];
        let len = unsafe { GetModuleFileNameW(GetModuleHandleW(w!("kernel32.dll")), path.as_mut_ptr(), MAX_PATH) };
        let kernel32 = PathBuf::from(OsString::from_wide(&path[..len as usize]));
        assert_eq!(file_exports_by_name(&kernel32, b"GetTickCount"), Some(true));
        assert_eq!(file_exports_by_name(&kernel32, b"GetTickCoun"), Some(false));

        assert_eq!(
            file_exports_by_name(&kernel32.with_file_name("no such library.dll"), b"x"),
            None
        );
        let folder = kernel32.parent().expect("the library is in a folder");
        assert_eq!(file_exports_by_name(folder, b"GetTickCount"), None);
        // This is a 64-bit image on 64-bit systems.
        let native = folder.with_file_name("sysnative").join("kernel32.dll");
        assert_eq!(file_exports_by_name(&native, b"GetTickCount"), None);
    }

    /// The size of the buffer for a fake image. It may be larger than the image size in the headers,
    /// which makes reads past the end of the image detectable.
    const BUFFER: u32 = 0x400;
    const NAME: &[u8] = b"Direct3DCreate9Ex";
    const TABLE: u32 = 0x200;
    const NAMES: u32 = 0x300;
    const NAME_AT: u32 = 0x310;
    /// An offset past the other parts. Used for a part that should be outside of a smaller image.
    const LATE: u32 = 0x380;

    /// A fake image with an export table. `size` is the image size in the headers, `table` is the RVA of the table,
    /// `count` is its number of names, `names` is the RVA of their list, and `name_rva` is the RVA of `name`, the first one.
    fn image(size: u32, table: u32, count: u32, names: u32, name_rva: u32, name: &[u8]) -> Vec<u32> {
        let mut words = made_headers(BUFFER as usize, |nt| {
            nt.OptionalHeader.SizeOfImage = size;
            nt.OptionalHeader.DataDirectory[0] = IMAGE_DATA_DIRECTORY { VirtualAddress: table, Size: 40 };
        });
        let base = words.as_mut_ptr().cast::<u8>();
        let exports = IMAGE_EXPORT_DIRECTORY {
            NumberOfNames: count,
            AddressOfNames: names,
            ..Default::default()
        };
        let fits = |rva, len| rva as usize + len <= BUFFER as usize;
        assert!(size <= BUFFER);
        assert!(fits(table, size_of::<IMAGE_EXPORT_DIRECTORY>()) && fits(names, 4) && fits(name_rva, name.len()));
        unsafe {
            write_unaligned(base.add(table as usize).cast(), exports);
            write_unaligned(base.add(names as usize).cast(), name_rva);
            base.add(name_rva as usize)
                .copy_from_nonoverlapping(name.as_ptr(), name.len());
        }
        words
    }

    fn exports(image: &mut [u32], name: &[u8]) -> bool {
        let module: HMODULE = image.as_mut_ptr().cast();
        // SAFETY: The image size in the headers is at most the buffer size.
        unsafe { exports_by_name(module, name) }
    }

    #[test]
    fn export_table_bounds() {
        let mut good = image(BUFFER, TABLE, 1, NAMES, NAME_AT, b"Direct3DCreate9Ex\0");
        assert!(exports(&mut good, NAME));
        assert!(!exports(&mut good, b"Direct3DCreate9"));
        assert!(!exports(&mut good, b"Direct3DCreate9ExW"));

        // Whether `NAME` without its terminator is found in an image with the given layout.
        let finds =
            |size, table, count, names, name_rva| exports(&mut image(size, table, count, names, name_rva, NAME), NAME);

        // The list of names overflows or ends outside of the image.
        assert!(!finds(BUFFER, TABLE, u32::MAX, NAMES, NAME_AT));
        assert!(!finds(BUFFER, TABLE, 0x41, NAMES, NAME_AT));

        // The table, the list of names, or the name is outside of the image.
        let table_len = size_u32::<IMAGE_EXPORT_DIRECTORY>();
        assert!(!finds(LATE + table_len - 1, LATE, 1, NAMES, NAME_AT));
        assert!(!finds(LATE + 3, TABLE, 1, LATE, NAME_AT));
        assert!(!finds(LATE, TABLE, 1, NAMES, LATE));
        // The image ends right after the name, so the terminator is outside of it.
        assert!(!finds(LATE + u32::try_from(NAME.len()).unwrap(), TABLE, 1, NAMES, LATE));
    }

    #[test]
    fn no_export_directory() {
        let mut image = image(BUFFER, TABLE, 1, NAMES, NAME_AT, b"Direct3DCreate9Ex\0");
        assert!(exports(&mut image, NAME));
        let base = image.as_mut_ptr().cast::<u8>();
        unsafe {
            let nt = base.add(0x40).cast::<IMAGE_NT_HEADERS32>();
            let mut headers = nt.read_unaligned();
            headers.OptionalHeader.DataDirectory[0] = IMAGE_DATA_DIRECTORY { VirtualAddress: 0, Size: 0 };
            nt.write_unaligned(headers);
            // Make the start of the image look like an export table with the name.
            write_unaligned(base.add(offset_of!(IMAGE_EXPORT_DIRECTORY, NumberOfNames)).cast(), 1u32);
            write_unaligned(
                base.add(offset_of!(IMAGE_EXPORT_DIRECTORY, AddressOfNames)).cast(),
                NAMES,
            );
        }
        assert!(!exports(&mut image, NAME));
    }
}
