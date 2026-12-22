//! Play: the state at a glance, the three first-run steps (find the game, set up for this PC,
//! play) until they are done, three figures, and two cards: set up for this PC (with why) and
//! the launch options. Everything else lives on its own page.

use super::*;
use crate::settings::DisplayChoice;
use crate::theme::{Icon, RowMarks};

/// The profiles of the Settings page: one click sets several game settings at once.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Profile {
    /// The picture that measured best for looks and frame rate together (`recommend::best`).
    Quality,
    /// More frames: the settings recommended for this card and screen (`recommend::settings`),
    /// with the console and stream budget on auto and a 60 fps cap.
    Performance,
    /// High safe visual settings on the Series X 6,236 MiB texture pool (`recommend::ps5_pro`).
    Ps5Pro,
}

impl Profile {
    pub(super) fn name(self) -> &'static str {
        match self {
            Profile::Quality => "Quality",
            Profile::Performance => "Performance",
            Profile::Ps5Pro => "PS5 Pro",
        }
    }
}

impl LauncherApp {
    /// The profile recommended for this PC: Quality on a card with 12 GB or more below a 4K
    /// screen (where it was measured), else Performance.
    pub(super) fn recommended_profile(&self) -> Profile {
        let vram = self.hw.gpu().map_or(0, |g| g.dedicated_vram) as f64 / (1u64 << 30) as f64;
        let four_k = self.hw.monitor.as_ref().is_some_and(|m| m.width >= 3200);
        if vram >= 11.5 && !four_k {
            Profile::Quality
        } else {
            Profile::Performance
        }
    }

    /// The game settings a profile sets: (key, value).
    pub(super) fn profile_values(&self, p: Profile) -> Vec<(&'static str, &'static str)> {
        match p {
            Profile::Quality => crate::recommend::best(&self.hw),
            Profile::Performance => {
                let series_s = self.d.plan.decisions.console == crate::profile::Console::SeriesS;
                crate::recommend::settings(&self.hw, series_s)
            }
            Profile::Ps5Pro => crate::recommend::ps5_pro(&self.hw),
        }
    }

    /// Applies a profile as unsaved changes. How many settings changed.
    pub(super) fn apply_profile(&mut self, p: Profile) -> usize {
        match p {
            Profile::Quality => self.apply_best(),
            Profile::Performance => self.apply_recommended(),
            Profile::Ps5Pro => self.apply_ps5_pro(),
        }
    }

    /// "Set up for this PC": reads the hardware again and applies the profile recommended for it.
    pub(super) fn detect_and_apply(&mut self) {
        self.hw = hw::detect();
        self.game_page.vendor = self.hw.gpu().map_or(0, |g| g.vendor_id);
        self.rederive();
        let p = self.recommended_profile();
        let n = self.apply_profile(p);
        self.user.detected_at = Some(crate::state::now());
        self.message = Some((
            if n == 0 {
                format!("Set up for this PC: already on the {} profile.", p.name())
            } else {
                format!(
                    "Set up for this PC: the {} profile, {n} setting{} changed. They are saved when you press Play \
                     or Save.",
                    p.name(),
                    if n == 1 { "" } else { "s" }
                )
            },
            GREEN,
        ));
    }

    /// Lets the user pick the game's executable.
    fn pick_game_exe(&mut self) {
        let mut dlg = rfd::FileDialog::new()
            .set_title(format!("Choose your game's {}", crate::settings::GAME_EXE))
            .add_filter("The game", &["exe"]);
        if let Some(dir) = self.d.facts.paths.game_exe.as_deref().and_then(|p| p.parent()) {
            dlg = dlg.set_directory(dir);
        }
        if let Some(p) = dlg.pick_file() {
            self.user.game_exe = Some(p);
        }
    }

    pub(super) fn play_page(&mut self, ui: &mut egui::Ui) {
        self.update_banner(ui);
        let blockers = session::launch_blockers(&self.d);
        let running = self.game.is_some();
        let first = !self.cache_filled();
        let info = self.game_info();

        // The heading and the state in a line or two.
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                theme::page_title(
                    ui,
                    if running {
                        "Game running"
                    } else if !blockers.is_empty() {
                        "Almost ready"
                    } else {
                        "Ready to play"
                    },
                );
                ui.add_space(4.0);
                match (&self.d.facts.paths.game_exe, &info.name) {
                    (Some(exe), name) if exe.is_file() => {
                        let folder = exe.parent().map(|p| p.display().to_string()).unwrap_or_default();
                        let text = match name {
                            Some(n) => format!("{n} · {folder}"),
                            None => format!("Game found in {folder}"),
                        };
                        theme::info_line(ui, Icon::Info, theme::LILAC, &text);
                    }
                    _ => theme::info_line(ui, Icon::Warn, ORANGE, "Your game was not found yet: step 1 below."),
                }
                for w in crate::recommend::pc_warnings(&self.hw) {
                    let short = w.split(". ").next().unwrap_or(&w).to_owned();
                    ui.horizontal(|ui| {
                        theme::info_line(ui, Icon::Warn, ORANGE, &format!("{short}."));
                    })
                    .response
                    .on_hover_text(&w);
                }
            });
        });
        ui.add_space(18.0);

        if self.setup_done() {
            self.all_set(ui);
        } else {
            self.steps_card(ui, &blockers);
        }
        ui.add_space(18.0);

        // Three figures.
        let now = crate::state::now();
        let runs = self.runs().to_vec();
        let played = crate::runs::play_time(&runs);
        let last = runs.first().cloned();
        ui.columns(3, |c| {
            theme::stat_tile(
                &mut c[0],
                Icon::Clock,
                "Played",
                &if played == 0 {
                    "Not yet".to_owned()
                } else {
                    crate::runs::duration_text(played)
                },
                "",
                None,
            )
            .on_hover_text("Time in the game, from the run logs the launcher keeps.");
            match &last {
                Some(r) => {
                    let (note, dot) = match r.end {
                        crate::runs::End::Clean => ("clean exit", None),
                        crate::runs::End::Crash(_) => ("crashed", Some(RED)),
                        crate::runs::End::Stopped => ("stopped", None),
                        crate::runs::End::Unknown => ("", None),
                    };
                    let value = if running {
                        "Now".to_owned()
                    } else {
                        crate::runs::ago(r.started, now)
                    };
                    theme::stat_tile(
                        &mut c[1],
                        Icon::History,
                        "Last played",
                        &value,
                        if running { "" } else { note },
                        dot,
                    )
                    .on_hover_text(r.end.text());
                }
                None => {
                    theme::stat_tile(&mut c[1], Icon::History, "Last played", "Never", "", None);
                }
            }
            if first {
                theme::stat_tile(
                    &mut c[2],
                    Icon::Bolt,
                    "Pipelines",
                    "First start",
                    "5-15 min once",
                    Some(YELLOW),
                )
                .on_hover_text("The first start builds every pipeline for your graphics card. See Warm-up.");
            } else {
                theme::stat_tile(&mut c[2], Icon::Bolt, "Pipelines", "Ready", "", Some(GREEN))
                    .on_hover_text("Built for this graphics card: the game loads them at once.");
            }
        });
        ui.add_space(22.0);

        if ui.available_width() >= 880.0 {
            ui.columns(2, |c| {
                self.why_card(&mut c[0]);
                self.launch_card(&mut c[1]);
            });
        } else {
            self.why_card(ui);
            ui.add_space(16.0);
            self.launch_card(ui);
        }

        if !self.game_log.is_empty() || self.game_exit.is_some() {
            ui.add_space(16.0);
            self.game_output(ui);
        }
    }

    /// Whether the three first-run steps are done: the game found, set up for this PC, played once.
    fn setup_done(&self) -> bool {
        session::launch_blockers(&self.d).is_empty() && self.user.detected_at.is_some() && self.state.launches > 0
    }

    /// The banner when an update is ready.
    fn update_banner(&mut self, ui: &mut egui::Ui) {
        use crate::update::State as U;
        let U::Available(rel) = self.updater.state() else {
            return;
        };
        if self.update_later {
            return;
        }
        let mut install = false;
        let r = egui::Frame::new()
            .fill(egui::Color32::from_rgb(23, 16, 18))
            .stroke(Stroke::new(1.0, egui::Color32::from_rgb(58, 34, 38)))
            .inner_margin(egui::Margin {
                left: 18,
                right: 14,
                top: 12,
                bottom: 12,
            })
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(format!("Version {} is ready", super::chrome::short_tag(&rel.tag)))
                                .font(theme::semi(16.0))
                                .color(WHITE),
                        );
                        ui.label(
                            RichText::new("Your settings, saves and pipelines stay where they are.")
                                .font(theme::body(12.5))
                                .color(MUTED),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::link(ui, "Later", MUTED).clicked() {
                            self.update_later = true;
                        }
                        install = ui
                            .add_enabled(self.game.is_none(), theme::slant("Install now"))
                            .on_disabled_hover_text("Close the game first.")
                            .clicked();
                    });
                });
            });
        let bar = egui::Rect::from_min_size(r.response.rect.min, egui::vec2(4.0, r.response.rect.height()));
        ui.painter().rect_filled(bar, 0.0, BRAND);
        if install {
            self.updater.install(rel, self.wake.clone());
        }
        ui.add_space(16.0);
    }

    /// The first-run steps: 1 find the game, 2 set up for this PC, 3 play.
    fn steps_card(&mut self, ui: &mut egui::Ui, blockers: &[String]) {
        let found = self.d.facts.paths.game_exe.as_ref().is_some_and(|p| p.is_file());
        let ready = blockers.is_empty();
        let detected = self.user.detected_at.is_some();
        let played = self.state.launches > 0;
        let mut pick = false;
        let mut detect = false;
        let mut paths = false;
        theme::cut_card(ui, |ui| {
            ui.label(RichText::new("Get started").font(theme::semi(17.0)).color(WHITE));
            ui.label(
                RichText::new("Three steps, once. Each one says what to do.")
                    .font(theme::body(13.0))
                    .color(MUTED),
            );
            ui.add_space(10.0);
            let next = if !ready {
                0
            } else if !detected {
                1
            } else {
                2
            };
            // Step 1.
            let (desc1, done1) = if ready {
                ("Found: the launcher knows where your game is.".to_owned(), true)
            } else if found {
                (
                    format!(
                        "The game is found, but: {}.",
                        blockers.first().cloned().unwrap_or_default()
                    ),
                    false,
                )
            } else {
                (
                    format!("Choose {} in your own copy of the game.", crate::settings::GAME_EXE),
                    false,
                )
            };
            step_row(ui, 1, "Find your game", &desc1, done1, next == 0, |ui| {
                if found && !ready {
                    paths = ui.add(theme::button("Check the paths")).clicked();
                } else if !done1 {
                    pick = ui.add(theme::slant("Choose game file…")).clicked();
                } else {
                    pick = theme::link(ui, "Change", MUTED).clicked();
                }
            });
            step_row(
                ui,
                2,
                "Set up for this PC",
                "Reads your graphics card, processor, memory and screen, and picks settings that suit them.",
                detected,
                next == 1,
                |ui| {
                    if detected {
                        detect = theme::link(ui, "Run again", MUTED).clicked();
                    } else {
                        detect = ui.add_enabled(ready, theme::slant("Detect settings")).clicked();
                    }
                },
            );
            step_row(
                ui,
                3,
                "Play",
                "Press PLAY at the bottom (or F5). The first start builds pipelines once: 5-15 minutes.",
                played,
                next == 2,
                |_| {},
            );
        });
        if pick {
            self.pick_game_exe();
        }
        if detect {
            self.detect_and_apply();
        }
        if paths {
            self.reveal_paths = true;
            self.go_tools(ToolsTab::Advanced);
        }
    }

    /// Why the settings are what they are: what was found on this PC and what it led to, and
    /// Detect again.
    fn why_card(&mut self, ui: &mut egui::Ui) {
        let mut detect = false;
        let now = crate::state::now();
        let rec = self.recommended_profile();
        theme::cut_card(ui, |ui| {
            ui.horizontal(|ui| {
                icon_tile(ui, Icon::Scan);
                ui.vertical(|ui| {
                    ui.label(RichText::new("Why these settings").font(theme::semi(16.0)).color(WHITE));
                    let when = self.user.detected_at.map_or("not detected yet".to_owned(), |t| {
                        format!("detected {}", crate::runs::ago(t, now))
                    });
                    ui.label(
                        RichText::new(format!("The {} profile suits this PC · {when}", rec.name()))
                            .font(theme::body(12.5))
                            .color(MUTED),
                    );
                });
            });
            ui.add_space(8.0);
            for (what, found, decision, ok) in self.why_rows() {
                why_row(ui, what, &found, &decision, ok);
            }
            ui.add_space(10.0);
            detect = ui
                .add_enabled(self.game.is_none(), theme::button("Detect again"))
                .on_hover_text(crate::recommend::explain(&self.hw))
                .on_disabled_hover_text("Close the game first.")
                .clicked();
        });
        if detect {
            self.detect_and_apply();
        }
    }

    /// The slim line that stands for the first-run steps once they are all done.
    fn all_set(&mut self, ui: &mut egui::Ui) {
        let mut again = false;
        theme::panel(ui, egui::Margin::symmetric(16, 10), |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                theme::icon_ui(ui, Icon::Check, 18.0, GREEN);
                ui.label(RichText::new("You're all set").font(theme::semi(14.0)).color(WHITE));
                ui.label(
                    RichText::new("Game found, set up for this PC, played once. Press PLAY to start.")
                        .font(theme::body(12.5))
                        .color(MUTED),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    again = theme::link(ui, "Set up again", MUTED)
                        .on_hover_text("Read this PC again and apply the settings recommended for it.")
                        .clicked();
                });
            });
        });
        if again {
            self.detect_and_apply();
        }
    }

    /// What was found on this PC and what it led to: (what, found, decision, fine).
    fn why_rows(&self) -> Vec<(&'static str, String, String, bool)> {
        let mut out = Vec::new();
        let rec = crate::recommend::settings(&self.hw, false);
        let get = |k: &str| rec.iter().find(|(x, _)| *x == k).map(|(_, v)| *v).unwrap_or("default");
        match self.hw.gpu() {
            Some(g) => out.push((
                "Graphics",
                format!("{} · {}", g.name, hw::gib(g.dedicated_vram)),
                format!(
                    "{} upscaling, {} quality",
                    crate::gamepage::pretty_choice(get("upscaler")),
                    get("upscaler_mode")
                ),
                true,
            )),
            None => out.push((
                "Graphics",
                "No graphics card found".into(),
                "Settings stay at the game's own".into(),
                false,
            )),
        }
        let c = &self.hw.cpu;
        let x3d = if c.vcache().is_some() { " · 3D V-Cache" } else { "" };
        out.push((
            "Processor",
            format!("{} cores, {} threads{x3d}", c.physical_cores, c.logical_processors),
            "Game threads kept on the fast cores".into(),
            true,
        ));
        let small_page_file = crate::recommend::pc_warnings(&self.hw)
            .iter()
            .any(|w| w.starts_with("Windows' page file"));
        out.push((
            "Memory",
            hw::gib(self.hw.memory.total_bytes),
            if small_page_file {
                "A larger page file is advised (Tools > This PC)".into()
            } else {
                "Enough for the full stream budget".into()
            },
            !small_page_file,
        ));
        if let Some(m) = self.hw.monitor {
            out.push((
                "Screen",
                format!("{}x{} · {} Hz", m.width, m.height, m.refresh_hz),
                if m.width >= 3200 {
                    "Balanced upscaling for 4K".into()
                } else {
                    "Upscaling quality by the card's memory".into()
                },
                true,
            ));
        }
        let console = self.d.plan.decisions.console.name();
        out.push((
            "Console",
            if self.user.console == ConsoleChoice::Auto {
                "Auto".into()
            } else {
                console.to_owned()
            },
            format!("The game runs as a {console}"),
            true,
        ));
        out
    }

    /// The launch options: console, frame-rate cap, window, Desktop shortcut.
    fn launch_card(&mut self, ui: &mut egui::Ui) {
        let mut shortcut = false;
        let can_shortcut = session::launch_blockers(&self.d).is_empty();
        theme::cut_card(ui, |ui| {
            ui.horizontal(|ui| {
                icon_tile(ui, Icon::Play);
                ui.vertical(|ui| {
                    ui.label(RichText::new("Launch options").font(theme::semi(16.0)).color(WHITE));
                    ui.label(
                        RichText::new("Used at every start. More in Settings.")
                            .font(theme::body(12.5))
                            .color(MUTED),
                    );
                });
            });
            ui.add_space(6.0);
            let u = &mut self.user;
            let rec_console = (u.console != ConsoleChoice::Auto).then_some("Auto");
            let (_, use_console) = theme::pref_row(
                ui,
                ui.make_persistent_id("play-console"),
                "Console",
                "Auto picks it from your card's memory.",
                RowMarks {
                    rec: rec_console,
                    restart: true,
                    ..Default::default()
                },
                |ui| {
                    theme::seg(
                        ui,
                        &mut u.console,
                        &[
                            (ConsoleChoice::Auto, "Auto"),
                            (ConsoleChoice::SeriesX, "Series X"),
                            (ConsoleChoice::SeriesS, "Series S"),
                        ],
                    );
                },
            );
            if use_console {
                u.console = ConsoleChoice::Auto;
            }
            let rec_cap = (u.frame_rate != 60).then_some("60");
            let (_, use_cap) = theme::pref_row(
                ui,
                ui.make_persistent_id("play-cap"),
                "Frame-rate cap",
                "A steady cap feels smoother than a high one.",
                RowMarks {
                    rec: rec_cap,
                    ..Default::default()
                },
                |ui| frame_cap_combo(ui, "play-cap-combo", &mut u.frame_rate),
            );
            if use_cap {
                u.frame_rate = 60;
            }
            theme::pref_row(
                ui,
                ui.make_persistent_id("play-window"),
                "Window",
                "Alt+Enter switches it in the game too.",
                RowMarks::default(),
                |ui| window_combo(ui, "play-window-combo", &mut u.display_mode),
            );
            theme::pref_row(
                ui,
                ui.make_persistent_id("play-shortcut"),
                "Desktop shortcut",
                "Starts the game straight away, without this window.",
                RowMarks::default(),
                |ui| {
                    shortcut = ui
                        .add_enabled(can_shortcut, theme::button("Create"))
                        .on_disabled_hover_text("Find your game first (step 1).")
                        .clicked();
                },
            );
        });
        if shortcut {
            self.create_desktop_shortcut();
        }
    }

    /// The running (or last) game's output, folded.
    fn game_output(&mut self, ui: &mut egui::Ui) {
        theme::card(ui, |ui| {
            let id = ui.make_persistent_id("game-output");
            let mut st = CollapsingState::load_with_default_open(ui.ctx(), id, false);
            ui.horizontal(|ui| {
                let arrow = if st.is_open() { "▾" } else { "▸" };
                if theme::link(
                    ui,
                    &format!("{arrow} Game output · {} lines", self.game_log.len()),
                    WHITE,
                )
                .clicked()
                {
                    st.toggle(ui);
                }
                if let Some(code) = self.game_exit {
                    ui.label(
                        RichText::new(format!("Last exit {}", exit_text(code)))
                            .font(theme::body(12.5))
                            .color(if code == Some(0) { GREEN } else { ORANGE }),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(theme::small("Copy"))
                        .on_hover_text("Copy the whole output")
                        .clicked()
                    {
                        ui.ctx().copy_text(self.game_log.join("\n"));
                        self.message = Some(("Game output copied.".into(), GREEN));
                    }
                });
            });
            st.show_body_unindented(ui, |ui| {
                ui.add_space(6.0);
                log_view(ui, "gamelog", &self.game_log, 220.0);
            });
        });
    }
}

/// A step of the first-run path: its number (a check when done), title and line, and its action.
fn step_row(
    ui: &mut egui::Ui,
    n: usize,
    title: &str,
    desc: &str,
    done: bool,
    next: bool,
    action: impl FnOnce(&mut egui::Ui),
) {
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(egui::vec2(34.0, 34.0), Sense::hover());
        let p = ui.painter();
        if done {
            p.rect_filled(r, 0.0, GREEN.gamma_multiply(0.14));
            p.rect_stroke(
                r,
                0.0,
                Stroke::new(1.0, GREEN.gamma_multiply(0.6)),
                egui::StrokeKind::Inside,
            );
            theme::icon(p, r.shrink(8.0), Icon::Check, GREEN);
        } else {
            let (fill, ink) = if next {
                (WHITE, theme::INK)
            } else {
                (theme::CONTROL, MUTED)
            };
            theme::slab(p, r.shrink2(egui::vec2(5.0, 0.0)), fill);
            p.text(
                r.center(),
                egui::Align2::CENTER_CENTER,
                n.to_string(),
                theme::semi(15.0),
                ink,
            );
        }
        ui.add_space(8.0);
        ui.vertical(|ui| {
            ui.add_space(2.0);
            ui.label(
                RichText::new(title)
                    .font(theme::semi(15.0))
                    .color(if done || next { WHITE } else { MUTED }),
            );
            ui.add(egui::Label::new(RichText::new(desc).font(theme::body(12.5)).color(MUTED)).wrap());
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            action(ui);
            if done {
                theme::badge(ui, "Done", GREEN);
            }
        });
    });
}

/// The icon in a small red-tinted square, at a card's top left.
pub(super) fn icon_tile(ui: &mut egui::Ui, which: Icon) {
    let (r, _) = ui.allocate_exact_size(egui::vec2(38.0, 38.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, 0.0, BRAND.gamma_multiply(0.14));
    p.rect_stroke(
        r,
        0.0,
        Stroke::new(1.0, BRAND.gamma_multiply(0.4)),
        egui::StrokeKind::Inside,
    );
    theme::icon(p, r.shrink(10.0), which, BRAND);
    ui.add_space(4.0);
}

/// A row of Why these settings: what, what was found, what it led to, and a status square.
fn why_row(ui: &mut egui::Ui, what: &str, found: &str, decision: &str, ok: bool) {
    ui.horizontal(|ui| {
        ui.set_min_height(30.0);
        let (sq, _) = ui.allocate_exact_size(egui::vec2(10.0, 16.0), Sense::hover());
        ui.painter().rect_filled(
            egui::Rect::from_center_size(sq.center(), egui::vec2(8.0, 8.0)),
            0.0,
            if ok { GREEN } else { ORANGE },
        );
        ui.add_sized(
            egui::vec2(78.0, 18.0),
            egui::Label::new(RichText::new(what).font(theme::semi(12.5)).color(MUTED)),
        );
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.add(egui::Label::new(RichText::new(found).font(theme::body(12.5)).color(WHITE)).wrap());
            ui.add(
                egui::Label::new(
                    RichText::new(format!("→ {decision}"))
                        .font(theme::body(12.5))
                        .color(theme::LILAC),
                )
                .wrap(),
            );
        });
    });
    theme::row_line(ui);
}

/// The frame-rate cap as a drop-down (0: left to the game's menu).
pub(super) fn frame_cap_combo(ui: &mut egui::Ui, id: &str, value: &mut u32) {
    let name = |r: u32| match r {
        0 => "Game menu (F10)".to_owned(),
        60 => "60 fps (recommended)".to_owned(),
        n => format!("{n} fps"),
    };
    egui::ComboBox::from_id_salt(id)
        .selected_text(name(*value))
        .width(190.0)
        .show_ui(ui, |ui| {
            for r in settings::FRAME_RATES {
                if theme::option(ui, *value == r, name(r)).clicked() {
                    *value = r;
                }
            }
        });
}

/// The window at the start as a drop-down.
pub(super) fn window_combo(ui: &mut egui::Ui, id: &str, value: &mut DisplayChoice) {
    let name = |c: DisplayChoice| match c {
        DisplayChoice::Game => "Game menu (F10)",
        DisplayChoice::Windowed => "Windowed",
        DisplayChoice::Borderless => "Borderless",
        DisplayChoice::Fullscreen => "Fullscreen",
    };
    egui::ComboBox::from_id_salt(id)
        .selected_text(name(*value))
        .width(190.0)
        .show_ui(ui, |ui| {
            for c in DisplayChoice::ALL {
                if theme::option(ui, *value == c, name(c)).clicked() {
                    *value = c;
                }
            }
        });
}
