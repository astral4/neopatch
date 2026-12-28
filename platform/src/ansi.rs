//! Hooks for decoding the game's strings in the game's own code page.
//!
//! The games pass Shift-JIS strings to ANSI functions, which decode them in the system's code page. On non-Japanese locales,
//! message boxes show mojibake and fonts are requested by names that do not exist. The hooks decode these strings
//! and call the wide functions instead. Calls with strings that are ASCII or invalid Shift-JIS are passed through unchanged.

use crate::hooks::iat::IatHook;
use crate::hooks::pass::Pass;
use crate::log_once;
use crate::untrusted::{Zeroable, read_string};
use std::ptr::{null, null_mut};
use tracing::info;
use windows_sys::Win32::Foundation::{HANDLE, HWND};
use windows_sys::Win32::Globalization::{MB_ERR_INVALID_CHARS, MultiByteToWideChar};
use windows_sys::Win32::Graphics::Gdi::{CreateFontW, HFONT, LF_FACESIZE};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{CreateFileW, DeleteFileW};
use windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW;
use windows_sys::core::{PCSTR, PCWSTR};

/// The Shift-JIS code page.
pub(crate) const GAME_CODEPAGE: u32 = 932;

/// The maximum length of a message box string in code units, including the terminator.
const TEXT_CAP: usize = 0x1_0000;
// The supported games show their entire log in one message box. Most keep it in a buffer of 8192 bytes, including the terminator.
const _: () = assert!(TEXT_CAP >= 8192);
/// The maximum length of a font's face name in bytes, including the terminator. `CreateFontA` truncates longer names.
const FACE_CAP: usize = LF_FACESIZE as usize;
/// The maximum length of a file name in bytes, including the terminator.
const NAME_CAP: usize = 0x1000;

type MessageBoxAFn = unsafe extern "system" fn(HWND, PCSTR, PCSTR, u32) -> i32;
type MessageBoxWFn = unsafe extern "system" fn(HWND, PCWSTR, PCWSTR, u32) -> i32;
type CreateFontAFn =
    unsafe extern "system" fn(i32, i32, i32, i32, i32, u32, u32, u32, u32, u32, u32, u32, u32, PCSTR) -> HFONT;

type CreateFileAFn = unsafe extern "system" fn(PCSTR, u32, u32, *const SECURITY_ATTRIBUTES, u32, u32, HANDLE) -> HANDLE;
type DeleteFileAFn = unsafe extern "system" fn(PCSTR) -> i32;

// We intentionally yield to other tools. thcrap hooks the same imports for its translations.
static REAL_MESSAGE_BOX_A: IatHook<MessageBoxAFn> = IatHook::yielding("MessageBoxA");
static REAL_MESSAGE_BOX_W: IatHook<MessageBoxWFn> = IatHook::yielding("MessageBoxW");
static REAL_CREATE_FONT_A: IatHook<CreateFontAFn> = IatHook::yielding("CreateFontA");
static REAL_CREATE_FILE_A: IatHook<CreateFileAFn> = IatHook::yielding("CreateFileA");
static REAL_DELETE_FILE_A: IatHook<DeleteFileAFn> = IatHook::yielding("DeleteFileA");

/// Hooks the game's message box and font imports. th06–th18.5 import `MessageBoxA`, and th19–th20 import `MessageBoxW`.
pub(crate) fn install(pass: &Pass) {
    // SAFETY: Each hook is declared with its import's type.
    unsafe {
        REAL_MESSAGE_BOX_A.install(hook_message_box_a, pass);
        REAL_MESSAGE_BOX_W.install(hook_message_box_w, pass);
        REAL_CREATE_FONT_A.install(hook_create_font_a, pass);
    }
}

/// Hooks the file imports of a program that names its own files in Shift-JIS.
pub(crate) fn install_file_names(pass: &Pass) {
    // SAFETY: Each hook is declared with its import's type.
    unsafe {
        REAL_CREATE_FILE_A.install(hook_create_file_a, pass);
        REAL_DELETE_FILE_A.install(hook_delete_file_a, pass);
    }
}

/// Decodes `bytes` from `codepage`. Returns `None` if `bytes` is invalid and `flags` make this an error.
pub(crate) fn decode(codepage: u32, flags: u32, bytes: &[u8]) -> Option<Vec<u16>> {
    if bytes.is_empty() {
        return Some(Vec::new());
    }
    let len = i32::try_from(bytes.len()).ok()?;
    let n = unsafe { MultiByteToWideChar(codepage, flags, bytes.as_ptr(), len, null_mut(), 0) };
    if n <= 0 {
        return None;
    }
    let mut out = vec![0; n.unsigned_abs() as usize];
    let n = unsafe { MultiByteToWideChar(codepage, flags, bytes.as_ptr(), len, out.as_mut_ptr(), n) };
    out.truncate(n.unsigned_abs() as usize);
    Some(out)
}

/// Decodes `bytes` from the game's code page into a NUL-terminated wide string. Returns `None` if `bytes` is invalid.
fn widen(bytes: &[u8]) -> Option<Vec<u16>> {
    let mut wide = decode(GAME_CODEPAGE, MB_ERR_INVALID_CHARS, bytes)?;
    wide.push(0);
    Some(wide)
}

/// A string argument from the game.
#[derive(Debug, PartialEq, Eq)]
enum Arg<T> {
    /// A null pointer.
    Null,
    /// The entire string without its terminator.
    Text(Vec<T>),
    /// The string is unreadable or longer than the cap.
    Unread,
}

impl<T: Zeroable + PartialEq> Arg<T> {
    /// Reads the string at `p`, which is at most `cap` code units long including the terminator.
    fn read(p: *const T, cap: usize) -> Self {
        if p.is_null() {
            return Self::Null;
        }
        read_string(p, cap).map_or(Self::Unread, Self::Text)
    }

    /// The argument's representation in the log. `text` converts the string.
    fn shown(&self, text: impl FnOnce(&[T]) -> String) -> String {
        match self {
            Self::Null => "<null>".to_owned(),
            Self::Text(t) => text(t),
            Self::Unread => "<unread>".to_owned(),
        }
    }
}

/// A message box's text and caption as wide strings. `None` represents a null pointer.
type WideMessage = (Option<Vec<u16>>, Option<Vec<u16>>);

/// The wide strings for a message box's `text` and `caption`.
/// Returns `None` if both are ASCII, or if either is unreadable or invalid in the game's code page.
fn widen_message(text: &Arg<u8>, caption: &Arg<u8>) -> Option<WideMessage> {
    let ascii = |arg: &_| match arg {
        Arg::Null => true,
        Arg::Text(bytes) => bytes.is_ascii(),
        Arg::Unread => false,
    };
    if ascii(text) && ascii(caption) {
        return None;
    }
    let side = |arg: &_| match arg {
        Arg::Null => Some(None),
        Arg::Text(bytes) => widen(bytes).map(Some),
        Arg::Unread => None,
    };
    Some((side(text)?, side(caption)?))
}

/// The wide form of a font face or file name.
/// Returns `None` if the name is null, ASCII, longer than `cap`, unreadable, or invalid in the game's code page.
fn widen_name(name: PCSTR, cap: usize) -> Option<Vec<u16>> {
    let bytes = read_string(name, cap)?;
    if bytes.is_ascii() { None } else { widen(&bytes) }
}

/// A converted string's representation in the log.
fn shown_wide(side: Option<&Vec<u16>>) -> String {
    side.map_or_else(|| "<null>".to_owned(), |w| String::from_utf16_lossy(&w[..w.len() - 1]))
}

/// Logs a message box.
fn log_box(api: &str, converted: bool, flags: u32, caption: &str, text: &str) {
    info!(
        kind = "message_box",
        api,
        converted,
        flags = format_args!("{flags:#x}"),
        caption = ?caption,
        text = ?text,
    );
}

/// The `MessageBoxA` hook. Logs the message box and shows it with decoded strings if needed.
///
/// # Safety
///
/// This must only be called by the game in place of the real import with its arguments.
unsafe extern "system" fn hook_message_box_a(parent: HWND, text: PCSTR, caption: PCSTR, flags: u32) -> i32 {
    let text_arg = Arg::read(text, TEXT_CAP);
    let caption_arg = Arg::read(caption, TEXT_CAP);
    let Some((wide_text, wide_caption)) = widen_message(&text_arg, &caption_arg) else {
        let lossy = |bytes: &_| String::from_utf8_lossy(bytes).into_owned();
        log_box("A", false, flags, &caption_arg.shown(lossy), &text_arg.shown(lossy));
        return unsafe { REAL_MESSAGE_BOX_A.original()(parent, text, caption, flags) };
    };
    let (text, caption) = (wide_text.as_ref(), wide_caption.as_ref());
    log_box("A", true, flags, &shown_wide(caption), &shown_wide(text));
    let pointer = |side: Option<_>| side.map_or(null(), Vec::as_ptr);
    unsafe { MessageBoxW(parent, pointer(text), pointer(caption), flags) }
}

/// The `MessageBoxW` hook. Logs the message box and shows it unchanged.
///
/// # Safety
///
/// This must only be called by the game in place of the real import with its arguments.
unsafe extern "system" fn hook_message_box_w(parent: HWND, text: PCWSTR, caption: PCWSTR, flags: u32) -> i32 {
    let shown_text = Arg::read(text, TEXT_CAP).shown(String::from_utf16_lossy);
    let shown_caption = Arg::read(caption, TEXT_CAP).shown(String::from_utf16_lossy);
    log_box("W", false, flags, &shown_caption, &shown_text);
    unsafe { REAL_MESSAGE_BOX_W.original()(parent, text, caption, flags) }
}

/// The `CreateFontA` hook. Requests the font by its decoded face name if needed.
///
/// # Safety
///
/// This must only be called by the game in place of the real import with its arguments.
unsafe extern "system" fn hook_create_font_a(
    height: i32,
    width: i32,
    escapement: i32,
    orientation: i32,
    weight: i32,
    italic: u32,
    underline: u32,
    strike_out: u32,
    char_set: u32,
    out_precision: u32,
    clip_precision: u32,
    quality: u32,
    pitch_and_family: u32,
    face: PCSTR,
) -> HFONT {
    if let Some(wide) = widen_name(face, FACE_CAP) {
        log_once! {
            info!(
                kind = "font_face_converted",
                face = ?shown_wide(Some(&wide)),
                char_set,
            );
        }
        return unsafe {
            CreateFontW(
                height,
                width,
                escapement,
                orientation,
                weight,
                italic,
                underline,
                strike_out,
                char_set,
                out_precision,
                clip_precision,
                quality,
                pitch_and_family,
                wide.as_ptr(),
            )
        };
    }
    unsafe {
        REAL_CREATE_FONT_A.original()(
            height,
            width,
            escapement,
            orientation,
            weight,
            italic,
            underline,
            strike_out,
            char_set,
            out_precision,
            clip_precision,
            quality,
            pitch_and_family,
            face,
        )
    }
}

/// [`widen_name`] for a file name. The first conversion is logged.
fn widen_file_name(name: PCSTR) -> Option<Vec<u16>> {
    let wide = widen_name(name, NAME_CAP)?;
    log_once! {
        info!(kind = "file_name_converted", name = ?shown_wide(Some(&wide)));
    }
    Some(wide)
}

/// The `CreateFileA` hook. Opens the file by its decoded name if needed.
///
/// # Safety
///
/// This must only be called by the game in place of the real import with its arguments.
unsafe extern "system" fn hook_create_file_a(
    name: PCSTR,
    access: u32,
    share: u32,
    security: *const SECURITY_ATTRIBUTES,
    disposition: u32,
    flags: u32,
    template: HANDLE,
) -> HANDLE {
    if let Some(wide) = widen_file_name(name) {
        return unsafe { CreateFileW(wide.as_ptr(), access, share, security, disposition, flags, template) };
    }
    unsafe { REAL_CREATE_FILE_A.original()(name, access, share, security, disposition, flags, template) }
}

/// The `DeleteFileA` hook. Deletes the file by its decoded name if needed.
///
/// # Safety
///
/// This must only be called by the game in place of the real import with its arguments.
unsafe extern "system" fn hook_delete_file_a(name: PCSTR) -> i32 {
    if let Some(wide) = widen_file_name(name) {
        return unsafe { DeleteFileW(wide.as_ptr()) };
    }
    unsafe { REAL_DELETE_FILE_A.original()(name) }
}

#[cfg(test)]
mod tests {
    use super::{Arg, FACE_CAP, widen_message, widen_name};
    use std::ptr::null;

    const SJIS_TEXT: &[u8] = &[0x93, 0x8c, 0x95, 0xfb];
    const SJIS_TEXT_WIDE: &[u16] = &[0x6771, 0x65b9, 0];
    /// Invalid Shift-JIS due to ending in a lead byte.
    const BROKEN: &[u8] = &[0x41, 0x8d];

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    #[test]
    fn message_box_conversion() {
        let text = |bytes: &[_]| Arg::Text(bytes.to_vec());

        assert_eq!(widen_message(&text(b"oops"), &text(b"log")), None);
        assert_eq!(widen_message(&text(b""), &Arg::Null), None);
        assert_eq!(widen_message(&Arg::Null, &Arg::Null), None);

        assert_eq!(
            widen_message(&text(SJIS_TEXT), &text(b"log")),
            Some((Some(SJIS_TEXT_WIDE.to_vec()), Some(wide("log"))))
        );
        assert_eq!(
            widen_message(&Arg::Null, &text(SJIS_TEXT)),
            Some((None, Some(SJIS_TEXT_WIDE.to_vec())))
        );

        assert_eq!(widen_message(&text(SJIS_TEXT), &text(BROKEN)), None);
        assert_eq!(widen_message(&text(BROKEN), &Arg::Null), None);
        assert_eq!(widen_message(&text(SJIS_TEXT), &Arg::Unread), None);
        assert_eq!(widen_message(&Arg::Unread, &text(b"log")), None);
    }

    #[test]
    fn font_name_conversion() {
        let widened = |name: &[_]| widen_name(name.as_ptr(), FACE_CAP);

        // "ＭＳ ゴシック", the font requested by the games.
        let ms_gothic = [
            0x82, 0x6c, 0x82, 0x72, 0x20, 0x83, 0x53, 0x83, 0x56, 0x83, 0x62, 0x83, 0x4e, 0,
        ];
        assert_eq!(
            widened(&ms_gothic),
            Some(wide("\u{ff2d}\u{ff33} \u{30b4}\u{30b7}\u{30c3}\u{30af}"))
        );
        assert_eq!(widened(b"Arial\0"), None);
        assert_eq!(widened(b"\0"), None);
        assert_eq!(widened(&[BROKEN, &[0]].concat()), None);
        assert_eq!(widen_name(null(), FACE_CAP), None);
    }

    #[test]
    fn font_name_length_limit() {
        let mut name = [b'x'; 33];
        name[32] = 0;
        assert_eq!(Arg::read(name[1..].as_ptr(), FACE_CAP), Arg::Text(vec![b'x'; 31]));
        assert_eq!(Arg::read(name.as_ptr(), FACE_CAP), Arg::Unread);
    }

    #[test]
    fn string_argument_reading() {
        let log = c"log".as_ptr().cast::<u8>();
        assert_eq!(Arg::read(null::<u8>(), 8), Arg::Null);
        assert_eq!(Arg::read(log, 8), Arg::Text(b"log".to_vec()));
        assert_eq!(Arg::read(log, 3), Arg::Unread);

        assert_eq!(
            Arg::Text(b"log".to_vec()).shown(|b| format!("{b:?}")),
            "[108, 111, 103]"
        );
        assert_eq!(Arg::<u8>::Null.shown(|_| unreachable!()), "<null>");
        assert_eq!(Arg::<u8>::Unread.shown(|_| unreachable!()), "<unread>");
    }
}
