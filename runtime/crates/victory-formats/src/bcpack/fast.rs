//! The lanes a whole round at a time ([`super::Path`] other than the
//! reference): the 12 or 16 lanes step together, branch-free, then the
//! round's bytes go to the lanes that ask, in lane order, at most 8. Each
//! round is the reference's [`Machine::round`] to the bit; the state is
//! the reference's between rounds, so either can take over at any round.
//!
//! The lanes are independent within a round (each steps on the byte it
//! latched the round before); only the hand-out of bytes is in lane order,
//! a prefix count over the lanes that ask. The fast paths run while at
//! least 16 input bytes are left (a round takes at most 8, and the vector
//! paths load 16), the reference the rest.

use super::{Error, LOW, Machine, Path, STUCK, Tables};
#[cfg(doc)]
use super::LaneModel;

/// The lanes as the fast paths hold them: one array per field, and one bit
/// per lane for the flags.
#[derive(Default)]
#[repr(C, align(64))]
struct Soa {
    x: [u32; 16],
    left: [u32; 16],
    /// The latched byte, valid where `latch_valid` has the lane's bit.
    latch: [u32; 16],
    model: [u32; 16],
    phase: [u32; 16],
    width: [u32; 16],
    /// Bit 0: the fragment resets the state at its end; bit 1: long length.
    flags: [u32; 16],
    out: [u32; 16],
    /// Symbols delivered for position `pos` (valid where `done` says).
    row: [u32; 16],
    /// With two symbols per block, at an odd `pos`: the even position's row.
    even: [u32; 16],
    latch_valid: u32,
    out_valid: u32,
    need: u32,
    stalled: u32,
    /// Lanes in a fragment's payload (phase 3).
    payload: u32,
    /// Each lane's model, per bucket ([`LaneModel`]), for the vector paths.
    start: [[u32; 16]; 8],
    entry: [[u32; 16]; 9],
    split: [[u32; 16]; 9],
}

impl Soa {
    /// Lane `j`'s model into the per-lane copies.
    #[inline]
    fn cache(&mut self, t: &Tables, j: usize) {
        let l = &t.lane[self.model[j] as usize];
        for (k, &v) in l.start.iter().enumerate() {
            self.start[k][j] = v;
        }
        for k in 0..9 {
            self.entry[k][j] = l.entry[k];
            self.split[k][j] = l.split[k];
        }
    }

    fn load(m: &Machine, t: &Tables, records: &[u8]) -> Soa {
        let mut s = Soa::default();
        for (j, l) in m.lanes.iter().enumerate().take(m.n) {
            let bit = 1 << j;
            s.x[j] = l.x;
            s.left[j] = l.left;
            s.latch[j] = l.latch.map_or(0, u32::from);
            s.model[j] = l.model.into();
            s.phase[j] = l.phase.into();
            s.width[j] = l.width.into();
            s.flags[j] = u32::from(l.reset) | u32::from(l.long) << 1;
            s.out[j] = l.out.map_or(0, u32::from);
            s.latch_valid |= if l.latch.is_some() { bit } else { 0 };
            s.out_valid |= if l.out.is_some() { bit } else { 0 };
            s.need |= if l.need { bit } else { 0 };
            s.stalled |= if l.stalled { bit } else { 0 };
            s.payload |= if l.phase == 3 { bit } else { 0 };
            s.row[j] = records[m.at + j * m.per].into();
            if m.per == 2 && m.pos % 2 == 1 {
                s.even[j] = records[m.at - 1 + 2 * j].into();
            }
            s.cache(t, j);
        }
        s
    }

    fn store(&self, m: &mut Machine, records: &mut [u8]) {
        let (at, per, odd, done) = (m.at, m.per, m.pos % 2 == 1, m.done);
        for (j, l) in m.lanes.iter_mut().enumerate().take(m.n) {
            let has = |mask: u32| mask >> j & 1 != 0;
            l.x = self.x[j];
            l.left = self.left[j];
            l.latch = has(self.latch_valid).then_some(self.latch[j] as u8);
            l.model = self.model[j] as u8;
            l.phase = self.phase[j] as u8;
            l.reset = self.flags[j] & 1 != 0;
            l.long = self.flags[j] & 2 != 0;
            l.out = has(self.out_valid).then_some(self.out[j] as u8);
            l.need = has(self.need);
            l.stalled = has(self.stalled);
            if has(done) {
                records[at + j * per] = self.row[j] as u8;
            }
            if per == 2 && odd {
                records[at - 1 + 2 * j] = self.even[j] as u8;
            }
        }
    }
}

/// Runs whole rounds by `path` from input byte `p` while `pos` is short of
/// `end` and 16 input bytes are left; returns where the input stands.
pub(super) fn rounds(
    path: Path,
    m: &mut Machine,
    t: &Tables,
    src: &[u8],
    p: usize,
    end: usize,
    records: &mut [u8],
) -> Result<usize, Error> {
    if m.pos >= end || src.len() < p + 16 {
        return Ok(p);
    }
    let mut s = Soa::load(m, t, records);
    let r = match path {
        #[cfg(target_arch = "x86_64")]
        // SAFETY: the caller checked the CPU runs the path (`Path::available`).
        Path::Avx512 if m.per == 1 => unsafe { avx512::rounds::<1>(&mut s, m, t, src, p, end, records) },
        #[cfg(target_arch = "x86_64")]
        // SAFETY: as above.
        Path::Avx512 => unsafe { avx512::rounds::<2>(&mut s, m, t, src, p, end, records) },
        #[cfg(target_arch = "x86_64")]
        // SAFETY: as above.
        Path::Avx2 if m.per == 1 => unsafe { avx2::rounds::<1>(&mut s, m, t, src, p, end, records) },
        #[cfg(target_arch = "x86_64")]
        // SAFETY: as above.
        Path::Avx2 => unsafe { avx2::rounds::<2>(&mut s, m, t, src, p, end, records) },
        _ => scalar(&mut s, m, t, src, p, end, records),
    };
    s.store(m, records);
    r
}

/// The lowest 8 set bits of `f`: the lanes that get a byte this round.
#[inline(always)]
fn first8(f: u32) -> u32 {
    #[cfg(all(target_arch = "x86_64", target_feature = "bmi2"))]
    {
        // SAFETY: BMI2 is enabled for the whole build.
        unsafe { std::arch::x86_64::_pdep_u32(0xff, f) }
    }
    #[cfg(not(all(target_arch = "x86_64", target_feature = "bmi2")))]
    {
        let mut rest = f;
        for _ in 0..8 {
            rest &= rest.wrapping_sub(1);
        }
        f ^ rest
    }
}

/// Bits of `mask`, lowest first.
#[inline(always)]
fn bits(mut mask: u32) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        (mask != 0).then(|| {
            let j = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            j
        })
    })
}

/// The header and length steps of the lanes in `h` (active, outside a
/// payload, with a byte latched): rare, a few per fragment.
#[inline(never)]
fn header(s: &mut Soa, t: &Tables, h: u32) {
    for j in bits(h) {
        let b = s.latch[j];
        match s.phase[j] {
            0 => {
                // The top two bits shrink the alphabet; width >= 3.
                s.model[j] = (s.width[j] - (b >> 6)) * 16 + (b & 15);
                s.cache(t, j);
                s.flags[j] = b >> 4 & 3;
                s.left[j] = 0;
                s.phase[j] = 1;
            }
            1 if s.flags[j] & 2 != 0 => {
                s.left[j] = b;
                s.phase[j] = 2;
            }
            1 => {
                s.left[j] = b + 1;
                s.phase[j] = 3;
                s.payload |= 1 << j;
            }
            _ => {
                s.left[j] = (b << 8 | s.left[j]) + 257;
                s.phase[j] = 3;
                s.payload |= 1 << j;
            }
        }
    }
    s.need |= h;
    s.latch_valid &= !h;
}

/// Lanes that ended their fragment this round (outside a payload now).
#[inline(never)]
fn ended(s: &mut Soa, e: u32, x0: &[u32; 16]) {
    for j in bits(e) {
        s.phase[j] = 0;
        s.x[j] = if s.flags[j] & 1 != 0 { 0 } else { x0[j] };
    }
    s.payload &= !e;
    s.need = (s.need & !e) | (e & !s.latch_valid);
}

/// Writes the finished row of position `pos` (at `at`).
#[inline(always)]
fn emit(s: &mut Soa, n: usize, per: usize, pos: usize, at: usize, records: &mut [u8]) {
    if per == 1 {
        for (r, &v) in records[at..at + n].iter_mut().zip(&s.row) {
            *r = v as u8;
        }
    } else if pos.is_multiple_of(2) {
        s.even = s.row;
    } else {
        for (j, pair) in records[at - 1..at - 1 + 2 * n].chunks_exact_mut(2).enumerate() {
            pair[0] = s.even[j] as u8;
            pair[1] = s.row[j] as u8;
        }
    }
}

/// The schedule's end of a round, shared by the paths: who reads (given
/// the lanes that ask), who stalls, who delivers. Returns the lanes that
/// get a byte.
#[inline(always)]
fn schedule(s: &mut Soa, done: u32, full: u32) -> (u32, u32) {
    let waiting = s.out_valid & done;
    let asking = s.need & !waiting & full;
    let fetch = first8(asking);
    s.stalled = waiting | (asking & !fetch);
    let deliver = !s.stalled & s.out_valid & full;
    (fetch, deliver)
}


fn scalar(
    s: &mut Soa,
    m: &mut Machine,
    t: &Tables,
    src: &[u8],
    mut p: usize,
    end: usize,
    records: &mut [u8],
) -> Result<usize, Error> {
    let full = m.full;
    while m.pos < end && p + 16 <= src.len() {
        let active = !s.stalled & full;
        let pay = active & s.payload;
        let hdr = active & !s.payload & s.latch_valid;
        if hdr != 0 {
            header(s, t, hdr);
        }
        let x0 = s.x;
        let (mut dec, mut fin) = (0u32, 0u32);
        for j in bits(pay) {
            let bit = 1 << j;
            let lv = s.latch_valid & bit != 0;
            let x = s.x[j];
            let rd = x < LOW && lv;
            let x = if rd { x << 8 | s.latch[j] } else { x };
            s.left[j] -= u32::from(rd);
            if rd {
                s.latch_valid &= !bit;
            }
            let left = s.left[j] != 0;
            let need = left && s.latch_valid & bit == 0;
            s.need = (s.need & !bit) | if need { bit } else { 0 };
            // The decode, whether or not it is kept.
            let slot = x & 0xffff;
            let model = s.model[j] as usize;
            let b = super::bucket_of(t, model as u8, slot);
            let (st, f) = (t.start[model][b], t.freq[model][b]);
            let offset = slot.wrapping_sub(st);
            // Bucket 0: the offset is below its frequency, the quotient 0.
            let q = ((u64::from(offset) * t.recip[model][b]) >> 32) as u32;
            let zero = u32::from(b == 0);
            let sym = ((1u32 << b) >> 1) + q;
            let rem = offset.wrapping_sub(q.wrapping_mul(f)).wrapping_sub(zero);
            let next = (x >> 16).wrapping_mul(f - zero).wrapping_add(rem);
            let decoded = x > LOW;
            s.x[j] = if decoded { next } else { x };
            s.out[j] = if decoded { sym } else { s.out[j] };
            dec |= if decoded { bit } else { 0 };
            fin |= if !decoded && !left { bit } else { 0 };
        }
        s.out_valid |= dec;
        if fin != 0 {
            ended(s, fin, &x0);
        }
        let (fetch, deliver) = schedule(s, m.done, full);
        for (k, j) in bits(fetch).enumerate() {
            s.latch[j] = src[p + k].into();
        }
        s.latch_valid |= fetch;
        p += fetch.count_ones() as usize;
        for j in bits(deliver) {
            s.row[j] = s.out[j];
        }
        m.done |= deliver;
        s.out_valid &= !deliver;
        let mut moved = deliver != 0;
        if m.done == full {
            emit(s, m.n, m.per, m.pos, m.at, records);
            m.advance();
            moved = true;
        }
        m.idle = if fetch != 0 || moved { 0 } else { m.idle + 1 };
        if m.idle > 3 {
            return Err(STUCK);
        }
    }
    Ok(p)
}

/// Why a vector path's inner loop stopped.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// Done, input short, or stuck (`idle`).
    End,
    /// Lanes at a header or length byte this round (`header`, then on).
    Header(u32),
}

/// Lanes whose fragment resets the state at its end.
fn resets(s: &Soa) -> u32 {
    (0..16).fold(0, |acc, j| acc | (s.flags[j] & 1) << j)
}

// The AVX-512 intrinsics are stable from Rust 1.89; the pinned toolchain
// (rust-toolchain.toml) is newer than the declared minimum.
#[cfg(target_arch = "x86_64")]
#[allow(clippy::incompatible_msrv)]
mod avx512 {
    use super::{Error, LOW, Machine, STUCK, Soa, Stop, Tables, header, resets};
    use std::arch::x86_64::*;

    /// [`super::scalar`] with the 16 lanes in one register. The bucket is
    /// found against the lane's own copy of its model's starts (8 compares)
    /// and its entry picked by masked moves: no gathers. Header and length
    /// steps leave the inner loop (no call in it, so nothing is spilled).
    #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512vbmi2,bmi2")]
    pub(super) fn rounds<const PER: usize>(
        s: &mut Soa,
        m: &mut Machine,
        t: &Tables,
        src: &[u8],
        mut p: usize,
        end: usize,
        records: &mut [u8],
    ) -> Result<usize, Error> {
        loop {
            let stop = inner::<PER>(s, m, src, &mut p, end, records);
            match stop {
                Stop::Header(h) => header(s, t, h),
                Stop::End if m.idle > 3 => return Err(STUCK),
                Stop::End => return Ok(p),
            }
        }
    }

    #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512vbmi2,bmi2")]
    fn inner<const PER: usize>(
        s: &mut Soa,
        m: &mut Machine,
        src: &[u8],
        p: &mut usize,
        end: usize,
        records: &mut [u8],
    ) -> Stop {
        let full = m.full;
        let (n, stride) = (m.n, m.stride);
        // SAFETY (both): 16 u32 in bounds.
        let load = |a: &[u32; 16]| unsafe { _mm512_loadu_si512(a.as_ptr().cast()) };
        let store = |a: &mut [u32; 16], v| unsafe { _mm512_storeu_si512(a.as_mut_ptr().cast(), v) };
        let mut x = load(&s.x);
        let mut left = load(&s.left);
        let mut latch = load(&s.latch);
        let mut out = load(&s.out);
        let mut row = load(&s.row);
        let mut even = load(&s.even);
        let low = _mm512_set1_epi32(LOW as i32);
        let one = _mm512_set1_epi32(1);
        let ffff = _mm512_set1_epi32(0xffff);
        let (mut lvm, mut ovm, mut needm, mut stalledm, mut paym) =
            (s.latch_valid, s.out_valid, s.need, s.stalled, s.payload);
        let resetm = resets(s) as u16;
        let (mut pos, mut at, mut done, mut idle) = (m.pos, m.at, m.done, m.idle);
        let mut pp = *p;
        let mut stop = Stop::End;
        while pos < end && pp + 16 <= src.len() {
            let active = !stalledm & full;
            let hdr = active & !paym & lvm;
            if hdr != 0 {
                stop = Stop::Header(hdr);
                break;
            }
            let pay = (active & paym) as u16;
            let lv = lvm as u16;
            // Masked compares: the masks stay in mask registers on the way
            // from one state to the next.
            let rd = _mm512_mask_cmplt_epu32_mask(pay & lv, x, low);
            let x0 = x;
            let x1 = _mm512_mask_or_epi32(x, rd, _mm512_slli_epi32::<8>(x), latch);
            left = _mm512_mask_sub_epi32(left, rd, left, one);
            let lv = lv & !rd;
            let nz = _mm512_test_epi32_mask(left, left);
            lvm = lv.into();
            needm = (needm & !u32::from(pay)) | u32::from(pay & nz & !lv);
            let dec = _mm512_mask_cmpgt_epu32_mask(pay, x1, low);
            // The decode, in every lane: the last bucket starting at or
            // below the slot (starts ascend, so ge[k] implies ge[k - 1]),
            // its entry and reciprocal, by a tree of selects four deep.
            let slot = _mm512_and_si512(x1, ffff);
            let mut ge = [0u16; 9];
            for k in 1..9 {
                ge[k] = _mm512_cmple_epu32_mask(load(&s.start[k - 1]), slot);
            }
            let past0 = ge[1];
            let pick = |v: &dyn Fn(usize) -> __m512i| {
                let sel = |k: u16, a, b| _mm512_mask_mov_epi32(a, k, b);
                let t0 = sel(ge[1], v(0), v(1));
                let t1 = sel(ge[3], v(2), v(3));
                let t2 = sel(ge[5], v(4), v(5));
                let t3 = sel(ge[7], v(6), v(7));
                let u0 = sel(ge[2], t0, t1);
                let u1 = sel(ge[6], t2, t3);
                sel(ge[8], sel(ge[4], u0, u1), v(8))
            };
            let e = pick(&|k| load(&s.entry[k]));
            let r = pick(&|k| if k == 0 { _mm512_setzero_si512() } else { load(&s.split[k]) });
            let base = pick(&|k| _mm512_set1_epi32(((1u32 << k) >> 1) as i32));
            let st = _mm512_and_si512(e, ffff);
            let f = _mm512_srli_epi32::<16>(e);
            let offset = _mm512_sub_epi32(slot, st);
            // offset / f for offsets below 2^16, exactly: with ceil(2^32 / f)
            // = h * 2^16 + l, (offset * (h * 2^16 + l)) >> 32 in 32-bit
            // products. Bucket 0: 0.
            let h1 = _mm512_and_si512(r, ffff);
            let lo = _mm512_srli_epi32::<16>(_mm512_mullo_epi32(offset, _mm512_srli_epi32::<16>(r)));
            let q = _mm512_add_epi32(_mm512_add_epi32(_mm512_mullo_epi32(offset, h1), offset), lo);
            let q = _mm512_maskz_srli_epi32::<16>(past0, q);
            let sym = _mm512_add_epi32(base, q);
            let rem = _mm512_sub_epi32(offset, _mm512_mullo_epi32(q, f));
            let next = _mm512_add_epi32(_mm512_mullo_epi32(_mm512_srli_epi32::<16>(x1), f), rem);
            x = _mm512_mask_mov_epi32(x1, dec, next);
            out = _mm512_mask_mov_epi32(out, dec, sym);
            ovm |= u32::from(dec);
            // Fragments that end: the state as before the step (or 0).
            let fin = pay & !dec & !nz;
            if fin != 0 {
                x = _mm512_mask_mov_epi32(x, fin, x0);
                x = _mm512_mask_mov_epi32(x, fin & resetm, _mm512_setzero_si512());
                // SAFETY: 16 u32.
                unsafe { _mm512_mask_storeu_epi32(s.phase.as_mut_ptr().cast(), fin, _mm512_setzero_si512()) };
                let fin = u32::from(fin);
                paym &= !fin;
                needm = (needm & !fin) | (fin & !lvm);
            }
            let waiting = ovm & done;
            let asking = needm & !waiting & full;
            let fetch = super::first8(asking);
            stalledm = waiting | (asking & !fetch);
            let deliver = !stalledm & ovm & full;
            // SAFETY: 16 bytes are left at `pp`.
            let bytes = unsafe { _mm_loadu_si128(src.as_ptr().add(pp).cast()) };
            let bytes = _mm512_cvtepu8_epi32(_mm_maskz_expand_epi8(fetch as u16, bytes));
            latch = _mm512_mask_mov_epi32(latch, fetch as u16, bytes);
            lvm |= fetch;
            pp += fetch.count_ones() as usize;
            row = _mm512_mask_mov_epi32(row, deliver as u16, out);
            done |= deliver;
            ovm &= !deliver;
            // The row out once complete, without a branch: masked stores.
            let complete = done == full;
            let all = if complete { u32::MAX } else { 0 };
            let bytes = _mm512_cvtepi32_epi8(row);
            if PER == 1 {
                debug_assert!(at + n <= records.len());
                // SAFETY: the row's bytes are within `records` while `pos < end`.
                unsafe {
                    _mm_mask_storeu_epi8(records.as_mut_ptr().add(at).cast(), (((1u32 << n) - 1) & all) as u16, bytes)
                };
            } else {
                let odd = pos % 2 == 1;
                even = _mm512_mask_mov_epi32(even, (all & if odd { 0 } else { u32::MAX }) as u16, row);
                let e8 = _mm512_cvtepi32_epi8(even);
                let pairs = _mm256_set_m128i(_mm_unpackhi_epi8(e8, bytes), _mm_unpacklo_epi8(e8, bytes));
                let k = ((1u64 << (2 * n)) - 1) as u32 & all & if odd { u32::MAX } else { 0 };
                // At an odd position `at` is past the block's start; the
                // store is masked off at an even one.
                let to = at.saturating_sub(1);
                debug_assert!(to + 2 * n <= records.len());
                // SAFETY: as above.
                unsafe { _mm256_mask_storeu_epi8(records.as_mut_ptr().add(to).cast(), k, pairs) };
            }
            let c = usize::from(complete);
            pos += c;
            at += c * if PER == 1 { stride } else if pos % 2 == 1 { 1 } else { stride - 1 };
            done = if complete { 0 } else { done };
            idle = if fetch != 0 || deliver != 0 || complete { 0 } else { idle + 1 };
            if idle > 3 {
                break;
            }
        }
        store(&mut s.x, x);
        store(&mut s.left, left);
        store(&mut s.latch, latch);
        store(&mut s.out, out);
        store(&mut s.row, row);
        store(&mut s.even, even);
        (s.latch_valid, s.out_valid, s.need, s.stalled, s.payload) = (lvm, ovm, needm, stalledm, paym);
        (m.pos, m.at, m.done, m.idle) = (pos, at, done, idle);
        *p = pp;
        stop
    }
}

#[cfg(target_arch = "x86_64")]
mod avx2 {
    use super::{Error, LOW, Machine, STUCK, Soa, Stop, Tables, header, resets};
    use std::arch::x86_64::*;

    /// Two 8-lane halves.
    #[derive(Clone, Copy)]
    struct V(__m256i, __m256i);

    /// Byte shuffles for a mask of 8 lanes: lane k takes the byte numbered
    /// by the set bits below it, or none (0x80).
    static EXPAND: [u64; 256] = {
        let mut t = [0u64; 256];
        let mut m = 0;
        while m < 256 {
            let (mut v, mut n, mut k) = (0u64, 0u64, 0);
            while k < 8 {
                let byte = if m >> k & 1 != 0 {
                    n += 1;
                    n - 1
                } else {
                    0x80
                };
                v |= byte << (8 * k);
                k += 1;
            }
            t[m] = v;
            m += 1;
        }
        t
    };

    /// [`super::avx512::rounds`] in two registers per field.
    #[target_feature(enable = "avx2,bmi2")]
    pub(super) fn rounds<const PER: usize>(
        s: &mut Soa,
        m: &mut Machine,
        t: &Tables,
        src: &[u8],
        mut p: usize,
        end: usize,
        records: &mut [u8],
    ) -> Result<usize, Error> {
        loop {
            let stop = inner::<PER>(s, m, src, &mut p, end, records);
            match stop {
                Stop::Header(h) => header(s, t, h),
                Stop::End if m.idle > 3 => return Err(STUCK),
                Stop::End => return Ok(p),
            }
        }
    }

    #[target_feature(enable = "avx2,bmi2")]
    fn inner<const PER: usize>(
        s: &mut Soa,
        m: &mut Machine,
        src: &[u8],
        p: &mut usize,
        end: usize,
        records: &mut [u8],
    ) -> Stop {
        let full = m.full;
        let (n, stride) = (m.n, m.stride);
        // SAFETY (both): 16 u32 in bounds.
        let load = |a: &[u32; 16]| unsafe {
            V(_mm256_loadu_si256(a.as_ptr().cast()), _mm256_loadu_si256(a.as_ptr().add(8).cast()))
        };
        let store = |a: &mut [u32; 16], v: V| unsafe {
            _mm256_storeu_si256(a.as_mut_ptr().cast(), v.0);
            _mm256_storeu_si256(a.as_mut_ptr().add(8).cast(), v.1);
        };
        let lanebits = V(
            _mm256_setr_epi32(1, 2, 4, 8, 16, 32, 64, 128),
            _mm256_setr_epi32(256, 512, 1024, 2048, 4096, 8192, 16384, 32768),
        );
        // A mask of lanes as a vector (all ones where set), and back.
        let vec = |mask: u32| {
            let m = _mm256_set1_epi32(mask as i32);
            V(
                _mm256_cmpeq_epi32(_mm256_and_si256(m, lanebits.0), lanebits.0),
                _mm256_cmpeq_epi32(_mm256_and_si256(m, lanebits.1), lanebits.1),
            )
        };
        let mask = |v: V| {
            (_mm256_movemask_ps(_mm256_castsi256_ps(v.0)) as u32)
                | (_mm256_movemask_ps(_mm256_castsi256_ps(v.1)) as u32) << 8
        };
        // Where `k`: b, else a.
        let blend = |a: V, b: V, k: V| V(_mm256_blendv_epi8(a.0, b.0, k.0), _mm256_blendv_epi8(a.1, b.1, k.1));
        let map = |a: V, f: &dyn Fn(__m256i) -> __m256i| V(f(a.0), f(a.1));
        let map2 = |a: V, b: V, f: &dyn Fn(__m256i, __m256i) -> __m256i| V(f(a.0, b.0), f(a.1, b.1));
        let mut x = load(&s.x);
        let mut left = load(&s.left);
        let mut latch = load(&s.latch);
        let mut out = load(&s.out);
        let mut row = load(&s.row);
        let below = _mm256_set1_epi32(LOW as i32 - 1);
        let above = _mm256_set1_epi32(LOW as i32 + 1);
        let ffff = _mm256_set1_epi32(0xffff);
        let zero = V(_mm256_setzero_si256(), _mm256_setzero_si256());
        let (mut lvm, mut ovm, mut needm, mut stalledm, mut paym) =
            (s.latch_valid, s.out_valid, s.need, s.stalled, s.payload);
        let resetm = resets(s);
        let (mut pos, mut at, mut done, mut idle) = (m.pos, m.at, m.done, m.idle);
        let mut pp = *p;
        // With two symbols per block: the even position's row, as bytes.
        let mut scratch = [0u8; 16];
        for j in 0..n {
            scratch[j] = s.even[j] as u8;
        }
        let mut stop = Stop::End;
        while pos < end && pp + 16 <= src.len() {
            let active = !stalledm & full;
            let hdr = active & !paym & lvm;
            if hdr != 0 {
                stop = Stop::Header(hdr);
                break;
            }
            let pay = active & paym;
            let lv = lvm;
            // x < 2^24: x == min(x, 2^24 - 1).
            let lowx = mask(map(x, &|x| _mm256_cmpeq_epi32(_mm256_min_epu32(x, below), x)));
            let rd = pay & lv & lowx;
            let rdv = vec(rd);
            let x0 = x;
            let shifted = map2(x, latch, &|x, l| _mm256_or_si256(_mm256_slli_epi32::<8>(x), l));
            let x1 = blend(x, shifted, rdv);
            // All ones where read: one less left.
            left = map2(left, rdv, &|l, k| _mm256_add_epi32(l, k));
            let lv = lv & !rd;
            let z = mask(map(left, &|l| _mm256_cmpeq_epi32(l, _mm256_setzero_si256())));
            let nz = !z & 0xffff;
            lvm = lv;
            needm = (needm & !pay) | (pay & nz & !lv);
            // x > 2^24: x == max(x, 2^24 + 1).
            let dec = pay & mask(map(x1, &|x| _mm256_cmpeq_epi32(_mm256_max_epu32(x, above), x)));
            let slot = map(x1, &|x| _mm256_and_si256(x, ffff));
            let mut e = load(&s.entry[0]);
            let (mut r, mut base, mut past0) = (zero, zero, zero);
            for k in 0..8 {
                // Starts and slots are below 2^17: signed compares do.
                let ge = map2(load(&s.start[k]), slot, &|st, sl| {
                    _mm256_xor_si256(_mm256_cmpgt_epi32(st, sl), _mm256_set1_epi32(-1))
                });
                if k == 0 {
                    past0 = ge;
                }
                e = blend(e, load(&s.entry[k + 1]), ge);
                r = blend(r, load(&s.split[k + 1]), ge);
                base = blend(base, V(_mm256_set1_epi32(1 << k), _mm256_set1_epi32(1 << k)), ge);
            }
            let st = map(e, &|e| _mm256_and_si256(e, ffff));
            let f = map(e, &|e| _mm256_srli_epi32::<16>(e));
            let offset = map2(slot, st, &|s, st| _mm256_sub_epi32(s, st));
            // offset / f exactly, as in the AVX-512 path; bucket 0: 0.
            let q = map2(offset, r, &|o, r| {
                let h1 = _mm256_and_si256(r, ffff);
                let lo = _mm256_srli_epi32::<16>(_mm256_mullo_epi32(o, _mm256_srli_epi32::<16>(r)));
                _mm256_srli_epi32::<16>(_mm256_add_epi32(_mm256_add_epi32(_mm256_mullo_epi32(o, h1), o), lo))
            });
            let q = map2(q, past0, &|q, k| _mm256_and_si256(q, k));
            let sym = map2(base, q, &|b, q| _mm256_add_epi32(b, q));
            let rem = map2(offset, map2(q, f, &|q, f| _mm256_mullo_epi32(q, f)), &|o, qf| _mm256_sub_epi32(o, qf));
            let next = map2(
                map2(x1, f, &|x, f| _mm256_mullo_epi32(_mm256_srli_epi32::<16>(x), f)),
                rem,
                &|a, r| _mm256_add_epi32(a, r),
            );
            let decv = vec(dec);
            x = blend(x1, next, decv);
            out = blend(out, sym, decv);
            ovm |= dec;
            // Fragments that end: the state as before the step (or 0).
            let fin = pay & !dec & z;
            if fin != 0 {
                x = blend(x, x0, vec(fin));
                x = blend(x, zero, vec(fin & resetm));
                for j in super::bits(fin) {
                    s.phase[j] = 0;
                }
                paym &= !fin;
                needm = (needm & !fin) | (fin & !lvm);
            }
            let waiting = ovm & done;
            let asking = needm & !waiting & full;
            let fetch = super::first8(asking);
            stalledm = waiting | (asking & !fetch);
            let deliver = !stalledm & ovm & full;
            let lo = fetch & 0xff;
            // The high half's numbers go on from the low half's count (none
            // stays at 0x80 and up, which the shuffle zeroes).
            let hi = EXPAND[(fetch >> 8) as usize] + u64::from(lo.count_ones()) * 0x0101_0101_0101_0101;
            // SAFETY: 16 bytes are left at `pp`.
            let bytes = unsafe { _mm_loadu_si128(src.as_ptr().add(pp).cast()) };
            let picked = _mm_shuffle_epi8(bytes, _mm_set_epi64x(hi as i64, EXPAND[lo as usize] as i64));
            let wide = V(_mm256_cvtepu8_epi32(picked), _mm256_cvtepu8_epi32(_mm_srli_si128::<8>(picked)));
            latch = blend(latch, wide, vec(fetch));
            lvm |= fetch;
            pp += fetch.count_ones() as usize;
            row = blend(row, out, vec(deliver));
            done |= deliver;
            ovm &= !deliver;
            let complete = done == full;
            if complete {
                // The bytes of the row in lane order.
                let w = _mm256_permute4x64_epi64::<0b11_01_10_00>(_mm256_packus_epi32(row.0, row.1));
                let b = _mm256_packus_epi16(w, w);
                let bytes = _mm_unpacklo_epi64(_mm256_castsi256_si128(b), _mm256_extracti128_si256::<1>(b));
                if PER == 1 {
                    let mut tmp = [0u8; 16];
                    // SAFETY: 16 bytes.
                    unsafe { _mm_storeu_si128(tmp.as_mut_ptr().cast(), bytes) };
                    records[at..at + n].copy_from_slice(&tmp[..n]);
                } else if pos % 2 == 0 {
                    // SAFETY: 16 bytes of the scratch.
                    unsafe { _mm_storeu_si128(scratch.as_mut_ptr().cast(), bytes) };
                } else {
                    // SAFETY: as above.
                    let e8 = unsafe { _mm_loadu_si128(scratch.as_ptr().cast()) };
                    let mut tmp = [0u8; 32];
                    // SAFETY: 32 bytes.
                    unsafe {
                        _mm_storeu_si128(tmp.as_mut_ptr().cast(), _mm_unpacklo_epi8(e8, bytes));
                        _mm_storeu_si128(tmp.as_mut_ptr().add(16).cast(), _mm_unpackhi_epi8(e8, bytes));
                    }
                    records[at - 1..at - 1 + 2 * n].copy_from_slice(&tmp[..2 * n]);
                }
                pos += 1;
                at += if PER == 1 { stride } else if pos % 2 == 1 { 1 } else { stride - 1 };
                done = 0;
            }
            idle = if fetch != 0 || deliver != 0 || complete { 0 } else { idle + 1 };
            if idle > 3 {
                break;
            }
        }
        for j in 0..n {
            s.even[j] = scratch[j].into();
        }
        store(&mut s.x, x);
        store(&mut s.left, left);
        store(&mut s.latch, latch);
        store(&mut s.out, out);
        store(&mut s.row, row);
        (s.latch_valid, s.out_valid, s.need, s.stalled, s.payload) = (lvm, ovm, needm, stalledm, paym);
        (m.pos, m.at, m.done, m.idle) = (pos, at, done, idle);
        *p = pp;
        stop
    }
}
