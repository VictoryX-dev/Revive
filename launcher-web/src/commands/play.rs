//! Play (app/play.rs): the state at a glance, the first-run steps or "You're all set", three
//! figures from the run logs, why these settings, and the launch options.

use serde_json::{Value, json};
use tauri::{AppHandle, State};

use super::{App, with};
use crate::core::{Core, exit_text};
use crate::hw;
use crate::settings::{ConsoleChoice, DisplayChoice};

/// What was found on this PC and what it led to: (what, found, decision, fine).
fn why_rows(c: &Core) -> Vec<Value> {
    let mut out = Vec::new();
    let rec = crate::recommend::settings(&c.hw, false);
    let get = |k: &str| rec.iter().find(|(x, _)| *x == k).map(|(_, v)| *v).unwrap_or("default");
    match c.hw.gpu() {
        Some(g) => out.push(json!(["Graphics", format!("{} · {}", g.name, hw::gib(g.dedicated_vram)),
            format!("{} upscaling, {} quality", crate::gamepage::pretty_choice(get("upscaler")), get("upscaler_mode")), true])),
        None => out.push(json!(["Graphics", "No graphics card found", "Settings stay at the game's own", false])),
    }
    let cpu = &c.hw.cpu;
    let x3d = if cpu.vcache().is_some() { " · 3D V-Cache" } else { "" };
    out.push(json!(["Processor", format!("{} cores, {} threads{x3d}", cpu.physical_cores, cpu.logical_processors),
        "Game threads kept on the fast cores", true]));
    let small_page_file = crate::recommend::pc_warnings(&c.hw)
        .iter()
        .any(|w| w.starts_with("Windows' page file"));
    out.push(json!(["Memory", hw::gib(c.hw.memory.total_bytes),
        if small_page_file { "A larger page file is advised (Tools > This PC)" } else { "Enough for the full stream budget" },
        !small_page_file]));
    if let Some(m) = c.hw.monitor {
        out.push(json!(["Screen", format!("{}x{} · {} Hz", m.width, m.height, m.refresh_hz),
            if m.width >= 3200 { "Balanced upscaling for 4K" } else { "Upscaling quality by the card's memory" }, true]));
    }
    let console = c.d.plan.decisions.console.name();
    out.push(json!(["Console", if c.user.console == ConsoleChoice::Auto { "Auto".to_owned() } else { console.to_owned() },
        format!("The game runs as a {console}"), true]));
    out
}

pub fn view(c: &mut Core) -> Value {
    let blockers = c.blockers();
    let running = c.running();
    let first = !c.cache_filled();
    let info = c.game_info();
    let now = crate::state::now();
    let game_line = match (&c.d.facts.paths.game_exe, &info.name) {
        (Some(exe), name) if exe.is_file() => {
            let folder = exe.parent().map(|p| p.display().to_string()).unwrap_or_default();
            Some(match name {
                Some(n) => format!("{n} · {folder}"),
                None => format!("Game found in {folder}"),
            })
        }
        _ => None,
    };
    let warnings: Vec<Value> = crate::recommend::pc_warnings(&c.hw)
        .into_iter()
        .map(|w| json!({"short": format!("{}.", w.split(". ").next().unwrap_or(&w)), "full": w}))
        .collect();
    let found = c.d.facts.paths.game_exe.as_ref().is_some_and(|p| p.is_file());
    let ready = blockers.is_empty();
    let detected = c.user.detected_at.is_some();
    let played_once = c.state.launches > 0;
    let desc1 = if ready {
        "Found: the launcher knows where your game is.".to_owned()
    } else if found {
        format!("The game is found, but: {}.", blockers.first().cloned().unwrap_or_default())
    } else {
        format!("Choose {} in your own copy of the game.", crate::settings::GAME_EXE)
    };
    let runs = c.runs().to_vec();
    let played = crate::runs::play_time(&runs);
    let last = runs.first().map(|r| {
        let (note, crash) = match r.end {
            crate::runs::End::Clean => ("clean exit", false),
            crate::runs::End::Crash(_) => ("crashed", true),
            crate::runs::End::Stopped => ("stopped", false),
            crate::runs::End::Unknown => ("", false),
        };
        json!({
            "value": if running { "Now".to_owned() } else { crate::runs::ago(r.started, now) },
            "note": if running { "" } else { note },
            "crash": crash && !running,
            "hover": r.end.text(),
        })
    });
    let rec = c.recommended_profile();
    let u = &c.user;
    let rec_console = (u.console != ConsoleChoice::Auto).then_some("Auto");
    let rec_cap = (u.frame_rate != 60).then_some("60 fps");
    let frame_rates: Vec<Value> = crate::settings::FRAME_RATES
        .iter()
        .map(|&r| json!({"v": r.to_string(), "label": match r { 0 => "Game menu (F10)".to_owned(), 60 => "60 fps (recommended)".to_owned(), n => format!("{n} fps") }}))
        .collect();
    let windows: Vec<Value> = DisplayChoice::ALL
        .iter()
        .map(|&d| json!({"v": display_word(d), "label": display_name(d)}))
        .collect();
    json!({
        "title": if running { "Game running" } else if !ready { "Almost ready" } else { "Ready to play" },
        "running": running,
        "game_line": game_line,
        "warnings": warnings,
        "setup_done": ready && detected && played_once,
        "steps": {
            "found": found, "ready": ready, "detected": detected, "played": played_once,
            "next": if !ready { 0 } else if !detected { 1 } else { 2 },
            "desc1": desc1,
        },
        "stats": {
            "played": if played == 0 { "Not yet".to_owned() } else { crate::runs::duration_text(played) },
            "last": last,
            "first_start": first,
        },
        "why": {
            "profile": rec.name(),
            "detected": u.detected_at.map_or("not detected yet".to_owned(), |t| format!("detected {}", crate::runs::ago(t, now))),
            "rows": why_rows(c),
            "explain": crate::recommend::explain(&c.hw),
        },
        "launch": {
            "console": console_word(c.user.console),
            "rec_console": rec_console,
            "frame_rate": c.user.frame_rate.to_string(),
            "frame_rates": frame_rates,
            "rec_cap": rec_cap,
            "window": display_word(c.user.display_mode),
            "windows": windows,
            "can_shortcut": ready,
        },
        "output": {
            "lines": c.game_log.len(),
            "exit": c.game_exit.map(|code| json!({"text": exit_text(code), "ok": code == Some(0)})),
        },
    })
}

pub fn console_word(c: ConsoleChoice) -> &'static str {
    match c {
        ConsoleChoice::Auto => "auto",
        ConsoleChoice::SeriesX => "series-x",
        ConsoleChoice::SeriesS => "series-s",
    }
}

pub fn display_word(d: DisplayChoice) -> &'static str {
    match d {
        DisplayChoice::Game => "game",
        DisplayChoice::Windowed => "windowed",
        DisplayChoice::Borderless => "borderless",
        DisplayChoice::Fullscreen => "fullscreen",
    }
}

pub fn display_name(d: DisplayChoice) -> &'static str {
    match d {
        DisplayChoice::Game => "Game menu (F10)",
        DisplayChoice::Windowed => "Windowed",
        DisplayChoice::Borderless => "Borderless",
        DisplayChoice::Fullscreen => "Fullscreen",
    }
}

#[tauri::command(async)]
pub fn play_view(app: State<App>, h: AppHandle) -> Value {
    with(&app, &h, view)
}

/// Step 1: the game's executable, picked in a file dialog.
#[tauri::command(async)]
pub fn pick_game_exe(app: State<App>, h: AppHandle) -> Value {
    let start = with(&app, &h, |c| c.d.facts.paths.game_exe.as_deref().and_then(|p| p.parent()).map(|p| p.to_path_buf()));
    let mut dlg = rfd::FileDialog::new()
        .set_title(format!("Choose your game's {}", crate::settings::GAME_EXE))
        .add_filter("The game", &["exe"]);
    if let Some(dir) = start {
        dlg = dlg.set_directory(dir);
    }
    let picked = dlg.pick_file();
    with(&app, &h, |c| {
        if let Some(p) = picked {
            c.user.game_exe = Some(p);
            c.persist();
        }
        view(c)
    })
}

/// "Detect settings" / "Set up again": reads this PC and applies the profile recommended for it.
#[tauri::command(async)]
pub fn detect_settings(app: State<App>, h: AppHandle) -> Value {
    with(&app, &h, |c| {
        c.detect_and_apply();
        view(c)
    })
}

/// The launch options: `console` (auto, series-x, series-s), `frame_rate` (a number, 0: the game
/// menu), `window` (game, windowed, borderless, fullscreen). The same fields as the egui
/// launcher's controls, so the same launcher.toml.
pub fn set_launch(c: &mut Core, what: &str, value: &str) -> Result<(), String> {
    match what {
        "console" => c.user.console = ConsoleChoice::parse(value).ok_or("unknown console")?,
        "frame_rate" => {
            let n: u32 = value.parse().map_err(|_| "not a number")?;
            if !crate::settings::FRAME_RATES.contains(&n) {
                return Err("not an offered frame rate".into());
            }
            c.user.frame_rate = n;
        }
        "window" => {
            c.user.display_mode = *DisplayChoice::ALL
                .iter()
                .find(|d| display_word(**d) == value)
                .ok_or("unknown window")?
        }
        _ => return Err(format!("unknown launch option {what}")),
    }
    Ok(())
}

#[tauri::command(async)]
pub fn set_launch_option(app: State<App>, h: AppHandle, what: String, value: String) -> Result<Value, String> {
    with(&app, &h, |c| {
        set_launch(c, &what, &value)?;
        c.persist();
        Ok(view(c))
    })
}

#[tauri::command(async)]
pub fn create_shortcut(app: State<App>, h: AppHandle) -> Value {
    with(&app, &h, |c| {
        c.create_desktop_shortcut();
        view(c)
    })
}

/// The running (or last) game's output.
#[tauri::command(async)]
pub fn game_output(app: State<App>, h: AppHandle) -> Vec<String> {
    with(&app, &h, |c| c.game_log.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_option_words_round_trip_to_the_same_settings() {
        for d in DisplayChoice::ALL {
            assert_eq!(
                DisplayChoice::ALL.iter().find(|x| display_word(**x) == display_word(d)),
                Some(&d)
            );
        }
        for c in [ConsoleChoice::Auto, ConsoleChoice::SeriesX, ConsoleChoice::SeriesS] {
            assert_eq!(ConsoleChoice::parse(console_word(c)), Some(c));
        }
    }
}
