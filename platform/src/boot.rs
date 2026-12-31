//! The boot sequence.
//!
//! The order of steps matters in these ways:
//!
//! - The configuration is parsed before anything reads it.
//! - Logging is set up before the first patch is written.
//! - Nothing that affects the whole process (DPI awareness, handlers, hooks, the timer) is changed before the patches are applied.
//!   Applying them is the last step that can fail, so if the boot fails, then the game runs vanilla apart from its log.

use crate::game_addr::host_slide;
use crate::games::descriptor::ModeSource;
use crate::games::{Host, config_tool_archive, detect, detect_wrapped};
use crate::hooks::first_call::arm_host;
use crate::hooks::pass::Pass;
use crate::modules::{Location, set_our_dll_handle};
use crate::{
    Hex, ansi, config_mode, console, crash, d3d9, dialog, log, pacing, render_entry, screen, session, tunables,
};
use neopatch_policy::config::{Config, Ignored, decode_text};
use std::env::current_exe;
use std::fs::read;
use std::io::{ErrorKind as IoErrorKind, Result as IoResult};
use tracing::{error, info, warn};
use windows_sys::Win32::Foundation::HMODULE;

/// Handles `DllMain`'s process attach. `hinst` is the handle of the library.
///
/// # Safety
///
/// This must be called once from `DllMain`'s process attach before any of the host's code has run.
pub unsafe fn attach(hinst: HMODULE) {
    set_our_dll_handle(hinst);
    if let Some(host) = detect() {
        run(host, &unsafe { Pass::in_dll_main() });
    } else if let Some(archive) = config_tool_archive() {
        ansi::install_file_names(archive, &unsafe { Pass::in_dll_main() });
    } else if let Some(wrapper) = detect_wrapped() {
        unsafe { arm_host(wrapper, after_wrapper) };
    }
}

/// Boots a host under Steam's wrapper if it is a supported build. This runs inside the first import call
/// made by the host's own code, which the wrapper has decrypted by then.
fn after_wrapper(pass: &Pass) {
    if let Some(host) = detect() {
        run(host, pass);
    }
}

/// Boots neopatch for `host`. If `d3d9.dll` does not export `Direct3DCreate9Ex` or a patch cannot be applied, then the game runs vanilla.
/// The process is aborted if patches were applied and cannot be undone.
fn run(host: Host, pass: &Pass) {
    let Host { descriptor: desc, survey } = host;
    // `neopatch.ini` is read from this directory. It is also the first choice for the session logs.
    let Ok(exe) = current_exe() else { return };
    let Some(install_dir) = exe.parent() else { return };
    // A missing or unreadable file is treated as empty.
    let ini = read(install_dir.join("neopatch.ini"));
    let parsed = Config::parse(&decode_text(ini.as_deref().unwrap_or_default()));
    let cfg = parsed.config;

    log::init(install_dir, &cfg, config_file_status(&ini), &exe, desc.id, desc.version);
    info!(kind = "boot", game = desc.id, version = desc.version);
    if let Some(call) = pass.first_call() {
        // Unlike in `DllMain`, tools may have already written to the import table and the game's code.
        // The survey has read the sites as the tools left them.
        info!(
            kind = "boot_after_wrapper",
            first_call = &*call.import.to_string_lossy(),
            caller = %Location::of(call.caller),
            stubs = call.stubs,
            taken = call.taken,
        );
    }
    report_config(&ini, &parsed.ignored);

    let slide = host_slide();
    if slide != 0 {
        info!(kind = "aslr_slide", slide = format_args!("{slide:#x}"));
    }
    if !d3d9::supports_ex(install_dir) {
        // This happens if the game's folder has a `d3d9.dll` that only wraps plain Direct3D 9.
        error!(
            kind = "boot_vanilla",
            reason = "d3d9ex_missing",
            hint = "the d3d9.dll loaded by this game does not export Direct3DCreate9Ex",
        );
        return;
    }
    // SAFETY: The survey found the expected bytes at every site, so the host is the build that the replacements are for.
    let applied = match unsafe { survey.apply(pass) } {
        Ok(applied) => applied,
        Err(refusal) => {
            error!(
                kind = "boot_vanilla",
                reason = "patch_refused",
                addr = %Hex(refusal.addr),
                name = refusal.name,
                detail = ?refusal.kind,
            );
            return;
        }
    };
    info!(kind = "patches_applied", sites = applied.len());
    pacing::start(&cfg.framerate, desc.replay, desc.frameskip);
    let resolution = desc.mode.resolution(cfg.display.resolution);
    match desc.mode {
        ModeSource::Config(mode) => config_mode::install(mode, cfg.display.mode.game_facing(), resolution),
        ModeSource::Dialog(layout) => dialog::install(layout),
    }
    session::settle(cfg, resolution);
    render_entry::arm(applied);

    // This must be done before the process has a window. The current thread may be a launcher's,
    // so the awareness of the thread that creates the game's window is set in `screen::plan`.
    screen::declare_process_dpi_awareness();
    crash::install_handlers();
    console::install();
    tunables::install(pass);
    ansi::install(pass);
    if let Some(archive) = desc.shift_jis_archive {
        ansi::install_file_names(archive, pass);
    }
    info!(kind = "boot_complete");
}

/// The status of `neopatch.ini` for the session manifest.
fn config_file_status(ini: &IoResult<Vec<u8>>) -> &'static str {
    match ini {
        Ok(_) => "read",
        Err(e) if e.kind() == IoErrorKind::NotFound => "missing",
        Err(_) => "unreadable",
    }
}

/// Logs a warning if the configuration file is unreadable and for each ignored line.
fn report_config(ini: &IoResult<Vec<u8>>, ignored: &[Ignored]) {
    // There is no warning for a missing file since the manifest records it.
    if let Err(e) = ini
        && e.kind() != IoErrorKind::NotFound
    {
        // Every key is at its default.
        warn!(kind = "config_unreadable", error = %e);
    }
    for Ignored { line, section, text, reason } in ignored {
        warn!(kind = "config_ignored", line, section = %section, text = %text, reason = ?reason);
    }
}

/// Handles `DllMain`'s process detach. `terminating` indicates whether the process is exiting rather than unloading the library,
/// which no supported game does.
///
/// If the process is exiting, then the log ends with the event `process_exit`. `DllMain` is not called
/// if the process is killed or fails fast, so a log with neither this event nor a crash report
/// belongs to a process that hung or was ended from outside.
pub fn detach(terminating: bool) {
    if terminating {
        log::record_exit();
    }
}
