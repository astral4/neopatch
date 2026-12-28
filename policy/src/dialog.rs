//! Logic for automatically dismissing the games' startup dialogs.
//!
//! The games from th10 onward can show a small dialog for windowed vs. fullscreen. th14 onward also has a framebuffer size selection.
//! We make the game always create the dialog, prevent it from being shown, and answer the dialog based on our configuration file.

use crate::config::{GameFacingMode, Resolution};

/// A dialog control's ID.
pub type ControlId = u16;

/// Startup dialog layout specified by control IDs for settings and the button that closes the dialog.
#[derive(Clone, Copy)]
pub enum DialogLayout<Setting> {
    /// A checkbox for fullscreen, a radio group with a button per size, and OK. Used for th14–th17.
    FullscreenCheckbox {
        checkbox: ControlId,
        sizes: SizeRadios,
        ok: ControlId,
    },
    /// A radio group (`first` to `last` with a button per mode) and OK. Used for th11–th13.
    ModeRadios {
        first: ControlId,
        last: ControlId,
        fullscreen: ControlId,
        windowed: ControlId,
        ok: ControlId,
    },
    /// A radio group (`first` to `last` with a button per mode and size) and OK. Used for th18–th20.
    ModeSizeRadios {
        first: ControlId,
        last: ControlId,
        fullscreen: SizeRadios,
        windowed: SizeRadios,
        ok: ControlId,
    },
    /// A button per mode, each of which ends the dialog, and an "ask every time" checkbox. Used for th10.
    ModeButtons {
        fullscreen: ControlId,
        windowed: ControlId,
        ask: AskEveryTimeBox<Setting>,
    },
}

impl<Setting> DialogLayout<Setting> {
    /// Whether the dialog offers every [`Resolution`].
    #[must_use]
    pub const fn offers_sizes(&self) -> bool {
        match self {
            Self::FullscreenCheckbox { .. } | Self::ModeSizeRadios { .. } => true,
            Self::ModeRadios { .. } | Self::ModeButtons { .. } => false,
        }
    }

    /// How to answer a dialog of this layout for `mode` at `resolution`. `asks_every_time` reads the game's "ask every time" setting.
    #[must_use]
    pub fn answer(
        self,
        mode: GameFacingMode,
        resolution: Resolution,
        asks_every_time: impl FnOnce(&Setting) -> bool,
    ) -> Answer {
        let fullscreen_mode = matches!(mode, GameFacingMode::Fullscreen);
        match self {
            Self::FullscreenCheckbox { checkbox, sizes, ok } => Answer {
                radio: Some(sizes.radio(resolution)),
                checkbox: Some(Checkbox { id: checkbox, checked: fullscreen_mode }),
                button: ok,
            },
            Self::ModeRadios { first, last, fullscreen, windowed, ok } => Answer {
                radio: Some(Radio {
                    first,
                    last,
                    selected: if fullscreen_mode { fullscreen } else { windowed },
                }),
                checkbox: None,
                button: ok,
            },
            Self::ModeSizeRadios { first, last, fullscreen, windowed, ok } => {
                let sizes = if fullscreen_mode { fullscreen } else { windowed };
                Answer {
                    radio: Some(Radio { first, last, selected: sizes.button(resolution) }),
                    checkbox: None,
                    button: ok,
                }
            }
            Self::ModeButtons { fullscreen, windowed, ask } => {
                let checked = asks_every_time(&ask.setting);
                Answer {
                    radio: None,
                    checkbox: Some(Checkbox { id: ask.checkbox, checked }),
                    button: if fullscreen_mode { fullscreen } else { windowed },
                }
            }
        }
    }
}

/// A radio button for each framebuffer size.
#[derive(Clone, Copy)]
pub struct SizeRadios {
    pub r640x480: ControlId,
    pub r960x720: ControlId,
    pub r1280x960: ControlId,
}

impl SizeRadios {
    /// The button that selects `resolution`.
    const fn button(self, resolution: Resolution) -> ControlId {
        match resolution {
            Resolution::R640x480 => self.r640x480,
            Resolution::R960x720 => self.r960x720,
            Resolution::R1280x960 => self.r1280x960,
        }
    }

    /// The button that selects `resolution` in a group of only these buttons.
    fn radio(self, resolution: Resolution) -> Radio {
        let Self { r640x480, r960x720, r1280x960 } = self;
        Radio {
            first: r640x480.min(r960x720).min(r1280x960),
            last: r640x480.max(r960x720).max(r1280x960),
            selected: self.button(resolution),
        }
    }
}

/// An "ask every time" checkbox and the location of its corresponding setting. Used for th10.
#[derive(Clone, Copy)]
pub struct AskEveryTimeBox<Setting> {
    pub checkbox: ControlId,
    pub setting: Setting,
}

/// How to answer a dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Answer {
    /// The radio button to select. `None` for a layout without radio buttons.
    pub radio: Option<Radio>,
    /// The checkbox to set: a [`DialogLayout::FullscreenCheckbox`] layout's fullscreen box
    /// or a [`DialogLayout::ModeButtons`] layout's "ask every time" box. `None` for a layout without a checkbox.
    pub checkbox: Option<Checkbox>,
    /// The button to click once the controls are set.
    pub button: ControlId,
}

/// A radio button to select, with the first and the last button of its group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Radio {
    pub first: ControlId,
    pub last: ControlId,
    pub selected: ControlId,
}

/// A checkbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Checkbox {
    pub id: ControlId,
    pub checked: bool,
}

#[cfg(test)]
mod tests {
    use super::{Answer, AskEveryTimeBox, Checkbox, DialogLayout, Radio, SizeRadios};
    use crate::config::GameFacingMode::{Fullscreen, Windowed};
    use crate::config::Resolution::{R640x480, R960x720, R1280x960};

    fn no_ask_every_time_box<Setting>(_: &Setting) -> bool {
        unreachable!("the layout has no ask-every-time box")
    }

    #[test]
    fn fullscreen_checkbox_answer() {
        let layout: DialogLayout<()> = DialogLayout::FullscreenCheckbox {
            checkbox: 0xcb,
            sizes: SizeRadios { r640x480: 0xcd, r960x720: 0xce, r1280x960: 0xcf },
            ok: 0xd0,
        };
        let answered = |mode, resolution, selected, checked| {
            assert_eq!(
                layout.answer(mode, resolution, no_ask_every_time_box),
                Answer {
                    radio: Some(Radio { first: 0xcd, last: 0xcf, selected }),
                    checkbox: Some(Checkbox { id: 0xcb, checked }),
                    button: 0xd0,
                }
            );
        };
        answered(Fullscreen, R640x480, 0xcd, true);
        answered(Windowed, R960x720, 0xce, false);
        answered(Windowed, R1280x960, 0xcf, false);
    }

    #[test]
    fn mode_radios_with_size_answer() {
        let layout: DialogLayout<()> = DialogLayout::ModeSizeRadios {
            first: 0xcf,
            last: 0xd8,
            fullscreen: SizeRadios { r640x480: 0xd3, r960x720: 0xd2, r1280x960: 0xd1 },
            windowed: SizeRadios { r640x480: 0xd8, r960x720: 0xd7, r1280x960: 0xd6 },
            ok: 0xce,
        };
        let answered = |mode, resolution, selected| {
            assert_eq!(
                layout.answer(mode, resolution, no_ask_every_time_box),
                Answer {
                    radio: Some(Radio { first: 0xcf, last: 0xd8, selected }),
                    checkbox: None,
                    button: 0xce,
                }
            );
        };
        answered(Fullscreen, R640x480, 0xd3);
        answered(Fullscreen, R1280x960, 0xd1);
        answered(Windowed, R640x480, 0xd8);
        answered(Windowed, R960x720, 0xd7);
    }

    #[test]
    fn mode_radios_without_size_answer() {
        let layout: DialogLayout<()> = DialogLayout::ModeRadios {
            first: 0xcc,
            last: 0xcf,
            fullscreen: 0xcc,
            windowed: 0xcd,
            ok: 0xd0,
        };
        let selected = |mode| {
            layout
                .answer(mode, R640x480, no_ask_every_time_box)
                .radio
                .map(|radio| radio.selected)
        };
        assert_eq!(selected(Fullscreen), Some(0xcc));
        assert_eq!(selected(Windowed), Some(0xcd));
    }

    #[test]
    fn mode_buttons_answer() {
        let layout = DialogLayout::ModeButtons {
            fullscreen: 0xc9,
            windowed: 0xcb,
            ask: AskEveryTimeBox { checkbox: 0xca, setting: () },
        };
        assert_eq!(
            layout.answer(Fullscreen, R640x480, |()| true),
            Answer {
                radio: None,
                checkbox: Some(Checkbox { id: 0xca, checked: true }),
                button: 0xc9,
            }
        );
        assert_eq!(
            layout.answer(Windowed, R640x480, |()| false),
            Answer {
                radio: None,
                checkbox: Some(Checkbox { id: 0xca, checked: false }),
                button: 0xcb,
            }
        );
    }
}
