//! The PE headers and sections of loaded modules.

use super::{ModuleRange, host_module};
use std::mem::offset_of;
use std::ptr::read_unaligned;
use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::Diagnostics::Debug::{
    IMAGE_NT_HEADERS32, IMAGE_NT_OPTIONAL_HDR32_MAGIC, IMAGE_SECTION_HEADER,
};
use windows_sys::Win32::System::SystemServices::{IMAGE_DOS_HEADER, IMAGE_DOS_SIGNATURE, IMAGE_NT_SIGNATURE};

#[cfg(test)]
use std::ptr::write_unaligned;

/// The host executable's link timestamp and image size.
pub(crate) fn host_image_stamp() -> Option<(u32, u32)> {
    // SAFETY: The host executable is mapped for the lifetime of the process.
    let nt = unsafe { nt_headers(host_module()) }?;
    Some((nt.FileHeader.TimeDateStamp, nt.OptionalHeader.SizeOfImage))
}

/// The NT headers of `module`. Returns `None` if `module` is null or not a 32-bit PE image.
///
/// # Safety
///
/// `module` must be null or the handle of a loaded module.
pub(super) unsafe fn nt_headers(module: HMODULE) -> Option<IMAGE_NT_HEADERS32> {
    unsafe { nt_headers_at(module) }.map(|(_, nt)| nt)
}

/// [`nt_headers`] with the offset of the headers in the image.
///
/// # Safety
///
/// `module` must be null or the handle of a loaded module.
unsafe fn nt_headers_at(module: HMODULE) -> Option<(usize, IMAGE_NT_HEADERS32)> {
    if module.is_null() {
        return None;
    }
    let base = module.cast::<u8>().cast_const();
    let dos: IMAGE_DOS_HEADER = unsafe { read_unaligned(base.cast()) };
    if dos.e_magic != IMAGE_DOS_SIGNATURE {
        return None;
    }
    let at = usize::try_from(dos.e_lfanew).ok()?;
    let nt: IMAGE_NT_HEADERS32 = unsafe { read_unaligned(base.add(at).cast()) };
    let pe32 = nt.Signature == IMAGE_NT_SIGNATURE && nt.OptionalHeader.Magic == IMAGE_NT_OPTIONAL_HDR32_MAGIC;
    pe32.then_some((at, nt))
}

/// A section of a module's image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Section {
    /// The name in the section's header, padded with zeros.
    pub(crate) name: [u8; 8],
    pub(crate) range: ModuleRange,
}

/// The address of the host executable's entry point. Returns `None` if it does not have one.
pub(crate) fn host_entry_point() -> Option<usize> {
    let module = host_module();
    // SAFETY: The host executable is mapped for the lifetime of the process.
    let entry = unsafe { nt_headers(module) }?.OptionalHeader.AddressOfEntryPoint;
    (entry != 0).then(|| module.addr() + entry as usize)
}

/// The section of the host executable's image that contains `addr`.
/// Returns `None` if there is none (e.g. the address is in the image's headers or another module).
pub(crate) fn host_section_at(addr: usize) -> Option<Section> {
    let module = host_module();
    // SAFETY: The host executable is mapped for the lifetime of the process.
    unsafe { sections(module) }.find(|section| section.range.contains(addr))
}

/// The sections of `module` in the order of its headers.
///
/// # Safety
///
/// `module` must be null or the handle of a loaded module.
unsafe fn sections(module: HMODULE) -> impl Iterator<Item = Section> {
    let base = module.cast::<u8>().cast_const();
    unsafe { nt_headers_at(module) }.into_iter().flat_map(move |(at, nt)| {
        let optional = at + offset_of!(IMAGE_NT_HEADERS32, OptionalHeader);
        let first = optional + usize::from(nt.FileHeader.SizeOfOptionalHeader);
        (0..usize::from(nt.FileHeader.NumberOfSections)).map(move |i| {
            let header: IMAGE_SECTION_HEADER =
                unsafe { read_unaligned(base.add(first + i * size_of::<IMAGE_SECTION_HEADER>()).cast()) };
            let start = base.addr() + header.VirtualAddress as usize;
            // A section without a size in memory has the same size as in the file.
            let size = match unsafe { header.Misc.VirtualSize } {
                0 => header.SizeOfRawData,
                size => size,
            };
            Section {
                name: header.Name,
                range: ModuleRange { base: start, end: start + size as usize },
            }
        })
    })
}

/// The start of a fake image. Returns `len` bytes with a DOS header. The NT headers of a 32-bit image modified by `tune` are at 0x40.
#[cfg(test)]
pub(super) fn made_headers(len: usize, tune: impl FnOnce(&mut IMAGE_NT_HEADERS32)) -> Vec<u32> {
    let mut words = vec![0; len / 4];
    let dos = IMAGE_DOS_HEADER {
        e_magic: IMAGE_DOS_SIGNATURE,
        e_lfanew: 0x40,
        ..Default::default()
    };
    let mut nt = IMAGE_NT_HEADERS32 {
        Signature: IMAGE_NT_SIGNATURE,
        ..Default::default()
    };
    nt.OptionalHeader.Magic = IMAGE_NT_OPTIONAL_HDR32_MAGIC;
    tune(&mut nt);
    let base = words.as_mut_ptr().cast::<u8>();
    unsafe {
        write_unaligned(base.cast(), dos);
        write_unaligned(base.add(0x40).cast(), nt);
    }
    words
}

#[cfg(test)]
mod tests {
    use super::{Section, host_entry_point, host_section_at, made_headers, sections};
    use crate::modules::{ModuleRange, host_module};
    use std::ops::FnAddr as _;
    use std::ptr::{null_mut, write_unaligned};
    use windows_sys::Win32::Foundation::HMODULE;
    use windows_sys::Win32::System::Diagnostics::Debug::{
        IMAGE_NT_HEADERS32, IMAGE_SECTION_HEADER, IMAGE_SECTION_HEADER_0,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::w;

    const SECTIONS: usize = 0x40 + size_of::<IMAGE_NT_HEADERS32>();

    /// A fake image with two sections. The image is never freed.
    fn image() -> HMODULE {
        let words = made_headers(0x200, |nt| {
            nt.FileHeader.NumberOfSections = 2;
            nt.FileHeader.SizeOfOptionalHeader = 0xe0;
        });
        let base = Box::into_raw(words.into_boxed_slice()).cast::<u8>();
        let section = |name: &_, rva, virtual_size, raw_size| IMAGE_SECTION_HEADER {
            Name: *name,
            Misc: IMAGE_SECTION_HEADER_0 { VirtualSize: virtual_size },
            VirtualAddress: rva,
            SizeOfRawData: raw_size,
            ..Default::default()
        };
        unsafe {
            write_unaligned(base.add(SECTIONS).cast(), section(b".text\0\0\0", 0x1000, 0x234, 0x400));
            write_unaligned(
                base.add(SECTIONS + 40).cast(),
                section(b".bind\0\0\0", 0x2000, 0, 0x400),
            );
        }
        base.cast()
    }

    #[test]
    fn host_sections() {
        fn code() {}
        static DATA: u32 = 7;

        let exe = host_module().addr();
        let text = host_section_at(code.addr()).expect("code is in a section");
        assert_eq!(&text.name, b".text\0\0\0");
        assert!(text.range.contains(code.addr()) && !text.range.contains(exe));
        let data = host_section_at((&raw const DATA).addr()).expect("data is in a section");
        assert_ne!(data.name, text.name);

        // The image's headers are not in any section.
        assert_eq!(host_section_at(exe), None);
        assert_eq!(host_section_at(text.range.base - 1), None);
        let ntdll = unsafe { GetModuleHandleW(w!("ntdll.dll")) }.addr();
        assert_eq!(host_section_at(ntdll + 0x1000), None);

        let entry = host_entry_point().expect("the test binary has an entry point");
        assert_eq!(host_section_at(entry), Some(text));
    }

    #[test]
    fn section_headers() {
        let module = image();
        let at = |rva, size| ModuleRange {
            base: module.addr() + rva,
            end: module.addr() + rva + size,
        };

        let read: Vec<_> = unsafe { sections(module) }.collect();
        assert_eq!(
            read,
            [
                Section { name: *b".text\0\0\0", range: at(0x1000, 0x234) },
                Section { name: *b".bind\0\0\0", range: at(0x2000, 0x400) },
            ]
        );

        assert_eq!(unsafe { sections(null_mut()) }.count(), 0);
    }
}
