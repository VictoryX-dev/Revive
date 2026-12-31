//! Tools (app/pages.rs's tools page): Fix problems, Crashes & logs, Saves, This PC and Advanced.
//! Owned by the tools page's agent (see CONTRACT.md). Every change goes through the same
//! modules and steps as the egui window (problems, runs, saves, report, extra, settings), so a
//! choice writes the same `launcher.toml`, files and environment.

use std::path::PathBuf;

use serde_json::{Value, json};
use tauri::{AppHandle, State};

use super::{App, with};
use crate::core::Core;
use crate::extra::{self, Line};
use crate::hw;
use crate::settings::{self, Check, check_dir, check_dlss, check_fidelityfx, check_game_exe, check_runtime_exe, check_xess};

/// The newest lines of a log the viewer gets (as the egui window keeps).
const LOG_LINES: usize = 5000;

fn cap(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().collect::<String>() + c.as_str())
}

fn check(c: &Check) -> Value {
    let kind = match c {
        Check::Ok(_) => "ok",
        Check::Warn(_) => "warn",
        Check::Bad(_) => "bad",
    };
    json!({"kind": kind, "text": c.text()})
}

fn end_kind(e: crate::runs::End) -> (&'static str, &'static str) {
    match e {
        crate::runs::End::Crash(_) | crate::runs::End::HostGpu { .. } => ("crash", "Crashed"),
        crate::runs::End::Clean => ("clean", "Clean exit"),
        crate::runs::End::Stopped => ("stopped", "Stopped"),
        crate::runs::End::Unknown => ("unknown", "End not recorded"),
    }
}

// --- Fix problems ----------------------------------------------------------------------------

fn fix_row(c: &Core, f: &'static crate::problems::Fix) -> Value {
    let picked = crate::problems::picked(&c.user, f);
    let mut options = vec![json!({"v": "", "label": cap(f.default)})];
    options.extend(f.choices.iter().map(|(l, v)| json!({"v": v, "label": cap(l)})));
    json!({
        "key": f.key,
        "symptom": f.symptom,
        "help": f.help,
        "env": f.env,
        "options": options,
        "value": picked.unwrap_or(""),
        "rebuild": f.rebuild,
    })
}

fn fix_tab(c: &mut Core) -> Value {
    let common: Vec<Value> = crate::problems::FIXES.iter().filter(|f| !f.expert).map(|f| fix_row(c, f)).collect();
    let expert: Vec<Value> = crate::problems::FIXES.iter().filter(|f| f.expert).map(|f| fix_row(c, f)).collect();
    let expert_on = crate::problems::FIXES
        .iter()
        .filter(|f| f.expert && crate::problems::picked(&c.user, f).is_some())
        .count();
    let seeds = super::warmup::session_seeds_view(c);
    let optimizations = super::warmup::hardware_and_optimizations(c);
    json!({"common": common, "expert": expert, "expert_on": expert_on, "seeds": seeds, "optimizations": optimizations})
}

/// Only offer GPU diagnostics for a GPU failure. The frame generation
/// setting alone does not identify a cutscene crash.
fn crash_fix(c: &mut Core) -> Option<&'static crate::problems::Fix> {
    if c.game.is_some() || !c.runs().first()?.end.gpu_failure() {
        return None;
    }
    crate::problems::FIXES.iter().find(|f| f.key == "dred")
}

// --- Crashes & logs --------------------------------------------------------------------------

fn logs_tab(c: &mut Core) -> Value {
    let now = crate::state::now();
    let crashed = c.last_run_crashed();
    let runs = c.runs().to_vec();
    let fix = if crashed { crash_fix(c) } else { None }.map(|f| {
        json!({"key": f.key, "symptom": f.symptom, "on": crate::problems::picked(&c.user, f).is_some()})
    });
    let crash = runs.first().filter(|_| crashed).map(|last| {
        json!({
            "ago": crate::runs::ago(last.started, now),
            "duration": crate::runs::duration_text(last.duration().unwrap_or(0)),
            "end": last.end.text(),
            "guidance": last.end.guidance(),
            "fix": fix,
        })
    });
    let list: Vec<Value> = runs
        .iter()
        .take(40)
        .map(|r| {
            let (kind, label) = end_kind(r.end);
            json!({
                "path": r.path.display().to_string(),
                "file": r.file_name(),
                "ago": crate::runs::ago(r.started, now),
                "end": kind,
                "end_label": label,
                "duration": r.duration().map(crate::runs::duration_text).unwrap_or_default(),
            })
        })
        .collect();
    json!({"crash": crash, "runs": list, "launch_info": c.d.plan.preview()})
}

// --- Saves -----------------------------------------------------------------------------------

fn saves_tab(c: &mut Core) -> Value {
    let data = c.data_dir();
    if c.saves.stale(5.0) {
        c.saves.set((crate::saves::list(&data), crate::saves::list_backups()));
    }
    let (entries, backups) = c.saves.items.clone();
    let now = crate::state::now();
    let entries: Vec<Value> = entries
        .iter()
        .map(|e| {
            json!({
                "name": e.name,
                "ago": e.modified.map(|m| crate::runs::ago(m, now)).unwrap_or_default(),
                "size": crate::saves::size_text(e.size),
            })
        })
        .collect();
    let backups: Vec<Value> = backups
        .iter()
        .map(|b| {
            json!({
                "path": b.path.display().to_string(),
                "ago": crate::runs::ago(b.taken, now),
                "why": b.why_text(),
                "size": crate::saves::size_text(b.size),
                "files": b.files,
            })
        })
        .collect();
    json!({
        "dir": crate::saves::saves_dir(&data).display().to_string(),
        "entries": entries,
        "backups": backups,
        "keep": crate::saves::KEEP,
        "can_import": c.game.is_none() && !c.copying(),
    })
}

// --- This PC ---------------------------------------------------------------------------------

fn pc_tab(c: &mut Core) -> Value {
    let small = crate::recommend::pc_warnings(&c.hw)
        .into_iter()
        .any(|w| w.starts_with("Windows' page file"));
    let blockers = c.blockers();
    let rows: Vec<Value> = hw::summary(&c.hw).into_iter().map(|(k, v)| json!([k.trim(), v])).collect();
    let notes = c.d.plan.notes.clone();
    let warnings = c.d.plan.warnings.clone();
    let ram = hw::gib(c.hw.memory.total_bytes);
    let commit = hw::gib(c.hw.memory.commit_limit_bytes);
    let optimizations = super::warmup::hardware_and_optimizations(c);
    json!({
        "hw": rows,
        "ram": ram,
        "commit": commit,
        "page_small": small,
        "can_shortcut": blockers.is_empty(),
        "shortcut_why": blockers.join("; "),
        "notes": notes,
        "warnings": warnings,
        "optimizations": optimizations,
    })
}

// --- Advanced --------------------------------------------------------------------------------

/// The path rows, in the egui Paths section's order: (id, label, value, auto, folder, check).
fn paths(c: &Core) -> Vec<Value> {
    paths_in(c, &settings::local_appdata())
}

fn paths_in(c: &Core, local_appdata: &std::path::Path) -> Vec<Value> {
    let p = &c.d.facts.paths;
    let u = &c.user;
    let show = |o: Option<&PathBuf>| o.map(|p| p.display().to_string());
    let beside = p.workdir();
    let mut out = vec![
        json!({"id": "game_exe", "label": "Game exe (your own dump)", "value": show(u.game_exe.as_ref()),
            "auto": show(settings::discover_game_exe().as_ref()), "folder": false,
            "check": check(&check_game_exe(p.game_exe.as_deref()))}),
        json!({"id": "runtime_exe", "label": "Runtime revive-runtime.exe", "value": show(u.runtime_exe.as_ref()),
            "auto": show(c.runtimes.first()), "folder": false,
            "check": check(&check_runtime_exe(p.runtime_exe.as_deref(), c.d.runtime_version.as_deref())),
            "found": c.runtimes.iter().map(|r| r.display().to_string()).collect::<Vec<_>>(),
            "hash": c.d.runtime_hash.as_deref().map(|h| format!("blake3 {}", &h[..16.min(h.len())]))}),
        json!({"id": "fidelityfx_dir", "label": "FidelityFX folder (REVIVE_FSR_PATH)",
            "value": show(u.fidelityfx_dir.as_ref()),
            "auto": show(settings::discover_fidelityfx(beside.as_deref()).as_ref()), "folder": true,
            "check": check(&check_fidelityfx(p.fidelityfx_dir.as_deref()).check),
            "note": "AMD FidelityFX SDK 2.4.0 DLLs (FSR 3.1 / 4 upscaling, frame generation and amd_fidelityfx_denoiser_dx12.dll \
                     for FSR Ray Regeneration) in a fidelityfx folder beside revive-runtime.exe."}),
    ];
    if c.hw.gpu().is_some_and(|g| g.vendor_id == hw::VENDOR_NVIDIA) {
        out.push(json!({"id": "dlss_dir", "label": "DLSS folder (REVIVE_DLSS_PATH)",
            "value": show(u.dlss_dir.as_ref()),
            "auto": show(settings::discover_dlss(beside.as_deref()).as_ref()), "folder": true,
            "check": check(&check_dlss(p.dlss_dir.as_deref()).0),
            "note": "NVIDIA's nvngx_dlss.dll (plus nvngx_dlssg.dll for frame generation and nvngx_dlssd.dll for \
                     DLSS 4 Transformer Ray Reconstruction) in a dlss folder beside revive-runtime.exe. ReVIve ships nothing of NVIDIA's."}));
    }
    out.push(json!({"id": "xess_dir", "label": "XeSS folder (REVIVE_XESS_PATH)",
        "value": show(u.xess_dir.as_ref()),
        "auto": show(settings::discover_xess(beside.as_deref()).as_ref()), "folder": true,
        "check": check(&check_xess(p.xess_dir.as_deref()).check),
        "note": "Intel's libxess.dll (and libxess_fg.dll + libxell.dll for XeFG frame generation) in an xess folder \
                 beside revive-runtime.exe. ReVIve ships nothing of Intel's."}));
    let data_check = if crate::core::is_legacy_shared_victoryx_data_in(&p.data_dir, local_appdata) {
        Check::Warn(
            "Shared legacy VictoryX data folder — other forks can overwrite settings.ini here. Clear to use ReVIve's isolated data folder."
                .into(),
        )
    } else {
        check_dir(&p.data_dir)
    };
    out.push(json!({"id": "game_data_dir", "label": "Data folder: saves and settings (REVIVE_DATA_DIR)",
        "value": show(u.game_data_dir.as_ref()), "auto": show(Some(&crate::core::default_data_dir_in(local_appdata))), "folder": true,
        "check": check(&data_check),
        "note": "Isolated to %LOCALAPPDATA%\\ReVIve\\data by default so other forks cannot overwrite settings.ini or saves."}));
    let cache_check = if crate::core::is_legacy_shared_victoryx_cache_in(&p.cache_dir, local_appdata) {
        Check::Warn("shared with other forks — click auto to isolate ReVIve's cache".into())
    } else {
        check_dir(&p.cache_dir)
    };
    out.push(json!({"id": "game_cache_dir", "label": "Cache folder (REVIVE_CACHE_DIR)",
        "value": show(u.game_cache_dir.as_ref()), "auto": show(Some(&crate::core::default_cache_dir_in(local_appdata))), "folder": true,
        "check": check(&cache_check),
        "note": "Isolated to %LOCALAPPDATA%\\ReVIve\\cache by default so other forks never contaminate ReVIve's pipeline or shader caches."}));
    out
}

fn path_slot<'a>(c: &'a mut Core, id: &str) -> Option<&'a mut Option<PathBuf>> {
    let u = &mut c.user;
    Some(match id {
        "game_exe" => &mut u.game_exe,
        "runtime_exe" => &mut u.runtime_exe,
        "fidelityfx_dir" => &mut u.fidelityfx_dir,
        "dlss_dir" => &mut u.dlss_dir,
        "xess_dir" => &mut u.xess_dir,
        "game_data_dir" => &mut u.game_data_dir,
        "game_cache_dir" => &mut u.game_cache_dir,
        _ => return None,
    })
}

/// The test switches: each line as the plan reads it (the egui extra card's grid).
fn extra_view(c: &Core) -> Value {
    let lines = extra::parse(&c.user.extra_env_text);
    let (mut on, mut off, mut bad) = (0, 0, 0);
    for l in &lines {
        match l {
            Line::Var { on: true, .. } => on += 1,
            Line::Var { on: false, .. } => off += 1,
            Line::Bad(_) => bad += 1,
            _ => {}
        }
    }
    let last_on = |name: &str| {
        lines
            .iter()
            .rposition(|l| matches!(l, Line::Var { name: n, on: true, .. } if n == name))
    };
    let overrides = |name: &str| c.d.plan.rows.iter().any(|r| r.name == name && r.why.contains("overrides"));
    let rows: Vec<Value> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, l)| match l {
            Line::Var { name, value, on } => {
                let (tag, kind) = match last_on(name) {
                    _ if !on => ("off".to_owned(), "faint"),
                    Some(j) if j != i => (format!("replaced by line {}", j + 1), "faint"),
                    _ if overrides(name) => ("overrides the launcher".to_owned(), "warn"),
                    _ => ("added".to_owned(), "muted"),
                };
                Some(json!({"i": i, "kind": "var", "name": name, "value": value, "on": on, "tag": tag, "tag_kind": kind}))
            }
            Line::Bad(why) => Some(json!({"i": i, "kind": "bad", "line": i + 1, "why": why})),
            Line::Blank | Line::Note => None,
        })
        .collect();
    let has_text = !c.user.extra_env_text.trim().is_empty();
    json!({
        "text": c.user.extra_env_text,
        "lines": rows,
        "on": on, "off": off, "bad": bad,
        "can_undo": c.cleared_extra.is_some() && !has_text,
    })
}

fn advanced_tab(c: &mut Core) -> Value {
    let sdk_downloads = c.sdk_bundles_view();
    let checks: Vec<Value> = paths(c);
    let bad = checks.iter().filter(|p| p["check"]["kind"] == "bad").count();
    let warn = checks.iter().filter(|p| p["check"]["kind"] == "warn").count();
    let summary = match (bad, warn) {
        (0, 0) => json!({"kind": "ok", "text": "All found"}),
        (0, w) => json!({"kind": "warn", "text": format!("{w} to check")}),
        (b, _) => json!({"kind": "bad", "text": format!("{b} problem{}", if b == 1 { "" } else { "s" })}),
    };
    let rows: Vec<Value> = c
        .d
        .plan
        .rows
        .iter()
        .map(|r| {
            json!({"group": r.group, "name": r.name, "value": r.value, "why": r.why,
                "mine": r.why.starts_with("your extra variable")})
        })
        .collect();
    json!({
        "paths": checks,
        "paths_summary": summary,
        "sdk_downloads": sdk_downloads,
        "extra": extra_view(c),
        "log_level": c.user.log_level,
        "rows": rows,
        "prefix": crate::profile::PREFIX,
        "command": c.d.plan.command(),
        "workdir": c.d.plan.workdir.as_ref().map(|w| w.display().to_string()),
        "preview": c.d.plan.preview(),
        "can_shortcut": c.blockers().is_empty(),
        "shortcut_why": c.blockers().join("; "),
    })
}

// --- The view --------------------------------------------------------------------------------

/// The page's view: the header's state and the tab asked for (`fix`, `logs`, `saves`, `pc`,
/// `advanced`; all of them when none is given).
pub fn view_tab(c: &mut Core, tab: Option<&str>) -> Value {
    let crashed = c.last_run_crashed();
    let mut v = json!({
        "crashed": crashed,
        "fixes_on": crate::problems::active_count(&c.user),
        "running": c.running(),
    });
    let all = tab.is_none();
    if all || tab == Some("fix") {
        v["fix"] = fix_tab(c);
    }
    if all || tab == Some("logs") {
        v["logs"] = logs_tab(c);
    }
    if all || tab == Some("saves") {
        v["saves"] = saves_tab(c);
    }
    if all || tab == Some("pc") {
        v["pc"] = pc_tab(c);
    }
    if all || tab == Some("advanced") {
        v["advanced"] = advanced_tab(c);
    }
    v
}

#[tauri::command(async)]
pub fn tools_view(app: State<App>, h: AppHandle, tab: Option<String>) -> Value {
    with(&app, &h, |c| view_tab(c, tab.as_deref()))
}

// --- Fix problems: commands ------------------------------------------------------------------

/// A fix's choice: `""` (or none) is its default, which sets nothing.
#[tauri::command(async)]
pub fn tools_set_fix(app: State<App>, h: AppHandle, key: String, value: Option<String>) -> Result<(), String> {
    with(&app, &h, |c| {
        let fix = crate::problems::FIXES
            .iter()
            .find(|f| f.key == key)
            .ok_or_else(|| format!("no fix {key}"))?;
        let picked = crate::problems::picked(&c.user, fix);
        let set: Option<&'static str> = match value.as_deref().filter(|v| !v.is_empty()) {
            None => None,
            Some(v) => Some(
                fix.choices
                    .iter()
                    .find(|(_, x)| *x == v)
                    .map(|(_, x)| *x)
                    .ok_or_else(|| format!("{v} is not a choice of {key}"))?,
            ),
        };
        match set {
            None => {
                c.user.fixes.remove(fix.key);
            }
            Some(v) => {
                c.user.fixes.insert(fix.key.to_owned(), v.to_owned());
            }
        }
        if fix.rebuild && set != picked {
            c.say(
                "Changed: every shader is translated again at the next start (a longer wait once).",
                "warn",
            );
        }
        Ok(())
    })
}

/// "Turn every fix off".
#[tauri::command(async)]
pub fn tools_fixes_off(app: State<App>, h: AppHandle) {
    with(&app, &h, |c| {
        c.user.fixes.clear();
        c.say("Every fix is off again.", "ok");
    })
}

/// The crash card's "Turn it on": the fix's first choice.
#[tauri::command(async)]
pub fn tools_crash_fix_on(app: State<App>, h: AppHandle) {
    with(&app, &h, |c| {
        if let Some(f) = crash_fix(c)
            && let Some((_, v)) = f.choices.first()
        {
            c.user.fixes.insert(f.key.to_owned(), (*v).to_owned());
            c.say("GPU diagnostics will start with the game. Turn them off in Fix problems after recording.".to_owned(), "ok");
        }
    })
}

/// "Make a crash report" / "Zip logs for a report": the name-scrubbed zip, shown in Explorer,
/// including Effective Hardware & Optimizations and newly captured PSO stall seeds.
#[tauri::command(async)]
pub fn tools_zip_report(app: State<App>, h: AppHandle) {
    with(&app, &h, write_enriched_zip_report)
}

fn write_enriched_zip_report(c: &mut Core) {
    let mut about = String::from("ReVIve report\n\n");
    about.push_str(&format!("launcher: {}\n\n", settings::build_text()));
    for (k, v) in hw::summary(&c.hw) {
        about.push_str(&format!("{k}: {v}\n"));
    }
    let opt = super::warmup::hardware_and_optimizations(c);
    about.push_str("\nEffective hardware & active optimizations:\n");
    if let (Some(arch), Some(gpu)) = (opt["arch_tier"].as_str(), opt["gpu_name"].as_str()) {
        about.push_str(&format!("  architecture: {arch} ({gpu})\n"));
    }
    if let (Some(vram), Some(budget)) = (opt["vram"].as_str(), opt["vram_budget"].as_str()) {
        about.push_str(&format!("  vram & budget: {vram} · {budget}\n"));
    }
    if let (Some(active), Some(dll)) = (opt["upscaler"]["active"].as_str(), opt["upscaler"]["dll"].as_str()) {
        about.push_str(&format!("  upscaler: {active} ({dll})\n"));
    }
    if let (Some(st), Some(det)) = (opt["cache"]["status"].as_str(), opt["cache"]["detail"].as_str()) {
        about.push_str(&format!("  pipeline cache: {st} ({det})\n"));
    }
    let sp_fallback;
    let sp = if opt["shader_pack"].is_object() {
        &opt["shader_pack"]
    } else {
        sp_fallback = super::warmup::shader_pack_view(c);
        &sp_fallback
    };
    if let Some(line) = format_shader_pack_report_line(sp) {
        about.push_str(&format!("  aot shader pack: {line}\n"));
    }
    if let (Some(lbl), Some(det)) = (opt["nv_profile"]["label"].as_str(), opt["nv_profile"]["detail"].as_str()) {
        about.push_str(&format!("  nv-profile shader heap & dxcache: {lbl} — {det}\n"));
    }
    if opt["nv_profile"]["shader_cache_disabled"].as_bool() == Some(true) {
        about.push_str("  nvidia shader disk cache: DISABLED in NVIDIA Control Panel\n");
    }
    if let (Some(lbl), Some(det)) = (opt["power"]["label"].as_str(), opt["power"]["detail"].as_str()) {
        about.push_str(&format!("  windows power mode: {lbl} — {det}\n"));
    }
    if opt["vram_usage"]["available"].as_bool() == Some(true) {
        let used_mb = opt["vram_usage"]["used_mb"].as_u64().unwrap_or(0);
        let total_mb = opt["vram_usage"]["total_mb"].as_u64().unwrap_or(0);
        let bg_mb = opt["vram_usage"]["background_mb"].as_u64().unwrap_or(0);
        let bg_count = opt["vram_usage"]["apps"].as_array().map_or(0, Vec::len);
        about.push_str(&format!(
            "  pre-flight vram usage: {used_mb} MiB / {total_mb} MiB ({bg_count} background GPU app(s) holding {bg_mb} MiB)\n"
        ));
    }

    let seeds = super::warmup::latest_session_seeds(c);
    about.push_str("\nPipeline seeds & live stalls (latest session):\n");
    match &seeds {
        Some(s) => {
            about.push_str(&format!(
                "  run: {}\n  new_pipelines: {}\n  waited_pipelines (> 25 ms): {}\n  longest_wait_ms: {}\n  catalogue_pipelines: {}\n",
                s.run_file, s.new_pipelines, s.waited_pipelines, s.longest_wait_ms, s.catalogue_pipelines
            ));
            for (pso, ms) in &s.samples {
                about.push_str(&format!("  stall {pso} {ms} ms\n"));
            }
        }
        None => about.push_str("  no session logs recorded yet\n"),
    }

    about.push_str("\nThe start:\n");
    about.push_str(&c.d.plan.preview());
    let runtime_dir = c.d.facts.paths.runtime_exe.as_deref().and_then(|p| p.parent());
    match crate::report::write(&c.d.facts.paths.data_dir, runtime_dir, &about) {
        Ok(p) => {
            let _ = std::process::Command::new("explorer.exe")
                .arg(format!("/select,{}", p.display()))
                .spawn();
            let note = match &seeds {
                Some(s) if s.new_pipelines > 0 || s.waited_pipelines > 0 => format!(
                    " (includes {} new pipelines, {} stalls > 25 ms)",
                    s.new_pipelines, s.waited_pipelines
                ),
                _ => String::new(),
            };
            c.say(format!("Report zip written: {}{note}", p.display()), "ok");
        }
        Err(e) => c.say(format!("Report zip not written: {e}"), "err"),
    }
}

// --- Crashes & logs: commands ----------------------------------------------------------------

/// A run's log: its newest lines (only runs in the logs folder are read).
#[tauri::command(async)]
pub fn tools_log(app: State<App>, h: AppHandle, path: String) -> Result<Value, String> {
    with(&app, &h, |c| {
        let p = PathBuf::from(&path);
        let run = c
            .runs()
            .iter()
            .find(|r| r.path == p)
            .cloned()
            .ok_or_else(|| "That run's log is gone.".to_owned())?;
        let lines = crate::runs::read_lines(&run.path, LOG_LINES);
        let levels: Vec<u8> = lines
            .iter()
            .map(|l| {
                if crate::runs::is_error(l) {
                    2
                } else if crate::runs::is_warning(l) {
                    1
                } else {
                    0
                }
            })
            .collect();
        Ok(json!({"file": run.file_name(), "path": path, "lines": lines, "levels": levels, "max": LOG_LINES}))
    })
}

/// Opens one of the launcher's folders in Explorer: `logs`, `saves`, `backups`.
#[tauri::command(async)]
pub fn tools_open_folder(app: State<App>, h: AppHandle, which: String) -> Result<(), String> {
    with(&app, &h, |c| {
        let dir = match which.as_str() {
            "logs" => crate::state::logs_dir(),
            "saves" => crate::saves::saves_dir(&c.data_dir()),
            "backups" => crate::saves::backups_dir(),
            _ => return Err(format!("no folder {which}")),
        };
        c.open_folder(&dir);
        Ok(())
    })
}

// --- Saves: commands -------------------------------------------------------------------------

#[tauri::command(async)]
pub fn tools_backup_now(app: State<App>, h: AppHandle) {
    with(&app, &h, |c| {
        match crate::saves::backup(&c.data_dir(), "manual") {
            Ok(Some(_)) => c.say("Backup taken.", "ok"),
            Ok(None) => c.say("There are no saves to back up yet.", "warn"),
            Err(e) => c.say(format!("No backup taken: {e}"), "err"),
        }
        c.saves.at = None;
    })
}

/// Puts a backup back (the page asked first); the saves there now are backed up first.
#[tauri::command(async)]
pub fn tools_restore(app: State<App>, h: AppHandle, path: String) {
    with(&app, &h, |c| {
        let p = PathBuf::from(&path);
        if c.game.is_some() {
            c.say("Close the game first, then restore.", "attn");
        } else if let Some(b) = crate::saves::list_backups().into_iter().find(|b| b.path == p) {
            match crate::saves::restore(&c.data_dir(), &b) {
                Ok(()) => c.say("Backup restored. The saves it replaced were backed up first.", "ok"),
                Err(e) => c.say(format!("Not restored: {e}"), "err"),
            }
        } else {
            c.say("That backup is gone.", "err");
        }
        c.saves.at = None;
    })
}

/// "Import from an earlier install…": opens the shell's import offer.
#[tauri::command(async)]
pub fn tools_import_saves(app: State<App>, h: AppHandle) {
    with(&app, &h, |c| {
        if c.game.is_none() && !c.copying() {
            c.import_offer = true;
        }
    })
}

// --- This PC: commands -----------------------------------------------------------------------

#[tauri::command(async)]
pub fn tools_detect_again(app: State<App>, h: AppHandle) {
    super::warmup::preflight::invalidate_caches();
    with(&app, &h, |c| {
        c.hw = hw::detect();
        c.game_page.vendor = c.hw.gpu().map_or(0, |g| g.vendor_id);
        c.game_page.device = c.hw.gpu().map_or(0, |g| g.device_id);
        c.rederive();
        c.say("Hardware read again.", "ok");
    })
}

/// Windows' Performance Options (Advanced > Virtual memory > Change). Nothing is changed here.
#[tauri::command(async)]
pub fn tools_memory_settings(app: State<App>, h: AppHandle) {
    with(&app, &h, |c| {
        if let Err(e) = std::process::Command::new("SystemPropertiesPerformance.exe").spawn() {
            c.say(
                format!(
                    "Could not open it ({e}): open Settings > System > About > Advanced system settings > Performance yourself."
                ),
                "attn",
            );
        }
    })
}

#[tauri::command(async)]
pub fn tools_shortcut(app: State<App>, h: AppHandle) {
    with(&app, &h, |c| c.create_desktop_shortcut())
}

// --- Advanced: commands ----------------------------------------------------------------------

/// A path typed in (empty: found by itself again, as the egui "auto").
#[tauri::command(async)]
pub fn tools_set_path(app: State<App>, h: AppHandle, id: String, value: Option<String>) -> Result<(), String> {
    with(&app, &h, |c| {
        let slot = path_slot(c, &id).ok_or_else(|| format!("no path {id}"))?;
        *slot = value
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(PathBuf::from);
        Ok(())
    })
}

/// Browse… for a path (a file or a folder dialog, as the egui row's).
#[tauri::command(async)]
pub fn tools_pick_path(app: State<App>, h: AppHandle, id: String) -> Result<bool, String> {
    // Where the dialog starts and what it takes, read first: the dialog waits without the state.
    let (start, folder, filter) = with(&app, &h, |c| {
        let auto: Option<PathBuf> = match id.as_str() {
            "game_exe" => settings::discover_game_exe(),
            "runtime_exe" => c.runtimes.first().cloned(),
            "fidelityfx_dir" => settings::discover_fidelityfx(c.d.facts.paths.workdir().as_deref()),
            "dlss_dir" => settings::discover_dlss(c.d.facts.paths.workdir().as_deref()),
            "xess_dir" => settings::discover_xess(c.d.facts.paths.workdir().as_deref()),
            "game_data_dir" => Some(crate::core::default_data_dir()),
            "game_cache_dir" => Some(crate::core::default_cache_dir()),
            _ => return Err(format!("no path {id}")),
        };
        let value = path_slot(c, &id).and_then(|s| s.clone());
        let folder = !matches!(id.as_str(), "game_exe" | "runtime_exe");
        let filter = match id.as_str() {
            "game_exe" => Some("Executable"),
            "runtime_exe" => Some("revive-runtime.exe"),
            _ => None,
        };
        Ok((value.or(auto), folder, filter))
    })?;
    let mut dlg = rfd::FileDialog::new();
    if let Some(s) = start {
        let dir = if folder { s } else { s.parent().map(PathBuf::from).unwrap_or_default() };
        if dir.is_dir() {
            dlg = dlg.set_directory(dir);
        }
    }
    if let Some(name) = filter {
        dlg = dlg.add_filter(name, &["exe"]);
    }
    let picked = if folder { dlg.pick_folder() } else { dlg.pick_file() };
    let Some(p) = picked else { return Ok(false) };
    with(&app, &h, |c| {
        if let Some(slot) = path_slot(c, &id) {
            *slot = Some(p);
        }
    });
    Ok(true)
}

/// The test switches' editor text changed (a pasted table is spread out, as in the egui editor).
#[tauri::command(async)]
pub fn tools_set_extra(app: State<App>, h: AppHandle, text: String) -> Value {
    with(&app, &h, |c| {
        let t = extra::after_edit(&c.user.extra_env_text, &text);
        set_extra_text(c, t);
        c.rederive();
        advanced_tab(c)
    })
}

fn set_extra_text(c: &mut Core, text: String) {
    c.user.extra_env = extra::active(&text);
    c.user.extra_env_text = text;
}

/// One test switch line: `on` (with `value`), `remove`; or the whole list: `paste` (with
/// `text`), `clear`, `undo`.
#[tauri::command(async)]
pub fn tools_extra(
    app: State<App>,
    h: AppHandle,
    op: String,
    index: Option<usize>,
    on: Option<bool>,
    text: Option<String>,
) -> Result<(), String> {
    with(&app, &h, |c| {
        let cur = c.user.extra_env_text.clone();
        let t = match op.as_str() {
            "on" => extra::set_on(&cur, index.ok_or("no line")?, on.unwrap_or(true)),
            "remove" => extra::remove(&cur, index.ok_or("no line")?),
            "clear" => {
                c.cleared_extra = Some(cur);
                String::new()
            }
            "undo" => c.cleared_extra.take().unwrap_or_default(),
            "paste" => {
                // The clipboard's text, read here (the page may not read the clipboard).
                let pasted = text
                    .or_else(|| arboard::Clipboard::new().ok().and_then(|mut cb| cb.get_text().ok()))
                    .unwrap_or_default();
                if pasted.trim().is_empty() {
                    c.say("The clipboard has no text to paste.", "warn");
                    return Ok(());
                }
                let count = |t: &str| extra::parse(t).iter().filter(|l| !matches!(l, Line::Blank)).count();
                let before = count(&cur);
                let merged = extra::merge(&cur, &pasted);
                let n = count(&extra::spread_tables(&pasted));
                let added = count(&merged).saturating_sub(before);
                c.say(
                    format!("Pasted {n} line(s): {added} added, {} replaced.", n.saturating_sub(added)),
                    "ok",
                );
                merged
            }
            _ => return Err(format!("no test switch action {op}")),
        };
        set_extra_text(c, t);
        Ok(())
    })
}

/// Diagnostics: REVIVE_LOG (empty: the runtime's default).
#[tauri::command(async)]
pub fn tools_set_log_level(app: State<App>, h: AppHandle, value: String) {
    with(&app, &h, |c| {
        c.user.log_level = (!value.trim().is_empty()).then(|| value.trim().to_owned());
    })
}

fn format_shader_pack_report_line(sp: &Value) -> Option<String> {
    if !sp.is_object() {
        return None;
    }
    let dxc = if sp["dxc_available"].as_bool() == Some(true) {
        "dxc.exe available"
    } else {
        "dxc.exe not found"
    };
    let line = if sp["valid"].as_bool() == Some(true) {
        let size = sp["size_text"].as_str().filter(|s| !s.is_empty()).unwrap_or("0 B");
        match sp["entries"].as_u64().filter(|&n| n > 0) {
            Some(n) => format!("active — shader-pack.bin ({n} shaders, {size}; {dxc})"),
            None => format!("active — shader-pack.bin ({size}; {dxc})"),
        }
    } else if sp["present"].as_bool() == Some(true) {
        format!("invalid header — shader-pack.bin ignored ({dxc})")
    } else {
        format!("not built ({dxc})")
    };
    Some(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shader_pack_report_line_records_pack_and_dxc_states() {
        assert_eq!(format_shader_pack_report_line(&Value::Null), None);

        let active = json!({
            "present": true,
            "valid": true,
            "entries": 64,
            "size_text": "1.8 MB",
            "dxc_available": true,
        });
        assert_eq!(
            format_shader_pack_report_line(&active).as_deref(),
            Some("active — shader-pack.bin (64 shaders, 1.8 MB; dxc.exe available)")
        );

        let unbuilt = json!({
            "present": false,
            "valid": false,
            "entries": 0,
            "size_text": "0 B",
            "dxc_available": false,
        });
        assert_eq!(
            format_shader_pack_report_line(&unbuilt).as_deref(),
            Some("not built (dxc.exe not found)")
        );

        let invalid = json!({
            "present": true,
            "valid": false,
            "entries": null,
            "size_text": "512 B",
            "dxc_available": true,
        });
        assert_eq!(
            format_shader_pack_report_line(&invalid).as_deref(),
            Some("invalid header — shader-pack.bin ignored (dxc.exe available)")
        );
    }

    #[test]
    fn advanced_paths_isolate_revive_defaults_and_warn_on_legacy_shared_victoryx_folders() {
        let root = std::env::temp_dir().join(format!("revive-tools-paths-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let appdata = root.join("appdata");
        std::fs::create_dir_all(&appdata).unwrap();

        let default_core = Core::for_test(crate::hw::tests::owner_pc(), settings::UserSettings::default(), &appdata);
        let rows = paths_in(&default_core, &appdata);
        let find = |rows: &[Value], id: &str| rows.iter().find(|r| r["id"] == id).unwrap().clone();
        let data_row = find(&rows, "game_data_dir");
        let cache_row = find(&rows, "game_cache_dir");
        assert_eq!(
            data_row["auto"].as_str(),
            Some(appdata.join("ReVIve").join("data").to_string_lossy().as_ref())
        );
        assert_eq!(
            cache_row["auto"].as_str(),
            Some(appdata.join("ReVIve").join("cache").to_string_lossy().as_ref())
        );
        assert_eq!(data_row["check"]["kind"], "ok");
        assert_eq!(cache_row["check"]["kind"], "ok");

        // Manually setting game_data_dir and game_cache_dir to shared legacy VictoryX folders surfaces warnings.
        let shared_user = settings::UserSettings {
            game_data_dir: Some(appdata.join("VictoryX").join("game").join("data")),
            game_cache_dir: Some(appdata.join("VictoryX").join("game").join("cache")),
            ..Default::default()
        };
        let shared_core = Core::for_test(crate::hw::tests::owner_pc(), shared_user, &appdata);
        let shared_rows = paths_in(&shared_core, &appdata);
        let shared_data = find(&shared_rows, "game_data_dir");
        let shared_cache = find(&shared_rows, "game_cache_dir");
        assert_eq!(shared_data["check"]["kind"], "warn");
        assert_eq!(
            shared_data["check"]["text"].as_str(),
            Some(
                "Shared legacy VictoryX data folder — other forks can overwrite settings.ini here. Clear to use ReVIve's isolated data folder."
            )
        );
        assert_eq!(shared_cache["check"]["kind"], "warn");
        assert!(
            shared_cache["check"]["text"]
                .as_str()
                .unwrap_or_default()
                .contains("shared with other forks")
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
