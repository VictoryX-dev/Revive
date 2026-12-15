//! Synthetic BCPack encoder + decode throughput benchmark through the public
//! `vx_formats::bcpack` API.
//!
//! cargo test --release -p vx-formats --test bcpack_bench -- --ignored --nocapture

use std::hint::black_box;
use std::time::Instant;

use vx_formats::bcpack::{self, Tables};

const BUILTIN: &[u8] = include_bytes!("../src/bcpack-tables.bin");
const MODELS: usize = 128;
const BUCKETS: usize = 9;
const LOW: u32 = 1 << 24;
const ROUND_BYTES: usize = 8;
const REPEATS: usize = 7;

struct EncTables {
    freq: [[u32; BUCKETS]; MODELS],
    start: [[u32; BUCKETS + 1]; MODELS],
    valid_ctrl7: Vec<(u8, u8)>,
}

impl EncTables {
    fn parse() -> Self {
        let mut off = 0usize;
        let mut u16_at = || {
            let v = u16::from_le_bytes([BUILTIN[off], BUILTIN[off + 1]]);
            off += 2;
            v
        };
        let mut freq = [[0u32; BUCKETS]; MODELS];
        let mut start = [[0u32; BUCKETS + 1]; MODELS];
        for m in 0..MODELS {
            for b in 0..BUCKETS {
                freq[m][b] = u32::from(u16_at());
            }
            let used = m / 16 + 2;
            let mut at = 0u32;
            for b in 0..used {
                start[m][b] = at;
                at += freq[m][b] << b.saturating_sub(1);
            }
            start[m][used..].fill(1 << 16);
        }
        // Skip rank tables: 256 + 64 + 256 + 64 + 64 = 704 bytes.
        off += 256 + 64 + 256 + 64 + 64;
        let mut valid_ctrl7 = Vec::new();
        for idx in 0..512usize {
            let ctrl = u16::from_le_bytes([BUILTIN[off], BUILTIN[off + 1]]);
            off += 2;
            if ctrl != 0 {
                let s30 = (idx & 31) as u8;
                let s31 = ((idx >> 5) & 15) as u8;
                valid_ctrl7.push((s30, s31));
            }
        }
        Self {
            freq,
            start,
            valid_ctrl7,
        }
    }

    fn sym_info(&self, model: usize, sym: u8) -> (u32, u32) {
        if sym == 0 {
            (1, self.freq[model][0] - 1)
        } else {
            let b = (8 - sym.leading_zeros()) as usize; // sym in [2^(b-1), 2^b - 1]
            let f = self.freq[model][b];
            let s = self.start[model][b] + u32::from(sym - (1u8 << (b - 1))) * f;
            (s, f)
        }
    }
}

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn biased_sym(&mut self, max_sym: u8) -> u8 {
        let r = self.next_u64();
        // Realistic residual distribution: ~45% zero, ~35% small (1..7), ~20% full range.
        let p = (r & 255) as u8;
        let v = if p < 115 {
            0
        } else if p < 205 {
            ((r >> 8) as u8) & 7
        } else {
            (r >> 8) as u8
        };
        v & max_sym
    }
}

fn encode_fragment(et: &EncTables, width: u8, shrink: u8, shape: u8, syms: &[u8]) -> Vec<u8> {
    let group = width - shrink;
    let model = usize::from(group) * 16 + usize::from(shape & 15);
    let mut x = u64::from(LOW);
    let mut rev_payload = Vec::with_capacity(syms.len() + 4);
    for &sym in syms.iter().rev() {
        let (sym_start, f) = et.sym_info(model, sym);
        let f64 = u64::from(f);
        let limit = f64 << 16;
        while x >= limit {
            rev_payload.push((x & 0xff) as u8);
            x >>= 8;
        }
        x = ((x / f64) << 16) | (u64::from(sym_start) + (x % f64));
    }
    while x > 0 {
        rev_payload.push((x & 0xff) as u8);
        x >>= 8;
    }
    rev_payload.reverse();
    let len = rev_payload.len();
    assert!(
        (1..=65792).contains(&len),
        "fragment byte length out of range: {len}"
    );
    let long = len >= 257;
    let header = (shrink << 6) | (u8::from(long) << 5) | 0x10 | (shape & 15);
    let mut out = Vec::with_capacity(len + 3);
    out.push(header);
    if long {
        let enc = (len - 257) as u16;
        out.push((enc & 0xff) as u8);
        out.push((enc >> 8) as u8);
    } else {
        out.push((len - 1) as u8);
    }
    out.extend_from_slice(&rev_payload);
    out
}

/// Mirror of the decoder's lane state machine used solely to interleave the
/// per-lane encoded byte streams according to the exact BCPack round schedule.
#[derive(Clone, Copy, Default)]
struct SimLane {
    width: u8,
    phase: u8,
    long: bool,
    reset: bool,
    model: u8,
    need: bool,
    latch: Option<u8>,
    out: Option<u8>,
    stalled: bool,
    x: u32,
    left: u32,
}

impl SimLane {
    fn step(&mut self, et: &EncTables, draining: bool) {
        if self.phase != 3 {
            let Some(b) = self.latch.take() else { return };
            self.need = true;
            match self.phase {
                0 => {
                    let group = self.width - (b >> 6);
                    self.model = group * 16 + (b & 15);
                    self.reset = b & 0x10 != 0;
                    self.long = b & 0x20 != 0;
                    self.left = 0;
                    self.phase = 1;
                }
                1 if self.long => {
                    self.left = b.into();
                    self.phase = 2;
                }
                1 => {
                    self.left = u32::from(b) + 1;
                    self.phase = 3;
                }
                _ => {
                    self.left = (u32::from(b) << 8 | self.left) + 257;
                    self.phase = 3;
                }
            }
            return;
        }
        let mut x = self.x;
        let consumed = if x < LOW
            && let Some(b) = self.latch.take()
        {
            self.left = self.left.wrapping_sub(1);
            x = x << 8 | u32::from(b);
            true
        } else {
            false
        };
        self.need = self.left != 0 && self.latch.is_none();
        if draining {
            self.x = x;
        } else if x > LOW {
            let m = usize::from(self.model);
            let slot = x & 0xffff;
            let mut b = 0usize;
            while et.start[m][b + 1] <= slot {
                b += 1;
            }
            let (sym, f, rem) = if b == 0 {
                (0u32, et.freq[m][0] - 1, slot - 1)
            } else {
                let offset = slot - et.start[m][b];
                let f = et.freq[m][b];
                let q = offset / f;
                ((1u32 << (b - 1)) + q, f, offset - q * f)
            };
            self.x = (x >> 16).wrapping_mul(f).wrapping_add(rem);
            self.out = Some(sym as u8);
        } else if self.left != 0 || (consumed && x < LOW) {
            self.x = x;
        } else {
            self.phase = 0;
            self.need = self.latch.is_none();
            if self.reset {
                self.x = 0;
            }
        }
    }
}

fn bc_params(bc: u8) -> (&'static [u8], usize, usize) {
    match bc {
        1 => (&[7, 7, 4, 5, 4, 4, 5, 4, 7, 7, 7, 7], 1, 8),
        3 => (&[3, 3, 7, 5, 5, 5, 5, 4, 5, 4, 7, 7], 2, 16),
        4 => (&[7, 7, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5], 1, 8),
        5 => (&[3, 3, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5], 2, 16),
        6 => (&[3, 3, 7, 7, 7, 4, 4, 4, 5, 5, 5, 7, 7, 7, 7, 4], 2, 16),
        7 => (&[3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4], 2, 16),
        _ => unreachable!(),
    }
}

/// Generates a realistic valid BCPack stream for `bc` with `blocks` output blocks.
fn synthesize_stream(et: &EncTables, bc: u8, blocks: usize, seed: u64) -> Vec<u8> {
    let (widths, per, _) = bc_params(bc);
    let n_lanes = widths.len();
    let syms_per_lane = blocks * per;
    let mut rng = Rng(seed);

    let mut lane_syms: Vec<Vec<u8>> = (0..n_lanes)
        .map(|j| {
            let max_sym = ((1u32 << (widths[j] + 1)) - 1) as u8;
            let mut v = Vec::with_capacity(syms_per_lane);
            for _ in 0..syms_per_lane {
                v.push(rng.biased_sym(max_sym));
            }
            v
        })
        .collect();

    // Ensure format-specific control lanes hold legal codes.
    if bc == 6 {
        // Lane 15 holds s[30] (even pos: mode - 1 in 0..14) and s[31] (odd pos: part & 31).
        for b in 0..blocks {
            lane_syms[15][2 * b] = (rng.next_u64() % 14) as u8;
            lane_syms[15][2 * b + 1] = (rng.next_u64() & 31) as u8;
        }
    } else if bc == 7 {
        // Lane 15 holds s[30] (even pos) and s[31] (odd pos) -> ctrl7 index.
        let n_ctrl = et.valid_ctrl7.len();
        for b in 0..blocks {
            let (s30, s31) = et.valid_ctrl7[(rng.next_u64() as usize) % n_ctrl];
            lane_syms[15][2 * b] = s30;
            lane_syms[15][2 * b + 1] = s31;
        }
    }

    // Encode each lane into a series of mixed short/long fragments with varied shapes.
    let mut lane_bytes: Vec<Vec<u8>> = Vec::with_capacity(n_lanes);
    for j in 0..n_lanes {
        let mut bytes = Vec::new();
        let syms = &lane_syms[j];
        let mut at = 0usize;
        let mut frag_idx = 0usize;
        while at < syms.len() {
            // Alternate between smaller fragments (short header) and larger fragments (long header).
            let chunk_len = if frag_idx.is_multiple_of(5) {
                128
            } else {
                2048
            }
            .min(syms.len() - at);
            let shape = ((j + frag_idx * 3) & 15) as u8;
            let frag = encode_fragment(et, widths[j], 0, shape, &syms[at..at + chunk_len]);
            bytes.extend_from_slice(&frag);
            at += chunk_len;
            frag_idx += 1;
        }
        lane_bytes.push(bytes);
    }

    // Interleave lane byte streams using the exact schedule.
    let mut lane_pos = vec![0usize; n_lanes];
    let mut lanes = [SimLane::default(); 16];
    for j in 0..n_lanes {
        lanes[j].width = widths[j];
        lanes[j].need = true;
    }
    let full = (1u32 << n_lanes) - 1;
    let mut src = Vec::with_capacity(lane_bytes.iter().map(Vec::len).sum());
    let (mut pos, mut done) = (0usize, 0u32);
    let mut rounds = 0usize;
    while pos < syms_per_lane {
        let last = pos + 1 == syms_per_lane;
        rounds += 1;
        assert!(
            rounds < syms_per_lane * 64 + 1000,
            "stuck in synthesize_stream bc={bc} blocks={blocks} pos={pos} done={done:#x}"
        );
        let mut taken = 0usize;
        for j in 0..n_lanes {
            let bit = 1u32 << j;
            let before = taken;
            if !lanes[j].stalled {
                lanes[j].step(et, last && done & bit != 0);
            }
            let waiting = lanes[j].out.is_some() && done & bit != 0;
            if lanes[j].need && !waiting && taken < ROUND_BYTES && lane_pos[j] < lane_bytes[j].len()
            {
                let b = lane_bytes[j][lane_pos[j]];
                lane_pos[j] += 1;
                lanes[j].latch = Some(b);
                src.push(b);
                taken += 1;
            }
            lanes[j].stalled = (lanes[j].need && before >= ROUND_BYTES) || waiting;
            if !lanes[j].stalled
                && let Some(sym) = lanes[j].out.take()
            {
                assert_eq!(
                    sym, lane_syms[j][pos],
                    "encoder/decoder mismatch lane {j} pos {pos}"
                );
                done |= bit;
            }
        }
        if done == full && (!last || lanes[..n_lanes].iter().all(|l| l.left == 0)) {
            pos += 1;
            done = 0;
        }
    }
    src
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    sorted[((sorted.len() - 1) as f64 * p).round() as usize]
}

fn hash128(bytes: &[u8]) -> (u64, u64) {
    let mut h1 = 0xcbf2_9ce4_8422_2325u64;
    let mut h2 = 0x8422_2325_cbf2_9ce4u64;
    for (i, &b) in bytes.iter().enumerate() {
        h1 ^= u64::from(b);
        h1 = h1.wrapping_mul(0x0000_0100_0000_01b3);
        h2 ^= u64::from(b).wrapping_add(i as u64);
        h2 = h2.wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(13);
    }
    (h1, h2)
}

#[test]
fn synthesize_and_decode_all_formats() {
    let et = EncTables::parse();
    let tables = Tables::builtin().unwrap();
    // Captured verbatim from the original scalar decoder before optimization.
    let golden: &[(u8, usize, (u64, u64))] = &[
        (1, 1, (0x36d1bf4dcc77efee, 0xa710b69e685ebe9d)),
        (1, 17, (0xd1314160eb493a58, 0x670fb463a231c18d)),
        (1, 255, (0x101c320da5ba955f, 0x568b576b7a8e4971)),
        (1, 256, (0x71aaa2380e8cc4ab, 0x5bfa8660e11a5700)),
        (1, 257, (0x59b8a4eaf421fa39, 0xdfeef3e05f86ccbf)),
        (1, 1024, (0x1a474d57dd8274d9, 0xf6bde5ed06684126)),
        (3, 1, (0xe6af026496064a76, 0x4e84ce81022bb126)),
        (3, 17, (0xc15203eb1958d8a8, 0x73d87c1c99800bfc)),
        (3, 255, (0x435edde6bd0e7b96, 0x5d71dafa4c1555d1)),
        (3, 256, (0xa025f22dcb18fc33, 0xb8f188e3bf48908a)),
        (3, 257, (0xf0d4e94a7d4fce72, 0x89c02802bdba0d3b)),
        (3, 1024, (0x0e3cd981fd2c04ad, 0xbdf20e357d028fd3)),
        (4, 1, (0x444e5dbfee097be7, 0x67363f02e168ad20)),
        (4, 17, (0x3901a9233c4dbcde, 0x6c4fef2d1af6cf78)),
        (4, 255, (0x30f302733bf7aabd, 0xced759cfaefb7d79)),
        (4, 256, (0xb010627f82e208d5, 0x966b017f659d7469)),
        (4, 257, (0xc779ddf47c0dde1f, 0x2c2f997bde56e0a2)),
        (4, 1024, (0x009054b40c3b24a0, 0xc0e378c03c89de68)),
        (5, 1, (0x7ae423d1a4a5bd80, 0x08bf574a070a9034)),
        (5, 17, (0xa1f3b5fbe591e31c, 0x787b8f3bd7625b58)),
        (5, 255, (0x606de128b70bc9d1, 0xef34962c853d16dc)),
        (5, 256, (0x9934d53561034954, 0x665609fdc44222c7)),
        (5, 257, (0xa386ecd7d1467a18, 0xcb5d077a80e262e1)),
        (5, 1024, (0xb616201e09755d31, 0x187bc2d06a26583d)),
        (6, 1, (0x789cc1030644b4b6, 0x91bd5ce82cb56fdd)),
        (6, 17, (0x07a9c51435887828, 0xfbc1fec1cee7904c)),
        (6, 255, (0x29c5ff0426ed66db, 0x27dc4788b9679950)),
        (6, 256, (0xe63aa37b98f5b69b, 0x508c1ee1ab060807)),
        (6, 257, (0xc7a0996ee80894c3, 0x5e85458b6b8b246d)),
        (6, 1024, (0x94b0a8dbbbf3f1a1, 0x29cab1bd167c977b)),
        (7, 1, (0x9e26b3226bd10d05, 0x8366e7fbca128fb8)),
        (7, 17, (0x4fb09197d01cb3e2, 0x1f9f818c840e5420)),
        (7, 255, (0xa2325f8f81f74a9f, 0xd8f24e772fedf32e)),
        (7, 256, (0x7ed8ff0be67abefd, 0xa70d1dbcf2834c83)),
        (7, 257, (0x7c0f966e06f26cdd, 0xfe441d60d1270703)),
        (7, 1024, (0x712158dfeff7aa0c, 0x00306e983cab6aa9)),
    ];
    for &(bc, blocks, expected) in golden {
        let (_, _, block_bytes) = bc_params(bc);
        let src = synthesize_stream(
            &et,
            bc,
            blocks,
            0x1234_5678_9abc_def0 ^ (u64::from(bc) << 32) ^ (blocks as u64),
        );
        let mut dst = vec![0u8; blocks * block_bytes];
        bcpack::decode(bc, &src, &mut dst, &tables)
            .unwrap_or_else(|e| panic!("BC{bc} ({blocks} blocks) decode failed: {e}"));
        assert_eq!(
            hash128(&dst),
            expected,
            "bit-exact mismatch for BC{bc} ({blocks} blocks)"
        );
    }
    // Truncated stream must error cleanly.
    let src = synthesize_stream(&et, 7, 64, 0xdead_beef);
    let mut dst = vec![0u8; 64 * 16];
    assert!(bcpack::decode(7, &src[..src.len() / 2], &mut dst, &tables).is_err());
}

#[test]
#[ignore = "benchmark"]
fn bcpack_decode_medians() {
    let et = EncTables::parse();
    let tables = Tables::builtin().unwrap();
    let cases: &[(&str, u8, usize, usize)] = &[
        ("BC1 1K (65536 blk, 512 KiB)", 1, 65_536, 4),
        ("BC3 1K (65536 blk, 1 MiB)", 3, 65_536, 4),
        ("BC4 1K (65536 blk, 512 KiB)", 4, 65_536, 4),
        ("BC5 1K (65536 blk, 1 MiB)", 5, 65_536, 4),
        ("BC6H 1K (65536 blk, 1 MiB)", 6, 65_536, 3),
        ("BC7 1K (65536 blk, 1 MiB)", 7, 65_536, 3),
        ("BC7 2K (262144 blk, 4 MiB)", 7, 262_144, 1),
        ("BC7 4K (1048576 blk, 16 MiB)", 7, 1_048_576, 1),
    ];
    eprintln!(
        "{:<30} {:>10} {:>24} {:>12}",
        "case", "src KiB", "decode ms med (p10-p90)", "MB/s (out)"
    );
    for &(label, bc, blocks, iters) in cases {
        let (_, _, block_bytes) = bc_params(bc);
        let src = synthesize_stream(&et, bc, blocks, 0xfeed_face_cafe_babe ^ u64::from(bc));
        let mut dst = vec![0u8; blocks * block_bytes];
        // Warmup
        bcpack::decode(bc, &src, &mut dst, &tables).unwrap();

        let mut times = [0f64; REPEATS];
        for r in 0..REPEATS {
            let t = Instant::now();
            for _ in 0..iters {
                bcpack::decode(bc, black_box(&src), black_box(&mut dst), &tables).unwrap();
            }
            times[r] = t.elapsed().as_secs_f64() * 1e3 / iters as f64;
        }
        times.sort_by(f64::total_cmp);
        let med_ms = percentile(&times, 0.5);
        let p10 = percentile(&times, 0.1);
        let p90 = percentile(&times, 0.9);
        let out_mb = (blocks * block_bytes) as f64 / (1024.0 * 1024.0);
        let mb_s = out_mb / (med_ms / 1e3);
        eprintln!(
            "{:<30} {:>10.1} {:>8.2} ({:.2}-{:.2}) {:>10.1} MB/s",
            label,
            src.len() as f64 / 1024.0,
            med_ms,
            p10,
            p90,
            mb_s
        );
    }
}
