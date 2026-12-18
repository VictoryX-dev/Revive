//! "Recommended for my PC": the picture settings this PC's card should start from, and what
//! about this PC needs a look before the game runs well.

use crate::hw::{GpuFamily, HardwareInfo, VENDOR_AMD, VENDOR_NVIDIA};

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
    let vram = vram_gib(hw);
    let nvidia = vendor(hw) == VENDOR_NVIDIA;
    let amd = vendor(hw) == VENDOR_AMD;
    let four_k = hw.monitor.as_ref().is_some_and(|m| m.width >= 3200);
    let mut out = vec![("upscaler", if nvidia { "dlss" } else { "fsr" })];
    // Quality where the card has room; balanced on a 4K screen or a small card.
    out.push((
        "upscaler_mode",
        if four_k || (vram > 0.0 && vram <= 8.5) {
            "balanced"
        } else {
            "quality"
        },
    ));
    // The stream budget already follows the card's memory: textures go down only on the smallest.
    out.push((
        "texture_detail",
        if vram > 0.0 && vram <= 6.5 {
            "1 level down"
        } else {
            "full"
        },
    ));
    if nvidia {
        out.push(("reflex", "on"));
    }
    if amd {
        out.push(("antilag2", ANTI_LAG_2));
    }
    // The Series S profile's "low" global illumination flickers.
    if series_s {
        out.push(("global_illumination_quality", "medium"));
    }
    out
}

/// The "Best" preset: the picture that measured best for looks and frame rate together on
/// an RX 9070 XT at 2560x1440 (2026-12-08, warm runs, the bench's seven windows): FSR Ultra
/// Quality 48.3 fps, 1 % low 31.6 against Quality's 49.8 / 33.2 and Native's 41.3 / 26.3, with a
/// light sharpening; frame generation lowered the 1 % lows (19 against 33) and stays off.
/// Textures one level down only on a card with little memory; Reflex on NVIDIA, Anti-Lag 2 off on
/// AMD ([`ANTI_LAG_2`]).
pub fn best(hw: &HardwareInfo) -> Vec<(&'static str, &'static str)> {
    let vram = vram_gib(hw);
    let nvidia = vendor(hw) == VENDOR_NVIDIA;
    let amd = vendor(hw) == VENDOR_AMD;
    let mut out = vec![
        ("upscaler", if nvidia { "dlss" } else { "fsr" }),
        ("upscaler_mode", "ultra quality"),
        ("upscaler_sharpening", "0.3"),
        ("frame_generation", "off"),
        ("texture_detail", if vram > 0.0 && vram <= 6.5 { "1 level down" } else { "full" }),
    ];
    if nvidia {
        out.push(("reflex", "on"));
    }
    if amd {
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
            VENDOR_AMD => g.family == GpuFamily::AmdOther && !g.integrated,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hw::tests::{gpu, owner_pc};

    #[test]
    fn amd_gets_fsr_and_anti_lag_off() {
        let hw = owner_pc();
        for s in [settings(&hw, false), best(&hw)] {
            assert!(s.contains(&("upscaler", "fsr")));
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

    #[test]
    fn nvidia_gets_dlss_reflex_and_balanced_on_a_4k_screen_plus_series_s_gi() {
        let mut hw = owner_pc();
        hw.memory.commit_limit_bytes = 64 << 30;
        hw.gpus = vec![gpu(
            0,
            "NVIDIA GeForce RTX 5060 Laptop GPU",
            VENDOR_NVIDIA,
            0x2D19,
            8.0,
            Some(0),
        )];
        hw.selected_gpu = Some(0);
        hw.monitor = Some(crate::hw::MonitorInfo {
            width: 3840,
            height: 2160,
            refresh_hz: 60,
        });
        let s = settings(&hw, false);
        assert!(s.contains(&("upscaler", "dlss")), "{s:?}");
        assert!(s.contains(&("upscaler_mode", "balanced")), "{s:?}");
        assert!(s.contains(&("texture_detail", "full")), "{s:?}");
        assert!(s.contains(&("reflex", "on")), "{s:?}");
        assert!(!s.iter().any(|(k, _)| *k == "antilag2"), "{s:?}");
        assert!(!s.iter().any(|(k, _)| *k == "global_illumination_quality"), "{s:?}");
        let series = settings(&hw, true);
        assert!(
            series.contains(&("global_illumination_quality", "medium")),
            "{series:?}"
        );
    }

    #[test]
    fn small_cards_drop_texture_detail_and_big_cards_get_the_best_preset() {
        let mut hw = owner_pc();
        hw.memory.commit_limit_bytes = 64 << 30;
        hw.gpus = vec![gpu(0, "AMD Radeon RX 6500 XT", VENDOR_AMD, 0x743F, 6.0, Some(0))];
        hw.selected_gpu = Some(0);
        hw.monitor = Some(crate::hw::MonitorInfo {
            width: 2560,
            height: 1440,
            refresh_hz: 165,
        });
        let s = settings(&hw, false);
        assert!(s.contains(&("upscaler_mode", "balanced")), "{s:?}");
        assert!(s.contains(&("texture_detail", "1 level down")), "{s:?}");
        assert!(s.contains(&("antilag2", "off")), "{s:?}");
        assert!(best(&hw).contains(&("texture_detail", "1 level down")));

        hw.gpus = vec![gpu(0, "NVIDIA GeForce RTX 4080", VENDOR_NVIDIA, 0x2704, 16.0, Some(0))];
        hw.selected_gpu = Some(0);
        let s = settings(&hw, false);
        assert!(s.contains(&("upscaler_mode", "quality")), "{s:?}");
        assert!(s.contains(&("texture_detail", "full")), "{s:?}");
        assert_eq!(
            best(&hw),
            vec![
                ("upscaler", "dlss"),
                ("upscaler_mode", "ultra quality"),
                ("upscaler_sharpening", "0.3"),
                ("frame_generation", "off"),
                ("texture_detail", "full"),
                ("reflex", "on"),
            ]
        );
    }

    #[test]
    fn explain_names_the_card_and_the_settings_it_would_set() {
        let hw = owner_pc();
        let text = explain(&hw);
        assert!(text.contains("AMD Radeon RX 9070 XT (16 GB)"), "{text}");
        assert!(text.contains("upscaler = fsr"), "{text}");
        assert!(text.contains("antilag2 = off"), "{text}");
    }
}
