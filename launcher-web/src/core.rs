//! The launcher's state behind the web page: what `launcher/src/app.rs`'s `LauncherApp` keeps,
//! without its drawing. Every change goes through the same modules (session, gamepage, settings,
//! saves, ...) and the same steps as the egui launcher, so a choice writes the same files, the
//! same `launcher.toml`, the same environment and command line.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};

use crate::gamedata::{CacheStats, CopyItem, CopyJob};
use crate::hw::{self, HardwareInfo};
use crate::process::{Event, Running, Wake};
use crate::session::{self, Derived, HashCache};
use crate::settings::{self, ConsoleChoice, UserSettings};
#[cfg(all(test, windows))]
use crate::settings::BudgetChoice;
use crate::state::State;

/// A message for the page's toasts: its text and kind (`ok`, `info`, `warn`, `attn`, `err`).
#[derive(Clone, Debug, serde::Serialize)]
pub struct Toast {
    pub text: String,
    pub kind: &'static str,
}

/// A list read from disk and when (read again after a few seconds).
pub struct Listed<T> {
    pub items: T,
    pub at: Option<Instant>,
}

impl<T: Default> Default for Listed<T> {
    fn default() -> Self {
        Listed {
            items: T::default(),
            at: None,
        }
    }
}

impl<T> Listed<T> {
    pub fn stale(&self, secs: f32) -> bool {
        self.at.is_none_or(|t| t.elapsed().as_secs_f32() > secs)
    }

    pub fn set(&mut self, items: T) {
        self.items = items;
        self.at = Some(Instant::now());
    }
}

/// The two profiles of the Settings page (as `app/play.rs`'s `Profile`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Profile {
    Quality,
    Performance,
}

impl Profile {
    pub fn name(self) -> &'static str {
        match self {
            Profile::Quality => "Quality",
            Profile::Performance => "Performance",
        }
    }

    pub fn parse(s: &str) -> Option<Profile> {
        match s {
            "Quality" | "quality" => Some(Profile::Quality),
            "Performance" | "performance" => Some(Profile::Performance),
            _ => None,
        }
    }
}

/// The editor text kept in the settings, unless the variables were changed elsewhere.
fn sync_extra_text(user: &mut UserSettings) {
    if crate::extra::active(&user.extra_env_text) != user.extra_env {
        user.extra_env_text = crate::extra::from_map(&user.extra_env);
    }
}

pub const SETTINGS_PROVENANCE_PREFIX: &str = "; Project ReVIve settings (schema =";
pub const SETTINGS_PROVENANCE_STAMP: &str = "; Project ReVIve settings (schema = 1)";
pub const SETTINGS_BACKUP_NAME: &str = "settings.before-revive.bak";
pub const COPIED_SETTINGS_CLEANED_TOAST: &str =
    "Cleaned copied settings.ini for your GPU — your saves were kept and incompatible foreign overrides were reset to console parity (backup: settings.before-revive.bak).";
const KNOWN_LAYER_KEYS: &[&str] = &["pipeline_cache_dir", "keep_graphics_pipelines", "revive_vendor"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsGuardOutcome {
    Unchanged,
    Seeded,
    CleanedCopied,
    AdaptedVendor,
}

pub fn vendor_tag(vendor_id: u32) -> Option<&'static str> {
    match vendor_id {
        hw::VENDOR_NVIDIA => Some("nvidia"),
        hw::VENDOR_AMD => Some("amd"),
        hw::VENDOR_INTEL => Some("intel"),
        _ => None,
    }
}

fn intel_fg_choice() -> &'static str {
    crate::gamepage::setting("frame_generator")
        .and_then(|s| {
            ["xefg", "xess"]
                .into_iter()
                .find(|cand| crate::gamesettings::parse_value(s, cand).is_some())
        })
        .unwrap_or("xefg")
}

fn decode_ini_bytes(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8_lossy(body).trim_start_matches('\u{FEFF}').to_owned()
}

fn ini_entry(line: &str) -> Option<(&str, &str)> {
    let t = line.trim();
    if t.is_empty() || t.starts_with([';', '#', '[']) {
        return None;
    }
    let (key, value) = t.split_once('=')?;
    let value = value.split([';', '#']).next().unwrap_or("");
    Some((key.trim(), value.trim()))
}

pub fn has_provenance_stamp(text: &str) -> bool {
    text.trim_start_matches('\u{FEFF}')
        .lines()
        .any(|l| l.trim().starts_with(SETTINGS_PROVENANCE_PREFIX))
}

fn with_provenance_stamp(text: &str) -> String {
    let trimmed = text.trim_start_matches('\u{FEFF}');
    let mut out = if has_provenance_stamp(trimmed) {
        trimmed.to_owned()
    } else {
        format!("{SETTINGS_PROVENANCE_STAMP}\n{trimmed}")
    };
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn atomic_write_settings(path: &Path, content: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("settings.ini");
    let tmp = path.with_file_name(format!(".{file_name}.{}-{nanos}.tmp", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create_new(&tmp)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

pub fn build_seeded_settings_ini(hw: &HardwareInfo, d: &Derived) -> crate::gamesettings::Ini {
    use crate::gamesettings::{Ini, default_text};
    let mut ini = Ini::parse(&format!("{SETTINGS_PROVENANCE_STAMP}\n{}", default_text()));
    let vendor_id = hw.gpu().map_or(0, |g| g.vendor_id);
    let vram_gib = hw.gpu().map_or(0.0, |g| g.dedicated_vram as f64 / (1u64 << 30) as f64);
    let four_k = hw.monitor.as_ref().is_some_and(|m| m.width >= 3200);
    let series_s = d.plan.decisions.console == crate::profile::Console::SeriesS;

    let upscaler = match vendor_id {
        hw::VENDOR_NVIDIA => if d.facts.dlss { "dlss" } else { "fsr" },
        hw::VENDOR_AMD => "fsr",
        hw::VENDOR_INTEL => if d.facts.xess { "xess" } else { "fsr" },
        _ => "fsr",
    };
    let upscaler_mode = if four_k || (vram_gib > 0.0 && vram_gib <= 8.5) {
        "balanced"
    } else {
        "quality"
    };
    ini.set("upscaler", upscaler, Some("picture"));
    ini.set("upscaler_mode", upscaler_mode, Some("picture"));
    ini.set("frame_generation", "off", Some("picture"));
    ini.set("ray_reconstruction", "off", Some("picture"));
    ini.set("ray_regeneration", "off", Some("picture"));
    if vendor_id == hw::VENDOR_NVIDIA {
        ini.set("reflex", "on", Some("picture"));
    } else if vendor_id == hw::VENDOR_AMD {
        ini.set("antilag2", "off", Some("picture"));
    }
    ini.set(
        "global_illumination_quality",
        if series_s { "medium" } else { "default" },
        Some("untested"),
    );
    if let Some(tag) = vendor_tag(vendor_id) {
        ini.set("revive_vendor", tag, Some("layer"));
    }
    ini
}

fn has_vendor_or_sdk_conflict(
    ini: &crate::gamesettings::Ini,
    vendor_id: u32,
    facts: &crate::profile::Facts,
) -> bool {
    let get = |k: &str| ini.get(k).unwrap_or("default").trim().to_ascii_lowercase();
    let up = get("upscaler");
    let fg_gen = get("frame_generator");
    let rr = get("ray_reconstruction");
    let rregen = get("ray_regeneration");
    let reflex = get("reflex");
    let antilag2 = get("antilag2");
    let cvv = get("nvapi_cvv");

    match vendor_id {
        hw::VENDOR_AMD => {
            up == "dlss"
                || fg_gen == "dlss"
                || rr == "on"
                || matches!(reflex.as_str(), "on" | "boost")
                || cvv == "on"
                || (up == "xess" && !facts.xess && facts.fsr_upscaler)
                || (matches!(fg_gen.as_str(), "xefg" | "xess") && !facts.xess_fg)
        }
        hw::VENDOR_INTEL => {
            up == "dlss"
                || fg_gen == "dlss"
                || rr == "on"
                || rregen == "on"
                || antilag2 == "on"
                || matches!(reflex.as_str(), "on" | "boost")
                || cvv == "on"
                || (up == "xess" && !facts.xess && facts.fsr_upscaler)
                || (matches!(fg_gen.as_str(), "xefg" | "xess") && !facts.xess_fg)
        }
        hw::VENDOR_NVIDIA => {
            antilag2 == "on"
                || rregen == "on"
                || (up == "dlss" && !facts.dlss && (facts.fsr_upscaler || facts.xess))
                || (fg_gen == "dlss" && !facts.dlss && facts.fsr_upscaler)
                || (rr == "on" && !facts.dlss)
                || (up == "xess" && !facts.xess && (facts.dlss || facts.fsr_upscaler))
                || (matches!(fg_gen.as_str(), "xefg" | "xess") && !facts.xess_fg)
        }
        _ => false,
    }
}

fn adapt_vendor_keys(
    ini: &mut crate::gamesettings::Ini,
    vendor_id: u32,
    facts: &crate::profile::Facts,
    switching_vendor: bool,
) {
    let get = |ini: &crate::gamesettings::Ini, k: &str| {
        ini.get(k).unwrap_or("default").trim().to_ascii_lowercase()
    };
    let up = get(ini, "upscaler");
    let fg_gen = get(ini, "frame_generator");
    let rr = get(ini, "ray_reconstruction");
    let rregen = get(ini, "ray_regeneration");
    let reflex = get(ini, "reflex");
    let antilag2 = get(ini, "antilag2");
    let cvv = get(ini, "nvapi_cvv");

    match vendor_id {
        hw::VENDOR_NVIDIA => {
            if antilag2 == "on" {
                ini.set("antilag2", "off", Some("picture"));
            }
            if rregen == "on" {
                ini.set("ray_regeneration", "off", Some("picture"));
            }
            if switching_vendor {
                if facts.dlss && matches!(up.as_str(), "default" | "fsr" | "xess" | "dlss") {
                    ini.set("upscaler", "dlss", Some("picture"));
                } else if !facts.dlss && up == "dlss" {
                    let fallback = if facts.fsr_upscaler || !facts.xess { "fsr" } else { "xess" };
                    ini.set("upscaler", fallback, Some("picture"));
                } else if up == "xess" && !facts.xess {
                    ini.set("upscaler", if facts.dlss { "dlss" } else { "fsr" }, Some("picture"));
                }
                if facts.dlss && matches!(fg_gen.as_str(), "fsr" | "xefg" | "xess") {
                    ini.set("frame_generator", "dlss", Some("picture"));
                } else if !facts.dlss && fg_gen == "dlss" {
                    ini.set("frame_generator", "fsr", Some("picture"));
                } else if matches!(fg_gen.as_str(), "xefg" | "xess") && !facts.xess_fg {
                    ini.set("frame_generator", if facts.dlss { "dlss" } else { "fsr" }, Some("picture"));
                }
                if matches!(reflex.as_str(), "default" | "off") {
                    ini.set("reflex", "on", Some("picture"));
                }
            } else {
                if up == "dlss" && !facts.dlss && (facts.fsr_upscaler || facts.xess) {
                    ini.set("upscaler", if facts.fsr_upscaler { "fsr" } else { "xess" }, Some("picture"));
                } else if up == "xess" && !facts.xess && (facts.dlss || facts.fsr_upscaler) {
                    ini.set("upscaler", if facts.dlss { "dlss" } else { "fsr" }, Some("picture"));
                }
                if fg_gen == "dlss" && !facts.dlss && facts.fsr_upscaler {
                    ini.set("frame_generator", "fsr", Some("picture"));
                } else if matches!(fg_gen.as_str(), "xefg" | "xess") && !facts.xess_fg {
                    ini.set("frame_generator", if facts.dlss { "dlss" } else { "fsr" }, Some("picture"));
                }
            }
            if !facts.dlss && rr == "on" {
                ini.set("ray_reconstruction", "off", Some("picture"));
            }
        }
        hw::VENDOR_AMD => {
            if up == "dlss"
                || (switching_vendor && matches!(up.as_str(), "default" | "dlss" | "xess"))
                || (up == "xess" && !facts.xess && facts.fsr_upscaler)
            {
                ini.set("upscaler", "fsr", Some("picture"));
            }
            if fg_gen == "dlss"
                || (switching_vendor && matches!(fg_gen.as_str(), "dlss" | "xefg" | "xess"))
                || (matches!(fg_gen.as_str(), "xefg" | "xess") && !facts.xess_fg)
            {
                ini.set("frame_generator", "fsr", Some("picture"));
            }
            if rr == "on" {
                ini.set("ray_reconstruction", "off", Some("picture"));
            }
            if matches!(reflex.as_str(), "on" | "boost") {
                ini.set("reflex", "off", Some("picture"));
            }
            if cvv == "on" {
                ini.set("nvapi_cvv", "off", Some("picture"));
            }
            if switching_vendor && antilag2 != "off" {
                ini.set("antilag2", "off", Some("picture"));
            }
        }
        hw::VENDOR_INTEL => {
            let preferred_up = if facts.xess { "xess" } else { "fsr" };
            if up == "dlss"
                || (switching_vendor && matches!(up.as_str(), "default" | "dlss" | "fsr"))
                || (up == "xess" && !facts.xess && facts.fsr_upscaler)
            {
                ini.set("upscaler", preferred_up, Some("picture"));
            }
            let preferred_fg = if facts.xess_fg { intel_fg_choice() } else { "fsr" };
            if fg_gen == "dlss"
                || (switching_vendor && matches!(fg_gen.as_str(), "dlss" | "fsr"))
                || (matches!(fg_gen.as_str(), "xefg" | "xess") && !facts.xess_fg)
            {
                ini.set("frame_generator", preferred_fg, Some("picture"));
            }
            if rr == "on" {
                ini.set("ray_reconstruction", "off", Some("picture"));
            }
            if rregen == "on" {
                ini.set("ray_regeneration", "off", Some("picture"));
            }
            if antilag2 == "on" {
                ini.set("antilag2", "off", Some("picture"));
            }
            if matches!(reflex.as_str(), "on" | "boost") {
                ini.set("reflex", "off", Some("picture"));
            }
            if cvv == "on" {
                ini.set("nvapi_cvv", "off", Some("picture"));
            }
        }
        _ => {}
    }

    // Keep frame_generation consistent if upscaler ended up off/default.
    let final_up = get(ini, "upscaler");
    let final_fg = get(ini, "frame_generation");
    if matches!(final_up.as_str(), "off" | "default") && !matches!(final_fg.as_str(), "off" | "default") {
        ini.set("frame_generation", "off", Some("picture"));
    }
}

pub fn reconcile_game_settings_in(
    hw: &HardwareInfo,
    d: &Derived,
    data_dir: &Path,
) -> std::io::Result<SettingsGuardOutcome> {
    use crate::gamesettings::{Ini, Page, SETTINGS, default_text, parse_value, section, settings_path};

    let path = settings_path(data_dir);
    let exists = path.try_exists()?;
    let vendor_id = hw.gpu().map_or(0, |g| g.vendor_id);
    let current_vendor = vendor_tag(vendor_id);
    let series_s = d.plan.decisions.console == crate::profile::Console::SeriesS;

    if !exists {
        let seeded = build_seeded_settings_ini(hw, d);
        atomic_write_settings(&path, &with_provenance_stamp(&seeded.text()))?;
        return Ok(SettingsGuardOutcome::Seeded);
    }

    let raw_bytes = std::fs::read(&path)?;
    let raw_text = decode_ini_bytes(&raw_bytes);

    if !has_provenance_stamp(&raw_text) {
        let mut has_unknown_keys = false;
        let mut has_untested_overrides = false;
        let mut has_invalid_values = false;
        let mut valid_picture: std::collections::BTreeMap<&'static str, &'static str> =
            std::collections::BTreeMap::new();
        let mut valid_layer: std::collections::BTreeMap<&'static str, String> =
            std::collections::BTreeMap::new();

        for line in raw_text.lines() {
            let t = line.trim();
            if t.is_empty() || t.starts_with([';', '#']) || (t.starts_with('[') && t.ends_with(']')) {
                continue;
            }
            let Some((raw_k, raw_v)) = ini_entry(line) else {
                has_unknown_keys = true;
                continue;
            };
            let mapped_k = crate::game_settings_table::renamed_key(raw_k).unwrap_or(raw_k);
            if let Some(s) = SETTINGS.iter().find(|s| s.key == mapped_k) {
                match parse_value(s, raw_v) {
                    None => {
                        has_invalid_values = true;
                        if s.page == Page::Picture {
                            valid_picture.insert(s.key, "default");
                        }
                    }
                    Some(None) => {
                        if s.page == Page::Picture {
                            valid_picture.insert(s.key, "default");
                        }
                    }
                    Some(Some(idx)) => {
                        let canonical = s.choices[idx].text;
                        if s.page == Page::Picture {
                            valid_picture.insert(s.key, canonical);
                        } else if !(s.key == "global_illumination_quality"
                            && series_s
                            && canonical.eq_ignore_ascii_case("medium"))
                        {
                            has_untested_overrides = true;
                        }
                    }
                }
            } else if let Some(&lk) = KNOWN_LAYER_KEYS.iter().find(|&&lk| lk == raw_k) {
                if lk == "keep_graphics_pipelines"
                    && !matches!(
                        raw_v.to_ascii_lowercase().as_str(),
                        "default" | "off" | "on" | "0" | "1" | "true" | "false" | "yes" | "no"
                    )
                {
                    has_invalid_values = true;
                } else if lk != "revive_vendor" {
                    valid_layer.insert(lk, raw_v.to_owned());
                }
            } else {
                has_unknown_keys = true;
            }
        }

        let parsed = Ini::parse(&raw_text);
        let unstamped_rr_on = parsed
            .get("ray_reconstruction")
            .is_some_and(|v| v.eq_ignore_ascii_case("on") || v == "1");
        let unstamped_rregen_on = parsed
            .get("ray_regeneration")
            .is_some_and(|v| v.eq_ignore_ascii_case("on") || v == "1");
        let vendor_conflict = has_vendor_or_sdk_conflict(&parsed, vendor_id, &d.facts);

        if has_unknown_keys
            || has_untested_overrides
            || has_invalid_values
            || unstamped_rr_on
            || unstamped_rregen_on
            || vendor_conflict
        {
            let bak = path.with_file_name(SETTINGS_BACKUP_NAME);
            if !bak.exists() {
                let _ = std::fs::copy(&path, &bak);
            }
            let mut clean = Ini::parse(&format!("{SETTINGS_PROVENANCE_STAMP}\n{}", default_text()));
            for (k, v) in valid_picture {
                clean.set(k, v, Some(section(Page::Picture)));
            }
            if series_s {
                clean.set("global_illumination_quality", "medium", Some(section(Page::Untested)));
            }
            if unstamped_rr_on || clean.get("ray_reconstruction") == Some("on") {
                clean.set("ray_reconstruction", "off", Some(section(Page::Picture)));
            }
            if unstamped_rregen_on || clean.get("ray_regeneration") == Some("on") {
                clean.set("ray_regeneration", "off", Some(section(Page::Picture)));
            }
            for (lk, lv) in valid_layer {
                clean.set(lk, &lv, Some("layer"));
            }
            adapt_vendor_keys(&mut clean, vendor_id, &d.facts, true);
            if let Some(tag) = current_vendor {
                clean.set("revive_vendor", tag, Some("layer"));
            }
            atomic_write_settings(&path, &with_provenance_stamp(&clean.text()))?;
            return Ok(SettingsGuardOutcome::CleanedCopied);
        }

        // Clean unstamped ReVIve settings.ini: stamp provenance + vendor quietly.
        let mut stamped = parsed;
        if let Some(tag) = current_vendor {
            stamped.set("revive_vendor", tag, Some("layer"));
        }
        atomic_write_settings(&path, &with_provenance_stamp(&stamped.text()))?;
        return Ok(SettingsGuardOutcome::Unchanged);
    }

    let mut ini = Ini::parse(&raw_text);
    let stamped_vendor = ini.get("revive_vendor").map(|v| v.trim().to_ascii_lowercase());
    let vendor_changed = current_vendor.is_some() && stamped_vendor.as_deref() != current_vendor;
    let conflict = has_vendor_or_sdk_conflict(&ini, vendor_id, &d.facts);
    if vendor_changed || conflict {
        adapt_vendor_keys(&mut ini, vendor_id, &d.facts, vendor_changed);
        if let Some(tag) = current_vendor {
            ini.set("revive_vendor", tag, Some("layer"));
        }
        atomic_write_settings(&path, &with_provenance_stamp(&ini.text()))?;
        return Ok(SettingsGuardOutcome::AdaptedVendor);
    }

    Ok(SettingsGuardOutcome::Unchanged)
}

fn has_non_seeded_settings(hw: &HardwareInfo, d: &Derived, data: &Path) -> bool {
    let path = crate::gamesettings::settings_path(data);
    match path.try_exists() {
        Ok(false) => false,
        Err(_) => true,
        Ok(true) => {
            let Ok(bytes) = std::fs::read(&path) else {
                return true;
            };
            let text = decode_ini_bytes(&bytes);
            if !has_provenance_stamp(&text) {
                return true;
            }
            let current = crate::gamesettings::Ini::parse(&text);
            let seeded = build_seeded_settings_ini(hw, d);
            for s in crate::gamesettings::SETTINGS.iter() {
                let a = crate::gamesettings::parse_value(s, current.get(s.key).unwrap_or("default"));
                let b = crate::gamesettings::parse_value(s, seeded.get(s.key).unwrap_or("default"));
                if a != b {
                    return true;
                }
            }
            false
        }
    }
}

/// Shared by the GUI, desktop shortcuts and headless launches. An unreadable
/// settings path must never be treated as an empty installation.
pub fn first_tune(hw: &HardwareInfo, user: &UserSettings, state: &State, d: &Derived) -> Option<crate::recommend::AutoTune> {
    let data = &d.facts.paths.data_dir;
    if state.launches != 0 || user.detected_at.is_some() || user.skip_first_tune
        || !user.extra_env.is_empty() || user.log_level.is_some() || hw.gpu().is_none()
        || crate::bundle::Choices::of(user) != crate::bundle::Choices::of(&UserSettings::default())
        || has_non_seeded_settings(hw, d, data)
        || crate::gamesettings::menu_path(data).try_exists().unwrap_or(true)
        || std::fs::read_dir(crate::state::logs_dir()).is_ok_and(|files| files.flatten().any(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("run-") && name.ends_with(".log")
        }))
    {
        return None;
    }
    Some(crate::recommend::auto_tune(hw, &d.facts))
}

/// Write only the proposed graphics options. Unrelated unsaved settings on
/// the page are not part of this operation.
pub fn save_tune(user: &mut UserSettings, data: &Path, console: ConsoleChoice, fps: u32,
    options: &[(&str, &str)]) -> Result<crate::gamepage::GamePage, String> {
    let mut next = crate::gamepage::GamePage::default();
    next.refresh(data);
    for &(k, v) in options {
        next.propose(data, k, v);
    }
    next.save(data)?;
    let path = crate::gamesettings::settings_path(data);
    if let Ok(bytes) = std::fs::read(&path) {
        let text = decode_ini_bytes(&bytes);
        if !has_provenance_stamp(&text) {
            let _ = atomic_write_settings(&path, &with_provenance_stamp(&text));
            next = crate::gamepage::GamePage::default();
            next.refresh(data);
        }
    }
    user.console = console;
    user.frame_rate = fps;
    user.detected_at = Some(crate::state::now());
    Ok(next)
}

fn same_win_path(a: &Path, b: &Path) -> bool {
    fn norm(p: &Path) -> String {
        let s = p.to_string_lossy().replace('/', "\\");
        s.trim_end_matches('\\').to_ascii_lowercase()
    }
    norm(a) == norm(b)
}

pub fn is_legacy_shared_victoryx_cache_in(path: &Path, local_appdata: &Path) -> bool {
    let vx = local_appdata.join("VictoryX");
    same_win_path(path, &vx.join("game").join("cache")) || same_win_path(path, &vx.join("cache"))
}

#[allow(dead_code)]
pub fn is_legacy_shared_victoryx_cache(path: &Path) -> bool {
    is_legacy_shared_victoryx_cache_in(path, &settings::local_appdata())
}

pub fn is_legacy_shared_victoryx_data_in(path: &Path, local_appdata: &Path) -> bool {
    let vx = local_appdata.join("VictoryX");
    same_win_path(path, &vx.join("game").join("data")) || same_win_path(path, &vx.join("data"))
}

#[allow(dead_code)]
pub fn is_legacy_shared_victoryx_data(path: &Path) -> bool {
    is_legacy_shared_victoryx_data_in(path, &settings::local_appdata())
}

/// Isolated default `REVIVE_CACHE_DIR` for ReVIve (`%LOCALAPPDATA%\ReVIve\cache`).
/// Migrates an earlier `%LOCALAPPDATA%\VictoryX\game\revive-cache` folder once when
/// `%LOCALAPPDATA%\ReVIve\cache` does not exist yet, while NEVER touching the shared
/// `%LOCALAPPDATA%\VictoryX\game\cache` folder used by other forks.
pub fn default_cache_dir_in(local_appdata: &Path) -> PathBuf {
    let target = local_appdata.join("ReVIve").join("cache");
    if !target.exists() {
        let legacy_revive_cache = local_appdata.join("VictoryX").join("game").join("revive-cache");
        if legacy_revive_cache.is_dir() {
            let _ = std::fs::create_dir_all(local_appdata.join("ReVIve"));
            let _ = std::fs::rename(&legacy_revive_cache, &target);
        }
    }
    target
}

pub fn default_cache_dir() -> PathBuf {
    default_cache_dir_in(&settings::local_appdata())
}

/// Isolated default `REVIVE_DATA_DIR` for ReVIve (`%LOCALAPPDATA%\ReVIve\data`).
pub fn default_data_dir_in(local_appdata: &Path) -> PathBuf {
    local_appdata.join("ReVIve").join("data")
}

pub fn default_data_dir() -> PathBuf {
    default_data_dir_in(&settings::local_appdata())
}

pub fn effective_user_with_isolated_paths(user: &UserSettings, local_appdata: &Path) -> UserSettings {
    let mut effective = user.clone();
    if effective.game_cache_dir.as_ref().is_none_or(|p| p.as_os_str().is_empty()) {
        effective.game_cache_dir = Some(default_cache_dir_in(local_appdata));
    }
    if effective.game_data_dir.as_ref().is_none_or(|p| p.as_os_str().is_empty()) {
        effective.game_data_dir = Some(default_data_dir_in(local_appdata));
    }
    effective
}

pub fn effective_user_with_isolated_cache(user: &UserSettings, local_appdata: &Path) -> UserSettings {
    effective_user_with_isolated_paths(user, local_appdata)
}

/// Derives `Facts` and `LaunchPlan` with ReVIve's isolated default cache and data directories when
/// `user.game_cache_dir` / `user.game_data_dir` are unset, without mutating `user` (so `launcher.toml` stays on `auto`).
pub fn derive(hw: &HardwareInfo, user: &UserSettings, state: &mut State, hashes: &mut HashCache) -> Derived {
    let effective = effective_user_with_isolated_paths(user, &settings::local_appdata());
    session::derive(hw, &effective, state, hashes)
}

/// Inputs to a prepared launch. Only the small settings files are hashed.
/// The runtime may write compiled blobs, but the two catalogue inputs stay fixed.
#[derive(PartialEq)]
#[cfg_attr(test, derive(Default))]
pub struct PlayContext {
    user: String,
    args: Vec<String>,
    env: std::collections::BTreeMap<String, String>,
    workdir: Option<PathBuf>,
    runtime_hash: Option<String>,
    inputs: Vec<(PathBuf, u64, SystemTime)>,
    settings: Vec<(PathBuf, Option<String>)>,
}

fn settings_stamp(path: PathBuf) -> Result<(PathBuf, Option<String>), String> {
    let unreadable = || format!("Could not verify {}.", path.display());
    let hash = if path.try_exists().map_err(|_| unreadable())? {
        Some(crate::state::file_hash(&path).ok_or_else(unreadable)?)
    } else {
        None
    };
    Ok((path, hash))
}

pub struct Core {
    pub hw: HardwareInfo,
    pub user: UserSettings,
    /// `launcher.toml` as last written: a change is saved when the settings differ from it.
    saved: String,
    pub state: State,
    hashes: HashCache,
    pub d: Derived,
    pub wake: Wake,
    pub preparation: crate::preparation::Preparation,
    pub preparation_stats_pending: bool,
    // Output wakes are frequent in play. Avoid opening the INI and both
    // catalogue files for every line of the game log.
    catalogue_in_play: std::cell::Cell<Option<(Instant, bool)>>,
    pub game: Option<Running>,
    pub game_log: Vec<String>,
    pub game_log_file: Option<PathBuf>,
    pub game_exit: Option<Option<i32>>,
    pub closing: Option<Instant>,
    pub toasts: Vec<Toast>,
    pub runtimes: Vec<PathBuf>,
    pub cleared_extra: Option<String>,
    pub install_folder: Option<PathBuf>,
    pub copy: Option<CopyJob>,
    pub game_page: crate::gamepage::GamePage,
    pub import_offer: bool,
    pub import_started: bool,
    pub game_info: Option<(PathBuf, crate::gameinfo::GameInfo)>,
    pub updater: crate::update::Updater,
    pub sdk_installer: crate::sdk_install::SdkInstaller,
    pub runs: Listed<Vec<crate::runs::Run>>,
    pub mods: Listed<Vec<crate::mods::ModFile>>,
    pub saves: Listed<(Vec<crate::saves::Entry>, Vec<crate::saves::Backup>)>,
    pub cache_stats: Arc<Mutex<Option<(CacheStats, Instant)>>>,
    pub cache_counting: Arc<AtomicBool>,
    /// The walkthrough opens at the start until it was seen once.
    pub guide_at_start: bool,
}

impl Core {
    pub fn new(wake: Wake) -> Self {
        let hw = hw::detect();
        let mut user = UserSettings::load();
        sync_extra_text(&mut user);
        let mut state = State::load();
        let mut hashes = HashCache::default();
        let d = derive(&hw, &user, &mut state, &mut hashes);
        let updater = crate::update::Updater::default();
        let shot = crate::window::shot_mode();
        // The newest release on GitHub, asked once at the start (not for a screenshot).
        if !shot {
            updater.check(wake.clone());
            std::thread::spawn(|| {
                crate::shortcut::migrate_old_shortcuts();
                crate::shortcut::refresh_old_exe();
            });
        }
        let import_offer = !shot && !user.import_offer_answered && !crate::gamedata::has_saves(&d.facts.paths.data_dir);
        let mut game_page = crate::gamepage::GamePage::default();
        game_page.vendor = hw.gpu().map_or(0, |g| g.vendor_id);
        game_page.device = hw.gpu().map_or(0, |g| g.device_id);
        crate::gamedata::remove_set_aside(&d.facts.paths.cache_dir);
        let mut core = Core {
            saved: toml::to_string(&user).unwrap_or_default(),
            guide_at_start: !shot && !user.walkthrough_seen,
            hw,
            user,
            state,
            hashes,
            d,
            wake,
            preparation: Default::default(),
            preparation_stats_pending: false,
            catalogue_in_play: Default::default(),
            game: None,
            game_log: Vec::new(),
            game_log_file: None,
            game_exit: None,
            closing: None,
            toasts: Vec::new(),
            runtimes: settings::discover_runtimes(),
            cleared_extra: None,
            install_folder: None,
            copy: None,
            game_page,
            import_offer,
            import_started: false,
            game_info: None,
            updater,
            sdk_installer: Default::default(),
            runs: Listed::default(),
            mods: Listed::default(),
            saves: Listed::default(),
            cache_stats: Arc::default(),
            cache_counting: Arc::default(),
        };
        if !shot {
            core.reconcile_game_settings();
        }
        core
    }

    pub fn reload_game_page(&mut self) {
        let data = self.data_dir();
        let vendor = self.hw.gpu().map_or(self.game_page.vendor, |g| g.vendor_id);
        let device = self.hw.gpu().map_or(self.game_page.device, |g| g.device_id);
        let all_cards = self.game_page.all_cards;
        let shot_open = self.game_page.shot_open;
        let pending = std::mem::take(&mut self.game_page.pending);
        let pending_start = std::mem::take(&mut self.game_page.pending_start);
        let mut next = crate::gamepage::GamePage::default();
        next.vendor = vendor;
        next.device = device;
        next.all_cards = all_cards;
        next.shot_open = shot_open;
        next.refresh(&data);
        for (k, v) in pending {
            next.set_pending(k, &v);
        }
        next.pending_start = pending_start;
        self.game_page = next;
    }

    pub fn reconcile_game_settings(&mut self) -> SettingsGuardOutcome {
        let data = self.runtime_data_dir();
        match reconcile_game_settings_in(&self.hw, &self.d, &data) {
            Ok(outcome) => {
                if outcome != SettingsGuardOutcome::Unchanged {
                    if outcome == SettingsGuardOutcome::CleanedCopied {
                        self.game_page.pending.clear();
                        self.say(COPIED_SETTINGS_CLEANED_TOAST, "info");
                    } else if outcome == SettingsGuardOutcome::AdaptedVendor {
                        for k in [
                            "upscaler",
                            "frame_generator",
                            "reflex",
                            "antilag2",
                            "ray_reconstruction",
                            "ray_regeneration",
                            "nvapi_cvv",
                        ] {
                            self.game_page.pending.remove(k);
                        }
                    }
                    self.reload_game_page();
                    self.invalidate_preparation();
                }
                outcome
            }
            Err(_) => SettingsGuardOutcome::Unchanged,
        }
    }

    pub fn say(&mut self, text: impl Into<String>, kind: &'static str) {
        self.toasts.push(Toast {
            text: text.into(),
            kind,
        });
    }

    pub fn rederive(&mut self) {
        let next = derive(&self.hw, &self.user, &mut self.state, &mut self.hashes);
        if self.d.plan.program != next.plan.program || self.d.plan.env != next.plan.env
            || self.d.plan.args != next.plan.args || self.d.plan.workdir != next.plan.workdir
        {
            self.invalidate_preparation();
        }
        self.d = next;
    }

    pub fn refresh_preparation_stats(&mut self) {
        if self.preparation_stats_pending && !self.preparing() {
            self.preparation_stats_pending = false;
            if let Ok(mut stats) = self.cache_stats.lock() {
                *stats = None;
            }
        }
    }

    pub fn invalidate_preparation(&mut self) {
        self.catalogue_in_play.set(None);
        self.preparation.disarm_play();
        if !self.preparing() {
            self.preparation = Default::default();
        }
        if let Ok(mut stats) = self.cache_stats.lock() {
            *stats = None;
        }
    }

    /// As the egui window does after every frame: a changed `launcher.toml` is saved and the
    /// plan made again.
    pub fn persist(&mut self) {
        let now = toml::to_string(&self.user).unwrap_or_default();
        if self.game_page.dirty() || now != self.saved {
            self.preparation.disarm_play();
        }
        if now != self.saved {
            if let Err(e) = self.user.save() {
                self.say(format!("Saving settings failed: {e}"), "err");
            } else {
                self.saved = now;
            }
            self.rederive();
        }
    }

    pub fn data_dir(&self) -> PathBuf {
        self.d.facts.paths.data_dir.clone()
    }

    fn plan_path(&self, value: &str) -> Option<PathBuf> {
        let path = value.trim().trim_matches('"').trim();
        (!path.is_empty()).then(|| self.d.plan.workdir.as_deref().unwrap_or_else(|| Path::new("")).join(path))
    }

    pub(crate) fn env_path(&self, key: &str) -> Option<PathBuf> {
        let find = |target: &str| {
            self.d
                .plan
                .env
                .iter()
                .rev()
                .find(|(k, _)| k.eq_ignore_ascii_case(target))
                .and_then(|(_, v)| self.plan_path(v))
        };
        find(key).or_else(|| {
            key.strip_prefix("REVIVE_")
                .and_then(|rest| find(&format!("VICTORYX_{rest}")))
        })
    }

    pub fn effective_cache_dir(&self) -> PathBuf {
        self.env_path("REVIVE_CACHE_DIR")
            .unwrap_or_else(|| self.d.facts.paths.cache_dir.clone())
    }

    pub fn has_effective_shader_catalogue(&self) -> bool {
        let effective = self.effective_cache_dir().join("pipelines");
        crate::preparation::has_shader_catalogue(&effective)
            || (self.env_path("REVIVE_PIPELINE_CACHE_DIR").is_some()
                && crate::preparation::has_shader_catalogue(&self.pipeline_folder()))
    }

    fn runtime_data_dir(&self) -> PathBuf {
        self.env_path("REVIVE_DATA_DIR").unwrap_or_else(|| self.data_dir())
    }

    /// Direct and post-install pack builds need the same shader choice as
    /// gameplay, even before the launcher has opened the Settings page.
    pub(crate) fn shader_pack_plan(&self) -> crate::profile::LaunchPlan {
        let mut plan = self.d.plan.clone();
        const KEY: &str = "REVIVE_BOUNCED_LIGHT";
        if plan.env.contains_key(KEY) {
            return plan;
        }
        let path = crate::gamesettings::settings_path(&self.runtime_data_dir());
        if let Ok(bytes) = std::fs::read(path)
            && let Some(def) = crate::gamesettings::SETTINGS.iter().find(|s| s.key == "bounced_light_fix")
        {
            let text = decode_ini_bytes(&bytes);
            let choice = text.lines().rev().filter_map(ini_entry)
                .filter(|(key, _)| *key == def.key)
                .find_map(|(_, value)| crate::gamesettings::parse_value(def, value));
            if let Some(Some(i)) = choice {
                plan.env.insert(KEY.into(), def.choices[i].text.into());
            }
        }
        plan
    }

    pub fn pipeline_folder(&self) -> PathBuf {
        if let Some(folder) = self.env_path("REVIVE_PIPELINE_CACHE_DIR") {
            return folder;
        }
        let data = self.runtime_data_dir();
        let ini = crate::gamesettings::Ini::load(&crate::gamesettings::settings_path(&data));
        if let Some(value) = ini.get("pipeline_cache_dir")
            && !value.trim().trim_matches('"').trim().eq_ignore_ascii_case("default")
            && let Some(dir) = self.plan_path(value)
        {
            return dir;
        }
        self.effective_cache_dir().join("pipelines")
    }

    pub fn play_context(&self) -> Result<PlayContext, String> {
        let user = toml::to_string(&self.user).map_err(|e| e.to_string())?;
        if self.game_page.dirty() || user != self.saved {
            return Err("Save your settings before preparing to play.".into());
        }
        let plan = &self.d.plan;
        let data = self.runtime_data_dir();
        let folder = self.pipeline_folder();
        let game = self.d.facts.paths.game_exe.as_ref().ok_or("The game was not found.")?;
        let settings = [
            settings::settings_path(),
            crate::gamesettings::settings_path(&data),
            crate::gamesettings::menu_path(&data),
            game.with_file_name("MicrosoftGame.config"),
        ].into_iter().map(settings_stamp).collect::<Result<_, _>>()?;
        let mut inputs = Vec::new();
        for path in [
            game.clone(),
            plan.program.clone().ok_or("The runtime was not found.")?,
            folder.join("created-pipelines.bin"),
            folder.join("created-shaders.bin"),
        ] {
            let meta = std::fs::metadata(&path).map_err(|e| format!("Could not verify {}: {e}", path.display()))?;
            inputs.push((path, meta.len(), meta.modified().map_err(|e| e.to_string())?));
        }
        Ok(PlayContext {
            user,
            args: plan.args.clone(),
            env: plan.env.clone(),
            workdir: plan.workdir.clone(),
            runtime_hash: self.d.runtime_hash.clone(),
            inputs,
            settings,
        })
    }

    pub fn cache_filled(&self) -> bool {
        if self.running()
            && let Some((at, found)) = self.catalogue_in_play.get()
            && at.elapsed().as_secs() < 3
        {
            return found;
        }
        let found = crate::preparation::has_catalogue(&self.pipeline_folder());
        self.catalogue_in_play.set(self.running().then(|| (Instant::now(), found)));
        found
    }

    pub fn preparing(&self) -> bool {
        self.preparation.active()
    }

    pub fn blockers(&self) -> Vec<String> {
        let mut blockers = session::launch_blockers(&self.d);
        if self.preparation.pack_active() {
            blockers.push("Wait for the shader pack build or cancel it in Warm-up.".into());
        } else if self.preparing() {
            blockers.push("Wait for pipeline preparation or cancel it in Warm-up.".into());
        }
        if self.copying() {
            blockers.push("Wait for the file copy to finish.".into());
        }
        if self.sdk_installer.is_active() {
            blockers.push("Wait for the SDK installation to finish or cancel it.".into());
        }
        blockers
    }

    pub fn running(&self) -> bool {
        self.game.is_some()
    }

    pub fn copying(&self) -> bool {
        self.copy.as_ref().is_some_and(|j| !j.finished())
    }

    pub fn open_folder(&mut self, dir: &Path) {
        let _ = std::fs::create_dir_all(dir);
        if let Err(e) = std::process::Command::new("explorer.exe").arg(dir).spawn() {
            self.say(format!("Could not open {}: {e}", dir.display()), "attn");
        }
    }

    pub fn open_link(&mut self, url: &str) {
        if let Err(e) = settings::open_in_browser(url) {
            self.say(format!("Could not open the browser ({e}): open {url} yourself."), "attn");
        }
    }

    pub fn runs(&mut self) -> &[crate::runs::Run] {
        if self.runs.stale(4.0) {
            self.runs.set(crate::runs::list(&crate::state::logs_dir()));
        }
        &self.runs.items
    }

    pub fn mods_list(&mut self) -> &[crate::mods::ModFile] {
        if self.mods.stale(5.0) {
            let folders = crate::mods::folders(self.d.facts.paths.runtime_exe.as_deref());
            self.mods.set(crate::mods::list(&folders));
        }
        &self.mods.items
    }

    pub fn last_run_crashed(&mut self) -> bool {
        self.game.is_none()
            && self
                .runs()
                .first()
                .is_some_and(|r| r.end.crashed())
    }

    pub fn game_info(&mut self) -> crate::gameinfo::GameInfo {
        let exe = self.d.facts.paths.game_exe.clone().unwrap_or_default();
        match &self.game_info {
            Some((p, info)) if *p == exe => info.clone(),
            _ => {
                let info = crate::gameinfo::read(&exe);
                self.game_info = Some((exe, info.clone()));
                info
            }
        }
    }

    /// Saves the game settings not saved yet. Whether it worked.
    pub fn save_game_settings(&mut self) -> bool {
        if !self.game_page.dirty() {
            return true;
        }
        let data = self.data_dir();
        match self.game_page.save(&data) {
            Ok(n) => {
                self.say(
                    format!(
                        "Settings saved ({n} change{}): they apply at the next start.",
                        if n == 1 { "" } else { "s" }
                    ),
                    "ok",
                );
                self.rederive();
                true
            }
            Err(e) => {
                self.say(
                    format!("Settings not saved: {e}. Close the game if it runs, then try again."),
                    "err",
                );
                false
            }
        }
    }

    pub fn settings_for_play(&mut self) -> bool {
        if self.game_page.dirty() || first_tune(&self.hw, &self.user, &self.state, &self.d).is_none() {
            return self.save_game_settings();
        }
        match crate::commands::settings::apply_tune(self) {
            Ok(()) => true,
            Err(why) => {
                self.say(why, "attn");
                false
            }
        }
    }

    pub fn start_game(&mut self) {
        if let Some(reason) = self.blockers().first() {
            self.say(reason.clone(), "attn");
            return;
        }
        if self.settings_for_play() && let Err(e) = self.launch_game() {
            self.say(e, "err");
        }
    }

    /// Start with the current plan. A prepared launch already handled any
    /// first-run tuning before starting the worker and must not change it here.
    pub fn launch_game(&mut self) -> Result<(), String> {
        if self.running() {
            return Err("The game is already running.".into());
        }
        if let Some(reason) = self.blockers().into_iter().next() {
            return Err(reason);
        }
        self.reconcile_game_settings();
        self.preparation.disarm_play();
        let backup = crate::saves::backup(&self.d.facts.paths.data_dir, "launch");
        self.saves.at = None;
        match session::start_launch(&self.d, self.wake.clone()) {
            Ok((r, log, notes)) => {
                self.game_log.clear();
                self.game_log.extend(notes);
                self.game_log.push(format!("> {}", self.d.plan.command()));
                if !r.discarded.is_empty() {
                    self.game_log
                        .push(format!("Discarded inherited values for {}.", r.discarded.join(", ")));
                }
                self.game_log_file = Some(log);
                self.game_exit = None;
                self.closing = None;
                self.game = Some(r);
                self.state.launches += 1;
                let _ = self.state.save();
                self.runs.at = None;
                let note = match &backup {
                    Err(e) => format!(" Saves not backed up: {e}."),
                    _ => String::new(),
                };
                let text = if self.cache_filled() {
                    format!("Game started.{note}")
                } else {
                    format!(
                        "Game started. New effects may stutter while their pipelines are recorded. See Warm-up before the next run.{note}"
                    )
                };
                self.say(text, if backup.is_err() { "attn" } else { "ok" });
                Ok(())
            }
            Err(e) => Err(format!("The game did not start: {e}. Check the paths in Tools > Advanced.")),
        }
    }

    /// Asks the running game to close; a second press ends it at once.
    pub fn close_game(&mut self) {
        let Some(g) = &self.game else { return };
        if self.closing.is_some() {
            g.cancel();
        } else {
            g.close();
            self.closing = Some(Instant::now());
            self.say("Closing the game…", "attn");
        }
    }

    pub fn play_or_close(&mut self) {
        if self.game.is_some() {
            self.close_game();
        } else if self.blockers().is_empty() {
            self.start_game();
        }
    }

    pub fn create_desktop_shortcut(&mut self) {
        let blockers = self.blockers();
        if !blockers.is_empty() {
            self.say(format!("Cannot create shortcut: {}", blockers.join("; ")), "err");
            return;
        }
        if self.game_page.dirty() {
            let data = self.data_dir();
            if let Err(e) = self.game_page.save(&data) {
                self.say(format!("Game settings not saved: {e}"), "err");
                return;
            }
            self.rederive();
        }
        if self.user.game_exe.is_none()
            && (std::env::var_os("REVIVE_GAME_DIR").is_some() || std::env::var_os("VICTORYX_GAME_DIR").is_some())
            && let Some(exe) = self.d.facts.paths.game_exe.clone()
        {
            self.user.game_exe = Some(exe);
        }
        if let Err(e) = self.user.save() {
            self.say(format!("Saving settings failed: {e}"), "err");
            return;
        }
        self.saved = toml::to_string(&self.user).unwrap_or_default();
        self.rederive();
        let info = self.game_info();
        match crate::shortcut::create_desktop_shortcut(&info) {
            Ok(path) => self.say(format!("Desktop shortcut created: {}", path.display()), "ok"),
            Err(e) => self.say(format!("Desktop shortcut not created: {e}"), "err"),
        }
    }

    /// The game's events, the copy's end. Whether anything changed.
    pub fn poll(&mut self) {
        let mut exited_now = None;
        let mut finished = false;
        if let Some(g) = &self.game {
            while let Ok(ev) = g.rx.try_recv() {
                match ev {
                    Event::Line(l) => self.game_log.push(l),
                    Event::Exit(code) => {
                        self.game_exit = Some(code);
                        exited_now = Some(code);
                    }
                    Event::OutputDone => finished = true,
                }
            }
            if self.game_log.len() > 20_000 {
                self.game_log.drain(..self.game_log.len() - 20_000);
            }
        }
        if !finished
            && let Some(code) = exited_now
        {
            self.say(
                format!(
                    "Game exited with code {}; still collecting its output...",
                    exit_text(code)
                ),
                if code == Some(0) { "ok" } else { "attn" },
            );
        }
        if finished
            && let Some(code) = self.game_exit
            && self.game.is_some()
        {
            self.game = None;
            self.invalidate_preparation();
            self.closing = None;
            self.say(
                format!("Game exited with code {}", exit_text(code)),
                if code == Some(0) { "ok" } else { "attn" },
            );
            self.runs.at = None;
            self.rederive();
        }
        if let Some(job) = &self.copy
            && let Some(done) = job.progress().done
        {
            let what = job.what.clone();
            let copied_ok = done.is_ok();
            match done {
                Ok(w) => self.say(format!("{what} imported: {w}."), "ok"),
                Err(e) => self.say(format!("{what} not imported: {e}"), "attn"),
            }
            self.copy = None;
            self.invalidate_preparation();
            self.rederive();
            if copied_ok {
                self.reconcile_game_settings();
            }
        }
        if self.import_started && self.copy.is_none() {
            self.import_offer = false;
            self.import_started = false;
            self.user.import_offer_answered = true;
        }
        self.poll_sdk_install();
    }

    pub fn start_copy(&mut self, what: &str, items: Vec<CopyItem>) {
        if self.copying() || self.game.is_some() || self.preparing() {
            return;
        }
        self.preparation.disarm_play();
        self.copy = Some(CopyJob::start(what, items, self.wake.clone()));
    }

    // --- Profiles and set up for this PC (app/play.rs, app.rs) ------------------------------

    pub fn recommended_profile(&self) -> Profile {
        let vram = self.hw.gpu().map_or(0, |g| g.dedicated_vram) as f64 / (1u64 << 30) as f64;
        let four_k = self.hw.monitor.as_ref().is_some_and(|m| m.width >= 3200);
        if vram >= 11.5 && !four_k {
            Profile::Quality
        } else {
            Profile::Performance
        }
    }

    pub fn profile_values(&self, p: Profile) -> Vec<(&'static str, &'static str)> {
        match p {
            Profile::Quality => crate::recommend::best(&self.hw),
            Profile::Performance => {
                let series_s = self.d.plan.decisions.console == crate::profile::Console::SeriesS;
                crate::recommend::settings(&self.hw, series_s)
            }
        }
    }

    pub fn apply_profile(&mut self, p: Profile) -> usize {
        match p {
            Profile::Quality => self.apply_best(),
            Profile::Performance => self.apply_recommended(),
        }
    }

    fn apply_best(&mut self) -> usize {
        let data = self.data_dir();
        let mut n = 0;
        for (k, v) in crate::recommend::best(&self.hw) {
            if self.game_page.propose(&data, k, v) {
                n += 1;
            }
        }
        self.say(
            if n == 0 {
                "Already on the Best preset.".to_owned()
            } else {
                format!("Best preset: {n} game settings changed (see Game settings); saved at the next Play.")
            },
            "ok",
        );
        n
    }

    fn apply_recommended(&mut self) -> usize {
        // Game profiles are staged until Save or Play. Preserve explicit
        // launcher choices, as the preview in profile_values() does.
        let series_s = self.d.plan.decisions.console == crate::profile::Console::SeriesS;
        let data = self.data_dir();
        let mut n = 0;
        for (k, v) in crate::recommend::settings(&self.hw, series_s) {
            if self.game_page.propose(&data, k, v) {
                n += 1;
            }
        }
        self.say(
            if n == 0 {
                "Already as recommended for this PC.".to_owned()
            } else {
                format!(
                    "Recommended for this PC: {n} game settings changed (see Game settings); saved at the next Play."
                )
            },
            "ok",
        );
        n
    }

    /// "Set up for this PC": reads the hardware again and applies the profile recommended for it.
    pub fn detect_and_apply(&mut self) {
        self.hw = hw::detect();
        self.game_page.vendor = self.hw.gpu().map_or(0, |g| g.vendor_id);
        self.game_page.device = self.hw.gpu().map_or(0, |g| g.device_id);
        if let Err(why) = crate::commands::settings::apply_tune(self) {
            self.say(why, "attn");
        }
    }

    // --- The launch bar (app/chrome.rs) -----------------------------------------------------

    pub fn launch_size(&mut self) -> String {
        let data = self.data_dir();
        let res = self.game_page.current(&data, "resolution");
        let width = res
            .split('x')
            .next()
            .and_then(|w| w.trim().parse::<u32>().ok())
            .or_else(|| self.hw.monitor.as_ref().map(|m| m.width));
        match width {
            Some(w) if w >= 3800 => "4K".into(),
            Some(w) if w >= 3400 => "UWQHD".into(),
            Some(w) if w >= 2500 => "1440P".into(),
            Some(w) if w >= 1900 => "1080P".into(),
            Some(w) => format!("{w}p"),
            None => "Full Screen".into(),
        }
    }

    pub fn launch_summary(&mut self) -> Vec<String> {
        if !self.game_page.dirty() && !self.running()
            && let Some(tune) = first_tune(&self.hw, &self.user, &self.state, &self.d)
        {
            let value = |key| tune.settings.iter().find(|(k, _)| *k == key).map(|(_, v)| *v).unwrap_or("");
            return vec![
                if tune.series_s { "Series S (auto)" } else { "Series X (auto)" }.into(),
                value("resolution").into(),
                format!("{} {}", value("upscaler").to_ascii_uppercase(), value("upscaler_mode")),
                "no frame generation".into(),
                format!("{} fps cap", tune.fps),
            ];
        }
        let data = self.data_dir();
        let mut parts = Vec::new();
        let console = self.d.plan.decisions.console.name().to_owned();
        parts.push(if self.user.console == ConsoleChoice::Auto {
            format!("{console} (auto)")
        } else {
            console
        });
        parts.push(self.launch_size());
        let up = self.game_page.current(&data, "upscaler");
        let mode = self.game_page.current(&data, "upscaler_mode");
        parts.push(match up.as_str() {
            "off" => "No upscaling".to_owned(),
            "default" => "Upscaling auto".to_owned(),
            u => {
                let name = crate::gamepage::pretty_choice(u);
                if mode == "default" {
                    name
                } else {
                    format!("{name} {}", crate::gamepage::pretty_choice(&mode))
                }
            }
        });
        let fg = self.game_page.current(&data, "frame_generation");
        parts.push(if fg == "off" || fg == "default" {
            "no frame generation".to_owned()
        } else {
            format!("frame generation {fg}")
        });
        parts.push(match self.user.frame_rate {
            0 => "cap from the game menu".to_owned(),
            n => format!("{n} fps cap"),
        });
        if let Some(w) = self.user.display_mode.value() {
            parts.push(w.to_owned());
        }
        parts
    }

    /// The cache's figures, counted again on a thread when older than a few seconds.
    pub fn cache_figures(&mut self) -> Option<CacheStats> {
        let stale = self
            .cache_stats
            .lock()
            .ok()
            .and_then(|s| *s)
            .is_none_or(|(_, at)| at.elapsed().as_secs() > 15);
        if stale && !self.cache_counting.swap(true, Ordering::SeqCst) {
            let (slot, flag, dir, wake) = (
                self.cache_stats.clone(),
                self.cache_counting.clone(),
                self.d.facts.paths.cache_dir.clone(),
                self.wake.clone(),
            );
            std::thread::spawn(move || {
                let s = crate::gamedata::cache_stats(&dir);
                if let Ok(mut slot) = slot.lock() {
                    *slot = Some((s, Instant::now()));
                }
                flag.store(false, Ordering::SeqCst);
                wake();
            });
        }
        self.cache_stats.lock().ok().and_then(|s| s.map(|(s, _)| s))
    }

    pub fn zip_report(&mut self) {
        let mut about = String::from("ReVIve report\n\n");
        about.push_str(&format!("launcher: {}\n\n", settings::build_text()));
        for (k, v) in hw::summary(&self.hw) {
            about.push_str(&format!("{k}: {v}\n"));
        }
        about.push_str("\nThe start:\n");
        about.push_str(&self.d.plan.preview());
        let runtime_dir = self.d.facts.paths.runtime_exe.as_deref().and_then(|p| p.parent());
        match crate::report::write(&self.d.facts.paths.data_dir, runtime_dir, &about) {
            Ok(p) => {
                let _ = std::process::Command::new("explorer.exe")
                    .arg(format!("/select,{}", p.display()))
                    .spawn();
                self.say(format!("Report zip written: {}", p.display()), "ok");
            }
            Err(e) => self.say(format!("Report zip not written: {e}"), "err"),
        }
    }

    // --- One-click official vendor SDK & DLL installer --------------------------------------

    pub fn runtime_dir(&self) -> Option<PathBuf> {
        self.d
            .facts
            .paths
            .runtime_exe
            .as_deref()
            .filter(|p| p.is_file())
            .and_then(Path::parent)
            .map(Path::to_path_buf)
    }

    pub fn poll_sdk_install(&mut self) {
        if let Some(outcome) = self.sdk_installer.poll_completed() {
            let appdata = settings::local_appdata();
            self.apply_sdk_outcome(outcome, &appdata, true);
        }
        use crate::sdk_install::{FG_NAME, FgOutcome};
        match self.sdk_installer.poll_fg_completed() {
            Some(FgOutcome::Installed) => self.say(
                format!("Installed {FG_NAME}. Turn on Frame generation unlock to use it."),
                "ok",
            ),
            Some(FgOutcome::Cancelled) => self.say(format!("Cancelled {FG_NAME} download."), "info"),
            Some(FgOutcome::Failed { error }) => self.say(format!("{FG_NAME} install failed: {error}"), "err"),
            None => {}
        }
    }

    pub(crate) fn apply_sdk_outcome(
        &mut self,
        outcome: crate::sdk_install::SdkOutcome,
        local_appdata: &Path,
        save_to_disk: bool,
    ) {
        match outcome {
            crate::sdk_install::SdkOutcome::Installed {
                kind,
                target_dir,
                used_fallback,
            } => {
                if used_fallback {
                    match kind {
                        crate::sdk_install::SdkKind::Dlss => self.user.dlss_dir = Some(target_dir),
                        crate::sdk_install::SdkKind::Xess => self.user.xess_dir = Some(target_dir),
                        crate::sdk_install::SdkKind::FidelityFx => self.user.fidelityfx_dir = Some(target_dir),
                        crate::sdk_install::SdkKind::Agility | crate::sdk_install::SdkKind::Sdl3 => {}
                    }
                    if save_to_disk {
                        self.persist();
                    }
                } else if let Some(fb) = crate::sdk_install::fallback_sdk_dir(local_appdata, kind) {
                    let slot = match kind {
                        crate::sdk_install::SdkKind::Dlss => Some(&mut self.user.dlss_dir),
                        crate::sdk_install::SdkKind::Xess => Some(&mut self.user.xess_dir),
                        crate::sdk_install::SdkKind::FidelityFx => Some(&mut self.user.fidelityfx_dir),
                        crate::sdk_install::SdkKind::Agility | crate::sdk_install::SdkKind::Sdl3 => None,
                    };
                    if let Some(slot) = slot
                        && slot.as_deref() == Some(fb.as_path())
                    {
                        *slot = None;
                        if save_to_disk {
                            self.persist();
                        }
                    }
                }
                self.rederive();
                let activated_note = self.auto_activate_sdk_in_settings(kind);
                match activated_note {
                    Some(note) => self.say(format!("Installed {} — {note}.", kind.toast_name()), "ok"),
                    None => self.say(format!("Installed {}.", kind.toast_name()), "ok"),
                }
            }
            crate::sdk_install::SdkOutcome::Cancelled { kind } => {
                self.say(format!("Cancelled {} download.", kind.name()), "info");
            }
            crate::sdk_install::SdkOutcome::Failed { kind, error } => {
                self.say(format!("{} install failed: {error}", kind.name()), "err");
            }
        }
    }

    fn auto_activate_sdk_in_settings(&mut self, kind: crate::sdk_install::SdkKind) -> Option<&'static str> {
        use crate::gamesettings::{Ini, settings_path};
        use crate::sdk_install::SdkKind;

        let vendor_id = self.hw.gpu().map_or(self.game_page.vendor, |g| g.vendor_id);
        let data = self.runtime_data_dir();
        let path = settings_path(&data);
        let (mut ini, existed) = if path.is_file() {
            let text = std::fs::read(&path)
                .map(|b| decode_ini_bytes(&b))
                .unwrap_or_default();
            (Ini::parse(&text), true)
        } else {
            (build_seeded_settings_ini(&self.hw, &self.d), false)
        };

        let cur_up = self
            .game_page
            .pending
            .get("upscaler")
            .map(String::as_str)
            .or_else(|| existed.then(|| ini.get("upscaler")).flatten())
            .unwrap_or("default")
            .trim()
            .to_ascii_lowercase();

        match (kind, vendor_id) {
            (SdkKind::Dlss, hw::VENDOR_NVIDIA) if self.d.facts.dlss => {
                if !matches!(cur_up.as_str(), "default" | "fsr" | "off") {
                    return None;
                }
                ini.set("upscaler", "dlss", Some("picture"));
                ini.set("frame_generator", "dlss", Some("picture"));
                ini.set("reflex", "on", Some("picture"));
                ini.set("revive_vendor", "nvidia", Some("layer"));
                if atomic_write_settings(&path, &with_provenance_stamp(&ini.text())).is_ok() {
                    for k in ["upscaler", "frame_generator", "reflex"] {
                        self.game_page.pending.remove(k);
                    }
                    self.reload_game_page();
                    self.invalidate_preparation();
                    return Some("DLSS enabled in settings");
                }
                None
            }
            (SdkKind::Xess, hw::VENDOR_INTEL) if self.d.facts.xess => {
                if !matches!(cur_up.as_str(), "default" | "fsr" | "off") {
                    return None;
                }
                ini.set("upscaler", "xess", Some("picture"));
                let updated_fg = self.d.facts.xess_fg;
                if updated_fg {
                    ini.set("frame_generator", intel_fg_choice(), Some("picture"));
                }
                ini.set("revive_vendor", "intel", Some("layer"));
                if atomic_write_settings(&path, &with_provenance_stamp(&ini.text())).is_ok() {
                    self.game_page.pending.remove("upscaler");
                    if updated_fg {
                        self.game_page.pending.remove("frame_generator");
                    }
                    self.reload_game_page();
                    self.invalidate_preparation();
                    return Some("XeSS enabled in settings");
                }
                None
            }
            _ => None,
        }
    }

    pub fn sdk_bundles_view(&mut self) -> serde_json::Value {
        let local_appdata = settings::local_appdata();
        self.poll_sdk_install();
        self.sdk_bundles_view_in(&local_appdata)
    }

    pub(crate) fn sdk_bundles_view_in(&mut self, local_appdata: &Path) -> serde_json::Value {
        use crate::sdk_install::{SdkKind, fallback_sdk_dir, inspect_installed, resolve_target_dir};

        let runtime_dir = self.runtime_dir();
        let vendor_id = self.hw.gpu().map_or(self.game_page.vendor, |g| g.vendor_id);
        let gpu_vendor = match vendor_id {
            hw::VENDOR_NVIDIA => "nvidia",
            hw::VENDOR_AMD => "amd",
            hw::VENDOR_INTEL => "intel",
            _ => "other",
        };
        let chosen_up = self.game_page.value("upscaler");
        let chosen_fg = self.game_page.value("frame_generator");
        let chosen_rr = self.game_page.value("ray_reconstruction");
        let job = self.sdk_installer.snapshot();
        let global_blocked = if self.running() {
            Some("Close the game before installing SDK files.")
        } else if self.preparing() {
            Some("Wait for pipeline preparation to finish before installing SDK files.")
        } else if job.active {
            Some("Wait for the active SDK download to finish.")
        } else {
            None
        };

        let mut bundles: Vec<serde_json::Value> = SdkKind::ALL
            .into_iter()
            .map(|kind| {
                let (active_dir, configured_dir) = match kind {
                    SdkKind::Dlss => (self.d.facts.paths.dlss_dir.clone(), self.user.dlss_dir.as_deref()),
                    SdkKind::Xess => (self.d.facts.paths.xess_dir.clone(), self.user.xess_dir.as_deref()),
                    SdkKind::FidelityFx => (
                        self.d.facts.paths.fidelityfx_dir.clone(),
                        self.user.fidelityfx_dir.as_deref(),
                    ),
                    SdkKind::Agility => (
                        runtime_dir.as_deref().map(|r| r.join("D3D12")).filter(|d| d.is_dir()),
                        None,
                    ),
                    SdkKind::Sdl3 => (runtime_dir.clone().filter(|d| d.is_dir()), None),
                };
                let (present, missing) = inspect_installed(kind, active_dir.as_deref());
                let installed = missing.is_empty();
                let partial = !installed && !present.is_empty();
                let target_res = resolve_target_dir(
                    kind,
                    runtime_dir.as_deref(),
                    local_appdata,
                    configured_dir,
                );
                let (target_dir, uses_fallback, target_err) = match target_res {
                    Ok(res) => (Some(res.dir.display().to_string()), res.used_fallback, None),
                    Err(err) => (None, false, Some(err)),
                };
                let installed_in_fallback = active_dir.as_ref().is_some_and(|d| {
                    fallback_sdk_dir(local_appdata, kind).is_some_and(|fb| fb == *d)
                });
                let relevant = match kind {
                    SdkKind::Dlss => {
                        vendor_id == hw::VENDOR_NVIDIA
                            || vendor_id == 0
                            || self.game_page.all_cards
                            || chosen_up == "dlss"
                            || chosen_fg == "dlss"
                            || chosen_rr == "on"
                    }
                    SdkKind::Xess | SdkKind::FidelityFx | SdkKind::Agility | SdkKind::Sdl3 => true,
                };
                let recommended = match kind {
                    SdkKind::Dlss => vendor_id == hw::VENDOR_NVIDIA,
                    SdkKind::FidelityFx => vendor_id == hw::VENDOR_AMD,
                    SdkKind::Xess => vendor_id == hw::VENDOR_INTEL,
                    SdkKind::Agility | SdkKind::Sdl3 => false,
                };
                let blocked_reason = global_blocked
                    .map(str::to_owned)
                    .or_else(|| target_err.clone());
                serde_json::json!({
                    "kind": kind.id(),
                    "name": kind.name(),
                    "version": kind.version(),
                    "title": format!("{} {}", kind.name(), kind.version()),
                    "features": kind.features(),
                    "install_label": kind.install_label(),
                    "vendor": kind.vendor(),
                    "source": kind.source_label(),
                    "source_url": kind.source_url(),
                    "upscaler": kind.is_upscaler(),
                    "relevant": relevant,
                    "recommended": recommended,
                    "installed": installed,
                    "partial": partial,
                    "can_install": blocked_reason.is_none(),
                    "blocked_reason": blocked_reason,
                    "active_dir": active_dir.as_ref().map(|p| p.display().to_string()),
                    "target_dir": target_dir,
                    "uses_fallback": if installed { installed_in_fallback } else { uses_fallback },
                    "required_dlls": kind.required_dlls(),
                    "present_dlls": present,
                    "missing_dlls": missing,
                })
            })
            .collect();
        if crate::sdk_install::needs_fg_unlock(self.hw.gpu()) {
            bundles.push(crate::sdk_install::fg_bundle_view(
                runtime_dir.as_deref(),
                local_appdata,
                global_blocked,
            ));
        }

        serde_json::json!({
            "gpu_vendor": gpu_vendor,
            "all_cards": self.game_page.all_cards,
            "running": self.running(),
            "busy": job.active,
            "blocked": global_blocked,
            "runtime_dir": runtime_dir.as_ref().map(|p| p.display().to_string()),
            "job": job.to_json(),
            "bundles": bundles,
        })
    }

    pub fn start_sdk_install(&mut self, kind_str: &str) -> Result<(), String> {
        self.poll_sdk_install();
        let fg_unlock =
            kind_str == crate::sdk_install::FG_ID && crate::sdk_install::needs_fg_unlock(self.hw.gpu());
        let kind = crate::sdk_install::SdkKind::parse(kind_str);
        if kind.is_none() && !fg_unlock {
            return Err(format!("Unknown SDK bundle: {kind_str}"));
        }
        if self.running() {
            return Err("Close the game before installing SDK files.".into());
        }
        if self.preparing() {
            return Err("Wait for pipeline preparation to finish before installing SDK files.".into());
        }
        if self.sdk_installer.is_active() {
            return Err("Another SDK download is already in progress.".into());
        }
        let Some(kind) = kind else {
            let runtime_dir = self.runtime_dir().ok_or("revive-runtime.exe was not found.")?;
            self.preparation.disarm_play();
            return self.sdk_installer.start_fg_unlock(
                &runtime_dir,
                &settings::local_appdata(),
                self.wake.clone(),
            );
        };
        let configured = match kind {
            crate::sdk_install::SdkKind::Dlss => self.user.dlss_dir.as_deref(),
            crate::sdk_install::SdkKind::Xess => self.user.xess_dir.as_deref(),
            crate::sdk_install::SdkKind::FidelityFx => self.user.fidelityfx_dir.as_deref(),
            crate::sdk_install::SdkKind::Agility | crate::sdk_install::SdkKind::Sdl3 => None,
        };
        let target = crate::sdk_install::resolve_target_dir(
            kind,
            self.runtime_dir().as_deref(),
            &settings::local_appdata(),
            configured,
        )?;
        self.preparation.disarm_play();
        self.sdk_installer.start(kind, target, self.wake.clone())
    }

    pub fn cancel_sdk_install(&mut self) {
        self.sdk_installer.cancel();
    }

    #[cfg(test)]
    pub(crate) fn for_test(hw: HardwareInfo, user: UserSettings, local_appdata: &Path) -> Self {
        let mut state = State::default();
        let mut hashes = HashCache::default();
        let effective = effective_user_with_isolated_paths(&user, local_appdata);
        let d = session::derive(&hw, &effective, &mut state, &mut hashes);
        let mut game_page = crate::gamepage::GamePage::default();
        game_page.vendor = hw.gpu().map_or(0, |g| g.vendor_id);
        game_page.device = hw.gpu().map_or(0, |g| g.device_id);
        Core {
            saved: toml::to_string(&user).unwrap_or_default(),
            guide_at_start: false,
            hw,
            user,
            state,
            hashes,
            d,
            wake: crate::process::no_wake(),
            preparation: Default::default(),
            preparation_stats_pending: false,
            catalogue_in_play: Default::default(),
            game: None,
            game_log: Vec::new(),
            game_log_file: None,
            game_exit: None,
            closing: None,
            toasts: Vec::new(),
            runtimes: Vec::new(),
            cleared_extra: None,
            install_folder: None,
            copy: None,
            game_page,
            import_offer: false,
            import_started: false,
            game_info: None,
            updater: Default::default(),
            sdk_installer: Default::default(),
            runs: Listed::default(),
            mods: Listed::default(),
            saves: Listed::default(),
            cache_stats: Arc::default(),
            cache_counting: Arc::default(),
        }
    }
}

pub fn exit_text(code: Option<i32>) -> String {
    code.map_or("?".into(), |c| format!("{c} (0x{:08X})", c as u32))
}

/// A release tag as people say it: its last part when that is the build number (`r9`).
pub fn short_tag(tag: &str) -> String {
    tag.rsplit('-')
        .next()
        .filter(|t| t.starts_with('r'))
        .unwrap_or(tag)
        .to_owned()
}

/// Why the game cannot start, in plain words with what to do.
pub fn plain_blocker(b: &str) -> String {
    if b.starts_with("game exe") {
        "The game was not found: choose your game file on Play.".into()
    } else if b.starts_with("runtime") {
        "revive-runtime.exe was not found: start revive.exe from the folder you unpacked.".into()
    } else if b.starts_with("no shader-replace") {
        "Files are missing beside the runtime: unpack the whole package into one folder.".into()
    } else {
        b.to_owned()
    }
}

#[cfg(test)]
#[test]
fn isolated_default_paths_migrate_revive_cache_and_never_share_legacy_victoryx_folders() {
    let root = std::env::temp_dir().join(format!("revive-cache-iso-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    // Even if LarpMoreBetter / Xiaohu populated %LOCALAPPDATA%\VictoryX\game\cache and \data,
    // ReVIve's defaults resolve to %LOCALAPPDATA%\ReVIve\cache and %LOCALAPPDATA%\ReVIve\data.
    let legacy_shared_cache = root.join("VictoryX").join("game").join("cache");
    let legacy_shared_data = root.join("VictoryX").join("game").join("data");
    std::fs::create_dir_all(legacy_shared_cache.join("pipelines")).unwrap();
    std::fs::create_dir_all(&legacy_shared_data).unwrap();
    std::fs::write(legacy_shared_cache.join("pipelines").join("foreign.bin"), b"foreign").unwrap();

    let expected_cache = root.join("ReVIve").join("cache");
    let expected_data = root.join("ReVIve").join("data");
    assert_eq!(default_cache_dir_in(&root), expected_cache);
    assert_eq!(default_data_dir_in(&root), expected_data);
    assert_ne!(default_cache_dir_in(&root), legacy_shared_cache);
    assert_ne!(default_data_dir_in(&root), legacy_shared_data);
    assert!(legacy_shared_cache.join("pipelines").join("foreign.bin").is_file(), "never touches VictoryX\\game\\cache");

    // Legacy shared path detectors recognize both VictoryX\game\{cache,data} and VictoryX\{cache,data}.
    assert!(is_legacy_shared_victoryx_cache_in(&legacy_shared_cache, &root));
    assert!(is_legacy_shared_victoryx_cache_in(&root.join("VictoryX").join("cache"), &root));
    assert!(!is_legacy_shared_victoryx_cache_in(&expected_cache, &root));
    assert!(is_legacy_shared_victoryx_data_in(&legacy_shared_data, &root));
    assert!(is_legacy_shared_victoryx_data_in(&root.join("VictoryX").join("data"), &root));
    assert!(!is_legacy_shared_victoryx_data_in(&expected_data, &root));

    // Migrates an existing %LOCALAPPDATA%\VictoryX\game\revive-cache folder once when ReVIve\cache is absent.
    let legacy_revive_cache = root.join("VictoryX").join("game").join("revive-cache");
    std::fs::create_dir_all(legacy_revive_cache.join("pipelines")).unwrap();
    std::fs::write(legacy_revive_cache.join("pipelines").join("created-pipelines.bin"), b"VICPSOS1").unwrap();
    assert_eq!(default_cache_dir_in(&root), expected_cache);
    assert!(expected_cache.join("pipelines").join("created-pipelines.bin").is_file());
    assert!(!legacy_revive_cache.exists());

    // Clearing compiled blobs later keeps %LOCALAPPDATA%\ReVIve\cache active.
    let _ = crate::gamedata::clear_compiled(&expected_cache);
    assert!(!crate::gamedata::cache_filled(&expected_cache));
    assert_eq!(default_cache_dir_in(&root), expected_cache);

    let default_user = UserSettings::default();
    let eff = effective_user_with_isolated_paths(&default_user, &root);
    assert!(default_user.game_cache_dir.is_none() && default_user.game_data_dir.is_none(), "original user stays on auto");
    assert_eq!(eff.game_cache_dir.as_deref(), Some(expected_cache.as_path()));
    assert_eq!(eff.game_data_dir.as_deref(), Some(expected_data.as_path()));

    // Verify REVIVE_CACHE_DIR and REVIVE_DATA_DIR in the launch plan both get the isolated ReVIve paths.
    let facts = crate::profile::Facts::gather(&eff);
    let plan = crate::profile::plan(&crate::hw::tests::owner_pc(), &eff, &facts);
    assert_eq!(
        plan.env.get("REVIVE_CACHE_DIR").map(String::as_str),
        Some(expected_cache.to_string_lossy().as_ref())
    );
    assert_eq!(
        plan.env.get("REVIVE_DATA_DIR").map(String::as_str),
        Some(expected_data.to_string_lossy().as_ref())
    );

    // Explicit launcher.toml `game_cache_dir` / `game_data_dir` overrides and `extra_env` overrides continue to win.
    let custom_cache = root.join("custom-user-cache");
    let custom_data = root.join("custom-user-data");
    let user_override = UserSettings {
        game_cache_dir: Some(custom_cache.clone()),
        game_data_dir: Some(custom_data.clone()),
        ..Default::default()
    };
    let eff_custom = effective_user_with_isolated_paths(&user_override, &root);
    assert_eq!(eff_custom.game_cache_dir.as_deref(), Some(custom_cache.as_path()));
    assert_eq!(eff_custom.game_data_dir.as_deref(), Some(custom_data.as_path()));

    let mut user_extra = UserSettings::default();
    let extra_cache = root.join("extra-env-cache");
    user_extra
        .extra_env
        .insert("REVIVE_CACHE_DIR".into(), extra_cache.display().to_string());
    let eff_extra = effective_user_with_isolated_paths(&user_extra, &root);
    let plan_extra = crate::profile::plan(
        &crate::hw::tests::owner_pc(),
        &eff_extra,
        &crate::profile::Facts::gather(&eff_extra),
    );
    assert_eq!(
        plan_extra.env.get("REVIVE_CACHE_DIR").map(String::as_str),
        Some(extra_cache.to_string_lossy().as_ref())
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(test)]
#[test]
fn copied_data_guard_seeds_vendor_defaults_sanitizes_foreign_ini_and_adapts_cross_vendor() {
    use crate::gamesettings::{Ini, settings_path};

    let root = std::env::temp_dir().join(format!("revive-settings-guard-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let appdata = root.join("appdata");
    let rt_dir = root.join("pkg");
    std::fs::create_dir_all(rt_dir.join("dlss")).unwrap();
    std::fs::create_dir_all(rt_dir.join("fidelityfx")).unwrap();
    std::fs::create_dir_all(rt_dir.join("xess")).unwrap();
    std::fs::create_dir_all(&appdata).unwrap();
    let rt_exe = rt_dir.join(settings::RUNTIME_EXE);
    std::fs::write(&rt_exe, b"stub").unwrap();
    std::fs::write(rt_dir.join("dlss").join(settings::DLSS_DLL), b"dll").unwrap();
    std::fs::write(rt_dir.join("fidelityfx").join(settings::FSR_LOADER_DLL), b"dll").unwrap();
    std::fs::write(rt_dir.join("fidelityfx").join(settings::FSR_UPSCALER_DLL), b"dll").unwrap();
    std::fs::write(rt_dir.join("xess").join(settings::XESS_DLL), b"dll").unwrap();
    std::fs::write(rt_dir.join("xess").join(settings::XESS_FG_DLL), b"dll").unwrap();
    std::fs::write(rt_dir.join("xess").join(settings::XELL_DLL), b"dll").unwrap();

    // 1. Missing settings.ini on NVIDIA with DLSS seeds per-vendor defaults + provenance stamp.
    let mut nv_hw = crate::hw::tests::owner_pc();
    nv_hw.gpus = vec![crate::hw::tests::gpu(
        0,
        "NVIDIA GeForce RTX 4080",
        hw::VENDOR_NVIDIA,
        0x2704,
        16.0,
        Some(0),
    )];
    nv_hw.selected_gpu = hw::select_gpu(&nv_hw.gpus);
    let data_dir = root.join("data");
    let user = UserSettings {
        runtime_exe: Some(rt_exe.clone()),
        game_data_dir: Some(data_dir.clone()),
        game_cache_dir: Some(root.join("cache")),
        ..Default::default()
    };
    let mut nv_core = Core::for_test(nv_hw.clone(), user.clone(), &appdata);
    assert_eq!(nv_core.reconcile_game_settings(), SettingsGuardOutcome::Seeded);
    assert!(nv_core.toasts.is_empty(), "quiet seed pushes no copied-settings toast");
    let path = settings_path(&data_dir);
    let seeded_text = std::fs::read_to_string(&path).unwrap();
    assert!(seeded_text.starts_with(SETTINGS_PROVENANCE_STAMP));
    let seeded_ini = Ini::parse(&seeded_text);
    assert_eq!(seeded_ini.get("upscaler"), Some("dlss"));
    assert_eq!(seeded_ini.get("reflex"), Some("on"));
    assert_eq!(seeded_ini.get("upscaler_mode"), Some("quality"));
    assert_eq!(seeded_ini.get("frame_generation"), Some("off"));
    assert_eq!(seeded_ini.get("ray_reconstruction"), Some("off"));
    assert_eq!(seeded_ini.get("ray_regeneration"), Some("off"));
    assert_eq!(seeded_ini.get("revive_vendor"), Some("nvidia"));
    assert_eq!(nv_core.reconcile_game_settings(), SettingsGuardOutcome::Unchanged);

    // 2. Unstamped foreign/copied settings.ini on AMD backs up once, strips foreign keys, resets untested & RR, preserves valid [picture], adapts to AMD, and toasts.
    let amd_hw = crate::hw::tests::owner_pc();
    let saves_dir = crate::gamedata::title_dir(&data_dir).join("saves");
    std::fs::create_dir_all(&saves_dir).unwrap();
    std::fs::write(saves_dir.join("slot0.sav"), b"precious-save").unwrap();
    let foreign_ini = "\
[picture]
resolution = 3440x1440
upscaler = dlss
upscaler_mode = balanced
ray_reconstruction = on
ray_regeneration = on
frame_generator = dlss
reflex = boost
neural_rendering = ultra
frame_warp = 2x
draw_scale = 1.5
traffic_density = invalid_value
exposure = +0.5
gamma = bogus_gamma

[untested]
global_illumination_quality = ultra
grass_lod = 4
bvh_quality = ultra
";
    std::fs::write(&path, foreign_ini).unwrap();
    let mut amd_core = Core::for_test(amd_hw, user.clone(), &appdata);
    assert_eq!(amd_core.reconcile_game_settings(), SettingsGuardOutcome::CleanedCopied);
    assert_eq!(std::fs::read(saves_dir.join("slot0.sav")).unwrap(), b"precious-save");
    let bak = path.with_file_name(SETTINGS_BACKUP_NAME);
    assert_eq!(std::fs::read_to_string(&bak).unwrap(), foreign_ini);
    assert_eq!(
        amd_core.toasts.last().map(|t| t.text.as_str()),
        Some(COPIED_SETTINGS_CLEANED_TOAST)
    );
    let cleaned_text = std::fs::read_to_string(&path).unwrap();
    assert!(cleaned_text.starts_with(SETTINGS_PROVENANCE_STAMP));
    for foreign in ["neural_rendering", "frame_warp", "draw_scale", "traffic_density"] {
        assert!(!cleaned_text.contains(foreign), "foreign key {foreign} still present");
    }
    let cleaned = Ini::parse(&cleaned_text);
    assert_eq!(cleaned.get("resolution"), Some("3440x1440"), "valid [picture] setting preserved");
    assert_eq!(cleaned.get("upscaler_mode"), Some("balanced"), "valid [picture] setting preserved");
    assert_eq!(cleaned.get("exposure"), Some("+0.5"), "valid [picture] setting preserved");
    assert_eq!(cleaned.get("gamma"), Some("default"), "invalid [picture] value reset to default");
    assert_eq!(cleaned.get("upscaler"), Some("fsr"), "adapted from dlss to fsr on AMD");
    assert_eq!(cleaned.get("frame_generator"), Some("fsr"), "adapted from dlss to fsr on AMD");
    assert_eq!(cleaned.get("ray_reconstruction"), Some("off"), "unstamped RR reset to off");
    assert_eq!(cleaned.get("ray_regeneration"), Some("off"), "unstamped FSR RR reset to off");
    assert_eq!(cleaned.get("reflex"), Some("off"), "NVIDIA reflex disabled on AMD");
    assert_eq!(cleaned.get("antilag2"), Some("off"));
    assert_eq!(cleaned.get("global_illumination_quality"), Some("default"));
    assert_eq!(cleaned.get("grass_lod"), Some("default"));
    assert_eq!(cleaned.get("bvh_quality"), Some("default"));
    assert_eq!(cleaned.get("revive_vendor"), Some("amd"));
    assert_eq!(amd_core.game_page.value("upscaler"), "fsr");

    // 3. Stamped AMD settings.ini (even with ray_regeneration = on) opened on Intel Arc adapts vendor keys to XeSS + Intel vendor stamp and resets ray_regeneration = off without overwriting .bak.
    let mut amd_with_rregen = Ini::load(&path);
    amd_with_rregen.set("ray_regeneration", "on", Some("picture"));
    amd_with_rregen.save(&path).unwrap();
    let mut intel_hw = crate::hw::tests::owner_pc();
    intel_hw.gpus = vec![crate::hw::tests::gpu(
        0,
        "Intel(R) Arc(TM) B580 Graphics",
        hw::VENDOR_INTEL,
        0xE20B,
        12.0,
        Some(0),
    )];
    intel_hw.selected_gpu = hw::select_gpu(&intel_hw.gpus);
    let mut intel_core = Core::for_test(intel_hw, user, &appdata);
    assert_eq!(intel_core.reconcile_game_settings(), SettingsGuardOutcome::AdaptedVendor);
    assert_eq!(std::fs::read_to_string(&bak).unwrap(), foreign_ini, "original backup preserved once");
    let intel_ini = Ini::load(&path);
    assert_eq!(intel_ini.get("upscaler"), Some("xess"));
    assert_eq!(intel_ini.get("frame_generator"), Some(intel_fg_choice()));
    assert_eq!(intel_ini.get("ray_regeneration"), Some("off"));
    assert_eq!(intel_ini.get("revive_vendor"), Some("intel"));
    assert_eq!(intel_ini.get("resolution"), Some("3440x1440"));
    assert_eq!(intel_core.game_page.value("upscaler"), "xess");
    assert_eq!(intel_core.reconcile_game_settings(), SettingsGuardOutcome::Unchanged);

    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(test)]
#[test]
fn prepared_play_detects_missing_and_same_size_settings_changes() {
    let path = std::env::temp_dir().join(format!("revive-play-settings-{}.ini", std::process::id()));
    assert!(settings_stamp(path.clone()).unwrap().1.is_none());
    std::fs::write(&path, "resolution=1280x720").unwrap();
    let first = settings_stamp(path.clone()).unwrap();
    std::fs::write(&path, "resolution=1664x936").unwrap();
    assert_ne!(settings_stamp(path.clone()).unwrap(), first);
    std::fs::remove_file(&path).unwrap();
    assert_ne!(settings_stamp(path).unwrap(), first);
}

#[cfg(all(test, windows))]
#[test]
fn sdk_install_refuses_while_game_is_running_and_updates_paths_on_completion() {
    use crate::sdk_install::{SdkKind, SdkOutcome, fallback_sdk_dir};

    let root = std::env::temp_dir().join(format!("revive-core-sdk-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let appdata = root.join("appdata");
    let rt_dir = root.join("pkg");
    std::fs::create_dir_all(&appdata).unwrap();
    std::fs::create_dir_all(&rt_dir).unwrap();
    let rt_exe = rt_dir.join(settings::RUNTIME_EXE);
    // Write a non-executable placeholder so `session::derive` does not spawn it cleanly, or a tiny batch/stub:
    // `runtime_version` runs `--version` and ignores failures cleanly when not an exe.
    std::fs::write(&rt_exe, b"stub").unwrap();

    let mut hw = crate::hw::tests::owner_pc();
    hw.gpus = vec![crate::hw::tests::gpu(
        0,
        "NVIDIA GeForce RTX 4080",
        hw::VENDOR_NVIDIA,
        0x2704,
        16.0,
        Some(0),
    )];
    hw.selected_gpu = hw::select_gpu(&hw.gpus);

    let user = UserSettings {
        runtime_exe: Some(rt_exe),
        game_data_dir: Some(root.join("data")),
        game_cache_dir: Some(root.join("cache")),
        ..Default::default()
    };
    let mut c = Core::for_test(hw, user, &appdata);

    let initial = c.sdk_bundles_view_in(&appdata);
    assert_eq!(initial["gpu_vendor"], "nvidia");
    assert_eq!(initial["running"], false);
    assert_eq!(initial["bundles"].as_array().unwrap().len(), 5);
    assert_eq!(initial["bundles"][0]["kind"], "dlss");
    assert_eq!(initial["bundles"][0]["relevant"], true);
    assert_eq!(initial["bundles"][0]["recommended"], true);
    assert_eq!(initial["bundles"][0]["installed"], false);
    assert_eq!(initial["bundles"][0]["can_install"], true);

    // Unknown SDK bundle is rejected immediately.
    assert!(c.start_sdk_install("nonexistent").is_err());

    // Simulate a running game process and verify SDK installs are refused.
    let running = crate::process::spawn(
        crate::process::Spec {
            program: Path::new(r"C:\Windows\System32\cmd.exe"),
            args: &["/C".to_owned(), "ping -n 30 127.0.0.1 >nul".to_owned()],
            workdir: None,
            env: &std::collections::BTreeMap::new(),
            kill_on_close: true,
            log_file: None,
        },
        crate::process::no_wake(),
    )
    .unwrap();
    c.game = Some(running);
    assert!(c.running());
    let err = c.start_sdk_install("dlss").unwrap_err();
    assert!(err.contains("Close the game"), "{err}");
    let while_running = c.sdk_bundles_view_in(&appdata);
    assert_eq!(while_running["running"], true);
    for b in while_running["bundles"].as_array().unwrap() {
        assert_eq!(b["can_install"], false);
    }
    if let Some(g) = c.game.take() {
        g.cancel();
    }

    // Fallback completion sets user.dlss_dir, rederives facts.dlss = true, and pushes toast.
    let fb_dlss = fallback_sdk_dir(&appdata, SdkKind::Dlss).unwrap();
    std::fs::create_dir_all(&fb_dlss).unwrap();
    for dll in SdkKind::Dlss.required_dlls() {
        std::fs::write(fb_dlss.join(dll), b"dll").unwrap();
    }
    c.sdk_installer.inject_completed_for_test(SdkOutcome::Installed {
        kind: SdkKind::Dlss,
        target_dir: fb_dlss.clone(),
        used_fallback: true,
    });
    let outcome = c.sdk_installer.poll_completed().unwrap();
    assert!(c.sdk_installer.poll_completed().is_none());
    c.apply_sdk_outcome(outcome, &appdata, false);
    assert_eq!(c.user.dlss_dir.as_deref(), Some(fb_dlss.as_path()));
    assert!(c.d.facts.dlss);
    assert_eq!(
        c.toasts.last().map(|t| (t.text.as_str(), t.kind)),
        Some(("Installed NVIDIA DLSS 4 (v310.9.16) — DLSS enabled in settings.", "ok"))
    );
    let dlss_ini = crate::gamesettings::load_settings(&c.data_dir());
    assert_eq!(dlss_ini.get("upscaler"), Some("dlss"));
    assert_eq!(dlss_ini.get("frame_generator"), Some("dlss"));
    assert_eq!(dlss_ini.get("reflex"), Some("on"));
    assert_eq!(c.game_page.value("upscaler"), "dlss");
    let after_dlss = c.sdk_bundles_view_in(&appdata);
    assert_eq!(after_dlss["bundles"][0]["installed"], true);
    assert_eq!(after_dlss["bundles"][0]["uses_fallback"], true);

    // Primary runtime_dir completion with unset user.xess_dir discovers <runtime_dir>\xess cleanly
    // without switching upscaler away from DLSS on an NVIDIA GPU.
    let rt_xess = rt_dir.join("xess");
    std::fs::create_dir_all(&rt_xess).unwrap();
    for dll in SdkKind::Xess.required_dlls() {
        std::fs::write(rt_xess.join(dll), b"dll").unwrap();
    }
    c.apply_sdk_outcome(
        SdkOutcome::Installed {
            kind: SdkKind::Xess,
            target_dir: rt_xess.clone(),
            used_fallback: false,
        },
        &appdata,
        false,
    );
    assert!(c.user.xess_dir.is_none());
    assert!(c.d.facts.xess && c.d.facts.xess_fg);
    assert_eq!(
        c.toasts.last().map(|t| (t.text.as_str(), t.kind)),
        Some(("Installed Intel XeSS SDK (v3.0.2).", "ok"))
    );
    assert_eq!(c.game_page.value("upscaler"), "dlss");
    let after_xess = c.sdk_bundles_view_in(&appdata);
    assert_eq!(after_xess["bundles"][1]["installed"], true);
    assert_eq!(after_xess["bundles"][1]["uses_fallback"], false);

    // On an Intel Arc GPU, completing XeSS installation auto-selects XeSS in settings.ini.
    let mut intel_hw = crate::hw::tests::owner_pc();
    intel_hw.gpus = vec![crate::hw::tests::gpu(
        0,
        "Intel(R) Arc(TM) B580 Graphics",
        hw::VENDOR_INTEL,
        0xE20B,
        12.0,
        Some(0),
    )];
    intel_hw.selected_gpu = hw::select_gpu(&intel_hw.gpus);
    let intel_user = UserSettings {
        runtime_exe: Some(rt_dir.join(settings::RUNTIME_EXE)),
        game_data_dir: Some(root.join("intel-data")),
        game_cache_dir: Some(root.join("intel-cache")),
        ..Default::default()
    };
    let mut intel_c = Core::for_test(intel_hw, intel_user, &appdata);
    intel_c.apply_sdk_outcome(
        SdkOutcome::Installed {
            kind: SdkKind::Xess,
            target_dir: rt_xess,
            used_fallback: false,
        },
        &appdata,
        false,
    );
    assert_eq!(
        intel_c.toasts.last().map(|t| (t.text.as_str(), t.kind)),
        Some(("Installed Intel XeSS SDK (v3.0.2) — XeSS enabled in settings.", "ok"))
    );
    let intel_ini = crate::gamesettings::load_settings(&intel_c.data_dir());
    assert_eq!(intel_ini.get("upscaler"), Some("xess"));
    assert_eq!(intel_ini.get("frame_generator"), Some(intel_fg_choice()));
    assert_eq!(intel_c.game_page.value("upscaler"), "xess");

    let _ = std::fs::remove_dir_all(&root);
}

/// Opt-in packaged-runtime check. Run in an isolated test process with
/// LOCALAPPDATA pointing at a fresh copy of the test folder. Never starts the title.
#[cfg(all(test, windows))]
#[test]
#[ignore = "requires a packaged D3D12 runtime and a disposable copy of a recorded cache"]
fn fresh_setup_and_offline_preparation() {
    let root = PathBuf::from(std::env::var_os("REVIVE_PREP_TEST_ROOT").unwrap());
    assert_eq!(crate::settings::local_appdata(), root);
    assert!(root.is_absolute() && root.starts_with(std::env::temp_dir()));
    assert!(!crate::settings::app_dir().exists());
    crate::window::SHOT.store(true, Ordering::Relaxed);
    let mut c = Core::new(Arc::new(|| {}));
    c.user.game_exe = Some(PathBuf::from(std::env::var_os("REVIVE_PREP_TEST_GAME").unwrap()));
    c.user.runtime_exe = Some(PathBuf::from(std::env::var_os("REVIVE_PREP_TEST_RUNTIME").unwrap()));
    c.rederive();
    assert!(c.data_dir().starts_with(&root));
    assert!(c.blockers().is_empty(), "{:?}", c.blockers());
    assert!(first_tune(&c.hw, &c.user, &c.state, &c.d).is_some());
    c.user.skip_first_tune = true;
    assert!(first_tune(&c.hw, &c.user, &c.state, &c.d).is_none());
    c.user.skip_first_tune = false;
    c.user.stream_budget = BudgetChoice::Custom;
    assert!(first_tune(&c.hw, &c.user, &c.state, &c.d).is_none());
    c.user.stream_budget = BudgetChoice::Auto;
    assert!(c.settings_for_play());
    assert!(c.user.detected_at.is_some());
    let pick = crate::recommend::auto_tune(&c.hw, &c.d.facts);
    assert_eq!(c.user.console, if pick.series_s { ConsoleChoice::SeriesS } else { ConsoleChoice::SeriesX });
    let ini = crate::gamesettings::load_settings(&c.data_dir());
    for (key, value) in &pick.settings {
        assert_eq!(ini.get(key), Some(*value), "{key}");
    }
    assert_eq!(c.user.frame_rate, pick.fps);
    assert!(crate::commands::settings::view(&mut c)["tune"]["changes"].as_array().unwrap().is_empty());
    println!("Automatic settings {:?} at {} fps", pick.settings, pick.fps);
    let data = c.data_dir();
    c.game_page.propose(&data, "resolution", "1280x720");
    assert!(c.settings_for_play());
    assert_eq!(crate::gamesettings::load_settings(&data).get("resolution"), Some("1280x720"));
    c.user.game_cache_dir = Some(root.join("test-cache"));
    c.persist();
    assert!(c.pipeline_folder().starts_with(&root));
    let before = crate::commands::warmup::view(&mut c);
    assert_eq!(before["prep"]["available"], true, "{}", before["prep"]);
    c.game_page.propose(&data, "resolution", "1664x936");
    let refused = crate::commands::warmup::prepare(&mut c, false, true);
    assert!(refused.get("play_job_id").is_none());
    assert!(c.game_page.dirty());
    c.game_page.revert();
    let accepted = crate::commands::warmup::prepare(&mut c, false, true);
    let id = accepted["play_job_id"].as_u64().unwrap();
    assert!(id > 0);
    assert_eq!(accepted["prep"]["job_id"], id);
    assert!(crate::commands::warmup::view(&mut c).get("play_job_id").is_none());
    assert!(!c.blockers().is_empty() || !c.preparing());
    let start = Instant::now();
    while c.preparing() && start.elapsed().as_secs() < 180 {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let outcome = c.preparation.view();
    println!("Preparation outcome {outcome}");
    assert_eq!(outcome["phase"], "done");
    assert!(c.blockers().is_empty());
    assert!(crate::commands::warmup::claim_play(&mut c, id + 1).is_err());
    let settings = crate::gamesettings::settings_path(&data);
    let original = std::fs::read(&settings).unwrap();
    std::fs::write(&settings, "resolution=1664x936").unwrap();
    assert!(crate::commands::warmup::claim_play(&mut c, id).unwrap_err().contains("settings or cache changed"));
    std::fs::write(&settings, original).unwrap();
    assert!(crate::commands::warmup::claim_play(&mut c, id).is_err());
    assert_eq!(c.state.launches, 0);
}
