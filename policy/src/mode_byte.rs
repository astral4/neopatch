//! The display mode in a game's configuration.

use crate::config::{GameFacingMode, Resolution};

/// The meaning of a game's display mode byte.
#[derive(Clone, Copy)]
pub enum ModeEncoding {
    /// 0 is fullscreen and 1 is windowed. Used for th06–th13. th11–th13 also have 2 and 3 for larger windows.
    Mode,
    /// 0 to 2 are fullscreen and 3 to 5 are windowed, each with the framebuffer sizes in ascending order. Used for th14–th20.
    /// th18–th20 also have 6 to 9 for larger windows and borderless ones.
    ModeAndSize,
}

impl ModeEncoding {
    /// The framebuffer size that the game renders at if `configured` is the player's choice.
    /// This is 640x480 for games that do not offer a choice.
    #[must_use]
    pub const fn resolution(self, configured: Resolution) -> Resolution {
        match self {
            Self::Mode => Resolution::R640x480,
            Self::ModeAndSize => configured,
        }
    }

    /// The byte for `mode` with a framebuffer of `resolution`.
    #[must_use]
    pub const fn byte(self, mode: GameFacingMode, resolution: Resolution) -> u8 {
        let windowed = matches!(mode, GameFacingMode::Windowed);
        match self {
            Self::Mode => windowed as u8,
            Self::ModeAndSize => {
                let size = match resolution {
                    Resolution::R640x480 => 0,
                    Resolution::R960x720 => 1,
                    Resolution::R1280x960 => 2,
                };
                if windowed { size + 3 } else { size }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ModeEncoding;
    use crate::config::GameFacingMode::{Fullscreen, Windowed};
    use crate::config::Resolution::{R640x480, R960x720, R1280x960};

    #[test]
    fn mode_bytes() {
        let encoding = ModeEncoding::Mode;
        assert_eq!(encoding.resolution(R1280x960), R640x480);
        assert_eq!(encoding.byte(Fullscreen, R640x480), 0);
        assert_eq!(encoding.byte(Windowed, R640x480), 1);
    }

    #[test]
    fn mode_and_size_bytes() {
        let encoding = ModeEncoding::ModeAndSize;
        for (resolution, fullscreen, windowed) in [(R640x480, 0, 3), (R960x720, 1, 4), (R1280x960, 2, 5)] {
            assert_eq!(encoding.resolution(resolution), resolution);
            assert_eq!(encoding.byte(Fullscreen, resolution), fullscreen);
            assert_eq!(encoding.byte(Windowed, resolution), windowed);
        }
    }
}
