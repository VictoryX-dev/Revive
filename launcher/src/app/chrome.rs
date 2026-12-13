//! What stays around every page: the sidebar (the mark, the pages, the warm-up notice and the
//! status panel), the top bar (search, help, the update button), the launch bar at the foot
//! (what the game starts with, unsaved changes, PLAY), the message toast, the keyboard
//! shortcuts, and the confirmation asked before something that cannot be undone.

use super::*;
use crate::theme::Icon;

impl LauncherApp {
    /// The mods in the mods folders, read again after a few seconds.
    pub(super) fn mods_list(&mut self) -> &[crate::mods::ModFile] {
        if self.mods.stale(5.0) {
            let folders = crate::mods::folders(self.d.facts.paths.runtime_exe.as_deref());
            self.mods.set(crate::mods::list(&folders));
        }
        &self.mods.items
    }

    /// Whether the newest run the logs hold ended in a crash.
    pub(super) fn last_run_crashed(&mut self) -> bool {
        self.game.is_none()
            && self
                .runs()
                .first()
                .is_some_and(|r| matches!(r.end, crate::runs::End::Crash(_)))
    }

    pub(super) fn sidebar(&mut self, ui: &mut egui::Ui) {
        // Frosted glass over the window's picture (the panel itself has no fill then).
        if theme::glass(ui.ctx()) {
            let screen = ui.ctx().content_rect();
            let r = ui.max_rect();
            let area = egui::Rect::from_min_max(
                egui::pos2(r.left(), screen.top()),
                egui::pos2(r.right(), screen.bottom()),
            );
            ui.painter().add(theme::frosted(ui.ctx(), area, 104));
        }
        // The brand banner across the sidebar, the tagline under its lettering; the emblem and
        // the text word mark only if the banner did not decode.
        let w = (ui.available_width() - 30.0).max(120.0);
        let h = w / theme::BANNER_ASPECT;
        let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), h), Sense::hover());
        let banner = egui::Rect::from_min_size(egui::pos2(rect.left() + 16.0, rect.top()), egui::vec2(w, h));
        if theme::paint_banner(ui.painter(), banner) {
            // The picture has clear space under its letters: the tagline goes up into it.
            ui.add_space(-(h * 0.14).round());
            ui.horizontal(|ui| {
                ui.add_space(16.0 + w * theme::BANNER_TEXT_AT);
                theme::tagline(ui, "COMPATIBILITY RUNTIME", 8.5);
            });
        } else {
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                let (rect, _) = ui.allocate_exact_size(egui::vec2(46.0, 31.0), Sense::hover());
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let word = theme::wordmark(ui, 30.0);
                    theme::paint_mark(ui.painter(), theme::beside_caps(rect, &word, 30.0));
                    theme::tagline(ui, "COMPATIBILITY RUNTIME", 9.0);
                });
            });
        }
        ui.add_space(22.0);
        let first = !self.cache_filled();
        let unsaved = self.game_page.unsaved();
        let crashed = self.last_run_crashed();
        let mods_on = self.mods_list().iter().filter(|m| m.on).count();
        for (i, page) in Page::ALL.into_iter().enumerate() {
            let count;
            let badge = match page {
                Page::Warmup if first => Some(("First start", YELLOW)),
                Page::Mods if mods_on > 0 => {
                    count = mods_on.to_string();
                    Some((count.as_str(), MUTED))
                }
                Page::Settings if unsaved > 0 => {
                    count = unsaved.to_string();
                    Some((count.as_str(), YELLOW))
                }
                Page::Tools if crashed => Some(("Crash", RED)),
                _ => None,
            };
            let key = (i + 1).to_string();
            let tip = match page {
                Page::Play => "Start the game and see if anything needs a look.",
                Page::Warmup => "The pipelines the game builds once for your graphics card.",
                Page::Mods => "Mod files the game loads at its start.",
                Page::Settings => "Picture, performance, controls and the launcher's options.",
                Page::Tools => "Fixes, crash reports and logs, saves, this PC, advanced options.",
                Page::Help => "Versions, updates, shortcuts and where to get help.",
            };
            if theme::nav_item(ui, page.icon(), page.name(), self.page == page, badge, &key)
                .on_hover_text(format!("{tip} (key {key})"))
                .clicked()
            {
                self.page = page;
            }
        }
        // The foot keeps to the bottom: its height from the last frame, the space above it.
        let id = ui.make_persistent_id("side-foot");
        let h: f32 = ui.ctx().data(|d| d.get_temp(id)).unwrap_or(150.0);
        ui.add_space((ui.available_height() - h).max(10.0));
        let top = ui.cursor().top();
        if first {
            self.warmup_notice(ui);
            ui.add_space(10.0);
        }
        self.status_panel(ui);
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.add_space(16.0);
            ui.label(
                RichText::new("ReVIve ships no game files")
                    .font(theme::body(11.0))
                    .color(FAINT),
            );
        });
        let used = ui.cursor().top() - top;
        if (used - h).abs() > 0.5 {
            ui.ctx().data_mut(|d| d.insert_temp(id, used));
            ui.ctx().request_repaint();
        }
    }

    /// The sidebar's notice while the cache has no pipelines yet.
    fn warmup_notice(&mut self, ui: &mut egui::Ui) {
        let running = self.game.is_some();
        let w = ui.available_width() - 28.0;
        let mut open = false;
        ui.horizontal(|ui| {
            ui.add_space(14.0);
            let r = theme::panel(ui, egui::Margin::symmetric(14, 12), |ui| {
                ui.set_width(w - 28.0);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(if running {
                            "Building pipelines"
                        } else {
                            "First start ahead"
                        })
                        .font(theme::semi(13.0))
                        .color(WHITE),
                    );
                    ui.label(
                        RichText::new(if running {
                            "In the game, before you can play. Leave it running."
                        } else {
                            "The game builds its pipelines once: 5-15 min."
                        })
                        .font(theme::body(12.0))
                        .color(MUTED),
                    );
                    if running {
                        ui.add_space(4.0);
                        theme::bar(ui, None, 3.0);
                    }
                });
            });
            open = ui
                .interact(r.response.rect, ui.scope_id().with("warm-notice"), Sense::click())
                .on_hover_text("Open Warm-up")
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked();
        });
        if open {
            self.page = Page::Warmup;
        }
    }

    /// The sidebar's status: the runtime and the launcher, and the update.
    fn status_panel(&mut self, ui: &mut egui::Ui) {
        use crate::update::State as U;
        let w = ui.available_width() - 28.0;
        let runtime = self
            .d
            .runtime_version
            .as_deref()
            .map(|v| v.trim().trim_start_matches("revive-runtime ").to_owned())
            .unwrap_or_else(|| "not found".to_owned());
        let update = self.updater.state();
        let mut install = None;
        let mut check = false;
        ui.horizontal(|ui| {
            ui.add_space(14.0);
            let r = theme::panel(ui, egui::Margin::symmetric(14, 12), |ui| {
                ui.set_width(w - 28.0); ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 5.0;
                ui.label(RichText::new("STATUS").font(theme::semi(10.5)).color(FAINT).extra_letter_spacing(1.2));
                let kv = |ui: &mut egui::Ui, k: &str, v: &str| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(k).font(theme::body(12.0)).color(MUTED));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.add(egui::Label::new(RichText::new(v).font(theme::semi(12.0)).color(WHITE)).truncate());
                        });
                    });
                };
                kv(ui, "Runtime", &runtime);
                kv(ui, "Launcher", &settings::build_text().replace("build ", ""));
                ui.horizontal(|ui| match &update {
                    U::Available(rel) => {
                        let (dot, _) = ui.allocate_exact_size(egui::vec2(7.0, 12.0), Sense::hover());
                        ui.painter()
                            .rect_filled(egui::Rect::from_center_size(dot.center(), egui::vec2(7.0, 7.0)), 0.0, YELLOW);
                        ui.label(RichText::new(format!("{} ready", short_tag(&rel.tag))).font(theme::semi(12.0)).color(YELLOW));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if theme::link(ui, "Install", WHITE)
                                .on_hover_text("Downloads it, updates in place and reopens. Settings, saves and pipelines stay.")
                                .clicked()
                            {
                                install = Some(rel.clone());
                            }
                        });
                    }
                    U::Downloading { release, done } => {
                        let pct = if release.size == 0 { 0.0 } else { *done as f32 / release.size as f32 * 100.0 };
                        ui.label(RichText::new(format!("Downloading {pct:.0}%")).font(theme::body(12.0)).color(MUTED));
                    }
                    U::Checking => {
                        ui.label(RichText::new("Checking for updates…").font(theme::body(12.0)).color(FAINT));
                    }
                    U::UpToDate => {
                        check = theme::link(ui, "Up to date", FAINT).on_hover_text("Click to check again.").clicked();
                    }
                    U::Failed(why) => {
                        check = theme::link(ui, "Update check failed", ORANGE)
                            .on_hover_text(format!("{why}\nClick to try again."))
                            .clicked();
                    }
                    U::DeveloperBuild => {
                        ui.label(RichText::new("Developer build").font(theme::body(12.0)).color(FAINT));
                    }
                    U::Started => {
                        ui.label(RichText::new("Updating: reopening…").font(theme::body(12.0)).color(GREEN));
                    }
                    U::Idle => {}
                });
            }); });
            theme::accent(ui.painter(), r.response.rect);
        });
        if matches!(update, U::Started) {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if let Some(rel) = install {
            if self.game.is_some() {
                self.message = Some(("Close the game first, then install the update.".into(), ORANGE));
            } else {
                self.updater.install(rel, self.wake.clone());
            }
        }
        if check {
            self.updater.check(self.wake.clone());
        }
    }

    /// The top bar: search every setting, help, and the update button when there is one.
    pub(super) fn top_bar(&mut self, ui: &mut egui::Ui) {
        use crate::update::State as U;
        ui.horizontal(|ui| {
            let w = (ui.available_width() * 0.45).clamp(260.0, 440.0);
            let focused_id = egui::Id::unique("search-box");
            let has_focus = ui.ctx().memory(|m| m.has_focus(focused_id));
            let sr = theme::panel(ui, egui::Margin::symmetric(10, 0), |ui| {
                ui.set_width(w);
                ui.set_height(36.0);
                ui.horizontal_centered(|ui| {
                    theme::icon_ui(ui, Icon::Search, 16.0, MUTED);
                    let edit = egui::TextEdit::singleline(&mut self.search)
                        .id(focused_id)
                        .frame(egui::Frame::NONE)
                        .hint_text("Search every setting…")
                        .font(theme::body(13.5))
                        .align(egui::Align2::LEFT_CENTER)
                        .min_size(egui::vec2(0.0, 34.0))
                        .desired_width((w - 96.0).max(80.0));
                    let r = ui
                        .add(edit)
                        .on_hover_text("Type a word to find a setting (Ctrl+K). Enter opens the first one.");
                    if std::mem::take(&mut self.focus_search) {
                        r.request_focus();
                    }
                    if r.changed() && !self.search.trim().is_empty() {
                        self.page = Page::Settings;
                    }
                    if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !self.search.trim().is_empty()
                    {
                        self.search_enter = true;
                        self.page = Page::Settings;
                    }
                    if self.search.is_empty() {
                        theme::kbd(ui, "Ctrl K");
                    } else if theme::link(ui, "Clear", MUTED).clicked() {
                        self.search.clear();
                    }
                });
            });
            if has_focus {
                ui.painter()
                    .rect_stroke(sr.response.rect, 0.0, Stroke::new(1.0, WHITE), egui::StrokeKind::Inside);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(24.0);
                match self.updater.state() {
                    U::Available(rel) => {
                        if ui
                            .add_enabled(
                                self.game.is_none(),
                                theme::slant(&format!("Install update {}", short_tag(&rel.tag))).outlined(),
                            )
                            .on_hover_text(format!(
                                "ReVIve {} is out. Downloads it, updates in place and reopens. Settings, saves and \
                                 pipelines stay.",
                                rel.tag
                            ))
                            .on_disabled_hover_text("Close the game first.")
                            .clicked()
                        {
                            self.updater.install(rel, self.wake.clone());
                        }
                    }
                    U::Downloading { release, done } => {
                        let pct = if release.size == 0 {
                            0.0
                        } else {
                            done as f32 / release.size as f32 * 100.0
                        };
                        ui.label(
                            RichText::new(format!("Downloading update {pct:.0}%"))
                                .font(theme::semi(12.5))
                                .color(MUTED),
                        );
                    }
                    _ => {}
                }
                ui.add_space(6.0);
                if ui
                    .add(theme::button("Help"))
                    .on_hover_text("Help, versions and shortcuts (key 6)")
                    .clicked()
                {
                    self.page = Page::Help;
                }
            });
        });
    }

    /// What the run starts with, in a line: console, size, upscaler, frame generation, cap, window.
    pub(super) fn launch_summary(&mut self) -> String {
        let data = self.d.facts.paths.data_dir.clone();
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
        parts.join("  ·  ")
    }

    /// Starts the game, or asks it to close when it runs.
    pub(super) fn play_or_close(&mut self) {
        if self.game.is_some() {
            self.close_game();
        } else if session::launch_blockers(&self.d).is_empty() {
            self.start_game();
        }
    }

    /// The launch bar at the foot of every page.
    pub(super) fn dock(&mut self, ui: &mut egui::Ui) {
        let blockers = session::launch_blockers(&self.d);
        let running = self.game.is_some();
        let unsaved = self.game_page.unsaved();
        let summary = self.launch_summary();
        let mut save = false;
        let mut go = false;
        let mut fix = false;
        let r = theme::panel(ui, egui::Margin::symmetric(14, 12), |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                // The state at a glance.
                let (col, which) = if running {
                    (YELLOW, Icon::Play)
                } else if blockers.is_empty() {
                    (GREEN, Icon::Check)
                } else {
                    (RED, Icon::Cross)
                };
                let (sq, _) = ui.allocate_exact_size(egui::vec2(44.0, 44.0), Sense::hover());
                ui.painter().rect_filled(sq, 0.0, col.gamma_multiply(0.12));
                ui.painter().rect_stroke(
                    sq,
                    0.0,
                    Stroke::new(1.0, col.gamma_multiply(0.45)),
                    egui::StrokeKind::Inside,
                );
                theme::icon(ui.painter(), sq.shrink(12.0), which, col);
                ui.add_space(6.0);
                let play_w = 230.0;
                let mid_w = (ui.available_width() - play_w - 12.0).max(120.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(mid_w, 44.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.spacing_mut().item_spacing.y = 3.0;
                        ui.add_space(2.0);
                        ui.horizontal(|ui| {
                            let eyebrow = if running {
                                "GAME RUNNING"
                            } else if blockers.is_empty() {
                                "STARTS WITH"
                            } else {
                                "CAN'T START YET"
                            };
                            ui.label(
                                RichText::new(eyebrow)
                                    .font(theme::semi(11.0))
                                    .color(MUTED)
                                    .extra_letter_spacing(1.2),
                            );
                            if unsaved > 0 {
                                save = ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(format!("{unsaved} unsaved · Save"))
                                                .font(theme::semi(11.0))
                                                .color(YELLOW),
                                        )
                                        .fill(YELLOW.gamma_multiply(0.12))
                                        .stroke(Stroke::new(1.0, YELLOW.gamma_multiply(0.7)))
                                        .corner_radius(0)
                                        .min_size(egui::vec2(0.0, 20.0)),
                                    )
                                    .on_hover_text("Save the changed settings now (Ctrl+S). Play saves them too.")
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .clicked();
                            }
                        });
                        if blockers.is_empty() {
                            ui.add(
                                egui::Label::new(RichText::new(&summary).font(theme::body(13.0)).color(theme::LILAC))
                                    .truncate(),
                            );
                        } else {
                            ui.horizontal(|ui| {
                                fix = theme::link(ui, "Fix it", WHITE).clicked();
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(plain_blocker(&blockers[0]))
                                            .font(theme::body(13.0))
                                            .color(RED),
                                    )
                                    .truncate(),
                                );
                            });
                        }
                    },
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    go = play_button(ui, running, self.closing.is_some(), blockers.is_empty())
                        .on_hover_text(if running {
                            "Close the running game.".to_owned()
                        } else if blockers.is_empty() {
                            "Start the game with these settings (F5). Unsaved settings are saved first.".to_owned()
                        } else {
                            format!("Can't start yet: {}", blockers.join("; "))
                        })
                        .clicked();
                });
            });
        });
        theme::accent(ui.painter(), r.response.rect);
        if save {
            self.save_game_settings();
        }
        if go {
            self.play_or_close();
        }
        if fix {
            self.page = Page::Play;
        }
    }

    /// The message of the moment, over the launch bar: it goes after a few seconds unless it
    /// is an error (those stay until dismissed).
    pub(super) fn toast(&mut self, ctx: &egui::Context) {
        let Some((text, color)) = self.message.clone() else {
            self.message_at = None;
            return;
        };
        let since = match &self.message_at {
            Some((t, at)) if *t == text => *at,
            _ => {
                let now = Instant::now();
                self.message_at = Some((text.clone(), now));
                now
            }
        };
        let age = since.elapsed().as_secs_f32();
        if color != RED && age > 8.0 {
            self.message = None;
            return;
        }
        if color != RED {
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }
        let mut close = false;
        egui::Area::new(egui::Id::unique("toast"))
            .anchor(egui::Align2::CENTER_BOTTOM, [110.0, -100.0])
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(egui::Color32::from_rgb(24, 24, 27))
                    .stroke(Stroke::new(1.0, egui::Color32::from_rgb(70, 70, 76)))
                    .inner_margin(egui::Margin {
                        left: 12,
                        right: 12,
                        top: 10,
                        bottom: 10,
                    })
                    .show(ui, |ui| {
                        ui.set_max_width(640.0);
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(egui::vec2(22.0, 22.0), Sense::hover());
                            theme::slab(ui.painter(), r.shrink2(egui::vec2(3.0, 0.0)), color);
                            let which = if color == RED || color == ORANGE {
                                Icon::Warn
                            } else if color == GREEN {
                                Icon::Check
                            } else {
                                Icon::Info
                            };
                            theme::icon(ui.painter(), r.shrink(5.0), which, theme::INK);
                            ui.add(egui::Label::new(RichText::new(&text).font(theme::semi(13.0)).color(WHITE)).wrap());
                            close = ui
                                .add(egui::Button::new(RichText::new("✖").size(11.0).color(MUTED)).frame(false))
                                .on_hover_text("Dismiss")
                                .clicked();
                        });
                    });
            });
        if close {
            self.message = None;
        }
    }

    /// The keyboard shortcuts: 1-6 the pages, Ctrl+K or Ctrl+F the search, F5 or Ctrl+Enter
    /// play, Ctrl+S save, Esc clears the search or closes a question.
    pub(super) fn shortcuts(&mut self, ctx: &egui::Context) {
        use egui::{Key, Modifiers};
        if self.guide.is_some() || self.import_offer {
            return;
        }
        let typing = ctx.egui_wants_keyboard_input();
        let (search, play, save, esc, page) = ctx.input_mut(|i| {
            let search = i.consume_key(Modifiers::COMMAND, Key::K) || i.consume_key(Modifiers::COMMAND, Key::F);
            let play = i.consume_key(Modifiers::NONE, Key::F5) || i.consume_key(Modifiers::COMMAND, Key::Enter);
            let save = i.consume_key(Modifiers::COMMAND, Key::S);
            let esc = i.consume_key(Modifiers::NONE, Key::Escape);
            let mut page = None;
            if !typing {
                for (n, key) in [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6]
                    .into_iter()
                    .enumerate()
                {
                    if i.consume_key(Modifiers::NONE, key) {
                        page = Some(Page::ALL[n]);
                    }
                }
            }
            (search, play, save, esc, page)
        });
        if search {
            self.focus_search = true;
        }
        if play && self.game.is_none() {
            self.play_or_close();
        }
        if save {
            self.save_game_settings();
        }
        if esc {
            if self.confirm.is_some() {
                self.confirm = None;
            } else if !self.search.is_empty() {
                self.search.clear();
            }
            ctx.memory_mut(|m| m.surrender_focus(egui::Id::unique("search-box")));
        }
        if let Some(p) = page {
            self.page = p;
        }
    }

    /// The question asked before restoring a backup or resetting every setting.
    pub(super) fn confirm_window(&mut self, ctx: &egui::Context) {
        let Some(which) = &self.confirm else { return };
        let (title, text, yes) = match which {
            Confirm::Restore(b) => (
                "Restore this backup?".to_owned(),
                format!(
                    "The saves from {} ({}) take the place of the saves there now. Those are backed up first, \
                     so you can go back.",
                    crate::runs::ago(b.taken, crate::state::now()),
                    b.why_text().to_lowercase()
                ),
                "Restore",
            ),
            Confirm::ResetAll => (
                "Reset every setting?".to_owned(),
                "Every setting goes back to its default. Game settings change when you press Save; the launcher's \
                 own options change at once. Paths and test switches stay."
                    .to_owned(),
                "Reset",
            ),
        };
        let (mut ok, mut cancel) = (false, false);
        egui::Window::new(title.as_str())
            .id(egui::Id::unique("confirm"))
            .title_bar(false)
            .frame(theme::dialog_frame(ctx))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_width(460.0);
                theme::dialog_title(ui, &title);
                guide_text(ui, &text);
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    cancel = ui.add(theme::button("Cancel")).clicked();
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ok = ui.add(theme::slant(yes)).clicked();
                    });
                });
            });
        if cancel {
            self.confirm = None;
        }
        if ok && let Some(c) = self.confirm.take() {
            match c {
                Confirm::Restore(b) => {
                    self.message = Some(if self.game.is_some() {
                        ("Close the game first, then restore.".into(), ORANGE)
                    } else {
                        match crate::saves::restore(&self.d.facts.paths.data_dir, &b) {
                            Ok(()) => (
                                "Backup restored. The saves it replaced were backed up first.".into(),
                                GREEN,
                            ),
                            Err(e) => (format!("Not restored: {e}"), RED),
                        }
                    });
                    self.saves.at = None;
                }
                Confirm::ResetAll => {
                    self.game_page.reset_to_defaults();
                    let d = UserSettings::default();
                    crate::bundle::Choices::of(&d).apply(&mut self.user);
                    self.message = Some((
                        "Every setting is back to its default. Press Save to write the game settings.".into(),
                        GREEN,
                    ));
                }
            }
        }
    }
}

/// A release tag as people say it: its last part when that is the build number (`r9`).
pub(super) fn short_tag(tag: &str) -> String {
    tag.rsplit('-')
        .next()
        .filter(|t| t.starts_with('r'))
        .unwrap_or(tag)
        .to_owned()
}

/// Why the game cannot start, in plain words with what to do.
fn plain_blocker(b: &str) -> String {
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

/// The big PLAY button (Impact, a white slash; CLOSE GAME in red while the game runs).
fn play_button(ui: &mut egui::Ui, running: bool, closing: bool, can: bool) -> egui::Response {
    let size = egui::vec2(226.0, 52.0);
    let enabled = can || running;
    let (rect, resp) = ui.allocate_exact_size(size, if enabled { Sense::click() } else { Sense::hover() });
    let p = ui.painter();
    let lean = rect.height() * theme::LEAN / 2.0;
    let shape = theme::slanted(rect.shrink2(egui::vec2(lean, 0.0)), theme::LEAN);
    let hot = resp.hovered() && enabled;
    let down = resp.is_pointer_button_down_on() && enabled;
    let (fill, ink) = if running {
        (if hot { theme::CONTROL_HOVER } else { theme::CONTROL }, RED)
    } else if !can {
        (egui::Color32::from_rgb(44, 44, 48), FAINT)
    } else if down {
        (theme::BRAND_DEEP, WHITE)
    } else if hot {
        (BRAND, WHITE)
    } else {
        (WHITE, theme::INK)
    };
    p.add(egui::Shape::convex_polygon(shape.clone(), fill, Stroke::NONE));
    if running {
        p.add(egui::Shape::closed_line(shape, Stroke::new(1.5, RED)));
    }
    let label = match (running, closing) {
        (true, true) => "CLOSING…",
        (true, false) => "CLOSE GAME",
        _ => "PLAY",
    };
    let g = p.layout_no_wrap(label.to_owned(), theme::cond(if running { 22.0 } else { 28.0 }), ink);
    let key_w = if running { 0.0 } else { 34.0 };
    let total = 18.0 + 12.0 + g.size().x + key_w;
    let x0 = rect.center().x - total / 2.0;
    let c = egui::pos2(x0 + 9.0, rect.center().y);
    if running {
        p.rect_filled(egui::Rect::from_center_size(c, egui::vec2(13.0, 13.0)), 0.0, ink);
    } else {
        theme::icon(
            p,
            egui::Rect::from_center_size(c, egui::vec2(22.0, 22.0)),
            Icon::Play,
            ink,
        );
    }
    p.galley_with_override_text_color(
        egui::pos2(x0 + 30.0, rect.center().y - g.size().y / 2.0),
        g.clone(),
        ink,
    );
    if !running {
        let edge = if hot || down {
            egui::Color32::from_white_alpha(110)
        } else {
            egui::Color32::from_black_alpha(70)
        };
        theme::paint_kbd(
            p,
            egui::pos2(x0 + 30.0 + g.size().x + 10.0, rect.center().y),
            "F5",
            ink,
            edge,
        );
    }
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}
