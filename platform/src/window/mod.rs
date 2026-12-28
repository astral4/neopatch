//! Creation of the game's main window.
//!
//! Patch sites make the game create its window through a hook here, which replaces the window's frame, size, and position
//! with those of the display plan (see [`crate::screen::plan`]). The hook goes through the game's import slot, so tools that hook the slot
//! (e.g. thcrap, which sets a translated title) still see the call. After creation, only [`switch`] reshapes the window.
//!
//! Windows not shaped by the hook are left as the game made them.

pub(crate) mod switch;
mod title;

use switch::install;
use title::{set as set_title, title_from_ansi, title_from_wide};

use crate::hooks::call_site::CallSiteHook;
use crate::screen::style::FRAME_BITS;
use crate::screen::{Plan, PlannedShape, Styles, plan, window_dpi, window_ex_style, window_rect, window_style};
use crate::session::session;
use crate::system::{wine_display_driver, wine_version};
use crate::untrusted::is_string;
use neopatch_policy::display::Rect;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicPtr, Ordering};
use tracing::{info, warn};
use windows_sys::Win32::Foundation::{HMODULE, HWND};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExA, CreateWindowExW, HMENU, WS_EX_TOPMOST, WS_MAXIMIZE, WS_VISIBLE,
};

/// The game's main window. This is the window seen by the creation hook,
/// or else the first one that a planned device was created on. Null if there is none yet.
// This is atomic because the console control thread also reads it.
static MAIN_HWND: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

type CreateWindowExFn<C> = unsafe extern "system" fn(
    u32,
    *const C,
    *const C,
    u32,
    i32,
    i32,
    i32,
    i32,
    HWND,
    HMENU,
    HMODULE,
    *const c_void,
) -> HWND;

pub(crate) static CREATE_WINDOW_EX_A: CallSiteHook<CreateWindowExFn<u8>> =
    CallSiteHook::new("CreateWindowExA", CreateWindowExA, hook_create_window_ex_a);

pub(crate) static CREATE_WINDOW_EX_W: CallSiteHook<CreateWindowExFn<u16>> =
    CallSiteHook::new("CreateWindowExW", CreateWindowExW, hook_create_window_ex_w);

/// The game's main window. Returns `None` if it does not exist yet.
pub(crate) fn main_hwnd() -> Option<HWND> {
    let hwnd = MAIN_HWND.load(Ordering::Relaxed);
    (!hwnd.is_null()).then_some(hwnd)
}

/// Makes `hwnd` the main window if there is none yet.
pub(crate) fn adopt_main(hwnd: HWND) {
    _ = MAIN_HWND.compare_exchange(null_mut(), hwnd, Ordering::Relaxed, Ordering::Relaxed);
}

/// The positional and style arguments of a `CreateWindowEx*` call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CreationArgs {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    style: u32,
    ex_style: u32,
}

/// The main window's creation arguments under `plan`. The plan overrides the requested style and geometry except in exclusive
/// fullscreen mode, where only the topmost band is added. The requested visibility is always kept. If the game creates its window hidden,
/// then its own `ShowWindow` call must be what shows the window so that the show and activation messages are sent.
fn prep_main_window(plan: &Plan, requested: CreationArgs) -> CreationArgs {
    let band = if plan.topmost { WS_EX_TOPMOST } else { 0 };
    let (styles, rect) = match plan.shape {
        PlannedShape::Window { frame, rect, .. } => (Styles::of(frame), rect),
        PlannedShape::Popup { rect, .. } => (Styles::BORDERLESS, rect),
        PlannedShape::GameOwned => return CreationArgs { ex_style: requested.ex_style | band, ..requested },
    };
    let (width, height) = rect.size().to_i32();
    CreationArgs {
        x: rect.x,
        y: rect.y,
        width,
        height,
        style: styles.style | (requested.style & WS_VISIBLE),
        ex_style: styles.ex_style | band,
    }
}

macro_rules! create_window_hook {
    ($name:ident, $char:ty, $class:expr, $real:ident, $title:path) => {
        /// The creation hook.
        ///
        /// # Safety
        ///
        /// This must only be called by the game in place of the real import, with the import's arguments.
        unsafe extern "system" fn $name(
            ex_style: u32,
            class_name: *const $char,
            window_name: *const $char,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: HWND,
            menu: HMENU,
            instance: HMODULE,
            param: *const c_void,
        ) -> HWND {
            // This guards against a descriptor that rewrites a call for another window, which is then left unchanged.
            let is_main = parent.is_null() && is_string(class_name, $class);
            let requested = CreationArgs { x, y, width, height, style, ex_style };
            let plan = is_main.then(|| plan(session()));
            let args = plan.map_or(requested, |p| prep_main_window(&p, requested));
            if is_main {
                info!(
                    kind = "create_window_call",
                    style = format_args!("{:#x}", requested.style),
                    ex_style = format_args!("{:#x}", requested.ex_style),
                    size = format_args!("{}x{}", requested.width, requested.height),
                );
            }
            let hwnd = unsafe {
                $real.forward()(
                    args.ex_style,
                    class_name,
                    window_name,
                    args.style,
                    args.x,
                    args.y,
                    args.width,
                    args.height,
                    parent,
                    menu,
                    instance,
                    param,
                )
            };
            if let Some(plan) = plan {
                finish_main_window(hwnd, plan.shape, args, || $title(hwnd, window_name));
            }
            hwnd
        }
    };
}

create_window_hook!(
    hook_create_window_ex_a,
    u8,
    b"BASE",
    CREATE_WINDOW_EX_A,
    title_from_ansi
);
create_window_hook!(
    hook_create_window_ex_w,
    u16,
    const { &[b'B' as u16, b'A' as u16, b'S' as u16, b'E' as u16] },
    CREATE_WINDOW_EX_W,
    title_from_wide
);

/// Records the main window, sets its title, logs the result, and hooks its procedure.
/// `args` are the arguments for `shape` that the window was created with.
fn finish_main_window(hwnd: HWND, shape: PlannedShape, args: CreationArgs, title: impl FnOnce() -> Vec<u16>) {
    if hwnd.is_null() {
        warn!(kind = "main_window_create_failed");
        return;
    }
    MAIN_HWND.store(hwnd, Ordering::Relaxed);
    unsafe { set_title(hwnd, title()) };
    let (style, ex_style) = (window_style(hwnd), window_ex_style(hwnd));
    let rect = window_rect(hwnd);
    info!(
        kind = "main_window_created",
        hwnd = format_args!("{hwnd:p}"),
        style = format_args!("{style:#x}"),
        ex_style = format_args!("{ex_style:#x}"),
        rect = rect.map(display),
        dpi = window_dpi(hwnd),
    );
    if wine_version().is_some() {
        info!(
            kind = "wine_display_driver",
            driver = wine_display_driver().unwrap_or("none"),
        );
    }
    // The plan may have been overridden by a tool that hooks the import slot or by the system clamping an oversized window.
    // A window maximized at creation (e.g. by a shortcut that runs maximized) is not counted because it will switch to
    // the borderless shape. A size that cannot be read is also not counted.
    let size = rect.map(Rect::size);
    let same = style & FRAME_BITS == args.style & FRAME_BITS
        && ex_style & WS_EX_TOPMOST == args.ex_style & WS_EX_TOPMOST
        && (size.is_none_or(|size| size.to_i32() == (args.width, args.height)) || style & WS_MAXIMIZE != 0);
    if !same {
        warn!(
            kind = "window_plan_overridden",
            style_planned = format_args!("{:#x}", args.style),
            style_now = format_args!("{style:#x}"),
            ex_style_planned = format_args!("{:#x}", args.ex_style),
            ex_style_now = format_args!("{ex_style:#x}"),
            size_planned = format_args!("{}x{}", args.width, args.height),
            size_now = size.map(display),
        );
    }
    // This comes last because it may resize the window to keep its client size if the frame's DPI differs from the plan's.
    install(hwnd, shape);
}

#[cfg(test)]
mod tests {
    use super::{
        CREATE_WINDOW_EX_W, CreateWindowExFn, CreationArgs, Plan, adopt_main, hook_create_window_ex_w, main_hwnd,
        prep_main_window,
    };
    use crate::fnptr::{fn_ptr_to_raw, raw_to_fn_ptr};
    use crate::hooks::iat::rebind_slot;
    use crate::hooks::pass::Pass;
    use crate::modules::{host_import_slot, host_module};
    use crate::screen::PlannedShape;
    use crate::screen::style::{BORDERLESS, FRAMED};
    use crate::test_support::DPI;
    use neopatch_policy::config::Frame;
    use neopatch_policy::display::Rect;
    use std::ffi::c_void;
    use std::ptr::{null, null_mut, without_provenance_mut};
    use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
    use windows_sys::Win32::Foundation::{HMODULE, HWND};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, HMENU, HWND_MESSAGE, WS_EX_APPWINDOW, WS_EX_TOPMOST, WS_MAXIMIZEBOX, WS_MINIMIZEBOX,
        WS_OVERLAPPEDWINDOW, WS_POPUP, WS_SYSMENU, WS_THICKFRAME, WS_VISIBLE,
    };
    use windows_sys::w;

    const REQ: CreationArgs = CreationArgs {
        x: 10,
        y: 20,
        width: 646,
        height: 505,
        style: 0x00CF_0000,
        ex_style: 0,
    };

    const POPUP: PlannedShape = {
        let rect = Rect { x: 1920, y: 0, w: 2560, h: 1440 };
        PlannedShape::Popup { rect, window: rect, sized_dpi: DPI }
    };

    #[test]
    fn main_window_adoption() {
        let first = without_provenance_mut(0x1000);
        let second = without_provenance_mut(0x2000);
        assert_eq!(main_hwnd(), None);
        adopt_main(first);
        adopt_main(second);
        assert_eq!(main_hwnd(), Some(first));
    }

    #[test]
    fn framed_plan() {
        let p = Plan {
            shape: PlannedShape::Window {
                frame: Frame::Framed,
                rect: Rect { x: -1900, y: 40, w: 1286, h: 991 },
                sized_dpi: DPI,
            },
            topmost: false,
        };
        let a = prep_main_window(&p, REQ);
        assert_eq!((a.x, a.y, a.width, a.height), (-1900, 40, 1286, 991));
        assert_eq!(a.style, FRAMED);
    }

    #[test]
    fn frameless_plan() {
        let p = Plan {
            shape: PlannedShape::Window {
                frame: Frame::Frameless,
                rect: Rect { x: 320, y: 60, w: 1280, h: 960 },
                sized_dpi: DPI,
            },
            topmost: false,
        };
        let a = prep_main_window(&p, REQ);
        assert_eq!((a.x, a.y, a.width, a.height), (320, 60, 1280, 960));
        assert_eq!(
            a.style,
            WS_POPUP | WS_SYSMENU | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX
        );
        assert_eq!(a.ex_style, WS_EX_APPWINDOW);
    }

    #[test]
    fn popup_plan() {
        let p = Plan { shape: POPUP, topmost: true };
        let a = prep_main_window(&p, REQ);
        assert_eq!((a.x, a.y, a.width, a.height), (1920, 0, 2560, 1440));
        assert_eq!(a.style, BORDERLESS);
        assert_eq!(a.ex_style, WS_EX_APPWINDOW | WS_EX_TOPMOST);
    }

    #[test]
    fn requested_visibility() {
        let p = Plan { shape: POPUP, topmost: false };
        let shown = prep_main_window(&p, CreationArgs { style: WS_OVERLAPPEDWINDOW | WS_VISIBLE, ..REQ });
        assert_eq!(shown.style, BORDERLESS | WS_VISIBLE);
        let hidden = prep_main_window(&p, REQ);
        assert_eq!(hidden.style, BORDERLESS);
    }

    #[test]
    fn framed_plan_with_popup_request() {
        let p = Plan {
            shape: PlannedShape::Window {
                frame: Frame::Framed,
                rect: Rect { x: 637, y: 284, w: 646, h: 511 },
                sized_dpi: DPI,
            },
            topmost: true,
        };
        let req = CreationArgs { style: WS_POPUP, ..REQ };
        let a = prep_main_window(&p, req);
        assert_eq!(a.style, FRAMED);
        assert_eq!(a.ex_style, WS_EX_TOPMOST);
        assert_eq!((a.x, a.y), (637, 284));
    }

    #[test]
    fn fullscreen_plan() {
        let req = CreationArgs { style: WS_POPUP, ..REQ };
        let owned = Plan { shape: PlannedShape::GameOwned, topmost: false };
        assert_eq!(prep_main_window(&owned, req), req);

        let topmost = Plan { topmost: true, ..owned };
        let a = prep_main_window(&topmost, req);
        assert_eq!(a.ex_style, WS_EX_TOPMOST);
        assert_eq!(CreationArgs { ex_style: req.ex_style, ..a }, req);
    }

    static TOOL_CALLS: AtomicU32 = AtomicU32::new(0);
    /// The slot's value before the fake tool's hook was installed.
    static TOOL_PREV: AtomicPtr<()> = AtomicPtr::new(null_mut());

    /// A tool's hook that calls the slot's previous value.
    unsafe extern "system" fn chaining_tool(
        ex_style: u32,
        class_name: *const u16,
        window_name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        parent: HWND,
        menu: HMENU,
        instance: HMODULE,
        param: *const c_void,
    ) -> HWND {
        TOOL_CALLS.fetch_add(1, Ordering::Relaxed);
        let prev: CreateWindowExFn<u16> = unsafe { raw_to_fn_ptr(TOOL_PREV.load(Ordering::Relaxed)) }.unwrap();
        unsafe {
            prev(
                ex_style,
                class_name,
                window_name,
                style,
                x,
                y,
                width,
                height,
                parent,
                menu,
                instance,
                param,
            )
        }
    }

    #[test]
    fn tool_in_import_slot() {
        CREATE_WINDOW_EX_W.watched.watch(&unsafe { Pass::in_dll_main() });
        let slot = host_import_slot("CreateWindowExW").unwrap();
        let found = slot.held();
        assert_ne!(
            found,
            fn_ptr_to_raw(hook_create_window_ex_w),
            "the hook is not in the slot, so a tool cannot chain back into it"
        );

        TOOL_PREV.store(found, Ordering::Relaxed);
        unsafe { rebind_slot(slot, fn_ptr_to_raw(chaining_tool)) };
        // The window is message-only because a top-level one cannot be created without a display.
        let class = w!("STATIC");
        let hwnd = unsafe {
            hook_create_window_ex_w(
                0,
                class,
                class,
                0,
                0,
                0,
                10,
                10,
                HWND_MESSAGE,
                null_mut(),
                host_module(),
                null(),
            )
        };
        unsafe { rebind_slot(slot, TOOL_PREV.load(Ordering::Relaxed)) };
        assert!(!hwnd.is_null());
        assert_eq!(TOOL_CALLS.load(Ordering::Relaxed), 1);
        unsafe { DestroyWindow(hwnd) };
    }
}
