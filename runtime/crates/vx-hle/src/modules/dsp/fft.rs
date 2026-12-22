//! Safe 2048-point real-to-complex and complex-to-real transforms built on a
//! 1024-point radix-2 decimation-in-time complex FFT over split SoA arrays.
#![forbid(unsafe_code)]

use std::sync::OnceLock;

pub(super) const FFT_SIZE: usize = 2048;
pub(super) const HALF_BINS: usize = FFT_SIZE / 2;
pub(super) const CFFT_SIZE: usize = FFT_SIZE / 2;
pub(super) const CFFT_HALF: usize = CFFT_SIZE / 2;
pub(super) const CFFT_LOG2: u32 = CFFT_SIZE.trailing_zeros();
pub(super) const IFFT_SCALE: f32 = 2.0 / (FFT_SIZE as f32);

const SWAP_PAIR_COUNT: usize = (CFFT_SIZE - (1 << (CFFT_LOG2 / 2))) / 2;

const _: () = assert!(FFT_SIZE.is_power_of_two() && CFFT_SIZE >= 8);
const _: () = assert!(HALF_BINS == CFFT_SIZE);
const _: () = assert!(super::BLOCK_SIZE == CFFT_SIZE);

/// SoA spectrum of `HALF_BINS` complex frequency bins (`0..HALF_BINS`),
/// also used as the 1024-point complex FFT working buffer (`CFFT_SIZE == HALF_BINS`).
#[repr(C, align(64))]
#[derive(Clone)]
pub(super) struct Spectrum {
    pub(super) re: [f32; HALF_BINS],
    pub(super) im: [f32; HALF_BINS],
}

impl Spectrum {
    pub(super) const ZERO: Self = Self {
        re: [0.0; HALF_BINS],
        im: [0.0; HALF_BINS],
    };
}

pub(super) struct FftPlan {
    bit_rev_9: [u16; CFFT_HALF],
    swap_pairs: [(u16, u16); SWAP_PAIR_COUNT],
    /// Entries `half..2 * half` hold `W_{2 * half}^k` for `stage in 2..CFFT_LOG2`.
    fwd_twiddles: Spectrum,
    inv_twiddles: Spectrum,
    /// Unpack/pack twiddle `T_k = -i * W_{FFT_SIZE}^k` for `k in 0..CFFT_HALF`.
    r2c_re: [f32; CFFT_HALF],
    r2c_im: [f32; CFFT_HALF],
}

static FFT_PLAN: OnceLock<FftPlan> = OnceLock::new();

pub(super) fn fft_plan() -> &'static FftPlan {
    FFT_PLAN.get_or_init(|| {
        let mut bit_rev_9 = [0u16; CFFT_HALF];
        let shift9 = u16::BITS - (CFFT_LOG2 - 1);
        for (q, slot) in bit_rev_9.iter_mut().enumerate() {
            *slot = (q as u16).reverse_bits() >> shift9;
        }

        let mut swap_pairs = [(0u16, 0u16); SWAP_PAIR_COUNT];
        let mut pair_idx = 0usize;
        let shift10 = u16::BITS - CFFT_LOG2;
        for i in 0..CFFT_SIZE {
            let j = ((i as u16).reverse_bits() >> shift10) as usize;
            if i < j {
                swap_pairs[pair_idx] = (i as u16, j as u16);
                pair_idx += 1;
            }
        }
        assert_eq!(pair_idx, SWAP_PAIR_COUNT);

        let mut fwd_twiddles = Spectrum::ZERO;
        let mut inv_twiddles = Spectrum::ZERO;
        for stage in 2..CFFT_LOG2 {
            let half = 1usize << stage;
            let len = (half << 1) as f64;
            for k in 0..half {
                let angle = 2.0 * std::f64::consts::PI * (k as f64) / len;
                let (sin, cos) = angle.sin_cos();
                let (c, s) = (cos as f32, sin as f32);
                fwd_twiddles.re[half + k] = c;
                fwd_twiddles.im[half + k] = -s;
                inv_twiddles.re[half + k] = c;
                inv_twiddles.im[half + k] = s;
            }
        }

        let mut r2c_re = [0.0f32; CFFT_HALF];
        let mut r2c_im = [0.0f32; CFFT_HALF];
        for k in 0..CFFT_HALF {
            let angle = std::f64::consts::PI * (k as f64) / (CFFT_SIZE as f64);
            let (sin, cos) = angle.sin_cos();
            r2c_re[k] = (-sin) as f32;
            r2c_im[k] = (-cos) as f32;
        }

        FftPlan {
            bit_rev_9,
            swap_pairs,
            fwd_twiddles,
            inv_twiddles,
            r2c_re,
            r2c_im,
        }
    })
}

/// Packs `BLOCK_SIZE` real samples (followed by `BLOCK_SIZE` implicit zeros)
/// into `z[j] = x[2j] + i * x[2j + 1]` in 10-bit bit-reversed order, with
/// stage-0 (`half = 1`) butterflies pre-applied by duplicating each sample into
/// its paired odd slot (`z[j + CFFT_HALF] == 0`).
#[inline]
pub(super) fn pack_zero_padded_input(
    input: &[f32; super::BLOCK_SIZE],
    dst: &mut Spectrum,
    plan: &FftPlan,
) {
    for q in 0..CFFT_HALF {
        let j = plan.bit_rev_9[q] as usize;
        let even = input[2 * j];
        let odd = input[2 * j + 1];
        dst.re[2 * q] = even;
        dst.re[2 * q + 1] = even;
        dst.im[2 * q] = odd;
        dst.im[2 * q + 1] = odd;
    }
}

#[inline]
pub(super) fn bit_reverse_swap(buf: &mut Spectrum, plan: &FftPlan) {
    for &(i, j) in &plan.swap_pairs {
        buf.re.swap(i as usize, j as usize);
        buf.im.swap(i as usize, j as usize);
    }
}

#[inline(always)]
fn butterfly_block(
    ur: &mut [f32],
    ui: &mut [f32],
    vr: &mut [f32],
    vi: &mut [f32],
    wr: &[f32],
    wi: &[f32],
) {
    let len = ur
        .len()
        .min(ui.len())
        .min(vr.len())
        .min(vi.len())
        .min(wr.len())
        .min(wi.len());
    let ur = &mut ur[..len];
    let ui = &mut ui[..len];
    let vr = &mut vr[..len];
    let vi = &mut vi[..len];
    let wr = &wr[..len];
    let wi = &wi[..len];
    for k in 0..len {
        let (ar, ai) = (ur[k], ui[k]);
        let (br, bi) = (vr[k], vi[k]);
        let (cr, ci) = (wr[k], wi[k]);
        let tr = br * cr - bi * ci;
        let ti = br * ci + bi * cr;
        ur[k] = ar + tr;
        ui[k] = ai + ti;
        vr[k] = ar - tr;
        vi[k] = ai - ti;
    }
}

/// In-place 1024-point radix-2 DIT FFT on bit-reversed SoA buffers (unnormalized).
/// When `SKIP_STAGE0` is true, the caller already folded stage 0 during zero-padded
/// input packing.
pub(super) fn fft1024<const INVERSE: bool, const SKIP_STAGE0: bool>(
    buf: &mut Spectrum,
    plan: &FftPlan,
) {
    if !SKIP_STAGE0 {
        for (rc, ic) in buf.re.chunks_exact_mut(2).zip(buf.im.chunks_exact_mut(2)) {
            let (ur, tr) = (rc[0], rc[1]);
            let (ui, ti) = (ic[0], ic[1]);
            rc[0] = ur + tr;
            ic[0] = ui + ti;
            rc[1] = ur - tr;
            ic[1] = ui - ti;
        }
    }

    // Stage 1: half = 2, twiddles = [1, ∓i].
    for (rc, ic) in buf.re.chunks_exact_mut(4).zip(buf.im.chunks_exact_mut(4)) {
        let (u0r, u0i) = (rc[0], ic[0]);
        let (t0r, t0i) = (rc[2], ic[2]);
        rc[0] = u0r + t0r;
        ic[0] = u0i + t0i;
        rc[2] = u0r - t0r;
        ic[2] = u0i - t0i;

        let (u1r, u1i) = (rc[1], ic[1]);
        let (v1r, v1i) = (rc[3], ic[3]);
        let (t1r, t1i) = if INVERSE { (-v1i, v1r) } else { (v1i, -v1r) };
        rc[1] = u1r + t1r;
        ic[1] = u1i + t1i;
        rc[3] = u1r - t1r;
        ic[3] = u1i - t1i;
    }

    let tw = if INVERSE {
        &plan.inv_twiddles
    } else {
        &plan.fwd_twiddles
    };
    for stage in 2..CFFT_LOG2 {
        let half = 1usize << stage;
        let step = half << 1;
        let wr = &tw.re[half..step];
        let wi = &tw.im[half..step];
        for (rc, ic) in buf
            .re
            .chunks_exact_mut(step)
            .zip(buf.im.chunks_exact_mut(step))
        {
            let (ur, vr) = rc.split_at_mut(half);
            let (ui, vi) = ic.split_at_mut(half);
            butterfly_block(ur, ui, vr, vi, wr, wi);
        }
    }
}

/// Unpacks a 1024-point complex DFT of `z[n] = x[2n] + i * x[2n + 1]` into bins
/// `0..HALF_BINS` of the 2048-point real DFT (Nyquist is omitted, matching the
/// title's IR partition format).
pub(super) fn r2c_unpack(src: &Spectrum, dst: &mut Spectrum, plan: &FftPlan) {
    dst.re[0] = src.re[0] + src.im[0];
    dst.im[0] = 0.0;
    dst.re[CFFT_HALF] = src.re[CFFT_HALF];
    dst.im[CFFT_HALF] = -src.im[CFFT_HALF];
    for k in 1..CFFT_HALF {
        let nk = CFFT_SIZE - k;
        let (ar, ai) = (src.re[k], src.im[k]);
        let (br, bi) = (src.re[nk], src.im[nk]);
        let er = 0.5 * (ar + br);
        let ei = 0.5 * (ai - bi);
        let dr = 0.5 * (ar - br);
        let di = 0.5 * (ai + bi);
        let (tr, ti) = (plan.r2c_re[k], plan.r2c_im[k]);
        let pr = tr * dr - ti * di;
        let pi = tr * di + ti * dr;
        dst.re[k] = er + pr;
        dst.im[k] = ei + pi;
        dst.re[nk] = er - pr;
        dst.im[nk] = pi - ei;
    }
}

/// Packs conjugate-symmetric bins `0..HALF_BINS` (with Nyquist zeroed) in-place
/// into `2 * Z[k]` so an unnormalized 1024-point inverse FFT yields `2 * x[2n]`
/// in `re` and `2 * x[2n + 1]` in `im`, matching `IFFT_SCALE = 2.0 / FFT_SIZE`.
pub(super) fn c2r_pack(buf: &mut Spectrum, plan: &FftPlan) {
    buf.im[0] = buf.re[0];
    buf.re[CFFT_HALF] *= 2.0;
    buf.im[CFFT_HALF] *= -2.0;
    for k in 1..CFFT_HALF {
        let nk = CFFT_SIZE - k;
        let (ar, ai) = (buf.re[k], buf.im[k]);
        let (br, bi) = (buf.re[nk], buf.im[nk]);
        let er = ar + br;
        let ei = ai - bi;
        let dr = ar - br;
        let di = ai + bi;
        let (tr, ti) = (plan.r2c_re[k], plan.r2c_im[k]);
        let pr = tr * dr + ti * di;
        let pi = tr * di - ti * dr;
        buf.re[k] = er + pr;
        buf.im[k] = ei + pi;
        buf.re[nk] = er - pr;
        buf.im[nk] = pi - ei;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fft1024_roundtrip_and_skip_stage0_packing_match() {
        let plan = fft_plan();
        let orig_re: [f32; CFFT_SIZE] = std::array::from_fn(|i| ((i * 17) as f32 * 0.031).sin());
        let orig_im: [f32; CFFT_SIZE] =
            std::array::from_fn(|i| ((i * 11) as f32 * 0.019).cos() * 0.5);
        let inv_cfft = 1.0 / (CFFT_SIZE as f32);

        let mut buf = Box::new(Spectrum {
            re: orig_re,
            im: orig_im,
        });
        bit_reverse_swap(&mut buf, plan);
        fft1024::<false, false>(&mut buf, plan);
        bit_reverse_swap(&mut buf, plan);
        fft1024::<true, false>(&mut buf, plan);
        for i in 0..CFFT_SIZE {
            let err_re = (buf.re[i] * inv_cfft - orig_re[i]).abs();
            let err_im = (buf.im[i] * inv_cfft - orig_im[i]).abs();
            assert!(
                err_re < 1e-4 && err_im < 1e-4,
                "fft1024 roundtrip mismatch at {i}: {err_re}, {err_im}"
            );
        }

        // Verify `pack_zero_padded_input` + `SKIP_STAGE0 = true` equals explicit zero-padded stage 0.
        let samples: [f32; super::super::BLOCK_SIZE] =
            std::array::from_fn(|i| ((i * 23) as f32 * 0.013).sin());
        let mut fast = Box::new(Spectrum::ZERO);
        pack_zero_padded_input(&samples, &mut fast, plan);
        fft1024::<false, true>(&mut fast, plan);

        let mut full = Box::new(Spectrum::ZERO);
        for j in 0..CFFT_HALF {
            full.re[j] = samples[2 * j];
            full.im[j] = samples[2 * j + 1];
        }
        bit_reverse_swap(&mut full, plan);
        fft1024::<false, false>(&mut full, plan);

        assert_eq!(fast.re, full.re);
        assert_eq!(fast.im, full.im);
    }
}

#[cfg(test)]
mod fft_more_tests {
    use super::*;

    fn forward_2048(x: &[f32]) -> Spectrum {
        let plan = fft_plan();
        let mut buf = Box::new(Spectrum::ZERO);
        for n in 0..CFFT_SIZE {
            buf.re[n] = x[2 * n];
            buf.im[n] = x[2 * n + 1];
        }
        bit_reverse_swap(&mut buf, &plan);
        fft1024::<false, false>(&mut buf, &plan);
        let mut out = Box::new(Spectrum::ZERO);
        r2c_unpack(&buf, &mut out, &plan);
        *out
    }

    fn dft_bin(bin: usize, x: &[f32]) -> (f64, f64) {
        let mut re = 0.0f64;
        let mut im = 0.0f64;
        for (n, &v) in x.iter().enumerate() {
            let angle =
                2.0 * std::f64::consts::PI * ((bin * n) % FFT_SIZE) as f64 / FFT_SIZE as f64;
            let (s, c) = angle.sin_cos();
            re += f64::from(v) * c;
            im -= f64::from(v) * s;
        }
        (re, im)
    }

    #[test]
    fn plan_bit_reversals_swap_pairs_and_twiddles_match_their_trig_values() {
        let plan = fft_plan();
        assert_eq!(
            (
                FFT_SIZE,
                HALF_BINS,
                CFFT_SIZE,
                CFFT_HALF,
                CFFT_LOG2,
                SWAP_PAIR_COUNT
            ),
            (2048, 1024, 1024, 512, 10, 496)
        );
        assert_eq!(IFFT_SCALE, 2.0f32 / 2048.0);
        let bitrev = |q: u16, bits: u32| q.reverse_bits() >> (u16::BITS - bits);
        for q in 0..CFFT_HALF {
            let q = q as u16;
            assert_eq!(
                plan.bit_rev_9[q as usize],
                bitrev(q, CFFT_LOG2 - 1),
                "q {q}"
            );
            assert_eq!(plan.bit_rev_9[plan.bit_rev_9[q as usize] as usize], q);
        }
        assert_eq!(plan.bit_rev_9[0], 0);
        assert_eq!(plan.bit_rev_9[1], 256);

        let mut seen = [false; CFFT_SIZE];
        for &(i, j) in &plan.swap_pairs {
            let (i, j) = (i as usize, j as usize);
            assert!(i < j && j < CFFT_SIZE, "{i} {j}");
            assert!(!seen[i] && !seen[j], "{i} {j}");
            seen[i] = true;
            seen[j] = true;
            assert_eq!(j, bitrev(i as u16, CFFT_LOG2) as usize, "{i}");
        }
        assert_eq!(seen.iter().filter(|&&s| s).count(), 2 * SWAP_PAIR_COUNT);
        let fixed = seen.iter().filter(|&&s| !s).count();
        assert_eq!(fixed, CFFT_SIZE - 2 * SWAP_PAIR_COUNT);
        for i in 0..CFFT_SIZE {
            if !seen[i] {
                assert_eq!(bitrev(i as u16, CFFT_LOG2) as usize, i, "fixed point {i}");
            }
        }

        assert_eq!(plan.fwd_twiddles.re[..4], [0.0; 4]);
        assert_eq!(plan.fwd_twiddles.im[..4], [0.0; 4]);
        assert_eq!(plan.inv_twiddles.re[..4], [0.0; 4]);
        assert_eq!(plan.inv_twiddles.im[..4], [0.0; 4]);
        for stage in 2..CFFT_LOG2 {
            let half = 1usize << stage;
            let len = (half << 1) as f64;
            for k in [0, 1, half / 3, half / 2, half - 1] {
                let angle = 2.0 * std::f64::consts::PI * (k as f64) / len;
                let (sin, cos) = angle.sin_cos();
                let (c, s) = (cos as f32, sin as f32);
                let at = half + k;
                assert_eq!(plan.fwd_twiddles.re[at], c, "stage {stage} k {k}");
                assert_eq!(plan.fwd_twiddles.im[at], -s, "stage {stage} k {k}");
                assert_eq!(plan.inv_twiddles.re[at], c, "stage {stage} k {k}");
                assert_eq!(plan.inv_twiddles.im[at], s, "stage {stage} k {k}");
            }
        }
        for k in [0, 1, 7, 128, 256, 511] {
            let angle = std::f64::consts::PI * (k as f64) / (CFFT_SIZE as f64);
            let (sin, cos) = angle.sin_cos();
            assert_eq!(plan.r2c_re[k], (-sin) as f32, "k {k}");
            assert_eq!(plan.r2c_im[k], (-cos) as f32, "k {k}");
        }
        assert_eq!(plan.r2c_re[0], 0.0);
        assert_eq!(plan.r2c_im[0], -1.0);
    }

    #[test]
    fn r2c_unpack_keeps_dc_and_nyquist_and_matches_the_brute_dft() {
        let plan = fft_plan();
        let mut src = Box::new(Spectrum::ZERO);
        src.re[0] = 3.0;
        src.im[0] = 7.0;
        src.re[CFFT_HALF] = -4.0;
        src.im[CFFT_HALF] = 9.0;
        let mut dst = Box::new(Spectrum::ZERO);
        r2c_unpack(&src, &mut dst, &plan);
        assert_eq!((dst.re[0], dst.im[0]), (10.0, 0.0));
        assert_eq!((dst.re[CFFT_HALF], dst.im[CFFT_HALF]), (-4.0, -9.0));

        let x: Vec<f32> = (0..FFT_SIZE)
            .map(|n| {
                let t = 2.0 * std::f32::consts::PI * n as f32 / FFT_SIZE as f32;
                (t * 5.0).cos() - 0.5 * (t * 50.0).sin() + 0.25 * (t * 300.0).cos()
            })
            .collect();
        let out = forward_2048(&x);
        for k in [0, 1, 2, 5, 17, 63, 255, 511, 512, 513, 700, 1019, 1023] {
            let (er, ei) = dft_bin(k, &x);
            let dr = f64::from(out.re[k] - er as f32);
            let di = f64::from(out.im[k] - ei as f32);
            assert!(
                dr.abs() < 0.05 && di.abs() < 0.05,
                "bin {k}: got ({}, {}), want ({er}, {ei})",
                out.re[k],
                out.im[k]
            );
        }
        assert!((out.re[5] - 1024.0).abs() < 0.05 && out.im[5].abs() < 0.05);
        assert!(
            out.re[1019].abs() < 0.05 && out.im[1019].abs() < 0.05,
            "the partner bin 2043 is outside 0..1024"
        );
        assert!((out.im[50] - 512.0).abs() < 0.05, "{}", out.im[50]);
        assert!((out.re[300] - 256.0).abs() < 0.05 && out.im[300].abs() < 0.05);

        let sine: Vec<f32> = (0..FFT_SIZE)
            .map(|n| (2.0 * std::f32::consts::PI * 3.0 * n as f32 / FFT_SIZE as f32).sin())
            .collect();
        let s = forward_2048(&sine);
        assert!(
            (s.re[3]).abs() < 0.05 && (s.im[3] + 1024.0).abs() < 0.05,
            "bin 3: {} {}",
            s.re[3],
            s.im[3]
        );
        assert!(s.re[1021].abs() < 0.05 && s.im[1021].abs() < 0.05);
        assert!(s.re[1].abs() < 0.05 && s.im[1].abs() < 0.05);
    }

    #[test]
    fn c2r_pack_special_bins_and_round_trips_a_real_signal() {
        let plan = fft_plan();
        let mut buf = Box::new(Spectrum::ZERO);
        buf.re[0] = 3.0;
        buf.im[0] = 7.0;
        buf.re[CFFT_HALF] = -4.0;
        buf.im[CFFT_HALF] = 9.0;
        let (k, nk) = (7usize, CFFT_SIZE - 7);
        buf.re[k] = 2.0;
        buf.im[k] = -1.0;
        buf.re[nk] = 5.0;
        buf.im[nk] = 3.0;
        let (tr, ti) = (plan.r2c_re[k], plan.r2c_im[k]);
        let (er, ei, dr, di) = (7.0, -4.0, -3.0, 2.0);
        let (pr, pi) = (tr * dr + ti * di, tr * di - ti * dr);
        c2r_pack(&mut buf, &plan);
        assert_eq!(buf.im[0], 3.0);
        assert_eq!((buf.re[CFFT_HALF], buf.im[CFFT_HALF]), (-8.0, -18.0));
        assert_eq!((buf.re[k], buf.im[k]), (er + pr, ei + pi));
        assert_eq!((buf.re[nk], buf.im[nk]), (er - pr, pi - ei));

        let x: Vec<f32> = (0..FFT_SIZE)
            .map(|n| {
                let t = 2.0 * std::f32::consts::PI * n as f32 / FFT_SIZE as f32;
                (t * 3.0).cos() - 0.5 * (t * 50.0).sin() + 0.25 * (t * 300.0).cos()
            })
            .collect();
        let mut buf = Box::new(Spectrum::ZERO);
        for n in 0..CFFT_SIZE {
            buf.re[n] = x[2 * n];
            buf.im[n] = x[2 * n + 1];
        }
        bit_reverse_swap(&mut buf, &plan);
        fft1024::<false, false>(&mut buf, &plan);
        let mut spec = Box::new(Spectrum::ZERO);
        r2c_unpack(&buf, &mut spec, &plan);
        c2r_pack(&mut spec, &plan);
        bit_reverse_swap(&mut spec, &plan);
        fft1024::<true, false>(&mut spec, &plan);
        let mut worst = 0.0f32;
        for n in 0..CFFT_SIZE {
            let er = (spec.re[n] * IFFT_SCALE - 2.0 * x[2 * n]).abs();
            let ei = (spec.im[n] * IFFT_SCALE - 2.0 * x[2 * n + 1]).abs();
            worst = worst.max(er).max(ei);
        }
        assert!(worst < 5e-3, "worst round-trip error {worst}");
    }
}
