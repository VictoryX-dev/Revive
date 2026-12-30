//! "Recommended for my PC": the picture settings this PC's card should start from, and what
//! about this PC needs a look before the game runs well.

use crate::hw::{
    GpuFamily, GpuInfo, HardwareInfo, VENDOR_AMD, VENDOR_INTEL, VENDOR_NVIDIA, is_strix_halo, sizing_memory,
};

const GIB: f64 = (1u64 << 30) as f64;

/// The card's own memory in GiB (0: no card found).
fn vram_gib(hw: &HardwareInfo) -> f64 {
    hw.gpu().map_or(0.0, |g| g.dedicated_vram as f64 / GIB)
}

fn vendor(hw: &HardwareInfo) -> u32 {
    hw.gpu().map_or(0, |g| g.vendor_id)
}

/// The game settings to start from: (key, value) in the settings file's words.
pub fn settings(hw: &HardwareInfo, series_s: bool) -> Vec<(&'static str, &'static str)> {
    let vram = usable_vram_gib(hw);
    let v = vendor(hw);
    let nvidia = v == VENDOR_NVIDIA && nvidia_supports_dlss(hw);
    let amd = v == VENDOR_AMD;
    let intel = v == VENDOR_INTEL;
    let upscaler = if nvidia {
        "dlss"
    } else if intel {
        "xess"
    } else {
        "fsr"
    };
    let frame_gen = if nvidia {
        "dlss"
    } else if intel {
        "xefg"
    } else {
        "fsr"
    };
    let mut out = vec![
        ("upscaler", upscaler),
        ("upscaler_mode", upscaler_mode_for_card(hw, vram)),
        ("frame_generation", "off"),
        ("frame_generator", frame_gen),
        ("texture_detail", texture_detail_for_vram(vram)),
    ];
    if v == VENDOR_NVIDIA {
        out.push(("ray_reconstruction", "off"));
        out.push(("reflex", "on"));
    }
    if amd {
        out.push(("ray_regeneration", "off"));
        out.push(("antilag2", ANTI_LAG_2));
    }
    // The Series S profile's "low" global illumination flickers.
    if series_s {
        out.push(("global_illumination_quality", "medium"));
    }
    out
}

/// The card's usable memory in GiB (0: no card found).
fn usable_vram_gib(hw: &HardwareInfo) -> f64 {
    hw.gpu().map_or(0.0, |g| sizing_memory(g) as f64 / GIB)
}

fn texture_detail_for_vram(vram: f64) -> &'static str {
    if vram > 0.0 && vram < 5.0 {
        "2 levels down"
    } else if vram > 0.0 && vram <= 8.5 {
        "1 level down"
    } else {
        "full"
    }
}

fn upscaler_mode_for_card(hw: &HardwareInfo, vram: f64) -> &'static str {
    let four_k = hw.monitor.as_ref().is_some_and(|m| m.width >= 3200);
    if four_k || (vram > 0.0 && vram <= 8.5) {
        "balanced"
    } else {
        "quality"
    }
}

/// Whether this NVIDIA card supports DLSS (excludes GTX / MX cards without Tensor cores).
pub(crate) fn nvidia_supports_dlss(hw: &HardwareInfo) -> bool {
    hw.gpu().is_some_and(|g| {
        let name = g.name.to_ascii_lowercase();
        g.vendor_id == VENDOR_NVIDIA && !name.contains("gtx") && !name.contains("mx")
    })
}

/// Monitor output size matching an offered `resolution` choice in `SETTINGS`, capped to
/// `1920x1080` on `< 12 GiB` cards, else `"default"`.
pub fn seed_resolution(hw: &HardwareInfo) -> &'static str {
    let Some(m) = hw.monitor.as_ref().filter(|m| m.width > 0 && m.height > 0) else {
        return "default";
    };
    let small_vram = hw
        .gpu()
        .is_some_and(|g| sizing_memory(g) > 0 && sizing_memory(g) < crate::profile::SERIES_X_VRAM_BYTES);
    if small_vram && (m.width > 1920 || m.height > 1080) {
        return "1920x1080";
    }
    let Some(res_setting) = crate::gamesettings::SETTINGS.iter().find(|s| s.key == "resolution") else {
        return "default";
    };
    let target = format!("{}x{}", m.width, m.height);
    res_setting
        .choices
        .iter()
        .find(|c| c.text.eq_ignore_ascii_case(&target))
        .map_or("default", |c| c.text)
}

/// Complete out-of-the-box `settings.ini` defaults tailored to this PC's GPU vendor, VRAM,
/// monitor, console profile, and currently installed upscaler DLLs.
pub fn vendor_seed_settings(
    hw: &HardwareInfo,
    facts: &crate::profile::Facts,
    series_s: bool,
) -> Vec<(&'static str, &'static str)> {
    let vram = usable_vram_gib(hw);
    let fsr_ready = facts.fsr_loader && facts.fsr_upscaler;
    let dlss_ready = facts.dlss && nvidia_supports_dlss(hw);
    let (upscaler, frame_generator, reflex, antilag2) = match vendor(hw) {
        VENDOR_NVIDIA => (
            if dlss_ready {
                "dlss"
            } else if fsr_ready {
                "fsr"
            } else {
                "default"
            },
            if dlss_ready { "dlss" } else { "fsr" },
            "on",
            ANTI_LAG_2,
        ),
        VENDOR_AMD => (
            if fsr_ready { "fsr" } else { "default" },
            "fsr",
            "off",
            ANTI_LAG_2,
        ),
        VENDOR_INTEL => (
            if facts.xess {
                "xess"
            } else if fsr_ready {
                "fsr"
            } else {
                "default"
            },
            if facts.xess_fg { "xefg" } else { "fsr" },
            "off",
            ANTI_LAG_2,
        ),
        _ => (
            if fsr_ready { "fsr" } else { "default" },
            "fsr",
            "off",
            ANTI_LAG_2,
        ),
    };
    vec![
        ("resolution", seed_resolution(hw)),
        ("upscaler", upscaler),
        ("upscaler_mode", upscaler_mode_for_card(hw, vram)),
        ("frame_generation", "off"),
        ("frame_generator", frame_generator),
        ("ray_reconstruction", "off"),
        ("ray_regeneration", "off"),
        ("reflex", reflex),
        ("antilag2", antilag2),
        ("texture_detail", texture_detail_for_vram(vram)),
        (
            "global_illumination_quality",
            if series_s { "medium" } else { "default" },
        ),
    ]
}

/// The "Best" preset: the picture that measured best for looks and frame rate together on
/// an RX 9070 XT at 2560x1440 (2026-12-08, warm runs, the bench's seven windows): FSR Ultra
/// Quality 48.3 fps, 1 % low 31.6 against Quality's 49.8 / 33.2 and Native's 41.3 / 26.3, with a
/// light sharpening; frame generation lowered the 1 % lows (19 against 33) and stays off.
/// Textures one or two levels down only on cards with limited memory; Reflex on NVIDIA,
/// Anti-Lag 2 off on AMD ([`ANTI_LAG_2`]).
pub fn best(hw: &HardwareInfo) -> Vec<(&'static str, &'static str)> {
    let vram = usable_vram_gib(hw);
    let v = vendor(hw);
    let nvidia = v == VENDOR_NVIDIA && nvidia_supports_dlss(hw);
    let amd = v == VENDOR_AMD;
    let intel = v == VENDOR_INTEL;
    let upscaler = if nvidia {
        "dlss"
    } else if intel {
        "xess"
    } else {
        "fsr"
    };
    let frame_gen = if nvidia {
        "dlss"
    } else if intel {
        "xefg"
    } else {
        "fsr"
    };
    let mut out = vec![
        ("upscaler", upscaler),
        ("upscaler_mode", "ultra quality"),
        ("upscaler_sharpening", "0.3"),
        ("frame_generation", "off"),
        ("frame_generator", frame_gen),
        ("texture_detail", texture_detail_for_vram(vram)),
    ];
    if v == VENDOR_NVIDIA {
        out.push(("ray_reconstruction", "off"));
        out.push(("reflex", "on"));
    }
    if amd {
        out.push(("ray_regeneration", "off"));
        out.push(("antilag2", ANTI_LAG_2));
    }
    out
}

/// Anti-Lag 2 in both presets: off, and said, so a preset applied over an earlier one that
/// turned it on turns it off again. On an RX 9070 XT it lowered the frame rate and made the
/// streaming hitches bigger: it drains the GPU's queue, so a slow CPU frame has no queued frame
/// in front of it, and the title's tick, submit and present run on three threads a tick or two
/// apart, which its timing from `Update` to `Present` does not expect. It stays an option on the
/// Game settings page for whoever wants the lower latency.
const ANTI_LAG_2: &str = "off";

/// The button's hover text: what it will set, for this PC.
pub fn explain(hw: &HardwareInfo) -> String {
    let card = hw.gpu().map_or("no card found".to_owned(), |g| {
        format!("{} ({:.0} GB)", g.name, vram_gib(hw))
    });
    let list = settings(hw, false)
        .iter()
        .map(|(k, v)| format!("{k} = {v}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "For {card}: {list}; the console and stream budget on auto, a 60 fps cap. Frame generation is left as it \
         is. The settings change as unsaved on the Settings page and are kept at the next Play (or Save there)."
    )
}

/// What about this PC needs a look: one line each.
pub fn pc_warnings(hw: &HardwareInfo) -> Vec<String> {
    let mut out = Vec::new();
    let ram = hw.memory.total_bytes as f64 / GIB;
    let commit = hw.memory.commit_limit_bytes as f64 / GIB;
    if ram > 0.0 && ram <= 24.5 && commit > 0.0 && commit < 48.0 {
        out.push(format!(
            "Windows' page file is small for this game: {ram:.0} GB of memory and {commit:.0} GB in all with the page \
             file. Loading can fail or crash. Set the page file to System managed, or to at least 32 GB \
             (System > About > Advanced system settings > Performance > Advanced > Virtual memory)."
        ));
    }
    if let Some(g) = hw.gpu() {
        let n = g.name.to_ascii_lowercase();
        let no_mesh = match g.vendor_id {
            // Not the RDNA 2 parts whose names say nothing of it: the Steam Deck's ("AMD Custom GPU
            // 0405") with a large carve-out, and Navi 24 workstation cards ("PRO W6400").
            VENDOR_AMD => {
                g.family == GpuFamily::AmdOther
                    && !g.integrated
                    && !matches!(g.device_id, 0x163F | 0x1435 | 0x7420..=0x743F)
            }
            VENDOR_NVIDIA => ["gtx 10", "gtx 9", "gtx 7", "titan x"].iter().any(|s| n.contains(s)),
            _ => false,
        };
        if no_mesh {
            out.push(format!(
                "{} has no mesh shaders (AMD RX 5000 and older, NVIDIA GTX 10 and older): the game needs them and \
                 will not run on it.",
                g.name
            ));
        }
    }
    out
}

/// What "Tune for this PC" proposes ([`auto_tune`]). `fps` is a cap, never a promise.
#[allow(dead_code)] // The web launcher's; the egui launcher shares this file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoTune {
    /// Game settings, as (key, value) in the settings file's words.
    pub settings: Vec<(&'static str, &'static str)>,
    /// Use the lighter Series S profile on constrained hardware.
    pub series_s: bool,
    /// The frame-rate cap (the launcher's own option, so not in `settings`).
    pub fps: u32,
    /// Why, one line each, with anything the player gives up.
    pub reasons: Vec<String>,
}

/// How much the card is asked to draw. Ordered: a later one is stronger.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Tier {
    /// Integrated, unknown, without mesh shaders, or no card at all.
    Minimal,
    /// A small or old discrete card.
    Low,
    /// 1080p at 1:1 with a low cap.
    Entry,
    /// 1080p at 1:1.
    Mid,
    /// 1440p at 1:1: the RX 9070 XT's class, the one that was measured.
    High,
}

/// The first four-digit model number in a card's name, and the letters right after it
/// ("RX 7600M XT": 7600, "m"). Skip an attached RX prefix or workstation letter ("PRO W7900").
fn model(name: &str) -> (u32, String) {
    name.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .find_map(|w| {
            let w = w
                .strip_prefix("rx")
                .or_else(|| w.strip_prefix(|c: char| c.is_ascii_alphabetic()))
                .unwrap_or(w);
            let digits = w.bytes().take_while(u8::is_ascii_digit).count();
            (digits == 4).then(|| (w[..4].parse().unwrap_or(0), w[4..].to_owned()))
        })
        .unwrap_or_default()
}

/// An Arc card's number, and whether it is a laptop's ("A770M": 770, true; "Pro B50": 50, false).
/// None for the ones inside a processor: "Arc(TM) Graphics", "Arc(TM) 140V GPU (16GB)".
fn arc_model(name: &str) -> Option<(u32, bool)> {
    name.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .find_map(|w| {
            let w = w.strip_prefix(|c: char| c.is_ascii_alphabetic())?;
            let digits = w.trim_end_matches('m');
            let number = digits.parse::<u32>().ok()?;
            matches!(digits.len(), 2 | 3).then_some((number, digits != w))
        })
}

fn tier(g: &GpuInfo) -> Tier {
    use GpuFamily::*;
    if g.software {
        return Tier::Minimal;
    }
    let name = g.name.to_ascii_lowercase();
    if is_strix_halo(g.vendor_id, g.device_id, &g.name) {
        // The 8040S has half the 8050S's compute units.
        return if name.contains("8040s") { Tier::Low } else { Tier::Entry };
    }
    // Every RTX card has mesh shaders, also one whose series is not known here.
    let other_rtx = g.family == NvidiaOther && name.contains("rtx");
    if g.integrated
        || g.uma
        || (matches!(g.family, AmdOther | NvidiaOther | IntelOther | Microsoft | Unknown) && !other_rtx)
    {
        return Tier::Minimal;
    }
    let vram = sizing_memory(g) as f64 / GIB;
    if g.family == IntelArc {
        return match arc_model(&g.name) {
            // Inside the processor, whatever memory it reports.
            None => Tier::Minimal,
            _ if vram < 7.0 => Tier::Low,
            // The smaller laptop cards, and the Pro A60 and B50, have half a large chip or less.
            Some((number, laptop)) if (laptop && number < 770) || number == 50 || name.contains(" a60") => Tier::Low,
            Some(_) => Tier::Entry,
        };
    }
    // The GTX 16 cards are Turing without ray-tracing hardware.
    if vram < 7.0 || name.contains("gtx") {
        return Tier::Low;
    }
    let (number, suffix) = model(&g.name);
    let ti = suffix.starts_with("ti") || name.contains(" ti");
    // A laptop's card is slower than the desktop one of the same number.
    let laptop = name.contains("laptop")
        || name.contains("max-q")
        || name.contains("mobile")
        || (g.vendor_id == VENDOR_AMD && matches!(suffix.as_str(), "m" | "s"));
    // NVIDIA's workstation cards count differently from the GeForce ones: an RTX 4500 Ada is no
    // RTX 4080, and a Quadro RTX 5000 is a Turing card.
    let workstation = g.vendor_id == VENDOR_NVIDIA
        && !name.contains("geforce")
        && ["quadro", " ada", "rtx pro", "rtx a"].iter().any(|s| name.contains(s));
    if workstation {
        return match number {
            _ if name.contains("quadro") => Tier::Entry,
            6000 if g.family != NvidiaAmpere && !laptop && vram >= 15.0 => Tier::High,
            4500.. if !laptop => Tier::Mid,
            3000.. => Tier::Entry,
            _ => Tier::Low,
        };
    }
    // The smallest chips stay small with 8 GB (RX 6500 XT, RX 7400, RTX 3050, RTX 5050 Laptop).
    let small = match g.family {
        AmdRdna2 => (6300..6600).contains(&number),
        AmdRdna3 => (7300..7600).contains(&number),
        NvidiaAmpere => number == 3050,
        _ => g.vendor_id == VENDOR_NVIDIA && laptop && number % 100 == 50,
    };
    if small {
        return Tier::Low;
    }
    // Memory alone says little about speed: an RTX 4060 Ti and an RX 9060 XT also come with 16 GB.
    let high = vram >= 15.0
        && match g.family {
            // The Radeon AI PRO R9700 is the RX 9070 XT's chip; the R9600D is cut down.
            AmdRdna4 => matches!(number, 9070..=9099 | 9700..),
            NvidiaAda => number >= 4080 || (number == 4070 && ti),
            NvidiaBlackwell => number >= 5080 || (number == 5070 && ti),
            _ => false,
        };
    let mid = match g.family {
        AmdRdna4 => number >= 9060,
        AmdRdna3 => number >= 7700,
        AmdRdna2 => number >= 6800,
        NvidiaAmpere => number >= 3070,
        NvidiaAda => number >= 4070,
        NvidiaBlackwell => number >= 5070,
        _ => false,
    };
    match (high, mid, laptop) {
        (true, _, false) => Tier::High,
        (true, _, true) | (_, true, false) => Tier::Mid,
        _ => Tier::Entry,
    }
}

/// The 16:9 sizes of the game's `resolution` setting that tuning picks from, largest first.
/// 4K is not among them: at 1:1 it ran at 18 fps on an RX 9070 XT.
const SIZES: [(u32, u32, &str); 4] = [
    (2560, 1440, "2560x1440"),
    (1920, 1080, "1920x1080"),
    (1664, 936, "1664x936"),
    (1280, 720, "1280x720"),
];

/// The upscaler whose DLLs are installed and that this card runs; its maker's own first.
fn installed_upscaler(hw: &HardwareInfo, facts: &crate::profile::Facts) -> Option<&'static str> {
    let rtx = hw
        .gpu()
        .is_some_and(|g| g.vendor_id == VENDOR_NVIDIA && g.name.to_ascii_lowercase().contains("rtx"));
    if rtx && facts.dlss {
        Some("dlss")
    } else if vendor(hw) == VENDOR_INTEL && facts.xess {
        Some("xess")
    } else if facts.fsr_loader && facts.fsr_upscaler {
        Some("fsr")
    } else if facts.xess {
        Some("xess")
    } else {
        None
    }
}

/// "Tune for this PC": a start for this card, processor, memory, screen and installed upscaler
/// DLLs. Every picture is drawn at 1:1 where the card is likely to hold it, no frame is generated,
/// and whatever is drawn smaller is said in `reasons`.
///
/// Prefer the Series X preset on high-end hardware. Keep Series S available
/// for smaller cards. The tiers are estimates based on a single measured PC.
#[allow(dead_code)] // The web launcher's; the egui launcher shares this file.
pub fn auto_tune(hw: &HardwareInfo, facts: &crate::profile::Facts) -> AutoTune {
    let gpu = hw.gpu();
    let tier = gpu.map_or(Tier::Minimal, tier);
    let memory = gpu.map_or(0.0, |g| sizing_memory(g) as f64 / GIB);
    let ram = hw.memory.total_bytes as f64 / GIB;
    // Windows reports a 16 GB PC as a little under 16. 0: not known.
    let low_ram = ram > 0.0 && ram < 15.0;
    let series_s = tier != Tier::High || low_ram;
    let mut reasons = Vec::new();

    reasons.push(match gpu {
        Some(g) => format!(
            "{} ({}, {}). {}",
            g.name,
            g.family.label(),
            if g.integrated && memory < 1.0 {
                "shares the PC's memory".to_owned()
            } else {
                format!("{memory:.0} GB usable")
            },
            if series_s {
                "Series S reduces the rendering and memory load."
            } else {
                "Series X keeps the full console preset on this class of GPU."
            }
        ),
        None => "No graphics card was found: the lightest settings, as Series S.".to_owned(),
    });

    // Output: the largest size that fits both the screen and the card. A turned screen counts by
    // its long side.
    let screen = hw
        .monitor
        .as_ref()
        .filter(|m| m.width > 0 && m.height > 0)
        .map(|m| (m.width.max(m.height), m.width.min(m.height)));
    let (screen_w, screen_h) = screen.unwrap_or((1920, 1080));
    let limit = if tier == Tier::High { 2560 } else { 1920 };
    let (width, height, size) = SIZES
        .into_iter()
        .find(|&(w, h, _)| w <= limit && w <= screen_w && h <= screen_h)
        .unwrap_or(SIZES[SIZES.len() - 1]);
    match screen {
        None => reasons.push(format!("The screen's size is not known: {size}.")),
        Some((w, h)) if (w, h) != (width, height) => {
            let larger_fits = |lw: u32, lh: u32| width < lw && w >= lw && h >= lh;
            reasons.push(if w < width || h < height {
                format!("Output is {size}, the smallest size used here, on a {w}x{h} screen.")
            } else if larger_fits(3840, 2160) || larger_fits(2560, 1440) {
                format!("Output is {size}, not the screen's {w}x{h}, to keep the load down.")
            } else {
                format!("Output is {size}, the largest 16:9 size used here that fits the {w}x{h} screen.")
            });
        }
        Some(_) => reasons.push(format!("Output is {size}, the screen's own size.")),
    }

    // Render size.
    let upscaler = installed_upscaler(hw, facts);
    let (mode, scale) = match tier {
        Tier::Low if height > 720 => ("quality", 2.0 / 3.0),
        Tier::Minimal if height > 720 => ("performance", 0.5),
        Tier::Minimal => ("quality", 2.0 / 3.0),
        _ => ("native", 1.0),
    };
    let mut settings = vec![("resolution", size), ("upscaler", upscaler.unwrap_or("off"))];
    let drawn = |scale: f64| format!("{:.0}x{:.0}", f64::from(width) * scale, f64::from(height) * scale);
    if let Some(u) = upscaler {
        settings.push(("upscaler_mode", mode));
        let label = match u {
            "dlss" => "DLSS",
            "xess" => "XeSS",
            _ => "FSR",
        };
        reasons.push(if mode == "native" {
            format!("{label} Native draws at 1:1 ({size}) and only smooths edges: no upscaling.")
        } else {
            format!(
                "Reduced render scale: {label} {mode} draws at about {} and upscales to {size}, because this card is \
                 unlikely to hold 1:1.",
                drawn(scale)
            )
        });
    } else {
        reasons.push(format!(
            "Reduced render scale: no upscaler DLLs for this card are installed, so the game's own draws at about {} \
             (two thirds) and upscales to {size}. Install FSR, or your card maker's upscaler, and tune again to \
             change this.",
            drawn(2.0 / 3.0)
        ));
    }

    settings.push(("frame_generation", "off"));
    reasons.push("Frame generation is off: every frame is a real one.".to_owned());

    let textures = if memory < 5.0 {
        "2 levels down"
    } else if memory < 9.0 || low_ram {
        "1 level down"
    } else {
        "full"
    };
    settings.push(("texture_detail", textures));
    if textures != "full" {
        reasons.push(format!("Textures {textures}, to fit this PC's memory."));
    }
    // The Series S profile's "low" global illumination flickers.
    settings.push(("global_illumination_quality", if series_s { "medium" } else { "default" }));
    if series_s {
        reasons.push("Medium global illumination avoids flicker on the Series S low setting.".to_owned());
    } else {
        reasons.push("Global illumination follows the Series X preset.".to_owned());
    }
    match vendor(hw) {
        VENDOR_NVIDIA => settings.extend([("ray_reconstruction", "off"), ("reflex", "on")]),
        VENDOR_AMD => settings.extend([("ray_regeneration", "off"), ("antilag2", ANTI_LAG_2)]),
        _ => {}
    }

    // The cap. 40 paces evenly only on a fast screen.
    let refresh = hw.monitor.as_ref().map_or(0, |m| m.refresh_hz);
    let mut fps = match tier {
        Tier::High | Tier::Mid => 60,
        Tier::Entry if refresh >= 100 => 40,
        _ => 30,
    };
    let cores = hw.cpu.physical_cores;
    if cores > 0 && cores < 6 && fps > 30 {
        fps = 30;
        reasons.push(format!(
            "The processor has {cores} cores: capped at 30 fps for even pacing."
        ));
    }
    if low_ram {
        fps = 30;
        reasons.push(format!(
            "{ram:.0} GB of usable RAM is below the 16 GB minimum: capped at 30 fps; loading may still hitch."
        ));
    }
    // A 60 Hz screen may report 59.
    if refresh > 0 && refresh < 55 && fps > 30 {
        fps = 30;
        reasons.push(format!("The screen runs at {refresh} Hz: capped at 30 fps."));
    }
    let measured = gpu
        .is_some_and(|g| g.family == GpuFamily::AmdRdna4 && g.name.to_ascii_lowercase().contains("9070 xt"))
        && upscaler == Some("fsr")
        && size == "2560x1440"
        && fps == 60;
    reasons.push(if measured && !series_s {
        "The 60 fps cap is a target. Series X measured 51–58 fps on an RX 9070 XT and Ryzen 9 9950X3D. A steady 60 fps is not guaranteed."
            .to_owned()
    } else {
        format!("Estimated cap of {fps} fps. Actual frame rates vary by scene and are not guaranteed.")
    });
    reasons.extend(pc_warnings(hw));

    AutoTune {
        settings,
        series_s,
        fps,
        reasons,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hw::tests::{gpu, owner_pc};

    #[test]
    fn amd_gets_fsr_and_anti_lag_off() {
        let hw = owner_pc();
        for s in [settings(&hw, false), best(&hw)] {
            assert!(s.contains(&("upscaler", "fsr")));
            assert!(s.contains(&("ray_regeneration", "off")));
            assert!(s.contains(&("antilag2", "off")));
            assert!(!s.iter().any(|(k, _)| *k == "reflex"));
        }
    }

    #[test]
    fn a_small_page_file_and_an_old_card_are_said() {
        let mut hw = owner_pc();
        hw.memory.total_bytes = 16 << 30;
        hw.memory.commit_limit_bytes = 24 << 30;
        hw.gpus = vec![gpu(0, "AMD Radeon RX 5700 XT", VENDOR_AMD, 0x731F, 8.0, Some(0))];
        hw.selected_gpu = Some(0);
        let w = pc_warnings(&hw);
        assert_eq!(w.len(), 2, "{w:?}");
        hw.memory.commit_limit_bytes = 64 << 30;
        hw.gpus = vec![gpu(0, "AMD Radeon RX 7800 XT", VENDOR_AMD, 0x747E, 16.0, Some(0))];
        assert!(pc_warnings(&hw).is_empty());
    }

    #[test]
    fn strix_halo_is_never_said_to_lack_mesh_shaders() {
        let mut hw = owner_pc();
        hw.memory.commit_limit_bytes = 64 << 30;
        // Even where it looks discrete (a 16 GB carveout).
        let mut strix = gpu(0, "AMD Radeon(TM) 8060S Graphics", VENDOR_AMD, 0x1586, 16.0, Some(0));
        strix.integrated = false;
        hw.gpus = vec![strix];
        hw.selected_gpu = Some(0);
        assert!(pc_warnings(&hw).is_empty(), "{:?}", pc_warnings(&hw));
    }

    use crate::hw::tests::apu;
    use crate::profile::Facts;

    fn all_dlls() -> Facts {
        Facts {
            fsr_loader: true,
            fsr_upscaler: true,
            dlss: true,
            xess: true,
            ..Default::default()
        }
    }

    fn fsr_only() -> Facts {
        Facts {
            fsr_loader: true,
            fsr_upscaler: true,
            ..Default::default()
        }
    }

    fn pc(card: GpuInfo) -> HardwareInfo {
        let mut hw = owner_pc();
        hw.memory.commit_limit_bytes = 64 << 30;
        hw.gpus = vec![card];
        hw.selected_gpu = Some(0);
        hw
    }

    fn card(name: &str, vendor: u32, device: u32, vram: f64) -> HardwareInfo {
        pc(gpu(0, name, vendor, device, vram, Some(0)))
    }

    fn get(t: &AutoTune, key: &str) -> Option<&'static str> {
        t.settings.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
    }

    fn says(t: &AutoTune, text: &str) -> bool {
        t.reasons.iter().any(|r| r.contains(text))
    }

    #[test]
    fn tune_gives_the_measured_pc_its_measured_settings() {
        let t = auto_tune(&owner_pc(), &fsr_only());
        assert_eq!(
            t.settings,
            [
                ("resolution", "2560x1440"),
                ("upscaler", "fsr"),
                ("upscaler_mode", "native"),
                ("frame_generation", "off"),
                ("texture_detail", "full"),
                ("global_illumination_quality", "default"),
                ("ray_regeneration", "off"),
                ("antilag2", "off"),
            ]
        );
        assert!(!t.series_s);
        assert_eq!(t.fps, 60);
        assert!(says(&t, "Series X measured"));
        assert!(says(&t, "not guaranteed"));
        assert!(!says(&t, "Reduced render scale"));
        assert_eq!(t, auto_tune(&owner_pc(), &fsr_only()));
    }

    #[test]
    fn tune_recognizes_an_attached_rx_prefix_without_bypassing_vram_checks() {
        let hw = card("AMD Radeon RX9070 XT", VENDOR_AMD, 0x7550, 15.9);
        let t = auto_tune(&hw, &fsr_only());
        assert_eq!(t.settings, auto_tune(&owner_pc(), &fsr_only()).settings);
        assert!(!t.series_s);
        assert_eq!(t.fps, 60);

        let gre = card("AMD Radeon RX9070 GRE", VENDOR_AMD, 0x7550, 11.9);
        assert_eq!(tier(gre.gpu().unwrap()), Tier::Mid);
        assert!(auto_tune(&gre, &fsr_only()).series_s);
    }

    #[test]
    fn tune_offers_1440p_on_4k_and_ultrawide_screens() {
        let mut hw = owner_pc();
        for (w, h) in [(3840, 2160), (3440, 1440), (5120, 1440), (1440, 2560)] {
            let m = hw.monitor.as_mut().unwrap();
            (m.width, m.height) = (w, h);
            let t = auto_tune(&hw, &fsr_only());
            assert_eq!(get(&t, "resolution"), Some("2560x1440"), "{w}x{h}");
            assert_eq!(get(&t, "upscaler_mode"), Some("native"));
        }
    }

    #[test]
    fn tune_never_goes_over_the_screen() {
        let mut hw = owner_pc();
        for (w, h, want) in [
            (1920, 1200, "1920x1080"),
            (1920, 1080, "1920x1080"),
            (1680, 1050, "1664x936"),
            (1366, 768, "1280x720"),
            (800, 600, "1280x720"), // the game has no smaller size
            (0, 0, "1920x1080"),
        ] {
            let m = hw.monitor.as_mut().unwrap();
            (m.width, m.height) = (w, h);
            assert_eq!(get(&auto_tune(&hw, &fsr_only()), "resolution"), Some(want), "{w}x{h}");
        }
        hw.monitor = None;
        let t = auto_tune(&hw, &fsr_only());
        assert_eq!(get(&t, "resolution"), Some("1920x1080"));
        assert!(says(&t, "not known"));
    }

    #[test]
    fn tune_goes_by_the_card_not_its_memory_alone() {
        for (name, vendor, device, vram, want) in [
            ("AMD Radeon RX 9070 XT", VENDOR_AMD, 0x7550, 15.9, Tier::High),
            ("AMD Radeon RX 9060 XT", VENDOR_AMD, 0x7590, 15.9, Tier::Mid),
            ("AMD Radeon RX 7900 XTX", VENDOR_AMD, 0x744C, 23.9, Tier::Mid),
            ("AMD Radeon RX 7600", VENDOR_AMD, 0x7480, 7.98, Tier::Entry),
            ("AMD Radeon RX 7700S", VENDOR_AMD, 0x7480, 7.98, Tier::Entry),
            ("AMD Radeon RX 6500 XT", VENDOR_AMD, 0x743F, 3.98, Tier::Low),
            ("AMD Radeon RX 5700 XT", VENDOR_AMD, 0x731F, 7.98, Tier::Minimal),
            ("NVIDIA GeForce RTX 5090", VENDOR_NVIDIA, 0x2B85, 31.5, Tier::High),
            ("NVIDIA GeForce RTX 5070 Ti", VENDOR_NVIDIA, 0x2C05, 15.9, Tier::High),
            (
                "NVIDIA GeForce RTX 4090 Laptop GPU",
                VENDOR_NVIDIA,
                0x2757,
                15.9,
                Tier::Mid,
            ),
            ("NVIDIA GeForce RTX 4070", VENDOR_NVIDIA, 0x2786, 11.9, Tier::Mid),
            (
                "NVIDIA GeForce RTX 4070 Laptop GPU",
                VENDOR_NVIDIA,
                0x2820,
                7.98,
                Tier::Entry,
            ),
            ("NVIDIA GeForce RTX 4060 Ti", VENDOR_NVIDIA, 0x2805, 15.9, Tier::Entry),
            ("NVIDIA GeForce RTX 2060", VENDOR_NVIDIA, 0x1F08, 5.9, Tier::Low),
            ("NVIDIA GeForce GTX 1650", VENDOR_NVIDIA, 0x1F82, 3.9, Tier::Low),
            ("NVIDIA GeForce GTX 1080 Ti", VENDOR_NVIDIA, 0x1B06, 10.9, Tier::Minimal),
            (
                "Intel(R) Arc(TM) B580 Graphics",
                VENDOR_INTEL,
                0xE20B,
                11.9,
                Tier::Entry,
            ),
            ("Intel(R) Arc(TM) A380 Graphics", VENDOR_INTEL, 0x56A5, 5.9, Tier::Low),
            ("Intel(R) Arc(TM) Graphics", VENDOR_INTEL, 0x7D55, 0.1, Tier::Minimal),
            ("Intel(R) UHD Graphics 770", VENDOR_INTEL, 0x4680, 0.1, Tier::Minimal),
        ] {
            assert_eq!(tier(&gpu(0, name, vendor, device, vram, Some(0))), want, "{name}");
        }
        assert_eq!(
            tier(&apu("AMD Radeon(TM) 8060S Graphics", 0x1586, 16384, 16384, true)),
            Tier::Entry
        );
        assert_eq!(
            tier(&apu("AMD Radeon(TM) 780M Graphics", 0x15BF, 4096, 12288, true)),
            Tier::Minimal
        );
    }

    #[test]
    fn tune_reads_real_device_names() {
        for (name, vendor, device, vram, want) in [
            // NVIDIA desktop: 16 GB cards report a little less.
            ("NVIDIA GeForce RTX 4080 SUPER", VENDOR_NVIDIA, 0x2702, 15.7, Tier::High),
            ("NVIDIA GeForce RTX 4070 Ti SUPER", VENDOR_NVIDIA, 0x2705, 15.7, Tier::High),
            ("NVIDIA GeForce RTX 4070 Ti", VENDOR_NVIDIA, 0x2782, 11.7, Tier::Mid),
            ("NVIDIA GeForce RTX 5060 Ti", VENDOR_NVIDIA, 0x2D04, 15.7, Tier::Entry),
            ("NVIDIA GeForce RTX 3080", VENDOR_NVIDIA, 0x2206, 9.8, Tier::Mid),
            ("NVIDIA GeForce RTX 3050", VENDOR_NVIDIA, 0x2507, 7.8, Tier::Low),
            ("NVIDIA TITAN RTX", VENDOR_NVIDIA, 0x1E02, 23.7, Tier::Entry),
            ("NVIDIA GeForce MX450", VENDOR_NVIDIA, 0x1F97, 1.9, Tier::Minimal),
            // NVIDIA laptops.
            ("NVIDIA GeForce RTX 5080 Laptop GPU", VENDOR_NVIDIA, 0x2C59, 15.7, Tier::Mid),
            ("NVIDIA GeForce RTX 5070 Ti Laptop GPU", VENDOR_NVIDIA, 0x2F58, 11.7, Tier::Entry),
            ("NVIDIA GeForce RTX 5050 Laptop GPU", VENDOR_NVIDIA, 0x2D98, 7.8, Tier::Low),
            ("NVIDIA GeForce RTX 4050 Laptop GPU", VENDOR_NVIDIA, 0x28A1, 5.8, Tier::Low),
            ("NVIDIA GeForce RTX 3080 Ti Laptop GPU", VENDOR_NVIDIA, 0x2420, 15.8, Tier::Entry),
            ("NVIDIA GeForce RTX 2080 with Max-Q Design", VENDOR_NVIDIA, 0x1E90, 7.8, Tier::Entry),
            // NVIDIA workstation: other numbers than GeForce.
            ("NVIDIA RTX PRO 6000 Blackwell Workstation Edition", VENDOR_NVIDIA, 0x2BB1, 94.0, Tier::High),
            ("NVIDIA RTX 6000 Ada Generation", VENDOR_NVIDIA, 0x26B1, 47.5, Tier::High),
            ("NVIDIA RTX 4500 Ada Generation", VENDOR_NVIDIA, 0x27B1, 23.5, Tier::Mid),
            ("NVIDIA RTX 5000 Ada Generation Laptop GPU", VENDOR_NVIDIA, 0x2770, 15.7, Tier::Entry),
            ("NVIDIA RTX 2000 Ada Generation", VENDOR_NVIDIA, 0x28B0, 15.7, Tier::Low),
            ("NVIDIA RTX A6000", VENDOR_NVIDIA, 0x2230, 47.5, Tier::Mid),
            ("NVIDIA RTX A2000 12GB", VENDOR_NVIDIA, 0x2571, 11.7, Tier::Low),
            ("Quadro RTX 5000", VENDOR_NVIDIA, 0x1EB0, 15.8, Tier::Entry),
            // AMD.
            ("AMD Radeon RX 9070", VENDOR_AMD, 0x7550, 15.9, Tier::High),
            ("AMD Radeon RX 9070 GRE", VENDOR_AMD, 0x7550, 11.9, Tier::Mid),
            ("AMD Radeon AI PRO R9700", VENDOR_AMD, 0x7551, 31.9, Tier::High),
            ("AMD Radeon AI PRO R9600D", VENDOR_AMD, 0x7551, 31.9, Tier::Mid),
            ("AMD Radeon PRO W7900", VENDOR_AMD, 0x7448, 47.9, Tier::Mid),
            ("AMD Radeon RX 7900M", VENDOR_AMD, 0x744C, 15.9, Tier::Entry),
            ("AMD Radeon RX 7600M XT", VENDOR_AMD, 0x7480, 7.98, Tier::Entry),
            ("AMD Radeon RX 7400", VENDOR_AMD, 0x7480, 7.98, Tier::Low),
            ("AMD Radeon RX 6850M XT", VENDOR_AMD, 0x73DF, 11.9, Tier::Entry),
            ("AMD Radeon RX 6500 XT", VENDOR_AMD, 0x743F, 7.98, Tier::Low),
            ("AMD Radeon(TM) 890M Graphics", VENDOR_AMD, 0x150E, 7.9, Tier::Minimal),
            // Intel: a processor's Arc may come with a memory size in its name.
            ("Intel(R) Arc(TM) A750 Graphics", VENDOR_INTEL, 0x56A1, 7.9, Tier::Entry),
            ("Intel(R) Arc(TM) A770M Graphics", VENDOR_INTEL, 0x5690, 15.9, Tier::Entry),
            ("Intel(R) Arc(TM) A550M Graphics", VENDOR_INTEL, 0x5692, 7.9, Tier::Low),
            ("Intel(R) Arc(TM) Pro B60 Graphics", VENDOR_INTEL, 0xE211, 23.9, Tier::Entry),
            ("Intel(R) Arc(TM) Pro B50 Graphics", VENDOR_INTEL, 0xE212, 15.9, Tier::Low),
            ("Intel(R) Arc(TM) Pro A60 Graphics", VENDOR_INTEL, 0x56B3, 11.9, Tier::Low),
            ("Intel(R) Arc(TM) 140V GPU (16GB)", VENDOR_INTEL, 0x64A0, 0.1, Tier::Minimal),
            ("Intel(R) Arc(TM) 140V GPU (16GB)", VENDOR_INTEL, 0x64A0, 8.0, Tier::Minimal),
            ("Intel(R) Arc(TM) B390 GPU", VENDOR_INTEL, 0xB080, 0.1, Tier::Minimal),
        ] {
            assert_eq!(tier(&gpu(0, name, vendor, device, vram, Some(0))), want, "{name}");
        }
        assert_eq!(
            tier(&apu("AMD Radeon(TM) 8040S Graphics", 0x1586, 8192, 16384, true)),
            Tier::Low
        );
    }

    #[test]
    fn tune_goes_by_the_selected_card_of_several() {
        let tuned = |gpus: Vec<GpuInfo>| {
            let mut hw = owner_pc();
            hw.selected_gpu = crate::hw::select_gpu(&gpus);
            hw.gpus = gpus;
            auto_tune(&hw, &all_dlls())
        };
        let laptop = gpu(1, "NVIDIA GeForce RTX 4070 Laptop GPU", VENDOR_NVIDIA, 0x2820, 7.8, Some(0));
        for igpu in [
            gpu(0, "Intel(R) UHD Graphics", VENDOR_INTEL, 0x9A60, 0.1, Some(1)),
            gpu(0, "Intel(R) Arc(TM) 140T GPU (16GB)", VENDOR_INTEL, 0x7D51, 0.1, Some(1)),
            // More memory set aside than the discrete card has.
            gpu(0, "AMD Radeon(TM) 780M Graphics", VENDOR_AMD, 0x15BF, 16.0, Some(1)),
        ] {
            let t = tuned(vec![igpu, laptop.clone()]);
            assert_eq!(t, tuned(vec![laptop.clone()]));
            assert_eq!(get(&t, "upscaler"), Some("dlss"));
            assert_eq!(get(&t, "antilag2"), None);
            assert!(says(&t, "RTX 4070 Laptop GPU"));
        }
        // The owner's integrated card, listed first, changes nothing.
        let mut gpus = owner_pc().gpus;
        gpus.swap(0, 1);
        assert_eq!(tuned(gpus), auto_tune(&owner_pc(), &all_dlls()));
    }

    #[test]
    fn tune_says_why_the_output_is_not_the_screens() {
        let mut hw = owner_pc();
        for (w, h, want) in [
            (2560, 1440, "the screen's own size"),
            (3840, 2160, "to keep the load down"),
            (3440, 1440, "the largest 16:9 size"),
            (2560, 1080, "the largest 16:9 size"),
            (1920, 1200, "the largest 16:9 size"),
            (800, 600, "the smallest size"),
        ] {
            let m = hw.monitor.as_mut().unwrap();
            (m.width, m.height) = (w, h);
            assert!(says(&auto_tune(&hw, &fsr_only()), want), "{w}x{h}");
        }
        // A 1440p screen on a card kept at 1080p.
        let t = auto_tune(&card("AMD Radeon RX 7600", VENDOR_AMD, 0x7480, 7.98), &fsr_only());
        assert!(says(&t, "to keep the load down"));
        let t = auto_tune(&card("Intel(R) UHD Graphics 770", VENDOR_INTEL, 0x4680, 0.1), &fsr_only());
        assert!(says(&t, "shares the PC's memory") && !says(&t, "0 GB usable"));
    }

    #[test]
    fn rdna_2_parts_without_a_series_name_are_not_called_too_old() {
        for (name, device) in [("AMD Custom GPU 0405", 0x163F), ("AMD Radeon PRO W6400", 0x7422)] {
            let hw = card(name, VENDOR_AMD, device, 4.0);
            assert!(pc_warnings(&hw).is_empty(), "{name}: {:?}", pc_warnings(&hw));
        }
    }

    #[test]
    fn tune_takes_an_installed_upscaler_the_card_runs() {
        let nvidia = card("NVIDIA GeForce RTX 4070", VENDOR_NVIDIA, 0x2786, 11.9);
        let gtx = card("NVIDIA GeForce GTX 1660", VENDOR_NVIDIA, 0x2184, 5.9);
        let intel = card("Intel(R) Arc(TM) B580 Graphics", VENDOR_INTEL, 0xE20B, 11.9);
        let up = |hw: &HardwareInfo, f: &Facts| get(&auto_tune(hw, f), "upscaler");
        assert_eq!(up(&nvidia, &all_dlls()), Some("dlss"));
        assert_eq!(up(&nvidia, &fsr_only()), Some("fsr"));
        assert_eq!(up(&gtx, &all_dlls()), Some("fsr"));
        assert_eq!(up(&intel, &all_dlls()), Some("xess"));
        assert_eq!(up(&intel, &fsr_only()), Some("fsr"));
        assert_eq!(up(&owner_pc(), &all_dlls()), Some("fsr"));
        let xess = Facts {
            xess: true,
            ..Default::default()
        };
        assert_eq!(up(&owner_pc(), &xess), Some("xess"));
        let dlss = Facts {
            dlss: true,
            ..Default::default()
        };
        assert_eq!(up(&owner_pc(), &dlss), Some("off"));
        // Half of FSR is none.
        let loader = Facts {
            fsr_loader: true,
            ..Default::default()
        };
        assert_eq!(up(&owner_pc(), &loader), Some("off"));
    }

    #[test]
    fn tune_says_when_there_is_no_upscaler_for_a_native_picture() {
        let t = auto_tune(&owner_pc(), &Facts::default());
        assert_eq!(get(&t, "upscaler"), Some("off"));
        assert_eq!(get(&t, "upscaler_mode"), None);
        assert!(says(&t, "Reduced render scale"));
        assert!(says(&t, "1707x960"));
        assert!(!says(&t, "1:1"));
        assert!(!says(&t, "Series X measured"));
    }

    #[test]
    fn tune_is_careful_on_small_cards_and_says_it_scales() {
        let t = auto_tune(
            &card("NVIDIA GeForce RTX 2060", VENDOR_NVIDIA, 0x1F08, 5.9),
            &all_dlls(),
        );
        assert_eq!(get(&t, "resolution"), Some("1920x1080"));
        assert_eq!(get(&t, "upscaler_mode"), Some("quality"));
        assert_eq!(get(&t, "texture_detail"), Some("1 level down"));
        assert_eq!(t.fps, 30);
        assert!(says(&t, "Reduced render scale") && says(&t, "1280x720"));

        let t = auto_tune(
            &card("Intel(R) UHD Graphics 770", VENDOR_INTEL, 0x4680, 0.1),
            &all_dlls(),
        );
        assert_eq!(get(&t, "upscaler_mode"), Some("performance"));
        assert_eq!(get(&t, "texture_detail"), Some("2 levels down"));
        assert_eq!(t.fps, 30);
        assert!(says(&t, "960x540"));

        // An 8 GB card keeps 1:1, with lighter textures.
        let t = auto_tune(&card("AMD Radeon RX 7600", VENDOR_AMD, 0x7480, 7.98), &fsr_only());
        assert_eq!(get(&t, "upscaler_mode"), Some("native"));
        assert_eq!(get(&t, "texture_detail"), Some("1 level down"));
    }

    #[test]
    fn tune_caps_by_card_screen_processor_and_ram() {
        let entry = card("Intel(R) Arc(TM) B580 Graphics", VENDOR_INTEL, 0xE20B, 11.9);
        assert_eq!(auto_tune(&entry, &all_dlls()).fps, 40);
        let mut hw = entry;
        hw.monitor.as_mut().unwrap().refresh_hz = 60;
        assert_eq!(auto_tune(&hw, &all_dlls()).fps, 30);

        for (hz, want) in [(0, 60), (48, 30), (59, 60), (240, 60)] {
            let mut hw = owner_pc();
            hw.monitor.as_mut().unwrap().refresh_hz = hz;
            assert_eq!(auto_tune(&hw, &fsr_only()).fps, want, "{hz} Hz");
        }
        for (cores, want) in [(0, 60), (4, 30), (6, 60)] {
            let mut hw = owner_pc();
            hw.cpu.physical_cores = cores;
            assert_eq!(auto_tune(&hw, &fsr_only()).fps, want, "{cores} cores");
        }

        let mut hw = owner_pc();
        hw.memory.total_bytes = 12 << 30;
        let t = auto_tune(&hw, &fsr_only());
        assert_eq!((t.fps, get(&t, "texture_detail")), (30, Some("1 level down")));
        assert!(says(&t, "below the 16 GB minimum"));
        assert!(t.series_s);
        hw.memory.total_bytes = (15.7 * GIB) as u64;
        assert_eq!(auto_tune(&hw, &fsr_only()).fps, 60);
    }

    #[test]
    fn tune_without_a_card_or_with_one_the_game_cannot_use() {
        let mut hw = owner_pc();
        hw.gpus.clear();
        hw.selected_gpu = None;
        let t = auto_tune(&hw, &fsr_only());
        assert!(says(&t, "No graphics card was found"));
        assert_eq!(t.fps, 30);
        let t = auto_tune(&card("AMD Radeon RX 5700 XT", VENDOR_AMD, 0x731F, 7.98), &fsr_only());
        assert!(says(&t, "no mesh shaders"));
    }

    #[test]
    fn tune_uses_only_settings_the_game_has() {
        let cards = [
            owner_pc(),
            card("NVIDIA GeForce RTX 5090", VENDOR_NVIDIA, 0x2B85, 31.5),
            card("NVIDIA GeForce GTX 1650", VENDOR_NVIDIA, 0x1F82, 3.9),
            card("Intel(R) Arc(TM) B580 Graphics", VENDOR_INTEL, 0xE20B, 11.9),
            card("Intel(R) UHD Graphics 770", VENDOR_INTEL, 0x4680, 0.1),
        ];
        for hw in &cards {
            for facts in [Facts::default(), fsr_only(), all_dlls()] {
                let t = auto_tune(hw, &facts);
                for (i, (k, v)) in t.settings.iter().enumerate() {
                    let s = crate::gamesettings::SETTINGS
                        .iter()
                        .find(|s| s.key == *k)
                        .unwrap_or_else(|| panic!("no setting {k}"));
                    assert!(crate::gamesettings::parse_value(s, v).is_some(), "{k} = {v}");
                    assert!(!t.settings[..i].iter().any(|(other, _)| other == k), "{k} twice");
                }
                assert_eq!(get(&t, "frame_generation"), Some("off"));
                assert_eq!(get(&t, "global_illumination_quality"), Some(if t.series_s { "medium" } else { "default" }));
                assert!(says(&t, "guarantee"));
                assert_eq!(t.series_s, tier(hw.gpu().unwrap()) != Tier::High);
                let scaled = get(&t, "upscaler_mode") != Some("native");
                assert_eq!(scaled, says(&t, "Reduced render scale"));
                let v = vendor(hw);
                assert_eq!(get(&t, "reflex").is_some(), v == VENDOR_NVIDIA);
                assert_eq!(get(&t, "ray_reconstruction").is_some(), v == VENDOR_NVIDIA);
                assert_eq!(get(&t, "ray_regeneration").is_some(), v == VENDOR_AMD);
                assert_eq!(get(&t, "antilag2").is_some(), v == VENDOR_AMD);
            }
        }
    }

    #[test]
    fn vendor_seed_settings_cover_all_three_vendors_and_dll_states() {
        let mut nv = card("NVIDIA GeForce RTX 4080", VENDOR_NVIDIA, 0x2704, 15.9);
        nv.monitor = Some(crate::hw::MonitorInfo {
            width: 3440,
            height: 1440,
            refresh_hz: 144,
        });
        let s_dlss = vendor_seed_settings(&nv, &all_dlls(), false);
        assert!(s_dlss.contains(&("resolution", "3440x1440")));
        assert!(s_dlss.contains(&("upscaler", "dlss")));
        assert!(s_dlss.contains(&("upscaler_mode", "balanced")));
        assert!(s_dlss.contains(&("frame_generation", "off")));
        assert!(s_dlss.contains(&("frame_generator", "dlss")));
        assert!(s_dlss.contains(&("ray_reconstruction", "off")));
        assert!(s_dlss.contains(&("ray_regeneration", "off")));
        assert!(s_dlss.contains(&("reflex", "on")));
        assert!(s_dlss.contains(&("antilag2", "off")));
        assert!(s_dlss.contains(&("texture_detail", "full")));
        assert!(s_dlss.contains(&("global_illumination_quality", "default")));

        // NVIDIA before DLSS is installed falls back to FSR cleanly.
        let s_no_dlss = vendor_seed_settings(&nv, &fsr_only(), false);
        assert!(s_no_dlss.contains(&("upscaler", "fsr")));
        assert!(s_no_dlss.contains(&("frame_generator", "fsr")));
        assert!(s_no_dlss.contains(&("reflex", "on")));

        // AMD RDNA 4 at 2560x1440.
        let amd = owner_pc();
        let s_amd = vendor_seed_settings(&amd, &fsr_only(), false);
        assert!(s_amd.contains(&("resolution", "2560x1440")));
        assert!(s_amd.contains(&("upscaler", "fsr")));
        assert!(s_amd.contains(&("upscaler_mode", "quality")));
        assert!(s_amd.contains(&("frame_generation", "off")));
        assert!(s_amd.contains(&("frame_generator", "fsr")));
        assert!(s_amd.contains(&("ray_reconstruction", "off")));
        assert!(s_amd.contains(&("ray_regeneration", "off")));
        assert!(s_amd.contains(&("antilag2", "off")));
        assert!(s_amd.contains(&("reflex", "off")));
        assert!(s_amd.contains(&("texture_detail", "full")));

        // Intel Arc with XeSS + XeFG, and < 12 GiB 8 GB card on a 1440p monitor capped to 1080p + Series S GI medium.
        let mut arc8 = card("Intel(R) Arc(TM) A750 Graphics", VENDOR_INTEL, 0x56A1, 7.9);
        arc8.monitor = Some(crate::hw::MonitorInfo {
            width: 2560,
            height: 1440,
            refresh_hz: 144,
        });
        let mut xess_all = all_dlls();
        xess_all.xess_fg = true;
        let s_arc = vendor_seed_settings(&arc8, &xess_all, true);
        assert!(s_arc.contains(&("resolution", "1920x1080")));
        assert!(s_arc.contains(&("upscaler", "xess")));
        assert!(s_arc.contains(&("upscaler_mode", "balanced")));
        assert!(s_arc.contains(&("frame_generator", "xefg")));
        assert!(s_arc.contains(&("reflex", "off")));
        assert!(s_arc.contains(&("antilag2", "off")));
        assert!(s_arc.contains(&("texture_detail", "1 level down")));
        assert!(s_arc.contains(&("global_illumination_quality", "medium")));

        // < 5 GiB card gets "2 levels down".
        let small4 = card("NVIDIA GeForce GTX 1650", VENDOR_NVIDIA, 0x1F82, 3.9);
        let s_4gb = vendor_seed_settings(&small4, &fsr_only(), true);
        assert!(s_4gb.contains(&("upscaler", "fsr")));
        assert!(s_4gb.contains(&("texture_detail", "2 levels down")));

        for s_list in [&s_dlss, &s_no_dlss, &s_amd, &s_arc, &s_4gb] {
            for (k, v) in s_list {
                let def = crate::gamesettings::SETTINGS
                    .iter()
                    .find(|s| s.key == *k)
                    .unwrap_or_else(|| panic!("unknown setting {k}"));
                assert!(crate::gamesettings::parse_value(def, v).is_some(), "{k} = {v}");
            }
        }
    }
}
