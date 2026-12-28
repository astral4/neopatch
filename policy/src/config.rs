//! Configuration schema and INI parsing.

use crate::display::{NonEmptySize, Size};
use std::borrow::Cow;
use std::num::NonZero;
use std::str::FromStr;

const DEFAULT_GAME_FPS: Option<NonZero<u32>> = NonZero::new(60);
const DEFAULT_REPLAY_SKIP_FPS: Option<NonZero<u32>> = NonZero::new(480);
const DEFAULT_REPLAY_SLOW_FPS: Option<NonZero<u32>> = NonZero::new(30);

const MAX_DRAW_INTERVAL: u8 = 3;

/// The full configuration.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub framerate: Framerate,
    pub display: Display,
    pub window: Window,
    pub input: Input,
    pub log: Log,
}

/// Frame rate configuration. A rate of `None` (`0` in the file) disengages the pacer in that mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Framerate {
    /// The rate during normal gameplay.
    pub game_fps: Option<NonZero<u32>>,
    /// The rate while a replay is fast-forwarded.
    pub(crate) replay_skip_fps: Option<NonZero<u32>>,
    /// The rate while a replay is slowed down.
    pub(crate) replay_slow_fps: Option<NonZero<u32>>,
    /// The tick drawing interval.
    pub draw_interval: NonZero<u8>,
}

impl Default for Framerate {
    fn default() -> Self {
        Self {
            game_fps: DEFAULT_GAME_FPS,
            replay_skip_fps: DEFAULT_REPLAY_SKIP_FPS,
            replay_slow_fps: DEFAULT_REPLAY_SLOW_FPS,
            draw_interval: NonZero::<u8>::MIN,
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Display {
    pub mode: DisplayMode,
    /// Framebuffer size for applicable games (th14 and later). Ignored elsewhere.
    pub resolution: Resolution,
    pub scaling: Scaling,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Window {
    x: Option<i32>,
    y: Option<i32>,
    pub width: Option<NonZero<u32>>,
    pub height: Option<NonZero<u32>>,
    pub frame: Frame,
    pub always_on_top: bool,
}

impl Window {
    /// The configured position.
    #[must_use]
    pub fn position(&self) -> Option<(i32, i32)> {
        match (self.x, self.y) {
            (None, None) => None,
            (x, y) => Some((x.unwrap_or(0), y.unwrap_or(0))),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Input {
    /// Treat a controller's D-pad (POV hat) as movement input.
    pub dpad: bool,
}

impl Default for Input {
    fn default() -> Self {
        Self { dpad: true }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Log {
    pub level: LogLevel,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DisplayMode {
    #[default]
    Windowed,
    Fullscreen,
    Borderless,
}

impl DisplayMode {
    /// The display mode told to the game.
    #[must_use]
    pub const fn game_facing(self) -> GameFacingMode {
        match self {
            Self::Windowed | Self::Borderless => GameFacingMode::Windowed,
            Self::Fullscreen => GameFacingMode::Fullscreen,
        }
    }
}

/// Display modes used by the game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GameFacingMode {
    Windowed,
    Fullscreen,
}

/// Framebuffer size for games with a configurable resolution.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Resolution {
    R640x480,
    R960x720,
    #[default]
    R1280x960,
}

impl Resolution {
    const ALL: [Self; 3] = [Self::R640x480, Self::R960x720, Self::R1280x960];

    fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|r| r.size().to_string().eq_ignore_ascii_case(text))
    }

    #[must_use]
    pub const fn size(self) -> NonEmptySize {
        match self {
            Self::R640x480 => const { NonEmptySize::new(Size { w: 640, h: 480 }).unwrap() },
            Self::R960x720 => const { NonEmptySize::new(Size { w: 960, h: 720 }).unwrap() },
            Self::R1280x960 => const { NonEmptySize::new(Size { w: 1280, h: 960 }).unwrap() },
        }
    }
}

/// How the framebuffer is scaled into a swap chain of another size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scaling {
    /// Use the largest size that preserves a 4:3 aspect ratio.
    #[default]
    Fit,
    /// Use the largest integer multiple size; if none exists, fall back to Fit.
    Integer,
    /// Stretch to cover the entire swap chain.
    Stretch,
}

/// Window frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Frame {
    #[default]
    Framed,
    Frameless,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LogLevel {
    Off,
    Error,
    Warn,
    #[default]
    Info,
    Debug,
}

/// A line that was not applied by the parser.
#[derive(Debug)]
pub struct Ignored {
    /// 1-based line number in the file.
    pub line: usize,
    /// The section that the line is in. Empty if there is none.
    pub section: String,
    /// The line without comments.
    pub text: String,
    pub reason: IgnoredReason,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IgnoredReason {
    /// Specifies a section or key that does not exist.
    Unknown,
    /// The key is known but the value cannot be parsed.
    Invalid,
    /// The line is not a header, not a `key = value` setting, not a comment, and not blank.
    Malformed,
}

/// The result of parsing.
#[derive(Default)]
pub struct Parsed {
    pub config: Config,
    pub ignored: Vec<Ignored>,
}

impl Config {
    /// Parses INI text.
    #[must_use]
    pub fn parse(text: &str) -> Parsed {
        let mut parsed = Parsed::default();
        let mut section = "";
        for (i, raw) in text.lines().enumerate() {
            let line = strip_comment(raw).trim();
            if line.is_empty() {
                continue;
            }
            let outcome = if line.starts_with('[') {
                section = header_name(line).unwrap_or("");
                section.is_empty().then_some(IgnoredReason::Malformed)
            } else {
                match line.split_once('=').map(|(k, v)| (k.trim(), v.trim())) {
                    Some((key, value)) if !key.is_empty() => parsed.config.apply(section, key, value),
                    _ => Some(IgnoredReason::Malformed),
                }
            };
            if let Some(reason) = outcome {
                parsed.ignored.push(Ignored {
                    line: i + 1,
                    section: section.to_string(),
                    text: line.to_string(),
                    reason,
                });
            }
        }
        parsed
    }

    /// Applies one setting. Returns `None` on success.
    fn apply(&mut self, section: &str, key: &str, value: &str) -> Option<IgnoredReason> {
        let applied = match (section.to_ascii_lowercase().as_str(), key.to_ascii_lowercase().as_str()) {
            ("framerate", "game_fps") => set_fps(&mut self.framerate.game_fps, value),
            ("framerate", "replay_skip_fps") => set_fps(&mut self.framerate.replay_skip_fps, value),
            ("framerate", "replay_slow_fps") => set_fps(&mut self.framerate.replay_slow_fps, value),
            ("framerate", "draw_interval") => set(&mut self.framerate.draw_interval, parse_draw_interval(value)),
            ("display", "mode") => set(&mut self.display.mode, parse_choice(value, MODE_OPTS)),
            ("display", "resolution") => set(&mut self.display.resolution, Resolution::parse(value)),
            ("display", "scaling") => set(&mut self.display.scaling, parse_choice(value, SCALING_OPTS)),
            ("window", "x") => set_optional(&mut self.window.x, value),
            ("window", "y") => set_optional(&mut self.window.y, value),
            ("window", "width") => set_optional(&mut self.window.width, value),
            ("window", "height") => set_optional(&mut self.window.height, value),
            ("window", "frame") => set(&mut self.window.frame, parse_choice(value, FRAME_OPTS)),
            ("window", "always_on_top") => set(&mut self.window.always_on_top, parse_choice(value, BOOLS)),
            ("input", "dpad") => set(&mut self.input.dpad, parse_choice(value, BOOLS)),
            ("log", "level") => set(&mut self.log.level, parse_choice(value, LEVEL_OPTS)),
            _ => return Some(IgnoredReason::Unknown),
        };
        (!applied).then_some(IgnoredReason::Invalid)
    }
}

/// The characters that open a comment.
const COMMENT: [char; 2] = [';', '#'];

/// The line without comments or leading whitespace.
fn strip_comment(line: &str) -> &str {
    let text = line.trim_start();
    let start = text
        .match_indices(COMMENT)
        .find(|&(i, _)| i == 0 || text.as_bytes()[i - 1].is_ascii_whitespace())
        .map_or(text.len(), |(i, _)| i);
    &text[..start]
}

/// The name in a `[name]` header line. Returns `None` for anything else that starts with `[`.
fn header_name(line: &str) -> Option<&str> {
    let (name, rest) = line.strip_prefix('[')?.split_once(']')?;
    let rest = rest.trim_start();
    let name = name.trim();
    (!name.is_empty() && (rest.is_empty() || rest.starts_with(COMMENT))).then_some(name)
}

/// Stores `parsed` into `slot` and reports whether there was anything to store.
fn set<T>(slot: &mut T, parsed: Option<T>) -> bool {
    match parsed {
        Some(v) => {
            *slot = v;
            true
        }
        None => false,
    }
}

/// Stores a value that may be left empty for "not set". Reports whether the value was empty or parsable.
fn set_optional<T: FromStr>(slot: &mut Option<T>, v: &str) -> bool {
    if v.is_empty() {
        *slot = None;
        return true;
    }
    set(slot, v.parse().ok().map(Some))
}

/// Stores a frame rate, where `0` means "uncapped" (`None`). Reports whether the value was parsable.
fn set_fps(slot: &mut Option<NonZero<u32>>, v: &str) -> bool {
    set(slot, v.parse().ok().map(NonZero::new))
}

fn parse_draw_interval(v: &str) -> Option<NonZero<u8>> {
    v.parse::<NonZero<_>>()
        .ok()
        .filter(|interval| interval.get() <= MAX_DRAW_INTERVAL)
}

/// The value specified by `v` in `choices`.
fn parse_choice<T: Copy>(v: &str, choices: &[(&str, T)]) -> Option<T> {
    choices
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(v))
        .map(|&(_, value)| value)
}

const MODE_OPTS: &[(&str, DisplayMode)] = &[
    ("windowed", DisplayMode::Windowed),
    ("fullscreen", DisplayMode::Fullscreen),
    ("borderless", DisplayMode::Borderless),
];

const SCALING_OPTS: &[(&str, Scaling)] = &[
    ("fit", Scaling::Fit),
    ("integer", Scaling::Integer),
    ("stretch", Scaling::Stretch),
];

const FRAME_OPTS: &[(&str, Frame)] = &[("framed", Frame::Framed), ("frameless", Frame::Frameless)];

const LEVEL_OPTS: &[(&str, LogLevel)] = &[
    ("off", LogLevel::Off),
    ("error", LogLevel::Error),
    ("warn", LogLevel::Warn),
    ("info", LogLevel::Info),
    ("debug", LogLevel::Debug),
];

const BOOLS: &[(&str, bool)] = &[
    ("0", false),
    ("false", false),
    ("off", false),
    ("no", false),
    ("1", true),
    ("true", true),
    ("on", true),
    ("yes", true),
];

/// Strips a BOM if present, lossily decodes the input, and converts from UTF-16 to UTF-8 if applicable.
#[must_use]
pub fn decode_text(bytes: &[u8]) -> Cow<'_, str> {
    if let Some(body) = bytes.strip_prefix(b"\xff\xfe") {
        return Cow::Owned(String::from_utf16le_lossy(body));
    }
    if let Some(body) = bytes.strip_prefix(b"\xfe\xff") {
        return Cow::Owned(String::from_utf16be_lossy(body));
    }
    String::from_utf8_lossy(bytes.trim_prefix(b"\xef\xbb\xbf"))
}

#[cfg(test)]
mod tests {
    use super::{
        Config, DisplayMode, Frame, IgnoredReason, LogLevel, Parsed, Resolution, Scaling, decode_text, strip_comment,
    };
    use std::num::NonZero;

    fn parse(text: &str) -> Parsed {
        Config::parse(text)
    }

    fn reasons(p: &Parsed) -> Vec<(&str, IgnoredReason)> {
        p.ignored.iter().map(|i| (i.text.as_str(), i.reason)).collect()
    }

    #[test]
    fn example_config_uses_defaults() {
        let p = parse(include_str!("../../neopatch.ini.example"));
        assert!(p.ignored.is_empty(), "{:?}", p.ignored);
        assert_eq!(p.config, Config::default());
    }

    #[test]
    fn full_file_case_insensitive() {
        let text = "\
[FrameRate]
Game_FPS = 120
replay_skip_fps=300
Replay_Slow_FPS = 45
Draw_Interval = 2
[Display]
MODE = BorderLess
resolution = 960X720
scaling = Integer
[window]
Width = 1600
height = 900
Frame = FrameLess
x = -1920
Y = 40
always_on_top = yes
[input]
dpad = off
[log]
level = DEBUG
";
        let p = parse(text);
        assert!(p.ignored.is_empty(), "{:?}", p.ignored);
        let c = p.config;
        assert_eq!(c.framerate.game_fps, NonZero::new(120));
        assert_eq!(c.framerate.replay_skip_fps, NonZero::new(300));
        assert_eq!(c.framerate.replay_slow_fps, NonZero::new(45));
        assert_eq!(c.framerate.draw_interval.get(), 2);
        assert_eq!(c.display.mode, DisplayMode::Borderless);
        assert_eq!(c.display.resolution, Resolution::R960x720);
        assert_eq!(c.display.scaling, Scaling::Integer);
        assert_eq!(c.window.width, NonZero::new(1600));
        assert_eq!(c.window.height, NonZero::new(900));
        assert_eq!(c.window.frame, Frame::Frameless);
        assert_eq!(c.window.position(), Some((-1920, 40)));
        assert!(c.window.always_on_top);
        assert!(!c.input.dpad);
        assert_eq!(c.log.level, LogLevel::Debug);
    }

    #[test]
    fn comment_parsing() {
        assert_eq!(strip_comment("; whole"), "");
        assert_eq!(strip_comment("   # whole"), "");
        assert_eq!(strip_comment("mode = fullscreen ; note"), "mode = fullscreen ");
        assert_eq!(strip_comment("mode = fullscreen\t# note"), "mode = fullscreen\t");
        assert_eq!(strip_comment("mode = a;b"), "mode = a;b");

        let p = parse("[display]\nmode = fullscreen ; go big\n");
        assert_eq!(p.config.display.mode, DisplayMode::Fullscreen);

        let p = parse("[display]\nmode = fullscreen\u{3000};note\nscaling = integer\u{a0}; pasted\n");
        assert_eq!(p.config.display.mode, DisplayMode::Windowed);
        assert_eq!(p.config.display.scaling, Scaling::Fit);
        assert_eq!(
            reasons(&p),
            vec![
                ("mode = fullscreen\u{3000};note", IgnoredReason::Invalid),
                ("scaling = integer\u{a0}; pasted", IgnoredReason::Invalid),
            ]
        );

        let p = parse("\u{3000}; note\n[log]\u{3000};note\nlevel = debug\n");
        assert!(p.ignored.is_empty(), "{:?}", p.ignored);
        assert_eq!(p.config.log.level, LogLevel::Debug);
    }

    #[test]
    fn report_unknown_and_invalid() {
        let p = parse("[window]\nscale = 2\nframe = thick\nwidth = 0\n[bogus]\nk = v\n[display]\nmode = sideways\n");
        assert_eq!(
            reasons(&p),
            vec![
                ("scale = 2", IgnoredReason::Unknown),
                ("frame = thick", IgnoredReason::Invalid),
                ("width = 0", IgnoredReason::Invalid),
                ("k = v", IgnoredReason::Unknown),
                ("mode = sideways", IgnoredReason::Invalid),
            ]
        );
        assert_eq!(p.config.window.width, None);
        assert_eq!(p.config.display.mode, DisplayMode::Windowed);
    }

    #[test]
    fn report_malformed() {
        let p = parse("no equals here\n= value\n[unterminated\n[]\n[display]\nmode=fullscreen\n");
        assert_eq!(p.config.display.mode, DisplayMode::Fullscreen);
        let seen: Vec<_> = p.ignored.iter().map(|i| (i.line, i.text.as_str(), i.reason)).collect();
        assert_eq!(
            seen,
            vec![
                (1, "no equals here", IgnoredReason::Malformed),
                (2, "= value", IgnoredReason::Malformed),
                (3, "[unterminated", IgnoredReason::Malformed),
                (4, "[]", IgnoredReason::Malformed),
            ]
        );
    }

    #[test]
    fn key_below_malformed_header() {
        let p = parse("[log]\nlevel = debug\n[display] extra\nmode = borderless\n");
        assert_eq!(p.config.log.level, LogLevel::Debug);
        assert_eq!(p.config.display.mode, DisplayMode::Windowed);
        let seen: Vec<_> = p
            .ignored
            .iter()
            .map(|i| (i.line, i.section.as_str(), i.text.as_str(), i.reason))
            .collect();
        assert_eq!(
            seen,
            vec![
                (3, "", "[display] extra", IgnoredReason::Malformed),
                (4, "", "mode = borderless", IgnoredReason::Unknown),
            ]
        );
    }

    #[test]
    fn fps_parsing() {
        let p = parse("[framerate]\ngame_fps = 0\nreplay_skip_fps = -5\nreplay_slow_fps = 0\n");
        assert_eq!(p.config.framerate.game_fps, None);
        assert_eq!(p.config.framerate.replay_skip_fps, NonZero::new(480));
        assert_eq!(p.config.framerate.replay_slow_fps, None);
        assert_eq!(reasons(&p), vec![("replay_skip_fps = -5", IgnoredReason::Invalid)]);
    }

    #[test]
    fn draw_interval_parsing() {
        let interval = |text| parse(&format!("[framerate]\ndraw_interval={text}\n"));
        for (text, expected) in [("1", 1), ("2", 2), ("3", 3)] {
            let p = interval(text);
            assert!(p.ignored.is_empty(), "{:?}", p.ignored);
            assert_eq!(p.config.framerate.draw_interval.get(), expected);
        }

        for text in ["0", "4", "-1", "1.5", "1/2", "", "256"] {
            let p = interval(text);
            let line = format!("draw_interval={text}");
            assert_eq!(reasons(&p), vec![(line.as_str(), IgnoredReason::Invalid)]);
            assert_eq!(p.config.framerate.draw_interval.get(), 1);
        }
    }

    #[test]
    fn window_position_parsing() {
        let position = |text| parse(&format!("[window]\n{text}")).config.window.position();
        assert_eq!(position("x = 100\ny = -50\n"), Some((100, -50)));
        assert_eq!(position("x = 100\n"), Some((100, 0)));
        assert_eq!(position("y = 30\n"), Some((0, 30)));
        assert_eq!(position("x =\ny =\n"), None);
        assert_eq!(position("x = 100\nx =\n"), None);

        let p = parse("[window]\nx = 12.5\ny = left\n");
        assert_eq!(p.config.window.position(), None);
        assert_eq!(
            reasons(&p),
            vec![
                ("x = 12.5", IgnoredReason::Invalid),
                ("y = left", IgnoredReason::Invalid)
            ]
        );
    }

    #[test]
    fn window_size_parsing() {
        let size = |text| {
            let w = parse(&format!("[window]\n{text}")).config.window;
            (w.width.map(NonZero::get), w.height.map(NonZero::get))
        };
        assert_eq!(size("width = 1600\nheight = 900\n"), (Some(1600), Some(900)));
        assert_eq!(size("width = 960\n"), (Some(960), None));
        assert_eq!(size("height = 720\n"), (None, Some(720)));
        assert_eq!(size("width =\nheight =\n"), (None, None));
        assert_eq!(size("height = 720\nheight =\n"), (None, None));

        let p = parse("[window]\nwidth = 0\nheight = -480\nwidth = 12.5\n");
        assert_eq!((p.config.window.width, p.config.window.height), (None, None));
        assert!(
            p.ignored.iter().all(|i| i.reason == IgnoredReason::Invalid) && p.ignored.len() == 3,
            "{:?}",
            p.ignored
        );
    }

    #[test]
    fn bom_handling() {
        assert_eq!(decode_text(b"\xef\xbb\xbfabc"), "abc");
        let le: Vec<_> = [0xff, 0xfe]
            .into_iter()
            .chain("[x]\nk=v".encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        assert_eq!(decode_text(&le), "[x]\nk=v");
        let be: Vec<_> = [0xfe, 0xff]
            .into_iter()
            .chain("é".encode_utf16().flat_map(u16::to_be_bytes))
            .collect();
        assert_eq!(decode_text(&be), "é");
        assert_eq!(decode_text(b"plain"), "plain");
    }
}
