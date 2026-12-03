//! The profile engine: hardware + user settings -> the environment and the
//! command line a run gets.
//!
//! Everything here is pure. [`decide`] makes the few choices that depend on
//! each other (GPU and memory tier, console profile, FSR preset, ...), then the
//! [`SWITCHES`] table is walked: one row per runtime switch, each with the
//! condition and value it is set under. To add a switch, add a row.
//!
//! Every name in the table exists in `runtime/crates` or `runtime/apps`
//! (checked by a test when the runtime sources are beside this crate), except
//! the rows marked `pending`: switches other branches are adding now.

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::hw::{GIB, GpuInfo, HardwareInfo};
use crate::settings::{
    ConsoleChoice, FsrChoice, PlacementChoice, ResolvedPaths, UserSettings, check_fidelityfx, is_diag_build,
};

/// RAM below this gets the low-memory settings (the runtime's README recommends 64 GB).
pub const LOW_RAM_BYTES: u64 = 48 * GIB;
/// RAM below this gets FSR quality on Series S, not native (native's larger
/// graphics heap is 0.9 GB more title memory), and no working-set floor.
pub const VERY_LOW_RAM_BYTES: u64 = 24 * GIB;
/// RAM below this gets the Series S profile: 6 GB less title memory. On the
/// owner's 31 GB PC (2026-11-28) Series S native ran 27 base fps, at the cap
/// 63 % of the time, against Series X's 22-23 and 5-8 %, with the RAM short
/// and paging on Series X.
pub const SERIES_S_RAM_BYTES: u64 = 32 * GIB;
/// A card with less dedicated memory than this is a small card: the GPU tier
/// low (so the Series S profile), card memory only for the texture levels
/// the title holds, and no windows of title memory on the card (DXGI reports
/// a little under the marketing size: 7.98 for 8 GB, 11.9 for 12 GB).
pub const SMALL_CARD_BYTES: u64 = 11 * GIB;
/// A card under this has a DXGI budget of its own memory under 12 GiB:
/// the runtime's `VICTORY_MEM_BUDGET=auto` turns the budgets on for it
/// whatever the RAM (`residency::needs_budgets`).
pub const BUDGET_CARD_BYTES: u64 = 13 * GIB;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum GpuTier {
    /// No usable adapter detected.
    None,
    Low,
    Mid,
    High,
}

impl GpuTier {
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Low => "low",
            Self::Mid => "mid",
            Self::High => "high",
        }
    }
}

pub fn gpu_tier(gpu: Option<&GpuInfo>) -> GpuTier {
    let Some(g) = gpu else { return GpuTier::None };
    if g.software {
        return GpuTier::None;
    }
    // DXGI reports a little under the marketing size (15.9 for 16 GB).
    let vram = g.dedicated_vram;
    if g.family.legacy() {
        GpuTier::Low
    } else if vram >= 15 * GIB && g.family.modern() {
        GpuTier::High
    } else if vram >= SMALL_CARD_BYTES {
        GpuTier::Mid
    } else {
        GpuTier::Low
    }
}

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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FsrPreset {
    Quality,
    Balanced,
    Performance,
    /// Render at the output's size: FSR as anti-aliasing only.
    Native,
}

impl FsrPreset {
    pub fn name(self) -> &'static str {
        match self {
            Self::Quality => "quality",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
            Self::Native => "native",
        }
    }
    /// The runtime's render scale for the preset (runtime/apps/victory/src/fsr_4k.rs).
    fn scale(self) -> f32 {
        match self {
            Self::Quality => 2.0 / 3.0,
            Self::Balanced => 1.0 / 1.7,
            Self::Performance => 0.5,
            Self::Native => 1.0,
        }
    }
    /// The output the preset is made for: native renders and outputs the
    /// title's 1440p; the others output its own 4K (see `fsr_output`).
    pub fn output(self) -> (u32, u32) {
        match self {
            Self::Native => (2560, 1440),
            _ => (3840, 2160),
        }
    }
    /// The size the title renders at for an FSR `output`: output x scale, a
    /// float product truncated, as the title computes it.
    pub fn input(self, (w, h): (u32, u32)) -> (u32, u32) {
        ((w as f32 * self.scale()) as u32, (h as f32 * self.scale()) as u32)
    }
}

/// The title's output mode for a monitor: the largest of [`OUTPUT_MODES`]
/// no bigger than it, else the smallest (a monitor under 1280x720).
pub fn output_mode_for(width: u32, height: u32) -> (u32, u32) {
    OUTPUT_MODES
        .iter()
        .copied()
        .filter(|&(w, h)| w <= width && h <= height)
        .max_by_key(|&(w, h)| w * h)
        .unwrap_or(OUTPUT_MODES[0])
}

/// Facts about the paths the plan is for (gathered from the file system once, then pure).
#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub paths: ResolvedPaths,
    pub fsr_upscaler_dll: bool,
    pub fsr_framegen_dll: bool,
    pub fsr_denoiser_dll: bool,
    /// The Streamline folder holds `sl.interposer.dll` (DLSS on NVIDIA).
    pub streamline_dll: bool,
    pub diag_build: bool,
    pub addon: AddonFacts,
}

/// The external AMD-NR add-on (see `crate::addon`).
#[derive(Clone, Debug, Default)]
pub struct AddonFacts {
    pub enabled: bool,
    /// The folder holds `OptiScaler.dll`.
    pub folder_ok: bool,
    /// The copy of `victory.exe` in the isolated run folder that is launched.
    pub run_exe: Option<PathBuf>,
}

impl Facts {
    pub fn gather(user: &UserSettings) -> Self {
        let mut paths = user.resolved_paths();
        // A cache folder inherited from the environment is kept (as play.ps1
        // keeps it) and named explicitly, so that pre-build and run agree.
        if paths.cache_dir.is_none() {
            paths.cache_dir = std::env::var_os("VICTORY_CACHE_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
        }
        let (_, up, fg) = check_fidelityfx(paths.fidelityfx_dir.as_deref());
        let addon = AddonFacts {
            enabled: user.addon_amdnr,
            folder_ok: user.addon_amdnr && crate::addon::check_folder(user.addon_amdnr_dir.as_deref()).ok(),
            run_exe: user.addon_amdnr.then(|| crate::addon::run_dir().join("victory.exe")),
        };
        Facts {
            diag_build: paths.runtime_exe.as_deref().is_some_and(is_diag_build),
            fsr_upscaler_dll: up,
            fsr_framegen_dll: fg,
            fsr_denoiser_dll: paths
                .fidelityfx_dir
                .as_deref()
                .is_some_and(|d| d.join(crate::settings::FSR_DENOISER_DLL).is_file()),
            streamline_dll: crate::settings::check_streamline(user.streamline_folder().as_deref()).1,
            paths,
            addon,
        }
    }
}

/// The choices that depend on the hardware and on each other.
#[derive(Clone, Debug)]
pub struct Decisions {
    pub gpu_tier: GpuTier,
    pub low_ram: bool,
    /// The card has under [`SMALL_CARD_BYTES`] of its own memory.
    pub small_card: bool,
    pub console: Console,
    pub fsr: Option<FsrPreset>,
    /// FSR's output (`VICTORY_FSR_OUTPUT`): the title's own 4K on Series X;
    /// `None` on Series S, whose own output is never patched.
    pub fsr_output: Option<(u32, u32)>,
    pub frame_generation: bool,
    pub ray_regeneration: bool,
    /// The title's output without FSR (`VICTORY_OUTPUT`).
    pub output: Option<(u32, u32)>,
    pub low_memory: bool,
    pub mem_budget: bool,
    /// The title's section pages locked in RAM (`VICTORY_LOCK_SECTIONS=1`):
    /// Series S on a PC of 24 to 48 GB.
    pub lock_sections: bool,
    /// `VICTORY_DSTORAGE_STAGING_MB`: the DirectStorage staging budget in MB,
    /// above the title's 32 (not on a PC under 24 GB, nor with -Safe).
    pub dstorage_staging_mb: Option<u32>,
    pub placement: Option<&'static str>,
    pub adapter: Option<String>,
    pub notes: Vec<String>,
    pub warnings: Vec<String>,
}

/// The output sizes the title has a display mode for (runtime/crates/victory-loader/src/resolution.rs).
pub const OUTPUT_MODES: [(u32, u32); 5] = [(1280, 720), (1664, 936), (1920, 1080), (2560, 1440), (3840, 2160)];

/// Commit a run needs left at launch: with ray tracing, without.
pub const COMMIT_NEEDED: [u64; 2] = [40 * GIB, 32 * GIB];

/// A warning when the commit left at launch (`free` of `limit`, with `ram`
/// of RAM) is under what a run needs, with the page file to set: today's
/// page file (the limit less RAM) and what is missing, in whole GB.
pub fn commit_advice(ram: u64, limit: u64, free: u64, ray_tracing: bool) -> Option<String> {
    if limit == 0 || ram == 0 {
        return None;
    }
    let need = COMMIT_NEEDED[usize::from(!ray_tracing)];
    if free >= need {
        return None;
    }
    let page_file = limit.saturating_sub(ram);
    let suggested = (page_file + (need - free)).div_ceil(GIB);
    Some(format!(
        "Commit: {:.1} GB of {:.1} GB left at launch; a run{} needs about {} GB (others hold {:.1} GB). \
         Close other programs, or set the page file to at least {} GB (now about {:.0} GB): out of commit, Windows ends processes.",
        free as f64 / GIB as f64,
        limit as f64 / GIB as f64,
        if ray_tracing { " with ray tracing" } else { "" },
        need / GIB,
        limit.saturating_sub(free) as f64 / GIB as f64,
        suggested,
        page_file as f64 / GIB as f64,
    ))
}

pub fn decide(hw: &HardwareInfo, user: &UserSettings, facts: &Facts) -> Decisions {
    let mut notes = Vec::new();
    let mut warnings = Vec::new();
    let gpu = hw.gpu();
    let tier = gpu_tier(gpu);
    let ram = hw.memory.total_bytes;
    let low_ram = ram > 0 && ram < LOW_RAM_BYTES;
    let very_low_ram = ram > 0 && ram < VERY_LOW_RAM_BYTES;
    let series_s_ram = ram > 0 && ram < SERIES_S_RAM_BYTES;

    match gpu {
        Some(g) => notes.push(format!(
            "GPU: {} ({}, {:.1} GB VRAM) -> tier {}; {}",
            g.name,
            g.family.label(),
            g.dedicated_vram as f64 / GIB as f64,
            tier.label(),
            if g.family.fsr4_eligible() {
                "FSR 4 eligible (RDNA 4)"
            } else {
                "FSR 3.1 fallback (FSR 4 is RDNA 4 only)"
            }
        )),
        None => warnings.push("No hardware GPU detected: the runtime picks DXGI's default.".into()),
    }
    let vram = gpu.map_or(0, |g| g.dedicated_vram);
    let small_card = gpu.is_some() && vram < SMALL_CARD_BYTES;

    // Adapter: the detected discrete card, unless overridden.
    let adapter = match user
        .adapter_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(o) => {
            notes.push(format!("Adapter: override '{o}'"));
            Some(o.to_owned())
        }
        None => gpu.map(|g| {
            let others = hw.gpus.iter().filter(|o| !o.software).count();
            notes.push(format!(
                "Adapter: DXGI index {} ({}){}",
                g.dxgi_index,
                g.name,
                if others > 1 {
                    ", the discrete card over the iGPU"
                } else {
                    ""
                }
            ));
            g.dxgi_index.to_string()
        }),
    };

    // Commit at launch: what Windows can still promise (RAM and page file).
    // The ray-tracing run of 2026-11-27 17:58 began with 39.2 GB of it left
    // and ended with 2.2 GB, other programs holding 32.5 GB.
    if let Some(warning) = commit_advice(ram, hw.memory.commit_limit_bytes, hw.memory.commit_free_bytes, user.ray_tracing) {
        warnings.push(warning);
    }

    // Low-memory tier.
    let low_memory = user.low_memory.resolve(low_ram);
    // The runtime's own `auto` rule: under 48 GB of RAM, or a card whose
    // budget of its own memory is under 12 GiB.
    let budget_card = gpu.is_some() && vram < BUDGET_CARD_BYTES;
    let mem_budget = user.mem_budget.resolve(low_ram || budget_card);
    if budget_card && !low_ram && mem_budget {
        notes.push(format!(
            "Memory budgets: on for the card ({:.1} GB, a budget under 12 GB of its own memory)",
            vram as f64 / GIB as f64
        ));
    }
    if low_ram {
        notes.push(format!(
            "RAM: {:.1} GB < 48 GB -> low-memory settings{}",
            ram as f64 / GIB as f64,
            if low_memory { "" } else { " (turned off by you)" }
        ));
    } else if ram > 0 {
        notes.push(format!(
            "RAM: {:.1} GB -> normal memory settings",
            ram as f64 / GIB as f64
        ));
    }
    if hw.memory.available_bytes > 0 && hw.memory.available_bytes < 16 * GIB {
        warnings.push(format!(
            "Only {:.1} GB of RAM is free now: close other programs (a run takes about 30 GB of private memory).",
            hw.memory.available_bytes as f64 / GIB as f64
        ));
    }

    // Console profile. Series S is the low-end profile: the title's own
    // Series S settings (its smaller output, render scale, textures and
    // title memory), chosen for a low GPU tier (a card under 11 GB or an
    // older generation) or under 24 GB of RAM.
    let auto_console = if tier <= GpuTier::Low {
        notes.push(format!(
            "Console: series-s (low-end: GPU tier {}{})",
            tier.label(),
            match gpu {
                Some(g) if g.family.legacy() => format!(", an older generation ({})", g.family.label()),
                Some(g) => format!(", {:.1} GB of VRAM < 11 GB", g.dedicated_vram as f64 / GIB as f64),
                None => String::new(),
            }
        ));
        Console::SeriesS
    } else if series_s_ram {
        notes.push(format!(
            "Console: series-s (low-end: {:.1} GB of RAM < 32 GB)",
            ram as f64 / GIB as f64
        ));
        Console::SeriesS
    } else {
        notes.push(format!("Console: series-x (GPU tier {})", tier.label()));
        Console::SeriesX
    };
    let console = match user.console {
        ConsoleChoice::Auto => auto_console,
        ConsoleChoice::SeriesX => {
            if auto_console == Console::SeriesS {
                warnings.push(
                    "Series X asked for on a PC the launcher would give Series S (low-end): expect the card or RAM to run out (Series X: about 10.5 GB of VRAM, 13.5 GB of title memory)."
                        .into(),
                );
            }
            Console::SeriesX
        }
        ConsoleChoice::SeriesS => {
            if auto_console == Console::SeriesX {
                notes.push("Console: series-s because you chose it (low-end profile, forced)".into());
            }
            Console::SeriesS
        }
    };
    let series_s = console == Console::SeriesS;
    if series_s {
        notes.push(
            "Series S (low-end): a softer picture than Series X (the title's Series S output, rendered at 2/3 of it, \
             its Series S textures and levels of detail), about 5 ms a frame less work, 6 GB less title memory \
             (7.6 GB against 13.5 GB). The frame is set mostly by the CPU's thread that submits to the card: measured \
             at about 45 ms (22 fps) in a city street on an i9-12900K + RX 7900 XTX, so expect 15 to 25 fps on a 6 to \
             8 core CPU, and twice the pictures shown with frame generation (not measured on low-end hardware yet)."
                .into(),
        );
    } else if tier == GpuTier::Low {
        warnings.push("GPU has under 11 GB of VRAM: the runtime's Series X runs use about 10.5 GB.".into());
    }

    // FSR: possible with the upscaler DLL. On Series S it is the title's
    // own upscaler (FidelityFX, renderer 7) served by AMD's PC DLL at the
    // console's own render scale.
    let fsr_possible = facts.fsr_upscaler_dll && tier != GpuTier::None;
    // Series X: FSR outputs the title's own 4K (see `fsr_output` below), so
    // the preset follows the GPU: quality renders 2560x1440, balanced
    // 2258x1270. Series S: quality, the console's own 2/3.
    // Series S with 24 GB or more and a mid card or better: native (the
    // title's own 1080p rendered whole, its graphics heap made Series X's).
    let auto_preset = match tier {
        _ if series_s && !very_low_ram && tier >= GpuTier::Mid => FsrPreset::Native,
        _ if series_s => FsrPreset::Quality,
        GpuTier::High => FsrPreset::Quality,
        GpuTier::Mid => FsrPreset::Balanced,
        _ => FsrPreset::Performance,
    };
    let wanted_fsr = match user.fsr {
        FsrChoice::Off => None,
        FsrChoice::Auto => (fsr_possible && (series_s || tier >= GpuTier::Mid)).then_some(auto_preset),
        FsrChoice::Quality => Some(FsrPreset::Quality),
        FsrChoice::Balanced => Some(FsrPreset::Balanced),
        FsrChoice::Performance => Some(FsrPreset::Performance),
        FsrChoice::Native1440 => Some(FsrPreset::Native),
    };
    let fsr = match wanted_fsr {
        Some(p) if !facts.fsr_upscaler_dll => {
            warnings.push(format!(
                "FSR {} asked for, but the FidelityFX folder has no upscaler DLL: FSR off.",
                p.name()
            ));
            None
        }
        other => other,
    };
    // Native on Series S: the title's own Series S output (never patched,
    // 1920x1080), rendered at that size, FSR as anti-aliasing only (the
    // owner's Series S runs, 2026-11-28: quality there renders 1280x720,
    // which looked pixelated). The output is the one the title wants, so
    // its levels of detail stay right.
    // A render below 2560x1440 makes the title pick wrong levels of detail
    // too (owner's run with balanced, 2026-11-27: phantom shapes and
    // flickering trees, gone again with quality), as an output below 4K does.
    if let Some(p) = fsr
        && !series_s
        && matches!(p, FsrPreset::Balanced | FsrPreset::Performance)
    {
        warnings.push(format!(
            "FSR {} renders below 2560x1440: the title then picks wrong levels of detail (phantom shapes, flickering trees). Use quality.",
            p.name()
        ));
    }
    if fsr == Some(FsrPreset::Native) && !series_s {
        warnings.push(
            "Native 1440p outputs below 4K: in the A/B runs of 2026-11-27 an output below 4K brought back phantom              shapes, trees switching detail and late models. It is here to compare; quality (1440p rendered, 4K out)              is the tested choice."
                .into(),
        );
    }
    // Series X: FSR outputs the title's own 4K, which Windows shrinks to
    // the monitor. An output below 4K (the title's settings patched, as
    // VICTORY_OUTPUT does) makes the title pick its levels of detail
    // wrongly: low-detail stand-ins in the wrong places, trees switching
    // detail every frame, models loading late (owner's A/B runs,
    // 2026-11-27). So never below 4K, but for the owner's own choice of
    // native 1440p, to compare (warned). Series S: never patched at all (the
    // runtime refuses an output there): the title's own Series S output.
    let fsr_output = fsr.filter(|_| !series_s).map(FsrPreset::output);
    if let (Some(p), true) = (fsr, series_s) {
        notes.push(format!(
            "FSR: {} on Series S: the title's own output (never patched), rendered at {} of it{}; {} (the console's own upscaler, AMD FidelityFX, served by AMD's PC DLL)",
            p.name(),
            match p {
                FsrPreset::Quality => "2/3",
                FsrPreset::Balanced => "1/1.7",
                FsrPreset::Performance => "1/2",
                FsrPreset::Native => "1/1",
            },
            match p {
                FsrPreset::Quality => " as on the console",
                FsrPreset::Native => ", its full size (FSR as anti-aliasing only)",
                _ => ", below the console's 2/3",
            },
            gpu.map_or("", |g| g.family.fsr_label())
        ));
    } else if let (Some(p), Some(out)) = (fsr, fsr_output) {
        let (w, h) = p.input(out);
        notes.push(format!(
            "FSR: {} ({}x{} -> {}x{}) for a {}, GPU tier {}; {}",
            p.name(),
            w,
            h,
            out.0,
            out.1,
            match hw.monitor {
                Some(m) if (m.width, m.height) == out => format!("{}x{} monitor (its native size)", m.width, m.height),
                Some(m) => format!("{}x{} monitor (the title's 4K output, shrunk to it)", m.width, m.height),
                None => "monitor not detected (4K output)".to_owned(),
            },
            tier.label(),
            gpu.map_or("", |g| g.family.fsr_label())
        ));
    } else if !facts.fsr_upscaler_dll {
        notes.push("FSR: off (no FidelityFX folder with amd_fidelityfx_upscaler_dx12.dll)".into());
    } else if !notes.iter().any(|n| n.starts_with("FSR:")) {
        notes.push("FSR: off".into());
    }

    let frame_generation = user.frame_generation && fsr.is_some() && facts.fsr_framegen_dll && !facts.addon.enabled;
    if let (true, Some((w, h))) = (frame_generation, fsr_output) {
        // The swap chain, frame generation's display and the overlay's scale
        // all follow the picture the title presents: the FSR output.
        notes.push(format!(
            "Frame generation: display {w}x{h} (the FSR output), overlay at {}x",
            if h >= 1800 { 2 } else { 1 }
        ));
    } else if frame_generation {
        notes.push(
            "Frame generation: display the title's own Series S output (its scene and interface planes composed), \
             one generated picture between two of the title's; first runs on Series S are unverified in game"
                .into(),
        );
    }
    if facts.addon.enabled {
        let why = "AMD-NR brings its own frame generation, and the two would fight over the swap chain";
        if user.frame_generation {
            warnings.push(format!(
                "FSR frame generation forced off while the AMD-NR add-on is on: {why}."
            ));
        } else {
            notes.push(format!(
                "FSR frame generation stays off while the AMD-NR add-on is on ({why})"
            ));
        }
        notes.push(format!(
            "Add-on: AMD-NR (external, injected, experimental) via an isolated copy of victory.exe{}",
            if facts.addon.folder_ok {
                ""
            } else {
                "; its folder has no OptiScaler.dll yet"
            }
        ));
    } else if user.frame_generation && !frame_generation {
        warnings.push(if fsr.is_none() {
            "Frame generation needs FSR upscaling on: off.".into()
        } else {
            "Frame generation needs amd_fidelityfx_framegeneration_dx12.dll in the FidelityFX folder: off.".into()
        });
    }

    // Series X without FSR: render at the monitor's size, not 4K, when it is smaller.
    // No VICTORY_OUTPUT either: below 4K the title's levels of detail break
    // (see `fsr_output`). The title outputs its own 4K.
    let output: Option<(u32, u32)> = None;
    if let Some((w, h)) = output {
        notes.push(format!("Output: {w}x{h} (the monitor's size; Series X without FSR)"));
    }

    // CPU placement: the runtime places threads (VICTORY_CPU_PLACEMENT); the
    // launcher never sets process affinity itself.
    let vcache = hw.cpu.vcache();
    let cores = hw.cpu.physical_cores;
    let placement = match user.cpu_placement {
        PlacementChoice::Auto => match &vcache {
            // `auto` puts the frame's hot threads on the V-Cache CCD and the
            // background work on the other; `vcache` would also steer every
            // other title thread onto the same 16 logical processors.
            Some(v) if v.asymmetric => Some("auto"),
            // 8 cores or fewer: `auto` places nothing on one complex, but
            // the list translators follow the cores (the physical cores
            // less 2, 2 to 8) instead of 8, which would leave a 6-core CPU
            // none for the title's own threads.
            _ if (1..=8).contains(&cores) => Some("auto"),
            _ => None,
        },
        PlacementChoice::Runtime => Some("auto"),
        PlacementChoice::Vcache => Some("vcache"),
        PlacementChoice::Off => Some("off"),
    };
    match (&vcache, placement) {
        (Some(v), p) => notes.push(format!(
            "CPU: V-Cache ({} MB L3) on LP {}{} -> placement {}",
            v.size_bytes >> 20,
            crate::hw::ranges(&v.logical),
            if v.asymmetric { ", one CCD of two" } else { "" },
            p.unwrap_or("not set")
        )),
        (None, p) => notes.push(format!("CPU: no V-Cache CCD -> placement {}", p.unwrap_or("not set"))),
    }
    if placement.is_some_and(|p| p != "off") && (1..=8).contains(&cores) {
        notes.push(format!(
            "CPU: {cores} cores -> {} list translators (the runtime's count: cores less 2, 2 to 8)",
            translators_for(cores)
        ));
    }

    // FSR Ray Regeneration: the ray denoiser on the traced light, with the
    // FSR upscaler's motion vectors.
    let ray_regeneration = user.ray_regeneration && user.ray_tracing && fsr.is_some() && facts.fsr_denoiser_dll;
    if user.ray_regeneration && user.ray_tracing && !ray_regeneration {
        warnings.push(if fsr.is_none() {
            "Ray Regeneration needs FSR upscaling on (its motion vectors): off.".into()
        } else {
            format!(
                "Ray Regeneration needs {} in the FidelityFX folder: off.",
                crate::settings::FSR_DENOISER_DLL
            )
        });
    }
    // DLSS and DLSS Frame Generation on an NVIDIA card: they take FSR's
    // upscalings, so FSR must be on, and need NVIDIA's Streamline folder.
    if nvidia(hw) && (user.nvidia_dlss || user.nvidia_dlss_framegen) {
        if !facts.streamline_dll {
            warnings.push(format!(
                "DLSS needs NVIDIA's Streamline folder ({} in the Streamline SDK's bin\x64): off.",
                crate::settings::STREAMLINE_DLL
            ));
        } else if fsr.is_none() {
            warnings.push("DLSS needs FSR on (it takes FSR's upscalings, and FSR's DLL stays the fallback): off.".into());
        } else {
            notes.push(format!(
                "NVIDIA:{}{} through Streamline (experimental; FSR runs whatever DLSS does not take)",
                if user.nvidia_dlss { " DLSS upscaling" } else { "" },
                if user.nvidia_dlss_framegen { " DLSS frame generation (RTX 40 or later)" } else { "" },
            ));
        }
    }
    if ray_regeneration {
        notes.push("Ray Regeneration: AMD's ray denoiser on the traced indirect light (experimental)".into());
        if series_s {
            warnings.push(
                "Ray Regeneration has only been made for the Series X light passes: on Series S it is unverified.".into(),
            );
        }
    }
    if low_memory && small_card {
        notes.push(
            "Memory: a card under 11 GB keeps card memory for textures: levels on demand, no windows of title \
             memory on the card (VICTORY_WINDOWS_BAR_MB=0), texture sides capped by the card's room (1024, 512 near \
             its budget, 256 past it)"
                .into(),
        );
    }
    if user.ray_tracing {
        warnings.push(
            "Ray tracing is experimental: about a third slower, and the smart-lighting stand-in turns itself off."
                .into(),
        );
    }
    if user.safe_mode {
        notes.push("Safe mode: without the newer, faster ways (play.ps1 -Safe)".into());
    }
    // Series S on a PC of 24 to 48 GB: the title's section pages are locked
    // in RAM as they are committed, so Windows' large-page rebuilder neither
    // moves nor trims them (it held the title's remaps); none while the PC has
    // under 2 GB free. The owner's run of 2026-11-28 17:37 (Series S native,
    // 31 GB): 4.7 GB locked, remap long frames 1.3/min against 3-4 before. The
    // working-set floor (VICTORY_WS_FLOOR) is no longer set with it.
    let lock_sections = series_s && low_ram && !very_low_ram;
    // The title asks for a 32 MB DirectStorage staging budget; the console's
    // hardware unpacks that in moments, our workers at 30-200 MB/s each, so a
    // loading burst fills it: the owner's runs of 2026-11-28/29 had 300 to 800
    // starts a run wait for room, the longest request 115-180 ms in those
    // windows against 20-30 ms in the others. Compressed bytes in flight, at
    // most this much, only while they are.
    let dstorage_staging_mb = (!very_low_ram && !user.safe_mode).then_some(128);
    if lock_sections {
        notes.push(
            "Memory: the title's pages locked in RAM as they are made (VICTORY_LOCK_SECTIONS=1): Windows does not \
             move them while the title remaps them; none locked while the PC has under 2 GB free"
                .into(),
        );
    }

    Decisions {
        gpu_tier: tier,
        low_ram,
        small_card,
        console,
        fsr,
        fsr_output,
        frame_generation,
        ray_regeneration,
        output,
        low_memory,
        mem_budget,
        lock_sections,
        dstorage_staging_mb,
        placement,
        adapter,
        notes,
        warnings,
    }
}

/// The list translators the runtime derives under `VICTORY_CPU_PLACEMENT`
/// for a CPU of `cores` alike physical cores (`placement.rs`: the fast
/// cores, at most the physical cores less 2, 2 to 8).
pub fn translators_for(cores: u32) -> u32 {
    cores.min(cores.saturating_sub(2)).clamp(2, 8)
}

/// What a row of the table sees.
pub struct Ctx<'a> {
    /// For rows that look at the hardware directly (the NVIDIA rows; the rest
    /// go by `decide`).
    pub hw: &'a HardwareInfo,
    pub user: &'a UserSettings,
    pub facts: &'a Facts,
    pub d: &'a Decisions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    Paths,
    Gpu,
    Base,
    Speed,
    Safe,
    Lighting,
    Upscaling,
    Memory,
    Cpu,
    Prebuild,
    Patches,
    Overlay,
    Input,
    Diagnostics,
}

impl Group {
    pub fn label(self) -> &'static str {
        match self {
            Self::Paths => "paths",
            Self::Gpu => "gpu",
            Self::Base => "base",
            Self::Speed => "speed",
            Self::Safe => "safe",
            Self::Lighting => "lighting",
            Self::Upscaling => "upscaling",
            Self::Memory => "memory",
            Self::Cpu => "cpu",
            Self::Prebuild => "pre-build",
            Self::Patches => "patches",
            Self::Overlay => "overlay",
            Self::Input => "input",
            Self::Diagnostics => "diag",
        }
    }
}

/// One runtime switch: when it is set and to what.
pub struct Switch {
    pub name: &'static str,
    pub group: Group,
    /// Being added on another branch; not in this runtime's sources yet.
    pub pending: bool,
    pub why: &'static str,
    pub value: fn(&Ctx) -> Option<String>,
}

fn s(v: &str) -> Option<String> {
    Some(v.to_owned())
}
fn when(c: bool, v: &str) -> Option<String> {
    c.then(|| v.to_owned())
}

/// Whether the card the runtime will use is NVIDIA's (32-lane waves).
pub fn nvidia(hw: &HardwareInfo) -> bool {
    hw.gpu().is_some_and(|g| g.vendor_id == crate::hw::VENDOR_NVIDIA)
}

/// DLSS can run: an NVIDIA card, FSR on (DLSS takes its upscalings) and the
/// Streamline folder.
fn dlss_ready(c: &Ctx) -> bool {
    nvidia(c.hw) && c.d.fsr.is_some() && c.facts.streamline_dll
}

fn dlss_framegen(c: &Ctx) -> bool {
    c.user.nvidia_dlss_framegen && dlss_ready(c)
}

macro_rules! row {
    ($name:literal, $group:ident, $why:literal, $f:expr) => {
        Switch {
            name: $name,
            group: Group::$group,
            pending: false,
            why: $why,
            value: $f,
        }
    };
    (pending $name:literal, $group:ident, $why:literal, $f:expr) => {
        Switch {
            name: $name,
            group: Group::$group,
            pending: true,
            why: $why,
            value: $f,
        }
    };
}

/// The table. Order is the order of the preview.
pub static SWITCHES: &[Switch] = &[
    // Paths.
    row!("VICTORY_GAME_DIR", Paths, "your dump's folder", |c| c
        .facts
        .paths
        .game_dir()
        .map(|p| p.display().to_string())),
    row!("VICTORY_CACHE_DIR", Paths, "cache folder you chose", |c| c
        .facts
        .paths
        .cache_dir
        .as_ref()
        .map(|p| p.display().to_string())),
    row!("VICTORY_FIDELITYFX_DIR", Paths, "FidelityFX DLL folder (FSR on)", |c| c
        .d
        .fsr
        .and(c.facts.paths.fidelityfx_dir.as_ref())
        .map(|p| p.display().to_string())),
    // GPU.
    row!("VICTORY_D3D12_ADAPTER", Gpu, "the discrete card (DXGI index)", |c| c
        .d
        .adapter
        .clone()),
    // play.ps1 and Play-VIctory.cmd base settings.
    row!("VICTORY_TEXTURE_NO_WAIT", Base, "play.ps1", |_| s("1")),
    row!("VICTORY_RELAY", Base, "play.ps1", |_| s("2")),
    row!("VICTORY_WIDE_BACK", Base, "play.ps1", |_| s("1")),
    row!("VICTORY_CARD_REHASH_RUNS", Base, "play.ps1", |_| s("1")),
    row!("VICTORY_JOIN_COPIES", Base, "play.ps1", |_| s("1")),
    row!("VICTORY_INDIRECT_WINDOW", Base, "play.ps1", |_| s("1")),
    row!("VICTORY_RELAY_COPY", Base, "play.ps1", |_| s("1")),
    row!("VICTORY_CARD_STEPS", Base, "play.ps1", |_| s("2")),
    row!("VICTORY_INDIRECT_BATCH", Base, "play.ps1", |_| s("2")),
    row!("VICTORY_MAP_THREADS", Base, "play.ps1", |_| s("1")),
    row!("VICTORY_TITLE_PRIORITIES", Base, "play.ps1", |_| s("0")),
    row!("VICTORY_CARD_AWAKE", Base, "play.ps1", |_| s("1")),
    row!("VICTORY_SHOW_AFTER", Base, "play.ps1", |_| s("1")),
    row!(
        "VICTORY_CARD_BUFFERS_MIN_KB",
        Base,
        "Play-VIctory.cmd: every title buffer on the card (GPU tier mid+)",
        |c| when(!c.user.safe_mode && c.d.gpu_tier >= GpuTier::Mid, "64")
    ),
    // Faster ways (play.ps1 without -Safe).
    row!("VICTORY_THIN", Speed, "play.ps1 (not -Safe)", |c| when(
        !c.user.safe_mode,
        "1"
    )),
    row!("VICTORY_JOIN_PARTS", Speed, "play.ps1 (not -Safe)", |c| when(
        !c.user.safe_mode,
        "8"
    )),
    row!("VICTORY_UPLOAD_AHEAD", Speed, "play.ps1 (not -Safe)", |c| when(
        !c.user.safe_mode,
        "1"
    )),
    // The late put-in compares only the 4 KiB parts the write watch names: its
    // audit (the runtime's default) found 0 pages changed outside them in
    // every line of the run of 2026-11-27 19:48 (217-319 pages a frame).
    row!(
        "VICTORY_UNDER_PARTS",
        Speed,
        "audited: 0 changes outside the parts named (not -Safe)",
        |c| when(!c.user.safe_mode, "1")
    ),
    // On in every one of the owner's runs from 2026-11-28 02:33 to 16:19; the
    // runs without them (16:41, 17:37: the extra variables lost them) had
    // the card over its budget 32 times and black textures, presents
    // waiting and new memory waiting in long frames.
    row!(
        "VICTORY_RELAY_EARLY",
        Speed,
        "the owner's runs since 2026-11-28 (not -Safe)",
        |c| when(!c.user.safe_mode, "1")
    ),
    row!(
        "VICTORY_RESIDENT_BATCH",
        Speed,
        "new memory made resident in batches: waits ~80% shorter (not -Safe)",
        |c| when(!c.user.safe_mode, "1")
    ),
    row!(
        "VICTORY_VRAM_GROW",
        Speed,
        "textures capped while the card was tight grow back (not -Safe)",
        |c| when(!c.user.safe_mode, "1")
    ),
    row!(
        "VICTORY_MAP_RANGES",
        Speed,
        "a change of mapping holds only its own ranges: a slow one no longer stops every read of title memory (the owner's runs since 2026-11-27; not -Safe)",
        |c| when(!c.user.safe_mode, "1")
    ),
    // play.ps1 -Safe.
    row!("VICTORY_UNDER_WIDE", Safe, "play.ps1 -Safe", |c| when(
        c.user.safe_mode,
        "0"
    )),
    row!("VICTORY_LAND_ECHO", Safe, "play.ps1 -Safe", |c| when(
        c.user.safe_mode,
        "0"
    )),
    // Smart lighting (on by default).
    row!(
        "VICTORY_AMBIENT",
        Lighting,
        "smart lighting: share of the light estimate",
        |c| Some(if c.user.smart_lighting { "0.8" } else { "0" }.to_owned())
    ),
    row!(
        "VICTORY_AMBIENT_SETTLE",
        Lighting,
        "smart lighting: how fast light settles indoors",
        |c| Some(if c.user.smart_lighting { "250,3" } else { "0" }.to_owned())
    ),
    row!(
        "VICTORY_AMBIENT_AIR",
        Lighting,
        "smart lighting: bound on the air's light (Play-VIctory.cmd)",
        |c| when(c.user.smart_lighting, "1.5")
    ),
    row!("VICTORY_BVH_BUILDER", Lighting, "ray tracing (experimental)", |c| when(
        c.user.ray_tracing,
        "1"
    )),
    // The ray-tracing arenas keep one CPU copy instead of two (runtime
    // docs/rt-overhaul.md: about 1.1 GB less committed memory on Series S);
    // ran in the owner's ray-tracing runs of 2026-11-30 12:44, 13:31 and
    // 13:36. `VICTORY_ARENA_ONE_SIDE=0` among the test switches turns it off.
    row!(
        "VICTORY_ARENA_ONE_SIDE",
        Lighting,
        "ray tracing: one CPU copy of its memory (about 1 GB less RAM)",
        |c| when(c.user.ray_tracing, "1")
    ),
    row!("VICTORY_FSR_RR", Lighting, "FSR Ray Regeneration (ray tracing + FSR on)", |c| when(
        c.d.ray_regeneration,
        "1"
    )),
    // Upscaling and output.
    row!("VICTORY_FSR", Upscaling, "FSR preset (monitor + GPU tier)", |c| c
        .d
        .fsr
        .map(|p| p.name().to_owned())),
    row!(
        "VICTORY_FSR_OUTPUT",
        Upscaling,
        "FSR output: the title's own 4K (below 4K its levels of detail break)",
        |c| c.d.fsr.and(c.d.fsr_output).map(|(w, h)| format!("{w}x{h}"))
    ),
    row!("VICTORY_FSR_FG", Upscaling, "FSR frame generation (not beside DLSS's)", |c| when(
        c.d.frame_generation && !dlss_framegen(c),
        "1"
    )),
    row!(
        "VICTORY_OUTPUT",
        Upscaling,
        "title output = monitor size (Series X, no FSR)",
        |c| c.d.output.map(|(w, h)| format!("{w}x{h}"))
    ),
    row!(
        "VICTORY_FRAME_INTERVAL_MS",
        Upscaling,
        "lets the title above 30 fps",
        |c| when(c.user.frame_interval_60, "16.667")
    ),
    // NVIDIA (32-lane waves): from SeggsHaver/VictorEZ, opt-in.
    row!(
        "VICTORY_WATER_LIGHT",
        Gpu,
        "NVIDIA: the water's tiled light left out (no dark tiles; darker water)",
        |c| when(c.user.nvidia_water_light_off && nvidia(c.hw), "0")
    ),
    row!(
        "VICTORY_LOOPS_WAVE",
        Gpu,
        "NVIDIA: wave64 loops taken by each 32-lane wave together (experimental)",
        |c| when(c.user.nvidia_loops_wave && nvidia(c.hw), "1")
    ),
    // NVIDIA DLSS through Streamline: from SeggsHaver/VictorEZ 3aa76c9
    // (VIctory-NVIDIA / foxhound), opt-in.
    row!("VICTORY_DLSS", Upscaling, "NVIDIA: DLSS does FSR's upscalings (FSR on, Streamline folder)", |c| when(
        c.user.nvidia_dlss && dlss_ready(c),
        "1"
    )),
    row!("VICTORY_FRAMEGEN", Upscaling, "NVIDIA: DLSS Frame Generation in place of FSR's (RTX 40+)", |c| when(
        dlss_framegen(c),
        "1"
    )),
    row!("VICTORY_STREAMLINE_DIR", Paths, "NVIDIA Streamline folder (DLSS on)", |c| ((c.user.nvidia_dlss
        || c.user.nvidia_dlss_framegen)
        && dlss_ready(c))
    .then(|| c.user.streamline_folder())
    .flatten()
    .map(|p| p.display().to_string())),
    row!(
        "VICTORY_SKIP_INTRO",
        Base,
        "startup videos hurried to their end until the world is drawn (cutscenes play)",
        |c| when(c.user.skip_intro, "1")
    ),
    // Memory.
    // Only on a card under 11 GB: it turns off the runtime's held levels
    // (`VICTORY_HELD_LEVELS`), which keep a copy of the levels the title
    // holds, show sharper levels as they stream in, and make copies smaller
    // when the card nears its budget (`crate::vram`). On the owner's 16 GB
    // card it made every copy whole (no tiled texture was ever made) and
    // none ever sharper.
    row!(
        "VICTORY_LEVELS_ON_DEMAND",
        Memory,
        "low-memory, card under 11 GB: card memory only for texture levels held",
        |c| when(c.d.low_memory && c.d.small_card, "1")
    ),
    row!(
        "VICTORY_RESIDENCY",
        Memory,
        "low-memory: RAM/commit admission budgets",
        |c| when(c.d.low_memory, "1")
    ),
    row!(
        "VICTORY_MEM_BUDGET",
        Memory,
        "RAM/VRAM budgets scaled to the PC (under 48 GB of RAM or a card under 12 GB)",
        |c| when(c.d.mem_budget, "auto")
    ),
    // VRAM before RAM on a PC under 48 GB (runtime/docs/victoryx-switches.md):
    // texture data the card holds leaves RAM, windows of title memory go to
    // the card while it has headroom, a smaller snapshot pool.
    row!(
        "VICTORY_TITLE_TRIM",
        Memory,
        "low-memory: title texture memory leaves RAM once on the card",
        |c| when(c.d.low_memory, "1")
    ),
    row!(
        "VICTORY_WINDOWS_BAR_MB",
        Memory,
        "low-memory: windows of title memory in card memory while it has room (0 on a card under 11 GB: textures need it)",
        |c| c.d.low_memory.then(|| if c.d.small_card { "0" } else { "auto" }.to_owned())
    ),
    // RAM savers of the memory review (1B, 1G): the owner's runs of
    // 2026-11-28 21:38 and 21:46 (Series S, native and quality) with both
    // had no long frame over 300 ms and the title's commit at 21 GB against
    // 26-28; the run of 21:54 without VICTORY_CARD_READONLY_DIRECT showed the
    // same texture flaws, so they are not its.
    row!(
        "VICTORY_CARD_READONLY_DIRECT",
        Memory,
        "card copies no shader writes keep no RAM twin: 0.3-0.8 GB of RAM (not -Safe)",
        |c| when(!c.user.safe_mode, "1")
    ),
    row!(
        "VICTORY_POOL_REST_FENCE",
        Memory,
        "staging pieces reused by fence: staging 0.7 -> 0.3 GB (not -Safe)",
        |c| when(!c.user.safe_mode, "1")
    ),
    row!(
        "VICTORY_DSTORAGE_STAGING_MB",
        Memory,
        "DirectStorage staging 128 MB, not the title's 32 (24 GB of RAM or more; not -Safe)",
        |c| c.d.dstorage_staging_mb.map(|mb| mb.to_string())
    ),
    row!(
        "VICTORY_LOCK_SECTIONS",
        Memory,
        "Series S on 24-48 GB of RAM: the title's pages locked in RAM (none under 2 GB free)",
        |c| when(c.d.lock_sections, "1")
    ),
    row!(
        "VICTORY_SNAPSHOT_POOL_MB",
        Memory,
        "low-memory: snapshot pool kept beside its largest buffer",
        |c| when(c.d.low_memory, "128")
    ),
    // The card's plan applied to texture blocks: no new 64 MiB block while
    // the system counts the card at or past its line (a texture is made
    // from fewer levels into the room the blocks have), none made ahead
    // while tight. Every card byte is a commit byte too.
    row!(
        "VICTORY_BLOCKS_BY_PLAN",
        Memory,
        "low-memory: no new texture block while the card is past its budget",
        |c| when(c.d.low_memory, "1")
    ),
    // Windows of title memory on a 1 MiB grid, root views' windows from
    // their ask to the cell's end: in the run of 2026-11-27 20:55 the
    // windows' 4 MiB cells held 2,868 MB, 1,710 MB of it ever asked for.
    // A/B: VICTORY_WINDOW_KB=4096 VICTORY_WINDOW_TAILS=0 in the extra
    // variables is the grid before.
    row!(
        "VICTORY_WINDOW_KB",
        Memory,
        "low-memory: windows of title memory on a 1 MiB grid",
        |c| when(c.d.low_memory, "1024")
    ),
    row!(
        "VICTORY_WINDOW_TAILS",
        Memory,
        "low-memory: a root view's window from its ask on",
        |c| when(c.d.low_memory, "1")
    ),
    // CPU.
    row!("VICTORY_CPU_PLACEMENT", Cpu, "runtime-side X3D thread placement", |c| c.d.placement.map(str::to_owned)),
    // Native pre-build.
    row!("VICTORY_PREBUILT_ONLY", Prebuild, "nothing translated or compiled while the game runs", |c| when(
        c.user.prebuilt_only,
        "1"
    )),
    row!(
        "VICTORY_PIPELINE_BOOK",
        Prebuild,
        "write down new pipelines for the next pre-build",
        |c| when(c.user.pipeline_book, "1")
    ),
    // Renderer patches (README; off by default while tested).
    row!(
        "VICTORY_PORT_CONSTANTS",
        Patches,
        "renderer patch (experimental)",
        |c| when(c.user.renderer_patches && !c.user.safe_mode, "1")
    ),
    row!(
        "VICTORY_PORT_DESCRIPTORS",
        Patches,
        "renderer patch (experimental)",
        |c| when(c.user.renderer_patches && !c.user.safe_mode, "1")
    ),
    row!("VICTORY_PORT_CBV", Patches, "renderer patch (experimental)", |c| when(
        c.user.renderer_patches && !c.user.safe_mode,
        "1"
    )),
    row!(
        "VICTORY_PORT_GUARD",
        Patches,
        "renderer patch (experimental)",
        |c| when(c.user.renderer_patches && !c.user.safe_mode, "1")
    ),
    row!("VICTORY_PORT_JOURNAL", Patches, "renderer patch (experimental)", |c| {
        when(c.user.renderer_patches && !c.user.safe_mode, "1")
    }),
    // Overlay.
    row!("VICTORY_PANEL", Overlay, "performance overlay (F3 toggles)", |c| when(
        c.user.overlay,
        "1"
    )),
    // Input.
    row!("VICTORY_KBM_GTA", Input, "GTA-style keyboard and mouse", |c| when(
        c.user.kbm_gta,
        "1"
    )),
    row!("VICTORY_MOUSE_SENS", Input, "mouse sensitivity", |c| (c.user.kbm_gta
        && (c.user.mouse_sens - 1.0).abs() > 1e-4)
        .then(|| format!("{:.2}", c.user.mouse_sens))),
    row!("VICTORY_MOUSE_INVERT_Y", Input, "invert mouse Y", |c| when(
        c.user.kbm_gta && c.user.mouse_invert_y,
        "1"
    )),
    // Diagnostics.
    row!(
        "VICTORY_D3D12_DRED",
        Diagnostics,
        "diag build (play.ps1 -Build diag)",
        |c| when(c.facts.diag_build, "light")
    ),
    row!("VICTORY_LOG", Diagnostics, "log filter you chose", |c| c
        .user
        .log_level
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)),
];

/// Variables kept from the launcher's own environment, as play.ps1 keeps
/// "where your files are"; every other inherited `VICTORY_*` is removed.
pub const KEPT_PATH_VARS: [&str; 5] = [
    "VICTORY_CONFIG",
    "VICTORY_GAME_DIR",
    "VICTORY_CACHE_DIR",
    "VICTORY_DATA_DIR",
    "VICTORY_FIDELITYFX_DIR",
];

/// Not passed to the pre-build commands (they would change what those do or are meaningless there).
pub const NOT_FOR_PREBUILD: [&str; 2] = ["VICTORY_PREBUILT_ONLY", "VICTORY_PIPELINE_BOOK"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanRow {
    pub name: String,
    pub value: String,
    pub group: &'static str,
    pub why: String,
    pub pending: bool,
}

#[derive(Clone, Debug)]
pub struct LaunchPlan {
    pub env: BTreeMap<String, String>,
    pub rows: Vec<PlanRow>,
    /// `run <exe> --console <c> --execute`.
    pub args: Vec<String>,
    pub program: Option<PathBuf>,
    pub workdir: Option<PathBuf>,
    pub console: Console,
    pub notes: Vec<String>,
    pub warnings: Vec<String>,
    pub decisions: Decisions,
}

impl LaunchPlan {
    /// The environment the pre-build commands get: the run's, minus [`NOT_FOR_PREBUILD`].
    pub fn prebuild_env(&self) -> BTreeMap<String, String> {
        self.env
            .iter()
            .filter(|(k, _)| !NOT_FOR_PREBUILD.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// The variables that change what the pre-built store holds (part of its key).
    pub fn store_env(&self) -> BTreeMap<String, String> {
        const PREFIXES: [&str; 6] = [
            "VICTORY_PORT_",
            "VICTORY_SHADER_",
            "VICTORY_HOST_",
            "VICTORY_WAVE_",
            "VICTORY_RDNA",
            "VICTORY_D3D12_ADAPTER",
        ];
        self.env
            .iter()
            .filter(|(k, _)| PREFIXES.iter().any(|p| k.starts_with(p)))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// `set NAME=value` lines plus the command, for the preview and `--print-profile`.
    pub fn preview(&self) -> String {
        let mut out = String::new();
        for r in &self.rows {
            out.push_str(&format!("{}={}\n", r.name, r.value));
        }
        out.push_str(&format!(
            "> {} {}\n",
            self.program
                .as_ref()
                .map_or("victory.exe".into(), |p| p.display().to_string()),
            self.args
                .iter()
                .map(|a| if a.contains(' ') { format!("\"{a}\"") } else { a.clone() })
                .collect::<Vec<_>>()
                .join(" ")
        ));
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
    let ctx = Ctx { hw, user, facts, d: &d };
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
                pending: sw.pending,
            });
        }
    }
    // -More: the user's own variables win.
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
                pending: false,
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
    args.push("--console".into());
    args.push(d.console.arg().into());
    args.push("--execute".into());
    let workdir = facts.paths.runtime_exe.as_deref().map(crate::settings::runtime_workdir);
    LaunchPlan {
        env,
        rows,
        args,
        // With the add-on, the copy in the isolated run folder (same working directory and env).
        program: if facts.addon.enabled {
            facts.addon.run_exe.clone()
        } else {
            facts.paths.runtime_exe.clone()
        },
        workdir,
        console: d.console,
        notes: d.notes.clone(),
        warnings: d.warnings.clone(),
        decisions: d,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hw::tests::{gpu, owner_pc};
    use crate::hw::{MemoryInfo, MonitorInfo, VENDOR_AMD, VENDOR_INTEL, VENDOR_NVIDIA, select_gpu};
    use crate::settings::Tri;

    fn facts(fsr: bool, fg: bool) -> Facts {
        Facts {
            paths: ResolvedPaths {
                game_exe: Some(PathBuf::from(r"E:\game\game_scarlett_master.exe")),
                runtime_exe: Some(PathBuf::from(r"E:\rt\target\release\victory.exe")),
                fidelityfx_dir: fsr.then(|| PathBuf::from(r"E:\ffx")),
                cache_dir: None,
            },
            fsr_upscaler_dll: fsr,
            fsr_framegen_dll: fg,
            fsr_denoiser_dll: fsr,
            streamline_dll: false,
            diag_build: false,
            addon: AddonFacts::default(),
        }
    }

    #[test]
    fn amdnr_addon_forces_frame_generation_off_and_runs_the_copy() {
        let mut hw = owner_pc();
        hw.monitor = Some(MonitorInfo {
            width: 3840,
            height: 2160,
            refresh_hz: 144,
        });
        let user = UserSettings {
            console: ConsoleChoice::SeriesX,
            frame_generation: true,
            addon_amdnr: true,
            ..Default::default()
        };
        let mut f = facts(true, true);
        f.addon = AddonFacts {
            enabled: true,
            folder_ok: true,
            run_exe: Some(PathBuf::from(r"C:\x\VictoryX\addon-run\victory.exe")),
        };
        let p = plan(&hw, &user, &f);
        assert!(env(&p, "VICTORY_FSR_FG").is_none());
        assert!(
            p.warnings
                .iter()
                .any(|w| w.contains("AMD-NR") && w.contains("swap chain"))
        );
        // Native FSR upscaling stays as it was.
        assert_eq!(env(&p, "VICTORY_FSR").as_deref(), Some("quality"));
        assert_eq!(
            p.program.as_deref(),
            Some(std::path::Path::new(r"C:\x\VictoryX\addon-run\victory.exe"))
        );
        // Same working directory as without the add-on.
        assert_eq!(p.workdir.as_deref(), Some(std::path::Path::new(r"E:\rt")));
        // Off: FG back, the normal exe.
        let p = plan(
            &hw,
            &UserSettings {
            console: ConsoleChoice::SeriesX,
                addon_amdnr: false,
                ..user
            },
            &facts(true, true),
        );
        assert_eq!(env(&p, "VICTORY_FSR_FG").as_deref(), Some("1"));
        assert_eq!(
            p.program.as_deref(),
            Some(std::path::Path::new(r"E:\rt\target\release\victory.exe"))
        );
    }

    fn env(p: &LaunchPlan, k: &str) -> Option<String> {
        p.env.get(k).cloned()
    }

    #[test]
    fn commit_left_at_launch_is_checked() {
        let ram = 32 * GIB;
        // The owner's PC: 31.9 GB of RAM and a 40 GB page file, 39.2 GB left.
        let limit = 72 * GIB;
        let w = commit_advice(ram, limit, 39 * GIB, true).unwrap();
        assert!(w.contains("needs about 40 GB"), "{w}");
        assert!(w.contains("at least 41 GB"), "{w}");
        assert!(commit_advice(ram, limit, 39 * GIB, false).is_none());
        assert!(commit_advice(ram, limit, 20 * GIB, false).unwrap().contains("at least 52 GB"));
        assert!(commit_advice(ram, 0, 0, true).is_none());
        // Warned in the plan's warnings.
        let mut hw = owner_pc();
        hw.memory.commit_limit_bytes = limit;
        hw.memory.commit_free_bytes = 10 * GIB;
        let p = plan(&hw, &UserSettings::default(), &facts(true, true));
        assert!(p.decisions.warnings.iter().any(|w| w.starts_with("Commit:")), "{:?}", p.decisions.warnings);
    }

    #[test]
    fn owner_pc_plan() {
        let hw = owner_pc();
        let p = plan(&hw, &UserSettings::default(), &facts(true, true));
        assert_eq!(p.decisions.gpu_tier, GpuTier::High);
        assert_eq!(env(&p, "VICTORY_D3D12_ADAPTER").as_deref(), Some("0"));
        // 31 GB: Series S, native (24 GB or more and a high card), with the
        // title's pages locked.
        assert_eq!(p.console, Console::SeriesS);
        assert!(p.notes.iter().any(|n| n.contains("of RAM < 32 GB")), "{:?}", p.notes);
        assert_eq!(env(&p, "VICTORY_FSR").as_deref(), Some("native"));
        assert!(env(&p, "VICTORY_FSR_OUTPUT").is_none());
        assert_eq!(env(&p, "VICTORY_LOCK_SECTIONS").as_deref(), Some("1"));
        assert_eq!(env(&p, "VICTORY_DSTORAGE_STAGING_MB").as_deref(), Some("128"));
        assert!(env(&p, "VICTORY_WS_FLOOR").is_none());
        assert_eq!(env(&p, "VICTORY_RELAY_EARLY").as_deref(), Some("1"));
        assert_eq!(env(&p, "VICTORY_RESIDENT_BATCH").as_deref(), Some("1"));
        assert_eq!(env(&p, "VICTORY_VRAM_GROW").as_deref(), Some("1"));
        assert_eq!(env(&p, "VICTORY_CARD_READONLY_DIRECT").as_deref(), Some("1"));
        assert_eq!(env(&p, "VICTORY_POOL_REST_FENCE").as_deref(), Some("1"));
        assert!(env(&p, "VICTORY_FSR_4K").is_none());
        assert_eq!(env(&p, "VICTORY_FIDELITYFX_DIR").as_deref(), Some(r"E:\ffx"));
        assert!(env(&p, "VICTORY_OUTPUT").is_none());
        assert!(
            p.notes.iter().any(|n| n.starts_with("FSR: native on Series S") && n.contains("its full size")),
            "{:?}",
            p.notes
        );
        assert!(p.notes.iter().any(|n| n.starts_with("Frame generation: display the title's own Series S output")));
        // 31 GB: low-memory tier.
        assert!(p.decisions.low_ram);
        // A 16 GB card: held levels (the runtime's default), not levels on
        // demand, whatever the RAM.
        assert!(env(&p, "VICTORY_LEVELS_ON_DEMAND").is_none());
        assert_eq!(env(&p, "VICTORY_MEM_BUDGET").as_deref(), Some("auto"));
        assert_eq!(env(&p, "VICTORY_RESIDENCY").as_deref(), Some("1"));
        // VRAM before RAM.
        assert_eq!(env(&p, "VICTORY_TITLE_TRIM").as_deref(), Some("1"));
        assert_eq!(env(&p, "VICTORY_WINDOWS_BAR_MB").as_deref(), Some("auto"));
        assert_eq!(env(&p, "VICTORY_SNAPSHOT_POOL_MB").as_deref(), Some("128"));
        assert_eq!(env(&p, "VICTORY_BLOCKS_BY_PLAN").as_deref(), Some("1"));
        assert_eq!(env(&p, "VICTORY_WINDOW_KB").as_deref(), Some("1024"));
        assert_eq!(env(&p, "VICTORY_WINDOW_TAILS").as_deref(), Some("1"));
        // V-Cache CCD on one of two CCDs.
        assert_eq!(env(&p, "VICTORY_CPU_PLACEMENT").as_deref(), Some("auto"));
        // Defaults.
        assert_eq!(env(&p, "VICTORY_AMBIENT").as_deref(), Some("0.8"));
        assert_eq!(env(&p, "VICTORY_AMBIENT_SETTLE").as_deref(), Some("250,3"));
        assert_eq!(env(&p, "VICTORY_PANEL").as_deref(), Some("1"));
        assert_eq!(env(&p, "VICTORY_PREBUILT_ONLY").as_deref(), Some("1"));
        assert!(env(&p, "VICTORY_BVH_BUILDER").is_none());
        assert!(env(&p, "VICTORY_ARENA_ONE_SIDE").is_none());
        // Frame generation is on by default where FSR and the FG DLL are.
        assert_eq!(env(&p, "VICTORY_FSR_FG").as_deref(), Some("1"));
        assert_eq!(env(&p, "VICTORY_THIN").as_deref(), Some("1"));
        assert!(env(&p, "VICTORY_UNDER_WIDE").is_none());
        // The narrowed late put-in, audited; the runtime's audit with -Safe.
        assert_eq!(env(&p, "VICTORY_UNDER_PARTS").as_deref(), Some("1"));
        assert_eq!(env(&p, "VICTORY_MAP_RANGES").as_deref(), Some("1"));
        let safe = plan(&hw, &UserSettings { safe_mode: true, ..UserSettings::default() }, &facts(true, true));
        assert!(env(&safe, "VICTORY_UNDER_PARTS").is_none());
        assert!(env(&safe, "VICTORY_MAP_RANGES").is_none());
        assert!(env(&safe, "VICTORY_RELAY_EARLY").is_none());
        assert!(env(&safe, "VICTORY_RESIDENT_BATCH").is_none());
        assert!(env(&safe, "VICTORY_CARD_READONLY_DIRECT").is_none());
        assert_eq!(
            p.args,
            vec![
                "run",
                r"E:\game\game_scarlett_master.exe",
                "--console",
                "series-s",
                "--execute"
            ]
        );
        assert_eq!(p.workdir.as_deref(), Some(std::path::Path::new(r"E:\rt")));
    }

    #[test]
    fn four_k_monitor_gets_quality_and_frame_generation_when_asked() {
        let mut hw = owner_pc();
        hw.monitor = Some(MonitorInfo {
            width: 3840,
            height: 2160,
            refresh_hz: 144,
        });
        let user = UserSettings {
            console: ConsoleChoice::SeriesX,
            frame_generation: true,
            ..Default::default()
        };
        let p = plan(&hw, &user, &facts(true, true));
        assert_eq!(env(&p, "VICTORY_FSR").as_deref(), Some("quality"));
        assert_eq!(env(&p, "VICTORY_FSR_OUTPUT").as_deref(), Some("3840x2160"));
        assert_eq!(env(&p, "VICTORY_FSR_FG").as_deref(), Some("1"));
        assert!(p.notes.iter().any(|n| n.contains("quality (2560x1440 -> 3840x2160)")));
        assert!(p.notes.iter().any(|n| n.contains("Frame generation: display 3840x2160") && n.contains("2x")));
        // FG without its DLL, or without FSR, stays off.
        let p = plan(&hw, &user, &facts(true, false));
        assert!(env(&p, "VICTORY_FSR_FG").is_none());
        let p = plan(
            &hw,
            &UserSettings {
            console: ConsoleChoice::SeriesX,
                fsr: FsrChoice::Off,
                ..user
            },
            &facts(true, true),
        );
        assert!(env(&p, "VICTORY_FSR_FG").is_none());
        assert!(env(&p, "VICTORY_FSR").is_none());
        assert!(env(&p, "VICTORY_FSR_OUTPUT").is_none());
        // Series X without FSR at 4K: output untouched.
        assert!(env(&p, "VICTORY_OUTPUT").is_none());
    }

    #[test]
    fn no_fidelityfx_means_no_fsr_and_the_title_keeps_4k() {
        let hw = owner_pc();
        let p = plan(&hw, &UserSettings::default(), &facts(false, false));
        assert!(env(&p, "VICTORY_FSR").is_none());
        assert!(env(&p, "VICTORY_FIDELITYFX_DIR").is_none());
        // Below 4K the title's levels of detail break: no VICTORY_OUTPUT.
        assert!(env(&p, "VICTORY_OUTPUT").is_none());
    }

    /// FSR outputs at the monitor's size, the nearest title mode no bigger
    /// than it; the preset stays the GPU tier's choice.
    #[test]
    fn fsr_output_follows_the_monitor() {
        assert_eq!(output_mode_for(2560, 1440), (2560, 1440));
        assert_eq!(output_mode_for(1920, 1080), (1920, 1080));
        assert_eq!(output_mode_for(3840, 2160), (3840, 2160));
        assert_eq!(output_mode_for(3440, 1440), (2560, 1440));
        assert_eq!(output_mode_for(1920, 1200), (1920, 1080));
        assert_eq!(output_mode_for(5120, 2880), (3840, 2160));
        assert_eq!(output_mode_for(1366, 768), (1280, 720));
        assert_eq!(output_mode_for(1024, 768), (1280, 720));
        // The runtime's render sizes (fsr_4k.rs).
        assert_eq!(FsrPreset::Quality.input((3840, 2160)), (2560, 1440));
        assert_eq!(FsrPreset::Balanced.input((3840, 2160)), (2258, 1270));
        assert_eq!(FsrPreset::Performance.input((3840, 2160)), (1920, 1080));
        assert_eq!(FsrPreset::Quality.input((2560, 1440)), (1706, 960));
        assert_eq!(FsrPreset::Balanced.input((2560, 1440)), (1505, 847));
        assert_eq!(FsrPreset::Performance.input((1920, 1080)), (960, 540));

        let mut hw = owner_pc();
        for (monitor, output, preset) in [
            ((3440, 1440), "3840x2160", "quality"),
            ((1920, 1080), "3840x2160", "quality"),
            ((1920, 1200), "3840x2160", "quality"),
        ] {
            hw.monitor = Some(MonitorInfo {
                width: monitor.0,
                height: monitor.1,
                refresh_hz: 60,
            });
            let p = plan(&hw, &UserSettings { console: ConsoleChoice::SeriesX, ..Default::default() }, &facts(true, true));
            assert_eq!(env(&p, "VICTORY_FSR_OUTPUT").as_deref(), Some(output), "{monitor:?}");
            assert_eq!(env(&p, "VICTORY_FSR").as_deref(), Some(preset), "{monitor:?}");
            assert!(env(&p, "VICTORY_OUTPUT").is_none());
        }
        // A preset asked for keeps the monitor's output.
        let p = plan(
            &hw,
            &UserSettings {
            console: ConsoleChoice::SeriesX,
                fsr: FsrChoice::Quality,
                ..Default::default()
            },
            &facts(true, true),
        );
        assert_eq!(env(&p, "VICTORY_FSR").as_deref(), Some("quality"));
        assert_eq!(env(&p, "VICTORY_FSR_OUTPUT").as_deref(), Some("3840x2160"));
        assert!(p.notes.iter().any(|n| n.contains("1920x1200 monitor (the title's 4K output, shrunk to it)")));
        // No monitor detected: 4K, as before.
        hw.monitor = None;
        let p = plan(
            &hw,
            &UserSettings {
            console: ConsoleChoice::SeriesX,
                fsr: FsrChoice::Quality,
                ..Default::default()
            },
            &facts(true, true),
        );
        assert_eq!(env(&p, "VICTORY_FSR_OUTPUT").as_deref(), Some("3840x2160"));
    }

    #[test]
    fn native_1440p_renders_and_outputs_1440p_with_frame_generation() {
        let hw = owner_pc();
        let user = UserSettings {
            console: ConsoleChoice::SeriesX,
            fsr: FsrChoice::Native1440,
            frame_generation: true,
            ..Default::default()
        };
        let p = plan(&hw, &user, &facts(true, true));
        assert_eq!(env(&p, "VICTORY_FSR").as_deref(), Some("native"));
        assert_eq!(env(&p, "VICTORY_FSR_OUTPUT").as_deref(), Some("2560x1440"));
        assert_eq!(env(&p, "VICTORY_FSR_FG").as_deref(), Some("1"));
        assert!(env(&p, "VICTORY_OUTPUT").is_none());
        assert_eq!(FsrPreset::Native.input((2560, 1440)), (2560, 1440));
        // Warned as below 4K; not as a render below 1440p.
        assert!(p.warnings.iter().any(|w| w.contains("Native 1440p outputs below 4K")));
        assert!(!p.warnings.iter().any(|w| w.contains("renders below 2560x1440")));
    }

    /// Native on Series S renders the title's own Series S output at its
    /// full size: no output of ours, no warning.
    #[test]
    fn native_on_series_s_renders_the_titles_own_output_whole() {
        let hw = owner_pc();
        let user = UserSettings {
            console: ConsoleChoice::SeriesS,
            fsr: FsrChoice::Native1440,
            frame_generation: true,
            ..Default::default()
        };
        let p = plan(&hw, &user, &facts(true, true));
        assert_eq!(env(&p, "VICTORY_FSR").as_deref(), Some("native"));
        assert!(env(&p, "VICTORY_FSR_OUTPUT").is_none());
        assert_eq!(env(&p, "VICTORY_FSR_FG").as_deref(), Some("1"));
        assert!(p.warnings.is_empty(), "{:?}", p.warnings);
        assert!(
            p.notes.iter().any(|n| n.starts_with("FSR: native on Series S") && n.contains("its full size")),
            "{:?}",
            p.notes
        );
    }

    /// The owner's PC forced to the Series S profile (how it is tried
    /// there): FSR quality and frame generation at the title's own Series S
    /// output, never an output of ours.
    #[test]
    fn series_s_forced_keeps_fsr_at_the_titles_own_output() {
        let hw = owner_pc();
        let user = UserSettings {
            console: ConsoleChoice::SeriesS,
            fsr: FsrChoice::Quality,
            ..Default::default()
        };
        let p = plan(&hw, &user, &facts(true, true));
        assert_eq!(p.console, Console::SeriesS);
        assert_eq!(p.args[3], "series-s");
        assert_eq!(env(&p, "VICTORY_FSR").as_deref(), Some("quality"));
        assert_eq!(env(&p, "VICTORY_FSR_FG").as_deref(), Some("1"));
        assert_eq!(env(&p, "VICTORY_FIDELITYFX_DIR").as_deref(), Some(r"E:\ffx"));
        assert!(env(&p, "VICTORY_FSR_OUTPUT").is_none());
        assert!(env(&p, "VICTORY_OUTPUT").is_none());
        assert!(p.decisions.fsr_output.is_none());
        // The owner's PC is a Series S one by its RAM now: not forced.
        assert!(!p.notes.iter().any(|n| n.contains("forced")), "{:?}", p.notes);
        assert!(
            p.notes
                .iter()
                .any(|n| n.starts_with("FSR: quality on Series S") && n.contains("never patched") && n.contains("FSR 4.1.2")),
            "{:?}",
            p.notes
        );
        assert!(p.notes.iter().any(|n| n.starts_with("Series S (low-end)") && n.contains("softer")));
        assert!(p.notes.iter().any(|n| n.starts_with("Frame generation: display the title's own Series S output")));
        assert!(p.warnings.is_empty(), "{:?}", p.warnings);
        // The 16 GB card keeps the owner's memory settings.
        assert_eq!(env(&p, "VICTORY_WINDOWS_BAR_MB").as_deref(), Some("auto"));
        assert!(env(&p, "VICTORY_LEVELS_ON_DEMAND").is_none());
        // The store key names the profile, so the pre-build runs under it.
        let key = crate::session::store_key(&hw, &facts(true, true), &p, "h");
        assert_eq!(key.console.as_deref(), Some("series-s"));
        let x = plan(&hw, &UserSettings { console: ConsoleChoice::SeriesX, ..Default::default() }, &facts(true, true));
        assert_eq!(crate::session::store_key(&hw, &facts(true, true), &x, "h").console, None);
        // A preset asked for is kept on Series S (balanced: below the console's own scale).
        let p = plan(
            &hw,
            &UserSettings {
                fsr: FsrChoice::Balanced,
                ..user.clone()
            },
            &facts(true, true),
        );
        assert_eq!(env(&p, "VICTORY_FSR").as_deref(), Some("balanced"));
        assert!(env(&p, "VICTORY_FSR_OUTPUT").is_none());
        assert!(p.notes.iter().any(|n| n.contains("below the console's 2/3")));
        // FSR off: no frame generation either.
        let p = plan(
            &hw,
            &UserSettings {
                fsr: FsrChoice::Off,
                ..user
            },
            &facts(true, true),
        );
        assert!(env(&p, "VICTORY_FSR").is_none() && env(&p, "VICTORY_FSR_FG").is_none());
    }

    /// A synthetic low-end PC: one card, `ram_gib` of RAM, a CPU of
    /// `cores` alike cores with one L3, a 1080p monitor.
    fn low_end_pc(card: GpuInfo, ram_gib: f64, cores: u32) -> HardwareInfo {
        let gpus = vec![card];
        let mut hw = owner_pc();
        hw.selected_gpu = select_gpu(&gpus);
        hw.gpus = gpus;
        hw.memory = MemoryInfo {
            total_bytes: (ram_gib * GIB as f64) as u64,
            available_bytes: (ram_gib * 0.6 * GIB as f64) as u64,
            commit_limit_bytes: 0,
            commit_free_bytes: 0,
        };
        hw.cpu = crate::hw::CpuInfo {
            name: format!("AMD Ryzen {cores}-core"),
            physical_cores: cores,
            logical_processors: cores * 2,
            l3: vec![crate::hw::L3Cache {
                size_bytes: 32 << 20,
                logical: (0..cores * 2).collect(),
            }],
        };
        hw.monitor = Some(MonitorInfo {
            width: 1920,
            height: 1080,
            refresh_hz: 60,
        });
        hw
    }

    /// RX 6600 (8 GB), 16 GB of RAM, a 6-core CPU: the target PC.
    #[test]
    fn rx6600_8gb_16gb_ram_6_cores_gets_the_low_end_profile() {
        let hw = low_end_pc(gpu(0, "AMD Radeon RX 6600", VENDOR_AMD, 0x73FF, 7.98, Some(0)), 15.9, 6);
        let p = plan(&hw, &UserSettings::default(), &facts(true, true));
        let d = &p.decisions;
        assert_eq!(d.gpu_tier, GpuTier::Low);
        assert!(d.small_card && d.low_ram);
        assert_eq!(p.console, Console::SeriesS);
        assert_eq!(p.args[2..4], ["--console", "series-s"]);
        assert!(p.notes.iter().any(|n| n.contains("Console: series-s (low-end: GPU tier low, 8.0 GB of VRAM < 11 GB)")), "{:?}", p.notes);
        // FSR (3.1 on RDNA 2) at the console's own scale, frame generation.
        assert_eq!(env(&p, "VICTORY_FSR").as_deref(), Some("quality"));
        assert!(env(&p, "VICTORY_FSR_OUTPUT").is_none());
        assert_eq!(env(&p, "VICTORY_FSR_FG").as_deref(), Some("1"));
        assert!(p.notes.iter().any(|n| n.starts_with("FSR: quality on Series S") && n.contains("FSR 3.1")));
        // Memory: budgets, VRAM before RAM but no windows on the small card.
        assert_eq!(env(&p, "VICTORY_MEM_BUDGET").as_deref(), Some("auto"));
        assert_eq!(env(&p, "VICTORY_RESIDENCY").as_deref(), Some("1"));
        assert_eq!(env(&p, "VICTORY_LEVELS_ON_DEMAND").as_deref(), Some("1"));
        assert_eq!(env(&p, "VICTORY_TITLE_TRIM").as_deref(), Some("1"));
        assert_eq!(env(&p, "VICTORY_WINDOWS_BAR_MB").as_deref(), Some("0"));
        assert_eq!(env(&p, "VICTORY_SNAPSHOT_POOL_MB").as_deref(), Some("128"));
        assert!(env(&p, "VICTORY_TEXTURE_MAX").is_none(), "the card's room caps texture sides");
        assert!(env(&p, "VICTORY_CARD_BUFFERS_MIN_KB").is_none());
        assert!(p.notes.iter().any(|n| n.starts_with("Memory: a card under 11 GB")));
        // 6 cores: the runtime's placement, for 4 list translators.
        assert_eq!(env(&p, "VICTORY_CPU_PLACEMENT").as_deref(), Some("auto"));
        assert!(p.notes.iter().any(|n| n.contains("6 cores -> 4 list translators")), "{:?}", p.notes);
        // No Series X warning about the card: the profile is Series S.
        assert!(!p.warnings.iter().any(|w| w.contains("10.5 GB")), "{:?}", p.warnings);
        // Asking for Series X here is allowed, with a warning.
        let p = plan(
            &hw,
            &UserSettings {
                console: ConsoleChoice::SeriesX,
                ..Default::default()
            },
            &facts(true, true),
        );
        assert_eq!(p.console, Console::SeriesX);
        assert!(p.warnings.iter().any(|w| w.contains("Series X asked for")));
        assert!(p.warnings.iter().any(|w| w.contains("10.5 GB")));
        // Without the FidelityFX folder: Series S without FSR.
        let p = plan(&hw, &UserSettings::default(), &facts(false, false));
        assert_eq!(p.console, Console::SeriesS);
        assert!(env(&p, "VICTORY_FSR").is_none() && env(&p, "VICTORY_FIDELITYFX_DIR").is_none());
    }

    /// RTX 3060 (12 GB): a mid card, so Series S only for the RAM.
    #[test]
    fn rtx3060_12gb_series_s_with_16gb_series_x_with_32gb() {
        let card = || gpu(0, "NVIDIA GeForce RTX 3060", VENDOR_NVIDIA, 0x2504, 11.9, Some(0));
        let hw = low_end_pc(card(), 15.9, 8);
        let p = plan(&hw, &UserSettings::default(), &facts(true, true));
        assert_eq!(p.decisions.gpu_tier, GpuTier::Mid);
        assert!(!p.decisions.small_card);
        assert_eq!(p.console, Console::SeriesS);
        assert!(p.notes.iter().any(|n| n.contains("Console: series-s (low-end: 15.9 GB of RAM < 32 GB)")), "{:?}", p.notes);
        // Under 24 GB: quality, no pages locked, the title's staging.
        assert!(env(&p, "VICTORY_LOCK_SECTIONS").is_none());
        assert!(env(&p, "VICTORY_DSTORAGE_STAGING_MB").is_none());
        assert_eq!(env(&p, "VICTORY_FSR").as_deref(), Some("quality"));
        assert!(env(&p, "VICTORY_FSR_OUTPUT").is_none());
        // A 12 GB card: no levels on demand, windows on the card while it has room.
        assert!(env(&p, "VICTORY_LEVELS_ON_DEMAND").is_none());
        assert_eq!(env(&p, "VICTORY_WINDOWS_BAR_MB").as_deref(), Some("auto"));
        assert_eq!(env(&p, "VICTORY_CARD_BUFFERS_MIN_KB").as_deref(), Some("64"));
        assert_eq!(env(&p, "VICTORY_MEM_BUDGET").as_deref(), Some("auto"));
        assert!(p.notes.iter().any(|n| n.contains("8 cores -> 6 list translators")));
        // With 32 GB less a little (what Windows reports of 32): Series S,
        // native (24 GB or more and a mid card), with pages locked.
        let hw = low_end_pc(card(), 31.9, 8);
        let p = plan(&hw, &UserSettings::default(), &facts(true, true));
        assert_eq!(p.console, Console::SeriesS);
        assert_eq!(env(&p, "VICTORY_FSR").as_deref(), Some("native"));
        assert!(env(&p, "VICTORY_FSR_OUTPUT").is_none());
        assert_eq!(env(&p, "VICTORY_LOCK_SECTIONS").as_deref(), Some("1"));
        // With 48 GB: Series X, FSR balanced at the title's own 4K, no locks.
        let hw = low_end_pc(card(), 48.0, 8);
        let p = plan(&hw, &UserSettings::default(), &facts(true, true));
        assert_eq!(p.console, Console::SeriesX);
        assert_eq!(env(&p, "VICTORY_FSR").as_deref(), Some("balanced"));
        assert_eq!(env(&p, "VICTORY_FSR_OUTPUT").as_deref(), Some("3840x2160"));
        assert!(env(&p, "VICTORY_LOCK_SECTIONS").is_none());
    }

    /// Arc A750 (8 GB) and an older generation with more memory (RTX 2080 Ti, 11 GB).
    #[test]
    fn arc_a750_and_older_generations_get_series_s() {
        let hw = low_end_pc(gpu(0, "Intel(R) Arc(TM) A750 Graphics", VENDOR_INTEL, 0x56A1, 7.9, Some(0)), 15.9, 6);
        assert!(!hw.gpu().unwrap().integrated);
        let p = plan(&hw, &UserSettings::default(), &facts(true, true));
        assert_eq!(p.decisions.gpu_tier, GpuTier::Low);
        assert_eq!(p.console, Console::SeriesS);
        assert_eq!(env(&p, "VICTORY_WINDOWS_BAR_MB").as_deref(), Some("0"));
        assert_eq!(env(&p, "VICTORY_LEVELS_ON_DEMAND").as_deref(), Some("1"));
        assert_eq!(env(&p, "VICTORY_FSR").as_deref(), Some("quality"));

        let hw = low_end_pc(gpu(0, "NVIDIA GeForce RTX 2080 Ti", VENDOR_NVIDIA, 0x1E07, 10.9, Some(0)), 31.9, 8);
        let p = plan(&hw, &UserSettings::default(), &facts(true, true));
        assert_eq!(p.decisions.gpu_tier, GpuTier::Low);
        assert_eq!(p.console, Console::SeriesS);
        assert!(p.notes.iter().any(|n| n.contains("an older generation (NVIDIA Turing)")), "{:?}", p.notes);
        // An older card with plenty of memory is still the older generation.
        let hw = low_end_pc(gpu(0, "NVIDIA TITAN RTX", VENDOR_NVIDIA, 0x1E02, 23.9, Some(0)), 64.0, 16);
        let p = plan(&hw, &UserSettings::default(), &facts(true, true));
        assert_eq!(p.console, Console::SeriesS);
        assert!(!p.decisions.low_ram && !p.decisions.small_card);
        // A 16-core CPU: no placement asked for (the runtime keeps 8 translators).
        assert!(env(&p, "VICTORY_CPU_PLACEMENT").is_none());
    }

    #[test]
    fn translator_counts_follow_the_cores() {
        assert_eq!([4, 6, 8, 12, 16].map(translators_for), [2, 4, 6, 8, 8]);
    }

    #[test]
    fn weak_gpu_gets_series_s_and_plenty_of_ram_no_low_memory() {
        let gpus = vec![gpu(
            0,
            "NVIDIA GeForce RTX 3060 Ti",
            VENDOR_NVIDIA,
            0x2489,
            8.0,
            Some(0),
        )];
        let mut hw = owner_pc();
        hw.selected_gpu = select_gpu(&gpus);
        hw.gpus = gpus;
        hw.memory = MemoryInfo {
            total_bytes: 64 * GIB,
            available_bytes: 50 * GIB,
            ..Default::default()
        };
        hw.cpu.l3.truncate(1);
        hw.cpu.name = "Intel(R) Core(TM) i9-12900K".into();
        let p = plan(&hw, &UserSettings::default(), &facts(true, true));
        assert_eq!(p.decisions.gpu_tier, GpuTier::Low);
        assert_eq!(p.console, Console::SeriesS);
        // FSR at the title's own Series S output.
        assert_eq!(env(&p, "VICTORY_FSR").as_deref(), Some("quality"));
        assert!(env(&p, "VICTORY_FSR_OUTPUT").is_none());
        assert!(!p.decisions.low_ram);
        assert!(env(&p, "VICTORY_LEVELS_ON_DEMAND").is_none());
        // The runtime's own rule: a card under a 12 GB budget gets the budgets.
        assert_eq!(env(&p, "VICTORY_MEM_BUDGET").as_deref(), Some("auto"));
        assert!(p.notes.iter().any(|n| n.starts_with("Memory budgets: on for the card")));
        assert!(env(&p, "VICTORY_CPU_PLACEMENT").is_none());
        assert!(env(&p, "VICTORY_CARD_BUFFERS_MIN_KB").is_none());
        assert!(env(&p, "VICTORY_TITLE_TRIM").is_none());
        assert!(env(&p, "VICTORY_WINDOWS_BAR_MB").is_none());
        assert!(env(&p, "VICTORY_SNAPSHOT_POOL_MB").is_none());
        assert!(env(&p, "VICTORY_BLOCKS_BY_PLAN").is_none());
        assert!(env(&p, "VICTORY_WINDOW_KB").is_none());
        // The same 8 GB card with little RAM: levels on demand.
        hw.memory = MemoryInfo {
            total_bytes: 32 * GIB,
            available_bytes: 20 * GIB,
            ..Default::default()
        };
        let p = plan(&hw, &UserSettings::default(), &facts(true, true));
        assert!(p.decisions.low_ram);
        assert_eq!(env(&p, "VICTORY_LEVELS_ON_DEMAND").as_deref(), Some("1"));
    }

    #[test]
    fn rdna3_24gb_with_4k_monitor() {
        let gpus = vec![gpu(0, "AMD Radeon RX 7900 XTX", VENDOR_AMD, 0x744C, 23.9, Some(0))];
        let mut hw = owner_pc();
        hw.selected_gpu = select_gpu(&gpus);
        hw.gpus = gpus;
        hw.monitor = Some(MonitorInfo {
            width: 3840,
            height: 2160,
            refresh_hz: 60,
        });
        let p = plan(&hw, &UserSettings { console: ConsoleChoice::SeriesX, ..Default::default() }, &facts(true, false));
        assert_eq!(p.decisions.gpu_tier, GpuTier::High);
        assert_eq!(env(&p, "VICTORY_FSR").as_deref(), Some("quality"));
        assert!(!hw.gpu().unwrap().family.fsr4_eligible());
    }

    #[test]
    fn ray_regeneration_only_with_ray_tracing_fsr_and_its_dll() {
        let hw = owner_pc();
        let user = UserSettings {
            ray_tracing: true,
            ray_regeneration: true,
            ..Default::default()
        };
        let p = plan(&hw, &user, &facts(true, true));
        assert_eq!(env(&p, "VICTORY_FSR_RR").as_deref(), Some("1"));
        assert_eq!(env(&p, "VICTORY_BVH_BUILDER").as_deref(), Some("1"));
        assert_eq!(env(&p, "VICTORY_ARENA_ONE_SIDE").as_deref(), Some("1"));
        assert!(!p.store_env().contains_key("VICTORY_ARENA_ONE_SIDE"));
        // Off by default, even with ray tracing on.
        let p = plan(
            &hw,
            &UserSettings {
                ray_regeneration: false,
                ..user.clone()
            },
            &facts(true, true),
        );
        assert!(env(&p, "VICTORY_FSR_RR").is_none());
        // Without ray tracing it is not set (and the launcher hides it).
        let p = plan(
            &hw,
            &UserSettings {
                ray_tracing: false,
                ..user.clone()
            },
            &facts(true, true),
        );
        assert!(env(&p, "VICTORY_FSR_RR").is_none());
        // Without the denoiser DLL, or without FSR: off, with a warning.
        let mut f = facts(true, true);
        f.fsr_denoiser_dll = false;
        let p = plan(&hw, &user, &f);
        assert!(env(&p, "VICTORY_FSR_RR").is_none());
        assert!(p.warnings.iter().any(|w| w.contains("amd_fidelityfx_denoiser_dx12.dll")));
        let p = plan(
            &hw,
            &UserSettings {
                fsr: FsrChoice::Off,
                ..user
            },
            &facts(true, true),
        );
        assert!(env(&p, "VICTORY_FSR_RR").is_none());
        assert!(p.warnings.iter().any(|w| w.contains("Ray Regeneration needs FSR")));
    }

    #[test]
    fn safe_mode_matches_play_ps1() {
        let p = plan(
            &owner_pc(),
            &UserSettings {
                safe_mode: true,
                renderer_patches: true,
                ..Default::default()
            },
            &facts(true, true),
        );
        assert_eq!(env(&p, "VICTORY_UNDER_WIDE").as_deref(), Some("0"));
        assert_eq!(env(&p, "VICTORY_LAND_ECHO").as_deref(), Some("0"));
        for k in [
            "VICTORY_THIN",
            "VICTORY_JOIN_PARTS",
            "VICTORY_UPLOAD_AHEAD",
            "VICTORY_PORT_CBV",
        ] {
            assert!(env(&p, k).is_none(), "{k}");
        }
    }

    #[test]
    fn nvidia_rows_only_on_an_nvidia_card() {
        let user = UserSettings { nvidia_water_light_off: true, nvidia_loops_wave: true, ..Default::default() };
        // The owner's AMD card: neither, whatever the settings say.
        let p = plan(&owner_pc(), &user, &facts(true, true));
        assert!(env(&p, "VICTORY_WATER_LIGHT").is_none());
        assert!(env(&p, "VICTORY_LOOPS_WAVE").is_none());
        let hw = low_end_pc(gpu(0, "NVIDIA GeForce RTX 4070", VENDOR_NVIDIA, 0x2786, 11.9, Some(0)), 31.9, 8);
        let p = plan(&hw, &user, &facts(true, true));
        assert_eq!(env(&p, "VICTORY_WATER_LIGHT").as_deref(), Some("0"));
        assert_eq!(env(&p, "VICTORY_LOOPS_WAVE").as_deref(), Some("1"));
        // Off by default on NVIDIA too.
        let p = plan(&hw, &UserSettings::default(), &facts(true, true));
        assert!(env(&p, "VICTORY_WATER_LIGHT").is_none());
        assert!(env(&p, "VICTORY_LOOPS_WAVE").is_none());
    }

    #[test]
    fn dlss_rows_only_on_an_nvidia_card_with_fsr_and_streamline() {
        let user = UserSettings {
            nvidia_dlss: true,
            nvidia_dlss_framegen: true,
            streamline_dir: Some(PathBuf::from(r"E:\sl\bin\x64")),
            ..Default::default()
        };
        let with_sl = Facts { streamline_dll: true, ..facts(true, true) };
        let dlss_vars = ["VICTORY_DLSS", "VICTORY_FRAMEGEN", "VICTORY_STREAMLINE_DIR"];
        // The owner's AMD card: none of them, whatever the settings say.
        let p = plan(&owner_pc(), &user, &with_sl);
        assert!(dlss_vars.iter().all(|v| env(&p, v).is_none()));
        let hw = low_end_pc(gpu(0, "NVIDIA GeForce RTX 4070", VENDOR_NVIDIA, 0x2786, 11.9, Some(0)), 31.9, 8);
        let p = plan(&hw, &user, &with_sl);
        assert_eq!(env(&p, "VICTORY_DLSS").as_deref(), Some("1"));
        assert_eq!(env(&p, "VICTORY_FRAMEGEN").as_deref(), Some("1"));
        assert_eq!(env(&p, "VICTORY_STREAMLINE_DIR").as_deref(), Some(r"E:\sl\bin\x64"));
        // One frame generation: FSR's is not asked beside DLSS's.
        assert!(env(&p, "VICTORY_FSR_FG").is_none());
        // Upscaling alone keeps FSR's frame generation.
        let alone = UserSettings { nvidia_dlss_framegen: false, ..user.clone() };
        let p = plan(&hw, &alone, &with_sl);
        assert_eq!(env(&p, "VICTORY_DLSS").as_deref(), Some("1"));
        assert!(env(&p, "VICTORY_FRAMEGEN").is_none());
        // No Streamline folder: off, with a warning.
        let p = plan(&hw, &user, &facts(true, true));
        assert!(dlss_vars.iter().all(|v| env(&p, v).is_none()));
        assert!(p.warnings.iter().any(|w| w.contains("Streamline")), "{:?}", p.warnings);
        // Off by default on NVIDIA too.
        let p = plan(&hw, &UserSettings::default(), &with_sl);
        assert!(dlss_vars.iter().all(|v| env(&p, v).is_none()));
    }

    #[test]
    fn toggles() {
        let user = UserSettings {
            smart_lighting: false,
            ray_tracing: true,
            overlay: false,
            kbm_gta: true,
            mouse_sens: 1.75,
            mouse_invert_y: true,
            frame_interval_60: true,
            prebuilt_only: false,
            low_memory: Tri::Off,
            mem_budget: Tri::On,
            cpu_placement: PlacementChoice::Off,
            adapter_override: Some("NVIDIA".into()),
            ..Default::default()
        };
        let p = plan(&owner_pc(), &user, &facts(true, true));
        assert_eq!(env(&p, "VICTORY_AMBIENT").as_deref(), Some("0"));
        assert_eq!(env(&p, "VICTORY_AMBIENT_SETTLE").as_deref(), Some("0"));
        assert!(env(&p, "VICTORY_AMBIENT_AIR").is_none());
        assert_eq!(env(&p, "VICTORY_BVH_BUILDER").as_deref(), Some("1"));
        assert!(env(&p, "VICTORY_PANEL").is_none());
        assert_eq!(env(&p, "VICTORY_KBM_GTA").as_deref(), Some("1"));
        assert_eq!(env(&p, "VICTORY_MOUSE_SENS").as_deref(), Some("1.75"));
        assert_eq!(env(&p, "VICTORY_MOUSE_INVERT_Y").as_deref(), Some("1"));
        assert_eq!(env(&p, "VICTORY_FRAME_INTERVAL_MS").as_deref(), Some("16.667"));
        assert!(env(&p, "VICTORY_PREBUILT_ONLY").is_none());
        assert!(env(&p, "VICTORY_LEVELS_ON_DEMAND").is_none());
        assert_eq!(env(&p, "VICTORY_MEM_BUDGET").as_deref(), Some("auto"));
        assert_eq!(env(&p, "VICTORY_CPU_PLACEMENT").as_deref(), Some("off"));
        assert_eq!(env(&p, "VICTORY_D3D12_ADAPTER").as_deref(), Some("NVIDIA"));
    }

    #[test]
    fn extra_env_wins_and_prebuild_env_drops_run_only_switches() {
        let mut user = UserSettings::default();
        user.extra_env.insert("VICTORY_PANEL".into(), "0".into());
        user.extra_env.insert("VICTORY_TEXTURE_STORE".into(), "1".into());
        let p = plan(&owner_pc(), &user, &facts(true, true));
        assert_eq!(env(&p, "VICTORY_PANEL").as_deref(), Some("0"));
        assert_eq!(env(&p, "VICTORY_TEXTURE_STORE").as_deref(), Some("1"));
        let pre = p.prebuild_env();
        assert!(!pre.contains_key("VICTORY_PREBUILT_ONLY"));
        assert!(!pre.contains_key("VICTORY_PIPELINE_BOOK"));
        assert!(pre.contains_key("VICTORY_D3D12_ADAPTER"));
        assert!(p.store_env().contains_key("VICTORY_D3D12_ADAPTER"));
    }

    #[test]
    fn diag_build_requests_dred() {
        let mut f = facts(false, false);
        f.diag_build = true;
        let p = plan(&owner_pc(), &UserSettings::default(), &f);
        assert_eq!(env(&p, "VICTORY_D3D12_DRED").as_deref(), Some("light"));
    }

    #[test]
    fn table_names_are_unique_and_well_formed() {
        let mut seen = std::collections::HashSet::new();
        for s in SWITCHES {
            assert!(s.name.starts_with("VICTORY_"), "{}", s.name);
            assert!(
                s.name
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            );
            assert!(seen.insert(s.name), "duplicate {}", s.name);
        }
    }

    /// Never invent runtime switches: every non-pending name must appear in
    /// the runtime's sources (skipped when they are not beside this crate).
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
        let mut missing = Vec::new();
        for s in SWITCHES.iter().filter(|s| !s.pending) {
            if !text.contains(&format!("\"{}\"", s.name)) {
                missing.push(s.name);
            }
        }
        assert!(missing.is_empty(), "not in the runtime: {missing:?}");
        // Pending ones are reported, so that the marker can be dropped once they land.
        for s in SWITCHES.iter().filter(|s| s.pending) {
            if text.contains(&format!("\"{}\"", s.name)) {
                eprintln!("{} has landed in the runtime: drop its `pending` marker", s.name);
            }
        }
    }
}
