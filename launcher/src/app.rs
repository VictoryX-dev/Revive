//! The launcher window (eframe/egui).
//!
//! Launch page layout, top to bottom:
//! - the launch bar: the launch button and the state at a glance (the first start, paths,
//!   what the profile comes to, warnings, the game), with the game's output under it;
//! - left: the everyday choices (console, stream budget, frame rate, window, overlay, input),
//!   the test switches editor, then paths and diagnostics folded away;
//! - right: the system, the VICTORYX_* variables (grouped, searchable) and the command.

use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui::{self, Color32, CornerRadius, RichText, Sense, Stroke, collapsing_header::CollapsingState};

use crate::extra::{self, Line};
use crate::gamedata::{CopyItem, CopyJob};
use crate::hw::{self, HardwareInfo};
use crate::process::{Event, Running, Wake};
use crate::session::{self, Derived, HashCache};
use crate::settings::{
    self, BudgetChoice, Check, ConsoleChoice, DisplayChoice, FRAME_RATES, Pick, PromptsChoice, UserSettings, check_dir,
    check_dlss, check_fidelityfx, check_game_exe, check_runtime_exe,
};
use crate::shot::{Shot, write_png};
use crate::state::State;
use crate::theme::{self, BRAND, FAINT, GREEN, LABEL, MUTED, ORANGE, RED, WHITE, YELLOW};

pub fn run(shot: Option<Shot>) -> anyhow::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Project ReVIve")
            .with_icon(Arc::new(theme::window_icon(64)))
            .with_inner_size(shot.as_ref().and_then(|s| s.size).unwrap_or([1280.0, 820.0]))
            .with_min_inner_size([960.0, 640.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Project ReVIve",
        options,
        Box::new(move |cc| {
            theme::apply(&cc.egui_ctx);
            let ctx = cc.egui_ctx.clone();
            let wake: Wake = Arc::new(move || ctx.request_repaint());
            Ok(Box::new(LauncherApp::new(wake, shot)))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Launch,
    Game,
    Problems,
    FirstStart,
    Hardware,
    Advanced,
    Contact,
}

impl Tab {
    /// The sidebar, top to bottom.
    const NAV: [(Tab, &'static str); 7] = [
        (Tab::Launch, "Play"),
        (Tab::Game, "Game Settings"),
        (Tab::Problems, "Fix Problems"),
        (Tab::FirstStart, "First Start"),
        (Tab::Hardware, "Your PC"),
        (Tab::Advanced, "Advanced"),
        (Tab::Contact, "Help"),
    ];

    fn name(self) -> &'static str {
        Self::NAV.iter().find(|(t, _)| *t == self).map_or("", |(_, n)| n)
    }

    fn icon(self) -> &'static str {
        match self {
            Tab::Launch => "▶",
            Tab::Game => "⚙",
            Tab::Problems => "⚠",
            Tab::FirstStart => "ℹ",
            Tab::Hardware => "🖥",
            Tab::Advanced => "🔧",
            Tab::Contact => "❓",
        }
    }

    /// `--tab`'s word.
    fn from_word(w: &str) -> Tab {
        match w {
            "settings" | "game" => Tab::Game,
            "problems" | "fix" => Tab::Problems,
            "first-start" => Tab::FirstStart,
            "hardware" | "pc" => Tab::Hardware,
            "advanced" => Tab::Advanced,
            "contact" | "help" => Tab::Contact,
            _ => Tab::Launch,
        }
    }
}

/// The walkthrough's pages: welcome, paths, the first start, settings, play.
const GUIDE_PAGES: usize = 5;
const GUIDE_FIRST_START: usize = 2;

struct LauncherApp {
    hw: HardwareInfo,
    user: UserSettings,
    saved: String,
    state: State,
    hashes: HashCache,
    d: Derived,
    tab: Tab,
    wake: Wake,
    game: Option<Running>,
    game_log: Vec<String>,
    game_log_file: Option<PathBuf>,
    game_exit: Option<Option<i32>>,
    message: Option<(String, Color32)>,
    runtimes: Vec<PathBuf>,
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
    /// The earlier install to import from (suggested from Downloads, or picked).
    install_folder: Option<PathBuf>,
    /// A copy from it, running or just finished.
    copy: Option<CopyJob>,
    /// The Game settings tab (its unsaved changes are saved at a launch).
    game_page: crate::gamepage::GamePage,
    /// The offer to import saves and settings from an earlier install is open.
    import_offer: bool,
    /// With it, the cache too.
    import_cache: bool,
    /// The offer started a copy: it closes when the copy has finished.
    import_started: bool,
    /// First start: "Rebuild pipelines" was clicked, its confirmation is open.
    rebuild_confirm: bool,
    /// The game's name and picture, for the game path they were read from.
    game_info: Option<(PathBuf, crate::gameinfo::GameInfo)>,
    /// The splash picture's texture, for its path (none: it did not load).
    hero: Option<(PathBuf, Option<egui::TextureHandle>)>,
    /// Recommended or Best was pressed: which, when, and how many settings it changed (the
    /// button shows it for a moment).
    applied: Option<(&'static str, std::time::Instant, usize)>,
    /// Desktop shortcut was created: when (the button shows a green confirmation for a moment).
    shortcut_created: Option<std::time::Instant>,
    /// When Close game was pressed for the running game (asked to close, not yet gone).
    closing: Option<std::time::Instant>,
    /// The update check (GitHub's newest release) and download.
    updater: crate::update::Updater,
    /// The game's square icon's texture, for its path (none: it did not load).
    logo: Option<(PathBuf, Option<egui::TextureHandle>)>,
    /// `--screenshot`: the picture to take, the frames drawn, whether it was saved.
    shot: Option<(Shot, u32, Arc<std::sync::atomic::AtomicBool>)>,
}

/// The editor text kept in the settings, unless the variables were changed elsewhere
/// (by hand in launcher.toml): then the text is written fresh from them.
fn sync_extra_text(user: &mut UserSettings) {
    if extra::active(&user.extra_env_text) != user.extra_env {
        user.extra_env_text = extra::from_map(&user.extra_env);
    }
}

impl LauncherApp {
    fn new(wake: Wake, shot: Option<Shot>) -> Self {
        let hw = hw::detect();
        let mut user = UserSettings::load();
        sync_extra_text(&mut user);
        let mut state = State::load();
        let mut hashes = HashCache::default();
        let d = session::derive(&hw, &user, &mut state, &mut hashes);
        // The first start: the walkthrough from its first page.
        let guide = (!user.walkthrough_seen).then_some(0);
        // The newest release on GitHub, asked once at the start (not for a screenshot).
        let updater = crate::update::Updater::default();
        if shot.is_none() {
            updater.check(wake.clone());
            // Desktop shortcuts a VictoryX launcher made, whose victoryx.exe the update removed.
            std::thread::spawn(crate::shortcut::migrate_old_shortcuts);
        } else if shot.as_ref().and_then(|s| s.dialog.as_deref()) == Some("update") {
            updater.preview(crate::update::Release {
                tag: "2026.12.09-r9".into(),
                setup_name: "ReVIve-AMD-2026.12.09-r9-0000000.msi".into(),
                url: String::new(),
                size: 0,
                commit: "0000000".into(),
            });
        }
        // No saves yet: offer those of a earlier install (after the walkthrough).
        let mut import_offer = !user.import_offer_answered && !crate::gamedata::has_saves(&d.facts.paths.data_dir);
        let mut guide = guide;
        let mut tab = Tab::Launch;
        let mut game_page = crate::gamepage::GamePage::default();
        game_page.vendor = hw.gpu().map_or(0, |g| g.vendor_id);
        let mut message = None;
        let mut rebuild_confirm = false;
        // Cache folders an earlier "Rebuild pipelines" set aside and did not finish deleting.
        crate::gamedata::remove_set_aside(&d.facts.paths.cache_dir);
        if let Some(s) = &shot {
            // The picture shows the page asked for, with no dialog unless one is asked for.
            guide = (s.dialog.as_deref() == Some("guide")).then_some(0);
            import_offer = s.dialog.as_deref() == Some("import");
            if s.dialog.as_deref() == Some("combo") {
                game_page.shot_open = Some("upscaler_mode");
            }
            if s.dialog.as_deref() == Some("hud") {
                game_page.show_hud();
            }
            rebuild_confirm = s.dialog.as_deref() == Some("rebuild");
            if s.dialog.as_deref() == Some("message") {
                message = Some((
                    "Game started. The first start compiles every pipeline before you can play (5-15 min, the \
                     counter at the top of its window): leave it running."
                        .to_owned(),
                    GREEN,
                ));
            }
            tab = Tab::from_word(&s.tab);
        }
        LauncherApp {
            saved: toml::to_string(&user).unwrap_or_default(),
            hw,
            user,
            state,
            hashes,
            d,
            tab,
            wake,
            game: None,
            game_log: Vec::new(),
            game_log_file: None,
            game_exit: None,
            message,
            runtimes: settings::discover_runtimes(),
            paste_pending: None,
            cleared_extra: None,
            var_filter: String::new(),
            reveal_paths: false,
            guide,
            install_folder: None,
            copy: None,
            game_page,
            import_offer,
            import_cache: true,
            import_started: false,
            rebuild_confirm,
            game_info: None,
            hero: None,
            applied: None,
            shortcut_created: None,
            closing: None,
            updater,
            logo: None,
            shot: shot.map(|s| (s, 0, Arc::default())),
        }
    }

    fn rederive(&mut self) {
        self.d = session::derive(&self.hw, &self.user, &mut self.state, &mut self.hashes);
    }

    /// Whether the runtime's cache already holds pipelines (else the first start makes them all).
    fn cache_filled(&self) -> bool {
        crate::gamedata::cache_filled(&self.d.facts.paths.cache_dir)
    }

    fn game_page_ui(&mut self, ui: &mut egui::Ui) {
        let fixed = crate::gamepage::Fixed {
            env: &self.d.plan.env,
            args: &self.d.plan.args,
        };
        match self
            .game_page
            .ui(ui, &self.d.facts.paths.data_dir, &fixed, self.game.is_some())
        {
            Some(crate::gamepage::Action::Message(m)) => {
                self.message = Some(m);
                self.rederive();
            }
            Some(crate::gamepage::Action::ApplyRecommended) => {
                let n = self.apply_recommended();
                self.applied = Some(("recommended", std::time::Instant::now(), n));
            }
            Some(crate::gamepage::Action::ApplyBest) => {
                let n = self.apply_best();
                self.applied = Some(("best", std::time::Instant::now(), n));
            }
            None => {}
        }
    }

    fn start_game(&mut self) {
        // Game settings not saved yet go with this launch.
        if self.game_page.dirty() {
            if let Err(e) = self.game_page.save(&self.d.facts.paths.data_dir) {
                self.message = Some((format!("Game settings not saved: {e}"), RED));
                return;
            }
            self.rederive();
        }
        match session::start_launch(&self.d, self.wake.clone()) {
            Ok((r, log, notes)) => {
                self.game_log.clear();
                self.game_log.extend(notes);
                self.game_log.push(format!("> {}", self.d.plan.command()));
                if !r.discarded.is_empty() {
                    self.game_log
                        .push(format!("Discarded inherited values for {}.", r.discarded.join(", ")));
                }
                self.game_log_file = Some(log);
                self.game_exit = None;
                self.closing = None;
                self.game = Some(r);
                self.state.launches += 1;
                let _ = self.state.save();
                self.message = Some((
                    if self.cache_filled() {
                        "Game started.".into()
                    } else {
                        "Game started. The first start compiles every pipeline before you can play (5-15 min, the \
                         counter at the top of its window): leave it running."
                            .into()
                    },
                    GREEN,
                ));
            }
            Err(e) => self.message = Some((format!("Launch failed: {e}"), RED)),
        }
    }

    /// Saves the current launcher and game settings, then creates (or updates) a Desktop
    /// shortcut that starts the game directly via `revive.exe --play` without opening the launcher.
    fn create_desktop_shortcut(&mut self) {
        let blockers = session::launch_blockers(&self.d);
        if !blockers.is_empty() {
            self.message = Some((format!("Cannot create shortcut: {}", blockers.join("; ")), RED));
            return;
        }
        if self.game_page.dirty() {
            if let Err(e) = self.game_page.save(&self.d.facts.paths.data_dir) {
                self.message = Some((format!("Game settings not saved: {e}"), RED));
                return;
            }
            self.rederive();
        }
        // If game_exe was discovered only via VICTORYX_GAME_DIR in this shell, save it explicitly
        // so the shortcut finds the game when launched from Explorer.
        if self.user.game_exe.is_none()
            && std::env::var_os("VICTORYX_GAME_DIR").is_some()
            && let Some(exe) = self.d.facts.paths.game_exe.clone()
        {
            self.user.game_exe = Some(exe);
        }
        if let Err(e) = self.user.save() {
            self.message = Some((format!("Saving settings failed: {e}"), RED));
            return;
        }
        self.saved = toml::to_string(&self.user).unwrap_or_default();
        self.rederive();
        let info = self.game_info();
        match crate::shortcut::create_desktop_shortcut(&info) {
            Ok(path) => {
                self.shortcut_created = Some(std::time::Instant::now());
                self.message = Some((format!("Desktop shortcut created: {}", path.display()), GREEN));
            }
            Err(e) => self.message = Some((format!("Desktop shortcut not created: {e}"), RED)),
        }
    }

    fn poll(&mut self) {
        if let Some(g) = &self.game {
            while let Ok(ev) = g.rx.try_recv() {
                match ev {
                    Event::Line(l) => self.game_log.push(l),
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
            self.closing = None;
            self.message = Some((
                format!("Game exited with code {}", exit_text(code)),
                if code == Some(0) { GREEN } else { ORANGE },
            ));
            // The game menu may have changed its start options.
            self.rederive();
        }
        if let Some(job) = &self.copy
            && let Some(done) = job.progress().done
        {
            self.message = Some(match done {
                Ok(what) => (format!("{} imported: {what}.", job.what), GREEN),
                Err(e) => (format!("{} not imported: {e}", job.what), ORANGE),
            });
            self.copy = None;
            self.rederive();
        }
    }

    fn copying(&self) -> bool {
        self.copy.as_ref().is_some_and(|j| !j.finished())
    }

    /// Starts a copy, unless one runs or the game does.
    fn start_copy(&mut self, what: &str, items: Vec<CopyItem>) {
        if self.copying() || self.game.is_some() {
            return;
        }
        self.copy = Some(CopyJob::start(what, items, self.wake.clone()));
    }

    /// The earlier install to import from: a path field, Browse, and what the folder is.
    /// The root of the earlier install, or why not.
    fn install_folder_row(&mut self, ui: &mut egui::Ui) -> Result<PathBuf, String> {
        ui.label(RichText::new("Earlier install (the folder with bin\\ and data\\)").color(MUTED));
        let row = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
        ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.add(theme::small("Browse…")).clicked() {
                let mut dlg = rfd::FileDialog::new();
                let start = self
                    .install_folder
                    .clone()
                    .or_else(|| std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join("Downloads")));
                if let Some(s) = start.filter(|s| s.is_dir()) {
                    dlg = dlg.set_directory(s);
                }
                if let Some(p) = dlg.pick_folder() {
                    self.install_folder = Some(p);
                }
            }
            let mut text = self
                .install_folder
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            let w = ui.available_width();
            if ui
                .add(
                    egui::TextEdit::singleline(&mut text)
                        .hint_text("pick its folder with Browse, or paste its path")
                        .desired_width(w),
                )
                .changed()
            {
                self.install_folder = (!text.trim().is_empty()).then(|| PathBuf::from(text.trim()));
            }
        });
        let root = match &self.install_folder {
            Some(p) => crate::gamedata::install_root(p),
            None => Err("no folder chosen".into()),
        };
        match &root {
            Ok(r) => check_label(ui, &Check::Ok(format!("earlier install at {}", r.display()))),
            Err(e) => check_label(ui, &Check::Warn(e.clone())),
        }
        root
    }

    /// The running copy's progress bar and Cancel, if one runs.
    fn copy_progress(&mut self, ui: &mut egui::Ui) {
        let Some(job) = &self.copy else { return };
        let p = job.progress();
        let text = if p.bytes_total == 0 && p.done.is_none() {
            "counting the files…".to_owned()
        } else {
            format!(
                "{}: {} of {} files, {:.1} of {:.1} GB",
                job.what,
                p.files_done,
                p.files_total,
                p.bytes_done as f64 / (1u64 << 30) as f64,
                p.bytes_total as f64 / (1u64 << 30) as f64
            )
        };
        ui.add(
            egui::ProgressBar::new(p.fraction())
                .text(RichText::new(text).monospace())
                .fill(if p.bytes_total == 0 {
                    theme::BAR_FILL_LO
                } else {
                    theme::BAR_FILL_HI
                })
                .corner_radius(0)
                .desired_height(20.0)
                .animate(p.bytes_total == 0),
        );
        ui.horizontal(|ui| {
            if ui.add(theme::button_in("Cancel", RED)).clicked() {
                job.cancel();
            }
            ui.add(egui::Label::new(RichText::new(&p.current).small().monospace().color(FAINT)).truncate());
        });
    }

    /// The path checks, in the Paths section's order: game, runtime, FidelityFX, data, cache.
    fn path_checks(&self) -> [Check; 5] {
        let p = &self.d.facts.paths;
        [
            check_game_exe(p.game_exe.as_deref()),
            check_runtime_exe(p.runtime_exe.as_deref(), self.d.runtime_version.as_deref()),
            check_fidelityfx(p.fidelityfx_dir.as_deref()).check,
            check_dir(&p.data_dir),
            check_dir(&p.cache_dir),
        ]
    }

    /// The editor's text changed: keep the plan's variables in step with it.
    fn set_extra_text(&mut self, text: String) {
        self.user.extra_env = extra::active(&text);
        self.user.extra_env_text = text;
    }
}

impl LauncherApp {
    /// `--screenshot`: a few frames for the layout to settle, the picture, then close.
    fn take_shot(&mut self, ctx: &egui::Context) {
        let Some((shot, frames, saved)) = &mut self.shot else {
            return;
        };
        *frames += 1;
        ctx.request_repaint();
        if *frames == 30 {
            let (path, saved, wake) = (shot.path.clone(), saved.clone(), ctx.clone());
            ctx.request_screenshot(move |img| {
                let rgba: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
                match write_png(&path, img.size[0], img.size[1], &rgba) {
                    Ok(()) => println!("saved {}", path.display()),
                    Err(e) => eprintln!("{}: {e}", path.display()),
                }
                saved.store(true, std::sync::atomic::Ordering::SeqCst);
                wake.request_repaint();
            });
        }
        if saved.load(std::sync::atomic::Ordering::SeqCst) || *frames > 600 {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

fn exit_text(code: Option<i32>) -> String {
    code.map_or("?".into(), |c| format!("{c} (0x{:08X})", c as u32))
}

impl eframe::App for LauncherApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll();
        if self.game.is_some() || self.copying() {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
        }

        theme::paint_ground(ui.ctx(), false);

        let win_w = ui.ctx().content_rect().width();
        let compact = win_w < 1040.0;
        let nav_w = if compact { 200.0 } else { 226.0 };
        let pad_x = if compact { 20 } else { 32 };

        egui::Panel::left("nav")
            .exact_size(nav_w)
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::new().fill(theme::GRAPH_BG).inner_margin(egui::Margin {
                left: 0,
                right: 0,
                top: 20,
                bottom: 16,
            }))
            .show(ui, |ui| {
                self.sidebar(ui);
                // Crisp hairline separating sidebar from content.
                let r = ui.max_rect();
                ui.painter()
                    .vline(r.right(), r.y_range(), Stroke::new(1.0, theme::LINE_SUBTLE));
            });

        egui::Panel::bottom("status")
            .show_separator_line(false)
            .frame(egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin {
                left: pad_x,
                right: pad_x,
                top: 8,
                bottom: 10,
            }))
            .show(ui, |ui| {
                let r = ui.max_rect();
                ui.painter()
                    .hline(r.x_range(), r.top() - 8.0, Stroke::new(1.0, theme::LINE_SUBTLE));
                self.footer(ui);
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin {
                left: pad_x,
                right: pad_x,
                top: if self.tab == Tab::Launch { 20 } else { 24 },
                bottom: 0,
            }))
            .show(ui, |ui| {
                // Keep content comfortably readable on ultra-wide / 4K displays.
                let max_w = 1120.0_f32.min(ui.available_width());
                let extra = ((ui.available_width() - max_w) * 0.5).max(0.0);
                ui.horizontal_top(|ui| {
                    if extra > 0.0 {
                        ui.add_space(extra);
                    }
                    ui.vertical(|ui| {
                        ui.set_width(max_w);
                        if self.tab != Tab::Launch {
                            page_title(ui, self.tab.name());
                        }
                        match self.tab {
                            Tab::Launch => self.launch_page(ui),
                            Tab::Game => self.game_page_ui(ui),
                            Tab::Problems => self.problems_page(ui),
                            Tab::FirstStart => self.first_start_page(ui),
                            Tab::Hardware => self.hardware_page(ui),
                            Tab::Advanced => self.advanced_page(ui),
                            Tab::Contact => self.contact_page(ui),
                        }
                    });
                });
            });
        let ctx = ui.ctx().clone();
        self.guide_window(&ctx);
        if self.guide.is_none() {
            self.import_window(&ctx);
        }

        // Persist and re-plan on any change.
        let now = toml::to_string(&self.user).unwrap_or_default();
        if now != self.saved {
            self.saved = now;
            if self.shot.is_none()
                && let Err(e) = self.user.save()
            {
                self.message = Some((format!("Saving settings failed: {e}"), RED));
            }
            self.rederive();
        }
        self.take_shot(&ctx);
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
            .add(theme::small("auto"))
            .on_hover_text("Use the discovered path")
            .clicked()
        {
            *value = None;
        }
        if ui.add(theme::small("Browse…")).clicked() {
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

/// A row of joined choice pills, one per choice (`label`, hover `hint`); the chosen one white.
fn segmented<T: PartialEq + Copy>(
    ui: &mut egui::Ui,
    value: &mut T,
    options: &[T],
    label: impl Fn(T) -> &'static str,
    hint: impl Fn(T) -> &'static str,
) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
        for v in options.iter().copied() {
            let sel = *value == v;
            let mut resp = choice_button(ui, label(v), sel);
            if !hint(v).is_empty() {
                resp = resp.on_hover_text(hint(v));
            }
            if resp.clicked() {
                *value = v;
            }
        }
    });
}

fn frame_rate_label(r: u32) -> &'static str {
    match r {
        0 => "Game menu",
        30 => "30",
        40 => "40",
        60 => "60",
        120 => "120",
        240 => "240",
        _ => "Other",
    }
}

/// An on/off switch with its label (both clickable).
fn switch(ui: &mut egui::Ui, on: &mut bool, label: impl Into<egui::WidgetText>) -> egui::Response {
    ui.horizontal(|ui| {
        let size = egui::vec2(36.0, 20.0);
        let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());
        let label_text: egui::WidgetText = label.into();
        let has_label = !label_text.is_empty();
        let text = if has_label {
            Some(ui.add(egui::Label::new(label_text).sense(Sense::click())))
        } else {
            None
        };
        if resp.clicked() || text.as_ref().is_some_and(|t| t.clicked()) {
            *on = !*on;
            resp.mark_changed();
        }
        if ui.is_rect_visible(rect) {
            let t = ui.ctx().animate_bool_responsive(resp.id, *on);
            let enabled = ui.is_enabled();
            let radius = rect.height() / 2.0;
            let hovered = resp.hovered() || text.as_ref().is_some_and(|t| t.hovered());
            let fill = if *on {
                BRAND
            } else if hovered {
                Color32::from_rgb(72, 72, 80)
            } else {
                Color32::from_rgb(52, 52, 58)
            };
            let fill = if enabled { fill } else { fill.gamma_multiply(0.45) };
            ui.painter().rect_filled(rect, radius, fill);
            let x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), t);
            ui.painter().circle_filled(
                egui::pos2(x, rect.center().y),
                radius - 3.0,
                if enabled { WHITE } else { MUTED },
            );
        }
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        match text {
            Some(t) => resp | t.on_hover_cursor(egui::CursorIcon::PointingHand),
            None => resp,
        }
    })
    .inner
}

/// A small rounded status tag in its colour. Clickable when `clickable`.
fn chip(ui: &mut egui::Ui, text: &str, color: Color32, clickable: bool) -> egui::Response {
    let button = egui::Button::new(RichText::new(text).font(theme::semi(12.0)).color(color))
        .fill(color.gamma_multiply(0.12))
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.45)))
        .corner_radius(CornerRadius::same(theme::RADIUS_SM as u8))
        .sense(if clickable { Sense::click() } else { Sense::hover() });
    let r = ui.add(button);
    if clickable {
        r.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        r
    }
}

/// Clean 2-column setting row: label on left, control(s) on right, subtle hairline below.
fn setting_row(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui)) {
    let row = ui.horizontal(|ui| {
        ui.set_min_height(38.0);
        let label_w = (ui.available_width() * 0.28).clamp(130.0, 200.0);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(label_w, theme::CONTROL_H), Sense::hover());
        ui.painter().text(
            rect.left_center(),
            egui::Align2::LEFT_CENTER,
            label,
            theme::body(13.5),
            WHITE,
        );
        add(ui);
    });
    let y = row.response.rect.bottom() + ui.spacing().item_spacing.y / 2.0;
    ui.painter()
        .hline(ui.max_rect().x_range(), y, Stroke::new(1.0, theme::LINE_SUBTLE));
}

/// What `auto` (or the plan) came to, after a control.
fn resolved(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.add_space(6.0);
    ui.label(RichText::new(format!("→ {}", text.into())).small().color(MUTED));
}

/// A clean collapsible card: full-width clickable header with a one-line summary, body under it.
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
    let inner = theme::card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 28.0), Sense::click());
        if resp.clicked() {
            state.toggle(ui);
        }
        let open = state.openness(ui.ctx());
        let hot = resp.hovered();
        let painter = ui.painter().clone();
        // The chevron arrow: right when closed, down when open.
        let c = egui::pos2(rect.left() + 6.0, rect.center().y);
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
            egui::pos2(rect.left() + 20.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            title,
            theme::semi(15.0),
            WHITE,
        );
        // The summary, right-aligned and clipped so it never collides with the title.
        let room = egui::Rect::from_min_max(egui::pos2(title_rect.right() + 16.0, rect.top()), rect.max);
        if room.width() > 24.0 && !summary.is_empty() {
            let galley = painter.layout_no_wrap(summary.to_owned(), theme::body(12.5), summary_color(summary));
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
            ui.add_space(2.0);
        });
    });
    if force_open {
        inner.response.scroll_to_me(Some(egui::Align::TOP));
    }
    ui.add_space(14.0);
}

/// A page in the sidebar: crisp monochrome icon and name; the active page gets a subtle dark
/// surface and the brand red slash indicator at its left edge.
fn nav_item(
    ui: &mut egui::Ui,
    icon: &str,
    name: &str,
    on: bool,
    dot: Option<Color32>,
    count: Option<&str>,
) -> egui::Response {
    let w = ui.available_width();
    let short_win = ui.ctx().content_rect().height() < 720.0;
    let item_h = if short_win { 33.0 } else { 38.0 };
    let (outer, resp) = ui.allocate_exact_size(egui::vec2(w, item_h), Sense::click());
    let rect = egui::Rect::from_min_max(
        egui::pos2(outer.left() + 12.0, outer.top() + 2.0),
        egui::pos2(outer.right() - 12.0, outer.bottom() - 2.0),
    );
    let hot = resp.hovered();
    let p = ui.painter();
    if on {
        p.rect_filled(rect, theme::RADIUS_SM, theme::PANEL);
        // Active nav indicator: brand red slash at the left edge.
        let slash = egui::Rect::from_min_max(
            egui::pos2(rect.left() + 3.0, rect.top() + 8.0),
            egui::pos2(rect.left() + 7.0, rect.bottom() - 8.0),
        );
        theme::slab(p, slash, BRAND);
    } else if hot {
        p.rect_filled(rect, theme::RADIUS_SM, theme::SURFACE);
    }
    let ink = if on {
        WHITE
    } else if hot {
        theme::LILAC
    } else {
        MUTED
    };
    p.text(
        egui::pos2(rect.left() + 24.0, rect.center().y),
        egui::Align2::CENTER_CENTER,
        icon,
        theme::body(14.5),
        if on { theme::BRAND_HOT } else { ink },
    );
    let text = p.text(
        egui::pos2(rect.left() + 44.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        name,
        theme::semi(13.5),
        ink,
    );
    if let Some(n) = count {
        p.text(
            egui::pos2(text.right() + 8.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            n,
            theme::semi(12.0),
            YELLOW,
        );
    }
    if let Some(d) = dot.filter(|_| !on) {
        p.circle_filled(egui::pos2(rect.right() - 14.0, rect.center().y), 3.5, d);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A 2-column row inside a card: label (+ optional muted hint) on the left, control on the right.
fn card_row(ui: &mut egui::Ui, label: &str, hint: &str, add: impl FnOnce(&mut egui::Ui)) {
    let row = ui.horizontal(|ui| {
        ui.set_min_height(44.0);
        ui.vertical(|ui| {
            ui.add_space(if hint.is_empty() { 11.0 } else { 4.0 });
            ui.label(RichText::new(label).font(theme::semi(13.5)).color(WHITE));
            if !hint.is_empty() {
                ui.label(RichText::new(hint).size(12.0).color(MUTED));
            }
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), add);
    });
    let y = row.response.rect.bottom() + 4.0;
    ui.painter()
        .hline(ui.max_rect().x_range(), y, Stroke::new(1.0, theme::LINE_SUBTLE));
    ui.add_space(6.0);
}

/// How long a preset or shortcut button shows its green confirmation, in seconds.
const APPLIED_FOR: f32 = 2.2;

/// A tucked secondary utility button that briefly flashes green after succeeding (`flash`: 0..1).
fn utility_flash_button(
    ui: &mut egui::Ui,
    text: &str,
    done_text: &str,
    enabled: bool,
    flash: Option<f32>,
) -> egui::Response {
    let label = if flash.is_some() { done_text } else { text };
    let galley = ui.painter().layout_no_wrap(label.to_owned(), theme::semi(12.5), WHITE);
    let size = egui::vec2(galley.size().x + 24.0, theme::CONTROL_H);
    let (rect, resp) = ui.allocate_exact_size(size, if enabled { Sense::click() } else { Sense::hover() });
    let p = ui.painter();
    if let Some(t) = flash {
        let k = (1.0 - t).clamp(0.0, 1.0);
        let green = Color32::from_rgb(46, 160, 84);
        p.rect_filled(rect, theme::RADIUS_SM, green.gamma_multiply(0.32 * k + 0.10));
        p.rect_stroke(
            rect,
            theme::RADIUS_SM,
            Stroke::new(1.0, GREEN.gamma_multiply(k.max(0.35))),
            egui::StrokeKind::Inside,
        );
        p.galley_with_override_text_color(rect.center() - galley.size() / 2.0, galley, WHITE);
        ui.ctx().request_repaint();
    } else {
        let (fill, edge, ink) = if !enabled {
            (theme::PANEL, theme::LINE_SUBTLE, FAINT)
        } else if resp.is_pointer_button_down_on() {
            (theme::BRAND_DEEP, theme::BRAND, WHITE)
        } else if resp.hovered() {
            (theme::CONTROL_HOVER, Color32::from_rgb(76, 76, 84), WHITE)
        } else {
            (theme::CONTROL, theme::LINE, theme::LILAC)
        };
        p.rect_filled(rect, theme::RADIUS_SM, fill);
        p.rect_stroke(rect, theme::RADIUS_SM, Stroke::new(1.0, edge), egui::StrokeKind::Inside);
        p.galley_with_override_text_color(rect.center() - galley.size() / 2.0, galley, ink);
    }
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// A clickable modern preset tile with title, 1-line subtitle, and green flash confirmation.
fn preset_tile(
    ui: &mut egui::Ui,
    title: &str,
    subtitle: &str,
    done_text: &str,
    enabled: bool,
    flash: Option<f32>,
) -> egui::Response {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(
        egui::vec2(w, 58.0),
        if enabled { Sense::click() } else { Sense::hover() },
    );
    let p = ui.painter();
    if let Some(t) = flash {
        let k = (1.0 - t).clamp(0.0, 1.0);
        let green = Color32::from_rgb(46, 160, 84);
        p.rect_filled(rect, theme::RADIUS_SM, green.gamma_multiply(0.28 * k + 0.08));
        p.rect_stroke(
            rect,
            theme::RADIUS_SM,
            Stroke::new(1.0, GREEN.gamma_multiply(k.max(0.35))),
            egui::StrokeKind::Inside,
        );
        p.text(
            egui::pos2(rect.left() + 14.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            done_text,
            theme::semi(13.5),
            WHITE,
        );
        ui.ctx().request_repaint();
    } else {
        let (fill, edge) = if !enabled {
            (theme::PANEL, theme::LINE_SUBTLE)
        } else if resp.is_pointer_button_down_on() {
            (theme::BRAND_DEEP.gamma_multiply(0.5), theme::BRAND)
        } else if resp.hovered() {
            (theme::CONTROL_HOVER, Color32::from_rgb(76, 76, 84))
        } else {
            (theme::SURFACE, theme::LINE)
        };
        p.rect_filled(rect, theme::RADIUS_SM, fill);
        p.rect_stroke(rect, theme::RADIUS_SM, Stroke::new(1.0, edge), egui::StrokeKind::Inside);
        let clip = egui::Rect::from_min_max(
            egui::pos2(rect.left() + 14.0, rect.top()),
            egui::pos2(rect.right() - 30.0, rect.bottom()),
        );
        let tp = p.with_clip_rect(clip);
        tp.text(
            egui::pos2(rect.left() + 14.0, rect.center().y - 9.0),
            egui::Align2::LEFT_CENTER,
            title,
            theme::semi(13.5),
            if enabled { WHITE } else { FAINT },
        );
        tp.text(
            egui::pos2(rect.left() + 14.0, rect.center().y + 10.0),
            egui::Align2::LEFT_CENTER,
            subtitle,
            theme::body(12.0),
            if enabled { MUTED } else { FAINT },
        );
        p.text(
            egui::pos2(rect.right() - 16.0, rect.center().y),
            egui::Align2::CENTER_CENTER,
            "→",
            theme::semi(14.0),
            if resp.hovered() && enabled { WHITE } else { FAINT },
        );
    }
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// A page's title: crisp Segoe UI Semibold, calm and readable.
fn page_title(ui: &mut egui::Ui, name: &str) {
    ui.label(RichText::new(name).font(theme::semi(24.0)).color(WHITE));
    ui.add_space(14.0);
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
        .fill(theme::shade(150))
        .stroke(Stroke::new(1.0, theme::LINE))
        .corner_radius(CornerRadius::same(theme::RADIUS_SM as u8))
        .inner_margin(egui::Margin::same(8))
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
                            WHITE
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
    /// The sidebar: the mark and the name, the pages with their icons, and at its foot the
    /// build, the guide and the state.
    /// The sidebar's foot: UPDATE TO <release> when GitHub has a newer build, the download's
    /// progress, else a quiet line (a click checks again).
    fn update_corner(&mut self, ui: &mut egui::Ui) {
        use crate::update::State as U;
        let quiet = |ui: &mut egui::Ui, text: &str, color: egui::Color32, hover: &str| {
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                ui.add(egui::Label::new(RichText::new(text).size(12.0).color(color)).sense(Sense::click()))
                    .on_hover_text(hover)
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
            })
            .inner
        };
        let mut check = false;
        match self.updater.state() {
            U::Idle => {}
            U::Checking => {
                quiet(
                    ui,
                    "Checking for updates…",
                    FAINT,
                    "Asking GitHub for the newest release.",
                );
            }
            U::UpToDate => {
                check = quiet(
                    ui,
                    "✔ Up to date",
                    FAINT,
                    "This is the newest release on GitHub. Click to check again.",
                );
            }
            U::DeveloperBuild => {
                quiet(ui, "Developer build", FAINT, "Built outside the release packaging.");
            }
            U::Failed(why) => {
                check = quiet(
                    ui,
                    "⚠ Update check failed",
                    ORANGE,
                    &format!("{why}\nClick to try again."),
                );
            }
            U::Available(release) => {
                let short = release
                    .tag
                    .rsplit('-')
                    .next()
                    .filter(|t| t.starts_with('r'))
                    .unwrap_or(&release.tag)
                    .to_owned();
                let running = self.game.is_some();
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.add_space(16.0);
                    let w = (ui.available_width() - 16.0).max(120.0);
                    let b = ui
                        .add_enabled(
                            !running,
                            theme::primary(&format!("Update to {short}"), 16.0).min_size(egui::vec2(w, 32.0)),
                        )
                        .on_hover_text(format!(
                            "ReVIve {} is out ({}). Downloads, updates in place, and reopens. Settings, saves and cache stay.",
                            release.tag, release.setup_name
                        ))
                        .on_disabled_hover_text("Close the game first.");
                    if b.clicked() {
                        self.updater.install(release.clone(), self.wake.clone());
                    }
                });
            }
            U::Downloading { release, done } => {
                let fraction = if release.size == 0 {
                    0.0
                } else {
                    done as f32 / release.size as f32
                };
                ui.horizontal(|ui| {
                    ui.add_space(20.0);
                    ui.add(
                        egui::ProgressBar::new(fraction)
                            .fill(BRAND)
                            .corner_radius(3)
                            .desired_height(6.0)
                            .desired_width((ui.available_width() - 20.0).max(80.0)),
                    );
                });
                quiet(
                    ui,
                    &format!("Downloading {} · {:.0}%", release.tag, fraction * 100.0),
                    MUTED,
                    &release.setup_name,
                );
            }
            U::Started => {
                quiet(ui, "Updating: reopening…", GREEN, "The installer updates this folder.");
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        if check {
            self.updater.check(self.wake.clone());
        }
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.add_space(18.0);
            let (rect, _) = ui.allocate_exact_size(egui::vec2(44.0, 30.0), Sense::hover());
            ui.add_space(6.0);
            let word = theme::wordmark(ui, 30.0);
            theme::paint_mark(ui.painter(), theme::beside_caps(rect, &word, 30.0));
        });
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.add_space(20.0);
            let version = env!("CARGO_PKG_VERSION");
            ui.label(
                RichText::new(format!("v{version} · {}", settings::build_text()))
                    .size(11.5)
                    .color(FAINT),
            );
        });
        ui.add_space(16.0);
        let (line, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), Sense::hover());
        ui.painter().rect_filled(line, 0.0, theme::LINE_SUBTLE);
        ui.add_space(12.0);
        // Whether the cache holds pipelines yet, as a subtle dot on First Start; active fixes count on Fix Problems.
        let first_dot = (!self.cache_filled()).then_some(ORANGE);
        let fixes = crate::problems::active_count(&self.user);
        let short_win = ui.ctx().content_rect().height() < 720.0;
        let groups: &[(&str, &[Tab])] = &[
            ("LAUNCH", &[Tab::Launch, Tab::Game]),
            ("TROUBLESHOOT", &[Tab::Problems, Tab::FirstStart]),
            ("SYSTEM", &[Tab::Hardware, Tab::Advanced, Tab::Contact]),
        ];
        for (gi, (heading, tabs)) in groups.iter().enumerate() {
            if gi > 0 {
                ui.add_space(if short_win { 5.0 } else { 10.0 });
            }
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                ui.label(RichText::new(*heading).font(theme::semi(10.5)).color(FAINT));
            });
            ui.add_space(if short_win { 2.0 } else { 4.0 });
            for &tab in *tabs {
                let dot = (tab == Tab::FirstStart).then_some(first_dot).flatten();
                let count = (tab == Tab::Problems && fixes > 0).then(|| fixes.to_string());
                if nav_item(ui, tab.icon(), tab.name(), self.tab == tab, dot, count.as_deref()).clicked() {
                    self.tab = tab;
                }
            }
        }
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            ui.add_space(2.0);
            self.update_corner(ui);
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                if ui
                    .add(
                        egui::Label::new(
                            RichText::new("Getting started guide")
                                .font(theme::semi(12.5))
                                .color(MUTED),
                        )
                        .sense(Sense::click()),
                    )
                    .on_hover_text("Walkthrough: paths, first start, settings, and playing.")
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    self.guide = Some(0);
                }
            });
            ui.add_space(10.0);
            let (line, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), Sense::hover());
            ui.painter().rect_filled(line, 0.0, theme::LINE_SUBTLE);
        });
    }

    /// Calm status footer: transient feedback on the left, compact status on the right.
    fn footer(&mut self, ui: &mut egui::Ui) {
        let id = ui.scope_id().with("foot-height");
        let height = ui.ctx().data(|d| d.get_temp::<f32>(id)).unwrap_or(22.0).max(22.0);
        let row = egui::vec2(ui.available_width(), height);
        let shown = ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let blockers = session::launch_blockers(&self.d);
            let (word, color, tip) = if self.game.is_some() {
                ("Running", GREEN, "The game is currently running.".to_owned())
            } else if blockers.is_empty() {
                ("Ready", GREEN, "Ready to launch.".to_owned())
            } else {
                ("Setup needed", RED, format!("Cannot launch: {}", blockers.join("; ")))
            };
            ui.horizontal(|ui| {
                let (dot, _) = ui.allocate_exact_size(egui::vec2(8.0, 14.0), Sense::hover());
                ui.painter().circle_filled(dot.center(), 3.0, color);
                ui.label(RichText::new(word).font(theme::semi(12.0)).color(MUTED))
                    .on_hover_text(tip);
            });
            let checks = self.path_checks();
            let bad = checks.iter().filter(|c| matches!(c, Check::Bad(_))).count();
            let warn = checks.iter().filter(|c| matches!(c, Check::Warn(_))).count();
            if bad > 0 || warn > 0 {
                ui.add_space(14.0);
                let (text, c) = if bad > 0 {
                    (format!("{bad} path{} missing", if bad == 1 { "" } else { "s" }), RED)
                } else {
                    (
                        format!("{warn} path{} to check", if warn == 1 { "" } else { "s" }),
                        YELLOW,
                    )
                };
                if ui
                    .add(egui::Label::new(RichText::new(text).font(theme::semi(12.0)).color(c)).sense(Sense::click()))
                    .on_hover_text(checks.iter().map(Check::text).collect::<Vec<_>>().join("\n"))
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    self.reveal_paths = true;
                    self.tab = Tab::Advanced;
                }
            }
            if !self.cache_filled() {
                ui.add_space(14.0);
                if ui
                    .add(
                        egui::Label::new(RichText::new("First start ahead").font(theme::semi(12.0)).color(ORANGE))
                            .sense(Sense::click()),
                    )
                    .on_hover_text("Pipelines will compile on first start (5-15 min). Click for details.")
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    self.tab = Tab::FirstStart;
                }
            }
            ui.add_space(16.0);
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                match &self.message {
                    Some((m, c)) => {
                        let room = egui::vec2((ui.available_width() - 28.0).max(80.0), 0.0);
                        ui.allocate_ui_with_layout(room, egui::Layout::top_down(egui::Align::Min), |ui| {
                            ui.add(egui::Label::new(RichText::new(m).size(12.5).color(*c)).wrap());
                        });
                        if ui
                            .add(egui::Button::new(RichText::new("✖").size(11.0).color(MUTED)).frame(false))
                            .on_hover_text("Dismiss")
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            self.message = None;
                        }
                    }
                    None => {
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("Config: {}", settings::settings_path().display()))
                                    .size(11.5)
                                    .color(FAINT),
                            )
                            .truncate(),
                        );
                    }
                }
            });
        });
        let used = shown.response.rect.height();
        ui.ctx().data_mut(|d| d.insert_temp(id, used));
    }
}

// ---------------------------------------------------------------------------
// Launch page.

impl LauncherApp {
    /// Play: flagship above-the-fold dashboard with artwork hero + PLAY CTA,
    /// inline status strip, and a responsive 2-column bento grid for Quick Launch and Presets.
    fn launch_page(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("play")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.play_hero(ui);
                ui.add_space(12.0);
                self.play_status_strip(ui);
                ui.add_space(12.0);
                if ui.available_width() >= 840.0 {
                    ui.columns(2, |cols| {
                        cols[0].set_width(cols[0].available_width());
                        self.quick_mini(&mut cols[0]);
                        cols[1].set_width(cols[1].available_width());
                        self.play_presets_card(&mut cols[1]);
                    });
                } else {
                    self.quick_mini(ui);
                    ui.add_space(12.0);
                    self.play_presets_card(ui);
                }
                ui.add_space(12.0);
                self.launch_bar(ui);
                ui.add_space(8.0);
            });
    }

    /// The game's name and picture, read again when the game's path changes.
    fn game_info(&mut self) -> crate::gameinfo::GameInfo {
        let exe = self.d.facts.paths.game_exe.clone().unwrap_or_default();
        match &self.game_info {
            Some((p, info)) if *p == exe => info.clone(),
            _ => {
                let info = crate::gameinfo::read(&exe);
                self.game_info = Some((exe, info.clone()));
                info
            }
        }
    }

    /// The game's splash picture as a texture (loaded once per path), if it has one.
    /// The game's square icon as a texture (loaded once per path), if it has one.
    fn logo_texture(&mut self, ctx: &egui::Context, path: Option<&std::path::Path>) -> Option<egui::TextureHandle> {
        let path = path?.to_path_buf();
        if let Some((p, tex)) = &self.logo
            && *p == path
        {
            return tex.clone();
        }
        let tex = image::open(&path).ok().map(|img| {
            let rgba = img.to_rgba8();
            let size = [rgba.width() as usize, rgba.height() as usize];
            let pixels = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
            ctx.load_texture("game-logo", pixels, egui::TextureOptions::LINEAR)
        });
        self.logo = Some((path, tex.clone()));
        tex
    }

    fn hero_texture(&mut self, ctx: &egui::Context, path: Option<&std::path::Path>) -> Option<egui::TextureHandle> {
        let path = path?.to_path_buf();
        if let Some((p, tex)) = &self.hero
            && *p == path
        {
            return tex.clone();
        }
        let tex = image::open(&path).ok().map(|img| {
            let rgba = img.to_rgba8();
            // A small picture made twice as large with a sharp filter (better than the card's blur).
            let rgba = if rgba.width() < 1400 {
                image::imageops::resize(
                    &rgba,
                    rgba.width() * 2,
                    rgba.height() * 2,
                    image::imageops::FilterType::Lanczos3,
                )
            } else {
                rgba
            };
            let size = [rgba.width() as usize, rgba.height() as usize];
            let pixels = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
            ctx.load_texture("hero", pixels, egui::TextureOptions::LINEAR)
        });
        self.hero = Some((path, tex.clone()));
        tex
    }

    /// Flagship Play hero: large clean game artwork, title and status at bottom-left,
    /// and a single unmistakable PLAY (or CLOSE GAME) CTA at bottom-right.
    fn play_hero(&mut self, ui: &mut egui::Ui) {
        let blockers = session::launch_blockers(&self.d);
        let running = self.game.is_some();
        let can = blockers.is_empty() && !running;
        let first = !self.cache_filled();
        let info = self.game_info();
        let own = own_banner();
        let tex = self.hero_texture(ui.ctx(), own.as_deref().or(info.splash.as_deref()));
        let w = ui.available_width();
        let compact = w < 780.0;
        let h = (w * 0.25).clamp(210.0, 270.0);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(w, h), Sense::hover());
        let p = ui.painter().with_clip_rect(rect);
        p.rect_filled(rect, theme::RADIUS_LG, theme::PANEL);

        if let Some(t) = &tex {
            let [tw, th] = t.size().map(|v| v as f32);
            let (ia, ra) = (tw / th, rect.width() / rect.height());
            let uv = if ia > ra {
                let uw = ra / ia;
                egui::Rect::from_min_size(egui::pos2((1.0 - uw) * 0.6, 0.0), egui::vec2(uw, 1.0))
            } else {
                let uh = ia / ra;
                egui::Rect::from_min_size(egui::pos2(0.0, (1.0 - uh) * 0.25), egui::vec2(1.0, uh))
            };
            let mut mesh = egui::Mesh::with_texture(t.id());
            mesh.add_rect_with_uv(rect, uv, Color32::WHITE);
            p.add(egui::Shape::mesh(mesh));
            // Subtle dark scrim at bottom and left so title and CTA stay crisp over any artwork.
            let side = egui::Rect::from_min_max(rect.min, egui::pos2(rect.left() + w * 0.55, rect.bottom()));
            theme::gradient_h(
                &p,
                side,
                Color32::from_rgba_premultiplied(11, 11, 12, 195),
                Color32::TRANSPARENT,
            );
            let foot = egui::Rect::from_min_max(egui::pos2(rect.left(), rect.bottom() - h * 0.62), rect.max);
            theme::gradient_v(
                &p,
                foot,
                Color32::TRANSPARENT,
                Color32::from_rgba_premultiplied(11, 11, 12, 230),
            );
        } else {
            // Clean architectural backdrop when no banner artwork is configured yet.
            let accent_w = (w * 0.34).clamp(160.0, 320.0);
            let band = egui::Rect::from_min_size(
                egui::pos2(rect.right() - accent_w * 0.85, rect.top() - 8.0),
                egui::vec2(accent_w, h + 16.0),
            );
            p.add(egui::Shape::convex_polygon(
                theme::slanted(band, theme::LEAN),
                Color32::from_rgb(26, 26, 30),
                Stroke::NONE,
            ));
            let thin = egui::Rect::from_min_size(
                egui::pos2(band.left() - 18.0, rect.top() - 8.0),
                egui::vec2(6.0, h + 16.0),
            );
            p.add(egui::Shape::convex_polygon(
                theme::slanted(thin, theme::LEAN),
                BRAND.gamma_multiply(0.35),
                Stroke::NONE,
            ));
            if let Some(logo) = self.logo_texture(ui.ctx(), info.logo.as_deref()) {
                let size = (h * 0.54).clamp(84.0, 140.0);
                let at = egui::Rect::from_min_size(
                    egui::pos2(rect.right() - 32.0 - size, rect.top() + 24.0),
                    egui::vec2(size, size),
                );
                egui::Image::new((logo.id(), at.size()))
                    .corner_radius(12)
                    .paint_at(ui, at);
                p.rect_stroke(at, 12.0, Stroke::new(1.0, theme::LINE), egui::StrokeKind::Inside);
            } else {
                let mark_h = (h * 0.42).clamp(60.0, 100.0);
                let mark_w = mark_h * crate::mark::LOGO_ASPECT;
                let mark_rect = egui::Rect::from_center_size(
                    egui::pos2(rect.right() - accent_w * 0.42, rect.top() + h * 0.34),
                    egui::vec2(mark_w, mark_h),
                );
                theme::paint_mark(&p, mark_rect);
            }
        }
        p.rect_stroke(
            rect,
            theme::RADIUS_LG,
            Stroke::new(1.0, theme::LINE),
            egui::StrokeKind::Inside,
        );

        let pad = if compact { 22.0 } else { 28.0 };
        let left = rect.left() + pad;
        let btn_w = if compact { 184.0 } else { 220.0 };
        let btn_h = if compact { 50.0 } else { 56.0 };
        let btn = egui::Rect::from_min_size(
            egui::pos2(rect.right() - pad - btn_w, rect.bottom() - pad - btn_h),
            egui::vec2(btn_w, btn_h),
        );

        // Top-left crisp status badge inside hero.
        let (state_text, state_col) = if running {
            ("Running", GREEN)
        } else if !blockers.is_empty() {
            ("Setup required", RED)
        } else if first {
            ("First start ahead", ORANGE)
        } else {
            ("Ready to play", GREEN)
        };
        let sg = p.layout_no_wrap(state_text.to_owned(), theme::semi(11.5), state_col);
        let pill_r = egui::Rect::from_min_size(
            egui::pos2(left, rect.top() + pad),
            egui::vec2(sg.size().x + 28.0, 26.0),
        );
        p.rect_filled(pill_r, 13.0, Color32::from_rgba_unmultiplied(14, 14, 16, 210));
        p.rect_stroke(
            pill_r,
            13.0,
            Stroke::new(1.0, state_col.gamma_multiply(0.55)),
            egui::StrokeKind::Inside,
        );
        p.circle_filled(egui::pos2(pill_r.left() + 11.0, pill_r.center().y), 3.2, state_col);
        p.galley(
            egui::pos2(pill_r.left() + 20.0, pill_r.center().y - sg.size().y / 2.0),
            sg,
            state_col,
        );

        // Title & subtitle at bottom-left, clipped before the PLAY button.
        let text_right = (btn.left() - 24.0).max(left + 120.0);
        let text_clip = egui::Rect::from_min_max(egui::pos2(left, rect.top()), egui::pos2(text_right, rect.bottom()));
        let tp = p.with_clip_rect(text_clip);

        let full = info.name.clone().unwrap_or_else(|| "Project ReVIve".to_owned());
        let res = self.launch_size();
        let title_size = if compact { 26.0 } else { 32.0 };
        let title_galley = tp.layout_no_wrap(full, theme::semi(title_size), WHITE);
        let sub_text = format!(
            "{res}  ·  {}  ·  {}",
            match self.user.frame_rate {
                0 => "Game FPS cap".to_owned(),
                n => format!("{n} FPS cap"),
            },
            self.d.plan.decisions.console.name(),
        );
        let sub_galley = tp.layout_no_wrap(sub_text, theme::body(13.0), theme::LILAC);

        let sub_y = rect.bottom() - pad - sub_galley.size().y;
        let title_y = sub_y - 4.0 - title_galley.size().y;

        tp.galley(egui::pos2(left, title_y), title_galley, WHITE);
        tp.galley(egui::pos2(left, sub_y), sub_galley, theme::LILAC);

        // Primary PLAY / CLOSE GAME CTA: Impact + brand red + signature slash geometry.
        let resp = ui.interact(
            btn,
            ui.make_persistent_id("play-game"),
            if can || running { Sense::click() } else { Sense::hover() },
        );
        let fill = if !can && !running {
            Color32::from_rgb(56, 36, 38)
        } else if resp.is_pointer_button_down_on() {
            theme::BRAND_DEEP
        } else if resp.hovered() {
            theme::BRAND_HOT
        } else {
            BRAND
        };
        let p = ui.painter();
        let lean = btn.height() * theme::LEAN / 2.0;
        let slash_rect = btn.shrink2(egui::vec2(lean, 0.0));
        p.add(egui::Shape::convex_polygon(
            theme::slanted(slash_rect, theme::LEAN),
            fill,
            Stroke::NONE,
        ));

        let label = match (running, self.closing.is_some()) {
            (true, true) => "CLOSING…",
            (true, false) => "CLOSE GAME",
            _ => "PLAY",
        };
        let icon_gap = 12.0;
        let icon_w = if running { 16.0 } else { 15.0 };
        let lg = p.layout_no_wrap(label.to_owned(), theme::cond(if compact { 24.0 } else { 28.0 }), WHITE);
        let total_w = icon_w + icon_gap + lg.size().x;
        let start_x = slash_rect.center().x - total_w / 2.0;
        let icon_center = egui::pos2(start_x + icon_w / 2.0, slash_rect.center().y);
        let ink = if can || running { WHITE } else { MUTED };
        if running {
            p.rect_filled(
                egui::Rect::from_center_size(icon_center, egui::vec2(14.0, 14.0)),
                2.5,
                ink,
            );
        } else {
            p.add(egui::Shape::convex_polygon(
                vec![
                    icon_center + egui::vec2(-6.0, -9.0),
                    icon_center + egui::vec2(9.0, 0.0),
                    icon_center + egui::vec2(-6.0, 9.0),
                ],
                ink,
                Stroke::NONE,
            ));
        }
        p.galley_with_override_text_color(
            egui::pos2(start_x + icon_w + icon_gap, slash_rect.center().y - lg.size().y / 2.0),
            lg,
            ink,
        );

        let mut resp = resp.on_hover_text(if running {
            "Close the running game."
        } else {
            "Launch the game with your current settings."
        });
        if !blockers.is_empty() {
            resp = resp.on_hover_text(format!("Cannot start: {}", blockers.join("; ")));
        }
        let clicked = (can || running) && resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked();
        if clicked && running {
            self.close_game();
        } else if clicked {
            self.start_game();
        }
    }

    /// Compact inline status strip: GPU, console profile, upscaler, frame gen,
    /// plus an Update badge only when a newer release is available or downloading.
    fn play_status_strip(&mut self, ui: &mut egui::Ui) {
        let gpu = self
            .hw
            .gpu()
            .map(|g| format!("{} ({})", g.name, hw::gib(g.dedicated_vram)))
            .unwrap_or_else(|| "No GPU detected".to_owned());
        let console = self.d.plan.decisions.console.name().to_owned();
        let data = self.d.facts.paths.data_dir.clone();
        let up_raw = self.game_page.current(&data, "upscaler");
        let upscaler = match up_raw.as_str() {
            "dlss" | "fsr" | "dittosr" => {
                let name = if up_raw == "dittosr" {
                    "DittoSR".to_owned()
                } else {
                    up_raw.to_uppercase()
                };
                let mode = self.game_page.current(&data, "upscaler_mode");
                if mode == "default" {
                    name
                } else {
                    format!("{name} {}", title_words(&mode))
                }
            }
            "off" => "Native".to_owned(),
            _ => "Upscaler Auto".to_owned(),
        };
        let fg_raw = self.game_page.current(&data, "frame_generation");
        let fg = if fg_raw == "default" || fg_raw == "off" {
            "FG Off".to_owned()
        } else {
            format!("FG {fg_raw}")
        };

        egui::Frame::new()
            .fill(theme::PANEL)
            .stroke(Stroke::new(1.0, theme::LINE))
            .corner_radius(CornerRadius::same(theme::RADIUS_MD as u8))
            .inner_margin(egui::Margin::symmetric(18, 11))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(10.0, 6.0);
                    let sep = |ui: &mut egui::Ui| {
                        ui.label(RichText::new("·").color(FAINT));
                    };
                    if ui
                        .add(
                            egui::Label::new(RichText::new(&gpu).font(theme::semi(12.5)).color(WHITE))
                                .sense(Sense::click()),
                        )
                        .on_hover_text("View full hardware details in Your PC.")
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        self.tab = Tab::Hardware;
                    }
                    sep(ui);
                    ui.label(RichText::new(console).size(12.5).color(theme::LILAC));
                    sep(ui);
                    if ui
                        .add(
                            egui::Label::new(RichText::new(&upscaler).size(12.5).color(theme::LILAC))
                                .sense(Sense::click()),
                        )
                        .on_hover_text("Change upscaler in Game Settings.")
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        self.tab = Tab::Game;
                    }
                    sep(ui);
                    if ui
                        .add(egui::Label::new(RichText::new(&fg).size(12.5).color(MUTED)).sense(Sense::click()))
                        .on_hover_text("Change frame generation in Game Settings.")
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        self.tab = Tab::Game;
                    }

                    // Update badge only when an update is available or downloading.
                    use crate::update::State as U;
                    match self.updater.state() {
                        U::Available(release) => {
                            let short = release
                                .tag
                                .rsplit('-')
                                .next()
                                .filter(|t| t.starts_with('r'))
                                .unwrap_or(&release.tag)
                                .to_owned();
                            let running = self.game.is_some();
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let resp = theme::pill(ui, &format!("Update {short} available"), theme::BRAND_HOT)
                                    .on_hover_text(format!(
                                        "ReVIve {} is ready. Click to download and update in place.",
                                        release.tag
                                    ));
                                if !running && resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                    self.updater.install(release.clone(), self.wake.clone());
                                }
                            });
                        }
                        U::Downloading { release, done } => {
                            let pct = if release.size == 0 {
                                0.0
                            } else {
                                (done as f32 / release.size as f32) * 100.0
                            };
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                theme::pill(ui, &format!("Updating {pct:.0}%"), YELLOW);
                            });
                        }
                        _ => {}
                    }
                });
            });
    }

    /// Asks the running game to close (its windows get SC_CLOSE, as from their close button); the process tree is ended
    /// if it is still there a few seconds later. A second press ends it at once.
    fn close_game(&mut self) {
        let Some(g) = &self.game else { return };
        if self.closing.is_some() {
            g.cancel();
        } else {
            g.close();
            self.closing = Some(std::time::Instant::now());
            self.message = Some(("Closing the game…".into(), ORANGE));
        }
    }

    /// The size the game starts at, as players say it ("4K", "1440P"): the Game settings'
    /// resolution, else the screen's.
    fn launch_size(&mut self) -> String {
        let data = self.d.facts.paths.data_dir.clone();
        let res = self.game_page.current(&data, "resolution");
        let width = res
            .split('x')
            .next()
            .and_then(|w| w.trim().parse::<u32>().ok())
            .or_else(|| self.hw.monitor.as_ref().map(|m| m.width));
        match width {
            Some(w) if w >= 3800 => "4K".into(),
            Some(w) if w >= 3400 => "UWQHD".into(),
            Some(w) if w >= 2500 => "1440P".into(),
            Some(w) if w >= 1900 => "1080P".into(),
            Some(w) => format!("{w}p"),
            None => "Full Screen".into(),
        }
    }

    /// Clean 2-column quick launch settings: only the everyday essentials.
    fn quick_mini(&mut self, ui: &mut egui::Ui) {
        theme::round_card(ui, |ui| {
            theme::card_title(ui, "Quick launch");
            let u = &mut self.user;
            card_row(ui, "Console profile", "Auto matches your GPU's VRAM", |ui| {
                theme::seg(
                    ui,
                    &mut u.console,
                    &[
                        (ConsoleChoice::Auto, "Auto"),
                        (ConsoleChoice::SeriesX, "Series X"),
                        (ConsoleChoice::SeriesS, "Series S"),
                    ],
                );
            });
            card_row(ui, "Frame-rate cap", "Limits maximum FPS at startup", |ui| {
                theme::seg(
                    ui,
                    &mut u.frame_rate,
                    &[
                        (0, "Menu"),
                        (30, "30"),
                        (40, "40"),
                        (60, "60"),
                        (120, "120"),
                        (240, "240"),
                    ],
                );
            });
            card_row(ui, "Window mode", "Alt+Enter toggles in-game", |ui| {
                theme::seg(
                    ui,
                    &mut u.display_mode,
                    &[
                        (DisplayChoice::Windowed, "Windowed"),
                        (DisplayChoice::Borderless, "Borderless"),
                        (DisplayChoice::Fullscreen, "Fullscreen"),
                    ],
                );
            });
            // Last row without trailing divider.
            ui.horizontal(|ui| {
                ui.set_min_height(40.0);
                ui.vertical(|ui| {
                    ui.add_space(4.0);
                    ui.label(RichText::new("DualSense triggers").font(theme::semi(13.5)).color(WHITE));
                    ui.label(
                        RichText::new("Adaptive triggers over USB and Bluetooth")
                            .size(12.0)
                            .color(MUTED),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    theme::seg(
                        ui,
                        &mut u.ds_triggers,
                        &[(Pick::Game, "Menu"), (Pick::On, "On"), (Pick::Off, "Off")],
                    );
                });
            });
        });
    }

    /// Right bento card: one-click optimization presets + tucked desktop shortcut, logs, and settings links.
    fn play_presets_card(&mut self, ui: &mut egui::Ui) {
        let running = self.game.is_some();
        let blockers = session::launch_blockers(&self.d);
        let can_shortcut = blockers.is_empty();
        let flash_for = |which: &str| {
            self.applied
                .filter(|(k, _, _)| *k == which)
                .map(|(_, at, n)| (at.elapsed().as_secs_f32() / APPLIED_FOR, n))
                .filter(|(t, _)| *t < 1.0)
        };
        let rec_flash = flash_for("recommended");
        let best_flash = flash_for("best");
        let shortcut_flash = self
            .shortcut_created
            .map(|at| at.elapsed().as_secs_f32() / APPLIED_FOR)
            .filter(|t| *t < 1.0);

        theme::round_card(ui, |ui| {
            theme::card_title(ui, "Presets & tools");

            let rec_done = rec_flash.map_or(String::new(), |(_, n)| {
                if n == 0 {
                    "✔ Already set to Recommended".to_owned()
                } else {
                    format!("✔ Applied Recommended ({n} changed)")
                }
            });
            if preset_tile(
                ui,
                "Recommended for your PC",
                "Auto-tunes resolution, upscaling, and VRAM for your GPU",
                &rec_done,
                !running,
                rec_flash.map(|(t, _)| t),
            )
            .on_hover_text(crate::recommend::explain(&self.hw))
            .clicked()
            {
                let n = self.apply_recommended();
                self.applied = Some(("recommended", std::time::Instant::now(), n));
            }

            ui.add_space(8.0);

            let best_done = best_flash.map_or(String::new(), |(_, n)| {
                if n == 0 {
                    "✔ Already set to Best preset".to_owned()
                } else {
                    format!("✔ Applied Best preset ({n} changed)")
                }
            });
            if preset_tile(
                ui,
                "Best: Looks + FPS",
                "Ultra Quality upscaling, sharp image, low latency, no FG",
                &best_done,
                !running,
                best_flash.map(|(t, _)| t),
            )
            .on_hover_text(
                "FSR Ultra Quality (DLSS on NVIDIA), sharpening 0.3, no frame generation, Reflex on NVIDIA \
                 (Anti-Lag 2 off on AMD: it lowers the frame rate here), full textures. Saved on next launch.",
            )
            .clicked()
            {
                let n = self.apply_best();
                self.applied = Some(("best", std::time::Instant::now(), n));
            }

            ui.add_space(14.0);
            theme::row_line(ui);
            ui.add_space(12.0);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
                let mut sc = utility_flash_button(
                    ui,
                    "Direct shortcut",
                    "✔ Created on Desktop",
                    can_shortcut,
                    shortcut_flash,
                )
                .on_hover_text(
                    "Saves current settings and creates a Desktop shortcut that launches the game directly.",
                );
                if !can_shortcut {
                    sc = sc.on_hover_text(format!("Cannot create shortcut: {}", blockers.join("; ")));
                }
                if can_shortcut && sc.clicked() {
                    self.create_desktop_shortcut();
                }

                if ui
                    .add(theme::ghost("Open logs"))
                    .on_hover_text("Open the run logs folder in Explorer.")
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    let logs = crate::state::logs_dir();
                    let _ = std::fs::create_dir_all(&logs);
                    if let Err(e) = std::process::Command::new("explorer.exe").arg(&logs).spawn() {
                        self.message = Some((format!("Could not open {}: {e}", logs.display()), ORANGE));
                    }
                }

                if ui
                    .add(theme::ghost("Game Settings →"))
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    self.tab = Tab::Game;
                }
            });
        });
    }

    /// Advanced: launch overrides and paths up front; raw environment variables,
    /// diagnostics, and command inspection tucked under a collapsible Power-User section.
    fn advanced_page(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("advanced")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.quick_card(ui);
                self.paths_fold(ui);
                let has_extra = !self.user.extra_env.is_empty() || self.user.log_level.is_some();
                let extra_n = self.user.extra_env.len();
                let summary = if extra_n > 0 {
                    format!("{extra_n} custom var{} active", if extra_n == 1 { "" } else { "s" })
                } else if let Some(lvl) = &self.user.log_level {
                    format!("log {lvl}")
                } else {
                    "Env vars, diagnostics, command".to_owned()
                };
                fold(
                    ui,
                    "fold-power-user",
                    "Power-User & Diagnostics",
                    &summary,
                    has_extra,
                    false,
                    |ui| {
                        self.extra_card(ui);
                        self.diagnostics_fold(ui);
                        self.variables_card(ui);
                        self.command_card(ui);
                        self.system_fold(ui);
                    },
                );
            });
    }

    /// What needs a look before or after a start: what blocks it, the plan's warnings, this
    /// PC's, the last exit, and the game's output.
    fn launch_bar(&mut self, ui: &mut egui::Ui) {
        let blockers = session::launch_blockers(&self.d);
        let running = self.game.is_some();
        let first = !self.cache_filled();
        let pc = crate::recommend::pc_warnings(&self.hw);
        let anything = !blockers.is_empty()
            || !self.d.plan.warnings.is_empty()
            || !pc.is_empty()
            || !self.game_log.is_empty()
            || self.game_exit.is_some()
            || (first && !running);
        if !anything {
            return;
        }
        theme::card(ui, |ui| {
            for b in &blockers {
                ui.add(egui::Label::new(RichText::new(format!("✖ cannot start: {b}")).color(RED)).wrap());
            }
            if first && !running {
                ui.add(
                    egui::Label::new(
                        RichText::new(
                            "● First start: every pipeline is compiled before you can play (5-15 min, the counter at \
                             the top of the game's window). Leave it running.",
                        )
                        .color(ORANGE),
                    )
                    .wrap(),
                );
            }
            for w in &pc {
                ui.add(egui::Label::new(RichText::new(format!("⚠ {w}")).color(YELLOW)).wrap());
            }
            if let Some(code) = self.game_exit {
                ui.label(
                    RichText::new(format!("Last exit {}", exit_text(code)))
                        .small()
                        .color(if code == Some(0) { GREEN } else { ORANGE }),
                );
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
                    if ui
                        .add(theme::small("Copy"))
                        .on_hover_text("Copy the whole output")
                        .clicked()
                    {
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
        let console_res = match (self.user.console, d.console_arg) {
            (ConsoleChoice::Auto, None) if self.d.facts.start.contains_key("console") => {
                format!("{} (the game menu's choice)", d.console.name())
            }
            _ => d.console.name().to_owned(),
        };
        let budget_res = match d.stream_budget {
            Some(mb) => format!("--stream-budget {mb}"),
            None if self.user.stream_budget == BudgetChoice::Auto
                && self.d.facts.start.contains_key("stream_budget") =>
            {
                "the game menu's start option".to_owned()
            }
            None => format!("the console's own ({} MB)", d.console.own_stream_budget()),
        };
        let u = &mut self.user;
        theme::card(ui, |ui| {
            theme::heading(ui, "Quick settings");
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
            setting_row(ui, "Stream budget", |ui| {
                segmented(
                    ui,
                    &mut u.stream_budget,
                    &BudgetChoice::ALL,
                    BudgetChoice::label,
                    BudgetChoice::hint,
                );
                if u.stream_budget == BudgetChoice::Custom {
                    ui.add_space(6.0);
                    ui.add(
                        egui::DragValue::new(&mut u.stream_budget_mb)
                            .range(500..=6236)
                            .speed(50.0)
                            .suffix(" MB"),
                    );
                }
                resolved(ui, budget_res);
            });
            setting_row(ui, "Frame-rate cap", |ui| {
                segmented(ui, &mut u.frame_rate, &FRAME_RATES, frame_rate_label, |r| {
                    if r == 0 {
                        "VICTORYX_FRAME_RATE not set: the cap chosen in the game menu (F10)."
                    } else {
                        "VICTORYX_FRAME_RATE: wins over the game menu's cap. 60 by default."
                    }
                });
            });
            setting_row(ui, "Intro", |ui| {
                switch(ui, &mut u.intro_video, "Keep the game's intro video").on_hover_text(
                    "Off: the title gets -skipToIIS, as the default start passes it. VICTORYX_SKIP_INTRO is never set: runs \
                     with it froze the card after the world loaded.",
                );
            });
            setting_row(ui, "Window", |ui| {
                segmented(
                    ui,
                    &mut u.display_mode,
                    &DisplayChoice::ALL,
                    DisplayChoice::label,
                    |c| match c {
                        DisplayChoice::Game => "Not set: as the game menu (F10) left it; Alt+Enter switches in game.",
                        _ => "VICTORYX_DISPLAY_MODE at the start.",
                    },
                );
            });
            setting_row(ui, "Perf overlay", |ui| {
                segmented(ui, &mut u.perf_overlay, &Pick::ALL, Pick::label, |p| match p {
                    Pick::Game => "Not set: the game menu's start option (F10). F9 shows it in game.",
                    _ => "VICTORYX_PERF_OVERLAY: the performance panel from the start.",
                });
            });
            // Input apart from the picture: a gap, as between the menu's groups.
            ui.add_space(12.0);
            setting_row(ui, "Button prompts", |ui| {
                segmented(
                    ui,
                    &mut u.prompts,
                    &PromptsChoice::ALL,
                    PromptsChoice::label,
                    |p| match p {
                        PromptsChoice::Game => "Not set: the game menu's start option (F10).",
                        PromptsChoice::Auto => {
                            "Key caps without a pad, PlayStation symbols with a DualSense, else Xbox (the default)."
                        }
                        _ => "VICTORYX_PROMPTS: these pictures whatever is plugged in.",
                    },
                );
            });
            setting_row(ui, "DualSense", |ui| {
                segmented(ui, &mut u.ds_triggers, &Pick::ALL, Pick::label, |p| match p {
                    Pick::Game => "Not set: the game menu's start option (F10).",
                    Pick::On => "VICTORYX_DS_TRIGGERS=1: adaptive triggers over USB and Bluetooth (the default).",
                    Pick::Off => "VICTORYX_DS_TRIGGERS=0",
                });
                resolved(ui, "adaptive triggers");
            });
            setting_row(ui, "Mods", |ui| {
                switch(ui, &mut u.trainer, "Trainer page (VICTORYX_TRAINER)").on_hover_text(
                    "Mod menus (Z-ROX) get the controller page they share, and controller input in their menu is \
                     held back from the game. On by default.",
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
            });
            // The buttons on a row of their own: beside the heading they ran over it in a narrow window.
            ui.horizontal(|ui| {
                paste = ui
                    .add(theme::button("Paste"))
                    .on_hover_text(
                        "Add the clipboard's lines at the end; a variable already in the list is replaced in \
                         place. Takes NAME=value, set NAME=value, $env:NAME=\"value\" and PowerShell's \
                         @{NAME='value'}. Ctrl+V in the box works too.",
                    )
                    .clicked();
                copy = ui
                    .add_enabled(has_text, theme::button("Copy"))
                    .on_hover_text("Copy every line")
                    .clicked();
                if can_undo {
                    undo = ui.add(theme::button("Undo clear")).clicked();
                } else {
                    clear = ui
                        .add_enabled(has_text, theme::button("Clear"))
                        .on_hover_text("Remove every line (Undo brings them back)")
                        .clicked();
                }
            });
            ui.add(
                egui::Label::new(
                    RichText::new(
                        "Extra variables, one NAME=value per line, as if set before the game starts: they win over \
                         everything. Start a line with # to switch it off.",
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
                    .hint_text("VICTORYX_HDR=1\n# VICTORYX_LOG=debug      (switched off)"),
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

    fn paths_body(&mut self, ui: &mut egui::Ui, checks: &[Check; 5]) {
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
            "Runtime revive-runtime.exe",
            &mut self.user.runtime_exe,
            disc_rt.as_ref(),
            false,
            Some(("revive-runtime.exe", &["exe"])),
        );
        ui.horizontal(|ui| {
            check_label(ui, &checks[1]);
            if self.runtimes.len() > 1 {
                egui::ComboBox::from_id_salt("rt-list")
                    .width(90.0)
                    .selected_text("found…")
                    .show_ui(ui, |ui| {
                        for r in self.runtimes.clone() {
                            if theme::option(ui, p.runtime_exe.as_ref() == Some(&r), r.display().to_string()).clicked()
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

        let beside = p.workdir();
        let disc_ffx = settings::discover_fidelityfx(beside.as_deref());
        path_row(
            ui,
            "FidelityFX folder (VICTORYX_FSR_PATH)",
            &mut self.user.fidelityfx_dir,
            disc_ffx.as_ref(),
            true,
            None,
        );
        check_label(ui, &checks[2]);
        ui.add_space(4.0);

        if self.hw.gpu().is_some_and(|g| g.vendor_id == crate::hw::VENDOR_NVIDIA) {
            let disc_dlss = settings::discover_dlss(beside.as_deref());
            path_row(
                ui,
                "DLSS folder (VICTORYX_DLSS_PATH)",
                &mut self.user.dlss_dir,
                disc_dlss.as_ref(),
                true,
                None,
            );
            check_label(ui, &check_dlss(p.dlss_dir.as_deref()).0);
            ui.add(
                egui::Label::new(
                    RichText::new(
                        "NVIDIA's nvngx_dlss.dll (and nvngx_dlssg.dll for its frame generation) in a dlss folder \
                         beside revive-runtime.exe. ReVIve ships nothing of NVIDIA's.",
                    )
                    .small()
                    .color(FAINT),
                )
                .wrap(),
            );
            ui.add_space(4.0);
        }

        let default_data = settings::default_data_dir();
        path_row(
            ui,
            "Data folder: saves and settings (VICTORYX_DATA_DIR)",
            &mut self.user.game_data_dir,
            Some(&default_data),
            true,
            None,
        );
        check_label(ui, &checks[3]);
        ui.add_space(4.0);

        let default_cache = settings::default_cache_dir();
        path_row(
            ui,
            "Cache folder (VICTORYX_CACHE_DIR)",
            &mut self.user.game_cache_dir,
            Some(&default_cache),
            true,
            None,
        );
        check_label(ui, &checks[4]);
    }

    fn diagnostics_fold(&mut self, ui: &mut egui::Ui) {
        let u = &mut self.user;
        let summary = format!("log {}", u.log_level.as_deref().unwrap_or("default"));
        fold(ui, "fold-diag", "Diagnostics", &summary, false, false, |ui| {
            egui::Grid::new("adv-grid")
                .num_columns(2)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    ui.label(RichText::new("VICTORYX_LOG").monospace().color(MUTED));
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
        summary.push(d.console.name().to_owned());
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
                            format!("{} ({}, {})", g.name, g.family.label(), hw::gib(g.dedicated_vram)),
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
                    row(ui, "RAM", hw::gib(hw_.memory.total_bytes));
                    if let Some(m) = hw_.monitor {
                        row(ui, "Monitor", format!("{}x{} @ {} Hz", m.width, m.height, m.refresh_hz));
                    }
                    row(ui, "Console", d.console.name().to_owned());
                    row(
                        ui,
                        "Stream budget",
                        d.stream_budget
                            .map_or("the console's own".into(), |mb| format!("{mb} MB")),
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
                        .add(theme::button("Copy all"))
                        .on_hover_text("Every NAME=value line and the command")
                        .clicked();
                });
            });
            ui.horizontal(|ui| {
                let w = (ui.available_width() - 190.0).max(120.0);
                ui.add(
                    egui::TextEdit::singleline(var_filter)
                        .hint_text("Filter: name, value, group or why")
                        .desired_width(w),
                );
                if !var_filter.is_empty() && ui.small_button("✖").on_hover_text("Clear the filter").clicked() {
                    var_filter.clear();
                }
                if ui
                    .add(theme::small("Expand"))
                    .on_hover_text("Open every group")
                    .clicked()
                {
                    set_all = Some(true);
                }
                if ui
                    .add(theme::small("Collapse"))
                    .on_hover_text("Close every group")
                    .clicked()
                {
                    set_all = Some(false);
                }
            });
            ui.add(
                egui::Label::new(
                    RichText::new(format!(
                        "Every inherited {}* is cleared, so only the launcher's own choices apply. Hover a row for why. Yellow: \
                         set by your test switches.",
                        crate::profile::PREFIX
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
                let title = if *g == "extra" { "extra (your test switches)" } else { g };
                let head = ui
                    .horizontal(|ui| {
                        let arrow = if open { "▾" } else { "▸" };
                        let r = ui.add(
                            egui::Label::new(
                                RichText::new(format!("{arrow} {title}"))
                                    .font(theme::semi(13.5))
                                    .color(WHITE),
                            )
                            .sense(Sense::click()),
                        );
                        let count = if filter.is_empty() {
                            rows.len().to_string()
                        } else {
                            format!("{} of {}", shown.len(), rows.len())
                        };
                        ui.label(RichText::new(count).small().color(FAINT));
                        r
                    })
                    .inner;
                if head.clicked() && filter.is_empty() {
                    st.toggle(ui);
                }
                st.store(ui.ctx());
                if open {
                    egui::Frame::new()
                        .fill(theme::shade(110))
                        .inner_margin(egui::Margin::symmetric(8, 4))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            egui::Grid::new(("env", *g))
                                .num_columns(2)
                                .spacing([10.0, 1.0])
                                .show(ui, |ui| {
                                    for r in &shown {
                                        let mine = r.why.starts_with("your extra variable");
                                        let why = format!("[{}] {}", r.group, r.why);
                                        ui.label(RichText::new(&r.name).monospace().color(LABEL))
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
        let line = self.d.plan.command();
        let blockers = session::launch_blockers(&self.d);
        let can_shortcut = blockers.is_empty();
        let mut copy = false;
        let mut make_shortcut = false;
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                theme::heading(ui, "Command");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    copy = ui.add(theme::button("Copy")).clicked();
                    make_shortcut = ui
                        .add_enabled(can_shortcut, theme::button("Desktop shortcut"))
                        .on_hover_text(
                            "Saves your current settings and creates a Desktop shortcut that starts the game directly \
                             without opening the launcher.",
                        )
                        .on_disabled_hover_text(format!("Cannot create shortcut: {}", blockers.join("; ")))
                        .clicked();
                });
            });
            ui.add(egui::Label::new(RichText::new(&line).monospace().color(WHITE)).wrap());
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
        if make_shortcut {
            self.create_desktop_shortcut();
        }
    }
}

// ---------------------------------------------------------------------------
// The other pages.

impl LauncherApp {
    fn first_start_page(&mut self, ui: &mut egui::Ui) {
        let filled = self.cache_filled();
        let cache = self.d.facts.paths.cache_dir.clone();
        egui::ScrollArea::vertical()
            .id_salt("first-start")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                theme::card(ui, |ui| {
                    theme::heading(ui, "First-start pipeline compilation");
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "On your first launch, the runtime compiles shader pipelines for your GPU and stores them \
                                 in its cache. A progress counter appears at the top of the game window for 5-15 minutes. \
                                 Leave it running until finished; future starts load in seconds.",
                            )
                            .color(WHITE),
                        )
                        .wrap(),
                    );
                    ui.add_space(6.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "Pipelines automatically recompile after a GPU driver update or a new ReVIve release.",
                            )
                            .size(12.5)
                            .color(MUTED),
                        )
                        .wrap(),
                    );
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Cache status").font(theme::semi(13.0)).color(MUTED));
                        if filled {
                            chip(ui, "✔ Pipelines cached", GREEN, false);
                        } else {
                            chip(ui, "● Empty (first start will compile)", ORANGE, false);
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.add(theme::small("Open cache folder")).clicked() {
                                let _ = std::fs::create_dir_all(&cache);
                                if let Err(e) = std::process::Command::new("explorer.exe").arg(&cache).spawn() {
                                    self.message = Some((format!("Could not open {}: {e}", cache.display()), ORANGE));
                                }
                            }
                        });
                    });
                    ui.label(
                        RichText::new(cache.display().to_string())
                            .small()
                            .monospace()
                            .color(FAINT),
                    );
                });

                let open_tools = self.rebuild_confirm || self.copying();
                fold(
                    ui,
                    "fold-cache-tools",
                    "Manual Cache & Migration Tools",
                    "Rebuild pipelines, import cache or saves",
                    open_tools,
                    false,
                    |ui| {
                        self.rebuild_card(ui, filled);
                        ui.add_space(14.0);
                        theme::row_line(ui);
                        ui.add_space(14.0);
                        self.cache_import_card(ui);
                        ui.add_space(14.0);
                        theme::row_line(ui);
                        ui.add_space(14.0);
                        theme::heading(ui, "Import saves and settings");
                        let has = crate::gamedata::has_saves(&self.d.facts.paths.data_dir);
                        ui.add(
                            egui::Label::new(
                                RichText::new(if has {
                                    "ReVIve's data folder already has saves. Importing again replaces files with the same names."
                                } else {
                                    "No saves found yet. You can copy saves, settings, and controls from an earlier install."
                                })
                                .size(12.5)
                                .color(MUTED),
                            )
                            .wrap(),
                        );
                        ui.add_space(6.0);
                        if ui
                            .add_enabled(
                                !self.copying() && self.game.is_none(),
                                theme::button("Import saves & settings…"),
                            )
                            .clicked()
                        {
                            self.import_offer = true;
                        }
                        ui.label(
                            RichText::new(self.d.facts.paths.data_dir.display().to_string())
                                .small()
                                .monospace()
                                .color(FAINT),
                        );
                    },
                );
            });
    }

    /// Rebuild the pipelines: the cache's shaders and pipelines are deleted, the next
    /// start compiles them all again. Asked once more before anything is deleted.
    fn rebuild_card(&mut self, ui: &mut egui::Ui, filled: bool) {
        theme::heading(ui, "Rebuild the pipelines");
        ui.add(
            egui::Label::new(
                RichText::new(
                    "Every start already warms the pipelines from the cache (the short counter before you can play). \
                     If the game stutters, shows broken shaders or crashes while compiling, rebuild them: ReVIve's \
                     compiled shaders and pipelines are deleted and the next start compiles all of them again \
                     (5 to 15 minutes). Saves, settings and the streaming cache are not touched.",
                )
                .color(MUTED),
            )
            .wrap(),
        );
        ui.add_space(4.0);
        let can = !self.copying() && self.game.is_none();
        if !self.rebuild_confirm {
            if ui
                .add_enabled(can && filled, theme::button("Rebuild pipelines…"))
                .on_disabled_hover_text(if filled {
                    "Close the game (and wait for the copy) first."
                } else {
                    "The cache has no pipelines: the next start compiles them all anyway."
                })
                .clicked()
            {
                self.rebuild_confirm = true;
            }
            return;
        }
        ui.label(
            RichText::new(
                "Delete the compiled shaders and pipelines? The next start takes 5 to 15 minutes. This cannot be undone.",
            )
            .color(YELLOW),
        );
        ui.horizontal(|ui| {
            if ui
                .add_enabled(can, theme::button_in("Delete and rebuild", RED))
                .clicked()
            {
                self.rebuild_confirm = false;
                let cache = self.d.facts.paths.cache_dir.clone();
                self.message = Some(match crate::gamedata::clear_compiled(&cache) {
                    Ok(_) => (
                        "Pipelines deleted: the next start compiles them all again (5-15 min, the counter at the top \
                         of the game's window)."
                            .to_owned(),
                        GREEN,
                    ),
                    Err(e) => (format!("Pipelines not deleted: {e}"), RED),
                });
                self.rederive();
            }
            if ui.add(theme::button("Cancel")).clicked() {
                self.rebuild_confirm = false;
            }
        });
    }

    /// Import an existing cache: its compiled pipelines into the runtime's cache.
    fn cache_import_card(&mut self, ui: &mut egui::Ui) {
        theme::heading(ui, "Import an existing cache");
        ui.add(
            egui::Label::new(
                RichText::new(
                    "Played with an earlier install on this PC? Its cache folder holds the pipelines it compiled. \
                     Copied into ReVIve's cache, the first start loads them instead of compiling most of them again. \
                     Pipelines of another runtime build or another graphics driver are compiled again by the runtime, \
                     so nothing breaks when they do not match. Files already in ReVIve's cache are replaced.",
                )
                .color(MUTED),
            )
            .wrap(),
        );
        ui.add_space(4.0);
        let root = self.install_folder_row(ui);
        let cache = self.d.facts.paths.cache_dir.clone();
        let items = root
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|r| crate::gamedata::cache_import(r, &cache));
        if let (Ok(_), Err(e)) = (&root, &items) {
            check_label(ui, &Check::Bad(e.clone()));
        }
        ui.add_space(4.0);
        let can = items.is_ok() && !self.copying() && self.game.is_none();
        let go = ui
            .horizontal(|ui| {
                ui.add_enabled(
                    can,
                    theme::primary("Import cache", 18.0).min_size(egui::vec2(170.0, 32.0)),
                )
                .on_disabled_hover_text("Pick an earlier install that has a cache folder, and close the game.")
                .on_hover_text(format!("Copies its cache\\ into {}", cache.display()))
                .clicked()
            })
            .inner;
        if go && let Ok(items) = items {
            self.start_copy("the cache", items);
        }
        self.copy_progress(ui);
    }

    fn contact_page(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("contact")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                theme::card(ui, |ui| {
                    theme::heading(ui, "Contact");
                    ui.label(
                        RichText::new("Community chat, updates, new builds and help are on Fluxer and Telegram.")
                            .color(MUTED),
                    );
                    ui.add_space(6.0);
                    egui::Grid::new("contact-links")
                        .num_columns(3)
                        .spacing([12.0, 8.0])
                        .show(ui, |ui| {
                            for (what, url) in [
                                ("Community server (Fluxer)", settings::FLUXER_COMMUNITY),
                                ("Updates channel (Telegram)", settings::TELEGRAM_CHANNEL),
                            ] {
                                ui.label(RichText::new(what).color(LABEL));
                                ui.label(RichText::new(url).monospace().color(WHITE));
                                ui.horizontal(|ui| {
                                    if ui.add(theme::button("Open")).clicked() {
                                        self.open_link(url);
                                    }
                                    if ui.add(theme::button("Copy")).clicked() {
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
                        let logs = crate::state::logs_dir();
                        ui.label(RichText::new(logs.display().to_string()).monospace().color(FAINT));
                        if ui.add(theme::button("Open logs folder")).clicked()
                            && let Err(e) = std::process::Command::new("explorer.exe").arg(&logs).spawn()
                        {
                            self.message = Some((format!("Could not open {}: {e}", logs.display()), ORANGE));
                        }
                    });
                    ui.add_space(4.0);
                    if ui.add(theme::button("Show the walkthrough again")).clicked() {
                        self.guide = Some(0);
                    }
                });
            });
    }

    fn open_link(&mut self, url: &str) {
        if let Err(e) = settings::open_in_browser(url) {
            self.message = Some((
                format!("Could not open the browser ({e}): open {url} yourself."),
                ORANGE,
            ));
        }
    }

    // --- The first run's import ---------------------------------------------

    /// No saves in the data folder yet: take those of a earlier install the user picks.
    fn import_window(&mut self, ctx: &egui::Context) {
        if !self.import_offer {
            return;
        }
        let mut close = false;
        let mut start: Option<Vec<CopyItem>> = None;
        let shown = egui::Window::new("Bring your saves?")
            .id(egui::Id::unique("import-offer"))
            .title_bar(false)
            .frame(theme::dialog_frame(ctx))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(560.0)
            .show(ctx, |ui| {
                ui.set_width(560.0);
                theme::dialog_title(ui, "Bring your saves?");
                guide_text(
                    ui,
                    "ReVIve keeps the game's saves and settings in a folder of its own, and it has none yet. If \
                     you played with an earlier install, its saves, storage, game settings, menu options and \
                     controls.ini can be copied over: that folder itself is left as it is.",
                );
                let data = self.d.facts.paths.data_dir.clone();
                let runtime_dir = self.d.facts.paths.workdir();
                let cache = self.d.facts.paths.cache_dir.clone();
                let root = self.install_folder_row(ui);
                let has_cache = root.as_ref().is_ok_and(|r| r.join("cache").is_dir());
                ui.add_enabled_ui(has_cache, |ui| {
                    switch(
                        ui,
                        &mut self.import_cache,
                        "Its cache too (the pipelines it compiled: a shorter first start)",
                    );
                });
                let items = root.as_ref().map_err(Clone::clone).and_then(|r| {
                    crate::gamedata::saves_import(
                        r,
                        &data,
                        runtime_dir.as_deref(),
                        (self.import_cache && has_cache).then_some(cache.as_path()),
                    )
                });
                match &items {
                    Ok(list) => {
                        let names: Vec<String> = list
                            .iter()
                            .filter_map(|i| i.from.file_name().map(|n| n.to_string_lossy().into_owned()))
                            .collect();
                        ui.label(
                            RichText::new(format!("copies: {}", names.join(", ")))
                                .small()
                                .color(MUTED),
                        );
                    }
                    Err(e) if root.is_ok() => check_label(ui, &Check::Bad(e.clone())),
                    Err(_) => {}
                }
                if runtime_dir.is_none() {
                    ui.label(
                        RichText::new(
                            "No runtime found yet: controls.ini is left out (it goes beside revive-runtime.exe).",
                        )
                        .small()
                        .color(YELLOW),
                    );
                }
                self.copy_progress(ui);
                ui.add_space(8.0);
                ui.separator();
                ui.horizontal(|ui| {
                    if ui
                        .add(theme::button("No, start fresh"))
                        .on_hover_text("Not asked again; the First start page offers it later.")
                        .clicked()
                    {
                        close = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let can = items.as_ref().is_ok_and(|l| !l.is_empty()) && !self.copying() && self.game.is_none();
                        if ui
                            .add_enabled(can, theme::primary("Import", 17.0).min_size(egui::vec2(110.0, 28.0)))
                            .clicked()
                            && let Ok(l) = &items
                        {
                            start = Some(l.clone());
                        }
                    });
                });
            });
        let _ = shown;
        if let Some(items) = start {
            self.start_copy("saves and settings", items);
            self.import_started = true;
            self.user.import_offer_answered = true;
        }
        // Closed once its copy has finished (the result goes to the status bar).
        if close || (self.import_started && self.copy.is_none()) {
            self.import_offer = false;
            self.import_started = false;
            self.user.import_offer_answered = true;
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
        let title = format!("Getting started · {} of {GUIDE_PAGES}", page + 1);
        let shown = egui::Window::new(title.as_str())
            .id(egui::Id::unique("walkthrough"))
            .title_bar(false)
            .frame(theme::dialog_frame(ctx))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(540.0)
            .show(ctx, |ui| {
                ui.set_width(540.0);
                theme::dialog_title(ui, &title);
                match page {
                    0 => self.guide_welcome(ui),
                    1 => self.guide_paths(ui),
                    GUIDE_FIRST_START => self.guide_first_start(ui),
                    3 => self.guide_settings(ui),
                    _ => self.guide_play(ui),
                }
                ui.add_space(10.0);
                ui.separator();
                ui.horizontal(|ui| {
                    if ui
                        .add(theme::button("Close"))
                        .on_hover_text("Open it again with Guide, top right.")
                        .clicked()
                    {
                        close = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let last = page + 1 == GUIDE_PAGES;
                        let label = if last { "Done" } else { "Next ▶" };
                        if ui
                            .add(theme::primary(label, 17.0).min_size(egui::vec2(110.0, 28.0)))
                            .clicked()
                        {
                            if last {
                                close = true;
                            } else {
                                go = Some(page + 1);
                            }
                        }
                        if page > 0 && ui.add(theme::button("◀ Back")).clicked() {
                            go = Some(page - 1);
                        }
                    });
                });
            });
        let _ = shown;
        if close {
            self.guide = None;
            self.user.walkthrough_seen = true;
        } else if let Some(p) = go {
            self.guide = Some(p);
        }
    }

    fn guide_welcome(&mut self, ui: &mut egui::Ui) {
        theme::heading(ui, "Welcome to Project ReVIve");
        guide_text(
            ui,
            "ReVIve runs your Xbox Series dump of the game on this PC with the ReVIve runtime (revive-runtime.exe, next to \
             this launcher). The launcher finds your files, picks the console and memory settings for your graphics \
             card, and starts the game the known-stable way.",
        );
        guide_text(
            ui,
            "Four short steps: your paths, the first start, the settings, and playing.",
        );
    }

    fn guide_paths(&mut self, ui: &mut egui::Ui) {
        theme::heading(ui, "1 · Your paths");
        guide_text(
            ui,
            "ReVIve needs your dump's game_scarlett_master.exe and the runtime (revive-runtime.exe, next to this \
             launcher). Most are found by themselves; a red line below needs you to pick it.",
        );
        ui.add_space(4.0);
        for (what, c) in ["Game", "Runtime", "FidelityFX (FSR)", "Saves and settings", "Cache"]
            .into_iter()
            .zip(self.path_checks())
        {
            ui.horizontal(|ui| {
                ui.label(RichText::new(what).color(LABEL));
                check_label(ui, &c);
            });
        }
        ui.add_space(4.0);
        if ui.add(theme::button("Open Paths")).clicked() {
            self.reveal_paths = true;
            self.tab = Tab::Advanced;
        }
    }

    fn guide_first_start(&mut self, ui: &mut egui::Ui) {
        theme::heading(ui, "2 · The first start");
        guide_text(
            ui,
            "At its first start the game compiles every shader pipeline for your graphics card: a counter runs at \
             the top of its window and your input waits until it is done. On an empty cache that is 5 to 15 \
             minutes. Leave it running; later starts take moments.",
        );
        guide_text(
            ui,
            "It happens again after a graphics driver update or a new ReVIve build. Already played with an earlier install? The First \
             start page imports its cache, which can save most of that wait.",
        );
        ui.add_space(4.0);
        if self.cache_filled() {
            ui.label(RichText::new("✔ The cache holds pipelines from an earlier start.").color(GREEN));
        } else {
            ui.label(RichText::new("● The cache is empty: the next start compiles them all.").color(ORANGE));
        }
        if ui.add(theme::button("Open the First start page")).clicked() {
            self.tab = Tab::FirstStart;
        }
    }

    fn guide_settings(&mut self, ui: &mut egui::Ui) {
        theme::heading(ui, "3 · Settings");
        guide_text(
            ui,
            "The defaults are the known-stable start, the combination known to run \
             well. The console and the stream budget follow your card. Change them any time on the Launch page; the \
             picture (upscaler, frame generation, quality) is set in the game's menu, F10.",
        );
        ui.add_space(4.0);
        let u = &self.user;
        let rows = [
            (
                "Console: auto",
                u.console == ConsoleChoice::Auto,
                "Series S on a card under 12 GB",
            ),
            (
                "Stream budget: auto",
                u.stream_budget == BudgetChoice::Auto,
                "lower on a card with less memory",
            ),
            ("Frame-rate cap: 60", u.frame_rate == 60, "the default"),
            ("Intro video: skipped", !u.intro_video, "straight to the game"),
        ];
        for (what, ok, why) in rows {
            ui.horizontal(|ui| {
                ui.label(RichText::new(if ok { "✔" } else { "○" }).color(if ok { GREEN } else { ORANGE }));
                ui.label(RichText::new(what).color(WHITE));
                ui.label(RichText::new(why).small().color(FAINT));
            });
        }
        ui.add_space(4.0);
        if ui.add(theme::button("Use these settings")).clicked() {
            let d = UserSettings::default();
            let u = &mut self.user;
            u.console = d.console;
            u.stream_budget = d.stream_budget;
            u.frame_rate = d.frame_rate;
            u.intro_video = d.intro_video;
            u.trainer = d.trainer;
            u.ds_triggers = d.ds_triggers;
            u.prompts = d.prompts;
        }
    }

    fn guide_play(&mut self, ui: &mut egui::Ui) {
        theme::heading(ui, "4 · Play");
        guide_text(
            ui,
            "Press LAUNCH on the Launch page. In the game, F10 opens its settings menu and F9 the performance panel.",
        );
        guide_text(
            ui,
            "Something wrong? Each run's log is in the logs folder: send the newest with your build number \
             (top right). Updates, new builds and help: the Contact tab.",
        );
        ui.add_space(4.0);
        if ui.add(theme::button("Open Contact")).clicked() {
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
                            again = ui.add(theme::button("Detect again")).clicked();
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

// ---------------------------------------------------------------------------
// Fix problems.

impl LauncherApp {
    fn problems_page(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("problems")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                theme::card(ui, |ui| {
                    theme::heading(ui, "Common fixes");
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "Pick a workaround if you hit one of these symptoms. Changes apply on next launch; leave others at default.",
                            )
                            .size(12.5)
                            .color(MUTED),
                        )
                        .wrap(),
                    );
                    ui.add_space(10.0);
                    let common: Vec<&'static crate::problems::Fix> =
                        crate::problems::FIXES.iter().filter(|f| !f.expert).collect();
                    for (idx, fix) in common.iter().enumerate() {
                        self.fix_row(ui, fix, idx + 1 < common.len());
                    }
                });

                theme::card(ui, |ui| {
                    theme::heading(ui, "Report a problem");
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "Creates a single zip with recent run logs, settings, and hardware info (with your username and PC name removed).",
                            )
                            .size(12.5)
                            .color(MUTED),
                        )
                        .wrap(),
                    );
                    ui.add_space(10.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui.add(theme::primary("Zip logs for a report", 16.0)).clicked() {
                            self.zip_report();
                        }
                        let logs = crate::state::logs_dir();
                        if ui.add(theme::button("Open logs folder")).clicked()
                            && let Err(e) = std::process::Command::new("explorer.exe").arg(&logs).spawn()
                        {
                            self.message = Some((format!("Could not open {}: {e}", logs.display()), ORANGE));
                        }
                        let n = crate::problems::active_count(&self.user);
                        if ui
                            .add_enabled(n > 0, theme::ghost("Reset all fixes"))
                            .on_hover_text("Reset every fix back to its default.")
                            .clicked()
                        {
                            self.user.fixes.clear();
                            self.message = Some(("Every fix is back to its default.".into(), GREEN));
                        }
                    });
                });

                let expert: Vec<&'static crate::problems::Fix> =
                    crate::problems::FIXES.iter().filter(|f| f.expert).collect();
                let active_expert = expert
                    .iter()
                    .filter(|f| crate::problems::picked(&self.user, f).is_some())
                    .count();
                let summary = if active_expert > 0 {
                    format!("{active_expert} active")
                } else {
                    "Shader & FSR backend overrides".to_owned()
                };
                fold(
                    ui,
                    "fold-expert-fixes",
                    "Advanced & Expert Fixes",
                    &summary,
                    active_expert > 0,
                    false,
                    |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new("Only change these if you know you need them or a bug report asked for them.")
                                    .size(12.5)
                                    .color(ORANGE),
                            )
                            .wrap(),
                        );
                        ui.add_space(10.0);
                        for (idx, fix) in expert.iter().enumerate() {
                            self.fix_row(ui, fix, idx + 1 < expert.len());
                        }
                    },
                );
            });
    }

    /// Clean 2-column fix row: symptom + plain-English explanation on left, choice pills on right.
    fn fix_row(&mut self, ui: &mut egui::Ui, fix: &'static crate::problems::Fix, divider: bool) {
        let picked = crate::problems::picked(&self.user, fix);
        let total_w = ui.available_width();
        let left_w = (total_w * 0.56).clamp(200.0, 560.0);
        let mut set: Option<Option<&str>> = None;
        let row = ui.horizontal(|ui| {
            ui.set_min_height(46.0);
            ui.allocate_ui_with_layout(
                egui::vec2(left_w, 0.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(fix.symptom)
                                .font(theme::semi(13.5))
                                .color(if picked.is_some() { WHITE } else { theme::LILAC }),
                        );
                        if picked.is_some() {
                            ui.label(RichText::new("Active").size(11.0).color(YELLOW));
                        }
                    });
                    ui.add(egui::Label::new(RichText::new(fix.help).size(12.0).color(MUTED)).wrap());
                    ui.add_space(4.0);
                },
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for (label, v) in fix.choices.iter().rev() {
                    if choice_button(ui, label, picked == Some(*v)).clicked() {
                        set = Some(Some(*v));
                    }
                }
                if choice_button(ui, fix.default, picked.is_none()).clicked() {
                    set = Some(None);
                }
            });
        });
        row.response.on_hover_text(format!("Runtime variable: {}", fix.env));
        if let Some(s) = set {
            match s {
                None => {
                    self.user.fixes.remove(fix.key);
                }
                Some(v) => {
                    self.user.fixes.insert(fix.key.to_owned(), v.to_owned());
                }
            }
            if fix.rebuild && s != picked {
                self.message = Some((
                    "Changed: every shader is translated again at the next start (a longer wait once).".into(),
                    YELLOW,
                ));
            }
        }
        if divider {
            ui.add_space(4.0);
            theme::row_line(ui);
            ui.add_space(4.0);
        }
    }

    fn zip_report(&mut self) {
        let mut about = String::from("ReVIve report\n\n");
        about.push_str(&format!("launcher: {}\n\n", settings::build_text()));
        for (k, v) in hw::summary(&self.hw) {
            about.push_str(&format!("{k}: {v}\n"));
        }
        about.push_str("\nThe start:\n");
        about.push_str(&self.d.plan.preview());
        let runtime_dir = self.d.facts.paths.runtime_exe.as_deref().and_then(|p| p.parent());
        match crate::report::write(&self.d.facts.paths.data_dir, runtime_dir, &about) {
            Ok(p) => {
                let _ = std::process::Command::new("explorer.exe")
                    .arg(format!("/select,{}", p.display()))
                    .spawn();
                self.message = Some((format!("Report zip written: {}", p.display()), GREEN));
            }
            Err(e) => self.message = Some((format!("Report zip not written: {e}"), RED)),
        }
    }

    /// The "Best" preset (`recommend::best`) as unsaved game settings, saved at the next Play.
    fn apply_best(&mut self) -> usize {
        let data = self.d.facts.paths.data_dir.clone();
        let mut n = 0;
        for (k, v) in crate::recommend::best(&self.hw) {
            if self.game_page.propose(&data, k, v) {
                n += 1;
            }
        }
        self.message = Some((
            if n == 0 {
                "Already on the Best preset.".to_owned()
            } else {
                format!("Best preset: {n} game settings changed (see Game settings); saved at the next Play.")
            },
            GREEN,
        ));
        n
    }

    /// "Recommended for my PC": the game settings for this card as unsaved changes on the Game
    /// settings page (saved at the next Play), the console and stream budget on auto, 60 fps.
    fn apply_recommended(&mut self) -> usize {
        self.user.console = ConsoleChoice::Auto;
        self.user.stream_budget = BudgetChoice::Auto;
        self.user.frame_rate = 60;
        self.rederive();
        let series_s = self.d.plan.decisions.console == crate::profile::Console::SeriesS;
        let data = self.d.facts.paths.data_dir.clone();
        let mut n = 0;
        for (k, v) in crate::recommend::settings(&self.hw, series_s) {
            if self.game_page.propose(&data, k, v) {
                n += 1;
            }
        }
        self.message = Some((
            if n == 0 {
                "Already as recommended for this PC.".to_owned()
            } else {
                format!(
                    "Recommended for this PC: {n} game settings changed (see Game settings); saved at the next Play."
                )
            },
            GREEN,
        ));
        n
    }
}

/// A rounded choice pill: white with dark ink when selected, calm control surface at rest.
fn choice_button(ui: &mut egui::Ui, label: &str, sel: bool) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(label).font(theme::semi(12.0)).color(if sel {
            theme::INK
        } else {
            theme::LILAC
        }))
        .fill(if sel { WHITE } else { theme::CONTROL })
        .stroke(Stroke::new(1.0, if sel { WHITE } else { theme::LINE }))
        .corner_radius(CornerRadius::same(theme::RADIUS_SM as u8))
        .min_size(egui::vec2(38.0, theme::CONTROL_H - 2.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn title_words(s: &str) -> String {
    s.split(' ')
        .map(|w| {
            let mut c = w.chars();
            c.next()
                .map_or(String::new(), |f| f.to_uppercase().collect::<String>() + c.as_str())
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The user's own poster picture, if they put one beside the launcher's settings:
/// `hero.png`, `hero.jpg` or `hero.jpeg` in %LOCALAPPDATA%\VictoryX.
fn own_banner() -> Option<PathBuf> {
    let dir = settings::app_dir();
    ["hero.png", "hero.jpg", "hero.jpeg"]
        .iter()
        .map(|n| dir.join(n))
        .find(|p| p.is_file())
}
