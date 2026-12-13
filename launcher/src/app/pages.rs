//! The pages besides Play and Settings: Warm-up (the pipeline cache), Mods (the mods folders),
//! Tools (fixes, crashes and logs, saves and backups, this PC, the advanced options) and Help.

use std::sync::atomic::Ordering;

use super::play::icon_tile;
use super::*;
use crate::theme::{Icon, RowMarks};

/// The project's releases, for their notes.
const RELEASES_PAGE: &str = "https://github.com/VictoryX-dev/Revive/releases";

impl LauncherApp {
    /// The cache's figures, counted again on a thread when older than a few seconds.
    fn cache_figures(&mut self) -> Option<CacheStats> {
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

    pub(super) fn warmup_page(&mut self, ui: &mut egui::Ui) {
        let filled = self.cache_filled();
        let running = self.game.is_some();
        let cache = self.d.facts.paths.cache_dir.clone();
        theme::page_title(ui, "Warm-up");
        ui.add_space(4.0);
        theme::info_line(
            ui,
            Icon::Info,
            theme::LILAC,
            "The game builds every graphics pipeline for your card once, before you can play. Later starts load them at once.",
        );
        ui.add_space(18.0);
        let stats = self.cache_figures();
        let mut open = false;
        theme::cut_card(ui, |ui| {
            let (state, sub, col) = if filled {
                (
                    "Pipelines ready",
                    "Built for this graphics card and driver: the game loads them at once.",
                    GREEN,
                )
            } else if running {
                (
                    "Building in the game",
                    "A counter runs at the top of the game's window. Leave it running: 5-15 minutes, once.",
                    YELLOW,
                )
            } else {
                (
                    "First start ahead",
                    "The next start builds every pipeline before you can play: 5-15 minutes, once.",
                    YELLOW,
                )
            };
            ui.horizontal(|ui| {
                let (sq, _) = ui.allocate_exact_size(egui::vec2(12.0, 26.0), Sense::hover());
                ui.painter().rect_filled(
                    egui::Rect::from_center_size(sq.center(), egui::vec2(12.0, 12.0)),
                    0.0,
                    col,
                );
                ui.label(RichText::new(state).font(theme::semi(24.0)).color(WHITE));
            });
            ui.label(RichText::new(sub).font(theme::body(13.0)).color(MUTED));
            if running && !filled {
                ui.add_space(8.0);
                theme::bar(ui, None, 6.0);
            }
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 34.0;
                let figure = |ui: &mut egui::Ui, value: String, what: &str| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.label(RichText::new(value).font(theme::semi(16.0)).color(WHITE));
                        ui.label(RichText::new(what).font(theme::body(12.5)).color(MUTED));
                    });
                };
                match stats {
                    Some(s) => {
                        figure(ui, s.pipeline_files.to_string(), "pipeline files");
                        figure(ui, s.shader_files.to_string(), "shader files");
                        figure(ui, crate::saves::size_text(s.bytes), "cache size");
                    }
                    None => figure(ui, "Counting…".into(), "the cache"),
                }
            });
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                open = ui.add(theme::button("Open cache folder")).clicked();
                ui.label(
                    RichText::new(cache.display().to_string())
                        .font(theme::body(12.0))
                        .color(FAINT),
                );
            });
        });
        if open {
            self.open_folder(&cache);
        }
        ui.add_space(18.0);
        ui.columns(2, |c| {
            theme::card(&mut c[0], |ui| {
                ui.label(RichText::new("What it does").font(theme::semi(16.0)).color(WHITE));
                ui.add_space(6.0);
                for (n, t) in [
                    "Reads the pipelines the game has met so far from the cache.",
                    "Builds each one for this graphics card and driver.",
                    "At the next start they load at once: no hitch when a new effect first shows.",
                ]
                .iter()
                .enumerate()
                {
                    numbered(ui, n + 1, t);
                }
            });
            theme::card(&mut c[1], |ui| {
                ui.label(RichText::new("When it runs again").font(theme::semi(16.0)).color(WHITE));
                ui.add_space(6.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(
                            "After a graphics driver update or a new ReVIve build, the game builds what changed. Every \
                             pipeline is also prepared at the menu at each start, so none is built while you play.",
                        )
                        .font(theme::body(13.0))
                        .color(theme::LILAC),
                    )
                    .wrap(),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Prepare every pipeline at the menu")
                            .font(theme::semi(13.0))
                            .color(WHITE),
                    );
                    theme::badge(ui, "Always on", GREEN);
                });
            });
        });
        ui.add_space(4.0);
        let open_tools = self.rebuild_confirm || self.copying();
        fold(
            ui,
            "fold-cache-tools",
            "Fix or import the cache",
            "Rebuild after broken shaders, or bring a cache from an earlier install",
            open_tools,
            false,
            |ui| {
                self.rebuild_card(ui, filled);
                ui.add_space(14.0);
                theme::row_line(ui);
                ui.add_space(14.0);
                self.cache_import_card(ui);
            },
        );
    }

    pub(super) fn mods_page(&mut self, ui: &mut egui::Ui) {
        // Files dropped on the window go into the mods folder.
        let dropped: Vec<PathBuf> = ui.ctx().input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .filter(|p| !p.as_os_str().is_empty())
                .collect()
        });
        for f in dropped {
            self.add_mod(&f);
        }
        theme::page_title(ui, "Mods");
        ui.add_space(4.0);
        theme::info_line(
            ui,
            Icon::Info,
            theme::LILAC,
            "Mods are .dll or .asi files the game loads at its start.",
        );
        theme::info_line(
            ui,
            Icon::Warn,
            ORANGE,
            "A mod can break after a game or ReVIve update: turn it off here if the game stops starting.",
        );
        ui.add_space(18.0);

        let data = self.d.facts.paths.data_dir.clone();
        let nvidia = self.hw.gpu().is_some_and(|g| g.vendor_id == crate::hw::VENDOR_NVIDIA);
        let mut style_new = self.game_page.start_current(&data, "style") == "new";
        let style_pending = self.game_page.start_pending("style");
        let mut mfg = self.game_page.start_current(&data, "mfg_unlocker") == "1";
        let mfg_pending = self.game_page.start_pending("mfg_unlocker");
        let (mut set_style, mut set_mfg) = (None, None);
        theme::card(ui, |ui| {
            ui.label(RichText::new("Built in").font(theme::semi(16.0)).color(WHITE));
            ui.label(
                RichText::new("Each takes effect at the next start.")
                    .font(theme::body(12.5))
                    .color(MUTED),
            );
            ui.add_space(4.0);
            theme::pref_row(
                ui,
                ui.make_persistent_id("mod-style"),
                "ReVIve look for the F10 menu",
                "ReVIve's look for the menu over the game, or the classic panel.",
                RowMarks {
                    unsaved: style_pending,
                    ..Default::default()
                },
                |ui| {
                    if theme::onoff(ui, Some(&mut style_new)).changed() {
                        set_style = Some(style_new);
                    }
                },
            );
            let u = &mut self.user;
            theme::pref_row(
                ui,
                ui.make_persistent_id("mod-trainer"),
                "Controller in mod menus",
                "Mod menus get controller support, and their input is kept from the game.",
                RowMarks {
                    restart: true,
                    ..Default::default()
                },
                |ui| {
                    theme::onoff(ui, Some(&mut u.trainer));
                },
            );
            theme::pref_row(
                ui,
                ui.make_persistent_id("mod-mfg"),
                "Frame generation unlock",
                if nvidia {
                    "Unlocks DLSS frame generation on RTX 30 cards."
                } else {
                    "For NVIDIA cards only: not offered on this PC."
                },
                RowMarks {
                    unsaved: mfg_pending,
                    restart: true,
                    ..Default::default()
                },
                |ui| {
                    if nvidia {
                        if theme::onoff(ui, Some(&mut mfg)).changed() {
                            set_mfg = Some(mfg);
                        }
                    } else {
                        theme::onoff(ui, None);
                    }
                },
            );
        });
        if let Some(on) = set_style {
            self.game_page
                .propose_start("style", if on { "new" } else { "classic" });
        }
        if let Some(on) = set_mfg {
            self.game_page.propose_start("mfg_unlocker", if on { "1" } else { "0" });
        }

        let mods = self.mods_list().to_vec();
        let mut toggle: Option<(crate::mods::ModFile, bool)> = None;
        let (mut add, mut open) = (false, false);
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Your mods").font(theme::semi(16.0)).color(WHITE));
                if !mods.is_empty() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        open = ui.add(theme::button("Open mods folder")).clicked();
                        add = ui.add(theme::button("Add a mod…")).clicked();
                    });
                }
            });
            if mods.is_empty() {
                ui.add_space(16.0);
                ui.vertical_centered(|ui| {
                    icon_tile(ui, Icon::Cube);
                    ui.add_space(8.0);
                    ui.label(RichText::new("No mods yet").font(theme::semi(18.0)).color(WHITE));
                    ui.label(
                        RichText::new("Add a .dll or .asi file, or drop one on this window.")
                            .font(theme::body(13.0))
                            .color(MUTED),
                    );
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        let w = 330.0;
                        ui.add_space(((ui.available_width() - w) / 2.0).max(0.0));
                        add = ui.add(theme::slant("Add a mod…")).clicked();
                        open = ui.add(theme::button("Open mods folder")).clicked();
                    });
                });
            } else {
                ui.label(
                    RichText::new("Loaded in this order at the next start. Off: kept, but not loaded.")
                        .font(theme::body(12.5))
                        .color(MUTED),
                );
                ui.add_space(4.0);
                for m in &mods {
                    let folder = m.path.parent().map(|p| p.display().to_string()).unwrap_or_default();
                    let mut on = m.on;
                    let id = ui.make_persistent_id(("mod", &m.name));
                    theme::pref_row(
                        ui,
                        id,
                        &m.name,
                        &format!("{} · {}", crate::saves::size_text(m.size), folder),
                        RowMarks::default(),
                        |ui| {
                            if theme::onoff(ui, Some(&mut on)).changed() {
                                toggle = Some((m.clone(), on));
                            }
                        },
                    );
                }
            }
            ui.add_space(12.0);
            drop_zone(ui);
        });
        if let Some((m, on)) = toggle {
            match crate::mods::set_on(&m, on) {
                Ok(_) => {
                    self.message = Some((
                        format!(
                            "{} is {} at the next start.",
                            m.name,
                            if on { "loaded" } else { "not loaded" }
                        ),
                        GREEN,
                    ))
                }
                Err(e) => self.message = Some((format!("{} not changed: {e}", m.name), RED)),
            }
            self.mods.at = None;
        }
        if add
            && let Some(files) = rfd::FileDialog::new()
                .set_title("Add a mod")
                .add_filter("Mods", &["dll", "asi"])
                .pick_files()
        {
            for f in files {
                self.add_mod(&f);
            }
        }
        if open {
            self.open_folder(&crate::mods::user_folder());
        }
    }

    fn add_mod(&mut self, f: &std::path::Path) {
        self.message = Some(match crate::mods::add(f) {
            Ok(p) => (
                format!(
                    "{} added: it loads at the next start.",
                    p.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                ),
                GREEN,
            ),
            Err(e) => (format!("Not added: {e}"), RED),
        });
        self.mods.at = None;
    }

    pub(super) fn tools_page(&mut self, ui: &mut egui::Ui) {
        let crashed = self.last_run_crashed();
        theme::page_title(ui, "Tools");
        ui.add_space(4.0);
        theme::info_line(
            ui,
            Icon::Info,
            theme::LILAC,
            "Fixes, crash reports and logs, your saves, this PC's details and the advanced options.",
        );
        if crashed && self.tools_tab != ToolsTab::Logs {
            ui.horizontal(|ui| {
                theme::info_line(ui, Icon::Warn, ORANGE, "The last run ended in a crash.");
                if theme::link(ui, "See what happened", BRAND).clicked() {
                    self.tools_tab = ToolsTab::Logs;
                }
            });
        }
        ui.add_space(14.0);
        let fixes = crate::problems::active_count(&self.user);
        let tabs: Vec<(&str, Option<String>, Option<Color32>)> = ToolsTab::ALL
            .iter()
            .map(|t| match t {
                ToolsTab::Fix => (t.name(), (fixes > 0).then(|| fixes.to_string()), None),
                ToolsTab::Logs => (t.name(), None, crashed.then_some(RED)),
                _ => (t.name(), None, None),
            })
            .collect();
        let active = ToolsTab::ALL.iter().position(|t| *t == self.tools_tab).unwrap_or(0);
        if let Some(i) = theme::tab_strip(ui, &tabs, active, 15.0, 36.0) {
            self.tools_tab = ToolsTab::ALL[i];
        }
        theme::row_line(ui);
        ui.add_space(16.0);
        match self.tools_tab {
            ToolsTab::Fix => self.fix_tab(ui),
            ToolsTab::Logs => self.logs_tab(ui),
            ToolsTab::Saves => self.saves_tab(ui),
            ToolsTab::Pc => self.pc_tab(ui),
            ToolsTab::Advanced => self.advanced_tab(ui),
        }
    }

    fn fix_tab(&mut self, ui: &mut egui::Ui) {
        theme::card(ui, |ui| {
            ui.label(RichText::new("What goes wrong?").font(theme::semi(16.0)).color(WHITE));
            ui.label(
                RichText::new("Turn on the fix for what you see. Each says what it changes; all can be undone.")
                    .font(theme::body(12.5))
                    .color(MUTED),
            );
            ui.add_space(8.0);
            let common: Vec<&'static crate::problems::Fix> =
                crate::problems::FIXES.iter().filter(|f| !f.expert).collect();
            for (i, fix) in common.iter().enumerate() {
                self.fix_row(ui, fix, i + 1 < common.len());
            }
        });
        let expert: Vec<&'static crate::problems::Fix> = crate::problems::FIXES.iter().filter(|f| f.expert).collect();
        let active_expert = expert
            .iter()
            .filter(|f| crate::problems::picked(&self.user, f).is_some())
            .count();
        fold(
            ui,
            "fold-expert-fixes",
            "Expert fixes",
            &if active_expert > 0 {
                format!("{active_expert} on")
            } else {
                "Only when support asks for them".to_owned()
            },
            active_expert > 0,
            false,
            |ui| {
                for (i, fix) in expert.iter().enumerate() {
                    self.fix_row(ui, fix, i + 1 < expert.len());
                }
            },
        );
        let n = crate::problems::active_count(&self.user);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(n > 0, theme::button_in("Turn every fix off", RED))
                .on_disabled_hover_text("No fix is on.")
                .clicked()
            {
                self.user.fixes.clear();
                self.message = Some(("Every fix is off again.".into(), GREEN));
            }
            if ui
                .add(theme::button("Zip logs for a report"))
                .on_hover_text(
                    "One zip with the newest logs and your settings, your Windows user and PC names taken out.",
                )
                .clicked()
            {
                self.zip_report();
            }
        });
    }

    fn logs_tab(&mut self, ui: &mut egui::Ui) {
        let now = crate::state::now();
        let runs = self.runs().to_vec();
        if let Some(last) = runs.first().filter(|_| self.last_run_crashed()) {
            let fg = self
                .game_page
                .current(&self.d.facts.paths.data_dir.clone(), "frame_generation");
            let fg_on = fg != "off" && fg != "default";
            let helps = if fg_on { "fg_hudless" } else { "dred" };
            let fix = crate::problems::FIXES.iter().find(|f| f.key == helps);
            let mut report = false;
            let mut turn_on = false;
            let r = egui::Frame::new()
                .fill(egui::Color32::from_rgb(22, 13, 14))
                .stroke(Stroke::new(1.0, egui::Color32::from_rgb(74, 38, 38)))
                .inner_margin(egui::Margin {
                    left: 20,
                    right: 18,
                    top: 16,
                    bottom: 16,
                })
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("The game closed unexpectedly")
                                .font(theme::semi(18.0))
                                .color(WHITE),
                        );
                        theme::badge(ui, "Crash", RED);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                RichText::new(format!(
                                    "{} · {} in",
                                    crate::runs::ago(last.started, now),
                                    crate::runs::duration_text(last.duration().unwrap_or(0))
                                ))
                                .font(theme::body(12.5))
                                .color(MUTED),
                            );
                        });
                    });
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(last.end.text())
                            .font(theme::body(13.0))
                            .color(theme::LILAC),
                    );
                    if let Some(f) = fix {
                        let on = crate::problems::picked(&self.user, f).is_some();
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("A fix that often helps:")
                                    .font(theme::body(13.0))
                                    .color(MUTED),
                            );
                            ui.label(RichText::new(f.symptom).font(theme::semi(13.0)).color(WHITE));
                            if on {
                                ui.label(RichText::new("· already on").font(theme::body(13.0)).color(GREEN));
                            } else {
                                turn_on = theme::link(ui, "Turn it on", BRAND).clicked();
                            }
                        });
                    }
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        report = ui
                            .add(theme::slant("Make a crash report"))
                            .on_hover_text(
                                "Zips the newest logs and your settings (your Windows user and PC names taken out) and \
                                 shows the zip. Nothing is sent by itself.",
                            )
                            .clicked();
                        if theme::link(ui, "Ask for help in the community", WHITE).clicked() {
                            self.open_link(settings::FLUXER_COMMUNITY);
                        }
                    });
                });
            ui.painter().rect_filled(
                egui::Rect::from_min_size(r.response.rect.min, egui::vec2(4.0, r.response.rect.height())),
                0.0,
                RED,
            );
            if report {
                self.zip_report();
            }
            if turn_on
                && let Some(f) = fix
                && let Some((_, v)) = f.choices.first()
            {
                self.user.fixes.insert(f.key.to_owned(), (*v).to_owned());
                self.message = Some((format!("Fix on: {}. It applies at the next start.", f.symptom), GREEN));
            }
            ui.add_space(16.0);
        }
        if runs.is_empty() {
            theme::card(ui, |ui| {
                ui.label(RichText::new("No runs yet").font(theme::semi(16.0)).color(WHITE));
                ui.label(
                    RichText::new("Each start from this launcher writes a log here. Press Play to make the first one.")
                        .font(theme::body(13.0))
                        .color(MUTED),
                );
            });
            return;
        }
        if self
            .log_pick
            .as_ref()
            .is_none_or(|p| !runs.iter().any(|r| &r.path == p))
        {
            self.log_pick = runs.first().map(|r| r.path.clone());
            self.log_lines = self
                .log_pick
                .as_deref()
                .map(|p| crate::runs::read_lines(p, 5000))
                .unwrap_or_default();
        }
        let mut pick = None;
        let (mut open, mut zip, mut copy) = (false, false, false);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(egui::vec2(270.0, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                theme::card(ui, |ui| {
                    ui.label(RichText::new("Runs").font(theme::semi(16.0)).color(WHITE));
                    ui.add_space(4.0);
                    egui::ScrollArea::vertical()
                        .id_salt("runs")
                        .max_height(380.0)
                        .min_scrolled_height(330.0)
                        .show(ui, |ui| {
                            for r in runs.iter().take(40) {
                                let sel = self.log_pick.as_ref() == Some(&r.path);
                                let (rect, resp) =
                                    ui.allocate_exact_size(egui::vec2(ui.available_width(), 44.0), Sense::click());
                                let p = ui.painter();
                                if sel {
                                    p.rect_filled(rect, 0.0, egui::Color32::from_rgb(28, 28, 32));
                                    p.rect_filled(
                                        egui::Rect::from_min_size(rect.min, egui::vec2(3.0, rect.height())),
                                        0.0,
                                        WHITE,
                                    );
                                } else if resp.hovered() {
                                    p.rect_filled(rect, 0.0, egui::Color32::from_rgb(21, 21, 23));
                                }
                                p.text(
                                    egui::pos2(rect.left() + 12.0, rect.top() + 14.0),
                                    egui::Align2::LEFT_CENTER,
                                    crate::runs::ago(r.started, now),
                                    theme::semi(13.0),
                                    WHITE,
                                );
                                let (t, c) = match r.end {
                                    crate::runs::End::Crash(_) => ("Crashed", RED),
                                    crate::runs::End::Clean => ("Clean exit", MUTED),
                                    crate::runs::End::Stopped => ("Stopped", ORANGE),
                                    crate::runs::End::Unknown => ("End not recorded", FAINT),
                                };
                                let d = r.duration().map(crate::runs::duration_text).unwrap_or_default();
                                p.text(
                                    egui::pos2(rect.left() + 12.0, rect.top() + 31.0),
                                    egui::Align2::LEFT_CENTER,
                                    format!("{t} · {d}"),
                                    theme::body(12.0),
                                    c,
                                );
                                if resp
                                    .on_hover_text(r.file_name())
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .clicked()
                                {
                                    pick = Some(r.path.clone());
                                }
                            }
                        });
                });
            });
            ui.add_space(4.0);
            ui.vertical(|ui| {
                theme::card(ui, |ui| {
                    ui.horizontal(|ui| {
                        let name = self
                            .log_pick
                            .as_ref()
                            .and_then(|p| p.file_name())
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        ui.label(RichText::new(name).font(theme::semi(14.0)).color(WHITE));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if let Some(i) = theme::seg_labels(
                                ui,
                                Some(self.log_level),
                                &["All".to_owned(), "Warnings".to_owned(), "Errors".to_owned()],
                            ) {
                                self.log_level = i;
                            }
                            ui.add(
                                egui::TextEdit::singleline(&mut self.log_filter)
                                    .hint_text("Filter lines…")
                                    .desired_width(160.0),
                            );
                        });
                    });
                    ui.add_space(6.0);
                    let q = self.log_filter.to_lowercase();
                    let lines: Vec<String> = self
                        .log_lines
                        .iter()
                        .filter(|l| match self.log_level {
                            1 => crate::runs::is_warning(l) || crate::runs::is_error(l),
                            2 => crate::runs::is_error(l),
                            _ => true,
                        })
                        .filter(|l| q.is_empty() || l.to_lowercase().contains(&q))
                        .cloned()
                        .collect();
                    log_view(ui, "runlog", &lines, 300.0);
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        open = ui.add(theme::button("Open logs folder")).clicked();
                        zip = ui
                            .add(theme::button("Zip logs for a report"))
                            .on_hover_text("Your Windows user and PC names are taken out.")
                            .clicked();
                        copy = ui
                            .add(theme::ghost("Copy launch info"))
                            .on_hover_text("The start's variables and command, for a report.")
                            .clicked();
                    });
                });
            });
        });
        if let Some(p) = pick {
            self.log_lines = crate::runs::read_lines(&p, 5000);
            self.log_pick = Some(p);
        }
        if open {
            self.open_folder(&crate::state::logs_dir());
        }
        if zip {
            self.zip_report();
        }
        if copy {
            ui.ctx().copy_text(self.d.plan.preview());
            self.message = Some(("Launch info copied.".into(), GREEN));
        }
    }

    fn saves_tab(&mut self, ui: &mut egui::Ui) {
        let data = self.d.facts.paths.data_dir.clone();
        if self.saves.stale(5.0) {
            self.saves
                .set((crate::saves::list(&data), crate::saves::list_backups()));
        }
        let (entries, backups) = self.saves.items.clone();
        let now = crate::state::now();
        let (mut open, mut import, mut backup, mut open_b) = (false, false, false, false);
        let mut restore = None;
        ui.columns(2, |c| {
            theme::card(&mut c[0], |ui| {
                ui.label(RichText::new("Save files").font(theme::semi(16.0)).color(WHITE));
                ui.add(
                    egui::Label::new(
                        RichText::new(crate::saves::saves_dir(&data).display().to_string())
                            .font(theme::body(12.0))
                            .color(FAINT),
                    )
                    .truncate(),
                );
                ui.add_space(6.0);
                if entries.is_empty() {
                    ui.label(
                        RichText::new("No saves yet. Played with an earlier install? Import its saves.")
                            .font(theme::body(13.0))
                            .color(MUTED),
                    );
                }
                egui::ScrollArea::vertical()
                    .id_salt("saves")
                    .max_height(260.0)
                    .show(ui, |ui| {
                        for e in &entries {
                            list_row(
                                ui,
                                &e.name,
                                &e.modified.map(|m| crate::runs::ago(m, now)).unwrap_or_default(),
                                &crate::saves::size_text(e.size),
                            );
                        }
                    });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    open = ui.add(theme::button("Open folder")).clicked();
                    import = ui
                        .add_enabled(
                            self.game.is_none() && !self.copying(),
                            theme::button("Import from an earlier install…"),
                        )
                        .clicked();
                });
            });
            theme::card(&mut c[1], |ui| {
                ui.label(RichText::new("Backups").font(theme::semi(16.0)).color(WHITE));
                ui.label(
                    RichText::new(format!(
                        "Taken before every start from this launcher. The newest {} are kept.",
                        crate::saves::KEEP
                    ))
                    .font(theme::body(12.5))
                    .color(MUTED),
                );
                ui.add_space(6.0);
                if backups.is_empty() {
                    ui.label(RichText::new("No backups yet.").font(theme::body(13.0)).color(MUTED));
                }
                egui::ScrollArea::vertical()
                    .id_salt("backups")
                    .max_height(260.0)
                    .show(ui, |ui| {
                        for b in &backups {
                            ui.horizontal(|ui| {
                                ui.set_min_height(40.0);
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 1.0;
                                    ui.label(
                                        RichText::new(crate::runs::ago(b.taken, now))
                                            .font(theme::semi(13.0))
                                            .color(WHITE),
                                    );
                                    ui.label(
                                        RichText::new(format!(
                                            "{} · {}",
                                            b.why_text(),
                                            crate::saves::size_text(b.size)
                                        ))
                                        .font(theme::body(12.0))
                                        .color(MUTED),
                                    );
                                });
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if ui
                                        .add_enabled(self.game.is_none(), theme::small("Restore…"))
                                        .on_hover_text(
                                            "Put these saves back (asks first; the saves there now are backed up).",
                                        )
                                        .on_disabled_hover_text("Close the game first.")
                                        .clicked()
                                    {
                                        restore = Some(b.clone());
                                    }
                                });
                            });
                            theme::row_line(ui);
                        }
                    });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    backup = ui
                        .add_enabled(!entries.is_empty(), theme::button("Back up now"))
                        .on_disabled_hover_text("There are no saves to back up yet.")
                        .clicked();
                    open_b = theme::link(ui, "Open backups folder", MUTED).clicked();
                });
            });
        });
        ui.add_space(14.0);
        theme::info_line(
            ui,
            Icon::Info,
            theme::LILAC,
            "Several player profiles with their own saves are not offered yet: the game keeps one set of saves.",
        );
        if open {
            self.open_folder(&crate::saves::saves_dir(&data));
        }
        if import {
            self.import_offer = true;
        }
        if open_b {
            self.open_folder(&crate::saves::backups_dir());
        }
        if backup {
            self.message = Some(match crate::saves::backup(&data, "manual") {
                Ok(Some(_)) => ("Backup taken.".into(), GREEN),
                Ok(None) => ("There are no saves to back up yet.".into(), YELLOW),
                Err(e) => (format!("No backup taken: {e}"), RED),
            });
            self.saves.at = None;
        }
        if let Some(b) = restore {
            self.confirm = Some(Confirm::Restore(b));
        }
    }

    fn pc_tab(&mut self, ui: &mut egui::Ui) {
        let mut again = false;
        let mut win = false;
        let mut shortcut = false;
        let ram = self.hw.memory.total_bytes;
        let commit = self.hw.memory.commit_limit_bytes;
        let small = crate::recommend::pc_warnings(&self.hw)
            .into_iter()
            .find(|w| w.starts_with("Windows' page file"));
        ui.columns(2, |c| {
            theme::card(&mut c[0], |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("This PC").font(theme::semi(16.0)).color(WHITE));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        again = ui.add(theme::button("Detect again")).clicked();
                    });
                });
                ui.add_space(6.0);
                egui::Grid::new("hw")
                    .num_columns(2)
                    .spacing([14.0, 6.0])
                    .show(ui, |ui| {
                        for (k, v) in hw::summary(&self.hw) {
                            ui.label(RichText::new(k).font(theme::body(12.5)).color(MUTED));
                            ui.add(egui::Label::new(RichText::new(v).font(theme::body(12.5)).color(WHITE)).wrap());
                            ui.end_row();
                        }
                    });
            });
            theme::card(&mut c[1], |ui| {
                ui.label(RichText::new("Page file").font(theme::semi(16.0)).color(WHITE));
                ui.add(
                    egui::Label::new(
                        RichText::new(
                            "The game uses more memory than many PCs have. Windows' page file makes up the rest; when \
                             it is too small, loading can crash.",
                        )
                        .font(theme::body(12.5))
                        .color(MUTED),
                    )
                    .wrap(),
                );
                ui.add_space(8.0);
                egui::Grid::new("pf")
                    .num_columns(2)
                    .spacing([14.0, 6.0])
                    .show(ui, |ui| {
                        ui.label(RichText::new("Memory").font(theme::body(12.5)).color(MUTED));
                        ui.label(RichText::new(hw::gib(ram)).font(theme::body(12.5)).color(WHITE));
                        ui.end_row();
                        ui.label(RichText::new("With the page file").font(theme::body(12.5)).color(MUTED));
                        ui.label(RichText::new(hw::gib(commit)).font(theme::body(12.5)).color(WHITE));
                        ui.end_row();
                        ui.label(RichText::new("Advice").font(theme::body(12.5)).color(MUTED));
                        ui.label(
                            RichText::new(if small.is_some() {
                                "Make it larger: at least 32 GB, or system managed"
                            } else {
                                "Fine as it is"
                            })
                            .font(theme::body(12.5))
                            .color(if small.is_some() { ORANGE } else { GREEN }),
                        );
                        ui.end_row();
                    });
                ui.add_space(8.0);
                win = ui
                    .add(theme::button("Open Windows' memory settings"))
                    .on_hover_text(
                        "Opens Windows' Performance Options: Advanced > Virtual memory > Change. Windows asks for \
                         administrator rights and a restart; the launcher changes nothing itself.",
                    )
                    .clicked();
            });
        });
        ui.add_space(4.0);
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new("Desktop shortcut").font(theme::semi(16.0)).color(WHITE));
                    ui.label(
                        RichText::new(
                            "A Desktop icon that starts the game with your saved settings, without this window.",
                        )
                        .font(theme::body(12.5))
                        .color(MUTED),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    shortcut = ui
                        .add_enabled(
                            session::launch_blockers(&self.d).is_empty(),
                            theme::button("Create desktop shortcut"),
                        )
                        .on_disabled_hover_text("Find your game first (Play, step 1).")
                        .clicked();
                });
            });
        });
        let notes = self.d.plan.notes.clone();
        let warnings = self.d.plan.warnings.clone();
        fold(
            ui,
            "fold-decisions",
            "What the launcher decided for this PC",
            &format!("{} notes", notes.len() + warnings.len()),
            false,
            false,
            |ui| {
                for n in &notes {
                    ui.add(egui::Label::new(RichText::new(n).font(theme::body(12.5)).color(WHITE)).wrap());
                }
                for w in &warnings {
                    ui.add(
                        egui::Label::new(RichText::new(format!("⚠ {w}")).font(theme::body(12.5)).color(YELLOW)).wrap(),
                    );
                }
            },
        );
        if again {
            self.hw = hw::detect();
            self.game_page.vendor = self.hw.gpu().map_or(0, |g| g.vendor_id);
            self.rederive();
            self.message = Some(("Hardware read again.".into(), GREEN));
        }
        if win && let Err(e) = std::process::Command::new("SystemPropertiesPerformance.exe").spawn() {
            self.message = Some((
                format!(
                    "Could not open it ({e}): open Settings > System > About > Advanced system settings > Performance yourself."
                ),
                ORANGE,
            ));
        }
        if shortcut {
            self.create_desktop_shortcut();
        }
    }

    fn advanced_tab(&mut self, ui: &mut egui::Ui) {
        theme::info_line(
            ui,
            Icon::Warn,
            ORANGE,
            "For testing what support or a developer asks for. Everyday settings are on the Settings page.",
        );
        ui.add_space(12.0);
        self.paths_fold(ui);
        let n = self.user.extra_env.len();
        fold(
            ui,
            "fold-switches",
            "Test switches",
            &if n > 0 {
                format!("{n} on")
            } else {
                "VICTORYX_* variables of your own".to_owned()
            },
            n > 0,
            false,
            |ui| self.extra_card(ui),
        );
        self.diagnostics_fold(ui);
        fold(
            ui,
            "fold-variables",
            "Variables and command",
            &format!("{} set", self.d.plan.rows.len()),
            false,
            false,
            |ui| {
                self.variables_card(ui);
                self.command_card(ui);
            },
        );
    }

    pub(super) fn help_page(&mut self, ui: &mut egui::Ui) {
        use crate::update::State as U;
        theme::page_title(ui, "Help & about");
        ui.add_space(4.0);
        theme::info_line(
            ui,
            Icon::Info,
            theme::LILAC,
            "Point at anything in the launcher to read what it does.",
        );
        ui.add_space(18.0);
        let mut check = false;
        let mut notes = false;
        let mut guide = false;
        let mut zip = false;
        let mut fix = false;
        let runtime = self.d.runtime_version.clone().unwrap_or_else(|| "not found".into());
        let update = match self.updater.state() {
            U::Available(r) => format!("{} is ready to install", r.tag),
            U::UpToDate => "Up to date".into(),
            U::Checking => "Checking…".into(),
            U::Failed(why) => format!("Check failed: {why}"),
            U::DeveloperBuild => "Developer build: no update check".into(),
            U::Downloading { release, .. } => format!("Downloading {}", release.tag),
            U::Started => "Updating…".into(),
            U::Idle => "Not checked yet".into(),
        };
        ui.columns(2, |c| {
            theme::card(&mut c[0], |ui| {
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(66.0, 45.0), Sense::hover());
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        let w = theme::wordmark(ui, 40.0);
                        theme::paint_mark(ui.painter(), theme::beside_caps(rect, &w, 40.0));
                        ui.label(
                            RichText::new("The launcher for the ReVIve runtime")
                                .font(theme::body(12.5))
                                .color(MUTED),
                        );
                    });
                });
                ui.add_space(10.0);
                egui::Grid::new("about")
                    .num_columns(2)
                    .spacing([14.0, 6.0])
                    .show(ui, |ui| {
                        for (k, v) in [
                            ("Launcher", settings::build_text()),
                            ("Runtime", runtime.clone()),
                            ("Updates", update.clone()),
                        ] {
                            ui.label(RichText::new(k).font(theme::body(12.5)).color(MUTED));
                            ui.add(egui::Label::new(RichText::new(v).font(theme::body(12.5)).color(WHITE)).wrap());
                            ui.end_row();
                        }
                    });
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    check = ui.add(theme::slant("Check for updates")).clicked();
                    notes = ui
                        .add(theme::button("Release notes"))
                        .on_hover_text(RELEASES_PAGE)
                        .clicked();
                });
            });
            theme::card(&mut c[1], |ui| {
                ui.label(RichText::new("Keyboard shortcuts").font(theme::semi(16.0)).color(WHITE));
                ui.label(
                    RichText::new("Optional: everything also has a button.")
                        .font(theme::body(12.5))
                        .color(MUTED),
                );
                ui.add_space(6.0);
                for (keys, what) in [
                    ("1 - 6", "Go to a page"),
                    ("Ctrl K", "Search every setting"),
                    ("F5", "Play"),
                    ("Ctrl S", "Save settings"),
                    ("Esc", "Clear the search, close a question"),
                    ("F9 · F10", "In the game: overlay · menu"),
                ] {
                    ui.horizontal(|ui| {
                        ui.set_min_height(26.0);
                        ui.allocate_ui_with_layout(
                            egui::vec2(110.0, 22.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                theme::kbd(ui, keys);
                            },
                        );
                        ui.label(RichText::new(what).font(theme::body(13.0)).color(theme::LILAC));
                    });
                }
            });
        });
        ui.add_space(4.0);
        ui.columns(2, |c| {
            theme::card(&mut c[0], |ui| {
                ui.label(RichText::new("Getting started").font(theme::semi(16.0)).color(WHITE));
                ui.add_space(6.0);
                for (n, t) in [
                    "Point ReVIve at your own copy of the game (Play, step 1).",
                    "Press Detect settings: settings for this PC, with reasons.",
                    "Let the first start build its pipelines once (5-15 minutes).",
                    "Press Play. If something goes wrong: Tools > Fix problems.",
                ]
                .iter()
                .enumerate()
                {
                    numbered(ui, n + 1, t);
                }
                ui.add_space(8.0);
                guide = ui.add(theme::button("Show the walkthrough again")).clicked();
            });
            theme::card(&mut c[1], |ui| {
                ui.label(RichText::new("Get help").font(theme::semi(16.0)).color(WHITE));
                ui.add(
                    egui::Label::new(
                        RichText::new(
                            "Say what happened and attach the logs zip. Your Windows user and PC names are taken out.",
                        )
                        .font(theme::body(12.5))
                        .color(MUTED),
                    )
                    .wrap(),
                );
                ui.add_space(8.0);
                for (what, url) in [
                    ("Community chat (Fluxer)", settings::FLUXER_COMMUNITY),
                    ("Updates channel (Telegram)", settings::TELEGRAM_CHANNEL),
                ] {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(what).font(theme::body(13.0)).color(WHITE));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if theme::link(ui, "Copy link", MUTED).clicked() {
                                ui.ctx().copy_text(url.to_owned());
                                self.message = Some((format!("Copied {url}"), GREEN));
                            }
                            if ui.add(theme::small("Open")).on_hover_text(url).clicked() {
                                self.open_link(url);
                            }
                        });
                    });
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    zip = ui.add(theme::button("Zip logs for a report")).clicked();
                    fix = theme::link(ui, "Fix problems", WHITE).clicked();
                });
            });
        });
        if check {
            self.updater.check(self.wake.clone());
        }
        if notes {
            self.open_link(RELEASES_PAGE);
        }
        if guide {
            self.guide = Some(0);
        }
        if zip {
            self.zip_report();
        }
        if fix {
            self.go_tools(ToolsTab::Fix);
        }
    }
}

/// A numbered line (a red number, the text).
fn numbered(ui: &mut egui::Ui, n: usize, text: &str) {
    ui.horizontal(|ui| {
        ui.set_min_height(28.0);
        ui.add_sized(
            egui::vec2(18.0, 20.0),
            egui::Label::new(RichText::new(n.to_string()).font(theme::semi(15.0)).color(BRAND)),
        );
        ui.add(egui::Label::new(RichText::new(text).font(theme::body(13.0)).color(theme::LILAC)).wrap());
    });
}

/// A row of a list: name, a muted note, a figure at the right.
fn list_row(ui: &mut egui::Ui, name: &str, note: &str, figure: &str) {
    ui.horizontal(|ui| {
        ui.set_min_height(38.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.label(RichText::new(name).font(theme::semi(13.0)).color(WHITE));
            if !note.is_empty() {
                ui.label(RichText::new(note).font(theme::body(12.0)).color(MUTED));
            }
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new(figure).font(theme::body(12.0)).color(theme::LILAC));
        });
    });
    theme::row_line(ui);
}

/// The drop zone for mod files (dashed edge; red while a file is held over the window).
fn drop_zone(ui: &mut egui::Ui) {
    let hovering = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 58.0), Sense::hover());
    let p = ui.painter();
    let col = if hovering {
        BRAND
    } else {
        egui::Color32::from_rgb(70, 70, 76)
    };
    if hovering {
        p.rect_filled(rect, 0.0, BRAND.gamma_multiply(0.07));
    }
    let pts = vec![
        rect.left_top(),
        rect.right_top(),
        rect.right_bottom(),
        rect.left_bottom(),
        rect.left_top(),
    ];
    p.extend(egui::Shape::dashed_line(&pts, Stroke::new(1.5, col), 6.0, 4.0));
    p.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        "Drop a .dll or .asi file here to add it",
        theme::body(13.0),
        if hovering { WHITE } else { MUTED },
    );
}
