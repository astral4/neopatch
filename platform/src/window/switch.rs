//! Logic and state management for switching between game window shapes.
//!
//! The window has one of three shapes (see [`Shape`]):
//!
//! - The "window shape" is the framed or frameless window described by `[window]`.
//! - The "borderless shape" is a popup covering a monitor.
//! - The "exclusive shape" is the game's own window in exclusive fullscreen mode. It is never switched.
//!
//! The "chord" (Alt+Enter) switches between the first two. Maximizing the window shape in any way also switches it to the borderless shape.
//! A session that starts in borderless mode acts as if it had just switched from the window planned by [`crate::screen::plan`].
//! After [`install`] sets the first shape, only [`state::change`] changes it, so a change never begins within another.
//!
//! [`install`] also hooks the window's procedure. The hook is the only code in neopatch that reads the window's messages.
//!
//! The game is not told about switches. For each present that is shown, a device first has the popup cover its monitor again
//! if the monitor changed (see [`follow_monitor`]), then resizes its swap chain to the window's client size.

use crate::clock::{Millis, now};
use crate::fnptr::{exposed_addr, raw_to_fn_ptr};
use crate::screen::style::{FRAME_BITS, FRAMED, FRAMELESS};
use crate::screen::{
    Dpi, PlannedShape, Styles, client_size, frame_extent, moved_onscreen, sizing_border, to_rect, window_dpi,
    window_ex_style, window_monitor_rect, window_rect, window_style,
};
use crate::session::session;
use crate::size_u32;
use crate::thread::MainToken;
use neopatch_policy::config::Frame;
use neopatch_policy::display::{Grip, Rect};
use std::cmp::max;
use std::num::NonZero;
use std::ptr::{null, null_mut, with_exposed_provenance, with_exposed_provenance_mut};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU32, Ordering};
use tracing::{info, warn};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_MENU, VK_RETURN};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallWindowProcA, CallWindowProcW, DefWindowProcW, DispatchMessageW, GUI_INMOVESIZE, GUITHREADINFO, GWL_EXSTYLE,
    GWL_STYLE, GWL_WNDPROC, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo, GetWindowPlacement, HTBOTTOM,
    HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, IsIconic,
    IsWindow, IsWindowUnicode, IsWindowVisible, IsZoomed, MINMAXINFO, MSG, MsgWaitForMultipleObjects, PM_NOREMOVE,
    PM_REMOVE, PeekMessageW, PostMessageW, PostQuitMessage, QS_KEY, RegisterWindowMessageW, SC_KEYMENU, SIZE_MAXIMIZED,
    SIZE_RESTORED, SW_HIDE, SWP_FRAMECHANGED, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SendMessageW, SetCursor, SetWindowLongA, SetWindowLongW, SetWindowPlacement, SetWindowPos,
    WINDOWPLACEMENT, WM_ACTIVATE, WM_DPICHANGED, WM_EXITSIZEMOVE, WM_GETDPISCALEDSIZE, WM_GETMINMAXINFO, WM_KEYFIRST,
    WM_KEYLAST, WM_MOUSEMOVE, WM_NCCALCSIZE, WM_NCHITTEST, WM_QUIT, WM_SETCURSOR, WM_SIZE, WM_SYSCOMMAND,
    WM_SYSKEYDOWN, WS_EX_APPWINDOW, WS_MAXIMIZE, WS_MINIMIZE, WS_VISIBLE, WindowFromPoint,
};

type WndProc = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

/// The shape of the hooked window.
#[derive(Clone, Copy)]
enum Shape {
    /// The window described by `[window]`. `sized_dpi` is the DPI that its outer rectangle is sized for.
    /// The frame may be drawn at another DPI if a DPI change was ignored (e.g. while the window was minimized).
    /// `stays_maximized` indicates whether the window was maximized during its switch to this shape and has not been restored since.
    /// Such a window is not switched for being maximized. Otherwise, the chord couldn't take it out of the borderless shape.
    Window { sized_dpi: Dpi, stays_maximized: bool },
    /// The popup covering a monitor, with the way back to the window shape.
    /// `over` is the monitor rectangle that the popup was last asked to cover (see [`follow_monitor`]).
    Borderless { back: Back, over: Rect },
    /// The game's own window in exclusive fullscreen mode.
    Exclusive,
}

impl Shape {
    const fn label(self) -> &'static str {
        match self {
            Self::Window { .. } => "window",
            Self::Borderless { .. } => "borderless",
            Self::Exclusive => "exclusive",
        }
    }
}

/// The way back from the borderless shape to the window shape.
#[derive(Clone, Copy)]
struct Back {
    /// The window's previous placement, or where its plan puts it if it never had the window shape.
    place: Place,
    /// The DPI that the place is sized for.
    sized_dpi: Dpi,
}

/// The place of a window in the window shape or the borderless shape.
#[derive(Clone, Copy)]
enum Place {
    /// An outer rectangle in screen coordinates.
    Rect(Rect),
    /// A placement whose normal rectangle is the place. It has its own coordinate system which is only converted by the system.
    Placement(WINDOWPLACEMENT),
}

/// The window's procedure before it was hooked.
#[derive(Clone, Copy)]
struct Previous {
    /// The value returned by `SetWindowLong`, which is either the procedure's address or a handle to it.
    /// Only `CallWindowProc` may call this.
    procedure: WndProc,
    /// Whether the window is Unicode and uses the wide functions.
    wide: bool,
}

impl Previous {
    /// Passes a message to the procedure.
    unsafe fn call(self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let call = if self.wide { CallWindowProcW } else { CallWindowProcA };
        unsafe { call(Some(self.procedure), hwnd, msg, wparam, lparam) }
    }
}

/// The state of the hooked window.
mod state {
    use super::{Previous, Shape};
    use std::cell::Cell;
    use windows_sys::Win32::Foundation::HWND;

    #[derive(Clone, Copy)]
    pub(super) struct Hooked {
        hwnd: HWND,
        pub(super) previous: Previous,
        /// `None` within a [`change`]. The hook ignores further chords and DPI changes in the meantime.
        pub(super) shape: Option<Shape>,
    }

    /// `None` until a window is hooked.
    #[thread_local]
    static HOOKED: Cell<Option<Hooked>> = Cell::new(None);

    /// Gets the current state. Returns `None` if no window is hooked.
    pub(super) fn get() -> Option<Hooked> {
        HOOKED.get()
    }

    /// Sets the state for a newly hooked window.
    pub(super) fn set(hwnd: HWND, previous: Previous, shape: Shape) {
        HOOKED.set(Some(Hooked { hwnd, previous, shape: Some(shape) }));
    }

    /// Changes the window's shape. `edit` gets the window and its shape, which it may leave as is.
    /// The state has no shape while `edit` runs, so `edit` may re-enter the hook.
    ///
    /// This does nothing if no window is hooked or if the window is already changing.
    pub(super) fn change(edit: impl FnOnce(HWND, &mut Shape)) {
        let Some(hooked @ Hooked { hwnd, shape: Some(mut shape), .. }) = get() else {
            return;
        };
        HOOKED.set(Some(Hooked { shape: None, ..hooked }));
        edit(hwnd, &mut shape);
        // If another window was hooked in the meantime, then the state is that window's and has a shape.
        if let Some(Hooked { shape: None, .. }) = get() {
            HOOKED.set(Some(Hooked { shape: Some(shape), ..hooked }));
        }
    }
}

/// The `lParam` bit of a key message for whether Alt was held.
const ALT_DOWN: LPARAM = 1 << 29;
/// The `lParam` bit of a key message for whether the key was already down (i.e. the message is a repeat).
const WAS_DOWN: LPARAM = 1 << 30;

/// Calls `SetWindowPos` with `flags` without changing the window's position, size, or z-order.
pub(crate) fn in_place(hwnd: HWND, flags: u32) {
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | flags;
    unsafe { SetWindowPos(hwnd, null_mut(), 0, 0, 0, 0, flags) };
}

/// Calls `SetWindowPos` with `flags` to move and resize the window to `rect` without activating it or changing its z-order.
fn place_at(hwnd: HWND, rect: Rect, flags: u32) {
    let (w, h) = rect.size().to_i32();
    let flags = SWP_NOZORDER | SWP_NOACTIVATE | flags;
    unsafe { SetWindowPos(hwnd, null_mut(), rect.x, rect.y, w, h, flags) };
}

/// The message that the hook posts to its window for work that must wait until the current message is done.
/// Its `wParam` is the request ([`SWITCH_IF_MAXIMIZED`] or [`ASK_FOR_CURSOR`]). Returns `None` if the system cannot register the message.
fn own_message() -> Option<NonZero<u32>> {
    static MESSAGE: LazyLock<Option<NonZero<u32>>> =
        LazyLock::new(|| NonZero::new(unsafe { RegisterWindowMessageW(windows_sys::w!("neopatch.switch")) }));
    *MESSAGE
}

/// Requests a call to [`switch_if_maximized`], which decides whether the window switches.
const SWITCH_IF_MAXIMIZED: WPARAM = 0;
/// Requests a call to [`ask_for_cursor`]. This is posted when the window's activation or shape changes.
// The call must wait because, under Wine, a window that loses the foreground to another window of its thread
// is told so while it is still in the foreground.
const ASK_FOR_CURSOR: WPARAM = 1;

/// Posts [`own_message`] with `request` to the window.
fn post_request(hwnd: HWND, request: WPARAM) {
    if let Some(message) = own_message() {
        unsafe { PostMessageW(hwnd, message.get(), request, 0) };
    }
}

/// Handles a request posted by [`post_request`].
fn handle_request(hwnd: HWND, request: WPARAM) {
    match request {
        SWITCH_IF_MAXIMIZED => switch_if_maximized(),
        ASK_FOR_CURSOR => ask_for_cursor(hwnd),
        _ => {}
    }
}

/// The address of `procedure` as taken by `SetWindowLong`.
#[expect(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
fn as_long(procedure: WndProc) -> i32 {
    // This is fine because pointers are 32-bit.
    exposed_addr(procedure) as i32
}

/// Hooks the procedure of the main window, which was just created in the shape `planned`.
///
/// This must be called on the window's thread, where the state is kept, and before the game uses the window.
/// Direct3D also hooks the window of a fullscreen device and removes its hook with the device, so this hook must be installed first.
///
/// Only one window is hooked at a time. A game that restarts (e.g. after an option changed) destroys its window before creating a new one.
/// If the hook cannot be installed, then the state is left unchanged.
pub(crate) fn install(hwnd: HWND, planned: PlannedShape) {
    let shape = match planned {
        // The plan measured the frame on the monitor at the window's position, but the system uses the monitor
        // that the window overlaps most. The frame's DPI differs if these monitors have different scales.
        PlannedShape::Window { sized_dpi, .. } => Shape::Window {
            sized_dpi: fit_frame(hwnd, sized_dpi, window_dpi(hwnd), None),
            stays_maximized: false,
        },
        PlannedShape::Popup { rect, window, sized_dpi } => Shape::Borderless {
            back: Back { place: Place::Rect(window), sized_dpi },
            over: rect,
        },
        PlannedShape::GameOwned => Shape::Exclusive,
    };
    let wide = unsafe { IsWindowUnicode(hwnd) } != 0;
    let set_long = if wide { SetWindowLongW } else { SetWindowLongA };
    let previous = unsafe { set_long(hwnd, GWL_WNDPROC, as_long(hook)) }.cast_unsigned() as usize;
    // SAFETY: `SetWindowLong` returned this value, which is 0 or stands for a window procedure. It is only called by `CallWindowProc`.
    let Some(procedure) = (unsafe { raw_to_fn_ptr(with_exposed_provenance_mut(previous)) }) else {
        // Without the hook, the game receives the keyboard's request for the window's menu
        // and the messages for changing its own display mode. The window is never switched to the other shape.
        warn!(kind = "window_hook_failed", shape = shape.label());
        return;
    };
    state::set(hwnd, Previous { procedure, wide }, shape);
    // A frameless window was created without the hook, so its sizing frame still takes up space. This recomputes the frame.
    if frameless(hwnd) {
        in_place(hwnd, SWP_FRAMECHANGED | SWP_NOACTIVATE);
    }
    // A shortcut that runs maximized maximizes the window at creation.
    let maximized = unsafe { IsZoomed(hwnd) } != 0;
    if maximized {
        post_request(hwnd, SWITCH_IF_MAXIMIZED);
    }
    info!(kind = "window_hooked", shape = shape.label(), wide, maximized);
}

/// Whether the calling thread is in the system's loop for moving or resizing a window by its frame.
fn moving_or_sizing() -> bool {
    let mut info = GUITHREADINFO {
        cbSize: size_u32::<GUITHREADINFO>(),
        ..GUITHREADINFO::default()
    };
    let answered = unsafe { GetGUIThreadInfo(GetCurrentThreadId(), &raw mut info) } != 0;
    answered && info.flags & GUI_INMOVESIZE != 0
}

/// The low word of a message parameter.
#[expect(clippy::cast_possible_truncation)]
const fn low_word(bits: usize) -> u16 {
    bits as u16
}

/// The screen coordinates of a point in the `lParam` of a `WM_NCHITTEST`.
fn point_of(lparam: LPARAM) -> (i32, i32) {
    let words = lparam.cast_unsigned();
    let coordinate = |bits| low_word(bits).cast_signed().into();
    (coordinate(words), coordinate(words >> 16))
}

/// The `lParam` of a `WM_NCHITTEST` for the screen point (`x`, `y`). This is the inverse of [`point_of`].
#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn lparam_of(x: i32, y: i32) -> LPARAM {
    (usize::from(x as u16) | (usize::from(y as u16) << 16)).cast_signed()
}

/// The hit test result for a frameless window while Alt is held. The picture acts as the sizing border near the window's edges
/// and as the caption elsewhere. Returns `None` if the point is outside the window or the window's rectangle or DPI cannot be read.
fn frameless_hit(hwnd: HWND, lparam: LPARAM) -> Option<LRESULT> {
    let rect = window_rect(hwnd)?;
    let (x, y) = point_of(lparam);
    let border = sizing_border(window_dpi(hwnd)?);
    let hit = match border.grip(rect, x, y)? {
        Grip::Move => HTCAPTION,
        Grip::Left => HTLEFT,
        Grip::Right => HTRIGHT,
        Grip::Top => HTTOP,
        Grip::TopLeft => HTTOPLEFT,
        Grip::TopRight => HTTOPRIGHT,
        Grip::Bottom => HTBOTTOM,
        Grip::BottomLeft => HTBOTTOMLEFT,
        Grip::BottomRight => HTBOTTOMRIGHT,
    };
    LRESULT::try_from(hit).ok()
}

/// Whether the window is frameless and not minimized.
fn frameless(hwnd: HWND) -> bool {
    // This checks the window's styles instead of its shape because the system also sends the message in the middle of a switch.
    // Using styles is also correct if another tool gave the window a different frame than the configured one.
    //
    // A minimized window must have an empty client area, which the default procedure ensures.
    // Otherwise, the swap chain would be reset to the size of the minimized window.
    window_style(hwnd) & (FRAME_BITS | WS_MINIMIZE) == FRAMELESS
}

/// The hit test in the low word of a `WM_SETCURSOR`'s `lParam` or a `WM_NCHITTEST`'s result.
fn hit_of(lparam: LPARAM) -> u32 {
    low_word(lparam.cast_unsigned()).into()
}

/// The `lParam` of a `WM_SETCURSOR` for a pointer move with the hit test `hit`. This is the inverse of [`hit_of`].
const fn moved_over(hit: u32) -> LPARAM {
    ((hit | (WM_MOUSEMOVE << 16)) as usize).cast_signed()
}

/// The pointer's position. Returns `None` if the pointer is not over the window or if another window is in front of it there.
fn pointer_over(hwnd: HWND) -> Option<POINT> {
    let mut at = POINT::default();
    unsafe { GetCursorPos(&raw mut at) != 0 && WindowFromPoint(at) == hwnd }.then_some(at)
}

/// Updates the cursor if the pointer is over the window by sending the same messages as a pointer move.
/// Other tools that hook the window can thus respond as usual.
///
/// This is needed when the window's activation or shape changes without the pointer moving.
/// Under Wine, the old cursor would otherwise remain until the pointer moves.
///
/// Under Wine, this has no effect if the window was moved from under a resting pointer by the keyboard before the switch,
/// since Wine only updates which window the pointer is over on mouse messages.
fn ask_for_cursor(hwnd: HWND) {
    let Some(at) = pointer_over(hwnd) else {
        return;
    };
    let hit = hit_of(unsafe { SendMessageW(hwnd, WM_NCHITTEST, 0, lparam_of(at.x, at.y)) });
    unsafe { SendMessageW(hwnd, WM_SETCURSOR, hwnd.addr(), moved_over(hit)) };
}

/// Whether a `WM_SYSCOMMAND` is the keyboard's request for the window menu.
/// The default procedure sends it when Alt or F10 is pressed on its own and when a character is typed with Alt.
const fn asks_for_menu(wparam: WPARAM) -> bool {
    wparam & 0xfff0 == SC_KEYMENU as usize
}

/// Where a message goes after the hook.
enum Route {
    /// Nowhere. The hook answers it with this result.
    Answer(LRESULT),
    /// To the default procedure. The game does not receive it.
    SkipGame,
    /// To the previous procedure, as without the hook.
    PassOn,
}

/// The window's procedure while hooked.
///
/// # Safety
///
/// This must only be called by the system as the procedure of the window hooked by [`install`].
unsafe extern "system" fn hook(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let Some(hooked) = state::get() else {
        // `install` sets this thread's state as soon as it hooks the window, so this should be unreachable.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    match unsafe { handle(hooked, hwnd, msg, wparam, lparam) } {
        Route::Answer(result) => result,
        Route::SkipGame => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        Route::PassOn => unsafe { hooked.previous.call(hwnd, msg, wparam, lparam) },
    }
}

/// Handles a message to the window. Returns where it goes next.
///
/// # Safety
///
/// The arguments must be those of a message sent by the system to the hooked window.
unsafe fn handle(hooked: state::Hooked, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Route {
    if own_message().is_some_and(|own| msg == own.get()) {
        handle_request(hwnd, wparam);
        return Route::Answer(0);
    }
    match (msg, hooked.shape) {
        // This message makes the game menu's loop block the thread, freezing the game. th11–th20 ignore the message, but th06–th10 do not.
        // This also matters under Wine in exclusive fullscreen mode, where a fullscreen device's window has a system menu.
        (WM_SYSCOMMAND, _) if asks_for_menu(wparam) => Route::Answer(0),
        // The sizing frame of a frameless window should not take up any space. The frameless style has a sizing frame
        // because Windows requires one for resizing a window through hit tests (though Wine doesn't).
        (WM_NCCALCSIZE, _) if frameless(hwnd) => Route::Answer(0),
        // This message makes th14–th20 change their display mode, restyle their window, and save the new mode in their configuration file.
        (WM_SYSKEYDOWN, _) if wparam == VK_RETURN as usize => {
            if lparam & (ALT_DOWN | WAS_DOWN) == ALT_DOWN {
                chord();
            }
            Route::SkipGame
        }
        // This message makes th11–th20 change their display mode, restyle their window, and save the new mode in their configuration file.
        // The system also sends it when it resizes a window that is already maximized (e.g. because the taskbar changed).
        (WM_SIZE, _) if wparam == SIZE_MAXIMIZED as usize => {
            post_request(hwnd, SWITCH_IF_MAXIMIZED);
            Route::SkipGame
        }
        (WM_SIZE, Some(Shape::Window { sized_dpi, stays_maximized: true })) if wparam == SIZE_RESTORED as usize => {
            state::change(|_, shape| *shape = Shape::Window { sized_dpi, stays_maximized: false });
            Route::PassOn
        }
        // A window may be maximized by another program while it is being moved or resized.
        (WM_EXITSIZEMOVE, _) => {
            post_request(hwnd, SWITCH_IF_MAXIMIZED);
            Route::PassOn
        }
        (WM_NCHITTEST, _) if unsafe { GetKeyState(VK_MENU.into()) } < 0 && frameless(hwnd) => {
            frameless_hit(hwnd, lparam).map_or(Route::PassOn, Route::Answer)
        }
        (WM_GETMINMAXINFO, _) if frameless(hwnd) => {
            Route::Answer(unsafe { min_size(hooked.previous, hwnd, wparam, lparam) })
        }

        (WM_GETDPISCALEDSIZE, Some(Shape::Window { sized_dpi, .. })) => {
            unsafe { scaled_size(hwnd, sized_dpi, wparam, lparam) }.map_or(Route::PassOn, Route::Answer)
        }
        (WM_DPICHANGED, _) => {
            // SAFETY: The message's `lParam` is null or points to the rectangle suggested by the system.
            let suggested = unsafe { with_exposed_provenance::<RECT>(lparam.cast_unsigned()).as_ref() };
            dpi_changed(dpi_of(wparam), suggested.map(to_rect));
            Route::PassOn
        }

        (WM_ACTIVATE, Some(Shape::Window { .. } | Shape::Borderless { .. })) => {
            post_request(hwnd, ASK_FOR_CURSOR);
            Route::PassOn
        }
        // The games show the arrow everywhere because their windows have no sizing border without neopatch.
        (WM_SETCURSOR, Some(Shape::Window { .. })) if (HTLEFT..=HTBOTTOMRIGHT).contains(&hit_of(lparam)) => {
            Route::SkipGame
        }
        // The cursor is hidden as in the games' own fullscreen mode.
        // Also, thprac draws its own cursor into the picture if the window covers the desktop.
        (WM_SETCURSOR, Some(Shape::Borderless { .. }))
            if hit_of(lparam) == HTCLIENT && unsafe { GetForegroundWindow() } == hwnd =>
        {
            unsafe { SetCursor(null_mut()) };
            Route::Answer(1)
        }
        _ => Route::PassOn,
    }
}

/// Switches the window to the borderless shape if it has the window shape, is still maximized, and is not meant to stay that way.
/// If the window is being moved or resized, then nothing is done and `WM_EXITSIZEMOVE` requests this again.
fn switch_if_maximized() {
    state::change(|hwnd, shape| {
        if matches!(shape, Shape::Window { stays_maximized: false, .. })
            && unsafe { IsZoomed(hwnd) } != 0
            && !moving_or_sizing()
        {
            switch_shape(hwnd, shape, "maximize");
        }
    });
}

/// Handles the chord. This holds the thread until Enter is released, then switches the window.
/// The window is not switched if it is minimized or destroyed after the hold or if the thread was asked to quit.
/// If the window only left the foreground, then it is switched without being activated.
fn chord() {
    state::change(|hwnd, shape| {
        // While the window is being moved or resized by its frame, the system's loop for that would continue with the popup.
        // If a minimized window were switched, it would later be restored with its old position and size,
        // or not at all under a window manager. The default procedure restores it for the chord, but only after the hold.
        if !moving_or_sizing() && hold_until_released(hwnd) && unsafe { IsWindow(hwnd) != 0 && IsIconic(hwnd) == 0 } {
            switch_shape(hwnd, shape, "alt_enter");
        }
    });
}

/// Handles `WM_GETMINMAXINFO` for a frameless window. The minimum size is raised so that the window cannot be dragged too small
/// to be grabbed again. The system's own minimum for a window without a caption is too small to grab (6x6 under Wine).
///
/// # Safety
///
/// The arguments must be those of a `WM_GETMINMAXINFO` sent by the system.
unsafe fn min_size(previous: Previous, hwnd: HWND, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let answer = unsafe { previous.call(hwnd, WM_GETMINMAXINFO, wparam, lparam) };
    let info = with_exposed_provenance_mut::<MINMAXINFO>(lparam.cast_unsigned());
    // SAFETY: The message's `lParam` is null or points to the structure to fill in.
    if let Some(info) = unsafe { info.as_mut() }
        && let Some(dpi) = window_dpi(hwnd)
    {
        let (w, h) = sizing_border(dpi).min_window().to_i32();
        let min = &mut info.ptMinTrackSize;
        min.x = max(min.x, w);
        min.y = max(min.y, h);
    }
    answer
}

/// The DPI in the `wParam` of a `WM_GETDPISCALEDSIZE` or `WM_DPICHANGED`.
/// The latter message has one DPI per axis, but they are always equal.
fn dpi_of(wparam: WPARAM) -> Option<Dpi> {
    Dpi::new(low_word(wparam).into())
}

/// The outer rectangle that keeps a window's position and client size when its DPI changes from `from` to `to`.
/// Returns `None` if the DPIs are equal or if the window is minimized or maximized.
fn outer_at(hwnd: HWND, from: Dpi, to: Dpi) -> Option<Rect> {
    if from == to {
        return None;
    }
    let frame = match window_style(hwnd) & (FRAME_BITS | WS_MINIMIZE | WS_MAXIMIZE) {
        FRAMED => Frame::Framed,
        FRAMELESS => Frame::Frameless,
        _ => return None,
    };
    let outer = window_rect(hwnd)?;
    let (old, new) = (frame_extent(frame, from), frame_extent(frame, to));
    let side = |outer: u32, old, new| outer.checked_sub(old).map(|client| client + new);
    Some(Rect {
        w: side(outer.w, old.w, new.w)?,
        h: side(outer.h, old.h, new.h)?,
        ..outer
    })
}

/// The DPI last logged by [`scaled_size`]. Reset to 0 by [`fit_frame`].
static ASKED_FOR: AtomicU32 = AtomicU32::new(0);

/// Handles `WM_GETDPISCALEDSIZE`, which requests the window's size at another DPI. The system sends it before `WM_DPICHANGED`
/// if the window is dragged to another monitor. The response is the size that keeps the window's client size.
/// Returns `None` if there is nothing to change.
///
/// # Safety
///
/// The arguments must be those of a `WM_GETDPISCALEDSIZE` sent by the system.
unsafe fn scaled_size(hwnd: HWND, sized_dpi: Dpi, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    let dpi = dpi_of(wparam)?;
    let size = outer_at(hwnd, sized_dpi, dpi)?.size();
    // SAFETY: The message's `lParam` is null or points to the size to fill in.
    let answer = unsafe { with_exposed_provenance_mut::<SIZE>(lparam.cast_unsigned()).as_mut() }?;
    if ASKED_FOR.swap(dpi.get(), Ordering::Relaxed) != dpi.get() {
        info!(
            kind = "window_size_asked",
            dpi,
            window_dpi = window_dpi(hwnd),
            given = format_args!("{}x{}", answer.cx, answer.cy),
            answer = %size,
        );
    }
    (answer.cx, answer.cy) = size.to_i32();
    Some(1)
}

/// Handles `WM_DPICHANGED`, which says that the window's frame is now drawn at `dpi`.
/// `suggested` is the new rectangle suggested by the system. Only the window shape is resized.
fn dpi_changed(dpi: Option<Dpi>, suggested: Option<Rect>) {
    // This is done within `state::change` because resizing the window may cause another `WM_DPICHANGED`, which must be ignored.
    state::change(|hwnd, shape| {
        if let Shape::Window { sized_dpi, .. } = shape {
            *sized_dpi = fit_frame(hwnd, *sized_dpi, dpi, suggested);
        }
    });
}

/// Resizes a window to keep its client size when its DPI changes from `sized_dpi` to `dpi`.
/// Returns the DPI that its outer rectangle is now sized for, which is still `sized_dpi` if there was nothing to change.
/// An unknown `dpi` counts as unchanged. This must only be called while the window is changing or not hooked yet.
///
/// If the system asked for the new size first (see [`scaled_size`]), as it does when a window is dragged to another monitor,
/// then it `suggested` a rectangle of that size under the pointer, which is used as is.
/// Otherwise, the suggestion is the window scaled by the ratio of the DPIs, so the window is resized in place instead.
///
/// Without this, the client size changes and the picture may no longer be scaled by a whole factor. The system either keeps the outer size
/// or, since Windows 11 24H2, scales it if a dragged window did not answer the request.
fn fit_frame(hwnd: HWND, sized_dpi: Dpi, dpi: Option<Dpi>, suggested: Option<Rect>) -> Dpi {
    let dpi = dpi.unwrap_or(sized_dpi);
    let Some(resized) = outer_at(hwnd, sized_dpi, dpi) else {
        return sized_dpi;
    };
    let (rect_before, client_before) = (window_rect(hwnd), client_size(hwnd));
    let window_dpi = window_dpi(hwnd);
    let asked = suggested.filter(|suggested| suggested.size() == resized.size());
    // The system may not have recomputed the frame yet.
    place_at(hwnd, asked.unwrap_or(resized), SWP_FRAMECHANGED);
    ASKED_FOR.store(0, Ordering::Relaxed);
    info!(
        kind = "window_dpi_followed",
        from = sized_dpi,
        to = dpi,
        window_dpi,
        asked = asked.is_some(),
        suggested = suggested.map(display),
        rect_before = rect_before.map(display),
        client_before = client_before.map(display),
        rect = window_rect(hwnd).map(display),
        client = client_size(hwnd).map(display),
    );
    dpi
}

/// The exit code in the `wParam` of a `WM_QUIT`.
fn quit_code(wparam: WPARAM) -> i32 {
    u32::try_from(wparam).unwrap().cast_signed()
}

/// Blocks the window's thread until Enter is released or the window is no longer in the foreground.
/// Only key messages are dispatched in the meantime. Returns `false` if the thread was asked to quit.
///
/// The game reads the keyboard by itself, so without this, it would see the chord's Enter and confirm a menu selection.
fn hold_until_released(hwnd: HWND) -> bool {
    let mut msg = MSG::default();
    while unsafe { GetKeyState(VK_RETURN.into()) } < 0 {
        // Under Wine with a window manager, a thread only learns that its window left the foreground by peeking at its messages.
        // This must come before taking the key messages. Any peek marks all messages as seen, and the wait below only wakes
        // for new messages, so a key message arriving in between would be missed.
        unsafe { PeekMessageW(&raw mut msg, null_mut(), 0, 0, PM_NOREMOVE) };
        if unsafe { PeekMessageW(&raw mut msg, null_mut(), WM_KEYFIRST, WM_KEYLAST, PM_REMOVE) } != 0 {
            // `WM_QUIT` ignores the message filter. It is posted again for the game's loop.
            if msg.message == WM_QUIT {
                unsafe { PostQuitMessage(quit_code(msg.wParam)) };
                return false;
            }
            unsafe { DispatchMessageW(&raw const msg) };
        } else if unsafe { GetForegroundWindow() } == hwnd {
            // This waits for a key message. The timeout is for checking the foreground window again.
            unsafe { MsgWaitForMultipleObjects(0, null(), 0, 20, QS_KEY) };
        } else {
            // The thread may never receive the release once its window has left the foreground.
            break;
        }
    }
    true
}

/// Switches the window to the other shape. `shape` is left as it is if it is exclusive or if the switch failed.
/// `path` is the cause of the switch. This must only be called within [`state::change`] and while the window is not minimized.
fn switch_shape(hwnd: HWND, shape: &mut Shape, path: &'static str) {
    let began = now();
    *shape = match *shape {
        Shape::Exclusive => return,
        Shape::Window { sized_dpi, .. } => {
            let Some(borderless) = to_borderless(hwnd, sized_dpi) else {
                warn!(kind = "window_switch_failed", to = "borderless", path);
                return;
            };
            borderless
        }
        Shape::Borderless { back, .. } => to_window(hwnd, back),
    };
    post_request(hwnd, ASK_FOR_CURSOR);
    info!(
        kind = "window_switched",
        to = shape.label(),
        path,
        rect = window_rect(hwnd).map(display),
        ms = %Millis(now() - began),
    );
}

/// The window's current place. For a maximized window, this is its place before it was maximized.
fn way_back(hwnd: HWND) -> Option<Place> {
    // The placement is only used for a maximized window.
    // For a window snapped to part of the screen, the placement would be the rectangle from before the snap.
    if unsafe { IsZoomed(hwnd) } != 0 {
        let mut placement = WINDOWPLACEMENT {
            length: size_u32::<WINDOWPLACEMENT>(),
            ..WINDOWPLACEMENT::default()
        };
        return (unsafe { GetWindowPlacement(hwnd, &raw mut placement) } != 0).then_some(Place::Placement(placement));
    }
    window_rect(hwnd).map(Place::Rect)
}

/// Turns the window into a popup over its monitor. Returns the borderless shape.
/// Returns `None` and does nothing if the monitor or the window's place is unknown.
fn to_borderless(hwnd: HWND, sized_dpi: Dpi) -> Option<Shape> {
    let monitor = window_monitor_rect(hwnd)?;
    let place = way_back(hwnd)?;
    reshape(hwnd, Styles::BORDERLESS, &Place::Rect(monitor));
    Some(Shape::Borderless { back: Back { place, sized_dpi }, over: monitor })
}

/// Turns the popup back into the window. Returns the window shape.
fn to_window(hwnd: HWND, back: Back) -> Shape {
    // The place may now be outside every monitor. The system only corrects this for placements.
    let place = match back.place {
        Place::Rect(rect) => Place::Rect(moved_onscreen(rect)),
        placement @ Place::Placement(_) => placement,
    };
    reshape(hwnd, Styles::of(session().config.window.frame), &place);
    Shape::Window {
        sized_dpi: fit_frame(hwnd, back.sized_dpi, window_dpi(hwnd), None),
        stays_maximized: unsafe { IsZoomed(hwnd) } != 0,
    }
}

/// Changes the window's frame styles and place. The topmost band and the other style bits are unchanged.
///
/// The window is hidden during the change. Otherwise, under Wine, the window manager's frame would no longer match the window's rectangle.
/// The thread's messages are peeked at once before the window is shown again.
fn reshape(hwnd: HWND, styles: Styles, place: &Place) {
    let visible = unsafe { IsWindowVisible(hwnd) } != 0;
    let foreground = unsafe { GetForegroundWindow() } == hwnd;
    if visible {
        in_place(hwnd, SWP_NOACTIVATE | SWP_HIDEWINDOW);
    }
    let kept = window_style(hwnd) & !(FRAME_BITS | WS_MAXIMIZE | WS_MINIMIZE | WS_VISIBLE);
    let ex_kept = window_ex_style(hwnd) & !WS_EX_APPWINDOW;
    unsafe { SetWindowLongW(hwnd, GWL_STYLE, (kept | styles.style).cast_signed()) };
    unsafe { SetWindowLongW(hwnd, GWL_EXSTYLE, (ex_kept | styles.ex_style).cast_signed()) };
    match place {
        Place::Rect(rect) => place_at(hwnd, *rect, SWP_FRAMECHANGED),
        Place::Placement(placement) => {
            let hidden = WINDOWPLACEMENT {
                flags: 0,
                showCmd: SW_HIDE.cast_unsigned(),
                ..*placement
            };
            in_place(hwnd, SWP_FRAMECHANGED | SWP_NOACTIVATE);
            unsafe { SetWindowPlacement(hwnd, &raw const hidden) };
        }
    }
    let mut msg = MSG::default();
    unsafe { PeekMessageW(&raw mut msg, null_mut(), 0, 0, PM_NOREMOVE) };
    if visible {
        let activation = if foreground { 0 } else { SWP_NOACTIVATE };
        in_place(hwnd, SWP_SHOWWINDOW | activation);
    }
}

/// Puts the hooked popup over its monitor if the monitor's rectangle is not the one that the popup was last asked to cover.
/// This can be the case after the monitor changed size or the popup was moved to another monitor.
///
/// A device calls this for each frame that it shows because not every change sends the window a message. For example,
/// under Wine, a size change made outside the game sends none. Nothing is done on threads other than the window's.
///
/// Each rectangle is asked for once, even if the system already put the popup there. If the system refuses it,
/// or if anything later moves or resizes the popup on the same monitor (e.g. a window manager under Wine),
/// then the popup is left as is until its monitor changes.
pub(crate) fn follow_monitor(_tok: &mut MainToken) {
    state::change(|hwnd, shape| {
        // A minimized popup is skipped because the system keeps it off the screen and restores it to where it was.
        // The conditions only read, so no message reaches the hook during the change for a frame that changes nothing.
        if let Shape::Borderless { over, .. } = shape
            && unsafe { IsIconic(hwnd) } == 0
            && let Some(monitor) = window_monitor_rect(hwnd)
            && monitor != *over
        {
            *over = monitor;
            let previous = window_rect(hwnd);
            place_at(hwnd, monitor, 0);
            info!(
                kind = "window_monitor_followed",
                previous = previous.map(display),
                monitor = %monitor,
                rect = window_rect(hwnd).map(display),
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::state;
    use super::{
        ALT_DOWN, ASK_FOR_CURSOR, Back, Place, Previous, SWITCH_IF_MAXIMIZED, Shape, WAS_DOWN, WndProc, follow_monitor,
        hook, install, lparam_of, moved_over, own_message, place_at, point_of, sizing_border,
    };
    use crate::screen::style::{BORDERLESS, FRAME_BITS, FRAMED, FRAMELESS};
    use crate::screen::{
        Dpi, PlannedShape, Styles, client_size, framed_extent, monitor_info, window_dpi, window_monitor, window_rect,
        window_style,
    };
    use crate::session::settle;
    use crate::size_u32;
    use crate::test_support::{DPI, claim_screen, create_window, register_class};
    use crate::thread::MainToken;
    use neopatch_policy::config::{Config, Frame, Resolution};
    use neopatch_policy::display::{Rect, Size};
    use std::process::id as process_id;
    use std::ptr::{null, null_mut, with_exposed_provenance_mut, without_provenance_mut};
    use std::sync::Once;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::thread::{sleep, spawn};
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{GENERIC_ALL, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
    use windows_sys::Win32::System::StationsAndDesktops::{
        CreateDesktopW, GetThreadDesktop, SetThreadDesktop, SwitchDesktop,
    };
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, SetKeyboardState,
        VK_ESCAPE, VK_F10, VK_MENU, VK_RETURN,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursor, GetForegroundWindow, HTBOTTOMRIGHT, HTCAPTION,
        HTCLIENT, HTLEFT, IDC_ARROW, IsIconic, IsZoomed, LoadCursorW, MSG, PM_REMOVE, PeekMessageW, PostMessageW,
        PostQuitMessage, SC_KEYMENU, SC_MAXIMIZE, SC_MINIMIZE, SC_MOVE, SIZE_MAXIMIZED, SIZE_RESTORED, SW_MAXIMIZE,
        SW_MINIMIZE, SW_RESTORE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SendMessageW, SetCursor, SetCursorPos,
        SetForegroundWindow, ShowWindow, TranslateMessage, WINDOWPOS, WM_ACTIVATE, WM_ACTIVATEAPP, WM_DPICHANGED,
        WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_GETDPISCALEDSIZE, WM_GETMINMAXINFO, WM_KEYDOWN, WM_MOUSEMOVE,
        WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_QUIT, WM_SETCURSOR, WM_SIZE, WM_SYSCOMMAND, WM_SYSKEYDOWN,
        WM_WINDOWPOSCHANGED, WM_WINDOWPOSCHANGING, WS_EX_APPWINDOW, WS_MAXIMIZE, WS_POPUP, WS_VISIBLE,
    };
    use windows_sys::w;

    const WINDOW_SHAPE: Shape = Shape::Window { sized_dpi: DPI, stays_maximized: false };
    /// The borderless shape for tests that use neither its way back nor its monitor.
    const BORDERLESS_SHAPE: Shape = Shape::Borderless {
        back: Back {
            place: Place::Rect(Rect { x: 0, y: 0, w: 640, h: 480 }),
            sized_dpi: DPI,
        },
        over: Rect { x: 0, y: 0, w: 640, h: 480 },
    };

    /// The DPI of a monitor at 150%. Every window in these tests is at [`DPI`].
    const OTHER_DPI: Dpi = Dpi::new(144).unwrap();
    /// The outer rectangle of the window created by [`framed`].
    const FRAMED_RECT: Rect = Rect { x: 100, y: 100, w: 700, h: 550 };
    /// The outer rectangle of the window created by [`frameless_window`].
    const FRAMELESS_RECT: Rect = Rect { x: 100, y: 100, w: 640, h: 480 };

    /// The number of messages received by [`count_messages`].
    static MESSAGES: AtomicU32 = AtomicU32::new(0);
    /// The number of `WM_SYSKEYDOWN` messages received by [`count_key_presses`].
    static KEY_PRESSES: AtomicU32 = AtomicU32::new(0);
    /// The number of `WM_SETCURSOR` messages received by [`show_arrow`].
    static CURSOR_MESSAGES: AtomicU32 = AtomicU32::new(0);
    /// The DPI that [`repeat_dpi_change`] sends. 0 for none.
    static REPEATED_DPI: AtomicU32 = AtomicU32::new(0);
    /// The number of messages sent by [`repeat_dpi_change`].
    static DPI_MESSAGES: AtomicU32 = AtomicU32::new(0);
    /// Whether [`refuse_move`] refuses the next move or resize.
    static REFUSE_NEXT: AtomicBool = AtomicBool::new(false);

    unsafe extern "system" fn count_messages(_: HWND, _: u32, _: WPARAM, _: LPARAM) -> LRESULT {
        MESSAGES.fetch_add(1, Ordering::Relaxed);
        0
    }

    unsafe extern "system" fn count_key_presses(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if msg == WM_SYSKEYDOWN {
            KEY_PRESSES.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    /// Shows the arrow cursor, as the games do.
    unsafe extern "system" fn show_arrow(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if msg == WM_SETCURSOR {
            CURSOR_MESSAGES.fetch_add(1, Ordering::Relaxed);
            unsafe { SetCursor(LoadCursorW(null_mut(), IDC_ARROW)) };
            return 1;
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    /// Sends a DPI change every time the window is moved or resized.
    unsafe extern "system" fn repeat_dpi_change(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if msg == WM_WINDOWPOSCHANGED
            && let Some(dpi) = Dpi::new(REPEATED_DPI.load(Ordering::Relaxed))
        {
            DPI_MESSAGES.fetch_add(1, Ordering::Relaxed);
            send_dpi_change(hwnd, dpi, Rect { x: 0, y: 0, w: 10, h: 10 });
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    /// Maximizes the window once the system starts moving it, then ends the move with Esc.
    unsafe extern "system" fn maximize_while_moving(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if msg == WM_ENTERSIZEMOVE {
            unsafe { ShowWindow(hwnd, SW_MAXIMIZE) };
            unsafe { PostMessageW(hwnd, WM_KEYDOWN, VK_ESCAPE.into(), 0) };
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    /// Maximizes the framed window when it is shown again. The window is not hooked yet when it is first shown.
    unsafe extern "system" fn maximize_when_shown(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if msg == WM_WINDOWPOSCHANGED && state::get().is_some() && window_style(hwnd) & FRAME_BITS == FRAMED {
            let pos = with_exposed_provenance_mut::<WINDOWPOS>(lparam.cast_unsigned());
            // SAFETY: The message's `lParam` points to the new position.
            if unsafe { (*pos).flags } & SWP_SHOWWINDOW != 0 {
                unsafe { ShowWindow(hwnd, SW_MAXIMIZE) };
            }
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    /// Minimizes the window when it receives a key press.
    unsafe extern "system" fn minimize_on_key(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if msg == WM_KEYDOWN {
            unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    /// Refuses one move or resize after [`REFUSE_NEXT`] is set.
    unsafe extern "system" fn refuse_move(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if msg == WM_WINDOWPOSCHANGING && REFUSE_NEXT.swap(false, Ordering::Relaxed) {
            let pos = with_exposed_provenance_mut::<WINDOWPOS>(lparam.cast_unsigned());
            // SAFETY: The message's `lParam` points to the proposed position.
            unsafe { (*pos).flags |= SWP_NOMOVE | SWP_NOSIZE };
            return 0;
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    /// Sets up the hook in front of [`count_messages`] without a window.
    fn hook_without_window(shape: Shape) {
        state::set(null_mut(), Previous { procedure: count_messages, wide: true }, shape);
    }

    fn set_shape(shape: Shape) {
        state::change(|_, current| *current = shape);
    }

    /// Edits the way back and the last monitor of a borderless window.
    fn edit_borderless(edit: impl FnOnce(&mut Back, &mut Rect)) {
        assert_eq!(shape(), "borderless");
        state::change(|_, shape| {
            if let Shape::Borderless { back, over } = shape {
                edit(back, over);
            }
        });
    }

    /// The name of the window's shape, or "changing" within a change.
    fn shape() -> &'static str {
        let hooked = state::get().expect("a window is hooked");
        hooked.shape.map_or("changing", Shape::label)
    }

    /// The DPI that the window shape is sized for. Returns `None` if the window has another shape.
    fn sized_dpi() -> Option<Dpi> {
        match state::get().expect("a window is hooked").shape {
            Some(Shape::Window { sized_dpi, .. }) => Some(sized_dpi),
            _ => None,
        }
    }

    /// Calls the hook without a window. Returns the number of messages passed to the previous procedure.
    fn passed_on(msg: u32, w: WPARAM, l: LPARAM) -> u32 {
        let before = MESSAGES.load(Ordering::Relaxed);
        // SAFETY: The hook only uses the null window for system calls, which fail.
        unsafe { hook(null_mut(), msg, w, l) };
        MESSAGES.load(Ordering::Relaxed) - before
    }

    fn own() -> u32 {
        own_message().expect("the system registers the message").get()
    }

    /// Takes a request posted by the hook without a window.
    fn take_request() -> Option<WPARAM> {
        let mut msg = MSG::default();
        let message = own();
        // A window handle of -1 stands for messages posted to the thread.
        let thread = without_provenance_mut(usize::MAX);
        (unsafe { PeekMessageW(&raw mut msg, thread, message, message, PM_REMOVE) } != 0).then_some(msg.wParam)
    }

    /// Dispatches the thread's messages.
    fn pump() {
        let mut msg = MSG::default();
        while unsafe { PeekMessageW(&raw mut msg, null_mut(), 0, 0, PM_REMOVE) } != 0 {
            unsafe { TranslateMessage(&raw const msg) };
            unsafe { DispatchMessageW(&raw const msg) };
        }
    }

    fn settle_defaults() {
        settle(Config::default(), Resolution::R640x480);
    }

    /// Moves the thread to a new desktop. This does nothing after the first call.
    ///
    /// Tests run in parallel as separate processes, so on a shared desktop, another test's window could take the foreground
    /// or cover the pointer. Wine keeps the window order, the foreground window, and the pointer's position per desktop.
    fn enter_own_desktop() {
        static OWN_DESKTOP: Once = Once::new();
        OWN_DESKTOP.call_once(|| {
            let name: Vec<_> = format!("neopatch test {}", process_id())
                .encode_utf16()
                .chain([0])
                .collect();
            let desktop = unsafe { CreateDesktopW(name.as_ptr(), null(), null(), 0, GENERIC_ALL, null()) };
            assert!(!desktop.is_null(), "a desktop can be made");
            assert_ne!(
                unsafe { SetThreadDesktop(desktop) },
                0,
                "a thread without a window can move to it"
            );
        });
    }

    /// Creates a visible top-level window on the thread's own desktop.
    fn window(class: *const u16, style: u32, rect: Rect) -> HWND {
        enter_own_desktop();
        create_window(class, WS_EX_APPWINDOW, style | WS_VISIBLE, rect)
    }

    /// Creates and hooks a window with `frame` at `rect`.
    fn hooked_window(name: *const u16, procedure: WndProc, frame: Frame, rect: Rect) -> HWND {
        let mut config = Config::default();
        config.window.frame = frame;
        settle(config, Resolution::R640x480);
        register_class(name, Some(procedure));
        let hwnd = window(name, Styles::of(frame).style, rect);
        assert_eq!(window_dpi(hwnd), Some(DPI), "the tests are DPI unaware");
        assert_ne!(
            client_of(hwnd),
            rect.size(),
            "both frames take up space without the hook"
        );
        install(hwnd, PlannedShape::Window { frame, rect, sized_dpi: DPI });
        pump();
        assert_eq!(rect_of(hwnd), rect);
        assert_eq!(sized_dpi(), Some(DPI));
        hwnd
    }

    /// Creates and hooks a framed window at [`FRAMED_RECT`].
    fn framed(name: *const u16, procedure: WndProc) -> HWND {
        hooked_window(name, procedure, Frame::Framed, FRAMED_RECT)
    }

    /// Creates and hooks a frameless window at [`FRAMELESS_RECT`].
    fn frameless_window() -> HWND {
        hooked_window(w!("frameless game"), DefWindowProcW, Frame::Frameless, FRAMELESS_RECT)
    }

    fn rect_of(hwnd: HWND) -> Rect {
        window_rect(hwnd).unwrap()
    }

    fn client_of(hwnd: HWND) -> Size {
        client_size(hwnd).unwrap()
    }

    /// The rectangle of the window's monitor.
    fn monitor_of(hwnd: HWND) -> Rect {
        // This intentionally does not use `crate::screen::window_monitor_rect`.
        monitor_info(window_monitor(hwnd)).unwrap().rect
    }

    fn move_to(hwnd: HWND, rect: Rect) {
        place_at(hwnd, rect, 0);
        pump();
    }

    fn bring_to_front(hwnd: HWND) {
        unsafe { SetForegroundWindow(hwnd) };
        pump();
        assert_eq!(unsafe { GetForegroundWindow() }, hwnd);
    }

    /// Sends the chord to the window. Enter is not held, so the window switches immediately.
    fn send_chord(hwnd: HWND) {
        unsafe { SendMessageW(hwnd, WM_SYSKEYDOWN, VK_RETURN.into(), ALT_DOWN) };
        pump();
    }

    /// Sets whether Enter is held in the thread's key state.
    fn hold_enter(down: bool) {
        let mut keys = [0; 256];
        keys[usize::from(VK_RETURN)] = if down { 0x80 } else { 0 };
        assert_ne!(unsafe { SetKeyboardState(keys.as_ptr()) }, 0);
    }

    /// Sends the chord to the window while Enter is held. `queue` posts what the hold will take.
    fn send_held_chord(hwnd: HWND, queue: impl FnOnce()) {
        hold_enter(true);
        assert!(unsafe { GetKeyState(VK_RETURN.into()) } < 0, "Enter is held");
        queue();
        unsafe { SendMessageW(hwnd, WM_SYSKEYDOWN, VK_RETURN.into(), ALT_DOWN) };
        hold_enter(false);
    }

    /// Presses or releases a key like the keyboard. The input goes to the thread's desktop.
    fn press(key: u16, flags: u32) {
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT { wVk: key, dwFlags: flags, ..KEYBDINPUT::default() },
            },
        };
        let sent = unsafe { SendInput(1, &raw const input, size_u32::<INPUT>().cast_signed()) };
        assert_eq!(sent, 1, "the thread's desktop receives input");
    }

    /// Sends `WM_GETDPISCALEDSIZE` with an initial size of 1x1. Returns the result and the size.
    fn scaled_size_at(hwnd: HWND, dpi: Dpi) -> (LRESULT, i32, i32) {
        let mut size = SIZE { cx: 1, cy: 1 };
        let lparam = (&raw mut size).expose_provenance().cast_signed();
        let result = unsafe { SendMessageW(hwnd, WM_GETDPISCALEDSIZE, dpi.get() as usize, lparam) };
        (result, size.cx, size.cy)
    }

    /// Sends `WM_DPICHANGED`.
    fn send_dpi_change(hwnd: HWND, dpi: Dpi, suggested: Rect) {
        let dpi = dpi.get();
        let (left, top, right, bottom) = suggested.edges();
        let suggested = RECT { left, top, right, bottom };
        let lparam = (&raw const suggested).expose_provenance().cast_signed();
        unsafe { SendMessageW(hwnd, WM_DPICHANGED, (dpi | (dpi << 16)) as usize, lparam) };
    }

    /// The outer rectangle of a framed window with `rect` after its frame's DPI changes.
    fn reframed(rect: Rect, from: Dpi, to: Dpi) -> Rect {
        let (old, new) = (framed_extent(from), framed_extent(to));
        assert_ne!(old, new, "the frames at {from} and {to} differ");
        Rect {
            w: rect.w - old.w + new.w,
            h: rect.h - old.h + new.h,
            ..rect
        }
    }

    #[test]
    fn failed_hook_installation() {
        let rect = Rect { x: 0, y: 0, w: 640, h: 480 };
        hook_without_window(BORDERLESS_SHAPE);
        install(
            null_mut(),
            PlannedShape::Window { frame: Frame::Frameless, rect, sized_dpi: DPI },
        );
        assert_eq!(shape(), "borderless");
        assert_eq!(passed_on(WM_SIZE, SIZE_RESTORED as usize, 0), 1);
    }

    #[test]
    fn hit_test_points() {
        for (x, y) in [(420, 290), (-700, -50), (i16::MIN.into(), i16::MAX.into())] {
            assert_eq!(point_of(lparam_of(x, y)), (x, y));
        }
    }

    #[test]
    fn messages_in_every_shape() {
        settle_defaults();
        for (shape, borders_passed, on_activate) in [
            (WINDOW_SHAPE, 0, Some(ASK_FOR_CURSOR)),
            (BORDERLESS_SHAPE, 1, Some(ASK_FOR_CURSOR)),
            // th06 hides the cursor in fullscreen mode by handling `WM_SETCURSOR`.
            (Shape::Exclusive, 1, None),
        ] {
            hook_without_window(shape);

            let check = |msg, w, l, passed, request| {
                let result = (passed_on(msg, w, l), take_request());
                assert_eq!(result, (passed, request), "{}: {msg:#x} {w:#x} {l:#x}", shape.label());
            };

            // The chord's key press goes to the default procedure instead of the game.
            check(WM_SYSKEYDOWN, VK_RETURN as usize, ALT_DOWN, 0, None);
            check(WM_SYSKEYDOWN, VK_RETURN as usize, ALT_DOWN | WAS_DOWN, 0, None);
            check(WM_SYSKEYDOWN, VK_RETURN as usize, 0, 0, None);
            check(WM_KEYDOWN, VK_RETURN as usize, 0, 1, None);
            check(WM_SYSKEYDOWN, VK_F10.into(), 0, 1, None);

            check(WM_SYSCOMMAND, SC_KEYMENU as usize, 0, 0, None);
            check(WM_SYSCOMMAND, SC_KEYMENU as usize, 0x20, 0, None);
            check(WM_SYSCOMMAND, SC_MINIMIZE as usize, 0, 1, None);

            check(WM_SIZE, SIZE_RESTORED as usize, 0, 1, None);
            check(WM_SIZE, SIZE_MAXIMIZED as usize, 0, 0, Some(SWITCH_IF_MAXIMIZED));
            check(WM_EXITSIZEMOVE, 0, 0, 1, Some(SWITCH_IF_MAXIMIZED));
            state::change(|_, _| check(WM_SIZE, SIZE_MAXIMIZED as usize, 0, 0, Some(SWITCH_IF_MAXIMIZED)));
            for request in [SWITCH_IF_MAXIMIZED, ASK_FOR_CURSOR, 2] {
                check(own(), request, 0, 0, None);
            }

            for active in [1, 0] {
                check(WM_ACTIVATE, active, 0, 1, on_activate);
                check(WM_ACTIVATEAPP, active, 0, 1, None);
            }
            check(WM_SETCURSOR, 0, moved_over(HTLEFT), borders_passed, None);
            check(WM_SETCURSOR, 0, moved_over(HTBOTTOMRIGHT), borders_passed, None);
            check(WM_SETCURSOR, 0, moved_over(HTCAPTION), 1, None);

            // These are only handled for frameless windows.
            check(WM_NCHITTEST, 0, 0, 1, None);
            check(WM_GETMINMAXINFO, 0, 0, 1, None);
        }
    }

    #[test]
    fn shape_changes() {
        // Whether the window's shape can be changed.
        let changeable = || {
            let mut changed = false;
            state::change(|_, _| changed = true);
            changed
        };

        assert!(!changeable(), "no window is hooked");

        hook_without_window(WINDOW_SHAPE);
        state::change(|_, current| {
            assert!(matches!(current, Shape::Window { sized_dpi: DPI, .. }));
            assert_eq!(shape(), "changing");
            assert!(!changeable(), "changes cannot be nested");
            assert_eq!(shape(), "changing");
            *current = BORDERLESS_SHAPE;
        });
        assert_eq!(shape(), "borderless");
        assert!(changeable());
        assert_eq!(shape(), "borderless");
    }

    #[test]
    fn frameless_window_switching() {
        let rect = FRAMELESS_RECT;
        let hwnd = frameless_window();
        let monitor = monitor_of(hwnd);
        let frame = || window_style(hwnd) & (FRAME_BITS | WS_MAXIMIZE);
        let assert_window_at = |rect| {
            assert_eq!(shape(), "window");
            assert_eq!(rect_of(hwnd), rect);
            assert_eq!(client_of(hwnd), rect.size());
            assert_eq!(frame(), FRAMELESS);
        };
        let assert_borderless = || {
            assert_eq!(shape(), "borderless");
            assert_eq!(rect_of(hwnd), monitor);
            assert_eq!(frame(), BORDERLESS);
        };

        assert_window_at(rect);

        // A minimized window has no client area.
        unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
        pump();
        assert_ne!(unsafe { IsIconic(hwnd) }, 0);
        assert_eq!(client_of(hwnd), Size { w: 0, h: 0 });
        assert_eq!(frame(), FRAMELESS);
        unsafe { ShowWindow(hwnd, SW_RESTORE) };
        pump();
        assert_window_at(rect);

        let moved = Rect { x: 37, y: 53, w: 500, h: 410 };
        move_to(hwnd, moved);
        send_chord(hwnd);
        assert_borderless();
        send_chord(hwnd);
        assert_window_at(moved);

        // The way back is outside every monitor.
        send_chord(hwnd);
        edit_borderless(|back, _| back.place = Place::Rect(Rect { x: 30_000, y: 30_000, ..moved }));
        send_chord(hwnd);
        let work = monitor_info(window_monitor(hwnd)).unwrap().work_area;
        let (_, _, right, bottom) = work.edges();
        let (w, h) = moved.size().to_i32();
        assert_window_at(Rect { x: right - w, y: bottom - h, ..moved });

        let Size { w, h } = sizing_border(DPI).min_window();
        move_to(hwnd, Rect { w: 1, h: 1, ..rect });
        assert_window_at(Rect { w, h, ..rect });

        move_to(hwnd, rect);
        for (msg, wparam) in [(WM_NCLBUTTONDBLCLK, HTCAPTION), (WM_SYSCOMMAND, SC_MAXIMIZE)] {
            unsafe { SendMessageW(hwnd, msg, wparam as usize, 0) };
            pump();
            assert_borderless();
            assert_eq!(unsafe { IsZoomed(hwnd) }, 0);
            send_chord(hwnd);
            assert_window_at(rect);
        }

        // Only a maximized window is switched by a request, which may arrive late.
        let request = || unsafe { SendMessageW(hwnd, own(), SWITCH_IF_MAXIMIZED, 0) };
        request();
        assert_window_at(rect);
        send_chord(hwnd);
        unsafe { ShowWindow(hwnd, SW_MAXIMIZE) };
        assert_ne!(unsafe { IsZoomed(hwnd) }, 0);
        request();
        assert_eq!(shape(), "borderless");
        unsafe { DestroyWindow(hwnd) };
    }

    #[test]
    fn maximize_during_move() {
        let hwnd = framed(w!("moving game"), maximize_while_moving);
        unsafe { SendMessageW(hwnd, WM_SYSCOMMAND, (SC_MOVE | HTCAPTION) as usize, 0) };
        assert_eq!(shape(), "window");
        pump();
        assert_eq!(shape(), "borderless");
        unsafe { DestroyWindow(hwnd) };
    }

    #[test]
    fn maximize_within_switch() {
        let hwnd = framed(w!("managed game"), maximize_when_shown);
        send_chord(hwnd);
        assert_eq!(shape(), "borderless");
        send_chord(hwnd);
        assert_eq!(
            (shape(), unsafe { IsZoomed(hwnd) }),
            ("window", 1),
            "Alt+Enter leaves the borderless shape"
        );

        // The system resizes a maximized window when the space for it changes (e.g. due to the taskbar).
        let maximized = rect_of(hwnd);
        move_to(hwnd, Rect { h: maximized.h - 40, ..maximized });
        assert_eq!((shape(), unsafe { IsZoomed(hwnd) }), ("window", 1));

        unsafe { ShowWindow(hwnd, SW_RESTORE) };
        pump();
        assert_eq!((shape(), unsafe { IsZoomed(hwnd) }), ("window", 0));
        unsafe { ShowWindow(hwnd, SW_MAXIMIZE) };
        pump();
        assert_eq!(shape(), "borderless");
        unsafe { DestroyWindow(hwnd) };
    }

    #[test]
    fn chord_with_key_presses() {
        claim_screen();
        enter_own_desktop();
        // Wine releases simulated keys when the pointer enters a window, so the pointer starts inside every shape of this one.
        // Wine only moves the pointer if the desktop has another position for it. A new desktop has (0, 0).
        assert_ne!(unsafe { SetCursorPos(400, 400) }, 0);
        let hwnd = framed(w!("played game"), count_key_presses);
        let desktop = unsafe { GetThreadDesktop(GetCurrentThreadId()) }.addr();
        // Simulated input only goes to the input desktop.
        assert_ne!(unsafe { SwitchDesktop(without_provenance_mut(desktop)) }, 0);
        bring_to_front(hwnd);
        press(VK_MENU, 0);
        pump();
        assert_eq!(KEY_PRESSES.load(Ordering::Relaxed), 1);

        let press_enter = || {
            press(VK_RETURN, 0);
            let release = spawn(move || {
                assert_ne!(unsafe { SetThreadDesktop(without_provenance_mut(desktop)) }, 0);
                press(VK_RETURN, 0);
                sleep(Duration::from_millis(50));
                press(VK_RETURN, KEYEVENTF_KEYUP);
            });
            // The games read the keyboard when they have handled every message.
            while !release.is_finished() {
                pump();
                assert!(
                    unsafe { GetKeyState(VK_RETURN.into()) } >= 0,
                    "the game does not see Enter held"
                );
            }
            release.join().unwrap();
            pump();
            shape()
        };

        assert_eq!(press_enter(), "borderless");
        assert_eq!(press_enter(), "window");

        // The default procedure restores a minimized window for the chord.
        unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
        pump();
        assert_ne!(unsafe { IsIconic(hwnd) }, 0);
        assert_eq!(press_enter(), "window");
        assert_eq!(rect_of(hwnd), FRAMED_RECT);

        set_shape(Shape::Exclusive);
        assert_eq!(press_enter(), "exclusive");
        assert_eq!(
            KEY_PRESSES.load(Ordering::Relaxed),
            1,
            "the game does not receive the key press"
        );
        unsafe { DestroyWindow(hwnd) };
    }

    #[test]
    fn chord_during_hold() {
        let hwnd = framed(w!("held game"), count_key_presses);
        let other = window(w!("held game"), FRAMED, Rect { x: 800, ..FRAMED_RECT });
        // The hold ends after dispatching the queued chord because the window is not in the foreground.
        bring_to_front(other);

        send_held_chord(hwnd, || unsafe {
            PostMessageW(hwnd, WM_SYSKEYDOWN, VK_RETURN.into(), ALT_DOWN);
        });
        pump();
        assert_eq!(shape(), "borderless");
        assert_eq!(unsafe { GetForegroundWindow() }, other, "the popup is not activated");
        assert_eq!(rect_of(hwnd), monitor_of(hwnd));
        assert_eq!(KEY_PRESSES.load(Ordering::Relaxed), 0);
        unsafe { DestroyWindow(hwnd) };
        unsafe { DestroyWindow(other) };
    }

    #[test]
    fn minimize_during_hold() {
        let hwnd = framed(w!("minimized game"), minimize_on_key);
        let other = window(w!("minimized game"), FRAMED, Rect { x: 800, ..FRAMED_RECT });
        // The hold ends after dispatching the queued key press because the window is not in the foreground.
        bring_to_front(other);

        send_held_chord(hwnd, || unsafe {
            PostMessageW(hwnd, WM_KEYDOWN, VK_ESCAPE.into(), 0);
        });
        assert_ne!(unsafe { IsIconic(hwnd) }, 0);
        assert_eq!(shape(), "window");
        unsafe { ShowWindow(hwnd, SW_RESTORE) };
        pump();
        assert_eq!(rect_of(hwnd), FRAMED_RECT);
        unsafe { DestroyWindow(hwnd) };
        unsafe { DestroyWindow(other) };
    }

    #[test]
    fn maximized_at_creation() {
        settle_defaults();
        register_class(w!("shortcut game"), Some(DefWindowProcW));

        let create = |style, planned| {
            let hwnd = window(w!("shortcut game"), style | WS_MAXIMIZE, FRAMED_RECT);
            assert_ne!(unsafe { IsZoomed(hwnd) }, 0);
            install(hwnd, planned);
            pump();
            hwnd
        };
        let assert_leaves_borderless = |hwnd| {
            assert_eq!(shape(), "borderless");
            assert_eq!(rect_of(hwnd), monitor_of(hwnd));
            send_chord(hwnd);
            assert_eq!(shape(), "window");
            assert_eq!(unsafe { IsZoomed(hwnd) }, 0);
            assert_eq!(rect_of(hwnd), FRAMED_RECT);
            unsafe { DestroyWindow(hwnd) };
        };

        assert_leaves_borderless(create(
            FRAMED,
            PlannedShape::Window {
                frame: Frame::Framed,
                rect: FRAMED_RECT,
                sized_dpi: DPI,
            },
        ));
        assert_leaves_borderless(create(
            WS_POPUP,
            PlannedShape::Popup {
                rect: FRAMED_RECT,
                window: FRAMED_RECT,
                sized_dpi: DPI,
            },
        ));

        let hwnd = create(WS_POPUP, PlannedShape::GameOwned);
        assert_eq!(shape(), "exclusive");
        assert_ne!(unsafe { IsZoomed(hwnd) }, 0);
        unsafe { DestroyWindow(hwnd) };
    }

    #[test]
    fn quit_during_hold() {
        let hwnd = framed(w!("quitting game"), DefWindowProcW);

        send_held_chord(hwnd, || unsafe { PostQuitMessage(7) });
        assert_eq!(shape(), "window");
        assert_eq!(rect_of(hwnd), FRAMED_RECT);

        let mut msg = MSG::default();
        let quit = unsafe { PeekMessageW(&raw mut msg, null_mut(), WM_QUIT, WM_QUIT, PM_REMOVE) } != 0;
        assert!(quit && msg.message == WM_QUIT, "the quit is posted again");
        assert_eq!(msg.wParam, 7);
        unsafe { DestroyWindow(hwnd) };
    }

    #[test]
    fn cursor_over_popup() {
        register_class(w!("game with an arrow"), Some(show_arrow));
        let popup = |x| window(w!("game with an arrow"), WS_POPUP, Rect { x, y: 0, w: 320, h: 240 });
        let hwnd = popup(0);
        let other = popup(400);
        let rect = monitor_of(hwnd);
        install(hwnd, PlannedShape::Popup { rect, window: rect, sized_dpi: DPI });
        let arrow = unsafe { LoadCursorW(null_mut(), IDC_ARROW) };

        let move_pointer = |x| {
            unsafe { SetCursorPos(x, 100) };
            pump();
        };
        // These return the resulting cursor and how many times the game was asked for it.
        let ask = || {
            unsafe { SetCursor(arrow) };
            let before = CURSOR_MESSAGES.load(Ordering::Relaxed);
            unsafe { SendMessageW(hwnd, WM_SETCURSOR, hwnd.addr(), moved_over(HTCLIENT)) };
            (unsafe { GetCursor() }, CURSOR_MESSAGES.load(Ordering::Relaxed) - before)
        };
        let change_front = |to, cursor| {
            unsafe { SetCursor(cursor) };
            let before = CURSOR_MESSAGES.load(Ordering::Relaxed);
            bring_to_front(to);
            (unsafe { GetCursor() }, CURSOR_MESSAGES.load(Ordering::Relaxed) - before)
        };

        move_pointer(500);
        bring_to_front(hwnd);
        assert_eq!(ask(), (null_mut(), 0));
        bring_to_front(other);
        assert_eq!(ask(), (arrow, 1));
        bring_to_front(hwnd);
        for shape in [WINDOW_SHAPE, Shape::Exclusive] {
            set_shape(shape);
            assert_eq!(ask(), (arrow, 1), "{}", shape.label());
        }

        set_shape(BORDERLESS_SHAPE);
        unsafe { SetCursor(arrow) };
        unsafe { SendMessageW(hwnd, WM_MOUSEMOVE, 0, 0) };
        unsafe { SendMessageW(hwnd, WM_SETCURSOR, hwnd.addr(), moved_over(HTCAPTION)) };
        assert_eq!(unsafe { GetCursor() }, arrow);

        // The cursor is updated when the foreground window changes with the pointer resting over the popup.
        move_pointer(100);
        assert_eq!(change_front(other, null_mut()), (arrow, 1));
        assert_eq!(change_front(hwnd, arrow), (null_mut(), 0));

        // `WM_ACTIVATEAPP` does not mean that the popup is in the foreground.
        bring_to_front(other);
        unsafe { SetCursor(arrow) };
        unsafe { SendMessageW(hwnd, WM_ACTIVATEAPP, 1, 0) };
        pump();
        assert_eq!(unsafe { GetCursor() }, arrow);

        move_pointer(500);
        assert_eq!(change_front(hwnd, arrow), (arrow, 0));
        unsafe { DestroyWindow(hwnd) };
        unsafe { DestroyWindow(other) };
    }

    #[test]
    fn framed_window_planned_at_another_dpi() {
        settle_defaults();
        register_class(w!("straddling game"), Some(DefWindowProcW));
        let client = Size { w: 640, h: 480 };
        let extent = framed_extent(OTHER_DPI);
        let outer = Rect {
            w: client.w + extent.w,
            h: client.h + extent.h,
            ..FRAMED_RECT
        };
        let hwnd = window(w!("straddling game"), FRAMED, outer);
        assert_ne!(client_of(hwnd), client);

        install(
            hwnd,
            PlannedShape::Window {
                frame: Frame::Framed,
                rect: outer,
                sized_dpi: OTHER_DPI,
            },
        );
        pump();
        let rect = rect_of(hwnd);
        assert_eq!((rect.x, rect.y), (FRAMED_RECT.x, FRAMED_RECT.y));
        assert_eq!(client_of(hwnd), client);
        assert_eq!(sized_dpi(), Some(DPI));
        unsafe { DestroyWindow(hwnd) };
    }

    #[test]
    fn framed_window_dpi_change() {
        let hwnd = framed(w!("framed game"), DefWindowProcW);
        let grown = reframed(FRAMED_RECT, DPI, OTHER_DPI);
        let (w, h) = grown.size().to_i32();
        assert_eq!(scaled_size_at(hwnd, OTHER_DPI), (1, w, h));
        assert_eq!(scaled_size_at(hwnd, DPI), (0, 1, 1));

        // A suggestion of the requested size is used as is.
        let suggested = Rect { x: 37, y: 53, ..grown };
        send_dpi_change(hwnd, OTHER_DPI, suggested);
        assert_eq!(rect_of(hwnd), suggested);
        assert_eq!(sized_dpi(), Some(OTHER_DPI));

        // For a suggestion of another size, the window is resized in place.
        let moved = Rect { x: 37, y: 53, ..FRAMED_RECT };
        send_dpi_change(hwnd, DPI, Rect { x: 500, y: 400, w: 466, h: 366 });
        assert_eq!(rect_of(hwnd), moved);
        assert_eq!(sized_dpi(), Some(DPI));

        // The DPI did not change.
        send_dpi_change(hwnd, DPI, Rect { x: 0, y: 0, w: 10, h: 10 });
        assert_eq!(rect_of(hwnd), moved);
        unsafe { DestroyWindow(hwnd) };
    }

    #[test]
    fn frameless_window_dpi_change() {
        let hwnd = frameless_window();
        assert_eq!(scaled_size_at(hwnd, OTHER_DPI), (1, 640, 480));

        send_dpi_change(hwnd, OTHER_DPI, Rect { x: 1, y: 2, w: 960, h: 720 });
        assert_eq!(rect_of(hwnd), FRAMELESS_RECT);
        assert_eq!(sized_dpi(), Some(OTHER_DPI));

        let suggested = Rect { x: 37, y: 53, ..FRAMELESS_RECT };
        send_dpi_change(hwnd, DPI, suggested);
        assert_eq!(rect_of(hwnd), suggested);
        assert_eq!(sized_dpi(), Some(DPI));
        unsafe { DestroyWindow(hwnd) };
    }

    #[test]
    fn ignored_dpi_changes() {
        let hwnd = framed(w!("framed game"), DefWindowProcW);

        let assert_ignored = |msg| {
            assert_eq!(scaled_size_at(hwnd, OTHER_DPI), (0, 1, 1), "{msg}");
            let before = (rect_of(hwnd), shape());
            send_dpi_change(hwnd, OTHER_DPI, Rect { x: 1, y: 2, w: 300, h: 200 });
            assert_eq!((rect_of(hwnd), shape()), before, "{msg}");
        };

        for shape in [BORDERLESS_SHAPE, Shape::Exclusive] {
            set_shape(shape);
            assert_ignored(shape.label());
        }
        state::change(|_, _| assert_ignored("changing"));
        set_shape(WINDOW_SHAPE);

        unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
        pump();
        assert_ignored("minimized");
        unsafe { ShowWindow(hwnd, SW_RESTORE) };
        pump();
        assert_eq!(rect_of(hwnd), FRAMED_RECT);
        assert_eq!(sized_dpi(), Some(DPI));

        // The maximized window does not switch until the thread's messages are dispatched.
        unsafe { SendMessageW(hwnd, WM_SYSCOMMAND, SC_MAXIMIZE as usize, 0) };
        assert_ne!(unsafe { IsZoomed(hwnd) }, 0);
        assert_ignored("maximized");
        assert_eq!(sized_dpi(), Some(DPI));
        pump();
        assert_eq!(shape(), "borderless");
        unsafe { DestroyWindow(hwnd) };
    }

    #[test]
    fn nested_dpi_changes() {
        let hwnd = framed(w!("game with repeated DPI changes"), repeat_dpi_change);
        let grown = reframed(FRAMED_RECT, DPI, OTHER_DPI);
        let suggested = Rect { x: 0, y: 0, w: 10, h: 10 };
        for nested in [OTHER_DPI, DPI] {
            DPI_MESSAGES.store(0, Ordering::Relaxed);
            REPEATED_DPI.store(nested.get(), Ordering::Relaxed);
            send_dpi_change(hwnd, OTHER_DPI, suggested);
            REPEATED_DPI.store(0, Ordering::Relaxed);
            assert_eq!(DPI_MESSAGES.load(Ordering::Relaxed), 1);
            assert_eq!(rect_of(hwnd), grown, "{nested}");
            assert_eq!(sized_dpi(), Some(OTHER_DPI), "{nested}");

            send_dpi_change(hwnd, DPI, suggested);
            assert_eq!(rect_of(hwnd), FRAMED_RECT);
            assert_eq!(sized_dpi(), Some(DPI));
        }
        unsafe { DestroyWindow(hwnd) };
    }

    #[test]
    fn way_back_at_another_dpi() {
        let hwnd = framed(w!("framed game"), DefWindowProcW);
        send_chord(hwnd);
        assert_eq!(shape(), "borderless");
        assert_eq!(sized_dpi(), None);
        send_chord(hwnd);
        assert_eq!(shape(), "window");
        assert_eq!(rect_of(hwnd), FRAMED_RECT);
        assert_eq!(sized_dpi(), Some(DPI));

        // This simulates a change of the monitor's scale while the window is borderless.
        send_chord(hwnd);
        edit_borderless(|back, _| {
            assert_eq!(back.sized_dpi, DPI);
            back.sized_dpi = OTHER_DPI;
        });
        send_chord(hwnd);
        assert_eq!(shape(), "window");
        assert_eq!(rect_of(hwnd), reframed(FRAMED_RECT, OTHER_DPI, DPI));
        assert_eq!(sized_dpi(), Some(DPI));
        unsafe { DestroyWindow(hwnd) };
    }

    #[test]
    fn window_hooked_during_change() {
        hook_without_window(BORDERLESS_SHAPE);
        state::change(|_, _| hook_without_window(Shape::Exclusive));
        assert_eq!(shape(), "exclusive");
    }

    #[test]
    fn state_only_on_window_thread() {
        hook_without_window(Shape::Exclusive);
        assert!(state::get().is_some());
        assert!(spawn(|| state::get().is_none()).join().unwrap());
    }

    #[test]
    fn popup_following_monitor() {
        settle_defaults();
        register_class(w!("following game"), Some(refuse_move));
        let aside = Rect { x: 40, y: 100, w: 320, h: 240 };
        let hwnd = window(w!("following game"), WS_POPUP, aside);
        let monitor = monitor_of(hwnd);
        install(
            hwnd,
            PlannedShape::Popup { rect: monitor, window: aside, sized_dpi: DPI },
        );
        pump();

        let _claimed = MainToken::claim().expect("the render thread is not claimed yet");

        let followed = || {
            follow_monitor(&mut MainToken::current().expect("the render thread"));
            rect_of(hwnd)
        };
        // This simulates a popup that was last put over a monitor of another size.
        let other = Rect { w: monitor.w / 2, h: monitor.h / 2, ..monitor };
        let resized_monitor = || edit_borderless(|_, over| *over = other);
        // A popup that was put over its monitor and then moved or resized there is left where it is.
        let assert_left_aside = || {
            move_to(hwnd, aside);
            assert_eq!(followed(), aside);
        };

        assert_left_aside();

        // After the monitor changed, the popup covers it again.
        resized_monitor();
        assert_eq!(followed(), monitor);
        assert_left_aside();

        // This is the same if the system put the popup over the changed monitor itself.
        move_to(hwnd, monitor);
        resized_monitor();
        assert_eq!(followed(), monitor);
        assert_left_aside();

        // A place refused by the system is only requested once.
        resized_monitor();
        REFUSE_NEXT.store(true, Ordering::Relaxed);
        assert_eq!(followed(), aside);
        assert_eq!(followed(), aside);

        resized_monitor();
        unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
        pump();
        let minimized = rect_of(hwnd);
        assert_ne!(minimized, monitor);
        assert_eq!(followed(), minimized);
        unsafe { ShowWindow(hwnd, SW_RESTORE) };
        pump();
        assert_eq!(followed(), monitor);

        // A popup that was put over its monitor by a switch is also left where it is.
        send_chord(hwnd);
        assert_eq!(shape(), "window");
        send_chord(hwnd);
        assert_eq!(shape(), "borderless");
        assert_left_aside();
        unsafe { DestroyWindow(hwnd) };
    }

    #[test]
    fn session_starting_borderless() {
        settle_defaults();
        register_class(w!("popup game"), Some(DefWindowProcW));
        let planned = Rect { x: 60, y: 40, w: 700, h: 550 };
        for (planned_dpi, rect) in [(DPI, planned), (OTHER_DPI, reframed(planned, OTHER_DPI, DPI))] {
            let hwnd = window(w!("popup game"), WS_POPUP, Rect { x: 0, y: 0, w: 320, h: 240 });
            let monitor = monitor_of(hwnd);
            install(
                hwnd,
                PlannedShape::Popup {
                    rect: monitor,
                    window: planned,
                    sized_dpi: planned_dpi,
                },
            );
            pump();
            assert_eq!(shape(), "borderless");
            assert_eq!(sized_dpi(), None);

            send_chord(hwnd);
            assert_eq!(shape(), "window");
            assert_eq!(rect_of(hwnd), rect);
            assert_eq!(sized_dpi(), Some(DPI));
            assert_eq!(window_style(hwnd) & FRAME_BITS, FRAMED);

            send_chord(hwnd);
            assert_eq!(shape(), "borderless");
            assert_eq!(rect_of(hwnd), monitor);
            unsafe { DestroyWindow(hwnd) };
        }
    }
}
