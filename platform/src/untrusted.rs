//! Utilities for reading from pointers that may be invalid.

use std::cmp::{max, min};
use std::ffi::c_void;
use std::ptr::with_exposed_provenance;
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const PAGE_SIZE: usize = 4096;

/// A type with a zero value.
pub(crate) trait Zeroable: Copy {
    const ZERO: Self;
}

impl Zeroable for u8 {
    const ZERO: Self = 0;
}

impl Zeroable for u16 {
    const ZERO: Self = 0;
}

impl Zeroable for u32 {
    const ZERO: Self = 0;
}

/// Reads the NUL-terminated string at `p`. The result does not include the terminator.
/// Returns `None` if there is no terminator in the first `cap` elements or if unreadable memory comes before it.
pub(crate) fn read_string<T: Zeroable + PartialEq>(p: *const T, cap: usize) -> Option<Vec<T>> {
    let mut out = Vec::new();
    while out.len() < cap {
        let start = out.len();
        let at = p.wrapping_add(start);
        // Read whole elements up to the end of the page. An element that crosses into the next page is read separately.
        let to_page_end = PAGE_SIZE - at.addr() % PAGE_SIZE;
        let chunk = min(max(to_page_end / size_of::<T>(), 1), cap - start);
        out.resize(start + chunk, T::ZERO);
        let read = safe_read(at, &mut out[start..]);
        if let Some(len) = out[start..start + read].iter().position(|t| *t == T::ZERO) {
            out.truncate(start + len);
            return Some(out);
        }
        if read < chunk {
            return None;
        }
    }
    None
}

/// Whether the NUL-terminated string at `p` is `expected`. Returns `false` if `p` is not a readable string (e.g. null or an `ATOM`).
pub(crate) fn is_string<T: Zeroable + PartialEq>(p: *const T, expected: &[T]) -> bool {
    read_string(p, expected.len() + 1).as_deref() == Some(expected)
}

/// Reads the value at the top of the stack. Returns `None` if it is unreadable.
pub(crate) fn read_stack_top(esp: u32) -> Option<u32> {
    let src = with_exposed_provenance(esp as usize);
    let mut top = [0];
    (safe_read(src, &mut top) == 1).then_some(top[0])
}

/// Fills `buf` from `src`. Returns whether all of it could be read. If not, then the contents of `buf` are unspecified.
pub(crate) fn read_exact(src: *const u8, buf: &mut [u8]) -> bool {
    safe_read(src, buf) == buf.len()
}

/// Reads up to `buf.len()` elements from `src`. Returns the number of whole elements read.
/// The contents of `buf` after them are unspecified.
fn safe_read<T: Zeroable>(src: *const T, buf: &mut [T]) -> usize {
    rpm(src.cast(), buf.as_mut_ptr().cast(), size_of_val(buf)) / size_of::<T>()
}

/// Reads up to `len` bytes from `src` to `dst`. Returns the number of bytes read.
fn rpm(src: *const c_void, dst: *mut c_void, len: usize) -> usize {
    let mut total = 0;
    while total < len {
        let to_page_end = PAGE_SIZE - (src.addr() + total) % PAGE_SIZE;
        let chunk = min(to_page_end, len - total);
        let mut bytes_read = 0;
        let ok = unsafe {
            ReadProcessMemory(
                GetCurrentProcess(),
                src.wrapping_byte_add(total),
                dst.wrapping_byte_add(total),
                chunk,
                &raw mut bytes_read,
            )
        };
        total += bytes_read;
        if ok == 0 || bytes_read < chunk {
            break;
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::{PAGE_SIZE, is_string, read_exact, read_string};
    use std::mem::DropGuard;
    use std::ptr::null;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect,
    };

    /// Allocates two pages, the second of which is unreadable. Returns the address of the first.
    /// The pages are freed when the result is dropped.
    fn page_before_no_access() -> DropGuard<*mut u8, impl FnOnce(*mut u8)> {
        let base = unsafe { VirtualAlloc(null(), 2 * PAGE_SIZE, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) };
        assert!(!base.is_null());
        let mut old = 0;
        let second = base.wrapping_byte_add(PAGE_SIZE);
        assert_ne!(
            unsafe { VirtualProtect(second, PAGE_SIZE, PAGE_NOACCESS, &raw mut old) },
            0
        );
        DropGuard::new(base.cast(), |page| {
            assert_ne!(unsafe { VirtualFree(page.cast(), 0, MEM_RELEASE) }, 0);
        })
    }

    #[test]
    fn string_comparison() {
        let data = *b"abc\0zz";
        let p = data.as_ptr();
        assert!(is_string(p, b"abc"));
        assert!(!is_string(p, b"ab"));
        assert!(!is_string(p, b"abcd"));
    }

    #[test]
    fn string_length_limit() {
        let data = *b"abc\0zz";
        let p = data.as_ptr();
        assert_eq!(read_string(p, 64), Some(b"abc".to_vec()));
        assert_eq!(read_string(p, 4), Some(b"abc".to_vec()));
        assert_eq!(read_string(p, 3), None);
        assert_eq!(read_string(p, 0), None);

        assert_eq!(read_string([0u8].as_ptr(), 64), Some(vec![]));
        assert_eq!(read_string(null::<u8>(), 64), None);

        let wide: [u16; _] = [0x6771, 0x65b9, 0];
        assert_eq!(read_string(wide.as_ptr(), 64), Some(vec![0x6771, 0x65b9]));

        let mut long = vec![b'x'; 3 * PAGE_SIZE + 17];
        long.push(0);
        let p = long.as_ptr();
        assert_eq!(read_string(p, 0x1_0000).as_deref(), Some(&long[..long.len() - 1]));
        assert_eq!(read_string(p, long.len() - 1), None);
    }

    #[test]
    fn string_before_unreadable_page() {
        let page = page_before_no_access();

        let text = b"the last bytes of the page";
        let start = PAGE_SIZE - text.len() - 1;
        unsafe {
            page.add(start).copy_from_nonoverlapping(text.as_ptr(), text.len());
            page.add(PAGE_SIZE - 1).write(0);
        }
        let p = page.wrapping_add(start).cast_const();
        assert_eq!(read_string(p, 0x1_0000), Some(text.to_vec()));

        // The string is not terminated before the unreadable page.
        unsafe { page.add(PAGE_SIZE - 1).write(b'!') };
        assert_eq!(read_string(p, 0x1_0000), None);

        // The string is at an odd address, so its third element crosses into the unreadable page.
        unsafe { page.write_bytes(b'w', PAGE_SIZE) };
        #[expect(clippy::cast_ptr_alignment)]
        let odd = page.wrapping_add(PAGE_SIZE - 5).cast::<u16>().cast_const();
        assert_eq!(read_string(odd, 0x1_0000), None);
        unsafe { page.add(PAGE_SIZE - 3).write_bytes(0, 2) };
        assert_eq!(read_string(odd, 0x1_0000), Some(vec![0x7777]));
    }

    #[test]
    fn exact_read_before_unreadable_page() {
        let page = page_before_no_access();
        let end = page.wrapping_add(PAGE_SIZE);
        unsafe { end.wrapping_sub(4).copy_from_nonoverlapping(b"abcd".as_ptr(), 4) };
        let mut buf = [0; 4];
        assert!(read_exact(end.wrapping_sub(4), &mut buf));
        assert_eq!(&buf, b"abcd");
        assert!(!read_exact(end.wrapping_sub(3), &mut buf));
        assert!(!read_exact(end, &mut buf));
        assert!(!read_exact(null(), &mut buf));
        assert!(read_exact(end, &mut []));
    }
}
