//! The game's creation of Direct3D, where the render thread is first entered.

use crate::config_mode::apply as apply_config_mode;
use crate::hooks::patch::Applied;
use crate::hooks::watch::report_imports;
use crate::thread::MainToken;
use std::sync::OnceLock;
use tracing::info;
use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::System::Threading::AvSetMmThreadCharacteristicsW;
use windows_sys::w;

/// The patches applied by the boot. Unset if the boot left the game vanilla.
static APPLIED: OnceLock<Applied> = OnceLock::new();

/// Stores the patches applied by the boot. Only the first call has an effect.
pub(crate) fn arm(applied: Applied) {
    drop(APPLIED.set(applied));
}

/// Called at the start of every `Direct3DCreate8` or `Direct3DCreate9` call by the game, before the game creates its window.
/// The first call claims the calling thread as the render thread. Every call sets the display mode of a game without a startup dialog.
pub(crate) fn direct3d_creating() {
    if let Some(tok) = MainToken::claim() {
        enter_render_thread(&tok);
    }
    apply_config_mode();
}

/// Registers the render thread with MMCSS, then rechecks the patches and reports the imports that a tool has taken.
/// This is done here because tools have been injected by now.
fn enter_render_thread(tok: &MainToken) {
    register_mmcss(tok);
    let applied = APPLIED.get().unwrap();
    let intact = applied.recheck();
    // The hooks of these imports still run even if a tool has taken an import's slot.
    let imports: Vec<_> = intact.iter().filter_map(|site| site.import).collect();
    let patches_displaced = applied.len() - intact.len();
    let imports_taken = report_imports(&imports);
    info!(kind = "render_thread_entry", patches_displaced, imports_taken);
}

/// Registers the render thread with the MMCSS "Games" task.
fn register_mmcss(_tok: &MainToken) {
    let mut task_idx = 0;
    let h = unsafe { AvSetMmThreadCharacteristicsW(w!("Games"), &raw mut task_idx) };
    let os_error = if h.is_null() { unsafe { GetLastError() } } else { 0 };
    info!(
        kind = "mmcss_register",
        ok = !h.is_null(),
        os_error = format_args!("{os_error:#x}"),
    );
}
