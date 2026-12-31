//! The launcher window (eframe/egui).
//!
//! Layout: the sidebar (the mark, the six pages with their number keys, the warm-up notice and
//! the status panel), the top bar (search every setting, Ctrl+K; help; the update button), the
//! page, and the launch bar at the foot (what the game starts with, unsaved changes, PLAY, F5).
//!
//! Pages (each in its own file under `app/`):
//! - Play (`play.rs`): the state at a glance, the first-run steps, set up for this PC, launch options;
//! - Warm-up, Mods, Tools, Help (`pages.rs`): the pipeline cache, the mods folder, fixes, runs and
//!   logs, saves and backups, this PC, the advanced switches and paths, about and help;
//! - Settings (`settings_page.rs`): the profiles and every setting by category, with search.
//!
//! The sidebar, top bar, launch bar, messages and keyboard shortcuts are `chrome.rs`.

mod chrome;
mod pages;
mod play;
mod settings_page;

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use eframe::egui::{self, Color32, CornerRadius, RichText, Sense, Stroke, collapsing_header::CollapsingState};

use crate::extra::{self, Line};
use crate::gamedata::{CacheStats, CopyItem, CopyJob};
use crate::hw::{self, HardwareInfo};
use crate::process::{Event, Running, Wake};
use crate::session::{self, Derived, HashCache};
use crate::settings::{
    self, BudgetChoice, Check, ConsoleChoice, UserSettings, check_dir, check_dlss, check_fidelityfx, check_game_exe,
    check_runtime_exe, check_xess,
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
            .with_min_inner_size([980.0, 640.0]),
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

/// The pages, in the sidebar's order (their number keys 1 to 6).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Page {
    Play,
    Warmup,
    Mods,
    Settings,
    Tools,
    Help,
}

impl Page {
    const ALL: [Page; 6] = [
        Page::Play,
        Page::Warmup,
        Page::Mods,
        Page::Settings,
        Page::Tools,
        Page::Help,
    ];

    fn name(self) -> &'static str {
        match self {
            Page::Play => "Play",
            Page::Warmup => "Warm-up",
            Page::Mods => "Mods",
            Page::Settings => "Settings",
            Page::Tools => "Tools",
            Page::Help => "Help & about",
        }
    }

    fn icon(self) -> theme::Icon {
        match self {
            Page::Play => theme::Icon::Play,
            Page::Warmup => theme::Icon::Flame,
            Page::Mods => theme::Icon::Cube,
            Page::Settings => theme::Icon::Sliders,
            Page::Tools => theme::Icon::Toolbox,
            Page::Help => theme::Icon::Help,
        }
    }

    /// `--tab`'s word (the earlier pages' words lead to where their content is now).
    fn from_word(w: &str) -> (Page, ToolsTab) {
        match w {
            "settings" | "game" | "hud" => (Page::Settings, ToolsTab::Fix),
            "warmup" | "warm-up" | "first-start" => (Page::Warmup, ToolsTab::Fix),
            "mods" => (Page::Mods, ToolsTab::Fix),
            "tools" | "problems" | "fix" => (Page::Tools, ToolsTab::Fix),
            "logs" => (Page::Tools, ToolsTab::Logs),
            "saves" => (Page::Tools, ToolsTab::Saves),
            "hardware" | "pc" => (Page::Tools, ToolsTab::Pc),
            "advanced" => (Page::Tools, ToolsTab::Advanced),
            "contact" | "help" => (Page::Help, ToolsTab::Fix),
            _ => (Page::Play, ToolsTab::Fix),
        }
    }
}

/// The Tools page's tabs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ToolsTab {
    Fix,
    Logs,
    Saves,
    Pc,
    Advanced,
}

impl ToolsTab {
    const ALL: [ToolsTab; 5] = [
        ToolsTab::Fix,
        ToolsTab::Logs,
        ToolsTab::Saves,
        ToolsTab::Pc,
        ToolsTab::Advanced,
    ];

    fn name(self) -> &'static str {
        match self {
            ToolsTab::Fix => "Fix problems",
            ToolsTab::Logs => "Crashes & logs",
            ToolsTab::Saves => "Saves",
            ToolsTab::Pc => "This PC",
            ToolsTab::Advanced => "Advanced",
        }
    }
}

/// A question asked before something that cannot be undone.
enum Confirm {
    /// Put a backup's saves back (the saves there now are backed up first).
    Restore(crate::saves::Backup),
    /// Every setting back to its default.
    ResetAll,
}

/// The walkthrough's pages: welcome, paths, the first start, settings, play.
const GUIDE_PAGES: usize = 5;
const GUIDE_FIRST_START: usize = 2;

/// A list read from disk and when (read again after a few seconds while its page is shown).
struct Listed<T> {
    items: T,
    at: Option<Instant>,
}

impl<T: Default> Default for Listed<T> {
    fn default() -> Self {
        Listed {
            items: T::default(),
            at: None,
        }
    }
}

impl<T> Listed<T> {
    /// Whether it should be read again (never read, or older than `secs`).
    fn stale(&self, secs: f32) -> bool {
        self.at.is_none_or(|t| t.elapsed().as_secs_f32() > secs)
    }

    fn set(&mut self, items: T) {
        self.items = items;
        self.at = Some(Instant::now());
    }
}

struct LauncherApp {
    hw: HardwareInfo,
    user: UserSettings,
    saved: String,
    state: State,
    hashes: HashCache,
    d: Derived,
    page: Page,
    tools_tab: ToolsTab,
    wake: Wake,
    game: Option<Running>,
    game_log: Vec<String>,
    game_log_file: Option<PathBuf>,
    game_exit: Option<Option<i32>>,
    message: Option<(String, Color32)>,
    /// The message shown and since when (it goes after a while, unless it is an error).
    message_at: Option<(String, Instant)>,
    runtimes: Vec<PathBuf>,
    /// The Paste button asked the system for its text (in this pass); it arrives as an `Event::Paste`.
    paste_pending: Option<u64>,
    /// What Clear removed, for Undo (this session only).
    cleared_extra: Option<String>,
    /// The variables list's filter.
    var_filter: String,
    /// One-shot: unfold the Paths section (a path problem was clicked).
    reveal_paths: bool,
    /// The walkthrough's page, while it is open.
    guide: Option<usize>,
    /// The earlier install to import from (suggested from Downloads, or picked).
    install_folder: Option<PathBuf>,
    /// A copy from it, running or just finished.
    copy: Option<CopyJob>,
    /// The game's own settings (unsaved changes are saved at a launch).
    game_page: crate::gamepage::GamePage,
    /// The offer to import saves and settings from an earlier install is open.
    import_offer: bool,
    /// With it, the cache too.
    import_cache: bool,
    /// The offer started a copy: it closes when the copy has finished.
    import_started: bool,
    /// Warm-up: "Delete and rebuild" was clicked, its confirmation is open.
    rebuild_confirm: bool,
    /// The game's name and picture, for the game path they were read from.
    game_info: Option<(PathBuf, crate::gameinfo::GameInfo)>,
    /// When Close game was pressed for the running game (asked to close, not yet gone).
    closing: Option<Instant>,
    /// The update check (GitHub's newest release) and download.
    updater: crate::update::Updater,
    /// `--screenshot`: the picture to take, the frames drawn, whether it was saved.
    shot: Option<(Shot, u32, Arc<std::sync::atomic::AtomicBool>)>,
    /// The search box's text: Settings shows the settings it matches.
    search: String,
    /// Ctrl+K was pressed: the search box takes the keyboard.
    focus_search: bool,
    /// Settings: the category shown.
    settings_cat: usize,
    /// Play's update banner was put away (this session).
    update_later: bool,
    /// The runs in the logs folder.
    runs: Listed<Vec<crate::runs::Run>>,
    /// Tools, Crashes & logs: the run shown, its lines, the filter and the level (0 all, 1
    /// warnings, 2 errors).
    log_pick: Option<PathBuf>,
    log_lines: Vec<String>,
    log_filter: String,
    log_level: usize,
    /// The mods in the mods folders.
    mods: Listed<Vec<crate::mods::ModFile>>,
    /// The saves and their backups.
    saves: Listed<(Vec<crate::saves::Entry>, Vec<crate::saves::Backup>)>,
    /// The cache's figures (counted on a thread) and whether a count runs.
    cache_stats: Arc<Mutex<Option<(CacheStats, Instant)>>>,
    cache_counting: Arc<AtomicBool>,
    /// A question open before something that cannot be undone.
    confirm: Option<Confirm>,
    /// Settings: the setting a search result opened (its key) and when: scrolled to and outlined.
    settings_jump: Option<(String, Instant)>,
    /// Enter was pressed in the search box: Settings opens the first result.
    search_enter: bool,
    /// The page shown and since when (it fades in when it changes).
    page_shown: (Page, Instant),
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
            // Desktop shortcuts a VictoryX launcher made, whose victoryx.exe the update removed, and a
            // victoryx.exe left beside this launcher made a copy of it.
            std::thread::spawn(|| {
                crate::shortcut::migrate_old_shortcuts();
                crate::shortcut::refresh_old_exe();
            });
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
        let (mut page, mut tools_tab) = (Page::Play, ToolsTab::Fix);
        let mut game_page = crate::gamepage::GamePage::default();
        game_page.vendor = hw.gpu().map_or(0, |g| g.vendor_id);
        game_page.device = hw.gpu().map_or(0, |g| g.device_id);
        let mut message = None;
        if shot.is_none() {
            match crate::gamesettings::ensure_clean_vendor_settings(
                &d.facts.paths.data_dir,
                &hw,
                &d.facts,
                d.series_s,
            ) {
                Ok(outcome) => {
                    if (outcome.sanitized_foreign || outcome.adapted_vendor)
                        && let Some(summary) = outcome.summary
                    {
                        message = Some((summary, GREEN));
                    }
                }
                Err(e) => {
                    message = Some((format!("Could not verify settings.ini: {e}"), ORANGE));
                }
            }
        }
        let mut rebuild_confirm = false;
        let mut settings_cat = 0;
        let mut search = String::new();
        // Cache folders an earlier "Rebuild pipelines" set aside and did not finish deleting.
        crate::gamedata::remove_set_aside(&d.facts.paths.cache_dir);
        if let Some(s) = &shot {
            // The picture shows the page asked for, with no dialog unless one is asked for.
            guide = (s.dialog.as_deref() == Some("guide")).then_some(0);
            import_offer = s.dialog.as_deref() == Some("import");
            if s.dialog.as_deref() == Some("combo") {
                game_page.shot_open = Some("upscaler_mode");
                settings_cat = 1;
            }
            if s.dialog.as_deref() == Some("hud") || s.tab == "hud" {
                settings_cat = settings_page::HUD_CATEGORY;
            }
            if let Some(q) = s.dialog.as_deref().and_then(|d| d.strip_prefix("search:")) {
                search = q.to_owned();
            }
            rebuild_confirm = s.dialog.as_deref() == Some("rebuild");
            if s.dialog.as_deref() == Some("message") {
                message = Some((
                    "Game started. The first start builds every pipeline before you can play (5-15 min, the \
                     counter at the top of its window): leave it running."
                        .to_owned(),
                    GREEN,
                ));
            }
            (page, tools_tab) = Page::from_word(&s.tab);
        }
        LauncherApp {
            saved: toml::to_string(&user).unwrap_or_default(),
            hw,
            user,
            state,
            hashes,
            d,
            page,
            tools_tab,
            wake,
            game: None,
            game_log: Vec::new(),
            game_log_file: None,
            game_exit: None,
            message,
            message_at: None,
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
            closing: None,
            updater,
            shot: shot.map(|s| (s, 0, Arc::default())),
            search,
            focus_search: false,
            settings_cat,
            update_later: false,
            runs: Listed::default(),
            log_pick: None,
            log_lines: Vec::new(),
            log_filter: String::new(),
            log_level: 0,
            mods: Listed::default(),
            saves: Listed::default(),
            cache_stats: Arc::default(),
            cache_counting: Arc::default(),
            confirm: None,
            settings_jump: None,
            search_enter: false,
            page_shown: (page, Instant::now()),
        }
    }

    fn rederive(&mut self) {
        self.d = session::derive(&self.hw, &self.user, &mut self.state, &mut self.hashes);
    }

    /// Whether the runtime's cache already holds pipelines (else the first start makes them all).
    fn cache_filled(&self) -> bool {
        crate::gamedata::cache_filled(&self.d.facts.paths.cache_dir)
    }

    /// Opens the Tools page on `tab`.
    fn go_tools(&mut self, tab: ToolsTab) {
        self.page = Page::Tools;
        self.tools_tab = tab;
    }

    /// Opens a folder in Explorer (made first when missing); a message when it cannot.
    fn open_folder(&mut self, dir: &std::path::Path) {
        let _ = std::fs::create_dir_all(dir);
        if let Err(e) = std::process::Command::new("explorer.exe").arg(dir).spawn() {
            self.message = Some((format!("Could not open {}: {e}", dir.display()), ORANGE));
        }
    }

    /// The runs in the logs folder, read again when older than a few seconds.
    fn runs(&mut self) -> &[crate::runs::Run] {
        if self.runs.stale(4.0) {
            self.runs.set(crate::runs::list(&crate::state::logs_dir()));
        }
        &self.runs.items
    }

    /// Saves the game settings not saved yet. Whether it worked (else the message says why).
    fn save_game_settings(&mut self) -> bool {
        if !self.game_page.dirty() {
            return true;
        }
        match self.game_page.save(&self.d.facts.paths.data_dir) {
            Ok(n) => {
                self.message = Some((
                    format!(
                        "Settings saved ({n} change{}): they apply at the next start.",
                        if n == 1 { "" } else { "s" }
                    ),
                    GREEN,
                ));
                self.rederive();
                true
            }
            Err(e) => {
                self.message = Some((
                    format!("Settings not saved: {e}. Close the game if it runs, then try again."),
                    RED,
                ));
                false
            }
        }
    }

    fn start_game(&mut self) {
        // Game settings not saved yet go with this launch.
        if !self.save_game_settings() {
            return;
        }
        // A copy of the saves before every start (the newest ten are kept).
        let backup = crate::saves::backup(&self.d.facts.paths.data_dir, "launch");
        self.saves.at = None;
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
                self.runs.at = None;
                let note = match &backup {
                    Err(e) => format!(" Saves not backed up: {e}."),
                    _ => String::new(),
                };
                self.message = Some((
                    if self.cache_filled() {
                        format!("Game started.{note}")
                    } else {
                        format!(
                            "Game started. The first start builds every pipeline before you can play (5-15 min, \
                             the counter at the top of its window): leave it running.{note}"
                        )
                    },
                    if backup.is_err() { ORANGE } else { GREEN },
                ));
            }
            Err(e) => {
                self.message = Some((
                    format!("The game did not start: {e}. Check the paths in Tools > Advanced."),
                    RED,
                ))
            }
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
        // If game_exe was discovered only via REVIVE_GAME_DIR in this shell, save it explicitly
        // so the shortcut finds the game when launched from Explorer.
        if self.user.game_exe.is_none()
            && std::env::var_os("REVIVE_GAME_DIR").is_some()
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
                self.message = Some((format!("Desktop shortcut created: {}", path.display()), GREEN));
            }
            Err(e) => self.message = Some((format!("Desktop shortcut not created: {e}"), RED)),
        }
    }

    fn poll(&mut self) {
        let mut finished = false;
        if let Some(g) = &self.game {
            while let Ok(ev) = g.rx.try_recv() {
                match ev {
                    Event::Line(l) => self.game_log.push(l),
                    Event::Exit(code) => {
                        self.game_exit = Some(code);
                        self.message = Some((
                            format!(
                                "Game exited with code {}; still collecting its output...",
                                exit_text(code)
                            ),
                            if code == Some(0) { GREEN } else { ORANGE },
                        ));
                    }
                    Event::OutputDone => finished = true,
                }
            }
            if self.game_log.len() > 20_000 {
                self.game_log.drain(..self.game_log.len() - 20_000);
            }
        }
        if finished
            && self.game.is_some()
            && let Some(code) = self.game_exit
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
            let mut msg = match done {
                Ok(what) => (format!("{} imported: {what}.", job.what), GREEN),
                Err(e) => (format!("{} not imported: {e}", job.what), ORANGE),
            };
            self.copy = None;
            self.rederive();
            if let Ok(outcome) = crate::gamesettings::ensure_clean_vendor_settings(
                &self.d.facts.paths.data_dir,
                &self.hw,
                &self.d.facts,
                self.d.series_s,
            ) && (outcome.sanitized_foreign || outcome.adapted_vendor)
                && let Some(summary) = outcome.summary
            {
                msg.0.push(' ');
                msg.0.push_str(&summary);
            }
            self.game_page = crate::gamepage::GamePage::default();
            self.game_page.vendor = self.hw.gpu().map_or(0, |g| g.vendor_id);
            self.game_page.device = self.hw.gpu().map_or(0, |g| g.device_id);
            self.message = Some(msg);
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
        theme::set_glass(ui.ctx(), !self.user.plain_background);
        theme::paint_ground(ui.ctx(), false);
        let bg = theme::panel_fill(ui.ctx(), theme::BG);
        let ctx = ui.ctx().clone();
        self.shortcuts(&ctx);

        let win_w = ctx.content_rect().width();
        let compact = win_w < 1100.0;
        let nav_w = if compact { 214.0 } else { 236.0 };
        let pad_x: i8 = if compact { 22 } else { 30 };

        egui::Panel::left("nav")
            .exact_size(nav_w)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(theme::panel_fill(&ctx, theme::GRAPH_BG))
                    .inner_margin(egui::Margin {
                        left: 0,
                        right: 0,
                        top: 18,
                        bottom: 14,
                    }),
            )
            .show(ui, |ui| {
                self.sidebar(ui);
                let r = ui.max_rect();
                ui.painter()
                    .vline(r.right(), r.y_range(), Stroke::new(1.0, theme::LINE));
            });

        egui::Panel::top("top")
            .exact_size(60.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::new().fill(bg).inner_margin(egui::Margin {
                left: pad_x,
                right: 0,
                top: 12,
                bottom: 8,
            }))
            .show(ui, |ui| self.top_bar(ui));

        egui::Panel::bottom("dock")
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::new().fill(bg).inner_margin(egui::Margin {
                left: pad_x,
                right: pad_x,
                top: 6,
                bottom: 14,
            }))
            .show(ui, |ui| self.dock(ui));

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(bg).inner_margin(egui::Margin {
                left: pad_x,
                right: pad_x,
                top: 4,
                bottom: 0,
            }))
            .show(ui, |ui| {
                let page = self.page;
                // A short fade in when the page changes.
                if self.page_shown.0 != page {
                    self.page_shown = (page, Instant::now());
                }
                let t = (self.page_shown.1.elapsed().as_secs_f32() / 0.16).min(1.0);
                if t < 1.0 {
                    ui.multiply_opacity(0.35 + 0.65 * t);
                    ui.ctx().request_repaint();
                }
                egui::ScrollArea::vertical()
                    .id_salt(("page", page.name()))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // Readable on wide screens: the content keeps to a column, with a gutter
                        // before the scrollbar.
                        let room = (ui.available_width() - 14.0).max(200.0);
                        let max_w = 1100.0_f32.min(room);
                        let extra = ((room - max_w) * 0.5).max(0.0);
                        ui.horizontal_top(|ui| {
                            ui.add_space(extra);
                            ui.vertical(|ui| {
                                ui.set_width(max_w);
                                ui.add_space(4.0);
                                match page {
                                    Page::Play => self.play_page(ui),
                                    Page::Warmup => self.warmup_page(ui),
                                    Page::Mods => self.mods_page(ui),
                                    Page::Settings => self.settings_page(ui),
                                    Page::Tools => self.tools_page(ui),
                                    Page::Help => self.help_page(ui),
                                }
                                ui.add_space(24.0);
                            });
                        });
                    });
            });
        self.toast(&ctx);
        self.guide_window(&ctx);
        if self.guide.is_none() {
            self.import_window(&ctx);
        }
        self.confirm_window(&ctx);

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
    let inner = theme::panel(ui, egui::Margin::symmetric(22, 18), |ui| {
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
                        ui.add(egui::Label::new(RichText::new(l).monospace().color(col)).extend());
                    }
                });
        });
}

// ---------------------------------------------------------------------------
// Helpers of the launch.

impl LauncherApp {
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
}

// ---------------------------------------------------------------------------
// Tools, Advanced: the test switches, the paths, diagnostics.

/// One action on the editor's lines, applied after the list is drawn.
enum LineEdit {
    SetOn(usize, bool),
    Remove(usize),
}

impl LauncherApp {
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
                    .hint_text("REVIVE_HDR=1\n# REVIVE_LOG=debug      (switched off)"),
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
            "FidelityFX folder (REVIVE_FSR_PATH)",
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
                "DLSS folder (REVIVE_DLSS_PATH)",
                &mut self.user.dlss_dir,
                disc_dlss.as_ref(),
                true,
                None,
            );
            check_label(ui, &check_dlss(p.dlss_dir.as_deref()).0);
            ui.add(
                egui::Label::new(
                    RichText::new(
                        "NVIDIA's nvngx_dlss.dll (plus nvngx_dlssg.dll for frame generation and nvngx_dlssd.dll for \
                         DLSS 4 Transformer Ray Reconstruction) in a dlss folder beside revive-runtime.exe. ReVIve ships nothing of NVIDIA's.",
                    )
                    .small()
                    .color(FAINT),
                )
                .wrap(),
            );
            ui.add_space(4.0);
        }

        let disc_xess = settings::discover_xess(beside.as_deref());
        path_row(
            ui,
            "XeSS folder (REVIVE_XESS_PATH)",
            &mut self.user.xess_dir,
            disc_xess.as_ref(),
            true,
            None,
        );
        check_label(ui, &check_xess(p.xess_dir.as_deref()).check);
        ui.add(
            egui::Label::new(
                RichText::new(
                    "Intel's libxess.dll (and libxess_fg.dll + libxell.dll for XeFG frame generation) in an xess folder \
                     beside revive-runtime.exe. ReVIve ships nothing of Intel's.",
                )
                .small()
                .color(FAINT),
            )
            .wrap(),
        );
        ui.add_space(4.0);

        let default_data = settings::default_data_dir();
        path_row(
            ui,
            "Data folder: saves and settings (REVIVE_DATA_DIR)",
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
            "Cache folder (REVIVE_CACHE_DIR)",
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
                    ui.label(RichText::new("REVIVE_LOG").monospace().color(MUTED));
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
// Tools, Advanced: the variables and the command.

impl LauncherApp {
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
                let has_cache = root
                    .as_ref()
                    .is_ok_and(|r| r.join("cache").is_dir() && !crate::gamedata::is_foreign_cache_source(r));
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
                        .on_hover_text("Not asked again; Tools > Saves offers it later.")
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
                        .on_hover_text("Open it again from Help & about.")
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
            self.go_tools(ToolsTab::Advanced);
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
            "It happens again after a graphics driver update or a new ReVIve build. Already played with an earlier install? The Warm-up \
             page imports its cache, which can save most of that wait.",
        );
        ui.add_space(4.0);
        if self.cache_filled() {
            ui.label(RichText::new("✔ The cache holds pipelines from an earlier start.").color(GREEN));
        } else {
            ui.label(RichText::new("● The cache is empty: the next start compiles them all.").color(ORANGE));
        }
        if ui.add(theme::button("Open Warm-up")).clicked() {
            self.page = Page::Warmup;
        }
    }

    fn guide_settings(&mut self, ui: &mut egui::Ui) {
        theme::heading(ui, "3 · Settings");
        guide_text(
            ui,
            "The defaults are the known-stable start, the combination known to run \
             well. The console and the stream budget follow your card. Change them any time on the Settings page; the \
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
            "Press PLAY at the bottom of the window (or F5). In the game, F10 opens its settings menu and F9 the performance panel.",
        );
        guide_text(
            ui,
            "Something wrong? Each run's log is in the logs folder: send the newest with your build number \
             (Help & about). Updates, new builds and help: the Help & about page.",
        );
        ui.add_space(4.0);
        if ui.add(theme::button("Open Help & about")).clicked() {
            self.page = Page::Help;
        }
    }
}

// ---------------------------------------------------------------------------
// Fix problems.

impl LauncherApp {
    /// One fix: the symptom and what the fix does on the left, its choices on the right.
    fn fix_row(&mut self, ui: &mut egui::Ui, fix: &'static crate::problems::Fix, _divider: bool) {
        let picked = crate::problems::picked(&self.user, fix);
        let cap = |s: &str| {
            let mut c = s.chars();
            c.next()
                .map_or(String::new(), |f| f.to_uppercase().collect::<String>() + c.as_str())
        };
        let mut labels = vec![cap(fix.default)];
        labels.extend(fix.choices.iter().map(|(l, _)| cap(l)));
        let active = match picked {
            None => Some(0),
            Some(v) => fix.choices.iter().position(|(_, x)| *x == v).map(|i| i + 1),
        };
        let mut set: Option<Option<&str>> = None;
        let marks = theme::RowMarks {
            changed: picked.is_some(),
            restart: true,
            ..Default::default()
        };
        let id = ui.make_persistent_id(("fix", fix.key));
        let (resp, _) = theme::pref_row(ui, id, fix.symptom, fix.help, marks, |ui| {
            if let Some(i) = theme::seg_labels(ui, active, &labels) {
                set = Some(if i == 0 { None } else { Some(fix.choices[i - 1].1) });
            }
        });
        resp.on_hover_text(format!("Runtime variable: {}", fix.env));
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
