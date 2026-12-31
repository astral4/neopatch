//! The contents of a game descriptor.

use crate::config_mode::{ConfigMode, SaveCalls};
use crate::dialog::ConfigBit;
use crate::game_addr::host_slide;
use crate::hooks::patch::Site;
use crate::pacing::{FrameCall, Frameskip, ReplayLayout};
use neopatch_policy::config::Resolution;
use neopatch_policy::dialog::DialogLayout;
use std::ffi::CStr;

/// A supported build of a game. Addresses assume that the game's image is at its preferred base.
pub(crate) struct GameDescriptor {
    pub(crate) id: &'static str,
    pub(crate) version: &'static str,
    /// The name of one of the game's archives in the game's code page if the game's file imports should read names in that code page
    /// (see [`crate::ansi::install_file_names`]). This is for a game with non-ASCII file names (e.g. `東方紅魔郷.cfg` in th06).
    /// This should be `None` for a game that builds paths from ones returned by the system, since those are in the system's code page.
    pub(crate) shift_jis_archive: Option<&'static CStr>,
    /// The game's patch sites, not including those of the fields below.
    ///
    /// All sites are applied at once during boot since the game can reach any of them before creating Direct3D.
    /// This is also before tools that patch after `DllMain`. However, on a Steam release,
    /// a tool that waits for Steam's wrapper like neopatch does may have patched the game first.
    pub(super) sites: fn() -> Vec<Site>,
    /// The game's call of its frame function.
    pub(super) frame: FrameCall,
    /// Where the game keeps its replay state.
    pub(crate) replay: Option<ReplayLayout>,
    /// How a game's display mode is specified.
    pub(crate) mode: ModeSource,
    /// The game's frameskip setting and its reads.
    pub(crate) frameskip: Frameskip,
}

impl GameDescriptor {
    /// All patch sites of the game.
    fn all_sites(&self) -> Vec<Site> {
        let mut sites = (self.sites)();
        sites.push(self.frame.site());
        sites.extend(self.frameskip.sites());
        sites.extend(self.mode.save_sites());
        sites.extend(self.replay.and_then(|replay| replay.input_call_site()));
        sites
    }

    /// All patch sites of the game moved to where the game's image is loaded.
    pub(super) fn live_sites(&self) -> Vec<Site> {
        let slide = host_slide();
        self.all_sites().into_iter().map(|s| s.rebase(slide)).collect()
    }
}

/// How a game's display mode is specified.
pub(crate) enum ModeSource {
    /// Through its startup dialog. See [`crate::dialog`].
    Dialog(DialogLayout<ConfigBit>),
    /// Through a byte of its configuration file. Used for games without a startup dialog. See [`crate::config_mode`].
    Config(ConfigMode),
}

impl ModeSource {
    /// The framebuffer size that the game renders at if `configured` is the player's choice.
    /// This is 640x480 for games that do not offer a choice.
    pub(crate) const fn resolution(&self, configured: Resolution) -> Resolution {
        match self {
            Self::Dialog(layout) if layout.offers_sizes() => configured,
            Self::Dialog(_) => Resolution::R640x480,
            Self::Config(mode) => mode.encoding.resolution(configured),
        }
    }

    /// The rewrites of the calls that save the configuration. Empty for a game with a startup dialog.
    fn save_sites(&self) -> impl Iterator<Item = Site> {
        let saves = match self {
            Self::Config(mode) => Some(mode.saves),
            Self::Dialog(_) => None,
        };
        saves.into_iter().flat_map(SaveCalls::sites)
    }
}

#[cfg(test)]
mod tests {
    use super::ModeSource;
    use crate::dialog::{CREATE_DIALOG_PARAM_A, CREATE_DIALOG_PARAM_W, DIALOG_BOX_PARAM_A};
    use crate::games::ALL;
    use std::ptr::eq as ptr_eq;

    #[test]
    fn sites_of_descriptor_fields() {
        const FRAME: &str = "frame function call-site rewrite";
        const TEST: &str = "frameskip read rewrite (draw test)";
        const COUNT: &str = "frameskip read rewrite (frame count)";
        const SAVE: &str = "configuration save call-site rewrite";
        const INPUT: &str = "input function call-site rewrite";

        let adds = |id, expected: &[_]| {
            let descriptor = ALL.iter().find(|d| d.id == id).unwrap();
            let own = (descriptor.sites)().len();
            let mut added: Vec<_> = descriptor.all_sites()[own..]
                .iter()
                .map(|site| site.patch().name())
                .collect();
            let mut expected = expected.to_vec();
            added.sort_unstable();
            expected.sort_unstable();
            assert_eq!(added, expected, "{id}");
        };

        adds("th06", &[FRAME, TEST, COUNT, SAVE, INPUT]);
        adds("th07", &[FRAME, TEST, COUNT, SAVE]);
        adds("th15", &[FRAME, TEST, COUNT]);
    }

    #[test]
    fn dialog_hooks_and_layouts() {
        // The dialog hooks panic in a game without a dialog layout.
        let hooks = [
            &CREATE_DIALOG_PARAM_A.watched,
            &CREATE_DIALOG_PARAM_W.watched,
            &DIALOG_BOX_PARAM_A.watched,
        ];
        for descriptor in ALL {
            let hooked = descriptor
                .all_sites()
                .iter()
                .filter_map(|site| site.import)
                .any(|import| hooks.iter().any(|&hook| ptr_eq(hook, import)));
            let has_layout = matches!(descriptor.mode, ModeSource::Dialog(_));
            assert_eq!(hooked, has_layout, "{}", descriptor.id);
        }
    }

    #[test]
    fn no_overlapping_sites() {
        for descriptor in ALL {
            let mut spans: Vec<_> = descriptor
                .all_sites()
                .iter()
                .map(|site| {
                    (
                        site.patch().addr(),
                        site.patch().addr() + site.patch().expected().len(),
                        site.patch().name(),
                    )
                })
                .collect();
            spans.sort_unstable();
            for pair in spans.windows(2) {
                assert!(
                    pair[0].1 <= pair[1].0,
                    "{}: {:x?} and {:x?}",
                    descriptor.id,
                    pair[0],
                    pair[1]
                );
            }
        }
    }
}
