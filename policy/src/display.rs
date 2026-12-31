//! Window geometry and letterboxing for display modes.

use crate::config::Scaling;
use std::array::from_fn as array_from_fn;
use std::cmp::{max, min};
use std::fmt::{Display, Formatter, Result as FmtResult};
use std::num::NonZero;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub w: u32,
    pub h: u32,
}

impl Size {
    /// The width and height as `i32`.
    #[must_use]
    pub fn to_i32(self) -> (i32, i32) {
        let side = |n| i32::try_from(n).unwrap_or(i32::MAX);
        (side(self.w), side(self.h))
    }
}

impl Display for Size {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        write!(f, "{}x{}", self.w, self.h)
    }
}

/// A size where neither dimension is 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NonEmptySize {
    pub w: NonZero<u32>,
    pub h: NonZero<u32>,
}

impl NonEmptySize {
    #[must_use]
    pub const fn new(size: Size) -> Option<Self> {
        match (NonZero::new(size.w), NonZero::new(size.h)) {
            (Some(w), Some(h)) => Some(Self { w, h }),
            _ => None,
        }
    }

    /// `size`, with a dimension of 0 raised to 1.
    #[must_use]
    pub fn at_least_1x1(size: Size) -> Self {
        let raised = |n| NonZero::new(n).unwrap_or(NonZero::<u32>::MIN);
        Self { w: raised(size.w), h: raised(size.h) }
    }

    #[must_use]
    pub const fn get(self) -> Size {
        Size { w: self.w.get(), h: self.h.get() }
    }

    /// Whether this size fits inside `room`.
    fn fits(self, room: Self) -> bool {
        self.w <= room.w && self.h <= room.h
    }

    /// The largest size with this aspect ratio inside `target`, in integer arithmetic.
    fn scaled_to_fit(self, target: Self) -> Self {
        let [fw, fh, tw, th] = [self.w, self.h, target.w, target.h]
            .map(NonZero::<u64>::from)
            .map(NonZero::get);
        let (w, h) = if tw * fh <= th * fw {
            (target.w, proportional(target.w, self.h, self.w))
        } else {
            (proportional(target.h, self.w, self.h), target.h)
        };
        Self { w, h }
    }
}

impl Display for NonEmptySize {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        self.get().fmt(f)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    #[must_use]
    pub const fn size(self) -> Size {
        Size { w: self.w, h: self.h }
    }

    /// The left, top, right, and bottom edges as `i32`.
    #[must_use]
    pub fn edges(self) -> (i32, i32, i32, i32) {
        let (w, h) = self.size().to_i32();
        (self.x, self.y, self.x.saturating_add(w), self.y.saturating_add(h))
    }

    /// The rectangle moved into `area` on each axis where it lies entirely outside it.
    /// The size is unchanged, so a rectangle larger than `area` overhangs the far side.
    ///
    /// The system does this with a window placement not on any monitor, `area` being the nearest monitor's work area.
    #[must_use]
    pub fn to_onscreen(self, area: Self) -> Self {
        let onscreen = |near, far, size, area_near, area_far: i32| {
            if far <= area_near {
                area_near
            } else if near >= area_far {
                area_far.saturating_sub(size)
            } else {
                near
            }
        };

        let (left, top, right, bottom) = self.edges();
        let (area_left, area_top, area_right, area_bottom) = area.edges();
        let (w, h) = self.size().to_i32();
        Self {
            x: onscreen(left, right, w, area_left, area_right),
            y: onscreen(top, bottom, h, area_top, area_bottom),
            ..self
        }
    }
}

impl Display for Rect {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        write!(f, "{}+{}+{}", self.size(), self.x, self.y)
    }
}

/// Everything that the place of the windowed-mode window depends on.
#[derive(Clone, Copy)]
pub struct WindowInputs {
    pub width: Option<NonZero<u32>>,
    pub height: Option<NonZero<u32>>,
    /// The size that the frame adds to the client area. Zero for a frameless window.
    pub frame: Size,
    pub position: Option<(i32, i32)>,
    pub framebuffer: NonEmptySize,
    /// The work area of the window's monitor; i.e. the space without the taskbar. `None` if unknown.
    pub work_area: Option<Rect>,
}

impl WindowInputs {
    /// Room for the windowed-mode client area on the monitor.
    /// Returns `None` if the work area is unknown or completely filled by the frame.
    #[must_use]
    pub fn window_room(&self) -> Option<NonEmptySize> {
        let work = self.work_area?;
        let frame = self.frame;
        let border = frame_border(frame);
        let w = work.w.checked_sub(frame.w.saturating_sub(border.saturating_mul(2)))?;
        let h = work.h.checked_sub(frame.h.saturating_sub(border))?;
        NonEmptySize::new(Size { w, h })
    }

    /// The windowed-mode client size.
    #[must_use]
    pub fn windowed_size(&self) -> WindowedSize {
        WindowedSize::new(self.framebuffer, self.width, self.height, self.window_room())
    }

    /// The outer rectangle of the windowed-mode window. Without a configured position, it is centered in the work area,
    /// or at the screen's origin if the work area is unknown.
    #[must_use]
    pub fn outer_rect(&self) -> Rect {
        let client = self.windowed_size().client.get();
        let (w, h) = (
            client.w.saturating_add(self.frame.w),
            client.h.saturating_add(self.frame.h),
        );
        let centered = |area: Rect| {
            let border = i32::try_from(frame_border(self.frame)).unwrap_or(0);
            (
                area.x.saturating_add(max(center(area.w, w), -border)),
                area.y.saturating_add(max(center(area.h, h), 0)),
            )
        };
        let (x, y) = self.position.or(self.work_area.map(centered)).unwrap_or((0, 0));
        Rect { x, y, w, h }
    }
}

/// The width of the sizing border of a frame that adds `extent` to the client area.
/// The frame adds one border on each side of the client area.
#[must_use]
pub const fn frame_border(extent: Size) -> u32 {
    extent.w / 2
}

/// The windowed client size chosen by [`WindowInputs::windowed_size`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowedSize {
    /// What the configuration asks for.
    pub asked: NonEmptySize,
    /// What the window gets.
    pub client: NonEmptySize,
}

impl WindowedSize {
    /// The client size requested by `width` and `height`, with a framebuffer of `fb` on a monitor with `room` for it.
    ///
    /// A size that does not fit is replaced with the largest one that does. This has the requested shape if both dimensions are given.
    /// Otherwise, it has the framebuffer's exact shape instead of the requested size's rounded one, so the picture has no bars.
    fn new(
        fb: NonEmptySize,
        width: Option<NonZero<u32>>,
        height: Option<NonZero<u32>>,
        room: Option<NonEmptySize>,
    ) -> Self {
        let asked = match (width, height) {
            (Some(w), Some(h)) => NonEmptySize { w, h },
            (Some(w), None) => NonEmptySize { w, h: proportional(w, fb.h, fb.w) },
            (None, Some(h)) => NonEmptySize { w: proportional(h, fb.w, fb.h), h },
            (None, None) => fb,
        };
        let shape = if width.is_some() && height.is_some() { asked } else { fb };
        let client = room
            .filter(|&r| !asked.fits(r))
            .map_or(asked, |r| shape.scaled_to_fit(r));
        Self { asked, client }
    }
}

/// `n * num / den` rounded to the nearest positive number.
fn proportional(n: NonZero<u32>, num: NonZero<u32>, den: NonZero<u32>) -> NonZero<u32> {
    let [n, num, den] = [n, num, den].map(NonZero::<u64>::from).map(NonZero::get);
    NonZero::new(narrow((n * num + den / 2) / den)).unwrap_or(NonZero::<u32>::MIN)
}

fn narrow(v: u64) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// How the framebuffer is shown to the swap chain.
#[derive(Clone, Copy)]
pub struct Presentation {
    /// The back buffer size of the swap chain that shows the frames.
    pub swap_chain: NonEmptySize,
    /// The framebuffer blit location inside the swap chain.
    pub blit: Rect,
    pub filter: Filter,
    /// Scaling shader values.
    pub sampling: Sampling,
}

impl Presentation {
    /// The location, filter, and shader values for blitting a `fb`-sized framebuffer in a `swap_chain`-sized back buffer.
    #[must_use]
    pub fn new(swap_chain: NonEmptySize, fb: NonEmptySize, scaling: Scaling) -> Self {
        let target = swap_chain.get();
        let whole = min(target.w / fb.w, target.h / fb.h);
        let Size { w, h } = match scaling {
            Scaling::Stretch => target,
            Scaling::Integer if whole >= 1 => Size { w: fb.w.get() * whole, h: fb.h.get() * whole },
            Scaling::Fit | Scaling::Integer => fb.scaled_to_fit(swap_chain).get(),
        };
        let blit = Rect {
            x: center(target.w, w),
            y: center(target.h, h),
            w,
            h,
        };
        let filter = if w % fb.w == 0 && h % fb.h == 0 {
            Filter::Integer
        } else if w >= fb.w.get() && h >= fb.h.get() {
            Filter::Magnify
        } else {
            Filter::Minify
        };
        Self {
            swap_chain,
            blit,
            filter,
            sampling: Sampling::new(fb, Size { w, h }, filter),
        }
    }

    /// Whether the blit leaves part of the swap chain uncovered.
    #[must_use]
    pub fn has_bars(&self) -> bool {
        self.blit.size() != self.swap_chain.get()
    }
}

/// How the blit's rectangle scales the framebuffer, which decides how a renderer filters the picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    /// Each axis scales by a whole factor.
    Integer,
    /// Neither axis shrinks and some axis scales by a non-whole factor.
    Magnify,
    /// Some axis shrinks.
    Minify,
}

impl Filter {
    /// Whether a swap chain pixel can cover more than one framebuffer pixel (i.e. shows a blend of them).
    #[must_use]
    pub const fn blends(self) -> bool {
        !matches!(self, Self::Integer)
    }
}

/// Scaling shader values for drawing a framebuffer.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Sampling {
    /// The framebuffer's size.
    size: [f32; 4],
    /// The center of each span relative to the pixel's center, in texels.
    offset: [f32; 4],
    /// 1 divided by the length of a span in texels.
    slope: [f32; 4],
    /// The size of a texel in texture coordinates.
    texel: [f32; 4],
    /// The distance from a texel's edge to the center of the texel before it, in texture coordinates.
    shift: [f32; 4],
}

impl Sampling {
    /// The values for drawing a framebuffer of size `fb` at the size `blit` with `filter`.
    fn new(fb: NonEmptySize, blit: Size, filter: Filter) -> Self {
        let both = |[x, y]: [_; _]| [x, y, x, y];

        #[expect(clippy::cast_precision_loss, reason = "sizes are small enough to be exact")]
        let [size, blit] = [fb.get(), blit].map(|s| [s.w as f32, s.h as f32]);
        let (spans, apart) = match filter {
            Filter::Integer | Filter::Magnify => (1., 0.),
            Filter::Minify => (2., 0.5),
        };
        let span = [size[0] / blit[0] / spans, size[1] / blit[1] / spans];
        let [x, y] = span.map(|s| s * apart);
        let texel = size.map(f32::recip);

        Self {
            size: both(size),
            offset: [-x, -y, x, y],
            slope: both(span.map(f32::recip)),
            texel: both(texel),
            shift: both(texel.map(|t| -0.5 * t)),
        }
    }

    /// What the shaders interpolate at `(x, y)` of the blit.
    #[must_use]
    pub fn at(&self, x: f32, y: f32) -> [f32; 4] {
        let at = [x, y, x, y];
        array_from_fn(|i| at[i] * self.size[i] + self.offset[i])
    }
}

fn center(outer: u32, inner: u32) -> i32 {
    i32::try_from((i64::from(outer) - i64::from(inner)) / 2).unwrap_or(0)
}

/// Mouse actions on a frameless window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grip {
    /// The window is moved by this point, acting as a caption.
    Move,
    Left,
    Right,
    Top,
    TopLeft,
    TopRight,
    Bottom,
    BottomLeft,
    BottomRight,
}

/// The sizing border of a frameless window, which acts like that of a framed window.
#[derive(Clone, Copy)]
pub struct SizingBorder {
    pub width: u32,
    /// How far each corner reaches along the window's edges.
    pub corner: Size,
}

impl SizingBorder {
    /// The size of the smallest window whose corners do not overlap.
    #[must_use]
    pub const fn min_window(self) -> Size {
        Size { w: 2 * self.corner.w, h: 2 * self.corner.h }
    }

    /// The mouse action at the point (`x`, `y`) of a frameless window whose rectangle is `window`.
    /// Returns `None` if the point is outside the rectangle.
    #[must_use]
    pub fn grip(self, window: Rect, x: i32, y: i32) -> Option<Grip> {
        let [left, top, x, y] = [window.x, window.y, x, y].map(i64::from);
        let [width, height, border, reach_x, reach_y] =
            [window.w, window.h, self.width, self.corner.w, self.corner.h].map(i64::from);
        let (right, bottom) = (left + width, top + height);

        if x < left || x >= right || y < top || y >= bottom {
            return None;
        }

        let along_x = |near, far, middle| {
            if x < left + reach_x {
                near
            } else if x >= right - reach_x {
                far
            } else {
                middle
            }
        };
        let along_y = |near, far, middle| {
            if y < top + reach_y {
                near
            } else if y >= bottom - reach_y {
                far
            } else {
                middle
            }
        };

        Some(if y < top + border {
            along_x(Grip::TopLeft, Grip::TopRight, Grip::Top)
        } else if y >= bottom - border {
            along_x(Grip::BottomLeft, Grip::BottomRight, Grip::Bottom)
        } else if x < left + border {
            along_y(Grip::TopLeft, Grip::BottomLeft, Grip::Left)
        } else if x >= right - border {
            along_y(Grip::TopRight, Grip::BottomRight, Grip::Right)
        } else {
            Grip::Move
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Filter, Grip, NonEmptySize, Presentation, Rect, Size, SizingBorder, WindowInputs, WindowedSize};
    use crate::config::Scaling;
    use std::iter::zip;
    use std::num::NonZero;

    const FB: NonEmptySize = fb(640, 480);
    const FHD: Rect = Rect { x: 0, y: 0, w: 1920, h: 1080 };
    const FHD_ROOM: NonEmptySize = fb(1914, 1049);
    const FRAME: Size = Size { w: 6, h: 31 };
    const FRAMELESS: Size = Size { w: 0, h: 0 };
    const BORDER: SizingBorder = SizingBorder { width: 8, corner: Size { w: 8, h: 8 } };

    fn inputs() -> WindowInputs {
        WindowInputs {
            width: NonZero::new(1280),
            height: None,
            frame: FRAMELESS,
            position: None,
            framebuffer: FB,
            work_area: None,
        }
    }

    const fn nz(n: u32) -> NonZero<u32> {
        NonZero::new(n).unwrap()
    }

    const fn fb(w: u32, h: u32) -> NonEmptySize {
        NonEmptySize::new(Size { w, h }).unwrap()
    }

    #[test]
    #[rustfmt::skip]
    fn framebuffer_scaling() {
        let rect = |x, y, w, h| Rect { x, y, w, h };
        for (target, framebuffer, scaling, blit, filter) in [
            ((1920, 1080), (640, 480), Scaling::Fit, rect(240, 0, 1440, 1080), Filter::Magnify),
            ((1920, 1080), (640, 480), Scaling::Integer, rect(320, 60, 1280, 960), Filter::Integer),
            ((1920, 1080), (640, 480), Scaling::Stretch, rect(0, 0, 1920, 1080), Filter::Magnify),
            ((1920, 1200), (640, 480), Scaling::Fit, rect(160, 0, 1600, 1200), Filter::Magnify),
            ((800, 1200), (640, 480), Scaling::Fit, rect(0, 300, 800, 600), Filter::Magnify),
            ((1280, 960), (640, 480), Scaling::Fit, rect(0, 0, 1280, 960), Filter::Integer),
            ((2560, 1440), (640, 480), Scaling::Stretch, rect(0, 0, 2560, 1440), Filter::Integer),
            ((2560, 1440), (1280, 960), Scaling::Stretch, rect(0, 0, 2560, 1440), Filter::Magnify),
            ((1024, 600), (1280, 960), Scaling::Stretch, rect(0, 0, 1024, 600), Filter::Minify),
            ((2560, 600), (1280, 960), Scaling::Stretch, rect(0, 0, 2560, 600), Filter::Minify),
            ((1280, 960), (640, 480), Scaling::Stretch, rect(0, 0, 1280, 960), Filter::Integer),
            ((1000, 700), (640, 480), Scaling::Integer, rect(180, 110, 640, 480), Filter::Integer),
            ((1024, 768), (1280, 960), Scaling::Integer, rect(0, 0, 1024, 768), Filter::Minify),
            ((800, 600), (800, 600), Scaling::Fit, rect(0, 0, 800, 600), Filter::Integer),
            ((800, 600), (800, 600), Scaling::Integer, rect(0, 0, 800, 600), Filter::Integer),
            ((800, 600), (800, 600), Scaling::Stretch, rect(0, 0, 800, 600), Filter::Integer),
            ((1, 1), (3, 1), Scaling::Fit, rect(0, 0, 1, 1), Filter::Minify),
        ] {
            let target = fb(target.0, target.1);
            let framebuffer = fb(framebuffer.0, framebuffer.1);
            let p = Presentation::new(target, framebuffer, scaling);
            assert_eq!(
                (p.swap_chain, p.blit, p.filter),
                (target, blit, filter),
                "{target} {framebuffer} {scaling:?}"
            );
        }
    }

    #[test]
    fn letterbox_bars() {
        let bars = |target, framebuffer, scaling| Presentation::new(target, framebuffer, scaling).has_bars();

        assert!(!bars(fb(800, 600), FB, Scaling::Fit));
        assert!(bars(fb(1920, 1080), FB, Scaling::Fit));
        assert!(!bars(fb(1920, 1080), FB, Scaling::Stretch));
        assert!(bars(fb(800, 600), fb(799, 600), Scaling::Integer));
    }

    #[test]
    fn sampling_values() {
        let sampling = |target, framebuffer| {
            let p = Presentation::new(target, framebuffer, Scaling::Stretch);
            (p.filter, p.sampling)
        };
        let close = |got, want: [f64; _]| {
            assert!(
                zip(&got, want).all(|(&g, w)| (f64::from(g) - w).abs() <= 1e-6 * w.abs().max(1.)),
                "{got:?} != {want:?}"
            );
        };

        let (filter, s) = sampling(fb(1440, 1080), FB);
        assert_eq!(filter, Filter::Magnify);
        close(s.size, [640., 480., 640., 480.]);
        close(s.offset, [0.; 4]);
        close(s.slope, [2.25; 4]);
        close(s.texel, [1. / 640., 1. / 480., 1. / 640., 1. / 480.]);
        close(s.shift, [-1. / 1280., -1. / 960., -1. / 1280., -1. / 960.]);

        let (filter, s) = sampling(fb(1024, 768), fb(1280, 960));
        assert_eq!(filter, Filter::Minify);
        close(s.offset, [-0.3125, -0.3125, 0.3125, 0.3125]);
        close(s.slope, [1.6; 4]);

        let (filter, s) = sampling(fb(96, 40), fb(64, 48));
        assert_eq!(filter, Filter::Minify);
        close(s.offset, [-1. / 6., -0.3, 1. / 6., 0.3]);
        close(s.slope, [3., 5. / 3., 3., 5. / 3.]);
        close(s.at(1., 0.), [64. - 1. / 6., -0.3, 64. + 1. / 6., 0.3]);

        let (filter, s) = sampling(fb(1280, 960), FB);
        assert_eq!(filter, Filter::Integer);
        close(s.at(0., 0.), [0.; 4]);
        close(s.at(1., 1.), [640., 480., 640., 480.]);
    }

    #[test]
    fn rect_to_onscreen() {
        let area = Rect { x: 0, y: 40, w: 1920, h: 1040 };
        let window = |x, y| Rect { x, y, w: 640, h: 480 };
        for shown in [
            window(100, 100),
            window(-639, 100),
            window(1919, 100),
            window(100, -439),
            window(100, 1079),
        ] {
            assert_eq!(shown.to_onscreen(area), shown);
        }

        assert_eq!(window(2500, 100).to_onscreen(area), window(1280, 100));
        assert_eq!(window(-3000, 100).to_onscreen(area), window(0, 100));
        assert_eq!(window(100, 2000).to_onscreen(area), window(100, 600));
        assert_eq!(window(100, -1000).to_onscreen(area), window(100, 40));
        assert_eq!(window(1920, 100).to_onscreen(area), window(1280, 100));
        assert_eq!(window(-640, 100).to_onscreen(area), window(0, 100));
        assert_eq!(window(30_000, 30_000).to_onscreen(area), window(1280, 600));
        assert_eq!(window(-32_000, -32_000).to_onscreen(area), window(0, 40));

        let wide = Rect { x: 5000, y: 100, w: 2560, h: 480 };
        assert_eq!(wide.to_onscreen(area), Rect { x: -640, ..wide });

        let second = Rect { x: -1280, y: 0, w: 1280, h: 1024 };
        assert_eq!(window(-5000, 100).to_onscreen(second), window(-1280, 100));
        assert_eq!(window(100, 100).to_onscreen(second), window(-640, 100));
    }

    #[test]
    fn centered_window() {
        let mut i = inputs();
        i.frame = FRAME;
        assert_eq!(i.outer_rect(), Rect { x: 0, y: 0, w: 1286, h: 991 });
        i.work_area = Some(FHD);
        assert_eq!(i.outer_rect(), Rect { x: 317, y: 44, w: 1286, h: 991 });
    }

    #[test]
    fn configured_window_position() {
        let mut i = inputs();
        i.position = Some((-1900, 40));
        assert_eq!(i.outer_rect(), Rect { x: -1900, y: 40, w: 1280, h: 960 });
        i.frame = FRAME;
        assert_eq!(i.outer_rect(), Rect { x: -1900, y: 40, w: 1286, h: 991 });
    }

    #[test]
    fn client_work_area() {
        let mut i = inputs();
        assert_eq!(i.window_room(), None);
        i.work_area = Some(FHD);
        assert_eq!(i.window_room(), NonEmptySize::new(FHD.size()));
        i.frame = FRAME;
        assert_eq!(i.window_room(), NonEmptySize::new(Size { w: 1920, h: 1052 }));
        i.work_area = Some(Rect { w: 6, h: 28, ..FHD });
        assert_eq!(i.window_room(), None);
    }

    #[test]
    fn sizing_border_room() {
        let mut i = inputs();

        let fb = fb(1280, 960);
        i.framebuffer = fb;
        i.width = None;
        i.work_area = Some(Rect { h: 1008, ..FHD });
        i.frame = Size { w: 22, h: 56 };
        assert_eq!(i.window_room(), NonEmptySize::new(Size { w: 1920, h: 963 }));
        assert_eq!(i.windowed_size().client, fb);
        assert_eq!(i.outer_rect(), Rect { x: 309, y: 0, w: 1302, h: 1016 });

        i.width = Some(nz(1920));
        i.height = Some(nz(400));
        assert_eq!(i.windowed_size().client.get(), Size { w: 1920, h: 400 });
        assert_eq!((i.outer_rect().x, i.outer_rect().w), (-11, 1942));

        i.width = Some(nz(4000));
        i.height = Some(nz(400));
        i.work_area = Some(Rect { w: 1, h: 1, ..FHD });
        assert_eq!(i.window_room(), None);
        assert_eq!((i.outer_rect().x, i.outer_rect().y), (-11, 0));
    }

    #[test]
    fn frameless_positioning() {
        let mut i = inputs();

        i.work_area = Some(Rect { x: 1920, y: 0, w: 1920, h: 1040 });
        assert_eq!(i.outer_rect(), Rect { x: 1920 + 320, y: 40, w: 1280, h: 960 });

        i.width = Some(nz(1920));
        assert_eq!(i.outer_rect(), Rect { x: 1920 + 266, y: 0, w: 1387, h: 1040 });
    }

    #[test]
    fn windowed_client_size() {
        let size = |w: Option<_>, h: Option<_>| WindowedSize::new(FB, w.map(nz), h.map(nz), Some(FHD_ROOM));
        assert_eq!(size(None, None), WindowedSize { asked: FB, client: FB });
        assert_eq!(size(Some(960), None).client, fb(960, 720));
        assert_eq!(size(None, Some(720)).client, fb(960, 720));
        assert_eq!(size(Some(1001), None).client, fb(1001, 751));
        assert_eq!(size(Some(1), None).client, fb(1, 1));
        assert_eq!(size(Some(1600), Some(900)).client, fb(1600, 900));
        assert_eq!(size(Some(320), Some(400)).client, fb(320, 400));
        assert_eq!(
            size(Some(1920), None),
            WindowedSize { asked: fb(1920, 1440), client: fb(1399, 1049) }
        );
        assert_eq!(size(Some(1450), None).client, fb(1399, 1049));
        assert_eq!(size(Some(2560), Some(1440)).client, fb(1865, 1049));
        assert_eq!(size(Some(1366), Some(1050)).client, fb(1365, 1049));
        let s = size(Some(1914), Some(1049));
        assert_eq!(s.client, s.asked);
        assert_eq!(size(Some(640), Some(1280)).client, fb(525, 1049));
        assert_eq!(size(Some(2), Some(9600)).client, fb(1, FHD_ROOM.h.get()));
        assert_eq!(size(Some(9600), Some(2)).client, fb(FHD_ROOM.w.get(), 1));
        assert_eq!(
            WindowedSize::new(fb(641, 480), None, None, Some(fb(600, 500))).client,
            fb(600, 449)
        );
        assert_eq!(WindowedSize::new(FB, Some(nz(4000)), None, None).client, fb(4000, 3000));
    }

    #[test]
    fn oversized_window_without_bars() {
        const LARGE_FB: NonEmptySize = fb(1280, 960);

        for h in 300..1400 {
            let room = fb(1920, h);
            for (width, height) in [(None, None), (Some(nz(1918)), None), (None, Some(nz(1438)))] {
                let client = WindowedSize::new(LARGE_FB, width, height, Some(room)).client;
                assert!(client.fits(room), "{room}");
                assert!(!Presentation::new(client, LARGE_FB, Scaling::Fit).has_bars(), "{room}");
            }
        }
    }

    #[test]
    fn frameless_window_grip_regions() {
        let window = Rect { x: -700, y: -50, w: 640, h: 480 };
        let at = |x, y| BORDER.grip(window, window.x + x, window.y + y);

        assert_eq!(at(320, 240), Some(Grip::Move));
        assert_eq!(at(8, 8), Some(Grip::Move));
        assert_eq!(at(631, 471), Some(Grip::Move));

        for (x, y, expected) in [
            (0, 240, Grip::Left),
            (7, 240, Grip::Left),
            (632, 240, Grip::Right),
            (639, 240, Grip::Right),
            (320, 0, Grip::Top),
            (320, 7, Grip::Top),
            (320, 472, Grip::Bottom),
            (320, 479, Grip::Bottom),
        ] {
            assert_eq!(at(x, y), Some(expected), "{x},{y}");
        }

        for (x, y, expected) in [
            (0, 0, Grip::TopLeft),
            (7, 7, Grip::TopLeft),
            (639, 0, Grip::TopRight),
            (632, 7, Grip::TopRight),
            (0, 479, Grip::BottomLeft),
            (7, 472, Grip::BottomLeft),
            (639, 479, Grip::BottomRight),
            (632, 472, Grip::BottomRight),
        ] {
            assert_eq!(at(x, y), Some(expected), "{x},{y}");
        }

        for (x, y) in [(-1, 240), (640, 240), (320, -1), (320, 480)] {
            assert_eq!(at(x, y), None, "{x},{y}");
        }
    }

    #[test]
    fn grip_edge_cases() {
        let none = SizingBorder { width: 0, corner: Size { w: 0, h: 0 } };
        let window = Rect { x: 100, y: 100, w: 640, h: 480 };
        for (x, y) in [(100, 100), (739, 579), (420, 340)] {
            assert_eq!(none.grip(window, x, y), Some(Grip::Move), "{x},{y}");
        }

        assert_eq!(BORDER.grip(Rect { x: 0, y: 0, w: 0, h: 0 }, 0, 0), None);
        let sliver = Rect { x: 0, y: 0, w: 10, h: 10 };
        assert_eq!(BORDER.grip(sliver, 5, 5), Some(Grip::TopLeft));
        assert_eq!(BORDER.grip(sliver, 9, 9), Some(Grip::BottomRight));
        let strip = Rect { x: 0, y: 0, w: 10, h: 100 };
        assert_eq!(BORDER.grip(strip, 5, 50), Some(Grip::Left));
        assert_eq!(BORDER.grip(strip, 9, 50), Some(Grip::Right));
        assert_eq!(BORDER.grip(strip, 5, 99), Some(Grip::BottomLeft));

        let big = Rect {
            x: i32::MAX - 10,
            y: i32::MIN,
            w: u32::MAX,
            h: u32::MAX,
        };
        assert_eq!(
            SizingBorder {
                width: u32::MAX,
                corner: Size { w: u32::MAX, h: u32::MAX }
            }
            .grip(big, i32::MAX, 0),
            Some(Grip::TopLeft)
        );
        assert_eq!(BORDER.grip(big, i32::MAX - 11, 0), None);
    }

    #[test]
    fn grab_corner_shapes() {
        let border = SizingBorder { width: 4, corner: Size { w: 22, h: 29 } };
        let runs = |window, from: (_, _), step: (_, _), n| {
            let mut runs = Vec::new();
            for i in 0..n {
                let g = border.grip(window, from.0 + i * step.0, from.1 + i * step.1).unwrap();
                match runs.last_mut() {
                    Some((last, len)) if *last == g => *len += 1,
                    _ => runs.push((g, 1)),
                }
            }
            runs
        };

        let big = Rect { x: 200, y: 200, w: 648, h: 514 };
        assert_eq!(
            runs(big, (200, 200), (1, 0), 648),
            [(Grip::TopLeft, 22), (Grip::Top, 604), (Grip::TopRight, 22)]
        );
        assert_eq!(
            runs(big, (200, 200), (0, 1), 514),
            [(Grip::TopLeft, 29), (Grip::Left, 456), (Grip::BottomLeft, 29)]
        );

        let small = Rect { x: 200, y: 200, w: 119, h: 34 };
        assert_eq!(
            runs(small, (200, 200), (1, 0), 119),
            [(Grip::TopLeft, 22), (Grip::Top, 75), (Grip::TopRight, 22)]
        );
        assert_eq!(
            runs(small, (200, 200), (0, 1), 34),
            [(Grip::TopLeft, 29), (Grip::BottomLeft, 5)]
        );
        assert_eq!(
            runs(small, (318, 200), (0, 1), 34),
            [(Grip::TopRight, 29), (Grip::BottomRight, 5)]
        );
        assert_eq!(border.grip(small, 260, 215), Some(Grip::Move));

        let Size { w, h } = border.min_window();
        let smallest = Rect { x: 200, y: 200, w, h };
        assert_eq!(
            runs(smallest, (200, 200), (1, 0), 44),
            [(Grip::TopLeft, 22), (Grip::TopRight, 22)]
        );
        assert_eq!(
            runs(smallest, (243, 200), (0, 1), 58),
            [(Grip::TopRight, 29), (Grip::BottomRight, 29)]
        );
        assert_eq!(border.grip(smallest, 222, 229), Some(Grip::Move));
    }
}
