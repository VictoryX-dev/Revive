//! What the user chose, persisted in `%LOCALAPPDATA%\ReVIve\launcher.toml`,
//! and where things are found when the user has not chosen.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

pub const GAME_EXE: &str = "game_scarlett_master.exe";
/// The runtime as the package ships it and a source tree builds it (`cargo build -p victory`).
pub const RUNTIME_EXE: &str = "revive-runtime.exe";
/// The runtime's earlier name (VictoryX's packages, older source trees): looked for after [`RUNTIME_EXE`],
/// so that a folder with either works.
pub const RUNTIME_EXE_OLD: &str = "victory.exe";
/// What the runtime loads FidelityFX through (`REVIVE_FSR_PATH`'s folder).
pub const FSR_LOADER_DLL: &str = "amd_fidelityfx_loader_dx12.dll";
pub const FSR_UPSCALER_DLL: &str = "amd_fidelityfx_upscaler_dx12.dll";
pub const FSR_FRAMEGEN_DLL: &str = "amd_fidelityfx_framegeneration_dx12.dll";
pub const FSR_DENOISER_DLL: &str = "amd_fidelityfx_denoiser_dx12.dll";
/// NVIDIA's DLSS (`REVIVE_DLSS_PATH`'s folder). The package carries nothing of
/// NVIDIA's: DLSS's DLLs are under NVIDIA's licence.
pub const DLSS_DLL: &str = "nvngx_dlss.dll";
#[allow(dead_code)]
pub const DLSS_RR_DLL: &str = "nvngx_dlssd.dll";
/// Intel's XeSS (`REVIVE_XESS_PATH`'s folder). ReVIve ships nothing of Intel's.
pub const XESS_DLL: &str = "libxess.dll";
pub const XESS_FG_DLL: &str = "libxess_fg.dll";
pub const XELL_DLL: &str = "libxell.dll";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConsoleChoice {
    #[default]
    Auto,
    SeriesX,
    SeriesS,
}

impl ConsoleChoice {
    /// `--console auto|series-x|series-s` on the command line.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "series-x" | "x" => Some(Self::SeriesX),
            "series-s" | "s" | "low-end" => Some(Self::SeriesS),
            _ => None,
        }
    }
}

/// The title's budget for streamed memory (`--stream-budget`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BudgetChoice {
    /// The game menu's start option when it has one, else from the card's memory.
    #[default]
    Auto,
    /// [`UserSettings::stream_budget_mb`].
    Custom,
}

/// A start option the launcher can fix for the run, or leave to the game menu.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Pick {
    /// Not set: the game menu's start option (F10, kept in menu_style.ini) decides.
    #[default]
    Game,
    On,
    Off,
}

/// `REVIVE_PROMPTS`: the button pictures the title shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PromptsChoice {
    Game,
    /// Key caps without a pad, PlayStation symbols with a DualSense, else Xbox.
    #[default]
    Auto,
    Xbox,
    PlayStation,
    Keys,
}

impl PromptsChoice {
    pub const ALL: [PromptsChoice; 5] = [Self::Game, Self::Auto, Self::Xbox, Self::PlayStation, Self::Keys];
    /// The variable's value (none: left to the game menu).
    pub fn value(self) -> Option<&'static str> {
        match self {
            Self::Game => None,
            Self::Auto => Some("auto"),
            Self::Xbox => Some("xbox"),
            Self::PlayStation => Some("playstation"),
            Self::Keys => Some("keys"),
        }
    }
}

/// `REVIVE_DISPLAY_MODE`: the window at the start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DisplayChoice {
    #[default]
    Game,
    Windowed,
    Borderless,
    Fullscreen,
}

impl DisplayChoice {
    pub const ALL: [DisplayChoice; 4] = [Self::Game, Self::Windowed, Self::Borderless, Self::Fullscreen];
    pub fn value(self) -> Option<&'static str> {
        match self {
            Self::Game => None,
            Self::Windowed => Some("windowed"),
            Self::Borderless => Some("borderless"),
            Self::Fullscreen => Some("fullscreen"),
        }
    }
}

/// The frame-rate caps offered (`REVIVE_FRAME_RATE`; 0: left to the game menu).
pub const FRAME_RATES: [u32; 6] = [0, 30, 40, 60, 120, 240];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct UserSettings {
    // Paths (None: discovered).
    pub game_exe: Option<PathBuf>,
    pub runtime_exe: Option<PathBuf>,
    /// The FidelityFX DLLs (`REVIVE_FSR_PATH`).
    pub fidelityfx_dir: Option<PathBuf>,
    /// NVIDIA's DLSS DLLs (`REVIVE_DLSS_PATH`).
    pub dlss_dir: Option<PathBuf>,
    /// Intel's XeSS / XeFG DLLs (`REVIVE_XESS_PATH`).
    pub xess_dir: Option<PathBuf>,
    /// The runtime's cache (`REVIVE_CACHE_DIR`; None: [`default_cache_dir`]).
    pub game_cache_dir: Option<PathBuf>,
    /// The game's saves and settings (`REVIVE_DATA_DIR`; None: [`default_data_dir`]).
    pub game_data_dir: Option<PathBuf>,

    pub console: ConsoleChoice,
    pub stream_budget: BudgetChoice,
    /// `--stream-budget` with [`BudgetChoice::Custom`].
    pub stream_budget_mb: u32,
    /// `REVIVE_FRAME_RATE` (0: the game menu's frame-rate cap).
    pub frame_rate: u32,
    /// Keep the game's intro video (else `-skipToIIS` for the title).
    pub intro_video: bool,
    /// `REVIVE_TRAINER=1`: mod menus get the controller page they share.
    pub trainer: bool,
    /// `REVIVE_DS_TRIGGERS`: DualSense adaptive triggers.
    pub ds_triggers: Pick,
    pub prompts: PromptsChoice,
    /// `REVIVE_PERF_OVERLAY`: the performance panel (F9 in game).
    pub perf_overlay: Pick,
    pub display_mode: DisplayChoice,
    /// `REVIVE_LOG` (None: the runtime's default).
    pub log_level: Option<String>,
    /// Extra variables, like a line added to the reference launch.ps1; win over everything else.
    pub extra_env: BTreeMap<String, String>,
    /// The launcher's editor text for [`Self::extra_env`], kept so that lines switched off
    /// with `#` survive a restart. Presentation only: the plan reads `extra_env`.
    pub extra_env_text: String,
    /// The first-run walkthrough was gone through or closed.
    pub walkthrough_seen: bool,
    /// The offer to import saves from an earlier install was answered.
    pub import_offer_answered: bool,
    /// The fixes picked on the Fix problems page: a fix's key to its value (none: its default).
    pub fixes: BTreeMap<String, String>,
    /// When "Set up for this PC" last applied the settings recommended for this PC (seconds since
    /// 1970): the first-run steps on Play count that step as done.
    pub detected_at: Option<u64>,
    /// A settings import or explicit choice of defaults takes precedence over first-run tuning.
    pub skip_first_tune: bool,
    /// A plain dark window instead of the picture behind it and the glass panels.
    pub plain_background: bool,
    /// The window's colour theme, by the name the page gives it (js/themes.js): the in-game menus
    /// take it too (`REVIVE_THEME`). Empty: ReVIve Red.
    pub theme: String,
}

impl Default for UserSettings {
    fn default() -> Self {
        Self {
            game_exe: None,
            runtime_exe: None,
            fidelityfx_dir: None,
            dlss_dir: None,
            xess_dir: None,
            game_cache_dir: None,
            game_data_dir: None,
            console: ConsoleChoice::Auto,
            stream_budget: BudgetChoice::Auto,
            stream_budget_mb: 2000,
            // the reference launcher: 60 unless its options.ini says otherwise.
            frame_rate: 60,
            intro_video: false,
            // The known-stable environment (the reference launch.ps1) sets these three.
            trainer: true,
            ds_triggers: Pick::On,
            prompts: PromptsChoice::Auto,
            perf_overlay: Pick::Game,
            display_mode: DisplayChoice::Game,
            log_level: None,
            extra_env: BTreeMap::new(),
            extra_env_text: String::new(),
            walkthrough_seen: false,
            import_offer_answered: false,
            fixes: BTreeMap::new(),
            detected_at: None,
            skip_first_tune: false,
            plain_background: false,
            theme: String::new(),
        }
    }
}

/// `%LOCALAPPDATA%\ReVIve`: ReVIve's own isolated launcher, saves, and cache folder.
pub fn app_dir() -> PathBuf {
    local_appdata().join("ReVIve")
}

/// `%LOCALAPPDATA%\ReVIve`: kept for source compatibility with callers expecting [`game_dir`].
#[allow(dead_code)]
pub fn game_dir() -> PathBuf {
    app_dir()
}

/// Summary of one-time legacy `%LOCALAPPDATA%\VictoryX` -> `%LOCALAPPDATA%\ReVIve` migration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LegacyMigration {
    pub moved_cache: bool,
    pub migrated_settings: bool,
    pub migrated_state: bool,
    pub copied_saves: bool,
}

impl LegacyMigration {
    pub fn any(&self) -> bool {
        self.moved_cache || self.migrated_settings || self.migrated_state || self.copied_saves
    }
}

/// Runs safe one-time migration from `%LOCALAPPDATA%\VictoryX` into `%LOCALAPPDATA%\ReVIve`
/// (idempotent; replaces the old `larp` -> `game` rename).
pub fn move_old_game_dir() -> Result<bool, String> {
    Ok(ensure_legacy_migrated().any())
}

/// Runs [`migrate_legacy_in`] against [`local_appdata`] at most once per process.
/// During `cargo test`, never touches a non-temporary `%LOCALAPPDATA%`.
pub fn ensure_legacy_migrated() -> LegacyMigration {
    static ONCE: OnceLock<LegacyMigration> = OnceLock::new();
    let local = local_appdata();
    #[cfg(test)]
    if !local.starts_with(std::env::temp_dir()) {
        return LegacyMigration::default();
    }
    ONCE.get_or_init(|| migrate_legacy_in(&local)).clone()
}

fn atomic_write_bytes(to: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let tmp = to.with_file_name(format!(".revive-mig-{}-{id}.tmp", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    let res = std::fs::rename(&tmp, to);
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

fn dir_has_regular_file(dir: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(dir) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return false;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    rd.flatten().any(|e| {
        let Ok(ft) = e.file_type() else { return false };
        if ft.is_symlink() {
            false
        } else if ft.is_file() {
            true
        } else if ft.is_dir() {
            dir_has_regular_file(&e.path())
        } else {
            false
        }
    })
}

/// Whether `<data>\7952987A\{saves,storage}` holds at least one real (non-symlink) file.
pub fn has_any_save_or_storage(data: &Path) -> bool {
    let title = crate::gamedata::title_dir(data);
    dir_has_regular_file(&title.join("saves")) || dir_has_regular_file(&title.join("storage"))
}

fn copy_tree_no_symlinks(from: &Path, to: &Path) -> std::io::Result<usize> {
    let Ok(meta) = std::fs::symlink_metadata(from) else {
        return Ok(0);
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Ok(0);
    }
    let mut copied = 0usize;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let src = entry.path();
        let dst = to.join(entry.file_name());
        if ft.is_dir() {
            copied += copy_tree_no_symlinks(&src, &dst)?;
        } else if ft.is_file() {
            let bytes = std::fs::read(&src)?;
            atomic_write_bytes(&dst, &bytes)?;
            copied += 1;
        }
    }
    Ok(copied)
}

fn upgrade_env_lhs(lhs: &str) -> String {
    let trimmed = lhs.trim_end();
    let id_start = trimmed
        .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .map_or(0, |i| i + 1);
    let ident = &trimmed[id_start..];
    if ident.len() > 9 && ident[..9].eq_ignore_ascii_case("VICTORYX_") {
        let mut out = String::with_capacity(lhs.len());
        out.push_str(&lhs[..id_start]);
        out.push_str("REVIVE_");
        out.push_str(&lhs[id_start + 9..]);
        out
    } else {
        lhs.to_owned()
    }
}

fn upgrade_extra_env_text(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut out_lines = Vec::new();
    for line in text.lines() {
        if let Some(open) = line.find("@{") {
            let close = line[open + 2..]
                .rfind('}')
                .map_or(line.len(), |j| open + 2 + j);
            let inner = &line[open + 2..close];
            let upgraded_inner = inner
                .split(';')
                .map(|seg| match seg.split_once('=') {
                    Some((k, v)) => format!("{}={v}", upgrade_env_lhs(k)),
                    None => seg.to_owned(),
                })
                .collect::<Vec<_>>()
                .join(";");
            let mut rebuilt = String::with_capacity(line.len());
            rebuilt.push_str(&line[..open + 2]);
            rebuilt.push_str(&upgraded_inner);
            rebuilt.push_str(&line[close..]);
            out_lines.push(rebuilt);
        } else if let Some((k, v)) = line.split_once('=') {
            out_lines.push(format!("{}={v}", upgrade_env_lhs(k)));
        } else {
            out_lines.push(line.to_owned());
        }
    }
    let mut joined = out_lines.join("\n");
    if text.ends_with('\n') {
        joined.push('\n');
    }
    joined
}

/// Upgrades any legacy `VICTORYX_<REST>` keys in `extra_env` and `extra_env_text` to `REVIVE_<REST>`.
pub fn upgrade_legacy_env(user: &mut UserSettings) {
    let old_map = std::mem::take(&mut user.extra_env);
    let mut kept_revive = BTreeMap::new();
    let mut migrated_vx = Vec::new();
    for (k, v) in old_map {
        if k.len() > 9 && k[..9].eq_ignore_ascii_case("VICTORYX_") {
            migrated_vx.push((format!("REVIVE_{}", &k[9..]), v));
        } else {
            kept_revive.insert(k, v);
        }
    }
    for (new_k, v) in migrated_vx {
        if !kept_revive.keys().any(|existing| existing.eq_ignore_ascii_case(&new_k)) {
            kept_revive.insert(new_k, v);
        }
    }
    user.extra_env = kept_revive;
    user.extra_env_text = upgrade_extra_env_text(&user.extra_env_text);
}

/// Pure, one-time migration from `<local>\VictoryX` into `<local>\ReVIve`:
/// 1. Moves `<local>\VictoryX\game\revive-cache` -> `<local>\ReVIve\cache` (never touching `VictoryX\game\cache`).
/// 2. Upgrades `<local>\VictoryX\launcher.toml` (`VICTORYX_*` -> `REVIVE_*`, dropping any `VictoryX`
///    `game_cache_dir` / `game_data_dir` overrides) -> `<local>\ReVIve\launcher.toml` and copies `state.json`.
/// 3. Copies `<local>\VictoryX\game\data\7952987A\{saves,storage}` -> `<local>\ReVIve\data\7952987A\{saves,storage}`
///    (skipping symlinks and never bringing over foreign `settings.ini`).
pub fn migrate_legacy_in(local: &Path) -> LegacyMigration {
    let mut out = LegacyMigration::default();
    let revive_dir = local.join("ReVIve");
    let vx_dir = local.join("VictoryX");

    // 1. ReVIve-only cache move (NEVER touch shared VictoryX\game\cache).
    let revive_cache = revive_dir.join("cache");
    let old_revive_cache = vx_dir.join("game").join("revive-cache");
    if !revive_cache.exists()
        && std::fs::symlink_metadata(&old_revive_cache)
            .is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
    {
        let _ = std::fs::create_dir_all(&revive_dir);
        if std::fs::rename(&old_revive_cache, &revive_cache).is_ok() {
            out.moved_cache = true;
        }
    }

    // 2. launcher.toml & state.json one-time migration.
    let dst_toml = revive_dir.join("launcher.toml");
    let src_toml = vx_dir.join("launcher.toml");
    if !dst_toml.exists() && src_toml.is_file() {
        let mut s = UserSettings::load_from(&src_toml);
        upgrade_legacy_env(&mut s);
        if s.game_cache_dir
            .as_deref()
            .is_some_and(|p| crate::gamedata::is_under(p, &vx_dir))
        {
            s.game_cache_dir = None;
        }
        if s.game_data_dir
            .as_deref()
            .is_some_and(|p| crate::gamedata::is_under(p, &vx_dir))
        {
            s.game_data_dir = None;
        }
        if let Ok(serialized) = toml::to_string_pretty(&s)
            && atomic_write_bytes(&dst_toml, serialized.as_bytes()).is_ok()
        {
            out.migrated_settings = true;
        }
    }

    let dst_state = revive_dir.join("state.json");
    let src_state = vx_dir.join("state.json");
    if !dst_state.exists()
        && src_state.is_file()
        && let Ok(bytes) = std::fs::read(&src_state)
        && atomic_write_bytes(&dst_state, &bytes).is_ok()
    {
        out.migrated_state = true;
    }

    // 3. Safe saves-only auto-migration (saves/ + storage/ only, NEVER raw settings.ini).
    let revive_data = revive_dir.join("data");
    let vx_data = vx_dir.join("game").join("data");
    if !has_any_save_or_storage(&revive_data) && has_any_save_or_storage(&vx_data) {
        let src_title = crate::gamedata::title_dir(&vx_data);
        let dst_title = crate::gamedata::title_dir(&revive_data);
        let mut total_copied = 0usize;
        for sub in ["saves", "storage"] {
            if let Ok(n) = copy_tree_no_symlinks(&src_title.join(sub), &dst_title.join(sub)) {
                total_copied += n;
            }
        }
        if total_copied > 0 {
            out.copied_saves = true;
        }
    }

    out
}

/// Alias for [`migrate_legacy_in`].
#[allow(dead_code)]
pub fn migrate_legacy_install_in(local: &Path) -> LegacyMigration {
    migrate_legacy_in(local)
}

/// Whether a folder holds a file anywhere below it (or cannot be read, to be safe).
#[cfg(test)]
fn holds_files(dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else { return true };
    rd.flatten().any(|e| match e.file_type() {
        Ok(t) if t.is_dir() => holds_files(&e.path()),
        _ => true,
    })
}

/// The game's saves, settings and storage (`REVIVE_DATA_DIR`).
pub fn default_data_dir() -> PathBuf {
    app_dir().join("data")
}

/// The runtime's shaders and pipelines (`REVIVE_CACHE_DIR`).
pub fn default_cache_dir() -> PathBuf {
    app_dir().join("cache")
}

/// The build in the header and the Contact page: the package's version and
/// commit (`scripts/package.ps1` sets them), else a developer's build.
pub fn build_text() -> String {
    match (option_env!("REVIVE_VERSION"), option_env!("REVIVE_COMMIT")) {
        (Some(v), Some(c)) if !c.is_empty() => format!("v{v} · build {c}"),
        (None, Some(c)) if !c.is_empty() => format!("build {c}"),
        _ => "developer build".into(),
    }
}

const fn cstr_as_str(c: &'static std::ffi::CStr) -> &'static str {
    match c.to_str() {
        Ok(s) => s,
        Err(_) => "",
    }
}

/// The official Fluxer community server invite link for Project ReVIve.
/// Backed by a NUL-terminated C string literal so binary string scanners see a clean boundary in `.rdata`.
pub const FLUXER_COMMUNITY: &str = cstr_as_str(c"https://fluxer.gg/csjrY4Ex");

/// The Telegram channel of the project's updates (its address keeps the earlier name).
pub const TELEGRAM_CHANNEL: &str = cstr_as_str(c"https://t.me/victoryx_updates");

/// Opens `url` in the default browser (Explorer hands it on).
pub fn open_in_browser(url: &str) -> std::io::Result<()> {
    std::process::Command::new("explorer.exe").arg(url).spawn().map(|_| ())
}

pub fn local_appdata() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

pub fn settings_path() -> PathBuf {
    app_dir().join("launcher.toml")
}

fn chosen(p: &Option<PathBuf>) -> Option<PathBuf> {
    p.clone().filter(|p| !p.as_os_str().is_empty())
}

impl UserSettings {
    pub fn load() -> Self {
        let _ = ensure_legacy_migrated();
        Self::load_from(&settings_path())
    }

    pub fn load_from(path: &Path) -> Self {
        let mut s: Self = std::fs::read_to_string(path)
            .ok()
            .and_then(|t| toml::from_str(&t).ok())
            .unwrap_or_default();
        upgrade_legacy_env(&mut s);
        s
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = settings_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, toml::to_string_pretty(self)?)?;
        Ok(())
    }

    /// The settings with every unset path filled in by discovery.
    pub fn resolved_paths(&self) -> ResolvedPaths {
        // A chosen runtime that is gone (an update moved the package to ReVIve's folder, or
        // victory.exe became revive-runtime.exe) gives way to one found; with none found it
        // stays, so that its check says what is missing.
        let runtime_exe = match chosen(&self.runtime_exe) {
            Some(p) if p.is_file() => Some(p),
            picked => discover_runtimes().into_iter().next().or(picked),
        };
        let beside = runtime_exe.as_deref().and_then(Path::parent).map(Path::to_path_buf);
        ResolvedPaths {
            game_exe: chosen(&self.game_exe).or_else(discover_game_exe),
            fidelityfx_dir: chosen(&self.fidelityfx_dir).or_else(|| discover_fidelityfx(beside.as_deref())),
            dlss_dir: chosen(&self.dlss_dir).or_else(|| discover_dlss(beside.as_deref())),
            xess_dir: chosen(&self.xess_dir).or_else(|| discover_xess(beside.as_deref())),
            runtime_exe,
            cache_dir: chosen(&self.game_cache_dir).unwrap_or_else(default_cache_dir),
            data_dir: chosen(&self.game_data_dir).unwrap_or_else(default_data_dir),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedPaths {
    pub game_exe: Option<PathBuf>,
    pub runtime_exe: Option<PathBuf>,
    pub fidelityfx_dir: Option<PathBuf>,
    pub dlss_dir: Option<PathBuf>,
    pub xess_dir: Option<PathBuf>,
    pub cache_dir: PathBuf,
    pub data_dir: PathBuf,
}

impl Default for ResolvedPaths {
    fn default() -> Self {
        Self {
            game_exe: None,
            runtime_exe: None,
            fidelityfx_dir: None,
            dlss_dir: None,
            xess_dir: None,
            cache_dir: default_cache_dir(),
            data_dir: default_data_dir(),
        }
    }
}

impl ResolvedPaths {
    /// The package's folder (the runtime exe's): the run's working directory,
    /// as the reference launcher runs it.
    pub fn workdir(&self) -> Option<PathBuf> {
        self.runtime_exe
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
    }

    /// Whether the DLSS folder of a run with `env` has the file `dll`.
    pub fn has_dlss_file(&self, env: &std::collections::BTreeMap<String, String>, dll: &str) -> bool {
        env.get("REVIVE_DLSS_PATH")
            .or_else(|| env.get("VICTORYX_DLSS_PATH"))
            .map(Path::new)
            .or(self.dlss_dir.as_deref())
            .is_some_and(|p| p.join(dll).is_file())
    }
}

/// What a path check says, for the GUI and `--print-profile`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Check {
    Ok(String),
    Warn(String),
    Bad(String),
}

impl Check {
    pub fn text(&self) -> &str {
        match self {
            Check::Ok(s) | Check::Warn(s) | Check::Bad(s) => s,
        }
    }
}

pub fn check_game_exe(p: Option<&Path>) -> Check {
    match p {
        None => Check::Bad(format!("not set: pick your own dump's {GAME_EXE}")),
        Some(p) if !p.is_file() => Check::Bad(format!("{} does not exist", p.display())),
        Some(p) if !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) => Check::Bad("not an .exe".into()),
        Some(p) => {
            let dir = p.parent().unwrap_or(Path::new("."));
            if dir.join("shaders.rpf").is_file() {
                Check::Ok("found, shaders.rpf beside it".into())
            } else {
                Check::Warn("found, but no shaders.rpf beside it".into())
            }
        }
    }
}

/// The runtime exe, and what its `--version` said when it was asked (`revive-runtime <version>`).
pub fn check_runtime_exe(p: Option<&Path>, version: Option<&str>) -> Check {
    match p {
        None => Check::Bad(format!(
            "no {RUNTIME_EXE} beside the launcher (or runtime\\target\\release\\{RUNTIME_EXE} in a source tree): pick it"
        )),
        Some(p) if !p.is_file() => Check::Bad(format!("{} does not exist", p.display())),
        Some(_) if version.is_some_and(|v| !is_vx_runtime_version(v)) => Check::Bad(format!(
            "not the ReVIve runtime (its --version says \"{}\"): an older runtime does not take these settings",
            version.unwrap_or_default().trim()
        )),
        Some(p)
            if p.file_name()
                .is_some_and(|n| !n.eq_ignore_ascii_case(RUNTIME_EXE) && !n.eq_ignore_ascii_case(RUNTIME_EXE_OLD)) =>
        {
            Check::Warn(format!("not named {RUNTIME_EXE}"))
        }
        Some(_) => match version {
            Some(v) => Check::Ok(format!("found: {}", v.trim())),
            None => Check::Ok("found".into()),
        },
    }
}

/// The compiled replacement shaders the runtime reads, found as it finds them
/// (`vx-gpu` `shader_replace::folder`): `shader-replace\` beside the runtime
/// exe, else one folder up (a build's `target\shader-replace`), else two.
/// Without them the runtime does not start.
pub fn runtime_shaders(runtime_exe: &Path) -> Option<PathBuf> {
    let at = runtime_exe.parent()?;
    [Some(at), at.parent(), at.parent().and_then(Path::parent)]
        .into_iter()
        .flatten()
        .map(|d| d.join("shader-replace"))
        .find(|d| d.is_dir())
}

/// `revive-runtime <version>` (or `victoryx-runtime <version>`, the same runtime before the rename),
/// as clap prints the runtime's `--version`.
pub fn is_vx_runtime_version(v: &str) -> bool {
    v.lines()
        .map(|l| l.trim_start().to_ascii_lowercase())
        .any(|l| l.starts_with("revive-runtime ") || l.starts_with("victoryx-runtime "))
}

/// The FidelityFX folder: what the runtime loads (the loader), and the
/// upscaler, frame-generation and Ray Regeneration denoiser DLLs it loads in turn.
pub struct FsrCheck {
    pub check: Check,
    pub loader: bool,
    pub upscaler: bool,
    pub framegen: bool,
    pub denoiser: bool,
}

pub fn check_fidelityfx(p: Option<&Path>) -> FsrCheck {
    let none = |check| FsrCheck {
        check,
        loader: false,
        upscaler: false,
        framegen: false,
        denoiser: false,
    };
    let Some(p) = p else {
        return none(Check::Warn(
            "no fidelityfx\\ (or fsr\\) folder beside the runtime: FSR is not offered in the game menu".into(),
        ));
    };
    if !p.is_dir() {
        return none(Check::Bad(format!("{} is not a folder", p.display())));
    }
    let (loader, upscaler, framegen, denoiser) = (
        p.join(FSR_LOADER_DLL).is_file(),
        p.join(FSR_UPSCALER_DLL).is_file(),
        p.join(FSR_FRAMEGEN_DLL).is_file(),
        p.join(FSR_DENOISER_DLL).is_file(),
    );
    let check = match (loader, upscaler, framegen, denoiser) {
        (false, _, _, _) => Check::Bad(format!("no {FSR_LOADER_DLL} here: FSR does not load")),
        (true, false, _, _) => Check::Bad(format!("no {FSR_UPSCALER_DLL} here: no FSR upscaling")),
        (true, true, false, _) => Check::Warn(format!("no {FSR_FRAMEGEN_DLL}: no FSR frame generation")),
        (true, true, true, false) => Check::Ok("loader, upscaler and frame generation found".into()),
        (true, true, true, true) => {
            Check::Ok("loader, upscaler, frame generation and Ray Regeneration denoiser found".into())
        }
    };
    FsrCheck {
        check,
        loader,
        upscaler,
        framegen,
        denoiser,
    }
}

/// The DLSS folder and whether `nvngx_dlss.dll` is in it.
pub fn check_dlss(p: Option<&Path>) -> (Check, bool) {
    let Some(p) = p else {
        return (
            Check::Warn("no dlss\\ folder beside the runtime: DLSS is not offered in the game menu".into()),
            false,
        );
    };
    if !p.is_dir() {
        return (Check::Bad(format!("{} is not a folder", p.display())), false);
    }
    if p.join(DLSS_DLL).is_file() {
        (Check::Ok(format!("{DLSS_DLL} found")), true)
    } else {
        (Check::Bad(format!("no {DLSS_DLL} here")), false)
    }
}

/// The Intel XeSS folder: `libxess.dll` for XeSS upscaling, and
/// `libxess_fg.dll` + `libxell.dll` for XeFG frame generation.
pub struct XeSsCheck {
    pub check: Check,
    pub upscaler: bool,
    pub framegen: bool,
}

pub fn check_xess(p: Option<&Path>) -> XeSsCheck {
    let none = |check| XeSsCheck {
        check,
        upscaler: false,
        framegen: false,
    };
    let Some(p) = p else {
        return none(Check::Warn(
            "no xess\\ folder beside the runtime: XeSS / XeFG is not offered unless placed in xess\\".into(),
        ));
    };
    if !p.is_dir() {
        return none(Check::Bad(format!("{} is not a folder", p.display())));
    }
    let upscaler = p.join(XESS_DLL).is_file();
    let framegen = p.join(XESS_FG_DLL).is_file() && p.join(XELL_DLL).is_file();
    let check = match (upscaler, framegen) {
        (true, true) => Check::Ok(format!("{XESS_DLL} and XeFG frame generation found")),
        (true, false) => Check::Ok(format!(
            "{XESS_DLL} found (add {XESS_FG_DLL} + {XELL_DLL} for XeFG)"
        )),
        (false, true) => Check::Warn(format!(
            "XeFG DLLs found, but no {XESS_DLL} for XeSS upscaling"
        )),
        (false, false) => Check::Bad(format!("no {XESS_DLL} or {XESS_FG_DLL} here")),
    };
    XeSsCheck {
        check,
        upscaler,
        framegen,
    }
}

/// A folder the runtime writes to (cache, data): made here when missing.
pub fn check_dir(p: &Path) -> Check {
    if p.is_dir() {
        Check::Ok("exists".into())
    } else if std::fs::create_dir_all(p).is_ok() {
        Check::Ok("created".into())
    } else {
        Check::Bad("cannot be created (no such drive, or no permission)".into())
    }
}

// ---------------------------------------------------------------------------
// Discovery.

/// Known places, most preferred first: `revive-runtime.exe`, then `victory.exe`, beside the launcher (the
/// package), then a source tree's builds found by walking up from the
/// launcher's exe and the working directory, release before diag.
pub fn runtime_candidates() -> Vec<PathBuf> {
    let beside = exe_dir().map(|d| [d.join(RUNTIME_EXE), d.join(RUNTIME_EXE_OLD)]);
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut walk = |start: Option<PathBuf>| {
        let mut at = start;
        while let Some(dir) = at {
            roots.push(dir.join("runtime"));
            at = dir.parent().map(Path::to_path_buf);
        }
    };
    walk(exe_dir());
    walk(std::env::current_dir().ok());
    let mut out: Vec<PathBuf> = beside.into_iter().flatten().collect();
    for root in roots {
        for build in ["release", "diag"] {
            for name in [RUNTIME_EXE, RUNTIME_EXE_OLD] {
                let p = root.join("target").join(build).join(name);
                if !out.contains(&p) {
                    out.push(p);
                }
            }
        }
    }
    out
}

pub fn discover_runtimes() -> Vec<PathBuf> {
    runtime_candidates().into_iter().filter(|p| p.is_file()).collect()
}

/// `REVIVE_GAME_DIR` from the launcher's environment, else the game folder a
/// earlier install found in Downloads was set up with (its `game-dir.txt`).
pub fn discover_game_exe() -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(d) = std::env::var_os("REVIVE_GAME_DIR").filter(|v| !v.is_empty()) {
        dirs.push(PathBuf::from(d));
    }
    for install in crate::gamedata::suggested_install_folders() {
        if let Ok(t) = std::fs::read_to_string(install.join("game-dir.txt"))
            && let Some(line) = t.lines().next().map(str::trim).filter(|l| !l.is_empty())
        {
            dirs.push(PathBuf::from(line));
        }
    }
    dirs.into_iter().map(|d| d.join(GAME_EXE)).find(|p| p.is_file())
}

/// `fidelityfx\` beside the runtime exe, else `fsr\` (the runtime's own name), then
/// the same beside the launcher.
pub fn discover_fidelityfx(runtime_dir: Option<&Path>) -> Option<PathBuf> {
    let dirs = [runtime_dir.map(Path::to_path_buf), exe_dir()];
    dirs.iter()
        .flatten()
        .flat_map(|d| [d.join("fidelityfx"), d.join("fsr")])
        .find(|d| d.is_dir())
}

/// `dlss\` beside the runtime exe.
pub fn discover_dlss(runtime_dir: Option<&Path>) -> Option<PathBuf> {
    runtime_dir.map(|d| d.join("dlss")).filter(|d| d.is_dir())
}

/// `xess\` beside the runtime exe, else beside the launcher.
pub fn discover_xess(runtime_dir: Option<&Path>) -> Option<PathBuf> {
    let dirs = [runtime_dir.map(Path::to_path_buf), exe_dir()];
    dirs.iter().flatten().map(|d| d.join("xess")).find(|d| d.is_dir())
}

/// The folder revive.exe runs from.
pub fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contact_links_are_telegram() {
        assert!(FLUXER_COMMUNITY.starts_with("https://fluxer.gg/"));
        assert!(TELEGRAM_CHANNEL.starts_with("https://t.me/"));
        assert!(!build_text().is_empty());
    }

    #[test]
    fn settings_round_trip_through_toml() {
        let mut s = UserSettings {
            console: ConsoleChoice::SeriesS,
            stream_budget: BudgetChoice::Custom,
            stream_budget_mb: 2500,
            prompts: PromptsChoice::PlayStation,
            ..Default::default()
        };
        s.extra_env.insert("REVIVE_HDR".into(), "1".into());
        let text = toml::to_string_pretty(&s).unwrap();
        let back: UserSettings = toml::from_str(&text).unwrap();
        assert_eq!(back.console, ConsoleChoice::SeriesS);
        assert_eq!(back.stream_budget, BudgetChoice::Custom);
        assert_eq!(back.stream_budget_mb, 2500);
        assert_eq!(back.prompts, PromptsChoice::PlayStation);
        assert_eq!(back.extra_env.get("REVIVE_HDR").map(String::as_str), Some("1"));
        // Missing keys take defaults: the known-stable environment.
        let partial: UserSettings = toml::from_str("frame_rate = 30").unwrap();
        assert_eq!(partial.frame_rate, 30);
        assert!(partial.trainer);
        assert_eq!(partial.ds_triggers, Pick::On);
        assert_eq!(partial.prompts, PromptsChoice::Auto);
    }

    /// A launcher.toml of the VictoryX runtime's launcher: its paths and switches are not
    /// this runtime's, and its cache folder (the old store) is never taken over.
    #[test]
    fn an_old_launcher_toml_reads_with_its_old_keys_ignored() {
        let old = "cache_dir = 'D:\\\\Games\\\\VictoryX\\\\cache'\nfsr = 'quality'\n\
                   frame_generation = true\nskip_intro = false\nconsole = 'series-s'\naddon_amdnr = true\n";
        let s: UserSettings = toml::from_str(old).unwrap();
        assert_eq!(s.console, ConsoleChoice::SeriesS);
        assert!(s.game_cache_dir.is_none());
        assert_eq!(s.resolved_paths().cache_dir, default_cache_dir());
        assert!(!s.intro_video);
    }

    #[test]
    fn only_a_folder_without_files_counts_as_empty() {
        let d = std::env::temp_dir().join(format!("vx-holds-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("cache").join("x")).unwrap();
        std::fs::create_dir_all(d.join("data")).unwrap();
        assert!(!holds_files(&d));
        std::fs::write(d.join("data").join("a.sav"), b"1").unwrap();
        assert!(holds_files(&d));
        assert!(holds_files(&d.join("missing")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_runtimes_shaders_are_found_where_it_looks() {
        let d = std::env::temp_dir().join(format!("vx-shaders-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let pkg = d.join("pkg");
        std::fs::create_dir_all(&pkg).unwrap();
        let exe = pkg.join(RUNTIME_EXE);
        assert_eq!(runtime_shaders(&exe), None);
        std::fs::create_dir_all(pkg.join("shader-replace")).unwrap();
        assert_eq!(runtime_shaders(&exe), Some(pkg.join("shader-replace")));
        // A source tree's build: runtime\target\release\revive-runtime.exe; build.rs writes
        // runtime\target\shader-replace.
        let target = d.join("runtime").join("target");
        let dev = target.join("release").join(RUNTIME_EXE);
        std::fs::create_dir_all(target.join("release")).unwrap();
        assert_eq!(runtime_shaders(&dev), None);
        std::fs::create_dir_all(target.join("shader-replace")).unwrap();
        assert_eq!(runtime_shaders(&dev), Some(target.join("shader-replace")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn game_folders_sit_under_revive() {
        assert!(app_dir().ends_with(Path::new("ReVIve")));
        assert!(default_data_dir().ends_with(Path::new("ReVIve").join("data")));
        assert!(default_cache_dir().ends_with(Path::new("ReVIve").join("cache")));
    }

    #[test]
    fn load_from_upgrades_victoryx_extra_env_and_preserves_values() {
        let dir = std::env::temp_dir().join(format!("rv-loadfrom-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let toml_path = dir.join("launcher.toml");
        let raw = r#"
frame_rate = 120
extra_env_text = '''
VICTORYX_HDR=1
# VICTORYX_LOG=debug
$env:victoryx_panel = "0"
REVIVE_CUSTOM_PATH=D:\VictoryX_old\keep_me
'''

[extra_env]
VICTORYX_HDR = "1"
victoryx_panel = "0"
REVIVE_CUSTOM_PATH = 'D:\VictoryX_old\keep_me'
"#;
        std::fs::write(&toml_path, raw).unwrap();
        let s = UserSettings::load_from(&toml_path);
        assert_eq!(s.frame_rate, 120);
        assert_eq!(s.extra_env.get("REVIVE_HDR").map(String::as_str), Some("1"));
        assert_eq!(s.extra_env.get("REVIVE_panel").map(String::as_str), Some("0"));
        assert!(!s.extra_env.contains_key("VICTORYX_HDR"));
        assert_eq!(
            s.extra_env.get("REVIVE_CUSTOM_PATH").map(String::as_str),
            Some(r"D:\VictoryX_old\keep_me")
        );
        assert!(s.extra_env_text.contains("REVIVE_HDR=1"));
        assert!(s.extra_env_text.contains("# REVIVE_LOG=debug"));
        assert!(s.extra_env_text.contains("$env:REVIVE_panel = \"0\""));
        assert!(s.extra_env_text.contains(r"REVIVE_CUSTOM_PATH=D:\VictoryX_old\keep_me"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn migrate_legacy_in_moves_revive_cache_upgrades_toml_copies_saves_and_leaves_foreign_files_behind() {
        let local = std::env::temp_dir().join(format!("rv-migrate-legacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&local);
        let vx = local.join("VictoryX");
        let vx_game = vx.join("game");

        // Shared foreign VictoryX\game\cache MUST stay untouched; VictoryX\game\revive-cache MUST move.
        std::fs::create_dir_all(vx_game.join("cache").join("pipelines")).unwrap();
        std::fs::write(vx_game.join("cache").join("pipelines").join("foreign.bin"), b"foreign-pso").unwrap();
        std::fs::create_dir_all(vx_game.join("revive-cache").join("pipelines")).unwrap();
        std::fs::write(
            vx_game.join("revive-cache").join("pipelines").join("created-pipelines.bin"),
            b"revive-pso",
        )
        .unwrap();

        // Legacy VictoryX\launcher.toml pointing cache/data inside VictoryX, plus VICTORYX_* extra_env.
        let mut legacy_user = UserSettings {
            frame_rate: 120,
            console: ConsoleChoice::SeriesS,
            game_cache_dir: Some(vx_game.join("cache")),
            game_data_dir: Some(vx_game.join("data")),
            extra_env_text: "VICTORYX_HDR=1\n# VICTORYX_D3D12_DRED=1".into(),
            ..Default::default()
        };
        legacy_user.extra_env.insert("VICTORYX_HDR".into(), "1".into());
        std::fs::write(
            vx.join("launcher.toml"),
            toml::to_string_pretty(&legacy_user).unwrap(),
        )
        .unwrap();
        std::fs::write(vx.join("state.json"), r#"{"launches": 9}"#).unwrap();

        // Legacy VictoryX\game\data\7952987A with saves/, storage/, AND a poisoned settings.ini.
        let vx_title = crate::gamedata::title_dir(&vx_game.join("data"));
        std::fs::create_dir_all(vx_title.join("saves").join("slot1")).unwrap();
        std::fs::create_dir_all(vx_title.join("storage")).unwrap();
        std::fs::write(vx_title.join("saves").join("slot1").join("progress.sav"), b"save-bytes").unwrap();
        std::fs::write(vx_title.join("storage").join("profile.bin"), b"storage-bytes").unwrap();
        std::fs::write(vx_title.join("settings.ini"), b"[untested]\nwater_quality = ultra\n").unwrap();

        let outcome = migrate_legacy_in(&local);
        assert_eq!(
            outcome,
            LegacyMigration {
                moved_cache: true,
                migrated_settings: true,
                migrated_state: true,
                copied_saves: true,
            }
        );

        let rv = local.join("ReVIve");
        // 1. revive-cache moved to ReVIve\cache; VictoryX\game\cache left untouched!
        assert!(rv.join("cache").join("pipelines").join("created-pipelines.bin").is_file());
        assert!(!vx_game.join("revive-cache").exists());
        assert!(vx_game.join("cache").join("pipelines").join("foreign.bin").is_file());

        // 2. launcher.toml migrated, VICTORYX_* -> REVIVE_*, VictoryX path overrides reset to None!
        let migrated = UserSettings::load_from(&rv.join("launcher.toml"));
        assert_eq!(migrated.frame_rate, 120);
        assert_eq!(migrated.console, ConsoleChoice::SeriesS);
        assert_eq!(migrated.game_cache_dir, None);
        assert_eq!(migrated.game_data_dir, None);
        assert_eq!(migrated.extra_env.get("REVIVE_HDR").map(String::as_str), Some("1"));
        assert!(!migrated.extra_env.contains_key("VICTORYX_HDR"));
        assert!(migrated.extra_env_text.contains("REVIVE_HDR=1"));
        assert!(migrated.extra_env_text.contains("# REVIVE_D3D12_DRED=1"));
        assert_eq!(std::fs::read_to_string(rv.join("state.json")).unwrap(), r#"{"launches": 9}"#);

        // 3. saves/ and storage/ copied, foreign settings.ini left behind!
        let rv_title = crate::gamedata::title_dir(&rv.join("data"));
        assert_eq!(
            std::fs::read(rv_title.join("saves").join("slot1").join("progress.sav")).unwrap(),
            b"save-bytes"
        );
        assert_eq!(
            std::fs::read(rv_title.join("storage").join("profile.bin")).unwrap(),
            b"storage-bytes"
        );
        assert!(!rv_title.join("settings.ini").exists());
        // Original saves in VictoryX are untouched too.
        assert!(vx_title.join("saves").join("slot1").join("progress.sav").is_file());
        assert!(vx_title.join("settings.ini").is_file());

        // Idempotent second run does nothing.
        assert_eq!(migrate_legacy_in(&local), LegacyMigration::default());

        let _ = std::fs::remove_dir_all(&local);
    }

    #[test]
    fn runtime_check_wants_revive_or_victoryx() {
        assert!(is_vx_runtime_version("revive-runtime 1.2.0\n"));
        assert!(is_vx_runtime_version("ReVIve-Runtime 1.2.0"));
        assert!(is_vx_runtime_version("victoryx-runtime 1.1.6\n"));
        assert!(!is_vx_runtime_version("victory 0.1.0"));
        let me = std::env::current_exe().unwrap();
        assert!(matches!(
            check_runtime_exe(Some(&me), Some("victory 0.3.0")),
            Check::Bad(_)
        ));
        assert!(matches!(check_runtime_exe(None, None), Check::Bad(_)));
    }

    #[test]
    fn fidelityfx_folder_needs_the_loader() {
        let dir = std::env::temp_dir().join(format!("vx-ffx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(FSR_UPSCALER_DLL), b"x").unwrap();
        let c = check_fidelityfx(Some(&dir));
        assert!(matches!(c.check, Check::Bad(_)) && !c.loader && c.upscaler);
        std::fs::write(dir.join(FSR_LOADER_DLL), b"x").unwrap();
        let c = check_fidelityfx(Some(&dir));
        assert!(matches!(c.check, Check::Warn(_)) && c.loader && !c.framegen && !c.denoiser);
        std::fs::write(dir.join(FSR_FRAMEGEN_DLL), b"x").unwrap();
        std::fs::write(dir.join(FSR_DENOISER_DLL), b"x").unwrap();
        let c = check_fidelityfx(Some(&dir));
        assert!(matches!(c.check, Check::Ok(_)) && c.framegen && c.denoiser);
        // fidelityfx\ first, fsr\ when only that is there.
        let pkg = dir.join("pkg");
        std::fs::create_dir_all(pkg.join("fsr")).unwrap();
        assert_eq!(discover_fidelityfx(Some(&pkg)), Some(pkg.join("fsr")));
        std::fs::create_dir_all(pkg.join("fidelityfx")).unwrap();
        assert_eq!(discover_fidelityfx(Some(&pkg)), Some(pkg.join("fidelityfx")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn xess_folder_checks_upscaler_and_xefg() {
        let dir = std::env::temp_dir().join(format!("vx-xess-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let c = check_xess(Some(&dir));
        assert!(matches!(c.check, Check::Bad(_)) && !c.upscaler && !c.framegen);
        std::fs::write(dir.join(XESS_DLL), b"x").unwrap();
        let c = check_xess(Some(&dir));
        assert!(matches!(c.check, Check::Ok(_)) && c.upscaler && !c.framegen);
        std::fs::write(dir.join(XESS_FG_DLL), b"x").unwrap();
        std::fs::write(dir.join(XELL_DLL), b"x").unwrap();
        let c = check_xess(Some(&dir));
        assert!(matches!(c.check, Check::Ok(_)) && c.upscaler && c.framegen);
        let pkg = dir.join("pkg");
        std::fs::create_dir_all(pkg.join("xess")).unwrap();
        assert_eq!(discover_xess(Some(&pkg)), Some(pkg.join("xess")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
