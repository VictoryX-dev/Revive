//! Samplers as the host describes them, from the console's sampler
//! description (`CreateSamplerX`), which names the hardware's sampler
//! fields. (Immediate samplers in shader code come decoded with the
//! translation.)

use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;

/// The fields both forms share.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Fields {
    /// Point 0, bilinear 1, anisotropic point 2, anisotropic bilinear 3.
    mag: u32,
    min: u32,
    /// None 0, point 1, linear 2.
    mip: u32,
    /// Plain 0, minimum 1, maximum 2.
    mode: u32,
    /// Host address modes.
    address: [u32; 3],
    anisotropy: u32,
    /// Host comparison function.
    compare: u32,
    min_lod: f32,
    max_lod: f32,
    bias: f32,
    border: [f32; 4],
}

impl Fields {
    fn host(&self) -> D3D12_SAMPLER_DESC {
        let linear = |f: u32| u32::from(f == 1 || f == 3);
        let aniso = self.mag >= 2 || self.min >= 2;
        // The console compares when the instruction says so, with the
        // sampler's function; the host needs a comparison sampler for that.
        // A sampler given a real test (less ... greater-or-equal) is one;
        // never, always and none are plain samplers.
        const LESS: u32 = 2;
        const GREATER_EQUAL: u32 = 7;
        let compares = (LESS..=GREATER_EQUAL).contains(&self.compare);
        let reduction = match self.mode {
            1 => 2,
            2 => 3,
            _ => u32::from(compares),
        };
        let filter = if aniso {
            0x55
        } else {
            linear(self.min) << 4 | linear(self.mag) << 2 | u32::from(self.mip == 2)
        };
        D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER((reduction << 7 | filter) as i32),
            AddressU: D3D12_TEXTURE_ADDRESS_MODE(self.address[0] as i32),
            AddressV: D3D12_TEXTURE_ADDRESS_MODE(self.address[1] as i32),
            AddressW: D3D12_TEXTURE_ADDRESS_MODE(self.address[2] as i32),
            MipLODBias: self.bias,
            MaxAnisotropy: if aniso {
                raised(self.anisotropy.clamp(1, 16), true, anisotropy_floor())
            } else {
                1
            },
            ComparisonFunc: D3D12_COMPARISON_FUNC(self.compare.max(1) as i32),
            BorderColor: self.border,
            MinLOD: self.min_lod,
            // Without a mip filter the console samples mip 0 only.
            MaxLOD: if self.mip == 0 {
                self.min_lod
            } else {
                self.max_lod
            },
        }
    }
}

/// `VICTORYX_SECONDARY_BIAS=0` (or `off`) leaves out the title's secondary bias
/// (word 12), as before; on unless so set.
/// Ported from `iceboerg00/larp-amd` (`amd-4.7`) / `SousaTrashBin/larp` (`6827d49`, GPL-3.0-or-later).
fn secondary_bias_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let off = std::env::var("VICTORYX_SECONDARY_BIAS")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
        if off {
            tracing::info!("samplers: the title's secondary level bias is left out (VICTORYX_SECONDARY_BIAS=0)");
        }
        !off
    })
}

/// Logs the first 16 distinct `(first, second)` bias pairs seen from the title.
fn note_bias(first: f32, second: f32, bias: f32) {
    use std::sync::Mutex;
    static SEEN: Mutex<Vec<(u32, u32)>> = Mutex::new(Vec::new());
    let key = (first.to_bits(), second.to_bits());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() < 16 && !seen.contains(&key) {
        seen.push(key);
        tracing::info!(first, second, host = bias, "samplers: the title's level bias (its upscaler's is the second)");
    }
}

/// The title's level bias as the host takes it: words 11 and 12 ([`level_bias`]),
/// with word 12 omitted under `VICTORYX_SECONDARY_BIAS=0`.
pub(crate) fn title_bias(words: &[u32; 27]) -> f32 {
    let second = if secondary_bias_on() { f32::from_bits(words[12]) } else { 0.0 };
    level_bias(f32::from_bits(words[11]), second)
}

/// Combines the console's primary `LOD_BIAS` (word 11) and secondary
/// `LOD_BIAS_SEC` (word 12, signed 1.4 range `[-2.0, 1.9375]`), where the title
/// places its upscaler's negative LOD bias (e.g. `-1.58` at 2/3 scale), clamped
/// to D3D12's `[D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX]`.
fn level_bias(first: f32, second: f32) -> f32 {
    const SECOND: (f32, f32) = (-2.0, 31.0 / 16.0);
    let number = |v: f32| if v.is_finite() { v } else { 0.0 };
    let sum = number(first) + number(second).clamp(SECOND.0, SECOND.1);
    sum.clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX)
}

/// `VICTORYX_ANISOTROPY=<2..16>`: anisotropic samplers filter at this level at
/// least (the console asks for 2x to 8x). Unset / `0` / `off` keeps the title's
/// levels. Ported from `iceboerg00/larp-amd` (`amd-4.7`) / `SousaTrashBin/larp` (`a46b0a1`, GPL-3.0-or-later).
pub(crate) fn anisotropy_floor() -> Option<u32> {
    static FLOOR: OnceLock<Option<u32>> = OnceLock::new();
    *FLOOR.get_or_init(|| {
        let text = std::env::var("VICTORYX_ANISOTROPY").ok();
        let floor = parse_floor(text.as_deref());
        if let Some(n) = floor {
            tracing::info!("samplers: anisotropic ones filter at {n}x at least (VICTORYX_ANISOTROPY)");
        }
        floor
    })
}

fn parse_floor(text: Option<&str>) -> Option<u32> {
    let n: u32 = text?.trim().trim_end_matches(['x', 'X']).parse().ok()?;
    (2..=16).contains(&n).then_some(n)
}

/// Raises anisotropic sampler `level` (`> 1`) to at least `floor` (capped at 16).
pub(crate) fn raised(level: u32, anisotropic: bool, floor: Option<u32>) -> u32 {
    match floor {
        Some(n) if anisotropic && level > 1 => level.max(n).min(16),
        _ => level,
    }
}

/// The console's sampler description (27 words): flags, magnification,
/// minification, mip and depth filters, filter mode, three address modes,
/// minimum and maximum LOD, LOD bias, secondary bias, anisotropy, its bias
/// and threshold, comparison, border color, then tuning words.
pub(crate) fn console(words: &[u32; 27]) -> D3D12_SAMPLER_DESC {
    let f = |i: usize| f32::from_bits(words[i]);
    let bias = title_bias(words);
    note_bias(f(11), f(12), bias);
    Fields {
        mag: words[1],
        min: words[2],
        mip: words[3],
        mode: words[5],
        address: [words[6], words[7], words[8]],
        min_lod: f(9),
        max_lod: f(10),
        bias,
        anisotropy: words[13],
        compare: words[16],
        border: [f(17), f(18), f(19), f(20)],
    }
    .host()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn described(first: f32, second: f32) -> [u32; 27] {
        let mut words = [0u32; 27];
        words[11] = first.to_bits();
        words[12] = second.to_bits();
        words
    }

    #[test]
    fn the_secondary_bias_reaches_the_host_sampler() {
        assert_eq!(title_bias(&described(0.0, -2.0)), -2.0);
        assert_eq!(title_bias(&described(0.0, -1.585)), -1.585);
        assert_eq!(title_bias(&described(0.0, 0.0)), 0.0);
        assert_eq!(title_bias(&described(0.5, 0.0)), 0.5);
        assert_eq!(title_bias(&described(0.5, -1.5)), -1.0);
    }

    #[test]
    fn a_bias_stays_within_what_the_hardware_and_the_host_take() {
        assert_eq!(level_bias(0.0, -2.585), -2.0);
        assert_eq!(level_bias(0.0, 3.0), 1.9375);
        assert_eq!(level_bias(-15.0, -2.0), -16.0);
        assert_eq!(level_bias(15.0, 1.0), 15.99);
        assert_eq!(level_bias(f32::NAN, -2.0), -2.0);
        assert_eq!(level_bias(0.5, f32::INFINITY), 0.5);
    }

    #[test]
    fn anisotropy_floor_reads_level_and_only_raises_anisotropic_samplers() {
        assert_eq!(parse_floor(None), None);
        assert_eq!(parse_floor(Some("16")), Some(16));
        assert_eq!(parse_floor(Some(" 8x ")), Some(8));
        for bad in ["", "0", "1", "17", "on", "off", "-4"] {
            assert_eq!(parse_floor(Some(bad)), None, "{bad}");
        }
        assert_eq!(raised(4, true, None), 4);
        assert_eq!(raised(4, true, Some(16)), 16);
        assert_eq!(raised(2, true, Some(8)), 8);
        assert_eq!(raised(16, true, Some(8)), 16);
        assert_eq!(raised(1, true, Some(16)), 1);
        assert_eq!(raised(4, false, Some(16)), 4);
    }
}
