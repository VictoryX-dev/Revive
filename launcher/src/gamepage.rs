//! The game's own settings as the Settings page shows them: every option of the runtime's
//! settings file (`settings.ini`, as its in-game menu, F10, shows them) and the menu's start
//! options and performance HUD (`menu_style.ini`). Changes are kept as unsaved until Save (or a
//! launch), then written into the same files the menu writes, keeping their comments and unknown
//! keys. The page itself (categories, search, profiles) is `app/settings_page.rs`; this module
//! keeps the values and draws one row per option.

// The web launcher (launcher-web) compiles this file without its egui rows (`--cfg revive_web`).
#![cfg_attr(revive_web, allow(dead_code, unused_imports))]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[cfg(not(revive_web))]
use eframe::egui::{self, Color32};

use crate::gamesettings::{
    self, Ini, SETTINGS, START_OPTIONS, Setting, StartOption, When, default_meaning, parse_value, section,
};
#[cfg(not(revive_web))]
use crate::theme::{self, MUTED, RowMarks, WHITE, YELLOW};

fn modified(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// What the run fixes over the files: the plan's environment and command line.
pub struct Fixed<'a> {
    pub env: &'a BTreeMap<String, String>,
    pub args: &'a [String],
}

#[test]
fn all_output_overrides_hide_only_the_affected_setting() {
    for key in [
        "REVIVE_RESOLUTION",
        "REVIVE_NATIVE_OUTPUT",
        "REVIVE_NATIVE_SIZE",
        "revive_native_size",
        "VICTORYX_RESOLUTION",
        "VICTORYX_NATIVE_OUTPUT",
        "VICTORYX_NATIVE_SIZE",
        "victoryx_native_size",
    ] {
        let env = BTreeMap::from([(key.to_owned(), "2560x1440".to_owned())]);
        let fixed = Fixed { env: &env, args: &[] };
        assert!(GamePage::game_overridden("resolution", &fixed), "failed for {key}");
        assert!(!GamePage::game_overridden("upscaler_mode", &fixed), "failed for {key}");
    }
}

impl Fixed<'_> {
    /// `NAME=value` or `--flag value` when the launcher sets what goes first.
    fn first(&self, first: &str) -> Option<String> {
        if first.starts_with("--") {
            let i = self.args.iter().position(|a| a == first)?;
            Some(format!("{first} {}", self.args.get(i + 1).map_or("", String::as_str)))
        } else {
            self.env.get(first).map(|v| format!("{first}={v}"))
        }
    }
}

/// A plain name for an option whose runtime label is technical.
pub fn plain_label(key: &str) -> Option<&'static str> {
    match key {
        "upscaler_mode" => Some("Upscaling quality"),
        "upscaler_sharpening" => Some("Sharpening"),
        "ray_reconstruction" => Some("DLSS Ray Reconstruction"),
        "rr_model" => Some("Ray Reconstruction model"),
        "ray_regeneration" => Some("FSR Ray Regeneration"),
        "mip_bias" => Some("Texture sharpness (LOD mip-bias)"),
        "fsr_version" => Some("FSR upscaler version"),
        "frame_generator" => Some("Frame generation by"),
        "xefg_queue" => Some("XeFG execution queue"),
        "nvapi_cvv" => Some("Faster texture uploads (NVIDIA)"),
        "scaling_mode" => Some("Game's own render scale"),
        "taa" => Some("Edge smoothing (TAA)"),
        "sync_interval" => Some("Wait for the screen (V-Sync)"),
        "exposure" => Some("Brightness (exposure)"),
        "style" => Some("Menu look"),
        "see" => Some("Menu see-through"),
        "text" => Some("Menu text size"),
        "controls" => Some("Input"),
        "ds_trigger_strength" => Some("DualSense trigger strength"),
        "ds_lightbar" => Some("DualSense light bar"),
        "ds_haptics" => Some("DualSense haptics"),
        "haptics_gain" => Some("DualSense haptics strength"),
        "mfg_unlocker" => Some("Frame generation unlock (RTX 30)"),
        "fg_backend" => Some("Frame pacing for DLSS frames"),
        "perf_overlay" => Some("FPS overlay at start"),
        "advisor" => Some("Check this PC at each start"),
        "display_mode" => Some("Window"),
        "stretch" => Some("Picture shape"),
        "card_budget" => Some("Video memory budget"),
        _ => None,
    }
}

/// What an option does, and what it costs, in one plain line (the full text stays in the tooltip).
pub fn plain_help(key: &str) -> Option<&'static str> {
    match key {
        "resolution" => Some("The size the game draws at. Higher is sharper, but slower."),
        "frame_rate" => Some("Highest frames per second. A steady cap feels smoother than a high one."),
        "upscaler" => Some("Draws smaller, then scales up sharply: more FPS, slightly softer."),
        "upscaler_mode" => Some("Quality is sharper; Balanced and Performance give more FPS."),
        "upscaler_sharpening" => Some("Crispness after upscaling. Too much looks grainy."),
        "ray_reconstruction" => Some(
            "Uses DLSS 4 Transformer Ray Reconstruction on ray-traced reflections instead of DLSS SR (needs dlss\\nvngx_dlssd.dll). NVIDIA RTX only.",
        ),
        "dlss_model" => Some("The model DLSS upscales with. Auto picks the one suited to your card."),
        "rr_model" => Some("The model Ray Reconstruction uses. D avoids ghosting behind moving cars."),
        "ray_regeneration" => Some(
            "Uses AMD FidelityFX Ray Regeneration on ray-traced reflections before FSR upscaling (needs fidelityfx\\amd_fidelityfx_denoiser_dx12.dll). AMD Radeon RX 9000 (RDNA 4) only.",
        ),
        "mip_bias" => Some("Improves texture sharpness under DLSS, FSR or XeSS."),
        "fsr_version" => Some("Choose FSR 4 or FSR 3.1 when pinning a specific FSR upscaler version."),
        "frame_generation" => Some("Adds frames between real ones: smoother, a little more input delay."),
        "frame_generator" => Some("Which technology makes the extra frames."),
        "xefg_queue" => Some("Run Intel XeFG interpolation on a dedicated compute queue or the graphics queue."),
        "reflex" => Some("Lower input delay on NVIDIA cards. No downside."),
        "antilag2" => Some("Lower input delay on AMD cards. No downside."),
        "texture_detail" => Some("Lower saves video memory: useful on cards with 8 GB or less."),
        "hud_scale" => Some("Size of the game's on-screen HUD."),
        "hud_placement" => Some("Where the game's HUD sits: standard or ultrawide screens."),
        "exposure" => Some("Makes the whole picture brighter or darker."),
        "first_person" => Some("Plays from the character's eyes."),
        "heat_mirage" => Some("Sunny-weather road heat shimmer and distant asphalt mirage reflections. On matches the console."),
        "language" => Some("Language of the F10 menu and the overlay."),
        "nvapi_cvv" => Some("Uses Resizable BAR on supported NVIDIA cards."),
        "bounced_light_fix" => Some(
            "Fixes dark or blue-tinted walls, overly dark, flickering or incorrect-looking shadows, and ghosting on some NVIDIA cards. On by default for cards known to need it. If you see these problems on another card, try turning it on.",
        ),
        "taa" => Some("Smooths jagged edges. Off is sharper but shimmers."),
        "native_taa" => Some("Full resolution on Series X at 2560×1440. Turn off upscaling and leave TAA enabled."),
        "mesh_count" => {
            Some("Auto checks all eligible mesh draws on any compatible GPU. Off restores the original behavior.")
        }
        "motion_blur" => Some("Blur on fast movement."),
        "gamma" => Some("Brightness curve of dark and light areas."),
        "sync_interval" => Some("Waits for the screen's refresh. Only used with no frame-rate cap."),
        "scaling_mode" => Some("The game's own render scale, before upscaling."),
        "style" => Some("ReVIve's look or the classic panel for the F10 menu."),
        "see" => Some("How much of the game shows through the F10 menu."),
        "text" => Some("Text size in the F10 menu."),
        "controls" => Some("Gamepad, keyboard and mouse, or both together."),
        "prompts" => Some("Which button pictures the game shows."),
        "ds_triggers" => Some("Trigger resistance and rumble on a DualSense."),
        "ds_trigger_strength" => Some("How hard the DualSense triggers push back."),
        "ds_lightbar" => Some("The DualSense light bar's colour."),
        "ds_haptics" => Some("DualSense audio and haptics over USB or Bluetooth."),
        "ds_speaker_volume" => Some("Volume of calls and police radio on the DualSense."),
        "haptics_gain" => Some("Strength of the DualSense haptics."),
        "mfg_unlocker" => Some("Unlocks DLSS frame generation on RTX 30 cards. NVIDIA only."),
        "fg_backend" => Some("Who paces DLSS's extra frames. NVIDIA only."),
        "perf_overlay" => Some("Show the FPS overlay (F9) from the start."),
        "advisor" => Some("Warns about known problems with this PC when the game starts."),
        "display_mode" => Some("A window, or borderless over the whole screen."),
        "stretch" => Some("Stretch the picture to fill the window instead of keeping its shape."),
        "stream_budget" => Some("Memory for streamed textures. Lower only if textures stall."),
        "card_budget" => Some("Video memory the game plans with. Lower it if other programs share the card."),
        "console" => Some("Which console the game thinks it runs on."),
        _ => None,
    }
}

/// Formats a raw choice token into a clean human label for pills and dropdowns.
pub fn pretty_choice(text: &str) -> String {
    match text.to_ascii_lowercase().as_str() {
        "off" => "Off".into(),
        "on" => "On".into(),
        "fsr" => "FSR".into(),
        "dlss" => "DLSS".into(),
        "xess" => "XeSS".into(),
        "dittosr" => "DittoSR".into(),
        "xefg" => "XeFG".into(),
        "mvfg" => "MVFG".into(),
        "ditto" => "Ditto".into(),
        "auto-soft" => "Auto (soft)".into(),
        "compute" => "Compute queue".into(),
        "graphics" => "Graphics queue".into(),
        "boost" => "Boost".into(),
        "auto" => "Auto".into(),
        "mnk" => "Keyboard & mouse".into(),
        "pad" => "Gamepad".into(),
        "ngx" => "Built-in".into(),
        "streamline" => "Streamline".into(),
        "series-x" => "Series X".into(),
        "series-s" => "Series S".into(),
        _ => text
            .split(' ')
            .map(|w| {
                let mut c = w.chars();
                c.next()
                    .map_or(String::new(), |f| f.to_uppercase().collect::<String>() + c.as_str())
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// Friendly "Auto (...)" label when a setting is left at default.
pub(crate) fn auto_label(s: &Setting) -> String {
    let meaning = default_meaning(s);
    if meaning == "the title's own" {
        "Auto (game's own)".to_owned()
    } else if meaning.len() > 26 {
        "Auto".to_owned()
    } else {
        format!("Auto ({})", pretty_choice(&meaning))
    }
}

/// Options shown as a stepped slider.
pub(crate) const SLIDER_KEYS: &[&str] = &["upscaler_sharpening", "exposure", "hud_scale"];

pub(crate) fn setting(key: &str) -> Option<&'static Setting> {
    SETTINGS.iter().find(|s| s.key == key)
}

pub(crate) fn start_option(key: &str) -> Option<&'static StartOption> {
    START_OPTIONS.iter().find(|o| o.key == key)
}

#[derive(Default)]
pub struct GamePage {
    loaded: Option<(PathBuf, Option<SystemTime>, Option<SystemTime>)>,
    pub(crate) settings: Ini,
    pub(crate) menu: Ini,
    /// Unsaved: settings key -> its value text (`default` or a choice's text).
    pub(crate) pending: BTreeMap<&'static str, String>,
    /// Unsaved: start option (or HUD option) key -> its value.
    pub(crate) pending_start: BTreeMap<&'static str, String>,
    /// `--screenshot --dialog combo`: this setting's drop-down opened, to see its list.
    pub shot_open: Option<&'static str>,
    /// The card's PCI vendor: the other makers' options are hidden.
    pub vendor: u32,
    /// The card's PCI device id: an option may be on by default for some cards only.
    pub device: u32,
    /// Show every maker's options anyway.
    pub all_cards: bool,
    /// A change that changed another option too: said in the foot.
    pub note: Option<String>,
}

/// Options and choices that only one maker's cards have: (setting key, choice text or "" for
/// the whole option, the vendor it is for).
const ONE_MAKER: &[(&str, &str, u32)] = &[
    ("reflex", "", crate::hw::VENDOR_NVIDIA),
    ("nvapi_cvv", "", crate::hw::VENDOR_NVIDIA),
    ("bounced_light_fix", "", crate::hw::VENDOR_NVIDIA),
    ("ray_reconstruction", "", crate::hw::VENDOR_NVIDIA),
    ("dlss_model", "", crate::hw::VENDOR_NVIDIA),
    ("rr_model", "", crate::hw::VENDOR_NVIDIA),
    ("upscaler", "dlss", crate::hw::VENDOR_NVIDIA),
    ("frame_generator", "dlss", crate::hw::VENDOR_NVIDIA),
    ("ray_regeneration", "", crate::hw::VENDOR_AMD),
    ("antilag2", "", crate::hw::VENDOR_AMD),
];

/// Said while the bounced light fix is off on a card known to need it.
const BOUNCED_LIGHT_WARNING: &str = "Your graphics card is known to need this fix. Without it, you may see \
                                     broken bounced lighting and shadows, and major ghosting.";

/// Start options only one maker's cards use.
const ONE_MAKER_START: &[(&str, u32)] = &[
    ("mfg_unlocker", crate::hw::VENDOR_NVIDIA),
    ("fg_backend", crate::hw::VENDOR_NVIDIA),
];

impl GamePage {
    /// A setting's value as it will start: unsaved first, then the file (`default` if neither).
    pub fn current(&mut self, data: &Path, key: &str) -> String {
        self.refresh(data);
        self.value(key)
    }

    pub(crate) fn value(&self, key: &str) -> String {
        self.pending
            .get(key)
            .cloned()
            .or_else(|| self.settings.get(key).map(str::to_owned))
            .unwrap_or_else(|| "default".to_owned())
            .to_ascii_lowercase()
    }

    /// Sets `key` to `value` as an unsaved change (none if the file has it already). Whether
    /// anything changed.
    pub fn propose(&mut self, data: &Path, key: &str, value: &str) -> bool {
        self.refresh(data);
        let Some(s) = setting(key) else {
            return false;
        };
        let before = self.value(key);
        self.set_pending(s.key, value);
        self.value(key) != before.to_ascii_lowercase()
    }

    /// Sets a start option or HUD option to `value` as an unsaved change. Whether anything changed.
    pub fn propose_start(&mut self, key: &str, value: &str) -> bool {
        if let Some(o) = start_option(key) {
            let before = self.start_now(o);
            if gamesettings::start_value(&self.menu, o) == value {
                self.pending_start.remove(o.key);
            } else {
                self.pending_start.insert(o.key, value.to_owned());
            }
            return self.start_now(o) != before;
        }
        let Some(h) = crate::hud::option(key) else {
            return false;
        };
        let saved = crate::hud::from_ini(&self.menu).get(h.key);
        let before = self.pending_start.get(h.key).cloned().or(saved.clone());
        if saved.as_deref() == Some(value) {
            self.pending_start.remove(h.key);
        } else {
            self.pending_start.insert(h.key, value.to_owned());
        }
        self.pending_start.get(h.key).cloned().or(saved) != before
    }

    /// What an option whose default goes by the card is on this one (`None`: any other option).
    /// Such an option is shown as On or Off, never as Auto.
    pub fn card_default(&self, key: &str) -> Option<&'static str> {
        (key == "bounced_light_fix").then(|| {
            if crate::bounced_light_cards::needs_bounced_light_fix(self.vendor, self.device) { "on" } else { "off" }
        })
    }

    /// What to warn of while `key` is as it is now (unsaved changes counted): turned off on a
    /// card known to need it.
    pub fn card_warning(&self, key: &str) -> Option<&'static str> {
        (self.card_default(key) == Some("on")
            && setting(key).is_some_and(|s| parse_value(s, &self.value(key)) == Some(Some(0))))
        .then_some(BOUNCED_LIGHT_WARNING)
    }

    /// Whether this card's maker has `key` (with `choice`, or "" for the option itself).
    pub(crate) fn offered(&self, key: &str, choice: &str) -> bool {
        self.all_cards
            || self.vendor == 0
            || !ONE_MAKER
                .iter()
                .any(|(k, c, v)| *k == key && c.eq_ignore_ascii_case(choice) && *v != self.vendor)
    }

    /// Keeps the upscaler and frame generation agreeing after `key` changed: no frame generation
    /// without an upscaler; frame generation turns the upscaler on (its own maker's for DLSS or
    /// FSR, else the card's). The note for the foot, when something else changed.
    pub(crate) fn agree(&mut self, key: &str) -> Option<String> {
        let up = self.value("upscaler");
        let fg = self.value("frame_generation");
        let up_off = up == "off" || up == "default";
        let fg_on = fg != "off" && fg != "default";
        if key == "upscaler" && up_off && fg_on {
            self.set_pending("frame_generation", "off");
            return Some("Frame generation turned off too: it needs DLSS, FSR, XeSS or DittoSR upscaling.".into());
        }
        if (key == "frame_generation" || key == "frame_generator") && fg_on && up_off {
            let by = self.value("frame_generator");
            let pick = match by.as_str() {
                "dlss" => "dlss",
                "fsr" => "fsr",
                "ditto" => "dittosr",
                "xefg" => "xess",
                _ if self.vendor == crate::hw::VENDOR_NVIDIA => "dlss",
                _ => "fsr",
            };
            self.set_pending("upscaler", pick);
            return Some(format!(
                "Upscaler set to {}: frame generation needs one.",
                pretty_choice(pick)
            ));
        }
        None
    }

    pub(crate) fn set_pending(&mut self, key: &str, value: &str) {
        if let Some(s) = setting(key) {
            // The card's own default is kept as `default`: it follows the runtime's list.
            let value = if self.card_default(key).is_some_and(|d| d.eq_ignore_ascii_case(value)) { "default" } else { value };
            let in_file = self.settings.get(key).unwrap_or("default").to_owned();
            if parse_value(s, value) == parse_value(s, &in_file) {
                self.pending.remove(s.key);
            } else {
                self.pending.insert(s.key, value.to_owned());
            }
        }
    }

    pub fn dirty(&self) -> bool {
        !self.pending.is_empty() || !self.pending_start.is_empty()
    }

    /// How many changes are not saved yet.
    pub fn unsaved(&self) -> usize {
        self.pending.len() + self.pending_start.len()
    }

    /// Drops every unsaved change.
    pub fn revert(&mut self) {
        self.pending.clear();
        self.pending_start.clear();
    }

    /// The files read again when they changed on disk (the game's menu wrote them) and nothing is unsaved.
    pub fn refresh(&mut self, data: &Path) {
        let stamp = (
            data.to_path_buf(),
            modified(&gamesettings::settings_path(data)),
            modified(&gamesettings::menu_path(data)),
        );
        if self.loaded.as_ref() == Some(&stamp) || (self.dirty() && self.loaded.as_ref().is_some_and(|l| l.0 == data)) {
            return;
        }
        self.settings = gamesettings::load_settings(data);
        self.menu = Ini::load(&gamesettings::menu_path(data));
        self.pending.clear();
        self.pending_start.clear();
        self.loaded = Some(stamp);
    }

    /// Writes what is unsaved. Ok: how many changes.
    pub fn save(&mut self, data: &Path) -> Result<usize, String> {
        let n = self.pending.len() + self.pending_start.len();
        if n == 0 {
            return Ok(0);
        }
        // From the files as they are now, so that nothing the menu wrote meanwhile is lost.
        let mut settings = gamesettings::load_settings(data);
        for (key, value) in &self.pending {
            if let Some(s) = setting(key) {
                settings.set(key, value, Some(section(s.page)));
            }
        }
        let mut menu = Ini::load(&gamesettings::menu_path(data));
        for (key, value) in &self.pending_start {
            if let Some(o) = start_option(key) {
                gamesettings::set_start(&mut menu, o, value);
            } else if crate::hud::option(key).is_some() {
                crate::hud::set_in(&mut menu, key, value);
            }
        }
        if !self.pending.is_empty() {
            gamesettings::stamp_revive_provenance(&mut settings, self.vendor);
            let p = gamesettings::settings_path(data);
            settings.save(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        }
        if !self.pending_start.is_empty() {
            let p = gamesettings::menu_path(data);
            menu.save(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        }
        self.pending.clear();
        self.pending_start.clear();
        self.loaded = None;
        self.refresh(data);
        Ok(n)
    }

    /// Every option back to its default, as unsaved changes (Save writes them).
    pub fn reset_to_defaults(&mut self) {
        for s in SETTINGS.iter() {
            self.set_pending(s.key, "default");
        }
        for o in START_OPTIONS.iter().filter(|o| !o.keep) {
            if gamesettings::start_value(&self.menu, o) != o.default {
                self.pending_start.insert(o.key, o.default.to_owned());
            } else {
                self.pending_start.remove(o.key);
            }
        }
        let saved = crate::hud::from_ini(&self.menu);
        let default = crate::hud_config::Config::default();
        for o in &crate::hud::OPTIONS {
            let d = default.get(o.key).unwrap_or_default();
            if saved.get(o.key).as_deref() != Some(d.as_str()) {
                self.pending_start.insert(o.key, d);
            } else {
                self.pending_start.remove(o.key);
            }
        }
    }

    /// The options of an exported settings file as unsaved changes (an empty text: that file's
    /// options left as they are). How many changed.
    pub fn import(&mut self, data: &Path, settings_text: &str, menu_text: &str) -> usize {
        self.refresh(data);
        let mut n = 0;
        if !settings_text.trim().is_empty() {
            let ini = Ini::parse(settings_text);
            for s in SETTINGS.iter() {
                if self.propose(data, s.key, ini.get(s.key).unwrap_or("default")) {
                    n += 1;
                }
            }
        }
        if !menu_text.trim().is_empty() {
            let ini = Ini::parse(menu_text);
            for o in START_OPTIONS.iter() {
                let v = gamesettings::start_value(&ini, o).to_owned();
                if self.propose_start(o.key, &v) {
                    n += 1;
                }
            }
            let hud = crate::hud::from_ini(&ini);
            for o in &crate::hud::OPTIONS {
                if let Some(v) = hud.get(o.key)
                    && self.propose_start(o.key, &v)
                {
                    n += 1;
                }
            }
        }
        n
    }

    /// Whether the setting is shown on this PC (offered for its card, or actively turned on).
    pub fn game_visible(&self, key: &str) -> bool {
        setting(key).is_some()
            && (self.offered(key, "")
                || self.settings.get(key).is_some_and(|v| {
                    !v.eq_ignore_ascii_case("default") && !v.eq_ignore_ascii_case("off")
                }))
    }

    /// Whether a DLSS option's row has a use as the options stand (unsaved changes counted):
    /// DLSS upscales (chosen, or Auto's first pick) and, for `rr_model`, Ray Reconstruction is
    /// on. `ray_reconstruction` stays with DLSS chosen and its file missing, to offer the
    /// download, and is left as it was on a card that is no RTX. `rtx` is the card's; `dll`
    /// whether the DLSS folder has a file. Any other key: shown.
    pub fn model_visible(&self, key: &str, rtx: bool, fixed: &Fixed, dll: impl Fn(&str) -> bool) -> bool {
        if !matches!(key, "dlss_model" | "ray_reconstruction" | "rr_model") {
            return true;
        }
        let now = |key: &str, variable: &str| {
            let set = fixed.env.iter().find(|(k, _)| k.eq_ignore_ascii_case(variable));
            set.map_or_else(|| self.value(key), |(_, v)| v.trim().to_ascii_lowercase())
        };
        let upscaler = now("upscaler", "REVIVE_UPSCALER");
        if key == "ray_reconstruction" {
            return !rtx || matches!(upscaler.as_str(), "dlss" | "1") || upscaler == "default" && dll(crate::settings::DLSS_DLL);
        }
        rtx && dll(crate::settings::DLSS_DLL)
            && matches!(upscaler.as_str(), "default" | "dlss" | "1")
            && (key == "dlss_model"
                || dll(crate::settings::DLSS_RR_DLL)
                    && matches!(now("ray_reconstruction", "REVIVE_RR").as_str(), "on" | "1" | "true" | "yes"))
    }

    /// Not at its default (unsaved changes counted).
    pub fn game_changed(&self, key: &str) -> bool {
        setting(key).is_some_and(|s| parse_value(s, &self.value(key)) != Some(None))
    }

    /// Whether the launcher sets the setting's variable for the run (so the file's value is not used).
    pub fn game_overridden(key: &str, fixed: &Fixed) -> bool {
        let Some(variable) = setting(key).and_then(|s| s.env) else { return false };
        let legacy_var = variable
            .strip_prefix("REVIVE_")
            .map(|rest| format!("VICTORYX_{rest}"));
        // Windows environment names ignore case. Native-output overrides (including legacy
        // VICTORYX_* names) take precedence over REVIVE_RESOLUTION in the runtime.
        fixed.env.keys().any(|name| {
            name.eq_ignore_ascii_case(variable)
                || legacy_var.as_deref().is_some_and(|l| name.eq_ignore_ascii_case(l))
                || (key == "resolution"
                    && [
                        "REVIVE_NATIVE_OUTPUT",
                        "REVIVE_NATIVE_SIZE",
                        "VICTORYX_RESOLUTION",
                        "VICTORYX_NATIVE_OUTPUT",
                        "VICTORYX_NATIVE_SIZE",
                    ]
                    .iter()
                    .any(|alt| name.eq_ignore_ascii_case(alt)))
        })
    }

    pub(crate) fn start_now(&self, o: &StartOption) -> String {
        self.pending_start
            .get(o.key)
            .cloned()
            .unwrap_or_else(|| gamesettings::start_value(&self.menu, o).to_owned())
    }

    /// A start option's value as it will start.
    pub fn start_current(&mut self, data: &Path, key: &str) -> String {
        self.refresh(data);
        start_option(key).map(|o| self.start_now(o)).unwrap_or_default()
    }

    /// Whether the start option is shown on this PC (its maker's card, or set already).
    pub fn start_visible(&self, key: &str) -> bool {
        let Some(o) = start_option(key) else { return false };
        self.all_cards
            || self.vendor == 0
            || !ONE_MAKER_START.iter().any(|(k, v)| *k == key && *v != self.vendor)
            || self.start_now(o) != o.default
    }

    pub fn start_changed(&self, key: &str) -> bool {
        start_option(key).is_some_and(|o| self.start_now(o) != o.default)
    }

    pub fn start_pending(&self, key: &str) -> bool {
        self.pending_start.contains_key(key)
    }

    /// Whether the launcher sets what goes first for the start option (its variable or argument).
    pub fn start_overridden(key: &str, fixed: &Fixed) -> bool {
        start_option(key)
            .and_then(|o| o.first)
            .is_some_and(|f| fixed.first(f).is_some())
    }

    /// The performance HUD's options not at their defaults (unsaved changes counted).
    pub fn hud_changes(&self) -> usize {
        let mut now = crate::hud::from_ini(&self.menu);
        for (k, v) in self.pending_start.iter().filter(|(k, _)| k.starts_with("hud_")) {
            now.set(k, v);
        }
        let d = crate::hud_config::Config::default();
        crate::hud::OPTIONS
            .iter()
            .filter(|o| now.get(o.key) != d.get(o.key))
            .count()
    }

    /// The words a search looks in for an option (settings and start options).
    pub fn search_text(key: &str) -> String {
        let mut t = String::new();
        if let Some(s) = setting(key) {
            t = format!("{} {} {}", s.label, s.about, s.key);
            for c in s.choices {
                t.push(' ');
                t.push_str(c.text);
            }
        } else if let Some(o) = start_option(key) {
            t = format!("{} {} {}", o.label, o.help, o.key);
            for (_, n) in o.values {
                t.push(' ');
                t.push_str(n);
            }
        }
        t.push(' ');
        t.push_str(plain_label(key).unwrap_or(""));
        t.push(' ');
        t.push_str(plain_help(key).unwrap_or(""));
        t.to_lowercase()
    }

    /// The performance HUD's controls: live preview, preset, and its options.
    #[cfg(not(revive_web))]
    pub fn hud_page(&mut self, ui: &mut egui::Ui, data: &Path) {
        self.refresh(data);
        let path = gamesettings::menu_path(data).display().to_string();
        crate::hud::page(ui, &self.menu, &mut self.pending_start, &path);
    }

    /// One setting's row. `rec`: the value recommended for this PC (offered when the row's is
    /// another). Whether it was shown (not when it is not offered for this card).
    #[cfg(not(revive_web))]
    pub fn game_row(&mut self, ui: &mut egui::Ui, key: &str, rec: Option<&str>) -> bool {
        let Some(s) = setting(key) else { return false };
        if !self.game_visible(key) {
            return false;
        }
        let in_file = self.settings.get(s.key).unwrap_or("default").to_owned();
        let shown = self.pending.get(s.key).cloned().unwrap_or_else(|| in_file.clone());
        let pick = parse_value(s, &shown);
        let by_card = self.card_default(s.key);
        let warning = self.card_warning(s.key);
        let mut new: Option<String> = None;
        let pending = self.pending.contains_key(s.key);
        let offered_choices: Vec<(usize, &'static str)> = s
            .choices
            .iter()
            .enumerate()
            .filter(|(i, c)| self.offered(s.key, c.text) || pick == Some(Some(*i)))
            .map(|(i, c)| (i, c.text))
            .collect();
        let force_combo = self.shot_open == Some(s.key);
        let use_slider = !force_combo && SLIDER_KEYS.contains(&s.key) && offered_choices.len() >= 4;
        let total_pill_chars: usize = offered_choices.iter().map(|(_, t)| t.len()).sum();
        let use_pills = !force_combo
            && !use_slider
            && !offered_choices.is_empty()
            && offered_choices.len() <= 4
            && total_pill_chars <= 30;
        let rec_text = rec.and_then(|r| {
            let rp = parse_value(s, r)?;
            (Some(rp) != pick).then(|| match rp {
                None => auto_label(s),
                Some(i) => pretty_choice(s.choices[i].text),
            })
        });
        let marks = RowMarks {
            changed: pick != Some(None),
            unsaved: pending,
            restart: matches!(s.when, When::Start(_)),
            rec: rec_text.as_deref(),
        };
        let title = plain_label(s.key).unwrap_or(s.label);
        let help = plain_help(s.key).unwrap_or(s.about);
        let id = ui.make_persistent_id(("game-row", s.key));
        let shot_open = self.shot_open;
        let (resp, use_rec) = theme::pref_row(ui, id, title, help, marks, |ui| {
            if use_slider {
                // Stepped slider: index 0 = Auto/default, 1..=N = choices.
                let count = offered_choices.len() + 1;
                let cur_idx = match pick {
                    Some(Some(ci)) => offered_choices.iter().position(|(i, _)| *i == ci).map_or(0, |p| p + 1),
                    _ => 0,
                };
                let label = if cur_idx == 0 {
                    "Auto".to_owned()
                } else {
                    pretty_choice(offered_choices[cur_idx - 1].1)
                };
                if let Some(next) =
                    theme::stepped_slider(ui, ui.make_persistent_id(("slider", s.key)), cur_idx, count, &label)
                {
                    new = Some(if next == 0 {
                        "default".into()
                    } else {
                        offered_choices[next - 1].1.to_owned()
                    });
                }
            } else if let Some(d) = by_card {
                let labels: Vec<String> = offered_choices.iter().map(|(_, t)| pretty_choice(t)).collect();
                let on = match pick {
                    Some(Some(ci)) => s.choices[ci].text,
                    _ => d,
                };
                let active = offered_choices.iter().position(|(_, t)| *t == on);
                if let Some(next) = theme::seg_hinted(ui, active, &labels, &vec![""; labels.len()]) {
                    new = Some(offered_choices[next].1.to_owned());
                }
            } else if use_pills {
                let mut labels = Vec::with_capacity(offered_choices.len() + 1);
                labels.push("Auto".to_owned());
                for (_, t) in &offered_choices {
                    labels.push(pretty_choice(t));
                }
                let active = match pick {
                    Some(None) => Some(0),
                    Some(Some(ci)) => offered_choices.iter().position(|(i, _)| *i == ci).map(|p| p + 1),
                    None => None,
                };
                let auto_hint = format!("Auto: {}", default_meaning(s));
                let mut hints: Vec<&str> = vec![auto_hint.as_str()];
                hints.extend(std::iter::repeat_n("", offered_choices.len()));
                if let Some(next) = theme::seg_hinted(ui, active, &labels, &hints) {
                    new = Some(if next == 0 {
                        "default".into()
                    } else {
                        offered_choices[next - 1].1.to_owned()
                    });
                }
            } else {
                if shot_open == Some(s.key) {
                    let combo = ui.make_persistent_id(egui::IdSalt::new(("setting", s.key)));
                    egui::Popup::open_id(ui.ctx(), combo.with("popup"));
                }
                let selected = match pick {
                    Some(None) => auto_label(s),
                    Some(Some(i)) => pretty_choice(s.choices[i].text),
                    None => format!("{shown} (not used)"),
                };
                egui::ComboBox::from_id_salt(("setting", s.key))
                    .selected_text(selected)
                    .width(220.0)
                    .height(340.0)
                    .show_ui(ui, |ui| {
                        if theme::option(ui, pick == Some(None), auto_label(s)).clicked() {
                            new = Some("default".into());
                        }
                        for (i, t) in &offered_choices {
                            if theme::option(ui, pick == Some(Some(*i)), pretty_choice(t)).clicked() {
                                new = Some((*t).to_owned());
                            }
                        }
                    });
            }
        });
        resp.on_hover_text(format!("{}\n{}", s.about, gamesettings::when(s.when)));
        if use_rec {
            new = rec.map(str::to_owned);
        }
        if let Some(v) = new {
            self.set_pending(s.key, &v);
            if let Some(n) = self.agree(s.key) {
                self.note = Some(n);
            }
        }
        if let Some(w) = warning {
            theme::info_line(ui, theme::Icon::Warn, YELLOW, w);
        }
        true
    }

    /// One start option's row. Whether it was shown.
    #[cfg(not(revive_web))]
    pub fn start_row(&mut self, ui: &mut egui::Ui, key: &str) -> bool {
        let Some(o) = start_option(key) else { return false };
        if !self.start_visible(key) {
            return false;
        }
        let in_file = gamesettings::start_value(&self.menu, o).to_owned();
        let shown = self.start_now(o);
        let mut new: Option<String> = None;
        let pending = self.pending_start.contains_key(o.key);
        let use_slider = o.key == "see";
        let total_chars: usize = o.values.iter().map(|(_, n)| n.len()).sum();
        let use_pills = !use_slider && o.values.len() <= 4 && total_chars <= 34;
        let marks = RowMarks {
            changed: shown != o.default,
            unsaved: pending,
            restart: !matches!(o.key, "style" | "see" | "text"),
            rec: None,
        };
        let title = plain_label(o.key).unwrap_or(o.label);
        let help = plain_help(o.key).unwrap_or(o.help);
        let id = ui.make_persistent_id(("start-row", o.key));
        let (resp, _) = theme::pref_row(ui, id, title, help, marks, |ui| {
            if use_slider {
                let cur_idx = o.values.iter().position(|(v, _)| *v == shown).unwrap_or(0);
                let label = o.values.get(cur_idx).map_or(shown.as_str(), |(_, n)| *n);
                if let Some(next) = theme::stepped_slider(
                    ui,
                    ui.make_persistent_id(("start-slider", o.key)),
                    cur_idx,
                    o.values.len(),
                    label,
                ) {
                    new = Some(o.values[next].0.to_owned());
                }
            } else if use_pills {
                let labels: Vec<String> = o.values.iter().map(|(_, n)| pretty_choice(n)).collect();
                let active = o.values.iter().position(|(v, _)| *v == shown);
                if let Some(next) = theme::seg_labels(ui, active, &labels) {
                    new = Some(o.values[next].0.to_owned());
                }
            } else {
                let name = |v: &str| {
                    o.values
                        .iter()
                        .find(|(x, _)| *x == v)
                        .map_or(format!("{v} (not offered)"), |(_, n)| pretty_choice(n))
                };
                egui::ComboBox::from_id_salt(("start", o.key))
                    .selected_text(name(&shown))
                    .width(220.0)
                    .show_ui(ui, |ui| {
                        for (v, n) in o.values {
                            let label = if *v == o.default {
                                format!("{} (default)", pretty_choice(n))
                            } else {
                                pretty_choice(n)
                            };
                            if theme::option(ui, shown == *v, label).clicked() {
                                new = Some((*v).to_owned());
                            }
                        }
                    });
            }
        });
        resp.on_hover_text(o.help);
        if let Some(v) = new {
            if v == in_file {
                self.pending_start.remove(o.key);
            } else {
                self.pending_start.insert(o.key, v);
            }
        }
        true
    }
}

/// A setting row for the HUD page (`hud.rs`): [`theme::pref_row`] with its unsaved mark.
#[cfg(not(revive_web))]
pub(crate) fn menu_row(
    ui: &mut egui::Ui,
    id: egui::Id,
    label: &str,
    help: &str,
    badge: Option<(&str, Color32)>,
    pending: bool,
    add: impl FnOnce(&mut egui::Ui, bool),
) -> egui::Response {
    let marks = RowMarks {
        unsaved: pending || badge.is_some_and(|(_, c)| c == YELLOW),
        ..Default::default()
    };
    theme::pref_row(ui, id, label, help, marks, |ui| add(ui, false)).0
}

/// A clean collapsible card used for progressive disclosure in Game Settings and HUD.
#[cfg(not(revive_web))]
pub(crate) fn collapsible_card(
    ui: &mut egui::Ui,
    id_salt: &str,
    title: &str,
    summary: &str,
    default_open: bool,
    add_body: impl FnOnce(&mut egui::Ui),
) {
    let id = ui.make_persistent_id(id_salt);
    let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, default_open);
    theme::panel(ui, egui::Margin::symmetric(22, 18), |ui| {
        ui.set_width(ui.available_width());
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 28.0), egui::Sense::click());
        if resp.clicked() {
            state.toggle(ui);
        }
        let open = state.openness(ui.ctx());
        let hot = resp.hovered();
        let painter = ui.painter().clone();
        let c = egui::pos2(rect.left() + 6.0, rect.center().y);
        let rot = egui::emath::Rot2::from_angle(open * std::f32::consts::FRAC_PI_2);
        let pts = [egui::vec2(-3.0, -4.5), egui::vec2(4.0, 0.0), egui::vec2(-3.0, 4.5)]
            .map(|v| c + rot * v)
            .to_vec();
        painter.add(egui::Shape::convex_polygon(
            pts,
            if hot { WHITE } else { MUTED },
            egui::Stroke::NONE,
        ));
        let title_rect = painter.text(
            egui::pos2(rect.left() + 20.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            title,
            theme::semi(15.0),
            WHITE,
        );
        let room = egui::Rect::from_min_max(egui::pos2(title_rect.right() + 16.0, rect.top()), rect.max);
        if room.width() > 24.0 && !summary.is_empty() {
            let galley = painter.layout_no_wrap(summary.to_owned(), theme::body(12.5), MUTED);
            let pos = egui::pos2(
                (rect.right() - galley.size().x).max(room.left()),
                rect.center().y - galley.size().y / 2.0,
            );
            painter.with_clip_rect(room).galley(pos, galley, MUTED);
        }
        let _ = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        state.show_body_unindented(ui, |ui| {
            ui.add_space(10.0);
            theme::row_line(ui);
            ui.add_space(12.0);
            add_body(ui);
        });
    });
    ui.add_space(14.0);
}

#[cfg(test)]
mod save_provenance_tests {
    use super::*;

    #[test]
    fn a_dlss_model_shows_only_while_what_it_is_for_is_in_use() {
        let mut gp = GamePage { vendor: crate::hw::VENDOR_NVIDIA, ..Default::default() };
        let none = BTreeMap::new();
        let shown = |gp: &GamePage, rtx: bool, env: &BTreeMap<String, String>, missing: &str| {
            let fixed = Fixed { env, args: &[] };
            ["dlss_model", "rr_model"].map(|k| gp.model_visible(k, rtx, &fixed, |dll| dll != missing))
        };
        // Auto is DLSS on an RTX card that has the file; Ray Reconstruction starts off.
        assert_eq!(shown(&gp, true, &none, ""), [true, false]);
        assert_eq!(shown(&gp, false, &none, ""), [false, false]);
        assert_eq!(shown(&gp, true, &none, crate::settings::DLSS_DLL), [false, false]);
        // Unsaved changes count at once.
        gp.set_pending("ray_reconstruction", "on");
        assert_eq!(shown(&gp, true, &none, ""), [true, true]);
        assert_eq!(shown(&gp, true, &none, crate::settings::DLSS_RR_DLL), [true, false]);
        gp.set_pending("upscaler", "fsr");
        assert_eq!(shown(&gp, true, &none, ""), [false, false]);
        gp.set_pending("upscaler", "dlss");
        assert_eq!(shown(&gp, true, &none, ""), [true, true]);
        // A variable the run is given wins over the file.
        let env = BTreeMap::from([("REVIVE_UPSCALER".to_owned(), "fsr".to_owned())]);
        assert_eq!(shown(&gp, true, &env, ""), [false, false]);
        let env = BTreeMap::from([("REVIVE_RR".to_owned(), "0".to_owned())]);
        assert_eq!(shown(&gp, true, &env, ""), [true, false]);
        let none = Fixed { env: &none, args: &[] };
        assert!(gp.model_visible("upscaler", false, &none, |_| false));
        // Ray Reconstruction's own row follows DLSS; a card that is no RTX is left as it was.
        let rr = |gp: &GamePage, rtx: bool, files: bool| gp.model_visible("ray_reconstruction", rtx, &none, |_| files);
        assert!(rr(&gp, true, true));
        assert!(rr(&gp, true, false), "DLSS chosen: its download is offered");
        for other in ["fsr", "xess", "off"] {
            gp.set_pending("upscaler", other);
            assert!(!rr(&gp, true, true), "{other}");
            assert!(rr(&gp, false, true), "{other}");
        }
        gp.set_pending("upscaler", "default");
        assert!(rr(&gp, true, true));
        assert!(!rr(&gp, true, false), "Auto is another upscaler without the file");
    }

    #[test]
    fn mesh_and_native_taa_are_independent_start_options() {
        let dir = std::env::temp_dir().join(format!("rv-graphics-start-{}", std::process::id()));
        let settings = gamesettings::settings_path(&dir);
        let menu = gamesettings::menu_path(&dir);
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        let picture = "[picture]\nresolution = 3840x2160\nupscaler = fsr\ntaa = 0\n";
        std::fs::write(&settings, picture).unwrap();
        std::fs::write(&menu, "style = new\nconsole = series-s\n").unwrap();

        let mut gp = GamePage::default();
        for vendor in [crate::hw::VENDOR_AMD, crate::hw::VENDOR_NVIDIA, crate::hw::VENDOR_INTEL] {
            gp.vendor = vendor;
            assert!(gp.start_visible("mesh_count"));
            assert_eq!(gp.start_current(&dir, "mesh_count"), "auto");
        }
        assert_eq!(gp.start_current(&dir, "native_taa"), "off");
        assert!(gp.propose_start("mesh_count", "off"));
        assert_eq!(gp.save(&dir).unwrap(), 1);

        // A fresh launch honors Off without touching the upscaler or native TAA.
        let mut gp = GamePage::default();
        assert_eq!(gp.start_current(&dir, "mesh_count"), "off");
        assert_eq!(gp.start_current(&dir, "native_taa"), "off");
        assert_eq!(gp.menu.get("native_taa"), None);
        assert_eq!(std::fs::read_to_string(&settings).unwrap(), picture);
        assert!(gp.propose_start("native_taa", "on"));
        assert_eq!(gp.save(&dir).unwrap(), 1);
        assert_eq!(gp.menu.get("mesh_count"), Some("off"));
        assert_eq!(gp.menu.get("native_taa"), Some("on"));
        assert_eq!(gp.menu.get("console"), Some("series-s"));
        assert_eq!(std::fs::read_to_string(&settings).unwrap(), picture);

        let env = BTreeMap::from([("REVIVE_MESH_COUNT".to_owned(), "heap".to_owned())]);
        let fixed = Fixed { env: &env, args: &[] };
        assert!(GamePage::start_overridden("mesh_count", &fixed));
        assert!(!GamePage::start_overridden("native_taa", &fixed));

        gp.reset_to_defaults();
        assert_eq!(gp.start_current(&dir, "mesh_count"), "auto");
        assert_eq!(gp.start_current(&dir, "native_taa"), "off");
        gp.save(&dir).unwrap();
        assert_eq!(gp.menu.get("mesh_count"), None);
        assert_eq!(gp.menu.get("native_taa"), None);
        assert_eq!(gp.menu.get("style"), Some("new"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_bounced_light_fix_starts_by_card_and_warns_only_where_it_is_needed() {
        const KEY: &str = "bounced_light_fix";
        let mut gp = GamePage::default();
        gp.vendor = crate::hw::VENDOR_NVIDIA;
        gp.device = 0x2208; // RTX 3080 Ti
        assert_eq!(gp.card_default(KEY), Some("on"));
        assert_eq!(gp.card_warning(KEY), None);
        gp.set_pending(KEY, "on");
        assert!(!gp.dirty(), "the card's own default is no change");
        gp.set_pending(KEY, "off");
        assert_eq!(gp.value(KEY), "off");
        assert_eq!(gp.card_warning(KEY), Some(BOUNCED_LIGHT_WARNING));
        gp.set_pending(KEY, "on");
        assert!(!gp.dirty());

        gp.device = 0x2204; // RTX 3090: not on the list
        assert_eq!(gp.card_default(KEY), Some("off"));
        gp.set_pending(KEY, "on");
        assert_eq!(gp.value(KEY), "on");
        assert_eq!(gp.card_warning(KEY), None);
        gp.set_pending(KEY, "off");
        assert!(!gp.dirty());
        assert_eq!(gp.card_warning(KEY), None);
        assert!(gp.game_visible(KEY));

        gp.vendor = crate::hw::VENDOR_AMD;
        gp.device = 0x2208;
        assert_eq!(gp.card_default(KEY), Some("off"));
        assert!(!gp.game_visible(KEY), "NVIDIA cards only");
        assert_eq!(gp.card_default("texture_detail"), None);
    }

    #[test]
    fn game_page_save_stamps_provenance_and_revive_vendor() {
        let dir = std::env::temp_dir().join(format!("rv-gamepage-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = gamesettings::settings_path(&dir);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        // Start with a minimal unstamped file.
        std::fs::write(&p, "[picture]\nmotion_blur = on\n").unwrap();

        let mut gp = GamePage::default();
        gp.vendor = crate::hw::VENDOR_NVIDIA;
        assert!(gp.propose(&dir, "upscaler", "dlss"));
        assert_eq!(gp.save(&dir).unwrap(), 1);

        let saved = Ini::load(&p);
        assert!(saved.text().starts_with("; Project ReVIve settings (schema = 1)\n"));
        assert_eq!(saved.get("revive_vendor"), Some("nvidia"));
        assert_eq!(saved.get("upscaler"), Some("dlss"));
        assert_eq!(saved.get("motion_blur"), Some("on"));

        // Seeded off values for other vendors stay hidden unless turned on.
        assert!(gp.game_visible("ray_reconstruction"));
        assert!(!gp.game_visible("ray_regeneration"));
        gp.vendor = crate::hw::VENDOR_AMD;
        gp.refresh(&dir);
        assert!(!gp.game_visible("ray_reconstruction"));
        assert!(gp.game_visible("ray_regeneration"));
        gp.vendor = crate::hw::VENDOR_INTEL;
        assert!(!gp.game_visible("ray_reconstruction"));
        assert!(!gp.game_visible("ray_regeneration"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
