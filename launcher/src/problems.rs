//! The Fix problems page's table: one row per symptom, each a runtime variable and the values
//! that help with it. A fix left at its default sets nothing; a picked one is a row of the
//! plan (group "fixes"), under the user's own variables.

use crate::settings::UserSettings;

/// One symptom and what helps with it.
pub struct Fix {
    /// The key in launcher.toml's `fixes`.
    pub key: &'static str,
    /// What the player sees.
    pub symptom: &'static str,
    /// What the fix does, and what it costs.
    pub help: &'static str,
    /// The variable it sets.
    pub env: &'static str,
    /// The values offered after the default: (button, the variable's value).
    pub choices: &'static [(&'static str, &'static str)],
    /// The default's button.
    pub default: &'static str,
    /// For whoever knows what it does: shown apart.
    pub expert: bool,
    /// The runtime translates every shader again with it changed (a longer next start).
    pub rebuild: bool,
}

pub static FIXES: &[Fix] = &[
    Fix {
        key: "pipeline_wait",
        symptom: "Short stutters while driving or turning",
        help: "A draw whose pipeline is still being made waits for it at most this long a frame, instead of \
               until it is made: the frame goes on, and what it draws shows a frame or two later.",
        env: "REVIVE_PIPELINE_WAIT_MS",
        choices: &[("8 ms a frame", "8"), ("4 ms a frame", "4")],
        default: "wait until made",
        expert: false,
        rebuild: false,
    },
    Fix {
        key: "cores",
        symptom: "Stutter on an Intel CPU with E-cores",
        help: "The game's threads are not bound to the fast cores: Windows places them. On a Ryzen with two \
               core dies, \"one die\" keeps them on the first.",
        env: "REVIVE_CORES",
        choices: &[("let Windows place", "free"), ("one die (Ryzen)", "ccd")],
        default: "fast cores",
        expert: false,
        rebuild: false,
    },
    Fix {
        key: "fg_hudless",
        symptom: "Crash in a cutscene with frame generation on",
        help: "Frame generation without the separate picture of the HUD. The HUD may smear a little in the \
               generated frames.",
        env: "REVIVE_FG_HUDLESS",
        choices: &[("HUD capture off", "0")],
        default: "HUD capture on",
        expert: false,
        rebuild: false,
    },
    Fix {
        key: "dred",
        symptom: "Crashes with \"device removed\"",
        help: "The driver records what the card was doing when it was lost, into the run's log: send that log \
               with the report. Costs a little speed.",
        env: "REVIVE_D3D12_DRED",
        choices: &[("record it", "1")],
        default: "off",
        expert: false,
        rebuild: false,
    },
    Fix {
        key: "loading_rest",
        symptom: "High GPU power or fan noise in menus and loading screens",
        help: "Caps frame rate when no 3D world is on screen (menus, loading screens and full-screen maps) \
               instead of presenting hundreds of frames per second. Gameplay and benchmarks are never capped.",
        env: "REVIVE_LOADING_REST",
        choices: &[("60 fps cap", "60"), ("30 fps cap", "30"), ("uncapped", "0")],
        default: "125 fps cap",
        expert: false,
        rebuild: false,
    },
    Fix {
        key: "textures_for_screen",
        symptom: "Sharper in-world screens, signs and vehicle displays (12 GB+ VRAM)",
        help: "Raises texture streaming distance toward the output/render ratio under DLSS, FSR or XeSS \
               upscaling while at least 768 MiB of VRAM headroom remains, backing off automatically under \
               memory pressure.",
        env: "REVIVE_TEXTURES_FOR_SCREEN",
        choices: &[("on", "1")],
        default: "off",
        expert: false,
        rebuild: false,
    },
    Fix {
        key: "rebar_objects",
        symptom: "Resizable BAR direct GPU buffer uploads (12 GB+ discrete GPUs)",
        help: "Writes small CPU-updated buffer objects directly into CPU-visible GPU memory over Resizable BAR \
               instead of staging async DMA copies. Enabled automatically on discrete GPUs with GPU_UPLOAD and \
               at least 11 GiB of VRAM.",
        env: "REVIVE_REBAR_OBJECTS",
        choices: &[("force on", "1"), ("off", "0")],
        default: "auto (>=11 GB ReBAR)",
        expert: false,
        rebuild: false,
    },
    Fix {
        key: "heap_first_lane",
        symptom: "Heap first lane (AMD)",
        help: "Pixel shaders read their resource index once per wave. On by default on AMD cards, off on \
               others. Every shader is translated again at the next start.",
        env: "REVIVE_HEAP_FIRST_LANE",
        choices: &[("on", "1"), ("off", "0")],
        default: "by card",
        expert: true,
        rebuild: true,
    },
    Fix {
        key: "wave_lanes",
        symptom: "Wave size",
        help: "The most lanes a shader wave may have on this card (within what the card offers). Every shader \
               is translated again at the next start.",
        env: "REVIVE_HOST_MAX_WAVE",
        choices: &[("32", "32"), ("64", "64")],
        default: "the card's",
        expert: true,
        rebuild: true,
    },
    Fix {
        key: "fsr_fg_version",
        symptom: "FSR frame generation version",
        help: "Which of the FSR frame generators the FidelityFX folder offers is used.",
        env: "REVIVE_FSR_FG_VERSION",
        choices: &[("3.1", "3.1"), ("4.0", "4.0")],
        default: "the newest",
        expert: true,
        rebuild: false,
    },
    Fix {
        key: "dxc_opt",
        symptom: "Shader translation opt-in DXC pass",
        help: "Enables an extra DXC optimization pass during shader compilation. Every shader is translated again at the next start.",
        env: "REVIVE_DXC_OPT",
        choices: &[("on", "1")],
        default: "off",
        expert: true,
        rebuild: true,
    },
    Fix {
        key: "amd_fast_fp",
        symptom: "AMD fast floating-point shader ops",
        help: "Fast (inexact) floating-point shader math on AMD GPUs: a few fps, at the cost of results that differ from the console's. Off by default; shaders re-translate at the next start.",
        env: "REVIVE_AMD_FAST_FP",
        choices: &[("off", "0"), ("on", "1")],
        default: "off",
        expert: true,
        rebuild: true,
    },
    Fix {
        key: "f16_native",
        symptom: "Native 16-bit float shader execution",
        help: "Uses hardware native 16-bit floats on supported GPUs (RDNA 4 / Turing+). Every shader re-translates at the next start.",
        env: "REVIVE_F16_NATIVE",
        choices: &[("off", "0"), ("on", "1")],
        default: "by card",
        expert: true,
        rebuild: true,
    },
    Fix {
        key: "lighting_first",
        symptom: "Lighting-first render phase ordering",
        help: "Puts lighting ahead in the title render-phase queue (auto on 12+ physical cores). Disable if troubleshooting driver timeouts.",
        env: "REVIVE_LIGHTING_FIRST",
        choices: &[("off", "0"), ("on", "1")],
        default: "auto (>=12 cores)",
        expert: true,
        rebuild: false,
    },
    Fix {
        key: "keep_srv_layout",
        symptom: "Keep common SRV texture layout",
        help: "Keeps shader-read textures in a common layout across lists instead of transitioning back cleanly.",
        env: "REVIVE_KEEP_SRV_LAYOUT",
        choices: &[("on", "1")],
        default: "off",
        expert: true,
        rebuild: false,
    },
    Fix {
        key: "scoped_barriers",
        symptom: "Scoped D3D12 barriers",
        help: "Narrows barrier scopes on supported hosts. Turn off to fall back to broader synchronization while diagnosing visual bugs.",
        env: "REVIVE_SCOPED_BARRIERS",
        choices: &[("off", "0")],
        default: "on",
        expert: true,
        rebuild: false,
    },
    Fix {
        key: "shader_pack",
        symptom: "AOT DXC shader pack (shader-pack.bin)",
        help: "Loads ahead-of-time DXC -O3 compiled shaders from shader-pack.bin in the cache folder when \
               present. Turn off to run every non-replaced shader from the live translator for comparison.",
        env: "REVIVE_SHADER_PACK",
        choices: &[("off", "0")],
        default: "auto (on)",
        expert: true,
        rebuild: false,
    },
    Fix {
        key: "cross_block_remat",
        symptom: "Cross-block shader register rematerialization",
        help: "Recomputes cheap exact integer and constant-buffer values past high-pressure shader blocks to \
               lower peak VGPR occupancy. Turn off to bisect shader translation issues; every shader \
               re-translates at the next start.",
        env: "REVIVE_CROSS_BLOCK_REMAT",
        choices: &[("off", "0")],
        default: "on",
        expert: true,
        rebuild: true,
    },
    Fix {
        key: "split_mad",
        symptom: "Split rounded multiply-adds (NVIDIA skin & lighting parity)",
        help: "Keeps rounded console multiply-adds as separate multiply and add ops so depth and colour passes \
               agree to the last bit (preventing dark spots on skin and clothing on NVIDIA GPUs). Every shader \
               re-translates at the next start.",
        env: "REVIVE_SPLIT_MAD",
        choices: &[("on", "1"), ("off", "0")],
        default: "by card (NVIDIA on)",
        expert: true,
        rebuild: true,
    },
    Fix {
        key: "clamp_indirect",
        symptom: "Sanitize GPU indirect draw & dispatch counts (NVIDIA crash guard)",
        help: "Copies and sanitizes GPU ExecuteIndirect draw, mesh and counted dispatch arguments in device \
               scratch memory so unfilled sentinel records cannot halt NVIDIA GPUs (0x887A0006). Can cost a lot \
               of frame rate, so it is off unless you turn it on. \"All dispatches\" also clamps single \
               uncounted compute dispatches.",
        env: "REVIVE_CLAMP_INDIRECT",
        choices: &[("on", "1"), ("all dispatches", "all"), ("off", "0")],
        default: "off",
        expert: true,
        rebuild: false,
    },
    Fix {
        key: "elide_queue_waits",
        symptom: "Elide redundant internal queue fence waits",
        help: "Skips already-completed internal host queue fence waits, coalesces held command-list runs across \
               satisfied waits and drops GPU-empty write-only lists while preserving fence ordering.",
        env: "REVIVE_ELIDE_REDUNDANT_QUEUE_WAITS",
        choices: &[("on", "1")],
        default: "off",
        expert: true,
        rebuild: false,
    },
    Fix {
        key: "vram_adaptive",
        symptom: "Adaptive distance-band VRAM pressure mip streaming",
        help: "Requests coarser streamed texture mip levels on distant bands first when VRAM pressure rises, \
               restoring full detail automatically once memory pressure decays.",
        env: "REVIVE_VRAM_ADAPTIVE",
        choices: &[("off", "0")],
        default: "on",
        expert: true,
        rebuild: false,
    },
    Fix {
        key: "alias_heap_max",
        symptom: "Split placed alias-pool heaps (WDDM system-RAM spill guard)",
        help: "Caps each placed alias-pool D3D12 heap so fragmented WDDM video memory does not spill a single \
               multi-gigabyte heap into system RAM and collapse frame rate.",
        env: "REVIVE_ALIAS_HEAP_MAX_MB",
        choices: &[("128 MB", "128"), ("256 MB", "256"), ("512 MB", "512"), ("off (single heap)", "0")],
        default: "128 MB on NVIDIA up to 12 GB, 512 MB elsewhere",
        expert: true,
        rebuild: false,
    },
    Fix {
        key: "patch_insertq",
        symptom: "Native SSE2 thunks for SSE4a insertq (Intel CPUs)",
        help: "Atomically patches SSE4a insertq sites to RFLAGS- and unwind-preserving native SSE2 thunks on \
               CPUs without SSE4a (Intel) instead of taking a fault per execution.",
        env: "REVIVE_PATCH_INSERTQ",
        choices: &[("off (emulate)", "0")],
        default: "on",
        expert: true,
        rebuild: false,
    },
    Fix {
        key: "intel_simd",
        symptom: "AVX2 SIMD texture tiling and audio convolution",
        help: "Uses bit-exact AVX2 SIMD fast paths for texture tiling/detiling and audio DSP convolution when \
               supported by the CPU. Turn off to force the scalar reference paths.",
        env: "REVIVE_INTEL_SIMD",
        choices: &[("off (scalar)", "0")],
        default: "auto (AVX2)",
        expert: true,
        rebuild: false,
    },
];

/// The value picked for `fix`, if one of its choices.
pub fn picked(user: &UserSettings, fix: &Fix) -> Option<&'static str> {
    let v = user.fixes.get(fix.key)?;
    fix.choices.iter().find(|(_, x)| x == v).map(|(_, x)| *x)
}

/// The variables the picked fixes set: (fix, value).
pub fn active(user: &UserSettings) -> impl Iterator<Item = (&'static Fix, &'static str)> + '_ {
    FIXES.iter().filter_map(|f| picked(user, f).map(|v| (f, v)))
}

pub fn active_count(user: &UserSettings) -> usize {
    active(user).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_fix_reads_a_runtime_variable() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../runtime");
        let mut text = String::new();
        fn walk(dir: &std::path::Path, out: &mut String) {
            let Ok(rd) = std::fs::read_dir(dir) else { return };
            for e in rd.flatten() {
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
        let missing: Vec<&str> = FIXES
            .iter()
            .map(|f| f.env)
            .filter(|n| !text.contains(&format!("\"{n}\"")))
            .collect();
        assert!(missing.is_empty(), "not in the runtime: {missing:?}");
    }

    #[test]
    fn a_value_not_offered_is_ignored() {
        let mut u = UserSettings::default();
        u.fixes.insert("cores".into(), "free".into());
        u.fixes.insert("pipeline_wait".into(), "999".into());
        u.fixes.insert("nonsense".into(), "1".into());
        let a: Vec<_> = active(&u).map(|(f, v)| (f.env, v)).collect();
        assert_eq!(a, vec![("REVIVE_CORES", "free")]);
    }

    #[test]
    fn fix_keys_envs_and_choices_are_unique_and_non_empty() {
        let mut keys = std::collections::BTreeSet::new();
        let mut envs = std::collections::BTreeSet::new();
        for f in FIXES {
            assert!(!f.key.is_empty() && keys.insert(f.key), "duplicate or empty key: {}", f.key);
            assert!(!f.env.is_empty() && envs.insert(f.env), "duplicate or empty env: {}", f.env);
            assert!(!f.choices.is_empty(), "fix {} has no choices", f.key);
            for (label, val) in f.choices {
                assert!(!label.is_empty() && !val.is_empty(), "empty choice in {}", f.key);
            }
        }
    }
}
