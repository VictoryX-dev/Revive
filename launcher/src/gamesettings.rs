//! The game's settings as the runtime keeps them, read and written the way its
//! in-game menu (F10) does:
//!
//! - `<data>\7952987A\settings.ini`: every option of the runtime's `SETTINGS`
//!   table (`runtime/crates/vx-game/src/settings.rs`, compiled into the
//!   launcher as it is, see `main.rs`), under `[picture]` and `[untested]`;
//! - `menu_style.ini` beside it: the menu's look and the start options
//!   ([`START_OPTIONS`], checked against `vx-hle`'s sources by a test).
//!
//! Both are kept as their lines: a changed value replaces its one line, and
//! comments and keys this launcher does not know stay.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub use crate::game_settings_table::{Page, SETTINGS, Setting, When};

/// Shared provenance header written at line 0 of ReVIve's `settings.ini`.
pub const PROVENANCE_STAMP: &str = "; Project ReVIve settings (schema = 1)";

/// Valid `[layer]` keys recognized by ReVIve's runtime and launcher.
pub const LAYER_KEYS: [&str; 3] = ["pipeline_cache_dir", "keep_graphics_pipelines", "revive_vendor"];

/// Canonical `[layer]` `revive_vendor` token for a PCI vendor ID.
pub fn vendor_tag(vendor_id: u32) -> Option<&'static str> {
    match vendor_id {
        crate::hw::VENDOR_NVIDIA => Some("nvidia"),
        crate::hw::VENDOR_AMD => Some("amd"),
        crate::hw::VENDOR_INTEL => Some("intel"),
        _ => None,
    }
}

fn vendor_display(vendor_id: u32) -> &'static str {
    match vendor_id {
        crate::hw::VENDOR_NVIDIA => "NVIDIA",
        crate::hw::VENDOR_AMD => "AMD",
        crate::hw::VENDOR_INTEL => "Intel",
        _ => "default",
    }
}

/// The section of the settings file a page's options are in.
pub fn section(page: Page) -> &'static str {
    match page {
        Page::Picture => "picture",
        Page::Untested => "untested",
    }
}

/// The settings file of a data folder.
pub fn settings_path(data: &Path) -> PathBuf {
    crate::gamedata::title_dir(data).join("settings.ini")
}

// ---------------------------------------------------------------------------
// An ini kept as its lines.

/// A line's key and value, if it is a `key = value` line (value trimmed, without an inline comment).
fn entry(line: &str) -> Option<(&str, &str)> {
    let t = line.trim();
    if t.is_empty() || t.starts_with([';', '#', '[']) {
        return None;
    }
    let (key, value) = t.split_once('=')?;
    let value = value.split([';', '#']).next().unwrap_or("");
    Some((key.trim(), value.trim()))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ini {
    lines: Vec<String>,
}

impl Ini {
    pub fn parse(text: &str) -> Ini {
        Ini {
            lines: text.trim_start_matches('\u{FEFF}').lines().map(str::to_owned).collect(),
        }
    }

    pub fn load(path: &Path) -> Ini {
        Ini::parse(&std::fs::read_to_string(path).unwrap_or_default())
    }

    /// The key's value (its last line, as the runtime reads it).
    pub fn get(&self, key: &str) -> Option<&str> {
        self.lines
            .iter()
            .rev()
            .find_map(|l| entry(l).filter(|(k, _)| *k == key).map(|(_, v)| v))
    }

    /// `key = value` in place of the key's last line; a key the file does not
    /// have goes at the end of its section (a section it does not have at the
    /// end of the file), or at the end without a section.
    pub fn set(&mut self, key: &str, value: &str, section: Option<&str>) {
        let line = format!("{key} = {value}");
        if let Some(i) = self.lines.iter().rposition(|l| entry(l).is_some_and(|(k, _)| k == key)) {
            self.lines[i] = line;
            return;
        }
        let Some(section) = section else {
            self.lines.push(line);
            return;
        };
        let header = format!("[{section}]");
        match self.lines.iter().position(|l| l.trim() == header) {
            Some(start) => {
                let end = self.lines[start + 1..]
                    .iter()
                    .position(|l| l.trim().starts_with('['))
                    .map_or(self.lines.len(), |n| start + 1 + n);
                let after = (start + 1..end)
                    .rev()
                    .find(|&i| entry(&self.lines[i]).is_some())
                    .unwrap_or(start);
                self.lines.insert(after + 1, line);
            }
            None => {
                self.lines.push(String::new());
                self.lines.push(header);
                self.lines.push(line);
            }
        }
    }

    /// Every line of the key taken out.
    pub fn remove(&mut self, key: &str) {
        self.lines.retain(|l| !entry(l).is_some_and(|(k, _)| k == key));
    }

    pub fn text(&self) -> String {
        let mut text = self.lines.join("\n");
        text.push('\n');
        text
    }

    /// Written atomically through a temporary file beside `path` put in its place.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let stem = path.file_name().and_then(|n| n.to_str()).unwrap_or("settings.ini");
        let new = path.with_file_name(format!(".{stem}.{}.{id}.tmp", std::process::id()));
        std::fs::write(&new, self.text())?;
        let res = std::fs::rename(&new, path);
        if res.is_err() {
            let _ = std::fs::remove_file(&new);
        }
        res
    }
}

// ---------------------------------------------------------------------------
// The settings file.

/// The values an option takes, for its help (as the runtime's file comments say them).
pub fn values(setting: &Setting) -> String {
    let numbers: Vec<Option<i64>> = setting
        .choices
        .iter()
        .map(|c| c.text.parse::<i64>().ok().filter(|&n| n as f64 == c.value))
        .collect();
    let consecutive = numbers.len() > 4
        && numbers.iter().all(Option::is_some)
        && numbers.windows(2).all(|w| w[1].unwrap() == w[0].unwrap() + 1);
    if consecutive {
        return format!(
            "default, {} to {}",
            setting.choices[0].text,
            setting.choices[setting.choices.len() - 1].text
        );
    }
    let mut out = String::from("default");
    for c in setting.choices {
        out.push_str(", ");
        out.push_str(c.text);
    }
    out
}

/// When a change takes effect.
pub fn when(when: When) -> String {
    match when {
        When::Now => "Takes effect at once.".into(),
        When::Reset => "Takes effect at once: the title makes its renderer's resources again.".into(),
        When::Start(why) => format!("Takes effect at the next start ({why})."),
    }
}

/// What `default` means for an option: the title's own value, or the runtime's choice for one of its own options.
pub fn default_meaning(s: &Setting) -> String {
    match s.target.layer_default() {
        Some(d) => d.to_owned(),
        None => "the title's own".into(),
    }
}

/// The choice a value in the file stands for: `Some(None)` for `default`,
/// `Some(Some(i))` for the option's i-th choice (by its text or its number),
/// `None` for a value the runtime ignores.
pub fn parse_value(s: &Setting, value: &str) -> Option<Option<usize>> {
    if value.eq_ignore_ascii_case("default") {
        return Some(None);
    }
    if let Some(i) = s.choices.iter().position(|c| c.text.eq_ignore_ascii_case(value)) {
        return Some(Some(i));
    }
    let n = value.parse::<f64>().ok()?;
    s.choices.iter().position(|c| (c.value - n).abs() < 1e-4).map(Some)
}

/// The file as the runtime writes it when there is none: every option at
/// default, with its comment (`vx-hle` `settings::file::default_text`).
pub fn default_text() -> String {
    let mut out = format!("{PROVENANCE_STAMP}\n");
    out.push_str(
        "; The compatibility layer's settings for this title: the title's graphics settings, which the
; console build has no menu for, and the layer's own options.
;
; `default` leaves the title's own value (the layer's, for one of the layer's options): with every key at
; default this file changes nothing. The menu over the game (F10) shows the same options and writes
; each change here at once, keeping these comments. An environment variable that sets the same thing
; (each option's comment names it) wins over this file. Unknown keys and values not listed are
; reported in the log and ignored.
",
    );
    for page in [Page::Picture, Page::Untested] {
        out.push('\n');
        match page {
            Page::Picture => out.push_str("; Settings whose effect was read in the title's code.\n"),
            Page::Untested => out.push_str(
                "; Untested: settings the title reads whose effect on this host is not known. Quality levels:\n\
                 ; low, medium, high, ultra.\n",
            ),
        }
        out.push_str(&format!("[{}]\n", section(page)));
        for s in SETTINGS.iter().filter(|s| s.page == page) {
            out.push('\n');
            out.push_str(&format!("; {}. {}\n", s.label, s.about));
            let mut tail = format!("Values: {}. {}", values(s), when(s.when));
            if let Some(var) = s.env {
                tail.push_str(&format!(" {var} wins over it."));
            }
            out.push_str(&format!("; {tail}\n"));
            out.push_str(&format!("{} = default\n", s.key));
        }
    }
    out.push_str(
        "\n; Layer settings read at startup.\n\
         [layer]\n\
         \n\
         ; Pipeline cache folder. Where compiled pipelines (the driver's blobs) and the lists of the title's\n\
         ; pipelines are kept, in place of the `pipelines` folder of the cache. A path with `;` or `#` in it\n\
         ; cannot be written here (the variable takes any).\n\
         ; Values: default, a folder's path. Takes effect at the next start. REVIVE_PIPELINE_CACHE_DIR wins over it.\n\
         pipeline_cache_dir = default\n\
         \n\
         ; Keep warmed graphics pipelines resident in system RAM. Enable only on PCs with 64 GB\n\
         ; or more of installed system RAM and sufficient commit headroom.\n\
         ; Values: default (off), off, on. Takes effect at the next start. REVIVE_KEEP_GRAPHICS_PIPELINES wins.\n\
         keep_graphics_pipelines = default\n\
         \n\
         ; Hardware vendor this settings file was configured for (nvidia, amd, intel, or default).\n\
         revive_vendor = default\n",
    );
    out
}

fn has_provenance_comment(ini: &Ini) -> bool {
    ini.lines.iter().any(|l| {
        let t = l.trim();
        (t.starts_with(';') || t.starts_with('#'))
            && t.to_ascii_lowercase().contains("project revive settings (schema =")
    })
}

/// Whether `ini` carries ReVIve's provenance stamp or an explicit `revive_vendor` tag.
pub fn has_revive_stamp(ini: &Ini) -> bool {
    has_provenance_comment(ini)
        || ini
            .get("revive_vendor")
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "nvidia" | "amd" | "intel"))
}

/// Ensures `; Project ReVIve settings (schema = 1)` is present at the top of `ini` (inserting at
/// line 0 if missing) and records `revive_vendor` under `[layer]` when `vendor_id` is known.
pub fn stamp_revive_provenance(ini: &mut Ini, vendor_id: u32) {
    if !has_provenance_comment(ini) {
        ini.lines.insert(0, PROVENANCE_STAMP.to_owned());
    }
    if ini.get("pipeline_cache_dir").is_none() {
        ini.set("pipeline_cache_dir", "default", Some("layer"));
    }
    if ini.get("keep_graphics_pipelines").is_none() {
        ini.set("keep_graphics_pipelines", "default", Some("layer"));
    }
    if let Some(v) = vendor_tag(vendor_id) {
        ini.set("revive_vendor", v, Some("layer"));
    } else if ini.get("revive_vendor").is_none() {
        ini.set("revive_vendor", "default", Some("layer"));
    }
}

/// What [`ensure_clean_vendor_settings`] or [`sanitize_settings_file`] did to `<data>\7952987A\settings.ini`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SanitizeOutcome {
    pub seeded_defaults: bool,
    pub sanitized_foreign: bool,
    pub adapted_vendor: bool,
    pub removed_unknown_keys: usize,
    pub reset_untested_keys: usize,
    pub fixed_keys: usize,
    pub backup_path: Option<PathBuf>,
    pub summary: Option<String>,
}

fn find_setting(key: &str) -> Option<&'static Setting> {
    SETTINGS.iter().find(|s| s.key == key)
}

fn is_valid_keep_pipelines(val: &str) -> bool {
    matches!(val.trim().to_ascii_lowercase().as_str(), "default" | "off" | "on")
}

/// Deduplicates repeated `key = value` lines in `ini`, keeping only the last occurrence of each key.
fn deduplicate_entries(ini: &mut Ini) {
    let mut seen = std::collections::HashSet::new();
    let mut keep = vec![true; ini.lines.len()];
    for (idx, line) in ini.lines.iter().enumerate().rev() {
        if let Some((k, _)) = entry(line)
            && !seen.insert(k.to_owned())
        {
            keep[idx] = false;
        }
    }
    let mut it = keep.into_iter();
    ini.lines.retain(|_| it.next().unwrap_or(true));
}

/// Sanitizes an existing `<data_dir>\7952987A\settings.ini` when copied from an earlier or foreign
/// install before hardware-specific adaptation runs. Leaves `revive_vendor = pending` on sanitized
/// foreign files so the next [`ensure_clean_vendor_settings`] call adapts vendor keys to the GPU.
pub fn sanitize_settings_file(data_dir: &Path) -> Result<SanitizeOutcome, String> {
    let path = settings_path(data_dir);
    if !path.is_file() {
        return Ok(SanitizeOutcome::default());
    }
    ensure_clean_vendor_settings_inner(
        data_dir,
        &crate::hw::HardwareInfo::default(),
        &crate::profile::Facts::default(),
        false,
        true,
    )
}

/// Ensures `<data_dir>\7952987A\settings.ini` exists, is free of foreign-fork overrides, and is
/// compatible with this PC's GPU vendor and installed upscaler DLLs.
pub fn ensure_clean_vendor_settings(
    data_dir: &Path,
    hw: &crate::hw::HardwareInfo,
    facts: &crate::profile::Facts,
    series_s: bool,
) -> Result<SanitizeOutcome, String> {
    ensure_clean_vendor_settings_inner(data_dir, hw, facts, series_s, false)
}

fn ensure_clean_vendor_settings_inner(
    data_dir: &Path,
    hw: &crate::hw::HardwareInfo,
    facts: &crate::profile::Facts,
    series_s: bool,
    pending_vendor_on_unknown_hw: bool,
) -> Result<SanitizeOutcome, String> {
    let path = settings_path(data_dir);
    let vendor_id = hw.gpu().map_or(0, |g| g.vendor_id);

    // Case A — No `settings.ini` exists yet: seed built-in per-vendor defaults.
    if !path.exists() {
        let mut ini = Ini::parse(&default_text());
        for (k, v) in crate::recommend::vendor_seed_settings(hw, facts, series_s) {
            if let Some(s) = find_setting(k) {
                ini.set(k, v, Some(section(s.page)));
            }
        }
        stamp_revive_provenance(&mut ini, vendor_id);
        ini.save(&path)
            .map_err(|e| format!("could not write {}: {e}", path.display()))?;
        let summary = match vendor_tag(vendor_id) {
            Some(_) => format!(
                "settings.ini: initialized built-in {} defaults for this PC",
                vendor_display(vendor_id)
            ),
            None => "settings.ini: initialized built-in defaults".to_owned(),
        };
        return Ok(SanitizeOutcome {
            seeded_defaults: true,
            summary: Some(summary),
            ..Default::default()
        });
    }

    let raw_bytes = std::fs::read(&path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let raw_text = String::from_utf8_lossy(&raw_bytes);
    let mut ini = Ini::parse(&raw_text);
    let stamped = has_revive_stamp(&ini);

    // Inspect entries for foreign keys, non-default untested overrides, and invalid values.
    let mut unknown_line_count = 0usize;
    let mut untested_non_default_keys = std::collections::BTreeSet::new();
    let mut invalid_value_count = 0usize;
    for line in &ini.lines {
        if let Some((k, v)) = entry(line) {
            if let Some(s) = find_setting(k) {
                if parse_value(s, v).is_none() {
                    invalid_value_count += 1;
                }
                if s.page == Page::Untested && !v.eq_ignore_ascii_case("default") {
                    untested_non_default_keys.insert(s.key);
                }
            } else if LAYER_KEYS.contains(&k) {
                if k == "keep_graphics_pipelines" && !is_valid_keep_pipelines(v) {
                    invalid_value_count += 1;
                }
            } else {
                unknown_line_count += 1;
            }
        }
    }

    // Case B — Foreign / copied `settings.ini` from another fork.
    if !stamped && (unknown_line_count > 0 || !untested_non_default_keys.is_empty() || invalid_value_count > 0) {
        let bak_primary = path.with_file_name("settings.before-revive.bak");
        let bak_path = if bak_primary.exists() {
            path.with_file_name("settings.before-revive.last.bak")
        } else {
            bak_primary
        };
        std::fs::write(&bak_path, &raw_bytes)
            .map_err(|e| format!("could not write backup {}: {e}", bak_path.display()))?;
        let bak_name = bak_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("settings.before-revive.bak")
            .to_owned();

        // Strip all unknown/foreign key lines and foreign section headers.
        let mut removed_unknown_keys = 0usize;
        ini.lines.retain(|line| {
            let t = line.trim();
            if t.starts_with('[') && t.ends_with(']') {
                let sec = &t[1..t.len() - 1].trim();
                return matches!(*sec, "picture" | "untested" | "layer");
            }
            match entry(line) {
                Some((k, _)) if find_setting(k).is_none() && !LAYER_KEYS.contains(&k) => {
                    removed_unknown_keys += 1;
                    false
                }
                _ => true,
            }
        });
        deduplicate_entries(&mut ini);

        // Reset all Page::Untested keys to "default" (except global_illumination_quality = "medium" on Series S).
        let reset_untested_keys = untested_non_default_keys.len();
        for s in SETTINGS.iter().filter(|s| s.page == Page::Untested) {
            let target = if s.key == "global_illumination_quality" && series_s {
                "medium"
            } else {
                "default"
            };
            if let Some(cur) = ini.get(s.key) {
                if !cur.eq_ignore_ascii_case(target) {
                    ini.set(s.key, target, Some("untested"));
                }
            } else if target != "default" {
                ini.set(s.key, target, Some("untested"));
            }
        }

        // Reset invalid Page::Picture values, reset unstamped ray_reconstruction = "on" -> "off",
        // and apply vendor_seed_settings for vendor-specific keys while preserving valid user [picture] choices.
        let mut fixed_keys = 0usize;
        let mut changed_set = std::collections::BTreeSet::new();
        for s in SETTINGS.iter().filter(|s| s.page == Page::Picture) {
            if let Some(cur) = ini.get(s.key)
                && parse_value(s, cur).is_none()
            {
                ini.set(s.key, "default", Some("picture"));
                if changed_set.insert(s.key) {
                    fixed_keys += 1;
                }
            }
        }
        if let Some(cur) = ini.get("keep_graphics_pipelines")
            && !is_valid_keep_pipelines(cur)
        {
            ini.set("keep_graphics_pipelines", "default", Some("layer"));
            if changed_set.insert("keep_graphics_pipelines") {
                fixed_keys += 1;
            }
        }
        if ini
            .get("ray_reconstruction")
            .is_some_and(|v| v.eq_ignore_ascii_case("on"))
        {
            ini.set("ray_reconstruction", "off", Some("picture"));
            if changed_set.insert("ray_reconstruction") {
                fixed_keys += 1;
            }
        }
        if ini
            .get("ray_regeneration")
            .is_some_and(|v| v.eq_ignore_ascii_case("on"))
        {
            ini.set("ray_regeneration", "off", Some("picture"));
            if changed_set.insert("ray_regeneration") {
                fixed_keys += 1;
            }
        }

        if hw.gpu().is_some() {
            let seeds = crate::recommend::vendor_seed_settings(hw, facts, series_s);
            let seed_of = |key: &str| seeds.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
            for k in [
                "upscaler",
                "frame_generator",
                "reflex",
                "antilag2",
                "ray_reconstruction",
                "ray_regeneration",
            ] {
                if let Some(seed_val) = seed_of(k) {
                    let differs = ini.get(k).map(|v| !v.eq_ignore_ascii_case(seed_val)).unwrap_or(true);
                    if differs {
                        ini.set(k, seed_val, Some("picture"));
                        if changed_set.insert(k) {
                            fixed_keys += 1;
                        }
                    }
                }
            }
            for k in ["upscaler_mode", "texture_detail"] {
                if let Some(seed_val) = seed_of(k)
                    && ini.get(k).is_none_or(|v| v.eq_ignore_ascii_case("default"))
                {
                    ini.set(k, seed_val, Some("picture"));
                    if changed_set.insert(k) {
                        fixed_keys += 1;
                    }
                }
            }
        }

        stamp_revive_provenance(&mut ini, vendor_id);
        if vendor_id == 0 && pending_vendor_on_unknown_hw {
            ini.set("revive_vendor", "pending", Some("layer"));
        }
        ini.save(&path)
            .map_err(|e| format!("could not save sanitized {}: {e}", path.display()))?;

        let summary = format!(
            "Cleaned copied settings.ini for your GPU (kept your saves, removed {removed_unknown_keys} foreign keys, reset {reset_untested_keys} experimental overrides to console parity; backup saved as {bak_name})"
        );
        return Ok(SanitizeOutcome {
            sanitized_foreign: true,
            removed_unknown_keys,
            reset_untested_keys,
            fixed_keys,
            backup_path: Some(bak_path),
            summary: Some(summary),
            ..Default::default()
        });
    }

    // Case C — ReVIve-stamped (or clean) `settings.ini`: check GPU vendor & installed DLL compatibility.
    let had_comment_stamp = has_provenance_comment(&ini);
    let prev_vendor = ini.get("revive_vendor").map(|s| s.trim().to_ascii_lowercase());
    let cur_vendor = vendor_tag(vendor_id);
    let mut fixed_keys = 0usize;
    let mut set_pic = |ini: &mut Ini, key: &'static str, new_val: &str| {
        if !ini.get(key).is_some_and(|v| v.eq_ignore_ascii_case(new_val)) {
            ini.set(key, new_val, Some("picture"));
            fixed_keys += 1;
        }
    };

    if hw.gpu().is_some() {
        let up = ini.get("upscaler").unwrap_or("default").to_ascii_lowercase();
        let fg = ini.get("frame_generator").unwrap_or("default").to_ascii_lowercase();
        let rr = ini.get("ray_reconstruction").unwrap_or("default").to_ascii_lowercase();
        let rregen = ini.get("ray_regeneration").unwrap_or("default").to_ascii_lowercase();
        let reflex = ini.get("reflex").unwrap_or("default").to_ascii_lowercase();
        let antilag2 = ini.get("antilag2").unwrap_or("default").to_ascii_lowercase();
        let fsr_ok = facts.fsr_loader && facts.fsr_upscaler;
        let can_dlss = facts.dlss && crate::recommend::nvidia_supports_dlss(hw);
        let was_pending = prev_vendor.as_deref() == Some("pending");

        match vendor_id {
            crate::hw::VENDOR_AMD => {
                if up == "dlss" || (up == "xess" && !facts.xess) || (was_pending && up == "default" && fsr_ok) {
                    set_pic(&mut ini, "upscaler", "fsr");
                }
                if fg == "dlss" || (fg == "xefg" && !facts.xess_fg) {
                    set_pic(&mut ini, "frame_generator", "fsr");
                }
                if rr == "on" {
                    set_pic(&mut ini, "ray_reconstruction", "off");
                }
                if reflex != "off" && reflex != "default" {
                    set_pic(&mut ini, "reflex", "off");
                }
                if was_pending && antilag2 == "on" {
                    set_pic(&mut ini, "antilag2", "off");
                }
                if (was_pending || matches!(prev_vendor.as_deref(), Some("nvidia" | "intel"))) && rregen == "on" {
                    set_pic(&mut ini, "ray_regeneration", "off");
                }
            }
            crate::hw::VENDOR_NVIDIA => {
                if antilag2 == "on" {
                    set_pic(&mut ini, "antilag2", "off");
                }
                if rregen == "on" {
                    set_pic(&mut ini, "ray_regeneration", "off");
                }
                if matches!(prev_vendor.as_deref(), Some("amd" | "intel" | "pending")) {
                    let target_up = if can_dlss { "dlss" } else { "fsr" };
                    if up != "off" || was_pending {
                        set_pic(&mut ini, "upscaler", target_up);
                    }
                    set_pic(&mut ini, "frame_generator", if can_dlss { "dlss" } else { "fsr" });
                    set_pic(&mut ini, "reflex", "on");
                } else if up == "dlss" && !can_dlss && fsr_ok {
                    set_pic(&mut ini, "upscaler", "fsr");
                }
                if !crate::recommend::nvidia_supports_dlss(hw) {
                    if up == "dlss" {
                        set_pic(&mut ini, "upscaler", if fsr_ok { "fsr" } else { "default" });
                    }
                    if fg == "dlss" {
                        set_pic(&mut ini, "frame_generator", "fsr");
                    }
                    if rr == "on" {
                        set_pic(&mut ini, "ray_reconstruction", "off");
                    }
                }
                if fg == "xefg" && !facts.xess_fg {
                    set_pic(&mut ini, "frame_generator", if can_dlss { "dlss" } else { "fsr" });
                }
            }
            crate::hw::VENDOR_INTEL => {
                let target_up = if facts.xess { "xess" } else { "fsr" };
                let target_fg = if facts.xess_fg { "xefg" } else { "fsr" };
                if up == "dlss" {
                    set_pic(&mut ini, "upscaler", target_up);
                } else if up == "xess" && !facts.xess && facts.fsr_upscaler {
                    set_pic(&mut ini, "upscaler", "fsr");
                } else if matches!(prev_vendor.as_deref(), Some("nvidia" | "amd" | "pending"))
                    && (up != "off" || was_pending)
                {
                    set_pic(&mut ini, "upscaler", target_up);
                }
                if fg == "dlss"
                    || (fg == "xefg" && !facts.xess_fg)
                    || matches!(prev_vendor.as_deref(), Some("nvidia" | "amd" | "pending"))
                {
                    set_pic(&mut ini, "frame_generator", target_fg);
                }
                if rr == "on" {
                    set_pic(&mut ini, "ray_reconstruction", "off");
                }
                if rregen == "on" {
                    set_pic(&mut ini, "ray_regeneration", "off");
                }
                if reflex != "off" && reflex != "default" {
                    set_pic(&mut ini, "reflex", "off");
                }
                if antilag2 == "on" {
                    set_pic(&mut ini, "antilag2", "off");
                }
            }
            _ => {}
        }

        if was_pending {
            let seeds = crate::recommend::vendor_seed_settings(hw, facts, series_s);
            for k in ["upscaler_mode", "texture_detail"] {
                if let Some((_, seed_val)) = seeds.iter().find(|(sk, _)| *sk == k)
                    && ini.get(k).is_none_or(|v| v.eq_ignore_ascii_case("default"))
                {
                    set_pic(&mut ini, k, seed_val);
                }
            }
            if series_s
                && ini
                    .get("global_illumination_quality")
                    .is_none_or(|v| v.eq_ignore_ascii_case("default"))
            {
                ini.set("global_illumination_quality", "medium", Some("untested"));
                fixed_keys += 1;
            }
        }
    }

    let cross_vendor_switch = cur_vendor.is_some()
        && matches!(prev_vendor.as_deref(), Some("nvidia" | "amd" | "intel"))
        && prev_vendor.as_deref() != cur_vendor;
    let vendor_meta_needs_update = cur_vendor.is_some() && prev_vendor.as_deref() != cur_vendor;

    if fixed_keys > 0 || !had_comment_stamp || vendor_meta_needs_update {
        stamp_revive_provenance(&mut ini, vendor_id);
        ini.save(&path)
            .map_err(|e| format!("could not save {}: {e}", path.display()))?;
    }

    let adapted_vendor = fixed_keys > 0 || cross_vendor_switch;
    let summary = adapted_vendor.then(|| {
        format!(
            "settings.ini: adapted {} setting{} for {} on this PC",
            fixed_keys,
            if fixed_keys == 1 { "" } else { "s" },
            vendor_display(vendor_id)
        )
    });

    Ok(SanitizeOutcome {
        adapted_vendor,
        fixed_keys,
        summary,
        ..Default::default()
    })
}

/// The settings file of a data folder, as the runtime would read it (its default text when there is none yet).
pub fn load_settings(data: &Path) -> Ini {
    let p = settings_path(data);
    if p.is_file() {
        Ini::load(&p)
    } else {
        Ini::parse(&default_text())
    }
}

// ---------------------------------------------------------------------------
// The menu's own file: its look and the start options.

/// One key of `menu_style.ini`.
pub struct StartOption {
    pub key: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    /// Its values as kept and their names.
    pub values: &'static [(&'static str, &'static str)],
    /// The value in effect when the key is not there.
    pub default: &'static str,
    /// The default is written too (else choosing it takes the key out, as the menu does).
    pub keep: bool,
    /// The variable or command-line option that goes first.
    pub first: Option<&'static str>,
}

const OFF_ON: &[(&str, &str)] = &[("0", "off"), ("1", "on")];

/// The menu's look first, then the start options in the menu's order (`vx-hle`
/// `settings::extra::STARTS`, the ones kept in this file).
pub const START_OPTIONS: &[StartOption] = &[
    StartOption {
        key: "style",
        label: "Menu look",
        help: "The look of the menu over the game (F10): ReVIve's, or the classic panel. The launcher writes \
               the ReVIve look when the file has none.",
        values: &[("new", "ReVIve"), ("classic", "classic")],
        default: "classic",
        keep: true,
        first: None,
    },
    StartOption {
        key: "see",
        label: "Menu see-through",
        help: "How much of the game shows through the ReVIve look's background, in percent.",
        values: &[
            ("0", "0%"),
            ("10", "10%"),
            ("20", "20%"),
            ("30", "30%"),
            ("40", "40%"),
            ("50", "50%"),
            ("60", "60%"),
            ("70", "70%"),
            ("80", "80%"),
        ],
        default: "20",
        keep: false,
        first: None,
    },
    StartOption {
        key: "text",
        label: "Menu text size",
        help: "The size of the ReVIve look's text.",
        values: &[
            ("small", "small"),
            ("medium", "medium"),
            ("large", "large"),
            ("xlarge", "extra large"),
        ],
        default: "small",
        keep: false,
        first: None,
    },
    StartOption {
        key: "console",
        label: "Console",
        help: "The console the title sees at the next start, as the menu's switch sets it. The launcher's Console \
               (Play card) passes --console when it is not auto, and that wins.",
        values: &[("", "not chosen"), ("series-x", "Series X"), ("series-s", "Series S")],
        default: "",
        keep: false,
        first: Some("--console"),
    },
    StartOption {
        key: "controls",
        label: "Input mode",
        help: "Which input the game takes: both gamepad and keyboard/mouse together (auto), keyboard and mouse \
               only, or gamepad only.",
        values: &[("auto", "auto"), ("mnk", "keyboard & mouse"), ("pad", "gamepad")],
        default: "auto",
        keep: false,
        first: Some("REVIVE_CONTROLS"),
    },
    StartOption {
        key: "prompts",
        label: "Button prompts",
        help: "The button pictures: key caps without a pad, PlayStation symbols with a DualSense, else Xbox (auto); \
               or always the ones chosen.",
        values: &[
            ("auto", "auto"),
            ("xbox", "Xbox"),
            ("playstation", "PlayStation"),
            ("keys", "keys"),
        ],
        default: "auto",
        keep: false,
        first: Some("REVIVE_PROMPTS"),
    },
    StartOption {
        key: "ds_triggers",
        label: "DualSense triggers",
        help: "The title's adaptive-trigger effects and trigger rumble on a DualSense, over USB and Bluetooth: \
               on while a PlayStation pad is connected (auto), always, or never.",
        values: &[("auto", "auto"), ("1", "on"), ("0", "off")],
        default: "auto",
        keep: false,
        first: Some("REVIVE_DS_TRIGGERS"),
    },
    StartOption {
        key: "ds_trigger_strength",
        label: "DualSense trigger strength",
        help: "How strong the adaptive triggers push back, as the console's trigger effect intensity setting.",
        values: &[
            ("strong", "strong"),
            ("medium", "medium"),
            ("weak", "weak"),
            ("off", "off"),
        ],
        default: "strong",
        keep: false,
        first: Some("REVIVE_DS_TRIGGER_STRENGTH"),
    },
    StartOption {
        key: "ds_lightbar",
        label: "DualSense light bar",
        help: "The DualSense's light bar: the game's own light effects, a fixed colour, or off.",
        values: &[
            ("dynamic", "the game's"),
            ("off", "off"),
            ("blue", "blue"),
            ("red", "red"),
            ("amber", "amber"),
            ("magenta", "magenta"),
            ("white", "white"),
        ],
        default: "dynamic",
        keep: false,
        first: Some("REVIVE_DS_LIGHTBAR"),
    },
    StartOption {
        key: "ds_haptics",
        label: "DualSense haptics",
        help: "Play haptics, calls and police radio on the DualSense over USB or Bluetooth.",
        values: &[("auto", "auto"), ("1", "on"), ("0", "off")],
        default: "auto",
        keep: false,
        first: Some("REVIVE_DS_HAPTICS"),
    },
    StartOption {
        key: "ds_speaker_volume",
        label: "Controller speaker volume",
        help: "Set the volume of calls and police radio on DualSense. Zero mutes the speaker. Auto uses the connection default. Vibration stays independent.",
        values: &[
            ("auto", "Auto"),
            ("0", "Mute"),
            ("10", "10%"),
            ("20", "20%"),
            ("30", "30%"),
            ("40", "40%"),
            ("50", "50%"),
            ("60", "60%"),
            ("70", "70%"),
            ("80", "80%"),
            ("90", "90%"),
            ("100", "100%"),
        ],
        default: "auto",
        keep: false,
        first: None,
    },
    StartOption {
        key: "haptics_gain",
        label: "DualSense haptics strength",
        help: "Adjust actuator strength independently of the controller speaker.",
        values: &[
            ("8", "+8 dB"),
            ("0", "0 dB"),
            ("4", "+4 dB"),
            ("6", "+6 dB"),
            ("10", "+10 dB"),
            ("12", "+12 dB"),
            ("14", "+14 dB"),
        ],
        default: "8",
        keep: false,
        first: Some("REVIVE_HAPTICS_GAIN_DB"),
    },
    StartOption {
        key: "mfg_unlocker",
        label: "MFG unlocker",
        help: "Loads winmm.dll from mfg\\ beside revive-runtime.exe before DLSS starts, to unlock DLSS frame generation on \
               RTX 30 cards.",
        values: OFF_ON,
        default: "0",
        keep: false,
        first: Some("REVIVE_MFG_UNLOCKER"),
    },
    StartOption {
        key: "mesh_count",
        label: "Skip empty mesh draws",
        help: "Auto and All check every eligible draw on GPUs with mesh shader support. \
               Heap only limits checks to the graphics heap. If performance drops, \
               choose Off to restore the original behavior.",
        values: &[("auto", "auto"), ("off", "off"), ("heap", "Heap only"), ("all", "All")],
        default: "auto",
        keep: false,
        first: Some("REVIVE_MESH_COUNT"),
    },
    StartOption {
        key: "native_taa",
        label: "Native 1440p TAA (experimental)",
        help: "Draws at full resolution with the game's own edge smoothing. Requires Series X, 2560×1440, \
               Upscaler set to Off and Edge smoothing (TAA) enabled. Ignored for other settings.",
        values: &[("off", "off"), ("on", "on")],
        default: "off",
        keep: false,
        first: Some("REVIVE_NATIVE_TAA"),
    },
    StartOption {
        key: "fg_backend",
        label: "Frame generation pacing",
        help: "Who presents and paces DLSS's generated frames: the runtime's own pacer, or NVIDIA Streamline \
               (its DLLs in a streamline folder beside revive-runtime.exe). NVIDIA cards only.",
        values: &[("ngx", "own"), ("streamline", "Streamline")],
        default: "ngx",
        keep: false,
        first: Some("REVIVE_FG_BACKEND"),
    },
    StartOption {
        key: "mip_bias",
        label: "Texture LOD mip-bias",
        help: "Adjusts texture sharpness while upscaling: auto uses the standard negative LOD bias, \
               auto-soft reduces foliage shimmer, or pick a fixed offset.",
        values: &[
            ("off", "off"),
            ("auto", "auto"),
            ("auto-soft", "auto (soft)"),
            ("-0.5", "-0.5"),
            ("-1.0", "-1.0"),
        ],
        default: "off",
        keep: false,
        first: Some("REVIVE_MIP_BIAS"),
    },
    StartOption {
        key: "fsr_version",
        label: "FSR upscaler version",
        help: "Pins which FSR upscaler version the FidelityFX runtime uses, or auto for the newest supported.",
        values: &[("auto", "auto"), ("4", "FSR 4"), ("3.1", "FSR 3.1"), ("2.3", "FSR 2.3")],
        default: "auto",
        keep: false,
        first: Some("REVIVE_FSR_VERSION"),
    },
    StartOption {
        key: "xefg_queue",
        label: "XeFG execution queue",
        help: "Runs Intel XeSS Frame Generation on a dedicated high-priority compute queue, or on the graphics queue.",
        values: &[("compute", "compute queue"), ("graphics", "graphics queue")],
        default: "compute",
        keep: false,
        first: Some("REVIVE_XEFG_QUEUE"),
    },
    StartOption {
        key: "perf_overlay",
        label: "Performance HUD at start",
        help: "Whether the performance HUD (F9) shows from the start: off, with the compact preset, or with the \
               preset chosen on the Performance HUD page. F9 shows and hides it while playing, Shift+F9 goes to \
               the next preset.",
        values: &[("0", "off"), ("mini", "compact"), ("1", "on")],
        default: "0",
        keep: false,
        first: Some("REVIVE_PERF_OVERLAY"),
    },
    StartOption {
        key: "advisor",
        label: "Advisor",
        help: "The runtime's checks of this PC at the start (the NVIDIA shader heap and the like), with advice.",
        values: &[("1", "on"), ("0", "off")],
        default: "1",
        keep: false,
        first: Some("REVIVE_NO_ADVISOR"),
    },
    StartOption {
        key: "display_mode",
        label: "Window",
        help: "The window at the start: a window, or borderless over the whole screen (Alt+Enter switches in game).",
        values: &[("windowed", "windowed"), ("borderless", "borderless")],
        default: "windowed",
        keep: false,
        first: Some("REVIVE_DISPLAY_MODE"),
    },
    StartOption {
        key: "stretch",
        label: "Stretch",
        help: "The picture stretched to the window's shape instead of kept at its own.",
        values: OFF_ON,
        default: "0",
        keep: false,
        first: Some("REVIVE_STRETCH"),
    },
    StartOption {
        key: "stream_budget",
        label: "Stream budget",
        help: "The title's budget for streamed textures and geometry, lower than the console's own (6236 MB as a \
               Series X, 3977 as a Series S): for a card whose memory fills. The launcher's stream budget on auto \
               uses this one when it is set.",
        values: &[
            ("", "the console's own"),
            ("2000", "2000 MB"),
            ("3000", "3000 MB"),
            ("4000", "4000 MB"),
            ("5000", "5000 MB"),
            ("6000", "6000 MB"),
        ],
        default: "",
        keep: false,
        first: Some("--stream-budget"),
    },
    StartOption {
        key: "card_budget",
        label: "Card budget",
        help: "The budget of the card's memory the runtime goes by, in place of the system's where it is lower: \
               for a card other programs share, or to run as a smaller card.",
        values: &[
            ("", "the system's"),
            ("4096", "4096 MB"),
            ("6144", "6144 MB"),
            ("8192", "8192 MB"),
            ("10240", "10240 MB"),
            ("12288", "12288 MB"),
        ],
        default: "",
        keep: false,
        first: Some("--card-budget"),
    },
    // The mission fixes (the runtime's `script_fixes.rs`): the launcher's alone, not in the
    // menu over the game, as a script is corrected when the game loads it.
    StartOption {
        key: "fix_lost_lines",
        label: "Restore lost lines",
        help: "Spoken lines that never played are heard, and a few no longer repeat without end.",
        values: OFF_ON,
        default: "0",
        keep: false,
        first: Some("REVIVE_FIX_LOST_LINES"),
    },
    StartOption {
        key: "fix_mission_mixups",
        label: "Clear mission mix-ups",
        help: "In missions, orders meant for one person, car or lift no longer go to another.",
        values: OFF_ON,
        default: "0",
        keep: false,
        first: Some("REVIVE_FIX_MISSION_MIXUPS"),
    },
    StartOption {
        key: "fix_stuck_moments",
        label: "Keep things moving",
        help: "Trains run again after one mission, and a partner you call turns up.",
        values: OFF_ON,
        default: "0",
        keep: false,
        first: Some("REVIVE_FIX_STUCK_MOMENTS"),
    },
    StartOption {
        key: "fix_stunt_jumps",
        label: "Keep stunt jumps on",
        help: "Stunt jumps no longer stay off after one mission when you leave its car at the wrong moment.",
        values: OFF_ON,
        default: "0",
        keep: false,
        first: Some("REVIVE_FIX_STUNT_JUMPS"),
    },
    StartOption {
        key: "fix_script_time",
        label: "Steady mission timing",
        help: "Button prompts, waits and reactions in missions last as long at a high frame rate as at 30 FPS.",
        values: OFF_ON,
        default: "0",
        keep: false,
        first: Some("REVIVE_FIX_SCRIPT_TIME"),
    },
    StartOption {
        key: "fix_full_picks",
        label: "Full random choice",
        help: "Random picks of a line, a place or a move can also give the last one on their list.",
        values: OFF_ON,
        default: "0",
        keep: false,
        first: Some("REVIVE_FIX_FULL_PICKS"),
    },
    StartOption {
        key: "fix_minigame_controls",
        label: "Full minigame controls",
        help: "The twin-stick arcade shooter also aims and fires straight up and down.",
        values: OFF_ON,
        default: "0",
        keep: false,
        first: Some("REVIVE_FIX_MINIGAME_CONTROLS"),
    },
    StartOption {
        key: "fix_hideout_talks",
        label: "Talks at hideouts",
        help: "At six hideouts the talk starts half the time; in the original game it never does. May be intended.",
        values: OFF_ON,
        default: "0",
        keep: false,
        first: Some("REVIVE_FIX_HIDEOUT_TALKS"),
    },
    StartOption {
        key: "fix_wanted_limit",
        label: "Five stars after missions",
        help: "After eight missions the wanted level stops at five stars again, not at six. May be intended.",
        values: OFF_ON,
        default: "0",
        keep: false,
        first: Some("REVIVE_FIX_WANTED_LIMIT"),
    },
    StartOption {
        key: "fix_unsure_timing",
        label: "Steady timing in more places",
        help: "More waits and steps last as long at a high frame rate as at 30 FPS. Some could become too slow.",
        values: OFF_ON,
        default: "0",
        keep: false,
        first: Some("REVIVE_FIX_UNSURE_TIMING"),
    },
    StartOption {
        key: "fix_second_group",
        label: "Player against both groups",
        help: "In one encounter you are set against a second group too, not twice against the first. May be intended.",
        values: OFF_ON,
        default: "0",
        keep: false,
        first: Some("REVIVE_FIX_SECOND_GROUP"),
    },
    StartOption {
        key: "fix_own_dispute",
        label: "Everyone their own dispute",
        help: "In one encounter with cars, the second and third person end by their own dispute, not the first one's. May be intended.",
        values: OFF_ON,
        default: "0",
        keep: false,
        first: Some("REVIVE_FIX_OWN_DISPUTE"),
    },
    StartOption {
        key: "fix_sleep_scene",
        label: "Both ways to go to sleep",
        help: "Going to sleep shows its other scene, the one with the alarm, half the time. May be intended.",
        values: OFF_ON,
        default: "0",
        keep: false,
        first: Some("REVIVE_FIX_SLEEP_SCENE"),
    },
    StartOption {
        key: "fix_soft_triggers",
        label: "Easier breathing",
        help: "Meditation accepts both triggers pressed most of the way, not only fully. May be intended.",
        values: OFF_ON,
        default: "0",
        keep: false,
        first: Some("REVIVE_FIX_SOFT_TRIGGERS"),
    },
    StartOption {
        key: "fix_tiring_prompt",
        label: "Prompts that do not tire",
        help: "In one fight challenge each button prompt starts as easy as the first. May be intended.",
        values: OFF_ON,
        default: "0",
        keep: false,
        first: Some("REVIVE_FIX_TIRING_PROMPT"),
    },
    StartOption {
        key: "fix_tv_call",
        label: "Television after a call",
        help: "The television comes on as soon as a phone call ends, not when the phone closes.",
        values: OFF_ON,
        default: "0",
        keep: false,
        first: Some("REVIVE_FIX_TV_CALL"),
    },
    StartOption {
        key: "fix_water_level",
        label: "All water levels",
        help: "A water level chosen at random can also be the normal one, not only low or high. May be intended.",
        values: OFF_ON,
        default: "0",
        keep: false,
        first: Some("REVIVE_FIX_WATER_LEVEL"),
    },
    StartOption {
        key: "fix_third_mood",
        label: "Third mood in talks",
        help: "In story talks a third mood can come even when the two leads are not on good terms. Probably intended.",
        values: OFF_ON,
        default: "0",
        keep: false,
        first: Some("REVIVE_FIX_THIRD_MOOD"),
    },
    StartOption {
        key: "fix_hideout_remark",
        label: "One more hideout remark",
        help: "At one more hideout a general remark is heard half the time. The usual reminder can follow right after it.",
        values: OFF_ON,
        default: "0",
        keep: false,
        first: Some("REVIVE_FIX_HIDEOUT_REMARK"),
    },
    StartOption {
        key: "fix_moved_furniture",
        label: "Clear the old furniture",
        help: "When the safehouse furniture is moved, the old set goes at once. Another set may then stay.",
        values: OFF_ON,
        default: "0",
        keep: false,
        first: Some("REVIVE_FIX_MOVED_FURNITURE"),
    },
    StartOption {
        key: "fix_middle_lift",
        label: "Hold the middle lift",
        help: "In one mission the middle lift waits when you leave your companion in it. Risky: it may stay open and stop the mission.",
        values: OFF_ON,
        default: "0",
        keep: false,
        first: Some("REVIVE_FIX_MIDDLE_LIFT"),
    },
];

/// The menu's own file of a data folder.
pub fn menu_path(data: &Path) -> PathBuf {
    crate::gamedata::menu_style_ini(data)
}

/// `style = new` (the ReVIve look of the F10 menu) when the menu's file has no style yet.
pub fn ensure_new_style(data: &Path) -> std::io::Result<bool> {
    let path = menu_path(data);
    let mut ini = Ini::load(&path);
    if ini.get("style").is_some() {
        return Ok(false);
    }
    ini.set("style", "new", None);
    ini.save(&path)?;
    Ok(true)
}

/// A start option set in an ini: the default taken out unless it is kept.
pub fn set_start(ini: &mut Ini, o: &StartOption, value: &str) {
    if (value == o.default && !o.keep) || value.is_empty() {
        ini.remove(o.key);
    } else {
        ini.set(o.key, value, None);
    }
}

/// The value of a start option in effect for a file (its default when not there).
pub fn start_value<'a>(ini: &'a Ini, o: &'a StartOption) -> &'a str {
    ini.get(o.key).filter(|v| !v.is_empty()).unwrap_or(o.default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_runtimes_table_is_here_with_its_pages() {
        assert!(SETTINGS.len() >= 100, "{}", SETTINGS.len());
        assert!(
            SETTINGS
                .iter()
                .any(|s| s.page == Page::Picture && s.key == "frame_rate")
        );
        assert!(SETTINGS.iter().any(|s| s.page == Page::Untested));
        let text = default_text();
        assert!(text.starts_with("; Project ReVIve settings (schema = 1)\n"));
        let ini = Ini::parse(&text);
        assert!(has_revive_stamp(&ini));
        assert_eq!(ini.get("pipeline_cache_dir"), Some("default"));
        assert_eq!(ini.get("keep_graphics_pipelines"), Some("default"));
        assert_eq!(ini.get("revive_vendor"), Some("default"));
        for s in SETTINGS {
            assert_eq!(ini.get(s.key), Some("default"), "{}", s.key);
        }
    }

    #[test]
    fn a_change_keeps_comments_and_unknown_keys() {
        let mut ini = Ini::parse("; mine\n[picture]\nframe_rate = default ; cap\nmy_key = 3\n\n[untested]\ntaa = 1\n");
        ini.set("frame_rate", "60", Some("picture"));
        ini.set("upscaler", "fsr", Some("picture"));
        ini.set("water_quality", "high", Some("untested"));
        ini.set("new_section_key", "1", Some("other"));
        assert_eq!(
            ini.text(),
            "; mine\n[picture]\nframe_rate = 60\nmy_key = 3\nupscaler = fsr\n\n[untested]\ntaa = 1\nwater_quality = high\n\n[other]\nnew_section_key = 1\n"
        );
        assert_eq!(ini.get("my_key"), Some("3"));
    }

    #[test]
    fn values_read_as_the_runtime_reads_them() {
        let fr = SETTINGS.iter().find(|s| s.key == "frame_rate").unwrap();
        assert_eq!(parse_value(fr, "DEFAULT"), Some(None));
        assert_eq!(parse_value(fr, "60"), Some(Some(2)));
        assert_eq!(parse_value(fr, "60.0"), Some(Some(2)));
        assert_eq!(parse_value(fr, "61"), None);
    }

    #[test]
    fn menu_file_gets_the_new_look_once_and_keeps_the_rest() {
        let d = std::env::temp_dir().join(format!("vx-menu-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert!(ensure_new_style(&d).unwrap());
        assert_eq!(Ini::load(&menu_path(&d)).get("style"), Some("new"));
        // Classic chosen in the menu stays classic.
        std::fs::write(menu_path(&d), "console = series-s\nstyle = classic\nzzz = 1\n").unwrap();
        assert!(!ensure_new_style(&d).unwrap());
        let mut ini = Ini::load(&menu_path(&d));
        let o = |k| START_OPTIONS.iter().find(|o| o.key == k).unwrap();
        set_start(&mut ini, o("prompts"), "auto");
        set_start(&mut ini, o("ds_triggers"), "1");
        set_start(&mut ini, o("console"), "");
        set_start(&mut ini, o("style"), "classic");
        assert_eq!(ini.text(), "style = classic\nzzz = 1\nds_triggers = 1\n");
        assert_eq!(start_value(&ini, o("prompts")), "auto");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn controller_volume_round_trips_mute_and_auto_without_changing_actuators() {
        let mut ini = Ini::default();
        let row = START_OPTIONS.iter().find(|o| o.key == "ds_speaker_volume").unwrap();
        ini.set("haptics_gain", "6", None);
        for value in ["80", "0", "100", "auto"] {
            set_start(&mut ini, row, value);
            assert_eq!(start_value(&ini, row), value);
            assert_eq!(ini.get("haptics_gain"), Some("6"));
        }
        assert_eq!(ini.get(row.key), None);
    }

    /// The start options are the runtime's: every one kept in the menu's file
    /// (`vx-hle` `settings/extra.rs` STARTS, `Store::Menu`) is here with its
    /// values, first the default, and the look's keys are the menu's.
    #[test]
    fn start_options_match_the_runtime_sources() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../runtime/crates/vx-hle/src/settings");
        let Ok(extra) = std::fs::read_to_string(root.join("extra.rs")) else {
            eprintln!("runtime sources not found; skipped");
            return;
        };
        let menu = std::fs::read_to_string(root.join("menu.rs")).unwrap();
        let look = std::fs::read_to_string(root.join("look.rs")).unwrap();
        let ours = |k: &str| START_OPTIONS.iter().find(|o| o.key == k);
        // Each `Start { key: "...", store: Store::Menu, values: ..., first: ... }`.
        let (mut seen, mut hud_seen) = (0, 0);
        for part in extra.split("Start {").skip(1) {
            if !part.contains("Store::Menu") {
                continue;
            }
            let key = part.split("key: \"").nth(1).and_then(|r| r.split('"').next()).unwrap();
            // An action of the menu (apply or restore a preset): nothing of it is kept.
            if key == "graphics_preset" || key == "panel_shown" {
                continue;
            }
            let vals = part.split("values:").nth(1).unwrap();
            let vals = &vals[..vals.find("first:").unwrap_or(vals.len())];
            if key.starts_with("hud_") {
                // The HUD's own page (`crate::hud`) has every one, with any value the menu offers.
                let h = crate::hud::option(key).unwrap_or_else(|| panic!("HUD option {key} is missing here"));
                for v in vals.split("(\"").skip(1).filter_map(|v| v.split('"').next()) {
                    let mut c = crate::hud_config::Config::default();
                    assert!(c.set(h.key, v), "{key}: the menu's {v}");
                }
                hud_seen += 1;
                continue;
            }
            let o = ours(key).unwrap_or_else(|| panic!("start option {key} is missing here"));
            let theirs: Vec<String> = if vals.trim_start().starts_with("OFF_ON") {
                vec!["0".into(), "1".into()]
            } else if vals.trim_start().starts_with("ON_OFF") {
                vec!["1".into(), "0".into()]
            } else {
                vals.split("(\"")
                    .skip(1)
                    .filter_map(|v| v.split('"').next())
                    .map(str::to_owned)
                    .collect()
            };
            let mut mine: Vec<String> = o.values.iter().map(|(v, _)| (*v).to_owned()).collect();
            // Ours: the default first too.
            assert_eq!(theirs.first().map(String::as_str), Some(o.default), "{key}: default");
            let mut t = theirs.clone();
            t.sort();
            mine.sort();
            assert_eq!(t, mine, "{key}: values");
            let first = part.split("first: Some(\"").nth(1).and_then(|r| r.split('"').next());
            assert_eq!(first, o.first, "{key}: what goes first");
            seen += 1;
        }
        assert_eq!(seen, 21, "start options kept in the menu's file");
        assert!(hud_seen >= 10, "the HUD's options in the menu ({hud_seen})");
        // The look's keys.
        assert!(menu.contains("value(s, \"style\").as_deref() != Some(\"new\")"));
        assert!(menu.contains("Some(\"series-s\") => true"));
        assert!(menu.contains("SEES: [u8; 9] = [0, 10, 20, 30, 40, 50, 60, 70, 80]"));
        assert!(menu.contains("SEE_DEFAULT: u8 = 20"));
        for (v, _) in ours("text").unwrap().values {
            assert!(look.contains(&format!("(\"{v}\", \"look.text.")), "text {v}");
        }
        assert!(look.contains("TEXTS: [(&str, &str, f32); 4]"));
    }

    /// The mission fixes are the runtime's, each off by default.
    #[test]
    fn mission_fixes_match_the_runtime_sources() {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../runtime/apps/victory/src/script_fixes.rs");
        let Ok(source) = std::fs::read_to_string(source) else {
            eprintln!("runtime sources not found; skipped");
            return;
        };
        let fixes: Vec<_> = START_OPTIONS.iter().filter(|o| o.key.starts_with("fix_")).collect();
        assert_eq!(fixes.len(), 21);
        for o in fixes {
            assert_eq!((o.default, o.values), ("0", OFF_ON), "{}", o.key);
            let pair = format!("(\"{}\", \"{}\")", o.key, o.first.unwrap());
            assert!(source.contains(&pair), "{pair}");
        }
    }

    fn temp_data(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rv-gamesettings-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn make_hw(
        name: &str,
        vendor: u32,
        device: u32,
        vram_gib: f64,
        width: u32,
        height: u32,
    ) -> crate::hw::HardwareInfo {
        let mut hw = crate::hw::tests::owner_pc();
        hw.gpus = vec![crate::hw::tests::gpu(0, name, vendor, device, vram_gib, Some(0))];
        hw.selected_gpu = crate::hw::select_gpu(&hw.gpus);
        hw.monitor = Some(crate::hw::MonitorInfo {
            width,
            height,
            refresh_hz: 144,
        });
        hw
    }

    #[test]
    fn fresh_install_seeds_per_vendor_defaults_for_nvidia_amd_intel_and_series_s() {
        use crate::hw::{VENDOR_AMD, VENDOR_INTEL, VENDOR_NVIDIA};
        use crate::profile::Facts;

        let all_facts = Facts {
            fsr_loader: true,
            fsr_upscaler: true,
            fsr_framegen: true,
            dlss: true,
            xess: true,
            xess_fg: true,
            ..Default::default()
        };
        let fsr_facts = Facts {
            fsr_loader: true,
            fsr_upscaler: true,
            fsr_framegen: true,
            ..Default::default()
        };

        // 1. NVIDIA RTX with DLSS installed (16 GB, 2560x1440).
        let d_nv = temp_data("seed-nv-dlss");
        let hw_nv = make_hw("NVIDIA GeForce RTX 4080", VENDOR_NVIDIA, 0x2704, 15.9, 2560, 1440);
        let out = ensure_clean_vendor_settings(&d_nv, &hw_nv, &all_facts, false).unwrap();
        assert!(out.seeded_defaults && !out.sanitized_foreign && !out.adapted_vendor);
        let ini = Ini::load(&settings_path(&d_nv));
        assert!(ini.text().starts_with("; Project ReVIve settings (schema = 1)\n"));
        assert_eq!(ini.get("revive_vendor"), Some("nvidia"));
        assert_eq!(ini.get("resolution"), Some("2560x1440"));
        assert_eq!(ini.get("upscaler"), Some("dlss"));
        assert_eq!(ini.get("upscaler_mode"), Some("quality"));
        assert_eq!(ini.get("frame_generation"), Some("off"));
        assert_eq!(ini.get("frame_generator"), Some("dlss"));
        assert_eq!(ini.get("ray_reconstruction"), Some("off"));
        assert_eq!(ini.get("ray_regeneration"), Some("off"));
        assert_eq!(ini.get("reflex"), Some("on"));
        assert_eq!(ini.get("antilag2"), Some("off"));
        assert_eq!(ini.get("texture_detail"), Some("full"));
        assert_eq!(ini.get("global_illumination_quality"), Some("default"));
        let _ = std::fs::remove_dir_all(&d_nv);

        // 2. NVIDIA RTX before DLSS is installed -> falls back to FSR cleanly.
        let d_nv_fsr = temp_data("seed-nv-nodlss");
        let out = ensure_clean_vendor_settings(&d_nv_fsr, &hw_nv, &fsr_facts, false).unwrap();
        assert!(out.seeded_defaults);
        let ini = Ini::load(&settings_path(&d_nv_fsr));
        assert_eq!(ini.get("revive_vendor"), Some("nvidia"));
        assert_eq!(ini.get("upscaler"), Some("fsr"));
        assert_eq!(ini.get("frame_generator"), Some("fsr"));
        assert_eq!(ini.get("reflex"), Some("on"));
        let _ = std::fs::remove_dir_all(&d_nv_fsr);

        // 3. AMD RDNA 4 (16 GB, 3840x2160 4K -> balanced).
        let d_amd = temp_data("seed-amd");
        let hw_amd = make_hw("AMD Radeon RX 9070 XT", VENDOR_AMD, 0x7550, 15.9, 3840, 2160);
        let out = ensure_clean_vendor_settings(&d_amd, &hw_amd, &fsr_facts, false).unwrap();
        assert!(out.seeded_defaults);
        let ini = Ini::load(&settings_path(&d_amd));
        assert_eq!(ini.get("revive_vendor"), Some("amd"));
        assert_eq!(ini.get("resolution"), Some("3840x2160"));
        assert_eq!(ini.get("upscaler"), Some("fsr"));
        assert_eq!(ini.get("upscaler_mode"), Some("balanced"));
        assert_eq!(ini.get("frame_generation"), Some("off"));
        assert_eq!(ini.get("frame_generator"), Some("fsr"));
        assert_eq!(ini.get("ray_reconstruction"), Some("off"));
        assert_eq!(ini.get("ray_regeneration"), Some("off"));
        assert_eq!(ini.get("antilag2"), Some("off"));
        assert_eq!(ini.get("reflex"), Some("off"));
        assert_eq!(ini.get("texture_detail"), Some("full"));
        let _ = std::fs::remove_dir_all(&d_amd);

        // 4. Intel Arc with XeSS (12 GB, 2560x1440).
        let d_intel = temp_data("seed-intel");
        let hw_intel = make_hw("Intel(R) Arc(TM) B580 Graphics", VENDOR_INTEL, 0xE20B, 11.9, 2560, 1440);
        let out = ensure_clean_vendor_settings(&d_intel, &hw_intel, &all_facts, false).unwrap();
        assert!(out.seeded_defaults);
        let ini = Ini::load(&settings_path(&d_intel));
        assert_eq!(ini.get("revive_vendor"), Some("intel"));
        assert_eq!(ini.get("resolution"), Some("2560x1440"));
        assert_eq!(ini.get("upscaler"), Some("xess"));
        assert_eq!(ini.get("upscaler_mode"), Some("quality"));
        assert_eq!(ini.get("frame_generator"), Some("xefg"));
        assert_eq!(ini.get("reflex"), Some("off"));
        assert_eq!(ini.get("antilag2"), Some("off"));
        let _ = std::fs::remove_dir_all(&d_intel);

        // 5. < 12 GiB Series S card (8 GB, 2560x1440 monitor -> capped to 1920x1080, GI = medium, 1 level down).
        let d_small = temp_data("seed-series-s");
        let hw_small = make_hw("AMD Radeon RX 7600", VENDOR_AMD, 0x7480, 7.98, 2560, 1440);
        let out = ensure_clean_vendor_settings(&d_small, &hw_small, &fsr_facts, true).unwrap();
        assert!(out.seeded_defaults);
        let ini = Ini::load(&settings_path(&d_small));
        assert_eq!(ini.get("resolution"), Some("1920x1080"));
        assert_eq!(ini.get("upscaler_mode"), Some("balanced"));
        assert_eq!(ini.get("texture_detail"), Some("1 level down"));
        assert_eq!(ini.get("global_illumination_quality"), Some("medium"));
        let _ = std::fs::remove_dir_all(&d_small);
    }

    #[test]
    fn poisoned_foreign_settings_ini_is_backed_up_sanitized_and_later_stamped_edits_stay() {
        use crate::hw::VENDOR_AMD;
        use crate::profile::Facts;

        let d = temp_data("poisoned");
        let p = settings_path(&d);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();

        // Build a poisoned foreign RTX 5080 settings.ini with:
        // - valid user [picture] choices to preserve,
        // - vendor-incompatible RTX 5080 settings (dlss, ray_reconstruction = on, reflex = boost),
        // - 28 foreign fork keys,
        // - 21 [untested] ultra/on overrides.
        let mut poisoned = String::from(
            "; Foreign fork configuration\n\
             [picture]\n\
             language = de\n\
             resolution = 3440x1440\n\
             motion_blur = off\n\
             first_person = on\n\
             upscaler_sharpening = 0.4\n\
             exposure = +0.25\n\
             upscaler = dlss\n\
             upscaler_mode = default\n\
             ray_reconstruction = on\n\
             frame_generation = 4x\n\
             frame_generator = dlss\n\
             reflex = boost\n\
             texture_detail = default\n",
        );
        for i in 1..=28 {
            poisoned.push_str(&format!("foreign_fork_override_{i:02} = enabled\n"));
        }
        poisoned.push_str("\n[untested]\n");
        let untested_keys: Vec<&'static Setting> =
            SETTINGS.iter().filter(|s| s.page == Page::Untested).take(21).collect();
        assert_eq!(untested_keys.len(), 21);
        for s in &untested_keys {
            // Pick the highest/last non-default choice (e.g. "ultra" or "on" or max distance).
            let val = s.choices.last().unwrap().text;
            poisoned.push_str(&format!("{} = {}\n", s.key, val));
        }
        std::fs::write(&p, poisoned.as_bytes()).unwrap();

        let hw_amd = make_hw("AMD Radeon RX 9070 XT", VENDOR_AMD, 0x7550, 15.9, 3440, 1440);
        let facts = Facts {
            fsr_loader: true,
            fsr_upscaler: true,
            ..Default::default()
        };
        let out = ensure_clean_vendor_settings(&d, &hw_amd, &facts, false).unwrap();
        assert!(out.sanitized_foreign);
        assert!(!out.seeded_defaults);
        assert_eq!(out.removed_unknown_keys, 28);
        assert_eq!(out.reset_untested_keys, 21);
        let bak = out.backup_path.as_ref().expect("backup path");
        assert_eq!(
            bak.file_name().and_then(|n| n.to_str()),
            Some("settings.before-revive.bak")
        );
        assert_eq!(std::fs::read(bak).unwrap(), poisoned.as_bytes());
        assert!(
            out.summary
                .as_deref()
                .is_some_and(|s| s.contains("removed 28 foreign keys") && s.contains("reset 21 experimental overrides")),
            "{:?}",
            out.summary
        );

        let cleaned = Ini::load(&p);
        assert!(cleaned.text().starts_with("; Project ReVIve settings (schema = 1)\n"));
        assert!(has_revive_stamp(&cleaned));
        assert_eq!(cleaned.get("revive_vendor"), Some("amd"));

        // All 28 foreign keys stripped.
        for i in 1..=28 {
            assert_eq!(cleaned.get(&format!("foreign_fork_override_{i:02}")), None);
        }
        // All 21 [untested] overrides reset to default.
        for s in &untested_keys {
            assert_eq!(cleaned.get(s.key), Some("default"), "{}", s.key);
        }
        // Valid user [picture] choices preserved!
        assert_eq!(cleaned.get("language"), Some("de"));
        assert_eq!(cleaned.get("resolution"), Some("3440x1440"));
        assert_eq!(cleaned.get("motion_blur"), Some("off"));
        assert_eq!(cleaned.get("first_person"), Some("on"));
        assert_eq!(cleaned.get("upscaler_sharpening"), Some("0.4"));
        assert_eq!(cleaned.get("exposure"), Some("+0.25"));
        // Vendor-specific keys adapted for AMD!
        assert_eq!(cleaned.get("upscaler"), Some("fsr"));
        assert_eq!(cleaned.get("frame_generator"), Some("fsr"));
        assert_eq!(cleaned.get("ray_reconstruction"), Some("off"));
        assert_eq!(cleaned.get("reflex"), Some("off"));
        assert_eq!(cleaned.get("antilag2"), Some("off"));
        assert_eq!(cleaned.get("upscaler_mode"), Some("balanced"));
        assert_eq!(cleaned.get("texture_detail"), Some("full"));

        // Now user deliberately edits [untested] on this ReVIve-stamped file -> preserved!
        let mut user_edit = Ini::load(&p);
        user_edit.set("water_quality", "ultra", Some("untested"));
        user_edit.set("reflection_quality", "high", Some("untested"));
        user_edit.save(&p).unwrap();

        let out2 = ensure_clean_vendor_settings(&d, &hw_amd, &facts, false).unwrap();
        assert!(!out2.sanitized_foreign && !out2.seeded_defaults && !out2.adapted_vendor);
        let after = Ini::load(&p);
        assert_eq!(after.get("water_quality"), Some("ultra"));
        assert_eq!(after.get("reflection_quality"), Some("high"));

        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cross_vendor_revive_settings_ini_adapts_nvidia_to_amd_and_amd_to_nvidia() {
        use crate::hw::{VENDOR_AMD, VENDOR_NVIDIA};
        use crate::profile::Facts;

        let d = temp_data("cross-vendor");
        let hw_nv = make_hw("NVIDIA GeForce RTX 5080", VENDOR_NVIDIA, 0x2C02, 15.9, 2560, 1440);
        let hw_amd = make_hw("AMD Radeon RX 9070 XT", VENDOR_AMD, 0x7550, 15.9, 2560, 1440);
        let all_facts = Facts {
            fsr_loader: true,
            fsr_upscaler: true,
            dlss: true,
            ..Default::default()
        };
        let fsr_facts = Facts {
            fsr_loader: true,
            fsr_upscaler: true,
            dlss: false,
            ..Default::default()
        };

        // Start as NVIDIA with DLSS + Ray Reconstruction on + Reflex boost + user water_quality = high.
        ensure_clean_vendor_settings(&d, &hw_nv, &all_facts, false).unwrap();
        let p = settings_path(&d);
        let mut ini = Ini::load(&p);
        ini.set("ray_reconstruction", "on", Some("picture"));
        ini.set("reflex", "boost", Some("picture"));
        ini.set("water_quality", "high", Some("untested"));
        ini.save(&p).unwrap();

        // Copy / move to AMD PC -> NVIDIA -> AMD adaptation!
        let to_amd = ensure_clean_vendor_settings(&d, &hw_amd, &fsr_facts, false).unwrap();
        assert!(to_amd.adapted_vendor && !to_amd.sanitized_foreign);
        let ini_amd = Ini::load(&p);
        assert_eq!(ini_amd.get("revive_vendor"), Some("amd"));
        assert_eq!(ini_amd.get("upscaler"), Some("fsr"));
        assert_eq!(ini_amd.get("frame_generator"), Some("fsr"));
        assert_eq!(ini_amd.get("ray_reconstruction"), Some("off"));
        assert_eq!(ini_amd.get("reflex"), Some("off"));
        // Stamped ReVIve [untested] choice stays intact across vendor move!
        assert_eq!(ini_amd.get("water_quality"), Some("high"));

        // Now set antilag2 = on and ray_regeneration = on on AMD and move back to NVIDIA PC (with DLSS) -> AMD -> NVIDIA adaptation!
        let mut ini_amd_edit = Ini::load(&p);
        ini_amd_edit.set("antilag2", "on", Some("picture"));
        ini_amd_edit.set("ray_regeneration", "on", Some("picture"));
        ini_amd_edit.save(&p).unwrap();

        let to_nv = ensure_clean_vendor_settings(&d, &hw_nv, &all_facts, false).unwrap();
        assert!(to_nv.adapted_vendor && !to_nv.sanitized_foreign);
        let ini_nv = Ini::load(&p);
        assert_eq!(ini_nv.get("revive_vendor"), Some("nvidia"));
        assert_eq!(ini_nv.get("upscaler"), Some("dlss"));
        assert_eq!(ini_nv.get("frame_generator"), Some("dlss"));
        assert_eq!(ini_nv.get("reflex"), Some("on"));
        assert_eq!(ini_nv.get("antilag2"), Some("off"));
        assert_eq!(ini_nv.get("ray_regeneration"), Some("off"));
        assert_eq!(ini_nv.get("water_quality"), Some("high"));

        // And if nvngx_dlss.dll is later removed on NVIDIA while FSR is present, upscaler switches to fsr.
        let no_dlss = ensure_clean_vendor_settings(&d, &hw_nv, &fsr_facts, false).unwrap();
        assert!(no_dlss.adapted_vendor);
        assert_eq!(Ini::load(&p).get("upscaler"), Some("fsr"));

        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn stamped_amd_settings_ini_preserves_ray_regeneration_on() {
        use crate::hw::VENDOR_AMD;
        use crate::profile::Facts;

        let d = temp_data("amd-ray-regen");
        let hw_amd = make_hw("AMD Radeon RX 9070 XT", VENDOR_AMD, 0x7550, 15.9, 3840, 2160);
        let fsr_facts = Facts {
            fsr_loader: true,
            fsr_upscaler: true,
            fsr_framegen: true,
            fsr_denoiser: true,
            ..Default::default()
        };

        // 1. Seed stamped AMD RX 9070 XT settings.ini, enable ray_regeneration = on, and re-run.
        let seeded = ensure_clean_vendor_settings(&d, &hw_amd, &fsr_facts, false).unwrap();
        assert!(seeded.seeded_defaults);
        let p = settings_path(&d);
        let mut ini = Ini::load(&p);
        ini.set("ray_regeneration", "on", Some("picture"));
        ini.save(&p).unwrap();

        let out = ensure_clean_vendor_settings(&d, &hw_amd, &fsr_facts, false).unwrap();
        assert_eq!(out.fixed_keys, 0);
        assert!(!out.adapted_vendor && !out.sanitized_foreign && !out.seeded_defaults);
        let after = Ini::load(&p);
        assert_eq!(after.get("ray_regeneration"), Some("on"));
        assert_eq!(after.get("revive_vendor"), Some("amd"));

        // 2. Stamped settings.ini with no revive_vendor key (`None`) on AMD also keeps ray_regeneration = on.
        let mut no_vendor = Ini::load(&p);
        no_vendor.remove("revive_vendor");
        no_vendor.save(&p).unwrap();
        assert_eq!(Ini::load(&p).get("revive_vendor"), None);

        let out_none = ensure_clean_vendor_settings(&d, &hw_amd, &fsr_facts, false).unwrap();
        assert_eq!(out_none.fixed_keys, 0);
        assert!(!out_none.adapted_vendor && !out_none.sanitized_foreign);
        let after_none = Ini::load(&p);
        assert_eq!(after_none.get("ray_regeneration"), Some("on"));
        assert_eq!(after_none.get("revive_vendor"), Some("amd"));

        // 3. Cross-vendor or pending stamped files (`pending`, `nvidia`, `intel`) reset ray_regeneration to off on AMD.
        for prev in ["pending", "nvidia", "intel"] {
            let mut cross = Ini::load(&p);
            cross.set("revive_vendor", prev, Some("layer"));
            cross.set("ray_regeneration", "on", Some("picture"));
            cross.save(&p).unwrap();

            let out_cross = ensure_clean_vendor_settings(&d, &hw_amd, &fsr_facts, false).unwrap();
            assert!(out_cross.fixed_keys >= 1, "{prev}");
            assert_eq!(Ini::load(&p).get("ray_regeneration"), Some("off"), "{prev}");
            assert_eq!(Ini::load(&p).get("revive_vendor"), Some("amd"), "{prev}");
        }

        let _ = std::fs::remove_dir_all(&d);
    }
}
