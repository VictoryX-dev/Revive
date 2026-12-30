//! Native AVX-512 and AVX2 software occlusion rasterizers
//! (`REVIVE_OCCLUSION_RASTER`, on by default; `0` leaves the title's code;
//! build 1.0.2.1 only).
//!
//! The title rasterizes its software occluders into twelve tiles of 32 x 24
//! pixels, four sub-pixel samples per pixel, through two inner loops: a small
//! rasterizer covering a clamped 4 x 4 pixel block and a large rasterizer
//! covering touched 8 x 6 pixel cells, eight samples per instruction.
//!
//! - [`wide`] performs the exact same lane-by-lane fused multiply-add,
//!   sign-preserving negation, ordered/unordered comparisons, and zero-masked
//!   `max` arithmetic in 512-bit registers (16 samples per operation, doubling
//!   software occlusion throughput on AVX-512 processors such as Zen 4 and
//!   Zen 5), then zeroes `zmm16..zmm31` and `k0..k7` before returning so the
//!   thread's XSAVE state returns to rest.
//! - [`half`] performs the same arithmetic in 256-bit AVX2 + FMA registers
//!   (8 samples per operation) with tightened register liveness.
//! - [`scalar`] performs the same arithmetic one sample at a time in plain
//!   `f32`, serving as the bit-exact reference for unit tests.
//!
//! Before patching either call site (`title+0x52835CF` -> `title+0x52836E0`
//! and `title+0x5283601` -> `title+0x5283BF0`), the retail executable's BLAKE3
//! hash, image bounds, and both 5-byte `call rel32` instructions are verified;
//! if any byte differs or the second patch fails (rolling back the first), the
//! title's original rasterizers are left untouched.
//!
//! Ported from `shadowdev002/EngineHook`
//! (`crates/enginehook-adapter/src/occlusion_raster`, GPL-3.0-or-later) and
//! `larp-more-better` (GPL-3.0-or-later); see `CREDITS.md`.

const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const SWITCH: &str = "REVIVE_OCCLUSION_RASTER";

/// The tile driver's call to the small (4 x 4 pixel block) rasterizer.
const SMALL_CALL_RVA: usize = 0x0528_35CF;
const SMALL_CALL_BYTES: [u8; 5] = [0xE8, 0x0C, 0x01, 0x00, 0x00];
const SMALL_TARGET_RVA: usize = 0x0528_36E0;

/// The tile driver's call to the large (8 x 6 pixel cell) rasterizer.
const LARGE_CALL_RVA: usize = 0x0528_3601;
const LARGE_CALL_BYTES: [u8; 5] = [0xE8, 0xEA, 0x05, 0x00, 0x00];
const LARGE_TARGET_RVA: usize = 0x0528_3BF0;

/// Samples in one row of a tile: 32 pixels of 4 samples.
pub(crate) const ROW: usize = 128;
/// Samples in one tile: 24 rows.
pub(crate) const TILE: usize = 24 * ROW;

/// A triangle as the title's setup leaves it: three edge functions and the
/// depth plane, term by term (`a` the value at the origin, `b` the step per
/// row, `c` the step per pixel, taken negative), and its bounding box
/// `d` = `[min_x, max_x, min_y, max_y]`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Record {
    pub(crate) a: [f32; 4],
    pub(crate) b: [f32; 4],
    pub(crate) c: [f32; 4],
    pub(crate) d: [f32; 4],
}

/// Which SIMD width runs at the two redirected call sites.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Form {
    /// Sixteen samples per operation (AVX-512F + AVX-512VL).
    Wide,
    /// Eight samples per operation (AVX2 + FMA).
    Half,
}

/// What `REVIVE_OCCLUSION_RASTER` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    Off,
    Auto,
    Wide,
    Half,
}

/// Whether this processor and OS context support [`wide`] (AVX-512F + AVX-512VL,
/// including OS XSAVE enablement for ZMM and opmask registers).
pub(crate) fn wide_here() -> bool {
    #[cfg(target_arch = "x86_64")]
    return std::arch::is_x86_feature_detected!("avx512f")
        && std::arch::is_x86_feature_detected!("avx512vl");
    #[cfg(not(target_arch = "x86_64"))]
    false
}

/// Whether this processor and OS context support [`half`] (AVX2 + FMA).
pub(crate) fn half_here() -> bool {
    #[cfg(target_arch = "x86_64")]
    return std::arch::is_x86_feature_detected!("avx2")
        && std::arch::is_x86_feature_detected!("fma");
    #[cfg(not(target_arch = "x86_64"))]
    false
}

fn parse_choice(raw: Option<&str>) -> (Choice, Option<&str>) {
    let Some(raw) = raw else {
        return (Choice::Auto, None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (Choice::Off, None);
    }
    if let Some(on) = vx_core::switch::on_off(trimmed) {
        return (if on { Choice::Auto } else { Choice::Off }, None);
    }
    if trimmed.eq_ignore_ascii_case("auto") {
        (Choice::Auto, None)
    } else if trimmed.eq_ignore_ascii_case("avx512") || trimmed.eq_ignore_ascii_case("wide") {
        (Choice::Wide, None)
    } else if trimmed.eq_ignore_ascii_case("avx2") || trimmed.eq_ignore_ascii_case("half") {
        (Choice::Half, None)
    } else {
        (Choice::Auto, Some(trimmed))
    }
}

/// Selects the rasterizer [`Form`] for a processor given `(wide, half)` support
/// and the user's `choice`.
fn select_form(wide: bool, half: bool, choice: Choice) -> Option<Form> {
    match choice {
        Choice::Off => None,
        Choice::Auto => {
            if wide {
                Some(Form::Wide)
            } else if half {
                Some(Form::Half)
            } else {
                None
            }
        }
        Choice::Wide => {
            if wide {
                Some(Form::Wide)
            } else if half {
                Some(Form::Half)
            } else {
                None
            }
        }
        Choice::Half => half.then_some(Form::Half),
    }
}

/// `[f(0), f(1), f(2), f(3)]`, expanded inline with no closure call.
#[cfg(target_arch = "x86_64")]
macro_rules! each {
    ($k:ident => $e:expr) => {
        [
            {
                let $k = 0usize;
                $e
            },
            {
                let $k = 1usize;
                $e
            },
            {
                let $k = 2usize;
                $e
            },
            {
                let $k = 3usize;
                $e
            },
        ]
    };
}

/// Scalar reference implementation of both rasterizers, one sample at a time.
pub(crate) mod scalar {
    use super::{ROW, Record, TILE};

    #[inline(always)]
    fn fused(a: f32, b: f32, c: f32) -> f32 {
        a.mul_add(b, c)
    }

    /// Packed `maxps` semantics: returns `second` unless `first > second`
    /// (preserving `second` on NaN or signed-zero tie).
    #[inline(always)]
    pub(super) fn max(first: f32, second: f32) -> f32 {
        if first > second { first } else { second }
    }

    /// Packed `minps` semantics: returns `second` unless `first < second`.
    #[inline(always)]
    fn min(first: f32, second: f32) -> f32 {
        if first < second { first } else { second }
    }

    /// Packed `cvttps2dq` semantics: integer indefinite (`i32::MIN`) for NaN or
    /// out-of-range values.
    #[inline(always)]
    fn truncated(x: f32) -> i32 {
        if (-2_147_483_648.0..2_147_483_648.0).contains(&x) {
            x as i32
        } else {
            i32::MIN
        }
    }

    #[inline(always)]
    fn put(sample: &mut f32, inside: bool, value: f32) {
        *sample = max(*sample, if inside { value } else { 0.0 });
    }

    /// Clamped 4 x 4 pixel block start in the tile and clamped floating corner.
    #[inline(always)]
    pub(super) fn corner(d: [f32; 4], origin: [f32; 2]) -> (usize, usize, f32, f32) {
        let [ox, oy] = origin;
        let fx = min(max(d[0], ox), ox + 28.0);
        let fy = min(max(d[2], oy), oy + 20.0);
        let (x, y) = (truncated(fx - ox), truncated(fy - oy));
        debug_assert!(
            (0..=28).contains(&x) && (0..=20).contains(&y),
            "an origin outside the tile grid: {origin:?}"
        );
        (x as usize, y as usize, fx, fy)
    }

    /// Small rasterizer reference: each listed triangle into its clamped 4 x 4
    /// pixel block.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn small(
        list: &[u16],
        records: &[Record],
        tile: &mut [f32; TILE],
        origin: [f32; 2],
    ) {
        const S1: [f32; 4] = [0.0, 0.0, 0.5, 0.5];
        const S2: [f32; 4] = [0.0, 0.5, 0.0, 0.5];
        for &index in list {
            let Record { a, b, c, d } = records[usize::from(index)];
            let (x, y, fx, fy) = corner(d, origin);
            let e: [[f32; 4]; 4] =
                std::array::from_fn(|k| std::array::from_fn(|q| fused(-S2[q], c[k], S1[q] * b[k])));
            let base: [f32; 4] =
                std::array::from_fn(|k| fused(-c[k], fx, fused(b[k], fy, a[k])));
            let mut row: [[f32; 4]; 4] =
                std::array::from_fn(|k| std::array::from_fn(|q| -e[k][q]));
            for r in 0..4 {
                if r == 1 {
                    row = std::array::from_fn(|k| std::array::from_fn(|q| -b[k] - e[k][q]));
                } else if r > 1 {
                    row = std::array::from_fn(|k| std::array::from_fn(|q| -b[k] + row[k][q]));
                }
                for p in 0..4 {
                    let v: [f32; 4] = std::array::from_fn(|k| fused(-c[k], p as f32, base[k]));
                    for q in 0..4 {
                        let inside = row[0][q] < v[0] && row[1][q] < v[1] && row[2][q] < v[2];
                        let value = if r == 0 { v[3] + e[3][q] } else { v[3] - row[3][q] };
                        put(&mut tile[(y + r) * ROW + (x + p) * 4 + q], inside, value);
                    }
                }
            }
        }
    }

    /// Touched 8 x 6 pixel cells (bit `4 * row + column`) of the tile.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn cells(record: &Record, origin: [f32; 2]) -> u16 {
        let Record { a, b, c, d } = *record;
        let [ox, oy] = origin;
        let t: [f32; 3] = std::array::from_fn(|k| {
            let right = if c[k] < -c[k] { 8.0 } else { 0.0 };
            // `!(b < -b)`: NaN selects the lower corner, matching `vcmpnltps`.
            let down = if b[k] < -b[k] { 0.0 } else { 6.0 };
            fused(c[k], right, fused(-b[k], down, fused(-b[k], oy, c[k] * ox)))
        });
        let mut cells = 0;
        for j in 0..4 {
            let in_rows = d[2] < oy + 6.0 * (j + 1) as f32 && oy + 6.0 * (j as f32) < d[3];
            for i in 0..4 {
                let in_columns = d[0] < ox + 8.0 * (i + 1) as f32 && ox + 8.0 * (i as f32) < d[1];
                let edges =
                    (0..3).all(|k| fused(6.0 * b[k], -(j as f32), t[k]) < fused(8.0 * i as f32, -c[k], a[k]));
                if in_rows && in_columns && edges {
                    cells |= 1 << (4 * j + i);
                }
            }
        }
        cells
    }

    /// Large rasterizer reference: each listed triangle into the 8 x 6 pixel
    /// cells it touches.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn large(
        list: &[u16],
        records: &[Record],
        tile: &mut [f32; TILE],
        origin: [f32; 2],
    ) {
        const SX: [f32; 4] = [0.0, 0.5, 0.0, 0.5];
        const SY: [f32; 4] = [-0.0, -0.0, -0.5, -0.5];
        let [ox, oy] = origin;
        for &index in list {
            let record = &records[usize::from(index)];
            let cells = cells(record, origin);
            if cells == 0 {
                continue;
            }
            let Record { a, b, c, .. } = *record;
            let mut rows = [[[0.0f32; 4]; 4]; 6];
            rows[0] = std::array::from_fn(|k| {
                std::array::from_fn(|q| fused(SY[q] - oy, b[k], (ox + SX[q]) * c[k]))
            });
            for r in 1..6 {
                rows[r] = std::array::from_fn(|k| std::array::from_fn(|q| rows[r - 1][k][q] + -b[k]));
            }
            for cell in (0..16).filter(|cell| cells & (1 << cell) != 0) {
                let (i, j) = (cell % 4, cell / 4);
                let base: [f32; 4] = std::array::from_fn(|k| {
                    fused(-(8.0 * i as f32), c[k], fused(b[k], 6.0 * j as f32, a[k]))
                });
                for (r, row) in rows.iter().enumerate() {
                    for p in 0..8 {
                        let v: [f32; 4] = std::array::from_fn(|k| fused(-c[k], p as f32, base[k]));
                        for q in 0..4 {
                            let inside = row[0][q] < v[0] && row[1][q] < v[1] && row[2][q] < v[2];
                            put(
                                &mut tile[(6 * j + r) * ROW + (8 * i + p) * 4 + q],
                                inside,
                                v[3] - row[3][q],
                            );
                        }
                    }
                }
            }
        }
    }
}

/// 256-bit AVX2 + FMA rasterizers (8 samples per operation).
#[cfg(target_arch = "x86_64")]
pub(crate) mod half {
    use core::arch::x86_64::*;

    use super::{ROW, Record};

    const LT: i32 = _CMP_LT_OS;
    const NLT: i32 = _CMP_NLT_US;

    /// # Safety
    /// `record` points to a readable [`Record`].
    #[inline]
    #[target_feature(enable = "avx2,fma")]
    unsafe fn terms(record: *const Record) -> [__m128; 4] {
        let at = record.cast::<f32>();
        // SAFETY: four contiguous 16-byte `[f32; 4]` fields of `Record`.
        unsafe {
            [
                _mm_loadu_ps(at),
                _mm_loadu_ps(at.add(4)),
                _mm_loadu_ps(at.add(8)),
                _mm_loadu_ps(at.add(12)),
            ]
        }
    }

    #[inline]
    #[target_feature(enable = "avx2,fma")]
    fn twice(v: __m128) -> __m256 {
        _mm256_set_m128(v, v)
    }

    #[inline]
    #[target_feature(enable = "avx2,fma")]
    fn spread(v: __m256) -> [__m256; 4] {
        [
            _mm256_shuffle_ps::<0x00>(v, v),
            _mm256_shuffle_ps::<0x55>(v, v),
            _mm256_shuffle_ps::<0xAA>(v, v),
            _mm256_shuffle_ps::<0xFF>(v, v),
        ]
    }

    #[inline]
    #[target_feature(enable = "avx2,fma")]
    fn spread4(v: __m128) -> [__m128; 4] {
        [
            _mm_shuffle_ps::<0x00>(v, v),
            _mm_shuffle_ps::<0x55>(v, v),
            _mm_shuffle_ps::<0xAA>(v, v),
            _mm_shuffle_ps::<0xFF>(v, v),
        ]
    }

    #[inline]
    #[target_feature(enable = "avx2,fma")]
    fn inside(row: &[__m256; 4], edges: &[__m256; 4]) -> __m256 {
        let k = _mm256_and_ps(
            _mm256_cmp_ps::<LT>(row[0], edges[0]),
            _mm256_cmp_ps::<LT>(row[1], edges[1]),
        );
        _mm256_and_ps(k, _mm256_cmp_ps::<LT>(row[2], edges[2]))
    }

    /// # Safety
    /// `at` points to 8 readable and writable `f32` samples.
    #[inline]
    #[target_feature(enable = "avx2,fma")]
    unsafe fn put(at: *mut f32, inside: __m256, depth: __m256) {
        // SAFETY: by contract.
        unsafe {
            _mm256_storeu_ps(
                at,
                _mm256_max_ps(_mm256_loadu_ps(at), _mm256_and_ps(inside, depth)),
            );
        }
    }

    /// Small rasterizer in 256-bit registers; see [`super::scalar::small`].
    ///
    /// # Safety
    /// CPU supports AVX2 and FMA; `list` holds `count` indices into `records`;
    /// `tile` holds [`super::TILE`] samples.
    #[target_feature(enable = "avx2,fma")]
    pub(crate) unsafe fn small(
        list: *const u16,
        count: usize,
        records: *const Record,
        tile: *mut f32,
        origin: [f32; 2],
    ) {
        let [ox, oy] = origin;
        let s1 = _mm_setr_ps(0.0, 0.0, 0.5, 0.5);
        let s2 = _mm_setr_ps(0.0, 0.5, 0.0, 0.5);
        let low = _mm_setr_ps(ox, ox, oy, oy);
        let high = _mm_add_ps(low, _mm_setr_ps(28.0, 28.0, 20.0, 20.0));
        let (sign4, sign) = (_mm_set1_ps(-0.0), _mm256_set1_ps(-0.0));
        let pixels = [
            _mm256_setr_ps(0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0),
            _mm256_setr_ps(2.0, 2.0, 2.0, 2.0, 3.0, 3.0, 3.0, 3.0),
        ];
        for n in 0..count {
            // SAFETY: by contract.
            let [a, b, c, d] = unsafe { terms(records.add(usize::from(*list.add(n)))) };
            let corner = _mm_min_ps(_mm_max_ps(d, low), high);
            let whole = _mm_cvttps_epi32(_mm_sub_ps(corner, low));
            let (x, y) = (_mm_cvtsi128_si32(whole), _mm_extract_epi32::<2>(whole));
            debug_assert!(
                (0..=28).contains(&x) && (0..=20).contains(&y),
                "an origin outside the tile grid: {origin:?}"
            );
            let [fx, _, fy, _] = spread4(corner);
            let minus_b = twice(_mm_xor_ps(b, sign4));
            let minus_c = twice(_mm_xor_ps(c, sign4));
            let base = twice(_mm_fnmadd_ps(c, fx, _mm_fmadd_ps(b, fy, a)));
            let (left, right) = (
                _mm256_fmadd_ps(minus_c, pixels[0], base),
                _mm256_fmadd_ps(minus_c, pixels[1], base),
            );
            // SAFETY: rows `y..y+4` and pixels `x..x+4` lie within the tile.
            let at = unsafe { tile.add(y as usize * ROW + x as usize * 4) };
            macro_rules! term {
                ($place:literal) => {{
                    let (bk, ck) = (_mm_shuffle_ps::<$place>(b, b), _mm_shuffle_ps::<$place>(c, c));
                    let e = twice(_mm_fnmadd_ps(s2, ck, _mm_mul_ps(s1, bk)));
                    let step = _mm256_shuffle_ps::<$place>(minus_b, minus_b);
                    let first = _mm256_sub_ps(step, e);
                    let second = _mm256_add_ps(step, first);
                    let t = [_mm256_xor_ps(e, sign), first, second, _mm256_add_ps(step, second)];
                    (
                        e,
                        t,
                        _mm256_shuffle_ps::<$place>(left, left),
                        _mm256_shuffle_ps::<$place>(right, right),
                    )
                }};
            }
            macro_rules! tests {
                ($place:literal) => {{
                    let (_, t, l, r) = term!($place);
                    each!(k => [_mm256_cmp_ps::<LT>(t[k], l), _mm256_cmp_ps::<LT>(t[k], r)])
                }};
            }
            let (m, n) = (tests!(0x00), tests!(0x55));
            let m: [[__m256; 2]; 4] =
                each!(k => [_mm256_and_ps(m[k][0], n[k][0]), _mm256_and_ps(m[k][1], n[k][1])]);
            let n = tests!(0xAA);
            let m: [[__m256; 2]; 4] =
                each!(k => [_mm256_and_ps(m[k][0], n[k][0]), _mm256_and_ps(m[k][1], n[k][1])]);
            let (e, t, l, r) = term!(0xFF);
            // SAFETY: within the tile bounds verified above.
            unsafe {
                put(at, m[0][0], _mm256_add_ps(l, e));
                put(at.add(8), m[0][1], _mm256_add_ps(r, e));
            }
            for k in 1..4 {
                // SAFETY: within the tile bounds verified above.
                unsafe {
                    put(at.add(k * ROW), m[k][0], _mm256_sub_ps(l, t[k]));
                    put(at.add(k * ROW + 8), m[k][1], _mm256_sub_ps(r, t[k]));
                }
            }
        }
    }

    #[inline]
    #[target_feature(enable = "avx2,fma")]
    fn cells(a: __m128, b: __m128, c: __m128, d: __m128, origin: [f32; 2]) -> u32 {
        let [ox, oy] = origin;
        let sign = _mm_set1_ps(-0.0);
        let (minus_b, minus_c) = (_mm_xor_ps(b, sign), _mm_xor_ps(c, sign));
        let right = _mm_and_ps(_mm_cmp_ps::<LT>(c, minus_c), _mm_set1_ps(8.0));
        let down = _mm_and_ps(_mm_cmp_ps::<NLT>(b, minus_b), _mm_set1_ps(6.0));
        let t = _mm_mul_ps(c, _mm_set1_ps(ox));
        let t = _mm_fnmadd_ps(b, _mm_set1_ps(oy), t);
        let t = _mm_fnmadd_ps(b, down, t);
        let t = twice(_mm_fmadd_ps(c, right, t));
        let column = _mm256_setr_ps(0.0, 8.0, 16.0, 24.0, 0.0, 8.0, 16.0, 24.0);
        let up = [
            _mm256_setr_ps(-0.0, -0.0, -0.0, -0.0, -1.0, -1.0, -1.0, -1.0),
            _mm256_setr_ps(-2.0, -2.0, -2.0, -2.0, -3.0, -3.0, -3.0, -3.0),
        ];
        let b6 = twice(_mm_mul_ps(_mm_set1_ps(6.0), b));
        let (ak, ck) = (spread(twice(a)), spread(twice(minus_c)));
        let edges: [__m256; 4] = each!(k => _mm256_fmadd_ps(column, ck[k], ak[k]));
        let (near, far) = (
            spread(_mm256_fmadd_ps(b6, up[0], t)),
            spread(_mm256_fmadd_ps(b6, up[1], t)),
        );
        let reached = _mm256_movemask_ps(inside(&near, &edges)) as u32
            | (_mm256_movemask_ps(inside(&far, &edges)) as u32) << 8;
        let [x0, x1, y0, y1] = spread4(d);
        let o = _mm_set1_ps(ox);
        let columns = _mm_and_ps(
            _mm_cmp_ps::<LT>(x0, _mm_add_ps(o, _mm_setr_ps(8.0, 16.0, 24.0, 32.0))),
            _mm_cmp_ps::<LT>(_mm_add_ps(o, _mm_setr_ps(0.0, 8.0, 16.0, 24.0)), x1),
        );
        let o = _mm_set1_ps(oy);
        let lines = _mm_and_ps(
            _mm_cmp_ps::<LT>(y0, _mm_add_ps(o, _mm_setr_ps(6.0, 12.0, 18.0, 24.0))),
            _mm_cmp_ps::<LT>(_mm_add_ps(o, _mm_setr_ps(0.0, 6.0, 12.0, 18.0)), y1),
        );
        let (columns, lines) = (_mm_movemask_ps(columns) as u32, _mm_movemask_ps(lines) as u32);
        let mut boxed = 0u32;
        for j in 0..4 {
            if lines & (1 << j) != 0 {
                boxed |= columns << (4 * j);
            }
        }
        reached & boxed
    }

    /// Large rasterizer in 256-bit registers; see [`super::scalar::large`].
    ///
    /// # Safety
    /// Same as [`small`].
    #[target_feature(enable = "avx2,fma")]
    pub(crate) unsafe fn large(
        list: *const u16,
        count: usize,
        records: *const Record,
        tile: *mut f32,
        origin: [f32; 2],
    ) {
        let [ox, oy] = origin;
        let sign = _mm_set1_ps(-0.0);
        let sx = _mm_add_ps(_mm_set1_ps(ox), _mm_setr_ps(0.0, 0.5, 0.0, 0.5));
        let sy = _mm_sub_ps(_mm_setr_ps(-0.0, -0.0, -0.5, -0.5), _mm_set1_ps(oy));
        let pixels: [__m256; 4] = each!(h => {
            let p = (2 * h) as f32;
            _mm256_setr_ps(p, p, p, p, p + 1.0, p + 1.0, p + 1.0, p + 1.0)
        });
        for n in 0..count {
            // SAFETY: by contract.
            let [a, b, c, d] = unsafe { terms(records.add(usize::from(*list.add(n)))) };
            let mut todo = cells(a, b, c, d, origin);
            if todo == 0 {
                continue;
            }
            let (bk, ck) = (spread4(b), spread4(c));
            let minus_b = spread(twice(_mm_xor_ps(b, sign)));
            let minus_c = twice(_mm_xor_ps(c, sign));
            let mut row: [__m256; 4] =
                each!(k => twice(_mm_fmadd_ps(sy, bk[k], _mm_mul_ps(sx, ck[k]))));
            let mut rows = [row; 6];
            for both in &mut rows[1..] {
                row = each!(k => _mm256_add_ps(row[k], minus_b[k]));
                *both = row;
            }
            while todo != 0 {
                let cell = todo.trailing_zeros() as usize;
                todo &= todo - 1;
                let (i, j) = (cell % 4, cell / 4);
                let base = twice(_mm_fnmadd_ps(
                    _mm_set1_ps((8 * i) as f32),
                    c,
                    _mm_fmadd_ps(b, _mm_set1_ps((6 * j) as f32), a),
                ));
                // SAFETY: the cell's 6 rows of 8 pixels lie inside the tile.
                let at = unsafe { tile.add(6 * j * ROW + 8 * i * 4) };
                for (h, pixels) in pixels.iter().enumerate() {
                    let edges = spread(_mm256_fmadd_ps(minus_c, *pixels, base));
                    for (r, row) in rows.iter().enumerate() {
                        // SAFETY: within the cell bounds above.
                        unsafe {
                            put(
                                at.add(r * ROW + 8 * h),
                                inside(row, &edges),
                                _mm256_sub_ps(edges[3], row[3]),
                            );
                        }
                    }
                }
            }
        }
    }
}

/// 512-bit AVX-512 rasterizers (16 samples per operation).
#[cfg(target_arch = "x86_64")]
pub(crate) mod wide {
    use core::arch::x86_64::*;

    use super::{ROW, Record};

    const LT: i32 = _CMP_LT_OS;
    const NLT: i32 = _CMP_NLT_US;

    /// # Safety
    /// `record` points to a readable [`Record`].
    #[inline]
    #[target_feature(enable = "avx512f")]
    unsafe fn terms(record: *const Record) -> [__m128; 4] {
        let at = record.cast::<f32>();
        // SAFETY: four contiguous 16-byte `[f32; 4]` fields of `Record`.
        unsafe {
            [
                _mm_loadu_ps(at),
                _mm_loadu_ps(at.add(4)),
                _mm_loadu_ps(at.add(8)),
                _mm_loadu_ps(at.add(12)),
            ]
        }
    }

    #[inline]
    #[target_feature(enable = "avx512f")]
    fn spread(v: __m512) -> [__m512; 4] {
        [
            _mm512_shuffle_ps::<0x00>(v, v),
            _mm512_shuffle_ps::<0x55>(v, v),
            _mm512_shuffle_ps::<0xAA>(v, v),
            _mm512_shuffle_ps::<0xFF>(v, v),
        ]
    }

    #[inline]
    #[target_feature(enable = "avx512f")]
    fn spread4(v: __m128) -> [__m128; 4] {
        [
            _mm_shuffle_ps::<0x00>(v, v),
            _mm_shuffle_ps::<0x55>(v, v),
            _mm_shuffle_ps::<0xAA>(v, v),
            _mm_shuffle_ps::<0xFF>(v, v),
        ]
    }

    #[inline]
    #[target_feature(enable = "avx512f")]
    fn inside(row: &[__m512; 4], edges: &[__m512; 4]) -> __mmask16 {
        let k = _mm512_cmp_ps_mask::<LT>(row[0], edges[0]);
        let k = _mm512_mask_cmp_ps_mask::<LT>(k, row[1], edges[1]);
        _mm512_mask_cmp_ps_mask::<LT>(k, row[2], edges[2])
    }

    /// # Safety
    /// `at` points to 16 readable and writable `f32` samples.
    #[inline]
    #[target_feature(enable = "avx512f")]
    unsafe fn put(at: *mut f32, value: __m512) {
        // SAFETY: by contract.
        unsafe { _mm512_storeu_ps(at, _mm512_max_ps(_mm512_loadu_ps(at), value)) };
    }

    /// Zeroes `zmm16..zmm31` and `k0..k7` so XSAVE state tracking marks
    /// AVX-512-only register banks clean before returning to 256-bit title code.
    #[inline]
    #[target_feature(enable = "avx512f,avx512vl")]
    fn rest() {
        // SAFETY: writes only volatile ZMM16..31 and opmask k0..7 registers.
        unsafe {
            core::arch::asm!(
                "vpxord xmm16, xmm16, xmm16", "vpxord xmm17, xmm17, xmm17",
                "vpxord xmm18, xmm18, xmm18", "vpxord xmm19, xmm19, xmm19",
                "vpxord xmm20, xmm20, xmm20", "vpxord xmm21, xmm21, xmm21",
                "vpxord xmm22, xmm22, xmm22", "vpxord xmm23, xmm23, xmm23",
                "vpxord xmm24, xmm24, xmm24", "vpxord xmm25, xmm25, xmm25",
                "vpxord xmm26, xmm26, xmm26", "vpxord xmm27, xmm27, xmm27",
                "vpxord xmm28, xmm28, xmm28", "vpxord xmm29, xmm29, xmm29",
                "vpxord xmm30, xmm30, xmm30", "vpxord xmm31, xmm31, xmm31",
                "kxorw k0, k0, k0", "kxorw k1, k1, k1", "kxorw k2, k2, k2", "kxorw k3, k3, k3",
                "kxorw k4, k4, k4", "kxorw k5, k5, k5", "kxorw k6, k6, k6", "kxorw k7, k7, k7",
                out("zmm16") _, out("zmm17") _, out("zmm18") _, out("zmm19") _,
                out("zmm20") _, out("zmm21") _, out("zmm22") _, out("zmm23") _,
                out("zmm24") _, out("zmm25") _, out("zmm26") _, out("zmm27") _,
                out("zmm28") _, out("zmm29") _, out("zmm30") _, out("zmm31") _,
                out("k0") _, out("k1") _, out("k2") _, out("k3") _,
                out("k4") _, out("k5") _, out("k6") _, out("k7") _,
                options(nomem, nostack, preserves_flags),
            );
        }
    }

    /// Small rasterizer in 512-bit registers; see [`super::scalar::small`].
    ///
    /// # Safety
    /// CPU supports AVX-512F and AVX-512VL; `list` holds `count` indices into
    /// `records`; `tile` holds [`super::TILE`] samples.
    #[target_feature(enable = "avx512f,avx512vl")]
    pub(crate) unsafe fn small(
        list: *const u16,
        count: usize,
        records: *const Record,
        tile: *mut f32,
        origin: [f32; 2],
    ) {
        let [ox, oy] = origin;
        let s1 = _mm_setr_ps(0.0, 0.0, 0.5, 0.5);
        let s2 = _mm_setr_ps(0.0, 0.5, 0.0, 0.5);
        let low = _mm_setr_ps(ox, ox, oy, oy);
        let high = _mm_add_ps(low, _mm_setr_ps(28.0, 28.0, 20.0, 20.0));
        let sign = _mm_set1_ps(-0.0);
        let pixel = _mm512_setr_ps(
            0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 2.0, 2.0, 2.0, 2.0, 3.0, 3.0, 3.0, 3.0,
        );
        for n in 0..count {
            // SAFETY: by contract.
            let [a, b, c, d] = unsafe { terms(records.add(usize::from(*list.add(n)))) };
            let corner = _mm_min_ps(_mm_max_ps(d, low), high);
            let whole = _mm_cvttps_epi32(_mm_sub_ps(corner, low));
            let (x, y) = (_mm_cvtsi128_si32(whole), _mm_extract_epi32::<2>(whole));
            debug_assert!(
                (0..=28).contains(&x) && (0..=20).contains(&y),
                "an origin outside the tile grid: {origin:?}"
            );
            let [fx, _, fy, _] = spread4(corner);
            let (bk, ck) = (spread4(b), spread4(c));
            let e: [__m128; 4] = each!(k => _mm_fnmadd_ps(s2, ck[k], _mm_mul_ps(s1, bk[k])));
            let base = _mm_fnmadd_ps(c, fx, _mm_fmadd_ps(b, fy, a));
            let minus_b = spread4(_mm_xor_ps(b, sign));
            let v = _mm512_fmadd_ps(
                _mm512_broadcast_f32x4(_mm_xor_ps(c, sign)),
                pixel,
                _mm512_broadcast_f32x4(base),
            );
            let edges = spread(v);
            // SAFETY: rows `y..y+4` and pixels `x..x+4` lie within the tile.
            let at = unsafe { tile.add(y as usize * ROW + x as usize * 4) };
            let mut row: [__m128; 4] = each!(k => _mm_xor_ps(e[k], sign));
            let first: [__m512; 4] = each!(k => _mm512_broadcast_f32x4(row[k]));
            // SAFETY: within the tile bounds verified above.
            unsafe {
                put(
                    at,
                    _mm512_maskz_add_ps(
                        inside(&first, &edges),
                        edges[3],
                        _mm512_broadcast_f32x4(e[3]),
                    ),
                );
            }
            for r in 1..4 {
                row = if r == 1 {
                    each!(k => _mm_sub_ps(minus_b[k], e[k]))
                } else {
                    each!(k => _mm_add_ps(minus_b[k], row[k]))
                };
                let now: [__m512; 4] = each!(k => _mm512_broadcast_f32x4(row[k]));
                // SAFETY: within the tile bounds verified above.
                unsafe {
                    put(
                        at.add(r * ROW),
                        _mm512_maskz_sub_ps(inside(&now, &edges), edges[3], now[3]),
                    );
                }
            }
        }
        rest();
    }

    #[inline]
    #[target_feature(enable = "avx512f")]
    fn cells(a: __m128, b: __m128, c: __m128, d: __m128, origin: [f32; 2]) -> __mmask16 {
        let [ox, oy] = origin;
        let sign = _mm_set1_ps(-0.0);
        let (minus_b, minus_c) = (_mm_xor_ps(b, sign), _mm_xor_ps(c, sign));
        let right = _mm_and_ps(_mm_cmp_ps::<LT>(c, minus_c), _mm_set1_ps(8.0));
        let down = _mm_and_ps(_mm_cmp_ps::<NLT>(b, minus_b), _mm_set1_ps(6.0));
        let t = _mm_mul_ps(c, _mm_set1_ps(ox));
        let t = _mm_fnmadd_ps(b, _mm_set1_ps(oy), t);
        let t = _mm_fnmadd_ps(b, down, t);
        let t = _mm_fmadd_ps(c, right, t);
        let column = _mm512_setr_ps(
            0.0, 8.0, 16.0, 24.0, 0.0, 8.0, 16.0, 24.0, 0.0, 8.0, 16.0, 24.0, 0.0, 8.0, 16.0, 24.0,
        );
        let up = _mm512_setr_ps(
            -0.0, -0.0, -0.0, -0.0, -1.0, -1.0, -1.0, -1.0, -2.0, -2.0, -2.0, -2.0, -3.0, -3.0,
            -3.0, -3.0,
        );
        let b6 = _mm512_broadcast_f32x4(_mm_mul_ps(_mm_set1_ps(6.0), b));
        let rows = spread(_mm512_fmadd_ps(b6, up, _mm512_broadcast_f32x4(t)));
        let (ak, ck) = (
            spread(_mm512_broadcast_f32x4(a)),
            spread(_mm512_broadcast_f32x4(minus_c)),
        );
        let edges: [__m512; 4] = each!(k => _mm512_fmadd_ps(column, ck[k], ak[k]));
        let [x0, x1, y0, y1] = spread4(d);
        let o = _mm_set1_ps(ox);
        let columns = _mm_and_ps(
            _mm_cmp_ps::<LT>(x0, _mm_add_ps(o, _mm_setr_ps(8.0, 16.0, 24.0, 32.0))),
            _mm_cmp_ps::<LT>(_mm_add_ps(o, _mm_setr_ps(0.0, 8.0, 16.0, 24.0)), x1),
        );
        let o = _mm_set1_ps(oy);
        let lines = _mm_and_ps(
            _mm_cmp_ps::<LT>(y0, _mm_add_ps(o, _mm_setr_ps(6.0, 12.0, 18.0, 24.0))),
            _mm_cmp_ps::<LT>(_mm_add_ps(o, _mm_setr_ps(0.0, 6.0, 12.0, 18.0)), y1),
        );
        let (columns, lines) = (_mm_movemask_ps(columns) as u32, _mm_movemask_ps(lines) as u32);
        let mut boxed = 0u32;
        for j in 0..4 {
            if lines & (1 << j) != 0 {
                boxed |= columns << (4 * j);
            }
        }
        inside(&rows, &edges) & (boxed as __mmask16)
    }

    /// Large rasterizer in 512-bit registers; see [`super::scalar::large`].
    ///
    /// # Safety
    /// Same as [`small`].
    #[target_feature(enable = "avx512f,avx512vl")]
    pub(crate) unsafe fn large(
        list: *const u16,
        count: usize,
        records: *const Record,
        tile: *mut f32,
        origin: [f32; 2],
    ) {
        let [ox, oy] = origin;
        let sign = _mm_set1_ps(-0.0);
        let sx = _mm_add_ps(_mm_set1_ps(ox), _mm_setr_ps(0.0, 0.5, 0.0, 0.5));
        let sy = _mm_sub_ps(_mm_setr_ps(-0.0, -0.0, -0.5, -0.5), _mm_set1_ps(oy));
        let near = _mm512_setr_ps(
            0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 2.0, 2.0, 2.0, 2.0, 3.0, 3.0, 3.0, 3.0,
        );
        let far = _mm512_setr_ps(
            4.0, 4.0, 4.0, 4.0, 5.0, 5.0, 5.0, 5.0, 6.0, 6.0, 6.0, 6.0, 7.0, 7.0, 7.0, 7.0,
        );
        for n in 0..count {
            // SAFETY: by contract.
            let [a, b, c, d] = unsafe { terms(records.add(usize::from(*list.add(n)))) };
            let mut todo = u32::from(cells(a, b, c, d, origin));
            if todo == 0 {
                continue;
            }
            let (bk, ck) = (spread4(b), spread4(c));
            let minus_b = spread4(_mm_xor_ps(b, sign));
            let minus_c = _mm512_broadcast_f32x4(_mm_xor_ps(c, sign));
            let mut row: [__m128; 4] = each!(k => _mm_fmadd_ps(sy, bk[k], _mm_mul_ps(sx, ck[k])));
            let mut rows = [[_mm512_setzero_ps(); 4]; 6];
            for (r, wide) in rows.iter_mut().enumerate() {
                if r != 0 {
                    row = each!(k => _mm_add_ps(row[k], minus_b[k]));
                }
                *wide = each!(k => _mm512_broadcast_f32x4(row[k]));
            }
            while todo != 0 {
                let cell = todo.trailing_zeros() as usize;
                todo &= todo - 1;
                let (i, j) = (cell % 4, cell / 4);
                let base = _mm_fnmadd_ps(
                    _mm_set1_ps((8 * i) as f32),
                    c,
                    _mm_fmadd_ps(b, _mm_set1_ps((6 * j) as f32), a),
                );
                let base = _mm512_broadcast_f32x4(base);
                let (left, right) = (
                    spread(_mm512_fmadd_ps(minus_c, near, base)),
                    spread(_mm512_fmadd_ps(minus_c, far, base)),
                );
                // SAFETY: the cell's 6 rows of 8 pixels lie inside the tile.
                let at = unsafe { tile.add(6 * j * ROW + 8 * i * 4) };
                for (r, row) in rows.iter().enumerate() {
                    // SAFETY: within the cell bounds above.
                    unsafe {
                        put(
                            at.add(r * ROW),
                            _mm512_maskz_sub_ps(inside(row, &left), left[3], row[3]),
                        );
                        put(
                            at.add(r * ROW + 16),
                            _mm512_maskz_sub_ps(inside(row, &right), right[3], row[3]),
                        );
                    }
                }
            }
        }
        rest();
    }
}

#[cfg(target_arch = "x86_64")]
mod direct {
    use super::{Record, half, wide};

    /// Replacement for the driver's call to the small rasterizer.
    /// Returns `count as usize`, matching the title's return register.
    pub(super) extern "system" fn small<const HALF: bool>(
        list: *const u16,
        count: u32,
        records: *const Record,
        tile: *mut f32,
        origin: *const [f32; 4],
    ) -> usize {
        if count == 0 {
            return 0;
        }
        // SAFETY: `origin`, `list`, `records`, and `tile` come from the title's
        // tile driver; `install` selected `HALF` for this processor's ISA.
        unsafe {
            let from = [(*origin)[0], (*origin)[1]];
            if HALF {
                half::small(list, count as usize, records, tile, from);
            } else {
                wide::small(list, count as usize, records, tile, from);
            }
        }
        count as usize
    }

    /// Replacement for the driver's call to the large rasterizer.
    /// Does nothing for `count as i32 <= 0`, matching the title's signed check.
    pub(super) extern "system" fn large<const HALF: bool>(
        list: *const u16,
        count: u32,
        records: *const Record,
        tile: *mut f32,
        origin: *const [f32; 4],
    ) -> usize {
        let Ok(triangles) = usize::try_from(count as i32) else {
            return 0;
        };
        if triangles == 0 {
            return 0;
        }
        // SAFETY: as `small`.
        unsafe {
            let from = [(*origin)[0], (*origin)[1]];
            if HALF {
                half::large(list, triangles, records, tile, from);
            } else {
                wide::large(list, triangles, records, tile, from);
            }
        }
        0
    }
}

/// Checks whether both call sites in `base..base + size` hold the exact retail
/// bytes and target RVAs; returns `Err(rva)` on the first mismatch or out-of-range
/// span without modifying anything.
///
/// # Safety
/// `base..base + size` is readable mapped memory.
unsafe fn verify_sites(base: usize, size: usize) -> Result<(), usize> {
    if base == 0 || base.checked_add(size).is_none() {
        return Err(0);
    }
    for (rva, expected, target) in [
        (SMALL_CALL_RVA, &SMALL_CALL_BYTES, SMALL_TARGET_RVA),
        (LARGE_CALL_RVA, &LARGE_CALL_BYTES, LARGE_TARGET_RVA),
    ] {
        if rva.checked_add(expected.len()).is_none_or(|end| end > size) || target >= size {
            return Err(rva);
        }
        // SAFETY: `rva..rva + 5` lies within `base..base + size`.
        let found = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) };
        if found != expected || !vx_loader::callhook::is_call_to(found, rva, target) {
            return Err(rva);
        }
    }
    Ok(())
}

/// Redirects both software occlusion rasterizer call sites in the image at
/// `base` (`size` bytes, BLAKE3 `blake3_hex`) to [`Form`]; leaves the image
/// untouched if any pre-check fails or if either patch fails.
///
/// # Safety
/// `base..base + size` is mapped code/memory of the title image and no title
/// thread runs yet.
#[cfg(target_arch = "x86_64")]
unsafe fn place_form(
    blake3_hex: &str,
    base: usize,
    size: usize,
    form: Form,
) -> Result<(), String> {
    if !blake3_hex.eq_ignore_ascii_case(RETAIL_BUILD) {
        return Err("unsupported build".to_owned());
    }
    // SAFETY: forwarded from caller.
    if let Err(rva) = unsafe { verify_sites(base, size) } {
        return Err(format!("unexpected bytes or bounds at title+{rva:#x}"));
    }
    let (small_hook, large_hook) = match form {
        Form::Wide => (
            direct::small::<false> as *const () as usize,
            direct::large::<false> as *const () as usize,
        ),
        Form::Half => (
            direct::small::<true> as *const () as usize,
            direct::large::<true> as *const () as usize,
        ),
    };
    // SAFETY: verified exact 5-byte `E8 rel32` instruction; no title thread runs yet.
    unsafe { vx_loader::call_site(base + SMALL_CALL_RVA, &SMALL_CALL_BYTES, small_hook) }
        .map_err(|e| format!("small site at title+{SMALL_CALL_RVA:#x}: {e}"))?;
    // SAFETY: verified exact 5-byte `E8 rel32` instruction; roll back the small
    // site if the large site cannot be patched so the pair is atomic.
    if let Err(e) =
        unsafe { vx_loader::call_site(base + LARGE_CALL_RVA, &LARGE_CALL_BYTES, large_hook) }
    {
        let current_small =
            unsafe { *(base.wrapping_add(SMALL_CALL_RVA) as *const [u8; 5]) };
        let _ = unsafe {
            vx_loader::patch(base + SMALL_CALL_RVA, &current_small, &SMALL_CALL_BYTES)
        };
        return Err(format!("large site at title+{LARGE_CALL_RVA:#x}: {e}"));
    }
    Ok(())
}

/// Installs the native AVX-512 / AVX2 software occlusion rasterizers on retail
/// build 1.0.2.1 when `REVIVE_OCCLUSION_RASTER` is enabled (default on; `0`
/// disables). Never aborts: logs one line and leaves the title's code intact on
/// any mismatch or when switched off.
///
/// # Safety
/// `base..base + size` is the mapped title image and no title thread runs yet.
pub(crate) unsafe fn install(blake3_hex: &str, base: usize, size: usize) {
    let raw = vx_core::env::var_os(SWITCH).map(|v| v.to_string_lossy().into_owned());
    let (choice, unknown) = parse_choice(raw.as_deref());
    if let Some(word) = unknown {
        tracing::warn!(
            "occlusion: {SWITCH}={word:?} is not 1, 0, avx512 or avx2; using automatic selection"
        );
    }
    if choice == Choice::Off {
        tracing::info!("occlusion: keeping the title's rasterizers ({SWITCH}=0)");
        return;
    }
    if !blake3_hex.eq_ignore_ascii_case(RETAIL_BUILD) {
        tracing::info!(
            "occlusion: not for this build (1.0.2.1 only), keeping the title's rasterizers"
        );
        return;
    }
    let (wide, half) = (wide_here(), half_here());
    if choice == Choice::Wide && !wide && half {
        tracing::warn!(
            "occlusion: {SWITCH}=avx512 requested, but AVX-512 is unavailable on this processor; using AVX2"
        );
    }
    let Some(form) = select_form(wide, half, choice) else {
        tracing::warn!(
            "occlusion: processor lacks required SIMD support (AVX2 + FMA), keeping the title's rasterizers"
        );
        return;
    };
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: forwarded from caller.
        match unsafe { place_form(blake3_hex, base, size, form) } {
            Ok(()) => {
                let width = match form {
                    Form::Wide => "16 samples/op (AVX-512)",
                    Form::Half => "8 samples/op (AVX2 + FMA)",
                };
                tracing::info!(
                    "occlusion: native software occlusion rasterizers active, {width} ({SWITCH}=0 disables)"
                );
            }
            Err(reason) => {
                tracing::warn!(
                    "occlusion: not placed, keeping the title's rasterizers: {reason}"
                );
            }
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = (base, size, form);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic xorshift64 PRNG so every machine tests the exact same
    /// triangle batches and NaN/infinity/denormal edge cases.
    struct Dice(u64);

    impl Dice {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn between(&mut self, low: f32, high: f32) -> f32 {
            low + (high - low) * ((self.next() >> 40) as f32 / (1u64 << 24) as f32)
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }

        fn odd(&mut self) -> f32 {
            [
                f32::NAN,
                -f32::NAN,
                f32::INFINITY,
                f32::NEG_INFINITY,
                0.0,
                -0.0,
                1.0e30,
                -1.0e30,
                f32::MIN_POSITIVE / 4.0,
                3.0e9,
            ][self.below(10) as usize]
        }
    }

    fn triangle(points: [[f32; 2]; 3], depth: [f32; 3]) -> Record {
        let [mut p, mut q, r] = points;
        if (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0]) < 0.0 {
            std::mem::swap(&mut p, &mut q);
        }
        let mut record = Record::default();
        for (k, (from, to)) in [(p, q), (q, r), (r, p)].into_iter().enumerate() {
            let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
            (record.a[k], record.b[k], record.c[k]) = (from[0] * dy - from[1] * dx, dx, dy);
        }
        (record.a[3], record.b[3], record.c[3]) = (depth[0], depth[1], depth[2]);
        let (xs, ys) = (points.map(|p| p[0]), points.map(|p| p[1]));
        let least = |v: [f32; 3]| v.into_iter().fold(f32::MAX, f32::min);
        let most = |v: [f32; 3]| v.into_iter().fold(f32::MIN, f32::max);
        record.d = [least(xs).floor(), most(xs), least(ys).floor(), most(ys)];
        record
    }

    fn records(dice: &mut Dice, origin: [f32; 2], reach: f32, n: usize) -> Vec<Record> {
        (0..n)
            .map(|_| {
                let centre = [
                    origin[0] + dice.between(-6.0, 38.0),
                    origin[1] + dice.between(-6.0, 30.0),
                ];
                let mut record = triangle(
                    std::array::from_fn(|_| {
                        [
                            centre[0] + dice.between(0.0, reach),
                            centre[1] + dice.between(0.0, reach),
                        ]
                    }),
                    [
                        dice.between(0.0, 1.0),
                        dice.between(-0.01, 0.01),
                        dice.between(-0.01, 0.01),
                    ],
                );
                match dice.below(12) {
                    0 => {
                        let (field, place, odd) =
                            (dice.below(4), dice.below(4) as usize, dice.odd());
                        match field {
                            0 => record.a[place] = odd,
                            1 => record.b[place] = odd,
                            2 => record.c[place] = odd,
                            _ => record.d[place] = odd,
                        }
                    }
                    1 => {
                        record = Record {
                            a: std::array::from_fn(|_| dice.between(-50.0, 50.0)),
                            b: std::array::from_fn(|_| dice.between(-2.0, 2.0)),
                            c: std::array::from_fn(|_| dice.between(-2.0, 2.0)),
                            d: record.d,
                        };
                    }
                    _ => {}
                }
                record
            })
            .collect()
    }

    fn tile(dice: &mut Dice) -> Box<[f32; TILE]> {
        let mut tile = Box::new([0.0; TILE]);
        for sample in tile.iter_mut() {
            *sample = match dice.below(40) {
                0 => -0.0,
                1 => f32::NAN,
                2 => -1.5,
                _ => dice.between(-0.25, 0.75),
            };
        }
        tile
    }

    /// Bit-for-bit equality across all 3,072 samples (NaN payload differences
    /// excluded only when both are NaN, matching x86 SIMD NaN propagation).
    fn same(a: &[f32; TILE], b: &[f32; TILE]) -> Result<(), String> {
        match a
            .iter()
            .zip(b.iter())
            .position(|(a, b)| a.to_bits() != b.to_bits() && !(a.is_nan() && b.is_nan()))
        {
            None => Ok(()),
            Some(at) => Err(format!(
                "sample {at} (row {}, pixel {}, sample {}): {:#010x} vs {:#010x}",
                at / ROW,
                at % ROW / 4,
                at % 4,
                a[at].to_bits(),
                b[at].to_bits()
            )),
        }
    }

    #[test]
    fn switch_parsing_and_form_selection_cover_all_modes() {
        assert_eq!(parse_choice(None), (Choice::Auto, None));
        for on in ["1", "on", "TRUE", " yes ", "auto", " AUTO "] {
            assert_eq!(parse_choice(Some(on)), (Choice::Auto, None), "{on}");
        }
        for off in ["", "   ", "0", "off", "FALSE", " no "] {
            assert_eq!(parse_choice(Some(off)), (Choice::Off, None), "{off}");
        }
        assert_eq!(parse_choice(Some("avx512")), (Choice::Wide, None));
        assert_eq!(parse_choice(Some(" WIDE ")), (Choice::Wide, None));
        assert_eq!(parse_choice(Some("avx2")), (Choice::Half, None));
        assert_eq!(parse_choice(Some(" HALF ")), (Choice::Half, None));
        assert_eq!(parse_choice(Some("bogus")), (Choice::Auto, Some("bogus")));

        assert_eq!(select_form(true, true, Choice::Off), None);
        assert_eq!(select_form(true, true, Choice::Auto), Some(Form::Wide));
        assert_eq!(select_form(false, true, Choice::Auto), Some(Form::Half));
        assert_eq!(select_form(false, false, Choice::Auto), None);
        assert_eq!(select_form(true, true, Choice::Half), Some(Form::Half));
        assert_eq!(select_form(true, true, Choice::Wide), Some(Form::Wide));
        assert_eq!(select_form(false, true, Choice::Wide), Some(Form::Half));
    }

    #[test]
    fn call_site_constants_match_known_targets_and_site_hashes() {
        assert!(vx_loader::callhook::is_call_to(
            &SMALL_CALL_BYTES,
            SMALL_CALL_RVA,
            SMALL_TARGET_RVA
        ));
        assert!(vx_loader::callhook::is_call_to(
            &LARGE_CALL_BYTES,
            LARGE_CALL_RVA,
            LARGE_TARGET_RVA
        ));
        assert_eq!(
            blake3::hash(&SMALL_CALL_BYTES).to_hex().as_str(),
            "725e3d1d1cf78eabdb22f93feaffdc9ba04e7a17761a712e0c2a14f989162d04"
        );
        assert_eq!(
            blake3::hash(&LARGE_CALL_BYTES).to_hex().as_str(),
            "5c2ecb8c13540ff39eef2fc3a39e9ea117a105783709f22557a5f9764c9f47df"
        );
    }

    #[test]
    fn clipped_tiles_edge_tests_and_depth_comparisons_match_title_rules() {
        let flat = |edge: f32, d: [f32; 4]| Record {
            a: [edge, edge, edge, 0.75],
            b: [0.0; 4],
            c: [0.0; 4],
            d,
        };
        let origin = [32.0, 24.0];

        // Small rasterizer: writes 0.75 inside its clamped 4 x 4 block.
        let mut t = Box::new([-2.0f32; TILE]);
        scalar::small(&[0], &[flat(1.0, [37.0, 39.0, 29.0, 31.0])], &mut t, origin);
        for (at, sample) in t.iter().enumerate() {
            let (row, pixel) = (at / ROW, at % ROW / 4);
            let inside = (5..9).contains(&row) && (5..9).contains(&pixel);
            assert_eq!(*sample, if inside { 0.75 } else { -2.0 }, "row {row} pixel {pixel}");
        }

        // Clamped corner beyond tile bounds clamps to (28, 0); failed edge tests
        // still apply `max(old, +0.0)`, turning negative samples into `+0.0`.
        scalar::small(&[0], &[flat(-1.0, [500.0, 501.0, -9.0, -8.0])], &mut t, origin);
        for (at, sample) in t.iter().enumerate() {
            let (row, pixel) = (at / ROW, at % ROW / 4);
            let expected: f32 = if row < 4 && pixel >= 28 {
                0.0
            } else if (5..9).contains(&row) && (5..9).contains(&pixel) {
                0.75
            } else {
                -2.0
            };
            assert_eq!(sample.to_bits(), expected.to_bits(), "row {row} pixel {pixel}");
        }

        // Every extreme bound stays inside `[0..=28] x [0..=20]` across all 12 tiles.
        for origin in (0..12).map(|k| [32.0 * (k % 4) as f32, 24.0 * (k / 4) as f32]) {
            for bound in [
                f32::NAN,
                -f32::NAN,
                f32::INFINITY,
                f32::NEG_INFINITY,
                -1.0e30,
                3.0e9,
                -0.0,
                1.0e-40,
                origin[0] + 27.999,
                origin[1] + 31.0,
            ] {
                let (x, y, ..) = scalar::corner([bound; 4], origin);
                assert!(x <= 28 && y <= 20, "{origin:?} {bound}");
            }
        }

        // Large rasterizer: touched 8 x 6 cells only.
        let mut t = Box::new([-2.0f32; TILE]);
        let record = flat(1.0, [41.0, 50.0, 25.0, 37.0]);
        assert_eq!(scalar::cells(&record, origin), 0b0000_0110_0110_0110);
        scalar::large(&[0], &[record], &mut t, origin);
        for (at, sample) in t.iter().enumerate() {
            let (row, pixel) = (at / ROW, at % ROW / 4);
            assert_eq!(
                *sample,
                if row < 18 && (8..24).contains(&pixel) { 0.75 } else { -2.0 },
                "row {row} pixel {pixel}"
            );
        }
        // Empty cell mask writes nothing at all (not even +0.0).
        scalar::large(&[0], &[flat(-1.0, [32.0, 64.0, 24.0, 48.0])], &mut t, origin);
        assert_eq!(t.iter().filter(|s| **s == 0.0).count(), 0);

        let mut t = Box::new([0.0f32; TILE]);
        scalar::large(
            &[0],
            &[triangle([[34.0, 26.0], [60.0, 28.0], [36.0, 46.0]], [0.5, 0.0, 0.0])],
            &mut t,
            origin,
        );
        assert_eq!((t[10 * ROW + 10 * 4], t[20 * ROW + 30 * 4]), (0.5, 0.0));
    }

    #[cfg(target_arch = "x86_64")]
    type Draw = unsafe fn(*const u16, usize, *const Record, *mut f32, [f32; 2]);

    #[cfg(target_arch = "x86_64")]
    fn assert_matches_scalar_reference(draw_small: Draw, draw_large: Draw) {
        let mut dice = Dice(0x9E37_79B9_7F4A_7C15);
        let (mut written, mut cells_seen) = (0usize, 0u32);
        for round in 0..400 {
            let origin = [32.0 * dice.below(4) as f32, 24.0 * dice.below(3) as f32];
            let is_large = round % 2 == 1;
            let recs = records(&mut dice, origin, if is_large { 40.0 } else { 4.0 }, 48);
            let list: Vec<u16> = (0..40).map(|_| dice.below(48) as u16).collect();
            let start = tile(&mut dice);
            let (mut reference, mut ours) = (start.clone(), start.clone());
            if is_large {
                scalar::large(&list, &recs, &mut reference, origin);
                // SAFETY: caller verified ISA; indices lie within `recs`.
                unsafe {
                    draw_large(list.as_ptr(), list.len(), recs.as_ptr(), ours.as_mut_ptr(), origin);
                }
                cells_seen |= list.iter().fold(0, |all, &n| {
                    all | u32::from(scalar::cells(&recs[usize::from(n)], origin))
                });
            } else {
                scalar::small(&list, &recs, &mut reference, origin);
                // SAFETY: as above.
                unsafe {
                    draw_small(list.as_ptr(), list.len(), recs.as_ptr(), ours.as_mut_ptr(), origin);
                }
            }
            same(&reference, &ours)
                .unwrap_or_else(|what| panic!("round {round} (large={is_large}): {what}"));
            written += reference
                .iter()
                .zip(start.iter())
                .filter(|(a, b)| a.to_bits() != b.to_bits())
                .count();
        }
        assert!(written > 100_000, "insufficient samples written: {written}");
        assert_eq!(cells_seen, 0xFFFF, "all 16 cell positions must be exercised");
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn avx2_half_form_is_bit_identical_to_scalar_reference() {
        assert!(half_here(), "test host requires AVX2 + FMA");
        assert_matches_scalar_reference(half::small, half::large);
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn avx512_wide_form_is_bit_identical_to_scalar_reference() {
        if !wide_here() {
            println!("occlusion_raster: AVX-512 unavailable on this CPU, skipping wide execution");
            return;
        }
        assert_matches_scalar_reference(wide::small, wide::large);
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "xsave")]
    unsafe fn state_in_use() -> u64 {
        // SAFETY: caller verified XGETBV(1) support.
        unsafe { core::arch::x86_64::_xgetbv(1) }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx512f,xsave")]
    unsafe fn zero_is_rest() -> bool {
        // SAFETY: caller verified AVX-512 and XGETBV(1).
        unsafe {
            core::arch::asm!(
                "vpternlogd zmm20, zmm20, zmm20, 0xff",
                "kxnorw k3, k3, k3",
                out("zmm20") _,
                out("k3") _
            );
            let set = state_in_use();
            core::arch::asm!(
                "vpxord xmm20, xmm20, xmm20",
                "kxorw k3, k3, k3",
                out("zmm20") _,
                out("k3") _
            );
            set & 0xA0 == 0xA0 && state_in_use() & 0xA0 == 0
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn simd_forms_leave_extended_register_state_at_rest() {
        let readable = std::arch::is_x86_feature_detected!("xsave")
            && core::arch::x86_64::__cpuid_count(0xD, 1).eax & 0b100 != 0;
        if !readable {
            return;
        }
        let mut dice = Dice(7);
        let recs = records(&mut dice, [0.0, 0.0], 30.0, 16);
        let list: Vec<u16> = (0..16).collect();
        let mut ours = tile(&mut dice);

        if half_here() {
            // SAFETY: AVX2+FMA and XGETBV(1) verified above.
            unsafe {
                let before = state_in_use();
                half::large(list.as_ptr(), list.len(), recs.as_ptr(), ours.as_mut_ptr(), [0.0, 0.0]);
                let after_large = state_in_use();
                half::small(list.as_ptr(), list.len(), recs.as_ptr(), ours.as_mut_ptr(), [0.0, 0.0]);
                let after_small = state_in_use();
                for after in [after_large, after_small] {
                    assert_eq!((after & 0b100, after & 0xE0 & !before), (0, 0));
                }
            }
        }
        if wide_here() {
            // SAFETY: AVX-512 and XGETBV(1) verified above.
            unsafe {
                let tracked = zero_is_rest();
                wide::large(list.as_ptr(), list.len(), recs.as_ptr(), ours.as_mut_ptr(), [0.0, 0.0]);
                let after_large = state_in_use();
                wide::small(list.as_ptr(), list.len(), recs.as_ptr(), ours.as_mut_ptr(), [0.0, 0.0]);
                let after_small = state_in_use();
                let must = if tracked { 0b1110_0100 } else { 0b0100_0100 };
                assert_eq!((after_large & must, after_small & must), (0, 0));
            }
        }
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn mock_pe_refuses_single_byte_flips_and_redirects_both_calls_when_valid() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };

        // Allocate only the span `[FIRST..END)` and compute `fake_base = page - FIRST`
        // so we don't allocate 86 MiB per test run.
        const FIRST: usize = SMALL_CALL_RVA & !0xFFF;
        const END: usize = (LARGE_TARGET_RVA + 0x1000) & !0xFFF;
        const LEN: usize = END - FIRST;

        // SAFETY: private RWX allocation freed at the end of the test.
        unsafe {
            let page = VirtualAlloc(
                std::ptr::null(),
                LEN,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            ) as usize;
            assert_ne!(page, 0);
            std::ptr::write_bytes(page as *mut u8, 0xCC, LEN);
            let base = page.wrapping_sub(FIRST);

            let write_sites = || {
                std::ptr::copy_nonoverlapping(
                    SMALL_CALL_BYTES.as_ptr(),
                    (base + SMALL_CALL_RVA) as *mut u8,
                    5,
                );
                std::ptr::copy_nonoverlapping(
                    LARGE_CALL_BYTES.as_ptr(),
                    (base + LARGE_CALL_RVA) as *mut u8,
                    5,
                );
            };
            let read_small =
                || *(base.wrapping_add(SMALL_CALL_RVA) as *const [u8; 5]);
            let read_large =
                || *(base.wrapping_add(LARGE_CALL_RVA) as *const [u8; 5]);

            write_sites();

            // 1. Wrong build hash -> refused, bytes untouched.
            assert!(place_form(&"0".repeat(64), base, END, Form::Half).is_err());
            assert_eq!(read_small(), SMALL_CALL_BYTES);
            assert_eq!(read_large(), LARGE_CALL_BYTES);

            // 2. Image size too small -> refused, bytes untouched.
            assert!(place_form(RETAIL_BUILD, base, LARGE_TARGET_RVA, Form::Half).is_err());
            assert_eq!(read_small(), SMALL_CALL_BYTES);
            assert_eq!(read_large(), LARGE_CALL_BYTES);

            // 3. Every single byte of SMALL_CALL_BYTES and LARGE_CALL_BYTES flipped -> refused, untouched.
            for rva in [SMALL_CALL_RVA, LARGE_CALL_RVA] {
                for i in 0..5 {
                    let ptr = (base + rva + i) as *mut u8;
                    ptr.write(ptr.read() ^ 0x01);
                    assert!(
                        place_form(RETAIL_BUILD, base, END, Form::Half).is_err(),
                        "rva {rva:#x} + {i} must be refused"
                    );
                    ptr.write(ptr.read() ^ 0x01);
                    assert_eq!(read_small(), SMALL_CALL_BYTES);
                    assert_eq!(read_large(), LARGE_CALL_BYTES);
                }
            }

            // 4. Valid retail bytes -> both calls redirected, and calling through
            //    the ABI entry points matches scalar reference + zero/negative count guards!
            place_form(RETAIL_BUILD, base, END, Form::Half).expect("valid mock installs");
            assert_eq!(read_small()[0], 0xE8);
            assert_eq!(read_large()[0], 0xE8);
            assert_ne!(read_small(), SMALL_CALL_BYTES);
            assert_ne!(read_large(), LARGE_CALL_BYTES);

            let mut dice = Dice(0xC0FFEE);
            let origin = [32.0f32, 24.0, 32.0, 32.0];
            let list: Vec<u16> = (0..40).map(|_| dice.below(48) as u16).collect();
            for use_half in [true, false].into_iter().filter(|&h| h || wide_here()) {
                for is_large in [false, true] {
                    let recs =
                        records(&mut dice, [32.0, 24.0], if is_large { 40.0 } else { 4.0 }, 48);
                    let start = tile(&mut dice);
                    let mut reference = start.clone();
                    if is_large {
                        scalar::large(&list, &recs, &mut reference, [32.0, 24.0]);
                    } else {
                        scalar::small(&list, &recs, &mut reference, [32.0, 24.0]);
                    }
                    let mut ours = start.clone();
                    let ans = match (use_half, is_large) {
                        (true, true) => direct::large::<true>(
                            list.as_ptr(),
                            40,
                            recs.as_ptr(),
                            ours.as_mut_ptr(),
                            &origin,
                        ),
                        (true, false) => direct::small::<true>(
                            list.as_ptr(),
                            40,
                            recs.as_ptr(),
                            ours.as_mut_ptr(),
                            &origin,
                        ),
                        (false, true) => direct::large::<false>(
                            list.as_ptr(),
                            40,
                            recs.as_ptr(),
                            ours.as_mut_ptr(),
                            &origin,
                        ),
                        (false, false) => direct::small::<false>(
                            list.as_ptr(),
                            40,
                            recs.as_ptr(),
                            ours.as_mut_ptr(),
                            &origin,
                        ),
                    };
                    assert_eq!(ans, if is_large { 0 } else { 40 });
                    same(&reference, &ours).expect("ABI entry matches scalar");
                }
            }

            // Zero / negative count guards never dereference `origin`.
            assert_eq!(
                direct::small::<true>(
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null()
                ),
                0
            );
            for empty in [0u32, u32::MAX, i32::MIN as u32] {
                assert_eq!(
                    direct::large::<true>(
                        std::ptr::null(),
                        empty,
                        std::ptr::null(),
                        std::ptr::null_mut(),
                        std::ptr::null()
                    ),
                    0
                );
            }

            assert_ne!(VirtualFree(page as *mut _, 0, MEM_RELEASE), 0);
        }
    }

    #[test]
    #[ignore = "needs the title's executable, outside the repository"]
    fn the_sites_are_those_of_the_retail_image() {
        let path = std::env::var_os("REVIVE_TEST_TITLE_EXE")
            .expect("REVIVE_TEST_TITLE_EXE names the executable");
        let file = std::fs::read(&path).expect("the title's executable is read");
        assert_eq!(blake3::hash(&file).to_hex().as_str(), RETAIL_BUILD, "another build");
        let image = vx_pe::ImageInfo::parse(&file).expect("a PE image");
        let bytes = |at: usize, len: usize| {
            let off = image.rva_to_file_offset(at as u32).expect("inside a section") as usize;
            &file[off..off + len]
        };
        assert_eq!(bytes(SMALL_CALL_RVA, 5), SMALL_CALL_BYTES);
        assert_eq!(bytes(LARGE_CALL_RVA, 5), LARGE_CALL_BYTES);
    }
}
