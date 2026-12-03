//! The launcher window (eframe/egui).
//!
//! Launch page layout, top to bottom:
//! - the launch bar: the launch button and the state at a glance (pre-build store, paths,
//!   the profile it resolves to, warnings, the game), with the game's output under it;
//! - left: the everyday choices (console, FSR, frame generation, frame rate, overlay, CPU,
//!   memory), the test switches editor, then the rest folded away by subject;
//! - right: the system, the VICTORY_* variables (grouped, searchable) and the command.

use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, RichText, Sense, Stroke, StrokeKind, collapsing_header::CollapsingState,
};

use crate::extra::{self, Line};
use crate::hw::{self, HardwareInfo};
use crate::prebuild::{Prebuild, RunnerState, State, StoreStatus};
use crate::process::{Event, Running, Wake};
use crate::session::{self, Derived, HashCache};
use crate::settings::{
    self, Check, ConsoleChoice, FsrChoice, PlacementChoice, Tri, UserSettings, check_cache_dir, check_fidelityfx,
    check_game_exe, check_runtime_exe,
};
use crate::theme::{self, BORDER, BRAND, FAINT, GREEN, LABEL, MUTED, ORANGE, RED, SURFACE, SURFACE_HI, WHITE, YELLOW};

pub fn run(auto_prebuild: bool) -> anyhow::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("VictoryX Launcher")
            .with_icon(Arc::new(theme::window_icon(64)))
            .with_inner_size([1240.0, 820.0])
            .with_min_inner_size([980.0, 620.0]),
        ..Default::default()
    };
    eframe::run_native(
        "VictoryX Launcher",
        options,
        Box::new(move |cc| {
            theme::apply(&cc.egui_ctx);
            let ctx = cc.egui_ctx.clone();
            let wake: Wake = Arc::new(move || ctx.request_repaint());
            Ok(Box::new(LauncherApp::new(wake, auto_prebuild)))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Launch,
    Prebuild,
    Hardware,
    Contact,
}

/// The walkthrough's pages: welcome, paths, pre-build, settings, play.
const GUIDE_PAGES: usize = 5;
const GUIDE_PREBUILD: usize = 2;

struct LauncherApp {
    hw: HardwareInfo,
    user: UserSettings,
    saved: String,
    state: State,
    hashes: HashCache,
    d: Derived,
    tab: Tab,
    wake: Wake,
    prebuild: Option<Prebuild>,
    launch_after_prebuild: bool,
    auto_prebuild: bool,
    auto_checked: bool,
    game: Option<Running>,
    game_log: Vec<String>,
    game_log_file: Option<PathBuf>,
    game_exit: Option<Option<i32>>,
    /// `(loaded, compiled)` pipelines of the last game run, from its last
    /// line: many compiled in game offer the pipelines' pre-build.
    run_pipelines: Option<(u64, u64)>,
    /// "I know, launch anyway": this session only.
    override_gate: bool,
    message: Option<(String, Color32)>,
    runtimes: Vec<PathBuf>,
    known_dlls: Vec<String>,
    /// The Paste button asked the system for its text (in this pass); it arrives as an `Event::Paste`.
    paste_pending: Option<u64>,
    /// What Clear removed, for Undo (this session only).
    cleared_extra: Option<String>,
    /// The variables list's filter.
    var_filter: String,
    /// One-shot: unfold the Paths section (the paths chip was clicked).
    reveal_paths: bool,
    /// The walkthrough's page, while it is open.
    guide: Option<usize>,
}

/// The editor text kept in the settings, unless the variables were changed elsewhere
/// (by hand in launcher.toml): then the text is written fresh from them.
fn sync_extra_text(user: &mut UserSettings) {
    if extra::active(&user.extra_env_text) != user.extra_env {
        user.extra_env_text = extra::from_map(&user.extra_env);
    }
}

impl LauncherApp {
    fn new(wake: Wake, auto_prebuild: bool) -> Self {
        let hw = hw::detect();
        let mut user = UserSettings::load();
        sync_extra_text(&mut user);
        let mut state = State::load();
        let mut hashes = HashCache::default();
        let d = session::derive(&hw, &user, &mut state, &mut hashes);
        // The first start: the walkthrough from its first page.
        let guide = (!user.walkthrough_seen).then_some(0);
        LauncherApp {
            saved: toml::to_string(&user).unwrap_or_default(),
            hw,
            user,
            state,
            hashes,
            d,
            tab: Tab::Launch,
            wake,
            prebuild: None,
            launch_after_prebuild: false,
            auto_prebuild,
            auto_checked: false,
            game: None,
            game_log: Vec::new(),
            game_log_file: None,
            game_exit: None,
            run_pipelines: None,
            override_gate: false,
            message: None,
            runtimes: settings::discover_runtimes(),
            known_dlls: crate::addon::known_dlls(),
            paste_pending: None,
            cleared_extra: None,
            var_filter: String::new(),
            reveal_paths: false,
            guide,
        }
    }

    fn rederive(&mut self) {
        self.d = session::derive(&self.hw, &self.user, &mut self.state, &mut self.hashes);
    }

    fn store_status(&self) -> Option<StoreStatus> {
        self.d.key.as_ref().map(|k| self.state.status(k))
    }

    fn store_complete(&self) -> bool {
        self.store_status().is_some_and(|s| s.is_complete())
    }

    fn start_prebuild(&mut self, rebuild: bool) {
        self.start_prebuild_redoing(rebuild, None);
    }

    /// With `redo`, that step runs again although it was done.
    fn start_prebuild_redoing(&mut self, rebuild: bool, redo: Option<crate::prebuild::StepKind>) {
        let (Some(runtime), Some(key)) = (self.d.facts.paths.runtime_exe.clone(), self.d.key.clone()) else {
            self.message = Some((
                "No runtime victory.exe: pick one under Paths on the Launch page.".into(),
                RED,
            ));
            return;
        };
        if self.d.steps.is_empty() {
            self.message = Some((
                "No game exe: pick your dump under Paths on the Launch page.".into(),
                RED,
            ));
            return;
        }
        let mut pb = Prebuild::new(
            runtime,
            self.d.plan.workdir.clone(),
            self.d.plan.prebuild_env(),
            key,
            self.d.steps.clone(),
            &self.state,
            rebuild,
            self.wake.clone(),
        );
        if let Some(kind) = redo {
            pb.redo(kind);
        }
        pb.start(&mut self.state);
        self.prebuild = Some(pb);
        self.tab = Tab::Prebuild;
    }

    fn start_game(&mut self) {
        match session::start_launch(&self.d, &self.user, self.wake.clone()) {
            Ok((r, log, notes)) => {
                self.game_log.clear();
                self.game_log.extend(notes);
                self.game_log.push(format!(
                    "> {}",
                    self.d.plan.preview().lines().last().unwrap_or_default()
                ));
                if !r.discarded.is_empty() {
                    self.game_log
                        .push(format!("Discarded inherited values for {}.", r.discarded.join(", ")));
                }
                self.game_log_file = Some(log);
                self.game_exit = None;
                self.run_pipelines = None;
                self.game = Some(r);
                self.state.launches += 1;
                let _ = self.state.save();
                self.message = Some(("Game started.".into(), GREEN));
            }
            Err(e) => self.message = Some((format!("Launch failed: {e}"), RED)),
        }
    }

    fn poll(&mut self) {
        if let Some(pb) = &mut self.prebuild {
            pb.poll(&mut self.state);
            if let RunnerState::Done { complete } = pb.state
                && self.launch_after_prebuild
            {
                self.launch_after_prebuild = false;
                if complete {
                    self.rederive();
                    self.start_game();
                    self.tab = Tab::Launch;
                }
            }
        }
        if let Some(g) = &self.game {
            while let Ok(ev) = g.rx.try_recv() {
                match ev {
                    Event::Line(l) => {
                        if let Some(p) = crate::prebuild::pipelines_of_run(&l) {
                            self.run_pipelines = Some(p);
                        }
                        self.game_log.push(l);
                    }
                    Event::Exit(code) => self.game_exit = Some(code),
                }
            }
            if self.game_log.len() > 20_000 {
                self.game_log.drain(..self.game_log.len() - 20_000);
            }
        }
        if let Some(code) = self.game_exit
            && self.game.is_some()
        {
            self.game = None;
            self.message = Some(match self.compiled_in_game() {
                Some(n) => (
                    format!(
                        "Game exited with code {}. It compiled {n} shader pipelines itself: that is the stutter and \
                         the low frame rate. Run the native pre-build before the next launch.",
                        exit_text(code)
                    ),
                    ORANGE,
                ),
                None => (
                    format!("Game exited with code {}", exit_text(code)),
                    if code == Some(0) { GREEN } else { ORANGE },
                ),
            });
        }
        // Offer / auto-run the pre-build before the first launch when the runtime or driver changed.
        if !self.auto_checked {
            self.auto_checked = true;
            if !self.store_complete() && self.d.key.is_some() && !self.d.steps.is_empty() {
                if self.guide.is_none() {
                    self.guide = Some(GUIDE_PREBUILD);
                }
                if self.auto_prebuild && self.user.auto_prebuild {
                    self.message = Some((
                        "Native pre-build started: the store is not complete for this runtime + driver.".into(),
                        YELLOW,
                    ));
                    self.start_prebuild(false);
                } else {
                    self.message = Some((
                        "The native pre-build is not complete: run it before launching.".into(),
                        YELLOW,
                    ));
                }
            }
        }
    }

    /// Pipelines the last game run compiled itself, when that many that the
    /// pre-build is offered.
    fn compiled_in_game(&self) -> Option<u64> {
        self.run_pipelines
            .map(|(_, compiled)| compiled)
            .filter(|&n| n >= crate::prebuild::IN_GAME_COMPILES_OFFER)
    }

    /// The pre-build after a run that compiled many pipelines in game: all
    /// of it when the store is not complete, else its pipelines' step again
    /// (`warm --all` makes the ones the run recorded).
    fn prebuild_after_run(&mut self) {
        self.run_pipelines = None;
        if self.store_complete() {
            self.start_prebuild_redoing(false, Some(crate::prebuild::StepKind::Warm));
        } else {
            self.start_prebuild(false);
        }
    }

    fn prebuild_running(&self) -> bool {
        self.prebuild.as_ref().is_some_and(Prebuild::is_running)
    }

    /// The path checks, in the Paths section's order.
    fn path_checks(&self) -> [Check; 4] {
        let p = &self.d.facts.paths;
        [
            check_game_exe(p.game_exe.as_deref()),
            check_runtime_exe(p.runtime_exe.as_deref()),
            check_fidelityfx(p.fidelityfx_dir.as_deref()).0,
            check_cache_dir(&p.effective_cache_dir()),
        ]
    }

    /// The editor's text changed: keep the plan's variables in step with it.
    fn set_extra_text(&mut self, text: String) {
        self.user.extra_env = extra::active(&text);
        self.user.extra_env_text = text;
    }
}

fn exit_text(code: Option<i32>) -> String {
    code.map_or("?".into(), |c| format!("{c} (0x{:08X})", c as u32))
}

impl eframe::App for LauncherApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll();
        if self.prebuild_running() || self.game.is_some() {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
        }

        egui::Panel::top("top")
            .frame(
                egui::Frame::new()
                    .fill(theme::GRAPH_BG)
                    .stroke(Stroke::new(1.0, BORDER))
                    .inner_margin(egui::Margin::symmetric(14, 8)),
            )
            .show(ui, |ui| self.header(ui));

        egui::Panel::bottom("status")
            .frame(
                egui::Frame::new()
                    .fill(theme::GRAPH_BG)
                    .inner_margin(egui::Margin::symmetric(14, 4)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| match &self.message {
                    Some((m, c)) => {
                        ui.label(RichText::new(m).color(*c));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("✖").on_hover_text("Dismiss").clicked() {
                                self.message = None;
                            }
                        });
                    }
                    None => {
                        ui.label(
                            RichText::new(format!("settings: {}", settings::settings_path().display()))
                                .small()
                                .color(FAINT),
                        );
                    }
                });
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin::same(12)))
            .show(ui, |ui| match self.tab {
                Tab::Launch => self.launch_page(ui),
                Tab::Prebuild => self.prebuild_page(ui),
                Tab::Hardware => self.hardware_page(ui),
                Tab::Contact => self.contact_page(ui),
            });
        let ctx = ui.ctx().clone();
        self.guide_window(&ctx);

        // Persist and re-plan on any change.
        let now = toml::to_string(&self.user).unwrap_or_default();
        if now != self.saved {
            self.saved = now;
            if let Err(e) = self.user.save() {
                self.message = Some((format!("Saving settings failed: {e}"), RED));
            }
            self.rederive();
        }
    }
}

// ---------------------------------------------------------------------------
// Widgets.

fn check_color(c: &Check) -> Color32 {
    match c {
        Check::Ok(_) => GREEN,
        Check::Warn(_) => YELLOW,
        Check::Bad(_) => RED,
    }
}

fn guide_text(ui: &mut egui::Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).color(WHITE)).wrap());
    ui.add_space(4.0);
}

fn guide_warning(ui: &mut egui::Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(format!("⚠ {text}")).color(ORANGE)).wrap());
    ui.add_space(4.0);
}

fn check_label(ui: &mut egui::Ui, c: &Check) {
    ui.add(egui::Label::new(RichText::new(c.text()).small().color(check_color(c))).wrap());
}

/// A path row: text field, browse, auto. `None` = discovered.
fn path_row(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut Option<PathBuf>,
    discovered: Option<&PathBuf>,
    folder: bool,
    filter: Option<(&str, &[&str])>,
) {
    ui.label(RichText::new(label).color(MUTED));
    let mut text = value.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
    let hint = discovered.map_or("(not found)".to_owned(), |p| format!("auto: {}", p.display()));
    let row = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
    ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if ui
            .small_button("auto")
            .on_hover_text("Use the discovered path")
            .clicked()
        {
            *value = None;
        }
        if ui.small_button("Browse…").clicked() {
            let mut dlg = rfd::FileDialog::new();
            if let Some(start) = value.as_ref().or(discovered) {
                let dir = if folder {
                    start.clone()
                } else {
                    start.parent().map(PathBuf::from).unwrap_or_default()
                };
                if dir.is_dir() {
                    dlg = dlg.set_directory(dir);
                }
            }
            if let Some((name, ext)) = filter {
                dlg = dlg.add_filter(name, ext);
            }
            let picked = if folder { dlg.pick_folder() } else { dlg.pick_file() };
            if let Some(p) = picked {
                *value = Some(p);
            }
        }
        let w = ui.available_width();
        if ui
            .add(egui::TextEdit::singleline(&mut text).hint_text(hint).desired_width(w))
            .changed()
        {
            *value = (!text.trim().is_empty()).then(|| PathBuf::from(text.trim()));
        }
    });
}

/// A row of joined buttons, one per choice (`label`, hover `hint`); the chosen one in the brand red.
fn segmented<T: PartialEq + Copy>(
    ui: &mut egui::Ui,
    value: &mut T,
    options: &[T],
    label: impl Fn(T) -> &'static str,
    hint: impl Fn(T) -> &'static str,
) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let last = options.len().saturating_sub(1);
        for (i, v) in options.iter().copied().enumerate() {
            let sel = *value == v;
            let r = 5;
            let corners = CornerRadius {
                nw: if i == 0 { r } else { 0 },
                sw: if i == 0 { r } else { 0 },
                ne: if i == last { r } else { 0 },
                se: if i == last { r } else { 0 },
            };
            let button = egui::Button::new(RichText::new(label(v)).color(if sel { WHITE } else { MUTED }))
                .fill(if sel { BRAND } else { SURFACE_HI })
                .stroke(Stroke::new(1.0, if sel { BRAND } else { BORDER }))
                .corner_radius(corners);
            let mut resp = ui.add(button);
            if !hint(v).is_empty() {
                resp = resp.on_hover_text(hint(v));
            }
            if resp.clicked() {
                *value = v;
            }
        }
    });
}

fn tri_segmented(ui: &mut egui::Ui, value: &mut Tri) {
    segmented(ui, value, &Tri::ALL, Tri::label, |_| "");
}

fn fsr_hint(c: FsrChoice) -> &'static str {
    match c {
        FsrChoice::Auto => "The profile picks for this card and monitor.",
        FsrChoice::Native1440 => "The title's 1440p at 1440p: FSR as anti-aliasing only, no upscale.",
        _ => "",
    }
}

fn placement_hint(c: PlacementChoice) -> &'static str {
    match c {
        PlacementChoice::Auto => "The launcher decides: vcache on a part with one V-Cache CCD, else not set.",
        PlacementChoice::Runtime => "VICTORY_CPU_PLACEMENT=auto: the runtime decides.",
        PlacementChoice::Vcache => "VICTORY_CPU_PLACEMENT=vcache",
        PlacementChoice::Off => "VICTORY_CPU_PLACEMENT=off",
    }
}

/// An on/off switch with its label (both clickable).
fn switch(ui: &mut egui::Ui, on: &mut bool, label: impl Into<egui::WidgetText>) -> egui::Response {
    ui.horizontal(|ui| {
        let size = egui::vec2(34.0, 18.0);
        let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());
        let text = ui.add(egui::Label::new(label).sense(Sense::click()));
        if resp.clicked() || text.clicked() {
            *on = !*on;
            resp.mark_changed();
        }
        if ui.is_rect_visible(rect) {
            let t = ui.ctx().animate_bool_responsive(resp.id, *on);
            let enabled = ui.is_enabled();
            let radius = rect.height() / 2.0;
            let fill = if *on { BRAND } else { SURFACE_HI };
            let fill = if enabled { fill } else { fill.gamma_multiply(0.5) };
            let hovered = resp.hovered() || text.hovered();
            ui.painter().rect_filled(rect, radius, fill);
            ui.painter().rect_stroke(
                rect,
                radius,
                Stroke::new(1.0, if *on || hovered { BRAND } else { BORDER }),
                StrokeKind::Inside,
            );
            let x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), t);
            ui.painter().circle_filled(
                egui::pos2(x, rect.center().y),
                radius - 3.0,
                if enabled { WHITE } else { MUTED },
            );
        }
        resp | text
    })
    .inner
}

/// A small pill: state at a glance. Clickable when `clickable`.
fn chip(ui: &mut egui::Ui, text: &str, color: Color32, clickable: bool) -> egui::Response {
    let button = egui::Button::new(RichText::new(text).color(color).size(12.5))
        .fill(color.gamma_multiply(0.12))
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.55)))
        .corner_radius(11)
        .sense(if clickable { Sense::click() } else { Sense::hover() });
    ui.add(button)
}

/// A label column of fixed width, then the control(s).
fn setting_row(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(118.0, ui.spacing().interact_size.y), Sense::hover());
        ui.painter().text(
            rect.left_center(),
            egui::Align2::LEFT_CENTER,
            label,
            egui::FontId::proportional(13.5),
            MUTED,
        );
        add(ui);
    });
}

/// What `auto` (or the plan) came to, after a control.
fn resolved(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.add_space(6.0);
    ui.label(RichText::new(format!("→ {}", text.into())).small().color(FAINT));
}

/// A folding card: a full-width clickable header with a one-line summary, the body under it.
/// A summary starting with ✖ / ⚠ / ✔ is red / yellow / green.
fn fold(
    ui: &mut egui::Ui,
    id_salt: &str,
    title: &str,
    summary: &str,
    default_open: bool,
    force_open: bool,
    add_body: impl FnOnce(&mut egui::Ui),
) {
    let id = ui.make_persistent_id(id_salt);
    let mut state = CollapsingState::load_with_default_open(ui.ctx(), id, default_open);
    if force_open {
        state.set_open(true);
    }
    let frame = egui::Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(6)
        .inner_margin(egui::Margin::symmetric(12, 6));
    let inner = frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 24.0), Sense::click());
        if resp.clicked() {
            state.toggle(ui);
        }
        let open = state.openness(ui.ctx());
        let hot = resp.hovered();
        let painter = ui.painter().clone();
        // The arrow: right when closed, down when open.
        let c = egui::pos2(rect.left() + 5.0, rect.center().y);
        let rot = egui::emath::Rot2::from_angle(open * std::f32::consts::FRAC_PI_2);
        let pts = [egui::vec2(-3.0, -4.5), egui::vec2(4.0, 0.0), egui::vec2(-3.0, 4.5)]
            .map(|v| c + rot * v)
            .to_vec();
        painter.add(egui::Shape::convex_polygon(
            pts,
            if hot { WHITE } else { MUTED },
            Stroke::NONE,
        ));
        let title_rect = painter.text(
            egui::pos2(rect.left() + 18.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            title.to_uppercase(),
            egui::FontId::proportional(12.5),
            WHITE,
        );
        // The summary, right-aligned and clipped so that it never runs into the title.
        let room = egui::Rect::from_min_max(egui::pos2(title_rect.right() + 16.0, rect.top()), rect.max);
        if room.width() > 24.0 {
            let galley = painter.layout_no_wrap(
                summary.to_owned(),
                egui::FontId::proportional(12.0),
                summary_color(summary),
            );
            let pos = egui::pos2(
                (rect.right() - galley.size().x).max(room.left()),
                rect.center().y - galley.size().y / 2.0,
            );
            painter.with_clip_rect(room).galley(pos, galley, MUTED);
        }
        state.show_body_unindented(ui, |ui| {
            ui.add_space(4.0);
            add_body(ui);
            ui.add_space(4.0);
        });
    });
    if force_open {
        inner.response.scroll_to_me(Some(egui::Align::TOP));
    }
    ui.add_space(8.0);
}

fn summary_color(s: &str) -> Color32 {
    if s.starts_with('✖') {
        RED
    } else if s.starts_with('⚠') {
        YELLOW
    } else if s.starts_with('✔') {
        GREEN
    } else {
        MUTED
    }
}

fn log_view(ui: &mut egui::Ui, id: &str, lines: &[String], height: f32) {
    egui::Frame::new()
        .fill(theme::GRAPH_BG)
        .stroke(Stroke::new(1.0, BORDER))
        .inner_margin(egui::Margin::same(6))
        .corner_radius(4)
        .show(ui, |ui| {
            let row_h = ui.text_style_height(&egui::TextStyle::Monospace);
            egui::ScrollArea::both()
                .id_salt(id)
                .max_height(height)
                .auto_shrink([false, false])
                .stick_to_bottom(true)
                .show_rows(ui, row_h, lines.len(), |ui, range| {
                    for l in &lines[range] {
                        let low = l.to_ascii_lowercase();
                        let col = if low.contains("error") || low.contains("panicked") || low.contains("failed") {
                            RED
                        } else if low.contains(" warn") {
                            YELLOW
                        } else if l.starts_with('>') {
                            LABEL
                        } else {
                            Color32::from_rgb(200, 202, 212)
                        };
                        ui.label(RichText::new(l).monospace().color(col));
                    }
                });
        });
}

// ---------------------------------------------------------------------------
// Header.

impl LauncherApp {
    fn header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(46.0, 24.0), Sense::hover());
            theme::paint_mark(ui.painter(), rect);
            ui.add_space(4.0);
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.label(RichText::new("Victory").size(19.0).strong().color(WHITE));
            ui.label(RichText::new("X").size(19.0).strong().color(BRAND));
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.add_space(28.0);
            let store = self.store_status();
            let store_dot = match &store {
                Some(s) if s.is_complete() => GREEN,
                Some(_) if self.prebuild_running() => YELLOW,
                Some(_) => ORANGE,
                None => RED,
            };
            for (tab, label) in [
                (Tab::Launch, "Launch"),
                (Tab::Prebuild, "Native pre-build"),
                (Tab::Hardware, "Hardware"),
                (Tab::Contact, "Contact"),
            ] {
                let sel = self.tab == tab;
                let resp = ui.add(
                    egui::Button::new(RichText::new(label).size(14.0).color(if sel { WHITE } else { MUTED }))
                        .frame(false)
                        .min_size(egui::vec2(0.0, 30.0)),
                );
                if sel {
                    let r = resp.rect;
                    ui.painter().hline(
                        r.left() + 4.0..=r.right() - 4.0,
                        r.bottom() + 5.0,
                        Stroke::new(2.0, BRAND),
                    );
                }
                if tab == Tab::Prebuild {
                    // The store's state as a dot on its tab.
                    let p = egui::pos2(resp.rect.right() - 1.0, resp.rect.top() + 7.0);
                    ui.painter().circle_filled(p, 3.5, store_dot);
                }
                if resp.clicked() {
                    self.tab = tab;
                }
                ui.add_space(6.0);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(RichText::new(settings::build_text()).color(MUTED))
                    .on_hover_text("This launcher's build. Say it when you report a problem.");
                if ui
                    .button("Guide")
                    .on_hover_text("The walkthrough: paths, the native pre-build, settings, play.")
                    .clicked()
                {
                    self.guide = Some(0);
                }
                if let Some(g) = self.hw.gpu() {
                    ui.label(RichText::new(&g.name).color(FAINT));
                }
                if self.game.is_some() {
                    chip(ui, "● Game running", GREEN, false);
                }
            });
        });
    }
}

// ---------------------------------------------------------------------------
// Launch page.

impl LauncherApp {
    fn launch_page(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("launch-bar")
            .frame(egui::Frame::new().inner_margin(egui::Margin {
                left: 0,
                right: 0,
                top: 0,
                bottom: 4,
            }))
            .show(ui, |ui| self.launch_bar(ui));
        egui::Panel::right("inspector")
            .resizable(true)
            .default_size(440.0)
            .size_range(340.0..=760.0)
            .frame(egui::Frame::new().inner_margin(egui::Margin {
                left: 12,
                right: 0,
                top: 0,
                bottom: 0,
            }))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("inspector")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        self.system_fold(ui);
                        self.variables_card(ui);
                        self.command_card(ui);
                    });
            });
        egui::CentralPanel::no_frame().show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("settings")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    self.quick_card(ui);
                    self.extra_card(ui);
                    self.graphics_fold(ui);
                    self.input_fold(ui);
                    self.prebuild_fold(ui);
                    self.paths_fold(ui);
                    self.addon_fold(ui);
                    self.diagnostics_fold(ui);
                });
        });
    }

    // --- The launch bar ---------------------------------------------------

    fn launch_bar(&mut self, ui: &mut egui::Ui) {
        let blockers = session::launch_blockers(&self.d);
        let status = self.store_status();
        let complete = status.as_ref().is_some_and(StoreStatus::is_complete);
        let running = self.game.is_some();
        let can_paths = blockers.is_empty() && !running && !self.prebuild_running();
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                // The one big button.
                let (label, enabled, hint) = if running {
                    ("■  GAME RUNNING", false, "The game is running.")
                } else if complete || self.override_gate {
                    ("▶  LAUNCH", can_paths, "Start the game with the settings below.")
                } else {
                    (
                        "▶  PRE-BUILD, THEN LAUNCH",
                        can_paths && !self.d.steps.is_empty(),
                        "Launch is blocked until the pre-built store is complete for this runtime exe and GPU driver; \
                         this runs the native pre-build and starts the game when it completes.",
                    )
                };
                let button = egui::Button::new(RichText::new(label).size(17.0).strong().color(WHITE))
                    .fill(if enabled { BRAND } else { SURFACE_HI })
                    .stroke(Stroke::new(1.0, if enabled { BRAND } else { BORDER }))
                    .corner_radius(6)
                    .min_size(egui::vec2(230.0, 46.0));
                let mut resp = ui.add_enabled(enabled, button).on_hover_text(hint);
                if !blockers.is_empty() {
                    resp = resp.on_disabled_hover_text(format!("Cannot launch: {}", blockers.join("; ")));
                }
                let launch = resp.clicked();
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    ui.horizontal_wrapped(|ui| self.state_chips(ui, &status, complete));
                    ui.horizontal(|ui| {
                        if running
                            && ui.button(RichText::new("■ Stop game").color(RED)).clicked()
                            && let Some(g) = &self.game
                        {
                            g.cancel();
                        }
                        if let Some(code) = self.game_exit {
                            ui.label(
                                RichText::new(format!("last exit {}", exit_text(code)))
                                    .small()
                                    .color(if code == Some(0) { GREEN } else { ORANGE }),
                            );
                        }
                        if self.override_gate && !complete {
                            ui.label(
                                RichText::new("launching without a complete pre-build (override on)")
                                    .small()
                                    .color(ORANGE),
                            );
                        }
                    });
                });
                if launch {
                    if complete || self.override_gate {
                        self.start_game();
                    } else {
                        self.launch_after_prebuild = true;
                        self.start_prebuild(false);
                    }
                }
            });
            for b in &blockers {
                ui.label(RichText::new(format!("✖ cannot launch: {b}")).color(RED));
            }
            if let Some(n) = self.compiled_in_game()
                && !running
                && !self.prebuild_running()
            {
                let mut go = false;
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "⚠ The last run compiled {n} shader pipelines in game (the stutter and the low frame \
                             rate). The native pre-build makes them before the next launch."
                        ))
                        .color(ORANGE),
                    );
                    go = ui
                        .add_enabled(
                            can_paths && !self.d.steps.is_empty(),
                            egui::Button::new(RichText::new("Run native pre-build").strong()),
                        )
                        .on_hover_text(
                            "The whole pre-build when it is not complete for this runtime and driver; else its \
                             pipelines' step again, which makes the pipelines the run recorded.",
                        )
                        .clicked();
                    if ui.small_button("Dismiss").clicked() {
                        self.run_pipelines = None;
                    }
                });
                if go {
                    self.prebuild_after_run();
                }
            }
            if !self.d.plan.warnings.is_empty() {
                let id = ui.make_persistent_id("warnings");
                let mut st = CollapsingState::load_with_default_open(ui.ctx(), id, true);
                let n = self.d.plan.warnings.len();
                let head = format!("⚠ {n} warning{}", if n == 1 { "" } else { "s" });
                if ui
                    .add(egui::Label::new(RichText::new(head).small().color(YELLOW)).sense(Sense::click()))
                    .on_hover_text("Click to show or hide")
                    .clicked()
                {
                    st.toggle(ui);
                }
                st.show_body_unindented(ui, |ui| {
                    for w in &self.d.plan.warnings {
                        ui.add(egui::Label::new(RichText::new(format!("  {w}")).small().color(YELLOW)).wrap());
                    }
                });
            }
            if !self.game_log.is_empty() {
                ui.add_space(4.0);
                let id = ui.make_persistent_id("game-output");
                let mut st = CollapsingState::load_with_default_open(ui.ctx(), id, true);
                ui.horizontal(|ui| {
                    let arrow = if st.is_open() { "▾" } else { "▸" };
                    if ui
                        .add(
                            egui::Label::new(
                                RichText::new(format!("{arrow} Game output · {} lines", self.game_log.len()))
                                    .small()
                                    .color(MUTED),
                            )
                            .sense(Sense::click()),
                        )
                        .clicked()
                    {
                        st.toggle(ui);
                    }
                    if ui.small_button("Copy").on_hover_text("Copy the whole output").clicked() {
                        ui.ctx().copy_text(self.game_log.join("\n"));
                        self.message = Some(("Game output copied.".into(), GREEN));
                    }
                    if let Some(f) = &self.game_log_file {
                        ui.label(RichText::new(format!("log: {}", f.display())).small().color(FAINT));
                    }
                });
                st.show_body_unindented(ui, |ui| log_view(ui, "gamelog", &self.game_log, 200.0));
            }
        });
    }

    fn state_chips(&mut self, ui: &mut egui::Ui, status: &Option<StoreStatus>, complete: bool) {
        // The pre-built store.
        let (t, c) = match status {
            Some(_) if complete => ("✔ Store ready".to_owned(), GREEN),
            Some(_) if self.prebuild_running() => ("◌ Pre-building…".to_owned(), YELLOW),
            Some(_) => ("● Store incomplete".to_owned(), ORANGE),
            None => ("✖ No runtime".to_owned(), RED),
        };
        let tip = status
            .as_ref()
            .map_or("No runtime victory.exe: pick one under Paths.".into(), |s| s.text());
        if chip(ui, &t, c, true)
            .on_hover_text(format!("Native pre-build: {tip}\nClick for the pre-build page."))
            .clicked()
        {
            self.tab = Tab::Prebuild;
        }
        // Paths.
        let checks = self.path_checks();
        let bad = checks.iter().filter(|c| matches!(c, Check::Bad(_))).count();
        let warn = checks.iter().filter(|c| matches!(c, Check::Warn(_))).count();
        let (t, c) = match (bad, warn) {
            (0, 0) => ("✔ Paths".to_owned(), GREEN),
            (0, w) => (format!("⚠ Paths ({w})"), YELLOW),
            (b, _) => (format!("✖ {b} path problem{}", if b == 1 { "" } else { "s" }), RED),
        };
        let tip = checks.iter().map(Check::text).collect::<Vec<_>>().join("\n");
        if chip(ui, &t, c, true)
            .on_hover_text(format!("{tip}\nClick to open Paths."))
            .clicked()
        {
            self.reveal_paths = true;
        }
        // What the profile came to.
        let d = &self.d.plan.decisions;
        let mut profile = vec![console_name(self.d.plan.console.arg()).to_owned()];
        profile.push(d.fsr.map_or("FSR off".into(), |p| format!("FSR {}", p.name())));
        if d.frame_generation {
            profile.push("frame gen".into());
        }
        if self.user.overlay {
            profile.push("overlay".into());
        }
        chip(ui, &profile.join(" · "), LABEL, false)
            .on_hover_text("What the settings come to for this PC (auto resolved).");
    }
}

fn console_name(arg: &str) -> &str {
    match arg {
        "series-x" => "Series X",
        "series-s" => "Series S",
        other => other,
    }
}

// ---------------------------------------------------------------------------
// Launch page, left: the everyday choices, the test switches, the rest folded.

/// One action on the editor's lines, applied after the list is drawn.
enum LineEdit {
    SetOn(usize, bool),
    Remove(usize),
}

impl LauncherApp {
    fn quick_card(&mut self, ui: &mut egui::Ui) {
        let d = &self.d.plan.decisions;
        let console_res = console_name(self.d.plan.console.arg()).to_owned();
        let series_s_note = self
            .d
            .plan
            .notes
            .iter()
            .find(|n| n.starts_with("Series S (low-end)"))
            .cloned();
        let fsr_res = match (d.fsr, d.fsr_output) {
            (Some(p), Some((w, h))) => format!("FSR {} to {w}x{h}", p.name()),
            (Some(p), None) => format!("FSR {}", p.name()),
            (None, _) => "off".into(),
        };
        let fsr_on = d.fsr.is_some();
        let fg_res = d.frame_generation;
        let low_mem_res = d.low_memory;
        let mem_budget_res = d.mem_budget;
        let nvidia = crate::profile::nvidia(&self.hw);
        let dlss_res = if !self.d.facts.streamline_dll {
            "off: no Streamline folder (Paths)"
        } else if !fsr_on {
            "off: needs FSR on"
        } else {
            "takes FSR's upscalings"
        };
        let placement_res = d
            .placement
            .map_or("not set".to_owned(), |p| format!("VICTORY_CPU_PLACEMENT={p}"));
        let u = &mut self.user;
        theme::card(ui, |ui| {
            theme::heading(ui, "Play");
            setting_row(ui, "Console", |ui| {
                segmented(
                    ui,
                    &mut u.console,
                    &ConsoleChoice::ALL,
                    ConsoleChoice::label,
                    ConsoleChoice::hint,
                );
                resolved(ui, console_res);
            });
            if let Some(note) = series_s_note {
                ui.horizontal(|ui| {
                    ui.add_space(126.0);
                    ui.add(egui::Label::new(RichText::new(note).small().color(MUTED)).wrap());
                });
            }
            setting_row(ui, "FSR", |ui| {
                segmented(ui, &mut u.fsr, &FsrChoice::ALL, FsrChoice::label, fsr_hint);
            });
            setting_row(ui, "", |ui| resolved(ui, fsr_res));
            setting_row(ui, "Frame gen", |ui| {
                ui.add_enabled_ui(!u.addon_amdnr, |ui| {
                    switch(ui, &mut u.frame_generation, "FSR frame generation");
                })
                .response
                .on_disabled_hover_text(
                    "Forced off while the AMD-NR add-on is on: it brings its own frame generation, and the two would \
                     fight over the swap chain.",
                );
                if u.frame_generation && !fsr_on {
                    resolved(ui, "off: needs FSR on");
                } else {
                    resolved(ui, if fg_res { "on" } else { "off" });
                }
            });
            setting_row(ui, "Frame rate", |ui| {
                switch(ui, &mut u.frame_interval_60, "Above 30 fps (16.667 ms interval)");
            });
            setting_row(ui, "Startup", |ui| {
                switch(ui, &mut u.skip_intro, "Skip the startup videos (not cutscenes)").on_hover_text(
                    "Reaches the world about 20 s sooner. In the runs of 2026-11-29 the first minutes in the world \
                     stuttered 2-3x more with it on (the same memory work, Windows' mapping calls 3-4x slower), \
                     so it is off by default.",
                );
            });
            if nvidia {
                setting_row(ui, "NVIDIA", |ui| {
                    switch(ui, &mut u.nvidia_water_light_off, "Water light off (no dark tiles, faster)");
                });
                setting_row(ui, "", |ui| {
                    switch(ui, &mut u.nvidia_loops_wave, "Wave32 loop fix (experimental)");
                });
                setting_row(ui, "", |ui| {
                    switch(ui, &mut u.nvidia_dlss, "DLSS upscaling (experimental)").on_hover_text(
                        "DLSS Super Resolution through NVIDIA Streamline does FSR's upscalings (FSR stays on as the                          fallback). Needs the Streamline SDK's bin\x64 folder (Paths).",
                    );
                    if u.nvidia_dlss || u.nvidia_dlss_framegen {
                        resolved(ui, dlss_res);
                    }
                });
                setting_row(ui, "", |ui| {
                    switch(ui, &mut u.nvidia_dlss_framegen, "DLSS frame generation (RTX 40+, experimental)")
                        .on_hover_text("DLSS Frame Generation in place of FSR's, fed from the same upscalings.");
                });
            }
            setting_row(ui, "Overlay", |ui| {
                switch(ui, &mut u.overlay, "Performance overlay (F3 toggles in game)");
            });
            ui.add_space(2.0);
            ui.separator();
            ui.add_space(2.0);
            setting_row(ui, "CPU placement", |ui| {
                segmented(
                    ui,
                    &mut u.cpu_placement,
                    &PlacementChoice::ALL,
                    PlacementChoice::label,
                    placement_hint,
                );
            });
            setting_row(ui, "", |ui| resolved(ui, placement_res));
            setting_row(ui, "Low-memory", |ui| {
                tri_segmented(ui, &mut u.low_memory);
                resolved(
                    ui,
                    format!("{} (auto: on below 48 GB RAM)", if low_mem_res { "on" } else { "off" }),
                );
            });
            setting_row(ui, "Memory budget", |ui| {
                tri_segmented(ui, &mut u.mem_budget);
                resolved(
                    ui,
                    if mem_budget_res {
                        "VICTORY_MEM_BUDGET=auto"
                    } else {
                        "not set"
                    },
                );
            });
        });
    }

    /// The Paste button's text, taken out of this frame's events before the editor could see it.
    fn take_pasted(&mut self, ui: &egui::Ui) {
        let Some(asked) = self.paste_pending else {
            return;
        };
        let pasted = ui.ctx().input_mut(|i| {
            let mut got = None;
            i.events.retain(|e| match e {
                egui::Event::Paste(t) if got.is_none() => {
                    got = Some(t.clone());
                    false
                }
                _ => true,
            });
            got
        });
        match pasted {
            Some(t) => {
                self.paste_pending = None;
                let before = extra::parse(&self.user.extra_env_text)
                    .iter()
                    .filter(|l| !matches!(l, Line::Blank))
                    .count();
                let merged = extra::merge(&self.user.extra_env_text, &t);
                let n = extra::parse(&extra::spread_tables(&t))
                    .iter()
                    .filter(|l| !matches!(l, Line::Blank))
                    .count();
                let after = extra::parse(&merged)
                    .iter()
                    .filter(|l| !matches!(l, Line::Blank))
                    .count();
                let added = after.saturating_sub(before);
                self.set_extra_text(merged);
                self.message = Some((
                    format!(
                        "Pasted {n} line(s): {added} added, {} replaced.",
                        n.saturating_sub(added)
                    ),
                    GREEN,
                ));
            }
            // An empty clipboard never answers: stop waiting after a few frames.
            None if ui.ctx().cumulative_pass_nr() > asked + 10 => {
                self.paste_pending = None;
                self.message = Some(("The clipboard has no text to paste.".into(), YELLOW));
            }
            None => ui.ctx().request_repaint(),
        }
    }

    fn extra_card(&mut self, ui: &mut egui::Ui) {
        self.take_pasted(ui);
        let lines = extra::parse(&self.user.extra_env_text);
        let (mut on, mut off, mut bad) = (0, 0, 0);
        for l in &lines {
            match l {
                Line::Var { on: true, .. } => on += 1,
                Line::Var { on: false, .. } => off += 1,
                Line::Bad(_) => bad += 1,
                _ => {}
            }
        }
        // A later line with the same name wins: the earlier ones are shadowed.
        let last_on = |name: &str| {
            lines
                .iter()
                .rposition(|l| matches!(l, Line::Var { name: n, on: true, .. } if n == name))
        };
        let overrides = |name: &str| {
            self.d
                .plan
                .rows
                .iter()
                .any(|r| r.name == name && r.why.contains("overrides"))
        };
        let has_text = !self.user.extra_env_text.trim().is_empty();
        let can_undo = self.cleared_extra.is_some() && !has_text;
        let mut edits = Vec::new();
        let mut new_text = None;
        let (mut paste, mut copy, mut clear, mut undo) = (false, false, false, false);
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                theme::heading(ui, "Test switches");
                let mut count = format!("{on} on");
                if off > 0 {
                    count.push_str(&format!(" · {off} off"));
                }
                if bad > 0 {
                    count.push_str(&format!(" · {bad} not understood"));
                }
                ui.label(RichText::new(count).small().color(if bad > 0 { RED } else { FAINT }));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if can_undo {
                        undo = ui.button("Undo clear").clicked();
                    } else {
                        clear = ui
                            .add_enabled(has_text, egui::Button::new("Clear"))
                            .on_hover_text("Remove every line (Undo brings them back)")
                            .clicked();
                    }
                    copy = ui
                        .add_enabled(has_text, egui::Button::new("Copy"))
                        .on_hover_text("Copy every line")
                        .clicked();
                    paste = ui
                        .button(RichText::new("Paste").color(WHITE))
                        .on_hover_text(
                            "Add the clipboard's lines at the end; a variable already in the list is replaced in \
                             place. Takes NAME=value, set NAME=value, $env:NAME=\"value\" and play.ps1's \
                             @{NAME='value'}. Ctrl+V in the box works too.",
                        )
                        .clicked();
                });
            });
            ui.add(
                egui::Label::new(
                    RichText::new(
                        "Extra variables, one NAME=value per line, like play.ps1 -More: they win over everything. \
                         Start a line with # to switch it off.",
                    )
                    .small()
                    .color(MUTED),
                )
                .wrap(),
            );
            let mut text = self.user.extra_env_text.clone();
            let resp = ui.add(
                egui::TextEdit::multiline(&mut text)
                    .id_salt("extra-editor")
                    .code_editor()
                    .desired_rows(5)
                    .desired_width(f32::INFINITY)
                    .hint_text("VICTORY_PANEL=0\n# VICTORY_LOG=debug      (switched off)"),
            );
            if resp.changed() {
                // A table pasted here is spread out, and the variable of the line it landed
                // in stays, above the table's.
                new_text = Some(extra::after_edit(&self.user.extra_env_text, &text));
            }
            // Each line as the plan reads it.
            if lines.iter().any(|l| !matches!(l, Line::Blank | Line::Note)) {
                ui.add_space(4.0);
                egui::Grid::new("extra-lines")
                    .num_columns(3)
                    .spacing([10.0, 2.0])
                    .show(ui, |ui| {
                        for (i, l) in lines.iter().enumerate() {
                            match l {
                                Line::Var { name, value, on } => {
                                    let mut o = *on;
                                    let label = RichText::new(name).monospace().color(if *on { LABEL } else { FAINT });
                                    if switch(ui, &mut o, label).changed() {
                                        edits.push(LineEdit::SetOn(i, o));
                                    }
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(format!("= {value}")).monospace().color(if *on {
                                                WHITE
                                            } else {
                                                FAINT
                                            }),
                                        )
                                        .truncate(),
                                    );
                                    ui.horizontal(|ui| {
                                        let (tag, col) = match last_on(name) {
                                            _ if !on => ("off".to_owned(), FAINT),
                                            Some(j) if j != i => (format!("replaced by line {}", j + 1), FAINT),
                                            _ if overrides(name) => ("overrides the launcher".to_owned(), ORANGE),
                                            _ => ("added".to_owned(), MUTED),
                                        };
                                        ui.label(RichText::new(tag).small().color(col));
                                        if ui.small_button("✖").on_hover_text("Remove this line").clicked() {
                                            edits.push(LineEdit::Remove(i));
                                        }
                                    });
                                    ui.end_row();
                                }
                                Line::Bad(why) => {
                                    ui.label(RichText::new(format!("line {}", i + 1)).monospace().color(RED));
                                    ui.label(RichText::new(*why).small().color(RED));
                                    if ui.small_button("✖").on_hover_text("Remove this line").clicked() {
                                        edits.push(LineEdit::Remove(i));
                                    }
                                    ui.end_row();
                                }
                                Line::Blank | Line::Note => {}
                            }
                        }
                    });
            }
        });
        if let Some(t) = new_text {
            self.set_extra_text(t);
        }
        for e in edits {
            let t = match e {
                LineEdit::SetOn(i, on) => extra::set_on(&self.user.extra_env_text, i, on),
                LineEdit::Remove(i) => extra::remove(&self.user.extra_env_text, i),
            };
            self.set_extra_text(t);
        }
        if paste {
            self.paste_pending = Some(ui.ctx().cumulative_pass_nr());
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::RequestPaste);
            ui.ctx().request_repaint();
        }
        if copy {
            ui.ctx().copy_text(self.user.extra_env_text.clone());
            self.message = Some(("Test switches copied.".into(), GREEN));
        }
        if clear {
            self.cleared_extra = Some(self.user.extra_env_text.clone());
            self.set_extra_text(String::new());
        }
        if undo {
            let t = self.cleared_extra.take().unwrap_or_default();
            self.set_extra_text(t);
        }
    }

    fn graphics_fold(&mut self, ui: &mut egui::Ui) {
        let u = &mut self.user;
        let mut on = Vec::new();
        if u.smart_lighting {
            on.push("smart lighting");
        }
        if u.ray_tracing {
            on.push("ray tracing");
            if u.ray_regeneration {
                on.push("ray regeneration");
            }
        }
        if u.renderer_patches {
            on.push("renderer patches");
        }
        let summary = if on.is_empty() {
            "all off".to_owned()
        } else {
            on.join(" · ")
        };
        fold(
            ui,
            "fold-graphics",
            "Graphics & lighting",
            &summary,
            false,
            false,
            |ui| {
                switch(
                    ui,
                    &mut u.smart_lighting,
                    "Smart lighting (ambient estimate, settle, air)",
                );
                switch(
                    ui,
                    &mut u.ray_tracing,
                    RichText::new("Ray tracing (experimental, ~1/3 slower)").color(ORANGE),
                );
                if u.ray_tracing {
                    ui.horizontal(|ui| {
                        ui.add_space(24.0);
                        switch(
                        ui,
                        &mut u.ray_regeneration,
                        RichText::new("FSR Ray Regeneration (AMD's ray denoiser; needs FSR on)").color(ORANGE),
                    )
                    .on_hover_text(
                        "VICTORY_FSR_RR=1: amd_fidelityfx_denoiser_dx12.dll from the FidelityFX folder denoises the \
                         title's traced indirect light, with the FSR upscaler's motion vectors. Experimental.",
                    );
                    });
                }
                switch(
                    ui,
                    &mut u.renderer_patches,
                    RichText::new("Renderer patches VICTORY_PORT_* (experimental)").color(ORANGE),
                );
            },
        );
    }

    fn input_fold(&mut self, ui: &mut egui::Ui) {
        let u = &mut self.user;
        let summary = if u.kbm_gta {
            format!(
                "GTA keyboard + mouse · sensitivity {:.2}{}",
                u.mouse_sens,
                if u.mouse_invert_y { " · invert Y" } else { "" }
            )
        } else {
            "keyboard + mouse mapping off".to_owned()
        };
        fold(ui, "fold-input", "Input", &summary, false, false, |ui| {
            switch(
                ui,
                &mut u.kbm_gta,
                "GTA-style keyboard + mouse (F2 / ` locks mouse-look)",
            );
            if u.kbm_gta {
                ui.horizontal(|ui| {
                    ui.add_space(42.0);
                    ui.add(
                        egui::Slider::new(&mut u.mouse_sens, 0.1..=5.0)
                            .text("sensitivity")
                            .step_by(0.05),
                    );
                    ui.checkbox(&mut u.mouse_invert_y, "invert Y");
                });
            }
        });
    }

    fn prebuild_fold(&mut self, ui: &mut egui::Ui) {
        let u = &mut self.user;
        let mut parts = Vec::new();
        if self.override_gate {
            parts.push("⚠ launch anyway is on");
        }
        if u.safe_mode {
            parts.push("safe mode");
        }
        if u.prebuilt_only {
            parts.push("pre-built only");
        }
        if u.pipeline_book {
            parts.push("recording pipelines");
        }
        if u.auto_prebuild {
            parts.push("auto pre-build");
        }
        let summary = parts.join(" · ");
        let override_gate = &mut self.override_gate;
        fold(
            ui,
            "fold-prebuild",
            "Pre-build & safety",
            &summary,
            false,
            false,
            |ui| {
                switch(
                    ui,
                    &mut u.prebuilt_only,
                    "Pre-built only: nothing translated or compiled in game",
                );
                switch(ui, &mut u.pipeline_book, "Record new pipelines for the next pre-build");
                switch(
                    ui,
                    &mut u.auto_prebuild,
                    "Auto pre-build: start it by itself when the runtime or driver changed",
                );
                switch(
                    ui,
                    &mut u.safe_mode,
                    "Safe mode: without the newer, faster ways (play.ps1 -Safe)",
                );
                switch(
                    ui,
                    override_gate,
                    RichText::new(
                        "I know, launch anyway (without a complete native pre-build; may stutter or miss shaders)",
                    )
                    .color(ORANGE),
                )
                .on_hover_text("This session only.");
            },
        );
    }

    fn paths_fold(&mut self, ui: &mut egui::Ui) {
        let checks = self.path_checks();
        let bad = checks.iter().filter(|c| matches!(c, Check::Bad(_))).count();
        let warn = checks.iter().filter(|c| matches!(c, Check::Warn(_))).count();
        let summary = match (bad, warn) {
            (0, 0) => "✔ all found".to_owned(),
            (0, w) => format!("⚠ {w} to check"),
            (b, _) => format!("✖ {b} problem{}", if b == 1 { "" } else { "s" }),
        };
        let reveal = std::mem::take(&mut self.reveal_paths);
        fold(ui, "fold-paths", "Paths", &summary, bad > 0, reveal, |ui| {
            self.paths_body(ui, &checks);
        });
    }

    fn paths_body(&mut self, ui: &mut egui::Ui, checks: &[Check; 4]) {
        let p = self.d.facts.paths.clone();
        let disc_game = settings::discover_game_exe();
        path_row(
            ui,
            "Game exe (your own dump)",
            &mut self.user.game_exe,
            disc_game.as_ref(),
            false,
            Some(("Executable", &["exe"])),
        );
        check_label(ui, &checks[0]);
        ui.add_space(4.0);

        let disc_rt = self.runtimes.first().cloned();
        path_row(
            ui,
            "Runtime victory.exe",
            &mut self.user.runtime_exe,
            disc_rt.as_ref(),
            false,
            Some(("victory.exe", &["exe"])),
        );
        ui.horizontal(|ui| {
            check_label(ui, &checks[1]);
            if self.runtimes.len() > 1 {
                egui::ComboBox::from_id_salt("rt-list")
                    .width(90.0)
                    .selected_text("found…")
                    .show_ui(ui, |ui| {
                        for r in self.runtimes.clone() {
                            if ui
                                .selectable_label(p.runtime_exe.as_ref() == Some(&r), r.display().to_string())
                                .clicked()
                            {
                                self.user.runtime_exe = Some(r);
                            }
                        }
                    });
            }
        });
        if let Some(h) = &self.d.runtime_hash {
            ui.label(
                RichText::new(format!("blake3 {}", &h[..16]))
                    .small()
                    .monospace()
                    .color(FAINT),
            );
        }
        ui.add_space(4.0);

        let disc_ffx = settings::discover_fidelityfx();
        path_row(
            ui,
            "FidelityFX DLL folder",
            &mut self.user.fidelityfx_dir,
            disc_ffx.as_ref(),
            true,
            None,
        );
        check_label(ui, &checks[2]);
        ui.add_space(4.0);

        if crate::profile::nvidia(&self.hw) {
            let env_sl = std::env::var_os("VICTORY_STREAMLINE_DIR").map(PathBuf::from);
            path_row(ui, "Streamline folder (DLSS)", &mut self.user.streamline_dir, env_sl.as_ref(), true, None);
            let (sl_check, sl_found) = settings::check_streamline(self.user.streamline_folder().as_deref());
            check_label(ui, &sl_check);
            let get = ui
                .small_button(if sl_found { "Get a newer Streamline…" } else { "Get Streamline…" })
                .on_hover_text(format!(
                    "Opens NVIDIA's Streamline releases ({}) in your browser. Download the latest release zip there \
                     (you accept NVIDIA's licence), unzip it, and pick its bin\\x64 folder above. VictoryX ships \
                     nothing of NVIDIA's.",
                    settings::STREAMLINE_RELEASES_URL
                ));
            if get.clicked() {
                self.message = Some(match settings::open_in_browser(settings::STREAMLINE_RELEASES_URL) {
                    Ok(()) => (
                        "NVIDIA's Streamline releases opened in your browser: download the zip, unzip it, then pick \
                         its bin\\x64 folder as the Streamline folder."
                            .into(),
                        GREEN,
                    ),
                    Err(e) => (
                        format!(
                            "Could not open the browser ({e}): open {} yourself.",
                            settings::STREAMLINE_RELEASES_URL
                        ),
                        ORANGE,
                    ),
                });
            }
            ui.add_space(4.0);
        }

        let default_cache = settings::default_cache_dir();
        path_row(
            ui,
            "Cache folder",
            &mut self.user.cache_dir,
            Some(&default_cache),
            true,
            None,
        );
        check_label(ui, &checks[3]);
    }

    fn addon_fold(&mut self, ui: &mut egui::Ui) {
        let summary = if self.user.addon_amdnr {
            "⚠ AMD-NR on: FSR frame generation forced off".to_owned()
        } else {
            "off".to_owned()
        };
        fold(
            ui,
            "fold-addon",
            "Add-on (external, injected)",
            &summary,
            false,
            false,
            |ui| {
                self.addon_body(ui);
            },
        );
    }

    fn addon_body(&mut self, ui: &mut egui::Ui) {
        use crate::addon;
        ui.add(
            egui::Label::new(
                RichText::new(
                    "Not native and experimental: injected into a separate copy of victory.exe as a proxy DLL. It may \
                     not work under VIctory. Download and extract it yourself; the launcher never downloads it.",
                )
                .small()
                .color(ORANGE),
            )
            .wrap(),
        );
        let u = &mut self.user;
        switch(ui, &mut u.addon_amdnr, addon::ADDON_NAME);
        if !u.addon_amdnr && u.addon_amdnr_dir.is_none() {
            return;
        }
        path_row(
            ui,
            "AMD-NR folder (extracted by you)",
            &mut u.addon_amdnr_dir,
            None,
            true,
            None,
        );
        let check = addon::check_folder(u.addon_amdnr_dir.as_deref());
        check_label(
            ui,
            &if check.ok() {
                Check::Ok(check.text())
            } else if u.addon_amdnr {
                Check::Bad(check.text())
            } else {
                Check::Warn(check.text())
            },
        );
        if !check.files.is_empty() {
            egui::CollapsingHeader::new(RichText::new(format!("{} files found", check.files.len())).small())
                .id_salt("addon-files")
                .show(ui, |ui| {
                    for f in check.files.iter().take(200) {
                        ui.label(RichText::new(f).small().monospace().color(MUTED));
                    }
                });
        }
        let offered = addon::available_proxies(&self.known_dlls);
        ui.horizontal(|ui| {
            ui.label("Load OptiScaler.dll as");
            egui::ComboBox::from_id_salt("proxy")
                .width(110.0)
                .selected_text(u.addon_proxy.clone())
                .show_ui(ui, |ui| {
                    for p in &offered {
                        ui.selectable_value(&mut u.addon_proxy, (*p).to_owned(), *p);
                    }
                });
        });
        let blocked: Vec<&str> = addon::PROXY_NAMES
            .iter()
            .copied()
            .filter(|p| !offered.contains(p))
            .collect();
        if !blocked.is_empty() {
            ui.label(
                RichText::new(format!(
                    "not offered (KnownDLLs, would load from System32): {}",
                    blocked.join(", ")
                ))
                .small()
                .color(MUTED),
            );
        }
        if !offered.iter().any(|p| p.eq_ignore_ascii_case(&u.addon_proxy)) {
            ui.label(RichText::new(format!("{} cannot be used here: pick another", u.addon_proxy)).color(RED));
        }
        if u.addon_amdnr {
            ui.add(
                egui::Label::new(
                    RichText::new(
                        "FSR frame generation is forced off while this is on (AMD-NR brings its own; the two would \
                         fight over the swap chain). Native FSR upscaling stays as set.",
                    )
                    .small()
                    .color(YELLOW),
                )
                .wrap(),
            );
        }
        let run = addon::run_dir();
        ui.label(
            RichText::new(format!("run folder: {}", run.display()))
                .small()
                .monospace()
                .color(FAINT),
        );
        let can_clean = self.game.is_none() && run.exists();
        if ui
            .add_enabled(can_clean, egui::Button::new("Clean add-on folder"))
            .clicked()
        {
            self.message = Some(match addon::clean(&run) {
                Ok(()) => ("Add-on run folder removed.".into(), GREEN),
                Err(e) => (format!("Cleaning failed: {e}"), RED),
            });
        }
    }

    fn diagnostics_fold(&mut self, ui: &mut egui::Ui) {
        let u = &mut self.user;
        let summary = format!(
            "adapter {} · log {}",
            u.adapter_override.as_deref().unwrap_or("auto"),
            u.log_level.as_deref().unwrap_or("default")
        );
        let hint = self.d.plan.decisions.adapter.clone().unwrap_or_default();
        fold(ui, "fold-diag", "Diagnostics", &summary, false, false, |ui| {
            egui::Grid::new("adv-grid")
                .num_columns(2)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    ui.label(RichText::new("Adapter override").color(MUTED));
                    let mut a = u.adapter_override.clone().unwrap_or_default();
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut a)
                                .hint_text(format!("auto: {hint}"))
                                .desired_width(200.0),
                        )
                        .changed()
                    {
                        u.adapter_override = (!a.trim().is_empty()).then(|| a.trim().to_owned());
                    }
                    ui.end_row();
                    ui.label(RichText::new("VICTORY_LOG").monospace().color(MUTED));
                    let mut l = u.log_level.clone().unwrap_or_default();
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut l)
                                .hint_text("runtime default (info)")
                                .desired_width(200.0),
                        )
                        .changed()
                    {
                        u.log_level = (!l.trim().is_empty()).then(|| l.trim().to_owned());
                    }
                    ui.end_row();
                });
        });
    }
}

// ---------------------------------------------------------------------------
// Launch page, right: the system, the variables, the command.

impl LauncherApp {
    fn system_fold(&mut self, ui: &mut egui::Ui) {
        let d = &self.d.plan.decisions;
        let mut summary = Vec::new();
        if let Some(g) = self.hw.gpu() {
            summary.push(g.name.clone());
        }
        summary.push(hw::gib(self.hw.memory.total_bytes));
        summary.push(format!("tier {}", d.gpu_tier.label()));
        let summary = summary.join(" · ");
        let hw_ = &self.hw;
        let plan = &self.d.plan;
        fold(ui, "fold-system", "System", &summary, false, false, |ui| {
            egui::Grid::new("sum")
                .num_columns(2)
                .spacing([10.0, 3.0])
                .show(ui, |ui| {
                    let row = |ui: &mut egui::Ui, k: &str, v: String| {
                        ui.label(RichText::new(k).color(MUTED));
                        ui.add(egui::Label::new(RichText::new(v).color(WHITE)).wrap());
                        ui.end_row();
                    };
                    if let Some(g) = hw_.gpu() {
                        row(
                            ui,
                            "GPU",
                            format!(
                                "{} ({}, {}) tier {}",
                                g.name,
                                g.family.label(),
                                hw::gib(g.dedicated_vram),
                                d.gpu_tier.label()
                            ),
                        );
                        row(ui, "FSR", g.family.fsr_label().to_owned());
                        row(ui, "Driver", g.driver_version.clone().unwrap_or_default());
                    } else {
                        row(ui, "GPU", "none detected".into());
                    }
                    let c = &hw_.cpu;
                    row(
                        ui,
                        "CPU",
                        format!("{} ({}C/{}T)", c.name, c.physical_cores, c.logical_processors),
                    );
                    row(
                        ui,
                        "V-Cache",
                        c.vcache().map_or("none".into(), |v| {
                            format!("{} MB on LP {}", v.size_bytes >> 20, hw::ranges(&v.logical))
                        }),
                    );
                    row(
                        ui,
                        "RAM",
                        format!(
                            "{} ({})",
                            hw::gib(hw_.memory.total_bytes),
                            if d.low_ram { "low-memory tier" } else { "normal tier" }
                        ),
                    );
                    if let Some(m) = hw_.monitor {
                        row(ui, "Monitor", format!("{}x{} @ {} Hz", m.width, m.height, m.refresh_hz));
                    }
                    row(ui, "Console", plan.console.arg().to_owned());
                    row(
                        ui,
                        "Upscaler",
                        d.fsr.map_or("off".into(), |p| format!("FSR {}", p.name())),
                    );
                });
            if !plan.notes.is_empty() {
                ui.add_space(4.0);
                for n in &plan.notes {
                    ui.add(egui::Label::new(RichText::new(n).small().color(MUTED)).wrap());
                }
            }
        });
    }

    fn variables_card(&mut self, ui: &mut egui::Ui) {
        // Groups in the order the plan lists them.
        let mut groups: Vec<(&str, Vec<&crate::profile::PlanRow>)> = Vec::new();
        for r in &self.d.plan.rows {
            match groups.iter_mut().find(|(g, _)| *g == r.group) {
                Some((_, rows)) => rows.push(r),
                None => groups.push((r.group, vec![r])),
            }
        }
        let total = self.d.plan.rows.len();
        let mut set_all: Option<bool> = None;
        let mut copy = false;
        let var_filter = &mut self.var_filter;
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                theme::heading(ui, "Variables");
                ui.label(RichText::new(format!("{total} set")).small().color(FAINT));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    copy = ui
                        .button("Copy all")
                        .on_hover_text("Every NAME=value line and the command")
                        .clicked();
                });
            });
            ui.horizontal(|ui| {
                let w = (ui.available_width() - 150.0).max(120.0);
                ui.add(
                    egui::TextEdit::singleline(var_filter)
                        .hint_text("Filter: name, value, group or why")
                        .desired_width(w),
                );
                if !var_filter.is_empty() && ui.small_button("✖").on_hover_text("Clear the filter").clicked() {
                    var_filter.clear();
                }
                if ui.small_button("Expand").on_hover_text("Open every group").clicked() {
                    set_all = Some(true);
                }
                if ui.small_button("Collapse").on_hover_text("Close every group").clicked() {
                    set_all = Some(false);
                }
            });
            ui.add(
                egui::Label::new(
                    RichText::new(format!(
                        "Inherited VICTORY_* are cleared except {}. Hover a row for why. Yellow: set by your test \
                         switches; orange: a switch being added on another branch.",
                        crate::profile::KEPT_PATH_VARS.join(", ")
                    ))
                    .small()
                    .color(FAINT),
                )
                .wrap(),
            );
            ui.add_space(4.0);
            let filter = var_filter.trim().to_lowercase();
            let mut any = false;
            for (g, rows) in &groups {
                let shown: Vec<&crate::profile::PlanRow> = rows
                    .iter()
                    .copied()
                    .filter(|r| {
                        filter.is_empty()
                            || [r.name.as_str(), r.value.as_str(), r.group, r.why.as_str()]
                                .iter()
                                .any(|s| s.to_lowercase().contains(&filter))
                    })
                    .collect();
                if shown.is_empty() {
                    continue;
                }
                any = true;
                let id = ui.make_persistent_id(("vars", *g));
                let mut st = CollapsingState::load_with_default_open(ui.ctx(), id, *g == "extra");
                if let Some(open) = set_all {
                    st.set_open(open);
                }
                let open = !filter.is_empty() || st.is_open();
                let pending = rows.iter().any(|r| r.pending);
                let title = if *g == "extra" { "extra (your test switches)" } else { g };
                let head = ui
                    .horizontal(|ui| {
                        let arrow = if open { "▾" } else { "▸" };
                        let r = ui.add(
                            egui::Label::new(RichText::new(format!("{arrow} {title}")).color(WHITE))
                                .sense(Sense::click()),
                        );
                        let count = if filter.is_empty() {
                            rows.len().to_string()
                        } else {
                            format!("{} of {}", shown.len(), rows.len())
                        };
                        ui.label(RichText::new(count).small().color(FAINT));
                        if pending {
                            ui.label(RichText::new("●").small().color(ORANGE))
                                .on_hover_text("Holds a switch being added on another branch");
                        }
                        r
                    })
                    .inner;
                if head.clicked() && filter.is_empty() {
                    st.toggle(ui);
                }
                st.store(ui.ctx());
                if open {
                    egui::Frame::new()
                        .fill(theme::GRAPH_BG)
                        .corner_radius(4)
                        .inner_margin(egui::Margin::symmetric(8, 4))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            egui::Grid::new(("env", *g))
                                .num_columns(2)
                                .spacing([10.0, 1.0])
                                .show(ui, |ui| {
                                    for r in &shown {
                                        let mine = r.why.starts_with("your extra variable");
                                        let mut why = format!("[{}] {}", r.group, r.why);
                                        if r.pending {
                                            why.push_str(" (pending: being added to the runtime on another branch)");
                                        }
                                        let name_col = if r.pending { ORANGE } else { LABEL };
                                        ui.label(RichText::new(&r.name).monospace().color(name_col))
                                            .on_hover_text(&why);
                                        ui.add(
                                            egui::Label::new(RichText::new(&r.value).monospace().color(if mine {
                                                YELLOW
                                            } else {
                                                WHITE
                                            }))
                                            .truncate(),
                                        )
                                        .on_hover_text(why);
                                        ui.end_row();
                                    }
                                });
                        });
                    ui.add_space(2.0);
                }
            }
            if !any {
                ui.label(RichText::new("Nothing matches the filter.").color(MUTED));
            }
        });
        if copy {
            ui.ctx().copy_text(self.d.plan.preview());
            self.message = Some(("Variables and command copied.".into(), GREEN));
        }
    }

    fn command_card(&mut self, ui: &mut egui::Ui) {
        let line = self.d.plan.preview().lines().last().unwrap_or_default().to_owned();
        let mut copy = false;
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                theme::heading(ui, "Command");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    copy = ui.button("Copy").clicked();
                });
            });
            ui.add(egui::Label::new(RichText::new(&line).monospace().color(GREEN)).wrap());
            if let Some(w) = &self.d.plan.workdir {
                ui.add(
                    egui::Label::new(
                        RichText::new(format!("in {}", w.display()))
                            .small()
                            .monospace()
                            .color(FAINT),
                    )
                    .wrap(),
                );
            }
        });
        if copy {
            ui.ctx().copy_text(line);
            self.message = Some(("Command copied.".into(), GREEN));
        }
    }
}

// ---------------------------------------------------------------------------
// The other pages.

impl LauncherApp {
    fn prebuild_page(&mut self, ui: &mut egui::Ui) {
        let status = self.store_status();
        let running = self.prebuild_running();
        let can = !running && self.game.is_none() && !self.d.steps.is_empty();
        let (mut start, mut rebuild, mut cancel) = (false, false, false);
        theme::card(ui, |ui| {
            theme::heading(ui, "Native pre-build");
            ui.add(
                egui::Label::new(
                    RichText::new(
                        "Every shader is translated and every known pipeline compiled before the game starts, so that \
                         nothing is translated or compiled while it runs. Needed once per runtime build and GPU driver; \
                         it can be stopped and goes on later.",
                    )
                    .color(MUTED),
                )
                .wrap(),
            );
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Store").color(MUTED));
                match &status {
                    Some(s) => {
                        let c = if s.is_complete() { GREEN } else { ORANGE };
                        chip(ui, &s.text(), c, false);
                    }
                    None => {
                        chip(ui, "no runtime exe", RED, false);
                    }
                }
            });
            if let (Some(k), Some(c)) = (&self.d.key, &self.d.caps) {
                ui.label(
                    RichText::new(format!(
                        "runtime {}  driver {}  {}  cache {}",
                        &k.runtime_hash[..16],
                        k.driver_version,
                        k.adapter,
                        k.cache_dir
                    ))
                    .small()
                    .monospace()
                    .color(FAINT),
                );
                ui.label(
                    RichText::new(format!(
                        "runtime has: verify-store {}, warm --all {}",
                        if c.verify_store {
                            "yes"
                        } else {
                            "no (older build: coverage from step results)"
                        },
                        if c.warm_all { "yes" } else { "no (--used instead)" }
                    ))
                    .small()
                    .color(FAINT),
                );
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                start = ui
                    .add_enabled(
                        can,
                        egui::Button::new(RichText::new("▶  START / RESUME").strong().color(WHITE))
                            .fill(if can { BRAND } else { SURFACE_HI })
                            .min_size(egui::vec2(170.0, 32.0)),
                    )
                    .clicked();
                rebuild = ui
                    .add_enabled(can, egui::Button::new("Rebuild all").min_size(egui::vec2(0.0, 32.0)))
                    .clicked();
                cancel = ui
                    .add_enabled(
                        running,
                        egui::Button::new(RichText::new("Cancel").color(RED)).min_size(egui::vec2(0.0, 32.0)),
                    )
                    .clicked();
                if self.launch_after_prebuild {
                    ui.label(RichText::new("the game starts when it completes").color(YELLOW));
                }
            });
        });
        if start {
            self.start_prebuild(false);
        }
        if rebuild {
            self.start_prebuild(true);
        }
        if cancel && let Some(pb) = &mut self.prebuild {
            pb.cancel();
            self.launch_after_prebuild = false;
        }

        match &self.prebuild {
            Some(pb) => {
                ui.add(
                    egui::ProgressBar::new(pb.overall())
                        .text(RichText::new(format!("overall {:.0}%", pb.overall() * 100.0)).monospace())
                        .fill(theme::BAR_FILL_HI),
                );
                for (i, (s, p)) in pb.steps.iter().zip(&pb.progress).enumerate() {
                    ui.add_space(3.0);
                    let active = pb.state == RunnerState::Running(i);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("{}. {}", i + 1, s.kind.label()))
                                .monospace()
                                .color(if active { WHITE } else { MUTED }),
                        );
                        ui.label(
                            RichText::new(format!("victory {}", s.args.join(" ")))
                                .small()
                                .monospace()
                                .color(FAINT),
                        );
                    });
                    let frac = p.fraction(s.kind, pb.shader_total());
                    let counter = match (s.kind, p.total) {
                        (crate::prebuild::StepKind::Shaders, None) => format!("{} / ~{}", p.count, pb.shader_total()),
                        (_, Some(t)) => format!("{} / {}", p.count, t),
                        (_, None) => String::new(),
                    };
                    let text = if p.finished {
                        format!("done  {counter}")
                    } else if active {
                        counter
                    } else {
                        "waiting".into()
                    };
                    ui.add(
                        egui::ProgressBar::new(frac.unwrap_or(0.0))
                            .text(RichText::new(text).monospace())
                            .fill(if p.finished {
                                Color32::from_rgb(70, 140, 40)
                            } else {
                                theme::BAR_FILL_LO
                            })
                            .animate(active && frac.is_none()),
                    );
                    if !p.status.is_empty() {
                        ui.label(RichText::new(&p.status).small().monospace().color(MUTED));
                    }
                    if s.kind == crate::prebuild::StepKind::Verify && p.finished {
                        ui.label(
                            RichText::new(format!("coverage: {}", p.coverage.text()))
                                .monospace()
                                .color(GREEN),
                        );
                    }
                }
                ui.add_space(4.0);
                let (t, c) = match &pb.state {
                    RunnerState::Idle => ("idle".to_owned(), MUTED),
                    RunnerState::Running(i) => (format!("running step {}", i + 1), YELLOW),
                    RunnerState::Done { complete: true } => ("complete: launch is unblocked".to_owned(), GREEN),
                    RunnerState::Done { complete: false } => {
                        ("finished, but verify-store reports gaps".to_owned(), ORANGE)
                    }
                    RunnerState::Failed(e) => (format!("failed: {e}"), RED),
                    RunnerState::Cancelled => ("cancelled: Start / Resume goes on from here".to_owned(), ORANGE),
                };
                ui.label(RichText::new(t).monospace().color(c));
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("log: {}", pb.log_file.display()))
                            .small()
                            .color(FAINT),
                    );
                    if ui.small_button("Copy log").clicked() {
                        ui.ctx().copy_text(pb.lines.join("\n"));
                    }
                });
                let h = ui.available_height() - 8.0;
                log_view(ui, "pblog", &pb.lines, h.max(120.0));
            }
            None => {
                theme::card(ui, |ui| {
                    theme::heading(ui, "Steps");
                    for s in &self.d.steps {
                        ui.label(
                            RichText::new(format!("> victory {}", s.args.join(" ")))
                                .monospace()
                                .color(LABEL),
                        );
                    }
                    if let Some(k) = &self.d.key
                        && let Some(rec) = self.state.record(k)
                    {
                        ui.add_space(4.0);
                        for (kind, r) in &rec.steps {
                            ui.label(
                                RichText::new(format!(
                                    "{:?}: {} (exit {:?}, {} done{}, {} failed)",
                                    kind,
                                    if r.done { "done" } else { "not done" },
                                    r.exit_code,
                                    r.count,
                                    r.total.map(|t| format!(" of {t}")).unwrap_or_default(),
                                    r.failed
                                ))
                                .small()
                                .monospace()
                                .color(MUTED),
                            );
                        }
                        if let Some(c) = &rec.coverage {
                            ui.label(
                                RichText::new(format!("coverage: {}", c.text()))
                                    .monospace()
                                    .color(GREEN),
                            );
                        }
                    }
                });
            }
        }
    }

    fn contact_page(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("contact")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                theme::card(ui, |ui| {
                    theme::heading(ui, "Contact");
                    ui.label(
                        RichText::new("Updates, new builds and help are on Telegram.")
                            .color(MUTED),
                    );
                    ui.add_space(6.0);
                    egui::Grid::new("contact-links")
                        .num_columns(3)
                        .spacing([12.0, 8.0])
                        .show(ui, |ui| {
                            for (what, url) in [
                                ("Updates channel", settings::TELEGRAM_CHANNEL),
                            ] {
                                ui.label(RichText::new(what).color(LABEL));
                                ui.label(RichText::new(url).monospace().color(WHITE));
                                ui.horizontal(|ui| {
                                    if ui.button("Open").clicked() {
                                        self.open_link(url);
                                    }
                                    if ui.button("Copy").clicked() {
                                        ui.ctx().copy_text(url.to_owned());
                                        self.message = Some((format!("Copied {url}"), GREEN));
                                    }
                                });
                                ui.end_row();
                            }
                        });
                });
                ui.add_space(8.0);
                theme::card(ui, |ui| {
                    theme::heading(ui, "Reporting a problem");
                    ui.label(
                        RichText::new(format!(
                            "Say which build you run ({}) and send the newest log of the run (run-….log) from \
                             the logs folder, with a screenshot if something looks wrong.",
                            settings::build_text()
                        ))
                        .color(MUTED),
                    );
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        let logs = crate::prebuild::logs_dir();
                        ui.label(RichText::new(logs.display().to_string()).monospace().color(FAINT));
                        if ui.button("Open logs folder").clicked()
                            && let Err(e) = std::process::Command::new("explorer.exe").arg(&logs).spawn()
                        {
                            self.message = Some((format!("Could not open {}: {e}", logs.display()), ORANGE));
                        }
                    });
                    ui.add_space(4.0);
                    if ui.button("Show the walkthrough again").clicked() {
                        self.guide = Some(0);
                    }
                });
            });
    }

    fn open_link(&mut self, url: &str) {
        if let Err(e) = settings::open_in_browser(url) {
            self.message = Some((format!("Could not open the browser ({e}): open {url} yourself."), ORANGE));
        }
    }

    // --- The walkthrough ---------------------------------------------------

    fn guide_window(&mut self, ctx: &egui::Context) {
        let Some(page) = self.guide else {
            return;
        };
        let page = page.min(GUIDE_PAGES - 1);
        let mut close = false;
        let mut go = None;
        egui::Window::new(
            RichText::new(format!("Getting started · {} of {GUIDE_PAGES}", page + 1))
                .strong()
                .color(WHITE),
        )
        .id(egui::Id::unique("walkthrough"))
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .default_width(540.0)
        .show(ctx, |ui| {
            ui.set_width(540.0);
            match page {
                0 => self.guide_welcome(ui),
                1 => self.guide_paths(ui),
                GUIDE_PREBUILD => self.guide_prebuild(ui),
                3 => self.guide_settings(ui),
                _ => self.guide_play(ui),
            }
            ui.add_space(10.0);
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("Close").on_hover_text("Open it again with Guide, top right.").clicked() {
                    close = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let last = page + 1 == GUIDE_PAGES;
                    let label = if last { "Done" } else { "Next ▶" };
                    if ui
                        .add(egui::Button::new(RichText::new(label).strong().color(WHITE)).fill(BRAND))
                        .clicked()
                    {
                        if last {
                            close = true;
                        } else {
                            go = Some(page + 1);
                        }
                    }
                    if page > 0 && ui.button("◀ Back").clicked() {
                        go = Some(page - 1);
                    }
                });
            });
        });
        if close {
            self.guide = None;
            self.user.walkthrough_seen = true;
        } else if let Some(p) = go {
            self.guide = Some(p);
        }
    }

    fn guide_welcome(&mut self, ui: &mut egui::Ui) {
        theme::heading(ui, "Welcome to VictoryX");
        guide_text(
            ui,
            "VictoryX runs your Xbox Series dump of the game on this PC. Before the first launch it needs one \
             thing done: the native pre-build, which translates the game's shaders and compiles them for your \
             graphics card and driver.",
        );
        guide_text(
            ui,
            "Four short steps: your paths, the pre-build, the settings, and playing.",
        );
        guide_warning(
            ui,
            "Launched without the pre-build, the game compiles thousands of shaders while you play: a few frames \
             a second and long stutters for the first runs. That is not the build being bad: run the pre-build.",
        );
    }

    fn guide_paths(&mut self, ui: &mut egui::Ui) {
        theme::heading(ui, "1 · Your paths");
        guide_text(
            ui,
            "VictoryX needs your dump's game_scarlett_master.exe and the runtime (victory.exe, next to this \
             launcher). Most are found by themselves; a red line below needs you to pick it.",
        );
        ui.add_space(4.0);
        for (what, c) in ["Game", "Runtime", "FidelityFX (FSR)", "Cache"].into_iter().zip(self.path_checks()) {
            ui.horizontal(|ui| {
                ui.label(RichText::new(what).color(LABEL));
                check_label(ui, &c);
            });
        }
        ui.add_space(4.0);
        if ui.button("Open Paths").clicked() {
            self.tab = Tab::Launch;
            self.reveal_paths = true;
        }
    }

    fn guide_prebuild(&mut self, ui: &mut egui::Ui) {
        theme::heading(ui, "2 · The native pre-build");
        guide_text(
            ui,
            "It translates every shader of the game (about 26,000) and compiles each pipeline with your graphics \
             driver, once, into the cache folder. It takes a while, longer on CPUs with fewer cores: leave it \
             running, the progress is on the Native pre-build page.",
        );
        guide_text(
            ui,
            "Needed again after every new VictoryX build and every graphics driver update: the launcher notices \
             and asks. After a run that had to compile many shaders itself, it offers it too.",
        );
        ui.add_space(4.0);
        let status = self.store_status();
        match &status {
            Some(s) if s.is_complete() => {
                ui.label(RichText::new("✔ Done for this build and driver: nothing to do.").color(GREEN));
            }
            Some(_) if self.prebuild_running() => {
                if let Some(pb) = &self.prebuild {
                    ui.add(egui::ProgressBar::new(pb.overall()).show_percentage().fill(BRAND));
                }
                ui.label(RichText::new("Running: you can close this guide meanwhile.").color(YELLOW));
            }
            Some(s) => {
                ui.label(RichText::new(format!("● {}", s.text())).color(ORANGE));
                ui.add_space(4.0);
                if ui
                    .add_enabled(
                        !self.d.steps.is_empty() && self.game.is_none(),
                        egui::Button::new(RichText::new("Start the native pre-build").strong().color(WHITE))
                            .fill(BRAND),
                    )
                    .on_disabled_hover_text("Pick your game exe first (step 1), and close the game.")
                    .clicked()
                {
                    self.start_prebuild(false);
                }
            }
            None => {
                ui.label(RichText::new("✖ No runtime (victory.exe): pick it in step 1.").color(RED));
            }
        }
    }

    fn guide_settings(&mut self, ui: &mut egui::Ui) {
        theme::heading(ui, "3 · Settings");
        guide_text(
            ui,
            "What runs best on most PCs. Change them any time on the Launch page.",
        );
        ui.add_space(4.0);
        let u = &self.user;
        let rows = [
            ("FSR: quality", u.fsr == FsrChoice::Quality, "the sharpest picture; the card has the room"),
            ("FSR frame generation: on", u.frame_generation, "twice the frames shown"),
            ("Above 30 fps: on", u.frame_interval_60, "else the game stays at 30"),
            ("Skip intro: off", !u.skip_intro, "on made stutter 2-3x worse in testing"),
        ];
        for (what, ok, why) in rows {
            ui.horizontal(|ui| {
                ui.label(RichText::new(if ok { "✔" } else { "○" }).color(if ok { GREEN } else { ORANGE }));
                ui.label(RichText::new(what).color(WHITE));
                ui.label(RichText::new(why).small().color(FAINT));
            });
        }
        ui.add_space(4.0);
        if ui.button("Use these settings").clicked() {
            let u = &mut self.user;
            u.fsr = FsrChoice::Quality;
            u.frame_generation = true;
            u.frame_interval_60 = true;
            u.skip_intro = false;
        }
    }

    fn guide_play(&mut self, ui: &mut egui::Ui) {
        theme::heading(ui, "4 · Play");
        guide_text(
            ui,
            "Press LAUNCH on the Launch page. The first load into the world takes longer than later ones.",
        );
        guide_text(
            ui,
            "Something wrong? Each run's log is in the logs folder: send the newest with your build number \
             (top right). Updates, new builds and help: the Contact tab.",
        );
        ui.add_space(4.0);
        if ui.button("Open Contact").clicked() {
            self.tab = Tab::Contact;
        }
    }

    fn hardware_page(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("hardware")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let mut again = false;
                theme::card(ui, |ui| {
                    ui.horizontal(|ui| {
                        theme::heading(ui, "Hardware");
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            again = ui.button("Detect again").clicked();
                        });
                    });
                    egui::Grid::new("hw")
                        .num_columns(2)
                        .spacing([12.0, 3.0])
                        .striped(true)
                        .show(ui, |ui| {
                            for (k, v) in hw::summary(&self.hw) {
                                ui.label(RichText::new(k).monospace().color(LABEL));
                                ui.label(RichText::new(v).monospace().color(WHITE));
                                ui.end_row();
                            }
                        });
                });
                if again {
                    self.hw = hw::detect();
                    self.rederive();
                }
                theme::card(ui, |ui| {
                    theme::heading(ui, "Profile decisions");
                    for n in &self.d.plan.notes {
                        ui.add(egui::Label::new(RichText::new(n).color(WHITE)).wrap());
                    }
                    for w in &self.d.plan.warnings {
                        ui.add(egui::Label::new(RichText::new(format!("⚠ {w}")).color(YELLOW)).wrap());
                    }
                });
            });
    }
}
