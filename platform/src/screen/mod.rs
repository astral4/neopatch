//! The window plan for a display mode, and measurements of monitors, DPIs, and window frames.
//!
//! The plan is made when the game creates its window. It cannot be made in `DllMain`
//! because `DllMain` may run on a different thread than the one that creates the window.
//! The creating thread's DPI mode determines both the measurements and how the system treats the window.

mod dpi;

pub(crate) use dpi::declare_process_dpi_awareness;

use dpi::settle_window_thread;

use crate::session::Session;
use crate::{log_at, size_u32};
use neopatch_policy::config::{DisplayMode, Frame};
use neopatch_policy::display::{NonEmptySize, Rect, Size, SizingBorder, WindowInputs, frame_border};
use std::num::NonZero;
use tracing::{info, warn};
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsExW, GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTONULL, MONITOR_DEFAULTTOPRIMARY, MONITOR_FROM_FLAGS, MONITORINFO, MONITORINFOEXW, MonitorFromPoint,
    MonitorFromRect, MonitorFromWindow,
};
use windows_sys::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForMonitor, GetDpiForSystem, GetDpiForWindow, GetSystemMetricsForDpi,
    MDT_EFFECTIVE_DPI,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GWL_STYLE, GetClientRect, GetWindowLongW, GetWindowRect, SM_CXSIZE, SM_CYSIZE, WS_EX_APPWINDOW,
};

/// A DPI reported by the system, which uses 0 for an error.
pub(crate) type Dpi = NonZero<u32>;

/// The shape that the game's window is created in.
///
/// `sized_dpi` is the DPI that the window's outer rectangle is sized for. The system may draw the frame at another DPI
/// because it uses the monitor that the window overlaps most.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlannedShape {
    /// A window with `frame` and the outer rectangle `rect`. Used for windowed mode.
    Window { frame: Frame, rect: Rect, sized_dpi: Dpi },
    /// A popup covering the monitor that `window` is on. Used for borderless mode.
    /// `rect` is the popup's rectangle. `window` is the outer rectangle of the window that Alt+Enter switches to.
    Popup { rect: Rect, window: Rect, sized_dpi: Dpi },
    /// The game creates its own popup and Direct3D takes the display. Used for exclusive fullscreen mode.
    /// The window keeps the game's styles; only the topmost band is added, if configured.
    GameOwned,
}

/// The plan for the game's window.
#[derive(Clone, Copy)]
pub(crate) struct Plan {
    pub(crate) shape: PlannedShape,
    /// Whether the window is created in the topmost band.
    pub(crate) topmost: bool,
}

/// Plans the game's window for the session's display mode. This should only be called right before the window is created,
/// on the thread that creates it.
///
/// A configured position that would put the window outside every monitor is ignored since the player wouldn't be able to move
/// the window back. In borderless mode, the window starts as a popup over the monitor that the windowed-mode window would be on,
/// so `[window] x` and `y` also determine the monitor for borderless mode.
pub(crate) fn plan(session: &Session) -> Plan {
    let mode = session.config.display.mode;
    // The thread's DPI mode affects the measurements, so it must be settled first.
    settle_window_thread();
    let cfg = &session.config.window;
    let topmost = cfg.always_on_top;
    if mode == DisplayMode::Fullscreen {
        // The game places its own window.
        let shape = PlannedShape::GameOwned;
        info!(kind = "display_plan", shape = ?shape, topmost);
        return Plan { shape, topmost };
    }
    let (mut inputs, mut sized_dpi) = measure(session, cfg.position());
    let mut window = inputs.outer_rect();
    if let Some((x, y)) = cfg.position()
        && !on_a_monitor(window)
    {
        warn!(kind = "window_position_off_screen", x, y);
        (inputs, sized_dpi) = measure(session, None);
        window = inputs.outer_rect();
    }
    let shape = if mode == DisplayMode::Borderless {
        let rect = monitor_rect(monitor_overlapping(window, MONITOR_DEFAULTTONEAREST));
        PlannedShape::Popup { rect, window, sized_dpi }
    } else {
        PlannedShape::Window { frame: cfg.frame, rect: window, sized_dpi }
    };
    let window_room = inputs.window_room();
    info!(
        kind = "display_plan",
        shape = ?shape,
        topmost,
        windowed_client = %inputs.windowed_size().client,
        window_room = window_room.map(display),
    );
    if let Some(room) = window_room {
        report_reduced(&inputs, room, mode == DisplayMode::Windowed);
    }
    Plan { shape, topmost }
}

/// The inputs of the window's placement, measured on the monitor for `position`.
/// Also returns the monitor's DPI, which the frame was measured at.
fn measure(session: &Session, position: Option<(i32, i32)>) -> (WindowInputs, Dpi) {
    let cfg = &session.config;
    let monitor = plan_monitor(position);
    let dpi = monitor_dpi(monitor);
    let inputs = WindowInputs {
        width: cfg.window.width,
        height: cfg.window.height,
        frame: frame_extent(cfg.window.frame, dpi),
        position,
        framebuffer: session.resolution.size(),
        work_area: monitor_info(monitor).map(|info| info.work_area),
    };
    (inputs, dpi)
}

/// The monitor nearest to `position`, or the primary monitor if `None`.
fn plan_monitor(position: Option<(i32, i32)>) -> HMONITOR {
    match position {
        Some((x, y)) => unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) },
        None => primary_monitor(),
    }
}

/// The monitor that `rect` overlaps most. `fallback` determines the result if `rect` is outside every monitor.
fn monitor_overlapping(rect: Rect, fallback: MONITOR_FROM_FLAGS) -> HMONITOR {
    let (left, top, right, bottom) = rect.edges();
    let outer = RECT { left, top, right, bottom };
    unsafe { MonitorFromRect(&raw const outer, fallback) }
}

/// Whether any part of `rect` is on a monitor.
fn on_a_monitor(rect: Rect) -> bool {
    !monitor_overlapping(rect, MONITOR_DEFAULTTONULL).is_null()
}

/// Logs if the planned client is smaller than requested because the monitor only has `room` for it.
/// `shown` indicates whether the session starts in that window.
fn report_reduced(inputs: &WindowInputs, room: NonEmptySize, shown: bool) {
    let size = inputs.windowed_size();
    if size.client == size.asked {
        return;
    }
    log_at!(!shown => info / warn,
        kind = "window_reduced",
        asked = %size.asked,
        client = %size.client,
        room = %room,
    );
}

/// `rect` moved onto the nearest monitor if it is outside every monitor (e.g. because its monitor was disconnected). This mirrors
/// `make_rect_onscreen` in Wine's `SetWindowPlacement`. Microsoft only documents that a placement completely off the screen is adjusted.
pub(crate) fn moved_onscreen(rect: Rect) -> Rect {
    monitor_info(monitor_overlapping(rect, MONITOR_DEFAULTTONEAREST))
        .map_or(rect, |info| rect.to_onscreen(info.work_area))
}

/// The system's description of a monitor.
pub(crate) struct MonitorInfo {
    pub(crate) rect: Rect,
    /// The part of `rect` that is not covered by the taskbar.
    pub(crate) work_area: Rect,
    /// The null-terminated name of the display device.
    device: [u16; 32],
}

/// Describes `monitor`. Returns `None` if the handle is null or the query fails.
pub(crate) fn monitor_info(monitor: HMONITOR) -> Option<MonitorInfo> {
    let mut mi = MONITORINFOEXW {
        monitorInfo: MONITORINFO {
            cbSize: size_u32::<MONITORINFOEXW>(),
            ..MONITORINFO::default()
        },
        ..MONITORINFOEXW::default()
    };
    let read = !monitor.is_null() && unsafe { GetMonitorInfoW(monitor, (&raw mut mi).cast()) } != 0;
    read.then(|| MonitorInfo {
        rect: to_rect(&mi.monitorInfo.rcMonitor),
        work_area: to_rect(&mi.monitorInfo.rcWork),
        device: mi.szDevice,
    })
}

/// The assumed rectangle of a monitor that cannot be measured.
const NO_MONITOR: Rect = Rect { x: 0, y: 0, w: 640, h: 480 };
const NO_MONITOR_SIZE: NonEmptySize = NonEmptySize::new(NO_MONITOR.size()).unwrap();

/// The monitor's rectangle. Returns [`NO_MONITOR`] if it cannot be measured.
pub(crate) fn monitor_rect(monitor: HMONITOR) -> Rect {
    monitor_info(monitor).map_or(NO_MONITOR, |info| info.rect)
}

/// The monitor's size. Returns the size of [`NO_MONITOR`] if it cannot be measured or is empty.
pub(crate) fn monitor_size(monitor: HMONITOR) -> NonEmptySize {
    NonEmptySize::new(monitor_rect(monitor).size()).unwrap_or(NO_MONITOR_SIZE)
}

/// The assumed refresh rate of a monitor that does not report a real one.
const FALLBACK_HZ: NonZero<u32> = NonZero::new(60).unwrap();

/// The refresh rate `hz` if it is real. Returns `None` for 0 and 1, which some drivers report.
pub(crate) fn real_rate(hz: u32) -> Option<NonZero<u32>> {
    NonZero::new(hz).filter(|hz| hz.get() >= 2)
}

/// The refresh rate of the monitor's current display mode. Returns [`FALLBACK_HZ`] if the rate is unknown.
pub(crate) fn refresh_rate(monitor: HMONITOR) -> NonZero<u32> {
    #[expect(clippy::cast_possible_truncation)]
    const SIZE: u16 = size_of::<DEVMODEW>() as u16;

    let mut dm = DEVMODEW { dmSize: SIZE, ..DEVMODEW::default() };
    let read = monitor_info(monitor).is_some_and(|info| unsafe {
        EnumDisplaySettingsExW(info.device.as_ptr(), ENUM_CURRENT_SETTINGS, &raw mut dm, 0) != 0
    });
    read.then_some(dm.dmDisplayFrequency)
        .and_then(real_rate)
        .unwrap_or(FALLBACK_HZ)
}

fn primary_monitor() -> HMONITOR {
    unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) }
}

/// `monitor`, or the primary monitor if it is null.
pub(crate) fn or_primary(monitor: HMONITOR) -> HMONITOR {
    if monitor.is_null() { primary_monitor() } else { monitor }
}

/// The monitor that the window overlaps most, or the nearest one if there is no overlap.
/// Returns the primary monitor if the window no longer exists.
pub(crate) fn window_monitor(hwnd: HWND) -> HMONITOR {
    or_primary(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) })
}

/// The rectangle of the window's monitor. Returns `None` if it cannot be read.
pub(crate) fn window_monitor_rect(hwnd: HWND) -> Option<Rect> {
    monitor_info(window_monitor(hwnd)).map(|info| info.rect)
}

pub(crate) fn to_rect(r: &RECT) -> Rect {
    Rect {
        x: r.left,
        y: r.top,
        w: (r.right - r.left).unsigned_abs(),
        h: (r.bottom - r.top).unsigned_abs(),
    }
}

/// The window's rectangle on the screen. Returns `None` if it cannot be read.
pub(crate) fn window_rect(hwnd: HWND) -> Option<Rect> {
    let mut rect = RECT::default();
    (unsafe { GetWindowRect(hwnd, &raw mut rect) } != 0).then(|| to_rect(&rect))
}

/// The size of the window's client area. Returns `None` if it cannot be read.
pub(crate) fn client_size(hwnd: HWND) -> Option<Size> {
    let mut client = RECT::default();
    (unsafe { GetClientRect(hwnd, &raw mut client) } != 0).then(|| to_rect(&client).size())
}

/// Style bits for each kind of window.
pub(crate) mod style {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        WS_CHILD, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
    };

    pub(crate) const FRAMED: u32 = WS_OVERLAPPEDWINDOW;
    pub(crate) const FRAMELESS: u32 = WS_POPUP | WS_SYSMENU | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX;
    pub(crate) const BORDERLESS: u32 = WS_POPUP | WS_MINIMIZEBOX;
    /// Every bit that determines a window's frame.
    pub(crate) const FRAME_BITS: u32 = WS_OVERLAPPEDWINDOW | WS_POPUP | WS_CHILD;
}

/// A window's style. Does not include `WS_VISIBLE` or `WS_EX_TOPMOST`.
#[derive(Clone, Copy)]
pub(crate) struct Styles {
    pub(crate) style: u32,
    pub(crate) ex_style: u32,
}

impl Styles {
    pub(crate) const BORDERLESS: Self = Self {
        style: style::BORDERLESS,
        ex_style: WS_EX_APPWINDOW,
    };

    /// The styles of a windowed-mode window with `frame`.
    pub(crate) const fn of(frame: Frame) -> Self {
        match frame {
            Frame::Framed => Self { style: style::FRAMED, ex_style: 0 },
            Frame::Frameless => Self { style: style::FRAMELESS, ex_style: WS_EX_APPWINDOW },
        }
    }
}

/// The window's style bits.
pub(crate) fn window_style(hwnd: HWND) -> u32 {
    unsafe { GetWindowLongW(hwnd, GWL_STYLE) }.cast_unsigned()
}

/// The window's extended style bits.
pub(crate) fn window_ex_style(hwnd: HWND) -> u32 {
    unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) }.cast_unsigned()
}

/// The DPI that the window's frame is drawn at. Returns `None` if the window no longer exists.
pub(crate) fn window_dpi(hwnd: HWND) -> Option<Dpi> {
    Dpi::new(unsafe { GetDpiForWindow(hwnd) })
}

/// The DPI that a window's frame is drawn at when created on `monitor`. This is the system DPI if the monitor's cannot be read.
fn monitor_dpi(monitor: HMONITOR) -> Dpi {
    let mut x = 0;
    let mut y = 0;
    let hr = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &raw mut x, &raw mut y) };
    Dpi::new(if hr >= 0 { y } else { unsafe { GetDpiForSystem() } }).unwrap()
}

/// The size that `frame` adds to a window's client area at `dpi`. The client area of a frameless window is the whole window.
pub(crate) fn frame_extent(frame: Frame, dpi: Dpi) -> Size {
    match frame {
        Frame::Framed => framed_extent(dpi),
        Frame::Frameless => Size { w: 0, h: 0 },
    }
}

/// The size that the frame adds to a framed window's client area at `dpi`.
pub(crate) fn framed_extent(dpi: Dpi) -> Size {
    let mut rc = RECT::default();
    let Styles { style, ex_style } = Styles::of(Frame::Framed);
    unsafe { AdjustWindowRectExForDpi(&raw mut rc, style, 0, ex_style, dpi.get()) };
    to_rect(&rc).size()
}

/// The sizing border of a framed window at `dpi`.
/// Frameless windows use these sizes for their edges and corners so that they match those of a framed window.
pub(crate) fn sizing_border(dpi: Dpi) -> SizingBorder {
    let width = frame_border(framed_extent(dpi));
    let reach = |index| width + unsafe { GetSystemMetricsForDpi(index, dpi.get()) }.unsigned_abs();
    SizingBorder {
        width,
        // In the system's hit test, a corner reaches as far as the border plus the size of a caption button.
        corner: Size { w: reach(SM_CXSIZE), h: reach(SM_CYSIZE) },
    }
}

#[cfg(test)]
mod tests {
    use super::{Plan, PlannedShape, framed_extent, monitor_dpi, monitor_rect, plan, primary_monitor, sizing_border};
    use crate::session::Session;
    use neopatch_policy::config::{Config, DisplayMode, Frame, Resolution};
    use neopatch_policy::display::{Rect, SizingBorder};
    use std::num::NonZero;

    /// The plan for `config` in the display mode `mode`.
    fn plan_of(mut config: Config, mode: DisplayMode) -> Plan {
        config.display.mode = mode;
        plan(&Session { config, resolution: Resolution::R640x480 })
    }

    #[test]
    fn borderless_and_windowed_plans() {
        let text = "[window]\nx = 40\ny = 30\nwidth = 400\nheight = 300\nframe = Frameless\n";
        let plan_in = |mode| plan_of(Config::parse(text).config, mode);
        let placed = Rect { x: 40, y: 30, w: 400, h: 300 };
        let sized_dpi = monitor_dpi(primary_monitor());

        let windowed = plan_in(DisplayMode::Windowed);
        assert_eq!(
            windowed.shape,
            PlannedShape::Window { frame: Frame::Frameless, rect: placed, sized_dpi }
        );

        let borderless = plan_in(DisplayMode::Borderless);
        let monitor = monitor_rect(primary_monitor());
        assert_eq!(
            borderless.shape,
            PlannedShape::Popup { rect: monitor, window: placed, sized_dpi }
        );
        assert_eq!(borderless.topmost, windowed.topmost);
    }

    #[test]
    fn frame_at_doubled_dpi() {
        let dpi = monitor_dpi(primary_monitor());
        let doubled = dpi.saturating_mul(NonZero::new(2).unwrap());
        let (one, two) = (framed_extent(dpi), framed_extent(doubled));
        assert!(one.w > 0 && one.h > 0, "{dpi}: {one}");
        // The sizing border grows with the DPI on Windows but not under Wine.
        assert!(two.w >= one.w && two.h > one.h, "{dpi}: {one}, doubled: {two}");
    }

    #[test]
    fn sizing_border_and_corner() {
        let dpi = monitor_dpi(primary_monitor());
        let extent = framed_extent(dpi);
        assert!(extent.w > 0, "{extent}");

        let SizingBorder { width, corner } = sizing_border(dpi);
        assert_eq!(width, extent.w / 2);
        assert!(corner.w > width && corner.h > width, "{width}: {corner}");
    }
}
