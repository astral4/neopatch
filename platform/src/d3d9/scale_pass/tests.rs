//! Tests of the scaling pass on a real Direct3D 9Ex device. `crate::d3d9::tests` covers whole devices that present through the pass.

use super::ScalePass;
use crate::d3d9::failure::made;
use crate::d3d9::test_support::{
    PICTURE, back_buffer, check_lines, check_picture, device, direct3d, game_window, hostile, lines, owned_target,
    pattern, placed, read_target, tolerance, unchanged_by, worst,
};
use neopatch_policy::config::Scaling;
use neopatch_policy::display::{Filter, Presentation, Size};
use std::ptr::null_mut;
use windows::Win32::Graphics::Direct3D9::{
    D3DFMT_D16, D3DFMT_X8R8G8B8, D3DMULTISAMPLE_NONE, IDirect3DDevice9Ex, IDirect3DSurface9,
};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow;

/// A pass on its own device for an owned target that holds a picture.
struct Bench {
    hwnd: HWND,
    dev: IDirect3DDevice9Ex,
    source: Vec<u32>,
    owned: IDirect3DSurface9,
    pass: ScalePass,
}

impl Bench {
    /// A bench whose target holds [`pattern`].
    fn new() -> Self {
        Self::holding(pattern(PICTURE))
    }

    /// A bench whose target holds `source`, a [`PICTURE`]-sized picture.
    fn holding(source: Vec<u32>) -> Self {
        let hwnd = game_window(Size { w: 320, h: 240 });
        let dev = device(&direct3d(), hwnd, hwnd, PICTURE);
        let owned = owned_target(&dev, PICTURE, D3DFMT_X8R8G8B8, &source);
        let pass = ScalePass::new(&dev, &owned).unwrap();
        Self { hwnd, dev, source, owned, pass }
    }

    /// Draws the picture into a back buffer according to `p`. Returns the back buffer's pixels.
    fn draw(&self, p: &Presentation) -> Vec<u32> {
        let swap = p.swap_chain.get();
        let bb = back_buffer(&self.dev, swap);
        unsafe { self.pass.draw(&self.dev, &bb, p) }.unwrap();
        read_target(&self.dev, &bb, swap)
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.hwnd) };
    }
}

#[test]
fn pass_drawing() {
    let bench = Bench::new();
    check_picture(&bench.source, |p| bench.draw(p));
}

#[test]
fn pass_line_brightness() {
    let bench = Bench::holding(lines(PICTURE));
    check_lines(|p| bench.draw(p));
}

#[test]
fn pass_with_hostile_state() {
    let bench = Bench::new();
    let dev = &bench.dev;
    let Size { w: width, h: height } = PICTURE;
    let depth = made(|depth| unsafe {
        dev.CreateDepthStencilSurface(
            width,
            height,
            D3DFMT_D16,
            D3DMULTISAMPLE_NONE,
            0,
            false,
            depth,
            null_mut(),
        )
    })
    .unwrap();
    unsafe {
        dev.SetRenderTarget(0, &bench.owned).unwrap();
        dev.SetDepthStencilSurface(&depth).unwrap();
    }

    for fog in [true, false] {
        for (swap, scaling, filter) in [
            (Size { w: 128, h: 96 }, Scaling::Fit, Filter::Integer),
            (Size { w: 144, h: 108 }, Scaling::Fit, Filter::Magnify),
            (Size { w: 96, h: 40 }, Scaling::Stretch, Filter::Minify),
        ] {
            let p = placed(swap, scaling);
            assert_eq!(p.filter, filter, "{swap}");
            hostile(dev, fog);
            let shown = unchanged_by(dev, &format!("fog {fog}, {swap}"), || bench.draw(&p));
            let (gap, x, y) = worst(&shown, &bench.source, &p);
            assert!(
                gap <= tolerance(filter),
                "fog {fog}, {swap}: off by {gap} at {x},{y} of {}",
                p.blit
            );
        }
    }
}

#[test]
fn state_after_failed_draw() {
    let bench = Bench::new();
    let dev = &bench.dev;
    unsafe { dev.SetRenderTarget(0, &bench.owned) }.unwrap();

    hostile(dev, true);
    let swap = Size { w: 144, h: 108 };
    let p = placed(swap, Scaling::Fit);
    let bb = back_buffer(&bench.dev, swap);
    // The pass cannot begin its own scene inside of another.
    unsafe { dev.BeginScene() }.unwrap();
    let drawn = unchanged_by(dev, "a draw refused its scene", || unsafe {
        bench.pass.draw(&bench.dev, &bb, &p)
    });
    unsafe { dev.EndScene() }.unwrap();
    assert_eq!(drawn.map_err(|failure| failure.stage), Err("draw"));
}
