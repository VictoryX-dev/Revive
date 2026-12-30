//! HDR10 presentation (`REVIVE_HDR=1`): queries the host display's HDR luminance
//! via `IDXGIOutput6::GetDesc1` for `XDisplayTryEnableHdrMode` and configures
//! the swap chain color space (`DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`).
//!
//! Ported from Darner (`host/hdr.rs`, GPL-3.0-or-later).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_COLOR_SPACE_TYPE, DXGI_FORMAT,
    DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_OUTPUT_DESC1, IDXGIFactory1, IDXGIOutput6, IDXGISwapChain3,
};
use windows::core::Interface;

static HDR_ACTIVE: AtomicBool = AtomicBool::new(false);
static SCRGB_HDR: AtomicBool = AtomicBool::new(false);

/// Whether HDR10 output was opted in via `REVIVE_HDR=1`.
pub fn hdr_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("REVIVE_HDR").is_ok_and(|v| asked_on(&v))
            || std::env::var("DARNER_HDR").is_ok_and(|v| asked_on(&v))
    })
}

/// Whether a `REVIVE_HDR` value asks for HDR10: `1`, the spaces around it
/// left out (a cmd line's `set REVIVE_HDR=1 && ...` leaves `1 `, which kept
/// HDR off with nothing said), as `REVIVE_HDR_PAPER_WHITE` is read.
fn asked_on(value: &str) -> bool {
    value.trim() == "1"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdr_is_asked_for_by_1_with_spaces_around_it() {
        // `set REVIVE_HDR=1 && revive-runtime.exe ...` in cmd leaves `1 `.
        for v in ["1", "1 ", " 1", "\t1\r\n"] {
            assert!(asked_on(v), "{v:?} asks for HDR");
        }
        for v in ["", "0", " 0 ", "10", "on"] {
            assert!(!asked_on(v), "{v:?} does not");
        }
    }

    #[test]
    fn each_back_buffer_format_gets_its_own_color_space() {
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM};
        for hdr in [false, true] {
            // Linear scRGB with HDR on or off, also after a resize from HDR10.
            assert_eq!(color_space(DXGI_FORMAT_R16G16B16A16_FLOAT, hdr), DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709);
            for format in [DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM] {
                assert_eq!(color_space(format, hdr), DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
            }
        }
        assert_eq!(color_space(DXGI_FORMAT_R10G10B10A2_UNORM, false), DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
        assert_eq!(color_space(DXGI_FORMAT_R10G10B10A2_UNORM, true), DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020);
    }

    #[test]
    fn a_peak_override_that_is_no_finite_number_is_ignored() {
        for v in ["nan", "NaN", "inf", "-inf", "", "bright"] {
            assert_eq!(peak_override(v), None, "{v:?}");
        }
        assert_eq!(peak_override(" 800 "), Some(800.0));
        assert_eq!(peak_override("1"), Some(200.0));
        assert_eq!(peak_override("20000"), Some(10_000.0));
    }

    #[test]
    fn reported_luminance_is_finite_and_full_frame_never_exceeds_the_peak() {
        assert_eq!(luminance(0.01, 800.0, 400.0, None), [0.01, 800.0, 400.0]);
        assert_eq!(luminance(0.0, 0.0, 0.0, None), [0.001, 1000.0, 1000.0]);
        assert_eq!(luminance(f32::NAN, f32::NAN, f32::NAN, None), [0.001, 1000.0, 1000.0]);
        assert_eq!(luminance(0.01, 400.0, 600.0, None), [0.01, 400.0, 400.0]);
        assert_eq!(luminance(0.01, 1000.0, 600.0, Some(500.0)), [0.01, 500.0, 500.0]);
        assert_eq!(luminance(0.01, 400.0, 300.0, Some(1500.0)), [0.01, 1500.0, 300.0]);
        assert_eq!(luminance(30000.0, 20000.0, 15000.0, None), [0.001, 10000.0, 10000.0]);
        assert_eq!(luminance(400.0, 400.0, 300.0, None), [0.001, 400.0, 300.0]);
    }
}

/// Whether the swap chain is currently presenting in HDR10 (PQ / BT.2020).
pub fn hdr_active() -> bool {
    HDR_ACTIVE.load(Ordering::Relaxed)
}

/// One linear scRGB unit represents 80 nits. Keep SDR UI at unity unless
/// the monitor and the selected output mode both support HDR.
pub(crate) fn linear_ui_white() -> f32 {
    if SCRGB_HDR.load(Ordering::Relaxed) { paper_white() } else { 80.0 }
}

/// SDR UI paper white brightness in nits on an HDR10 output (`REVIVE_HDR_PAPER_WHITE`, 80..=500, default 150).
pub fn paper_white() -> f32 {
    static NITS: OnceLock<f32> = OnceLock::new();
    *NITS.get_or_init(|| {
        std::env::var("REVIVE_HDR_PAPER_WHITE")
            .or_else(|_| std::env::var("DARNER_HDR_PAPER_WHITE"))
            .ok()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(150.0)
            .clamp(80.0, 500.0)
    })
}

fn output_name(desc: &DXGI_OUTPUT_DESC1) -> String {
    let end = desc
        .DeviceName
        .iter()
        .position(|c| *c == 0)
        .unwrap_or(desc.DeviceName.len());
    String::from_utf16_lossy(&desc.DeviceName[..end])
}

/// Host output HDR should follow. Adapter 0 is the integrated GPU on a
/// Ryzen desktop, so the first output is often the 400-nit panel and the
/// dedicated card's display is never read.
fn output_desc() -> Option<DXGI_OUTPUT_DESC1> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let pq = DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
        let mut best: Option<DXGI_OUTPUT_DESC1> = None;
        let mut adapter_index = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(adapter_index) {
            let mut output_index = 0u32;
            while let Ok(output) = adapter.EnumOutputs(output_index) {
                if let Ok(desc) = output.cast::<IDXGIOutput6>().and_then(|o| o.GetDesc1()) {
                    let hdr = desc.ColorSpace == pq;
                    let replace = match &best {
                        None => true,
                        Some(cur) => {
                            let cur_hdr = cur.ColorSpace == pq;
                            (hdr && !cur_hdr)
                                || (hdr == cur_hdr && desc.MaxLuminance > cur.MaxLuminance)
                        }
                    };
                    if replace {
                        best = Some(desc);
                    }
                }
                output_index += 1;
            }
            adapter_index += 1;
        }
        best
    }
}

/// A `REVIVE_HDR_MAX_NITS` value, clamped to 200..=10000 nits; `None` if it
/// is no finite number (`nan` parses, and passes through `clamp`).
fn peak_override(value: &str) -> Option<f32> {
    value.trim().parse::<f32>().ok().filter(|n| n.is_finite()).map(|n| n.clamp(200.0, 10_000.0))
}

/// `[min, max, max_full_frame]` in nits from what the display reports, with
/// defaults for values it leaves out; the full-frame value is at most the peak.
fn luminance(min: f32, max: f32, max_full: f32, override_max: Option<f32>) -> [f32; 3] {
    let own_max = if max > 100.0 && max.is_finite() { max.min(10000.0) } else { 1000.0 };
    let max_full = if max_full > 100.0 && max_full.is_finite() { max_full } else { own_max };
    let max = override_max.filter(|v| v.is_finite() && *v > 0.001).unwrap_or(own_max).min(10000.0);
    let min = if min > 0.0 && min < max { min } else { 0.001 };
    [min, max, max_full.min(max)]
}

/// Host display HDR luminance `[min, max, max_full_frame]` in nits when
/// `REVIVE_HDR=1` and the Windows display is in HDR mode.
pub fn display_info() -> Option<[f32; 3]> {
    static INFO: OnceLock<Option<[f32; 3]>> = OnceLock::new();
    *INFO.get_or_init(|| {
        if !hdr_enabled() {
            return None;
        }
        let Some(d) = output_desc() else {
            tracing::warn!("HDR: could not query DXGI output; falling back to SDR");
            return None;
        };
        tracing::info!(
            device = %output_name(&d),
            color_space = d.ColorSpace.0,
            min_nits = d.MinLuminance,
            max_nits = d.MaxLuminance,
            max_full_nits = d.MaxFullFrameLuminance,
            "HDR display output queried via DXGI"
        );
        if d.ColorSpace != DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 {
            tracing::warn!(
                color_space = d.ColorSpace.0,
                "HDR: Windows display is not in HDR mode; falling back to SDR"
            );
            return None;
        }
        let override_max = std::env::var("REVIVE_HDR_MAX_NITS")
            .or_else(|_| std::env::var("DARNER_HDR_MAX_NITS"))
            .ok()
            .and_then(|v| peak_override(&v));
        Some(luminance(d.MinLuminance, d.MaxLuminance, d.MaxFullFrameLuminance, override_max))
    })
}

/// The color space of a back buffer of `format`: FP16 is linear scRGB (a G22
/// tag does not fit it, and where DXGI refuses that, a swap chain resized from
/// HDR10 could keep PQ), 10-bit is PQ if `hdr`, all else is sRGB.
fn color_space(format: DXGI_FORMAT, hdr: bool) -> DXGI_COLOR_SPACE_TYPE {
    match format {
        DXGI_FORMAT_R16G16B16A16_FLOAT => DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709,
        DXGI_FORMAT_R10G10B10A2_UNORM if hdr => DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
        _ => DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
    }
}

/// Sets the swap chain color space for its back buffer format: HDR10 when
/// `REVIVE_HDR=1` is active and the buffer is 10-bit (`DXGI_FORMAT_R10G10B10A2_UNORM`).
pub(crate) fn apply_swap_chain(swap_chain: &IDXGISwapChain3, format: DXGI_FORMAT) {
    let hdr = display_info().is_some();
    let cs = color_space(format, hdr);
    let want_hdr = cs == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
    let result = unsafe { swap_chain.SetColorSpace1(cs) };
    let ok = result.is_ok();
    HDR_ACTIVE.store(want_hdr && ok, Ordering::Relaxed);
    SCRGB_HDR.store(hdr && format == DXGI_FORMAT_R16G16B16A16_FLOAT && ok, Ordering::Relaxed);
    if let Err(error) = result {
        tracing::warn!(%error, color_space = cs.0, "swap chain rejected the requested color space");
    } else if want_hdr {
        tracing::info!("swap chain: HDR10 (DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020) active");
    }
}
