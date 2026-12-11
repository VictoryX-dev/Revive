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
            .with_inner_size(shot.as_ref().and_then(|s| s.size).unwrap_or([1440.0, 900.0]))
            .with_min_inner_size([900.0, 560.0]),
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
        if let Some(m) = self
            .game_page
            .ui(ui, &self.d.facts.paths.data_dir, &fixed, self.game.is_some())
        {
            self.message = Some(m);
            // The start options feed the plan (console, stream budget).
            self.rederive();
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
        // A window narrower than the layout's: all of it smaller, the layout the same (the cards
        // side by side, PLAY GAME on the poster).
        {
            // The window's width in points at zoom 1.
            let width = ui.ctx().content_rect().width() * ui.ctx().zoom_factor();
            let zoom = (width / LAYOUT_WIDTH).clamp(0.5, 1.0);
            if (ui.ctx().zoom_factor() - zoom).abs() > 0.005 {
                ui.ctx().set_zoom_factor(zoom);
                ui.ctx().request_repaint();
            }
        }
        if self.game.is_some() || self.copying() {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
        }

        theme::paint_ground(ui.ctx(), self.tab != Tab::Launch);

        egui::Panel::left("nav")
            .exact_size(290.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::new().fill(theme::GRAPH_BG).inner_margin(egui::Margin {
                left: 0,
                right: 0,
                top: 20,
                bottom: 14,
            }))
            .show(ui, |ui| self.sidebar(ui));

        egui::Panel::bottom("status")
            .show_separator_line(false)
            .frame(egui::Frame::new().inner_margin(egui::Margin {
                left: 26,
                right: 22,
                top: 8,
                bottom: 10,
            }))
            .show(ui, |ui| self.footer(ui));

        egui::CentralPanel::default()
            .frame(egui::Frame::new().inner_margin(egui::Margin {
                left: 26,
                right: 22,
                top: 14,
                bottom: 0,
            }))
            .show(ui, |ui| {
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

/// A row of joined buttons, one per choice (`label`, hover `hint`); the chosen one white.
fn segmented<T: PartialEq + Copy>(
    ui: &mut egui::Ui,
    value: &mut T,
    options: &[T],
    label: impl Fn(T) -> &'static str,
    hint: impl Fn(T) -> &'static str,
) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for (i, v) in options.iter().copied().enumerate() {
            let sel = *value == v;
            if i > 0 {
                ui.add_space(2.0);
            }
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
        0 => "game menu",
        30 => "30",
        40 => "40",
        60 => "60",
        120 => "120",
        240 => "240",
        _ => "other",
    }
}

/// An on/off switch with its label (both clickable).
fn switch(ui: &mut egui::Ui, on: &mut bool, label: impl Into<egui::WidgetText>) -> egui::Response {
    ui.horizontal(|ui| {
        // The menu's switch: a capsule, red when on, the knob at that end.
        let size = egui::vec2(38.0, 19.0);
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
            let hovered = resp.hovered() || text.hovered();
            let fill = if *on {
                BRAND
            } else if hovered {
                Color32::from_rgb(0x80, 0x80, 0x8C)
            } else {
                Color32::from_rgb(0x6A, 0x6A, 0x76)
            };
            let fill = if enabled { fill } else { fill.gamma_multiply(0.5) };
            ui.painter().rect_filled(rect, radius, fill);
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

/// A small tag: state at a glance, in its colour. Clickable when `clickable`.
fn chip(ui: &mut egui::Ui, text: &str, color: Color32, clickable: bool) -> egui::Response {
    let button = egui::Button::new(RichText::new(text).color(color).size(12.0))
        .fill(color.gamma_multiply(0.10))
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.6)))
        .corner_radius(0)
        .sense(if clickable { Sense::click() } else { Sense::hover() });
    ui.add(button)
}

/// A label column of fixed width, then the control(s).
fn setting_row(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui)) {
    let row = ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(132.0, ui.spacing().interact_size.y), Sense::hover());
        ui.painter().text(
            rect.left_center(),
            egui::Align2::LEFT_CENTER,
            label,
            egui::FontId::proportional(12.5),
            Color32::from_rgb(206, 207, 216),
        );
        add(ui);
    });
    // The menu's thin line under the row.
    let y = row.response.rect.bottom() + ui.spacing().item_spacing.y / 2.0;
    ui.painter()
        .hline(ui.max_rect().x_range(), y, Stroke::new(1.0, theme::veil(18)));
}

/// What `auto` (or the plan) came to, after a control.
fn resolved(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.add_space(6.0);
    ui.label(RichText::new(format!("→ {}", text.into())).small().color(MUTED));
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
    let inner = theme::card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 26.0), Sense::click());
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
            theme::cond(21.0),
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
    theme::red_edge(ui, inner.response.rect);
    if force_open {
        inner.response.scroll_to_me(Some(egui::Align::TOP));
    }
    ui.add_space(10.0);
}

/// A page in the sidebar: its icon and name; the page shown on a rounded dark-red ground with a
/// red bar at its left and a red dot at its right; under the pointer white.
fn nav_item(
    ui: &mut egui::Ui,
    icon: &str,
    name: &str,
    on: bool,
    dot: Option<Color32>,
    count: Option<&str>,
) -> egui::Response {
    let w = ui.available_width();
    let item_h = if ui.ctx().content_rect().height() < 820.0 {
        42.0
    } else {
        52.0
    };
    let (outer, resp) = ui.allocate_exact_size(egui::vec2(w, item_h), Sense::click());
    let rect = egui::Rect::from_min_max(
        egui::pos2(outer.left() + 16.0, outer.top() + 4.0),
        egui::pos2(outer.right() - 16.0, outer.bottom() - 4.0),
    );
    let hot = resp.hovered();
    let p = ui.painter();
    if on {
        p.rect_filled(rect, 10.0, Color32::from_rgb(44, 24, 28));
        p.rect_stroke(
            rect,
            10.0,
            Stroke::new(1.0, Color32::from_rgb(86, 38, 46)),
            egui::StrokeKind::Inside,
        );
        p.rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(outer.left(), rect.top() + 6.0),
                egui::pos2(outer.left() + 4.0, rect.bottom() - 6.0),
            ),
            2.0,
            BRAND,
        );
        p.circle_filled(egui::pos2(rect.right() - 26.0, rect.center().y), 5.0, BRAND);
    } else if hot {
        p.rect_filled(rect, 10.0, theme::veil(8));
    }
    let ink = if on || hot {
        WHITE
    } else {
        Color32::from_rgb(196, 190, 192)
    };
    p.text(
        egui::pos2(rect.left() + 32.0, rect.center().y),
        egui::Align2::CENTER_CENTER,
        icon,
        egui::FontId::proportional(20.0),
        ink,
    );
    let text = p.text(
        egui::pos2(rect.left() + 62.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        name,
        egui::FontId::proportional(19.0),
        ink,
    );
    if let Some(n) = count {
        p.text(
            egui::pos2(text.right() + 10.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            n,
            egui::FontId::proportional(14.0),
            YELLOW,
        );
    }
    if let Some(d) = dot.filter(|_| !on) {
        p.circle_filled(egui::pos2(rect.right() - 26.0, rect.center().y), 4.0, d);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A ">" in `color`, centred at `c`.
fn theme_chevron(p: &egui::Painter, c: egui::Pos2, color: Color32) {
    let s = Stroke::new(2.5, color);
    p.line_segment([c + egui::vec2(-5.0, -9.0), c + egui::vec2(4.0, 0.0)], s);
    p.line_segment([c + egui::vec2(4.0, 0.0), c + egui::vec2(-5.0, 9.0)], s);
}

/// A card's row: its label at the left, the control at the right, a thin line under it.
fn card_row(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui)) {
    let row = ui.horizontal(|ui| {
        ui.set_min_height(40.0);
        ui.label(RichText::new(label).size(15.5).color(Color32::from_rgb(206, 200, 202)));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), add);
    });
    let y = row.response.rect.bottom() + 2.0;
    ui.painter()
        .hline(ui.max_rect().x_range(), y, Stroke::new(1.0, theme::CARD_LINE));
    ui.add_space(4.0);
}

/// A card's fact: its label at the left, the value at the right in `color`. Clickable.
fn info_row(ui: &mut egui::Ui, label: &str, value: &str, color: Color32) -> egui::Response {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 44.0), Sense::click());
    let p = ui.painter();
    p.text(
        rect.left_center(),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(15.5),
        Color32::from_rgb(206, 200, 202),
    );
    p.text(
        rect.right_center(),
        egui::Align2::RIGHT_CENTER,
        value,
        egui::FontId::proportional(16.0),
        color,
    );
    p.hline(rect.x_range(), rect.bottom(), Stroke::new(1.0, theme::CARD_LINE));
    resp
}

/// A card's button: rounded, outlined, its words in the text face.
fn card_button(text: &str) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text).size(15.5).color(WHITE))
        .fill(Color32::from_rgb(30, 23, 26))
        .stroke(Stroke::new(1.0, theme::CARD_LINE))
        .corner_radius(8)
        .min_size(egui::vec2(0.0, 42.0))
}

/// Full-width card action button that briefly flashes green after succeeding (`flash`: 0..1 progress).
fn action_card_button(
    ui: &mut egui::Ui,
    text: &str,
    done_text: &str,
    width: f32,
    enabled: bool,
    flash: Option<f32>,
) -> egui::Response {
    let (outer, resp) = ui.allocate_exact_size(
        egui::vec2(width, 42.0),
        if enabled { Sense::click() } else { Sense::hover() },
    );
    let down = enabled && resp.is_pointer_button_down_on();
    let rect = if down { outer.shrink(1.5) } else { outer };
    let p = ui.painter();
    let (fill, edge) = if !enabled {
        (Color32::from_rgb(26, 20, 22), Color32::from_rgb(48, 36, 40))
    } else if down {
        (theme::BRAND, theme::BRAND_HOT)
    } else if resp.hovered() {
        (Color32::from_rgb(42, 32, 36), WHITE)
    } else {
        (Color32::from_rgb(30, 23, 26), theme::CARD_LINE)
    };
    p.rect_filled(rect, 8.0, fill);
    let mut label = text;
    let mut ink = if enabled { WHITE } else { MUTED };
    if let Some(t) = flash {
        let k = (1.0 - t).clamp(0.0, 1.0);
        let green = Color32::from_rgb(46, 160, 84);
        p.rect_filled(rect, 8.0, green.gamma_multiply(0.55 * k));
        p.rect_stroke(
            rect,
            8.0,
            Stroke::new(2.0, GREEN.gamma_multiply(k.max(0.3))),
            egui::StrokeKind::Inside,
        );
        label = done_text;
        ink = WHITE;
        ui.ctx().request_repaint();
    } else {
        p.rect_stroke(rect, 8.0, Stroke::new(1.0, edge), egui::StrokeKind::Inside);
    }
    p.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(15.5),
        ink,
    );
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// How long a preset button shows what it did, in seconds.
const APPLIED_FOR: f32 = 2.2;

/// A preset button (Recommended, Best): pressed, it sinks a little and turns red; for a moment
/// after a click (`flash`: how far through that moment, and how many settings changed) it
/// lights up green and says what it did, fading back.
fn preset_button(
    ui: &mut egui::Ui,
    text: &str,
    width: f32,
    enabled: bool,
    flash: Option<(f32, usize)>,
) -> egui::Response {
    let (outer, resp) = ui.allocate_exact_size(
        egui::vec2(width, 46.0),
        if enabled { Sense::click() } else { Sense::hover() },
    );
    let down = enabled && resp.is_pointer_button_down_on();
    let rect = if down { outer.shrink(2.0) } else { outer };
    let p = ui.painter();
    let (fill, edge) = if !enabled {
        (Color32::from_rgb(30, 24, 26), Color32::from_rgb(60, 44, 48))
    } else if down {
        (theme::BRAND, theme::BRAND_HOT)
    } else if resp.hovered() {
        (Color32::from_rgb(52, 26, 31), theme::BRAND)
    } else {
        (Color32::from_rgb(34, 20, 24), theme::BRAND_DEEP)
    };
    p.rect_filled(rect, 8.0, fill);
    let mut label = text.to_owned();
    let mut ink = if enabled { WHITE } else { MUTED };
    if let Some((t, n)) = flash {
        // Green at once, fading out over the moment.
        let k = (1.0 - t).clamp(0.0, 1.0);
        let green = Color32::from_rgb(46, 160, 84);
        p.rect_filled(rect, 8.0, green.gamma_multiply(0.55 * k));
        p.rect_stroke(
            rect,
            8.0,
            Stroke::new(2.0, GREEN.gamma_multiply(k.max(0.3))),
            egui::StrokeKind::Inside,
        );
        label = if n == 0 {
            "✔  Already set".to_owned()
        } else {
            format!("✔  Applied · {n} setting{} changed", if n == 1 { "" } else { "s" })
        };
        ink = WHITE;
        ui.ctx().request_repaint();
    } else {
        p.rect_stroke(rect, 8.0, Stroke::new(1.0, edge), egui::StrokeKind::Inside);
    }
    p.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(16.0),
        ink,
    );
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// A line of This machine: an icon in a box, what it is and its name, a detail at the right.
fn machine_row(ui: &mut egui::Ui, icon: &str, what: &str, name: &str, detail: &str) {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 64.0), Sense::hover());
    let p = ui.painter();
    let r = rect.shrink2(egui::vec2(0.0, 4.0));
    p.rect_filled(r, 10.0, Color32::from_rgb(28, 22, 25));
    p.rect_stroke(r, 10.0, Stroke::new(1.0, theme::CARD_LINE), egui::StrokeKind::Inside);
    let ib = egui::Rect::from_center_size(egui::pos2(r.left() + 30.0, r.center().y), egui::vec2(36.0, 36.0));
    p.rect_stroke(
        ib,
        8.0,
        Stroke::new(1.0, Color32::from_rgb(70, 56, 60)),
        egui::StrokeKind::Inside,
    );
    p.text(
        ib.center(),
        egui::Align2::CENTER_CENTER,
        icon,
        egui::FontId::proportional(17.0),
        Color32::from_rgb(220, 214, 216),
    );
    let tx = ib.right() + 14.0;
    p.text(
        egui::pos2(tx, r.center().y - 10.0),
        egui::Align2::LEFT_CENTER,
        what,
        egui::FontId::proportional(13.0),
        MUTED,
    );
    // The detail first, so that the name is cut before it.
    let mut right = r.right() - 12.0;
    if !detail.is_empty() {
        let dg = p.layout_no_wrap(detail.to_owned(), egui::FontId::proportional(12.5), MUTED);
        let db = egui::Rect::from_min_size(
            egui::pos2(right - dg.size().x - 16.0, r.center().y - 13.0),
            egui::vec2(dg.size().x + 16.0, 26.0),
        );
        if db.left() > tx + 120.0 {
            p.rect_stroke(
                db,
                6.0,
                Stroke::new(1.0, Color32::from_rgb(70, 56, 60)),
                egui::StrokeKind::Inside,
            );
            p.galley(db.center() - dg.size() / 2.0, dg, MUTED);
            right = db.left() - 10.0;
        }
    }
    let ng = p.layout_no_wrap(name.to_owned(), egui::FontId::proportional(16.0), WHITE);
    let clip = egui::Rect::from_min_max(egui::pos2(tx, r.top()), egui::pos2(right, r.bottom()));
    p.with_clip_rect(clip)
        .galley(egui::pos2(tx, r.center().y + 1.0), ng, WHITE);
    resp.on_hover_text(format!(
        "{what}: {name}{}",
        if detail.is_empty() {
            String::new()
        } else {
            format!(" ({detail})")
        }
    ));
}

/// A page's title: its name, big, in the display face, a red slash under its start.
fn page_title(ui: &mut egui::Ui, name: &str) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 50.0), Sense::hover());
    let p = ui.painter();
    let t = p.text(
        egui::pos2(rect.left(), rect.top() + 20.0),
        egui::Align2::LEFT_CENTER,
        name.to_uppercase(),
        theme::cond(38.0),
        WHITE,
    );
    theme::slab(
        p,
        egui::Rect::from_min_size(egui::pos2(rect.left() + 2.0, t.bottom() + 4.0), egui::vec2(46.0, 5.0)),
        BRAND,
    );
    ui.add_space(4.0);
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
        .stroke(Stroke::new(1.0, theme::veil(18)))
        .inner_margin(egui::Margin::same(6))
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
                ui.add_space(28.0);
                ui.add(egui::Label::new(RichText::new(text).size(12.5).color(color)).sense(Sense::click()))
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
                    "✔  Up to date",
                    FAINT,
                    "This is the newest release on GitHub. Click to check again.",
                );
            }
            U::DeveloperBuild => {
                quiet(
                    ui,
                    "Developer build",
                    FAINT,
                    "Built outside the release packaging: it is not compared with the releases.",
                );
            }
            U::Failed(why) => {
                check = quiet(
                    ui,
                    "⚠  Update check failed",
                    ORANGE,
                    &format!("{why}\nClick to try again."),
                );
            }
            U::Available(release) => {
                ui.add_space(10.0);
                let short = release
                    .tag
                    .rsplit('-')
                    .next()
                    .filter(|t| t.starts_with('r'))
                    .unwrap_or(&release.tag)
                    .to_owned();
                let running = self.game.is_some();
                ui.horizontal(|ui| {
                    ui.add_space(22.0);
                    let w = (ui.available_width() - 30.0).max(120.0);
                    let b = ui
                        .add_enabled(
                            !running,
                            theme::primary(&format!("Update to {short}"), 20.0).min_size(egui::vec2(w, 0.0)),
                        )
                        .on_hover_text(format!(
                            "ReVIve {} is out ({}). It downloads, ReVIve closes, updates itself in its folder and \
                             opens again. Your settings, saves and cache stay.",
                            release.tag, release.setup_name
                        ))
                        .on_disabled_hover_text("Close the game first.");
                    if b.clicked() {
                        self.updater.install(release.clone(), self.wake.clone());
                    }
                });
                ui.horizontal(|ui| {
                    ui.add_space(28.0);
                    ui.label(
                        RichText::new("NEW VERSION ON GITHUB")
                            .font(theme::semi(11.0))
                            .color(theme::BRAND_HOT),
                    );
                });
            }
            U::Downloading { release, done } => {
                let fraction = if release.size == 0 {
                    0.0
                } else {
                    done as f32 / release.size as f32
                };
                ui.horizontal(|ui| {
                    ui.add_space(28.0);
                    ui.add(
                        egui::ProgressBar::new(fraction)
                            .fill(BRAND)
                            .corner_radius(0)
                            .desired_height(8.0)
                            .desired_width(ui.available_width() - 28.0),
                    );
                });
                quiet(
                    ui,
                    &format!("Downloading {} · {:.0} %", release.tag, fraction * 100.0),
                    MUTED,
                    &release.setup_name,
                );
            }
            U::Started => {
                quiet(
                    ui,
                    "Updating: ReVIve opens again",
                    GREEN,
                    "The installer updates this folder.",
                );
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        if check {
            self.updater.check(self.wake.clone());
        }
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.add_space(24.0);
            let (rect, _) = ui.allocate_exact_size(egui::vec2(62.0, 42.0), Sense::hover());
            ui.add_space(8.0);
            let word = theme::wordmark(ui, 40.0);
            theme::paint_mark(ui.painter(), theme::beside_caps(rect, &word, 40.0));
        });
        // Clear of the emblem's point.
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.add_space(28.0);
            let version = env!("CARGO_PKG_VERSION");
            ui.label(
                RichText::new(format!("LAUNCHER  //  V{version}"))
                    .size(12.5)
                    .color(MUTED),
            );
        });
        ui.add_space(18.0);
        let (line, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), Sense::hover());
        ui.painter().rect_filled(line, 0.0, theme::CARD_LINE);
        ui.add_space(18.0);
        // Whether the cache holds pipelines yet, as a dot on First start; the problem fixes on,
        // as a count on Fix problems.
        let first_dot = if self.cache_filled() { GREEN } else { ORANGE };
        let fixes = crate::problems::active_count(&self.user);
        for (tab, name) in Tab::NAV {
            let dot = (tab == Tab::FirstStart).then_some(first_dot);
            let count = (tab == Tab::Problems && fixes > 0).then(|| fixes.to_string());
            if nav_item(ui, tab.icon(), name, self.tab == tab, dot, count.as_deref()).clicked() {
                self.tab = tab;
            }
        }
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            ui.add_space(4.0);
            self.update_corner(ui);
            // A short window: only the state and the guide.
            let roomy = ui.available_height() > 210.0;
            let (state, color) = if self.game.is_some() {
                ("game running".to_owned(), GREEN)
            } else if session::launch_blockers(&self.d).is_empty() {
                ("ready to play".to_owned(), GREEN)
            } else {
                ("cannot start yet".to_owned(), RED)
            };
            ui.horizontal(|ui| {
                ui.add_space(28.0);
                let (r, _) = ui.allocate_exact_size(egui::vec2(10.0, 16.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 3.5, color);
                ui.label(RichText::new(state).size(13.0).color(MUTED));
            });
            if let Some(g) = self.hw.gpu().filter(|_| roomy) {
                ui.horizontal(|ui| {
                    ui.add_space(28.0);
                    ui.add(egui::Label::new(RichText::new(&g.name).size(13.5).color(MUTED)).truncate());
                });
            }
            ui.horizontal(|ui| {
                ui.add_space(28.0);
                if ui
                    .add(egui::Label::new(RichText::new("Guide").size(18.0).color(WHITE)).sense(Sense::click()))
                    .on_hover_text("The walkthrough: paths, the first start, settings, play.")
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    self.guide = Some(0);
                }
            });
            if !roomy {
                return;
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.add_space(26.0);
                theme::pill(ui, &settings::build_text(), BRAND)
                    .on_hover_text("This launcher's build. Say it when you report a problem.");
            });
            ui.add_space(14.0);
            let (line, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), Sense::hover());
            ui.painter().rect_filled(line, 0.0, theme::CARD_LINE);
        });
    }

    /// The menu's foot: what just happened at the left (or where the settings are kept), the
    /// state as key hints at the right.
    fn footer(&mut self, ui: &mut egui::Ui) {
        // As high as last frame's (a long message wraps), so that the hints sit in its middle.
        let id = ui.scope_id().with("foot-height");
        let height = ui.ctx().data(|d| d.get_temp::<f32>(id)).unwrap_or(24.0).max(24.0);
        let row = egui::vec2(ui.available_width(), height);
        let shown = ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let blockers = session::launch_blockers(&self.d);
            let (word, color, tip) = if self.game.is_some() {
                ("running", GREEN, "The game is running.".to_owned())
            } else if blockers.is_empty() {
                ("ready", WHITE, "LAUNCH starts it.".to_owned())
            } else {
                ("blocked", RED, format!("Cannot launch: {}", blockers.join("; ")))
            };
            theme::key_hint(ui, "Game", word, color).on_hover_text(tip);
            ui.add_space(22.0);
            let checks = self.path_checks();
            let bad = checks.iter().filter(|c| matches!(c, Check::Bad(_))).count();
            let warn = checks.iter().filter(|c| matches!(c, Check::Warn(_))).count();
            let (word, color) = match (bad, warn) {
                (0, 0) => ("found".to_owned(), WHITE),
                (0, w) => (format!("{w} to check"), YELLOW),
                (b, _) => (format!("{b} missing"), RED),
            };
            theme::key_hint(ui, "Paths", &word, color)
                .on_hover_text(checks.iter().map(Check::text).collect::<Vec<_>>().join("\n"));
            ui.add_space(22.0);
            let (word, color) = if self.cache_filled() {
                ("cached", WHITE)
            } else {
                ("first start", ORANGE)
            };
            theme::key_hint(ui, "Pipelines", word, color).on_hover_text(format!(
                "The runtime's cache: {}",
                self.d.facts.paths.cache_dir.display()
            ));
            ui.add_space(22.0);
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                match &self.message {
                    Some((m, c)) => {
                        let room = egui::vec2((ui.available_width() - 34.0).max(80.0), 0.0);
                        ui.allocate_ui_with_layout(room, egui::Layout::top_down(egui::Align::Min), |ui| {
                            ui.add(egui::Label::new(RichText::new(m).color(*c)).wrap());
                        });
                        if ui
                            .add(egui::Button::new(RichText::new("✖").color(MUTED)).frame(false))
                            .on_hover_text("Dismiss")
                            .clicked()
                        {
                            self.message = None;
                        }
                    }
                    None => {
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("settings: {}", settings::settings_path().display()))
                                    .small()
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
    /// Play: the poster with the game's own picture, its name and the big button; under it the
    /// quick settings, the state and this machine; then what needs a look.
    fn launch_page(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("play")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.play_hero(ui);
                ui.add_space(22.0);
                card_frame_start(ui);
                let cols = if ui.available_width() >= 1080.0 { 3 } else { 1 };
                if cols == 3 {
                    ui.columns(3, |c| {
                        c[0].spacing_mut().item_spacing.y = 6.0;
                        self.quick_mini(&mut c[0]);
                        self.status_card(&mut c[1]);
                        self.machine_card(&mut c[2]);
                    });
                } else {
                    self.quick_mini(ui);
                    ui.add_space(14.0);
                    self.status_card(ui);
                    ui.add_space(14.0);
                    self.machine_card(ui);
                }
                ui.add_space(16.0);
                self.launch_bar(ui);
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

    /// The poster: the game's picture at the right, faded into the dark at the left and the
    /// foot; the state, the game's name big, its full name, the start as chips, and PLAY GAME.
    fn play_hero(&mut self, ui: &mut egui::Ui) {
        let blockers = session::launch_blockers(&self.d);
        let running = self.game.is_some();
        let can = blockers.is_empty() && !running;
        let first = !self.cache_filled();
        let info = self.game_info();
        // The picture, shown whole: one the user put beside the settings (hero.png or .jpg), else
        // the game's own splash from its folder (the same for everyone with the game).
        let own = own_banner();
        let tex = self.hero_texture(ui.ctx(), own.as_deref().or(info.splash.as_deref()));
        let w = ui.available_width();
        // Too narrow for PLAY GAME beside the words: it goes under the poster.
        let narrow = w < 1180.0;
        let h = (w * 0.36).clamp(380.0, 560.0);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(w, h), Sense::hover());
        let ground = Color32::from_rgb(20, 14, 17);
        let p = ui.painter().with_clip_rect(rect);
        p.rect_filled(rect, 18.0, ground);
        // The picture at the right: the top of the splash, around its left middle, where key
        // art keeps its faces (no name of the art is assumed: a crop of any picture).
        if let Some(t) = &tex {
            // The whole poster, covered (cut to its shape, the cut kept right of the middle).
            let [tw, th] = t.size().map(|v| v as f32);
            let (ia, ra) = (tw / th, rect.width() / rect.height());
            let uv = if ia > ra {
                let uw = ra / ia;
                egui::Rect::from_min_size(egui::pos2((1.0 - uw) * 0.65, 0.0), egui::vec2(uw, 1.0))
            } else {
                let uh = ia / ra;
                egui::Rect::from_min_size(egui::pos2(0.0, (1.0 - uh) * 0.3), egui::vec2(1.0, uh))
            };
            let mut mesh = egui::Mesh::with_texture(t.id());
            mesh.add_rect_with_uv(rect, uv, Color32::WHITE);
            p.add(egui::Shape::mesh(mesh));
            // Darker at the left and the foot, for the words, the chips and the button.
            let side = egui::Rect::from_min_max(rect.min, egui::pos2(rect.left() + w * 0.6, rect.bottom()));
            theme::gradient_h(
                &p,
                side,
                Color32::from_rgba_premultiplied(14, 9, 11, 190),
                Color32::TRANSPARENT,
            );
            let foot = egui::Rect::from_min_max(egui::pos2(rect.left(), rect.bottom() - h * 0.5), rect.max);
            theme::gradient_v(
                &p,
                foot,
                Color32::TRANSPARENT,
                Color32::from_rgba_premultiplied(14, 9, 11, 215),
            );
        }
        p.rect_stroke(rect, 18.0, Stroke::new(1.0, theme::CARD_LINE), egui::StrokeKind::Inside);

        let left = rect.left() + 52.0;
        // The chips of the start, at the foot.
        let chips_y = rect.bottom() - 70.0;
        let mut x = left;
        for (icon, text) in self.start_chips() {
            let r = theme::chip(&p, egui::pos2(x, chips_y), icon, &text);
            x = r.right() + 12.0;
            if x > rect.right() - if narrow { 200.0 } else { 380.0 } {
                break;
            }
        }
        // The full name, the name big, the state, upwards from the chips.
        let full = info.name.clone().unwrap_or_else(|| "Xbox Series runtime".to_owned());
        let mut job = egui::text::LayoutJob::default();
        job.append(
            &full.to_uppercase(),
            0.0,
            egui::TextFormat {
                font_id: egui::FontId::proportional(21.0),
                color: Color32::from_rgb(214, 206, 208),
                extra_letter_spacing: 3.0,
                ..Default::default()
            },
        );
        let sub = p.layout_job(job);
        let sub_y = chips_y - 22.0 - sub.size().y;
        p.galley(egui::pos2(left, sub_y), sub, WHITE);
        let short = info
            .name
            .as_deref()
            .map(crate::gameinfo::short_name)
            .unwrap_or_else(|| "REVIVE".to_owned());
        let big = p.layout_no_wrap(short, theme::cond(112.0), WHITE);
        let big_y = sub_y - big.size().y + 8.0;
        p.galley(egui::pos2(left - 4.0, big_y), big, WHITE);
        let (state, sc) = if running {
            ("game running", GREEN)
        } else if !blockers.is_empty() {
            ("cannot start yet", RED)
        } else if first {
            ("first start ahead", ORANGE)
        } else {
            ("ready to play", theme::BRAND_HOT)
        };
        let sg = p.layout_no_wrap(
            state.to_uppercase(),
            egui::FontId::proportional(15.0),
            Color32::from_rgb(246, 220, 222),
        );
        let pr = egui::Rect::from_min_size(egui::pos2(left, big_y - 40.0), egui::vec2(sg.size().x + 46.0, 36.0));
        p.rect_filled(pr, 8.0, sc.gamma_multiply(0.22));
        p.rect_stroke(pr, 8.0, Stroke::new(1.5, sc), egui::StrokeKind::Inside);
        p.circle_filled(egui::pos2(pr.left() + 18.0, pr.center().y), 4.5, sc);
        p.galley(
            egui::pos2(pr.left() + 32.0, pr.center().y - sg.size().y / 2.0),
            sg,
            WHITE,
        );

        // PLAY GAME at the foot's right.
        let btn = if narrow {
            ui.add_space(14.0);
            ui.allocate_exact_size(egui::vec2(300.0, 80.0), Sense::hover()).0
        } else {
            egui::Rect::from_min_size(
                egui::pos2(rect.right() - 52.0 - 300.0, rect.bottom() - 52.0 - 88.0),
                egui::vec2(300.0, 88.0),
            )
        };
        // No picture at all: the game's own square icon over PLAY GAME, so that the poster
        // is not bare.
        if tex.is_none()
            && let Some(logo) = self.logo_texture(ui.ctx(), info.logo.as_deref())
        {
            let size = (btn.top() - rect.top() - 64.0).clamp(80.0, 230.0);
            let at = egui::Rect::from_min_size(
                egui::pos2(btn.center().x - size / 2.0, btn.top() - 26.0 - size),
                egui::vec2(size, size),
            );
            let shadow = egui::epaint::Shadow {
                offset: [0, 8],
                blur: 40,
                spread: 0,
                color: Color32::from_rgba_unmultiplied(255, 26, 39, 60),
            };
            ui.painter().add(shadow.as_shape(at, egui::CornerRadius::same(16)));
            egui::Image::new((logo.id(), at.size()))
                .corner_radius(16)
                .paint_at(ui, at);
            ui.painter().rect_stroke(
                at,
                16.0,
                Stroke::new(1.0, Color32::from_white_alpha(40)),
                egui::StrokeKind::Inside,
            );
        }
        let resp = ui.interact(
            btn,
            ui.make_persistent_id("play-game"),
            if can || running { Sense::click() } else { Sense::hover() },
        );
        let fill = if !can && !running {
            Color32::from_rgb(70, 52, 56)
        } else if resp.is_pointer_button_down_on() {
            theme::BRAND_DEEP
        } else if resp.hovered() {
            theme::BRAND_HOT
        } else {
            BRAND
        };
        let p = ui.painter();
        p.rect_filled(btn, 12.0, fill);
        p.rect_stroke(
            btn,
            12.0,
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 120, 130, 90)),
            egui::StrokeKind::Inside,
        );
        // The play sign.
        let c = egui::pos2(btn.left() + 46.0, btn.center().y);
        if running {
            // The stop sign.
            p.rect_filled(egui::Rect::from_center_size(c, egui::vec2(26.0, 26.0)), 4.0, WHITE);
        } else {
            p.add(egui::Shape::convex_polygon(
                vec![
                    c + egui::vec2(-12.0, -16.0),
                    c + egui::vec2(16.0, 0.0),
                    c + egui::vec2(-12.0, 16.0),
                ],
                WHITE,
                Stroke::NONE,
            ));
        }
        let title = match (running, self.closing.is_some()) {
            (true, true) => "CLOSING…",
            (true, false) => "CLOSE GAME",
            _ => "PLAY GAME",
        };
        p.text(
            egui::pos2(btn.left() + 84.0, btn.center().y - 11.0),
            egui::Align2::LEFT_CENTER,
            title,
            theme::cond(34.0),
            WHITE,
        );
        let res = self.launch_size();
        let mut job = egui::text::LayoutJob::default();
        job.append(
            &if running {
                "ENDS THE RUNNING GAME".to_owned()
            } else {
                format!("LAUNCH IN {res}")
            },
            0.0,
            egui::TextFormat {
                font_id: egui::FontId::proportional(13.0),
                color: Color32::from_rgb(255, 214, 218),
                extra_letter_spacing: 1.5,
                ..Default::default()
            },
        );
        let lg = p.layout_job(job);
        p.galley(egui::pos2(btn.left() + 86.0, btn.center().y + 12.0), lg, WHITE);
        theme_chevron(p, egui::pos2(btn.right() - 34.0, btn.center().y), WHITE);
        let mut resp = resp.on_hover_text(if running {
            "Close the running game: it is asked to quit, and ended if it has not quit after a few seconds."
        } else {
            "Start the game with these settings."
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
            Some(w) => format!("{w} WIDE"),
            None => "FULL SCREEN".into(),
        }
    }

    /// What the start comes to, as the poster's chips: (icon, words).
    fn start_chips(&mut self) -> Vec<(&'static str, String)> {
        let d = &self.d.plan.decisions;
        let mut out = vec![("🎮", format!("Xbox {}", d.console.name()))];
        out.push((
            "⚡",
            match self.user.frame_rate {
                0 => "Game's FPS cap".to_owned(),
                n => format!("{n} FPS Cap"),
            },
        ));
        out.push((
            "⛶",
            match self.user.display_mode {
                DisplayChoice::Game => "Window as left".to_owned(),
                m => {
                    let l = m.label();
                    let mut c = l.chars();
                    c.next()
                        .map_or(String::new(), |f| f.to_uppercase().collect::<String>() + c.as_str())
                }
            },
        ));
        let data = self.d.facts.paths.data_dir.clone();
        let up = self.game_page.current(&data, "upscaler");
        if matches!(up.as_str(), "dlss" | "fsr" | "dittosr") {
            let mode = self.game_page.current(&data, "upscaler_mode");
            let name = if up == "dittosr" {
                "DittoSR".to_owned()
            } else {
                up.to_uppercase()
            };
            let mode = if mode == "default" {
                String::new()
            } else {
                mode.split(' ')
                    .map(|w| {
                        let mut c = w.chars();
                        c.next()
                            .map_or(String::new(), |f| f.to_uppercase().collect::<String>() + c.as_str())
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            out.push(("◆", format!("{name} {mode}").trim().to_owned()));
        }
        let fg = self.game_page.current(&data, "frame_generation");
        if fg != "default" && fg != "off" {
            out.push(("⏩", format!("{fg} Frame Gen")));
        }
        out
    }

    /// The everyday choices, compact: console, frame-rate cap, window, DualSense, mods; the
    /// rest on Game settings and Advanced.
    fn quick_mini(&mut self, ui: &mut egui::Ui) {
        theme::round_card(ui, |ui| {
            let top = ui.cursor().top();
            ui.set_min_height(card_min(ui));
            theme::card_title(ui, "Quick settings");
            let u = &mut self.user;
            card_row(ui, "Console profile", |ui| {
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
            card_row(ui, "Frame-rate cap", |ui| {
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
            card_row(ui, "Window", |ui| {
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
            card_row(ui, "DualSense triggers", |ui| {
                theme::seg(
                    ui,
                    &mut u.ds_triggers,
                    &[(Pick::Game, "Menu"), (Pick::On, "On"), (Pick::Off, "Off")],
                );
            });
            card_row(ui, "Mods", |ui| {
                switch(
                    ui,
                    &mut u.trainer,
                    RichText::new("VICTORYX_TRAINER").size(12.5).color(MUTED),
                )
                .on_hover_text("Mod menus (Z-ROX) get the controller page they share. On by default.");
            });
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.add(card_button("⚙  Game Settings  →")).clicked() {
                    self.tab = Tab::Game;
                }
                if ui
                    .add(card_button("All options  →"))
                    .on_hover_text("Stream budget, intro, overlay, prompts: on Advanced.")
                    .clicked()
                {
                    self.tab = Tab::Advanced;
                }
            });
            ui.add_space(8.0);
            let blockers = session::launch_blockers(&self.d);
            let can_shortcut = blockers.is_empty();
            let shortcut_flash = self
                .shortcut_created
                .map(|at| at.elapsed().as_secs_f32() / APPLIED_FOR)
                .filter(|t| *t < 1.0);
            let w = ui.available_width();
            let mut btn = action_card_button(
                ui,
                "▶  Create desktop shortcut",
                "✔  Shortcut created on Desktop",
                w,
                can_shortcut,
                shortcut_flash,
            )
            .on_hover_text(
                "Saves your current settings and creates a Desktop shortcut that starts the game directly without \
                 opening the launcher.",
            );
            if !can_shortcut {
                btn = btn.on_hover_text(format!("Cannot create shortcut: {}", blockers.join("; ")));
            }
            if can_shortcut && btn.clicked() {
                self.create_desktop_shortcut();
            }
            card_seen(ui, ui.cursor().top() - top);
        });
    }

    /// The state: pipelines and paths as pills, the game, the settings file, the last run, and
    /// Recommended for my PC.
    fn status_card(&mut self, ui: &mut egui::Ui) {
        let blockers = session::launch_blockers(&self.d);
        let checks = self.path_checks();
        let bad = checks.iter().filter(|c| matches!(c, Check::Bad(_))).count();
        let warn = checks.iter().filter(|c| matches!(c, Check::Warn(_))).count();
        theme::round_card(ui, |ui| {
            let top = ui.cursor().top();
            ui.set_min_height(card_min(ui));
            theme::card_title(ui, "Status & diagnostics");
            ui.horizontal_wrapped(|ui| {
                let (t, c) = if self.cache_filled() {
                    ("Pipelines cached", GREEN)
                } else {
                    ("First start ahead", ORANGE)
                };
                if theme::pill(ui, t, c)
                    .on_hover_text(format!(
                        "The runtime's cache: {}\nClick for the first start page.",
                        self.d.facts.paths.cache_dir.display()
                    ))
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    self.tab = Tab::FirstStart;
                }
                let (t, c) = match (bad, warn) {
                    (0, 0) => ("Paths: all found".to_owned(), GREEN),
                    (0, w) => (format!("Paths: {w} to check"), YELLOW),
                    (b, _) => (format!("Paths: {b} missing"), RED),
                };
                if theme::pill(ui, &t, c)
                    .on_hover_text(checks.iter().map(Check::text).collect::<Vec<_>>().join("\n"))
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    self.reveal_paths = true;
                    self.tab = Tab::Advanced;
                }
            });
            ui.add_space(6.0);
            let (game, gc) = if self.game.is_some() {
                ("Running".to_owned(), GREEN)
            } else if blockers.is_empty() {
                ("Ready · found".to_owned(), WHITE)
            } else {
                ("Cannot start".to_owned(), RED)
            };
            info_row(ui, "Game status", &game, gc).on_hover_text(if blockers.is_empty() {
                "Nothing blocks a start.".to_owned()
            } else {
                blockers.join("\n")
            });
            let file = settings::settings_path();
            let name = file
                .file_name()
                .map_or("launcher.toml".into(), |n| n.to_string_lossy().into_owned());
            if info_row(ui, "Config file", &name, WHITE)
                .on_hover_text(format!("{}\nClick to show it in Explorer.", file.display()))
                .clicked()
            {
                let _ = std::process::Command::new("explorer.exe")
                    .arg(format!("/select,{}", file.display()))
                    .spawn();
            }
            let (last, lc) = match self.game_exit {
                Some(code) => (
                    format!("Exit {}", exit_text(code)),
                    if code == Some(0) { GREEN } else { ORANGE },
                ),
                None => (format!("{} starts so far", self.state.launches), WHITE),
            };
            info_row(ui, "Last run", &last, lc);
            ui.add_space(12.0);
            let running = self.game.is_some();
            let w = ui.available_width();
            let flash = |which: &str| {
                self.applied
                    .filter(|(k, _, _)| *k == which)
                    .map(|(_, at, n)| (at.elapsed().as_secs_f32() / APPLIED_FOR, n))
                    .filter(|(t, _)| *t < 1.0)
            };
            let (rec_flash, best_flash) = (flash("recommended"), flash("best"));
            if preset_button(ui, "⚡  Recommended for my PC", w, !running, rec_flash)
                .on_hover_text(crate::recommend::explain(&self.hw))
                .clicked()
            {
                let n = self.apply_recommended();
                self.applied = Some(("recommended", std::time::Instant::now(), n));
            }
            ui.add_space(8.0);
            if preset_button(ui, "★  Best preset: looks + FPS", w, !running, best_flash)
                .on_hover_text(
                    "FSR Ultra Quality (DLSS on NVIDIA), sharpening 0.3, no frame generation, Anti-Lag 2 or Reflex, full \n                     textures: the setting that measured best for picture and frame rate together. Saved at the next Play.",
                )
                .clicked()
            {
                let n = self.apply_best();
                self.applied = Some(("best", std::time::Instant::now(), n));
            }
            card_seen(ui, ui.cursor().top() - top);
        });
    }

    /// This machine: processor, card, memory and the upscaling it gets.
    fn machine_card(&mut self, ui: &mut egui::Ui) {
        let hw = &self.hw;
        let cpu = (
            hw.cpu.name.trim().to_owned(),
            format!(
                "{} cores · {} threads",
                hw.cpu.physical_cores, hw.cpu.logical_processors
            ),
        );
        let gpu = hw.gpu().map_or(("No card found".to_owned(), String::new()), |g| {
            (g.name.clone(), format!("{} VRAM", hw::gib(g.dedicated_vram)))
        });
        let mem = (
            format!("{} RAM", hw::gib(hw.memory.total_bytes)),
            format!("{} with page file", hw::gib(hw.memory.commit_limit_bytes)),
        );
        let tech = hw.gpu().map_or(("—".to_owned(), String::new()), |g| {
            let nvidia = g.vendor_id == hw::VENDOR_NVIDIA;
            if nvidia {
                ("DLSS · Reflex".to_owned(), "NVIDIA".to_owned())
            } else {
                (
                    g.family.fsr_label().to_owned(),
                    if g.vendor_id == hw::VENDOR_AMD {
                        "Anti-Lag 2".to_owned()
                    } else {
                        String::new()
                    },
                )
            }
        });
        theme::round_card(ui, |ui| {
            let top = ui.cursor().top();
            ui.set_min_height(card_min(ui));
            theme::card_title(ui, "This machine");
            machine_row(ui, "🔲", "Processor", &cpu.0, &cpu.1);
            machine_row(ui, "🖥", "Graphics", &gpu.0, &gpu.1);
            machine_row(ui, "▤", "Memory", &mem.0, &mem.1);
            machine_row(ui, "◆", "Upscaling", &tech.0, &tech.1);
            card_seen(ui, ui.cursor().top() - top);
        });
    }

    /// Advanced: the test switches, paths and diagnostics; at the right the system, the
    /// variables and the command.
    fn advanced_page(&mut self, ui: &mut egui::Ui) {
        // One column, every card as wide as the page: beside each other the left ones ran under
        // the right ones.
        egui::ScrollArea::vertical()
            .id_salt("advanced")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.quick_card(ui);
                self.extra_card(ui);
                self.system_fold(ui);
                self.variables_card(ui);
                self.command_card(ui);
                self.paths_fold(ui);
                self.diagnostics_fold(ui);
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
                                RichText::new(format!("{arrow} {}", title.to_uppercase()))
                                    .font(theme::cond(16.0))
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
                    theme::heading(ui, "The first start");
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "There is nothing to pre-build. At its first start the runtime compiles every \
                                 pipeline of the game and keeps them in its cache: the game's window shows a counter \
                                 at its top and holds your input until the counter is done. On an empty cache that \
                                 takes 5 to 15 minutes, longer on CPUs with fewer cores; later starts load the cache \
                                 in moments.",
                            )
                            .color(WHITE),
                        )
                        .wrap(),
                    );
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "Leave the window open while the counter runs: closing it throws the work away. \
                                 After a graphics driver update or a new ReVIve build the pipelines are compiled \
                                 again, the same way.",
                            )
                            .color(MUTED),
                        )
                        .wrap(),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Cache").color(MUTED));
                        if filled {
                            chip(ui, "✔ pipelines from an earlier start", GREEN, false);
                        } else {
                            chip(ui, "● empty: the next start compiles them all", ORANGE, false);
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(cache.display().to_string())
                                .small()
                                .monospace()
                                .color(FAINT),
                        );
                        if ui.add(theme::small("Open")).clicked() {
                            let _ = std::fs::create_dir_all(&cache);
                            if let Err(e) = std::process::Command::new("explorer.exe").arg(&cache).spawn() {
                                self.message = Some((format!("Could not open {}: {e}", cache.display()), ORANGE));
                            }
                        }
                    });
                });
                ui.add_space(8.0);
                theme::card(ui, |ui| self.rebuild_card(ui, filled));
                ui.add_space(8.0);
                theme::card(ui, |ui| self.cache_import_card(ui));
                ui.add_space(8.0);
                theme::card(ui, |ui| {
                    theme::heading(ui, "Saves and settings from an earlier install");
                    let has = crate::gamedata::has_saves(&self.d.facts.paths.data_dir);
                    ui.add(
                        egui::Label::new(
                            RichText::new(if has {
                                "ReVIve's data folder has saves. Importing again replaces those with the same names."
                            } else {
                                "ReVIve's data folder has no saves yet."
                            })
                            .color(MUTED),
                        )
                        .wrap(),
                    );
                    if ui
                        .add_enabled(
                            !self.copying() && self.game.is_none(),
                            theme::button("Import saves and settings from an earlier install…"),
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
                });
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
        theme::dialog_edge(ctx, shown.as_ref().map(|s| &s.response));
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
        theme::dialog_edge(ctx, shown.as_ref().map(|s| &s.response));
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
                    theme::heading(ui, "What goes wrong?");
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "Pick the fix for what you see: it applies at the next Play. Leave the rest as they \
                                 are; each is off until picked.",
                            )
                            .color(MUTED),
                        )
                        .wrap(),
                    );
                    ui.add_space(6.0);
                    for fix in crate::problems::FIXES.iter().filter(|f| !f.expert) {
                        self.fix_row(ui, fix);
                    }
                });
                theme::card(ui, |ui| {
                    theme::heading(ui, "Expert");
                    ui.add(
                        egui::Label::new(
                            RichText::new("Only if you know you need them, or a report asked for them.").color(ORANGE),
                        )
                        .wrap(),
                    );
                    ui.add_space(6.0);
                    for fix in crate::problems::FIXES.iter().filter(|f| f.expert) {
                        self.fix_row(ui, fix);
                    }
                });
                theme::card(ui, |ui| {
                    theme::heading(ui, "Report a problem");
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "One zip with the newest run logs, the game's and the launcher's settings and a page \
                                 about this PC, your user and computer names taken out. Send it with what happened.",
                            )
                            .color(MUTED),
                        )
                        .wrap(),
                    );
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if ui.add(theme::primary("Zip logs for a report", 17.0)).clicked() {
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
                            .add_enabled(n > 0, theme::button("Reset every fix"))
                            .on_hover_text("Every fix back to its default (nothing set).")
                            .clicked()
                        {
                            self.user.fixes.clear();
                            self.message = Some(("Every fix is back to its default.".into(), GREEN));
                        }
                    });
                });
            });
    }

    /// A fix: the symptom, what it does, its values as joined buttons.
    fn fix_row(&mut self, ui: &mut egui::Ui, fix: &'static crate::problems::Fix) {
        let picked = crate::problems::picked(&self.user, fix);
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(300.0, 24.0), Sense::hover());
            ui.painter().text(
                rect.left_center(),
                egui::Align2::LEFT_CENTER,
                fix.symptom,
                egui::FontId::proportional(14.0),
                if picked.is_some() { WHITE } else { theme::LILAC },
            );
            ui.spacing_mut().item_spacing.x = 2.0;
            let mut set: Option<Option<&str>> = None;
            if choice_button(ui, fix.default, picked.is_none()).clicked() {
                set = Some(None);
            }
            for (label, v) in fix.choices {
                if choice_button(ui, label, picked == Some(*v)).clicked() {
                    set = Some(Some(*v));
                }
            }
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
        });
        ui.horizontal(|ui| {
            ui.add_space(0.0);
            let text = format!("{}  ({})", fix.help, fix.env);
            ui.add(egui::Label::new(RichText::new(text).small().color(MUTED)).wrap());
        });
        ui.add_space(3.0);
        theme::row_line(ui);
        ui.add_space(4.0);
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

/// One of a row of joined choice buttons: the chosen one white with black letters.
fn choice_button(ui: &mut egui::Ui, label: &str, sel: bool) -> egui::Response {
    ui.add(
        egui::Button::new(
            RichText::new(label.to_uppercase())
                .font(theme::semi(12.5))
                .color(if sel { theme::INK } else { theme::LILAC }),
        )
        .fill(if sel { WHITE } else { theme::CONTROL })
        .stroke(Stroke::new(1.0, if sel { WHITE } else { theme::LINE }))
        .corner_radius(CornerRadius::ZERO)
        .min_size(egui::vec2(34.0, 0.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// The Play cards' height: the tallest card's content last frame, so that all three end level.
fn card_min(ui: &egui::Ui) -> f32 {
    ui.ctx()
        .data(|d| d.get_temp::<f32>(egui::Id::NULL.with(CARD_H)))
        .unwrap_or(0.0)
}

/// Notes a card's own content height for the next frame's [`card_min`].
fn card_seen(ui: &egui::Ui, h: f32) {
    ui.ctx().data_mut(|d| {
        let next = d.get_temp::<f32>(egui::Id::NULL.with(CARD_H_NEXT)).unwrap_or(0.0);
        d.insert_temp(egui::Id::NULL.with(CARD_H_NEXT), next.max(h));
    });
}

/// Starts a frame's measuring: last frame's tallest becomes the height to fill.
fn card_frame_start(ui: &egui::Ui) {
    let changed = ui.ctx().data_mut(|d| {
        let mut changed = false;
        if let Some(h) = d.get_temp::<f32>(egui::Id::NULL.with(CARD_H_NEXT)).filter(|h| *h > 0.0)
            && d.get_temp::<f32>(egui::Id::NULL.with(CARD_H)) != Some(h)
        {
            d.insert_temp(egui::Id::NULL.with(CARD_H), h);
            changed = true;
        }
        d.insert_temp(egui::Id::NULL.with(CARD_H_NEXT), 0.0f32);
        changed
    });
    if changed {
        ui.ctx().request_repaint();
    }
}

const CARD_H: u64 = 0x5643_4152_445f_4831;
const CARD_H_NEXT: u64 = 0x5643_4152_445f_4832;

/// The narrowest window (in points at zoom 1) that keeps the Play page's layout: the sidebar,
/// the poster with PLAY GAME on it and the three cards side by side. Narrower, all is zoomed out.
const LAYOUT_WIDTH: f32 = 1600.0;

/// The user's own poster picture, if they put one beside the launcher's settings:
/// `hero.png`, `hero.jpg` or `hero.jpeg` in %LOCALAPPDATA%\VictoryX.
fn own_banner() -> Option<PathBuf> {
    let dir = settings::app_dir();
    ["hero.png", "hero.jpg", "hero.jpeg"]
        .iter()
        .map(|n| dir.join(n))
        .find(|p| p.is_file())
}
