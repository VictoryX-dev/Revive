//! Immediate samplers: the console's four sampler words (the GPU's public
//! `SQ_IMG_SAMP_WORD0-3` layout) as a D3D12 static sampler.
//!
//! Word 0: address modes x, y, z (bits 0-8, 3 each), log2 of the maximum
//! anisotropy (9-11), comparison function (12-14), reduction (29-30: 0
//! filtering, 1 minimum, 2 maximum). Word 1: minimum and maximum LOD
//! (0-11, 12-23, unsigned 4.8). Word 2: LOD bias (0-13, signed 5.8),
//! magnification and minification filters (20-21, 22-23: point, linear,
//! anisotropic point, anisotropic linear), mip filter (26-27: none, point,
//! linear). Word 3: border colour (30-31: transparent black, opaque black,
//! opaque white, custom).
//!
//! Comparison is the sampling instruction's, not the sampler's: the console
//! encodes a comparison function in every sampler (D3D's default, less or
//! equal, when unused).

/// A static sampler in D3D12 terms; the integers are the `D3D12_FILTER`,
/// `D3D12_TEXTURE_ADDRESS_MODE`, `D3D12_COMPARISON_FUNC` and
/// `D3D12_STATIC_BORDER_COLOR` values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StaticSampler {
    pub filter: u32,
    /// U, V, W.
    pub address: [u32; 3],
    pub mip_lod_bias: f32,
    pub max_anisotropy: u32,
    pub comparison: u32,
    pub border: u32,
    pub min_lod: f32,
    pub max_lod: f32,
}

// The floats come from fixed-point fields: never NaN.
impl Eq for StaticSampler {}

impl StaticSampler {
    /// Decodes the four sampler words.
    pub fn from_words(w: [u32; 4]) -> Self {
        let bits = |word: u32, at: u32, n: u32| word >> at & ((1 << n) - 1);
        // wrap, mirror, clamp, mirror once; the half-border modes have no
        // D3D form and become their nearest.
        let address = |m: u32| [1, 2, 3, 5, 3, 5, 4, 5][m as usize];
        let (mag, min, mip) = (bits(w[2], 20, 2), bits(w[2], 22, 2), bits(w[2], 26, 2));
        let reduction = match bits(w[0], 29, 2) {
            1 => 2,
            2 => 3,
            _ => 0,
        };
        let filter = if mag >= 2 || min >= 2 {
            0x55 | reduction << 7
        } else {
            (min & 1) << 4 | (mag & 1) << 2 | u32::from(mip == 2) | reduction << 7
        };
        let lod = |v: u32| v as f32 / 256.0;
        // Without a mip filter the base level is sampled.
        let (min_lod, max_lod) = if mip == 0 {
            (0.0, 0.0)
        } else {
            (lod(bits(w[1], 0, 12)), lod(bits(w[1], 12, 12)))
        };
        StaticSampler {
            filter,
            address: [0, 3, 6].map(|at| address(bits(w[0], at, 3))),
            mip_lod_bias: ((bits(w[2], 0, 14) << 18) as i32 >> 18) as f32 / 256.0,
            max_anisotropy: 1 << bits(w[0], 9, 3).min(4),
            comparison: bits(w[0], 12, 3) + 1,
            // shortcut: a custom border colour (type 3, a table entry) becomes
            // transparent black; upgrade when a title uses one.
            border: bits(w[3], 30, 2) % 3,
            min_lod,
            max_lod,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_words_decode_to_defaults() {
        let sampler = StaticSampler::from_words([0; 4]);
        assert_eq!(
            sampler,
            StaticSampler {
                filter: 0,
                address: [1, 1, 1],
                mip_lod_bias: 0.0,
                max_anisotropy: 1,
                comparison: 1,
                border: 0,
                min_lod: 0.0,
                max_lod: 0.0,
            }
        );
    }

    #[test]
    fn address_modes_and_anisotropy_decode_from_word_zero() {
        let forms = [1, 2, 3, 5, 3, 5, 4, 5];
        for mode in 0..8u32 {
            let w0 = mode | mode << 3 | mode << 6;
            let sampler = StaticSampler::from_words([w0, 0, 0, 0]);
            assert_eq!(sampler.address, [forms[mode as usize]; 3], "mode {mode}");
        }
        assert_eq!(
            StaticSampler::from_words([0 | 1 << 3 | 2 << 6, 0, 0, 0]).address,
            [1, 2, 3]
        );
        assert_eq!(
            StaticSampler::from_words([3 | 4 << 3 | 5 << 6, 0, 0, 0]).address,
            [5, 3, 5]
        );
        assert_eq!(
            StaticSampler::from_words([6 | 7 << 3, 0, 0, 0]).address,
            [4, 5, 1]
        );
        let anisotropy = [1, 2, 4, 8, 16, 16, 16, 16];
        for bits in 0..8u32 {
            let sampler = StaticSampler::from_words([bits << 9, 0, 0, 0]);
            assert_eq!(
                sampler.max_anisotropy, anisotropy[bits as usize],
                "bits {bits}"
            );
        }
    }

    #[test]
    fn comparison_reduction_and_border_decode_from_word_zero_and_three() {
        for bits in 0..8u32 {
            let sampler = StaticSampler::from_words([bits << 12, 0, 0, 0]);
            assert_eq!(sampler.comparison, bits + 1, "comparison {bits}");
            assert_eq!(sampler.max_anisotropy, 1);
        }
        let reductions = [0, 2, 3, 0];
        for bits in 0..4u32 {
            let sampler = StaticSampler::from_words([bits << 29, 0, 0, 0]);
            assert_eq!(
                sampler.filter,
                reductions[bits as usize] << 7,
                "reduction {bits}"
            );
        }
        let anisotropic = StaticSampler::from_words([2 << 29, 0, 2 << 20, 0]);
        assert_eq!(anisotropic.filter, 0x55 | 3 << 7);
        let borders = [0, 1, 2, 0];
        for bits in 0..4u32 {
            let sampler = StaticSampler::from_words([0, 0, 0, bits << 30]);
            assert_eq!(sampler.border, borders[bits as usize], "border {bits}");
        }
    }

    #[test]
    fn filter_combines_magnification_minification_mip_and_reduction() {
        for mag in 0..4u32 {
            for min in 0..4u32 {
                for mip in 0..4u32 {
                    let w2 = mag << 20 | min << 22 | mip << 26;
                    let expected = if mag >= 2 || min >= 2 {
                        0x55
                    } else {
                        (min & 1) << 4 | (mag & 1) << 2 | u32::from(mip == 2)
                    };
                    let sampler = StaticSampler::from_words([0, 0, w2, 0]);
                    assert_eq!(sampler.filter, expected, "mag {mag} min {min} mip {mip}");
                }
            }
        }
        for bits in 0..4u32 {
            let reductions = [0, 2, 3, 0];
            let sampler = StaticSampler::from_words([bits << 29, 0, 3 << 22, 0]);
            assert_eq!(sampler.filter, 0x55 | reductions[bits as usize] << 7);
        }
    }

    #[test]
    fn lod_range_comes_from_word_one_unless_the_mip_filter_is_absent() {
        let w1 = 0x180 | 0x500 << 12;
        let sampler = StaticSampler::from_words([0, w1, 1 << 26, 0]);
        assert_eq!(sampler.min_lod, 1.5);
        assert_eq!(sampler.max_lod, 5.0);
        assert_eq!(sampler.filter, 0);

        let full = StaticSampler::from_words([0, 0xFFF << 12, 2 << 26, 0]);
        assert_eq!(full.min_lod, 0.0);
        assert_eq!(full.max_lod, 4095.0 / 256.0);
        assert_eq!(full.filter, 1);

        let no_mip = StaticSampler::from_words([0, w1, 0, 0]);
        assert_eq!(no_mip.min_lod, 0.0);
        assert_eq!(no_mip.max_lod, 0.0);
    }

    #[test]
    fn lod_bias_sign_extends_fourteen_bits_from_word_two() {
        let cases = [
            (0u32, 0.0f32),
            (1, 1.0 / 256.0),
            (0x100, 1.0),
            (0x1FFF, 8191.0 / 256.0),
            (0x2000, -32.0),
            (0x3FFF, -1.0 / 256.0),
        ];
        for (bits, expected) in cases {
            let sampler = StaticSampler::from_words([0, 0, bits, 0]);
            assert_eq!(sampler.mip_lod_bias, expected, "bias bits {bits:#x}");
        }
        let with_high = StaticSampler::from_words([0, 0, 0x3FFF | 3 << 22, 0]);
        assert_eq!(with_high.mip_lod_bias, -1.0 / 256.0);
        assert_eq!(with_high.filter, 0x55);
    }
}
