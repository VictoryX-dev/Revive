//! Play (app/play.rs): the state at a glance, the first-run steps or "You're all set", three
//! figures from the run logs, why these settings, and the launch options.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use image::imageops::FilterType;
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
        // The hero banner: the game's name and folder, and whether its art is there (game_art reads it).
        "game": {
            "name": info.name,
            "folder": c.d.facts.paths.game_exe.as_ref().filter(|p| p.is_file()).and_then(|p| p.parent()).map(|p| p.display().to_string()),
            "splash": info.splash.is_some(),
            "logo": info.logo.is_some(),
            "key": format!("{:?}|{:?}", info.splash, info.logo),
        },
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


// ---------------------------------------------------------------------------------------------
// The game's own art: its splash picture and square icon, read at run time from the user's game
// folder (gameinfo.rs, MicrosoftGame.config). Nothing of it is in ReVIve: it is read, scaled
// and handed to the page as data URLs, kept in memory only.

/// A file and its modification time: the art is made again when either changes.
type Stamp = Option<(PathBuf, Option<SystemTime>)>;

/// The last art made, for (splash, logo).
static ART: Mutex<Option<((Stamp, Stamp), Value)>> = Mutex::new(None);

fn stamp(p: Option<&Path>) -> Stamp {
    p.map(|p| (p.to_path_buf(), std::fs::metadata(p).and_then(|m| m.modified()).ok()))
}

/// Base64 (standard alphabet, padded).
fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            out.push(if i <= chunk.len() { ABC[(n >> shift) as usize & 63] as char } else { '=' });
        }
    }
    out
}

fn jpeg_url(img: &image::DynamicImage, quality: u8) -> Option<String> {
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
        .encode_image(&img.to_rgb8())
        .ok()?;
    Some(format!("data:image/jpeg;base64,{}", base64(&out)))
}

/// The splash for the banner (at most 1600 px wide, JPEG) and, from the same picture, the page's
/// backdrop: 480 px wide, blurred and darkened beforehand, so the page needs no live blur.
fn splash_urls(p: &Path) -> Option<(String, String)> {
    let img = image::open(p).ok()?;
    let banner = if img.width() > 1600 { img.resize(1600, u32::MAX, FilterType::Triangle) } else { img.clone() };
    let small = img.resize(480, u32::MAX, FilterType::Triangle).blur(14.0).brighten(-38);
    Some((jpeg_url(&banner, 85)?, jpeg_url(&small, 80)?))
}

/// The square icon, at most 128 px, PNG (it may be transparent).
fn logo_url(p: &Path) -> Option<String> {
    let img = image::open(p).ok()?;
    let img = if img.width() > 128 || img.height() > 128 { img.resize(128, 128, FilterType::Lanczos3) } else { img };
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(format!("data:image/png;base64,{}", base64(&out.into_inner())))
}

/// The art of the game picked: `splash` (the banner), `backdrop` (the page's blurred copy) and
/// `logo`, each a data URL or null (no game, no such file, or a file that does not decode).
/// Made on a worker thread (an async command), kept for as long as the files do not change.
#[tauri::command(async)]
pub fn game_art(app: State<App>, h: AppHandle) -> Value {
    let info = with(&app, &h, |c| c.game_info());
    let key = (stamp(info.splash.as_deref()), stamp(info.logo.as_deref()));
    if let Ok(art) = ART.lock()
        && let Some((k, v)) = art.as_ref()
        && *k == key
    {
        return v.clone();
    }
    let splash = info.splash.as_deref().and_then(splash_urls);
    let v = json!({
        "splash": splash.as_ref().map(|s| s.0.clone()),
        "backdrop": splash.map(|s| s.1),
        "logo": info.logo.as_deref().and_then(logo_url),
    });
    if let Ok(mut art) = ART.lock() {
        *art = Some((key, v.clone()));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_is_the_standard_padded_alphabet() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(&[0xFB, 0xFF]), "+/8=");
    }

    #[test]
    fn art_is_scaled_down_and_missing_art_is_none() {
        let dir = std::env::temp_dir().join(format!("revive-art-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let splash = dir.join("splash.png");
        image::RgbaImage::from_fn(2000, 1000, |x, y| image::Rgba([(x % 256) as u8, (y % 256) as u8, 90, 255]))
            .save(&splash)
            .unwrap();
        let logo = dir.join("logo.png");
        image::RgbaImage::from_pixel(480, 480, image::Rgba([200, 40, 60, 128])).save(&logo).unwrap();
        let (banner, backdrop) = splash_urls(&splash).unwrap();
        assert!(banner.starts_with("data:image/jpeg;base64,") && backdrop.starts_with("data:image/jpeg;base64,"));
        assert!(backdrop.len() < banner.len(), "the backdrop is the small copy");
        assert!(logo_url(&logo).unwrap().starts_with("data:image/png;base64,"));
        assert!(splash_urls(&dir.join("missing.png")).is_none());
        assert!(logo_url(&dir.join("missing.png")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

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
