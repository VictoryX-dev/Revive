//! The launcher's state behind the web page: what `launcher/src/app.rs`'s `LauncherApp` keeps,
//! without its drawing. Every change goes through the same modules (session, gamepage, settings,
//! saves, ...) and the same steps as the egui launcher, so a choice writes the same files, the
//! same `launcher.toml`, the same environment and command line.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::gamedata::{CacheStats, CopyItem, CopyJob};
use crate::hw::{self, HardwareInfo};
use crate::process::{Event, Running, Wake};
use crate::session::{self, Derived, HashCache};
use crate::settings::{self, BudgetChoice, ConsoleChoice, UserSettings};
use crate::state::State;

/// A message for the page's toasts: its text and kind (`ok`, `info`, `warn`, `attn`, `err`).
#[derive(Clone, Debug, serde::Serialize)]
pub struct Toast {
    pub text: String,
    pub kind: &'static str,
}

/// A list read from disk and when (read again after a few seconds).
pub struct Listed<T> {
    pub items: T,
    pub at: Option<Instant>,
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
    pub fn stale(&self, secs: f32) -> bool {
        self.at.is_none_or(|t| t.elapsed().as_secs_f32() > secs)
    }

    pub fn set(&mut self, items: T) {
        self.items = items;
        self.at = Some(Instant::now());
    }
}

/// The three profiles of the Settings page (as `app/play.rs`'s `Profile`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Profile {
    Quality,
    Performance,
    Ps5Pro,
}

impl Profile {
    pub fn name(self) -> &'static str {
        match self {
            Profile::Quality => "Quality",
            Profile::Performance => "Performance",
            Profile::Ps5Pro => "PS5 Pro",
        }
    }

    pub fn parse(s: &str) -> Option<Profile> {
        match s {
            "Quality" | "quality" => Some(Profile::Quality),
            "Performance" | "performance" => Some(Profile::Performance),
            "PS5 Pro" | "ps5 pro" | "ps5_pro" | "ps5-pro" => Some(Profile::Ps5Pro),
            _ => None,
        }
    }
}

/// The editor text kept in the settings, unless the variables were changed elsewhere.
fn sync_extra_text(user: &mut UserSettings) {
    if crate::extra::active(&user.extra_env_text) != user.extra_env {
        user.extra_env_text = crate::extra::from_map(&user.extra_env);
    }
}

pub struct Core {
    pub hw: HardwareInfo,
    pub user: UserSettings,
    /// `launcher.toml` as last written: a change is saved when the settings differ from it.
    saved: String,
    pub state: State,
    hashes: HashCache,
    pub d: Derived,
    pub wake: Wake,
    pub game: Option<Running>,
    pub game_log: Vec<String>,
    pub game_log_file: Option<PathBuf>,
    pub game_exit: Option<Option<i32>>,
    pub closing: Option<Instant>,
    pub toasts: Vec<Toast>,
    pub runtimes: Vec<PathBuf>,
    pub cleared_extra: Option<String>,
    pub install_folder: Option<PathBuf>,
    pub copy: Option<CopyJob>,
    pub game_page: crate::gamepage::GamePage,
    pub import_offer: bool,
    pub import_started: bool,
    pub game_info: Option<(PathBuf, crate::gameinfo::GameInfo)>,
    pub updater: crate::update::Updater,
    pub runs: Listed<Vec<crate::runs::Run>>,
    pub mods: Listed<Vec<crate::mods::ModFile>>,
    pub saves: Listed<(Vec<crate::saves::Entry>, Vec<crate::saves::Backup>)>,
    pub cache_stats: Arc<Mutex<Option<(CacheStats, Instant)>>>,
    pub cache_counting: Arc<AtomicBool>,
    /// The walkthrough opens at the start until it was seen once.
    pub guide_at_start: bool,
}

impl Core {
    pub fn new(wake: Wake) -> Self {
        let hw = hw::detect();
        let mut user = UserSettings::load();
        sync_extra_text(&mut user);
        let mut state = State::load();
        let mut hashes = HashCache::default();
        let d = session::derive(&hw, &user, &mut state, &mut hashes);
        let updater = crate::update::Updater::default();
        let shot = crate::window::shot_mode();
        // The newest release on GitHub, asked once at the start (not for a screenshot).
        if !shot {
            updater.check(wake.clone());
            std::thread::spawn(|| {
                crate::shortcut::migrate_old_shortcuts();
                crate::shortcut::refresh_old_exe();
            });
        }
        let import_offer = !shot && !user.import_offer_answered && !crate::gamedata::has_saves(&d.facts.paths.data_dir);
        let mut game_page = crate::gamepage::GamePage::default();
        game_page.vendor = hw.gpu().map_or(0, |g| g.vendor_id);
        crate::gamedata::remove_set_aside(&d.facts.paths.cache_dir);
        Core {
            saved: toml::to_string(&user).unwrap_or_default(),
            guide_at_start: !shot && !user.walkthrough_seen,
            hw,
            user,
            state,
            hashes,
            d,
            wake,
            game: None,
            game_log: Vec::new(),
            game_log_file: None,
            game_exit: None,
            closing: None,
            toasts: Vec::new(),
            runtimes: settings::discover_runtimes(),
            cleared_extra: None,
            install_folder: None,
            copy: None,
            game_page,
            import_offer,
            import_started: false,
            game_info: None,
            updater,
            runs: Listed::default(),
            mods: Listed::default(),
            saves: Listed::default(),
            cache_stats: Arc::default(),
            cache_counting: Arc::default(),
        }
    }

    pub fn say(&mut self, text: impl Into<String>, kind: &'static str) {
        self.toasts.push(Toast {
            text: text.into(),
            kind,
        });
    }

    pub fn rederive(&mut self) {
        self.d = session::derive(&self.hw, &self.user, &mut self.state, &mut self.hashes);
    }

    /// As the egui window does after every frame: a changed `launcher.toml` is saved and the
    /// plan made again.
    pub fn persist(&mut self) {
        let now = toml::to_string(&self.user).unwrap_or_default();
        if now != self.saved {
            self.saved = now;
            if let Err(e) = self.user.save() {
                self.say(format!("Saving settings failed: {e}"), "err");
            }
            self.rederive();
        }
    }

    pub fn data_dir(&self) -> PathBuf {
        self.d.facts.paths.data_dir.clone()
    }

    pub fn cache_filled(&self) -> bool {
        crate::gamedata::cache_filled(&self.d.facts.paths.cache_dir)
    }

    pub fn blockers(&self) -> Vec<String> {
        session::launch_blockers(&self.d)
    }

    pub fn running(&self) -> bool {
        self.game.is_some()
    }

    pub fn copying(&self) -> bool {
        self.copy.as_ref().is_some_and(|j| !j.finished())
    }

    pub fn open_folder(&mut self, dir: &Path) {
        let _ = std::fs::create_dir_all(dir);
        if let Err(e) = std::process::Command::new("explorer.exe").arg(dir).spawn() {
            self.say(format!("Could not open {}: {e}", dir.display()), "attn");
        }
    }

    pub fn open_link(&mut self, url: &str) {
        if let Err(e) = settings::open_in_browser(url) {
            self.say(format!("Could not open the browser ({e}): open {url} yourself."), "attn");
        }
    }

    pub fn runs(&mut self) -> &[crate::runs::Run] {
        if self.runs.stale(4.0) {
            self.runs.set(crate::runs::list(&crate::state::logs_dir()));
        }
        &self.runs.items
    }

    pub fn mods_list(&mut self) -> &[crate::mods::ModFile] {
        if self.mods.stale(5.0) {
            let folders = crate::mods::folders(self.d.facts.paths.runtime_exe.as_deref());
            self.mods.set(crate::mods::list(&folders));
        }
        &self.mods.items
    }

    pub fn last_run_crashed(&mut self) -> bool {
        self.game.is_none()
            && self
                .runs()
                .first()
                .is_some_and(|r| matches!(r.end, crate::runs::End::Crash(_)))
    }

    pub fn game_info(&mut self) -> crate::gameinfo::GameInfo {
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

    /// Saves the game settings not saved yet. Whether it worked.
    pub fn save_game_settings(&mut self) -> bool {
        if !self.game_page.dirty() {
            return true;
        }
        let data = self.data_dir();
        match self.game_page.save(&data) {
            Ok(n) => {
                self.say(
                    format!(
                        "Settings saved ({n} change{}): they apply at the next start.",
                        if n == 1 { "" } else { "s" }
                    ),
                    "ok",
                );
                self.rederive();
                true
            }
            Err(e) => {
                self.say(
                    format!("Settings not saved: {e}. Close the game if it runs, then try again."),
                    "err",
                );
                false
            }
        }
    }

    pub fn start_game(&mut self) {
        if !self.save_game_settings() {
            return;
        }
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
                let text = if self.cache_filled() {
                    format!("Game started.{note}")
                } else {
                    format!(
                        "Game started. The first start builds every pipeline before you can play (5-15 min, \
                         the counter at the top of its window): leave it running.{note}"
                    )
                };
                self.say(text, if backup.is_err() { "attn" } else { "ok" });
            }
            Err(e) => self.say(
                format!("The game did not start: {e}. Check the paths in Tools > Advanced."),
                "err",
            ),
        }
    }

    /// Asks the running game to close; a second press ends it at once.
    pub fn close_game(&mut self) {
        let Some(g) = &self.game else { return };
        if self.closing.is_some() {
            g.cancel();
        } else {
            g.close();
            self.closing = Some(Instant::now());
            self.say("Closing the game…", "attn");
        }
    }

    pub fn play_or_close(&mut self) {
        if self.game.is_some() {
            self.close_game();
        } else if self.blockers().is_empty() {
            self.start_game();
        }
    }

    pub fn create_desktop_shortcut(&mut self) {
        let blockers = self.blockers();
        if !blockers.is_empty() {
            self.say(format!("Cannot create shortcut: {}", blockers.join("; ")), "err");
            return;
        }
        if self.game_page.dirty() {
            let data = self.data_dir();
            if let Err(e) = self.game_page.save(&data) {
                self.say(format!("Game settings not saved: {e}"), "err");
                return;
            }
            self.rederive();
        }
        if self.user.game_exe.is_none()
            && std::env::var_os("VICTORYX_GAME_DIR").is_some()
            && let Some(exe) = self.d.facts.paths.game_exe.clone()
        {
            self.user.game_exe = Some(exe);
        }
        if let Err(e) = self.user.save() {
            self.say(format!("Saving settings failed: {e}"), "err");
            return;
        }
        self.saved = toml::to_string(&self.user).unwrap_or_default();
        self.rederive();
        let info = self.game_info();
        match crate::shortcut::create_desktop_shortcut(&info) {
            Ok(path) => self.say(format!("Desktop shortcut created: {}", path.display()), "ok"),
            Err(e) => self.say(format!("Desktop shortcut not created: {e}"), "err"),
        }
    }

    /// The game's events, the copy's end. Whether anything changed.
    pub fn poll(&mut self) {
        let mut exited_now = None;
        let mut finished = false;
        if let Some(g) = &self.game {
            while let Ok(ev) = g.rx.try_recv() {
                match ev {
                    Event::Line(l) => self.game_log.push(l),
                    Event::Exit(code) => {
                        self.game_exit = Some(code);
                        exited_now = Some(code);
                    }
                    Event::OutputDone => finished = true,
                }
            }
            if self.game_log.len() > 20_000 {
                self.game_log.drain(..self.game_log.len() - 20_000);
            }
        }
        if !finished
            && let Some(code) = exited_now
        {
            self.say(
                format!(
                    "Game exited with code {}; still collecting its output...",
                    exit_text(code)
                ),
                if code == Some(0) { "ok" } else { "attn" },
            );
        }
        if finished
            && let Some(code) = self.game_exit
            && self.game.is_some()
        {
            self.game = None;
            self.closing = None;
            self.say(
                format!("Game exited with code {}", exit_text(code)),
                if code == Some(0) { "ok" } else { "attn" },
            );
            self.runs.at = None;
            self.rederive();
        }
        if let Some(job) = &self.copy
            && let Some(done) = job.progress().done
        {
            let what = job.what.clone();
            match done {
                Ok(w) => self.say(format!("{what} imported: {w}."), "ok"),
                Err(e) => self.say(format!("{what} not imported: {e}"), "attn"),
            }
            self.copy = None;
            self.rederive();
        }
        if self.import_started && self.copy.is_none() {
            self.import_offer = false;
            self.import_started = false;
            self.user.import_offer_answered = true;
        }
    }

    pub fn start_copy(&mut self, what: &str, items: Vec<CopyItem>) {
        if self.copying() || self.game.is_some() {
            return;
        }
        self.copy = Some(CopyJob::start(what, items, self.wake.clone()));
    }

    // --- Profiles and set up for this PC (app/play.rs, app.rs) ------------------------------

    pub fn recommended_profile(&self) -> Profile {
        let vram = self.hw.gpu().map_or(0, |g| g.dedicated_vram) as f64 / (1u64 << 30) as f64;
        let four_k = self.hw.monitor.as_ref().is_some_and(|m| m.width >= 3200);
        if vram >= 11.5 && !four_k {
            Profile::Quality
        } else {
            Profile::Performance
        }
    }

    pub fn profile_values(&self, p: Profile) -> Vec<(&'static str, &'static str)> {
        match p {
            Profile::Quality => crate::recommend::best(&self.hw),
            Profile::Performance => {
                let series_s = self.d.plan.decisions.console == crate::profile::Console::SeriesS;
                crate::recommend::settings(&self.hw, series_s)
            }
            Profile::Ps5Pro => crate::recommend::ps5_pro(&self.hw),
        }
    }

    pub fn apply_profile(&mut self, p: Profile) -> usize {
        match p {
            Profile::Quality => self.apply_best(),
            Profile::Performance => self.apply_recommended(),
            Profile::Ps5Pro => self.apply_ps5_pro(),
        }
    }

    fn apply_ps5_pro(&mut self) -> usize {
        self.user.console = ConsoleChoice::SeriesX;
        self.rederive();
        let data = self.data_dir();
        let mut n = 0;
        for (k, v) in crate::recommend::ps5_pro(&self.hw) {
            if self.game_page.propose(&data, k, v) {
                n += 1;
            }
        }
        self.say(
            if n == 0 {
                "Already on the PS5 Pro preset (Series X texture pool).".to_owned()
            } else {
                format!(
                    "PS5 Pro preset (Series X): {n} game settings changed (see Game settings); saved at the next Play."
                )
            },
            "ok",
        );
        n
    }

    fn apply_best(&mut self) -> usize {
        let data = self.data_dir();
        let mut n = 0;
        for (k, v) in crate::recommend::best(&self.hw) {
            if self.game_page.propose(&data, k, v) {
                n += 1;
            }
        }
        self.say(
            if n == 0 {
                "Already on the Best preset.".to_owned()
            } else {
                format!("Best preset: {n} game settings changed (see Game settings); saved at the next Play.")
            },
            "ok",
        );
        n
    }

    fn apply_recommended(&mut self) -> usize {
        self.user.console = ConsoleChoice::Auto;
        self.user.stream_budget = BudgetChoice::Auto;
        self.user.frame_rate = 60;
        self.rederive();
        let series_s = self.d.plan.decisions.console == crate::profile::Console::SeriesS;
        let data = self.data_dir();
        let mut n = 0;
        for (k, v) in crate::recommend::settings(&self.hw, series_s) {
            if self.game_page.propose(&data, k, v) {
                n += 1;
            }
        }
        self.say(
            if n == 0 {
                "Already as recommended for this PC.".to_owned()
            } else {
                format!(
                    "Recommended for this PC: {n} game settings changed (see Game settings); saved at the next Play."
                )
            },
            "ok",
        );
        n
    }

    /// "Set up for this PC": reads the hardware again and applies the profile recommended for it.
    pub fn detect_and_apply(&mut self) {
        self.hw = hw::detect();
        self.game_page.vendor = self.hw.gpu().map_or(0, |g| g.vendor_id);
        self.rederive();
        let p = self.recommended_profile();
        self.toasts.clear();
        let n = self.apply_profile(p);
        self.toasts.clear();
        self.user.detected_at = Some(crate::state::now());
        self.say(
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
            "ok",
        );
    }

    // --- The launch bar (app/chrome.rs) -----------------------------------------------------

    pub fn launch_size(&mut self) -> String {
        let data = self.data_dir();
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

    pub fn launch_summary(&mut self) -> Vec<String> {
        let data = self.data_dir();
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
        parts
    }

    /// The cache's figures, counted again on a thread when older than a few seconds.
    pub fn cache_figures(&mut self) -> Option<CacheStats> {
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

    pub fn zip_report(&mut self) {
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
                self.say(format!("Report zip written: {}", p.display()), "ok");
            }
            Err(e) => self.say(format!("Report zip not written: {e}"), "err"),
        }
    }
}

pub fn exit_text(code: Option<i32>) -> String {
    code.map_or("?".into(), |c| format!("{c} (0x{:08X})", c as u32))
}

/// A release tag as people say it: its last part when that is the build number (`r9`).
pub fn short_tag(tag: &str) -> String {
    tag.rsplit('-')
        .next()
        .filter(|t| t.starts_with('r'))
        .unwrap_or(tag)
        .to_owned()
}

/// Why the game cannot start, in plain words with what to do.
pub fn plain_blocker(b: &str) -> String {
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
