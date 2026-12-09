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
    Settings(Page),
    Start,
    Hud,
}

impl View {
    const ALL: [View; 4] = [
        View::Settings(Page::Picture),
        View::Settings(Page::Untested),
        View::Start,
        View::Hud,
    ];
    fn title(self) -> &'static str {
        match self {
            View::Settings(p) => gamesettings::page_title(p),
            View::Start => "Start options",
            View::Hud => "Performance HUD",
        }
    }
}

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
            view: View::Settings(Page::Picture),
            shot_open: None,
            vendor: 0,
            all_cards: false,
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

    /// The page. A message for the status bar, when there is one.
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        data: &Path,
        fixed: &Fixed,
        game_running: bool,
    ) -> Option<(String, Color32)> {
        self.refresh(data);
        let mut out = None;
        ui.horizontal(|ui| {
            // The pages as the menu's tabs, each with how many options it has.
            let tabs: Vec<(&str, Option<String>, Option<Color32>)> = View::ALL
                .iter()
                .map(|&v| {
                    let n = match v {
                        View::Settings(p) => SETTINGS.iter().filter(|s| s.page == p).count(),
                        View::Start => START_OPTIONS.len(),
                        View::Hud => crate::hud::OPTIONS.len(),
                    };
                    (v.title(), Some(n.to_string()), None)
                })
                .collect();
            let active = View::ALL.iter().position(|&v| v == self.view).unwrap_or(0);
            if let Some(i) = theme::tab_strip(ui, &tabs, active, 17.0, 25.0) {
                self.view = View::ALL[i];
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let dirty = self.dirty();
                let can_save = dirty && !game_running;
                if ui
                    .add_enabled(can_save, theme::primary("Save", 17.0).min_size(egui::vec2(86.0, 25.0)))
                    .on_disabled_hover_text(if game_running {
                        "The game is running: change these in its menu (F10). Its writes and the launcher's would \
                         undo each other."
                    } else {
                        "Nothing changed."
                    })
                    .clicked()
                {
                    out = Some(match self.save(data) {
                        Ok(n) => (
                            format!("Game settings saved ({n} changes): they apply at the next start."),
                            GREEN,
                        ),
                        Err(e) => (format!("Game settings not saved: {e}"), RED),
                    });
                }
                if ui.add_enabled(dirty, theme::button("Revert")).clicked() {
                    self.pending.clear();
                    self.pending_start.clear();
                }
                if ui
                    .add(theme::button("Page to defaults"))
                    .on_hover_text("Every option of this page back to default (Save writes it).")
                    .clicked()
                {
                    self.page_to_defaults();
                }
                if dirty {
                    let n = self.pending.len() + self.pending_start.len();
                    ui.label(RichText::new(format!("{n} unsaved: saved by Save or at the next launch")).color(YELLOW));
                }
            });
        });
        ui.add_space(6.0);
        egui::ScrollArea::vertical()
            .id_salt("game-settings")
            .auto_shrink([false, false])
            .show(ui, |ui| match self.view {
                View::Settings(page) => self.settings_page(ui, page, fixed, data),
                View::Start => self.start_page(ui, fixed, data),
                View::Hud => {
                    let path = gamesettings::menu_path(data).display().to_string();
                    crate::hud::page(ui, &self.menu, &mut self.pending_start, &path);
                }
            });
        if let Some(n) = self.note.take() {
            out = Some((n, YELLOW));
        }
        out
    }

    fn page_to_defaults(&mut self) {
        match self.view {
            View::Settings(page) => {
                for s in SETTINGS.iter().filter(|s| s.page == page) {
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

    fn settings_page(&mut self, ui: &mut egui::Ui, page: Page, fixed: &Fixed, data: &Path) {
        theme::card(ui, |ui| {
            theme::heading(ui, gamesettings::page_title(page));
            ui.add(
                egui::Label::new(
                    RichText::new(match page {
                        Page::Picture => {
                            "The options whose effect was read in the title's code, and the runtime's own \
                             (upscaler, frame generation, Reflex, HUD). default leaves the title's own value."
                        }
                        Page::Untested => {
                            "Options the title reads whose effect on this PC is not known. Quality levels: low, \
                             medium, high, ultra. default leaves the title's own value."
                        }
                    })
                    .color(if page == Page::Untested { ORANGE } else { MUTED }),
                )
                .wrap(),
            );
            ui.label(
                RichText::new(format!(
                    "{}  (the game's menu, F10, writes the same file)",
                    gamesettings::settings_path(data).display()
                ))
                .small()
                .monospace()
                .color(FAINT),
            );
            ui.add_space(4.0);
            if page == Page::Picture && self.vendor != 0 {
                ui.checkbox(
                    &mut self.all_cards,
                    "Show the options of every maker's cards (DLSS, Reflex, Anti-Lag 2)",
                );
            }
            for s in SETTINGS.iter().filter(|s| s.page == page) {
                // Another maker's option stays shown while the file sets it.
                let set = self
                    .settings
                    .get(s.key)
                    .is_some_and(|v| !v.eq_ignore_ascii_case("default"));
                if self.offered(s.key, "") || set {
                    self.setting_row(ui, s, fixed);
                }
            }
        });
    }

    fn setting_row(&mut self, ui: &mut egui::Ui, s: &'static Setting, fixed: &Fixed) {
        let in_file = self.settings.get(s.key).unwrap_or("default").to_owned();
        let shown = self.pending.get(s.key).cloned().unwrap_or_else(|| in_file.clone());
        let pick = parse_value(s, &shown);
        let mut new: Option<String> = None;
        let pending = self.pending.contains_key(s.key);
        let id = ui.make_persistent_id(("setting-row", s.key));
        menu_row(ui, id, s.label, pending, |ui, hot| {
            if self.shot_open == Some(s.key) {
                let combo = ui.make_persistent_id(egui::IdSalt::new(("setting", s.key)));
                egui::Popup::open_id(ui.ctx(), combo.with("popup"));
            }
            let selected = match pick {
                Some(None) => "default".to_owned(),
                Some(Some(i)) => s.choices[i].text.to_owned(),
                None => format!("{shown} (ignored)"),
            };
            egui::ComboBox::from_id_salt(("setting", s.key))
                .selected_text(selected)
                .width(200.0)
                .height(360.0)
                .show_ui(ui, |ui| {
                    if theme::option(ui, pick == Some(None), format!("default ({})", default_meaning(s))).clicked() {
                        new = Some("default".into());
                    }
                    for (i, c) in s.choices.iter().enumerate() {
                        if !self.offered(s.key, c.text) && pick != Some(Some(i)) {
                            continue;
                        }
                        if theme::option(ui, pick == Some(Some(i)), c.text).clicked() {
                            new = Some(c.text.to_owned());
                        }
                    }
                });
            let (pill, color) = if pending {
                ("UNSAVED", YELLOW)
            } else if parse_value(s, &in_file) == Some(None) {
                ("DEFAULT", FAINT)
            } else {
                ("SET", GREEN)
            };
            ui.label(RichText::new(pill).small().color(tone(color, hot)));
            if let Some(f) = s.env.and_then(|v| fixed.first(v)) {
                ui.label(RichText::new(format!("{f} wins")).small().color(tone(ORANGE, hot)))
                    .on_hover_text(
                        "The launcher sets this variable for the run (Play card or your test switches): the runtime \
                     takes it over this file.",
                    );
            }
        })
        .on_hover_text(format!(
            "{}\nValues: {}.\n{}",
            s.key,
            gamesettings::values(s),
            s.env.map_or(String::new(), |v| format!("{v} wins over this file."))
        ));
        row_help(ui, &format!("{} {}", s.about, gamesettings::when(s.when)));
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
        theme::card(ui, |ui| {
            theme::heading(ui, "Start options");
            ui.add(
                egui::Label::new(
                    RichText::new(
                        "The menu's look and what the runtime takes at its start, kept in the menu's own file. The \
                         game's menu (F10) shows them on its start page. An option the launcher sets for the run (an \
                         orange note) goes first: change it on the Play card, or set it to game menu there.",
                    )
                    .color(MUTED),
                )
                .wrap(),
            );
            ui.label(
                RichText::new(gamesettings::menu_path(data).display().to_string())
                    .small()
                    .monospace()
                    .color(FAINT),
            );
            ui.add_space(4.0);
            for o in START_OPTIONS {
                self.start_row(ui, o, fixed);
            }
        });
    }

    fn start_row(&mut self, ui: &mut egui::Ui, o: &'static StartOption, fixed: &Fixed) {
        let in_file = gamesettings::start_value(&self.menu, o).to_owned();
        let shown = self
            .pending_start
            .get(o.key)
            .cloned()
            .unwrap_or_else(|| in_file.clone());
        let mut new: Option<String> = None;
        let pending = self.pending_start.contains_key(o.key);
        let id = ui.make_persistent_id(("start-row", o.key));
        menu_row(ui, id, o.label, pending, |ui, hot| {
            let name = |v: &str| {
                o.values
                    .iter()
                    .find(|(x, _)| *x == v)
                    .map_or(format!("{v} (not offered)"), |(_, n)| (*n).to_owned())
            };
            egui::ComboBox::from_id_salt(("start", o.key))
                .selected_text(name(&shown))
                .width(200.0)
                .show_ui(ui, |ui| {
                    for (v, n) in o.values {
                        let label = if *v == o.default {
                            format!("{n} (default)")
                        } else {
                            (*n).to_owned()
                        };
                        if theme::option(ui, shown == *v, label).clicked() {
                            new = Some((*v).to_owned());
                        }
                    }
                });
            let (pill, color) = if pending {
                ("UNSAVED", YELLOW)
            } else if self.menu.get(o.key).is_some() {
                ("SET", GREEN)
            } else {
                ("DEFAULT", FAINT)
            };
            ui.label(RichText::new(pill).small().color(tone(color, hot)));
            if let Some(f) = o.first.and_then(|f| fixed.first(f)) {
                ui.label(
                    RichText::new(format!("the launcher's {f} wins"))
                        .small()
                        .color(tone(ORANGE, hot)),
                );
            }
        })
        .on_hover_text(format!("{} in menu_style.ini", o.key));
        row_help(ui, o.help);
        if let Some(v) = new {
            if v == in_file {
                self.pending_start.remove(o.key);
            } else {
                self.pending_start.insert(o.key, v);
            }
        }
    }
}

/// A row as the menu's: its label at the left, a red dot before it while unsaved, the controls
/// after it (`add` is told whether the row is under the pointer). Under the pointer the row is
/// the picked row: a little lighter, a red bar at its left.
pub(crate) fn menu_row(
    ui: &mut egui::Ui,
    id: egui::Id,
    label: &str,
    pending: bool,
    add: impl FnOnce(&mut egui::Ui, bool),
) -> egui::Response {
    // Where the row was last frame: under the pointer?
    let last: Option<egui::Rect> = ui.ctx().data(|d| d.get_temp(id));
    let hot = last.is_some_and(|r| ui.rect_contains_pointer(r));
    let ground = ui.painter().add(egui::Shape::Noop);
    let row = ui.horizontal(|ui| {
        ui.set_min_height(28.0);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(286.0, ui.spacing().interact_size.y), egui::Sense::hover());
        if pending {
            ui.painter()
                .circle_filled(egui::pos2(rect.left() + 7.0, rect.center().y), 3.0, BRAND);
        }
        ui.painter().text(
            egui::pos2(rect.left() + 16.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            egui::FontId::proportional(13.0),
            WHITE,
        );
        add(ui, hot);
    });
    let r = row.response.rect;
    let full = egui::Rect::from_min_max(
        egui::pos2(r.left(), r.top() - 1.0),
        egui::pos2(ui.max_rect().right(), r.bottom() + 1.0),
    );
    ui.ctx().data_mut(|d| d.insert_temp(id, full));
    if hot {
        ui.painter().set(ground, theme::picked_shape(full));
    }
    row.response
}

/// A row's help under it, then the menu's thin line.
pub(crate) fn row_help(ui: &mut egui::Ui, text: &str) {
    ui.horizontal(|ui| {
        ui.add_space(16.0);
        ui.add(egui::Label::new(RichText::new(text).small().color(MUTED)).wrap());
    });
    ui.add_space(3.0);
    theme::row_line(ui);
    ui.add_space(1.0);
}

/// A state colour, the same under the pointer (the picked row stays dark).
fn tone(c: Color32, _hot: bool) -> Color32 {
    c
}
