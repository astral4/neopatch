//! The state of a successful boot.

use neopatch_policy::config::{Config, Resolution};
use std::sync::OnceLock;

/// The state of a successful boot.
pub(crate) struct Session {
    pub(crate) config: Config,
    /// The framebuffer size rendered by the game. This is the configured one if the game offers a choice, else 640x480.
    pub(crate) resolution: Resolution,
}

static SESSION: OnceLock<Session> = OnceLock::new();

/// The current session. Only hooks may call this.
///
/// # Panics
///
/// Panics if there is no session (i.e. if a hook runs without a successful boot).
pub(crate) fn session() -> &'static Session {
    SESSION.get().unwrap()
}

/// The current session. Returns `None` before the boot or if the boot left the game vanilla.
pub(crate) fn booted() -> Option<&'static Session> {
    SESSION.get()
}

/// Sets the session. Subsequent calls do nothing.
pub(crate) fn settle(config: Config, resolution: Resolution) {
    drop(SESSION.set(Session { config, resolution }));
}
