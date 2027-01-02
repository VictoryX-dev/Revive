//! Settings: the two profiles (Quality, Performance) that set several game settings at once,
//! then one category at a time from the list on the left (with how many of its settings differ
//! from the defaults), a few everyday rows first and the rest behind "More options". The top
//! bar's search shows every matching setting instead. Rows come from three places: the
//! launcher's own options (saved at once), the game's settings file and the menu's start options
//! (both kept as unsaved until Save or Play). A start option the launcher sets for the run is not
//! shown (the launcher's row stands for it).

use super::play::{Profile, frame_cap_combo, window_combo};
use super::*;
use crate::gamesettings::{Page as SettingsPage, SETTINGS};
use crate::settings::{Pick, PromptsChoice};
use crate::theme::{Icon, RowMarks};

/// A launcher option shown among the game's settings.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Own {
    Console,
    FrameRate,
    Window,
    StreamBudget,
    Prompts,
    DsTriggers,
    PerfOverlay,
    Intro,
    Trainer,
    AllCards,
    PlainBackground,
}

/// One row of a category.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Item {
    /// A key of the game's settings file.
    Game(&'static str),
    /// A start option of the menu's file.
    Start(&'static str),
    Own(Own),
}

use Item::{Game as G, Own as L, Start as S};

struct Category {
    name: &'static str,
    icon: Icon,
    about: &'static str,
    main: &'static [Item],
    more: &'static [Item],
}

/// The index of the performance overlay's category (it shows the HUD page).
pub(super) const HUD_CATEGORY: usize = 4;

static CATEGORIES: [Category; 8] = [
    Category {
        name: "Display",
        icon: Icon::Monitor,
        about: "The window, the size the game draws at, and the frame-rate cap.",
        main: &[
            L(Own::Window),
            S("display_mode"),
            G("resolution"),
            L(Own::FrameRate),
            G("frame_rate"),
            S("stretch"),
        ],
        more: &[
            G("exposure"),
            G("gamma"),
            G("sync_interval"),
            G("scaling_mode"),
            G("hud_scale"),
            G("hud_placement"),
            G("first_person"),
        ],
    },
    Category {
        name: "Upscaling & frames",
        icon: Icon::Spark,
        about: "How the picture is drawn and scaled up, and frames made between real ones.",
        main: &[
            G("upscaler"),
            G("upscaler_mode"),
            G("dlss_model"),
            G("upscaler_sharpening"),
            G("ray_reconstruction"),
            G("rr_model"),
            G("ray_regeneration"),
            S("mip_bias"),
            G("frame_generation"),
            G("frame_generator"),
            G("antilag2"),
            G("reflex"),
        ],
        more: &[
            G("taa"),
            S("native_taa"),
            G("motion_blur"),
            G("motion_blur_limit"),
            G("motion_blur_scale"),
            S("fsr_version"),
            S("fg_backend"),
            S("xefg_queue"),
            S("mfg_unlocker"),
            G("nvapi_cvv"),
        ],
    },
    Category {
        name: "World & detail",
        icon: Icon::Layers,
        about: "What the game draws: the console it targets and its textures.",
        main: &[L(Own::Console), S("console"), G("texture_detail"), G("heat_mirage"), G("bounced_light_fix")],
        more: &[],
    },
    Category {
        name: "Performance",
        icon: Icon::Gauge,
        about: "Memory budgets, mesh draws and checks at startup.",
        main: &[L(Own::StreamBudget), S("stream_budget"), S("card_budget"), S("advisor")],
        more: &[S("mesh_count")],
    },
    Category {
        name: "Performance overlay",
        icon: Icon::Chart,
        about: "The FPS and frame-time overlay (F9 in the game).",
        main: &[L(Own::PerfOverlay), S("perf_overlay")],
        more: &[],
    },
    Category {
        name: "Controls",
        icon: Icon::Pad,
        about: "Pads, button pictures and the DualSense's extras.",
        main: &[
            S("controls"),
            L(Own::Prompts),
            S("prompts"),
            L(Own::DsTriggers),
            S("ds_triggers"),
            S("ds_trigger_strength"),
            S("ds_haptics"),
            S("ds_speaker_volume"),
        ],
        more: &[S("ds_lightbar"), S("haptics_gain")],
    },
    Category {
        name: "In-game menu",
        icon: Icon::Menu,
        about: "The menu over the game (F10): its look and language.",
        main: &[S("style"), S("see"), S("text"), G("language")],
        more: &[],
    },
    Category {
        name: "Launcher & look",
        icon: Icon::Window,
        about: "What this launcher does at the start of the game, and how it looks.",
        main: &[
            L(Own::Intro),
            L(Own::Trainer),
            L(Own::AllCards),
            L(Own::PlainBackground),
        ],
        more: &[],
    },
];

/// The settings file's options no category names (shown under Display's More options), and the
/// untested ones (under World & detail's).
fn leftovers(untested: bool) -> Vec<&'static str> {
    let named = |k: &str| {
        CATEGORIES
            .iter()
            .flat_map(|c| c.main.iter().chain(c.more))
            .any(|i| matches!(i, G(x) if *x == k))
    };
    SETTINGS
        .iter()
        .filter(|s| (s.page == SettingsPage::Untested) == untested && !named(s.key))
        .map(|s| s.key)
        .collect()
}

impl Own {
    fn title(self) -> &'static str {
        match self {
            Own::Console => "Console",
            Own::FrameRate => "Frame-rate cap",
            Own::Window => "Window at the start",
            Own::StreamBudget => "Stream budget",
            Own::Prompts => "Button prompts",
            Own::DsTriggers => "DualSense triggers",
            Own::PerfOverlay => "FPS overlay at start",
            Own::Intro => "Play the intro video",
            Own::Trainer => "Controller in mod menus",
            Own::AllCards => "Show every card maker's options",
            Own::PlainBackground => "Plain background",
        }
    }

    fn help(self) -> &'static str {
        match self {
            Own::Console => "Which console the game thinks it runs on. Auto picks by your card's memory.",
            Own::FrameRate => "Highest frames per second. A steady cap feels smoother than a high one.",
            Own::Window => "A window, borderless or fullscreen. Alt+Enter switches it in the game.",
            Own::StreamBudget => "Memory for streamed textures. Auto suits your card; lower only if textures stall.",
            Own::Prompts => "Which button pictures the game shows. Auto follows the pad you use.",
            Own::DsTriggers => "Trigger resistance and rumble on a DualSense, over USB and Bluetooth.",
            Own::PerfOverlay => "Shows FPS and frame times from the start. F9 shows or hides it in the game.",
            Own::Intro => "Off goes straight to the game.",
            Own::Trainer => "Mod menus get controller support. On by default.",
            Own::AllCards => "Also shows options only other makers' cards use (DLSS, Reflex, Anti-Lag 2).",
            Own::PlainBackground => "A plain dark window instead of the picture and the glass panels.",
        }
    }

    /// Whether it differs from the launcher's default.
    fn changed(self, u: &UserSettings, all_cards: bool) -> bool {
        let d = UserSettings::default();
        match self {
            Own::Console => u.console != d.console,
            Own::FrameRate => u.frame_rate != d.frame_rate,
            Own::Window => u.display_mode != d.display_mode,
            Own::StreamBudget => u.stream_budget != d.stream_budget,
            Own::Prompts => u.prompts != d.prompts,
            Own::DsTriggers => u.ds_triggers != d.ds_triggers,
            Own::PerfOverlay => u.perf_overlay != d.perf_overlay,
            Own::Intro => u.intro_video != d.intro_video,
            Own::Trainer => u.trainer != d.trainer,
            Own::AllCards => all_cards,
            Own::PlainBackground => u.plain_background != d.plain_background,
        }
    }
}

impl LauncherApp {
    /// Whether a row is shown on this PC: a start option the launcher sets for the run is not
    /// (the launcher's own row stands for it), nor one for another maker's card.
    fn item_shown(&self, item: Item) -> bool {
        let fixed = crate::gamepage::Fixed {
            env: &self.d.plan.env,
            args: &self.d.plan.args,
        };
        match item {
            G(k) => {
                self.game_page.game_visible(k)
                    && !crate::gamepage::GamePage::game_overridden(k, &fixed)
                    && self.game_page.model_visible(
                        k,
                        self.hw.gpu().is_some_and(crate::hw::GpuInfo::is_rtx),
                        &fixed,
                        |dll| self.d.facts.paths.has_dlss_file(fixed.env, dll),
                    )
            }
            S(k) => self.game_page.start_visible(k) && !crate::gamepage::GamePage::start_overridden(k, &fixed),
            L(_) => true,
        }
    }

    fn item_changed(&self, item: Item) -> bool {
        match item {
            G(k) => self.game_page.game_changed(k),
            S(k) => self.game_page.start_changed(k),
            L(o) => o.changed(&self.user, self.game_page.all_cards),
        }
    }

    fn item_text(item: Item) -> String {
        match item {
            G(k) | S(k) => crate::gamepage::GamePage::search_text(k),
            L(o) => format!("{} {} launcher", o.title(), o.help()).to_lowercase(),
        }
    }

    /// A category's rows, the everyday ones and the rest.
    fn category_items(i: usize) -> (Vec<Item>, Vec<Item>) {
        let c = &CATEGORIES[i];
        let mut more: Vec<Item> = c.more.to_vec();
        match i {
            0 => more.extend(leftovers(false).into_iter().map(G)),
            2 => more.extend(leftovers(true).into_iter().map(G)),
            _ => {}
        }
        (c.main.to_vec(), more)
    }

    /// How many shown settings of a category differ from their defaults.
    fn category_changes(&self, i: usize) -> usize {
        let (main, more) = Self::category_items(i);
        let n = main
            .iter()
            .chain(&more)
            .filter(|it| self.item_shown(**it) && self.item_changed(**it))
            .count();
        if i == HUD_CATEGORY {
            n + self.game_page.hud_changes()
        } else {
            n
        }
    }

    pub(super) fn settings_page(&mut self, ui: &mut egui::Ui) {
        let data = self.d.facts.paths.data_dir.clone();
        self.game_page.refresh(&data);
        let dirty = self.game_page.dirty();
        let running = self.game.is_some();
        let (mut save, mut revert, mut export, mut import, mut reset) = (false, false, false, false, false);
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                theme::page_title(ui, "Settings");
                ui.add_space(4.0);
                theme::info_line(
                    ui,
                    Icon::Info,
                    theme::LILAC,
                    "Game settings are kept when you press Save or Play. Launcher options save at once.",
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                save = ui
                    .add_enabled(dirty && !running, theme::slant("Save"))
                    .on_hover_text("Write the changed game settings (Ctrl+S).")
                    .on_disabled_hover_text(if running {
                        "Close the game first, or change them in the game's menu (F10)."
                    } else {
                        "Nothing to save."
                    })
                    .clicked();
                if dirty {
                    revert = ui
                        .add(theme::button("Revert"))
                        .on_hover_text("Drop the unsaved changes.")
                        .clicked();
                }
                ui.add_space(8.0);
                reset = ui
                    .add(theme::ghost("Reset all…"))
                    .on_hover_text("Every setting back to its default (asks first).")
                    .clicked();
                import = ui
                    .add(theme::ghost("Import…"))
                    .on_hover_text("Read settings from a file made with Export.")
                    .clicked();
                export = ui
                    .add(theme::ghost("Export…"))
                    .on_hover_text("Save your settings to a file, for another PC or as a copy.")
                    .clicked();
            });
        });
        ui.add_space(18.0);

        let query = self.search.trim().to_lowercase();
        if query.is_empty() {
            self.profiles(ui);
            ui.add_space(20.0);
            theme::row_line(ui);
            ui.add_space(18.0);
            let list_w = 236.0;
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(list_w, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        theme::panel(ui, egui::Margin::symmetric(8, 10), |ui| {
                            ui.set_width(ui.available_width());
                            self.category_list(ui);
                        });
                    },
                );
                ui.add_space(26.0);
                ui.vertical(|ui| {
                    let cat = self.settings_cat;
                    theme::card(ui, |ui| self.category_body(ui, cat));
                });
            });
        } else {
            self.search_results(ui, &query);
        }
        if let Some(n) = self.game_page.note.take() {
            self.message = Some((n, YELLOW));
        }
        if save {
            self.save_game_settings();
        }
        if revert {
            self.game_page.revert();
        }
        if reset {
            self.confirm = Some(Confirm::ResetAll);
        }
        if export {
            self.export_settings();
        }
        if import {
            self.import_settings();
        }
    }

    fn export_settings(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .set_title("Export settings")
            .set_file_name("revive-settings.toml")
            .add_filter("ReVIve settings", &["toml"])
            .save_file()
        else {
            return;
        };
        let b = crate::bundle::Bundle::gather(&self.user, &self.d.facts.paths.data_dir);
        self.message = Some(match b.write(&path) {
            Ok(()) => (
                format!(
                    "Settings exported to {}.{}",
                    path.display(),
                    if self.game_page.dirty() {
                        " Unsaved changes are not in it: Save first to include them."
                    } else {
                        ""
                    }
                ),
                GREEN,
            ),
            Err(e) => (format!("Not exported: {e}"), RED),
        });
    }

    fn import_settings(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .set_title("Import settings")
            .add_filter("ReVIve settings", &["toml"])
            .pick_file()
        else {
            return;
        };
        match crate::bundle::Bundle::read(&path) {
            Ok(b) => {
                b.launcher.apply(&mut self.user);
                let data = self.d.facts.paths.data_dir.clone();
                let n = self.game_page.import(&data, &b.game_settings, &b.menu_style);
                self.message = Some((
                    format!(
                        "Settings imported: {n} game setting{} changed. Press Save to keep them.",
                        if n == 1 { "" } else { "s" }
                    ),
                    GREEN,
                ));
            }
            Err(e) => self.message = Some((e, RED)),
        }
    }

    /// The two profile cards and how the settings stand against them.
    fn profiles(&mut self, ui: &mut egui::Ui) {
        let data = self.d.facts.paths.data_dir.clone();
        let rec = self.recommended_profile();
        let differ = |me: &mut Self, p: Profile| {
            me.profile_values(p)
                .into_iter()
                .filter(|(k, v)| me.game_page.current(&data, k) != v.to_ascii_lowercase())
                .count()
        };
        let dq = differ(self, Profile::Quality);
        let dp = differ(self, Profile::Performance);
        let matching = if dq == 0 {
            Some(Profile::Quality)
        } else if dp == 0 {
            Some(Profile::Performance)
        } else {
            None
        };
        let mut pick = None;
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(egui::vec2(236.0, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.label(RichText::new("Profile").font(theme::semi(17.0)).color(WHITE));
                ui.add(
                    egui::Label::new(
                        RichText::new("Sets several settings at once. Each one stays yours to change.")
                            .font(theme::body(12.5))
                            .color(MUTED),
                    )
                    .wrap(),
                );
            });
            ui.add_space(26.0);
            ui.vertical(|ui| {
                ui.columns(2, |c| {
                    for (col, p, desc) in [
                        (0, Profile::Quality, "The best picture with a good frame rate: Ultra Quality upscaling, light sharpening, no frame generation."),
                        (1, Profile::Performance, "More frames per second: upscaling quality by your card and screen, console and memory on auto, 60 fps."),
                    ] {
                        if profile_card(&mut c[col], p.name(), desc, matching == Some(p), rec == p, self.game.is_none()).clicked() {
                            pick = Some(p);
                        }
                    }
                });
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let base = matching.unwrap_or(rec);
                    match matching {
                        Some(p) => {
                            ui.label(RichText::new(p.name()).font(theme::semi(13.0)).color(WHITE));
                            ui.label(RichText::new("· every setting as the profile sets it").font(theme::body(13.0)).color(MUTED));
                        }
                        None => {
                            let n = if base == Profile::Quality { dq } else { dp };
                            let (sq, _) = ui.allocate_exact_size(egui::vec2(9.0, 14.0), Sense::hover());
                            ui.painter()
                                .rect_filled(egui::Rect::from_center_size(sq.center(), egui::vec2(8.0, 8.0)), 0.0, BRAND);
                            ui.label(RichText::new("Custom").font(theme::semi(13.0)).color(WHITE));
                            ui.label(
                                RichText::new(format!(
                                    "· {n} setting{} differ from {}",
                                    if n == 1 { "" } else { "s" },
                                    base.name()
                                ))
                                .font(theme::body(13.0))
                                .color(MUTED),
                            );
                            if theme::link(ui, &format!("Back to {}", base.name()), BRAND).clicked() {
                                pick = Some(base);
                            }
                        }
                    }
                });
            });
        });
        if let Some(p) = pick {
            self.apply_profile(p);
        }
    }

    /// The categories, with how many of each differ from the defaults.
    fn category_list(&mut self, ui: &mut egui::Ui) {
        for (i, c) in CATEGORIES.iter().enumerate() {
            let on = self.settings_cat == i;
            let n = self.category_changes(i);
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 40.0), Sense::click());
            let p = ui.painter();
            if on {
                p.rect_filled(rect, 0.0, egui::Color32::from_white_alpha(16));
                p.rect_filled(
                    egui::Rect::from_min_size(rect.min, egui::vec2(3.0, rect.height())),
                    0.0,
                    BRAND,
                );
            } else if resp.hovered() {
                p.rect_filled(rect, 0.0, egui::Color32::from_white_alpha(8));
            }
            let ink = if on || resp.hovered() { WHITE } else { MUTED };
            theme::icon(
                p,
                egui::Rect::from_center_size(egui::pos2(rect.left() + 22.0, rect.center().y), egui::vec2(16.0, 16.0)),
                c.icon,
                if on { BRAND } else { FAINT },
            );
            p.with_clip_rect(rect.shrink2(egui::vec2(0.0, 0.0)).with_max_x(rect.right() - 34.0))
                .text(
                    egui::pos2(rect.left() + 40.0, rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    c.name,
                    theme::semi(13.5),
                    ink,
                );
            if n > 0 {
                p.text(
                    egui::pos2(rect.right() - 12.0, rect.center().y),
                    egui::Align2::RIGHT_CENTER,
                    n.to_string(),
                    theme::semi(12.0),
                    theme::LILAC,
                );
            }
            let resp = resp
                .on_hover_text(if n > 0 {
                    format!("{}\n{n} changed from the defaults.", c.about)
                } else {
                    c.about.to_owned()
                })
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if resp.clicked() {
                self.settings_cat = i;
            }
        }
        let total: usize = (0..CATEGORIES.len()).map(|i| self.category_changes(i)).sum();
        ui.add_space(14.0);
        theme::row_line(ui);
        ui.add_space(10.0);
        ui.label(
            RichText::new(format!("Changed from the defaults: {total}"))
                .font(theme::body(12.5))
                .color(MUTED),
        );
        ui.label(
            RichText::new("A red square marks each one.")
                .font(theme::body(12.0))
                .color(FAINT),
        );
    }

    /// One category: its title, its everyday rows, then More options.
    fn category_body(&mut self, ui: &mut egui::Ui, i: usize) {
        let c = &CATEGORIES[i];
        ui.label(RichText::new(c.name).font(theme::semi(20.0)).color(WHITE));
        ui.label(RichText::new(c.about).font(theme::body(13.0)).color(MUTED));
        ui.add_space(8.0);
        let (main, more) = Self::category_items(i);
        let rec: Vec<(&'static str, &'static str)> = self.profile_values(self.recommended_profile());
        for it in main {
            self.item_row(ui, it, &rec, None);
        }
        if i == HUD_CATEGORY {
            ui.add_space(14.0);
            let data = self.d.facts.paths.data_dir.clone();
            self.game_page.hud_page(ui, &data);
        }
        let shown_more: Vec<Item> = more.into_iter().filter(|it| self.item_shown(*it)).collect();
        if !shown_more.is_empty() {
            ui.add_space(14.0);
            let changed = shown_more.iter().filter(|it| self.item_changed(**it)).count();
            let id = ui.make_persistent_id(("more", i));
            let mut st = CollapsingState::load_with_default_open(ui.ctx(), id, false);
            // A search result picked among them opens them.
            let target = self.settings_jump.as_ref().map(|(k, _)| k.clone());
            if target.is_some_and(|t| shown_more.iter().any(|it| item_key(*it) == t)) {
                st.set_open(true);
            }
            let arrow = if st.is_open() { "▾" } else { "▸" };
            let mut label = format!("{arrow} More options ({})", shown_more.len());
            if changed > 0 {
                label.push_str(&format!(" · {changed} changed"));
            }
            if theme::link(ui, &label, WHITE)
                .on_hover_text(if i == 2 {
                    "Rarely needed. The untested ones are read by the game, but their effect on PC is not checked yet."
                } else {
                    "Rarely needed options."
                })
                .clicked()
            {
                st.toggle(ui);
            }
            st.show_body_unindented(ui, |ui| {
                ui.add_space(6.0);
                if i == 2 {
                    theme::info_line(
                        ui,
                        Icon::Warn,
                        ORANGE,
                        "Untested: read by the game, but their effect on PC is not checked. Leave them on Auto unless you are testing.",
                    );
                }
                for it in shown_more {
                    self.item_row(ui, it, &rec, None);
                }
            });
        }
    }

    /// Opens a setting's category, ends the search, and marks the setting for a moment.
    fn jump_to(&mut self, cat: usize, item: Item) {
        self.settings_cat = cat;
        self.search.clear();
        self.settings_jump = Some((item_key(item), Instant::now()));
    }

    /// Every setting matching the search, by category. Enter in the search box, or a click on a
    /// setting's name, opens it in its category.
    fn search_results(&mut self, ui: &mut egui::Ui, query: &str) {
        let rec: Vec<(&'static str, &'static str)> = self.profile_values(self.recommended_profile());
        let mut found = 0;
        let mut groups: Vec<(usize, Vec<Item>)> = Vec::new();
        for i in 0..CATEGORIES.len() {
            let (main, more) = Self::category_items(i);
            let hits: Vec<Item> = main
                .into_iter()
                .chain(more)
                .filter(|it| self.item_shown(*it) && Self::item_text(*it).contains(query))
                .collect();
            found += hits.len();
            if !hits.is_empty() {
                groups.push((i, hits));
            }
        }
        if std::mem::take(&mut self.search_enter)
            && let Some((i, items)) = groups.first()
        {
            self.jump_to(*i, items[0]);
            return;
        }
        ui.label(
            RichText::new(if found == 0 {
                format!("Nothing matches \"{query}\"")
            } else {
                format!("{found} setting{} match \"{query}\"", if found == 1 { "" } else { "s" })
            })
            .font(theme::semi(18.0))
            .color(WHITE),
        );
        ui.label(
            RichText::new(if found == 0 {
                "Try a shorter word, such as \"frame\", \"upscal\" or \"trigger\". Esc clears the search."
            } else {
                "Change them right here, or click a name to open it in its category (Enter: the first one)."
            })
            .font(theme::body(13.0))
            .color(MUTED),
        );
        let mut jump = None;
        for (i, items) in groups {
            ui.add_space(6.0);
            theme::card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(CATEGORIES[i].name).font(theme::semi(17.0)).color(WHITE));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::link(ui, &format!("Open {}", CATEGORIES[i].name), MUTED).clicked() {
                            jump = Some((i, items[0]));
                        }
                    });
                });
                for it in items {
                    if self.item_row(ui, it, &rec, Some(i)) {
                        jump = Some((i, it));
                    }
                }
            });
        }
        if let Some((i, it)) = jump {
            self.jump_to(i, it);
        }
    }

    /// One row, of whichever kind. `search`: shown as a search result of that category (its name
    /// then opens it there): whether it was clicked so. The setting just jumped to is scrolled to
    /// and outlined for a moment.
    fn item_row(
        &mut self,
        ui: &mut egui::Ui,
        item: Item,
        rec: &[(&'static str, &'static str)],
        search: Option<usize>,
    ) -> bool {
        if !self.item_shown(item) {
            return false;
        }
        let top = ui.cursor().top();
        match item {
            G(k) => {
                let r = rec.iter().find(|(x, _)| *x == k).map(|(_, v)| *v);
                self.game_page.game_row(ui, k, r);
            }
            S(k) => {
                self.game_page.start_row(ui, k);
            }
            L(o) => self.own_row(ui, o),
        }
        let full = ui.max_rect();
        let rect = egui::Rect::from_min_max(
            egui::pos2(full.left(), top),
            egui::pos2(full.right(), ui.cursor().top()),
        );
        let mut clicked = false;
        if search.is_some() {
            // The name side of the row (no control there) opens the setting in its category.
            let name = egui::Rect::from_min_max(rect.min, egui::pos2(rect.left() + rect.width() * 0.45, rect.bottom()));
            clicked = ui
                .interact(
                    name,
                    ui.make_persistent_id(("open-result", item_key(item))),
                    Sense::click(),
                )
                .on_hover_text("Open it in its category")
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked();
        }
        if let Some((k, at)) = &self.settings_jump
            && *k == item_key(item)
            && search.is_none()
        {
            let age = at.elapsed().as_secs_f32();
            if age < 0.3 {
                ui.scroll_to_rect(rect, Some(egui::Align::Center));
            }
            if age < 2.5 {
                ui.painter().rect_stroke(
                    rect.shrink(1.0),
                    0.0,
                    Stroke::new(1.5, BRAND.gamma_multiply(1.0 - age / 2.5)),
                    egui::StrokeKind::Inside,
                );
                ui.ctx().request_repaint();
            } else {
                self.settings_jump = None;
            }
        }
        clicked
    }

    /// A launcher option's row.
    fn own_row(&mut self, ui: &mut egui::Ui, o: Own) {
        let changed = o.changed(&self.user, self.game_page.all_cards);
        let id = ui.make_persistent_id(("own", o.title()));
        let d = UserSettings::default();
        let u = &mut self.user;
        let rec: Option<&str> = match o {
            Own::Console if u.console != d.console => Some("Auto"),
            Own::FrameRate if u.frame_rate != 60 => Some("60 fps"),
            Own::StreamBudget if u.stream_budget != d.stream_budget => Some("Auto"),
            Own::Prompts if u.prompts != d.prompts => Some("Auto"),
            Own::DsTriggers if u.ds_triggers != d.ds_triggers => Some("On"),
            _ => None,
        };
        let restart = !matches!(o, Own::AllCards | Own::PlainBackground);
        let all_cards = &mut self.game_page.all_cards;
        let marks = RowMarks {
            changed,
            restart,
            rec,
            ..Default::default()
        };
        let (_, use_rec) = theme::pref_row(ui, id, o.title(), o.help(), marks, |ui| match o {
            Own::Console => {
                theme::seg(
                    ui,
                    &mut u.console,
                    &[
                        (ConsoleChoice::Auto, "Auto"),
                        (ConsoleChoice::SeriesX, "Series X"),
                        (ConsoleChoice::SeriesS, "Series S"),
                    ],
                );
            }
            Own::FrameRate => frame_cap_combo(ui, "set-cap", &mut u.frame_rate),
            Own::Window => window_combo(ui, "set-window", &mut u.display_mode),
            Own::StreamBudget => {
                if u.stream_budget == BudgetChoice::Custom {
                    ui.add(
                        egui::DragValue::new(&mut u.stream_budget_mb)
                            .range(500..=6236)
                            .speed(50.0)
                            .suffix(" MB"),
                    );
                }
                theme::seg(
                    ui,
                    &mut u.stream_budget,
                    &[(BudgetChoice::Auto, "Auto"), (BudgetChoice::Custom, "Custom")],
                );
            }
            Own::Prompts => {
                let name = |p: PromptsChoice| match p {
                    PromptsChoice::Game => "Game menu (F10)",
                    PromptsChoice::Auto => "Auto (recommended)",
                    PromptsChoice::Xbox => "Xbox",
                    PromptsChoice::PlayStation => "PlayStation",
                    PromptsChoice::Keys => "Keyboard keys",
                };
                egui::ComboBox::from_id_salt("set-prompts")
                    .selected_text(name(u.prompts))
                    .width(190.0)
                    .show_ui(ui, |ui| {
                        for p in PromptsChoice::ALL {
                            if theme::option(ui, u.prompts == p, name(p)).clicked() {
                                u.prompts = p;
                            }
                        }
                    });
            }
            Own::DsTriggers => {
                theme::seg(
                    ui,
                    &mut u.ds_triggers,
                    &[(Pick::Game, "Game menu"), (Pick::On, "On"), (Pick::Off, "Off")],
                );
            }
            Own::PerfOverlay => {
                theme::seg(
                    ui,
                    &mut u.perf_overlay,
                    &[(Pick::Game, "Game menu"), (Pick::On, "On"), (Pick::Off, "Off")],
                );
            }
            Own::Intro => {
                theme::onoff(ui, Some(&mut u.intro_video));
            }
            Own::Trainer => {
                theme::onoff(ui, Some(&mut u.trainer));
            }
            Own::AllCards => {
                theme::onoff(ui, Some(all_cards));
            }
            Own::PlainBackground => {
                theme::onoff(ui, Some(&mut u.plain_background));
            }
        });
        if use_rec {
            match o {
                Own::Console => self.user.console = ConsoleChoice::Auto,
                Own::FrameRate => self.user.frame_rate = 60,
                Own::StreamBudget => self.user.stream_budget = BudgetChoice::Auto,
                Own::Prompts => self.user.prompts = PromptsChoice::Auto,
                Own::DsTriggers => self.user.ds_triggers = Pick::On,
                _ => {}
            }
        }
    }
}

/// A profile's card: its name, what it sets, the recommended tag; outlined when the settings
/// match it.
fn profile_card(
    ui: &mut egui::Ui,
    name: &str,
    desc: &str,
    on: bool,
    recommended: bool,
    enabled: bool,
) -> egui::Response {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(
        egui::vec2(w, 104.0),
        if enabled { Sense::click() } else { Sense::hover() },
    );
    let p = ui.painter();
    let hot = resp.hovered() && enabled;
    p.add(theme::panel_shape(
        ui.ctx(),
        &[
            rect.left_top(),
            rect.right_top(),
            rect.right_bottom(),
            rect.left_bottom(),
        ],
    ));
    if on {
        p.rect_filled(rect, 0.0, egui::Color32::from_white_alpha(10));
    }
    p.rect_stroke(
        rect,
        0.0,
        Stroke::new(
            1.0,
            if on {
                WHITE
            } else if hot {
                egui::Color32::from_rgb(85, 85, 91)
            } else {
                theme::LINE
            },
        ),
        egui::StrokeKind::Inside,
    );
    if on {
        theme::slab(
            p,
            egui::Rect::from_min_size(egui::pos2(rect.left() + 9.0, rect.top() + 16.0), egui::vec2(5.0, 20.0)),
            BRAND,
        );
    }
    let left = rect.left() + 22.0;
    let t = p.text(
        egui::pos2(left, rect.top() + 26.0),
        egui::Align2::LEFT_CENTER,
        name,
        theme::semi(19.0),
        WHITE,
    );
    if recommended {
        let g = p.layout_no_wrap("Recommended".to_owned(), theme::semi(10.5), GREEN);
        let br = egui::Rect::from_min_size(
            egui::pos2(t.right() + 10.0, rect.top() + 16.5),
            egui::vec2(g.size().x + 16.0, 19.0),
        );
        let shape = theme::slanted(br.shrink2(egui::vec2(3.0, 0.0)), theme::LEAN);
        p.add(egui::Shape::convex_polygon(
            shape.clone(),
            GREEN.gamma_multiply(0.12),
            Stroke::NONE,
        ));
        p.add(egui::Shape::closed_line(
            shape,
            Stroke::new(1.0, GREEN.gamma_multiply(0.7)),
        ));
        p.galley(br.center() - g.size() / 2.0, g, GREEN);
    }
    let g = p.layout(desc.to_owned(), theme::body(12.5), MUTED, rect.width() - 40.0);
    p.galley(egui::pos2(left, rect.top() + 44.0), g, MUTED);
    let resp = resp.on_hover_text(if on {
        "Your settings match this profile."
    } else {
        "Click to use this profile: its settings change as unsaved until Save or Play."
    });
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp.on_hover_text("Close the game first.")
    }
}

/// A row's name for the jump: the setting's key, or the launcher option's title.
fn item_key(item: Item) -> String {
    match item {
        G(k) | S(k) => k.to_owned(),
        L(o) => o.title().to_owned(),
    }
}
