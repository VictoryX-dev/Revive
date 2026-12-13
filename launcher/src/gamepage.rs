//! The "Game settings" tab: every option of the runtime's settings file, page
//! by page as its in-game menu (F10) shows them, and the menu's start options.
//! Changes are kept until Save (or a launch), then written into the same
//! files the menu writes, keeping their comments and unknown keys.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use eframe::egui::{self, Color32, RichText};

use crate::gamesettings::{
    self, Ini, Page, SETTINGS, START_OPTIONS, Setting, StartOption, default_meaning, parse_value, section,
};
use crate::theme::{self, BRAND, FAINT, GREEN, MUTED, ORANGE, RED, WHITE, YELLOW};

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Picture,
    Start,
    Hud,
}

impl View {
    const ALL: [View; 3] = [View::Picture, View::Start, View::Hud];
    fn title(self) -> &'static str {
        match self {
            View::Picture => "Graphics & Upscaling",
            View::Start => "Startup & Input",
            View::Hud => "Performance HUD",
        }
    }
}

/// Core graphics & upscaling keys surfaced first for everyday players.
const ESSENTIAL_PICTURE: &[&str] = &[
    "resolution",
    "frame_rate",
    "upscaler",
    "upscaler_mode",
    "frame_generation",
    "frame_generator",
    "sharpening",
    "reflex",
    "antilag2",
];

/// Display & menu keys shown in the first Startup & Input card.
const START_DISPLAY: &[&str] = &["display_mode", "stretch", "perf_overlay", "style", "see", "text"];

/// Controller & DualSense keys shown in the second Startup & Input card.
const START_INPUT: &[&str] = &[
    "controls",
    "prompts",
    "ds_triggers",
    "ds_trigger_strength",
    "ds_lightbar",
    "ds_haptics",
    "haptics_gain",
];

fn modified(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// What the run fixes over the files: the plan's environment and command line.
pub struct Fixed<'a> {
    pub env: &'a BTreeMap<String, String>,
    pub args: &'a [String],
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

/// Action returned by `GamePage::ui` to the parent launcher.
pub enum Action {
    Message((String, Color32)),
    ApplyRecommended,
    ApplyBest,
}

/// Plain-English one-line descriptions for everyday settings (full technical text stays in tooltips).
fn friendly_copy(key: &str) -> Option<&'static str> {
    match key {
        "resolution" => Some("Display resolution the game renders to."),
        "frame_rate" => Some("Caps maximum FPS for smoother frame pacing."),
        "upscaler" => Some("Boosts FPS by rendering lower and upscaling sharply."),
        "upscaler_mode" => Some("Balances image sharpness vs. frame rate."),
        "frame_generation" => Some("Inserts extra AI/interpolated frames for smoother motion."),
        "frame_generator" => Some("Chooses which engine generates extra frames."),
        "sharpening" => Some("Adds crispness after upscaling."),
        "reflex" => Some("Reduces input delay on NVIDIA GPUs."),
        "antilag2" => Some("Reduces input delay on AMD GPUs."),
        "texture_detail" => Some("Reduces texture resolution to save VRAM on smaller GPUs."),
        "hud_scale" => Some("Scales the in-game HUD elements up or down."),
        "hud_placement" => Some("Positions the in-game HUD for standard or ultrawide screens."),
        "exposure" => Some("Adjusts overall image brightness (EV)."),
        "first_person" => Some("Enables first-person camera mode."),
        "language" => Some("Language used for the in-game F10 menu and overlay."),
        "nvapi_cvv" => Some("Enables Resizable BAR VRAM upload on supported NVIDIA cards."),
        _ => None,
    }
}

/// Formats a raw choice token into a clean human label for pills and dropdowns.
fn pretty_choice(text: &str) -> String {
    match text.to_ascii_lowercase().as_str() {
        "off" => "Off".into(),
        "on" => "On".into(),
        "fsr" => "FSR".into(),
        "dlss" => "DLSS".into(),
        "dittosr" => "DittoSR".into(),
        "ditto" => "Ditto".into(),
        "boost" => "Boost".into(),
        "auto" => "Auto".into(),
        "mnk" => "KB & Mouse".into(),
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
fn auto_label(s: &Setting) -> String {
    let meaning = default_meaning(s);
    if meaning == "the title's own" {
        "Auto (Game default)".to_owned()
    } else if meaning.len() > 26 {
        "Auto".to_owned()
    } else {
        format!("Auto ({})", pretty_choice(&meaning))
    }
}

const SLIDER_KEYS: &[&str] = &["sharpening", "exposure", "hud_scale"];

pub struct GamePage {
    loaded: Option<(PathBuf, Option<SystemTime>, Option<SystemTime>)>,
    settings: Ini,
    menu: Ini,
    /// Unsaved: settings key -> its value text (`default` or a choice's text).
    pending: BTreeMap<&'static str, String>,
    /// Unsaved: start option key -> its value.
    pending_start: BTreeMap<&'static str, String>,
    view: View,
    /// `--screenshot --dialog combo`: this setting's drop-down opened, to see its list.
    pub shot_open: Option<&'static str>,
    /// The card's PCI vendor: the other makers' options are hidden.
    pub vendor: u32,
    /// Show every maker's options anyway.
    all_cards: bool,
    /// Live search query across Game Settings.
    search: String,
    /// A change that changed another option too: said in the foot.
    note: Option<String>,
}

impl Default for GamePage {
    fn default() -> Self {
        Self {
            loaded: None,
            settings: Ini::default(),
            menu: Ini::default(),
            pending: BTreeMap::new(),
            pending_start: BTreeMap::new(),
            view: View::Picture,
            shot_open: None,
            vendor: 0,
            all_cards: false,
            search: String::new(),
            note: None,
        }
    }
}

/// Options and choices that only one maker's cards have: (setting key, choice text or "" for
/// the whole option, the vendor it is for).
const ONE_MAKER: &[(&str, &str, u32)] = &[
    ("reflex", "", crate::hw::VENDOR_NVIDIA),
    ("nvapi_cvv", "", crate::hw::VENDOR_NVIDIA),
    ("upscaler", "dlss", crate::hw::VENDOR_NVIDIA),
    ("frame_generator", "dlss", crate::hw::VENDOR_NVIDIA),
    ("antilag2", "", crate::hw::VENDOR_AMD),
];

impl GamePage {
    /// A setting's value as it will start: unsaved first, then the file (`default` if neither).
    pub fn current(&mut self, data: &Path, key: &str) -> String {
        self.refresh(data);
        self.value(key)
    }

    fn value(&self, key: &str) -> String {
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
        let Some(s) = SETTINGS.iter().find(|s| s.key == key) else {
            return false;
        };
        let before = self.value(key);
        let in_file = self.settings.get(key).unwrap_or("default").to_owned();
        if parse_value(s, value) == parse_value(s, &in_file) {
            self.pending.remove(s.key);
        } else {
            self.pending.insert(s.key, value.to_owned());
        }
        self.value(key) != before.to_ascii_lowercase()
    }

    /// Whether this card's maker has `key` (with `choice`, or "" for the option itself).
    fn offered(&self, key: &str, choice: &str) -> bool {
        self.all_cards
            || self.vendor == 0
            || !ONE_MAKER
                .iter()
                .any(|(k, c, v)| *k == key && c.eq_ignore_ascii_case(choice) && *v != self.vendor)
    }

    /// Keeps the upscaler and frame generation agreeing after `key` changed: no frame generation
    /// without an upscaler; frame generation turns the upscaler on (its own maker's for DLSS or
    /// FSR, else the card's). The note for the foot, when something else changed.
    fn agree(&mut self, key: &str) -> Option<String> {
        let up = self.value("upscaler");
        let fg = self.value("frame_generation");
        let up_off = up == "off" || up == "default";
        let fg_on = fg != "off" && fg != "default";
        if key == "upscaler" && up_off && fg_on {
            self.set_pending("frame_generation", "off");
            return Some("Frame generation turned off too: it needs DLSS, FSR or DittoSR upscaling.".into());
        }
        if (key == "frame_generation" || key == "frame_generator") && fg_on && up_off {
            let by = self.value("frame_generator");
            let pick = match by.as_str() {
                "dlss" => "dlss",
                "fsr" => "fsr",
                "ditto" => "dittosr",
                _ if self.vendor == crate::hw::VENDOR_NVIDIA => "dlss",
                _ => "fsr",
            };
            self.set_pending("upscaler", pick);
            return Some(format!("Upscaler set to {pick}: frame generation needs one."));
        }
        None
    }

    fn set_pending(&mut self, key: &str, value: &str) {
        if let Some(s) = SETTINGS.iter().find(|s| s.key == key) {
            let in_file = self.settings.get(key).unwrap_or("default").to_owned();
            if parse_value(s, value) == parse_value(s, &in_file) {
                self.pending.remove(s.key);
            } else {
                self.pending.insert(s.key, value.to_owned());
            }
        }
    }

    /// `--screenshot --dialog hud`: the Performance HUD view.
    pub fn show_hud(&mut self) {
        self.view = View::Hud;
    }

    pub fn dirty(&self) -> bool {
        !self.pending.is_empty() || !self.pending_start.is_empty()
    }

    /// The files read again when they changed on disk (the game's menu wrote them) and nothing is unsaved.
    fn refresh(&mut self, data: &Path) {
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
            if let Some(s) = SETTINGS.iter().find(|s| s.key == *key) {
                settings.set(key, value, Some(section(s.page)));
            }
        }
        let mut menu = Ini::load(&gamesettings::menu_path(data));
        for (key, value) in &self.pending_start {
            if let Some(o) = START_OPTIONS.iter().find(|o| o.key == *key) {
                gamesettings::set_start(&mut menu, o, value);
            } else if crate::hud::option(key).is_some() {
                crate::hud::set_in(&mut menu, key, value);
            }
        }
        if !self.pending.is_empty() {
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

    /// The page. Returns an optional action (status message or preset request).
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        data: &Path,
        fixed: &Fixed,
        game_running: bool,
    ) -> Option<Action> {
        self.refresh(data);
        let mut out: Option<Action> = None;
        ui.horizontal(|ui| {
            let tabs: Vec<(&str, Option<String>, Option<Color32>)> = View::ALL
                .iter()
                .map(|&v| {
                    let dot = match v {
                        View::Picture => (!self.pending.is_empty()).then_some(YELLOW),
                        View::Start => self
                            .pending_start
                            .keys()
                            .any(|k| !k.starts_with("hud_"))
                            .then_some(YELLOW),
                        View::Hud => self
                            .pending_start
                            .keys()
                            .any(|k| k.starts_with("hud_"))
                            .then_some(YELLOW),
                    };
                    (v.title(), None, dot)
                })
                .collect();
            let active = View::ALL.iter().position(|&v| v == self.view).unwrap_or(0);
            if let Some(i) = theme::tab_strip(ui, &tabs, active, 14.0, 34.0) {
                self.view = View::ALL[i];
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let dirty = self.dirty();
                let can_save = dirty && !game_running;
                if ui
                    .add_enabled(can_save, theme::primary("Save", 16.0).min_size(egui::vec2(78.0, 30.0)))
                    .on_disabled_hover_text(if game_running {
                        "Close the game first, or change settings in the in-game menu (F10)."
                    } else {
                        "No unsaved changes."
                    })
                    .clicked()
                {
                    out = Some(Action::Message(match self.save(data) {
                        Ok(n) => (
                            format!(
                                "Game settings saved ({n} change{}): applies on next launch.",
                                if n == 1 { "" } else { "s" }
                            ),
                            GREEN,
                        ),
                        Err(e) => (format!("Game settings not saved: {e}"), RED),
                    }));
                }
                if dirty && ui.add(theme::button("Revert")).clicked() {
                    self.pending.clear();
                    self.pending_start.clear();
                }
                if ui
                    .add(theme::ghost("Reset page"))
                    .on_hover_text("Reset every option on this tab back to its default (Save writes it).")
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    self.page_to_defaults();
                }
                if dirty {
                    let n = self.pending.len() + self.pending_start.len();
                    theme::badge(ui, &format!("{n} unsaved"), YELLOW);
                }
            });
        });
        theme::row_line(ui);
        ui.add_space(12.0);

        // Quick search + 1-click presets bar (on Graphics & Startup tabs).
        if matches!(self.view, View::Picture | View::Start) {
            ui.horizontal(|ui| {
                let search_w = (ui.available_width() * 0.36).clamp(180.0, 280.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.search)
                        .hint_text("Search settings…")
                        .desired_width(search_w)
                        .margin(egui::Margin::symmetric(10, 6)),
                );
                if !self.search.is_empty()
                    && ui
                        .add(theme::small("Clear"))
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                {
                    self.search.clear();
                }
                if self.view == View::Picture {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(!game_running, theme::ghost("Best: Looks + FPS"))
                            .on_hover_text("Apply Ultra Quality upscaling, sharpening, low latency, and full textures.")
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            out = Some(Action::ApplyBest);
                        }
                        if ui
                            .add_enabled(!game_running, theme::ghost("Recommended for PC"))
                            .on_hover_text("Auto-tune graphics settings for your GPU and VRAM.")
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            out = Some(Action::ApplyRecommended);
                        }
                    });
                }
            });
            ui.add_space(10.0);
        }

        egui::ScrollArea::vertical()
            .id_salt("game-settings")
            .auto_shrink([false, false])
            .show(ui, |ui| match self.view {
                View::Picture => self.picture_page(ui, fixed, data),
                View::Start => self.start_page(ui, fixed, data),
                View::Hud => {
                    let path = gamesettings::menu_path(data).display().to_string();
                    crate::hud::page(ui, &self.menu, &mut self.pending_start, &path);
                }
            });
        if let Some(n) = self.note.take() {
            out = Some(Action::Message((n, YELLOW)));
        }
        out
    }

    fn page_to_defaults(&mut self) {
        match self.view {
            View::Picture => {
                for s in SETTINGS.iter() {
                    if self
                        .settings
                        .get(s.key)
                        .is_some_and(|v| !v.eq_ignore_ascii_case("default"))
                    {
                        self.pending.insert(s.key, "default".into());
                    } else {
                        self.pending.remove(s.key);
                    }
                }
            }
            View::Start => {
                for o in START_OPTIONS.iter().filter(|o| !o.keep) {
                    if gamesettings::start_value(&self.menu, o) != o.default {
                        self.pending_start.insert(o.key, o.default.to_owned());
                    } else {
                        self.pending_start.remove(o.key);
                    }
                }
            }
            View::Hud => {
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
        }
    }

    fn is_setting_visible(&self, s: &Setting) -> bool {
        let set = self
            .settings
            .get(s.key)
            .is_some_and(|v| !v.eq_ignore_ascii_case("default"));
        self.offered(s.key, "") || set
    }

    fn matches_search(&self, label: &str, key: &str, about: &str) -> bool {
        let q = self.search.trim().to_ascii_lowercase();
        if q.is_empty() {
            return true;
        }
        let friendly = friendly_copy(key).unwrap_or("");
        label.to_ascii_lowercase().contains(&q)
            || key.to_ascii_lowercase().contains(&q)
            || friendly.to_ascii_lowercase().contains(&q)
            || about.to_ascii_lowercase().contains(&q)
    }

    fn picture_page(&mut self, ui: &mut egui::Ui, fixed: &Fixed, data: &Path) {
        let searching = !self.search.trim().is_empty();
        let essentials: Vec<&'static Setting> = ESSENTIAL_PICTURE
            .iter()
            .filter_map(|k| SETTINGS.iter().find(|s| s.page == Page::Picture && s.key == *k))
            .filter(|s| self.is_setting_visible(s) && self.matches_search(s.label, s.key, s.about))
            .collect();
        if !essentials.is_empty() {
            theme::card(ui, |ui| {
                theme::heading(ui, "Display & Upscaling");
                ui.label(
                    RichText::new(
                        "Core resolution, upscaler, frame generation, and latency settings. Also editable in-game via F10.",
                    )
                    .size(12.5)
                    .color(MUTED),
                );
                ui.add_space(10.0);
                for (idx, s) in essentials.iter().enumerate() {
                    self.setting_row(ui, s, fixed, idx + 1 < essentials.len());
                }
            });
        }

        let others: Vec<&'static Setting> = SETTINGS
            .iter()
            .filter(|s| s.page == Page::Picture && !ESSENTIAL_PICTURE.contains(&s.key))
            .filter(|s| self.is_setting_visible(s) && self.matches_search(s.label, s.key, s.about))
            .collect();
        if !others.is_empty() {
            theme::card(ui, |ui| {
                theme::heading(ui, "Visuals & Camera");
                ui.label(
                    RichText::new(
                        "Additional verified picture and in-game HUD options. Auto keeps the game's own value.",
                    )
                    .size(12.5)
                    .color(MUTED),
                );
                ui.add_space(10.0);
                for (idx, s) in others.iter().enumerate() {
                    self.setting_row(ui, s, fixed, idx + 1 < others.len());
                }
            });
        }

        let untested: Vec<&'static Setting> = SETTINGS
            .iter()
            .filter(|s| s.page == Page::Untested)
            .filter(|s| self.is_setting_visible(s) && self.matches_search(s.label, s.key, s.about))
            .collect();
        let active_untested = untested
            .iter()
            .filter(|s| {
                self.pending.contains_key(s.key)
                    || self
                        .settings
                        .get(s.key)
                        .is_some_and(|v| !v.eq_ignore_ascii_case("default"))
            })
            .count();
        if searching && essentials.is_empty() && others.is_empty() && untested.is_empty() {
            theme::card(ui, |ui| {
                ui.label(RichText::new("No settings match your search.").color(MUTED));
            });
            return;
        }
        if !searching || !untested.is_empty() {
            let summary = if active_untested > 0 {
                format!("{active_untested} experimental active")
            } else {
                format!("{} experimental options", untested.len())
            };
            collapsible_card(
                ui,
                "game-settings-advanced",
                "Advanced & Experimental",
                &summary,
                active_untested > 0 || searching,
                |ui| {
                    if self.vendor != 0 {
                        ui.checkbox(
                            &mut self.all_cards,
                            "Show options for all GPU vendors (DLSS, Reflex, Anti-Lag 2)",
                        );
                        ui.add_space(6.0);
                    }
                    ui.label(
                        RichText::new(format!(
                            "Settings file: {}",
                            gamesettings::settings_path(data).display()
                        ))
                        .small()
                        .monospace()
                        .color(FAINT),
                    );
                    ui.add_space(10.0);
                    theme::section_eyebrow(ui, "Untested game options");
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "Options read by the game whose PC behaviour is not yet fully verified. Leave at Auto unless testing.",
                            )
                            .size(12.5)
                            .color(ORANGE),
                        )
                        .wrap(),
                    );
                    ui.add_space(8.0);
                    for (idx, s) in untested.iter().enumerate() {
                        self.setting_row(ui, s, fixed, idx + 1 < untested.len());
                    }
                },
            );
        }
    }

    fn setting_row(&mut self, ui: &mut egui::Ui, s: &'static Setting, fixed: &Fixed, divider: bool) {
        let in_file = self.settings.get(s.key).unwrap_or("default").to_owned();
        let shown = self.pending.get(s.key).cloned().unwrap_or_else(|| in_file.clone());
        let pick = parse_value(s, &shown);
        let mut new: Option<String> = None;
        let pending = self.pending.contains_key(s.key);
        let overridden = s.env.and_then(|v| fixed.first(v));
        let badge = if pending {
            Some(("Unsaved", YELLOW))
        } else if overridden.is_some() {
            Some(("Overridden", ORANGE))
        } else if parse_value(s, &in_file) != Some(None) {
            Some(("Custom", GREEN))
        } else {
            None
        };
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
            && total_pill_chars <= 28;
        let help = friendly_copy(s.key).unwrap_or(s.about);
        let id = ui.make_persistent_id(("setting-row", s.key));
        let resp = menu_row(ui, id, s.label, help, badge, pending, |ui, _hot| {
            if use_slider {
                // Stepped slider: index 0 = Auto/default, 1..=N = choices.
                let count = offered_choices.len() + 1;
                let cur_idx = match pick {
                    Some(Some(ci)) => offered_choices
                        .iter()
                        .position(|(i, _)| *i == ci)
                        .map_or(0, |p| p + 1),
                    _ => 0,
                };
                let label = if cur_idx == 0 {
                    "Auto".to_owned()
                } else {
                    pretty_choice(offered_choices[cur_idx - 1].1)
                };
                if cur_idx > 0 && ui.add(theme::small("Reset")).clicked() {
                    new = Some("default".into());
                }
                if let Some(next) = theme::stepped_slider(
                    ui,
                    ui.make_persistent_id(("slider", s.key)),
                    cur_idx,
                    count,
                    &label,
                ) {
                    new = Some(if next == 0 {
                        "default".into()
                    } else {
                        offered_choices[next - 1].1.to_owned()
                    });
                }
            } else if use_pills {
                // One-click segmented pill bar: Auto + offered choices.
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
                if let Some(next) = theme::seg_labels(ui, active, &labels) {
                    new = Some(if next == 0 {
                        "default".into()
                    } else {
                        offered_choices[next - 1].1.to_owned()
                    });
                }
            } else {
                if self.shot_open == Some(s.key) {
                    let combo = ui.make_persistent_id(egui::IdSalt::new(("setting", s.key)));
                    egui::Popup::open_id(ui.ctx(), combo.with("popup"));
                }
                let selected = match pick {
                    Some(None) => auto_label(s),
                    Some(Some(i)) => pretty_choice(s.choices[i].text),
                    None => format!("{shown} (ignored)"),
                };
                egui::ComboBox::from_id_salt(("setting", s.key))
                    .selected_text(selected)
                    .width(210.0)
                    .height(340.0)
                    .show_ui(ui, |ui| {
                        if theme::option(ui, pick == Some(None), format!("Auto ({})", default_meaning(s))).clicked() {
                            new = Some("default".into());
                        }
                        for (i, c) in s.choices.iter().enumerate() {
                            if !self.offered(s.key, c.text) && pick != Some(Some(i)) {
                                continue;
                            }
                            if theme::option(ui, pick == Some(Some(i)), pretty_choice(c.text)).clicked() {
                                new = Some(c.text.to_owned());
                            }
                        }
                    });
            }
        });
        let tip = match &overridden {
            Some(f) => format!(
                "{}\n{}\nOverridden by launcher: {f}\nKey: {} ({})",
                s.about,
                gamesettings::when(s.when),
                s.key,
                gamesettings::values(s)
            ),
            None => format!(
                "{}\n{}\nKey: {} ({})",
                s.about,
                gamesettings::when(s.when),
                s.key,
                gamesettings::values(s)
            ),
        };
        resp.on_hover_text(tip);
        if divider {
            theme::row_line(ui);
        }
        if let Some(v) = new {
            if parse_value(s, &v) == parse_value(s, &in_file) {
                self.pending.remove(s.key);
            } else {
                self.pending.insert(s.key, v);
            }
            if let Some(n) = self.agree(s.key) {
                self.note = Some(n);
            }
        }
    }

    fn start_page(&mut self, ui: &mut egui::Ui, fixed: &Fixed, data: &Path) {
        let searching = !self.search.trim().is_empty();
        let display_opts: Vec<&'static StartOption> = START_OPTIONS
            .iter()
            .filter(|o| START_DISPLAY.contains(&o.key) && self.matches_search(o.label, o.key, o.help))
            .collect();
        let input_opts: Vec<&'static StartOption> = START_OPTIONS
            .iter()
            .filter(|o| START_INPUT.contains(&o.key) && self.matches_search(o.label, o.key, o.help))
            .collect();
        let adv_opts: Vec<&'static StartOption> = START_OPTIONS
            .iter()
            .filter(|o| {
                !START_DISPLAY.contains(&o.key)
                    && !START_INPUT.contains(&o.key)
                    && self.matches_search(o.label, o.key, o.help)
            })
            .collect();

        if searching && display_opts.is_empty() && input_opts.is_empty() && adv_opts.is_empty() {
            theme::card(ui, |ui| {
                ui.label(RichText::new("No startup options match your search.").color(MUTED));
            });
            return;
        }

        if !display_opts.is_empty() {
            theme::card(ui, |ui| {
                theme::heading(ui, "Display & In-Game Menu");
                ui.label(
                    RichText::new("Window startup behaviour, F9 performance HUD on launch, and F10 menu styling.")
                        .size(12.5)
                        .color(MUTED),
                );
                ui.add_space(10.0);
                for (idx, o) in display_opts.iter().enumerate() {
                    self.start_row(ui, o, fixed, idx + 1 < display_opts.len());
                }
            });
        }

        if !input_opts.is_empty() {
            theme::card(ui, |ui| {
                theme::heading(ui, "Controller & DualSense");
                ui.label(
                    RichText::new("Input device handling, button prompts, adaptive triggers, haptics, and light bar.")
                        .size(12.5)
                        .color(MUTED),
                );
                ui.add_space(10.0);
                for (idx, o) in input_opts.iter().enumerate() {
                    self.start_row(ui, o, fixed, idx + 1 < input_opts.len());
                }
            });
        }

        if !searching || !adv_opts.is_empty() {
            let active_adv = adv_opts
                .iter()
                .filter(|o| {
                    self.pending_start.contains_key(o.key)
                        || self.menu.get(o.key).is_some_and(|v| v != o.default)
                })
                .count();
            let summary = if active_adv > 0 {
                format!("{active_adv} customized")
            } else {
                format!("{} options", adv_opts.len())
            };
            collapsible_card(
                ui,
                "start-options-advanced",
                "Advanced Startup Options",
                &summary,
                active_adv > 0 || searching,
                |ui| {
                    ui.label(
                        RichText::new(
                            "Memory budgets, console profile overrides, frame-gen pacing backend, and advisor checks.",
                        )
                        .size(12.5)
                        .color(MUTED),
                    );
                    ui.label(
                        RichText::new(format!("Menu file: {}", gamesettings::menu_path(data).display()))
                            .small()
                            .monospace()
                            .color(FAINT),
                    );
                    ui.add_space(10.0);
                    for (idx, o) in adv_opts.iter().enumerate() {
                        self.start_row(ui, o, fixed, idx + 1 < adv_opts.len());
                    }
                },
            );
        }
    }

    fn start_row(&mut self, ui: &mut egui::Ui, o: &'static StartOption, fixed: &Fixed, divider: bool) {
        let in_file = gamesettings::start_value(&self.menu, o).to_owned();
        let shown = self
            .pending_start
            .get(o.key)
            .cloned()
            .unwrap_or_else(|| in_file.clone());
        let mut new: Option<String> = None;
        let pending = self.pending_start.contains_key(o.key);
        let overridden = o.first.and_then(|f| fixed.first(f));
        let badge = if pending {
            Some(("Unsaved", YELLOW))
        } else if overridden.is_some() {
            Some(("Overridden", ORANGE))
        } else if self.menu.get(o.key).is_some() {
            Some(("Custom", GREEN))
        } else {
            None
        };
        let use_slider = o.key == "see";
        let total_chars: usize = o.values.iter().map(|(_, n)| n.len()).sum();
        let use_pills = !use_slider && o.values.len() <= 4 && total_chars <= 32;
        let id = ui.make_persistent_id(("start-row", o.key));
        let resp = menu_row(ui, id, o.label, o.help, badge, pending, |ui, _hot| {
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
                    .width(210.0)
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
        let tip = match &overridden {
            Some(f) => format!(
                "{}\nOverridden by launcher: {f}\nKey: {} in menu_style.ini",
                o.help, o.key
            ),
            None => format!("{}\nKey: {} in menu_style.ini", o.help, o.key),
        };
        resp.on_hover_text(tip);
        if divider {
            theme::row_line(ui);
        }
        if let Some(v) = new {
            if v == in_file {
                self.pending_start.remove(o.key);
            } else {
                self.pending_start.insert(o.key, v);
            }
        }
    }
}

/// Clean 2-column setting row: label + short plain-English description on the left,
/// control right-aligned on the right, subtle rounded hover surface.
pub(crate) fn menu_row(
    ui: &mut egui::Ui,
    id: egui::Id,
    label: &str,
    help: &str,
    badge: Option<(&str, Color32)>,
    pending: bool,
    add: impl FnOnce(&mut egui::Ui, bool),
) -> egui::Response {
    let last: Option<egui::Rect> = ui.ctx().data(|d| d.get_temp(id));
    let hot = last.is_some_and(|r| ui.rect_contains_pointer(r));
    let ground = ui.painter().add(egui::Shape::Noop);
    let total_w = ui.available_width();
    let left_w = (total_w * 0.48).clamp(200.0, 440.0);
    let row = ui.horizontal(|ui| {
        ui.set_min_height(50.0);
        ui.add_space(6.0);
        ui.allocate_ui_with_layout(
            egui::vec2(left_w, 0.0),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.add_space(7.0);
                ui.horizontal(|ui| {
                    if pending {
                        let (dot, _) = ui.allocate_exact_size(egui::vec2(8.0, 14.0), egui::Sense::hover());
                        ui.painter().circle_filled(dot.center(), 3.0, BRAND);
                    }
                    ui.label(RichText::new(label).font(theme::semi(13.5)).color(WHITE));
                    if let Some((text, color)) = badge {
                        theme::badge(ui, text, color);
                    }
                });
                if !help.is_empty() {
                    ui.add(egui::Label::new(RichText::new(help).size(12.0).color(MUTED)).wrap());
                }
                ui.add_space(7.0);
            },
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_space(6.0);
            add(ui, hot);
        });
    });
    let r = row.response.rect;
    let full = egui::Rect::from_min_max(
        egui::pos2(r.left(), r.top()),
        egui::pos2(ui.max_rect().right(), r.bottom()),
    );
    ui.ctx().data_mut(|d| d.insert_temp(id, full));
    if hot {
        ui.painter().set(ground, theme::picked_shape(full));
    }
    row.response
}

/// A clean collapsible card used for progressive disclosure in Game Settings and HUD.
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
    theme::card_frame().show(ui, |ui| {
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
