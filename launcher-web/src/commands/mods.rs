//! Mods (app/pages.rs `mods_page`): the built-in options (the F10 menu's look, the controller in
//! mod menus, the RTX 30 frame generation unlock) and the `.dll`/`.asi` files in the runtime's
//! mods folders (`mods.rs`): turned on and off by renaming to `.off`, added by copying into the
//! user's folder (from the file dialog or dropped on the window), removed to the Recycle Bin.

use std::path::PathBuf;

use serde_json::{Value, json};
use tauri::{AppHandle, State};

use super::{App, with};
use crate::core::Core;

/// Whether this PC's graphics card is NVIDIA's (the frame generation unlock is offered only then).
fn nvidia(c: &Core) -> bool {
    c.hw.gpu().is_some_and(|g| g.vendor_id == crate::hw::VENDOR_NVIDIA)
}

pub fn view(c: &mut Core) -> Value {
    let data = c.data_dir();
    let nvidia = nvidia(c);
    let style_new = c.game_page.start_current(&data, "style") == "new";
    let style_pending = c.game_page.start_pending("style");
    let mfg = c.game_page.start_current(&data, "mfg_unlocker") == "1";
    let mfg_pending = c.game_page.start_pending("mfg_unlocker");
    let user_folder = crate::mods::user_folder();
    let mods: Vec<Value> = c
        .mods_list()
        .iter()
        .map(|m| {
            let folder = m.path.parent().map(|p| p.display().to_string()).unwrap_or_default();
            json!({
                "name": m.name,
                "on": m.on,
                "size": m.size,
                "size_text": crate::saves::size_text(m.size),
                "folder": folder,
                "user": m.path.parent() == Some(user_folder.as_path()),
            })
        })
        .collect();
    json!({
        "builtin": {
            "style_new": style_new,
            "style_pending": style_pending,
            "trainer": c.user.trainer,
            "mfg": mfg,
            "mfg_pending": mfg_pending,
            "nvidia": nvidia,
        },
        "mods": mods,
        "user_folder": user_folder.display().to_string(),
        "running": c.running(),
    })
}

#[tauri::command(async)]
pub fn mods_view(app: State<App>, h: AppHandle) -> Value {
    with(&app, &h, view)
}

/// A built-in option: `style` (the ReVIve look for the F10 menu: `new`, else `classic`, an unsaved
/// start option), `trainer` (controller in mod menus: launcher.toml) or `mfg` (the frame
/// generation unlock: `mfg_unlocker` 1/0, an unsaved start option; NVIDIA only).
#[tauri::command(async)]
pub fn mods_set_builtin(app: State<App>, h: AppHandle, key: String, on: bool) -> Result<Value, String> {
    with(&app, &h, |c| {
        let data = c.data_dir();
        match key.as_str() {
            "style" => {
                c.game_page.start_current(&data, "style");
                c.game_page.propose_start("style", if on { "new" } else { "classic" });
            }
            "trainer" => c.user.trainer = on,
            "mfg" => {
                if !nvidia(c) {
                    return Err("For NVIDIA cards only: not offered on this PC.".into());
                }
                c.game_page.start_current(&data, "mfg_unlocker");
                c.game_page.propose_start("mfg_unlocker", if on { "1" } else { "0" });
            }
            k => return Err(format!("unknown option {k}")),
        }
        Ok(view(c))
    })
}

/// Turns the mod `name` on or off (renames it to or from `<name>.off`).
#[tauri::command(async)]
pub fn mods_toggle(app: State<App>, h: AppHandle, name: String, on: bool) -> Value {
    with(&app, &h, |c| {
        let found = c.mods_list().iter().find(|m| m.name == name).cloned();
        match found {
            Some(m) => match crate::mods::set_on(&m, on) {
                Ok(_) => c.say(
                    format!(
                        "{} is {} at the next start.",
                        m.name,
                        if on { "loaded" } else { "not loaded" }
                    ),
                    "ok",
                ),
                Err(e) => c.say(format!("{} not changed: {e}", m.name), "err"),
            },
            None => c.say(format!("{name} not changed: it is no longer in the mods folders."), "err"),
        }
        c.mods.at = None;
        view(c)
    })
}

/// Copies a file into the user's mods folder, with the egui launcher's message.
fn add_mod(c: &mut Core, f: &std::path::Path) {
    match crate::mods::add(f) {
        Ok(p) => c.say(
            format!(
                "{} added: it loads at the next start.",
                p.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            ),
            "ok",
        ),
        Err(e) => c.say(format!("Not added: {e}"), "err"),
    }
    c.mods.at = None;
}

/// "Add a mod…": the file dialog (outside the lock), then the picked files are copied.
#[tauri::command(async)]
pub fn mods_add_dialog(app: State<App>, h: AppHandle) -> Value {
    let picked = rfd::FileDialog::new()
        .set_title("Add a mod")
        .add_filter("Mods", &["dll", "asi"])
        .pick_files();
    with(&app, &h, |c| {
        for f in picked.unwrap_or_default() {
            add_mod(c, &f);
        }
        view(c)
    })
}

/// Files dropped on the window go into the mods folder.
#[tauri::command(async)]
pub fn mods_add_paths(app: State<App>, h: AppHandle, paths: Vec<String>) -> Value {
    with(&app, &h, |c| {
        for p in paths.iter().filter(|p| !p.trim().is_empty()) {
            add_mod(c, &PathBuf::from(p));
        }
        view(c)
    })
}

/// Removes the mod `name` (on or off) to the Recycle Bin. The page asks first.
#[tauri::command(async)]
pub fn mods_remove(app: State<App>, h: AppHandle, name: String) -> Value {
    with(&app, &h, |c| {
        let found = c.mods_list().iter().find(|m| m.name == name).cloned();
        match found {
            Some(m) => match super::mods_trash::to_recycle_bin(&m.path) {
                Ok(()) => c.say(format!("{} moved to the Recycle Bin: it is not loaded any more.", m.name), "ok"),
                Err(e) => c.say(format!("{} not removed: {e}", m.name), "err"),
            },
            None => c.say(format!("{name} not removed: it is no longer in the mods folders."), "err"),
        }
        c.mods.at = None;
        view(c)
    })
}

/// Opens the user's mods folder (made first when missing), or the folder of the mod `name`.
#[tauri::command(async)]
pub fn mods_open_folder(app: State<App>, h: AppHandle, name: Option<String>) {
    with(&app, &h, |c| {
        let dir = name
            .and_then(|n| c.mods_list().iter().find(|m| m.name == n).and_then(|m| m.path.parent().map(PathBuf::from)))
            .unwrap_or_else(crate::mods::user_folder);
        c.open_folder(&dir);
    })
}
