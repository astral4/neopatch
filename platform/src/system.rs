//! Information about the system that the game runs on.

use crate::fnptr::module_export;
use crate::size_u32;
use std::cmp::min;
use std::env::var_os;
use std::ffi::{CStr, c_char};
use std::os::windows::ffi::OsStrExt as _;
use std::path::Path;
use std::ptr::null_mut;
use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY, RegGetValueW,
};
use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows_sys::w;

/// The version of Windows or, under Wine, the version emulated by Wine.
/// For example, 10.0.19045 is Windows 10 22H2. Windows 11 is 10.0 with a build of at least 22000.
pub(crate) fn windows_version() -> String {
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_u32::<OSVERSIONINFOW>(),
        ..Default::default()
    };
    // We use `RtlGetVersion` because `GetVersionEx` returns 6.2 for programs whose manifest does not declare
    // support for a later version, which includes the games.
    unsafe { RtlGetVersion(&raw mut info) };
    format!("{}.{}.{}", info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber)
}

/// The version of Wine. Returns `None` on Windows.
pub(crate) fn wine_version() -> Option<&'static CStr> {
    type WineGetVersion = unsafe extern "C" fn() -> *const c_char;

    // SAFETY: Wine's export has this signature. Windows has no such export.
    let get = unsafe { module_export::<WineGetVersion>(GetModuleHandleW(w!("ntdll.dll")), c"wine_get_version") }?;
    let version = unsafe { get() };
    if version.is_null() {
        return None;
    }
    // SAFETY: Wine returns a NUL-terminated string in the library, which stays loaded for the lifetime of the process.
    Some(unsafe { CStr::from_ptr(version) })
}

/// The library names of Wine's display drivers.
const WINE_DISPLAY_DRIVERS: [(&str, *const u16); 4] = [
    ("winex11.drv", w!("winex11.drv")),
    ("winewayland.drv", w!("winewayland.drv")),
    ("winemac.drv", w!("winemac.drv")),
    ("wineandroid.drv", w!("wineandroid.drv")),
];

/// The library name of the display driver used by Wine. Returns `None` on Windows and for Wine's null driver, which is not a library.
/// Wine only loads the driver when the process creates its first window, so this also returns `None` before then.
pub(crate) fn wine_display_driver() -> Option<&'static str> {
    first_loaded(&WINE_DISPLAY_DRIVERS)
}

/// The name of the first library in `libraries` that the process has loaded.
fn first_loaded(libraries: &[(&'static str, *const u16)]) -> Option<&'static str> {
    libraries
        .iter()
        // SAFETY: Each wide name is NUL-terminated.
        .find(|&&(_, wide)| !unsafe { GetModuleHandleW(wide) }.is_null())
        .map(|&(name, _)| name)
}

/// The registry key for the layers set in executables' Compatibility properties, with a value for each executable's path.
/// This exists for the user and for the machine ("all users").
const LAYERS: *const u16 = w!(r"Software\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Layers");

/// The compatibility layers that Windows applies to `exe`, with where each is set: its Compatibility properties for this user,
/// those for all users, or the `__COMPAT_LAYER` environment variable.
pub(crate) fn compat_layers(exe: &Path) -> impl Iterator<Item = (&'static str, String)> {
    let exe: Vec<_> = exe.as_os_str().encode_wide().chain([0]).collect();
    // The properties are written to the 64-bit view of the registry on 64-bit systems.
    let flags = RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY;
    let read = |root| {
        // This is far longer than all of the layers' names combined.
        let mut text = [0; 1024];
        let mut size = size_u32::<[u16; 1024]>();
        // SAFETY: Both names are NUL-terminated, and `size` is the buffer size in bytes.
        let read = unsafe {
            RegGetValueW(
                root,
                LAYERS,
                exe.as_ptr(),
                flags,
                null_mut(),
                text.as_mut_ptr().cast(),
                &raw mut size,
            )
        };
        (read == 0).then(|| {
            String::from_utf16_lossy(&text[..min(size as usize / 2, text.len())])
                .trim_end_matches('\0')
                .to_owned()
        })
    };
    let env = var_os("__COMPAT_LAYER").map(|layers| layers.to_string_lossy().into_owned());
    [
        ("user", read(HKEY_CURRENT_USER)),
        ("machine", read(HKEY_LOCAL_MACHINE)),
        ("env", env),
    ]
    .into_iter()
    .filter_map(|(set_for, layers)| Some((set_for, layers?)))
}

#[cfg(test)]
mod tests {
    use super::{LAYERS, compat_layers, first_loaded, windows_version, wine_version};
    use std::path::Path;
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW};
    use windows_sys::w;

    #[test]
    fn system_versions() {
        let version = windows_version();
        // `GetVersionEx` would return 6.2 because the test's executable has no manifest.
        assert!(version.starts_with("10.0."), "{version}");
        if let Some(wine) = wine_version() {
            assert_ne!(wine, c"");
        }
    }

    #[test]
    fn first_loaded_library() {
        let absent = ("absent", w!("neopatch-no-such-library.drv"));
        let ntdll = ("ntdll.dll", w!("ntdll.dll"));
        let kernel32 = ("kernel32.dll", w!("kernel32.dll"));
        assert_eq!(first_loaded(&[absent]), None);
        assert_eq!(first_loaded(&[absent, ntdll, kernel32]), Some("ntdll.dll"));
        assert_eq!(first_loaded(&[kernel32, ntdll]), Some("kernel32.dll"));
    }

    #[test]
    fn compat_layers_of_executable() {
        let path = r"C:\neopatch-test\game.exe";
        let wide = w!(r"C:\neopatch-test\game.exe");
        let layers: Vec<_> = "~ HIGHDPIAWARE\0".encode_utf16().collect();
        let bytes = u32::try_from(layers.len() * 2).unwrap();
        assert_eq!(
            unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, LAYERS, wide, REG_SZ, layers.as_ptr().cast(), bytes) },
            0
        );
        let read: Vec<_> = compat_layers(Path::new(path)).collect();
        let other = compat_layers(Path::new(r"C:\neopatch-test\other.exe")).count();
        assert_eq!(unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, LAYERS, wide) }, 0);
        assert_eq!(read, [("user", "~ HIGHDPIAWARE".to_owned())]);
        assert_eq!(other, 0);
    }
}
