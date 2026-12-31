//! What stays around every page (app/chrome.rs): the sidebar's badges and status, the launch bar
//! (what the game starts with, unsaved changes, PLAY / CLOSE GAME, why it cannot start), and the
//! polling the page does when the backend wakes it.

use serde_json::{Value, json};
use tauri::{AppHandle, State};

use super::{App, with};
use crate::core::{Core, plain_blocker, short_tag};
use crate::update::State as U;

pub fn shell(c: &mut Core) -> Value {
    let blockers = c.blockers();
    let running = c.running();
    let unsaved = c.game_page.unsaved();
    let first = !c.cache_filled();
    let crashed = c.last_run_crashed();
    let mods_on = c.mods_list().iter().filter(|m| m.on).count();
    let art_key = {
        let i = c.game_info();
        format!("{:?}|{:?}", i.splash, i.logo)
    };
    let summary = c.launch_summary();
    let runtime = c
        .d
        .runtime_version
        .as_deref()
        .map(|v| v.trim().trim_start_matches("revive-runtime ").to_owned())
        .unwrap_or_else(|| "not found".to_owned());
    let update = match c.updater.state() {
        U::Available(r) => json!({"state": "available", "tag": short_tag(&r.tag), "full": r.tag}),
        U::Downloading { release, done } => json!({"state": "downloading", "tag": short_tag(&release.tag),
            "pct": if release.size == 0 { 0.0 } else { done as f64 / release.size as f64 * 100.0 }}),
        U::Checking => json!({"state": "checking"}),
        U::UpToDate => json!({"state": "uptodate"}),
        U::Failed(why) => json!({"state": "failed", "why": why}),
        U::DeveloperBuild => json!({"state": "developer"}),
        U::Started => json!({"state": "started"}),
        U::Idle => json!({"state": "idle"}),
    };
    json!({
        "running": running,
        "preparing": c.preparing(),
        "closing": c.closing.is_some(),
        "can_play": blockers.is_empty(),
        "blockers": blockers,
        "blocker": blockers.first().map(|b| plain_blocker(b)),
        "summary": summary,
        "unsaved": unsaved,
        "first_start": first,
        "crashed": crashed,
        "mods_on": mods_on,
        "copying": c.copying(),
        "runtime": runtime,
        "launcher": crate::settings::build_text().replace("build ", ""),
        "update": update,
        "plain_background": c.user.plain_background,
        "guide": c.guide_at_start,
        "import_offer": c.import_offer,
        // Which game art the page shows (Play's game_art reads it); changes with the game picked.
        "game_art_key": art_key,
    })
}

#[tauri::command(async)]
pub fn shell_view(app: State<App>, h: AppHandle) -> Value {
    with(&app, &h, shell)
}

/// After a `wake`: the game's output and end, a copy's progress, the update's state.
#[tauri::command(async)]
pub fn poll(app: State<App>, h: AppHandle) -> Value {
    super::woke(&app);
    with(&app, &h, |c| {
        c.poll();
        if matches!(c.updater.state(), U::Started) {
            // The installer runs: the launcher closes, as the egui one does.
            h.exit(0);
        }
        shell(c)
    })
}

/// PLAY (F5), or CLOSE GAME while it runs.
#[tauri::command(async)]
pub fn play_or_close(app: State<App>, h: AppHandle) -> Value {
    with(&app, &h, |c| {
        c.play_or_close();
        shell(c)
    })
}

/// Ctrl+S, and the launch bar's "unsaved · Save".
#[tauri::command(async)]
pub fn save_settings(app: State<App>, h: AppHandle) -> Value {
    with(&app, &h, |c| {
        c.save_game_settings();
        shell(c)
    })
}

/// The walkthrough was closed: not shown at the start again.
#[tauri::command(async)]
pub fn dismiss_guide(app: State<App>, h: AppHandle) {
    with(&app, &h, |c| {
        c.guide_at_start = false;
        c.user.walkthrough_seen = true;
    })
}

/// The sidebar's and top bar's Install update (not while the game runs).
#[tauri::command(async)]
pub fn update_install(app: State<App>, h: AppHandle) -> Value {
    with(&app, &h, |c| {
        if let U::Available(rel) = c.updater.state() {
            if c.running() || c.preparing() {
                c.say("Finish pipeline preparation and close the game before updating.", "attn");
            } else {
                c.updater.install(rel, c.wake.clone());
            }
        }
        shell(c)
    })
}

/// Check for updates again.
#[tauri::command(async)]
pub fn update_check(app: State<App>, h: AppHandle) -> Value {
    with(&app, &h, |c| {
        c.updater.check(c.wake.clone());
        shell(c)
    })
}

// ---------------------------------------------------------------------------------------------
// The first run's dialogs (app.rs): the walkthrough, and the offer to bring saves from an
// earlier install.

fn check(c: &crate::settings::Check) -> Value {
    use crate::settings::Check;
    let kind = match c {
        Check::Ok(_) => "ok",
        Check::Warn(_) => "warn",
        Check::Bad(_) => "err",
    };
    json!({"kind": kind, "text": c.text()})
}

/// The walkthrough's figures: the path checks, the cache, the settings against the defaults.
pub fn guide(c: &mut Core) -> Value {
    use crate::settings::{BudgetChoice, ConsoleChoice, check_dir, check_fidelityfx, check_game_exe, check_runtime_exe};
    let p = &c.d.facts.paths;
    let checks = [
        ("Game", check_game_exe(p.game_exe.as_deref())),
        ("Runtime", check_runtime_exe(p.runtime_exe.as_deref(), c.d.runtime_version.as_deref())),
        ("FidelityFX (FSR)", check_fidelityfx(p.fidelityfx_dir.as_deref()).check),
        ("Saves and settings", check_dir(&p.data_dir)),
        ("Cache", check_dir(&p.cache_dir)),
    ];
    let u = &c.user;
    json!({
        "paths": checks.iter().map(|(w, k)| json!({"what": w, "check": check(k)})).collect::<Vec<_>>(),
        "cache_filled": c.cache_filled(),
        "settings": [
            ["Console: auto", u.console == ConsoleChoice::Auto, "Series S on a card under 12 GB"],
            ["Stream budget: auto", u.stream_budget == BudgetChoice::Auto, "lower on a card with less memory"],
            ["Frame-rate cap: 60", u.frame_rate == 60, "the default"],
            ["Intro video: skipped", !u.intro_video, "straight to the game"],
        ],
    })
}

#[tauri::command(async)]
pub fn guide_view(app: State<App>, h: AppHandle) -> Value {
    with(&app, &h, guide)
}

/// The walkthrough's "Use these settings": the launcher's defaults for the run.
#[tauri::command(async)]
pub fn guide_use_defaults(app: State<App>, h: AppHandle) -> Value {
    with(&app, &h, |c| {
        let d = crate::settings::UserSettings::default();
        let u = &mut c.user;
        u.skip_first_tune = true;
        u.console = d.console;
        u.stream_budget = d.stream_budget;
        u.frame_rate = d.frame_rate;
        u.intro_video = d.intro_video;
        u.trainer = d.trainer;
        u.ds_triggers = d.ds_triggers;
        u.prompts = d.prompts;
        c.persist();
        guide(c)
    })
}

/// The import offer: the earlier install picked, what it would copy, the copy's progress.
pub fn import(c: &mut Core, with_cache: bool) -> Value {
    let data = c.d.facts.paths.data_dir.clone();
    let runtime_dir = c.d.facts.paths.workdir();
    let cache = c.d.facts.paths.cache_dir.clone();
    let root = match &c.install_folder {
        Some(p) => crate::gamedata::install_root(p),
        None => Err("no folder chosen".into()),
    };
    let has_cache = root.as_ref().is_ok_and(|r| r.join("cache").is_dir());
    let items = root.as_ref().map_err(Clone::clone).and_then(|r| {
        crate::gamedata::saves_import(r, &data, runtime_dir.as_deref(), (with_cache && has_cache).then_some(cache.as_path()))
    });
    let progress = c.copy.as_ref().map(|job| {
        let p = job.progress();
        json!({
            "what": job.what, "fraction": p.fraction(), "counting": p.bytes_total == 0 && p.done.is_none(),
            "files_done": p.files_done, "files_total": p.files_total,
            "gb_done": p.bytes_done as f64 / (1u64 << 30) as f64, "gb_total": p.bytes_total as f64 / (1u64 << 30) as f64,
            "current": p.current,
        })
    });
    json!({
        "folder": c.install_folder.as_ref().map(|p| p.display().to_string()).unwrap_or_default(),
        "root": match &root { Ok(r) => check(&crate::settings::Check::Ok(format!("earlier install at {}", r.display()))), Err(e) => check(&crate::settings::Check::Warn(e.clone())) },
        "has_cache": has_cache,
        "copies": items.as_ref().ok().map(|l| l.iter().filter_map(|i| i.from.file_name().map(|n| n.to_string_lossy().into_owned())).collect::<Vec<_>>()),
        "error": match (&root, &items) { (Ok(_), Err(e)) => Some(e.clone()), _ => None },
        "no_runtime": runtime_dir.is_none(),
        "can": items.as_ref().is_ok_and(|l| !l.is_empty()) && !c.copying() && !c.running() && !c.preparing(),
        "progress": progress,
        "open": c.import_offer,
    })
}

#[tauri::command(async)]
pub fn import_view(app: State<App>, h: AppHandle, with_cache: bool) -> Value {
    with(&app, &h, |c| import(c, with_cache))
}

#[tauri::command(async)]
pub fn import_set_folder(app: State<App>, h: AppHandle, folder: String, with_cache: bool) -> Value {
    with(&app, &h, |c| {
        c.install_folder = (!folder.trim().is_empty()).then(|| std::path::PathBuf::from(folder.trim()));
        import(c, with_cache)
    })
}

#[tauri::command(async)]
pub fn import_pick_folder(app: State<App>, h: AppHandle, with_cache: bool) -> Value {
    let start = with(&app, &h, |c| c.install_folder.clone()).or_else(|| {
        std::env::var_os("USERPROFILE").map(|h| std::path::PathBuf::from(h).join("Downloads"))
    });
    let mut dlg = rfd::FileDialog::new().set_title("Your earlier install (the folder with bin\\ and data\\)");
    if let Some(s) = start.filter(|s| s.is_dir()) {
        dlg = dlg.set_directory(s);
    }
    let picked = dlg.pick_folder();
    with(&app, &h, |c| {
        if picked.is_some() {
            c.install_folder = picked;
        }
        import(c, with_cache)
    })
}

/// Import: the copy starts; the dialog closes when it has finished (the result is a toast).
#[tauri::command(async)]
pub fn import_start(app: State<App>, h: AppHandle, with_cache: bool) -> Value {
    with(&app, &h, |c| {
        let v = import(c, with_cache);
        if v["can"].as_bool() == Some(true) {
            let data = c.d.facts.paths.data_dir.clone();
            let runtime_dir = c.d.facts.paths.workdir();
            let cache = c.d.facts.paths.cache_dir.clone();
            if let Some(Ok(root)) = c.install_folder.as_deref().map(crate::gamedata::install_root) {
                let has_cache = root.join("cache").is_dir();
                if let Ok(items) = crate::gamedata::saves_import(
                    &root,
                    &data,
                    runtime_dir.as_deref(),
                    (with_cache && has_cache).then_some(cache.as_path()),
                ) {
                    c.start_copy("saves and settings", items);
                    c.import_started = true;
                    c.user.import_offer_answered = true;
                }
            }
        }
        import(c, with_cache)
    })
}

/// "No, start fresh" (or closed): not offered again at the start; Tools > Saves offers it.
#[tauri::command(async)]
pub fn import_close(app: State<App>, h: AppHandle) {
    with(&app, &h, |c| {
        c.import_offer = false;
        c.import_started = false;
        c.user.import_offer_answered = true;
    })
}

/// The theme shown (js/themes.js), kept with the settings: the game's menus start in it.
#[tauri::command(async)]
pub fn launcher_theme(app: State<App>, h: AppHandle, id: String) {
    if id.len() <= 16 && id.bytes().all(|b| b.is_ascii_lowercase()) {
        let id = if id == "red" { String::new() } else { id };
        with(&app, &h, |c| {
            if c.user.theme != id {
                c.user.theme = id;
            }
        })
    }
}

/// The window's icon (taskbar, Alt+Tab) in the page's theme colours (js/themes.js): the red of the
/// emblem and its tile's edge turned into `top` to `bottom`. The exe's own icon stays as built.
#[tauri::command(async)]
pub fn window_icon(w: tauri::WebviewWindow, top: [u8; 3], bottom: [u8; 3]) {
    let rgba = themed(crate::mark::icon_rgba(64), 64, top, bottom);
    let _ = w.set_icon(tauri::image::Image::new_owned(rgba, 64, 64));
}

/// `rgba` (`side` pixels wide) with its share of the brand red replaced, row by row from `top` to
/// `bottom`. Every pixel of the icon is a mix of the near-black tile, white and that red: red is
/// the only one of them whose red and green channels differ.
fn themed(mut rgba: Vec<u8>, side: usize, top: [u8; 3], bottom: [u8; 3]) -> Vec<u8> {
    let red = crate::mark::RED.map(f32::from);
    if top == crate::mark::RED && bottom == top {
        return rgba;
    }
    let last = (rgba.len() / 4 / side).saturating_sub(1).max(1) as f32;
    for (i, p) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let down = (i / side) as f32 / last;
        let share = ((f32::from(p[0]) - f32::from(p[1])) / (red[0] - red[1])).clamp(0.0, 1.0);
        for c in 0..3 {
            let to = f32::from(top[c]) + (f32::from(bottom[c]) - f32::from(top[c])) * down;
            p[c] = (f32::from(p[c]) + (to - red[c]) * share).round().clamp(0.0, 255.0) as u8;
        }
    }
    rgba
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_icon_takes_the_theme_and_keeps_its_white() {
        let green = [118, 185, 0];
        let was = crate::mark::icon_rgba(64);
        let now = themed(was.clone(), 64, green, green);
        let (mut coloured, mut white) = (0, 0);
        for (a, b) in was.as_chunks::<4>().0.iter().zip(now.as_chunks::<4>().0) {
            assert_eq!(a[3], b[3]);
            if a[0] > 250 && a[1] < 30 && a[3] == 255 {
                assert!((0..3).all(|c| b[c].abs_diff(green[c]) < 8), "{a:?} became {b:?}");
                coloured += 1;
            }
            if a[..3].iter().all(|&v| v > 240) {
                assert!(b[..3].iter().all(|&v| v > 225), "{a:?} became {b:?}");
                white += 1;
            }
        }
        assert!(coloured > 100 && white > 100, "{coloured} {white}");
        assert_eq!(themed(was.clone(), 64, crate::mark::RED, crate::mark::RED), was);
    }
}
