//! The commands the page calls (`invoke`). One module per page; each page's module is registered
//! by one line below and one group in [`handler`]. Every command takes the launcher's state
//! through [`with`], which also saves `launcher.toml` when a choice changed (as the egui window
//! does after each frame) and sends the messages said meanwhile to the page as `toast` events.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tauri::{AppHandle, Emitter};

use crate::core::Core;

pub mod shell;
pub mod play;
pub mod settings;
pub mod warmup;
pub mod mods;
pub mod mods_trash;
pub mod tools;
pub mod help;
pub mod keys;
pub mod keys_file;

/// The state behind the page: made at the first command (reading the hardware takes a moment).
#[derive(Default)]
pub struct App {
    core: Mutex<Option<Core>>,
    /// A `wake` event is on its way to the page (not sent again until the page polls).
    woken: Arc<AtomicBool>,
}

/// Runs `f` on the launcher's state, then saves a changed `launcher.toml` and sends the toasts.
pub fn with<R>(app: &App, handle: &AppHandle, f: impl FnOnce(&mut Core) -> R) -> R {
    let mut guard = app.core.lock().unwrap_or_else(|e| e.into_inner());
    let core = guard.get_or_insert_with(|| {
        let (h, woken) = (handle.clone(), app.woken.clone());
        // The game's output, a copy's progress, the update check: the page polls once per wake.
        Core::new(Arc::new(move || {
            if !woken.swap(true, Ordering::AcqRel) {
                let _ = h.emit("wake", ());
            }
        }))
    });
    let r = f(core);
    core.persist();
    for t in core.toasts.drain(..) {
        let _ = handle.emit("toast", t);
    }
    r
}

/// The page asks for what changed since a `wake`.
pub fn woke(app: &App) {
    app.woken.store(false, Ordering::Release);
}

/// Every command of every page.
pub fn handler() -> impl Fn(tauri::ipc::Invoke) -> bool + Send + Sync + 'static {
    tauri::generate_handler![
        // shell (sidebar, title bar, launch bar, search index, toasts, poll)
        shell::shell_view, shell::window_icon, shell::launcher_theme, shell::poll, shell::play_or_close, shell::save_settings, shell::dismiss_guide,
        shell::update_install, shell::update_check, shell::guide_view, shell::guide_use_defaults, shell::import_view,
        shell::import_set_folder, shell::import_pick_folder, shell::import_start, shell::import_close,
        // play
        play::play_view, play::pick_game_exe, play::detect_settings, play::set_launch_option, play::create_shortcut,
        play::game_output, play::game_art, play::run_performance,
        // settings
        settings::settings_view, settings::set_setting, settings::apply_profile, settings::revert_settings,
        settings::reset_all_settings, settings::export_settings, settings::import_settings, settings::search_index,
        settings::settings_install_sdk, settings::settings_cancel_sdk,
        settings::saves_backup_zip, settings::saves_pick_zip, settings::saves_restore_zip,
        // warmup
        warmup::prepare_pipelines, warmup::play_prepared, warmup::cancel_preparation,
        warmup::warmup_compile_shader_pack, warmup::warmup_install_dxc, warmup::warmup_cancel_shader_pack,
        warmup::warmup_view, warmup::warmup_open_cache, warmup::warmup_rebuild, warmup::warmup_pick_install,
        warmup::warmup_set_install, warmup::warmup_import, warmup::warmup_import_recording, warmup::warmup_cancel_copy,
        warmup::fix_nvidia_heap, warmup::open_power_settings,
        // mods
        mods::mods_view, mods::mods_set_builtin, mods::mods_toggle, mods::mods_add_dialog, mods::mods_add_paths,
        mods::mods_remove, mods::mods_open_folder,
        // tools
        tools::tools_view, tools::tools_set_fix, tools::tools_fixes_off, tools::tools_crash_fix_on, tools::tools_zip_report,
        tools::tools_log, tools::tools_open_folder, tools::tools_backup_now, tools::tools_restore, tools::tools_import_saves,
        tools::tools_detect_again, tools::tools_memory_settings, tools::tools_shortcut, tools::tools_set_path,
        tools::tools_pick_path, tools::tools_set_extra, tools::tools_extra, tools::tools_set_log_level,
        // keys
        keys::keys_view, keys::keys_save,
        // help
        help::help_view, help::help_open_link, help::help_zip_report, help::help_show_guide,
    ]
}
