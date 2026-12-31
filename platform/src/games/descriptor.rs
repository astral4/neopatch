//! The contents of a game descriptor.

use crate::config_mode::ConfigMode;
use crate::game_addr::host_slide;
use crate::hooks::patch::Site;
use crate::pacing::{FrameCall, Frameskip, ReplayLayout};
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
    /// Where the game's configuration keeps its display mode.
    pub(crate) mode: ConfigMode,
    /// The game's frameskip setting and its reads.
    pub(crate) frameskip: Frameskip,
}

impl GameDescriptor {
    /// All patch sites of the game.
    fn all_sites(&self) -> Vec<Site> {
        let mut sites = (self.sites)();
        sites.push(self.frame.site());
        sites.extend(self.frameskip.sites());
        sites.extend(self.mode.saves.sites());
        sites.extend(self.replay.and_then(|replay| replay.input_call_site()));
        sites
    }

    /// All patch sites of the game moved to where the game's image is loaded.
    pub(super) fn live_sites(&self) -> Vec<Site> {
        let slide = host_slide();
        self.all_sites().into_iter().map(|s| s.rebase(slide)).collect()
    }
}

#[cfg(test)]
mod tests {
    use crate::games::ALL;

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
        adds("th18", &[FRAME, TEST, COUNT, SAVE, SAVE]);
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
