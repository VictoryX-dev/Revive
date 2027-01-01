//! Warm-up (app/pages.rs `warmup_page`, app.rs `rebuild_card` / `cache_import_card`): the pipeline
//! cache's state and figures (counted on a thread), what warm-up does, the cache folder, rebuilding
//! the pipelines (asked once more first) and importing an earlier install's cache (a copy on a
//! thread with progress).

pub(crate) mod preflight;
mod recording;

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Instant, SystemTime};

use serde_json::{Value, json};
use tauri::{AppHandle, State};

use super::{App, with};
use crate::core::Core;
use crate::hw::{self, GpuFamily, GpuInfo};
use crate::settings;

/// The earlier install the user picked: its root, or why it is not one.
fn install_root(c: &Core) -> Result<PathBuf, String> {
    match &c.install_folder {
        Some(p) => crate::gamedata::install_root(p),
        None => Err("no folder chosen".into()),
    }
}

/// The copy of the picked install's cache, or why there is none.
fn import_items(c: &Core) -> Result<Vec<crate::gamedata::CopyItem>, String> {
    install_root(c).and_then(|r| crate::gamedata::cache_import(&r, &c.effective_cache_dir()))
}

/// The running copy's progress (any copy: the cache's, or the saves' from Tools), as `copy_progress`.
fn copy_view(c: &Core) -> Value {
    let Some(job) = &c.copy else { return Value::Null };
    let p = job.progress();
    let size = crate::saves::size_text;
    let counting = p.bytes_total == 0 && p.done.is_none();
    json!({
        "what": job.what,
        "counting": counting,
        "fraction": p.fraction(),
        "text": if counting {
            "counting the files…".to_owned()
        } else {
            format!(
                "{}: {} of {} files, {} of {}",
                job.what, p.files_done, p.files_total, size(p.bytes_done), size(p.bytes_total)
            )
        },
        "current": p.current,
        "done": p.done.is_some(),
    })
}

fn custom_folder(c: &Core) -> bool {
    c.pipeline_folder() != c.effective_cache_dir().join("pipelines")
}

fn updating(c: &Core) -> bool {
    matches!(
        c.updater.state(),
        crate::update::State::Downloading { .. } | crate::update::State::Started
    )
}

fn can_import(c: &Core) -> bool {
    c.copy.is_none() && !c.running() && !c.preparing() && !custom_folder(c) && !updating(c)
}

fn unavailable(c: &Core, filled: bool) -> Option<&'static str> {
    if c.preparation.pipelines_active() {
        Some("Wait for preparation to finish, or cancel it.")
    } else if c.preparation.dxc_installing() {
        Some("Wait for DXC installation to finish, or cancel it.")
    } else if c.preparation.pack_active() {
        Some("Wait for shader pack compilation to finish, or cancel it.")
    } else if c.running() || c.copying() {
        Some("Close the game and wait for any file copy to finish.")
    } else if updating(c) {
        Some("Wait for the launcher update to finish.")
    } else if !filled {
        Some("No recorded pipelines yet. Import a cache below or play once to record them.")
    } else if !crate::session::launch_blockers(&c.d).is_empty() {
        Some("Check the game, runtime and shader files in Tools first.")
    } else if c.game_page.dirty() {
        Some("Save or revert your settings before preparing pipelines.")
    } else {
        None
    }
}

fn runtime_ready_for_pack(c: &Core) -> bool {
    c.d.facts.paths.runtime_exe.as_ref().is_some_and(|p| p.is_file())
        && c.d
            .runtime_version
            .as_deref()
            .is_none_or(crate::settings::is_vx_runtime_version)
}

fn dxc_install_unavailable(c: &Core, build_after: bool, has_shaders: bool) -> Option<&'static str> {
    if !cfg!(windows) {
        Some("Automatic DXC installation is supported on Windows only.")
    } else if c.preparation.dxc_installing() {
        Some("DXC installation is already running.")
    } else if c.preparation.pack_active() {
        Some("A shader pack build is already running.")
    } else if c.preparation.pipelines_active() {
        Some("Wait for preparation to finish, or cancel it.")
    } else if c.running() || c.copying() {
        Some("Close the game and wait for any file copy to finish.")
    } else if updating(c) {
        Some("Wait for the launcher update to finish.")
    } else if build_after && !runtime_ready_for_pack(c) {
        Some("revive-runtime.exe was not found. Check Tools > Advanced > Paths.")
    } else if build_after && !has_shaders {
        Some("No recorded shaders (created-shaders.bin) yet. Play once or import a cache first.")
    } else {
        None
    }
}

fn shader_pack_unavailable(c: &Core, has_shaders: bool, dxc_available: bool) -> Option<&'static str> {
    if c.preparation.dxc_installing() {
        Some("DXC installation is already running.")
    } else if c.preparation.pack_active() {
        Some("A shader pack build is already running.")
    } else if c.preparation.pipelines_active() {
        Some("Wait for preparation to finish, or cancel it.")
    } else if c.running() || c.copying() {
        Some("Close the game and wait for any file copy to finish.")
    } else if updating(c) {
        Some("Wait for the launcher update to finish.")
    } else if !runtime_ready_for_pack(c) {
        Some("revive-runtime.exe was not found. Check Tools > Advanced > Paths.")
    } else if !has_shaders {
        Some("No recorded shaders (created-shaders.bin) yet. Play once or import a cache first.")
    } else if !dxc_available {
        Some(
            "DirectXShaderCompiler (dxc.exe) is not installed yet. Click Install DXC to fetch v1.8.2502 automatically.",
        )
    } else {
        None
    }
}

type DxcCacheKey = (Option<String>, Option<PathBuf>, Option<std::ffi::OsString>);
static DXC_CACHE: Mutex<Option<(DxcCacheKey, Instant, Option<PathBuf>)>> = Mutex::new(None);

pub(crate) fn invalidate_dxc_cache() {
    if let Ok(mut guard) = DXC_CACHE.lock() {
        *guard = None;
    }
}

fn discover_dxc_cached(c: &Core) -> Option<PathBuf> {
    let runtime_dir = c.d.facts.paths.workdir();
    let plan_dxc =
        c.d.plan
            .env
            .iter()
            .rev()
            .find(|(k, v)| k.eq_ignore_ascii_case("DXC") && !v.trim().is_empty())
            .map(|(_, v)| v.clone())
            .or_else(|| std::env::var("DXC").ok());
    let key: DxcCacheKey = (plan_dxc, runtime_dir.clone(), std::env::var_os("PATH"));
    if let Ok(guard) = DXC_CACHE.lock()
        && let Some((cached_key, at, cached_path)) = guard.as_ref()
        && *cached_key == key
        && at.elapsed() < std::time::Duration::from_secs(5)
        && cached_path.as_ref().is_none_or(|p| p.is_file())
    {
        return cached_path.clone();
    }
    let found = crate::preparation::discover_dxc(runtime_dir.as_deref(), &c.d.plan.env);
    if let Ok(mut guard) = DXC_CACHE.lock() {
        *guard = Some((key, Instant::now(), found.clone()));
    }
    found
}

pub(crate) fn shader_pack_summary_json(cache_dir: &Path, dxc_available: bool) -> Value {
    let info = crate::preparation::inspect_shader_pack(cache_dir);
    json!({
        "present": info.present,
        "valid": info.valid,
        "entries": info.entries,
        "size_text": crate::saves::size_text(info.bytes),
        "dxc_available": dxc_available,
    })
}

pub(crate) fn shader_pack_view(c: &Core) -> Value {
    let cache_dir = c.effective_cache_dir();
    let info = crate::preparation::inspect_shader_pack(&cache_dir);
    let has_shaders = c.has_effective_shader_catalogue();
    let runtime_ready = runtime_ready_for_pack(c);
    let dxc = discover_dxc_cached(c);
    let can_install_dxc = dxc_install_unavailable(c, false, has_shaders).is_none();
    let why = shader_pack_unavailable(c, has_shaders, dxc.is_some());
    let mut sp = c.preparation.pack_view();
    sp["present"] = json!(info.present);
    sp["valid"] = json!(info.valid);
    sp["bytes"] = json!(info.bytes);
    sp["size_text"] = json!(crate::saves::size_text(info.bytes));
    sp["entries"] = json!(info.entries);
    sp["cache_dir"] = json!(cache_dir.display().to_string());
    sp["has_shaders"] = json!(has_shaders);
    sp["runtime_ready"] = json!(runtime_ready);
    sp["dxc_available"] = json!(dxc.is_some());
    sp["dxc_path"] = json!(dxc.as_ref().map(|p| p.display().to_string()));
    sp["can_install_dxc"] = json!(can_install_dxc);
    sp["available"] = json!(why.is_none());
    if let Some(reason) = why.filter(|_| !c.preparation.pack_active()) {
        sp["blocked"] = json!(reason);
    }
    sp
}

pub fn view(c: &mut Core) -> Value {
    let folder = c.pipeline_folder();
    let filled = crate::preparation::has_catalogue(&folder);
    let running = c.running();
    let copying = c.copying();
    let cache = c.effective_cache_dir();
    c.refresh_preparation_stats();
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
            "crashed": r.end.crashed(),
        })
    });
    let custom = folder != cache.join("pipelines");
    let built = std::fs::metadata(&folder)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .filter(|_| filled)
        .map(|d| crate::runs::ago(d.as_secs(), now));
    let (state, sub, tone) = if c.preparation.dxc_installing() {
        (
            "Installing DXC 1.8.2502",
            "Downloading and verifying Microsoft DirectXShaderCompiler.",
            "warn",
        )
    } else if c.preparation.pack_active() {
        (
            "Building shader pack",
            "You can use the launcher while the runtime works.",
            "warn",
        )
    } else if c.preparing() {
        (
            "Preparing for this PC",
            "You can use the launcher while the runtime works.",
            "warn",
        )
    } else if running {
        ("Game running", "New pipelines are recorded as you play.", "warn")
    } else if filled {
        (
            "Recorded pipelines found",
            "Prepare them for this graphics card and driver before you play.",
            "ok",
        )
    } else {
        (
            "No recorded pipelines yet",
            "Import an earlier cache or play once to record pipelines.",
            "warn",
        )
    };
    let mut prep = c.preparation.view();
    let why = unavailable(c, filled);
    prep["available"] = json!(why.is_none());
    if let Some(reason) = why.filter(|_| !c.preparation.pipelines_active()) {
        prep["blocked"] = json!(reason);
    }
    let can_clear = crate::gamedata::cache_filled(&cache);
    let can_change = c.copy.is_none() && !running && !c.preparing() && !custom && !updating(c);
    let cache_ready = cache_readiness_json(&folder, filled, c.preparation.pipelines_active());
    let shader_pack = shader_pack_view(c);
    let seeds = session_seeds_view(c);
    let install = install_root(c);
    let items = install
        .as_ref()
        .map_err(Clone::clone)
        .and_then(|r| crate::gamedata::cache_import(r, &cache));
    // Only read a fixed set of input headers. Never walk the source cache on a refresh.
    let recording = items
        .as_ref()
        .ok()
        .and_then(|items| items.first())
        .filter(|_| !custom && !filled && !running && !c.preparing())
        .map(|item| match recording::Plan::inspect(item) {
            Ok(plan) => {
                let (count, bytes) = plan.summary();
                json!({ "files": count, "bytes": bytes, "size_text": crate::saves::size_text(bytes) })
            }
            Err(reason) => json!({ "reason": reason }),
        });
    json!({
        "filled": filled,
        "prep": prep,
        "shader_pack": shader_pack,
        "custom": custom,
        "pipeline_dir": folder.display().to_string(),
        "running": running,
        "copying": copying,
        "state": state,
        "sub": sub,
        "tone": tone,
        "stats": stats,
        "cache_ready": cache_ready,
        "seeds": seeds,
        "cache_dir": cache.display().to_string(),
        "last_run": last_run,
        "built": built,
        "rebuild": {
            "can": can_change && can_clear,
            "why_not": if custom {
                "Cache management is disabled for a custom pipeline folder."
            } else if !can_clear {
                "This cache contains no pipelines."
            } else {
                "Close the game and finish copying or preparing files first."
            },
        },
        "import": {
            "folder": c.install_folder.as_ref().map(|p| p.display().to_string()).unwrap_or_default(),
            "check": match &install {
                Ok(r) => json!({ "ok": true, "text": format!("earlier install at {}", r.display()) }),
                Err(e) => json!({ "ok": false, "text": e }),
            },
            "problem": match (&install, &items) {
                _ if custom => Some("Select the default pipeline folder before importing a cache.".to_owned()),
                (Ok(_), Err(e)) => Some(e.clone()),
                _ => None,
            },
            "can": items.is_ok() && can_change,
            "recording": recording,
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
        let cache = if custom_folder(c) {
            c.pipeline_folder()
        } else {
            c.effective_cache_dir()
        };
        c.open_folder(&cache);
    })
}

#[tauri::command(async)]
pub fn prepare_pipelines(app: State<App>, h: AppHandle, drawn_only: Option<bool>, play_after: Option<bool>) -> Value {
    with(&app, &h, |c| {
        prepare(c, drawn_only.unwrap_or(false), play_after.unwrap_or(false))
    })
}

pub(crate) fn prepare(c: &mut Core, drawn_only: bool, play_after: bool) -> Value {
    c.rederive();
    if let Some(reason) = unavailable(c, c.cache_filled()) {
        c.say(reason, "attn");
        return view(c);
    }
    let context = if play_after {
        // The normal Play path may auto-tune a fresh install. Do that before
        // snapshotting the plan and never save dirty edits on a handoff.
        if !c.settings_for_play() {
            return view(c);
        }
        match c.play_context() {
            Ok(context) => Some(context),
            Err(e) => {
                c.say(e, "err");
                return view(c);
            }
        }
    } else {
        None
    };
    let Some(game) = c.d.facts.paths.game_exe.as_deref() else {
        return view(c);
    };
    match c
        .preparation
        .start(&c.d.plan, game, c.wake.clone(), drawn_only, context)
    {
        Ok(id) => {
            c.preparation_stats_pending = true;
            let mut response = view(c);
            if play_after {
                response["play_job_id"] = json!(id);
            }
            response
        }
        Err(e) => {
            c.say(e, "err");
            view(c)
        }
    }
}

pub(crate) fn claim_play(c: &mut Core, job_id: u64) -> Result<(), String> {
    let expected = c.preparation.take_play(job_id)?;
    c.rederive();
    if let Some(reason) = unavailable(c, c.cache_filled()) {
        return Err(reason.into());
    }
    if c.play_context()? != expected {
        return Err("The game, settings or cache changed. Prepare again before playing.".into());
    }
    Ok(())
}

/// Keep consumption, validation and start under the same launcher lock.
#[tauri::command(async)]
pub fn play_prepared(app: State<App>, h: AppHandle, job_id: u64) -> Result<Value, String> {
    with(&app, &h, |c| {
        claim_play(c, job_id)?;
        c.launch_game()?;
        Ok(view(c))
    })
}

#[tauri::command(async)]
pub fn cancel_preparation(app: State<App>, h: AppHandle) -> Value {
    with(&app, &h, |c| {
        c.preparation.cancel();
        view(c)
    })
}

#[tauri::command(async)]
pub fn warmup_compile_shader_pack(app: State<App>, h: AppHandle, install_dxc_only: Option<bool>) -> Value {
    with(&app, &h, |c| compile_shader_pack(c, install_dxc_only.unwrap_or(false)))
}

#[tauri::command(async)]
pub fn warmup_install_dxc(app: State<App>, h: AppHandle, build_after: Option<bool>) -> Value {
    with(&app, &h, |c| install_dxc(c, build_after.unwrap_or(false)))
}

#[tauri::command(async)]
pub fn warmup_cancel_shader_pack(app: State<App>, h: AppHandle) -> Value {
    with(&app, &h, |c| {
        c.preparation.cancel_shader_pack();
        view(c)
    })
}

pub(crate) fn install_dxc(c: &mut Core, build_after: bool) -> Value {
    c.rederive();
    invalidate_dxc_cache();
    let has_shaders = c.has_effective_shader_catalogue();
    let runtime_dir = c.d.facts.paths.workdir();
    if crate::preparation::discover_dxc(runtime_dir.as_deref(), &c.d.plan.env).is_some() {
        if build_after {
            return compile_shader_pack(c, false);
        }
        c.say("DirectXShaderCompiler (dxc.exe) is already available.", "ok");
        return view(c);
    }
    if let Some(reason) = dxc_install_unavailable(c, build_after, has_shaders) {
        c.say(reason, "attn");
        return view(c);
    }
    let cache_dir = c.effective_cache_dir();
    let plan = build_after.then(|| c.shader_pack_plan());
    let chain = plan.as_ref().map(|plan| (plan, cache_dir.as_path()));
    match c
        .preparation
        .start_dxc_install(runtime_dir.as_deref(), chain, c.wake.clone())
    {
        Ok(_) => {
            if build_after {
                c.preparation_stats_pending = true;
            }
            view(c)
        }
        Err(e) => {
            c.say(e, "err");
            view(c)
        }
    }
}

pub(crate) fn compile_shader_pack(c: &mut Core, install_dxc_only: bool) -> Value {
    if install_dxc_only {
        return install_dxc(c, false);
    }
    c.rederive();
    invalidate_dxc_cache();
    let cache_dir = c.effective_cache_dir();
    let has_shaders = c.has_effective_shader_catalogue();
    let runtime_dir = c.d.facts.paths.workdir();
    let dxc = crate::preparation::discover_dxc(runtime_dir.as_deref(), &c.d.plan.env);
    if dxc.is_none() && cfg!(windows) {
        return install_dxc(c, true);
    }
    if let Some(reason) = shader_pack_unavailable(c, has_shaders, dxc.is_some()) {
        c.say(reason, "attn");
        return view(c);
    }
    let plan = c.shader_pack_plan();
    match c
        .preparation
        .start_shader_pack(&plan, &cache_dir, dxc.as_deref(), c.wake.clone())
    {
        Ok(_) => {
            c.preparation_stats_pending = true;
            view(c)
        }
        Err(e) => {
            c.say(e, "err");
            view(c)
        }
    }
}

pub(crate) fn rebuild_cache(c: &mut Core) -> Value {
    if !can_import(c) {
        c.say(
            "Use the default cache and finish any game, copy, update or preparation first.",
            "attn",
        );
        return view(c);
    }
    let cache = c.effective_cache_dir();
    match crate::gamedata::clear_compiled(&cache) {
        Ok(_) => {
            // Only the explicit cache reset discards the pack. Normal builds update it in place.
            if let Err(e) = std::fs::remove_file(cache.join(crate::preparation::SHADER_PACK_FILE))
                && e.kind() != std::io::ErrorKind::NotFound
            {
                c.say(
                    format!("Pipelines cleared, but the shader pack could not be deleted: {e}"),
                    "err",
                );
            } else {
                c.say(
                    "Cache cleared. Play to record new pipelines or import an earlier cache.",
                    "ok",
                );
            }
        }
        Err(e) => c.say(format!("Pipelines not deleted: {e}"), "err"),
    }
    c.invalidate_preparation();
    c.rederive();
    view(c)
}

/// The page asks for confirmation before removing the catalogue and compiled files.
#[tauri::command(async)]
pub fn warmup_rebuild(app: State<App>, h: AppHandle) -> Value {
    with(&app, &h, rebuild_cache)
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

/// Separate command so an older launcher cannot mistake this for full cache replacement.
#[tauri::command(async)]
pub fn warmup_import_recording(app: State<App>, h: AppHandle, path: String) -> Value {
    with(&app, &h, |c| {
        c.rederive();
        if !can_import(c) || c.install_folder.as_deref() != Some(std::path::Path::new(&path)) {
            c.say(
                "Check the selected install and finish any game, copy, update or preparation first.",
                "attn",
            );
            return view(c);
        }
        let plan = import_items(c).and_then(|items| {
            let item = items.first().ok_or("No cache selected.")?;
            recording::Plan::inspect(item).map_err(String::from)
        });
        match plan {
            Ok(plan) => {
                c.invalidate_preparation();
                c.copy = Some(plan.start(c.wake.clone()));
            }
            Err(e) => c.say(e, "attn"),
        }
        view(c)
    })
}

/// "Import cache": copies the earlier install's cache\ into the runtime's, on a thread.
#[tauri::command(async)]
pub fn warmup_import(app: State<App>, h: AppHandle, path: String, destination: String) -> Value {
    with(&app, &h, |c| {
        c.rederive();
        if c.install_folder.as_deref() != Some(std::path::Path::new(&path))
            || c.effective_cache_dir() != std::path::Path::new(&destination)
        {
            c.say("The source or destination changed. Check both folders first.", "attn");
            return view(c);
        }
        match import_items(c) {
            Ok(items) if can_import(c) => c.start_copy("the cache", items),
            Ok(_) => c.say(
                "Use the default cache and finish any game, copy, update or preparation first.",
                "attn",
            ),
            Err(e) => c.say(format!("the cache not imported: {e}"), "attn"),
        }
        view(c)
    })
}

/// Recording imports discard the staging folder. Full copies retain completed files.
#[tauri::command(async)]
pub fn warmup_cancel_copy(app: State<App>, h: AppHandle) -> Value {
    with(&app, &h, |c| {
        if let Some(job) = &c.copy {
            job.cancel();
        }
        view(c)
    })
}

// ---------------------------------------------------------------------------------------------
// Shared Hardware, Active Optimizations, Cache Readiness & Captured Pipeline Seed Diagnostics
// (used across Play, Warm-up, Tools > Fix problems, Tools > This PC, and Zip logs reports).

const PACK_INDEX_MAGIC: &[u8; 16] = b"VICPACK1INDX0001";
const MANIFEST_MAGIC: &[u8; 8] = b"VICMAN01";
const SEEDS_HEADER: &str = "VICSEED1";

fn comma_u64(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn is_hex32(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Clone, Default)]
pub(crate) struct CacheCounts {
    pub compiled_blobs: u64,
    pub manifest_entries: u64,
    pub drawn_pipelines: u64,
}

static CACHE_COUNTS: Mutex<Option<(PathBuf, Instant, CacheCounts)>> = Mutex::new(None);

fn read_cache_counts(pipeline_dir: &Path) -> CacheCounts {
    if let Ok(guard) = CACHE_COUNTS.lock()
        && let Some((dir, at, counts)) = guard.as_ref()
        && dir == pipeline_dir
        && at.elapsed().as_secs() < 3
    {
        return counts.clone();
    }
    let mut best_blobs = 0u64;
    let mut best_manifest = 0u64;
    if let Ok(rd) = std::fs::read_dir(pipeline_dir) {
        for entry in rd.flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            if !entry.file_name().to_string_lossy().starts_with("blobs") {
                continue;
            }
            let path = entry.path();
            let blobs = File::open(path.join("pack.index"))
                .ok()
                .and_then(|mut f| {
                    let mut hdr = [0u8; 16];
                    f.read_exact(&mut hdr).ok()?;
                    (&hdr == PACK_INDEX_MAGIC).then(|| f.metadata().ok().map(|m| m.len().saturating_sub(16) / 32))?
                })
                .unwrap_or(0);
            let manifest = File::open(path.join("warm-manifest-v1.bin"))
                .ok()
                .and_then(|mut f| {
                    let mut hdr = [0u8; 8];
                    f.read_exact(&mut hdr).ok()?;
                    (&hdr == MANIFEST_MAGIC).then(|| f.metadata().ok().map(|m| m.len().saturating_sub(40) / 32))?
                })
                .unwrap_or(0);
            if blobs > best_blobs || (blobs == best_blobs && manifest > best_manifest) {
                best_blobs = blobs;
                best_manifest = manifest;
            }
        }
    }
    let drawn_pipelines = File::open(pipeline_dir.join("drawn-pipelines.txt"))
        .ok()
        .and_then(|f| {
            let mut text = String::new();
            f.take(4 * 1024 * 1024).read_to_string(&mut text).ok()?;
            Some(text.lines().map(str::trim).filter(|l| is_hex32(l)).count() as u64)
        })
        .unwrap_or(0);
    let counts = CacheCounts {
        compiled_blobs: best_blobs,
        manifest_entries: best_manifest,
        drawn_pipelines,
    };
    if let Ok(mut guard) = CACHE_COUNTS.lock() {
        *guard = Some((pipeline_dir.to_path_buf(), Instant::now(), counts.clone()));
    }
    counts
}

pub(crate) fn cache_readiness_json(pipeline_dir: &Path, filled: bool, preparing: bool) -> Value {
    let counts = read_cache_counts(pipeline_dir);
    let (status, tone, detail) = if preparing {
        (
            "Warming",
            "warn",
            if counts.compiled_blobs > 0 {
                format!(
                    "{} compiled blobs checkpointed so far",
                    comma_u64(counts.compiled_blobs)
                )
            } else {
                "Preparing pipelines · incremental checkpoints active".to_owned()
            },
        )
    } else if !filled {
        (
            "Cold",
            "warn",
            "No pipeline catalogue yet · import a cache or play once".to_owned(),
        )
    } else if counts.compiled_blobs == 0 {
        (
            "Cold (recorded)",
            "warn",
            "Catalogue recorded · run Warm-up to compile for this driver".to_owned(),
        )
    } else {
        let drawn = if counts.drawn_pipelines > 0 {
            format!(" · {} drawn", comma_u64(counts.drawn_pipelines))
        } else {
            String::new()
        };
        (
            "Warm",
            "ok",
            format!("{} compiled blobs cached{drawn}", comma_u64(counts.compiled_blobs)),
        )
    };
    json!({
        "status": status,
        "tone": tone,
        "compiled_blobs": counts.compiled_blobs,
        "manifest_entries": counts.manifest_entries,
        "drawn_pipelines": counts.drawn_pipelines,
        "detail": detail,
    })
}

fn arch_tier_label(g: &GpuInfo) -> &'static str {
    match g.family {
        GpuFamily::AmdRdna4 => "AMD RDNA 4",
        GpuFamily::AmdRdna3 if hw::is_strix_halo(g.vendor_id, g.device_id, &g.name) => "AMD RDNA 3.5 (UMA)",
        GpuFamily::AmdRdna3 => "AMD RDNA 3",
        GpuFamily::AmdRdna2 => "AMD RDNA 2",
        GpuFamily::AmdOther => "AMD (pre-RDNA 2)",
        GpuFamily::NvidiaBlackwell => "NVIDIA RTX 50 · Blackwell",
        GpuFamily::NvidiaAda => "NVIDIA RTX 40 · Ada",
        GpuFamily::NvidiaAmpere => "NVIDIA RTX 30 · Ampere",
        GpuFamily::NvidiaTuring => "NVIDIA RTX 20 · Turing",
        GpuFamily::NvidiaOther => "NVIDIA",
        GpuFamily::IntelArc => "Intel Arc",
        GpuFamily::IntelOther => "Intel",
        GpuFamily::Microsoft => "Software adapter",
        GpuFamily::Unknown => "Unknown GPU",
    }
}

/// Reads `VS_FIXEDFILEINFO` from a Windows PE `.rsrc` section without loading
/// the DLL or linking `version.dll`, cached by file modification time.
fn dll_version(path: &Path) -> Option<String> {
    type CacheMap = HashMap<PathBuf, (Option<SystemTime>, Option<String>)>;
    static VERSIONS: Mutex<Option<CacheMap>> = Mutex::new(None);

    let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    if let Ok(guard) = VERSIONS.lock()
        && let Some(map) = guard.as_ref()
        && let Some((stamp, ver)) = map.get(path)
        && *stamp == mtime
    {
        return ver.clone();
    }
    let parsed = read_pe_version(path);
    if let Ok(mut guard) = VERSIONS.lock() {
        guard
            .get_or_insert_with(HashMap::new)
            .insert(path.to_path_buf(), (mtime, parsed.clone()));
    }
    parsed
}

fn read_pe_version(path: &Path) -> Option<String> {
    let mut f = File::open(path).ok()?;
    let mut dos = [0u8; 64];
    f.read_exact(&mut dos).ok()?;
    if &dos[0..2] != b"MZ" {
        return None;
    }
    let pe_off = u32::from_le_bytes(dos[60..64].try_into().ok()?) as u64;
    f.seek(SeekFrom::Start(pe_off)).ok()?;
    let mut pe_hdr = [0u8; 24];
    f.read_exact(&mut pe_hdr).ok()?;
    if &pe_hdr[0..4] != b"PE\0\0" {
        return None;
    }
    let sections = u16::from_le_bytes(pe_hdr[6..8].try_into().ok()?) as usize;
    if sections == 0 || sections > 96 {
        return None;
    }
    let opt_size = u16::from_le_bytes(pe_hdr[20..22].try_into().ok()?) as u64;
    f.seek(SeekFrom::Start(pe_off + 24 + opt_size)).ok()?;
    let mut table = vec![0u8; sections * 40];
    f.read_exact(&mut table).ok()?;
    for sec in table.chunks_exact(40) {
        if sec.starts_with(b".rsrc\0") {
            let raw_size = u32::from_le_bytes(sec[16..20].try_into().ok()?) as usize;
            let raw_ptr = u32::from_le_bytes(sec[20..24].try_into().ok()?) as u64;
            if raw_size < 52 || raw_ptr == 0 {
                return None;
            }
            let mut rsrc = vec![0u8; raw_size.min(512 * 1024)];
            f.seek(SeekFrom::Start(raw_ptr)).ok()?;
            f.read_exact(&mut rsrc).ok()?;
            return parse_vs_fixed_file_info(&rsrc);
        }
    }
    None
}

fn parse_vs_fixed_file_info(rsrc: &[u8]) -> Option<String> {
    const SIG: [u8; 4] = [0xBD, 0x04, 0xEF, 0xFE];
    const VER: [u8; 4] = [0x00, 0x00, 0x01, 0x00];
    let mut at = 0usize;
    while at + 52 <= rsrc.len() {
        if rsrc[at..at + 4] == SIG && rsrc[at + 4..at + 8] == VER {
            let ms = u32::from_le_bytes(rsrc[at + 8..at + 12].try_into().ok()?);
            let ls = u32::from_le_bytes(rsrc[at + 12..at + 16].try_into().ok()?);
            let (major, minor, build, rev) = (ms >> 16, ms & 0xFFFF, ls >> 16, ls & 0xFFFF);
            if (major, minor, build, rev) != (0, 0, 0, 0) {
                return Some(if rev > 0 {
                    format!("{major}.{minor}.{build}.{rev}")
                } else {
                    format!("{major}.{minor}.{build}")
                });
            }
        }
        at += 4;
    }
    None
}

#[tauri::command(async)]
pub fn fix_nvidia_heap(app: State<App>, h: AppHandle, mb: Option<u32>) -> Result<Value, String> {
    let (runtime_exe, target_mb) = with(&app, &h, |c| {
        let usable_vram = c.hw.gpu().map_or(0, hw::sizing_memory);
        let rec_mb = preflight::recommended_nvidia_heap_mb(usable_vram);
        let target = mb.unwrap_or(rec_mb);
        let exe =
            c.d.facts
                .paths
                .runtime_exe
                .clone()
                .filter(|p| p.is_file())
                .ok_or_else(|| "revive-runtime.exe was not found. Check Tools > Advanced > Paths.".to_owned())?;
        Ok::<_, String>((exe, target))
    })?;

    preflight::run_elevated_nv_profile(&runtime_exe, target_mb)?;
    preflight::invalidate_caches();

    Ok(with(&app, &h, |c| {
        let hw_view = hardware_and_optimizations(c);
        let confirmed = hw_view["nv_profile"]["mb"].as_u64().unwrap_or(u64::from(target_mb));
        let suffix = if c.running() {
            " Restart the game for the new shader heap limit to apply."
        } else {
            ""
        };
        c.say(
            format!("NVIDIA shader heap set to {confirmed} MiB with isolated DXCache.{suffix}"),
            "ok",
        );
        hw_view
    }))
}

#[tauri::command(async)]
pub fn open_power_settings(app: State<App>, h: AppHandle) {
    with(&app, &h, |c| {
        if let Err(e) = settings::open_in_browser("ms-settings:powersleep") {
            c.say(
                format!("Could not open Windows Power settings ({e}): open Settings > System > Power yourself."),
                "attn",
            );
        }
    });
}

fn upscaler_status(c: &mut Core) -> Value {
    let data = c.data_dir();
    let (up, mode, fg) = if !c.game_page.dirty()
        && !c.running()
        && let Some(tune) = crate::core::first_tune(&c.hw, &c.user, &c.state, &c.d)
    {
        let pick = |k: &str| {
            tune.settings
                .iter()
                .find(|(x, _)| *x == k)
                .map_or("default", |(_, v)| *v)
                .to_owned()
        };
        (pick("upscaler"), pick("upscaler_mode"), "off".to_owned())
    } else {
        (
            c.game_page.current(&data, "upscaler"),
            c.game_page.current(&data, "upscaler_mode"),
            c.game_page.current(&data, "frame_generation"),
        )
    };
    let gpu = c.hw.gpu();
    let fsr_tier = if gpu.is_some_and(|g| g.family.fsr4_eligible()) {
        "FSR 4.1.2"
    } else {
        "FSR 3.1"
    };
    let fsr_ver =
        c.d.facts
            .paths
            .fidelityfx_dir
            .as_deref()
            .and_then(|d| dll_version(&d.join(settings::FSR_UPSCALER_DLL)));
    let dlss_ver =
        c.d.facts
            .paths
            .dlss_dir
            .as_deref()
            .and_then(|d| dll_version(&d.join(settings::DLSS_DLL)));
    let xess_ver =
        c.d.facts
            .paths
            .xess_dir
            .as_deref()
            .and_then(|d| dll_version(&d.join(settings::XESS_DLL)));

    let pretty_mode = if mode == "default" || mode.is_empty() {
        "Auto".to_owned()
    } else {
        crate::gamepage::pretty_choice(&mode)
    };
    let fg_note = if fg != "off" && fg != "default" && !fg.is_empty() {
        format!("Frame generation {fg}")
    } else if c.d.facts.fsr_framegen {
        "FSR Frame Generation ready".to_owned()
    } else if c.d.facts.xess_fg {
        "XeFG ready".to_owned()
    } else {
        "Frame generation off".to_owned()
    };

    let effective = if up == "default" || up.is_empty() {
        if gpu.is_some_and(|g| g.vendor_id == hw::VENDOR_NVIDIA) && c.d.facts.dlss {
            "dlss"
        } else if gpu.is_some_and(|g| g.vendor_id == hw::VENDOR_INTEL) && c.d.facts.xess {
            "xess"
        } else {
            "fsr"
        }
    } else {
        up.as_str()
    };

    let (active, dll, tone) = match effective {
        "off" => (
            // Only the runtime can confirm that the optional native TAA path activated.
            "Game rendering (PC upscaler off)".to_owned(),
            if c.d.facts.fsr_loader && c.d.facts.fsr_upscaler {
                format!("{fsr_tier} SDK available")
            } else {
                "Built-in game scaling".to_owned()
            },
            "ok",
        ),
        "dlss" => {
            let is_nv = gpu.is_some_and(|g| g.vendor_id == hw::VENDOR_NVIDIA);
            if !is_nv {
                (
                    format!("DLSS · {pretty_mode}"),
                    "Requires an NVIDIA RTX GPU".to_owned(),
                    "warn",
                )
            } else if c.d.facts.dlss {
                let ver_text =
                    dlss_ver.map_or_else(|| "nvngx_dlss.dll found".to_owned(), |v| format!("nvngx_dlss.dll v{v}"));
                (format!("DLSS · {pretty_mode}"), ver_text, "ok")
            } else {
                (
                    format!("DLSS · {pretty_mode}"),
                    "nvngx_dlss.dll missing in dlss\\".to_owned(),
                    "warn",
                )
            }
        }
        "xess" => {
            if c.d.facts.xess {
                let ver_text = xess_ver.map_or_else(|| "libxess.dll found".to_owned(), |v| format!("libxess.dll v{v}"));
                (format!("XeSS · {pretty_mode}"), ver_text, "ok")
            } else {
                (
                    format!("XeSS · {pretty_mode}"),
                    "libxess.dll missing in xess\\".to_owned(),
                    "warn",
                )
            }
        }
        _ => {
            if c.d.facts.fsr_loader && c.d.facts.fsr_upscaler {
                let kind = if gpu.is_some_and(|g| g.family.fsr4_eligible()) {
                    "RDNA 4 ML upscaler"
                } else {
                    "analytical upscaler"
                };
                let ver_text = match fsr_ver {
                    Some(v) => format!("{fsr_tier} ({kind} · DLL v{v})"),
                    None => format!("{fsr_tier} ({kind})"),
                };
                (format!("{fsr_tier} · {pretty_mode}"), ver_text, "ok")
            } else {
                (
                    format!("{fsr_tier} · {pretty_mode}"),
                    "FidelityFX DLLs missing in fidelityfx\\".to_owned(),
                    "warn",
                )
            }
        }
    };

    json!({
        "active": active,
        "dll": dll,
        "fg": fg_note,
        "tone": tone,
    })
}

pub(crate) fn hardware_and_optimizations(c: &mut Core) -> Value {
    let folder = c.pipeline_folder();
    let filled = c.cache_filled();
    let cache = cache_readiness_json(&folder, filled, c.preparing());
    let eff_cache = c.effective_cache_dir();
    let dxc_available = discover_dxc_cached(c).is_some();
    let shader_pack = shader_pack_summary_json(&eff_cache, dxc_available);
    let upscaler = upscaler_status(c);
    let power = preflight::power_preflight_json();
    let Some(g) = c.hw.gpu().cloned() else {
        return json!({
            "gpu_name": "No graphics card detected",
            "arch_tier": "Unknown GPU",
            "driver": null,
            "vram": "0 GB",
            "vram_budget": "Default budget",
            "vram_tone": "warn",
            "upscaler": upscaler,
            "cache": cache,
            "shader_pack": shader_pack,
            "power": power,
            "vram_usage": {
                "available": false,
                "tone": "ok",
                "used_mb": 0,
                "total_mb": 0,
                "background_mb": 0,
                "label": "No GPU detected",
                "detail": "Check your graphics driver installation",
                "apps": [],
            },
            "nv_profile": {
                "applicable": false,
                "configured": null,
                "needs_cache_fix": false,
                "mb": null,
                "recommended_mb": null,
                "can_fix": false,
                "shader_cache_disabled": false,
                "shader_cache_warning": null,
                "tone": "warn",
                "label": "No GPU detected",
                "detail": "Check your graphics driver installation",
                "command": null,
            },
        });
    };

    let arch_tier = arch_tier_label(&g);
    let usable_vram = hw::sizing_memory(&g);
    let vram = if hw::uma_in_scope(&g) {
        format!(
            "{} usable ({} carveout)",
            hw::gib(usable_vram),
            hw::gib(g.dedicated_vram)
        )
    } else {
        hw::gib(g.dedicated_vram)
    };
    let console = c.d.plan.decisions.console;
    let budget_mb =
        c.d.plan
            .decisions
            .stream_budget
            .unwrap_or_else(|| console.own_stream_budget());
    let vram_budget = format!(
        "{} · {} MB stream budget",
        console.name(),
        comma_u64(u64::from(budget_mb))
    );
    let vram_tone = if c.d.plan.warnings.iter().any(|w| w.contains("Series X on a card")) {
        "warn"
    } else {
        "ok"
    };

    let runtime_exe = c.d.facts.paths.runtime_exe.as_deref();
    let nv_probe = if g.vendor_id == hw::VENDOR_NVIDIA {
        preflight::query_nvidia_drs(runtime_exe)
    } else {
        None
    };
    let nv_profile = preflight::build_nv_profile_json(
        g.vendor_id,
        usable_vram,
        runtime_exe,
        nv_probe,
        cfg!(windows) && !hw::on_wine(),
    );
    let vram_usage = preflight::vram_preflight_json(&g, c.running());

    json!({
        "gpu_name": g.name,
        "arch_tier": arch_tier,
        "driver": g.driver_version,
        "vram": vram,
        "vram_budget": vram_budget,
        "vram_tone": vram_tone,
        "upscaler": upscaler,
        "cache": cache,
        "shader_pack": shader_pack,
        "power": power,
        "vram_usage": vram_usage,
        "nv_profile": nv_profile,
    })
}

#[derive(Clone, Debug, Default)]
pub(crate) struct SeedSnapshot {
    pub run_file: String,
    pub started: u64,
    pub new_pipelines: u64,
    pub waited_pipelines: u64,
    pub longest_wait_ms: u64,
    pub catalogue_pipelines: u64,
    pub samples: Vec<(String, u64)>,
}

type SeedsCacheKey = (Option<PathBuf>, Option<u64>, Option<SystemTime>);
static SEEDS_CACHE: Mutex<Option<(SeedsCacheKey, Option<SeedSnapshot>)>> = Mutex::new(None);

fn extract_log_field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    for token in line.split_whitespace() {
        if let Some(val) = token.strip_prefix(key).and_then(|s| s.strip_prefix('=')) {
            return Some(val.trim_end_matches([',', ';']));
        }
    }
    None
}

fn parse_seed_file(text: &str) -> Option<SeedSnapshot> {
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some(SEEDS_HEADER) {
        return None;
    }
    let mut out = SeedSnapshot::default();
    for line in lines {
        let line = line.trim();
        if let Some((k, v)) = line.split_once('=') {
            let Ok(n) = v.trim().parse::<u64>() else { continue };
            match k.trim() {
                "new_pipelines" => out.new_pipelines = n,
                "waited_pipelines" => out.waited_pipelines = n,
                "longest_wait_ms" => out.longest_wait_ms = n,
                "catalogue_pipelines" => out.catalogue_pipelines = n,
                _ => {}
            }
        } else if let Some(rest) = line.strip_prefix("stall ") {
            let mut parts = rest.split_whitespace();
            if let (Some(key), Some(ms), None) = (parts.next(), parts.next(), parts.next())
                && is_hex32(key)
                && let Ok(ms) = ms.parse::<u64>()
                && ms >= 25
            {
                out.longest_wait_ms = out.longest_wait_ms.max(ms);
                out.samples.push((key.to_owned(), ms));
            }
        }
    }
    out.waited_pipelines = out.waited_pipelines.max(out.samples.len() as u64);
    Some(out)
}

fn parse_log_seeds(lines: &[String]) -> SeedSnapshot {
    let mut out = SeedSnapshot::default();
    let mut batch_new_sum = 0u64;
    let mut summary_new_max = 0u64;
    let mut summary_waited_max = 0u64;
    let mut stalls: HashMap<String, u64> = HashMap::new();

    for line in lines {
        if line.contains("pipeline creations: listed for the next start")
            || line.contains("pipelines: session pipeline seeds summary")
        {
            if let Some(n) = extract_log_field(line, "new_pipelines").and_then(|v| v.parse::<u64>().ok()) {
                summary_new_max = summary_new_max.max(n);
            } else if let Some(n) = extract_log_field(line, "new").and_then(|v| v.parse::<u64>().ok()) {
                batch_new_sum = batch_new_sum.saturating_add(n);
            }
            if let Some(cat) = extract_log_field(line, "catalogue_pipelines")
                .or_else(|| extract_log_field(line, "listed"))
                .and_then(|v| v.parse::<u64>().ok())
            {
                out.catalogue_pipelines = out.catalogue_pipelines.max(cat);
            }
            if let Some(w) = extract_log_field(line, "waited_pipelines").and_then(|v| v.parse::<u64>().ok()) {
                summary_waited_max = summary_waited_max.max(w);
            }
            if let Some(m) = extract_log_field(line, "longest_wait_ms").and_then(|v| v.parse::<u64>().ok()) {
                out.longest_wait_ms = out.longest_wait_ms.max(m);
            }
        } else if line.contains("pipeline wait: where its time went")
            || line.contains("pipeline wait: no times of its making")
            || line.contains("pipeline: a draw or dispatch waited for its pipeline in play")
        {
            if let (Some(pso), Some(ms_raw)) = (extract_log_field(line, "pso"), extract_log_field(line, "ms"))
                && is_hex32(pso)
                && let Ok(ms_f) = ms_raw.parse::<f64>()
                && ms_f.is_finite()
                && ms_f >= 25.0
            {
                let ms = ms_f.round() as u64;
                let slot = stalls.entry(pso.to_owned()).or_insert(0);
                *slot = (*slot).max(ms);
                out.longest_wait_ms = out.longest_wait_ms.max(ms);
            }
        }
    }

    out.new_pipelines = summary_new_max.max(batch_new_sum);
    let mut sorted: Vec<(String, u64)> = stalls.into_iter().collect();
    sorted.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out.waited_pipelines = summary_waited_max.max(sorted.len() as u64);
    sorted.truncate(8);
    out.samples = sorted;
    out
}

pub(crate) fn latest_session_seeds(c: &mut Core) -> Option<SeedSnapshot> {
    let seeds_path = c.pipeline_folder().join("session-seeds.txt");
    let seeds_mtime = std::fs::metadata(&seeds_path).and_then(|m| m.modified()).ok();
    let latest_run = c.runs().first().cloned();
    let key: SeedsCacheKey = (
        latest_run.as_ref().map(|r| r.path.clone()),
        latest_run.as_ref().and_then(|r| r.last_write),
        seeds_mtime,
    );
    if let Ok(guard) = SEEDS_CACHE.lock()
        && let Some((cached_key, cached_val)) = guard.as_ref()
        && *cached_key == key
    {
        return cached_val.clone();
    }

    let seeds_secs = seeds_mtime
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs());

    let from_file = std::fs::read_to_string(&seeds_path)
        .ok()
        .and_then(|t| parse_seed_file(&t));

    let computed = match latest_run {
        Some(run) => {
            let lines = crate::runs::read_lines(&run.path, 800);
            let mut snap = parse_log_seeds(&lines);
            snap.run_file = run.file_name();
            snap.started = run.started;
            // Merge `session-seeds.txt` if it was written during or after this run started.
            if let Some(file_snap) = from_file
                && seeds_secs.is_some_and(|s| s + 5 >= run.started)
            {
                snap.new_pipelines = snap.new_pipelines.max(file_snap.new_pipelines);
                snap.waited_pipelines = snap.waited_pipelines.max(file_snap.waited_pipelines);
                snap.longest_wait_ms = snap.longest_wait_ms.max(file_snap.longest_wait_ms);
                snap.catalogue_pipelines = snap.catalogue_pipelines.max(file_snap.catalogue_pipelines);
                if file_snap.samples.len() >= snap.samples.len() && !file_snap.samples.is_empty() {
                    snap.samples = file_snap.samples.into_iter().take(8).collect();
                }
            }
            Some(snap)
        }
        None => from_file.map(|mut file_snap| {
            file_snap.run_file = "session-seeds.txt".to_owned();
            file_snap.started = seeds_secs.unwrap_or(0);
            file_snap.samples.truncate(8);
            file_snap
        }),
    };

    if let Ok(mut guard) = SEEDS_CACHE.lock() {
        *guard = Some((key, computed.clone()));
    }
    computed
}

pub(crate) fn session_seeds_view(c: &mut Core) -> Option<Value> {
    let now = crate::state::now();
    let running = c.running();
    let snap = latest_session_seeds(c)?;
    let samples: Vec<Value> = snap
        .samples
        .iter()
        .map(|(pso, ms)| json!({ "pso": pso, "ms": ms }))
        .collect();
    Some(json!({
        "run_file": snap.run_file,
        "ago": if running { "Now".to_owned() } else if snap.started > 0 { crate::runs::ago(snap.started, now) } else { String::new() },
        "new_pipelines": snap.new_pipelines,
        "waited_pipelines": snap.waited_pipelines,
        "longest_wait_ms": snap.longest_wait_ms,
        "catalogue_pipelines": snap.catalogue_pipelines,
        "samples": samples,
    }))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    #[test]
    fn pack_builds_follow_saved_lighting_unless_the_plan_overrides_it() {
        let dir = std::env::temp_dir().join(format!("revive-wu-light-{}", std::process::id()));
        let mut core = crate::core::Core::for_test(Default::default(), Default::default(), &dir);
        const KEY: &str = "REVIVE_BOUNCED_LIGHT";
        let data = dir.join("custom-data");
        core.d.plan.env.insert("REVIVE_DATA_DIR".into(), data.display().to_string());
        let path = crate::gamesettings::settings_path(&data);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "bounced_light_fix = on\nbounced_light_fix = default").unwrap();
        assert!(!core.shader_pack_plan().env.contains_key(KEY));
        // No visit to Settings. A stale UI value must not override the saved file.
        core.game_page.settings.set("bounced_light_fix", "on", None);
        let bytes = "\u{feff}bounced_light_fix = 0 ; saved\nbounced_light_fix = invalid"
            .encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>();
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(core.shader_pack_plan().env[KEY], "off");
        assert!(!core.d.plan.env.contains_key(KEY));
        core.d.plan.env.insert(KEY.into(), "1".into());
        assert_eq!(core.shader_pack_plan().env[KEY], "1");
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(path.parent().unwrap()).unwrap();
        std::fs::remove_dir(data).unwrap();
        let _ = std::fs::remove_dir(dir);
    }

    #[test]
    fn shader_pack_availability_checks_runtime_shaders_and_dxc() {
        let dir = std::env::temp_dir().join(format!("revive-wu-pack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("pipelines")).unwrap();
        let runtime = dir.join("revive-runtime.exe");
        std::fs::write(&runtime, b"mz").unwrap();
        let dxc = dir.join("dxc.exe");
        std::fs::write(&dxc, b"mz").unwrap();

        let mut user = crate::settings::UserSettings {
            game_cache_dir: Some(dir.clone()),
            runtime_exe: Some(runtime.clone()),
            ..Default::default()
        };

        // Missing created-shaders.bin -> blocked.
        let mut pack_bytes = Vec::new();
        pack_bytes.extend_from_slice(b"VICPACK1");
        pack_bytes.extend_from_slice(&1u32.to_le_bytes());
        pack_bytes.extend_from_slice(&128u32.to_le_bytes());
        pack_bytes.extend_from_slice(&88u32.to_le_bytes());
        pack_bytes.extend_from_slice(&12u32.to_le_bytes());
        pack_bytes.extend_from_slice(&32u64.to_le_bytes());
        pack_bytes.resize(128 + 12 * 88 + 32, 0);
        std::fs::write(dir.join("shader-pack.bin"), &pack_bytes).unwrap();
        let info = crate::preparation::inspect_shader_pack(&dir);
        assert!(info.valid && info.entries == Some(12));
        assert!(!crate::preparation::has_shader_catalogue(&dir.join("pipelines")));

        // Valid created-shaders.bin + dxc.exe beside runtime -> discover_dxc finds it.
        std::fs::write(
            dir.join("pipelines").join("created-shaders.bin"),
            b"VICPSHD1\x01\0\0\0s",
        )
        .unwrap();
        assert!(crate::preparation::has_shader_catalogue(&dir.join("pipelines")));
        assert_eq!(
            crate::preparation::discover_dxc(Some(&dir), &BTreeMap::new()),
            Some(dxc.clone())
        );

        // extra_env REVIVE_CACHE_DIR overrides cache_dir in plan without mutating launcher.toml/state.json.
        let custom_cache = dir.join("custom-cache");
        user.extra_env
            .insert("REVIVE_CACHE_DIR".into(), custom_cache.display().to_string());
        let eff = crate::core::effective_user_with_isolated_cache(&user, &dir);
        let hw = crate::hw::HardwareInfo::default();
        let facts = crate::profile::Facts::gather(&eff);
        let plan = crate::profile::plan(&hw, &eff, &facts);
        assert_eq!(
            plan.env.get("REVIVE_CACHE_DIR").map(String::as_str),
            Some(custom_cache.to_string_lossy().as_ref())
        );
        // Validate shader_pack_summary_json shape used by hardware_and_optimizations.
        let summary = super::shader_pack_summary_json(&dir, true);
        assert_eq!(summary["present"], true);
        assert_eq!(summary["valid"], true);
        assert_eq!(summary["entries"], 12);
        assert_eq!(summary["dxc_available"], true);
        assert!(summary["size_text"].as_str().is_some_and(|s| !s.is_empty()));

        let missing_summary = super::shader_pack_summary_json(&dir.join("empty-cache"), false);
        assert_eq!(missing_summary["present"], false);
        assert_eq!(missing_summary["valid"], false);
        assert!(missing_summary["entries"].is_null());
        assert_eq!(missing_summary["dxc_available"], false);

        super::invalidate_dxc_cache();
        assert!(super::DXC_CACHE.lock().unwrap().is_none());

        // rebuild_cache clears pipelines and shader-pack.bin in effective_cache_dir() without touching paths.cache_dir.
        std::fs::create_dir_all(custom_cache.join("pipelines")).unwrap();
        std::fs::write(
            custom_cache.join("pipelines").join("created-pipelines.bin"),
            b"VICPSOS1\x01\0\0\0p",
        )
        .unwrap();
        std::fs::write(
            custom_cache.join("pipelines").join("created-shaders.bin"),
            b"VICPSHD1\x01\0\0\0s",
        )
        .unwrap();
        std::fs::write(custom_cache.join("shader-pack.bin"), &pack_bytes).unwrap();
        assert!(dir.join("shader-pack.bin").is_file());
        assert!(custom_cache.join("shader-pack.bin").is_file());

        let mut core = crate::core::Core::for_test(hw, user, &dir.join("appdata"));
        let before = super::shader_pack_view(&core);
        assert_eq!(before["cache_dir"], custom_cache.display().to_string());
        assert_eq!(before["entries"], 12);
        assert_eq!(std::fs::read(custom_cache.join("shader-pack.bin")).unwrap(), pack_bytes);
        let rebuilt = super::rebuild_cache(&mut core);
        assert_eq!(rebuilt["shader_pack"]["present"], false);
        assert!(!custom_cache.join("shader-pack.bin").exists());
        assert!(!custom_cache.join("pipelines").exists());
        assert!(
            dir.join("shader-pack.bin").is_file(),
            "non-effective paths.cache_dir shader-pack.bin must stay untouched"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
