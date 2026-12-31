//! Tests of the presenter's parts on real devices. Wine's Direct3D 9 cannot share surfaces, so each half is tested alone.
//! `crate::d3d9::tests` covers whole devices that use a presenter.

use super::bridge::{Picture, Target9};
use super::scaler::{Gpu, Scaler, System};
use super::{DummyWindow, window_for};
use crate::d3d9::device_window::DeviceWindow;
use crate::d3d9::test_support::{
    PICTURE, check_lines, check_picture, device, direct3d, game_window, lines, owned_target, pattern, read_target,
};
use crate::system::wine_version;
use neopatch_policy::display::{NonEmptySize, Presentation, Size};
use std::mem::DropGuard;
use std::ptr::{null_mut, without_provenance_mut};
use std::sync::mpsc::{TryRecvError, channel};
use std::thread::spawn;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D9::{D3DFMT_R5G6B5, D3DFMT_X8R8G8B8};
use windows_sys::Win32::Foundation::HWND as RawHwnd;
use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyWindow, GetMessageW, MSG, PostMessageW};

/// The Direct3D 11 half on a real window.
struct Bench {
    scaler: Scaler,
    /// Destroyed when dropped.
    _window: DropGuard<RawHwnd, fn(RawHwnd)>,
}

impl Bench {
    fn new() -> Self {
        let size = NonEmptySize::new(Size { w: 640, h: 480 }).unwrap();
        let window: DropGuard<_, fn(_)> = DropGuard::new(game_window(size.get()), |hwnd| unsafe {
            DestroyWindow(hwnd);
        });
        let system = System::find(&direct3d(), 0).expect("the system has what a presenter takes");
        let gpu = Gpu::new(&system).unwrap();
        let scaler = Scaler::new(gpu, HWND(*window), size).unwrap();
        Self { scaler, _window: window }
    }

    /// A [`PICTURE`]-sized picture that holds `pixels`.
    fn picture(&self, pixels: &[u32]) -> Picture {
        Picture::own(self.scaler.gpu().device(), PICTURE, pixels).unwrap()
    }

    /// Resizes the swap chain to `p`'s and draws `picture` according to `p`. Returns the back buffer's pixels.
    fn draw(&mut self, picture: &Picture, p: &Presentation) -> Vec<u32> {
        self.scaler.resize(p.swap_chain).unwrap();
        assert_eq!(self.scaler.size(), p.swap_chain);
        self.scaler.draw(picture, p);
        self.scaler.read_back()
    }
}

#[test]
fn scaler_drawing_and_present() {
    let source = pattern(PICTURE);
    let mut bench = Bench::new();
    let picture = bench.picture(&source);
    check_picture(&source, |p| bench.draw(&picture, p));

    let scaler = &bench.scaler;
    scaler.mark_read();
    assert_eq!(scaler.wait_read(), Ok(()));
    let presented = scaler.present();
    assert!(presented.is_ok(), "{presented:?}");
}

#[test]
fn scaler_line_brightness() {
    let mut bench = Bench::new();
    let picture = bench.picture(&lines(PICTURE));
    check_lines(|p| bench.draw(&picture, p));
}

#[test]
fn bridge_copy_and_wait() {
    let d3d = direct3d();
    let hwnd = game_window(Size { w: 320, h: 240 });
    let dummy = DummyWindow::create().unwrap();
    let dev = device(&d3d, hwnd, dummy.hwnd(), DummyWindow::SIZE.get());
    let fb = Size { w: 64, h: 48 };
    let source = pattern(fb);
    let (target, shared) = Target9::create(&dev, fb, D3DFMT_X8R8G8B8).unwrap();
    assert!(target.matches(fb, D3DFMT_X8R8G8B8) && !target.matches(Size { w: 48, h: 64 }, D3DFMT_X8R8G8B8));
    if wine_version().is_some() {
        assert_eq!(
            shared, None,
            "Wine's Direct3D 9 started sharing; the presenter may run there now"
        );
    }

    // The unused byte of each pixel may differ.
    let rt = owned_target(&dev, fb, D3DFMT_X8R8G8B8, &source);
    target.copy(&dev, &rt).unwrap();
    assert_eq!(target.wait(), Ok(()));
    assert_eq!(target.done(), Ok(true));
    let copied = read_target(&dev, target.surface(), fb);
    let rgb = |pixels: &[_]| pixels.iter().map(|p| p & 0x00ff_ffff).collect::<Vec<_>>();
    assert_eq!(rgb(&copied), rgb(&source));

    // Widening 5 bits of red to 8 may not give full red on every driver.
    let rt = owned_target(&dev, fb, D3DFMT_R5G6B5, &vec![0xf800u16; (fb.w * fb.h) as usize]);
    target.copy(&dev, &rt).unwrap();
    assert_eq!(target.wait(), Ok(()));
    for pixel in read_target(&dev, target.surface(), fb) {
        assert!(
            pixel & 0x00ff_ffff >= 0x00f8_0000 && pixel.trailing_zeros() >= 16,
            "{pixel:#010x}"
        );
    }
    drop((rt, target, dev, dummy));
    unsafe { DestroyWindow(hwnd) };
}

#[test]
fn presenter_window_choice() {
    let hwnd = game_window(Size { w: 320, h: 240 });
    let other = game_window(Size { w: 64, h: 64 });
    let window = |focus, w| window_for(DeviceWindow::new(focus, w)).map_err(|failure| failure.stage);
    assert_eq!(window(hwnd, null_mut()), Ok(HWND(hwnd)));
    assert_eq!(window(hwnd, hwnd), Ok(HWND(hwnd)));
    assert_eq!(window(null_mut(), hwnd), Ok(HWND(hwnd)));
    assert_eq!(window(hwnd, other), Ok(HWND(other)));
    assert_eq!(window(null_mut(), null_mut()), Err("window"));

    // The other thread's window exists until `done` is dropped.
    let (send, receive) = channel();
    let (done, wait) = channel::<()>();
    let owner = spawn(move || {
        let theirs = game_window(Size { w: 64, h: 64 });
        send.send(theirs.addr()).expect("the test waits for the window");
        let mut msg = MSG::default();
        while !matches!(wait.try_recv(), Err(TryRecvError::Disconnected))
            && unsafe { GetMessageW(&raw mut msg, null_mut(), 0, 0) } > 0
        {}
        unsafe { DestroyWindow(theirs) };
    });
    let theirs = without_provenance_mut(receive.recv().expect("the other thread made a window"));
    assert_eq!(window(theirs, null_mut()), Err("window_thread"));

    drop(done);
    // This wakes the other thread's message loop.
    unsafe { PostMessageW(theirs, 0, 0, 0) };
    owner.join().unwrap();
    unsafe { DestroyWindow(hwnd) };
    unsafe { DestroyWindow(other) };
}
