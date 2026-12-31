//! 2048-point real-to-complex and complex-to-real transforms built on a
//! 1024-point radix-2 decimation-in-time complex FFT over split SoA arrays.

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
    #[cfg(target_arch = "x86_64")]
    if vectorized() {
        fft1024_scalar::<INVERSE, SKIP_STAGE0, 3>(buf, plan);
        // SAFETY: the CPU supports both features, and stages 0..3 are complete.
        return unsafe { avx::stages::<INVERSE>(buf, plan) };
    }
    fft1024_scalar::<INVERSE, SKIP_STAGE0, CFFT_LOG2>(buf, plan)
}

#[inline]
fn fft1024_scalar<const INVERSE: bool, const SKIP_STAGE0: bool, const END: u32>(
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
    for stage in 2..END {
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
    #[cfg(target_arch = "x86_64")]
    if vectorized() {
        r2c_scalar::<8>(src, dst, plan);
        // SAFETY: vectorized() checks AVX2 and FMA.
        return unsafe { avx::pairs::<false>(Some(src), dst, plan) };
    }
    r2c_scalar::<CFFT_HALF>(src, dst, plan)
}

fn r2c_scalar<const END: usize>(src: &Spectrum, dst: &mut Spectrum, plan: &FftPlan) {
    dst.re[0] = src.re[0] + src.im[0];
    dst.im[0] = 0.0;
    dst.re[CFFT_HALF] = src.re[CFFT_HALF];
    dst.im[CFFT_HALF] = -src.im[CFFT_HALF];
    for k in 1..END {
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
    #[cfg(target_arch = "x86_64")]
    if vectorized() {
        c2r_scalar::<8>(buf, plan);
        // SAFETY: vectorized() checks AVX2 and FMA.
        return unsafe { avx::pairs::<true>(None, buf, plan) };
    }
    c2r_scalar::<CFFT_HALF>(buf, plan)
}

fn c2r_scalar<const END: usize>(buf: &mut Spectrum, plan: &FftPlan) {
    buf.im[0] = buf.re[0];
    buf.re[CFFT_HALF] *= 2.0;
    buf.im[CFFT_HALF] *= -2.0;
    for k in 1..END {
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

#[cfg(target_arch = "x86_64")]
#[inline]
fn vectorized() -> bool {
    std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma")
}

#[cfg(target_arch = "x86_64")]
mod avx {
    use super::*;
    use std::arch::x86_64::*;

    #[target_feature(enable = "avx2,fma")]
    pub(super) unsafe fn stages<const INVERSE: bool>(buf: &mut Spectrum, plan: &FftPlan) {
        let tw = if INVERSE {
            &plan.inv_twiddles
        } else {
            &plan.fwd_twiddles
        };
        stage::<8>(buf, tw);
        stage::<16>(buf, tw);
        stage::<32>(buf, tw);
        stage::<64>(buf, tw);
        stage::<128>(buf, tw);
        stage::<256>(buf, tw);
        stage::<512>(buf, tw);
    }

    // Constant widths let LLVM unroll the short stages and hoist twiddles.
    #[inline]
    #[target_feature(enable = "avx2,fma")]
    fn stage<const HALF: usize>(buf: &mut Spectrum, tw: &Spectrum) {
        const {
            assert!(HALF >= 8 && HALF.is_power_of_two() && 2 * HALF <= CFFT_SIZE);
        }
        let re = buf.re.as_mut_ptr();
        let im = buf.im.as_mut_ptr();
        let half = HALF;
        for base in (0..CFFT_SIZE).step_by(2 * half) {
            for k in (0..half).step_by(8) {
                let u = base + k;
                let v = u + half;
                // SAFETY: Spectrum is 64-byte aligned. Both halves and the
                // twiddle range have a multiple of eight elements, and
                // every stage divides CFFT_SIZE into whole pairs of halves.
                unsafe {
                    let ar = _mm256_load_ps(re.add(u));
                    let ai = _mm256_load_ps(im.add(u));
                    let br = _mm256_load_ps(re.add(v));
                    let bi = _mm256_load_ps(im.add(v));
                    let wr = _mm256_load_ps(tw.re.as_ptr().add(half + k));
                    let wi = _mm256_load_ps(tw.im.as_ptr().add(half + k));
                    let tr = _mm256_fmsub_ps(br, wr, _mm256_mul_ps(bi, wi));
                    let ti = _mm256_fmadd_ps(br, wi, _mm256_mul_ps(bi, wr));
                    _mm256_store_ps(re.add(u), _mm256_add_ps(ar, tr));
                    _mm256_store_ps(im.add(u), _mm256_add_ps(ai, ti));
                    _mm256_store_ps(re.add(v), _mm256_sub_ps(ar, tr));
                    _mm256_store_ps(im.add(v), _mm256_sub_ps(ai, ti));
                }
            }
        }
    }

    /// The scalar prefix handles bins 0..8, their mirrors and the midpoint.
    /// Packing reads from the destination itself. Each pair is loaded in full
    /// before writing either half, and no subsequent pair overlaps it.
    #[target_feature(enable = "avx2,fma")]
    pub(super) unsafe fn pairs<const PACK: bool>(
        src: Option<&Spectrum>,
        dst: &mut Spectrum,
        plan: &FftPlan,
    ) {
        let re = dst.re.as_mut_ptr();
        let im = dst.im.as_mut_ptr();
        let (xr, xi) = match src {
            Some(s) => (s.re.as_ptr(), s.im.as_ptr()),
            None => (re.cast_const(), im.cast_const()),
        };
        let reverse = _mm256_setr_epi32(7, 6, 5, 4, 3, 2, 1, 0);
        let half = _mm256_set1_ps(0.5);
        for k in (8..CFFT_HALF).step_by(8) {
            let j = CFFT_SIZE - k - 7;
            // SAFETY: k..k+8 is within 8..512 and j..j+8 within 513..1017.
            // Both source arrays come from live spectra. The mirrored
            // ranges start one float past an aligned address.
            unsafe {
                let ar = _mm256_load_ps(xr.add(k));
                let ai = _mm256_load_ps(xi.add(k));
                let br = _mm256_permutevar8x32_ps(_mm256_loadu_ps(xr.add(j)), reverse);
                let bi = _mm256_permutevar8x32_ps(_mm256_loadu_ps(xi.add(j)), reverse);
                let tr = _mm256_loadu_ps(plan.r2c_re.as_ptr().add(k));
                let ti = _mm256_loadu_ps(plan.r2c_im.as_ptr().add(k));
                let scale = |x| if PACK { x } else { _mm256_mul_ps(x, half) };
                let er = scale(_mm256_add_ps(ar, br));
                let ei = scale(_mm256_sub_ps(ai, bi));
                let dr = scale(_mm256_sub_ps(ar, br));
                let di = scale(_mm256_add_ps(ai, bi));
                let (pr, pi) = if PACK {
                    (
                        _mm256_fmadd_ps(tr, dr, _mm256_mul_ps(ti, di)),
                        _mm256_fmsub_ps(tr, di, _mm256_mul_ps(ti, dr)),
                    )
                } else {
                    (
                        _mm256_fmsub_ps(tr, dr, _mm256_mul_ps(ti, di)),
                        _mm256_fmadd_ps(tr, di, _mm256_mul_ps(ti, dr)),
                    )
                };
                _mm256_store_ps(re.add(k), _mm256_add_ps(er, pr));
                _mm256_store_ps(im.add(k), _mm256_add_ps(ei, pi));
                _mm256_storeu_ps(
                    re.add(j),
                    _mm256_permutevar8x32_ps(_mm256_sub_ps(er, pr), reverse),
                );
                _mm256_storeu_ps(
                    im.add(j),
                    _mm256_permutevar8x32_ps(_mm256_sub_ps(pi, ei), reverse),
                );
            }
        }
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
                err_re < 1e-5 && err_im < 1e-5,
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

    fn compare(a: &Spectrum, b: &Spectrum) {
        let mut max = 0.0f32;
        for (x, y) in a.re.iter().chain(&a.im).zip(b.re.iter().chain(&b.im)) {
            assert!(x.is_finite() && y.is_finite());
            max = max.max((x - y).abs());
        }
        eprintln!("maximum absolute difference {max:e}");
        assert!(max < 1e-5);
    }

    fn signal() -> Spectrum {
        Spectrum {
            re: std::array::from_fn(|i| (i * 37 % 113) as f32 / 113.0 - 0.5),
            im: std::array::from_fn(|i| (i * 53 % 117) as f32 / 117.0 - 0.5),
        }
    }

    #[test]
    fn dispatched_fft_and_real_pairs_match_scalar() {
        let plan = fft_plan();
        fn check<const INV: bool, const SKIP: bool>(plan: &FftPlan) {
            let mut a = signal();
            if SKIP {
                let input = a.re;
                pack_zero_padded_input(&input, &mut a, plan);
            } else {
                bit_reverse_swap(&mut a, plan);
            }
            let mut b = a.clone();
            fft1024_scalar::<INV, SKIP, CFFT_LOG2>(&mut a, plan);
            fft1024::<INV, SKIP>(&mut b, plan);
            compare(&a, &b);
        }
        check::<false, false>(plan);
        check::<true, false>(plan);
        check::<false, true>(plan);
        check::<true, true>(plan);

        let input = signal();
        let mut a = Spectrum::ZERO;
        let mut b = Spectrum::ZERO;
        r2c_scalar::<CFFT_HALF>(&input, &mut a, plan);
        r2c_unpack(&input, &mut b, plan);
        compare(&a, &b);
        b = a.clone();
        c2r_scalar::<CFFT_HALF>(&mut a, plan);
        c2r_pack(&mut b, plan);
        compare(&a, &b);
    }

    #[test]
    #[ignore = "release microbenchmark"]
    fn bench_fft() {
        use std::hint::black_box;
        let plan = fft_plan();
        let src = signal();
        fn measure(mut f: impl FnMut()) -> f64 {
            let mut samples: [f64; 7] = std::array::from_fn(|_| {
                let start = std::time::Instant::now();
                for _ in 0..10000 {
                    f();
                }
                start.elapsed().as_secs_f64() * 1e5
            });
            samples.sort_by(f64::total_cmp);
            samples[3]
        }
        for optimized in [false, true] {
            let mut a = Spectrum::ZERO;
            let mut b = Spectrum::ZERO;
            let fft = measure(|| {
                a.clone_from(black_box(&src));
                if optimized {
                    fft1024::<false, false>(&mut a, plan)
                } else {
                    fft1024_scalar::<false, false, CFFT_LOG2>(&mut a, plan)
                }
                black_box(&a);
            });
            let real = measure(|| {
                if optimized {
                    r2c_unpack(black_box(&src), &mut b, plan);
                    c2r_pack(&mut b, plan);
                } else {
                    r2c_scalar::<CFFT_HALF>(black_box(&src), &mut b, plan);
                    c2r_scalar::<CFFT_HALF>(&mut b, plan);
                }
                black_box(&b);
            });
            eprintln!("dispatched={optimized} fft+copy={fft:.1} ns real pair={real:.1} ns");
        }
    }
}
