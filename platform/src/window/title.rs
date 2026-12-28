//! Logic for setting the main window's title.

use crate::ansi::{GAME_CODEPAGE, decode};
use crate::log_at;
use crate::untrusted::read_string;
use std::ptr::null_mut;
use tracing::warn;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Globalization::MB_ERR_INVALID_CHARS;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExA, DefWindowProcW, DestroyWindow, HWND_MESSAGE, InternalGetWindowText, WM_SETTEXT,
};

/// Sets the window title. This bypasses the ANSI thunk, which would mangle non-ASCII text.
pub(super) unsafe fn set(hwnd: HWND, mut title: Vec<u16>) {
    title.push(0);
    unsafe { DefWindowProcW(hwnd, WM_SETTEXT, 0, title.as_ptr().expose_provenance().cast_signed()) };
}

/// The maximum allowed length of a title in code units, including the terminator.
const TITLE_CAP: usize = 512;

/// The window's current title.
fn current_title(hwnd: HWND) -> Vec<u16> {
    let mut buf = [0; TITLE_CAP];
    let cap = i32::try_from(buf.len()).unwrap();
    let n = unsafe { InternalGetWindowText(hwnd, buf.as_mut_ptr(), cap) };
    buf[..usize::try_from(n).unwrap_or(0)].to_vec()
}

/// Whether the decoded title `ours` should replace the window's `current` one. This is the case if the current title is empty,
/// is `ours` already, or is what the creation call made of the game's string (`as_created`). Any other title was set by another tool.
fn replaces_title(current: &[u16], ours: &[u16], as_created: impl FnOnce() -> Option<Vec<u16>>) -> bool {
    current.is_empty() || current == ours || as_created().is_some_and(|a| a == current)
}

/// The title to set.
fn titled(hwnd: HWND, ours: Option<Vec<u16>>, as_created: impl FnOnce() -> Option<Vec<u16>>) -> Vec<u16> {
    let current = current_title(hwnd);
    let (mut title, source) = match ours {
        Some(ours) if replaces_title(&current, &ours, as_created) => (ours, "game"),
        Some(_) => (current, "kept"),
        None => (current, "unconverted"),
    };
    log_at!(source != "unconverted" => info / warn, kind = "window_title", source);
    title.extend(concat!(" + neopatch v", env!("CARGO_PKG_VERSION")).encode_utf16());
    title
}

pub(super) fn title_from_ansi(hwnd: HWND, name: *const u8) -> Vec<u16> {
    let bytes = read_string(name, TITLE_CAP);
    let ours = bytes
        .as_deref()
        .and_then(|b| decode(GAME_CODEPAGE, MB_ERR_INVALID_CHARS, b));
    titled(hwnd, ours, || bytes.as_deref().map(created_title_ansi))
}

pub(super) fn title_from_wide(hwnd: HWND, name: *const u16) -> Vec<u16> {
    let units = read_string(name, TITLE_CAP);
    // The wide function keeps the title as given, so the title as created is the same as `units`.
    titled(hwnd, units, || None)
}

/// The title that `CreateWindowExA` makes of `bytes` on this system.
fn created_title_ansi(bytes: &[u8]) -> Vec<u16> {
    probe_title_ansi(bytes).unwrap_or_else(|| {
        warn!(kind = "title_probe_failed");
        decode(0, 0, bytes).unwrap_or_default()
    })
}

/// The title of a message-only probe window created with the title `bytes`. Returns `None` if the probe cannot be created.
fn probe_title_ansi(bytes: &[u8]) -> Option<Vec<u16>> {
    let name: Vec<_> = bytes.iter().copied().chain([0]).collect();
    // The probe uses neopatch's own import of `CreateWindowExA`, so tools that hook the game's import do not see it.
    let probe = unsafe {
        CreateWindowExA(
            0,
            c"STATIC".as_ptr().cast(),
            name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            null_mut(),
            null_mut(),
            null_mut(),
        )
    };
    if probe.is_null() {
        return None;
    }
    let title = current_title(probe);
    unsafe { DestroyWindow(probe) };
    Some(title)
}

#[cfg(test)]
mod tests {
    use super::{probe_title_ansi, replaces_title};

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn title_replacement() {
        let ours = w("東方紺珠伝");
        let mojibake = w("\u{8c}\u{b9}\u{95}\u{fb}");
        let created = || Some(mojibake.clone());
        let never = || unreachable!("settled without asking");

        assert!(replaces_title(&mojibake, &ours, created));
        assert!(replaces_title(&ours, &ours, never));
        assert!(replaces_title(&[], &ours, never));

        assert!(!replaces_title(&w("Legacy of Lunatic Kingdom"), &ours, created));
        assert!(!replaces_title(&mojibake, &ours, || None));
    }

    #[test]
    fn probe_title() {
        // This also checks that the probe window does not need a display (e.g. works under Wine's null display driver).
        assert_eq!(probe_title_ansi(b"Legacy ver 1.00b"), Some(w("Legacy ver 1.00b")));
    }
}
