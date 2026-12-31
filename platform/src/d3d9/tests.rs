//! Tests of planned devices on Wine's Direct3D 9 and Direct3D 11. Calls go through the wrappers' vtables like a game's calls.
//!
//! Wine's Direct3D 9 cannot share surfaces, so devices normally have no presenter there. Tests of the DXGI rung raise the test level.
//! The presenter is then created without the link between the devices, and Direct3D 11 draws a picture of its own.

use super::failure::{D3DERR_DEVICELOST, D3DERR_INVALIDCALL, filled, made};
use super::overrides::last_sender;
use super::overrides::test_hooks::{
    D3DERR_OUTOFVIDEOMEMORY, DEPTH, FLIP_MODEL, PLAN, RESETS, TARGETS, others_at_abandon,
};
use super::presenter::Presenter;
use super::presenter::test_hooks::{COPIES, DRAWING, PRESENTS, QUERIES, READS, RESIZES};
use super::presenter::test_level::{AS_ON_WINDOWS, AS_SHIPPED, UNLINKED, set as set_test_level};
use super::scale_pass::test_hooks::{DRAWS, SHADERS};
use super::state::{Chain, DeviceState, Interval, Rung};
use super::test_support::{direct3d, game_window, hostile, read_target, unchanged_by};
use super::wrapper::{DeviceWrapper, new_d3d9, real_device};
use crate::clock::{clock_ticks, frequency, now};
use crate::com::Wrapper as _;
use crate::game_addr::{ObjectField, static_va};
use crate::games::ALL;
use crate::pacing::test_hooks::{count_read, fps_for_8_ticks_per_refresh, test_read_draws, tick};
use crate::pacing::{CaptureQueue, Frameskip, start as start_pacing};
use crate::screen::{PlannedShape, window_monitor_rect};
use crate::session::settle as settle_session;
use crate::system::wine_version;
use crate::test_support::{DPI, create_window, register_class};
use crate::thread::MainToken;
use crate::window::switch::install as install_switch;
use neopatch_policy::config::{Config, DisplayMode, Resolution};
use neopatch_policy::display::{Filter, Rect, Size};
use neopatch_policy::pacer::Drawing;
use std::iter::{repeat_with, zip};
use std::num::NonZero;
use std::process::id as process_id;
use std::ptr::{null, null_mut, with_exposed_provenance};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D9::{
    D3DBACKBUFFER_TYPE_MONO, D3DCLEAR_TARGET, D3DCLEAR_ZBUFFER, D3DCREATE_HARDWARE_VERTEXPROCESSING, D3DDEVTYPE_HAL,
    D3DFMT_D16, D3DFMT_X8R8G8B8, D3DPRESENT_PARAMETERS, D3DSWAPEFFECT_DISCARD, IDirect3D9, IDirect3DDevice9,
};
use windows::core::{HRESULT, Interface as _};
use windows_sys::Win32::Foundation::{HWND as RawHwnd, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, FindWindowExW, GWL_WNDPROC, GetWindowLongW, GetWindowThreadProcessId, SC_KEYMENU,
    SC_MINIMIZE, SW_MINIMIZE, SW_RESTORE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SendMessageW,
    SetWindowPos, ShowWindow, WINDOWPOS, WM_SYSCOMMAND, WM_WINDOWPOSCHANGING, WNDPROC, WS_OVERLAPPEDWINDOW, WS_POPUP,
    WS_VISIBLE,
};
use windows_sys::w;

const FB: Size = Size { w: 640, h: 480 };
const CLIENT: Size = Size { w: 800, h: 600 };
const LARGER_FB: Size = Size { w: 960, h: 720 };
const TALLER_CLIENT: Size = Size { w: 640, h: 600 };

/// A game that is about to create its device.
struct Game {
    hwnd: RawHwnd,
    d3d: IDirect3D9,
}

impl Game {
    /// Sets up a session in `mode`.
    fn boot(mode: DisplayMode, level: u8) -> Self {
        Self::boot_with(mode, level, None, |_| ())
    }

    /// Like [`Self::boot`], with changes to the configuration by `configure`. `captures` is for the capture requests of a photo game.
    fn boot_with(
        mode: DisplayMode,
        level: u8,
        captures: Option<CaptureQueue>,
        configure: impl FnOnce(&mut Config),
    ) -> Self {
        set_test_level(level);
        let mut config = Config::default();
        config.display.mode = mode;
        configure(&mut config);
        let frameskip = Frameskip { screenshot_key: None, captures, ..ALL[0].frameskip };
        start_pacing(&config.framerate, None, frameskip);
        settle_session(config, Resolution::R640x480);
        let _claimed = MainToken::claim().expect("the render thread is not claimed yet");
        let hwnd = game_window(CLIENT);
        // SAFETY: The wrapper is a COM object that implements `IDirect3D9`, and we take ownership of its one reference.
        let d3d = unsafe { IDirect3D9::from_raw(new_d3d9(direct3d()).as_ptr()) };
        Self { hwnd, d3d }
    }

    /// The parameters for a windowed device with a framebuffer of `fb` and a depth buffer.
    fn request(fb: Size) -> D3DPRESENT_PARAMETERS {
        D3DPRESENT_PARAMETERS {
            BackBufferWidth: fb.w,
            BackBufferHeight: fb.h,
            BackBufferFormat: D3DFMT_X8R8G8B8,
            BackBufferCount: 1,
            SwapEffect: D3DSWAPEFFECT_DISCARD,
            Windowed: true.into(),
            EnableAutoDepthStencil: true.into(),
            AutoDepthStencilFormat: D3DFMT_D16,
            ..Default::default()
        }
    }

    fn create_device(&self) -> IDirect3DDevice9 {
        let mut pp = Self::request(FB);
        let flags = D3DCREATE_HARDWARE_VERTEXPROCESSING.cast_unsigned();
        made(|dev| unsafe {
            self.d3d
                .CreateDevice(0, D3DDEVTYPE_HAL, HWND(self.hwnd), flags, &raw mut pp, dev)
        })
        .unwrap()
    }

    /// Replaces the game's window with one of the new class `name`.
    fn replace_window(&mut self, name: *const u16, procedure: WNDPROC, style: u32, size: Size) {
        register_class(name, procedure);
        unsafe { DestroyWindow(self.hwnd) };
        self.hwnd = create_window(name, 0, style, Rect { x: 0, y: 0, w: size.w, h: size.h });
    }

    fn resize(&self, size: Size) {
        let (w, h) = size.to_i32();
        assert_ne!(
            unsafe { SetWindowPos(self.hwnd, null_mut(), 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER) },
            0
        );
    }
}

impl Drop for Game {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.hwnd) };
    }
}

/// Runs `look` on the device's state.
fn state<R>(dev: &IDirect3DDevice9, look: impl FnOnce(&DeviceState) -> R) -> R {
    let tok = MainToken::current().expect("the render thread");
    // SAFETY: The device is neopatch's wrapper, created by `Game::create_device`.
    let state = unsafe { DeviceWrapper::from_ptr(dev.as_raw()) }
        .state()
        .expect("a planned device");
    look(&state.borrow(&tok))
}

/// The current statistics interval.
fn interval(st: &DeviceState) -> &Interval {
    st.presents
        .interval
        .as_ref()
        .expect("the run's first present has ended")
}

/// The number of the frame in flight.
fn in_flight(st: &DeviceState) -> Option<u64> {
    st.output().presenter().and_then(Presenter::in_flight)
}

fn present(dev: &IDirect3DDevice9) -> Result<(), HRESULT> {
    unsafe { dev.Present(null(), null(), HWND::default(), null()) }.map_err(|e| e.code())
}

fn reset(dev: &IDirect3DDevice9, fb: Size) -> Result<(), HRESULT> {
    let mut pp = Game::request(fb);
    unsafe { dev.Reset(&raw mut pp) }.map_err(|e| e.code())
}

/// The device's rung.
fn rung(dev: &IDirect3DDevice9) -> Option<Rung> {
    state(dev, |st| st.output().rung())
}

/// The number of presents let through by the gate.
fn shown_presents(dev: &IDirect3DDevice9) -> u64 {
    state(dev, |st| st.presents.shown)
}

/// The size of the swap chain that shows the device's frames.
fn swap_chain(dev: &IDirect3DDevice9) -> Size {
    state(dev, |st| st.settled.presentation.swap_chain.get())
}

/// Whether this process has a hidden dummy window.
fn dummy_window_exists() -> bool {
    let mut found = null_mut();
    loop {
        found = unsafe { FindWindowExW(null_mut(), found, w!("neopatch.dummy"), null()) };
        if found.is_null() {
            return false;
        }
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(found, &raw mut pid) };
        if pid == process_id() {
            return true;
        }
    }
}

/// The size of the back buffer that the game gets.
fn back_buffer_size(dev: &IDirect3DDevice9) -> Size {
    let surface = unsafe { dev.GetBackBuffer(0, 0, D3DBACKBUFFER_TYPE_MONO) }.unwrap();
    let desc = filled(|desc| unsafe { surface.GetDesc(desc) }).unwrap();
    Size { w: desc.Width, h: desc.Height }
}

/// The window that Direct3D 9's own swap chain is on. This asks the real device instead of going through the wrapper.
fn swap_chain_window(dev: &IDirect3DDevice9) -> RawHwnd {
    let swap_chain = unsafe { real_device(dev.as_raw()).GetSwapChain(0) }.unwrap();
    let pp = filled(|pp| unsafe { swap_chain.GetPresentParameters(pp) }).unwrap();
    pp.hDeviceWindow.0
}

#[test]
fn no_presenter_under_wine() {
    let game = Game::boot(DisplayMode::Borderless, AS_SHIPPED);
    let dev = game.create_device();
    if wine_version().is_some() {
        assert_eq!(rung(&dev), Some(Rung::D3d9(Chain::FlipEx)));
        assert!(!dummy_window_exists());
        // The DXGI rung was not attempted.
        assert_eq!(others_at_abandon(), None);
    }
    for _ in 0..3 {
        present(&dev).unwrap();
    }
    assert_eq!(shown_presents(&dev), 3);
}

#[test]
fn swap_chain_size_while_minimized() {
    let game = Game::boot(DisplayMode::Windowed, AS_SHIPPED);
    let dev = game.create_device();
    assert_eq!(swap_chain(&dev), CLIENT);
    unsafe { ShowWindow(game.hwnd, SW_MINIMIZE) };
    reset(&dev, FB).unwrap();
    assert_eq!(swap_chain(&dev), CLIENT);
    drop(dev);
    let dev = game.create_device();
    assert_eq!(swap_chain(&dev), FB);
    unsafe { ShowWindow(game.hwnd, SW_RESTORE) };
    present(&dev).unwrap();
    assert_eq!(swap_chain(&dev), CLIENT);
}

#[test]
fn no_presenter_in_exclusive_fullscreen() {
    let game = Game::boot(DisplayMode::Fullscreen, UNLINKED);
    let dev = game.create_device();
    assert_eq!(rung(&dev), Some(Rung::D3d9(Chain::Exclusive)));
    assert!(!dummy_window_exists());
    present(&dev).unwrap();
}

#[test]
fn window_hook_in_exclusive_fullscreen() {
    /// The last system command that the game's procedure received.
    static COMMAND: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "system" fn game_procedure(hwnd: RawHwnd, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if msg == WM_SYSCOMMAND {
            COMMAND.store(wparam, Ordering::Relaxed);
            return 0;
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    let mut game = Game::boot(DisplayMode::Fullscreen, AS_SHIPPED);
    // This is the style of th06–th10's windows in fullscreen, which have a system menu.
    game.replace_window(w!("game in fullscreen"), Some(game_procedure), WS_OVERLAPPEDWINDOW, FB);

    let procedure = || unsafe { GetWindowLongW(game.hwnd, GWL_WNDPROC) };
    let receives_menu_request = || {
        COMMAND.store(0, Ordering::Relaxed);
        unsafe { SendMessageW(game.hwnd, WM_SYSCOMMAND, SC_KEYMENU as usize, 0) };
        COMMAND.load(Ordering::Relaxed) != 0
    };

    let original = procedure();
    install_switch(game.hwnd, PlannedShape::GameOwned);
    let hooked = procedure();
    assert_ne!(hooked, original);

    let dev = game.create_device();
    assert_eq!(rung(&dev), Some(Rung::D3d9(Chain::Exclusive)));
    present(&dev).unwrap();

    assert!(!receives_menu_request());
    unsafe { SendMessageW(game.hwnd, WM_SYSCOMMAND, SC_MINIMIZE as usize, 0) };
    assert_eq!(COMMAND.load(Ordering::Relaxed), SC_MINIMIZE as usize);
    reset(&dev, FB).unwrap();
    present(&dev).unwrap();
    assert_eq!(rung(&dev), Some(Rung::D3d9(Chain::Exclusive)));
    assert!(!receives_menu_request());
    drop(dev);
    assert_eq!(procedure(), hooked);
    assert!(!receives_menu_request());
}

#[test]
fn unlinkable_presenter() {
    // On Windows, the presenter can be linked.
    if wine_version().is_none() {
        return;
    }
    let game = Game::boot(DisplayMode::Borderless, AS_ON_WINDOWS);
    let dev = game.create_device();
    assert_eq!(others_at_abandon(), Some(0));
    state(&dev, |st| {
        assert_eq!(st.output().rung(), Some(Rung::D3d9(Chain::FlipEx)));
        assert_eq!(st.settled.presentation.swap_chain.get(), CLIENT);
    });
    assert!(!dummy_window_exists());
    assert_eq!(swap_chain_window(&dev), game.hwnd);
    assert_eq!(back_buffer_size(&dev), FB);
    for _ in 0..3 {
        present(&dev).unwrap();
    }
    assert_eq!(shown_presents(&dev), 3);
}

#[test]
fn dxgi_device_lifecycle() {
    let dummy = |dev| state(dev, |st| st.output().dummy().map(|d| d.hwnd().addr()));

    let game = Game::boot(DisplayMode::Borderless, UNLINKED);
    let dev = game.create_device();
    let created = dummy(&dev).unwrap();

    // th18–th20 reset their device before its first present.
    reset(&dev, FB).unwrap();
    state(&dev, |st| {
        assert_eq!(st.output().rung(), Some(Rung::Dxgi));
        assert_eq!(st.settled.presentation.swap_chain.get(), CLIENT);
        assert_eq!(
            st.output().presenter().map(|p| (p.size().get(), p.hwnd())),
            Some((CLIENT, HWND(game.hwnd)))
        );
    });
    assert_eq!(dummy(&dev), Some(created));
    assert!(dummy_window_exists());
    assert_eq!(swap_chain_window(&dev).addr(), created);
    assert_eq!(back_buffer_size(&dev), FB);
    for _ in 0..3 {
        present(&dev).unwrap();
    }
    state(&dev, |st| {
        assert_eq!(st.presents.shown, 3);
        assert!(st.presents.flip_shown);
    });

    game.resize(TALLER_CLIENT);
    present(&dev).unwrap();
    state(&dev, |st| {
        assert_eq!(st.output().rung(), Some(Rung::Dxgi));
        assert_eq!(st.settled.presentation.swap_chain.get(), TALLER_CLIENT);
        assert_eq!(st.output().presenter().map(|p| p.size().get()), Some(TALLER_CLIENT));
        assert_eq!(st.settled.presentation.blit.y, 60);
        assert_eq!(st.settled.presentation.blit.h, 480);
    });

    reset(&dev, FB).unwrap();
    present(&dev).unwrap();

    reset(&dev, LARGER_FB).unwrap();
    assert_eq!(back_buffer_size(&dev), LARGER_FB);
    present(&dev).unwrap();
    state(&dev, |st| {
        assert_eq!(st.output().rung(), Some(Rung::Dxgi));
        assert_eq!(st.settled.targets.framebuffer.get(), LARGER_FB);
        assert_eq!(st.settled.presentation.swap_chain.get(), TALLER_CLIENT);
    });
    assert_eq!(dummy(&dev), Some(created));

    drop(dev);
    assert!(!dummy_window_exists());
}

/// Ends up to 60 ticks until there is no frame in flight. Returns whether this occurred.
/// The number of ticks depends on the renderer's speed.
fn flight_ends(dev: &IDirect3DDevice9) -> bool {
    (0..60).any(|_| {
        tick();
        state(dev, |st| in_flight(st).is_none())
    })
}

#[test]
fn frame_in_flight_shown_by_pacer_or_next_present() {
    let game = Game::boot(DisplayMode::Borderless, UNLINKED);
    let dev = game.create_device();
    assert!(last_sender().is_null());
    present(&dev).unwrap();
    state(&dev, |st| {
        assert_eq!(st.presents.shown, 1);
        assert_eq!(in_flight(st), Some(1));
        assert!(st.presents.interval.is_none());
        assert!(!st.presents.flip_shown);
    });
    assert_eq!(last_sender(), dev.as_raw());

    assert!(flight_ends(&dev));
    state(&dev, |st| {
        assert_eq!(st.presents.shown, 1);
        // A run's first present is not part of the first statistics interval.
        assert_eq!((interval(st).time.count(), interval(st).blocked.count()), (0, 0));
        assert!(st.presents.flip_shown);
        // The second frame would be skipped if the first one were still being read.
        st.output().presenter().unwrap().wait_read();
    });

    present(&dev).unwrap();
    state(&dev, |st| {
        assert_eq!(in_flight(st), Some(2));
    });
    DRAWING.refuse_next(2);
    present(&dev).unwrap();
    state(&dev, |st| {
        assert_eq!(st.presents.shown, 3);
        // This was the second present since a tick ended, so it is a pacing point and its own frame may already be shown.
        assert!(in_flight(st).is_none_or(|number| number == 3));
        assert_eq!(interval(st).blocked.count(), 1);
        assert!(interval(st).time.count() >= 1);
        assert!(interval(st).flight_time.count() >= 1);
    });
    assert!(flight_ends(&dev));
    state(&dev, |st| {
        assert_eq!((interval(st).time.count(), interval(st).flight_time.count()), (2, 2));
        assert_eq!((interval(st).blocked.count(), interval(st).skipped), (1, 0));
    });
}

#[test]
fn frames_during_long_read() {
    const COLORS: [u32; 3] = [0x00ff_0000, 0x0000_ff00, 0x0000_00ff];

    let game = Game::boot(DisplayMode::Borderless, UNLINKED);
    let dev = game.create_device();
    let present_color = |color| {
        let surface = unsafe { dev.GetBackBuffer(0, 0, D3DBACKBUFFER_TYPE_MONO) }.unwrap();
        unsafe { dev.ColorFill(&surface, null(), color) }.unwrap();
        present(&dev).unwrap();
    };
    // The colors in the presenter's textures. The first texture is the one that holds the frame in flight or takes the next one.
    let shared_colors = || {
        let real = unsafe { real_device(dev.as_raw()) };
        state(&dev, |st| {
            let surfaces = st.output().presenter().unwrap().surfaces();
            surfaces.map(|surface| read_target(real, surface, FB)[0] & 0x00ff_ffff)
        })
    };
    let flying = || state(&dev, in_flight);

    present_color(COLORS[0]);
    assert!(flight_ends(&dev));
    assert_eq!(shared_colors()[1], COLORS[0]);

    READS.set(true);
    present_color(COLORS[1]);
    for _ in 0..3 {
        tick();
        assert_eq!(flying(), Some(2));
    }
    assert_eq!(shared_colors(), [COLORS[1], COLORS[0]]);

    // The next present skips the frame instead of waiting. The texture being read is left alone.
    let began = now();
    present_color(COLORS[2]);
    assert!(now() - began < frequency().get());
    assert_eq!(flying(), Some(3));
    assert_eq!(shared_colors(), [COLORS[2], COLORS[0]]);
    state(&dev, |st| {
        assert_eq!((interval(st).time.count(), interval(st).blocked.count()), (0, 0));
        assert_eq!(interval(st).skipped, 1);
    });

    READS.set(false);
    assert!(flight_ends(&dev));
    assert_eq!(shared_colors(), [COLORS[0], COLORS[2]]);
    state(&dev, |st| {
        assert_eq!(interval(st).last.frame.number, 3);
        assert_eq!((interval(st).skipped, interval(st).time.count()), (1, 1));
        assert_eq!(st.output().rung(), Some(Rung::Dxgi));
    });
}

#[test]
fn frame_in_flight_shown_during_wait() {
    let game = Game::boot_with(DisplayMode::Borderless, UNLINKED, None, |config| {
        // A tick lasts 100 ms, but drawing a frame should only take a few milliseconds.
        config.framerate.game_fps = NonZero::new(10);
    });
    let dev = game.create_device();
    // The first frame takes the longest.
    present(&dev).unwrap();
    assert!(flight_ends(&dev));

    present(&dev).unwrap();
    state(&dev, |st| {
        assert!(in_flight(st).is_some());
        assert_eq!(interval(st).time.count(), 0);
    });
    let began = now();
    tick();
    let woke = now();
    let shown = state(&dev, |st| {
        assert!(in_flight(st).is_none());
        assert_eq!(interval(st).time.count(), 1);
        interval(st).last.ended
    });
    assert!(
        shown - began < (woke - began) / 2,
        "shown {} clock ticks into a wait of {}",
        shown - began,
        woke - began
    );
}

#[test]
fn reset_and_release_with_frame_in_flight() {
    let game = Game::boot(DisplayMode::Borderless, UNLINKED);
    let dev = game.create_device();
    present(&dev).unwrap();
    state(&dev, |st| assert!(in_flight(st).is_some()));
    reset(&dev, FB).unwrap();
    state(&dev, |st| {
        assert!(in_flight(st).is_none());
        assert_eq!(st.output().rung(), Some(Rung::Dxgi));
    });

    tick();
    state(&dev, |st| assert!(st.presents.interval.is_none()));
    present(&dev).unwrap();
    state(&dev, |st| {
        assert_eq!(in_flight(st), Some(2));
    });
    assert_eq!(last_sender(), dev.as_raw());
    drop(dev);
    assert!(last_sender().is_null());
    assert!(!dummy_window_exists());
    tick();
}

#[test]
fn flip_model_refused_after_flip() {
    let game = Game::boot(DisplayMode::Borderless, UNLINKED);
    let dev = game.create_device();
    present(&dev).unwrap();
    assert!(flight_ends(&dev));
    state(&dev, |st| assert!(st.presents.flip_shown));
    present(&dev).unwrap();
    FLIP_MODEL.set(true);
    QUERIES.set(true);
    assert!(flight_ends(&dev)); // Detected by pacer

    let lost = |dev| {
        state(dev, |st| {
            assert_eq!(st.output().rung(), None);
            assert!(st.output().dummy().is_some());
        });
        assert_eq!(present(dev), Err(D3DERR_DEVICELOST));
    };

    lost(&dev);

    assert_eq!(reset(&dev, FB), Err(D3DERR_INVALIDCALL));
    lost(&dev);
    FLIP_MODEL.set(false);
    reset(&dev, FB).unwrap();
    assert_eq!(rung(&dev), Some(Rung::D3d9(Chain::FlipEx)));
    assert!(!dummy_window_exists());
    present(&dev).unwrap();
}

#[test]
fn flip_model_refused_before_first_frame() {
    let game = Game::boot(DisplayMode::Borderless, UNLINKED);
    let dev = game.create_device();
    FLIP_MODEL.set(true);
    // The larger framebuffer needs a new owned target. Refusing it takes the device off the DXGI rung.
    TARGETS.refuse_next(1);
    reset(&dev, LARGER_FB).unwrap();
    state(&dev, |st| {
        assert_eq!(st.output().rung(), Some(Rung::D3d9(Chain::Blit)));
        assert!(st.owned.is_some());
    });
    present(&dev).unwrap();
}

#[test]
fn presenter_failure_with_plan_refused() {
    let game = Game::boot(DisplayMode::Borderless, UNLINKED);
    let dev = game.create_device();
    present(&dev).unwrap();
    let bound = unsafe { dev.GetRenderTarget(0) }.unwrap();
    PLAN.set(true);
    QUERIES.set(true);
    assert!(flight_ends(&dev)); // Detected by pacer
    state(&dev, |st| {
        assert!(!st.presents.flip_shown);
        assert_eq!(st.output().rung(), Some(Rung::D3d9(Chain::Original)));
        assert!(st.owned.is_some());
    });
    let still_bound = unsafe { dev.GetRenderTarget(0) }.unwrap();
    assert_eq!(bound.as_raw(), still_bound.as_raw());
    for _ in 0..2 {
        present(&dev).unwrap();
    }
    state(&dev, |st| assert!(blitted(st)));
    reset(&dev, FB).unwrap();
    state(&dev, |st| {
        assert_eq!(st.output().rung(), Some(Rung::D3d9(Chain::Original)));
        assert!(st.owned.is_none());
    });
    present(&dev).unwrap();
}

#[test]
fn failed_follow() {
    let game = Game::boot(DisplayMode::Borderless, AS_SHIPPED);
    let dev = game.create_device();
    present(&dev).unwrap();
    game.resize(TALLER_CLIENT);
    RESETS.set(true);
    for shown in [2, 3] {
        assert_eq!(present(&dev), Err(D3DERR_DEVICELOST));
        state(&dev, |st| {
            assert_eq!(st.output().rung(), None);
            assert_eq!(st.presents.shown, shown);
        });
    }
    RESETS.set(false);
    reset(&dev, FB).unwrap();
    state(&dev, |st| {
        assert_eq!(st.output().rung(), Some(Rung::D3d9(Chain::FlipEx)));
        assert_eq!(st.settled.presentation.swap_chain.get(), TALLER_CLIENT);
    });
    present(&dev).unwrap();
}

#[test]
fn failed_reset() {
    let game = Game::boot(DisplayMode::Borderless, AS_SHIPPED);
    let dev = game.create_device();
    present(&dev).unwrap();
    RESETS.set(true);
    assert!(reset(&dev, FB).is_err());
    for _ in 0..2 {
        assert_eq!(present(&dev), Err(D3DERR_DEVICELOST));
        assert_eq!(rung(&dev), None);
    }
    RESETS.set(false);
    reset(&dev, FB).unwrap();
    assert_eq!(rung(&dev), Some(Rung::D3d9(Chain::FlipEx)));
    present(&dev).unwrap();
}

#[test]
fn failed_reset_with_presenter() {
    let game = Game::boot(DisplayMode::Borderless, UNLINKED);
    let dev = game.create_device();
    present(&dev).unwrap();
    assert_eq!(rung(&dev), Some(Rung::Dxgi));
    RESETS.set(true);
    assert_eq!(reset(&dev, FB), Err(D3DERR_DEVICELOST));
    state(&dev, |st| {
        assert_eq!(st.output().rung(), None);
        assert!(st.output().dummy().is_some());
    });
    assert_eq!(present(&dev), Err(D3DERR_DEVICELOST));

    RESETS.set(false);
    reset(&dev, FB).unwrap();
    assert_eq!(rung(&dev), Some(Rung::D3d9(Chain::FlipEx)));
    assert!(!dummy_window_exists());
    present(&dev).unwrap();
}

/// Checks that the window is given back to Direct3D 9 after the presenter fails, without the game noticing.
/// `fail` makes the presenter fail. `at_present` indicates whether a present detects it,
/// whose own frame is then shown through Direct3D 9. Otherwise, the pacer detects it.
fn check_presenter_failure(fail: fn(&Game), at_present: bool) {
    let game = Game::boot(DisplayMode::Borderless, UNLINKED);
    let dev = game.create_device();
    present(&dev).unwrap();
    let bound = unsafe { dev.GetRenderTarget(0) }.unwrap();

    fail(&game);
    let began = now();
    if at_present {
        present(&dev).unwrap();
    } else {
        assert!(flight_ends(&dev)); // Detected by pacer
    }
    // This does not wait for the lost frame until the timeout.
    assert!(now() - began < frequency().get());
    let shown = 1 + u64::from(at_present);
    state(&dev, |st| {
        assert_eq!(st.presents.shown, shown);
        assert_eq!(st.output().rung(), Some(Rung::D3d9(Chain::FlipEx)));
        // The demotion sized the swap chain for the window, so Direct3D 9 did not follow the window again.
        assert_eq!(Some(st.settled.presentation.swap_chain), st.window.client_size());
        assert_eq!(st.follow.resets.count(), 0);
        // A new run of presents has started. The present that found the failure is its first.
        let presents = st.presents.interval.as_ref().map(|interval| interval.time.count());
        assert_eq!(presents, at_present.then_some(0));
    });
    assert!(!dummy_window_exists());
    assert_eq!(swap_chain_window(&dev), game.hwnd);

    assert_eq!(back_buffer_size(&dev), FB);
    let still_bound = unsafe { dev.GetRenderTarget(0) }.unwrap();
    assert_eq!(bound.as_raw(), still_bound.as_raw());

    present(&dev).unwrap();
    state(&dev, |st| {
        assert_eq!(interval(st).time.count(), u32::from(at_present));
    });
    present(&dev).unwrap();
    assert_eq!(shown_presents(&dev), shown + 2);
}

#[test]
fn device_failure_at_present() {
    check_presenter_failure(|_| QUERIES.set(true), true);
}

#[test]
fn device_failure_at_pacing_point() {
    check_presenter_failure(|_| QUERIES.set(true), false);
}

#[test]
fn refused_present_at_present() {
    check_presenter_failure(|_| PRESENTS.set(true), true);
}

#[test]
fn refused_present_at_pacing_point() {
    check_presenter_failure(|_| PRESENTS.set(true), false);
}

#[test]
fn refused_copy() {
    check_presenter_failure(|_| COPIES.set(true), true);
}

#[test]
fn refused_resize() {
    check_presenter_failure(
        |game| {
            game.resize(TALLER_CLIENT);
            RESIZES.set(true);
        },
        true,
    );
}

#[test]
fn creation_with_target_refused_once() {
    let game = Game::boot(DisplayMode::Borderless, UNLINKED);
    TARGETS.refuse_next(1);
    let dev = game.create_device();
    assert_eq!(others_at_abandon(), Some(0));
    state(&dev, |st| {
        assert_eq!(st.output().rung(), Some(Rung::D3d9(Chain::FlipEx)));
        assert!(st.owned.is_some());
    });
    assert!(!dummy_window_exists());
    assert_eq!(swap_chain_window(&dev), game.hwnd);
    assert_eq!(back_buffer_size(&dev), FB);
    for _ in 0..3 {
        present(&dev).unwrap();
    }
    assert_eq!(shown_presents(&dev), 3);
}

#[test]
fn reset_with_target_refused_once() {
    let game = Game::boot(DisplayMode::Borderless, UNLINKED);
    let dev = game.create_device();
    present(&dev).unwrap();
    TARGETS.refuse_next(1);
    reset(&dev, FB).unwrap();
    state(&dev, |st| {
        assert_eq!(st.output().rung(), Some(Rung::Dxgi));
        assert!(st.owned.is_some());
    });
    reset(&dev, LARGER_FB).unwrap();
    state(&dev, |st| {
        assert_eq!(st.output().rung(), Some(Rung::D3d9(Chain::FlipEx)));
        assert_eq!(st.settled.targets.framebuffer.get(), LARGER_FB);
        assert!(st.owned.is_some());
    });
    assert!(!dummy_window_exists());
    assert_eq!(swap_chain_window(&dev), game.hwnd);
    assert_eq!(back_buffer_size(&dev), LARGER_FB);
    present(&dev).unwrap();
}

#[test]
fn creation_with_targets_refused() {
    let game = Game::boot(DisplayMode::Borderless, UNLINKED);
    TARGETS.set(true);
    let dev = game.create_device();
    assert_eq!(others_at_abandon(), Some(0));
    state(&dev, |st| {
        assert_eq!(st.output().rung(), Some(Rung::D3d9(Chain::Original)));
        assert!(st.owned.is_none());
    });
    assert!(!dummy_window_exists());
    assert_eq!(swap_chain_window(&dev), game.hwnd);
    assert_eq!(back_buffer_size(&dev), FB);

    assert!(unsafe { dev.GetDepthStencilSurface() }.is_ok());
    present(&dev).unwrap();
}

#[test]
fn creation_with_depth_buffer_refused() {
    let game = Game::boot(DisplayMode::Borderless, AS_SHIPPED);
    DEPTH.set(true);
    let dev = game.create_device();
    state(&dev, |st| {
        assert_eq!(st.output().rung(), Some(Rung::D3d9(Chain::Original)));
        assert!(st.owned.is_none());
    });
    assert!(unsafe { dev.GetDepthStencilSurface() }.is_ok());
    let both = (D3DCLEAR_TARGET | D3DCLEAR_ZBUFFER).cast_unsigned();
    unsafe { dev.Clear(0, null(), both, 0, 1., 0) }.unwrap();
    present(&dev).unwrap();
}

#[test]
fn reset_with_targets_refused_before_flip() {
    let game = Game::boot(DisplayMode::Borderless, AS_SHIPPED);
    let dev = game.create_device();
    state(&dev, |st| assert!(st.owned.is_some() && !st.presents.flip_shown));
    TARGETS.set(true);
    reset(&dev, LARGER_FB).unwrap();
    state(&dev, |st| {
        assert_eq!(st.output().rung(), Some(Rung::D3d9(Chain::Original)));
        assert!(st.owned.is_none());
        assert_eq!(st.settled.presentation.swap_chain.get(), LARGER_FB);
    });
    assert_eq!(back_buffer_size(&dev), LARGER_FB);
    assert!(unsafe { dev.GetDepthStencilSurface() }.is_ok());
    present(&dev).unwrap();

    game.resize(TALLER_CLIENT);
    present(&dev).unwrap();
    assert_eq!(swap_chain(&dev), LARGER_FB);
    TARGETS.set(false);
    reset(&dev, LARGER_FB).unwrap();
    state(&dev, |st| {
        assert_eq!(st.output().rung(), Some(Rung::D3d9(Chain::FlipEx)));
        assert!(st.owned.is_some());
    });
    assert_eq!(back_buffer_size(&dev), LARGER_FB);
    present(&dev).unwrap();
}

#[test]
fn unspecified_size_on_own_request() {
    let game = Game::boot(DisplayMode::Borderless, AS_SHIPPED);
    let dev = game.create_device();
    TARGETS.set(true);
    reset(&dev, LARGER_FB).unwrap();
    let mut pp = Game::request(Size { w: 0, h: 0 });
    unsafe { dev.Reset(&raw mut pp) }.unwrap();
    state(&dev, |st| {
        assert_eq!(st.output().rung(), Some(Rung::D3d9(Chain::Original)));
        assert_eq!(st.settled.targets.framebuffer.get(), back_buffer_size(&dev));
    });
    assert_eq!(
        Size { w: pp.BackBufferWidth, h: pp.BackBufferHeight },
        back_buffer_size(&dev)
    );
}

#[test]
fn reset_with_target_refused_after_flip() {
    let game = Game::boot(DisplayMode::Borderless, AS_SHIPPED);
    let dev = game.create_device();
    present(&dev).unwrap();
    state(&dev, |st| assert!(st.presents.flip_shown));
    TARGETS.refuse_next(1);
    assert_eq!(reset(&dev, LARGER_FB), Err(D3DERR_OUTOFVIDEOMEMORY));
    assert_eq!(rung(&dev), None);
    assert_eq!(present(&dev), Err(D3DERR_DEVICELOST));
    reset(&dev, LARGER_FB).unwrap();
    state(&dev, |st| {
        assert_eq!(st.output().rung(), Some(Rung::D3d9(Chain::FlipEx)));
        assert!(st.owned.is_some());
    });
    assert_eq!(back_buffer_size(&dev), LARGER_FB);
    present(&dev).unwrap();
}

#[test]
fn uncapped_presents_without_presenter() {
    let game = Game::boot_with(DisplayMode::Borderless, AS_SHIPPED, None, |config| {
        config.framerate.game_fps = None;
    });
    let dev = game.create_device();
    assert_eq!(rung(&dev), Some(Rung::D3d9(Chain::FlipEx)));
    let began = now();
    let presents = 200;
    for _ in 0..presents {
        present(&dev).unwrap();
    }
    let elapsed = now() - began;
    let shown = shown_presents(&dev);
    assert!(shown >= 1 && shown < presents, "{shown} of {presents}");

    // The two presents before the first pacing point are always shown.
    let most = max_refreshes(elapsed) + 2;
    assert!(shown <= most, "{shown} shown, at most {most} refreshes");
}

/// The maximum number of refreshes that a display could have made in `elapsed` clock ticks, with some margin.
/// Assumes a refresh rate of at most 240 Hz.
fn max_refreshes(elapsed: i64) -> u64 {
    let refresh = frequency().get() / 240;
    u64::try_from(elapsed / refresh).unwrap() + 2
}

/// Ends ticks for 100 ms, excluding the time taken by presents, and presents each drawn one. Returns the number of drawn ticks.
/// Checks that frames are spaced by the display and that they stand for every tick up to the last drawn one.
fn run_ticks(dev: &IDirect3DDevice9) -> u64 {
    let began = now();
    let mut until = began + clock_ticks(100);
    let mut ticks = 0;
    let mut drawn = 0;
    let mut stood_for = 0;
    let mut last_drawn = 0;
    while now() < until {
        ticks += 1;
        match tick() {
            Drawing::Drawn { ticks: frame_ticks } => {
                drawn += 1;
                stood_for += u64::from(frame_ticks.get());
                last_drawn = ticks;
                let presenting = now();
                present(dev).unwrap();
                until += now() - presenting;
            }
            Drawing::Skipped => {}
            Drawing::LeftToGame => panic!("frames are spaced"),
        }
    }
    let most = max_refreshes(now() - began);
    assert!(
        drawn >= 2 && drawn < ticks && drawn <= most,
        "{drawn} of {ticks}, {most} refreshes"
    );
    assert_eq!(stood_for, last_drawn);
    drawn
}

fn drawn(ticks: u32) -> Drawing {
    Drawing::Drawn { ticks: NonZero::new(ticks).unwrap() }
}

/// Ends ticks until one is not skipped. Returns the number of skipped ticks and the plan for the last one.
fn tick_until_drawn() -> (u32, Drawing) {
    zip(0.., repeat_with(tick))
        .find(|&(_, drawing)| !matches!(drawing, Drawing::Skipped))
        .unwrap()
}

/// Runs the first tick and shows its frame. The display's refresh rate is first read for this frame, so only later ones are spaced.
fn show_first_frame(dev: &IDirect3DDevice9) {
    assert_eq!(tick(), Drawing::LeftToGame);
    present(dev).unwrap();
}

#[test]
fn uncapped_ticks() {
    let game = Game::boot_with(DisplayMode::Borderless, UNLINKED, None, |config| {
        config.framerate.game_fps = None;
    });
    // Nothing is planned before there is a device.
    assert_eq!(tick(), Drawing::LeftToGame);
    let dev = game.create_device();
    assert_eq!(rung(&dev), Some(Rung::Dxgi));

    show_first_frame(&dev);
    assert_eq!(tick(), drawn(1));
    present(&dev).unwrap();

    let drawn = run_ticks(&dev);
    assert_eq!(shown_presents(&dev), 2 + drawn);

    // A present during a skipped tick is dropped.
    while !matches!(tick(), Drawing::Skipped) {
        present(&dev).unwrap();
    }
    let before = shown_presents(&dev);
    present(&dev).unwrap();
    assert_eq!(shown_presents(&dev), before);
}

#[test]
fn frame_spacing_after_leaving_dxgi() {
    let game = Game::boot_with(DisplayMode::Borderless, UNLINKED, None, |config| {
        config.framerate.game_fps = fps_for_8_ticks_per_refresh();
    });
    let dev = game.create_device();
    show_first_frame(&dev);
    assert_eq!(tick(), drawn(1));
    present(&dev).unwrap();
    assert_eq!(tick(), Drawing::Skipped);
    TARGETS.refuse_next(1);
    reset(&dev, LARGER_FB).unwrap();
    assert_eq!(rung(&dev), Some(Rung::D3d9(Chain::FlipEx)));
    // 1 tick was skipped before the reset.
    assert_eq!(tick_until_drawn(), (6, drawn(8)));
}

#[test]
fn forced_draw_for_photo() {
    // The object with the capture requests. Negative values mean that there is no request.
    static OBJECT: [AtomicI32; 10] = [const { AtomicI32::new(-1) }; 10];
    static POINTER: AtomicUsize = AtomicUsize::new(0);

    POINTER.store(OBJECT.as_ptr().expose_provenance(), Ordering::Relaxed);

    let captures = CaptureQueue {
        first: unsafe { ObjectField::new(static_va(&POINTER), 0) },
        slots: 1,
    };
    let game = Game::boot_with(DisplayMode::Borderless, UNLINKED, Some(captures), |config| {
        // At an uncapped rate, the plan would depend on the clock and thus on the speed of the machine.
        config.framerate.game_fps = fps_for_8_ticks_per_refresh();
    });
    let dev = game.create_device();
    show_first_frame(&dev);
    assert_eq!(tick(), drawn(1));
    present(&dev).unwrap();

    assert_eq!(tick(), Drawing::Skipped);
    OBJECT[0].store(0x1e, Ordering::Relaxed);
    assert!(test_read_draws());

    OBJECT[0].store(-1, Ordering::Relaxed);
    let shown = shown_presents(&dev);
    present(&dev).unwrap();
    assert_eq!(shown_presents(&dev), shown);
    assert_eq!(count_read(), 0);

    let (skipped, drawing) = tick_until_drawn();
    assert_eq!(drawing, drawn(skipped + 1));
}

#[test]
fn ticks_within_refresh_rate() {
    let game = Game::boot_with(DisplayMode::Borderless, UNLINKED, None, |config| {
        config.framerate.game_fps = NonZero::new(30);
    });
    let dev = game.create_device();
    for shown in 1..=5 {
        present(&dev).unwrap();
        assert_eq!(tick(), Drawing::LeftToGame);
        assert_eq!(shown_presents(&dev), shown);
    }
}

#[test]
fn ticks_with_drawing_interval() {
    let game = Game::boot_with(DisplayMode::Borderless, UNLINKED, None, |config| {
        config.framerate.game_fps = NonZero::new(30);
        config.framerate.draw_interval = NonZero::new(3).unwrap();
    });
    let dev = game.create_device();
    show_first_frame(&dev);
    let planned: Vec<_> = (0..7)
        .map(|_| {
            let drawing = tick();
            let before = shown_presents(&dev);
            present(&dev).unwrap();
            (drawing, shown_presents(&dev) - before)
        })
        .collect();
    assert_eq!(
        planned,
        [
            (drawn(1), 1),
            (Drawing::Skipped, 0),
            (Drawing::Skipped, 0),
            (drawn(3), 1),
            (Drawing::Skipped, 0),
            (Drawing::Skipped, 0),
            (drawn(3), 1),
        ]
    );
}

#[test]
fn popup_over_monitor_before_shown_frame() {
    let game = Game::boot(DisplayMode::Borderless, AS_SHIPPED);
    let monitor = window_monitor_rect(game.hwnd).unwrap();
    assert_ne!(monitor.size(), CLIENT);
    // This simulates a monitor whose size changed after the popup was put over it.
    let window = Rect { x: 0, y: 0, w: CLIENT.w, h: CLIENT.h };
    install_switch(game.hwnd, PlannedShape::Popup { rect: window, window, sized_dpi: DPI });
    let dev = game.create_device();
    assert_eq!(swap_chain(&dev), CLIENT);

    // The popup covers its monitor and the swap chain has its new size for the same frame.
    present(&dev).unwrap();
    assert_eq!(swap_chain(&dev), monitor.size());
}

#[test]
fn position_update_after_creation_and_reset() {
    /// The number of position updates that the game's procedure received and that change nothing.
    static UPDATES: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "system" fn game_procedure(hwnd: RawHwnd, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if msg == WM_WINDOWPOSCHANGING {
            let unchanged = SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
            // SAFETY: The message's `lParam` points to the proposed position.
            let proposed = unsafe { &*with_exposed_provenance::<WINDOWPOS>(lparam.cast_unsigned()) };
            if proposed.flags & unchanged == unchanged {
                UPDATES.fetch_add(1, Ordering::Relaxed);
            }
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    // Windows has no such surface to drop.
    if wine_version().is_none() {
        return;
    }
    let mut game = Game::boot(DisplayMode::Windowed, AS_SHIPPED);
    game.replace_window(
        w!("game with its own drawing"),
        Some(game_procedure),
        WS_POPUP | WS_VISIBLE,
        CLIENT,
    );
    let dev = game.create_device();
    assert_eq!(UPDATES.load(Ordering::Relaxed), 1);
    reset(&dev, FB).unwrap();
    assert_eq!(UPDATES.load(Ordering::Relaxed), 2);
}

#[test]
fn follow_after_dropped_present() {
    let game = Game::boot_with(DisplayMode::Borderless, UNLINKED, None, |config| {
        config.framerate.game_fps = NonZero::new(30);
        config.framerate.draw_interval = NonZero::new(3).unwrap();
    });
    let dev = game.create_device();
    show_first_frame(&dev);
    assert_eq!(tick(), drawn(1));
    present(&dev).unwrap();
    game.resize(TALLER_CLIENT);
    assert_eq!(tick(), Drawing::Skipped);
    present(&dev).unwrap();
    assert_eq!(swap_chain(&dev), CLIENT);
    assert_eq!(tick(), Drawing::Skipped);
    assert_eq!(tick(), drawn(3));
    present(&dev).unwrap();
    assert_eq!(swap_chain(&dev), TALLER_CLIENT);
}

#[test]
fn ticks_above_refresh_rate() {
    let game = Game::boot_with(DisplayMode::Borderless, UNLINKED, None, |config| {
        config.framerate.game_fps = NonZero::new(1000);
    });
    let dev = game.create_device();
    show_first_frame(&dev);

    let drawn = run_ticks(&dev);
    assert_eq!(shown_presents(&dev), 1 + drawn);
}

/// Whether the owned targets have a scaling pass.
fn has_pass(st: &DeviceState) -> bool {
    st.owned.as_ref().is_some_and(|owned| owned.pass.is_some())
}

/// Whether the last present was blitted.
fn blitted(st: &DeviceState) -> bool {
    interval(st).last.frame.blit_ok
}

#[test]
fn game_state_after_scale_pass() {
    let game = Game::boot(DisplayMode::Windowed, AS_SHIPPED);
    let dev = game.create_device();
    state(&dev, |st| {
        assert_eq!(st.output().rung(), Some(Rung::D3d9(Chain::FlipEx)));
        assert_eq!(st.settled.presentation.filter, Filter::Magnify);
        assert!(has_pass(st));
    });
    for fog in [true, false] {
        hostile(&dev, fog);
        unchanged_by(&dev, &format!("fog {fog}"), || present(&dev)).unwrap();
    }
    state(&dev, |st| assert!(has_pass(st) && blitted(st)));
}

#[test]
fn refused_client_size() {
    let game = Game::boot(DisplayMode::Borderless, AS_SHIPPED);
    let dev = game.create_device();
    present(&dev).unwrap();
    assert_eq!(swap_chain(&dev), CLIENT);

    game.resize(TALLER_CLIENT);
    RESETS.refuse_next(1);
    for _ in 0..2 {
        present(&dev).unwrap();
        assert_eq!(swap_chain(&dev), CLIENT);
    }
    assert_eq!(rung(&dev), Some(Rung::D3d9(Chain::FlipEx)));

    game.resize(LARGER_FB);
    present(&dev).unwrap();
    assert_eq!(swap_chain(&dev), LARGER_FB);
    game.resize(TALLER_CLIENT);
    present(&dev).unwrap();
    assert_eq!(swap_chain(&dev), TALLER_CLIENT);

    game.resize(LARGER_FB);
    RESETS.refuse_next(1);
    present(&dev).unwrap();
    assert_eq!(swap_chain(&dev), TALLER_CLIENT);

    game.resize(TALLER_CLIENT);
    present(&dev).unwrap();
    game.resize(LARGER_FB);
    present(&dev).unwrap();
    assert_eq!(swap_chain(&dev), LARGER_FB);

    game.resize(TALLER_CLIENT);
    RESETS.refuse_next(1);
    present(&dev).unwrap();
    assert_eq!(swap_chain(&dev), LARGER_FB);

    // A minimized window has no client area either.
    game.resize(Size { w: 0, h: 0 });
    present(&dev).unwrap();
    game.resize(TALLER_CLIENT);
    present(&dev).unwrap();
    assert_eq!(swap_chain(&dev), TALLER_CLIENT);
}

#[test]
fn scale_pass_creation_failure() {
    let game = Game::boot(DisplayMode::Borderless, AS_SHIPPED);
    SHADERS.set(true);
    let dev = game.create_device();
    state(&dev, |st| {
        assert_eq!(st.output().rung(), Some(Rung::D3d9(Chain::FlipEx)));
        assert!(st.owned.is_some());
        assert!(!has_pass(st));
    });
    for _ in 0..2 {
        present(&dev).unwrap();
    }
    state(&dev, |st| assert!(blitted(st)));
}

#[test]
fn scale_pass_draw_failure() {
    let game = Game::boot(DisplayMode::Borderless, AS_SHIPPED);
    let dev = game.create_device();
    present(&dev).unwrap();
    state(&dev, |st| assert!(has_pass(st)));
    DRAWS.set(true);
    present(&dev).unwrap();
    state(&dev, |st| assert!(!has_pass(st) && blitted(st)));
    DRAWS.set(false);
    present(&dev).unwrap();
    state(&dev, |st| assert!(!has_pass(st) && blitted(st)));
}
