//! Help & about (app/pages.rs's help page): versions and the update, release notes, keyboard
//! shortcuts, getting started with the walkthrough, the community links and the logs zip.
//! Owned by the help page's agent (see CONTRACT.md). Checking for and installing an update are
//! the shell's `update_check` / `update_install` (the same `Updater` as the egui window's).

use serde_json::{Value, json};
use tauri::{AppHandle, State};

use super::{App, with};
use crate::core::{Core, short_tag};
use crate::settings;
use crate::update::State as U;

/// The releases page on GitHub (as app/pages.rs's `RELEASES_PAGE`).
const RELEASES_PAGE: &str = "https://github.com/VictoryX-dev/Revive/releases";

/// The links the page may open, by name (the page never sends a URL of its own).
fn link(which: &str) -> Option<&'static str> {
    match which {
        "releases" => Some(RELEASES_PAGE),
        "fluxer" => Some(settings::FLUXER_COMMUNITY),
        "telegram" => Some(settings::TELEGRAM_CHANNEL),
        _ => None,
    }
}

/// The Updates line in the egui About card's words.
fn update_text(s: &U) -> String {
    match s {
        U::Available(r) => format!("{} is ready to install", r.tag),
        U::UpToDate => "Up to date".into(),
        U::Checking => "Checking…".into(),
        U::Failed(why) => format!("Check failed: {why}"),
        U::DeveloperBuild => "Developer build: no update check".into(),
        U::Downloading { release, .. } => format!("Downloading {}", release.tag),
        U::Started => "Updating…".into(),
        U::Idle => "Not checked yet".into(),
    }
}

pub fn view(c: &mut Core) -> Value {
    let state = c.updater.state();
    let update = match &state {
        U::Available(r) => json!({"state": "available", "tag": short_tag(&r.tag), "full": r.tag}),
        U::Downloading { release, done } => json!({"state": "downloading", "tag": short_tag(&release.tag),
            "full": release.tag,
            "pct": if release.size == 0 { 0.0 } else { *done as f64 / release.size as f64 * 100.0 }}),
        U::Checking => json!({"state": "checking"}),
        U::UpToDate => json!({"state": "uptodate"}),
        U::Failed(why) => json!({"state": "failed", "why": why}),
        U::DeveloperBuild => json!({"state": "developer"}),
        U::Started => json!({"state": "started"}),
        U::Idle => json!({"state": "idle"}),
    };
    json!({
        "launcher": settings::build_text(),
        "runtime": c.d.runtime_version.clone().unwrap_or_else(|| "not found".into()),
        "update": update,
        "update_text": update_text(&state),
        "running": c.running(),
        "releases": RELEASES_PAGE,
        "links": [
            {"id": "fluxer", "what": "Community chat (Fluxer)", "url": settings::FLUXER_COMMUNITY},
            {"id": "telegram", "what": "Updates channel (Telegram)", "url": settings::TELEGRAM_CHANNEL},
        ],
        "cache_filled": c.cache_filled(),
        "can_play": c.blockers().is_empty(),
        "game_found": c.d.facts.paths.game_exe.as_ref().is_some_and(|p| p.is_file()),
        "detected": c.user.detected_at.is_some(),
        "played": c.state.launches > 0,
    })
}

#[tauri::command(async)]
pub fn help_view(app: State<App>, h: AppHandle) -> Value {
    with(&app, &h, view)
}

/// Opens one of the page's links in the browser: `releases`, `fluxer`, `telegram`.
#[tauri::command(async)]
pub fn help_open_link(app: State<App>, h: AppHandle, which: String) -> Result<(), String> {
    let url = link(&which).ok_or_else(|| format!("no link {which}"))?;
    with(&app, &h, |c| c.open_link(url));
    Ok(())
}

/// "Zip logs for a report": the name-scrubbed zip, shown in Explorer.
#[tauri::command(async)]
pub fn help_zip_report(app: State<App>, h: AppHandle) {
    with(&app, &h, |c| c.zip_report())
}

/// "Show the walkthrough again": the shell's `guide` flag, which opens it.
#[tauri::command(async)]
pub fn help_show_guide(app: State<App>, h: AppHandle) {
    with(&app, &h, |c| c.guide_at_start = true)
}
