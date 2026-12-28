//! Detection of the program that the DLL is loaded in.

use super::ALL;
use super::descriptor::GameDescriptor;
use crate::hooks::patch::Survey;
use crate::modules::{ModuleRange, host_entry_point, host_section_at};

/// A supported game as the host executable.
pub(crate) struct Host {
    pub(crate) descriptor: &'static GameDescriptor,
    /// The descriptor's patch sites, whose expected bytes were all found in the host.
    pub(crate) survey: Survey,
}

/// Detects a supported game; i.e. one where every patch site of a descriptor has its expected bytes. Returns `None` for any other host.
pub(crate) fn detect() -> Option<Host> {
    ALL.iter()
        .find_map(|&descriptor| Survey::take(descriptor.live_sites()).map(|survey| Host { descriptor, survey }))
}

/// The name of the section that Steam's wrapper adds to an executable. The section contains the executable's entry point.
const WRAPPER_SECTION: [u8; 8] = *b".bind\0\0\0";

/// Detects a host with Steam's wrapper. Returns the wrapper's section in the host's image.
///
/// The game's code is still encrypted when the DLL loads, so [`detect`] cannot find it yet.
/// The wrapper decrypts the code before the game's entry point runs (see [`crate::hooks::first_call`]).
/// After that, [`detect`] is called again. The host may still turn out not to be a supported game.
pub(crate) fn detect_wrapped() -> Option<ModuleRange> {
    host_section_at(host_entry_point()?)
        .filter(|section| section.name == WRAPPER_SECTION)
        .map(|section| section.range)
}

#[cfg(test)]
mod tests {
    use super::{WRAPPER_SECTION, detect_wrapped};
    use crate::modules::host_section_at;
    use std::ops::FnAddr as _;

    #[test]
    fn wrapper_section_without_entry_point() {
        #[unsafe(link_section = ".bind")]
        fn in_wrapper_section() {}

        let section = host_section_at(in_wrapper_section.addr()).expect("the function is in a section");
        assert_eq!(section.name, WRAPPER_SECTION);
        assert!(detect_wrapped().is_none());
    }
}
