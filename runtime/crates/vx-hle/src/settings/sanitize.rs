//! Startup sanitizer for `settings.ini` files copied from foreign forks or
//! across machines with different GPU vendors.
//!
//! When users copy an existing save folder into `%LOCALAPPDATA%\ReVIve\data\<id>`,
//! the accompanying `settings.ini` often carries foreign keys, extreme `[untested]`
//! overrides (`ultra` / `vrs_enabled = off`), `ray_reconstruction = on`, or
//! vendor-specific settings (`upscaler = dlss`, `reflex = on`, `antilag2 = on`)
//! from another PC. This module detects unstamped foreign configs and vendor
//! mismatches deterministically, backs up the original raw bytes before making
//! any repair (`settings.before-revive.bak` on first repair, else
//! `settings.before-revive.last.bak`), stamps Project ReVIve provenance, and
//! writes the sanitized file atomically before runtime settings are parsed.

use std::path::Path;
use std::sync::OnceLock;

use vx_game::settings::{Page, SETTINGS, Setting};

use super::file;
use super::{LAYER_KEYS, parse, save};

/// Shared provenance header written on line 1 of Project ReVIve `settings.ini` files.
pub const STAMP_HEADER: &str = "; Project ReVIve settings (schema = 1)";

const STAMP_NEEDLE: &str = "project revive settings (schema =";

/// Outcome of [`sanitize_settings_text`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizeResult {
    /// Resulting INI text (with provenance stamp and `revive_vendor` when modified or unstamped).
    pub text: String,
    /// Whether the input already carried a Project ReVIve stamp (`; Project ReVIve settings (schema = ...)`
    /// or a non-empty `revive_vendor = ...` entry).
    pub had_revive_stamp: bool,
    /// Whether any actual setting values, foreign keys, or stray lines were repaired.
    pub repaired: bool,
    /// Whether the file needs to be saved on disk only to record the ReVIve provenance stamp
    /// or update `revive_vendor` (without creating a `.before-revive.bak` backup).
    pub needs_stamp_save: bool,
    /// Unknown / foreign `key = value` lines removed.
    pub foreign_keys_removed: usize,
    /// Malformed non-INI lines removed during foreign file repair.
    pub strays_removed: usize,
    /// `[untested]` overrides reset to console parity (`default`, or `medium` for Series S GI).
    pub untested_reset: usize,
    /// Invalid `[picture]` values reset to `default`.
    pub invalid_values_reset: usize,
    /// Whether `ray_reconstruction = on` in an unstamped foreign file was reset to `off`.
    pub ray_reconstruction_reset: bool,
    /// Whether `ray_regeneration = on` in an unstamped foreign file was reset to `off`.
    pub ray_regeneration_reset: bool,
    /// GPU vendor compatibility adjustments applied.
    pub vendor_adjustments: usize,
}

/// Maps a PCI vendor ID to its canonical `revive_vendor` identifier.
pub(super) fn vendor_from_pci_id(vendor_id: u32) -> Option<&'static str> {
    match vendor_id {
        0x10DE => Some("nvidia"),
        0x1002 => Some("amd"),
        0x8086 => Some("intel"),
        _ => None,
    }
}

/// Detects the primary hardware GPU vendor (`"nvidia"`, `"amd"`, `"intel"`) via DXGI,
/// matching the high-performance adapter preference used by host device creation.
pub(super) fn detect_gpu_vendor() -> Option<&'static str> {
    static VENDOR: OnceLock<Option<&'static str>> = OnceLock::new();
    *VENDOR.get_or_init(query_dxgi_vendor)
}

#[cfg(windows)]
fn query_dxgi_vendor() -> Option<&'static str> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, CreateDXGIFactory2, DXGI_ADAPTER_DESC1, DXGI_ADAPTER_FLAG_SOFTWARE,
        DXGI_CREATE_FACTORY_FLAGS, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IDXGIAdapter1,
        IDXGIFactory1, IDXGIFactory6,
    };

    let is_hardware = |d: &DXGI_ADAPTER_DESC1| {
        d.VendorId != 0
            && d.VendorId != 0x1414
            && (d.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) == 0
    };

    // Prefer high-performance hardware adapter ordering (`IDXGIFactory6`), preferring
    // discrete VRAM (`DedicatedVideoMemory > 0`) on hybrid iGPU + dGPU systems.
    // SAFETY: standard DXGI factory creation and adapter enumeration with read-only `GetDesc1`.
    if let Ok(factory) = unsafe { CreateDXGIFactory2::<IDXGIFactory6>(DXGI_CREATE_FACTORY_FLAGS(0)) }
    {
        let mut fallback_hw: Option<u32> = None;
        for idx in 0.. {
            // SAFETY: enumerating a live factory until `DXGI_ERROR_NOT_FOUND`.
            let Ok(adapter) = (unsafe {
                factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(
                    idx,
                    DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
                )
            }) else {
                break;
            };
            // SAFETY: querying adapter descriptor on a valid `IDXGIAdapter1`.
            let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
                continue;
            };
            if !is_hardware(&desc) {
                continue;
            }
            if desc.DedicatedVideoMemory > 0 {
                if let Some(v) = vendor_from_pci_id(desc.VendorId) {
                    return Some(v);
                }
            }
            if fallback_hw.is_none() {
                fallback_hw = Some(desc.VendorId);
            }
        }
        if let Some(vid) = fallback_hw.and_then(vendor_from_pci_id) {
            return Some(vid);
        }
    }

    // Fallback to `IDXGIFactory1::EnumAdapters1`, picking the hardware adapter
    // with the largest dedicated video memory.
    // SAFETY: standard DXGI 1.1 factory enumeration.
    let factory = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }.ok()?;
    let mut best: Option<(usize, u32)> = None;
    for idx in 0.. {
        // SAFETY: enumerating until `DXGI_ERROR_NOT_FOUND`.
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(idx) }) else {
            break;
        };
        // SAFETY: querying descriptor on a valid `IDXGIAdapter1`.
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        if !is_hardware(&desc) {
            continue;
        }
        if vendor_from_pci_id(desc.VendorId).is_some()
            && best.is_none_or(|(mem, _)| desc.DedicatedVideoMemory > mem)
        {
            best = Some((desc.DedicatedVideoMemory, desc.VendorId));
        }
    }
    best.and_then(|(_, vid)| vendor_from_pci_id(vid))
}

#[cfg(not(windows))]
fn query_dxgi_vendor() -> Option<&'static str> {
    None
}

fn normalize_vendor(vendor: Option<&str>) -> Option<&'static str> {
    match vendor.map(str::trim)?.to_ascii_lowercase().as_str() {
        "" | "default" => None,
        "nvidia" => Some("nvidia"),
        "amd" => Some("amd"),
        "intel" => Some("intel"),
        _ => Some("other"),
    }
}

fn section_header_name(line: &str) -> Option<&str> {
    let t = line.trim();
    if !t.starts_with('[') {
        return None;
    }
    let before_comment = t.split([';', '#']).next().unwrap_or("").trim();
    before_comment.strip_prefix('[')?.strip_suffix(']').map(str::trim)
}

fn is_known_section(name: &str) -> bool {
    name.eq_ignore_ascii_case("picture")
        || name.eq_ignore_ascii_case("untested")
        || name.eq_ignore_ascii_case("layer")
}

fn canonical_entry(line: &str) -> Option<(&'static str, &str)> {
    let (raw_key, raw_val) = file::entry(line)?;
    let mapped = vx_game::settings::renamed_key(raw_key).unwrap_or(raw_key);
    if let Some(&lk) = LAYER_KEYS.iter().find(|&&k| k == mapped) {
        return Some((lk, raw_val));
    }
    if let Some(s) = SETTINGS.iter().find(|s| s.key == mapped) {
        return Some((s.key, raw_val));
    }
    None
}

fn find_setting(key: &str) -> Option<&'static Setting> {
    SETTINGS.iter().find(|s| s.key == key)
}

/// Resolves the current effective choice text (`"default"` or `choice.text`) for `key`
/// from its last occurrence in `lines`, or `None` if `key` is absent or invalid.
fn current_choice(lines: &[String], key: &str) -> Option<&'static str> {
    let def = find_setting(key)?;
    let raw = last_raw_value(lines, key)?;
    match parse(def, raw)? {
        None => Some("default"),
        Some(idx) => Some(def.choices[idx].text),
    }
}

fn last_raw_value<'a>(lines: &'a [String], key: &str) -> Option<&'a str> {
    lines.iter().rev().find_map(|l| {
        let (k, v) = canonical_entry(l)?;
        (k == key).then_some(v)
    })
}

fn format_with_inline_comment(old_line: &str, key: &str, value: &str) -> String {
    match file::inline_comment(old_line) {
        Some(comment) => format!("{key} = {value} {comment}"),
        None => format!("{key} = {value}"),
    }
}

/// Updates all existing lines for `key` to `value` (preserving inline comments),
/// or inserts `key = value` into `section_name` (creating `[section_name]` if absent).
fn set_in_section(lines: &mut Vec<String>, key: &str, value: &str, section_name: &str) {
    let mut updated = false;
    for line in lines.iter_mut() {
        if canonical_entry(line).is_some_and(|(k, _)| k == key) {
            *line = format_with_inline_comment(line, key, value);
            updated = true;
        }
    }
    if updated {
        return;
    }
    let formatted = format!("{key} = {value}");
    if let Some(start) = lines
        .iter()
        .position(|l| section_header_name(l).is_some_and(|s| s.eq_ignore_ascii_case(section_name)))
    {
        let end = lines[start + 1..]
            .iter()
            .position(|l| section_header_name(l).is_some())
            .map_or(lines.len(), |n| start + 1 + n);
        let after = (start + 1..end)
            .rev()
            .find(|&i| file::entry(&lines[i]).is_some())
            .unwrap_or(start);
        lines.insert(after + 1, formatted);
    } else {
        if lines.last().is_some_and(|l| !l.trim().is_empty()) {
            lines.push(String::new());
        }
        lines.push(format!("[{section_name}]"));
        lines.push(formatted);
    }
}

fn collapse_blank_runs(lines: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut prev_blank = true; // also strips leading blank lines
    for line in lines {
        let blank = line.trim().is_empty();
        if blank && prev_blank {
            continue;
        }
        out.push(if blank { String::new() } else { line });
        prev_blank = blank;
    }
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    out
}

/// Pure, deterministic sanitizer for `settings.ini` text.
pub fn sanitize_settings_text(
    text: &str,
    gpu_vendor: Option<&str>,
    series_s: bool,
) -> SanitizeResult {
    let body = text.trim_start_matches('\u{FEFF}');
    let host_vendor = normalize_vendor(gpu_vendor);

    let mut has_stamp_comment = false;
    let mut recorded_vendor_raw: Option<String> = None;
    let mut unknown_keys = 0usize;
    let mut strays = 0usize;
    let mut non_default_untested = 0usize;
    let mut invalid_values = 0usize;

    for raw_line in body.lines() {
        let t = raw_line.trim();
        if t.is_empty() {
            continue;
        }
        if t.starts_with([';', '#']) {
            if t.to_ascii_lowercase().contains(STAMP_NEEDLE) {
                has_stamp_comment = true;
            }
            continue;
        }
        if section_header_name(raw_line).is_some() {
            continue;
        }
        let Some((raw_key, raw_val)) = file::entry(raw_line) else {
            strays += 1;
            continue;
        };
        let key = vx_game::settings::renamed_key(raw_key).unwrap_or(raw_key);
        if LAYER_KEYS.contains(&key) {
            if key == "revive_vendor" && !raw_val.is_empty() {
                recorded_vendor_raw = Some(raw_val.to_owned());
            }
            continue;
        }
        let Some(setting) = find_setting(key) else {
            unknown_keys += 1;
            continue;
        };
        let is_valid = parse(setting, raw_val).is_some();
        if !is_valid {
            invalid_values += 1;
        }
        if setting.page == Page::Untested {
            let is_series_s_gi = series_s
                && setting.key == "global_illumination_quality"
                && raw_val.eq_ignore_ascii_case("medium");
            if !raw_val.eq_ignore_ascii_case("default") && !is_series_s_gi {
                non_default_untested += 1;
            }
        }
    }

    let had_revive_stamp = has_stamp_comment || recorded_vendor_raw.is_some();
    let file_vendor = match normalize_vendor(recorded_vendor_raw.as_deref()) {
        Some(v @ ("nvidia" | "amd" | "intel")) => Some(v),
        _ => None,
    };

    // Normalize any legacy renamed option keys up front, matching `File::parse`.
    let mut lines: Vec<String> = body
        .lines()
        .map(|l| {
            match file::entry(l)
                .and_then(|(k, _)| vx_game::settings::renamed_key(k).map(|new| (k, new)))
            {
                Some((old, new)) => l.replacen(old, new, 1),
                None => l.to_owned(),
            }
        })
        .collect();

    let mut foreign_keys_removed = 0usize;
    let mut strays_removed = 0usize;
    let mut untested_reset = 0usize;
    let mut invalid_values_reset = 0usize;
    let mut ray_reconstruction_reset = false;
    let mut ray_regeneration_reset = false;
    let mut vendor_adjustments = 0usize;

    let unstamped_ray_denoiser_on = !had_revive_stamp
        && (current_choice(&lines, "ray_reconstruction") == Some("on")
            || current_choice(&lines, "ray_regeneration") == Some("on"));
    let do_foreign_repair = !had_revive_stamp
        && (unknown_keys > 0
            || non_default_untested > 0
            || invalid_values > 0
            || strays > 0
            || unstamped_ray_denoiser_on);

    if do_foreign_repair {
        // 1. Strip unknown/foreign key lines and stray malformed lines.
        let mut kept = Vec::with_capacity(lines.len());
        for line in lines {
            let t = line.trim();
            if t.is_empty() || t.starts_with([';', '#']) || section_header_name(&line).is_some() {
                kept.push(line);
                continue;
            }
            if file::entry(&line).is_none() {
                strays_removed += 1;
                continue;
            }
            if canonical_entry(&line).is_none() {
                foreign_keys_removed += 1;
                continue;
            }
            kept.push(line);
        }

        // Strip empty foreign sections left behind (e.g. `[controller]`).
        let mut stripped_sections = Vec::with_capacity(kept.len());
        let mut i = 0usize;
        while i < kept.len() {
            if let Some(sec) = section_header_name(&kept[i])
                && !is_known_section(sec)
            {
                let next_sec = kept[i + 1..]
                    .iter()
                    .position(|l| section_header_name(l).is_some())
                    .map_or(kept.len(), |n| i + 1 + n);
                let has_entries = kept[i + 1..next_sec].iter().any(|l| file::entry(l).is_some());
                if !has_entries {
                    i = next_sec;
                    continue;
                }
            }
            stripped_sections.push(kept[i].clone());
            i += 1;
        }
        lines = stripped_sections;

        // 2 & 3. Reset all `[untested]` keys to `default` (or `medium` for Series S GI)
        // and reset any `[picture]` key with an invalid value to `default`.
        let mut saw_gi = false;
        for line in &mut lines {
            let Some((key, val)) = canonical_entry(line) else {
                continue;
            };
            let Some(setting) = find_setting(key) else {
                continue;
            };
            match setting.page {
                Page::Untested => {
                    if setting.key == "global_illumination_quality" {
                        saw_gi = true;
                    }
                    let target = if series_s && setting.key == "global_illumination_quality" {
                        "medium"
                    } else {
                        "default"
                    };
                    if !val.eq_ignore_ascii_case(target) {
                        if !val.eq_ignore_ascii_case("default") {
                            untested_reset += 1;
                        }
                        *line = format_with_inline_comment(line, setting.key, target);
                    }
                }
                Page::Picture => {
                    if parse(setting, val).is_none() {
                        invalid_values_reset += 1;
                        *line = format_with_inline_comment(line, setting.key, "default");
                    }
                }
            }
        }
        if series_s && !saw_gi {
            set_in_section(&mut lines, "global_illumination_quality", "medium", "untested");
        }

        // 4. Reset `ray_reconstruction = on` and `ray_regeneration = on` in unstamped foreign files to `off`.
        if current_choice(&lines, "ray_reconstruction") == Some("on") {
            set_in_section(&mut lines, "ray_reconstruction", "off", "picture");
            ray_reconstruction_reset = true;
        }
        if current_choice(&lines, "ray_regeneration") == Some("on") {
            set_in_section(&mut lines, "ray_regeneration", "off", "picture");
            ray_regeneration_reset = true;
        }

        lines = collapse_blank_runs(lines);
    }

    // GPU Vendor Compatibility Guard (runs on EVERY file whenever `gpu_vendor` is known).
    match host_vendor {
        Some("amd") => {
            let up = current_choice(&lines, "upscaler");
            if up == Some("dlss")
                || (up == Some("xess") && matches!(file_vendor, Some("nvidia" | "intel")))
            {
                set_in_section(&mut lines, "upscaler", "fsr", "picture");
                vendor_adjustments += 1;
            }
            if current_choice(&lines, "frame_generator") == Some("dlss") {
                set_in_section(&mut lines, "frame_generator", "fsr", "picture");
                vendor_adjustments += 1;
            }
            if current_choice(&lines, "ray_reconstruction") == Some("on") {
                set_in_section(&mut lines, "ray_reconstruction", "off", "picture");
                vendor_adjustments += 1;
            }
            if last_raw_value(&lines, "reflex").is_some_and(|raw| {
                !raw.eq_ignore_ascii_case("off")
                    && raw != "0"
                    && !raw.eq_ignore_ascii_case("default")
            }) {
                set_in_section(&mut lines, "reflex", "off", "picture");
                vendor_adjustments += 1;
            }
        }
        Some("nvidia") => {
            if current_choice(&lines, "antilag2") == Some("on") {
                set_in_section(&mut lines, "antilag2", "off", "picture");
                vendor_adjustments += 1;
            }
            if current_choice(&lines, "ray_regeneration") == Some("on") {
                set_in_section(&mut lines, "ray_regeneration", "off", "picture");
                vendor_adjustments += 1;
            }
            if matches!(file_vendor, Some("amd" | "intel"))
                && matches!(current_choice(&lines, "upscaler"), Some("fsr" | "xess"))
            {
                set_in_section(&mut lines, "upscaler", "default", "picture");
                vendor_adjustments += 1;
                if current_choice(&lines, "frame_generator").is_some_and(|c| c != "default") {
                    set_in_section(&mut lines, "frame_generator", "default", "picture");
                    vendor_adjustments += 1;
                } else if last_raw_value(&lines, "frame_generator").is_none() {
                    set_in_section(&mut lines, "frame_generator", "default", "picture");
                }
                if current_choice(&lines, "reflex") != Some("on") {
                    set_in_section(&mut lines, "reflex", "on", "picture");
                    vendor_adjustments += 1;
                }
            }
        }
        Some("intel") => {
            if current_choice(&lines, "upscaler") == Some("dlss") {
                set_in_section(&mut lines, "upscaler", "default", "picture");
                vendor_adjustments += 1;
            }
            if current_choice(&lines, "frame_generator") == Some("dlss") {
                set_in_section(&mut lines, "frame_generator", "default", "picture");
                vendor_adjustments += 1;
            }
            if current_choice(&lines, "ray_reconstruction") == Some("on") {
                set_in_section(&mut lines, "ray_reconstruction", "off", "picture");
                vendor_adjustments += 1;
            }
            if current_choice(&lines, "ray_regeneration") == Some("on") {
                set_in_section(&mut lines, "ray_regeneration", "off", "picture");
                vendor_adjustments += 1;
            }
            if matches!(current_choice(&lines, "reflex"), Some("on" | "boost"))
                || last_raw_value(&lines, "reflex")
                    .is_some_and(|r| r.eq_ignore_ascii_case("on + boost"))
            {
                set_in_section(&mut lines, "reflex", "off", "picture");
                vendor_adjustments += 1;
            }
            if current_choice(&lines, "antilag2") == Some("on") {
                set_in_section(&mut lines, "antilag2", "off", "picture");
                vendor_adjustments += 1;
            }
        }
        _ => {}
    }

    let repaired = foreign_keys_removed > 0
        || strays_removed > 0
        || untested_reset > 0
        || invalid_values_reset > 0
        || ray_reconstruction_reset
        || ray_regeneration_reset
        || vendor_adjustments > 0;

    let vendor_to_write = match host_vendor {
        Some(v) => Some(v),
        None if recorded_vendor_raw.is_none() => Some("default"),
        None => None,
    };
    let vendor_needs_update = match vendor_to_write {
        Some(target) => !recorded_vendor_raw
            .as_deref()
            .is_some_and(|cur| cur.eq_ignore_ascii_case(target)),
        None => false,
    };
    let needs_stamp_save = !has_stamp_comment || vendor_needs_update;

    if !repaired && !needs_stamp_save {
        let mut unchanged = lines.join("\n");
        if !unchanged.is_empty() {
            unchanged.push('\n');
        }
        return SanitizeResult {
            text: unchanged,
            had_revive_stamp,
            repaired: false,
            needs_stamp_save: false,
            foreign_keys_removed,
            strays_removed,
            untested_reset,
            invalid_values_reset,
            ray_reconstruction_reset,
            ray_regeneration_reset,
            vendor_adjustments,
        };
    }

    if !has_stamp_comment {
        lines.insert(0, STAMP_HEADER.to_owned());
    }
    if let Some(target_vendor) = vendor_to_write {
        set_in_section(&mut lines, "revive_vendor", target_vendor, "layer");
    }

    let mut out = lines.join("\n");
    out.push('\n');

    SanitizeResult {
        text: out,
        had_revive_stamp,
        repaired,
        needs_stamp_save,
        foreign_keys_removed,
        strays_removed,
        untested_reset,
        invalid_values_reset,
        ray_reconstruction_reset,
        ray_regeneration_reset,
        vendor_adjustments,
    }
}

/// Builds a fresh default `settings.ini` stamped for `gpu_vendor`.
fn default_text_for_vendor(gpu_vendor: Option<&str>) -> String {
    let base = file::default_text();
    match normalize_vendor(gpu_vendor) {
        Some(v) => sanitize_settings_text(&base, Some(v), false).text,
        None => base,
    }
}

/// Loads `settings.ini` from `path` (creating it from [`file::default_text`] if
/// missing), sanitizes foreign/copied files and cross-vendor GPU mismatches,
/// writes `settings.before-revive.bak` (or `settings.before-revive.last.bak` if
/// the initial backup already exists) before atomically saving repairs, and
/// returns the sanitized UTF-8 text ready for runtime option parsing.
pub(super) fn sanitize_loaded_file(
    path: &Path,
    gpu_vendor: Option<&str>,
    series_s: bool,
) -> String {
    let raw_bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let text = default_text_for_vendor(gpu_vendor);
            match save(path, &text) {
                Ok(()) => println!(
                    "settings       {} written with its defaults",
                    path.display()
                ),
                Err(e) => tracing::warn!(
                    "settings: {} not written ({e}), the defaults are used",
                    path.display()
                ),
            }
            return text;
        }
        Err(e) => {
            tracing::warn!(
                "settings: {} not read ({e}), the defaults are used",
                path.display()
            );
            return String::new();
        }
    };

    let decoded = crate::modules::gameinput::mouse::decode_controls(&raw_bytes);
    let text = decoded.strip_prefix('\u{FEFF}').unwrap_or(&decoded);
    let result = sanitize_settings_text(text, gpu_vendor, series_s);

    if result.repaired {
        let first_bak = path.with_file_name("settings.before-revive.bak");
        let bak_path = if first_bak.exists() {
            path.with_file_name("settings.before-revive.last.bak")
        } else {
            first_bak
        };
        let bak_name = bak_path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        match std::fs::write(&bak_path, &raw_bytes) {
            Ok(()) => {
                if let Err(e) = save(path, &result.text) {
                    tracing::warn!(
                        "settings: {} sanitized in memory, but saving failed ({e})",
                        path.display()
                    );
                }
            }
            Err(e) => {
                tracing::warn!(
                    "settings: backup {} could not be written ({e}); applying sanitized settings in memory without overwriting {}",
                    bak_path.display(),
                    path.display()
                );
            }
        }
        let msg = format!(
            "settings: repaired {} (foreign keys removed: {}, untested overrides reset to console parity: {}, invalid values reset: {}, strays removed: {}, ray_reconstruction reset: {}, ray_regeneration reset: {}, GPU vendor adjustments: {}; backup: {})",
            path.display(),
            result.foreign_keys_removed,
            result.untested_reset,
            result.invalid_values_reset,
            result.strays_removed,
            if result.ray_reconstruction_reset { "yes" } else { "no" },
            if result.ray_regeneration_reset { "yes" } else { "no" },
            result.vendor_adjustments,
            bak_name
        );
        tracing::warn!("{msg}");
        eprintln!("{msg}");
        return result.text;
    }

    if result.needs_stamp_save
        && let Err(e) = save(path, &result.text)
    {
        tracing::warn!(
            "settings: {} provenance stamp could not be saved ({e})",
            path.display()
        );
    }

    result.text
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn scratch_dir(label: &str) -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "vx-settings-sanitize-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    fn entries_map(text: &str) -> BTreeMap<String, String> {
        let parsed = file::File::parse(text);
        parsed
            .entries()
            .map(|e| (e.key.to_owned(), e.value.to_owned()))
            .collect()
    }

    /// Exact real-world poisoned RTX 5080 `settings.ini`: 28 foreign keys
    /// (including `[controller] controller_vibration_strength = 5`), 21
    /// non-default `[untested]` overrides (`ultra`/`on` + `vrs_enabled = off`),
    /// `ray_reconstruction = on`, and valid user `[picture]` choices.
    const POISONED_RTX_5080_INI: &str = "\
; Copied configuration from another fork
[picture]
resolution = 2560x1440
upscaler = dlss
upscaler_mode = quality
ray_reconstruction = on
motion_blur = off
frame_warp = on
neural_rendering = on
draw_scale = 125%
traffic_density = 150%
crowd_density = 150%
raw_reflections = on
full_reflections = on
panel_scale = 100%
hdr_peak_brightness = 1000
hdr_paper_white = 200
hdr_enabled = on
vram_target_mb = 14336
stream_pool_mb = 8192
shader_threads = 16
async_present = on
low_latency_sleep = on
anisotropic_filtering = 16x
contact_shadows = ultra
ambient_occlusion_mode = rtao
gi_bounce_count = 2
weather_particles = ultra
cloth_physics_rate = 120
debris_persistence = high
foliage_density = 150%
distant_lights_scale = 200%
interior_shadow_cache = on
audio_buffer_ms = 20

[untested]
rt_local_shadows = ultra
rt_lod_light_shadows = on
reflection_quality = ultra
bvh_quality = ultra
volumetrics_raymarch_resolution_unclamped = on
vrs_enabled = off
directional_shadow_quality = ultra
global_illumination_quality = ultra
lighting_quality = ultra
local_shadow_quality = ultra
mirror_quality = ultra
particle_quality = ultra
subsurface_scatter_quality = ultra
tessellation = ultra
volumetrics_quality = ultra
water_quality = ultra
decal_quality = ultra
rt_directional_shadows = ultra
rt_dynamic_shadows = on
shadow_soft_shadows = ultra
volumetrics_lighting_quality = ultra

[controller]
controller_vibration_strength = 5
";

    #[test]
    fn poisoned_rtx_5080_foreign_settings_file_is_backed_up_sanitized_and_stamped() {
        let dir = scratch_dir("poisoned-5080");
        let ini_path = dir.join("settings.ini");
        std::fs::write(&ini_path, POISONED_RTX_5080_INI).unwrap();

        let check = sanitize_settings_text(POISONED_RTX_5080_INI, Some("nvidia"), false);
        assert!(!check.had_revive_stamp);
        assert!(check.repaired);
        assert_eq!(check.foreign_keys_removed, 28);
        assert_eq!(check.untested_reset, 21);
        assert!(check.ray_reconstruction_reset);
        assert_eq!(check.vendor_adjustments, 0);

        let sanitized = sanitize_loaded_file(&ini_path, Some("nvidia"), false);
        let bak_path = dir.join("settings.before-revive.bak");
        assert!(bak_path.is_file(), "original file must be backed up first");
        assert_eq!(
            std::fs::read_to_string(&bak_path).unwrap(),
            POISONED_RTX_5080_INI
        );

        let on_disk = std::fs::read_to_string(&ini_path).unwrap();
        assert_eq!(on_disk, sanitized);
        assert!(
            on_disk.starts_with("; Project ReVIve settings (schema = 1)\n"),
            "missing provenance header:\n{on_disk}"
        );
        assert!(
            !on_disk.contains("[controller]"),
            "empty foreign [controller] section must be stripped:\n{on_disk}"
        );

        let parsed = file::File::parse(&on_disk);
        assert_eq!(parsed.strays().count(), 0);
        for e in parsed.entries() {
            assert!(
                LAYER_KEYS.contains(&e.key) || SETTINGS.iter().any(|s| s.key == e.key),
                "foreign key `{}` survived sanitization",
                e.key
            );
        }

        let map = entries_map(&on_disk);
        // Valid user [picture] settings preserved.
        assert_eq!(map.get("resolution").map(String::as_str), Some("2560x1440"));
        assert_eq!(map.get("upscaler").map(String::as_str), Some("dlss"));
        assert_eq!(map.get("upscaler_mode").map(String::as_str), Some("quality"));
        assert_eq!(map.get("motion_blur").map(String::as_str), Some("off"));
        // Foreign RR reset to off.
        assert_eq!(map.get("ray_reconstruction").map(String::as_str), Some("off"));
        // Provenance vendor recorded.
        assert_eq!(map.get("revive_vendor").map(String::as_str), Some("nvidia"));
        // Every [untested] entry reset to default.
        for s in SETTINGS.iter().filter(|s| s.page == Page::Untested) {
            if let Some(v) = map.get(s.key) {
                assert_eq!(v, "default", "[untested] key `{}` was not reset", s.key);
            }
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn revive_stamped_file_preserves_intentional_untested_and_rr_choices() {
        let dir = scratch_dir("stamped-keeps-untested");
        let ini_path = dir.join("settings.ini");
        let stamped = "\
; Project ReVIve settings (schema = 1)

[picture]
resolution = 2560x1440
upscaler = dlss
ray_reconstruction = on

[untested]
reflection_quality = ultra
vrs_enabled = off

[layer]
revive_vendor = nvidia
";
        std::fs::write(&ini_path, stamped).unwrap();

        let check = sanitize_settings_text(stamped, Some("nvidia"), false);
        assert!(check.had_revive_stamp);
        assert!(!check.repaired);
        assert!(!check.needs_stamp_save);

        let loaded = sanitize_loaded_file(&ini_path, Some("nvidia"), false);
        assert!(!dir.join("settings.before-revive.bak").exists());
        let map = entries_map(&loaded);
        assert_eq!(map.get("reflection_quality").map(String::as_str), Some("ultra"));
        assert_eq!(map.get("vrs_enabled").map(String::as_str), Some("off"));
        assert_eq!(map.get("ray_reconstruction").map(String::as_str), Some("on"));
        assert_eq!(map.get("revive_vendor").map(String::as_str), Some("nvidia"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn copying_revive_stamped_nvidia_file_to_amd_adapts_vendor_settings_and_preserves_first_backup() {
        let dir = scratch_dir("nvidia-to-amd");
        let ini_path = dir.join("settings.ini");
        let first_bak = dir.join("settings.before-revive.bak");
        std::fs::write(&first_bak, "original pre-revive bytes").unwrap();

        let nvidia_stamped = "\
; Project ReVIve settings (schema = 1)

[picture]
resolution = 2560x1440
upscaler = dlss
upscaler_mode = quality
frame_generator = dlss
reflex = on
ray_reconstruction = on
motion_blur = off

[untested]
reflection_quality = high

[layer]
revive_vendor = nvidia
";
        std::fs::write(&ini_path, nvidia_stamped).unwrap();

        let loaded = sanitize_loaded_file(&ini_path, Some("amd"), false);
        // First pre-ReVIve backup is never overwritten; second backup goes to `.last.bak`.
        assert_eq!(
            std::fs::read_to_string(&first_bak).unwrap(),
            "original pre-revive bytes"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("settings.before-revive.last.bak")).unwrap(),
            nvidia_stamped
        );

        let map = entries_map(&loaded);
        assert_eq!(map.get("upscaler").map(String::as_str), Some("fsr"));
        assert_eq!(map.get("frame_generator").map(String::as_str), Some("fsr"));
        assert_eq!(map.get("reflex").map(String::as_str), Some("off"));
        assert_eq!(map.get("ray_reconstruction").map(String::as_str), Some("off"));
        assert_eq!(map.get("revive_vendor").map(String::as_str), Some("amd"));
        // Other user choices (including stamped [untested] choice) remain intact!
        assert_eq!(map.get("resolution").map(String::as_str), Some("2560x1440"));
        assert_eq!(map.get("upscaler_mode").map(String::as_str), Some("quality"));
        assert_eq!(map.get("motion_blur").map(String::as_str), Some("off"));
        assert_eq!(map.get("reflection_quality").map(String::as_str), Some("high"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn vendor_guard_covers_amd_to_nvidia_and_nvidia_to_intel_migrations() {
        let amd_file = "\
; Project ReVIve settings (schema = 1)
[picture]
upscaler = fsr
frame_generator = fsr
ray_regeneration = on
antilag2 = on
reflex = off
[layer]
revive_vendor = amd
";
        let on_nvidia = sanitize_settings_text(amd_file, Some("nvidia"), false);
        assert!(on_nvidia.repaired);
        let nv_map = entries_map(&on_nvidia.text);
        assert_eq!(nv_map.get("antilag2").map(String::as_str), Some("off"));
        assert_eq!(nv_map.get("ray_regeneration").map(String::as_str), Some("off"));
        assert_eq!(nv_map.get("upscaler").map(String::as_str), Some("default"));
        assert_eq!(nv_map.get("frame_generator").map(String::as_str), Some("default"));
        assert_eq!(nv_map.get("reflex").map(String::as_str), Some("on"));
        assert_eq!(nv_map.get("revive_vendor").map(String::as_str), Some("nvidia"));

        let nv_file = "\
; Project ReVIve settings (schema = 1)
[picture]
upscaler = dlss
frame_generator = dlss
ray_reconstruction = on
ray_regeneration = on
reflex = boost
antilag2 = on
[layer]
revive_vendor = nvidia
";
        let on_intel = sanitize_settings_text(nv_file, Some("intel"), false);
        assert!(on_intel.repaired);
        let intel_map = entries_map(&on_intel.text);
        assert_eq!(intel_map.get("upscaler").map(String::as_str), Some("default"));
        assert_eq!(intel_map.get("frame_generator").map(String::as_str), Some("default"));
        assert_eq!(intel_map.get("ray_reconstruction").map(String::as_str), Some("off"));
        assert_eq!(intel_map.get("ray_regeneration").map(String::as_str), Some("off"));
        assert_eq!(intel_map.get("reflex").map(String::as_str), Some("off"));
        assert_eq!(intel_map.get("antilag2").map(String::as_str), Some("off"));
        assert_eq!(intel_map.get("revive_vendor").map(String::as_str), Some("intel"));
    }

    #[test]
    fn fresh_vendor_defaults_and_cross_vendor_ray_regeneration_adaptation() {
        for v in ["nvidia", "amd", "intel"] {
            let fresh = default_text_for_vendor(Some(v));
            let map = entries_map(&fresh);
            assert_eq!(map.get("revive_vendor").map(String::as_str), Some(v));
            // Both ray_reconstruction and ray_regeneration default to opt-in off (`default` -> `Some("off")`).
            assert_eq!(map.get("ray_reconstruction").map(String::as_str), Some("default"));
            assert_eq!(map.get("ray_regeneration").map(String::as_str), Some("default"));
        }

        // Stamped AMD file with ray_regeneration = on stays on AMD, resets on NVIDIA and Intel.
        let amd_stamped = "\
; Project ReVIve settings (schema = 1)
[picture]
upscaler = fsr
ray_regeneration = on
[layer]
revive_vendor = amd
";
        let stay_amd = sanitize_settings_text(amd_stamped, Some("amd"), false);
        assert!(!stay_amd.repaired);
        assert_eq!(
            entries_map(&stay_amd.text).get("ray_regeneration").map(String::as_str),
            Some("on")
        );

        let moved_nv = sanitize_settings_text(amd_stamped, Some("nvidia"), false);
        assert!(moved_nv.repaired);
        assert_eq!(
            entries_map(&moved_nv.text).get("ray_regeneration").map(String::as_str),
            Some("off")
        );

        let moved_intel = sanitize_settings_text(amd_stamped, Some("intel"), false);
        assert!(moved_intel.repaired);
        assert_eq!(
            entries_map(&moved_intel.text).get("ray_regeneration").map(String::as_str),
            Some("off")
        );

        // Unstamped foreign file with ray_regeneration = on resets to off even on AMD.
        let foreign_amd = "[picture]\nupscaler = fsr\nray_regeneration = on\n";
        let cleaned_amd = sanitize_settings_text(foreign_amd, Some("amd"), false);
        assert!(cleaned_amd.repaired);
        assert!(cleaned_amd.ray_regeneration_reset);
        assert_eq!(
            entries_map(&cleaned_amd.text).get("ray_regeneration").map(String::as_str),
            Some("off")
        );
    }

    #[test]
    fn series_s_foreign_repair_sets_global_illumination_to_medium_and_resets_other_untested() {
        let foreign = "\
[picture]
upscaler = fsr
upscaler_mode = bogus_mode
[untested]
global_illumination_quality = ultra
vrs_enabled = off
";
        let res = sanitize_settings_text(foreign, Some("amd"), true);
        assert!(res.repaired);
        assert_eq!(res.invalid_values_reset, 1);
        let map = entries_map(&res.text);
        assert_eq!(map.get("upscaler_mode").map(String::as_str), Some("default"));
        assert_eq!(
            map.get("global_illumination_quality").map(String::as_str),
            Some("medium")
        );
        assert_eq!(map.get("vrs_enabled").map(String::as_str), Some("default"));
    }

    #[test]
    fn pci_vendor_ids_map_to_expected_names() {
        assert_eq!(vendor_from_pci_id(0x10DE), Some("nvidia"));
        assert_eq!(vendor_from_pci_id(0x1002), Some("amd"));
        assert_eq!(vendor_from_pci_id(0x8086), Some("intel"));
        assert_eq!(vendor_from_pci_id(0x1414), None);
    }
}
