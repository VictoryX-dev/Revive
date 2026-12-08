//! BCPack: lossless packing of BC1-BC7 block streams, as the console's
//! DirectStorage hardware unpacks them. Decode only; BC2 is left out (no
//! title data uses it).
//!
//! A packed stream has no header. It is 12 or 16 interleaved rANS *lanes*;
//! each lane is a run of fragments (header byte, length, payload) coded with
//! one of 128 static models, and a fixed schedule decides which lane takes
//! the next input byte. The lanes' symbols form one record per block: two
//! back references (to one of the last 256 blocks, or to a per-format
//! dictionary that stands in for blocks -1 to -255) and the residuals of the
//! endpoints and indices against them. The models, the index rank tables,
//! the BC7 control codes and the dictionaries are constants of the format,
//! kept in `bcpack-tables.bin` beside this file ([`Tables::builtin`]).

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error(pub &'static str);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BCPack: {}", self.0)
    }
}

impl std::error::Error for Error {}

const MODELS: usize = 128;
const BUCKETS: usize = 9;
const HISTORY: usize = 256;
const DICTIONARY: usize = 255;
/// rANS: decode while the state is above this, read while below.
const LOW: u32 = 1 << 24;
/// Input bytes per schedule round.
const ROUND_BYTES: usize = 8;
/// Blocks decoded per L1-resident stack chunk before block reconstruction.
const CHUNK_BLOCKS: usize = 256;

/// The tables VictoryX ships with (see [`Tables::parse`]).
const BUILTIN: &[u8] = include_bytes!("bcpack-tables.bin");

/// What decides this decoder's output: its source and its tables. The
/// storage module's store of decoded results is valid only for the decoder
/// that filled it, and is emptied when either changes.
pub const IDENTITY: [&[u8]; 2] = [include_bytes!("bcpack.rs"), BUILTIN];

/// Bytes of the table file (see [`Tables::parse`]).
pub const TABLES_SIZE: usize = MODELS * BUCKETS * 2
    + 256
    + 64
    + 256
    + 64
    + 64
    + 512 * 2
    + DICTIONARY * (6 + 16 + 8 + 32 + 2 + 16 + 4 + 32 + 25 + 33 + 50 + 66);

/// Endpoints and indices of BC1, BC3, BC4 and BC5: small unsigned values,
/// summed per element modulo the element's width.
#[derive(Clone, Copy, Default)]
struct Plain {
    ep: [u8; 8],
    ix: [u8; 32],
}

#[derive(Clone, Copy, Default)]
struct Bc6Ep {
    /// Endpoint 0 R G B, then endpoints 1-3, left-aligned and biased.
    e: [[u16; 3]; 4],
}

#[derive(Clone, Copy, Default)]
struct Bc6Ix {
    mode: u8,
    ix: [i16; 16],
}

#[derive(Clone, Copy, Default)]
struct Bc7Ep {
    ctrl: u16,
    /// Per subset: R0 R1 G0 G1 B0 B1 A0 A1, left-aligned.
    rows: [[u16; 8]; 3],
}

#[derive(Clone, Copy, Default)]
struct Bc7Ix {
    bits: [u8; 2],
    ix: [[i16; 16]; 2],
}

#[derive(Clone, Copy, Default)]
struct Bc7Ctrl {
    ctrl: u16,
    mode: u8,
    subsets: u8,
    part: u8,
    rot: u8,
    has_pbits: bool,
    prec: [u8; 4],
    order: [u8; 4],
    bits: [u8; 2],
    anchor_mask: u16,
    /// Per-column left-shift multiplier `1 << (16 - prec[c / 2])` (0 if prec == 0).
    ep_mul: [u16; 8],
    /// Per-column reference mask `0xffff << (16 - prec[c / 2])` (0 if prec == 0).
    ep_mask: [u16; 8],
}

/// The format's constant tables.
pub struct Tables {
    /// Per model, `start[m][k + 1] - 1` for `k in 0..8` (unsigned `u16`).
    /// Bucket `b` is the count of `k` with `slot > thresh_u16[m][k]`.
    thresh_u16: [[u16; 8]; MODELS],
    /// Same thresholds XORed with `0x8000` for signed 16-bit AVX2 compares.
    thresh_biased: [[i16; 8]; MODELS],
    /// Indexed by `(model << 4) | bucket`: low 16 bits = `start_adj` (`1` for
    /// bucket 0, `start[m][b]` otherwise); high 16 bits = `freq_adj`
    /// (`freq[m][0] - 1` for bucket 0, `freq[m][b]` otherwise).
    start_freq: Box<[u32; MODELS * 16]>,
    /// Indexed by `(model << 4) | bucket`: `0` for bucket 0 or `freq <= 1`,
    /// else `ceil(2^32 / freq)` (fits in `u32` since `freq >= 2`).
    recip32: Box<[u32; MODELS * 16]>,
    rank1: [u8; 256],
    rank3a: [u8; 64],
    rank3c: [u8; 256],
    rank4: [u8; 64],
    rank5: [u8; 64],
    ctrl7: Box<[Bc7Ctrl; 512]>,
    bc1: Vec<Plain>,
    bc3: Vec<Plain>,
    bc4: Vec<Plain>,
    bc5: Vec<Plain>,
    bc6: Vec<(Bc6Ep, Bc6Ix)>,
    bc7: Vec<(Bc7Ep, Bc7Ix)>,
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn bytes<const N: usize>(&mut self) -> [u8; N] {
        let (head, rest) = self.0.split_at(N);
        self.0 = rest;
        head.try_into().unwrap_or([0; N])
    }
    fn u8(&mut self) -> u8 {
        self.bytes::<1>()[0]
    }
    fn u16(&mut self) -> u16 {
        u16::from_le_bytes(self.bytes())
    }
}

impl Tables {
    /// The tables VictoryX ships with.
    pub fn builtin() -> Result<Tables, Error> {
        Tables::parse(BUILTIN)
    }

    /// Reads the table file: 128 x 9 u16 model frequencies (per bucket, the
    /// frequency of each of its symbols), the rank tables (BC1 256 B, BC3
    /// alpha 64 B and colour 256 B, BC4 64 B, BC5 64 B), 512 u16 BC7 control
    /// words, then 255 dictionary entries per format in format order: BC1
    /// 6 + 16 B, BC3 8 + 32 B, BC4 2 + 16 B, BC5 4 + 32 B, BC6H (u8 mode,
    /// 12 u16, u8 mode, 16 i16), BC7 (u16 control, 24 u16, 2 u8, 32 i16).
    /// Little-endian, no padding. Every model must tile 65536.
    pub fn parse(bytes: &[u8]) -> Result<Tables, Error> {
        Tables::parse_with(bytes, old_bc7_reading())
    }

    /// [`Tables::parse`], with the BC7 dictionary's indices read as before
    /// the fix when `old_bc7` is set (see [`old_bc7_reading`]).
    pub fn parse_with(bytes: &[u8], old_bc7: bool) -> Result<Tables, Error> {
        if bytes.len() != TABLES_SIZE {
            return Err(Error("table file has the wrong size"));
        }
        let mut r = Reader(bytes);
        let mut thresh_u16 = [[0u16; 8]; MODELS];
        let mut thresh_biased = [[0i16; 8]; MODELS];
        let mut start_freq = Box::new([0u32; MODELS * 16]);
        let mut recip32 = Box::new([0u32; MODELS * 16]);
        for m in 0..MODELS {
            let mut freq = [0u32; BUCKETS];
            for f in &mut freq {
                *f = u32::from(r.u16());
            }
            // Model 16 g + shape has g + 2 buckets; bucket b > 0 holds 2^(b-1) symbols.
            let used = m / 16 + 2;
            let mut start = [0u32; BUCKETS + 1];
            let mut at = 0u32;
            for b in 0..used {
                if freq[b] == 0 {
                    return Err(Error("a model has an empty bucket"));
                }
                start[b] = at;
                at += freq[b] << b.saturating_sub(1);
            }
            if at != 1 << 16 {
                return Err(Error("a model does not tile 65536"));
            }
            start[used..].fill(1 << 16);
            for k in 0..8 {
                // start[k + 1] is in 1..=65536, so start[k + 1] - 1 fits in u16.
                let th = (start[k + 1] - 1) as u16;
                thresh_u16[m][k] = th;
                thresh_biased[m][k] = (th ^ 0x8000) as i16;
            }
            let base = m << 4;
            // Bucket 0: symbol 0 owns slots 1 .. freq[0] - 1 (slot 0 is unused).
            start_freq[base] = 1u32 | ((freq[0] - 1) << 16);
            recip32[base] = 0;
            for b in 1..used {
                start_freq[base + b] = start[b] | (freq[b] << 16);
                recip32[base + b] = if freq[b] <= 1 {
                    0
                } else {
                    (1u64 << 32).div_ceil(u64::from(freq[b])) as u32
                };
            }
        }
        let rank1 = r.bytes();
        let rank3a = r.bytes();
        let rank3c = r.bytes();
        let rank4 = r.bytes();
        let rank5 = r.bytes();
        let mut ctrl7 = Box::new([Bc7Ctrl::default(); 512]);
        for c in ctrl7.iter_mut() {
            let ctrl = r.u16();
            if ctrl != 0 {
                let mode = (ctrl & 7) as u8;
                let subsets = ((ctrl & 0xff) >> 6) as u8;
                let part = ((ctrl >> 8) & 63) as u8;
                let rot = ((ctrl >> 3) & 3) as u8;
                let prec = bc7_precision(ctrl);
                let mut order = [0u8, 1, 2, 3];
                if rot != 0 {
                    order.swap(3, usize::from(rot - 1));
                }
                let anchor_mask = match subsets {
                    2 => 1u16 | (1u16 << ANCHOR2[usize::from(part)]),
                    3 => {
                        1u16 | (1u16 << ANCHOR3A[usize::from(part)])
                            | (1u16 << ANCHOR3B[usize::from(part)])
                    }
                    _ => 1u16,
                };
                let mut ep_mul = [0u16; 8];
                let mut ep_mask = [0u16; 8];
                for col in 0..8 {
                    let p = prec[col >> 1];
                    if p > 0 {
                        let sh = 16 - p;
                        ep_mul[col] = 1u16 << sh;
                        ep_mask[col] = 0xffffu16 << sh;
                    }
                }
                *c = Bc7Ctrl {
                    ctrl,
                    mode,
                    subsets,
                    part,
                    rot,
                    has_pbits: pbits(u16::from(mode)),
                    prec,
                    order,
                    bits: BC7_INDEX[usize::from(mode)],
                    anchor_mask,
                    ep_mul,
                    ep_mask,
                };
            }
        }
        let mut plain = |ep: usize, ix: usize| {
            (0..DICTIONARY)
                .map(|_| {
                    let mut p = Plain::default();
                    for v in &mut p.ep[..ep] {
                        *v = r.u8();
                    }
                    for v in &mut p.ix[..ix] {
                        *v = r.u8();
                    }
                    p
                })
                .collect::<Vec<_>>()
        };
        let bc1 = plain(6, 16);
        let bc3 = plain(8, 32);
        let bc4 = plain(2, 16);
        let bc5 = plain(4, 32);
        let bc6 = (0..DICTIONARY)
            .map(|_| {
                // The endpoint entry's mode byte plays no part in decoding.
                r.u8();
                let mut ep = Bc6Ep::default();
                for v in ep.e.as_flattened_mut() {
                    *v = r.u16();
                }
                let mut ix = Bc6Ix {
                    mode: r.u8(),
                    ..Default::default()
                };
                for v in &mut ix.ix {
                    *v = r.u16() as i16;
                }
                (ep, ix)
            })
            .collect();
        let bc7 = (0..DICTIONARY)
            .map(|_| {
                let mut ep = Bc7Ep {
                    ctrl: r.u16(),
                    ..Default::default()
                };
                for v in ep.rows.as_flattened_mut() {
                    *v = r.u16();
                }
                let mut ix = Bc7Ix {
                    bits: [r.u8(), r.u8()],
                    ..Default::default()
                };
                // The 32 index slots follow the widths. The first word holds
                // the widths again in all entries but the first, yet the
                // console's decoder (GDK BCPack.dll, compared byte for byte on
                // the title's streams) takes it as pixel 0's index: read the
                // old way, the stored indices land one pixel early and BC7
                // blocks built from the dictionary come out wrong. The last
                // word spills into set 1, which no entry uses (0 bits).
                if old_bc7 {
                    // The reading before the fix: skip the word, 31 indices.
                    r.u16();
                    for v in &mut ix.ix.as_flattened_mut()[..31] {
                        *v = r.u16() as i16;
                    }
                } else {
                    for v in ix.ix.as_flattened_mut() {
                        *v = r.u16() as i16;
                    }
                }
                (ep, ix)
            })
            .collect();
        Ok(Tables {
            thresh_u16,
            thresh_biased,
            start_freq,
            recip32,
            rank1,
            rank3a,
            rank3c,
            rank4,
            rank5,
            ctrl7,
            bc1,
            bc3,
            bc4,
            bc5,
            bc6,
            bc7,
        })
    }
}

/// `VICTORYX_BCPACK_OLD_BC7=1`: read the BC7 dictionary's indices as before the
/// fix (skip the word after the widths, 31 indices), for an A/B. Off by
/// default: that reading differs from the console's decoder.
pub fn old_bc7_reading() -> bool {
    std::env::var_os("VICTORYX_BCPACK_OLD_BC7").is_some_and(|v| v == "1")
}

/// Unpacks `src` (BC number `bc`, 1 and 3-7) into `dst`, whose length gives
/// the block count. The stream carries no size: bytes after the last one the
/// lanes need are ignored, a stream that runs out is an error.
pub fn decode(bc: u8, src: &[u8], dst: &mut [u8], tables: &Tables) -> Result<(), Error> {
    decode_with_backend(bc, src, dst, tables, LaneBackend::detect())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LaneBackend {
    Scalar,
    #[cfg(target_arch = "x86_64")]
    Avx2Bmi2,
    #[cfg(target_arch = "x86_64")]
    Avx512,
}

impl LaneBackend {
    #[inline]
    fn detect() -> Self {
        #[cfg(target_arch = "x86_64")]
        {
            if std::arch::is_x86_feature_detected!("avx512f")
                && std::arch::is_x86_feature_detected!("avx512bw")
                && std::arch::is_x86_feature_detected!("avx512vl")
                && std::arch::is_x86_feature_detected!("avx512vbmi2")
                && std::arch::is_x86_feature_detected!("bmi2")
            {
                return Self::Avx512;
            }
            if std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("bmi2")
            {
                return Self::Avx2Bmi2;
            }
        }
        Self::Scalar
    }
}

fn decode_with_backend(
    bc: u8,
    src: &[u8],
    dst: &mut [u8],
    tables: &Tables,
    backend: LaneBackend,
) -> Result<(), Error> {
    let block = match bc {
        1 | 4 => 8,
        3 | 5 | 6 | 7 => 16,
        _ => return Err(Error("unsupported BC format")),
    };
    if dst.is_empty() || !dst.len().is_multiple_of(block) {
        return Err(Error("destination is not a whole number of blocks"));
    }
    let blocks = dst.len() / block;
    let (widths, per): (&[u8], usize) = match bc {
        1 => (&[7, 7, 4, 5, 4, 4, 5, 4, 7, 7, 7, 7], 1),
        3 => (&[3, 3, 7, 5, 5, 5, 5, 4, 5, 4, 7, 7], 2),
        4 => (&[7, 7, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5], 1),
        5 => (&[3, 3, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5], 2),
        6 => (&[3, 3, 7, 7, 7, 4, 4, 4, 5, 5, 5, 7, 7, 7, 7, 4], 2),
        _ => (&[3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4], 2),
    };
    let stride = widths.len() * per;
    let mut decoder = LaneDecoder::new(widths, per);
    // 16 extra padding bytes allow unaligned 16-byte SIMD stores on the last record.
    let mut records = [0u8; CHUNK_BLOCKS * 32 + 16];
    let t = tables;

    match bc {
        1 => decode_plain_chunks(
            &mut decoder,
            backend,
            t,
            src,
            dst,
            blocks,
            block,
            stride,
            &mut records,
            &t.bc1,
            &BC1,
            |s| bc1_residual(t, s),
            bc1_pack,
        ),
        3 => decode_plain_chunks(
            &mut decoder,
            backend,
            t,
            src,
            dst,
            blocks,
            block,
            stride,
            &mut records,
            &t.bc3,
            &BC3,
            |s| bc3_residual(t, s),
            bc3_pack,
        ),
        4 => decode_plain_chunks(
            &mut decoder,
            backend,
            t,
            src,
            dst,
            blocks,
            block,
            stride,
            &mut records,
            &t.bc4,
            &BC4,
            |s| bc4_residual(t, s),
            bc4_pack,
        ),
        5 => decode_plain_chunks(
            &mut decoder,
            backend,
            t,
            src,
            dst,
            blocks,
            block,
            stride,
            &mut records,
            &t.bc5,
            &BC5,
            |s| bc5_residual(t, s),
            bc5_pack,
        ),
        6 => {
            let mut history = vec![(Bc6Ep::default(), Bc6Ix::default()); HISTORY];
            let mut base = 0usize;
            while base < blocks {
                let n = (blocks - base).min(CHUNK_BLOCKS);
                decoder.decode_chunk(backend, t, src, n, &mut records)?;
                bc6_chunk(
                    base,
                    records[..n * stride].chunks_exact(stride),
                    dst[base * block..(base + n) * block].chunks_exact_mut(block),
                    &mut history,
                    &t.bc6,
                )?;
                base += n;
            }
            Ok(())
        }
        _ => {
            let mut history = vec![(Bc7Ep::default(), Bc7Ix::default()); HISTORY];
            let mut base = 0usize;
            while base < blocks {
                let n = (blocks - base).min(CHUNK_BLOCKS);
                decoder.decode_chunk(backend, t, src, n, &mut records)?;
                bc7_chunk(
                    base,
                    records[..n * stride].chunks_exact(stride),
                    dst[base * block..(base + n) * block].chunks_exact_mut(block),
                    &mut history,
                    t,
                )?;
                base += n;
            }
            Ok(())
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_plain_chunks(
    decoder: &mut LaneDecoder,
    backend: LaneBackend,
    t: &Tables,
    src: &[u8],
    dst: &mut [u8],
    blocks: usize,
    block: usize,
    stride: usize,
    records: &mut [u8],
    dictionary: &[Plain],
    w: &Widths,
    residual: impl Fn(&[u8]) -> Plain,
    pack: fn(&Plain, &mut [u8]),
) -> Result<(), Error> {
    let mut history = [Plain::default(); HISTORY];
    let mut base = 0usize;
    while base < blocks {
        let n = (blocks - base).min(CHUNK_BLOCKS);
        decoder.decode_chunk(backend, t, src, n, records)?;
        plain_chunk(
            base,
            records[..n * stride].chunks_exact(stride),
            dst[base * block..(base + n) * block].chunks_exact_mut(block),
            &mut history,
            dictionary,
            w,
            &residual,
            pack,
        );
        base += n;
    }
    Ok(())
}

// Lanes (Structure-of-Arrays with runtime AVX-512 / AVX2+BMI2 / scalar paths).

/// Bucket `b` -> base symbol `0` for `b == 0`, `1 << (b - 1)` for `b in 1..9`.
const SYM_BASE: [u8; 16] = [0, 1, 2, 4, 8, 16, 32, 64, 128, 0, 0, 0, 0, 0, 0, 0];

/// For each 8-bit bitmask, `pshufb` indices that expand contiguous input bytes
/// into the mask's set bit positions (`0x80` at clear bit positions).
#[cfg(target_arch = "x86_64")]
const EXPAND_SHUF: [[u8; 8]; 256] = {
    let mut tbl = [[0x80u8; 8]; 256];
    let mut mask = 0usize;
    while mask < 256 {
        let mut idx = 0u8;
        let mut bit = 0usize;
        while bit < 8 {
            if (mask >> bit) & 1 != 0 {
                tbl[mask][bit] = idx;
                idx += 1;
            }
            bit += 1;
        }
        mask += 1;
    }
    tbl
};

#[repr(C, align(64))]
struct LaneDecoder {
    /// Transposed unsigned bucket thresholds (`thresh_u16[k][j] = t.thresh_u16[model_j][k]`).
    thresh_u16: [[u16; 16]; 8],
    /// Transposed biased bucket thresholds (`thresh_biased[k][j] = t.thresh_biased[model_j][k]`).
    thresh_biased: [[i16; 16]; 8],
    /// Transposed per-bucket packed `(start_adj | freq_adj << 16)` for each lane's active model.
    lane_sf: [[u32; 16]; BUCKETS],
    /// Transposed per-bucket `recip32` for each lane's active model.
    lane_rc: [[u32; 16]; BUCKETS],
    x: [u32; 16],
    left: [u32; 16],
    model_base: [u32; 16],
    latch: [u8; 16],
    out: [u8; 16],
    row0: [u8; 16],
    row1: [u8; 16],
    widths: [u8; 16],
    phase: [u8; 16],
    n_lanes: usize,
    per: usize,
    stride: usize,
    full: u32,
    phase3_mask: u32,
    long_mask: u32,
    reset_mask: u32,
    need_mask: u32,
    has_latch_mask: u32,
    has_out_mask: u32,
    stalled_mask: u32,
    done_mask: u32,
    sub_pos: usize,
    idle: u32,
    src_pos: usize,
}

impl LaneDecoder {
    fn new(widths: &[u8], per: usize) -> Self {
        let n_lanes = widths.len();
        let full = (1u32 << n_lanes) - 1;
        let mut w = [0u8; 16];
        w[..n_lanes].copy_from_slice(widths);
        Self {
            thresh_u16: [[0; 16]; 8],
            thresh_biased: [[0; 16]; 8],
            lane_sf: [[0; 16]; BUCKETS],
            lane_rc: [[0; 16]; BUCKETS],
            x: [0; 16],
            left: [0; 16],
            model_base: [0; 16],
            latch: [0; 16],
            out: [0; 16],
            row0: [0; 16],
            row1: [0; 16],
            widths: w,
            phase: [0; 16],
            n_lanes,
            per,
            stride: n_lanes * per,
            full,
            phase3_mask: 0,
            long_mask: 0,
            reset_mask: 0,
            need_mask: full,
            has_latch_mask: 0,
            has_out_mask: 0,
            stalled_mask: 0,
            done_mask: 0,
            sub_pos: 0,
            idle: 0,
            src_pos: 0,
        }
    }

    #[inline]
    fn set_model(&mut self, j: usize, model: u8, t: &Tables) {
        let m = usize::from(model);
        let base = m << 4;
        self.model_base[j] = base as u32;
        let tu = &t.thresh_u16[m];
        let tb = &t.thresh_biased[m];
        for k in 0..8 {
            self.thresh_u16[k][j] = tu[k];
            self.thresh_biased[k][j] = tb[k];
        }
        for b in 0..BUCKETS {
            self.lane_sf[b][j] = t.start_freq[base + b];
            self.lane_rc[b][j] = t.recip32[base + b];
        }
    }

    fn decode_chunk(
        &mut self,
        backend: LaneBackend,
        t: &Tables,
        src: &[u8],
        blocks: usize,
        records: &mut [u8],
    ) -> Result<(), Error> {
        let mut rem_syms = blocks * self.per;
        let mut rec_at = 0usize;
        while rem_syms > 0 {
            if self.phase3_mask == self.full && self.src_pos + ROUND_BYTES <= src.len() {
                match backend {
                    #[cfg(target_arch = "x86_64")]
                    LaneBackend::Avx512 => unsafe {
                        self.fast_loop_avx512(src, records, &mut rec_at, &mut rem_syms)?;
                    },
                    #[cfg(target_arch = "x86_64")]
                    LaneBackend::Avx2Bmi2 => unsafe {
                        self.fast_loop_avx2(src, records, &mut rec_at, &mut rem_syms)?;
                    },
                    LaneBackend::Scalar => {
                        self.fast_loop_scalar(t, src, records, &mut rec_at, &mut rem_syms)?;
                    }
                }
            } else {
                self.step_slow_round(t, src, records, &mut rec_at, &mut rem_syms)?;
            }
        }
        Ok(())
    }

    #[inline]
    fn flush_completed_row(&mut self, records: &mut [u8], rec_at: &mut usize) {
        if self.per == 1 {
            records[*rec_at..*rec_at + self.n_lanes].copy_from_slice(&self.row0[..self.n_lanes]);
            *rec_at += self.stride;
        } else if self.sub_pos == 0 {
            self.sub_pos = 1;
        } else {
            let dst = &mut records[*rec_at..*rec_at + self.stride];
            for j in 0..self.n_lanes {
                dst[2 * j] = self.row0[j];
                dst[2 * j + 1] = self.row1[j];
            }
            *rec_at += self.stride;
            self.sub_pos = 0;
        }
    }

    /// Exact scalar round handling header/length phases (`phase != 3`) and
    /// tail rounds with fewer than `ROUND_BYTES` bytes remaining in `src`.
    fn step_slow_round(
        &mut self,
        t: &Tables,
        src: &[u8],
        records: &mut [u8],
        rec_at: &mut usize,
        rem_syms: &mut usize,
    ) -> Result<(), Error> {
        let mut taken = 0usize;
        let mut moved = false;
        let n_lanes = self.n_lanes;
        for j in 0..n_lanes {
            let bit = 1u32 << j;
            let before = taken;
            if self.stalled_mask & bit == 0 {
                if self.phase[j] != 3 {
                    if self.has_latch_mask & bit != 0 {
                        let b = self.latch[j];
                        self.has_latch_mask &= !bit;
                        self.need_mask |= bit;
                        match self.phase[j] {
                            0 => {
                                let group = self.widths[j] - (b >> 6);
                                let model = group * 16 + (b & 15);
                                self.set_model(j, model, t);
                                if b & 0x10 != 0 {
                                    self.reset_mask |= bit;
                                } else {
                                    self.reset_mask &= !bit;
                                }
                                if b & 0x20 != 0 {
                                    self.long_mask |= bit;
                                } else {
                                    self.long_mask &= !bit;
                                }
                                self.left[j] = 0;
                                self.phase[j] = 1;
                            }
                            1 if self.long_mask & bit != 0 => {
                                self.left[j] = u32::from(b);
                                self.phase[j] = 2;
                            }
                            1 => {
                                self.left[j] = u32::from(b) + 1;
                                self.phase[j] = 3;
                                self.phase3_mask |= bit;
                            }
                            _ => {
                                self.left[j] = (u32::from(b) << 8 | self.left[j]) + 257;
                                self.phase[j] = 3;
                                self.phase3_mask |= bit;
                            }
                        }
                    }
                } else {
                    let mut x = self.x[j];
                    if x < LOW && self.has_latch_mask & bit != 0 {
                        let b = self.latch[j];
                        self.has_latch_mask &= !bit;
                        self.left[j] = self.left[j].wrapping_sub(1);
                        x = (x << 8) | u32::from(b);
                    }
                    if self.left[j] != 0 && self.has_latch_mask & bit == 0 {
                        self.need_mask |= bit;
                    } else {
                        self.need_mask &= !bit;
                    }
                    if x > LOW {
                        let slot = (x & 0xffff) as u16;
                        let (sym, x_next) = decode_symbol_scalar(t, self.model_base[j], slot, x);
                        self.x[j] = x_next;
                        self.out[j] = sym;
                        self.has_out_mask |= bit;
                    } else if self.left[j] != 0 {
                        self.x[j] = x;
                    } else {
                        self.phase[j] = 0;
                        self.phase3_mask &= !bit;
                        if self.has_latch_mask & bit == 0 {
                            self.need_mask |= bit;
                        } else {
                            self.need_mask &= !bit;
                        }
                        if self.reset_mask & bit != 0 {
                            self.x[j] = 0;
                        }
                    }
                }
            }
            let waiting = (self.has_out_mask & bit != 0) && (self.done_mask & bit != 0);
            if self.need_mask & bit != 0
                && !waiting
                && taken < ROUND_BYTES
                && self.src_pos < src.len()
            {
                self.latch[j] = src[self.src_pos];
                self.src_pos += 1;
                self.has_latch_mask |= bit;
                taken += 1;
            }
            let stalled = (self.need_mask & bit != 0 && before >= ROUND_BYTES) || waiting;
            if stalled {
                self.stalled_mask |= bit;
            } else {
                self.stalled_mask &= !bit;
            }
            if !stalled && self.has_out_mask & bit != 0 {
                self.has_out_mask &= !bit;
                let sym = self.out[j];
                if self.sub_pos == 0 {
                    self.row0[j] = sym;
                } else {
                    self.row1[j] = sym;
                }
                self.done_mask |= bit;
                moved = true;
            }
        }
        if self.done_mask == self.full {
            self.flush_completed_row(records, rec_at);
            self.done_mask = 0;
            *rem_syms -= 1;
            moved = true;
        }
        self.idle = if taken > 0 || moved { 0 } else { self.idle + 1 };
        if self.idle > 3 {
            return Err(Error("the stream ends early or is corrupt"));
        }
        Ok(())
    }

    /// Portable branchless-bucket scalar steady-state loop (`phase == 3`, `src` has >= 8 bytes).
    fn fast_loop_scalar(
        &mut self,
        t: &Tables,
        src: &[u8],
        records: &mut [u8],
        rec_at: &mut usize,
        rem_syms: &mut usize,
    ) -> Result<(), Error> {
        let n_lanes = self.n_lanes;
        let full = self.full;
        let src_limit = src.len() - ROUND_BYTES;
        while *rem_syms > 0 && self.phase3_mask == full && self.src_pos <= src_limit {
            let active = (!self.stalled_mask) & full;
            let mut m = active;
            while m != 0 {
                let j = m.trailing_zeros() as usize;
                m &= m - 1;
                let bit = 1u32 << j;
                let mut x = self.x[j];
                if x < LOW && self.has_latch_mask & bit != 0 {
                    self.has_latch_mask &= !bit;
                    self.left[j] = self.left[j].wrapping_sub(1);
                    x = (x << 8) | u32::from(self.latch[j]);
                }
                let has_latch = self.has_latch_mask & bit != 0;
                if x > LOW {
                    let slot = (x & 0xffff) as u16;
                    let (sym, x_next) = decode_symbol_scalar(t, self.model_base[j], slot, x);
                    self.x[j] = x_next;
                    self.out[j] = sym;
                    self.has_out_mask |= bit;
                    if self.left[j] != 0 && !has_latch {
                        self.need_mask |= bit;
                    } else {
                        self.need_mask &= !bit;
                    }
                } else if self.left[j] != 0 {
                    self.x[j] = x;
                    if !has_latch {
                        self.need_mask |= bit;
                    } else {
                        self.need_mask &= !bit;
                    }
                } else {
                    self.phase[j] = 0;
                    self.phase3_mask &= !bit;
                    if !has_latch {
                        self.need_mask |= bit;
                    } else {
                        self.need_mask &= !bit;
                    }
                    if self.reset_mask & bit != 0 {
                        self.x[j] = 0;
                    }
                }
            }

            let waiting = self.has_out_mask & self.done_mask;
            let want = self.need_mask & !waiting;
            let mut taken = 0usize;
            let mut grant = 0u32;
            let mut w = want;
            while w != 0 && taken < ROUND_BYTES {
                let j = w.trailing_zeros() as usize;
                w &= w - 1;
                self.latch[j] = src[self.src_pos + taken];
                grant |= 1u32 << j;
                taken += 1;
            }
            self.src_pos += taken;
            self.has_latch_mask |= grant;
            self.stalled_mask = (want & !grant) | waiting;

            let deliver = (!self.stalled_mask) & self.has_out_mask;
            self.has_out_mask &= !deliver;
            self.done_mask |= deliver;
            let mut moved = deliver != 0;
            let mut d = deliver;
            if self.sub_pos == 0 {
                while d != 0 {
                    let j = d.trailing_zeros() as usize;
                    d &= d - 1;
                    self.row0[j] = self.out[j];
                }
            } else {
                while d != 0 {
                    let j = d.trailing_zeros() as usize;
                    d &= d - 1;
                    self.row1[j] = self.out[j];
                }
            }
            if self.done_mask == full {
                self.flush_completed_row(records, rec_at);
                self.done_mask = 0;
                *rem_syms -= 1;
                moved = true;
            }
            self.idle = if taken > 0 || moved { 0 } else { self.idle + 1 };
            if self.idle > 3 {
                return Err(Error("the stream ends early or is corrupt"));
            }
            let _ = n_lanes;
        }
        Ok(())
    }

    /// AVX2 + BMI2 16-lane SIMD steady-state loop.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,bmi2")]
    unsafe fn fast_loop_avx2(
        &mut self,
        src: &[u8],
        records: &mut [u8],
        rec_at: &mut usize,
        rem_syms: &mut usize,
    ) -> Result<(), Error> {
        use std::arch::x86_64::*;

        #[inline]
        #[target_feature(enable = "avx2")]
        fn mask8_to_epi32(m: u32) -> __m256i {
            let v = _mm256_set1_epi32(m as i32);
            let bits = _mm256_setr_epi32(1, 2, 4, 8, 16, 32, 64, 128);
            _mm256_cmpeq_epi32(_mm256_and_si256(v, bits), bits)
        }

        #[inline]
        #[target_feature(enable = "avx2")]
        fn mask16_to_epi8(m: u32) -> __m128i {
            let shuf = _mm_setr_epi8(0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1);
            let bits = _mm_setr_epi8(1, 2, 4, 8, 16, 32, 64, -128, 1, 2, 4, 8, 16, 32, 64, -128);
            let v = _mm_shuffle_epi8(_mm_cvtsi32_si128(m as i32), shuf);
            _mm_cmpeq_epi8(_mm_and_si128(v, bits), bits)
        }

        #[inline]
        #[target_feature(enable = "avx2")]
        fn movemask_epi32x16(lo: __m256i, hi: __m256i) -> u32 {
            let m_lo = _mm256_movemask_ps(_mm256_castsi256_ps(lo)) as u32;
            let m_hi = _mm256_movemask_ps(_mm256_castsi256_ps(hi)) as u32;
            m_lo | (m_hi << 8)
        }

        #[inline]
        #[target_feature(enable = "avx2")]
        fn mul_hi_u32x8(a: __m256i, b: __m256i) -> __m256i {
            let even = _mm256_srli_epi64::<32>(_mm256_mul_epu32(a, b));
            let a_odd = _mm256_srli_epi64::<32>(a);
            let b_odd = _mm256_srli_epi64::<32>(b);
            let odd = _mm256_mul_epu32(a_odd, b_odd);
            _mm256_blend_epi32::<0xAA>(even, odd)
        }

        unsafe {
            let zero = _mm256_setzero_si256();
            let one = _mm256_set1_epi32(1);
            let mask16 = _mm256_set1_epi32(0xffff);
            let bias32 = _mm256_set1_epi32(0x8000);
            let sign32 = _mm256_set1_epi32(i32::MIN);
            let low_biased = _mm256_set1_epi32((LOW ^ 0x8000_0000) as i32);
            let sym_base_lut = _mm_loadu_si128(SYM_BASE.as_ptr().cast());

            let mut x_lo = _mm256_load_si256(self.x.as_ptr().cast());
            let mut x_hi = _mm256_load_si256(self.x.as_ptr().add(8).cast());
            let mut left_lo = _mm256_load_si256(self.left.as_ptr().cast());
            let mut left_hi = _mm256_load_si256(self.left.as_ptr().add(8).cast());
            let mut latch_v = _mm_load_si128(self.latch.as_ptr().cast());
            let mut out_v = _mm_load_si128(self.out.as_ptr().cast());
            let mut row0_v = _mm_load_si128(self.row0.as_ptr().cast());
            let mut row1_v = _mm_load_si128(self.row1.as_ptr().cast());

            let th0 = _mm256_load_si256(self.thresh_biased[0].as_ptr().cast());
            let th1 = _mm256_load_si256(self.thresh_biased[1].as_ptr().cast());
            let th2 = _mm256_load_si256(self.thresh_biased[2].as_ptr().cast());
            let th3 = _mm256_load_si256(self.thresh_biased[3].as_ptr().cast());
            let th4 = _mm256_load_si256(self.thresh_biased[4].as_ptr().cast());
            let th5 = _mm256_load_si256(self.thresh_biased[5].as_ptr().cast());
            let th6 = _mm256_load_si256(self.thresh_biased[6].as_ptr().cast());
            let th7 = _mm256_load_si256(self.thresh_biased[7].as_ptr().cast());

            let sf_lanes = &self.lane_sf;
            let rc_lanes = &self.lane_rc;
            let src_ptr = src.as_ptr();
            let src_limit = src.len() - ROUND_BYTES;
            let rec_ptr = records.as_mut_ptr();

            let full = self.full;
            let per = self.per;
            let stride = self.stride;
            let reset_mask = self.reset_mask;
            let mut phase3_mask = self.phase3_mask;
            let mut need_mask = self.need_mask;
            let mut has_latch_mask = self.has_latch_mask;
            let mut has_out_mask = self.has_out_mask;
            let mut stalled_mask = self.stalled_mask;
            let mut done_mask = self.done_mask;
            let mut sub_pos = self.sub_pos;
            let mut idle = self.idle;
            let mut src_pos = self.src_pos;
            let mut at = *rec_at;
            let mut rem = *rem_syms;
            let mut err = false;

            while rem > 0 && phase3_mask == full && src_pos <= src_limit {
                let active = (!stalled_mask) & full;

                // 1. Renormalize active lanes with x < LOW and a latched byte.
                let lt_lo = _mm256_cmpeq_epi32(_mm256_srli_epi32(x_lo, 24), zero);
                let lt_hi = _mm256_cmpeq_epi32(_mm256_srli_epi32(x_hi, 24), zero);
                let consume_mask = active & movemask_epi32x16(lt_lo, lt_hi) & has_latch_mask;

                let latch_lo = _mm256_cvtepu8_epi32(latch_v);
                let latch_hi = _mm256_cvtepu8_epi32(_mm_srli_si128::<8>(latch_v));
                let cons_lo = mask8_to_epi32(consume_mask);
                let cons_hi = mask8_to_epi32(consume_mask >> 8);
                let x_cur_lo = _mm256_blendv_epi8(
                    x_lo,
                    _mm256_or_si256(_mm256_slli_epi32(x_lo, 8), latch_lo),
                    cons_lo,
                );
                let x_cur_hi = _mm256_blendv_epi8(
                    x_hi,
                    _mm256_or_si256(_mm256_slli_epi32(x_hi, 8), latch_hi),
                    cons_hi,
                );
                // Adding all-ones (-1) decrements `left` for consumed lanes.
                left_lo = _mm256_add_epi32(left_lo, cons_lo);
                left_hi = _mm256_add_epi32(left_hi, cons_hi);
                has_latch_mask &= !consume_mask;

                // 2. Classify active lanes: decode (x > LOW), carry (left != 0), or fragment end.
                let gt_lo = _mm256_cmpgt_epi32(_mm256_xor_si256(x_cur_lo, sign32), low_biased);
                let gt_hi = _mm256_cmpgt_epi32(_mm256_xor_si256(x_cur_hi, sign32), low_biased);
                let gt_low_mask = movemask_epi32x16(gt_lo, gt_hi);
                let lz_lo = _mm256_cmpeq_epi32(left_lo, zero);
                let lz_hi = _mm256_cmpeq_epi32(left_hi, zero);
                let left_zero_mask = movemask_epi32x16(lz_lo, lz_hi);

                let decode_mask = active & gt_low_mask;
                let end_frag_mask = active & (!gt_low_mask) & left_zero_mask;
                let active_need = ((!left_zero_mask) | end_frag_mask) & (!has_latch_mask);
                need_mask = (need_mask & !active) | (active_need & active);

                // 3. Gather-free 16-lane rANS bucket lookup via 4-level monotonic mask tree.
                let slot_lo = _mm256_and_si256(x_cur_lo, mask16);
                let slot_hi = _mm256_and_si256(x_cur_hi, mask16);
                let slots_biased = _mm256_permute4x64_epi64::<0xD8>(_mm256_packs_epi32(
                    _mm256_sub_epi32(slot_lo, bias32),
                    _mm256_sub_epi32(slot_hi, bias32),
                ));
                let c0 = _mm256_cmpgt_epi16(slots_biased, th0);
                let c1 = _mm256_cmpgt_epi16(slots_biased, th1);
                let c2 = _mm256_cmpgt_epi16(slots_biased, th2);
                let c3 = _mm256_cmpgt_epi16(slots_biased, th3);
                let c4 = _mm256_cmpgt_epi16(slots_biased, th4);
                let c5 = _mm256_cmpgt_epi16(slots_biased, th5);
                let c6 = _mm256_cmpgt_epi16(slots_biased, th6);
                let c7 = _mm256_cmpgt_epi16(slots_biased, th7);

                let b16 = _mm256_sub_epi16(
                    zero,
                    _mm256_add_epi16(
                        _mm256_add_epi16(_mm256_add_epi16(c0, c1), _mm256_add_epi16(c2, c3)),
                        _mm256_add_epi16(_mm256_add_epi16(c4, c5), _mm256_add_epi16(c6, c7)),
                    ),
                );
                let b16_lo128 = _mm256_castsi256_si128(b16);
                let b16_hi128 = _mm256_extracti128_si256::<1>(b16);

                let m0_lo = _mm256_cvtepi16_epi32(_mm256_castsi256_si128(c0));
                let m1_lo = _mm256_cvtepi16_epi32(_mm256_castsi256_si128(c1));
                let m2_lo = _mm256_cvtepi16_epi32(_mm256_castsi256_si128(c2));
                let m3_lo = _mm256_cvtepi16_epi32(_mm256_castsi256_si128(c3));
                let m4_lo = _mm256_cvtepi16_epi32(_mm256_castsi256_si128(c4));
                let m5_lo = _mm256_cvtepi16_epi32(_mm256_castsi256_si128(c5));
                let m6_lo = _mm256_cvtepi16_epi32(_mm256_castsi256_si128(c6));
                let m7_lo = _mm256_cvtepi16_epi32(_mm256_castsi256_si128(c7));

                let sf_lo = {
                    let l01 = _mm256_blendv_epi8(
                        _mm256_load_si256(sf_lanes[0].as_ptr().cast()),
                        _mm256_load_si256(sf_lanes[1].as_ptr().cast()),
                        m0_lo,
                    );
                    let l23 = _mm256_blendv_epi8(
                        _mm256_load_si256(sf_lanes[2].as_ptr().cast()),
                        _mm256_load_si256(sf_lanes[3].as_ptr().cast()),
                        m2_lo,
                    );
                    let l45 = _mm256_blendv_epi8(
                        _mm256_load_si256(sf_lanes[4].as_ptr().cast()),
                        _mm256_load_si256(sf_lanes[5].as_ptr().cast()),
                        m4_lo,
                    );
                    let l67 = _mm256_blendv_epi8(
                        _mm256_load_si256(sf_lanes[6].as_ptr().cast()),
                        _mm256_load_si256(sf_lanes[7].as_ptr().cast()),
                        m6_lo,
                    );
                    let l03 = _mm256_blendv_epi8(l01, l23, m1_lo);
                    let l47 = _mm256_blendv_epi8(l45, l67, m5_lo);
                    _mm256_blendv_epi8(
                        _mm256_blendv_epi8(l03, l47, m3_lo),
                        _mm256_load_si256(sf_lanes[8].as_ptr().cast()),
                        m7_lo,
                    )
                };
                let rc_lo = {
                    let l01 = _mm256_blendv_epi8(
                        _mm256_load_si256(rc_lanes[0].as_ptr().cast()),
                        _mm256_load_si256(rc_lanes[1].as_ptr().cast()),
                        m0_lo,
                    );
                    let l23 = _mm256_blendv_epi8(
                        _mm256_load_si256(rc_lanes[2].as_ptr().cast()),
                        _mm256_load_si256(rc_lanes[3].as_ptr().cast()),
                        m2_lo,
                    );
                    let l45 = _mm256_blendv_epi8(
                        _mm256_load_si256(rc_lanes[4].as_ptr().cast()),
                        _mm256_load_si256(rc_lanes[5].as_ptr().cast()),
                        m4_lo,
                    );
                    let l67 = _mm256_blendv_epi8(
                        _mm256_load_si256(rc_lanes[6].as_ptr().cast()),
                        _mm256_load_si256(rc_lanes[7].as_ptr().cast()),
                        m6_lo,
                    );
                    let l03 = _mm256_blendv_epi8(l01, l23, m1_lo);
                    let l47 = _mm256_blendv_epi8(l45, l67, m5_lo);
                    _mm256_blendv_epi8(
                        _mm256_blendv_epi8(l03, l47, m3_lo),
                        _mm256_load_si256(rc_lanes[8].as_ptr().cast()),
                        m7_lo,
                    )
                };

                let m0_hi = _mm256_cvtepi16_epi32(_mm256_extracti128_si256::<1>(c0));
                let m1_hi = _mm256_cvtepi16_epi32(_mm256_extracti128_si256::<1>(c1));
                let m2_hi = _mm256_cvtepi16_epi32(_mm256_extracti128_si256::<1>(c2));
                let m3_hi = _mm256_cvtepi16_epi32(_mm256_extracti128_si256::<1>(c3));
                let m4_hi = _mm256_cvtepi16_epi32(_mm256_extracti128_si256::<1>(c4));
                let m5_hi = _mm256_cvtepi16_epi32(_mm256_extracti128_si256::<1>(c5));
                let m6_hi = _mm256_cvtepi16_epi32(_mm256_extracti128_si256::<1>(c6));
                let m7_hi = _mm256_cvtepi16_epi32(_mm256_extracti128_si256::<1>(c7));

                let sf_hi = {
                    let l01 = _mm256_blendv_epi8(
                        _mm256_load_si256(sf_lanes[0].as_ptr().add(8).cast()),
                        _mm256_load_si256(sf_lanes[1].as_ptr().add(8).cast()),
                        m0_hi,
                    );
                    let l23 = _mm256_blendv_epi8(
                        _mm256_load_si256(sf_lanes[2].as_ptr().add(8).cast()),
                        _mm256_load_si256(sf_lanes[3].as_ptr().add(8).cast()),
                        m2_hi,
                    );
                    let l45 = _mm256_blendv_epi8(
                        _mm256_load_si256(sf_lanes[4].as_ptr().add(8).cast()),
                        _mm256_load_si256(sf_lanes[5].as_ptr().add(8).cast()),
                        m4_hi,
                    );
                    let l67 = _mm256_blendv_epi8(
                        _mm256_load_si256(sf_lanes[6].as_ptr().add(8).cast()),
                        _mm256_load_si256(sf_lanes[7].as_ptr().add(8).cast()),
                        m6_hi,
                    );
                    let l03 = _mm256_blendv_epi8(l01, l23, m1_hi);
                    let l47 = _mm256_blendv_epi8(l45, l67, m5_hi);
                    _mm256_blendv_epi8(
                        _mm256_blendv_epi8(l03, l47, m3_hi),
                        _mm256_load_si256(sf_lanes[8].as_ptr().add(8).cast()),
                        m7_hi,
                    )
                };
                let rc_hi = {
                    let l01 = _mm256_blendv_epi8(
                        _mm256_load_si256(rc_lanes[0].as_ptr().add(8).cast()),
                        _mm256_load_si256(rc_lanes[1].as_ptr().add(8).cast()),
                        m0_hi,
                    );
                    let l23 = _mm256_blendv_epi8(
                        _mm256_load_si256(rc_lanes[2].as_ptr().add(8).cast()),
                        _mm256_load_si256(rc_lanes[3].as_ptr().add(8).cast()),
                        m2_hi,
                    );
                    let l45 = _mm256_blendv_epi8(
                        _mm256_load_si256(rc_lanes[4].as_ptr().add(8).cast()),
                        _mm256_load_si256(rc_lanes[5].as_ptr().add(8).cast()),
                        m4_hi,
                    );
                    let l67 = _mm256_blendv_epi8(
                        _mm256_load_si256(rc_lanes[6].as_ptr().add(8).cast()),
                        _mm256_load_si256(rc_lanes[7].as_ptr().add(8).cast()),
                        m6_hi,
                    );
                    let l03 = _mm256_blendv_epi8(l01, l23, m1_hi);
                    let l47 = _mm256_blendv_epi8(l45, l67, m5_hi);
                    _mm256_blendv_epi8(
                        _mm256_blendv_epi8(l03, l47, m3_hi),
                        _mm256_load_si256(rc_lanes[8].as_ptr().add(8).cast()),
                        m7_hi,
                    )
                };

                let start_lo = _mm256_and_si256(sf_lo, mask16);
                let start_hi = _mm256_and_si256(sf_hi, mask16);
                let freq_lo = _mm256_srli_epi32(sf_lo, 16);
                let freq_hi = _mm256_srli_epi32(sf_hi, 16);

                let off_lo = _mm256_sub_epi32(slot_lo, start_lo);
                let off_hi = _mm256_sub_epi32(slot_hi, start_hi);
                let q_lo = _mm256_blendv_epi8(
                    mul_hi_u32x8(off_lo, rc_lo),
                    off_lo,
                    _mm256_cmpeq_epi32(freq_lo, one),
                );
                let q_hi = _mm256_blendv_epi8(
                    mul_hi_u32x8(off_hi, rc_hi),
                    off_hi,
                    _mm256_cmpeq_epi32(freq_hi, one),
                );

                let rem_lo = _mm256_sub_epi32(off_lo, _mm256_mullo_epi32(q_lo, freq_lo));
                let rem_hi = _mm256_sub_epi32(off_hi, _mm256_mullo_epi32(q_hi, freq_hi));
                let x_dec_lo = _mm256_add_epi32(
                    _mm256_mullo_epi32(_mm256_srli_epi32(x_cur_lo, 16), freq_lo),
                    rem_lo,
                );
                let x_dec_hi = _mm256_add_epi32(
                    _mm256_mullo_epi32(_mm256_srli_epi32(x_cur_hi, 16), freq_hi),
                    rem_hi,
                );

                let q16 = _mm256_permute4x64_epi64::<0xD8>(_mm256_packus_epi32(q_lo, q_hi));
                let b8 = _mm_packus_epi16(b16_lo128, b16_hi128);
                let q8 = _mm_packus_epi16(
                    _mm256_castsi256_si128(q16),
                    _mm256_extracti128_si256::<1>(q16),
                );
                let sym8 = _mm_add_epi8(_mm_shuffle_epi8(sym_base_lut, b8), q8);

                // 4. Commit x and out (preserving x_old or resetting on rare fragment end).
                let dec_lo = mask8_to_epi32(decode_mask);
                let dec_hi = mask8_to_epi32(decode_mask >> 8);
                let mut x_next_lo = _mm256_blendv_epi8(x_cur_lo, x_dec_lo, dec_lo);
                let mut x_next_hi = _mm256_blendv_epi8(x_cur_hi, x_dec_hi, dec_hi);
                if end_frag_mask != 0 {
                    // On fragment end, any byte read this step does not reach the carried state.
                    let keep_old = end_frag_mask & !reset_mask;
                    if keep_old != 0 {
                        x_next_lo = _mm256_blendv_epi8(x_next_lo, x_lo, mask8_to_epi32(keep_old));
                        x_next_hi =
                            _mm256_blendv_epi8(x_next_hi, x_hi, mask8_to_epi32(keep_old >> 8));
                    }
                    let do_reset = end_frag_mask & reset_mask;
                    if do_reset != 0 {
                        x_next_lo = _mm256_andnot_si256(mask8_to_epi32(do_reset), x_next_lo);
                        x_next_hi = _mm256_andnot_si256(mask8_to_epi32(do_reset >> 8), x_next_hi);
                    }
                    let mut ef = end_frag_mask;
                    while ef != 0 {
                        let j = ef.trailing_zeros() as usize;
                        ef &= ef - 1;
                        self.phase[j] = 0;
                    }
                    phase3_mask &= !end_frag_mask;
                }
                x_lo = x_next_lo;
                x_hi = x_next_hi;
                out_v = _mm_blendv_epi8(out_v, sym8, mask16_to_epi8(decode_mask));
                has_out_mask |= decode_mask;

                // 5. Schedule up to ROUND_BYTES (8) input bytes via BMI2 PDEP + pshufb expand.
                let waiting = has_out_mask & done_mask;
                let want = need_mask & !waiting;
                let grant = _pdep_u32(0xff, want);
                let taken = grant.count_ones() as usize;
                if grant != 0 {
                    let word = std::ptr::read_unaligned(src_ptr.add(src_pos).cast::<i64>());
                    let src_v = _mm_cvtsi64_si128(word);
                    let g_lo = (grant & 0xff) as usize;
                    let g_hi = ((grant >> 8) & 0xff) as usize;
                    let cnt_lo = g_lo.count_ones() as i8;
                    let shuf_lo = i64::from_ne_bytes(EXPAND_SHUF[g_lo]);
                    let shuf_hi = i64::from_ne_bytes(EXPAND_SHUF[g_hi]);
                    let shuf = _mm_set_epi64x(shuf_hi, shuf_lo);
                    let off_hi = _mm_unpackhi_epi64(_mm_setzero_si128(), _mm_set1_epi8(cnt_lo));
                    let expanded = _mm_shuffle_epi8(src_v, _mm_add_epi8(shuf, off_hi));
                    latch_v = _mm_blendv_epi8(latch_v, expanded, mask16_to_epi8(grant));
                    has_latch_mask |= grant;
                    src_pos += taken;
                }
                stalled_mask = (want & !grant) | waiting;

                // 6. Deliver symbols and flush completed block rows.
                let deliver = (!stalled_mask) & has_out_mask;
                has_out_mask &= !deliver;
                done_mask |= deliver;
                if deliver != 0 {
                    let dmask = mask16_to_epi8(deliver);
                    if sub_pos == 0 {
                        row0_v = _mm_blendv_epi8(row0_v, out_v, dmask);
                    } else {
                        row1_v = _mm_blendv_epi8(row1_v, out_v, dmask);
                    }
                }
                let mut moved = deliver != 0;
                if done_mask == full {
                    done_mask = 0;
                    moved = true;
                    rem -= 1;
                    if per == 1 {
                        _mm_storeu_si128(rec_ptr.add(at).cast(), row0_v);
                        at += stride;
                    } else if sub_pos == 0 {
                        sub_pos = 1;
                    } else {
                        let lo = _mm_unpacklo_epi8(row0_v, row1_v);
                        let hi = _mm_unpackhi_epi8(row0_v, row1_v);
                        _mm_storeu_si128(rec_ptr.add(at).cast(), lo);
                        _mm_storeu_si128(rec_ptr.add(at + 16).cast(), hi);
                        at += stride;
                        sub_pos = 0;
                    }
                }
                idle = if taken > 0 || moved { 0 } else { idle + 1 };
                if idle > 3 {
                    err = true;
                    break;
                }
            }

            _mm256_store_si256(self.x.as_mut_ptr().cast(), x_lo);
            _mm256_store_si256(self.x.as_mut_ptr().add(8).cast(), x_hi);
            _mm256_store_si256(self.left.as_mut_ptr().cast(), left_lo);
            _mm256_store_si256(self.left.as_mut_ptr().add(8).cast(), left_hi);
            _mm_store_si128(self.latch.as_mut_ptr().cast(), latch_v);
            _mm_store_si128(self.out.as_mut_ptr().cast(), out_v);
            _mm_store_si128(self.row0.as_mut_ptr().cast(), row0_v);
            _mm_store_si128(self.row1.as_mut_ptr().cast(), row1_v);
            self.phase3_mask = phase3_mask;
            self.need_mask = need_mask;
            self.has_latch_mask = has_latch_mask;
            self.has_out_mask = has_out_mask;
            self.stalled_mask = stalled_mask;
            self.done_mask = done_mask;
            self.sub_pos = sub_pos;
            self.idle = idle;
            self.src_pos = src_pos;
            *rec_at = at;
            *rem_syms = rem;
            if err {
                return Err(Error("the stream ends early or is corrupt"));
            }
        }
        Ok(())
    }

    /// AVX-512 (F + BW + VL + VBMI2) + BMI2 16-lane SIMD steady-state loop.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512vbmi2,bmi2")]
    unsafe fn fast_loop_avx512(
        &mut self,
        src: &[u8],
        records: &mut [u8],
        rec_at: &mut usize,
        rem_syms: &mut usize,
    ) -> Result<(), Error> {
        use std::arch::x86_64::*;

        unsafe {
            let zero512 = _mm512_setzero_si512();
            let one512 = _mm512_set1_epi32(1);
            let low512 = _mm512_set1_epi32(LOW as i32);
            let mask16_512 = _mm512_set1_epi32(0xffff);

            let sb0 = _mm_setzero_si128();
            let sb1 = _mm_set1_epi8(1);
            let sb2 = _mm_set1_epi8(2);
            let sb3 = _mm_set1_epi8(4);
            let sb4 = _mm_set1_epi8(8);
            let sb5 = _mm_set1_epi8(16);
            let sb6 = _mm_set1_epi8(32);
            let sb7 = _mm_set1_epi8(64);
            let sb8 = _mm_set1_epi8(-128);

            let mut x_v = _mm512_loadu_si512(self.x.as_ptr().cast());
            let mut left_v = _mm512_loadu_si512(self.left.as_ptr().cast());
            let mut latch_v = _mm_load_si128(self.latch.as_ptr().cast());
            let mut out_v = _mm_load_si128(self.out.as_ptr().cast());
            let mut row0_v = _mm_load_si128(self.row0.as_ptr().cast());
            let mut row1_v = _mm_load_si128(self.row1.as_ptr().cast());

            let th0 = _mm256_load_si256(self.thresh_u16[0].as_ptr().cast());
            let th1 = _mm256_load_si256(self.thresh_u16[1].as_ptr().cast());
            let th2 = _mm256_load_si256(self.thresh_u16[2].as_ptr().cast());
            let th3 = _mm256_load_si256(self.thresh_u16[3].as_ptr().cast());
            let th4 = _mm256_load_si256(self.thresh_u16[4].as_ptr().cast());
            let th5 = _mm256_load_si256(self.thresh_u16[5].as_ptr().cast());
            let th6 = _mm256_load_si256(self.thresh_u16[6].as_ptr().cast());
            let th7 = _mm256_load_si256(self.thresh_u16[7].as_ptr().cast());

            let sf0 = _mm512_loadu_si512(self.lane_sf[0].as_ptr().cast());
            let sf1 = _mm512_loadu_si512(self.lane_sf[1].as_ptr().cast());
            let sf2 = _mm512_loadu_si512(self.lane_sf[2].as_ptr().cast());
            let sf3 = _mm512_loadu_si512(self.lane_sf[3].as_ptr().cast());
            let sf4 = _mm512_loadu_si512(self.lane_sf[4].as_ptr().cast());
            let sf5 = _mm512_loadu_si512(self.lane_sf[5].as_ptr().cast());
            let sf6 = _mm512_loadu_si512(self.lane_sf[6].as_ptr().cast());
            let sf7 = _mm512_loadu_si512(self.lane_sf[7].as_ptr().cast());
            let sf8 = _mm512_loadu_si512(self.lane_sf[8].as_ptr().cast());

            let rc0 = _mm512_loadu_si512(self.lane_rc[0].as_ptr().cast());
            let rc1 = _mm512_loadu_si512(self.lane_rc[1].as_ptr().cast());
            let rc2 = _mm512_loadu_si512(self.lane_rc[2].as_ptr().cast());
            let rc3 = _mm512_loadu_si512(self.lane_rc[3].as_ptr().cast());
            let rc4 = _mm512_loadu_si512(self.lane_rc[4].as_ptr().cast());
            let rc5 = _mm512_loadu_si512(self.lane_rc[5].as_ptr().cast());
            let rc6 = _mm512_loadu_si512(self.lane_rc[6].as_ptr().cast());
            let rc7 = _mm512_loadu_si512(self.lane_rc[7].as_ptr().cast());
            let rc8 = _mm512_loadu_si512(self.lane_rc[8].as_ptr().cast());

            let src_ptr = src.as_ptr();
            let src_limit = src.len() - ROUND_BYTES;
            let rec_ptr = records.as_mut_ptr();

            let full = self.full;
            let per = self.per;
            let stride = self.stride;
            let reset_mask = self.reset_mask;
            let mut phase3_mask = self.phase3_mask;
            let mut need_mask = self.need_mask;
            let mut has_latch_mask = self.has_latch_mask;
            let mut has_out_mask = self.has_out_mask;
            let mut stalled_mask = self.stalled_mask;
            let mut done_mask = self.done_mask;
            let mut sub_pos = self.sub_pos;
            let mut idle = self.idle;
            let mut src_pos = self.src_pos;
            let mut at = *rec_at;
            let mut rem = *rem_syms;
            let mut err = false;

            while rem > 0 && phase3_mask == full && src_pos <= src_limit {
                let active = (!stalled_mask) & full;

                // 1. Renormalize active lanes with x < LOW and a latched byte.
                let lt_low = u32::from(_mm512_cmplt_epu32_mask(x_v, low512));
                let consume = active & lt_low & has_latch_mask;
                let x_cur = _mm512_mask_or_epi32(
                    x_v,
                    consume as __mmask16,
                    _mm512_slli_epi32(x_v, 8),
                    _mm512_cvtepu8_epi32(latch_v),
                );
                left_v = _mm512_mask_sub_epi32(left_v, consume as __mmask16, left_v, one512);
                has_latch_mask &= !consume;

                // 2. Classify active lanes.
                let gt_low = u32::from(_mm512_cmpgt_epu32_mask(x_cur, low512));
                let left_zero = u32::from(_mm512_cmpeq_epi32_mask(left_v, zero512));
                let decode_mask = active & gt_low;
                let end_frag_mask = active & (!gt_low) & left_zero;
                let active_need = ((!left_zero) | end_frag_mask) & (!has_latch_mask);
                need_mask = (need_mask & !active) | (active_need & active);

                // 3. Gather-free 16-lane rANS bucket lookup via 4-level monotonic mask tree.
                let slots16 = _mm512_cvtepi32_epi16(x_cur);
                let k0 = _mm256_cmpgt_epu16_mask(slots16, th0);
                let k1 = _mm256_cmpgt_epu16_mask(slots16, th1);
                let k2 = _mm256_cmpgt_epu16_mask(slots16, th2);
                let k3 = _mm256_cmpgt_epu16_mask(slots16, th3);
                let k4 = _mm256_cmpgt_epu16_mask(slots16, th4);
                let k5 = _mm256_cmpgt_epu16_mask(slots16, th5);
                let k6 = _mm256_cmpgt_epu16_mask(slots16, th6);
                let k7 = _mm256_cmpgt_epu16_mask(slots16, th7);

                let sf01 = _mm512_mask_mov_epi32(sf0, k0, sf1);
                let sf23 = _mm512_mask_mov_epi32(sf2, k2, sf3);
                let sf45 = _mm512_mask_mov_epi32(sf4, k4, sf5);
                let sf67 = _mm512_mask_mov_epi32(sf6, k6, sf7);
                let sf03 = _mm512_mask_mov_epi32(sf01, k1, sf23);
                let sf47 = _mm512_mask_mov_epi32(sf45, k5, sf67);
                let sf = _mm512_mask_mov_epi32(_mm512_mask_mov_epi32(sf03, k3, sf47), k7, sf8);

                let rc01 = _mm512_mask_mov_epi32(rc0, k0, rc1);
                let rc23 = _mm512_mask_mov_epi32(rc2, k2, rc3);
                let rc45 = _mm512_mask_mov_epi32(rc4, k4, rc5);
                let rc67 = _mm512_mask_mov_epi32(rc6, k6, rc7);
                let rc03 = _mm512_mask_mov_epi32(rc01, k1, rc23);
                let rc47 = _mm512_mask_mov_epi32(rc45, k5, rc67);
                let rc = _mm512_mask_mov_epi32(_mm512_mask_mov_epi32(rc03, k3, rc47), k7, rc8);

                let slot32 = _mm512_and_si512(x_cur, mask16_512);
                let start32 = _mm512_and_si512(sf, mask16_512);
                let freq32 = _mm512_srli_epi32(sf, 16);
                let off32 = _mm512_sub_epi32(slot32, start32);

                let q_even = _mm512_srli_epi64::<32>(_mm512_mul_epu32(off32, rc));
                let q_odd =
                    _mm512_mul_epu32(_mm512_srli_epi64::<32>(off32), _mm512_srli_epi64::<32>(rc));
                let mut q32 = _mm512_mask_mov_epi32(q_even, 0xAAAA, q_odd);
                let f_eq_1 = _mm512_cmpeq_epi32_mask(freq32, one512);
                q32 = _mm512_mask_mov_epi32(q32, f_eq_1, off32);

                let rem32 = _mm512_sub_epi32(off32, _mm512_mullo_epi32(q32, freq32));
                let x_dec = _mm512_add_epi32(
                    _mm512_mullo_epi32(_mm512_srli_epi32(x_cur, 16), freq32),
                    rem32,
                );

                let sb01 = _mm_mask_mov_epi8(sb0, k0, sb1);
                let sb23 = _mm_mask_mov_epi8(sb2, k2, sb3);
                let sb45 = _mm_mask_mov_epi8(sb4, k4, sb5);
                let sb67 = _mm_mask_mov_epi8(sb6, k6, sb7);
                let sb03 = _mm_mask_mov_epi8(sb01, k1, sb23);
                let sb47 = _mm_mask_mov_epi8(sb45, k5, sb67);
                let sym_base = _mm_mask_mov_epi8(_mm_mask_mov_epi8(sb03, k3, sb47), k7, sb8);
                let q8 = _mm512_cvtepi32_epi8(q32);
                let sym8 = _mm_add_epi8(sym_base, q8);

                // 4. Commit x and out.
                let mut x_next = _mm512_mask_mov_epi32(x_cur, decode_mask as __mmask16, x_dec);
                if end_frag_mask != 0 {
                    let keep_old = end_frag_mask & !reset_mask;
                    if keep_old != 0 {
                        x_next = _mm512_mask_mov_epi32(x_next, keep_old as __mmask16, x_v);
                    }
                    let do_reset = end_frag_mask & reset_mask;
                    if do_reset != 0 {
                        x_next = _mm512_mask_mov_epi32(x_next, do_reset as __mmask16, zero512);
                    }
                    let mut ef = end_frag_mask;
                    while ef != 0 {
                        let j = ef.trailing_zeros() as usize;
                        ef &= ef - 1;
                        self.phase[j] = 0;
                    }
                    phase3_mask &= !end_frag_mask;
                }
                x_v = x_next;
                out_v = _mm_mask_mov_epi8(out_v, decode_mask as __mmask16, sym8);
                has_out_mask |= decode_mask;

                // 5. Schedule up to 8 input bytes via BMI2 PDEP + AVX-512VBMI2 vpexpandb.
                let waiting = has_out_mask & done_mask;
                let want = need_mask & !waiting;
                let grant = _pdep_u32(0xff, want);
                let taken = grant.count_ones() as usize;
                if grant != 0 {
                    let word = std::ptr::read_unaligned(src_ptr.add(src_pos).cast::<i64>());
                    latch_v =
                        _mm_mask_expand_epi8(latch_v, grant as __mmask16, _mm_cvtsi64_si128(word));
                    has_latch_mask |= grant;
                    src_pos += taken;
                }
                stalled_mask = (want & !grant) | waiting;

                // 6. Deliver symbols and flush completed block rows.
                let deliver = (!stalled_mask) & has_out_mask;
                has_out_mask &= !deliver;
                done_mask |= deliver;
                if deliver != 0 {
                    if sub_pos == 0 {
                        row0_v = _mm_mask_mov_epi8(row0_v, deliver as __mmask16, out_v);
                    } else {
                        row1_v = _mm_mask_mov_epi8(row1_v, deliver as __mmask16, out_v);
                    }
                }
                let mut moved = deliver != 0;
                if done_mask == full {
                    done_mask = 0;
                    moved = true;
                    rem -= 1;
                    if per == 1 {
                        _mm_storeu_si128(rec_ptr.add(at).cast(), row0_v);
                        at += stride;
                    } else if sub_pos == 0 {
                        sub_pos = 1;
                    } else {
                        let lo = _mm_unpacklo_epi8(row0_v, row1_v);
                        let hi = _mm_unpackhi_epi8(row0_v, row1_v);
                        _mm_storeu_si128(rec_ptr.add(at).cast(), lo);
                        _mm_storeu_si128(rec_ptr.add(at + 16).cast(), hi);
                        at += stride;
                        sub_pos = 0;
                    }
                }
                idle = if taken > 0 || moved { 0 } else { idle + 1 };
                if idle > 3 {
                    err = true;
                    break;
                }
            }

            _mm512_storeu_si512(self.x.as_mut_ptr().cast(), x_v);
            _mm512_storeu_si512(self.left.as_mut_ptr().cast(), left_v);
            _mm_store_si128(self.latch.as_mut_ptr().cast(), latch_v);
            _mm_store_si128(self.out.as_mut_ptr().cast(), out_v);
            _mm_store_si128(self.row0.as_mut_ptr().cast(), row0_v);
            _mm_store_si128(self.row1.as_mut_ptr().cast(), row1_v);
            self.phase3_mask = phase3_mask;
            self.need_mask = need_mask;
            self.has_latch_mask = has_latch_mask;
            self.has_out_mask = has_out_mask;
            self.stalled_mask = stalled_mask;
            self.done_mask = done_mask;
            self.sub_pos = sub_pos;
            self.idle = idle;
            self.src_pos = src_pos;
            *rec_at = at;
            *rem_syms = rem;
            if err {
                return Err(Error("the stream ends early or is corrupt"));
            }
        }
        Ok(())
    }
}

/// Branchless single-lane rANS symbol decode using the packed tables.
#[inline(always)]
fn decode_symbol_scalar(t: &Tables, model_base: u32, slot: u16, x: u32) -> (u8, u32) {
    let m = (model_base >> 4) as usize;
    let th = &t.thresh_u16[m];
    let b = usize::from(slot > th[0])
        + usize::from(slot > th[1])
        + usize::from(slot > th[2])
        + usize::from(slot > th[3])
        + usize::from(slot > th[4])
        + usize::from(slot > th[5])
        + usize::from(slot > th[6])
        + usize::from(slot > th[7]);
    let idx = (model_base as usize) | b;
    let sf = t.start_freq[idx];
    let start = sf & 0xffff;
    let freq = sf >> 16;
    let offset = u32::from(slot).wrapping_sub(start);
    let q = if freq == 1 {
        offset
    } else {
        ((u64::from(offset) * u64::from(t.recip32[idx])) >> 32) as u32
    };
    let sym = SYM_BASE[b].wrapping_add(q as u8);
    let rem = offset.wrapping_sub(q.wrapping_mul(freq));
    let x_next = (x >> 16).wrapping_mul(freq).wrapping_add(rem);
    (sym, x_next)
}

// Blocks.

/// Spreads 4 bits onto even bit positions (0, 2, 4, 6).
const SPREAD4: [u8; 16] = [
    0x00, 0x01, 0x04, 0x05, 0x10, 0x11, 0x14, 0x15, 0x40, 0x41, 0x44, 0x45, 0x50, 0x51, 0x54, 0x55,
];

/// Spreads 8 bits onto even bit positions of a `u16` (0, 2, ..., 14).
const SPREAD8: [u16; 256] = {
    let mut t = [0u16; 256];
    let mut v = 0usize;
    while v < 256 {
        t[v] = (SPREAD4[v & 15] as u16) | ((SPREAD4[v >> 4] as u16) << 8);
        v += 1;
    }
    t
};

/// Precomputed `nibbles(b, false)` (even bit half first) and `nibbles(b, true)` (odd first).
const NIBBLES_EVEN: [[i16; 2]; 256] = {
    let mut t = [[0i16; 2]; 256];
    let mut b = 0usize;
    while b < 256 {
        let mut even = 0u8;
        let mut odd = 0u8;
        let mut k = 0usize;
        while k < 4 {
            even |= (((b >> (2 * k)) & 1) as u8) << k;
            odd |= (((b >> (2 * k + 1)) & 1) as u8) << k;
            k += 1;
        }
        let ze = ((even >> 1) as i16) ^ -((even & 1) as i16);
        let zo = ((odd >> 1) as i16) ^ -((odd & 1) as i16);
        t[b] = [ze, zo];
        b += 1;
    }
    t
};

const NIBBLES_ODD: [[i16; 2]; 256] = {
    let mut t = [[0i16; 2]; 256];
    let mut b = 0usize;
    while b < 256 {
        let [ze, zo] = NIBBLES_EVEN[b];
        t[b] = [zo, ze];
        b += 1;
    }
    t
};

/// The record's endpoint and index references.
#[inline(always)]
fn references(s: &[u8], paired: bool) -> (usize, usize) {
    let (d, ix) = if paired {
        (interleave(s[0], s[1]), interleave(s[2], s[3]))
    } else {
        (s[0], s[1])
    };
    let delta = (d >> 1) ^ (d & 1).wrapping_neg();
    (usize::from(ix.wrapping_add(delta)), usize::from(ix))
}

/// Two 4-bit symbols, the first on the even bits.
#[inline(always)]
fn interleave(a: u8, b: u8) -> u8 {
    SPREAD4[usize::from(a & 15)] | (SPREAD4[usize::from(b & 15)] << 1)
}

/// Block `i`'s reference `r`: 0 none, else `r` blocks back, before the first
/// block into the dictionary.
#[inline(always)]
fn pick<'a, T>(i: usize, r: usize, history: &'a [T], dictionary: &'a [T], zero: &'a T) -> &'a T {
    if r == 0 {
        zero
    } else if r <= i {
        &history[(i - r) & (HISTORY - 1)]
    } else {
        &dictionary[r - i - 1]
    }
}

/// Zigzag residual (0, -1, 1, -2, ...) modulo 2^bits.
#[inline(always)]
fn zz(v: u8, bits: u32) -> u8 {
    let mask = ((1u32 << bits) - 1) as u8;
    ((v >> 1) ^ (v & 1).wrapping_neg()) & mask
}

/// Element masks of the plain formats' endpoints and indices.
struct Widths {
    ep_mask: [u8; 8],
    ix_mask: [u8; 32],
    paired: bool,
}

const fn widths(ep: [u8; 8], ix3: usize, ix2: usize, paired: bool) -> Widths {
    let mut ep_mask = [0u8; 8];
    let mut k = 0;
    while k < 8 {
        ep_mask[k] = ((1u16 << ep[k]) - 1) as u8;
        k += 1;
    }
    let mut ix_mask = [0u8; 32];
    k = 0;
    while k < ix3 + ix2 {
        ix_mask[k] = if k < ix3 { 7 } else { 3 };
        k += 1;
    }
    Widths {
        ep_mask,
        ix_mask,
        paired,
    }
}

const BC1: Widths = widths([5, 6, 5, 5, 6, 5, 0, 0], 0, 16, false);
const BC3: Widths = widths([5, 6, 5, 5, 6, 5, 8, 8], 16, 16, true);
const BC4: Widths = widths([8, 8, 0, 0, 0, 0, 0, 0], 16, 0, false);
const BC5: Widths = widths([8, 8, 8, 8, 0, 0, 0, 0], 32, 0, true);

#[allow(clippy::too_many_arguments)]
fn plain_chunk<'a>(
    base: usize,
    records: impl Iterator<Item = &'a [u8]>,
    out: impl Iterator<Item = &'a mut [u8]>,
    history: &mut [Plain; HISTORY],
    dictionary: &[Plain],
    w: &Widths,
    residual: &impl Fn(&[u8]) -> Plain,
    pack: fn(&Plain, &mut [u8]),
) {
    let zero = Plain::default();
    let ep_mask = w.ep_mask;
    let ix_mask = w.ix_mask;
    let paired = w.paired;
    for (k, (s, block)) in records.zip(out).enumerate() {
        let i = base + k;
        let (ep_ref, ix_ref) = references(s, paired);
        let ep_ref = &pick(i, ep_ref, history, dictionary, &zero).ep;
        let ix_ref = &pick(i, ix_ref, history, dictionary, &zero).ix;
        let mut v = residual(s);
        for c in 0..8 {
            v.ep[c] = v.ep[c].wrapping_add(ep_ref[c]) & ep_mask[c];
        }
        for c in 0..32 {
            v.ix[c] = v.ix[c].wrapping_add(ix_ref[c]) & ix_mask[c];
        }
        history[i & (HISTORY - 1)] = v;
        pack(&v, block);
    }
}

/// 2-bit index residuals: one symbol per 2x2 quad.
#[inline(always)]
fn quads(rank: &[u8; 256], s: &[u8], ix: &mut [u8]) {
    let v0 = rank[usize::from(s[0])];
    ix[0] = v0 & 3;
    ix[1] = (v0 >> 2) & 3;
    ix[4] = (v0 >> 4) & 3;
    ix[5] = (v0 >> 6) & 3;
    let v1 = rank[usize::from(s[1])];
    ix[2] = v1 & 3;
    ix[3] = (v1 >> 2) & 3;
    ix[6] = (v1 >> 4) & 3;
    ix[7] = (v1 >> 6) & 3;
    let v2 = rank[usize::from(s[2])];
    ix[8] = v2 & 3;
    ix[9] = (v2 >> 2) & 3;
    ix[12] = (v2 >> 4) & 3;
    ix[13] = (v2 >> 6) & 3;
    let v3 = rank[usize::from(s[3])];
    ix[10] = v3 & 3;
    ix[11] = (v3 >> 2) & 3;
    ix[14] = (v3 >> 4) & 3;
    ix[15] = (v3 >> 6) & 3;
}

/// 3-bit index residuals: one symbol per two pixels in raster order.
#[inline(always)]
fn pairs(rank: &[u8; 64], s: &[u8], ix: &mut [u8]) {
    for (k, &sym) in s.iter().enumerate() {
        let v = rank[usize::from(sym & 63)];
        ix[2 * k] = v & 7;
        ix[2 * k + 1] = (v >> 4) & 7;
    }
}

#[inline(always)]
fn bc1_residual(t: &Tables, s: &[u8]) -> Plain {
    let mut v = Plain::default();
    v.ep[0] = zz(s[2], 5);
    v.ep[1] = zz(s[3], 6);
    v.ep[2] = zz(s[4], 5);
    v.ep[3] = zz(s[5], 5);
    v.ep[4] = zz(s[6], 6);
    v.ep[5] = zz(s[7], 5);
    quads(&t.rank1, &s[8..12], &mut v.ix);
    v
}

#[inline(always)]
fn bc3_residual(t: &Tables, s: &[u8]) -> Plain {
    // Colour lanes carry each channel's two endpoints together.
    let mut v = Plain {
        ep: [
            zz(s[14], 5),
            zz(s[16], 6),
            zz(s[18], 5),
            zz(s[15], 5),
            zz(s[17], 6),
            zz(s[19], 5),
            zz(s[4], 8),
            zz(s[5], 8),
        ],
        ..Default::default()
    };
    pairs(&t.rank3a, &s[6..14], &mut v.ix[..16]);
    quads(&t.rank3c, &s[20..24], &mut v.ix[16..]);
    v
}

#[inline(always)]
fn bc4_residual(t: &Tables, s: &[u8]) -> Plain {
    let mut v = Plain::default();
    v.ep[0] = zz(s[2], 8);
    v.ep[1] = zz(s[3], 8);
    pairs(&t.rank4, &s[4..12], &mut v.ix[..16]);
    v
}

#[inline(always)]
fn bc5_residual(t: &Tables, s: &[u8]) -> Plain {
    let mut v = Plain::default();
    v.ep[0] = zz(s[4], 8);
    v.ep[1] = zz(s[5], 8);
    v.ep[2] = zz(s[6], 8);
    v.ep[3] = zz(s[7], 8);
    pairs(&t.rank5, &s[8..24], &mut v.ix);
    v
}

/// Indices along the endpoint line -> BC1 and BC4 codes.
const BC1_CODE: [u32; 4] = [0, 2, 3, 1];
const BC4_CODE: [u64; 8] = [0, 2, 3, 4, 5, 6, 7, 1];

#[inline(always)]
fn bc1_color(ep: &[u8], ix: &[u8], out: &mut [u8]) {
    let c0 = u16::from(ep[0]) << 11 | u16::from(ep[1]) << 5 | u16::from(ep[2]);
    let c1 = u16::from(ep[3]) << 11 | u16::from(ep[4]) << 5 | u16::from(ep[5]);
    let mut bits = 0u32;
    for p in 0..16 {
        bits |= BC1_CODE[usize::from(ix[p] & 3)] << (2 * p);
    }
    let word = u64::from(c0) | (u64::from(c1) << 16) | (u64::from(bits) << 32);
    out[..8].copy_from_slice(&word.to_le_bytes());
}

/// BC4 half: endpoints are kept 128 below their stored value.
#[inline(always)]
fn bc4_alpha(e0: u8, e1: u8, ix: &[u8], out: &mut [u8]) {
    let mut bits = 0u64;
    for p in 0..16 {
        bits |= BC4_CODE[usize::from(ix[p] & 7)] << (16 + 3 * p);
    }
    let v = u64::from(e0 ^ 0x80) | (u64::from(e1 ^ 0x80) << 8) | bits;
    out[..8].copy_from_slice(&v.to_le_bytes());
}

fn bc1_pack(v: &Plain, out: &mut [u8]) {
    bc1_color(&v.ep, &v.ix, out);
}

fn bc3_pack(v: &Plain, out: &mut [u8]) {
    bc4_alpha(v.ep[6], v.ep[7], &v.ix[..16], &mut out[..8]);
    bc1_color(&v.ep, &v.ix[16..], &mut out[8..]);
}

fn bc4_pack(v: &Plain, out: &mut [u8]) {
    bc4_alpha(v.ep[0], v.ep[1], &v.ix, out);
}

fn bc5_pack(v: &Plain, out: &mut [u8]) {
    bc4_alpha(v.ep[0], v.ep[1], &v.ix[..16], &mut out[..8]);
    bc4_alpha(v.ep[2], v.ep[3], &v.ix[16..], &mut out[8..]);
}

/// Add 16 index residuals to 16 reference indices at hoisted bit widths.
#[inline(always)]
fn add_indices_16(cur: &[i16; 16], bits: u8, refv: &[i16; 16], ref_bits: u8, out: &mut [i16; 16]) {
    debug_assert!(bits > 0 && bits <= 16);
    let cur_sh = u32::from(16 - bits);
    if ref_bits == 0 || ref_bits > 16 {
        for p in 0..16 {
            out[p] = ((cur[p] as u16) << cur_sh) as i16 >> cur_sh;
        }
    } else {
        let ref_sh = u32::from(16 - ref_bits);
        for p in 0..16 {
            let sum = ((cur[p] as u16) << cur_sh).wrapping_add((refv[p] as u16) << ref_sh) as i16;
            out[p] = sum >> cur_sh;
        }
    }
}

/// Little-endian bit writer for one 128-bit block.
#[derive(Default)]
struct Bits {
    v: u128,
    at: u32,
}

impl Bits {
    #[inline(always)]
    fn put_raw(&mut self, value: u64, n: u32) {
        self.v |= u128::from(value) << self.at;
        self.at += n;
    }
}

// BC7.

/// Public BC7 anchor indices: second subset of two; second and third of three.
const ANCHOR2: [u8; 64] = [
    15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 2, 8, 2, 2, 8, 8, 15, 2, 8,
    2, 2, 8, 8, 2, 2, 15, 15, 6, 8, 2, 8, 15, 15, 2, 8, 2, 2, 2, 15, 15, 6, 6, 2, 6, 8, 15, 15, 2,
    2, 15, 15, 15, 15, 15, 2, 2, 15,
];
const ANCHOR3A: [u8; 64] = [
    3, 3, 15, 15, 8, 3, 15, 15, 8, 8, 6, 6, 6, 5, 3, 3, 3, 3, 8, 15, 3, 3, 6, 10, 5, 8, 8, 6, 8, 5,
    15, 15, 8, 15, 3, 5, 6, 10, 8, 15, 15, 3, 15, 5, 15, 15, 15, 15, 3, 15, 5, 5, 5, 8, 5, 10, 5,
    10, 8, 13, 15, 12, 3, 3,
];
const ANCHOR3B: [u8; 64] = [
    15, 8, 8, 3, 15, 15, 3, 8, 15, 15, 15, 15, 15, 15, 15, 8, 15, 8, 15, 3, 15, 8, 15, 8, 3, 15, 6,
    10, 15, 15, 10, 8, 15, 3, 15, 10, 10, 8, 9, 10, 6, 15, 8, 15, 3, 6, 6, 8, 15, 3, 15, 15, 15,
    15, 15, 15, 15, 15, 15, 15, 3, 15, 15, 8,
];

/// Endpoint bits of R G B A per mode (public), before p-bits and rotation.
const BC7_BITS: [[u8; 4]; 8] = [
    [4, 4, 4, 0],
    [6, 6, 6, 0],
    [5, 5, 5, 0],
    [7, 7, 7, 0],
    [5, 5, 5, 6],
    [7, 7, 7, 8],
    [7, 7, 7, 7],
    [5, 5, 5, 5],
];
/// Index bits of the primary and secondary sets per mode.
const BC7_INDEX: [[u8; 2]; 8] = [
    [3, 0],
    [3, 0],
    [2, 0],
    [2, 0],
    [3, 2],
    [2, 2],
    [4, 0],
    [2, 0],
];

#[inline(always)]
fn pbits(mode: u16) -> bool {
    matches!(mode, 0 | 1 | 3 | 6 | 7)
}

/// Channel precisions: the p-bit is red's lowest bit; rotation swaps alpha
/// with the rotated channel.
#[inline(always)]
fn bc7_precision(ctrl: u16) -> [u8; 4] {
    let (mode, rot) = (ctrl & 7, usize::from(ctrl >> 3 & 3));
    let mut p = BC7_BITS[usize::from(mode)];
    if rot != 0 {
        p.swap(3, rot - 1);
    } else if pbits(mode) {
        p[0] += 1;
    }
    p
}

/// Zigzag byte residual (0, -1, 1, -2, ...) sign-extended to `u16`.
const ZZ8_U16: [u16; 256] = {
    let mut t = [0u16; 256];
    let mut v = 0usize;
    while v < 256 {
        t[v] = ((v >> 1) as u16) ^ (((v & 1) as u8).wrapping_neg() as i8 as u16);
        v += 1;
    }
    t
};

fn bc7_chunk<'a>(
    base: usize,
    records: impl Iterator<Item = &'a [u8]>,
    out: impl Iterator<Item = &'a mut [u8]>,
    history: &mut [(Bc7Ep, Bc7Ix)],
    t: &Tables,
) -> Result<(), Error> {
    let zero = (Bc7Ep::default(), Bc7Ix::default());
    for (idx_in_chunk, (s, block)) in records.zip(out).enumerate() {
        let i = base + idx_in_chunk;
        let (ep_ref, ix_ref) = references(s, true);
        let ci = &t.ctrl7[usize::from(s[31] & 15) << 5 | usize::from(s[30] & 31)];
        if ci.ctrl == 0 {
            return Err(Error("unused BC7 control code"));
        }
        let subsets = usize::from(ci.subsets);
        let three = subsets == 3;
        let or0 = |v: u8| if three { 0 } else { v };
        let if3 = |v: u8| if three { v } else { 0 };
        let stored = [
            [s[4], s[5], s[6], s[7], s[8], s[9], or0(s[10]), or0(s[11])],
            [
                s[12],
                s[13],
                s[14],
                s[15],
                s[16],
                s[17],
                or0(s[18]),
                or0(s[19]),
            ],
            [
                s[20],
                s[21],
                if3(s[10]),
                if3(s[11]),
                if3(s[18]),
                if3(s[19]),
                0,
                0,
            ],
        ];
        let r = &pick(i, ep_ref, history, &t.bc7, &zero).0;
        let mut ep = Bc7Ep {
            ctrl: ci.ctrl,
            ..Default::default()
        };
        // Rows the reference lacks build on its first row; inner 8-column loop
        // maps directly onto a single 128-bit vector multiply+mask+add.
        let common = subsets.min(usize::from((r.ctrl & 0xff) >> 6));
        let ep_mul = ci.ep_mul;
        let ep_mask = ci.ep_mask;
        for row in 0..subsets {
            let st = &stored[row];
            let r_row = &r.rows[if row < common { row } else { 0 }];
            let out_row = &mut ep.rows[row];
            for c in 0..8 {
                let residual = ZZ8_U16[usize::from(st[c])].wrapping_mul(ep_mul[c]);
                out_row[c] = (r_row[c] & ep_mask[c]).wrapping_add(residual);
            }
        }
        let bits = ci.bits;
        let rx = &pick(i, ix_ref, history, &t.bc7, &zero).1;
        let mut ix = Bc7Ix {
            bits,
            ..Default::default()
        };
        // Primary index set (always non-zero).
        {
            let p0 = NIBBLES_ODD[usize::from(s[22])];
            let p1 = NIBBLES_ODD[usize::from(s[23])];
            let p2 = NIBBLES_ODD[usize::from(s[24])];
            let p3 = NIBBLES_ODD[usize::from(s[25])];
            let p4 = NIBBLES_ODD[usize::from(s[26])];
            let p5 = NIBBLES_ODD[usize::from(s[27])];
            let p6 = NIBBLES_EVEN[usize::from(s[28])];
            let p7 = NIBBLES_EVEN[usize::from(s[29])];
            let cur = [
                p0[0], p0[1], p1[0], p1[1], p2[0], p2[1], p3[0], p3[1], p4[0], p4[1], p5[0], p5[1],
                p6[0], p6[1], p7[0], p7[1],
            ];
            add_indices_16(&cur, bits[0], &rx.ix[0], rx.bits[0], &mut ix.ix[0]);
        }
        // Secondary index set (modes 4 and 5 only).
        if bits[1] != 0 {
            let p0 = NIBBLES_ODD[usize::from(s[12])];
            let p1 = NIBBLES_ODD[usize::from(s[13])];
            let p2 = NIBBLES_ODD[usize::from(s[14])];
            let p3 = NIBBLES_ODD[usize::from(s[15])];
            let p4 = NIBBLES_ODD[usize::from(s[16])];
            let p5 = NIBBLES_ODD[usize::from(s[17])];
            let p6 = NIBBLES_EVEN[usize::from(s[20])];
            let p7 = NIBBLES_EVEN[usize::from(s[21])];
            let cur = [
                p0[0], p0[1], p1[0], p1[1], p2[0], p2[1], p3[0], p3[1], p4[0], p4[1], p5[0], p5[1],
                p6[0], p6[1], p7[0], p7[1],
            ];
            add_indices_16(&cur, bits[1], &rx.ix[1], rx.bits[1], &mut ix.ix[1]);
        }
        history[i & (HISTORY - 1)] = (ep, ix);
        bc7_pack(&ep, &ix, ci, block);
    }
    Ok(())
}

#[inline(always)]
fn pack_bc7_indices(w: &mut Bits, ix: &[i16; 16], bits: u8, anchor_mask: u16) {
    let b = u32::from(bits);
    let mask_full = (1u64 << b) - 1;
    let mut acc = 0u64;
    let mut shift = 0u32;
    for p in 0..16 {
        let dec = u32::from((anchor_mask >> p) & 1);
        let m = mask_full >> dec;
        acc |= (u64::from(ix[p] as u16) & m) << shift;
        shift += b - dec;
    }
    w.put_raw(acc, shift);
}

#[inline(always)]
fn bc7_pack(ep: &Bc7Ep, ix: &Bc7Ix, ci: &Bc7Ctrl, out: &mut [u8]) {
    let mode = ci.mode;
    let subsets = usize::from(ci.subsets);
    let mut w = Bits::default();
    w.put_raw(1u64 << mode, u32::from(mode) + 1);
    match mode {
        0 => w.put_raw(u64::from(ci.part), 4),
        1 | 2 | 3 | 7 => w.put_raw(u64::from(ci.part), 6),
        4 => {
            w.put_raw(u64::from(ci.rot), 2);
            w.put_raw(u64::from((ci.ctrl >> 5) & 1), 1);
        }
        5 => w.put_raw(u64::from(ci.rot), 2),
        _ => {}
    }
    let ends = 2 * subsets;
    let prec = ci.prec;
    let has_pbits = ci.has_pbits;
    for ch in ci.order {
        let ch = usize::from(ch);
        let p = prec[ch];
        if p == 0 {
            continue;
        }
        let drop = u32::from(ch == 0 && has_pbits);
        let sh = u32::from(16 - p) + drop;
        let width = u32::from(p) - drop;
        for e in 0..ends {
            w.put_raw(u64::from(ep.rows[e >> 1][2 * ch + (e & 1)] >> sh), width);
        }
    }
    if mode == 1 {
        let sh = 16 - prec[0];
        for row in 0..subsets {
            w.put_raw(u64::from((ep.rows[row][0] >> sh) & 1), 1);
        }
    } else if has_pbits {
        let sh = 16 - prec[0];
        for e in 0..ends {
            w.put_raw(u64::from((ep.rows[e >> 1][e & 1] >> sh) & 1), 1);
        }
    }
    let anchor_mask = ci.anchor_mask;
    match mode {
        4 => {
            pack_bc7_indices(&mut w, &ix.ix[1], ci.bits[1], anchor_mask);
            pack_bc7_indices(&mut w, &ix.ix[0], ci.bits[0], anchor_mask);
        }
        5 => {
            pack_bc7_indices(&mut w, &ix.ix[0], ci.bits[0], anchor_mask);
            pack_bc7_indices(&mut w, &ix.ix[1], ci.bits[1], anchor_mask);
        }
        _ => pack_bc7_indices(&mut w, &ix.ix[0], ci.bits[0], anchor_mask),
    }
    out.copy_from_slice(&w.v.to_le_bytes());
}

// BC6H.

/// Bits of endpoint 0, then of the other endpoints' R, G, B, per mode 1-14.
const BC6_BITS: [[u8; 4]; 15] = [
    [0; 4],
    [10, 5, 5, 5],
    [7, 6, 6, 6],
    [11, 5, 4, 4],
    [11, 4, 5, 4],
    [11, 4, 4, 5],
    [9, 5, 5, 5],
    [8, 6, 5, 5],
    [8, 5, 6, 5],
    [8, 5, 5, 6],
    [6, 6, 6, 6],
    [10, 10, 10, 10],
    [11, 9, 9, 9],
    [12, 8, 8, 8],
    [16, 4, 4, 4],
];
/// Mode code and its width, modes 1-14.
const BC6_CODE: [(u64, u32); 15] = [
    (0, 0),
    (0, 2),
    (1, 2),
    (2, 5),
    (6, 5),
    (10, 5),
    (14, 5),
    (18, 5),
    (22, 5),
    (26, 5),
    (30, 5),
    (3, 5),
    (7, 5),
    (11, 5),
    (15, 5),
];

/// A run of the public BC6H layout: `len` bits of flat field `idx` (`ep * 3 + ch`,
/// or `12` for the partition), starting at bit `first`, with precomputed `mask`.
#[derive(Clone, Copy)]
struct Run {
    idx: u8,
    first: u8,
    len: u8,
    mask: u16,
}

const fn r(ch: u8, ep: u8, first: u8, len: u8) -> Run {
    Run {
        idx: if ch == 3 { 12 } else { ep * 3 + ch },
        first,
        len,
        mask: ((1u32 << len) - 1) as u16,
    }
}

const R: u8 = 0;
const G: u8 = 1;
const B: u8 = 2;
const D: Run = r(3, 0, 0, 5);

/// The header after the mode bits, per mode 1-14. Modes 13 and 14 write the
/// high base bits in ascending order (what the console's packer does).
#[rustfmt::skip]
const BC6_LAYOUT: [&[Run]; 15] = [
    &[],
    &[
        r(G, 2, 4, 1), r(B, 2, 4, 1), r(B, 3, 4, 1), r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10),
        r(R, 1, 0, 5), r(G, 3, 4, 1), r(G, 2, 0, 4), r(G, 1, 0, 5), r(B, 3, 0, 1), r(G, 3, 0, 4),
        r(B, 1, 0, 5), r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 5), r(B, 3, 2, 1), r(R, 3, 0, 5),
        r(B, 3, 3, 1), D,
    ],
    &[
        r(G, 2, 5, 1), r(G, 3, 4, 1), r(G, 3, 5, 1), r(R, 0, 0, 7), r(B, 3, 0, 1), r(B, 3, 1, 1),
        r(B, 2, 4, 1), r(G, 0, 0, 7), r(B, 2, 5, 1), r(B, 3, 2, 1), r(G, 2, 4, 1), r(B, 0, 0, 7),
        r(B, 3, 3, 1), r(B, 3, 5, 1), r(B, 3, 4, 1), r(R, 1, 0, 6), r(G, 2, 0, 4), r(G, 1, 0, 6),
        r(G, 3, 0, 4), r(B, 1, 0, 6), r(B, 2, 0, 4), r(R, 2, 0, 6), r(R, 3, 0, 6), D,
    ],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 5), r(R, 0, 10, 1), r(G, 2, 0, 4),
        r(G, 1, 0, 4), r(G, 0, 10, 1), r(B, 3, 0, 1), r(G, 3, 0, 4), r(B, 1, 0, 4), r(B, 0, 10, 1),
        r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 5), r(B, 3, 2, 1), r(R, 3, 0, 5), r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 4), r(R, 0, 10, 1), r(G, 3, 4, 1),
        r(G, 2, 0, 4), r(G, 1, 0, 5), r(G, 0, 10, 1), r(G, 3, 0, 4), r(B, 1, 0, 4), r(B, 0, 10, 1),
        r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 4), r(B, 3, 0, 1), r(B, 3, 2, 1), r(R, 3, 0, 4),
        r(G, 2, 4, 1), r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 4), r(R, 0, 10, 1), r(B, 2, 4, 1),
        r(G, 2, 0, 4), r(G, 1, 0, 4), r(G, 0, 10, 1), r(B, 3, 0, 1), r(G, 3, 0, 4), r(B, 1, 0, 5),
        r(B, 0, 10, 1), r(B, 2, 0, 4), r(R, 2, 0, 4), r(B, 3, 1, 1), r(B, 3, 2, 1), r(R, 3, 0, 4),
        r(B, 3, 4, 1), r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 9), r(B, 2, 4, 1), r(G, 0, 0, 9), r(G, 2, 4, 1), r(B, 0, 0, 9), r(B, 3, 4, 1),
        r(R, 1, 0, 5), r(G, 3, 4, 1), r(G, 2, 0, 4), r(G, 1, 0, 5), r(B, 3, 0, 1), r(G, 3, 0, 4),
        r(B, 1, 0, 5), r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 5), r(B, 3, 2, 1), r(R, 3, 0, 5),
        r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 8), r(G, 3, 4, 1), r(B, 2, 4, 1), r(G, 0, 0, 8), r(B, 3, 2, 1), r(G, 2, 4, 1),
        r(B, 0, 0, 8), r(B, 3, 3, 1), r(B, 3, 4, 1), r(R, 1, 0, 6), r(G, 2, 0, 4), r(G, 1, 0, 5),
        r(B, 3, 0, 1), r(G, 3, 0, 4), r(B, 1, 0, 5), r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 6),
        r(R, 3, 0, 6), D,
    ],
    &[
        r(R, 0, 0, 8), r(B, 3, 0, 1), r(B, 2, 4, 1), r(G, 0, 0, 8), r(G, 2, 5, 1), r(G, 2, 4, 1),
        r(B, 0, 0, 8), r(G, 3, 5, 1), r(B, 3, 4, 1), r(R, 1, 0, 5), r(G, 3, 4, 1), r(G, 2, 0, 4),
        r(G, 1, 0, 6), r(G, 3, 0, 4), r(B, 1, 0, 5), r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 5),
        r(B, 3, 2, 1), r(R, 3, 0, 5), r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 8), r(B, 3, 1, 1), r(B, 2, 4, 1), r(G, 0, 0, 8), r(B, 2, 5, 1), r(G, 2, 4, 1),
        r(B, 0, 0, 8), r(B, 3, 5, 1), r(B, 3, 4, 1), r(R, 1, 0, 5), r(G, 3, 4, 1), r(G, 2, 0, 4),
        r(G, 1, 0, 5), r(B, 3, 0, 1), r(G, 3, 0, 4), r(B, 1, 0, 6), r(B, 2, 0, 4), r(R, 2, 0, 5),
        r(B, 3, 2, 1), r(R, 3, 0, 5), r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 6), r(G, 3, 4, 1), r(B, 3, 0, 1), r(B, 3, 1, 1), r(B, 2, 4, 1), r(G, 0, 0, 6),
        r(G, 2, 5, 1), r(B, 2, 5, 1), r(B, 3, 2, 1), r(G, 2, 4, 1), r(B, 0, 0, 6), r(G, 3, 5, 1),
        r(B, 3, 3, 1), r(B, 3, 5, 1), r(B, 3, 4, 1), r(R, 1, 0, 6), r(G, 2, 0, 4), r(G, 1, 0, 6),
        r(G, 3, 0, 4), r(B, 1, 0, 6), r(B, 2, 0, 4), r(R, 2, 0, 6), r(R, 3, 0, 6), D,
    ],
    &[r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 10), r(G, 1, 0, 10), r(B, 1, 0, 10)],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 9), r(R, 0, 10, 1), r(G, 1, 0, 9),
        r(G, 0, 10, 1), r(B, 1, 0, 9), r(B, 0, 10, 1),
    ],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 8), r(R, 0, 10, 2), r(G, 1, 0, 8),
        r(G, 0, 10, 2), r(B, 1, 0, 8), r(B, 0, 10, 2),
    ],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 4), r(R, 0, 10, 6), r(G, 1, 0, 4),
        r(G, 0, 10, 6), r(B, 1, 0, 4), r(B, 0, 10, 6),
    ],
];

#[inline(always)]
fn bc6_index_bits(mode: u8) -> u8 {
    match mode {
        1..=10 => 3,
        11..=14 => 4,
        _ => 0,
    }
}

fn bc6_chunk<'a>(
    base: usize,
    records: impl Iterator<Item = &'a [u8]>,
    out: impl Iterator<Item = &'a mut [u8]>,
    history: &mut [(Bc6Ep, Bc6Ix)],
    dictionary: &[(Bc6Ep, Bc6Ix)],
) -> Result<(), Error> {
    let zero = (
        Bc6Ep::default(),
        Bc6Ix {
            mode: 11,
            ..Default::default()
        },
    );
    let z = |v: u16| (v >> 1) ^ (v & 1).wrapping_neg();
    let wide = |a: u8, b: u8| SPREAD8[usize::from(a)] | (SPREAD8[usize::from(b)] << 1);
    for (idx_in_chunk, (s, block)) in records.zip(out).enumerate() {
        let i = base + idx_in_chunk;
        let (ep_ref, ix_ref) = references(s, true);
        let mode = s[30].wrapping_add(1);
        if !(1..=14).contains(&mode) {
            return Err(Error("BC6H mode out of range"));
        }
        let two = mode < 11;
        let shift = BC6_BITS[usize::from(mode)].map(|b| 16 - u32::from(b));
        let e0 = [wide(s[4], s[5]), wide(s[6], s[7]), wide(s[8], s[9])].map(z);
        let e1 = [wide(s[10], s[11]), wide(s[12], s[13]), wide(s[14], s[15])].map(z);
        let (e2, e3) = if two {
            (
                [s[16], s[18], s[20]].map(|v| z(v.into())),
                [s[17], s[19], s[21]].map(|v| z(v.into())),
            )
        } else {
            (e0, e1)
        };
        let r = &pick(i, ep_ref, history, dictionary, &zero).0;
        let mut ep = Bc6Ep::default();
        // Endpoint 0 at the base precision, the others per channel; the
        // reference is cut by the mask after the sum.
        let mask0 = 0xffffu16 << shift[0];
        for c in 0..3 {
            ep.e[0][c] = r.e[0][c].wrapping_add(e0[c] << shift[0]) & mask0;
        }
        let m1 = 0xffffu16 << shift[1];
        let m2 = 0xffffu16 << shift[2];
        let m3 = 0xffffu16 << shift[3];
        let masks = [m1, m2, m3];
        for (k, res) in [e1, e2, e3]
            .iter()
            .enumerate()
            .take(if two { 3 } else { 1 })
        {
            for c in 0..3 {
                ep.e[k + 1][c] = r.e[k + 1][c].wrapping_add(res[c] << shift[1 + c]) & masks[c];
            }
        }
        if !two {
            for c in 0..3 {
                ep.e[2][c] = (ep.e[0][c] >> shift[0]) << shift[1];
            }
            ep.e[3] = ep.e[1];
        }
        let rx = &pick(i, ix_ref, history, dictionary, &zero).1;
        let bits = bc6_index_bits(mode);
        let mut ix = Bc6Ix {
            mode,
            ..Default::default()
        };
        let mut cur = [0i16; 16];
        for k in 0..6 {
            let pair = NIBBLES_ODD[usize::from(s[22 + k])];
            cur[2 * k] = pair[0];
            cur[2 * k + 1] = pair[1];
        }
        for k in 6..8 {
            let pair = NIBBLES_EVEN[usize::from(s[22 + k])];
            cur[2 * k] = pair[0];
            cur[2 * k + 1] = pair[1];
        }
        add_indices_16(&cur, bits, &rx.ix, bc6_index_bits(rx.mode), &mut ix.ix);
        history[i & (HISTORY - 1)] = (ep, ix);
        // Flat shifted endpoint fields (0..12) plus partition at slot 12.
        let part = s[31] & 31;
        let fields = [
            u64::from((ep.e[0][0] ^ 0x8000) >> shift[0]),
            u64::from((ep.e[0][1] ^ 0x8000) >> shift[0]),
            u64::from((ep.e[0][2] ^ 0x8000) >> shift[0]),
            u64::from((ep.e[1][0] ^ 0x8000) >> shift[1]),
            u64::from((ep.e[1][1] ^ 0x8000) >> shift[2]),
            u64::from((ep.e[1][2] ^ 0x8000) >> shift[3]),
            u64::from((ep.e[2][0] ^ 0x8000) >> shift[1]),
            u64::from((ep.e[2][1] ^ 0x8000) >> shift[2]),
            u64::from((ep.e[2][2] ^ 0x8000) >> shift[3]),
            u64::from((ep.e[3][0] ^ 0x8000) >> shift[1]),
            u64::from((ep.e[3][1] ^ 0x8000) >> shift[2]),
            u64::from((ep.e[3][2] ^ 0x8000) >> shift[3]),
            u64::from(part),
        ];
        let mut w = Bits::default();
        let (code, n) = BC6_CODE[usize::from(mode)];
        w.put_raw(code, n);
        for run in BC6_LAYOUT[usize::from(mode)] {
            let v = (fields[usize::from(run.idx)] >> run.first) & u64::from(run.mask);
            w.put_raw(v, u32::from(run.len));
        }
        let anchor_mask = if two {
            1u16 | (1u16 << ANCHOR2[usize::from(part)])
        } else {
            1u16
        };
        let b = u32::from(bits);
        let bias = 1u16 << (bits - 1);
        let mask_full = (1u64 << b) - 1;
        let mut acc = 0u64;
        let mut sh = 0u32;
        for p in 0..16 {
            let v = u64::from((ix.ix[p] as u16).wrapping_add(bias));
            let dec = u32::from((anchor_mask >> p) & 1);
            acc |= (v & (mask_full >> dec)) << sh;
            sh += b - dec;
        }
        w.put_raw(acc, sh);
        block.copy_from_slice(&w.v.to_le_bytes());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The BC7 dictionary as the console's decoder reads it: the word after
    /// the widths is pixel 0's index (the widths again in all entries but the
    /// first), so set 1 holds only the spilled 32nd word. The old reading
    /// (`VICTORYX_BCPACK_OLD_BC7=1`) is the same words one pixel earlier.
    #[test]
    fn bc7_dictionary_indices_line_up() {
        let (new, old) = (
            Tables::parse_with(BUILTIN, false).unwrap(),
            Tables::parse_with(BUILTIN, true).unwrap(),
        );
        for (k, ((_, ix), (_, was))) in new.bc7.iter().zip(&old.bc7).enumerate() {
            assert!(
                ix.bits[1] != 0 || ix.ix[1][1..] == [0; 15],
                "entry {k}: {:?}",
                ix.ix
            );
            if k > 0 {
                let widths = i16::from(ix.bits[0]) | i16::from(ix.bits[1]) << 8;
                assert_eq!(ix.ix[0][0], widths, "entry {k}");
            }
            assert_eq!(
                ix.ix.as_flattened()[1..],
                was.ix.as_flattened()[..31],
                "entry {k}"
            );
        }
    }

    #[test]
    fn decode_error_paths_and_backends_match() {
        let tables = Tables::parse_with(BUILTIN, false).unwrap();
        let mut backends = vec![LaneBackend::Scalar];
        #[cfg(target_arch = "x86_64")]
        {
            if std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("bmi2")
            {
                backends.push(LaneBackend::Avx2Bmi2);
            }
            if std::arch::is_x86_feature_detected!("avx512f")
                && std::arch::is_x86_feature_detected!("avx512bw")
                && std::arch::is_x86_feature_detected!("avx512vl")
                && std::arch::is_x86_feature_detected!("avx512vbmi2")
                && std::arch::is_x86_feature_detected!("bmi2")
            {
                backends.push(LaneBackend::Avx512);
            }
        }
        // Invalid format / destination length errors.
        let zeros = [0u8; 4096];
        let mut dst = vec![0u8; 16 * 16];
        assert!(decode(2, &zeros, &mut dst, &tables).is_err());
        assert!(decode(7, &zeros, &mut dst[..15], &tables).is_err());

        // Pseudo-random streams exercise fragment headers (including reset=0/1,
        // long/short lengths, shrink=0..=3, and fragment-end edge cases) across
        // every supported backend, verifying identical Ok/Err results and bytes.
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let mut rng_buf = vec![0u8; 8192];
        for b in &mut rng_buf {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = x as u8;
        }
        for bc in [1u8, 3, 4, 5, 6, 7] {
            let block = if bc == 1 || bc == 4 { 8 } else { 16 };
            for &blocks in &[1usize, 32, 257] {
                let mut ref_dst = vec![0u8; blocks * block];
                let ref_res =
                    decode_with_backend(bc, &rng_buf, &mut ref_dst, &tables, LaneBackend::Scalar);
                for &backend in &backends[1..] {
                    let mut got_dst = vec![0u8; blocks * block];
                    let got_res = decode_with_backend(bc, &rng_buf, &mut got_dst, &tables, backend);
                    assert_eq!(
                        got_res, ref_res,
                        "status mismatch on BC{bc} ({blocks} blocks) for {backend:?}"
                    );
                    if ref_res.is_ok() {
                        assert_eq!(
                            got_dst, ref_dst,
                            "output mismatch on BC{bc} ({blocks} blocks) for {backend:?}"
                        );
                    }
                }
            }
        }
    }
}
