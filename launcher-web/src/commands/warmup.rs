//! Warm-up (app/pages.rs `warmup_page`, app.rs `rebuild_card` / `cache_import_card`): the pipeline
//! cache's state and figures (counted on a thread), what warm-up does, the cache folder, rebuilding
//! the pipelines (asked once more first) and importing an earlier install's cache (a copy on a
//! thread with progress).

use std::path::PathBuf;

use serde_json::{Value, json};
use tauri::{AppHandle, State};

use super::{App, with};
use crate::core::Core;

/// The earlier install the user picked: its root, or why it is not one.
fn install_root(c: &Core) -> Result<PathBuf, String> {
    match &c.install_folder {
        Some(p) => crate::gamedata::install_root(p),
        None => Err("no folder chosen".into()),
    }
}

/// The copy of the picked install's cache, or why there is none.
fn import_items(c: &Core) -> Result<Vec<crate::gamedata::CopyItem>, String> {
    install_root(c).and_then(|r| crate::gamedata::cache_import(&r, &c.d.facts.paths.cache_dir))
}

/// The running copy's progress (any copy: the cache's, or the saves' from Tools), as `copy_progress`.
fn copy_view(c: &Core) -> Value {
    let Some(job) = &c.copy else { return Value::Null };
    let p = job.progress();
    let gb = |b: u64| b as f64 / (1u64 << 30) as f64;
    let counting = p.bytes_total == 0 && p.done.is_none();
    json!({
        "what": job.what,
        "counting": counting,
        "fraction": p.fraction(),
        "text": if counting {
            "counting the files…".to_owned()
        } else {
            format!(
                "{}: {} of {} files, {:.1} of {:.1} GB",
                job.what, p.files_done, p.files_total, gb(p.bytes_done), gb(p.bytes_total)
            )
        },
        "current": p.current,
        "done": p.done.is_some(),
    })
}

/// When the pipelines folder was last written (the last warm-up that built something).
fn pipelines_written(cache: &std::path::Path) -> Option<u64> {
    std::fs::metadata(cache.join("pipelines"))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
}

pub fn view(c: &mut Core) -> Value {
    let filled = c.cache_filled();
    let running = c.running();
    let copying = c.copying();
    let cache = c.d.facts.paths.cache_dir.clone();
    let stats = c.cache_figures().map(|s| {
        json!({
            "pipeline_files": s.pipeline_files,
            "shader_files": s.shader_files,
            "bytes": s.bytes,
            "size_text": crate::saves::size_text(s.bytes),
        })
    });
    let now = crate::state::now();
    let last_run = c.runs().first().map(|r| {
        json!({
            "ago": if running { "Now".to_owned() } else { crate::runs::ago(r.started, now) },
            "end": r.end.text(),
            "crashed": matches!(r.end, crate::runs::End::Crash(_)),
        })
    });
    let built = pipelines_written(&cache).filter(|_| filled).map(|t| crate::runs::ago(t, now));
    let (state, sub, tone) = if filled {
        (
            "Pipelines ready",
            "Built for this graphics card and driver: the game loads them at once.",
            "ok",
        )
    } else if running {
        (
            "Building in the game",
            "A counter runs at the top of the game's window. Leave it running: 5-15 minutes, once.",
            "warn",
        )
    } else {
        (
            "First start ahead",
            "The next start builds every pipeline before you can play: 5-15 minutes, once.",
            "warn",
        )
    };
    let can_change = !copying && !running;
    let install = install_root(c);
    let items = import_items(c);
    json!({
        "filled": filled,
        "running": running,
        "copying": copying,
        "state": state,
        "sub": sub,
        "tone": tone,
        "stats": stats,
        "cache_dir": cache.display().to_string(),
        "last_run": last_run,
        "built": built,
        "rebuild": {
            "can": can_change && filled,
            "why_not": if filled {
                "Close the game (and wait for the copy) first."
            } else {
                "The cache has no pipelines: the next start compiles them all anyway."
            },
        },
        "import": {
            "folder": c.install_folder.as_ref().map(|p| p.display().to_string()).unwrap_or_default(),
            "check": match &install {
                Ok(r) => json!({ "ok": true, "text": format!("earlier install at {}", r.display()) }),
                Err(e) => json!({ "ok": false, "text": e }),
            },
            "problem": match (&install, &items) {
                (Ok(_), Err(e)) => Some(e.clone()),
                _ => None,
            },
            "can": items.is_ok() && can_change,
            "into": cache.display().to_string(),
        },
        "copy": copy_view(c),
    })
}

#[tauri::command(async)]
pub fn warmup_view(app: State<App>, h: AppHandle) -> Value {
    with(&app, &h, view)
}

#[tauri::command(async)]
pub fn warmup_open_cache(app: State<App>, h: AppHandle) {
    with(&app, &h, |c| {
        let cache = c.d.facts.paths.cache_dir.clone();
        c.open_folder(&cache);
    })
}

/// "Delete and rebuild" (the page asked first): the compiled shaders and pipelines are set aside
/// and deleted; the next start compiles them all again.
#[tauri::command(async)]
pub fn warmup_rebuild(app: State<App>, h: AppHandle) -> Value {
    with(&app, &h, |c| {
        if c.copying() || c.running() {
            c.say("Close the game (and wait for the copy) first.", "attn");
            return view(c);
        }
        let cache = c.d.facts.paths.cache_dir.clone();
        match crate::gamedata::clear_compiled(&cache) {
            Ok(_) => c.say(
                "Pipelines deleted: the next start compiles them all again (5-15 min, the counter at the top \
                 of the game's window).",
                "ok",
            ),
            Err(e) => c.say(format!("Pipelines not deleted: {e}"), "err"),
        }
        // Counted again at once.
        if let Ok(mut s) = c.cache_stats.lock() {
            *s = None;
        }
        c.rederive();
        view(c)
    })
}

/// "Browse…" for the earlier install: the folder dialog (outside the lock), then the pick.
#[tauri::command(async)]
pub fn warmup_pick_install(app: State<App>, h: AppHandle) -> Value {
    let start = with(&app, &h, |c| c.install_folder.clone())
        .or_else(|| std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join("Downloads")));
    let mut dlg = rfd::FileDialog::new().set_title("Pick the earlier install (the folder with bin\\ and data\\)");
    if let Some(s) = start.filter(|s| s.is_dir()) {
        dlg = dlg.set_directory(s);
    }
    let picked = dlg.pick_folder();
    with(&app, &h, |c| {
        if let Some(p) = picked {
            c.install_folder = Some(p);
        }
        view(c)
    })
}

/// The earlier install's path typed or pasted into the field.
#[tauri::command(async)]
pub fn warmup_set_install(app: State<App>, h: AppHandle, path: String) -> Value {
    with(&app, &h, |c| {
        let t = path.trim();
        c.install_folder = (!t.is_empty()).then(|| PathBuf::from(t));
        view(c)
    })
}

/// "Import cache": copies the earlier install's cache\ into the runtime's, on a thread.
#[tauri::command(async)]
pub fn warmup_import(app: State<App>, h: AppHandle) -> Value {
    with(&app, &h, |c| {
        match import_items(c) {
            Ok(items) if !c.copying() && !c.running() => c.start_copy("the cache", items),
            Ok(_) => c.say("Close the game (and wait for the copy) first.", "attn"),
            Err(e) => c.say(format!("the cache not imported: {e}"), "attn"),
        }
        view(c)
    })
}

/// Stops the running copy (the files copied so far stay).
#[tauri::command(async)]
pub fn warmup_cancel_copy(app: State<App>, h: AppHandle) -> Value {
    with(&app, &h, |c| {
        if let Some(job) = &c.copy {
            job.cancel();
        }
        view(c)
    })
}
