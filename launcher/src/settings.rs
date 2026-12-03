//! What the user chose, persisted in `%LOCALAPPDATA%\VictoryX\launcher.toml`,
//! and where things are found when the user has not chosen.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const GAME_EXE: &str = "game_scarlett_master.exe";
pub const FSR_UPSCALER_DLL: &str = "amd_fidelityfx_upscaler_dx12.dll";
pub const FSR_FRAMEGEN_DLL: &str = "amd_fidelityfx_framegeneration_dx12.dll";
pub const FSR_DENOISER_DLL: &str = "amd_fidelityfx_denoiser_dx12.dll";
/// NVIDIA Streamline's loader (the SDK's `bind`), for DLSS on NVIDIA cards.
pub const STREAMLINE_DLL: &str = "sl.interposer.dll";

/// NVIDIA's Streamline releases, where each NVIDIA user downloads the SDK
/// (and accepts NVIDIA's licence) themselves. The packages carry nothing of
/// NVIDIA's: DLSS's own DLLs are under the DLSS SDK licence, which does not
/// let them go out inside a GPL package.
pub const STREAMLINE_RELEASES_URL: &str = "https://github.com/NVIDIA-RTX/Streamline/releases";

/// Opens `url` in the default browser (Explorer hands it on).
pub fn open_in_browser(url: &str) -> std::io::Result<()> {
    std::process::Command::new("explorer.exe").arg(url).spawn().map(|_| ())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Tri {
    /// The profile decides from the hardware.
    #[default]
    Auto,
    On,
    Off,
}

impl Tri {
    pub fn resolve(self, auto: bool) -> bool {
        match self {
            Tri::Auto => auto,
            Tri::On => true,
            Tri::Off => false,
        }
    }
    pub const ALL: [Tri; 3] = [Tri::Auto, Tri::On, Tri::Off];
    pub fn label(self) -> &'static str {
        match self {
            Tri::Auto => "auto",
            Tri::On => "on",
            Tri::Off => "off",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConsoleChoice {
    #[default]
    Auto,
    SeriesX,
    SeriesS,
}

impl ConsoleChoice {
    pub const ALL: [ConsoleChoice; 3] = [Self::Auto, Self::SeriesX, Self::SeriesS];
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::SeriesX => "series-x",
            Self::SeriesS => "Series S (low-end)",
        }
    }
    /// What the choice does, for the selector's hover text.
    pub fn hint(self) -> &'static str {
        match self {
            Self::Auto => {
                "Series S on a low-end PC (a card under 11 GB or an older generation, or under 24 GB of RAM), else Series X."
            }
            Self::SeriesX => "The title's Series X settings: 4K output, its full textures, 13.5 GB of title memory.",
            Self::SeriesS => {
                "The title's Series S settings: its smaller output rendered at 2/3, Series S textures, 7.6 GB of title memory. \
                 A softer picture, less work for the card and the RAM. FSR and frame generation work with it."
            }
        }
    }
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FsrChoice {
    #[default]
    Auto,
    Off,
    Quality,
    Balanced,
    Performance,
    /// The title's 1440p at 1440p: FSR as anti-aliasing only, no upscale
    /// (`VICTORY_FSR=native`, `VICTORY_FSR_OUTPUT=2560x1440`).
    #[serde(rename = "native-1440p")]
    Native1440,
}

impl FsrChoice {
    pub const ALL: [FsrChoice; 6] =
        [Self::Auto, Self::Off, Self::Quality, Self::Balanced, Self::Performance, Self::Native1440];
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Off => "off",
            Self::Quality => "quality",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
            Self::Native1440 => "native 1440p",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PlacementChoice {
    /// The launcher decides: `vcache` on a part with one V-Cache CCD, else not set.
    #[default]
    Auto,
    /// `VICTORY_CPU_PLACEMENT=auto`: the runtime decides.
    Runtime,
    Vcache,
    Off,
}

impl PlacementChoice {
    pub const ALL: [PlacementChoice; 4] = [Self::Auto, Self::Runtime, Self::Vcache, Self::Off];
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "launcher decides",
            Self::Runtime => "runtime auto",
            Self::Vcache => "vcache",
            Self::Off => "off",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct UserSettings {
    // Paths (None: discovered).
    pub game_exe: Option<PathBuf>,
    pub runtime_exe: Option<PathBuf>,
    pub fidelityfx_dir: Option<PathBuf>,
    /// None: VictoryX's own store, [`default_cache_dir`].
    pub cache_dir: Option<PathBuf>,

    pub console: ConsoleChoice,
    pub fsr: FsrChoice,
    /// `VICTORY_FSR_FG=1`: FSR frame generation (needs FSR upscaling).
    pub frame_generation: bool,
    /// `VICTORY_FRAME_INTERVAL_MS=16.667`: let the title above 30 fps.
    pub frame_interval_60: bool,
    /// `VICTORY_SKIP_INTRO=1`: the startup videos hurried to their end.
    pub skip_intro: bool,
    /// `VICTORY_WATER_LIGHT=0` on an NVIDIA card: the water's tiled light
    /// left out (no dark tiles, a few fps more, darker water).
    pub nvidia_water_light_off: bool,
    /// `VICTORY_LOOPS_WAVE=1` on an NVIDIA card: loops of wave64 programs
    /// taken by each 32-lane wave together (experimental).
    pub nvidia_loops_wave: bool,
    /// `VICTORY_DLSS=1` on an NVIDIA card: DLSS does FSR's upscalings
    /// (needs FSR on and the Streamline folder).
    pub nvidia_dlss: bool,
    /// `VICTORY_FRAMEGEN=1` on an NVIDIA card: DLSS Frame Generation in
    /// place of FSR's (RTX 40 or later; needs FSR on and the Streamline folder).
    pub nvidia_dlss_framegen: bool,
    /// `VICTORY_STREAMLINE_DIR`: the Streamline SDK's `bind` folder
    /// (none: the environment's, if set).
    pub streamline_dir: Option<PathBuf>,
    pub smart_lighting: bool,
    /// `VICTORY_BVH_BUILDER=1` (experimental).
    pub ray_tracing: bool,
    /// `VICTORY_FSR_RR=1`: FSR Ray Regeneration, AMD's ray denoiser on the
    /// traced indirect light (needs ray tracing and FSR upscaling).
    pub ray_regeneration: bool,
    /// `VICTORY_PANEL=1` (F3 toggles in game).
    pub overlay: bool,
    pub kbm_gta: bool,
    pub mouse_sens: f32,
    pub mouse_invert_y: bool,
    /// play.ps1 -Safe.
    pub safe_mode: bool,
    pub low_memory: Tri,
    pub mem_budget: Tri,
    pub cpu_placement: PlacementChoice,
    /// `VICTORY_PREBUILT_ONLY=1`: nothing translated or compiled while the game runs.
    pub prebuilt_only: bool,
    /// `VICTORY_PIPELINE_BOOK=1`: runs write down the pipelines the title creates, for the next pre-build.
    pub pipeline_book: bool,
    /// The README's renderer patches (`VICTORY_PORT_*`, experimental).
    pub renderer_patches: bool,
    /// `VICTORY_D3D12_ADAPTER` override (index or name part); None: the detected discrete card.
    pub adapter_override: Option<String>,
    /// `VICTORY_LOG` (None: the runtime's default, info in release builds).
    pub log_level: Option<String>,
    /// Start the native pre-build by itself when the runtime or the driver changed.
    pub auto_prebuild: bool,
    /// Extra variables, like play.ps1's -More; win over everything else.
    pub extra_env: BTreeMap<String, String>,
    /// The launcher's editor text for [`Self::extra_env`], kept so that lines switched off
    /// with `#` survive a restart. Presentation only: the plan reads `extra_env`.
    pub extra_env_text: String,
    /// External add-on AMD-NR (OptiScaler fork, injected; experimental). Off by default.
    pub addon_amdnr: bool,
    /// The folder the user extracted AMD-NR into.
    pub addon_amdnr_dir: Option<PathBuf>,
    /// The name `OptiScaler.dll` is loaded under (`dxgi.dll` by default).
    pub addon_proxy: String,
    /// The first-run walkthrough was gone through or closed.
    pub walkthrough_seen: bool,
}

impl Default for UserSettings {
    fn default() -> Self {
        Self {
            game_exe: None,
            runtime_exe: None,
            fidelityfx_dir: None,
            cache_dir: None,
            console: ConsoleChoice::Auto,
            fsr: FsrChoice::Auto,
            // On by default (the owner asked for FSR with frame generation);
            // it needs FSR upscaling and the AMD frame-generation DLL.
            frame_generation: true,
            frame_interval_60: false,
            skip_intro: false,
            nvidia_water_light_off: false,
            nvidia_loops_wave: false,
            nvidia_dlss: false,
            nvidia_dlss_framegen: false,
            streamline_dir: None,
            smart_lighting: true,
            ray_tracing: false,
            // Off until it has been seen in the game.
            ray_regeneration: false,
            overlay: true,
            kbm_gta: false,
            mouse_sens: 1.0,
            mouse_invert_y: false,
            safe_mode: false,
            low_memory: Tri::Auto,
            mem_budget: Tri::Auto,
            cpu_placement: PlacementChoice::Auto,
            prebuilt_only: true,
            pipeline_book: true,
            renderer_patches: false,
            adapter_override: None,
            log_level: None,
            auto_prebuild: true,
            extra_env: BTreeMap::new(),
            extra_env_text: String::new(),
            addon_amdnr: false,
            addon_amdnr_dir: None,
            addon_proxy: crate::addon::PROXY_NAMES[0].to_owned(),
            walkthrough_seen: false,
        }
    }
}

/// `%LOCALAPPDATA%\VictoryX`.
pub fn app_dir() -> PathBuf {
    local_appdata().join("VictoryX")
}

/// VictoryX's store of translated shaders and pipelines:
/// `%LOCALAPPDATA%\VictoryX\cache`, beside its settings and logs. The one
/// of launchers before it (`%LOCALAPPDATA%\victory\cache-victoryx`, in the
/// folder of the original runtime) while it is still there and was not
/// moved ([`move_old_cache`]).
pub fn default_cache_dir() -> PathBuf {
    let new = app_dir().join("cache");
    let old = old_cache_dir();
    if !new.exists() && old.is_dir() { old } else { new }
}

fn old_cache_dir() -> PathBuf {
    local_appdata().join("victory").join("cache-victoryx")
}

/// Moves the store of launchers before this one to [`default_cache_dir`]'s
/// new place, once (a rename on the same drive: nothing is copied). `Some`:
/// moved, from and to. Nothing when the new place exists or the old one
/// does not; an error leaves the old one in use.
pub fn move_old_cache() -> std::io::Result<Option<(PathBuf, PathBuf)>> {
    move_cache(&old_cache_dir(), &app_dir().join("cache"))
}

fn move_cache(old: &Path, new: &Path) -> std::io::Result<Option<(PathBuf, PathBuf)>> {
    if new.exists() || !old.is_dir() {
        return Ok(None);
    }
    if let Some(parent) = new.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::rename(old, new)?;
    Ok(Some((old.to_path_buf(), new.to_path_buf())))
}

/// The build in the header and the Contact page: the package's version and
/// commit (`scripts/package.ps1` sets them), else a developer's build.
pub fn build_text() -> String {
    match (option_env!("VICTORYX_VERSION"), option_env!("VICTORYX_COMMIT")) {
        (Some(v), Some(c)) if !c.is_empty() => format!("v{v} · build {c}"),
        (None, Some(c)) if !c.is_empty() => format!("build {c}"),
        _ => "developer build".into(),
    }
}

/// The Telegram channel of VictoryX's updates.
pub const TELEGRAM_CHANNEL: &str = "https://t.me/victoryx_updates";

pub fn local_appdata() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

pub fn settings_path() -> PathBuf {
    app_dir().join("launcher.toml")
}

impl UserSettings {
    pub fn load() -> Self {
        Self::load_from(&settings_path())
    }

    pub fn load_from(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|t| toml::from_str(&t).ok())
            .unwrap_or_default()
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
        ResolvedPaths {
            game_exe: self
                .game_exe
                .clone()
                .filter(|p| !p.as_os_str().is_empty())
                .or_else(discover_game_exe),
            runtime_exe: self
                .runtime_exe
                .clone()
                .filter(|p| !p.as_os_str().is_empty())
                .or_else(|| discover_runtimes().into_iter().next()),
            fidelityfx_dir: self
                .fidelityfx_dir
                .clone()
                .filter(|p| !p.as_os_str().is_empty())
                .or_else(discover_fidelityfx),
            // VictoryX keeps its own store (its translator differs from the
            // forks'), unless the user or the environment names another.
            cache_dir: self
                .cache_dir
                .clone()
                .filter(|p| !p.as_os_str().is_empty())
                .or_else(|| std::env::var_os("VICTORY_CACHE_DIR").map(PathBuf::from))
                .or_else(|| Some(default_cache_dir())),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResolvedPaths {
    pub game_exe: Option<PathBuf>,
    pub runtime_exe: Option<PathBuf>,
    pub fidelityfx_dir: Option<PathBuf>,
    pub cache_dir: Option<PathBuf>,
}

impl ResolvedPaths {
    pub fn game_dir(&self) -> Option<PathBuf> {
        self.game_exe.as_ref().and_then(|e| e.parent().map(Path::to_path_buf))
    }

    /// The cache folder the runtime will use.
    pub fn effective_cache_dir(&self) -> PathBuf {
        self.cache_dir.clone().unwrap_or_else(default_cache_dir)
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

pub fn check_runtime_exe(p: Option<&Path>) -> Check {
    match p {
        None => {
            Check::Bad("no victory.exe found: build the runtime (cargo build --release -p victory) or pick one".into())
        }
        Some(p) if !p.is_file() => Check::Bad(format!("{} does not exist", p.display())),
        Some(p) if p.file_name().is_some_and(|n| !n.eq_ignore_ascii_case("victory.exe")) => {
            Check::Warn("not named victory.exe".into())
        }
        Some(_) => Check::Ok("found".into()),
    }
}

/// The FidelityFX folder: the upscaler DLL is needed for FSR, the frame-generation DLL for FG.
pub fn check_fidelityfx(p: Option<&Path>) -> (Check, bool, bool) {
    let Some(p) = p else {
        return (Check::Warn("not set: FSR off".into()), false, false);
    };
    if !p.is_dir() {
        return (Check::Bad(format!("{} is not a folder", p.display())), false, false);
    }
    let up = p.join(FSR_UPSCALER_DLL).is_file();
    let fg = p.join(FSR_FRAMEGEN_DLL).is_file();
    let check = match (up, fg) {
        (true, true) => Check::Ok("upscaler + frame generation DLLs found".into()),
        (true, false) => Check::Warn(format!("upscaler found, no {FSR_FRAMEGEN_DLL}: frame generation off")),
        (false, _) => Check::Bad(format!("no {FSR_UPSCALER_DLL} here")),
    };
    (check, up, fg)
}

impl UserSettings {
    /// The Streamline folder: the user's, else `VICTORY_STREAMLINE_DIR` from
    /// the launcher's environment.
    pub fn streamline_folder(&self) -> Option<PathBuf> {
        self.streamline_dir
            .clone()
            .filter(|p| !p.as_os_str().is_empty())
            .or_else(|| std::env::var_os("VICTORY_STREAMLINE_DIR").filter(|v| !v.is_empty()).map(PathBuf::from))
    }
}

/// The Streamline folder's check, and whether its loader is there.
pub fn check_streamline(p: Option<&Path>) -> (Check, bool) {
    let Some(p) = p else {
        return (Check::Warn("not set: DLSS off".into()), false);
    };
    if !p.is_dir() {
        return (Check::Bad(format!("{} is not a folder", p.display())), false);
    }
    if p.join(STREAMLINE_DLL).is_file() {
        (Check::Ok(format!("{STREAMLINE_DLL} found")), true)
    } else {
        (Check::Bad(format!("no {STREAMLINE_DLL} here (the Streamline SDK's bin\x64)")), false)
    }
}

pub fn check_cache_dir(p: &Path) -> Check {
    if p.is_dir() {
        Check::Ok("exists".into())
    } else if std::fs::create_dir_all(p).is_ok() {
        // A fresh PC has no %LOCALAPPDATA%\victory yet: make it here.
        Check::Ok("created".into())
    } else {
        Check::Bad("cannot be created (no such drive, or no permission)".into())
    }
}

// ---------------------------------------------------------------------------
// Discovery.

/// Known places, most preferred first: this repository's own runtime
/// (found by walking up from the launcher's exe and the working directory),
/// then the owner's known builds, release before diag.
pub fn runtime_candidates() -> Vec<PathBuf> {
    // A portable package: victory.exe beside victoryx.exe comes first.
    let beside = exe_dir().map(|d| d.join("victory.exe"));
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut walk = |start: Option<PathBuf>| {
        let mut at = start;
        while let Some(dir) = at {
            roots.push(dir.join("runtime"));
            at = dir.parent().map(Path::to_path_buf);
        }
    };
    walk(
        std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(Path::to_path_buf)),
    );
    walk(std::env::current_dir().ok());
    let mut out: Vec<PathBuf> = beside.into_iter().collect();
    for root in roots {
        for build in ["release", "diag"] {
            let p = root.join("target").join(build).join("victory.exe");
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

pub fn discover_runtimes() -> Vec<PathBuf> {
    runtime_candidates().into_iter().filter(|p| p.is_file()).collect()
}

pub fn discover_game_exe() -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(d) = std::env::var_os("VICTORY_GAME_DIR") {
        dirs.push(PathBuf::from(d));
    }
    dirs.into_iter().map(|d| d.join(GAME_EXE)).find(|p| p.is_file())
}

pub fn discover_fidelityfx() -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(d) = std::env::var_os("VICTORY_FIDELITYFX_DIR") {
        dirs.push(PathBuf::from(d));
    }
    // A portable package: AMD's DLLs dropped into `fidelityfx\` beside victoryx.exe.
    if let Some(d) = exe_dir() {
        dirs.push(d.join("fidelityfx"));
    }
    dirs.into_iter().find(|d| d.join(FSR_UPSCALER_DLL).is_file())
}

/// The folder victoryx.exe runs from.
fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf))
}

/// Where `victory.exe` looks for `victory.toml`: the root of its source tree
/// (`<root>\target\<build>\victory.exe`), as play.ps1 runs it from there.
pub fn runtime_workdir(runtime_exe: &Path) -> PathBuf {
    let parent = runtime_exe.parent().unwrap_or(Path::new("."));
    match (parent.parent(), parent.parent().and_then(Path::parent)) {
        (Some(target), Some(root)) if target.file_name().is_some_and(|n| n.eq_ignore_ascii_case("target")) => {
            root.to_path_buf()
        }
        _ => parent.to_path_buf(),
    }
}

/// `target\diag\` builds carry DRED (play.ps1 requests it for diag).
pub fn is_diag_build(runtime_exe: &Path) -> bool {
    runtime_exe
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|n| n.eq_ignore_ascii_case("diag"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_store_moves_once_and_a_new_one_stays() {
        let root = std::env::temp_dir().join(format!("vx-cache-move-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let old = root.join("victory").join("cache-victoryx");
        let new = root.join("VictoryX").join("cache");
        std::fs::create_dir_all(old.join("shaders")).unwrap();
        std::fs::write(old.join("shaders").join("a.bin"), b"x").unwrap();
        assert_eq!(move_cache(&old, &new).unwrap(), Some((old.clone(), new.clone())));
        assert!(new.join("shaders").join("a.bin").is_file());
        assert!(!old.exists());
        // Again: nothing to move.
        assert_eq!(move_cache(&old, &new).unwrap(), None);
        // Both there: the new one is kept as it is.
        std::fs::create_dir_all(&old).unwrap();
        assert_eq!(move_cache(&old, &new).unwrap(), None);
        assert!(old.exists() && new.join("shaders").join("a.bin").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn contact_links_are_telegram() {
        assert!(TELEGRAM_CHANNEL.starts_with("https://t.me/"));
        assert!(!build_text().is_empty());
    }

    #[test]
    fn settings_round_trip_through_toml() {
        let mut s = UserSettings {
            fsr: FsrChoice::Balanced,
            kbm_gta: true,
            mouse_sens: 1.5,
            ..Default::default()
        };
        s.extra_env.insert("VICTORY_PANEL".into(), "0".into());
        let text = toml::to_string_pretty(&s).unwrap();
        let back: UserSettings = toml::from_str(&text).unwrap();
        assert_eq!(back.fsr, FsrChoice::Balanced);
        assert!(back.kbm_gta);
        assert_eq!(back.extra_env.get("VICTORY_PANEL").map(String::as_str), Some("0"));
        // Missing keys take defaults.
        let partial: UserSettings = toml::from_str("overlay = false").unwrap();
        assert!(!partial.overlay);
        assert!(partial.smart_lighting);
        assert!(partial.prebuilt_only);
    }

    #[test]
    fn workdir_is_the_source_root() {
        assert_eq!(
            runtime_workdir(Path::new(r"E:\x\cool_fox\target\release\victory.exe")),
            PathBuf::from(r"E:\x\cool_fox")
        );
        assert_eq!(
            runtime_workdir(Path::new(r"E:\bin\victory.exe")),
            PathBuf::from(r"E:\bin")
        );
        assert!(is_diag_build(Path::new(r"E:\r\target\diag\victory.exe")));
        assert!(!is_diag_build(Path::new(r"E:\r\target\release\victory.exe")));
    }
}
