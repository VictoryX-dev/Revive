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

/// The format's constant tables.
pub struct Tables {
    freq: [[u32; BUCKETS]; MODELS],
    /// Each bucket's first slot; 65536 past the model's last, and one more
    /// 65536 at the end so a bucket always has a next start.
    start: [[u32; BUCKETS + 1]; MODELS],
    /// Per model, the bucket of the first slot of each 256-slot window: the
    /// search for a slot's bucket starts there and seldom moves on.
    bucket: Box<[[u8; 256]; MODELS]>,
    /// ceil(2^32 / freq): exact division for the offsets inside a bucket.
    recip: [[u64; BUCKETS]; MODELS],
    rank1: [u8; 256],
    rank3a: [u8; 64],
    rank3c: [u8; 256],
    rank4: [u8; 64],
    rank5: [u8; 64],
    ctrl7: [u16; 512],
    bc1: Vec<Plain>,
    bc3: Vec<Plain>,
    bc4: Vec<Plain>,
    bc5: Vec<Plain>,
    bc6: Vec<(Bc6Ep, Bc6Ix)>,
    bc7: Vec<(Bc7Ep, Bc7Ix)>,
    /// Per model, what the vector paths keep of it per lane (`fast`).
    lane: Box<[LaneModel]>,
}

/// A model as the vector paths use it, per bucket.
#[derive(Clone, Copy, Default)]
struct LaneModel {
    /// The first slot of buckets 1-8 (65536 for those past the model's last).
    start: [u32; BUCKETS - 1],
    /// The first slot (bucket 0: 1) and above it the frequency (bucket 0:
    /// less 1), as the decode uses them.
    entry: [u32; BUCKETS],
    /// ceil(2^32 / frequency) = h * 2^16 + l, as h - 1 | l << 16: a 16-bit
    /// offset's quotient from 32-bit products.
    split: [u32; BUCKETS],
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
    /// The tables VIctory ships with.
    pub fn builtin() -> Result<Tables, Error> {
        Tables::parse(include_bytes!("bcpack-tables.bin"))
    }

    /// Reads the table file: 128 x 9 u16 model frequencies (per bucket, the
    /// frequency of each of its symbols), the rank tables (BC1 256 B, BC3
    /// alpha 64 B and colour 256 B, BC4 64 B, BC5 64 B), 512 u16 BC7 control
    /// words, then 255 dictionary entries per format in format order: BC1
    /// 6 + 16 B, BC3 8 + 32 B, BC4 2 + 16 B, BC5 4 + 32 B, BC6H (u8 mode,
    /// 12 u16, u8 mode, 16 i16), BC7 (u16 control, 24 u16, 2 u8, 16 + 16 i16;
    /// in every entry but the first the first i16 repeats the two widths, and
    /// is pixel 0's index all the same, as Microsoft's decoder reads it).
    /// Little-endian, no padding. Every model must tile 65536.
    pub fn parse(bytes: &[u8]) -> Result<Tables, Error> {
        if bytes.len() != TABLES_SIZE {
            return Err(Error("table file has the wrong size"));
        }
        let mut r = Reader(bytes);
        let mut freq = [[0u32; BUCKETS]; MODELS];
        let mut start = [[0u32; BUCKETS + 1]; MODELS];
        let mut bucket = Box::new([[0u8; 256]; MODELS]);
        let mut recip = [[0u64; BUCKETS]; MODELS];
        for m in 0..MODELS {
            for f in &mut freq[m] {
                *f = u32::from(r.u16());
            }
            // Model 16 g + shape has g + 2 buckets; bucket b > 0 holds 2^(b-1) symbols.
            let used = m / 16 + 2;
            let mut at = 0u32;
            for b in 0..used {
                if freq[m][b] == 0 {
                    return Err(Error("a model has an empty bucket"));
                }
                start[m][b] = at;
                recip[m][b] = (1u64 << 32).div_ceil(u64::from(freq[m][b]));
                at += freq[m][b] << b.saturating_sub(1);
            }
            if at != 1 << 16 {
                return Err(Error("a model does not tile 65536"));
            }
            start[m][used..].fill(1 << 16);
            for (window, b) in bucket[m].iter_mut().enumerate() {
                let first = (window as u32) << 8;
                *b = start[m][1..].iter().filter(|&&s| s <= first).count() as u8;
            }
        }
        let rank1 = r.bytes();
        let rank3a = r.bytes();
        let rank3c = r.bytes();
        let rank4 = r.bytes();
        let rank5 = r.bytes();
        let mut ctrl7 = [0u16; 512];
        for c in &mut ctrl7 {
            *c = r.u16();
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
                // All 32 slots in order, as Microsoft's decoder reads them: in
                // every entry but the first the word after the widths (the
                // widths again) is pixel 0's index, so the stored indices land
                // one pixel later, and the last one spills into set 1, which
                // no entry uses (0 bits). With that word skipped, every stored
                // index sat one pixel early: ProjectLeonida/mandy b589e0fe
                // measured 2,101,646 of 2,866,176 blocks of 381 of the title's
                // BC7 streams unlike that decoder's output, none this way
                // (BC1-BC6 alike either way). After trustno1-coder/VIctory-NVIDIA
                // f9de61c5 (GPL-3.0).
                for v in ix.ix.as_flattened_mut() {
                    *v = r.u16() as i16;
                }
                (ep, ix)
            })
            .collect();
        let lane = (0..MODELS)
            .map(|m| {
                let mut l = LaneModel::default();
                l.start.copy_from_slice(&start[m][1..BUCKETS]);
                for b in 0..m / 16 + 2 {
                    // Bucket 0's symbol owns slots 1 .. f - 1.
                    let zero = u32::from(b == 0);
                    l.entry[b] = (start[m][b] + zero) | (freq[m][b] - zero) << 16;
                    // h is 1 to 65536: f is below 65536.
                    let (h, low) = (recip[m][b] >> 16, recip[m][b] & 0xffff);
                    l.split[b] = (h - 1) as u32 | (low as u32) << 16;
                }
                l
            })
            .collect();
        Ok(Tables {
            freq,
            start,
            bucket,
            recip,
            lane,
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

/// Unpacks `src` (BC number `bc`, 1 and 3-7) into `dst`, whose length gives
/// the block count. The stream carries no size: bytes after the last one the
/// lanes need are ignored, a stream that runs out is an error.
pub fn decode(bc: u8, src: &[u8], dst: &mut [u8], tables: &Tables) -> Result<(), Error> {
    decode_with(Settings::best(), bc, src, dst, tables)
}

/// Blocks per chunk by default: a chunk's records (12-32 bytes a block)
/// are all the buffer a decode needs, and they stay in the core's cache
/// between the lanes and the blocks. Measured on a 9950X3D, 256 blocks
/// and up decode as fast as the whole request at once (32: 6 % slower).
pub const CHUNK: usize = 1024;

/// How [`decode_with`] runs. Every setting gives the same bytes.
#[derive(Debug, Clone, Copy)]
pub struct Settings {
    /// The lanes' path (one this CPU does not run: the reference).
    pub path: Path,
    /// Blocks per chunk: the lanes decode a chunk's records, then the
    /// blocks are made of them, chunk by chunk; 0: the whole request at
    /// once (as before chunks).
    pub chunk: usize,
    /// Requests of at least this many blocks (and more than one chunk) run
    /// on two threads: the lanes on the caller's, the blocks of the chunks
    /// they finished on a helper's, at the same time. 0: never.
    pub split: usize,
    /// Run first on the helper thread (to place it, say).
    pub on_helper: Option<fn()>,
}

/// Blocks from which a request is split over two threads by default
/// ([`Settings::split`]): 128 KiB of BC1/BC4, 256 KiB of the others.
pub const SPLIT: usize = 16384;

impl Settings {
    /// The fastest path, chunks of [`CHUNK`], split from [`SPLIT`] blocks.
    pub fn best() -> Settings {
        Settings { path: Path::best(), chunk: CHUNK, split: SPLIT, on_helper: None }
    }
}

impl From<Path> for Settings {
    fn from(path: Path) -> Settings {
        Settings { path, ..Settings::best() }
    }
}

/// [`decode`] with the given [`Settings`] (or a [`Path`]).
pub fn decode_with(
    settings: impl Into<Settings>,
    bc: u8,
    src: &[u8],
    dst: &mut [u8],
    tables: &Tables,
) -> Result<(), Error> {
    let Settings { path, chunk, split, on_helper } = settings.into();
    let path = if path.available() { path } else { Path::Reference };
    let block = match bc {
        1 | 4 => 8,
        3 | 5 | 6 | 7 => 16,
        _ => return Err(Error("unsupported BC format")),
    };
    if dst.is_empty() || !dst.len().is_multiple_of(block) {
        return Err(Error("destination is not a whole number of blocks"));
    }
    let blocks = dst.len() / block;
    let (widths, per) = layout(bc);
    let stride = widths.len() * per;
    let chunk = if chunk == 0 { blocks } else { chunk.min(blocks) };
    if split != 0 && blocks >= split && blocks > chunk {
        return decode_split(path, bc, src, dst, tables, chunk, on_helper);
    }
    // A chunk's records, in a buffer of this thread's kept from one call to
    // the next (the lanes write every byte; a fresh one costs page faults).
    thread_local! {
        static RECORDS: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    RECORDS.with_borrow_mut(|records| {
        if records.len() < chunk * stride {
            records.resize(chunk * stride, 0);
        }
        let mut lanes = LaneDecoder::new(widths, per);
        let mut unpack = Blocks::new(bc, tables);
        for first in (0..blocks).step_by(chunk) {
            let last = (first + chunk).min(blocks);
            let records = &mut records[..(last - first) * stride];
            lanes.run(path, tables, src, last * per, records)?;
            // The next chunk's records from the buffer's start.
            lanes.m.at -= records.len();
            unpack.run(records, &mut dst[first * block..last * block])?;
        }
        Ok(())
    })
}

/// [`decode_with`] on two threads: the lanes here, chunk by chunk, into a
/// few buffers; the blocks of each finished chunk on a helper thread.
fn decode_split(
    path: Path,
    bc: u8,
    src: &[u8],
    dst: &mut [u8],
    tables: &Tables,
    chunk: usize,
    on_helper: Option<fn()>,
) -> Result<(), Error> {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Condvar, Mutex};
    /// Chunk buffers: the lanes run this far ahead of the blocks at most.
    const SLOTS: usize = 4;
    let (widths, per) = layout(bc);
    let stride = widths.len() * per;
    let block = if matches!(bc, 1 | 4) { 8 } else { 16 };
    let blocks = dst.len() / block;
    let chunks = blocks.div_ceil(chunk);
    let slots: Vec<Mutex<Vec<u8>>> = (0..SLOTS).map(|_| Mutex::new(vec![0; chunk * stride])).collect();
    // Chunks the lanes finished, and chunks the blocks finished; a side
    // that fails stops the other.
    let (made, used, failed) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicBool::new(false));
    let (lock, moved) = (Mutex::new(()), Condvar::new());
    // Waits until `ready` (a short spin first: the two sides go at about
    // the same pace), or a side failed.
    let wait = |ready: &dyn Fn() -> bool| {
        for _ in 0..2000 {
            if ready() || failed.load(Ordering::Acquire) {
                return;
            }
            std::hint::spin_loop();
        }
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        while !ready() && !failed.load(Ordering::Acquire) {
            guard = moved
                .wait_timeout(guard, std::time::Duration::from_millis(1))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    };
    let tell = || {
        drop(lock.lock().unwrap_or_else(|e| e.into_inner()));
        moved.notify_all();
    };
    std::thread::scope(|scope| {
        let helper = scope.spawn(|| {
            if let Some(f) = on_helper {
                f();
            }
            let mut unpack = Blocks::new(bc, tables);
            for (c, out) in dst.chunks_mut(chunk * block).enumerate() {
                wait(&|| made.load(Ordering::Acquire) > c);
                if made.load(Ordering::Acquire) <= c {
                    return Ok(());
                }
                let records = slots[c % SLOTS].lock().unwrap_or_else(|e| e.into_inner());
                let r = unpack.run(&records[..out.len() / block * stride], out);
                drop(records);
                used.store(c + 1, Ordering::Release);
                if r.is_err() {
                    failed.store(true, Ordering::Release);
                }
                tell();
                r?;
            }
            Ok(())
        });
        let mut lanes = LaneDecoder::new(widths, per);
        let mut result = Ok(());
        for c in 0..chunks {
            wait(&|| used.load(Ordering::Acquire) + SLOTS > c);
            if failed.load(Ordering::Acquire) {
                break;
            }
            let last = ((c + 1) * chunk).min(blocks);
            let mut records = slots[c % SLOTS].lock().unwrap_or_else(|e| e.into_inner());
            let records = &mut records[..(last - c * chunk) * stride];
            result = lanes.run(path, tables, src, last * per, records);
            if result.is_err() {
                failed.store(true, Ordering::Release);
                tell();
                break;
            }
            lanes.m.at -= records.len();
            made.store(c + 1, Ordering::Release);
            tell();
        }
        // In order, as one thread would fail: the blocks only run on chunks
        // the lanes finished, so a block error comes first.
        let blocks = helper.join().unwrap_or(Err(Error("the block thread panicked")));
        blocks.and(result)
    })
}

/// The lane widths and symbols per block of format `bc` (1, 3-7).
fn layout(bc: u8) -> (&'static [u8], usize) {
    match bc {
        1 => (&[7, 7, 4, 5, 4, 4, 5, 4, 7, 7, 7, 7], 1),
        3 => (&[3, 3, 7, 5, 5, 5, 5, 4, 5, 4, 7, 7], 2),
        4 => (&[7, 7, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5], 1),
        5 => (&[3, 3, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5], 2),
        6 => (&[3, 3, 7, 7, 7, 4, 4, 4, 5, 5, 5, 7, 7, 7, 7, 4], 2),
        _ => (&[3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4], 2),
    }
}

/// The blocks of `records` (from the lanes) into `dst`, all at once.
#[cfg(test)]
fn unpack_blocks(bc: u8, records: &[u8], dst: &mut [u8], t: &Tables) -> Result<(), Error> {
    Blocks::new(bc, t).run(records, dst)
}

/// The block stage of one request, run over its records in order, a chunk
/// at a time: the blocks made so far stay referable.
struct Blocks<'t> {
    bc: u8,
    t: &'t Tables,
    /// The next block's number.
    next: usize,
    history: History,
}

/// The last 256 blocks, as each format keeps them.
enum History {
    Plain(Vec<Plain>),
    Bc6(Vec<(Bc6Ep, Bc6Ix)>),
    Bc7(Vec<(Bc7Ep, Bc7Ix)>),
}

impl<'t> Blocks<'t> {
    fn new(bc: u8, t: &'t Tables) -> Blocks<'t> {
        let history = match bc {
            6 => History::Bc6(vec![Default::default(); HISTORY]),
            7 => History::Bc7(vec![Default::default(); HISTORY]),
            _ => History::Plain(vec![Plain::default(); HISTORY]),
        };
        Blocks { bc, t, next: 0, history }
    }

    /// The next blocks: `records` (whole records) into `dst` (as many blocks).
    fn run(&mut self, records: &[u8], dst: &mut [u8]) -> Result<(), Error> {
        let (widths, per) = layout(self.bc);
        let block = if matches!(self.bc, 1 | 4) { 8 } else { 16 };
        let first = self.next;
        self.next += dst.len() / block;
        let records = records.chunks_exact(widths.len() * per);
        let out = dst.chunks_exact_mut(block);
        let t = self.t;
        match (self.bc, &mut self.history) {
            (1, History::Plain(h)) => plain(records, out, first, h, &t.bc1, &BC1, |s| bc1_residual(t, s), bc1_pack),
            (3, History::Plain(h)) => plain(records, out, first, h, &t.bc3, &BC3, |s| bc3_residual(t, s), bc3_pack),
            (4, History::Plain(h)) => plain(records, out, first, h, &t.bc4, &BC4, |s| bc4_residual(t, s), bc4_pack),
            (5, History::Plain(h)) => plain(records, out, first, h, &t.bc5, &BC5, |s| bc5_residual(t, s), bc5_pack),
            (6, History::Bc6(h)) => bc6(records, out, first, h, &t.bc6),
            (7, History::Bc7(h)) => bc7(records, out, first, h, t),
            _ => Err(Error("unsupported BC format")),
        }
    }
}

// Lanes.

#[derive(Clone, Copy, Default)]
struct Lane {
    /// Symbol bits - 1 at the full alphabet.
    width: u8,
    /// 0 header, 1 length (low byte), 2 length high byte, 3 payload.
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

impl Lane {
    /// One step: take the latched byte (header, length or payload) and
    /// decode at most one symbol.
    fn step(&mut self, t: &Tables) -> Result<(), Error> {
        if self.phase != 3 {
            let Some(b) = self.latch.take() else {
                return Ok(());
            };
            self.need = true;
            match self.phase {
                0 => {
                    // The top two bits shrink the alphabet; width >= 3.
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
            return Ok(());
        }
        let mut x = self.x;
        if x < LOW
            && let Some(b) = self.latch.take()
        {
            self.left = self.left.wrapping_sub(1);
            x = x << 8 | u32::from(b);
        }
        self.need = self.left != 0 && self.latch.is_none();
        if x > LOW {
            let freq = &t.freq[usize::from(self.model)];
            let start = &t.start[usize::from(self.model)];
            let slot = x & 0xffff;
            // The bucket: starts are ascending, and 65536 past the model's last.
            let b = bucket_of(t, self.model, slot);
            // Bucket 0 holds symbol 0, which owns slots 1 .. f[0] - 1 (slot 0
            // is never used). Bucket b > 0 holds 2^(b-1) symbols of frequency
            // f[b] from start[b] on; offset and frequency are below 2^16, where
            // the reciprocal divides exactly.
            let (sym, f, rem) = if b == 0 {
                (0, freq[0] - 1, slot.wrapping_sub(1))
            } else {
                let offset = slot - start[b];
                let q = ((u64::from(offset) * t.recip[usize::from(self.model)][b]) >> 32) as u32;
                ((1u32 << (b - 1)) + q, freq[b], offset - q * freq[b])
            };
            self.x = (x >> 16).wrapping_mul(f).wrapping_add(rem);
            self.out = Some(sym as u8);
        } else if self.left != 0 {
            // At exactly 2^24 the lane neither reads nor decodes again; only a
            // lane that has delivered its symbols may end up there.
            self.x = x;
        } else {
            // The fragment ends; a byte read in this step does not reach the carried state.
            self.phase = 0;
            self.need = self.latch.is_none();
            if self.reset {
                self.x = 0;
            }
        }
        Ok(())
    }
}

/// The bucket holding `slot` (below 65536): the last whose start is at or
/// below it. The window table gives the bucket of the window's first slot;
/// later buckets that start inside the window are stepped over.
#[inline]
fn bucket_of(t: &Tables, model: u8, slot: u32) -> usize {
    let start = &t.start[usize::from(model)];
    let mut b = usize::from(t.bucket[usize::from(model)][(slot >> 8) as usize]);
    while start[b + 1] <= slot {
        b += 1;
    }
    b
}

/// The lanes between two rounds: what the reference ([`Machine::round`])
/// and the fast paths (`fast`) hand each other.
struct Machine {
    lanes: [Lane; 16],
    n: usize,
    per: usize,
    stride: usize,
    full: u32,
    /// Symbols delivered by every lane.
    pos: usize,
    /// Lanes that delivered symbol `pos`.
    done: u32,
    /// Rounds in a row that neither read nor delivered.
    idle: u32,
    /// Where symbol `pos` of lane 0 goes; lane j's is `per * j` further on.
    at: usize,
}

const STUCK: Error = Error("the stream ends early or is corrupt");

impl Machine {
    fn new(widths: &[u8], per: usize) -> Machine {
        let mut lanes = [Lane::default(); 16];
        for (lane, &width) in lanes.iter_mut().zip(widths) {
            lane.width = width;
            lane.need = true;
        }
        Machine {
            lanes,
            n: widths.len(),
            per,
            stride: widths.len() * per,
            full: (1u32 << widths.len()) - 1,
            pos: 0,
            done: 0,
            idle: 0,
            at: 0,
        }
    }

    /// Moves on to the next symbol once every lane delivered this one.
    #[inline]
    fn advance(&mut self) {
        self.pos += 1;
        self.at += if self.pos.is_multiple_of(self.per) {
            self.stride - self.per + 1
        } else {
            1
        };
        self.done = 0;
    }

    /// One round of the schedule: the lanes step in order and take at most
    /// 8 bytes between them. The reference every fast path must match.
    fn round(
        &mut self,
        t: &Tables,
        fetch: &mut impl FnMut(usize) -> Option<u8>,
        records: &mut [u8],
    ) -> Result<(), Error> {
        let (mut taken, mut moved) = (0, false);
        let (at, per) = (self.at, self.per);
        for (j, lane) in self.lanes[..self.n].iter_mut().enumerate() {
            let bit = 1 << j;
            let before = taken;
            if !lane.stalled {
                lane.step(t)?;
            }
            let waiting = lane.out.is_some() && self.done & bit != 0;
            if lane.need && !waiting && taken < ROUND_BYTES {
                // Past the end nothing arrives; in a valid stream only finished lanes ask there.
                if let Some(b) = fetch(j) {
                    lane.latch = Some(b);
                    taken += 1;
                }
            }
            lane.stalled = (lane.need && before >= ROUND_BYTES) || waiting;
            if !lane.stalled
                && let Some(sym) = lane.out.take()
            {
                records[at + j * per] = sym;
                self.done |= bit;
                moved = true;
            }
        }
        if self.done == self.full {
            self.advance();
            moved = true;
        }
        // Nothing read and nothing delivered for a few rounds: no lane can go on.
        self.idle = if taken > 0 || moved { 0 } else { self.idle + 1 };
        if self.idle > 3 {
            return Err(STUCK);
        }
        Ok(())
    }
}

/// Decodes `per` symbols per block on every lane into `records` (one record
/// of `widths.len() * per` symbols per block), taking input from `fetch`
/// (given the lane that takes the byte) in the order of the schedule, one
/// lane step at a time: the reference.
#[cfg(test)]
fn lanes(
    t: &Tables,
    widths: &[u8],
    per: usize,
    blocks: usize,
    mut fetch: impl FnMut(usize) -> Option<u8>,
    records: &mut [u8],
) -> Result<(), Error> {
    let mut m = Machine::new(widths, per);
    while m.pos < blocks * per {
        m.round(t, &mut fetch, records)?;
    }
    Ok(())
}

/// The lanes of `src` as [`lanes`] decodes them, run up to a given
/// symbol at a time ([`LaneDecoder::run`]).
struct LaneDecoder {
    m: Machine,
    /// The next input byte.
    p: usize,
}

impl LaneDecoder {
    fn new(widths: &[u8], per: usize) -> LaneDecoder {
        LaneDecoder { m: Machine::new(widths, per), p: 0 }
    }

    /// Decodes on until every lane delivered `end` symbols, by `path`: the
    /// fast paths run whole rounds while 16 input bytes or more are left,
    /// the reference the rest.
    fn run(&mut self, path: Path, t: &Tables, src: &[u8], end: usize, records: &mut [u8]) -> Result<(), Error> {
        let m = &mut self.m;
        if path != Path::Reference {
            self.p = fast::rounds(path, m, t, src, self.p, end, records)?;
        }
        let p = &mut self.p;
        let mut fetch = |_| {
            let b = src.get(*p).copied();
            *p += usize::from(b.is_some());
            b
        };
        while m.pos < end {
            m.round(t, &mut fetch, records)?;
        }
        Ok(())
    }
}

/// The lanes of `src` all at once.
#[cfg(test)]
fn lanes_of(
    path: Path,
    t: &Tables,
    widths: &[u8],
    per: usize,
    blocks: usize,
    src: &[u8],
    records: &mut [u8],
) -> Result<(), Error> {
    LaneDecoder::new(widths, per).run(path, t, src, blocks * per, records)
}

/// How the lanes are decoded. All give the same bytes; [`Path::best`] is
/// the fastest this CPU runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Path {
    /// One lane step at a time, as first written (the reference).
    Reference,
    /// Whole rounds at once, branch-free, in plain code.
    Scalar,
    /// Whole rounds with AVX2 (two 8-lane halves).
    Avx2,
    /// Whole rounds with AVX-512 (F, BW, VL, VBMI2): 16 lanes in one register.
    Avx512,
}

impl Path {
    pub const ALL: [Path; 4] = [Path::Reference, Path::Scalar, Path::Avx2, Path::Avx512];

    /// Whether this CPU runs it.
    pub fn available(self) -> bool {
        match self {
            Path::Reference | Path::Scalar => true,
            #[cfg(target_arch = "x86_64")]
            Path::Avx2 => std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("bmi2"),
            #[cfg(target_arch = "x86_64")]
            Path::Avx512 => {
                std::is_x86_feature_detected!("avx512f")
                    && std::is_x86_feature_detected!("avx512bw")
                    && std::is_x86_feature_detected!("avx512vl")
                    && std::is_x86_feature_detected!("avx512vbmi2")
                    && std::is_x86_feature_detected!("bmi2")
            }
            #[cfg(not(target_arch = "x86_64"))]
            _ => false,
        }
    }

    /// The fastest path this CPU runs (detected once).
    pub fn best() -> Path {
        static BEST: std::sync::OnceLock<Path> = std::sync::OnceLock::new();
        *BEST.get_or_init(|| {
            [Path::Avx512, Path::Avx2]
                .into_iter()
                .find(|p| p.available())
                .unwrap_or(Path::Scalar)
        })
    }

    /// By name: `reference`, `scalar`, `avx2`, `avx512` (`auto`: [`Path::best`]).
    pub fn parse(name: &str) -> Option<Path> {
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "auto" | "" => Path::best(),
            "reference" | "ref" => Path::Reference,
            "scalar" => Path::Scalar,
            "avx2" => Path::Avx2,
            "avx512" => Path::Avx512,
            _ => return None,
        })
    }
}

mod fast;
#[cfg(test)]
mod blocks_reference;

// Blocks.

/// The record's endpoint and index references.
fn references(s: &[u8], paired: bool) -> (usize, usize) {
    let (d, ix) = if paired {
        (interleave(s[0], s[1]), interleave(s[2], s[3]))
    } else {
        (s[0], s[1])
    };
    let delta = (d >> 1) ^ (d & 1).wrapping_neg();
    (usize::from(ix.wrapping_add(delta)), usize::from(ix))
}

/// A byte's bits spread to the even bits of a u16.
const SPREAD: [u16; 256] = {
    let mut t = [0u16; 256];
    let mut v = 0;
    while v < 256 {
        let mut k = 0;
        while k < 8 {
            t[v] |= ((v as u16 >> k) & 1) << (2 * k);
            k += 1;
        }
        v += 1;
    }
    t
};

/// Two 4-bit symbols, the first on the even bits.
fn interleave(a: u8, b: u8) -> u8 {
    (SPREAD[usize::from(a & 15)] | SPREAD[usize::from(b & 15)] << 1) as u8
}

/// Block `i`'s reference `r`: 0 none, else `r` blocks back, before the first
/// block into the dictionary.
fn pick<'a, T>(i: usize, r: usize, history: &'a [T], dictionary: &'a [T], zero: &'a T) -> &'a T {
    match r {
        0 => zero,
        r if r <= i => &history[(i - r) % HISTORY],
        r => &dictionary[r - i - 1],
    }
}

/// Zigzag residual (0, -1, 1, -2, ...) modulo 2^bits.
fn zz(v: u8, bits: u32) -> u8 {
    let mask = ((1u32 << bits) - 1) as u8;
    ((v >> 1) ^ if v & 1 != 0 { mask } else { 0 }) & mask
}

/// Element widths of the plain formats' endpoints and indices.
struct Widths {
    ep: [u8; 8],
    ix: [u8; 32],
    paired: bool,
}

const fn widths(ep: [u8; 8], ix3: usize, ix2: usize, paired: bool) -> Widths {
    let mut ix = [0; 32];
    let mut k = 0;
    while k < ix3 + ix2 {
        ix[k] = if k < ix3 { 3 } else { 2 };
        k += 1;
    }
    Widths { ep, ix, paired }
}

const BC1: Widths = widths([5, 6, 5, 5, 6, 5, 0, 0], 0, 16, false);
const BC3: Widths = widths([5, 6, 5, 5, 6, 5, 8, 8], 16, 16, true);
const BC4: Widths = widths([8, 8, 0, 0, 0, 0, 0, 0], 16, 0, false);
const BC5: Widths = widths([8, 8, 8, 8, 0, 0, 0, 0], 32, 0, true);

#[allow(clippy::too_many_arguments)]
fn plain<'a>(
    records: impl Iterator<Item = &'a [u8]>,
    out: impl Iterator<Item = &'a mut [u8]>,
    first: usize,
    history: &mut [Plain],
    dictionary: &[Plain],
    w: &Widths,
    residual: impl Fn(&[u8]) -> Plain,
    pack: fn(&Plain, &mut [u8]),
) -> Result<(), Error> {
    let zero = Plain::default();
    for (k, (s, block)) in records.zip(out).enumerate() {
        let i = first + k;
        let (ep_ref, ix_ref) = references(s, w.paired);
        let ep_ref = &pick(i, ep_ref, history, dictionary, &zero).ep;
        let ix_ref = &pick(i, ix_ref, history, dictionary, &zero).ix;
        let mut v = residual(s);
        for ((v, r), bits) in v.ep.iter_mut().zip(ep_ref).zip(w.ep) {
            *v = v.wrapping_add(*r) & ((1u16 << bits) - 1) as u8;
        }
        for ((v, r), bits) in v.ix.iter_mut().zip(ix_ref).zip(w.ix) {
            *v = v.wrapping_add(*r) & ((1u8 << bits) - 1);
        }
        history[i % HISTORY] = v;
        pack(&v, block);
    }
    Ok(())
}

/// 2-bit index residuals: one symbol per 2x2 quad.
fn quads(rank: &[u8; 256], s: &[u8], ix: &mut [u8]) {
    for (q, &sym) in s.iter().enumerate() {
        let v = rank[usize::from(sym)];
        let base = (q >> 1) * 8 + (q & 1) * 2;
        for (k, p) in [0, 1, 4, 5].into_iter().enumerate() {
            ix[base + p] = v >> (2 * k) & 3;
        }
    }
}

/// 3-bit index residuals: one symbol per two pixels in raster order.
fn pairs(rank: &[u8; 64], s: &[u8], ix: &mut [u8]) {
    for (k, &sym) in s.iter().enumerate() {
        let v = rank[usize::from(sym & 63)];
        ix[2 * k] = v & 7;
        ix[2 * k + 1] = v >> 4 & 7;
    }
}

fn bc1_residual(t: &Tables, s: &[u8]) -> Plain {
    let mut v = Plain::default();
    for (k, bits) in [5, 6, 5, 5, 6, 5].into_iter().enumerate() {
        v.ep[k] = zz(s[2 + k], bits);
    }
    quads(&t.rank1, &s[8..12], &mut v.ix);
    v
}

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

fn bc4_residual(t: &Tables, s: &[u8]) -> Plain {
    let mut v = Plain::default();
    v.ep[..2].copy_from_slice(&[zz(s[2], 8), zz(s[3], 8)]);
    pairs(&t.rank4, &s[4..12], &mut v.ix[..16]);
    v
}

fn bc5_residual(t: &Tables, s: &[u8]) -> Plain {
    let mut v = Plain::default();
    for k in 0..4 {
        v.ep[k] = zz(s[4 + k], 8);
    }
    pairs(&t.rank5, &s[8..24], &mut v.ix);
    v
}

/// Indices along the endpoint line -> BC1 and BC4 codes.
const BC1_CODE: [u32; 4] = [0, 2, 3, 1];
const BC4_CODE: [u64; 8] = [0, 2, 3, 4, 5, 6, 7, 1];

fn bc1_color(ep: &[u8], ix: &[u8], out: &mut [u8]) {
    let c0 = u16::from(ep[0]) << 11 | u16::from(ep[1]) << 5 | u16::from(ep[2]);
    let c1 = u16::from(ep[3]) << 11 | u16::from(ep[4]) << 5 | u16::from(ep[5]);
    let bits = (0..16).fold(0, |acc, p| {
        acc | BC1_CODE[usize::from(ix[p] & 3)] << (2 * p)
    });
    out[..2].copy_from_slice(&c0.to_le_bytes());
    out[2..4].copy_from_slice(&c1.to_le_bytes());
    out[4..8].copy_from_slice(&bits.to_le_bytes());
}

/// BC4 half: endpoints are kept 128 below their stored value.
fn bc4_alpha(e0: u8, e1: u8, ix: &[u8], out: &mut [u8]) {
    let bits = (0..16).fold(0u64, |acc, p| {
        acc | BC4_CODE[usize::from(ix[p] & 7)] << (16 + 3 * p)
    });
    let v = u64::from(e0 ^ 0x80) | u64::from(e1 ^ 0x80) << 8 | bits;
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

/// Per byte: its even and its odd bits, each a zigzag-coded 4-bit residual.
const NIBBLES: [[i16; 2]; 256] = {
    let mut t = [[0i16; 2]; 256];
    let mut b = 0;
    while b < 256 {
        let mut h = 0;
        while h < 2 {
            let mut u = 0;
            let mut k = 0;
            while k < 4 {
                u |= ((b >> (2 * k + h)) & 1) << k;
                k += 1;
            }
            t[b][h] = (u >> 1) as i16 ^ -((u & 1) as i16);
            h += 1;
        }
        b += 1;
    }
    t
};

/// A byte's even and odd bits as two zigzag-coded 4-bit residuals.
fn nibbles(b: u8, odd_first: bool) -> [i16; 2] {
    let [even, odd] = NIBBLES[usize::from(b)];
    if odd_first { [odd, even] } else { [even, odd] }
}

/// Index residuals plus their references, both left-aligned to 16 bits
/// at their own widths, back to `bits` bits (signed), over a set of 16 (`bits` 1-16), the widths' shifts taken
/// once.
#[inline]
fn add_indices(cur: &[i16; 16], bits: u8, refs: &[i16; 16], ref_bits: u8, out: &mut [i16; 16]) {
    debug_assert!((1..=16).contains(&bits));
    let sc = 16 - u32::from(bits);
    let (sr, keep) = if ref_bits == 0 || ref_bits > 16 { (0, 0) } else { (16 - u32::from(ref_bits), 0xffff) };
    for ((o, &c), &r) in out.iter_mut().zip(cur).zip(refs) {
        let sum = ((c as u16) << sc).wrapping_add(((r as u16) << sr) & keep);
        *o = (sum as i16) >> sc;
    }
}

/// Little-endian bit writer for one 128-bit block.
#[derive(Default)]
struct Bits {
    v: u128,
    at: u32,
}

impl Bits {
    /// `n` (below 64) low bits of `value`; past bit 128 nothing.
    #[inline(always)]
    fn put(&mut self, value: u64, n: u32) {
        debug_assert!(n < 64);
        let v = u128::from(value & ((1u64 << n) - 1));
        self.v |= if self.at < 128 { v << self.at } else { 0 };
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

fn pbits(mode: u16) -> bool {
    matches!(mode, 0 | 1 | 3 | 6 | 7)
}

/// The channel rotation (0 none, else the channel alpha swaps with, plus
/// one). Only modes 4 and 5 have the field; other modes' control words may
/// have those bits set, which mean nothing there.
fn rotation(ctrl: u16) -> usize {
    if matches!(ctrl & 7, 4 | 5) {
        usize::from(ctrl >> 3 & 3)
    } else {
        0
    }
}

/// Channel precisions: the p-bit is red's lowest bit; rotation swaps alpha
/// with the rotated channel.
fn bc7_precision(ctrl: u16) -> [u8; 4] {
    let (mode, rot) = (ctrl & 7, rotation(ctrl));
    let mut p = BC7_BITS[usize::from(mode)];
    if rot != 0 {
        p.swap(3, rot - 1);
    } else if pbits(mode) {
        p[0] += 1;
    }
    p
}

fn bc7<'a>(
    records: impl Iterator<Item = &'a [u8]>,
    out: impl Iterator<Item = &'a mut [u8]>,
    first: usize,
    history: &mut [(Bc7Ep, Bc7Ix)],
    t: &Tables,
) -> Result<(), Error> {
    let zero = (Bc7Ep::default(), Bc7Ix::default());
    for (k, (s, block)) in records.zip(out).enumerate() {
        let i = first + k;
        let (ep_ref, ix_ref) = references(s, true);
        let ctrl = t.ctrl7[usize::from(s[31] & 15) << 5 | usize::from(s[30] & 31)];
        if ctrl == 0 {
            return Err(Error("unused BC7 control code"));
        }
        let mode = usize::from(ctrl & 7);
        let subsets = usize::from((ctrl & 0xff) >> 6);
        let prec = bc7_precision(ctrl);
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
            ctrl,
            ..Default::default()
        };
        // Rows the reference lacks build on its first row.
        let common = subsets.min(usize::from((r.ctrl & 0xff) >> 6));
        let columns = if prec[3] > 0 { 8 } else { 6 };
        for c in 0..columns {
            let p = prec[c / 2];
            if p == 0 {
                continue;
            }
            let mask = 0xffffu16 << (16 - p);
            for (row, st) in stored.iter().enumerate().take(subsets) {
                let v = st[c];
                let residual =
                    (u16::from(v >> 1) ^ (v & 1).wrapping_neg() as i8 as u16) << (16 - p);
                let base = r.rows[if row < common { row } else { 0 }][c] & mask;
                ep.rows[row][c] = base.wrapping_add(residual);
            }
        }
        let bits = BC7_INDEX[mode];
        let rx = &pick(i, ix_ref, history, &t.bc7, &zero).1;
        let mut ix = Bc7Ix {
            bits,
            ..Default::default()
        };
        for (set, offsets) in [[22, 24, 26, 28], [12, 14, 16, 20]].into_iter().enumerate() {
            if bits[set] == 0 {
                continue;
            }
            let mut cur = [0i16; 16];
            for (k, o) in offsets.into_iter().enumerate() {
                for b in 0..2 {
                    let [v0, v1] = nibbles(s[o + b], k < 3);
                    cur[4 * k + 2 * b] = v0;
                    cur[4 * k + 2 * b + 1] = v1;
                }
            }
            add_indices(&cur, bits[set], &rx.ix[set], rx.bits[set], &mut ix.ix[set]);
        }
        history[i % HISTORY] = (ep, ix);
        bc7_pack(&ep, &ix, prec, block);
    }
    Ok(())
}

fn bc7_pack(ep: &Bc7Ep, ix: &Bc7Ix, prec: [u8; 4], out: &mut [u8]) {
    let ctrl = ep.ctrl;
    let mode = ctrl & 7;
    let subsets = usize::from((ctrl & 0xff) >> 6);
    let part = usize::from(ctrl >> 8 & 63);
    let rot = rotation(ctrl);
    let mut w = Bits::default();
    w.put(1 << mode, u32::from(mode) + 1);
    match mode {
        0 => w.put(part as u64, 4),
        1 | 2 | 3 | 7 => w.put(part as u64, 6),
        4 => {
            w.put(rot as u64, 2);
            w.put(u64::from(ctrl >> 5 & 1), 1);
        }
        5 => w.put(rot as u64, 2),
        _ => {}
    }
    let ends = 2 * subsets;
    let field = |row: usize, col: usize, p: u8| u64::from(ep.rows[row][col] >> (16 - p));
    let mut order = [0, 1, 2, 3];
    if rot != 0 {
        order.swap(3, rot - 1);
    }
    for ch in order {
        let p = prec[ch];
        if p == 0 {
            continue;
        }
        let drop = u32::from(ch == 0 && pbits(mode));
        for e in 0..ends {
            w.put(field(e / 2, 2 * ch + e % 2, p) >> drop, u32::from(p) - drop);
        }
    }
    match mode {
        1 => (0..subsets).for_each(|row| w.put(field(row, 0, prec[0]) & 1, 1)),
        m if pbits(m) => (0..ends).for_each(|e| w.put(field(e / 2, e % 2, prec[0]) & 1, 1)),
        _ => {}
    }
    // The anchors (a bit shorter), as a mask of pixels.
    let anchors: u32 = match subsets {
        2 => 1 | 1 << ANCHOR2[part],
        3 => 1 | 1 << ANCHOR3A[part] | 1 << ANCHOR3B[part],
        _ => 1,
    };
    // A set's indices: 63 bits at most (16 of 4 bits, one an anchor).
    let mut indices = |set: usize| {
        let bits = u32::from(ix.bits[set]);
        let (mut acc, mut at) = (0u64, 0);
        for (p, &v) in ix.ix[set].iter().enumerate() {
            let n = bits - (anchors >> p & 1);
            acc |= (u64::from(v as u16) & ((1 << n) - 1)) << at;
            at += n;
        }
        w.put(acc, at);
    };
    match mode {
        4 => {
            indices(1);
            indices(0);
        }
        5 => {
            indices(0);
            indices(1);
        }
        _ => indices(0),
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

/// A run of the public BC6H layout: `len` bits of channel `ch` (0-2; 3 is
/// the partition) of endpoint `ep`, from bit `first` up.
#[derive(Clone, Copy)]
struct Run {
    ch: u8,
    ep: u8,
    first: u8,
    len: u8,
}

const fn r(ch: u8, ep: u8, first: u8, len: u8) -> Run {
    Run { ch, ep, first, len }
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

fn bc6_index_bits(mode: u8) -> u8 {
    match mode {
        1..=10 => 3,
        11..=14 => 4,
        _ => 0,
    }
}

fn bc6<'a>(
    records: impl Iterator<Item = &'a [u8]>,
    out: impl Iterator<Item = &'a mut [u8]>,
    first: usize,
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
    let wide = |a: u8, b: u8| SPREAD[usize::from(a)] | SPREAD[usize::from(b)] << 1;
    for (k, (s, block)) in records.zip(out).enumerate() {
        let i = first + k;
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
        let mask = |sh: u32| 0xffffu16 << sh;
        for ((e, &r), res) in ep.e[0].iter_mut().zip(&r.e[0]).zip(e0) {
            *e = r.wrapping_add(res << shift[0]) & mask(shift[0]);
        }
        for (k, res) in [e1, e2, e3]
            .iter()
            .enumerate()
            .take(if two { 3 } else { 1 })
        {
            for c in 0..3 {
                ep.e[k + 1][c] =
                    r.e[k + 1][c].wrapping_add(res[c] << shift[1 + c]) & mask(shift[1 + c]);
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
        for k in 0..8 {
            let [v0, v1] = nibbles(s[22 + k], k < 6);
            cur[2 * k] = v0;
            cur[2 * k + 1] = v1;
        }
        add_indices(&cur, bits, &rx.ix, bc6_index_bits(rx.mode), &mut ix.ix);
        history[i % HISTORY] = (ep, ix);
        // Fields: the working value has its top bit flipped.
        let field = |k: usize, c: usize| {
            let sh = if k == 0 { shift[0] } else { shift[1 + c] };
            u64::from((ep.e[k][c] ^ 0x8000) >> sh)
        };
        let mut w = Bits::default();
        let (code, n) = BC6_CODE[usize::from(mode)];
        w.put(code, n);
        let part = s[31] & 31;
        for run in BC6_LAYOUT[usize::from(mode)] {
            if run.ch == 3 {
                w.put(part.into(), 5);
            } else {
                w.put(
                    field(run.ep.into(), run.ch.into()) >> run.first,
                    run.len.into(),
                );
            }
        }
        let anchors = 1u32 | if two { 1 << ANCHOR2[usize::from(part)] } else { 0 };
        // 63 bits at most (16 of 4 bits, one an anchor).
        let (mut acc, mut at) = (0u64, 0);
        for (p, &v) in ix.ix.iter().enumerate() {
            let n = u32::from(bits) - (anchors >> p & 1);
            let v = (v as u16).wrapping_add(1 << (bits - 1));
            acc |= (u64::from(v) & ((1 << n) - 1)) << at;
            at += n;
        }
        w.put(acc, at);
        block.copy_from_slice(&w.v.to_le_bytes());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_shipped_tables_parse() {
        assert!(super::Tables::builtin().is_ok());
    }

    use super::*;

    /// Tables we made: uniform models, identity ranks, a BC7 code per mode,
    /// empty dictionaries.
    fn tables() -> Vec<u8> {
        let mut t = Vec::new();
        for m in 0..MODELS {
            let g = m / 16;
            for b in 0..BUCKETS {
                let f: u16 = if b < g + 2 { 1 << (15 - g) } else { 0 };
                t.extend_from_slice(&f.to_le_bytes());
            }
        }
        t.extend((0..=255u8).map(|v| v & 0x77)); // rank1 (unused by the tests beyond 2-bit fields)
        t.extend(0..64u8); // rank3a
        t.extend(0..=255u8); // rank3c
        t.extend((0..64u8).map(|v| (v & 7) | (v >> 3) << 4)); // rank4: low 3 bits, next 3 bits
        t.extend(0..64u8); // rank5
        for code in 0..512u16 {
            // Code c: mode 6 (one subset), the only one the tests use.
            let ctrl: u16 = if code == 0 { 0x46 } else { 0 };
            t.extend_from_slice(&ctrl.to_le_bytes());
        }
        t.resize(TABLES_SIZE, 0);
        t
    }

    /// A lane's symbols as one fragment: uniform model, rANS from 2^24, no
    /// reset, so the lane keeps 2^24 when it ends.
    fn fragment(width: u8, symbols: &[u8]) -> Vec<u8> {
        let f = 1u32 << (15 - width);
        let mut x = LOW;
        let mut bytes = Vec::new();
        for &s in symbols.iter().rev() {
            let (freq, start) = if s == 0 {
                (f - 1, 1)
            } else {
                (f, u32::from(s) * f)
            };
            while x >= (freq << 16) {
                bytes.push(x as u8);
                x >>= 8;
            }
            x = ((x / freq) << 16) + x % freq + start;
        }
        bytes.extend_from_slice(&x.to_le_bytes());
        bytes.reverse();
        let mut out = vec![0];
        if bytes.len() > 256 {
            out[0] |= 0x20;
            let n = bytes.len() - 257;
            out.extend_from_slice(&[n as u8, (n >> 8) as u8]);
        } else {
            out.push((bytes.len() - 1) as u8);
        }
        out.extend(bytes);
        out
    }

    /// Interleaves per-lane fragments the way the decoder takes bytes. A lane
    /// that has finished still asks: a filler fragment (two payload bytes)
    /// brings its state to 2^24 with a byte latched, which parks it for good.
    fn stream(t: &Tables, widths: &[u8], per: usize, records: &[Vec<u8>]) -> Vec<u8> {
        let stride = widths.len() * per;
        let mut queues: Vec<std::collections::VecDeque<u8>> = (0..widths.len())
            .map(|j| {
                let syms: Vec<u8> = records
                    .iter()
                    .flat_map(|r| r[j * per..j * per + per].to_vec())
                    .collect();
                let mut bytes = fragment(widths[j], &syms);
                bytes.extend([0, 1, 0, 0]);
                bytes.into()
            })
            .collect();
        let mut out = Vec::new();
        let mut check = vec![0; records.len() * stride];
        let fetch = |j: usize| {
            let b = queues[j]
                .pop_front()
                .expect("a parked lane asked for input");
            out.push(b);
            Some(b)
        };
        lanes(t, widths, per, records.len(), fetch, &mut check).unwrap();
        assert_eq!(check, records.concat());
        out
    }

    const BC4_LANES: [u8; 12] = [7, 7, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5];

    fn zigzag(v: i32) -> u8 {
        if v >= 0 {
            (2 * v) as u8
        } else {
            (-2 * v - 1) as u8
        }
    }

    #[test]
    fn bc4_blocks_with_and_without_references() {
        let t = Tables::parse(&tables()).unwrap();
        // Block 0: endpoints 10, -3 (+128 stored), indices p -> p & 7.
        let mut b0 = vec![0, 0, zigzag(10), zigzag(-3)];
        b0.extend((0..8).map(|k| ((2 * k) & 7) | ((2 * k + 1) & 7) << 3));
        // Block 1 refers to block 0 for both: residual endpoints +1, +1; indices +1.
        let mut b1 = vec![0, 1, zigzag(1), zigzag(1)];
        b1.extend((0..8).map(|_| 1 | 1 << 3));
        let src = stream(&t, &BC4_LANES, 1, &[b0, b1]);
        let mut dst = [0u8; 16];
        decode(4, &src, &mut dst, &t).unwrap();
        let block = |e0: u8, e1: u8, ix: &dyn Fn(usize) -> usize| {
            let bits = (0..16).fold(0u64, |a, p| a | BC4_CODE[ix(p)] << (16 + 3 * p));
            (u64::from(e0) | u64::from(e1) << 8 | bits).to_le_bytes()
        };
        assert_eq!(dst[..8], block(138, 125, &|p| p & 7));
        assert_eq!(dst[8..], block(139, 126, &|p| (p + 1) & 7));
    }

    #[test]
    fn lanes_take_bytes_in_schedule_order_and_long_fragments() {
        let t = Tables::parse(&tables()).unwrap();
        // Many blocks: long fragments (over 256 payload bytes) on the wide lanes.
        let records: Vec<Vec<u8>> = (0..400u32)
            .map(|i| {
                let mut r = vec![0, 0, (i * 7) as u8, (i * 13) as u8];
                r.extend((0..8).map(|k| ((i + k) * 5 % 64) as u8));
                r
            })
            .collect();
        let src = stream(&t, &BC4_LANES, 1, &records);
        let mut got = vec![0u8; records.len() * 12];
        let mut next = src.iter().copied();
        lanes(&t, &BC4_LANES, 1, records.len(), |_| next.next(), &mut got).unwrap();
        assert_eq!(got, records.concat());
    }

    #[test]
    fn bc7_mode6_block() {
        let t = Tables::parse(&tables()).unwrap();
        // Control code 0 -> mode 6; endpoints R 8 bits (p-bit low), G B A 7 bits.
        let mut s = vec![0u8; 32];
        s[4] = zigzag(0x55); // R0 = 0x55: field 0x2a, p-bit 1
        s[5] = zigzag(-1); // R1 = 0xff (8 bits)
        s[6] = zigzag(3);
        s[10] = zigzag(0x7f >> 1);
        let src = stream(
            &t,
            &[3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4],
            2,
            &[s],
        );
        let mut dst = [0u8; 16];
        decode(7, &src, &mut dst, &t).unwrap();
        let mut w = Bits::default();
        w.put(1 << 6, 7);
        for (v, n) in [
            (0x2a, 7),
            (0x7f, 7),
            (3, 7),
            (0, 7),
            (0, 7),
            (0, 7),
            (0x3f, 7),
            (0, 7),
        ] {
            w.put(v, n);
        }
        w.put(1, 1);
        w.put(1, 1);
        assert_eq!(dst, w.v.to_le_bytes());
    }

    const BC7_LANES: [u8; 16] = [3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4];

    /// Our synthetic tables with control code 0 meaning `ctrl`.
    fn tables_with_ctrl(ctrl: u16) -> Tables {
        const CTRL7: usize = MODELS * BUCKETS * 2 + 256 + 64 + 256 + 64 + 64;
        let mut raw = tables();
        raw[CTRL7..CTRL7 + 2].copy_from_slice(&ctrl.to_le_bytes());
        Tables::parse(&raw).unwrap()
    }

    fn bc7_block(ctrl: u16, record: &[u8]) -> [u8; 16] {
        let t = tables_with_ctrl(ctrl);
        let src = stream(&t, &BC7_LANES, 2, std::slice::from_ref(&record.to_vec()));
        let mut dst = [0u8; 16];
        decode(7, &src, &mut dst, &t).unwrap();
        dst
    }

    /// Control bits 3-4 are the rotation only in modes 4 and 5 (BC7 spec):
    /// in the other modes a block with them set is the block without them,
    /// and in modes 4 and 5 the rotated channel's endpoints take the alpha
    /// field (and alpha the channel's), at the field's width.
    #[test]
    fn bc7_rotation_only_in_modes_4_and_5() {
        let mut record = random_records(&BC7_LANES, 2, 1, true).remove(0);
        record[..4].fill(0);
        // Mode 6 with rotation bits: the spec block of `bc7_mode6_block`.
        let mut s = vec![0u8; 32];
        s[4] = zigzag(0x55);
        s[5] = zigzag(-1);
        s[6] = zigzag(3);
        s[10] = zigzag(0x7f >> 1);
        let mut w = Bits::default();
        w.put(1 << 6, 7);
        for (v, n) in [(0x2a, 7), (0x7f, 7), (3, 7), (0, 7), (0, 7), (0, 7), (0x3f, 7), (0, 7)] {
            w.put(v, n);
        }
        w.put(1, 1);
        w.put(1, 1);
        for rot in 1..4u16 {
            assert_eq!(bc7_block(0x46 | rot << 3, &s), w.v.to_le_bytes(), "mode 6, rotation {rot}");
        }
        // Modes 0-3 and 7 (subsets in bits 6-7): the bits change nothing.
        for (mode, subsets) in [(0u16, 3u16), (1, 2), (2, 3), (3, 2), (7, 2)] {
            let ctrl = subsets << 6 | mode | 5 << 8;
            let plain = bc7_block(ctrl, &record);
            for rot in 1..4u16 {
                assert_eq!(bc7_block(ctrl | rot << 3, &record), plain, "mode {mode}, rotation {rot}");
            }
        }
        // Mode 5, one subset: colour 7 bits, alpha 8, no p-bits; 2-bit
        // indices for both sets (all 0 here). Endpoints R0 R1 G0 G1 B0 B1 A0 A1.
        let ends = [0x11u8, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x08];
        let mut s = vec![0u8; 32];
        for (k, &v) in ends.iter().enumerate() {
            s[4 + k] = zigzag(i32::from(v));
        }
        for rot in 0..4usize {
            // The spec's fields: R G B (7 bits each) then A (8), after which
            // the decoder swaps A with channel rot - 1. So the A field holds
            // that channel, and the channel's field holds alpha.
            let mut fields = [0usize, 1, 2, 3];
            if rot != 0 {
                fields.swap(3, rot - 1);
            }
            let mut w = Bits::default();
            w.put(1 << 5, 6);
            w.put(rot as u64, 2);
            for (slot, &ch) in fields.iter().enumerate() {
                let bits = if slot == 3 { 8 } else { 7 };
                for e in 0..2 {
                    let v = u64::from(ends[2 * ch + e]);
                    w.put(v & ((1 << bits) - 1), bits);
                }
            }
            let ctrl = 1 << 6 | 5 | (rot as u16) << 3;
            assert_eq!(bc7_block(ctrl, &s), w.v.to_le_bytes(), "mode 5, rotation {rot}");
        }
    }

    #[test]
    fn malformed_input_is_an_error() {
        let t = Tables::parse(&tables()).unwrap();
        let records: Vec<Vec<u8>> = (0..64u8)
            .map(|i| vec![0, 0, i, i, 1, 2, 3, 4, 5, 6, 7, 8])
            .collect();
        let src = stream(&t, &BC4_LANES, 1, &records);
        let mut dst = vec![0u8; 64 * 8];
        decode(4, &src, &mut dst, &t).unwrap();
        // Truncated.
        assert!(decode(4, &src[..src.len() / 2], &mut dst, &t).is_err());
        // Headers promising more payload than the stream holds. (Other corrupt
        // headers decode to garbage: the format has no redundancy.)
        let headers = [[0x30; 8], [0xff; 8]].concat();
        assert!(decode(4, &headers, &mut dst[..8], &t).is_err());
        assert!(decode(4, &[], &mut dst, &t).is_err());
        // Destination not a whole number of blocks, empty, more blocks than coded.
        assert!(decode(4, &src, &mut dst[..12], &t).is_err());
        assert!(decode(4, &src, &mut [], &t).is_err());
        assert!(decode(4, &src, &mut vec![0u8; 65 * 8], &t).is_err());
        // Unsupported formats, bad tables.
        assert!(decode(2, &src, &mut dst, &t).is_err());
        assert!(Tables::parse(&[0; 16]).is_err());
        let mut no_tiling = tables();
        no_tiling[0] = 1;
        assert!(Tables::parse(&no_tiling).is_err());
    }

    #[test]
    fn noise_never_panics() {
        let t = Tables::parse(&tables()).unwrap();
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        for round in 0..300 {
            let len = round * 7 % 900;
            let src: Vec<u8> = (0..len)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    seed as u8
                })
                .collect();
            for bc in [1, 3, 4, 5, 6, 7] {
                let mut dst = vec![0u8; 16 * (1 + round % 40)];
                let _ = decode(bc, &src, &mut dst, &t);
            }
        }
    }

    /// The window table finds the bucket a scan of the starts finds, for
    /// every slot of every model, in the shipped tables and in ours (whose
    /// buckets are wide) and in tables whose buckets are one slot wide.
    #[test]
    fn bucket_lookup_matches_a_scan_of_the_starts() {
        let mut narrow = tables();
        for m in 0..MODELS {
            // Buckets 1.. of one slot each where they fit; bucket 0 takes the rest.
            let used = m / 16 + 2;
            let rest = (1u32 << 16) - (1..used).map(|b| 1u32 << (b - 1)).sum::<u32>();
            for b in 0..used {
                let f = if b == 0 { rest } else { 1 };
                narrow[(m * BUCKETS + b) * 2..][..2].copy_from_slice(&(f as u16).to_le_bytes());
            }
        }
        for t in [
            Tables::builtin().unwrap(),
            Tables::parse(&tables()).unwrap(),
            Tables::parse(&narrow).unwrap(),
        ] {
            for model in 0..MODELS as u8 {
                let start = &t.start[usize::from(model)];
                for slot in 0..1u32 << 16 {
                    let scan = start[1..].iter().filter(|&&s| s <= slot).count();
                    assert_eq!(
                        bucket_of(&t, model, slot),
                        scan,
                        "model {model} slot {slot}"
                    );
                }
            }
        }
    }

    /// One rANS decode as first written: scan for the bucket, divide for the
    /// symbol, rebuild its frequency and start from the symbol.
    fn reference_decode(t: &Tables, model: u8, x: u32) -> (u8, u32) {
        let (freq, start) = (&t.freq[usize::from(model)], &t.start[usize::from(model)]);
        let slot = x & 0xffff;
        let b = start[1..BUCKETS].iter().filter(|&&s| s <= slot).count();
        let sym = match b {
            0 => 0,
            1 => 1,
            _ => (1u32 << (b - 1)) + (slot - start[b]) / freq[b],
        } as u8;
        let (f, c) = if sym == 0 {
            (freq[0] - 1, 1)
        } else {
            let k = (8 - sym.leading_zeros()) as usize;
            let f = freq[k];
            (
                f,
                ((u32::from(sym) - (1 << (k - 1))) * f + start[k]) & 0xffff,
            )
        };
        (
            sym,
            (x >> 16).wrapping_mul(f).wrapping_sub(c).wrapping_add(slot),
        )
    }

    /// A payload step decodes the symbol and state the first version did, for
    /// every model and slot of the shipped tables and ours, at assorted states.
    #[test]
    fn payload_step_matches_the_reference_decode() {
        for t in [
            Tables::builtin().unwrap(),
            Tables::parse(&tables()).unwrap(),
        ] {
            for model in 0..MODELS as u8 {
                for high in [0x100u32, 0x1234, 0xffff] {
                    for slot in 0..1u32 << 16 {
                        let x = high << 16 | slot;
                        if x <= LOW {
                            continue;
                        }
                        let mut lane = Lane {
                            phase: 3,
                            model,
                            x,
                            left: 1,
                            ..Default::default()
                        };
                        lane.step(&t).unwrap();
                        let (sym, next) = reference_decode(&t, model, x);
                        assert_eq!(
                            (lane.out, lane.x),
                            (Some(sym), next),
                            "model {model} x {x:#x}"
                        );
                    }
                }
            }
        }
    }

    /// Pseudo-random records that fit each lane's alphabet; BC7 keeps control
    /// code 0 (mode 6), the only one the synthetic tables define.
    fn random_records(widths: &[u8], per: usize, blocks: usize, bc7: bool) -> Vec<Vec<u8>> {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        (0..blocks)
            .map(|_| {
                let mut r: Vec<u8> = (0..widths.len() * per)
                    .map(|k| {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        let alphabet = 1u32 << (widths[k / per] + 1);
                        (seed as u32 % alphabet) as u8
                    })
                    .collect();
                if bc7 {
                    r[30] = 0;
                    r[31] = 0;
                }
                r
            })
            .collect()
    }

    /// The fast paths decode exactly what one lane step at a time does, on
    /// every format's lane layout, with short and long fragments.
    #[test]
    fn every_layout_round_trips_through_the_lanes() {
        let t = Tables::parse(&tables()).unwrap();
        let layouts: [(&[u8], usize); 6] = [
            (&[7, 7, 4, 5, 4, 4, 5, 4, 7, 7, 7, 7], 1),
            (&[3, 3, 7, 5, 5, 5, 5, 4, 5, 4, 7, 7], 2),
            (&BC4_LANES, 1),
            (&[3, 3, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5], 2),
            (&[3, 3, 7, 7, 7, 4, 4, 4, 5, 5, 5, 7, 7, 7, 7, 4], 2),
            (&[3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4], 2),
        ];
        for (widths, per) in layouts {
            for blocks in [1, 2, 17, 300, 1000] {
                let records = random_records(widths, per, blocks, false);
                let src = stream(&t, widths, per, &records);
                let mut got = vec![0u8; records.concat().len()];
                let mut next = src.iter().copied();
                lanes(&t, widths, per, blocks, |_| next.next(), &mut got).unwrap();
                assert_eq!(got, records.concat(), "{widths:?} x{per}, {blocks} blocks");
            }
        }
    }

    /// Decode throughput on synthetic streams (no game data):
    /// `cargo test --release -p victory-formats bcpack_throughput -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark"]
    fn bcpack_throughput() {
        let t = Tables::parse(&tables()).unwrap();
        let cases: [(u8, &[u8], usize, usize); 3] = [
            (1, &[7, 7, 4, 5, 4, 4, 5, 4, 7, 7, 7, 7], 1, 8),
            (4, &BC4_LANES, 1, 8),
            (7, &[3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4], 2, 16),
        ];
        for (bc, widths, per, block) in cases {
            // One fragment per lane holds at most 65792 bytes.
            let blocks = 1 << 14;
            let records = random_records(widths, per, blocks, bc == 7);
            let src = stream(&t, widths, per, &records);
            let mut dst = vec![0u8; blocks * block];
            decode(bc, &src, &mut dst, &t).unwrap();
            let runs = 40;
            let started = std::time::Instant::now();
            for _ in 0..runs {
                decode(bc, std::hint::black_box(&src), &mut dst, &t).unwrap();
            }
            let secs = started.elapsed().as_secs_f64() / f64::from(runs);
            println!(
                "BC{bc}: {blocks} blocks, {:.1} MB out/s, {:.1} ns/block",
                (blocks * block) as f64 / secs / 1e6,
                secs * 1e9 / blocks as f64
            );
        }
    }

    /// Of the throughput above, the lanes' share (the rANS decode alone):
    /// `cargo test --release -p victory-formats bcpack_lanes_share -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark"]
    fn bcpack_lanes_share() {
        let t = Tables::parse(&tables()).unwrap();
        let cases: [(u8, &[u8], usize, usize); 3] = [
            (1, &[7, 7, 4, 5, 4, 4, 5, 4, 7, 7, 7, 7], 1, 8),
            (4, &BC4_LANES, 1, 8),
            (7, &[3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4], 2, 16),
        ];
        for (bc, widths, per, block) in cases {
            let blocks = 1 << 14;
            let records = random_records(widths, per, blocks, bc == 7);
            let src = stream(&t, widths, per, &records);
            let mut dst = vec![0u8; blocks * block];
            let mut got = vec![0u8; records.concat().len()];
            let runs = 40;
            let started = std::time::Instant::now();
            for _ in 0..runs {
                let mut next = std::hint::black_box(&src).iter().copied();
                lanes(&t, widths, per, blocks, |_| next.next(), &mut got).unwrap();
            }
            let lanes_s = started.elapsed().as_secs_f64() / f64::from(runs);
            let started = std::time::Instant::now();
            for _ in 0..runs {
                decode(bc, std::hint::black_box(&src), &mut dst, &t).unwrap();
            }
            let all_s = started.elapsed().as_secs_f64() / f64::from(runs);
            println!(
                "BC{bc}: lanes {:.1} ns/block of {:.1} ({:.0} %)",
                lanes_s * 1e9 / blocks as f64,
                all_s * 1e9 / blocks as f64,
                100.0 * lanes_s / all_s
            );
        }
    }

    /// The lane layouts per format: (BC number, widths, symbols per block,
    /// block bytes), as `decode` has them.
    const LAYOUTS: [(u8, &[u8], usize, usize); 6] = [
        (1, &[7, 7, 4, 5, 4, 4, 5, 4, 7, 7, 7, 7], 1, 8),
        (3, &[3, 3, 7, 5, 5, 5, 5, 4, 5, 4, 7, 7], 2, 16),
        (4, &BC4_LANES, 1, 8),
        (5, &[3, 3, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5], 2, 16),
        (6, &[3, 3, 7, 7, 7, 4, 4, 4, 5, 5, 5, 7, 7, 7, 7, 4], 2, 16),
        (7, &BC7_LANES, 2, 16),
    ];

    /// xorshift64.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    /// The symbol owning `slot` (1..65536) in model `m`.
    fn symbol_at(t: &Tables, m: usize, slot: u32) -> u8 {
        let b = t.start[m][1..BUCKETS].iter().filter(|&&s| s <= slot).count();
        if b == 0 { 0 } else { ((1u32 << (b - 1)) + (slot - t.start[m][b]) / t.freq[m][b]) as u8 }
    }

    /// rANS-encodes `symbols` with model `m`: the payload a lane reads from
    /// state 0 on, ending at 2^24. None if a symbol has no slots in the model
    /// or a state of exactly 2^24 falls inside (the lane would stop there).
    fn payload(t: &Tables, m: usize, symbols: &[u8]) -> Option<Vec<u8>> {
        let mut x = LOW;
        let mut bytes = Vec::new();
        for &s in symbols.iter().rev() {
            let (f, c) = if s == 0 {
                (t.freq[m][0] - 1, 1)
            } else {
                let k = (8 - s.leading_zeros()) as usize;
                if k >= m / 16 + 2 {
                    return None;
                }
                (t.freq[m][k], t.start[m][k] + (u32::from(s) - (1 << (k - 1))) * t.freq[m][k])
            };
            if f == 0 {
                return None;
            }
            while u64::from(x) >= u64::from(f) << 16 {
                bytes.push(x as u8);
                x >>= 8;
            }
            x = ((x / f) << 16) + x % f + c;
            if x == LOW {
                return None;
            }
        }
        bytes.extend_from_slice(&x.to_le_bytes());
        bytes.reverse();
        Some(bytes)
    }

    /// One fragment: header (model, reset), length, payload.
    fn framed(header: u8, payload: &[u8]) -> Vec<u8> {
        let n = payload.len();
        assert!((1..=65792).contains(&n));
        let mut out = if n > 256 {
            vec![header | 0x20, (n - 257) as u8, ((n - 257) >> 8) as u8]
        } else {
            vec![header, (n - 1) as u8]
        };
        out.extend_from_slice(payload);
        out
    }

    /// A lane's input: its symbols cut into fragments of 1 to `longest`
    /// symbols, each with a model of its own (shrunk alphabets too, unless
    /// `full`), drawn from that model's distribution unless `fixed` gives
    /// them; every fragment but the last resets the state. Then the filler
    /// that parks the lane.
    fn lane_input(
        t: &Tables,
        width: u8,
        count: usize,
        longest: usize,
        fixed: Option<&[u8]>,
        full: bool,
        rng: &mut Rng,
    ) -> Vec<u8> {
        let (mut bytes, mut done) = (Vec::new(), 0);
        while done < count {
            let n = (1 + rng.below(longest as u64) as usize).min(count - done);
            let last = done + n == count;
            let mut tries = 0;
            let (header, frag) = loop {
                tries += 1;
                assert!(tries < 1000, "no model encodes the fragment");
                let shrink = if full { 0 } else { rng.below(4) as u8 };
                let shape = rng.below(16) as u8;
                let m = usize::from(width - shrink) * 16 + usize::from(shape);
                let syms: Vec<u8> = match fixed {
                    Some(f) => f[done..done + n].to_vec(),
                    None => (0..n).map(|_| symbol_at(t, m, 1 + rng.below(65535) as u32)).collect(),
                };
                let header = shrink << 6 | if last { 0 } else { 0x10 } | shape;
                if let Some(p) = payload(t, m, &syms).filter(|p| p.len() <= 65792) {
                    break (header, p);
                }
            };
            bytes.extend(framed(header, &frag));
            done += n;
        }
        bytes.extend([0, 1, 0, 0]);
        bytes
    }

    /// Interleaves per-lane inputs the way the reference takes bytes;
    /// returns the stream and the records it decodes to.
    fn interleave(t: &Tables, widths: &[u8], per: usize, blocks: usize, inputs: Vec<Vec<u8>>) -> (Vec<u8>, Vec<u8>) {
        let mut queues: Vec<std::collections::VecDeque<u8>> = inputs.into_iter().map(Into::into).collect();
        let mut out = Vec::new();
        let mut records = vec![0; blocks * widths.len() * per];
        let fetch = |j: usize| {
            let b = queues[j].pop_front().expect("a parked lane asked for input");
            out.push(b);
            Some(b)
        };
        lanes(t, widths, per, blocks, fetch, &mut records).unwrap();
        (out, records)
    }

    /// A stream of `blocks` blocks of format `bc` against `t`: symbols from
    /// the models (BC6H modes and BC7 control codes valid, so the whole
    /// decode runs), fragments of up to `longest` symbols. Returns the
    /// stream and its records.
    fn synthetic_stream(t: &Tables, bc: u8, blocks: usize, longest: usize, seed: u64) -> (Vec<u8>, Vec<u8>) {
        let (_, widths, per, _) = LAYOUTS.iter().copied().find(|l| l.0 == bc).unwrap();
        let mut rng = Rng(seed | 1);
        let count = blocks * per;
        let valid: Vec<usize> = (0..512).filter(|&c| t.ctrl7[c] != 0).collect();
        let inputs = (0..widths.len())
            .map(|j| {
                // Lane 15 carries the BC6H mode / BC7 control code.
                let fixed: Option<Vec<u8>> = match (bc, j) {
                    (6, 15) => Some(
                        (0..count)
                            .map(|k| if k % 2 == 0 { rng.below(14) } else { rng.below(32) } as u8)
                            .collect(),
                    ),
                    (7, 15) => {
                        let codes: Vec<usize> =
                            (0..blocks).map(|_| valid[rng.below(valid.len() as u64) as usize]).collect();
                        Some(
                            (0..count)
                                .map(|k| if k % 2 == 0 { codes[k / 2] & 31 } else { codes[k / 2] >> 5 } as u8)
                                .collect(),
                        )
                    }
                    _ => None,
                };
                lane_input(t, widths[j], count, longest, fixed.as_deref(), fixed.is_some(), &mut rng)
            })
            .collect();
        interleave(t, widths, per, blocks, inputs)
    }

    /// Every path this CPU runs.
    fn paths() -> Vec<Path> {
        Path::ALL.into_iter().filter(|p| p.available()).collect()
    }

    /// Every path decodes the lanes, and the blocks, as the reference does:
    /// every format, the shipped tables and ours, 1 to 3000 blocks, fragments
    /// of 1 symbol (a header every few rounds) to thousands.
    #[test]
    fn every_path_matches_the_reference() {
        let ours = Tables::parse(&tables()).unwrap();
        let shipped = Tables::builtin().unwrap();
        let mut seed = 1;
        for (bc, widths, per, block) in LAYOUTS {
            for t in [&shipped, &ours] {
                for blocks in [1, 2, 3, 5, 17, 64, 300, 3000] {
                    for longest in [1, 3, 40, 700, 6000] {
                        seed += 1;
                        let (src, records) = synthetic_stream(t, bc, blocks, longest, seed);
                        let mut want = vec![0u8; blocks * block];
                        decode_with(Path::Reference, bc, &src, &mut want, t).unwrap();
                        for path in paths() {
                            let mut got = vec![0u8; records.len()];
                            lanes_of(path, t, widths, per, blocks, &src, &mut got).unwrap();
                            assert!(got == records, "{path:?} BC{bc} {blocks} blocks, fragments to {longest}: lanes");
                            for (chunk, split) in [(0, 0), (1, 0), (7, 0), (64, 0), (CHUNK, 0), (5, 1), (64, 1)] {
                                let mut out = vec![0u8; blocks * block];
                                decode_with(Settings { path, chunk, split, on_helper: None }, bc, &src, &mut out, t).unwrap();
                                assert!(out == want, "{path:?} BC{bc} {blocks} blocks, fragments to {longest}, chunks of {chunk}");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn decoded_blocks_survive_a_complete_tiled_array_mip_chain() {
        use crate::texture::{Dimension, Swizzle, Texture, TextureDesc};

        const WIDTH: u32 = 65;
        const HEIGHT: u32 = 35;
        const MIPS: u32 = 7;
        const SLICES: u32 = 6;
        const GUARD: u8 = 0xcc;

        let tables = Tables::builtin().unwrap();
        for (bc, dxgi, block_bytes) in [
            (1, 71, 8),
            (3, 78, 16),
            (4, 80, 8),
            (5, 83, 16),
            (6, 95, 16),
            (7, 99, 16),
        ] {
            let texture = Texture::new(&TextureDesc {
                dimension: Dimension::Tex2d,
                width: WIDTH,
                height: HEIGHT,
                depth_or_array: SLICES,
                mips: 0,
                format: dxgi,
                samples: 1,
                swizzle: Swizzle::SW_4KB_S,
            })
            .unwrap();
            let layout = &texture.planes[0].layout;
            assert_eq!(layout.mips.len(), MIPS as usize);
            assert!(layout.first_tail_mip > 0 && layout.first_tail_mip < MIPS);
            let subresources: Vec<(u32, u32, usize, usize)> = (0..SLICES)
                .flat_map(|slice| {
                    (0..MIPS).map(move |mip| {
                        let columns = ((WIDTH >> mip).max(1) as usize).div_ceil(4);
                        let rows = ((HEIGHT >> mip).max(1) as usize).div_ceil(4);
                        (slice, mip, columns * block_bytes, rows)
                    })
                })
                .collect();
            let byte_count: usize = subresources.iter().map(|&(_, _, row, rows)| row * rows).sum();
            let (packed, _) = synthetic_stream(&tables, bc, byte_count / block_bytes, 40, 371);
            let mut reference = vec![0; byte_count];
            decode_with(Path::Reference, bc, &packed, &mut reference, &tables).unwrap();
            let mut guarded = vec![GUARD; byte_count + 6];
            let (before, output_and_after) = guarded.split_at_mut(3);
            let (decoded, after) = output_and_after.split_at_mut(byte_count);
            let settings = Settings { chunk: 7, split: 1, ..Settings::best() };
            decode_with(settings, bc, &packed, decoded, &tables).unwrap();
            assert_eq!(before, &[GUARD; 3]);
            assert_eq!(after, &[GUARD; 3]);

            let mut tiled = vec![GUARD; layout.size as usize];
            let mut offset = 0;
            for &(slice, mip, row_bytes, rows) in &subresources {
                let end = offset + row_bytes * rows;
                layout.tile(&mut tiled, mip, slice, &decoded[offset..end], row_bytes, 0).unwrap();
                offset = end;
            }
            // Read after every mip and slice has been written, so overlap
            // between subresources cannot pass by immediately reading back.
            for &(slice, mip, row_bytes, rows) in subresources.iter().rev() {
                let row_pitch = row_bytes.next_multiple_of(256);
                let mut linear = vec![GUARD; (rows - 1) * row_pitch + row_bytes];
                offset -= row_bytes * rows;
                let mut expected = linear.clone();
                for row in 0..rows {
                    let start = offset + row * row_bytes;
                    expected[row * row_pitch..][..row_bytes]
                        .copy_from_slice(&reference[start..start + row_bytes]);
                }
                layout.detile(&tiled, mip, slice, &mut linear, row_pitch, 0).unwrap();
                assert_eq!(linear, expected, "BC{bc}, slice {slice}, mip {mip}");
            }
        }
    }

    /// The block stage gives the bytes and errors of the one first written
    /// (`blocks_reference`), for records of every format: random within the
    /// lanes' alphabets (BC6H modes and BC7 control codes mostly valid, some
    /// not), runs that refer back and into the dictionaries, shipped tables
    /// and ours.
    #[test]
    fn blocks_match_the_first_version() {
        let ours = Tables::parse(&tables()).unwrap();
        let shipped = Tables::builtin().unwrap();
        let mut rng = Rng(0x0dd_ba11_cafe_f00d);
        for (bc, widths, per, block) in LAYOUTS {
            for t in [&shipped, &ours] {
                let valid: Vec<usize> = (0..512).filter(|&c| t.ctrl7[c] != 0).collect();
                for round in 0..60 {
                    let blocks = 1 + rng.below(if round < 30 { 8 } else { 700 }) as usize;
                    let mut records: Vec<u8> = (0..blocks * widths.len() * per)
                        .map(|k| rng.below(1 << (widths[k % (widths.len() * per) / per] + 1)) as u8)
                        .collect();
                    for r in records.chunks_exact_mut(widths.len() * per) {
                        let fix = rng.below(200) != 0;
                        // Small back references now and then.
                        if rng.below(3) == 0 {
                            r[0] &= 3;
                            r[1] &= 3;
                        }
                        if bc == 6 && fix {
                            r[30] = rng.below(14) as u8;
                        }
                        if bc == 7 && fix {
                            let c = valid[rng.below(valid.len() as u64) as usize];
                            (r[30], r[31]) = ((c & 31) as u8, (c >> 5) as u8);
                        }
                    }
                    let mut want = vec![0u8; blocks * block];
                    let w = blocks_reference::unpack_blocks(bc, &records, &mut want, t);
                    let mut got = vec![0u8; blocks * block];
                    let g = unpack_blocks(bc, &records, &mut got, t);
                    assert_eq!(g, w, "BC{bc} round {round}");
                    if w.is_ok() {
                        assert!(got == want, "BC{bc} round {round}");
                    }
                }
            }
        }
    }

    /// Corrupt and cut streams: every path fails where the reference fails
    /// and otherwise gives its bytes (noise, valid streams cut anywhere,
    /// single flipped bytes, more blocks asked than coded).
    #[test]
    fn every_path_fails_alike() {
        let t = Tables::builtin().unwrap();
        let mut rng = Rng(0x1234_5678_9abc_def1);
        let check = |bc: u8, src: &[u8], blocks: usize, what: &str| {
            let block = if matches!(bc, 1 | 4) { 8 } else { 16 };
            let mut want = vec![0u8; blocks * block];
            let r = decode_with(Path::Reference, bc, src, &mut want, &t);
            for path in paths() {
                let mut got = vec![0u8; blocks * block];
                let g = decode_with(path, bc, src, &mut got, &t);
                assert_eq!(g, r, "{path:?} BC{bc} {what}");
                if r.is_ok() {
                    assert!(got == want, "{path:?} BC{bc} {what}");
                }
            }
            // In small chunks a block error can come before a lane error in
            // a later chunk (the message differs, not whether it fails); the
            // split over two threads fails as one thread does in the same
            // chunks.
            let chunked = Settings { path: Path::Reference, chunk: 8, split: 0, on_helper: None };
            let mut alone = vec![0u8; blocks * block];
            let c = decode_with(chunked, bc, src, &mut alone, &t);
            assert_eq!(c.is_ok(), r.is_ok(), "chunks of 8, BC{bc} {what}");
            let mut got = vec![0u8; blocks * block];
            let g = decode_with(Settings { path: Path::best(), chunk: 8, split: 1, on_helper: None }, bc, src, &mut got, &t);
            assert_eq!(g, c, "split, BC{bc} {what}");
            if r.is_ok() {
                assert!(alone == want && got == want, "chunks of 8, BC{bc} {what}");
            }
        };
        for (bc, _, _, _) in LAYOUTS {
            for round in 0..40 {
                let noise: Vec<u8> = (0..rng.below(3000)).map(|_| rng.next() as u8).collect();
                check(bc, &noise, 1 + rng.below(200) as usize, "noise");
                let blocks = 1 + rng.below(400) as usize;
                let (src, _) = synthetic_stream(&t, bc, blocks, 1 + rng.below(500) as usize, rng.next());
                let cut = rng.below(src.len() as u64) as usize;
                check(bc, &src[..cut], blocks, "cut");
                let mut flipped = src.clone();
                let at = rng.below(src.len() as u64) as usize;
                flipped[at] ^= 1 << rng.below(8);
                check(bc, &flipped, blocks, "flipped");
                check(bc, &src, blocks + 1 + round % 3, "more blocks");
            }
        }
    }

    /// Per path, format and stage, single thread, on synthetic streams
    /// against the shipped tables (no game data):
    /// `cargo test --release -p victory-formats bcpack_paths_bench -- --ignored --nocapture`
    /// (`VICTORY_BENCH_FRAGMENT`: the longest fragment in symbols, 2000;
    /// `VICTORY_BENCH_BC`: one format only).
    #[test]
    #[ignore = "benchmark"]
    fn bcpack_paths_bench() {
        let t = Tables::builtin().unwrap();
        let longest = std::env::var("VICTORY_BENCH_FRAGMENT").ok().and_then(|v| v.parse().ok()).unwrap_or(2000);
        let only: Option<u8> = std::env::var("VICTORY_BENCH_BC").ok().and_then(|v| v.parse().ok());
        for (bc, widths, per, block) in LAYOUTS {
            if only.is_some_and(|o| o != bc) {
                continue;
            }
            let blocks = 1 << 15;
            let (src, records) = synthetic_stream(&t, bc, blocks, longest, 7 + u64::from(bc));
            let mut dst = vec![0u8; blocks * block];
            let mut got = vec![0u8; records.len()];
            let mb = (blocks * block) as f64 / 1e6;
            let time = |f: &mut dyn FnMut()| {
                f();
                let mut best = f64::MAX;
                for _ in 0..9 {
                    let started = std::time::Instant::now();
                    for _ in 0..4 {
                        f();
                    }
                    best = best.min(started.elapsed().as_secs_f64() / 4.0);
                }
                best
            };
            let bits = src.len() as f64 * 8.0 / records.len() as f64;
            let mut line = format!("BC{bc} ({bits:.2} bits/symbol):");
            for path in paths() {
                let lanes_s = time(&mut || {
                    lanes_of(path, &t, widths, per, blocks, std::hint::black_box(&src), &mut got).unwrap()
                });
                let all_s = time(&mut || decode_with(path, bc, std::hint::black_box(&src), &mut dst, &t).unwrap());
                line += &format!("\n  {path:?}: {:.0} MB/s (lanes {:.0})", mb / all_s, mb / lanes_s);
            }
            let blocks_s = time(&mut || unpack_blocks(bc, std::hint::black_box(&records), &mut dst, &t).unwrap());
            line += &format!("\n  blocks alone: {:.0} MB/s\n  chunks ({:?}):", mb / blocks_s, Path::best());
            for chunk in [0, 32, 128, 256, 512, 1024, 2048, 8192] {
                let settings = Settings { chunk, split: 0, ..Settings::best() };
                let s = time(&mut || decode_with(settings, bc, std::hint::black_box(&src), &mut dst, &t).unwrap());
                line += &format!(" {chunk}: {:.0}", mb / s);
            }
            // Two threads, by request size (blocks), against one.
            line += "
  split over two threads, by request size (blocks: one thread / two):";
            for size in [1024, 4096, 16384, 32768] {
                let n = size * block;
                let one = Settings { split: 0, ..Settings::best() };
                let two = Settings { split: 1, ..Settings::best() };
                let a = time(&mut || decode_with(one, bc, std::hint::black_box(&src), &mut dst[..n], &t).unwrap());
                let b = time(&mut || decode_with(two, bc, std::hint::black_box(&src), &mut dst[..n], &t).unwrap());
                line += &format!(" {size}: {:.0} / {:.0} MB/s", n as f64 / a / 1e6, n as f64 / b / 1e6);
            }
            println!("{line}");
        }
    }

    /// Many requests at once, as the DirectStorage workers run them: per
    /// thread count, all the threads' output and each request's time
    /// (BC7 and BC1, requests of 64 KiB and 1 MiB, no split):
    /// `cargo test --release -p victory-formats bcpack_threads_bench -- --ignored --nocapture`
    #[test]
    #[ignore = "benchmark"]
    fn bcpack_threads_bench() {
        let t = Tables::builtin().unwrap();
        for (bc, block) in [(7u8, 16usize), (1, 8)] {
            for size in [64usize << 10, 1 << 20] {
                let blocks = size / block;
                let (src, _) = synthetic_stream(&t, bc, blocks, 2000, 99);
                let settings = Settings { split: 0, ..Settings::best() };
                let mut line = format!("BC{bc}, {} KiB requests:", size >> 10);
                for threads in [1, 2, 4, 8, 12, 16, 20, 24, 32] {
                    let go = std::time::Instant::now();
                    let until = go + std::time::Duration::from_millis(700);
                    let done = std::sync::atomic::AtomicUsize::new(0);
                    std::thread::scope(|s| {
                        for _ in 0..threads {
                            s.spawn(|| {
                                let mut dst = vec![0u8; size];
                                while std::time::Instant::now() < until {
                                    decode_with(settings, bc, &src, &mut dst, &t).unwrap();
                                    done.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                }
                            });
                        }
                    });
                    let secs = go.elapsed().as_secs_f64();
                    let n = done.into_inner();
                    line += &format!(
                        "\n  {threads:2} threads: {:5.0} MB/s in all, {:6.2} ms a request",
                        (n * size) as f64 / secs / 1e6,
                        secs * threads as f64 * 1e3 / n as f64
                    );
                }
                println!("{line}");
            }
        }
    }

    /// Compares with reference outputs made outside the repository:
    /// `VICTORY_BCPACK_TABLES` (the table file) and `VICTORY_BCPACK_CASES`, a
    /// directory of `<name>.bc<n>` packed chunks with `<name>.out` beside them.
    #[test]
    #[ignore = "needs the format tables and reference chunks"]
    fn reference_chunks() {
        let tables = std::env::var_os("VICTORY_BCPACK_TABLES").expect("VICTORY_BCPACK_TABLES");
        let cases = std::env::var_os("VICTORY_BCPACK_CASES").expect("VICTORY_BCPACK_CASES");
        let t = Tables::parse(&std::fs::read(tables).unwrap()).unwrap();
        let mut n = 0;
        for entry in std::fs::read_dir(cases).unwrap() {
            let path = entry.unwrap().path();
            let Some(bc) = path
                .extension()
                .and_then(|e| e.to_str()?.strip_prefix("bc")?.parse().ok())
            else {
                continue;
            };
            let want = std::fs::read(path.with_extension("out")).unwrap();
            let mut got = vec![0u8; want.len()];
            decode(bc, &std::fs::read(&path).unwrap(), &mut got, &t).unwrap();
            assert!(got == want, "{}", path.display());
            n += 1;
        }
        assert!(n > 0);
    }

    /// A dictionary entry stands in for a block the decoder made: a set with
    /// 0 index bits holds no indices, and pixel 0 is the anchor (top bit clear).
    #[test]
    fn bc7_dictionary_indices_line_up() {
        // The BC7 dictionary as Microsoft's decoder reads it: all 32 slots in
        // order, so in every entry but the first pixel 0 holds the word that
        // repeats the two index widths, and set 1 never has index bits.
        let t = Tables::builtin().unwrap();
        // Entry 0 has no repeated widths: its indices start at once.
        let (ep0, ix0) = &t.bc7[0];
        assert_eq!(ep0.ctrl, 0);
        assert_eq!(ix0.bits, [4, 0]);
        assert_eq!(ix0.ix[0], [2, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(ix0.ix[1], [0; 16]);
        for (k, (_, ix)) in t.bc7.iter().enumerate().skip(1) {
            let widths = i16::from(ix.bits[0]) | i16::from(ix.bits[1]) << 8;
            assert!(ix.bits[1] == 0 && ix.ix[0][0] == widths, "entry {k}: {:?}", ix.ix);
        }
    }
}
