//! The profile engine: hardware + user settings -> the environment and the
//! command line a run of the ReVIve runtime gets.
//!
//! The known-stable start is what the reference launcher (`bin\launch.ps1`) does:
//! every inherited `VICTORYX_*` cleared, then `VICTORYX_CACHE_DIR`, `VICTORYX_DATA_DIR`,
//! `VICTORYX_FRAME_RATE`, `VICTORYX_DLSS_PATH`, `VICTORYX_FSR_PATH`, `VICTORYX_DS_TRIGGERS=1`,
//! `VICTORYX_PROMPTS=auto` and `VICTORYX_TRAINER=1`, and
//! `run <game> --execute [--console series-s] [--stream-budget N] -- -skipToIIS`
//! from the package's folder. The defaults here give exactly that.
//!
//! Everything here is pure. [`decide`] makes the choices that depend on the
//! hardware and on the game menu's start options (console, stream budget);
//! then the [`SWITCHES`] table is walked: one row per runtime variable, each
//! with the condition and value it is set under. To add one, add a row: a test
//! fails if its name is not in the runtime's sources.

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::hw::{GIB, HardwareInfo, is_strix_halo, sizing_memory, uma_in_scope};
use crate::settings::{
    BudgetChoice, ConsoleChoice, Pick, ResolvedPaths, UserSettings, check_dlss, check_fidelityfx, check_xess,
};

/// The runtime's variables: every inherited one is cleared before a run.
pub const PREFIX: &str = "VICTORYX_";

/// A card with less dedicated memory than this gets Series S on `auto`: a card
/// sold as 12 GB reports 11.9 GB (DXGI), 8 GB 7.98.
pub const SERIES_X_VRAM_BYTES: u64 = 11 * GIB;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Console {
    SeriesX,
    SeriesS,
}

impl Console {
    pub fn arg(self) -> &'static str {
        match self {
            Self::SeriesX => "series-x",
            Self::SeriesS => "series-s",
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::SeriesX => "Series X",
            Self::SeriesS => "Series S",
        }
    }
    /// The title's own budget for streamed memory as this console, in MB
    /// (the runtime's options.ini): `--stream-budget` only lowers it.
    pub fn own_stream_budget(self) -> u32 {
        match self {
            Self::SeriesX => 6236,
            Self::SeriesS => 3977,
        }
    }
}

/// The stream budget for a card of `vram` bytes, where it is below the
/// console's own: the runtime's guide by memory (16 GB: none; 12 GB as Series X:
/// 3000; 10 GB: 2500; 8 GB: 2000, its FAQ's answer to 8 GB cards running out
/// while driving; 6 GB: 1500).
pub fn stream_budget_for(vram: u64, console: Console) -> Option<u32> {
    let mb = match console {
        Console::SeriesX if vram >= 15 * GIB => return None,
        Console::SeriesX if vram >= SERIES_X_VRAM_BYTES => 3000,
        Console::SeriesS if vram >= SERIES_X_VRAM_BYTES => return None,
        _ if vram >= 9 * GIB => 2500,
        _ if vram >= 7 * GIB => 2000,
        _ => 1500,
    };
    (mb < console.own_stream_budget()).then_some(mb)
}

/// Facts about the paths the plan is for (gathered from the file system once, then pure).
#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub paths: ResolvedPaths,
    pub fsr_loader: bool,
    pub fsr_upscaler: bool,
    pub fsr_framegen: bool,
    pub dlss: bool,
    pub xess: bool,
    pub xess_fg: bool,
    /// The game menu's start options (`menu_style.ini`).
    pub start: BTreeMap<String, String>,
}

impl Facts {
    pub fn gather(user: &UserSettings) -> Self {
        let paths = user.resolved_paths();
        let fsr = check_fidelityfx(paths.fidelityfx_dir.as_deref());
        let xess = check_xess(paths.xess_dir.as_deref());
        Facts {
            fsr_loader: fsr.loader,
            fsr_upscaler: fsr.upscaler,
            fsr_framegen: fsr.framegen,
            dlss: check_dlss(paths.dlss_dir.as_deref()).1,
            xess: xess.upscaler,
            xess_fg: xess.framegen,
            start: crate::gamedata::start_options(&paths.data_dir),
            paths,
        }
    }
}

/// The choices that depend on the hardware and on the game menu.
#[derive(Clone, Debug)]
pub struct Decisions {
    pub console: Console,
    /// `--console`, when the launcher fixes it (else the game menu's choice, or the runtime's Series X).
    pub console_arg: Option<&'static str>,
    /// `--stream-budget`, in MB.
    pub stream_budget: Option<u32>,
    pub notes: Vec<String>,
    pub warnings: Vec<String>,
}

fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / GIB as f64)
}

pub fn decide(hw: &HardwareInfo, user: &UserSettings, facts: &Facts) -> Decisions {
    let mut notes = Vec::new();
    let mut warnings = Vec::new();
    let gpu = hw.gpu();
    match gpu {
        Some(g) => notes.push(format!(
            "GPU: {} ({}, {} of VRAM{})",
            g.name,
            g.family.label(),
            gb(g.dedicated_vram),
            if g.uma { ", unified memory (APU)" } else { "" }
        )),
        None => warnings.push("No hardware GPU detected: the runtime takes Windows' default adapter.".into()),
    }
    // On an AMD APU in scope the memory is the usable unified memory, not the BIOS carveout.
    let uma = gpu.filter(|g| uma_in_scope(g));
    let vram = gpu.map_or(0, sizing_memory);
    let small_card = gpu.is_some()
        && (vram < SERIES_X_VRAM_BYTES || uma.is_some_and(|g| !is_strix_halo(g.vendor_id, g.device_id, &g.name)));

    // Console: the launcher's choice, else the game menu's, else by the card.
    let by_card = if small_card { Console::SeriesS } else { Console::SeriesX };
    let menu_console = match facts.start.get("console").map(String::as_str) {
        Some("series-s") => Some(Console::SeriesS),
        Some("series-x") => Some(Console::SeriesX),
        _ => None,
    };
    let (console, console_arg) = match user.console {
        ConsoleChoice::Auto => match menu_console {
            Some(c) => {
                notes.push(format!(
                    "Console: {} (chosen in the game menu, F10, for the next start)",
                    c.name()
                ));
                (c, None)
            }
            None => {
                notes.push(match uma {
                    Some(g) => format!(
                        "Console: {} (auto: unified memory, {} usable of {} carveout)",
                        by_card.name(),
                        gb(vram),
                        gb(g.dedicated_vram)
                    ),
                    None => format!(
                        "Console: {} (auto: {} of VRAM, {})",
                        by_card.name(),
                        gb(vram),
                        if small_card { "under 12 GB" } else { "12 GB or more" }
                    ),
                });
                // Series X is the runtime's own default: only Series S is passed, as the reference launcher does.
                (by_card, (by_card == Console::SeriesS).then_some(by_card.arg()))
            }
        },
        ConsoleChoice::SeriesX => {
            if small_card {
                warnings.push(format!(
                    "Series X on a card of {}: expect the card's memory to run out; Series S or a stream budget \
                     (auto sets one) helps.",
                    gb(vram)
                ));
            }
            (Console::SeriesX, Some(Console::SeriesX.arg()))
        }
        ConsoleChoice::SeriesS => (Console::SeriesS, Some(Console::SeriesS.arg())),
    };
    if user.console != ConsoleChoice::Auto {
        notes.push(format!(
            "Console: {} (your choice, --console {})",
            console.name(),
            console.arg()
        ));
    }

    // Stream budget: the launcher's number, else the game menu's start option, else by the card.
    let menu_budget = facts
        .start
        .get("stream_budget")
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|&mb| mb > 0);
    let stream_budget = match user.stream_budget {
        BudgetChoice::Custom => {
            let mb = user.stream_budget_mb;
            if mb >= console.own_stream_budget() {
                notes.push(format!(
                    "Stream budget: {mb} MB is not below {}'s own {} MB: it changes nothing",
                    console.name(),
                    console.own_stream_budget()
                ));
            } else {
                notes.push(format!("Stream budget: {mb} MB (yours)"));
            }
            (mb > 0).then_some(mb)
        }
        BudgetChoice::Auto => match menu_budget {
            Some(mb) => {
                notes.push(format!(
                    "Stream budget: {mb} MB, the game menu's start option (menu_style.ini)"
                ));
                None
            }
            None => {
                let b = gpu.and_then(|_| stream_budget_for(vram, console));
                notes.push(match b {
                    Some(mb) => format!(
                        "Stream budget: {mb} MB for a card of {} ({}'s own is {} MB): the title drops texture \
                         detail to fit",
                        gb(vram),
                        console.name(),
                        console.own_stream_budget()
                    ),
                    None => format!(
                        "Stream budget: {}'s own ({} MB)",
                        console.name(),
                        console.own_stream_budget()
                    ),
                });
                b
            }
        },
    };

    // Upscalers: the runtime offers DLSS and FSR in its game menu (F10) when their DLLs are there.
    match &facts.paths.fidelityfx_dir {
        None => {
            notes.push("FSR: no fidelityfx\\ folder beside revive-runtime.exe, so the game menu offers no FSR".into())
        }
        Some(d) if !facts.fsr_loader => warnings.push(format!(
            "FSR: {} has no {}: FSR does not load.",
            d.display(),
            crate::settings::FSR_LOADER_DLL
        )),
        Some(d) if !facts.fsr_upscaler => warnings.push(format!(
            "FSR: {} has no {}: no FSR upscaling.",
            d.display(),
            crate::settings::FSR_UPSCALER_DLL
        )),
        Some(_) => notes.push(format!(
            "FSR: {}{}",
            gpu.map_or("FSR", |g| g.family.fsr_label()),
            if facts.fsr_framegen {
                ", with frame generation"
            } else {
                ""
            }
        )),
    }
    if let Some(d) = &facts.paths.xess_dir {
        if facts.xess && facts.xess_fg {
            notes.push("XeSS: libxess.dll found, with XeFG frame generation".into());
        } else if facts.xess {
            notes.push("XeSS: libxess.dll found (XeSS upscaling available)".into());
        } else {
            warnings.push(format!(
                "XeSS: {} has no {}: XeSS does not load.",
                d.display(),
                crate::settings::XESS_DLL
            ));
        }
    }
    if gpu.is_some_and(|g| g.vendor_id == crate::hw::VENDOR_NVIDIA) {
        if !facts.dlss {
            notes
                .push("DLSS: no dlss\\ folder with nvngx_dlss.dll beside revive-runtime.exe; FSR stays offered".into());
        }
        notes.push(
            "NVIDIA: a 0x887A0005 crash (device removed) wants the driver's shader heap raised: run \
             revive-runtime.exe nv-profile --mb 2048 (1024 on a card under 12 GB) as Administrator"
                .into(),
        );
    }
    if hw.memory.available_bytes > 0 && hw.memory.available_bytes < 8 * GIB {
        warnings.push(format!(
            "Only {} of RAM is free now: close other programs before a run.",
            gb(hw.memory.available_bytes)
        ));
    }

    Decisions {
        console,
        console_arg,
        stream_budget,
        notes,
        warnings,
    }
}

/// What a row of the table sees.
pub struct Ctx<'a> {
    pub user: &'a UserSettings,
    pub facts: &'a Facts,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    Paths,
    Display,
    Input,
    Overlay,
    Mods,
    Diagnostics,
}

impl Group {
    pub fn label(self) -> &'static str {
        match self {
            Self::Paths => "paths",
            Self::Display => "display",
            Self::Input => "input",
            Self::Overlay => "overlay",
            Self::Mods => "mods",
            Self::Diagnostics => "diag",
        }
    }
}

/// One runtime variable: when it is set and to what.
pub struct Switch {
    pub name: &'static str,
    pub group: Group,
    pub why: &'static str,
    pub value: fn(&Ctx) -> Option<String>,
}

fn when(c: bool, v: &str) -> Option<String> {
    c.then(|| v.to_owned())
}

fn path(p: Option<&std::path::Path>) -> Option<String> {
    p.map(|p| p.display().to_string())
}

/// `1` / `0`, or nothing for the game menu.
fn pick(p: Pick) -> Option<String> {
    match p {
        Pick::Game => None,
        Pick::On => Some("1".into()),
        Pick::Off => Some("0".into()),
    }
}

macro_rules! row {
    ($name:literal, $group:ident, $why:literal, $f:expr) => {
        Switch {
            name: $name,
            group: Group::$group,
            why: $why,
            value: $f,
        }
    };
}

/// The table, in the reference launch.ps1 order. Order is the order of the preview.
pub static SWITCHES: &[Switch] = &[
    row!(
        "VICTORYX_CACHE_DIR",
        Paths,
        "the runtime's shaders and pipelines (ReVIve's own folder)",
        |c| path(Some(&c.facts.paths.cache_dir))
    ),
    row!(
        "VICTORYX_DATA_DIR",
        Paths,
        "the game's saves, settings and storage",
        |c| { path(Some(&c.facts.paths.data_dir)) }
    ),
    row!(
        "VICTORYX_FRAME_RATE",
        Display,
        "the frame-rate cap (wins over the game menu's)",
        |c| (c.user.frame_rate > 0).then(|| c.user.frame_rate.to_string())
    ),
    row!(
        "VICTORYX_DLSS_PATH",
        Paths,
        "NVIDIA DLSS's DLLs (dlss\\ beside revive-runtime.exe)",
        |c| path(c.facts.paths.dlss_dir.as_deref())
    ),
    row!(
        "VICTORYX_FSR_PATH",
        Paths,
        "AMD FidelityFX's DLLs (fidelityfx\\ beside revive-runtime.exe)",
        |c| path(c.facts.paths.fidelityfx_dir.as_deref())
    ),
    row!(
        "VICTORYX_XESS_PATH",
        Paths,
        "Intel XeSS's DLLs (xess\\ beside revive-runtime.exe)",
        |c| path(c.facts.paths.xess_dir.as_deref())
    ),
    row!("VICTORYX_DS_TRIGGERS", Input, "DualSense adaptive triggers", |c| pick(
        c.user.ds_triggers
    )),
    row!("VICTORYX_PROMPTS", Input, "the button pictures the game shows", |c| c
        .user
        .prompts
        .value()
        .map(str::to_owned)),
    row!("VICTORYX_TRAINER", Mods, "mod menus' shared controller page", |c| when(
        c.user.trainer,
        "1"
    )),
    row!(
        "VICTORYX_PERF_OVERLAY",
        Overlay,
        "the performance panel at the start (F9 in game)",
        |c| pick(c.user.perf_overlay)
    ),
    row!("VICTORYX_DISPLAY_MODE", Display, "the window at the start", |c| c
        .user
        .display_mode
        .value()
        .map(str::to_owned)),
    row!("VICTORYX_LOG", Diagnostics, "log filter you chose", |c| c
        .user
        .log_level
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanRow {
    pub name: String,
    pub value: String,
    pub group: &'static str,
    pub why: String,
}

#[derive(Clone, Debug)]
pub struct LaunchPlan {
    pub env: BTreeMap<String, String>,
    pub rows: Vec<PlanRow>,
    /// `run <exe> --execute [--console c] [--stream-budget N] -- [-skipToIIS]`.
    pub args: Vec<String>,
    pub program: Option<PathBuf>,
    pub workdir: Option<PathBuf>,
    pub notes: Vec<String>,
    pub warnings: Vec<String>,
    pub decisions: Decisions,
}

impl LaunchPlan {
    /// The command line, quoted where an argument has a space.
    pub fn command(&self) -> String {
        let quote = |a: &str| {
            if a.contains(' ') {
                format!("\"{a}\"")
            } else {
                a.to_owned()
            }
        };
        let program = self
            .program
            .as_ref()
            .map_or(crate::settings::RUNTIME_EXE.into(), |p| p.display().to_string());
        let mut out = quote(&program);
        for a in &self.args {
            out.push(' ');
            out.push_str(&quote(a));
        }
        out
    }

    /// `NAME=value` lines plus the command, for the preview and `--print-profile`.
    pub fn preview(&self) -> String {
        let mut out = String::new();
        for r in &self.rows {
            out.push_str(&format!("{}={}\n", r.name, r.value));
        }
        out.push_str(&format!("> {}\n", self.command()));
        out
    }
}

/// The plan for these settings (file-system facts gathered here; the GUI and
/// CLI go through `session::derive`, which needs the facts too).
#[allow(dead_code)]
pub fn build(hw: &HardwareInfo, user: &UserSettings) -> LaunchPlan {
    plan(hw, user, &Facts::gather(user))
}

/// The pure core of [`build`].
pub fn plan(hw: &HardwareInfo, user: &UserSettings, facts: &Facts) -> LaunchPlan {
    let d = decide(hw, user, facts);
    let ctx = Ctx { user, facts };
    let mut env = BTreeMap::new();
    let mut rows = Vec::new();
    for sw in SWITCHES {
        if let Some(v) = (sw.value)(&ctx) {
            env.insert(sw.name.to_owned(), v.clone());
            rows.push(PlanRow {
                name: sw.name.to_owned(),
                value: v,
                group: sw.group.label(),
                why: sw.why.to_owned(),
            });
        }
    }
    // The fixes picked on the Fix problems page.
    for (fix, v) in crate::problems::active(user) {
        env.insert(fix.env.to_owned(), v.to_owned());
        rows.push(PlanRow {
            name: fix.env.to_owned(),
            value: v.to_owned(),
            group: "fixes",
            why: format!("fix: {}", fix.symptom.to_lowercase()),
        });
    }
    // The user's own variables win.
    for (k, v) in &user.extra_env {
        let k = k.trim();
        if k.is_empty() {
            continue;
        }
        env.insert(k.to_owned(), v.clone());
        if let Some(r) = rows.iter_mut().find(|r| r.name == k) {
            r.value = v.clone();
            r.why = "your extra variable (overrides)".into();
        } else {
            rows.push(PlanRow {
                name: k.to_owned(),
                value: v.clone(),
                group: "extra",
                why: "your extra variable".into(),
            });
        }
    }
    let mut args = vec!["run".to_owned()];
    args.push(
        facts
            .paths
            .game_exe
            .as_ref()
            .map_or("<game exe>".into(), |p| p.display().to_string()),
    );
    args.push("--execute".into());
    if let Some(c) = d.console_arg {
        args.push("--console".into());
        args.push(c.into());
    }
    if let Some(mb) = d.stream_budget {
        args.push("--stream-budget".into());
        args.push(mb.to_string());
    }
    // The title's own arguments.
    args.push("--".into());
    if !user.intro_video {
        args.push("-skipToIIS".into());
    }
    LaunchPlan {
        env,
        rows,
        args,
        program: facts.paths.runtime_exe.clone(),
        workdir: facts.paths.workdir(),
        notes: d.notes.clone(),
        warnings: d.warnings.clone(),
        decisions: d,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hw::tests::{gpu, owner_pc};
    use crate::hw::{VENDOR_AMD, VENDOR_NVIDIA, select_gpu};
    use crate::settings::{DisplayChoice, PromptsChoice};

    fn facts(fsr: bool) -> Facts {
        Facts {
            paths: ResolvedPaths {
                game_exe: Some(PathBuf::from(r"E:\game\game_scarlett_master.exe")),
                runtime_exe: Some(PathBuf::from(r"E:\ReVIve\revive-runtime.exe")),
                fidelityfx_dir: fsr.then(|| PathBuf::from(r"E:\ReVIve\fidelityfx")),
                dlss_dir: None,
                xess_dir: None,
                cache_dir: PathBuf::from(r"C:\L\VictoryX\game\cache"),
                data_dir: PathBuf::from(r"C:\L\VictoryX\game\data"),
            },
            fsr_loader: fsr,
            fsr_upscaler: fsr,
            fsr_framegen: fsr,
            dlss: false,
            xess: false,
            xess_fg: false,
            start: BTreeMap::new(),
        }
    }

    fn env(p: &LaunchPlan, k: &str) -> Option<String> {
        p.env.get(k).cloned()
    }

    /// One card: `vram_gib` of AMD RDNA 3.
    fn pc_with(vram_gib: f64, vendor: u32) -> HardwareInfo {
        let mut hw = owner_pc();
        hw.gpus = vec![gpu(0, "Card", vendor, 0x7480, vram_gib, Some(0))];
        hw.selected_gpu = select_gpu(&hw.gpus);
        hw
    }

    /// The default start on the owner's PC (16 GB card) is the reference launch.ps1 as Series X.
    #[test]
    fn default_start_is_the_known_stable_one() {
        let p = plan(&owner_pc(), &UserSettings::default(), &facts(true));
        let names: Vec<&str> = p.rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "VICTORYX_CACHE_DIR",
                "VICTORYX_DATA_DIR",
                "VICTORYX_FRAME_RATE",
                "VICTORYX_FSR_PATH",
                "VICTORYX_DS_TRIGGERS",
                "VICTORYX_PROMPTS",
                "VICTORYX_TRAINER"
            ]
        );
        assert_eq!(
            env(&p, "VICTORYX_CACHE_DIR").as_deref(),
            Some(r"C:\L\VictoryX\game\cache")
        );
        assert_eq!(
            env(&p, "VICTORYX_DATA_DIR").as_deref(),
            Some(r"C:\L\VictoryX\game\data")
        );
        assert_eq!(env(&p, "VICTORYX_FRAME_RATE").as_deref(), Some("60"));
        assert_eq!(env(&p, "VICTORYX_FSR_PATH").as_deref(), Some(r"E:\ReVIve\fidelityfx"));
        assert_eq!(env(&p, "VICTORYX_DS_TRIGGERS").as_deref(), Some("1"));
        assert_eq!(env(&p, "VICTORYX_PROMPTS").as_deref(), Some("auto"));
        assert_eq!(env(&p, "VICTORYX_TRAINER").as_deref(), Some("1"));
        assert_eq!(
            p.args,
            [
                "run",
                r"E:\game\game_scarlett_master.exe",
                "--execute",
                "--",
                "-skipToIIS"
            ]
        );
        assert_eq!(p.decisions.console, Console::SeriesX);
        assert_eq!(
            p.program.as_deref(),
            Some(std::path::Path::new(r"E:\ReVIve\revive-runtime.exe"))
        );
        assert_eq!(p.workdir.as_deref(), Some(std::path::Path::new(r"E:\ReVIve")));
        assert!(p.command().starts_with(r"E:\ReVIve\revive-runtime.exe run "));
    }

    /// Runs with these and without the launcher's variables froze the GPU after world load.
    #[test]
    fn never_skip_intro_nor_no_mods() {
        for user in [
            UserSettings::default(),
            UserSettings {
                intro_video: true,
                ..Default::default()
            },
            UserSettings {
                console: ConsoleChoice::SeriesS,
                ..Default::default()
            },
        ] {
            for hw in [owner_pc(), pc_with(7.98, VENDOR_AMD), pc_with(11.9, VENDOR_NVIDIA)] {
                let p = plan(&hw, &user, &facts(true));
                assert!(env(&p, "VICTORYX_SKIP_INTRO").is_none() && env(&p, "VICTORYX_NO_MODS").is_none());
            }
        }
    }

    #[test]
    fn auto_console_and_stream_budget_follow_the_card() {
        // 8 GB: Series S, 2000 MB.
        let p = plan(&pc_with(7.98, VENDOR_AMD), &UserSettings::default(), &facts(true));
        assert_eq!(p.decisions.console, Console::SeriesS);
        assert_eq!(
            p.args,
            [
                "run",
                r"E:\game\game_scarlett_master.exe",
                "--execute",
                "--console",
                "series-s",
                "--stream-budget",
                "2000",
                "--",
                "-skipToIIS"
            ]
        );
        // 10 GB: Series S, 2500. 6 GB: 1500.
        assert_eq!(
            plan(&pc_with(9.98, VENDOR_AMD), &UserSettings::default(), &facts(true))
                .decisions
                .stream_budget,
            Some(2500)
        );
        assert_eq!(
            plan(&pc_with(5.9, VENDOR_AMD), &UserSettings::default(), &facts(true))
                .decisions
                .stream_budget,
            Some(1500)
        );
        // 12 GB: Series X with 3000; forced Series S: its own budget.
        let p = plan(&pc_with(11.9, VENDOR_AMD), &UserSettings::default(), &facts(true));
        assert_eq!(
            (p.decisions.console, p.decisions.console_arg, p.decisions.stream_budget),
            (Console::SeriesX, None, Some(3000))
        );
        let s = UserSettings {
            console: ConsoleChoice::SeriesS,
            ..Default::default()
        };
        let p = plan(&pc_with(11.9, VENDOR_AMD), &s, &facts(true));
        assert_eq!(
            (p.decisions.console_arg, p.decisions.stream_budget),
            (Some("series-s"), None)
        );
        // 16 GB: nothing.
        assert_eq!(stream_budget_for(16 * GIB, Console::SeriesX), None);
    }

    #[test]
    fn the_game_menus_start_options_are_left_to_the_runtime() {
        let mut f = facts(true);
        f.start.insert("console".into(), "series-s".into());
        f.start.insert("stream_budget".into(), "3000".into());
        let p = plan(&owner_pc(), &UserSettings::default(), &f);
        assert_eq!(p.decisions.console, Console::SeriesS);
        assert!(!p.args.iter().any(|a| a == "--console" || a == "--stream-budget"));
        assert!(p.notes.iter().any(|n| n.contains("game menu")));
        // The launcher's own choices go first.
        let user = UserSettings {
            console: ConsoleChoice::SeriesX,
            stream_budget: BudgetChoice::Custom,
            stream_budget_mb: 2200,
            ..Default::default()
        };
        let p = plan(&owner_pc(), &user, &f);
        assert!(p.args.windows(2).any(|w| w == ["--console", "series-x"]));
        assert!(p.args.windows(2).any(|w| w == ["--stream-budget", "2200"]));
    }

    #[test]
    fn series_x_forced_on_a_small_card_is_warned() {
        let user = UserSettings {
            console: ConsoleChoice::SeriesX,
            ..Default::default()
        };
        let p = plan(&pc_with(7.98, VENDOR_NVIDIA), &user, &facts(true));
        assert!(p.warnings.iter().any(|w| w.contains("Series X on a card")));
        assert_eq!(p.decisions.stream_budget, Some(2000));
        assert!(p.notes.iter().any(|n| n.contains("nv-profile")));
    }

    #[test]
    fn choices_map_to_variables() {
        let user = UserSettings {
            frame_rate: 0,
            trainer: false,
            ds_triggers: Pick::Off,
            prompts: PromptsChoice::Game,
            perf_overlay: Pick::On,
            display_mode: DisplayChoice::Borderless,
            intro_video: true,
            log_level: Some(" debug ".into()),
            ..Default::default()
        };
        let p = plan(&owner_pc(), &user, &facts(false));
        assert!(env(&p, "VICTORYX_FRAME_RATE").is_none());
        assert!(env(&p, "VICTORYX_TRAINER").is_none());
        assert!(env(&p, "VICTORYX_PROMPTS").is_none());
        assert!(env(&p, "VICTORYX_FSR_PATH").is_none());
        assert_eq!(env(&p, "VICTORYX_DS_TRIGGERS").as_deref(), Some("0"));
        assert_eq!(env(&p, "VICTORYX_PERF_OVERLAY").as_deref(), Some("1"));
        assert_eq!(env(&p, "VICTORYX_DISPLAY_MODE").as_deref(), Some("borderless"));
        assert_eq!(env(&p, "VICTORYX_LOG").as_deref(), Some("debug"));
        assert_eq!(p.args.last().map(String::as_str), Some("--"));
    }

    #[test]
    fn extra_env_wins() {
        let mut user = UserSettings::default();
        user.extra_env.insert("VICTORYX_FRAME_RATE".into(), "40".into());
        user.extra_env.insert("VICTORYX_HDR".into(), "1".into());
        let p = plan(&owner_pc(), &user, &facts(true));
        assert_eq!(env(&p, "VICTORYX_FRAME_RATE").as_deref(), Some("40"));
        assert_eq!(env(&p, "VICTORYX_HDR").as_deref(), Some("1"));
        assert!(
            p.rows
                .iter()
                .any(|r| r.name == "VICTORYX_FRAME_RATE" && r.why.contains("overrides"))
        );
    }

    #[test]
    fn table_names_are_unique_and_well_formed() {
        let mut seen = std::collections::HashSet::new();
        for s in SWITCHES {
            assert!(s.name.starts_with(PREFIX), "{}", s.name);
            assert!(
                s.name
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            );
            assert!(seen.insert(s.name), "duplicate {}", s.name);
        }
    }

    /// Never invent runtime switches: every name must appear quoted in the
    /// runtime's sources (`runtime/{crates,apps}/**/*.rs`; skipped when they are
    /// not beside this crate).
    #[test]
    fn every_switch_exists_in_the_runtime_sources() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("runtime");
        if !root.join("crates").is_dir() {
            eprintln!("runtime sources not found; skipped");
            return;
        }
        let mut text = String::new();
        fn walk(dir: &std::path::Path, out: &mut String) {
            let Ok(entries) = std::fs::read_dir(dir) else { return };
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    if p.file_name().is_some_and(|n| n != "target") {
                        walk(&p, out);
                    }
                } else if p.extension().is_some_and(|x| x == "rs") {
                    out.push_str(&std::fs::read_to_string(&p).unwrap_or_default());
                }
            }
        }
        walk(&root.join("crates"), &mut text);
        walk(&root.join("apps"), &mut text);
        let missing: Vec<&str> = SWITCHES
            .iter()
            .map(|s| s.name)
            .filter(|n| !text.contains(&format!("\"{n}\"")))
            .collect();
        assert!(missing.is_empty(), "not in the runtime: {missing:?}");
    }

    fn apu_decision(name: &str, device: u32, ded_mb: u64, shared_mb: u64, uma: bool) -> (Console, Option<u32>) {
        let mut hw = owner_pc();
        hw.gpus = vec![crate::hw::tests::apu(name, device, ded_mb, shared_mb, uma)];
        hw.selected_gpu = select_gpu(&hw.gpus);
        let d = decide(&hw, &UserSettings::default(), &facts(true));
        (d.console, d.stream_budget)
    }

    #[test]
    fn unified_memory_sizes_the_console_and_budget_from_usable_memory() {
        let s8060 = "AMD Radeon(TM) 8060S Graphics";
        // Strix Halo, 16 GB carveout, 32 GB RAM: 16 GiB, no budget.
        assert_eq!(apu_decision(s8060, 0x1586, 16384, 8192, true), (Console::SeriesX, None));
        // 8 GB carveout: 12 GiB usable -> Series X, 3000.
        assert_eq!(apu_decision(s8060, 0x1586, 8014, 12107, true), (Console::SeriesX, Some(3000)));
        // 780M, 512 MB carveout: 8.5 GiB -> Series S, 2000.
        assert_eq!(
            apu_decision("AMD Radeon(TM) 780M Graphics", 0x15BF, 512, 16384, true),
            (Console::SeriesS, Some(2000))
        );
    }

    #[test]
    fn an_apu_without_the_uma_fact_keeps_todays_decision() {
        // Probe failed / Steam Deck-like: sized from the carveout alone.
        assert_eq!(
            apu_decision("AMD Radeon(TM) 8060S Graphics", 0x1586, 8014, 12107, false),
            (Console::SeriesS, Some(2000))
        );
        // Discrete RX 9070 XT, uma=false: the owner's PC as before.
        let d = decide(&owner_pc(), &UserSettings::default(), &facts(true));
        assert_eq!((d.console, d.stream_budget), (Console::SeriesX, None));
        assert!(!d.notes.iter().any(|n| n.contains("unified memory")));
    }

    #[test]
    fn unified_memory_notes_say_so() {
        let mut hw = owner_pc();
        hw.gpus = vec![crate::hw::tests::apu("AMD Radeon(TM) 8060S Graphics", 0x1586, 8014, 12107, true)];
        hw.selected_gpu = select_gpu(&hw.gpus);
        let d = decide(&hw, &UserSettings::default(), &facts(true));
        assert!(d.notes.iter().any(|n| n.starts_with("GPU:") && n.ends_with(", unified memory (APU))")), "{:?}", d.notes);
        assert!(d.notes.iter().any(|n| n.contains("auto: unified memory, 12.0 GB usable of 7.8 GB carveout")), "{:?}", d.notes);
    }

    #[test]
    fn stream_budget_boundaries_pin_each_vram_tier_and_console_cap() {
        let g = GIB;
        assert_eq!(stream_budget_for(15 * g, Console::SeriesX), None);
        assert_eq!(stream_budget_for(15 * g - 1, Console::SeriesX), Some(3000));
        assert_eq!(stream_budget_for(SERIES_X_VRAM_BYTES, Console::SeriesX), Some(3000));
        assert_eq!(stream_budget_for(SERIES_X_VRAM_BYTES, Console::SeriesS), None);
        assert_eq!(stream_budget_for(SERIES_X_VRAM_BYTES - 1, Console::SeriesS), Some(2500));
        assert_eq!(stream_budget_for(9 * g, Console::SeriesX), Some(2500));
        assert_eq!(stream_budget_for(9 * g - 1, Console::SeriesX), Some(2000));
        assert_eq!(stream_budget_for(7 * g, Console::SeriesX), Some(2000));
        assert_eq!(stream_budget_for(7 * g - 1, Console::SeriesX), Some(1500));
    }

    #[test]
    fn gb_rounds_to_tenths_of_a_gibibyte() {
        assert_eq!(gb(0), "0.0 GB");
        assert_eq!(gb(GIB), "1.0 GB");
        assert_eq!(gb(1536 << 20), "1.5 GB");
        assert_eq!(gb(19968 << 20), "19.5 GB");
    }
}
