//! `VICTORYX_MIP_BIAS`: opt-in texture LOD bias policy for the title's dynamic
//! samplers (`CreateSamplerX` / `CreateSampler`). The graphics test build
//! also softens the title's -1 secondary bias at 1:1 FSR on RDNA 4.
//!
//! Adapted from `skuza-oss/vodka` `mip_bias.rs` and `larpcity/larp#6566`
//! (GPL-3.0-or-later), with console secondary-bias deduplication so enabling
//! `auto` never double-biases samplers that already carry the title's
//! `LOD_BIAS_SEC` upscaler bias in word 12.
//!
//! Modes (`VICTORYX_MIP_BIAS`):
//! - explicit `off`: leaves the title's own bias (`words[11] + clamp(words[12])`)
//!   untouched at the cost of a single `OnceLock` read.
//! - `auto`: NVIDIA DLSS Programming Guide §3.5 formula
//!   `NativeBias + log2(render / display) - 1.0` while an upscaler
//!   (DLSS / FSR / DittoSR / XeSS) is active, replacing console word 12 so it
//!   never double-biases, lifts the hardware `-2.0` clamp at Ultra Performance
//!   (`-2.585`), and covers samplers created before word 12 is populated.
//! - `auto-soft`: `NativeBias + log2(render / display)` (AMD FSR / Intel XeSS
//!   soft bound when `-1.0` shimmers on fine foliage or specular surfaces).
//! - `<number>` (e.g. `-0.5`, `+0.5`): adds an explicit offset on top of the
//!   sampler's incoming `MipLODBias`, clamped to D3D12's `[-16.0, 15.99]`.
//!
//! Always kept untouched: comparison samplers, min/max reduction samplers,
//! flat LOD-range samplers (`MinLOD >= MaxLOD`, including `mip == none`), and
//! non-anisotropic point samplers (point minification and point magnification).

use std::sync::OnceLock;
#[cfg(not(any(feature = "diagnostics", test)))]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

/// Environment variable configuring the LOD mip-bias policy.
pub(crate) const SWITCH: &str = "VICTORYX_MIP_BIAS";

/// Maximum magnitude of an explicit offset (spans the D3D12 clamp range).
const MAX_OFFSET: f32 = 16.0;

#[cfg(any(feature = "diagnostics", test))]
const SUMMARY_SAMPLERS: u64 = 256;
#[cfg(any(feature = "diagnostics", test))]
const SUMMARY_AFTER: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Mode {
    Off,
    Auto,
    AutoSoft,
    Offset(f32),
}

/// Parses a `VICTORYX_MIP_BIAS` string; returns `None` for invalid text.
pub(crate) fn parse(value: &str) -> Option<Mode> {
    let value = value.trim();
    let value = value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(value)
        .trim();
    if value.is_empty() {
        return Some(Mode::Off);
    }
    if value.eq_ignore_ascii_case("off") || value.eq_ignore_ascii_case("false") || value.eq_ignore_ascii_case("no") {
        return Some(Mode::Off);
    }
    if value.eq_ignore_ascii_case("auto") {
        return Some(Mode::Auto);
    }
    if value.eq_ignore_ascii_case("auto-soft") || value.eq_ignore_ascii_case("soft") {
        return Some(Mode::AutoSoft);
    }
    value
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .map(|v| Mode::Offset(v.clamp(-MAX_OFFSET, MAX_OFFSET)))
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var_os(SWITCH) {
        None => Mode::Off,
        Some(value) => match value.to_str() {
            Some(text) => parse(text).unwrap_or_else(|| {
                tracing::warn!(
                    value = %text,
                    "VICTORYX_MIP_BIAS: invalid value; leaving the title's bias unchanged (said once)"
                );
                Mode::Off
            }),
            None => {
                tracing::warn!(
                    value = ?value,
                    "VICTORYX_MIP_BIAS: non-UTF-8 value; leaving the title's bias unchanged (said once)"
                );
                Mode::Off
            }
        },
    })
}

/// Whether `dlss::dispatch` needs to publish the measured render/display ratio.
pub(crate) fn needs_ratio() -> bool {
    matches!(mode(), Mode::Auto | Mode::AutoSoft)
}

/// The largest render/display ratio across width and height so 16-pixel grid
/// rounding on one axis never over-biases texture sampling.
pub(crate) fn ratio_from_dimensions(render: [u32; 2], display: [u32; 2]) -> Option<f32> {
    if render.contains(&0) || display.contains(&0) {
        return None;
    }
    let ratio = (render[0] as f32 / display[0] as f32).max(render[1] as f32 / display[1] as f32);
    (ratio.is_finite() && ratio > 0.0).then_some(ratio)
}

/// Single-atomic coherent render/display ratio published once per upscaler
/// dispatch and cleared on frame reset (`larpcity/larp#6566`).
pub(crate) struct RatioSnapshot(AtomicU32);

impl RatioSnapshot {
    pub(crate) const fn new() -> Self {
        Self(AtomicU32::new(0))
    }

    pub(crate) fn publish(&self, render: [u32; 2], display: [u32; 2]) {
        let bits = ratio_from_dimensions(render, display)
            .unwrap_or(0.0)
            .to_bits();
        self.0.store(bits, Relaxed);
    }

    pub(crate) fn clear(&self) {
        self.0.store(0, Relaxed);
    }

    pub(crate) fn load(&self) -> Option<f32> {
        let ratio = f32::from_bits(self.0.load(Relaxed));
        (ratio.is_finite() && ratio > 0.0).then_some(ratio)
    }
}

fn describe(mode: Mode) -> String {
    match mode {
        Mode::Off => "off".into(),
        Mode::Auto => "auto (NativeBias + log2(render/display) - 1.0)".into(),
        Mode::AutoSoft => "auto-soft (NativeBias + log2(render/display))".into(),
        Mode::Offset(v) => format!("offset {v:+.3}"),
    }
}

/// Computes the LOD offset for `mode` given `ratio = render / display`.
pub(crate) fn offset(mode: Mode, ratio: Option<f32>) -> f32 {
    let log_ratio = ratio
        .filter(|r| r.is_finite() && *r > 0.0)
        .map(f32::log2);
    let value = match mode {
        Mode::Off => 0.0,
        Mode::Auto => log_ratio.map_or(0.0, |l| l - 1.0),
        Mode::AutoSoft => log_ratio.unwrap_or(0.0),
        Mode::Offset(v) => v,
    };
    if value.is_finite() {
        value.clamp(-MAX_OFFSET, MAX_OFFSET)
    } else {
        0.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    Changed,
    Same,
    Comparison,
    Reduction,
    FlatLod,
    Point,
}

/// Applies `mode` to `desc`.
///
/// For console samplers (`base_bias = Some(native_word_11)`), automatic modes
/// (`Auto` / `AutoSoft`) compute from `native_word_11` instead of
/// `desc.MipLODBias` (which already contains console word 12 `LOD_BIAS_SEC`)
/// whenever an upscaler ratio is active, guaranteeing zero double-biasing while
/// lifting the hardware `-2.0` clamp at Ultra Performance and covering samplers
/// created with `word 12 == 0`. Explicit `Offset(v)` adds onto `desc.MipLODBias`.
fn apply_mode(
    mut desc: D3D12_SAMPLER_DESC,
    mode: Mode,
    ratio: Option<f32>,
    native_bias: Option<f32>,
) -> (D3D12_SAMPLER_DESC, Verdict) {
    if mode == Mode::Off {
        return (desc, Verdict::Same);
    }
    let delta = offset(mode, ratio);
    // Automatic modes leave the descriptor untouched when no upscaler is active.
    if matches!(mode, Mode::Auto | Mode::AutoSoft) && ratio.is_none() {
        return (desc, Verdict::Same);
    }
    if matches!(mode, Mode::Offset(_)) && delta == 0.0 {
        return (desc, Verdict::Same);
    }

    let filter = desc.Filter.0 as u32;
    let reduction = (filter >> 7) & 3;
    // D3D12 selects comparison sampling through Filter. Ordinary filters can carry
    // an unused ComparisonFunc, including ALWAYS from CreateSamplerX (skuza-oss/vodka #4160).
    let verdict = if reduction == 1 {
        Verdict::Comparison
    } else if reduction != 0 {
        Verdict::Reduction
    } else if desc.MinLOD >= desc.MaxLOD {
        Verdict::FlatLod
    } else if filter & 0x40 == 0 && filter & 0x14 == 0 {
        // Non-anisotropic point minification + point magnification: data sampler.
        Verdict::Point
    } else {
        let base = match (mode, native_bias) {
            (Mode::Auto | Mode::AutoSoft, Some(native)) if native.is_finite() => native,
            (Mode::Auto | Mode::AutoSoft, Some(_)) => 0.0,
            _ if desc.MipLODBias.is_finite() => desc.MipLODBias,
            _ => 0.0,
        };
        let adjusted = (base + delta).clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX);
        if adjusted == desc.MipLODBias {
            Verdict::Same
        } else {
            desc.MipLODBias = adjusted;
            Verdict::Changed
        }
    };
    (desc, verdict)
}

#[cfg(any(feature = "diagnostics", test))]
mod stats {
    use std::sync::{Mutex, OnceLock};
    use std::time::Instant;

    use super::{Mode, SUMMARY_AFTER, SUMMARY_SAMPLERS, Verdict, describe, offset};

    const EDGES: [f32; 6] = [-1.0, -0.5, -0.01, 0.01, 0.5, 1.0];
    const LABELS: [&str; 7] = ["<-1", "-1..-0.5", "-0.5..0", "0", "0..0.5", "0.5..1", ">1"];

    #[derive(Default)]
    pub(super) struct Stats {
        first: Option<Instant>,
        announced: bool,
        summarised: bool,
        pub(super) total: u64,
        pub(super) buckets: [u64; 7],
        pub(super) changed: u64,
        pub(super) same: u64,
        pub(super) kept: [u64; 4],
    }

    impl Stats {
        pub(super) fn add(&mut self, own: f32, verdict: Verdict) {
            self.total += 1;
            let own = if own.is_finite() { own } else { 0.0 };
            self.buckets[EDGES.iter().position(|&e| own < e).unwrap_or(EDGES.len())] += 1;
            match verdict {
                Verdict::Changed => self.changed += 1,
                Verdict::Same => self.same += 1,
                Verdict::Comparison => self.kept[0] += 1,
                Verdict::Reduction => self.kept[1] += 1,
                Verdict::FlatLod => self.kept[2] += 1,
                Verdict::Point => self.kept[3] += 1,
            }
        }

        pub(super) fn summary(&self) -> String {
            let hist = LABELS
                .iter()
                .zip(self.buckets)
                .map(|(l, n)| format!("{l}: {n}"))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "VICTORYX_MIP_BIAS: {} samplers; incoming biases {hist}; changed {}, unchanged {}, kept: comparison {}, min/max {}, flat LOD {}, point {}",
                self.total, self.changed, self.same, self.kept[0], self.kept[1], self.kept[2], self.kept[3]
            )
        }
    }

    static SUMMARISED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    fn state() -> &'static Mutex<Stats> {
        static STATS: OnceLock<Mutex<Stats>> = OnceLock::new();
        STATS.get_or_init(Mutex::default)
    }

    pub(super) fn record(incoming: f32, verdict: Verdict, mode: Mode, ratio: Option<f32>) {
        if SUMMARISED.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let mut s = state().lock().unwrap_or_else(|e| e.into_inner());
        let first = *s.first.get_or_insert_with(Instant::now);
        if !s.announced {
            s.announced = true;
            tracing::info!(
                mode = %describe(mode),
                offset = offset(mode, ratio),
                render_display_ratio = ratio.unwrap_or(0.0),
                "VICTORYX_MIP_BIAS: active"
            );
        }
        s.add(incoming, verdict);
        if !s.summarised && (s.total >= SUMMARY_SAMPLERS || first.elapsed() >= SUMMARY_AFTER) {
            s.summarised = true;
            SUMMARISED.store(true, std::sync::atomic::Ordering::Relaxed);
            tracing::info!("{}", s.summary());
        }
    }

    #[cfg(feature = "diagnostics")]
    pub(super) fn report_pending() {
        if SUMMARISED.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let mut s = state().lock().unwrap_or_else(|e| e.into_inner());
        if !s.summarised && s.total > 0 && s.first.is_some_and(|t| t.elapsed() >= SUMMARY_AFTER) {
            s.summarised = true;
            SUMMARISED.store(true, std::sync::atomic::Ordering::Relaxed);
            tracing::info!("{}", s.summary());
        }
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    stats::report_pending();
}

/// Applies the configured `VICTORYX_MIP_BIAS` policy to a console sampler
/// descriptor built by [`crate::sampler::console`]. `native_bias` is console
/// word 11 (before console word 12 `LOD_BIAS_SEC` was added).
pub(crate) fn adjust_console(desc: D3D12_SAMPLER_DESC, native_bias: f32) -> D3D12_SAMPLER_DESC {
    // The title supplies a full extra mip at 1:1. This can make thin, repeating
    // facade details shimmer as the camera moves. Keep explicit user settings,
    // primary artistic bias, upscaled modes and non-colour samplers unchanged.
    static DEFAULTS: OnceLock<bool> = OnceLock::new();
    if desc.MipLODBias == native_bias - 1.0
        && *DEFAULTS.get_or_init(|| std::env::var_os(SWITCH).is_none() && std::env::var_os("VICTORYX_SECONDARY_BIAS").is_none())
        && vx_shader::emit::host_amd_rdna4()
        && crate::dlss::upscaler() == crate::dlss::FSR
    {
        return native_fsr_sampler(desc, native_bias, crate::dlss::mip_bias_ratio());
    }
    adjust_inner(desc, Some(native_bias))
}

fn native_fsr_sampler(desc: D3D12_SAMPLER_DESC, native_bias: f32, ratio: Option<f32>) -> D3D12_SAMPLER_DESC {
    if ratio != Some(1.0) || desc.MipLODBias != native_bias - 1.0 || !native_bias.is_finite() {
        return desc;
    }
    apply_mode(desc, Mode::AutoSoft, ratio, Some(native_bias)).0
}

/// Applies the configured `VICTORYX_MIP_BIAS` policy to a standard D3D12
/// sampler descriptor.
#[allow(dead_code)]
pub(crate) fn adjust(desc: D3D12_SAMPLER_DESC) -> D3D12_SAMPLER_DESC {
    adjust_inner(desc, None)
}

#[inline]
fn adjust_inner(desc: D3D12_SAMPLER_DESC, native_bias: Option<f32>) -> D3D12_SAMPLER_DESC {
    let m = mode();
    if m == Mode::Off {
        return desc;
    }
    let ratio = matches!(m, Mode::Auto | Mode::AutoSoft)
        .then(crate::dlss::mip_bias_ratio)
        .flatten();
    let (out, verdict) = apply_mode(desc, m, ratio, native_bias);

    #[cfg(any(feature = "diagnostics", test))]
    stats::record(desc.MipLODBias, verdict, m, ratio);

    #[cfg(not(any(feature = "diagnostics", test)))]
    {
        let _ = verdict;
        static LOGGED: AtomicBool = AtomicBool::new(false);
        if !LOGGED.load(Relaxed) && !LOGGED.swap(true, Relaxed) {
            tracing::info!(
                mode = %describe(m),
                offset = offset(m, ratio),
                render_display_ratio = ratio.unwrap_or(0.0),
                "VICTORYX_MIP_BIAS: active"
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn console_desc(words_fn: impl FnOnce(&mut [u32; 27])) -> (D3D12_SAMPLER_DESC, f32) {
        let mut w = [0u32; 27];
        w[1] = 1; // bilinear mag
        w[2] = 1; // bilinear min
        w[3] = 2; // linear mips
        w[10] = 1000.0f32.to_bits();
        words_fn(&mut w);
        (crate::sampler::console(&w, true), f32::from_bits(w[11]))
    }

    #[test]
    fn parse_supports_auto_soft_off_and_numeric_offsets() {
        assert_eq!(parse(""), Some(Mode::Off));
        assert_eq!(parse("off"), Some(Mode::Off));
        assert_eq!(parse(" FALSE "), Some(Mode::Off));
        assert_eq!(parse(" auto "), Some(Mode::Auto));
        assert_eq!(parse("\"AUTO\""), Some(Mode::Auto));
        assert_eq!(parse("AUTO-SOFT"), Some(Mode::AutoSoft));
        assert_eq!(parse("soft"), Some(Mode::AutoSoft));
        assert_eq!(parse("-1.5"), Some(Mode::Offset(-1.5)));
        assert_eq!(parse("0.5"), Some(Mode::Offset(0.5)));
        assert_eq!(parse("-99"), Some(Mode::Offset(-MAX_OFFSET)));
        assert_eq!(parse("nonsense"), None);
        assert_eq!(parse("NaN"), None);
        assert_eq!(parse("inf"), None);
    }

    #[test]
    fn offsets_match_nvidia_dlss_and_fsr_formulas() {
        let close = |a: f32, b: f32| (a - b).abs() < 1e-3;
        let r = |render: f32, display: f32| Some(render / display);
        // NVIDIA DLSS Programming Guide §3.5: log2(render/display) - 1.0
        assert!(close(offset(Mode::Auto, r(2560.0, 3840.0)), -1.585)); // Quality 2/3
        assert!(close(offset(Mode::Auto, r(1488.0, 2560.0)), -1.783)); // Balanced 0.58
        assert!(close(offset(Mode::Auto, r(1280.0, 2560.0)), -2.000)); // Performance 0.5
        assert!(close(offset(Mode::Auto, r(1280.0, 3840.0)), -2.585)); // Ultra Performance 1/3
        assert!(close(offset(Mode::Auto, r(3840.0, 3840.0)), -1.000)); // Native AA
        // Soft formula: log2(render/display)
        assert!(close(offset(Mode::AutoSoft, r(2560.0, 3840.0)), -0.585));
        assert!(close(offset(Mode::AutoSoft, r(1280.0, 2560.0)), -1.000));
        assert!(close(offset(Mode::AutoSoft, r(1280.0, 3840.0)), -1.585));
        assert!(close(offset(Mode::AutoSoft, r(3840.0, 3840.0)), 0.0));
        for bad in [None, Some(0.0), Some(-1.0), Some(f32::NAN), Some(f32::INFINITY)] {
            assert_eq!(offset(Mode::Auto, bad), 0.0, "{bad:?}");
            assert_eq!(offset(Mode::AutoSoft, bad), 0.0, "{bad:?}");
        }
        assert_eq!(offset(Mode::Offset(-0.5), None), -0.5);
        assert_eq!(offset(Mode::Off, r(720.0, 1080.0)), 0.0);
    }

    #[test]
    fn auto_replaces_console_secondary_bias_without_double_biasing() {
        let close = |a: f32, b: f32| (a - b).abs() < 1e-3;
        // Title already put -1.585 (Quality 2/3) into word 12 and +0.25 native bias in word 11.
        let (desc, native) = console_desc(|w| {
            w[11] = 0.25f32.to_bits();
            w[12] = (-1.5849625f32).to_bits();
        });
        assert!(close(desc.MipLODBias, -1.335));
        // Auto computes from native (0.25), NOT from -1.335 (which would double-bias to -2.92!).
        let (out, verdict) = apply_mode(desc, Mode::Auto, Some(2.0 / 3.0), Some(native));
        assert!(close(out.MipLODBias, 0.25 - 1.5849625), "got {}", out.MipLODBias);
        assert!(matches!(verdict, Verdict::Same | Verdict::Changed));

        // At Ultra Performance (1/3), word 12 was hardware-clamped at -2.0; Auto lifts it to -2.585!
        let (desc_up, native_up) = console_desc(|w| {
            w[11] = 0.0f32.to_bits();
            w[12] = (-2.5849625f32).to_bits(); // clamped to -2.0 by console::level_bias
        });
        assert_eq!(desc_up.MipLODBias, -2.0);
        let (out_up, verdict_up) = apply_mode(desc_up, Mode::Auto, Some(1.0 / 3.0), Some(native_up));
        assert_eq!(verdict_up, Verdict::Changed);
        assert!(close(out_up.MipLODBias, -2.585), "got {}", out_up.MipLODBias);

        // AutoSoft relaxes Quality (-1.585) to -0.585 to calm foliage shimmer.
        let (out_soft, verdict_soft) = apply_mode(desc, Mode::AutoSoft, Some(2.0 / 3.0), Some(native));
        assert_eq!(verdict_soft, Verdict::Changed);
        assert!(close(out_soft.MipLODBias, 0.25 - 0.5849625), "got {}", out_soft.MipLODBias);

        // Explicit Offset stacks predictably on top of the incoming sampler bias.
        let (out_off, verdict_off) = apply_mode(desc, Mode::Offset(-0.5), None, Some(native));
        assert_eq!(verdict_off, Verdict::Changed);
        assert!(close(out_off.MipLODBias, -1.335 - 0.5), "got {}", out_off.MipLODBias);
    }

    #[test]
    fn native_fsr_relaxes_only_the_one_level_offset_on_filtered_colour() {
        let desc = D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            MipLODBias: -0.75,
            MaxLOD: 12.0,
            ..Default::default()
        };
        assert_eq!(native_fsr_sampler(desc, 0.25, Some(1.0)).MipLODBias, 0.25);
        for scale in [None, Some(0.667), Some(0.999), Some(1.01)] {
            assert_eq!(native_fsr_sampler(desc, 0.25, scale).MipLODBias, -0.75);
        }
        assert_eq!(native_fsr_sampler(desc, 0.0, Some(1.0)).MipLODBias, -0.75);
        for protected in [
            D3D12_SAMPLER_DESC { MaxLOD: 0.0, ..desc },
            D3D12_SAMPLER_DESC { Filter: D3D12_FILTER_MIN_MAG_MIP_POINT, ..desc },
            D3D12_SAMPLER_DESC {
                Filter: D3D12_FILTER_COMPARISON_MIN_MAG_MIP_LINEAR,
                ComparisonFunc: D3D12_COMPARISON_FUNC_LESS,
                ..desc
            },
        ] {
            assert_eq!(native_fsr_sampler(protected, 0.25, Some(1.0)).MipLODBias, -0.75);
        }
    }

    #[test]
    fn non_texture_samplers_stay_untouched() {
        let bias = 0.25f32.to_bits();
        let assert_kept = |build: fn(&mut [u32; 27]), expected: Verdict| {
            let (desc, native) = console_desc(|w| {
                w[11] = bias;
                build(w);
            });
            let (out, verdict) = apply_mode(desc, Mode::Auto, Some(0.5), Some(native));
            assert_eq!(verdict, expected);
            assert_eq!(out.MipLODBias, 0.25);
        };
        assert_kept(|w| w[16] = 4, Verdict::Comparison);
        assert_kept(|w| w[5] = 1, Verdict::Reduction);
        assert_kept(|w| w[5] = 2, Verdict::Reduction);
        assert_kept(|w| w[3] = 0, Verdict::FlatLod);
        assert_kept(|w| (w[9], w[10]) = (3.0f32.to_bits(), 3.0f32.to_bits()), Verdict::FlatLod);
        assert_kept(|w| (w[1], w[2]) = (0, 0), Verdict::Point);

        // Anisotropic and bilinear-min samplers ARE eligible.
        let (aniso, native) = console_desc(|w| {
            w[1] = 3;
            w[2] = 3;
            w[13] = 8;
        });
        assert_eq!(apply_mode(aniso, Mode::Auto, Some(0.5), Some(native)).1, Verdict::Changed);
    }

    #[test]
    fn normal_filters_ignore_unused_comparison_functions() {
        for (min, mag) in [(1, 1), (3, 3)] {
            let (plain, native) = console_desc(|w| {
                w[1] = mag;
                w[2] = min;
                w[16] = 8;
            });
            for func in 1..=8 {
                let mut input = plain;
                input.ComparisonFunc = D3D12_COMPARISON_FUNC(func);
                let (out, verdict) = apply_mode(input, Mode::Offset(-0.5), None, Some(native));
                assert_eq!(verdict, Verdict::Changed, "min={min} mag={mag} func={func}");
                assert_eq!(out.MipLODBias, -0.5);
                assert_eq!(apply_mode(input, Mode::Offset(0.0), None, Some(native)).1, Verdict::Same);
            }
        }
    }

    #[test]
    fn comparison_and_reduction_filters_always_keep_their_bias() {
        for mode in 0..=2 {
            let (base, native) = console_desc(|w| {
                w[5] = mode;
                w[11] = 0.25f32.to_bits();
                w[16] = 4;
            });
            let expected = if mode == 0 { Verdict::Comparison } else { Verdict::Reduction };
            for func in 1..=8 {
                let mut input = base;
                input.ComparisonFunc = D3D12_COMPARISON_FUNC(func);
                assert_eq!(apply_mode(input, Mode::Offset(-1.0), None, Some(native)), (input, expected));
            }
        }
    }

    #[test]
    fn ratio_snapshot_publishes_and_clears_coherently() {
        let snap = RatioSnapshot::new();
        assert_eq!(snap.load(), None);
        snap.publish([2560, 1440], [3840, 2160]);
        assert!((snap.load().unwrap() - (2.0 / 3.0)).abs() < 1e-5);
        // Takes max across axes so 16-pixel rounding on height doesn't over-bias.
        snap.publish([1280, 704], [1920, 1080]);
        assert!((snap.load().unwrap() - (1280.0 / 1920.0)).abs() < 1e-5);
        snap.publish([0, 1440], [3840, 2160]);
        assert_eq!(snap.load(), None);
        snap.publish([1920, 1080], [3840, 2160]);
        assert_eq!(snap.load(), Some(0.5));
        snap.clear();
        assert_eq!(snap.load(), None);
    }

    #[test]
    fn benchmark_mip_bias_adjust_throughput() {
        let (aniso, native) = console_desc(|w| {
            w[1] = 3;
            w[2] = 3;
            w[13] = 16;
            w[11] = 0.0f32.to_bits();
            w[12] = (-1.5849625f32).to_bits();
        });
        let iters = 200_000u32;
        let t0 = std::time::Instant::now();
        let mut acc = 0.0f32;
        for i in 0..iters {
            let ratio = if i & 1 == 0 { Some(2.0 / 3.0) } else { Some(0.5) };
            let (d, _) = apply_mode(aniso, Mode::Auto, ratio, Some(native));
            acc += d.MipLODBias;
        }
        let elapsed = t0.elapsed();
        assert!(acc.is_finite());
        let ns = elapsed.as_nanos() as f64 / f64::from(iters);
        eprintln!("[bench] mip_bias::apply_mode(Auto): {ns:.2} ns/sampler ({iters} iters in {elapsed:?})");
    }
}
