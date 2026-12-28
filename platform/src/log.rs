//! Per-session logging.
//!
//! Each session writes `events.log`, `manifest.txt`, and any crash minidumps into `<log_root>/<session_id>/`.
//! The log root is the first of these directories where the session's files can be created:
//!
//! 1. `<install_dir>\neopatch_logs\`
//! 2. `%LOCALAPPDATA%\neopatch_logs\`
//! 3. `%TEMP%\neopatch_logs\`
//!
//! Directories redirected into `VirtualStore` by UAC virtualization are skipped.

use crate::log_at;
use crate::modules::{host_image_stamp, our_dll_range};
use crate::system::{compat_layers, windows_version, wine_version};
use neopatch_policy::config::{Config, LogLevel};
use neopatch_policy::logfmt::{SESSIONS_TO_KEEP, retention_targets, session_id};
use std::cell::Cell;
use std::env::var_os;
use std::fmt::{Arguments, Debug, Write as _};
use std::fs::{File, canonicalize, create_dir_all, read_dir, remove_dir, remove_dir_all, remove_file, write};
use std::io::{Result as IoResult, Write as _};
use std::path::{Path, PathBuf};
use std::process::id as process_id;
use std::sync::OnceLock;
use std::time::Instant;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::set_global_default;
use tracing::{Event, Level, Metadata, Subscriber, info};
use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::System::SystemInformation::{GetLocalTime, GetSystemTime};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;

/// The session's log.
struct Log {
    /// The log file.
    events: File,
    /// The session directory.
    dir: PathBuf,
    /// The maximum level of logged events.
    level: Level,
    /// When [`init`] was called. Timestamps are relative to this.
    start: Instant,
}

impl Log {
    /// Writes one event line to the file in one write. The line has the timestamp, thread ID, and level,
    /// followed by what `fields` appends. Each field has a leading space.
    fn write_line(&self, level: Level, fields: impl FnOnce(&mut String)) {
        #[thread_local]
        static LINE_BUF: Cell<String> = Cell::new(String::new());

        let mut line = LINE_BUF.take();
        line.clear();
        line.reserve(512);
        let tid = unsafe { GetCurrentThreadId() };
        let elapsed = self.start.elapsed();
        let (secs, millis) = (elapsed.as_secs(), elapsed.subsec_millis());
        _ = write!(line, "[t={secs}.{millis:03}s tid={tid}] level={level}");
        fields(&mut line);
        line.push('\n');
        drop((&self.events).write_all(line.as_bytes()));
        LINE_BUF.set(line);
    }

    /// Writes one event line with `fields` without going through the subscriber.
    fn record(&self, level: Level, fields: Arguments<'_>) {
        self.write_line(level, |line| _ = write!(line, " {fields}"));
    }
}

/// The session's log. Unset before [`init`], if logging is off, or if no log root is usable.
static LOG: OnceLock<Log> = OnceLock::new();

const BUILD: &str = match option_env!("NEOPATCH_BUILD") {
    Some(b) if b.is_empty() => panic!("NEOPATCH_BUILD is set but empty; it must specify the commit"),
    Some(b) => b,
    None => "dev",
};

/// Creates the session directory, opens `events.log`, writes `manifest.txt`, and installs the global `tracing` subscriber.
/// Does nothing if logging is off or no log root is usable.
pub(crate) fn init(install_dir: &Path, cfg: &Config, config_file: &str, host_exe: &Path, game_id: &str, version: &str) {
    let Some(level) = level_of(cfg.log.level) else {
        return;
    };

    let start = Instant::now();
    let id = make_session_id(game_id);
    let mut decisions = Vec::new();
    let Some((log_root, dir, events)) = claim_log_root(install_dir, &id, &mut decisions) else {
        return;
    };
    apply_retention(&log_root, &id);
    let game = format!("{game_id} {version}");
    write_manifest(&dir, host_exe, cfg, config_file, &log_root, &game);
    let log = LOG.get_or_init(|| Log { events, dir, level, start });
    drop(set_global_default(SessionLog(log)));

    info!(
        kind = "log_init",
        neopatch_version = env!("CARGO_PKG_VERSION"),
        build = BUILD,
        session_dir = %log.dir.display(),
    );
    for (path, outcome) in decisions {
        log_at!(outcome.chosen() => info / warn,
            kind = "log_root_decision",
            candidate = %path.display(),
            outcome = ?outcome,
        );
    }
}

/// Flushes log writes to disk. This can be called while crashing or exiting.
pub(crate) fn flush() {
    if let Some(log) = LOG.get() {
        drop(log.events.sync_data());
    }
}

/// Logs a fault regardless of the configured level. This does not go through the subscriber,
/// so faults raised inside the subscriber are also logged.
pub(crate) fn record_fault(fields: Arguments<'_>) {
    if let Some(log) = LOG.get() {
        log.record(Level::ERROR, fields);
    }
}

/// Logs the process' exit.
pub(crate) fn record_exit() {
    if let Some(log) = LOG.get()
        && Level::INFO <= log.level
    {
        log.record(Level::INFO, format_args!("kind=\"process_exit\""));
    }
}

/// The directory for minidumps. Returns `None` if there is no session log.
pub(crate) fn dump_dir() -> Option<&'static Path> {
    LOG.get().map(|log| log.dir.as_path())
}

fn level_of(level: LogLevel) -> Option<Level> {
    match level {
        LogLevel::Off => None,
        LogLevel::Error => Some(Level::ERROR),
        LogLevel::Warn => Some(Level::WARN),
        LogLevel::Info => Some(Level::INFO),
        LogLevel::Debug => Some(Level::DEBUG),
    }
}

fn make_session_id(game_id: &str) -> String {
    let mut st = SYSTEMTIME::default();
    unsafe { GetSystemTime(&raw mut st) };
    let pid = process_id();
    session_id(
        (st.wYear, st.wMonth, st.wDay),
        (st.wHour, st.wMinute, st.wSecond),
        pid,
        game_id,
    )
}

/// The outcome of trying a log root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    /// The session's log was created.
    Chosen,
    /// The session's log was created, but whether the directory was redirected could not be checked.
    ChosenUnverified,
    /// The session directory could not be created.
    CreateFailed,
    /// The log file could not be created.
    LogCreateFailed,
    /// The session directory was redirected into `VirtualStore`.
    VirtualStoreRedirected,
}

impl Outcome {
    const fn chosen(self) -> bool {
        matches!(self, Self::Chosen | Self::ChosenUnverified)
    }
}

/// Tries each log root. Returns the first usable root, its session directory, and the opened `events.log`.
/// The outcome of each root tried is appended to `decisions`.
fn claim_log_root(
    install_dir: &Path,
    id: &str,
    decisions: &mut Vec<(PathBuf, Outcome)>,
) -> Option<(PathBuf, PathBuf, File)> {
    let candidates = [
        Some(install_dir.join("neopatch_logs")),
        env_subdir("LOCALAPPDATA"),
        env_subdir("TEMP"),
    ];
    for root in candidates.into_iter().flatten() {
        match claim_session_dir(&root, id, |dir| canonicalize(dir)) {
            Ok((session_dir, file, outcome)) => {
                decisions.push((root.clone(), outcome));
                return Some((root, session_dir, file));
            }
            Err(outcome) => decisions.push((root, outcome)),
        }
    }
    None
}

fn env_subdir(var: &str) -> Option<PathBuf> {
    var_os(var).map(|dir| PathBuf::from(dir).join("neopatch_logs"))
}

/// Creates `<root>/<id>/` and opens `events.log` in it. `resolve` returns the directory's actual path.
/// The root is still used if the path cannot be resolved.
fn claim_session_dir(
    root: &Path,
    id: &str,
    resolve: impl FnOnce(&Path) -> IoResult<PathBuf>,
) -> Result<(PathBuf, File, Outcome), Outcome> {
    let session_dir = root.join(id);
    if create_dir_all(&session_dir).is_err() {
        return Err(Outcome::CreateFailed);
    }
    let log = session_dir.join("events.log");
    let Ok(file) = File::create(&log) else {
        drop(remove_dir(&session_dir));
        return Err(Outcome::LogCreateFailed);
    };
    let outcome = match resolve(&session_dir) {
        Ok(resolved)
            if resolved
                .components()
                .any(|c| c.as_os_str().eq_ignore_ascii_case("VirtualStore")) =>
        {
            drop(file);
            drop(remove_file(&log));
            drop(remove_dir(&session_dir));
            return Err(Outcome::VirtualStoreRedirected);
        }
        Ok(_) => Outcome::Chosen,
        Err(_) => Outcome::ChosenUnverified,
    };
    Ok((session_dir, file, outcome))
}

/// Deletes the game's oldest session directories so that at most [`SESSIONS_TO_KEEP`] remain, including the current one.
fn apply_retention(log_root: &Path, current: &str) {
    let Ok(entries) = read_dir(log_root) else {
        return;
    };
    let names = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| {
            let p = e.path();
            p.join("manifest.txt").exists() || p.join("events.log").exists()
        })
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    for target in retention_targets(names, current, SESSIONS_TO_KEEP) {
        drop(remove_dir_all(log_root.join(target)));
    }
}

/// Writes `manifest.txt`, which describes the session's environment and configuration.
fn write_manifest(session_dir: &Path, host_exe: &Path, cfg: &Config, config_file: &str, log_root: &Path, game: &str) {
    let mut m = String::with_capacity(2048);
    _ = writeln!(m, "neopatch_version={}", env!("CARGO_PKG_VERSION"));
    _ = writeln!(m, "build={BUILD}");
    if let Some(r) = our_dll_range() {
        _ = writeln!(m, "neopatch_base={:#010x}", r.base);
    }
    _ = writeln!(m, "windows={}", windows_version());
    if let Some(wine) = wine_version() {
        _ = writeln!(m, "wine={}", wine.display());
    }
    _ = writeln!(m, "host_exe={}", host_exe.display());
    // Compatibility layers can override the game's DPI awareness.
    for (set_for, layers) in compat_layers(host_exe) {
        _ = writeln!(m, "compat_layers_{set_for}={layers}");
    }
    if let Some((timestamp, size)) = host_image_stamp() {
        _ = writeln!(m, "host_image_timestamp={timestamp:#010x}");
        _ = writeln!(m, "host_image_size={size:#x}");
    }
    _ = writeln!(m, "log_root={}", log_root.display());
    _ = writeln!(m, "started_local={}", local_time_string());
    _ = writeln!(m, "config_file={config_file}");
    _ = writeln!(m, "config={cfg:#?}");
    _ = writeln!(m, "game={game}");
    drop(write(session_dir.join("manifest.txt"), m));
}

fn local_time_string() -> String {
    let mut st = SYSTEMTIME::default();
    unsafe { GetLocalTime(&raw mut st) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond,
    )
}

/// The `tracing` subscriber. Writes one line to the session's log per event. Spans are not used.
struct SessionLog(&'static Log);

impl Subscriber for SessionLog {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= &self.0.level
    }

    fn event(&self, event: &Event<'_>) {
        self.0.write_line(*event.metadata().level(), |line| {
            event.record(&mut FieldVisitor { out: line });
        });
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

struct FieldVisitor<'a> {
    out: &'a mut String,
}

impl Visit for FieldVisitor<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        _ = write!(self.out, " {}={:?}", field.name(), value);
    }
}

#[cfg(test)]
mod tests {
    use super::{Outcome, claim_session_dir};
    use std::env::temp_dir;
    use std::fs::{canonicalize, create_dir_all, remove_dir_all};
    use std::io::{Error, Write as _};
    use std::mem::DropGuard;
    use std::path::PathBuf;
    use std::process::id as process_id;

    /// A nonexistent log root in the temporary directory. Deleted when dropped.
    fn scratch(name: &str) -> DropGuard<PathBuf, impl FnOnce(PathBuf)> {
        let root = temp_dir().join(format!("neopatch_log_{name}_{}", process_id()));
        drop(remove_dir_all(&root));
        DropGuard::new(root, |root| drop(remove_dir_all(root)))
    }

    #[test]
    fn usable_root() {
        let root = scratch("plain");
        let (dir, mut file, outcome) = claim_session_dir(&root, "s1", |d| canonicalize(d)).unwrap();
        assert_eq!(outcome, Outcome::Chosen);
        assert_eq!(dir, root.join("s1"));
        file.write_all(b"line\n").unwrap();
        assert!(dir.join("events.log").is_file());
    }

    #[test]
    fn unresolved_root() {
        let root = scratch("unresolved");
        let (dir, _file, outcome) =
            claim_session_dir(&root, "s1", |_| Err(Error::other("Incorrect function."))).unwrap();
        assert_eq!(outcome, Outcome::ChosenUnverified);
        assert!(outcome.chosen());
        assert!(dir.join("events.log").is_file());
    }

    #[test]
    fn redirected_root() {
        let root = scratch("redirected");
        let outcome = claim_session_dir(&root, "s1", |_| {
            Ok(PathBuf::from(
                r"C:\Users\player\AppData\Local\VirtualStore\Program Files (x86)\th15\neopatch_logs\s1",
            ))
        });
        assert_eq!(outcome.err(), Some(Outcome::VirtualStoreRedirected));
        assert!(!root.join("s1").exists());
    }

    #[test]
    fn root_without_creatable_log() {
        let root = scratch("nolog");
        // A directory with the log's name prevents the log from being created.
        create_dir_all(root.join("s1").join("events.log")).unwrap();
        let outcome = claim_session_dir(&root, "s1", |d| canonicalize(d));
        assert_eq!(outcome.err(), Some(Outcome::LogCreateFailed));
    }
}
