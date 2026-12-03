//! What shaders wrote goes into title memory on a few threads
//! (`VICTORY_LAND`, on by default; `=0` merges piece by piece on the thread
//! that lands flights, as before).
//!
//! The relay's thread (`crate::host::relay`) was 58-60 ms of a 104 ms frame
//! landing (run record-1): some 1,500 pieces of 64 KiB, 98 MB, fetched from
//! copies in the card's memory, and each of them searched from both ends,
//! cleared room for, read from title memory, copied, merged and compared
//! again while it was put, one after the other; a lock and a protection
//! call to open the guard of each, and the kernel's fault on the first
//! write to each 4 KiB page of memory just made writable again.
//!
//! Here a piece is merged in one pass ([`crate::safecopy::merge`]): what
//! the card holds is compared with what it held 32 bytes at a time, title
//! memory is read only where they differ, just before the dwords that
//! change are stored. The pieces of a landing are cut into jobs for a few
//! threads kept for it ([`Pool`]).
//!
//! What stays in order: pieces in the same 64 KiB of title memory are in
//! one job, in the order they were given (two copies may hold the same
//! title memory); a landing's copies in the card's memory come before its
//! other copies; a landing is done, whole, before the title is told
//! anything and before the next one starts (`Host::relay_land`).
//!
//! With `VICTORY_LAND_BESIDE` (on by default) title memory that is a view of
//! the title's physical pages is written through a view of our own of the
//! same pages ([`crate::inplace::beside`]). The guards (`crate::watch`) are
//! read-only title views: they stay as they are, no protection changes, and
//! [`crate::watch::landed_beside`] notes the blocks written afterwards, so
//! that the next refresh takes them as before.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};

/// The unit pieces are cut in (of title memory), and the guards' blocks.
pub(crate) const BLOCK: usize = 64 << 10;
/// The unit title memory is there or not in.
const PAGE: usize = 4096;
/// About this many bytes to a job.
const JOB: usize = 256 << 10;

/// See the file.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("VICTORY_LAND").is_none_or(|v| v != "0") && crate::safecopy::on() && crate::shadow::exact_back()
    })
}

/// How many threads land, the relay's own counted (`VICTORY_LAND_THREADS`).
fn threads() -> usize {
    static THREADS: OnceLock<usize> = OnceLock::new();
    *THREADS.get_or_init(|| {
        let asked = std::env::var("VICTORY_LAND_THREADS").ok().and_then(|v| v.trim().parse().ok());
        asked.unwrap_or_else(|| std::thread::available_parallelism().map_or(2, |n| n.get() / 4).clamp(1, 4)).clamp(1, 16)
    })
}

/// Whether views of the title's pages are written through one of ours.
fn beside_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LAND_BESIDE").is_none_or(|v| v != "0"))
}

/// Whether pieces an earlier fetch holds as they are now are left out
/// ([`Had`]; `VICTORY_LAND_SKIP=1`, off by default: counted either way).
pub(crate) fn skip_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LAND_SKIP").is_some_and(|v| v == "1"))
}

/// Since the last frame-rate line; microseconds first.
pub(crate) mod stat {
    /// Which pieces to fetch; their list recorded and sent.
    pub(crate) const GATHER: usize = 0;
    /// Looking for what shaders wrote to copies in the PC's memory, the part
    /// done while the fetch was on its way.
    pub(crate) const SCAN_BESIDE: usize = 1;
    /// The same, with nothing else to wait for.
    pub(crate) const SCAN: usize = 2;
    /// Merging what was fetched: until the last job is done, and the jobs'
    /// time on all threads.
    pub(crate) const CARD: usize = 3;
    pub(crate) const CARD_ALL: usize = 4;
    /// Merging what the scan found.
    pub(crate) const BACK: usize = 5;
    pub(crate) const BACK_ALL: usize = 6;
    /// In the jobs: waiting for the lock against the title's bytes going in.
    pub(crate) const LOCK: usize = 7;
    /// In the jobs: guards opened before a write, or noted after one.
    pub(crate) const NOTES: usize = 8;
    /// The flights' ranges done with; reading back, resets; what the title
    /// is told; the rest (the line's account).
    pub(crate) const DONE: usize = 9;
    pub(crate) const READ_BACKS: usize = 10;
    pub(crate) const TOLD: usize = 11;
    pub(crate) const REST: usize = 12;
    /// Counts: pieces merged, those with a new byte, their 4 KiB pages,
    /// those with a new byte, blocks of 32 bytes with a new byte, dwords put.
    pub(crate) const PIECES: usize = 13;
    pub(crate) const NEW_PIECES: usize = 14;
    pub(crate) const PAGES: usize = 15;
    pub(crate) const NEW_PAGES: usize = 16;
    pub(crate) const NEW_BLOCKS: usize = 17;
    pub(crate) const DWORDS: usize = 18;
    /// Pieces put through a view of ours, through the title's; pages where
    /// title memory was not there.
    pub(crate) const BESIDE: usize = 19;
    pub(crate) const DIRECT: usize = 20;
    pub(crate) const MISSING: usize = 21;
    /// Bytes asked for twice in a landing (fetched once); pieces and bytes
    /// an earlier fetch held already.
    pub(crate) const TWICE: usize = 22;
    pub(crate) const HAD: usize = 23;
    pub(crate) const HAD_BYTES: usize = 24;
    /// Jobs.
    pub(crate) const JOBS: usize = 25;
    pub(crate) const COUNT: usize = 26;
}

static STATS: [AtomicU64; stat::COUNT] = [const { AtomicU64::new(0) }; stat::COUNT];

/// Tests: [`STATS`], taken (microseconds and counts by [`stat`]).
#[cfg(test)]
pub(crate) fn test_stats() -> [u64; stat::COUNT] {
    std::array::from_fn(|i| STATS[i].swap(0, Ordering::Relaxed))
}

pub(crate) fn count(which: usize, n: u64) {
    STATS[which].fetch_add(n, Ordering::Relaxed);
}

/// Whether the card's compare also hashes each 4 KiB part of a piece and
/// says which changed (`VICTORY_LAND_MASK`), so that of a piece that changed
/// only those parts need come down and be merged.
///
/// The compare (`crate::host::CARD_COMPARE`) keeps, beside each 64 KiB
/// piece's hash, a 64-bit hash of each of its parts, made and stored with
/// it; a compare that flags the piece also gives a mask of the parts whose
/// hash is another, a bit for each 4 KiB of the piece's block of title memory
/// and the top bit where it is known ([`fold_mask`]). A part not in the mask holds what it
/// held when the piece's hash was last stored, as a piece not flagged does
/// today. The run of 2026-11-27 20:55 had 18,939 pages of 4 KiB fetched a
/// frame, 10,497 of them with a new byte (77 MB fetched).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mask {
    /// `0` (the default, until a run shows it): no parts' hashes, the
    /// compare as before.
    Off,
    /// `audit`: the masks are made, pieces come down whole,
    /// and every page the merge finds a new byte in is checked against its
    /// piece's mask; one the mask left out is counted and said
    /// (`VICTORY_LAND_MASK=audit: ...`).
    Audit,
    /// `1`: only the parts in the mask come down and are merged (not with
    /// the fetch check, `VICTORY_FETCH_CHECK`, which hashes whole pieces).
    On,
}

pub(crate) fn mask() -> Mask {
    static MODE: OnceLock<Mask> = OnceLock::new();
    *MODE.get_or_init(|| parse_mask(std::env::var("VICTORY_LAND_MASK").ok().as_deref()))
}

fn parse_mask(value: Option<&str>) -> Mask {
    match value.map(str::trim) {
        Some("1" | "on") => Mask::On,
        Some("audit") => Mask::Audit,
        _ => Mask::Off,
    }
}

/// Of `[from, to)` of title memory (in one 64 KiB block), the runs of the
/// 4 KiB parts in `parts`, joined where they touch.
pub(crate) fn part_runs(from: usize, to: usize, parts: u16) -> Vec<(usize, usize)> {
    let block = from & !(BLOCK - 1);
    let mut out: Vec<(usize, usize)> = Vec::new();
    for k in (0..BLOCK / PAGE).filter(|k| parts >> k & 1 != 0) {
        let (a, b) = ((block + k * PAGE).max(from), (block + (k + 1) * PAGE).min(to));
        if a >= b {
            continue;
        }
        match out.last_mut() {
            Some(last) if last.1 == a => last.1 = b,
            _ => out.push((a, b)),
        }
    }
    out
}

/// The masks of a landing's pieces: by copy and 64 KiB block of title
/// memory, the parts named; and what flights still in the line declared
/// (copy, title addresses), sorted.
#[derive(Default)]
pub(crate) struct Masks(std::collections::HashMap<(usize, usize), u16>, Vec<(usize, usize, usize)>);

impl Masks {
    /// The piece of `copy` at title address `at` has the mask `parts`.
    pub(crate) fn note(&mut self, copy: usize, at: usize, parts: u16) {
        *self.0.entry((copy, at / BLOCK)).or_default() |= parts;
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// What flights still in the line declared: (copy, from, to).
    pub(crate) fn later(&mut self, mut later: Vec<(usize, usize, usize)>) {
        later.sort_unstable();
        self.1 = later;
    }

    /// Whether a flight still in the line declared any of the page at `at`
    /// of `copy`.
    pub(crate) fn later_covers(&self, copy: usize, at: usize) -> bool {
        let first = self.1.partition_point(|r| r.0 < copy);
        self.1[first..].iter().take_while(|r| r.0 == copy).any(|r| r.1 < at + PAGE && r.2 > at)
    }

    /// The parts named of the piece of `copy` at `at` (0: none known).
    pub(crate) fn parts_of(&self, copy: usize, at: usize) -> u16 {
        self.0.get(&(copy, at / BLOCK)).copied().unwrap_or(0)
    }

    /// Whether the page at title address `at` of `copy` is in its piece's
    /// mask; `None` if the piece had none.
    pub(crate) fn named(&self, copy: usize, at: usize) -> Option<bool> {
        let parts = self.0.get(&(copy, at / BLOCK))?;
        Some(parts >> (at % BLOCK / PAGE) & 1 != 0)
    }
}

/// Of [`mask`], since the line before: pieces fetched with a mask, without
/// one; parts named; bytes fetched of pieces with a mask, bytes their parts
/// hold; then the audit's verdicts by [`Audit`] (places 5-9); times a real
/// miss was said.
static MASKED: [AtomicU64; 22] = [const { AtomicU64::new(0) }; 22];
/// Parts copies at their place in the lists wrote, owed ([`placed`]).
const MASK_PLACED: usize = 21;
/// Right after a merge (the audit): pages whose CPU side is not the card's,
/// through a view of ours and through the title's; pages whose title memory
/// is not the card's (the title's own writes meanwhile among them), each way.
const AFTER_HELD: [usize; 2] = [16, 17];
const AFTER_TITLE: [usize; 2] = [18, 19];
/// Parts whose CPU side, read back after the landing, is not what came down
/// (bytes the merge left out among them).
const PUT_NOT_CARD: usize = 20;
/// Parts that came down otherwise than their last compare saw them, owed
/// ([`landed`]).
const MASK_AHEAD: usize = 14;
const MASK_SAID: usize = 10;
/// Blocks with parts owed ([`OWED`]), a level.
const MASK_OWED: usize = 11;

/// What the audit makes of a page merged from a piece with a mask (each a
/// place in [`MASKED`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Audit {
    /// Nothing new there, and the merge said so.
    Nothing = 0,
    /// The mask named it and the merge found a new byte.
    Named = 5,
    /// Left out by the masks, with a byte the card changed, and a flight
    /// still in the line had declared it: its writes came down ahead of its
    /// own landing (the fetch runs behind it), which fetches them again with
    /// its own mask. Not a miss.
    Later = 6,
    /// Left out by the masks, and the merge counted it new though the card's
    /// bytes were ours (`safecopy::differ` before the merge): a page away
    /// while the runtime changed a mapping, which the merge counts as new
    /// (`done.new.max(1)`). Not a miss.
    Away = 7,
    /// Left out by the masks, a byte the card changed, no later flight
    /// declared it: `1` would have lost it.
    Real = 8,
    /// Left out by the masks and nothing new: right.
    Left = 9,
    /// Left out by the masks, a byte the card changed, and the piece came
    /// down otherwise than its last compare saw it (hashed whole): written
    /// after that compare, by a later flight whether it declared the piece
    /// or not. Its own compare (or the next) names it. Not a miss.
    After = 12,
    /// Left out by the masks, a byte the card changed, and the CPU's side of
    /// the page is not what the last landing put there: it changed since
    /// (a refresh of ours, or a write no watch saw). The card's bytes are as
    /// that landing took them. Not a miss, and `1` keeps the CPU's.
    CpuChanged = 13,
    /// Left out by the masks, a byte the card changed, and the last landing
    /// of the piece left bytes of the page out of its merge (`Shadow::land_card`:
    /// the CPU's own bytes not sent up yet, or sent after the fetch, which
    /// are newer than the card's). Those bytes are the CPU's by design; a
    /// landing that merged them later, as a whole piece did, would put the
    /// card's older bytes over them. Not a miss.
    Skipped = 15,
}

/// The audit's verdict on a page: whether the masks named it, whether the
/// card's bytes differed from ours before the merge (looked at only where
/// the masks left it out), whether the merge counted a new byte, and whether
/// a flight still in the line declared it.
/// `as_compared`: whether the piece came down as its last compare saw it
/// (`None`: not known), which settles a left-out page with a new byte: no
/// miss if not, a real one if so (whatever later flights declared).
pub(crate) fn audit_of(named: bool, differs_before: Option<bool>, merged_new: bool, later: bool, as_compared: Option<bool>) -> Audit {
    if named {
        return if merged_new { Audit::Named } else { Audit::Nothing };
    }
    match (differs_before.unwrap_or(merged_new), merged_new) {
        (true, _) if as_compared == Some(false) => Audit::After,
        (true, _) if as_compared.is_none() && later => Audit::Later,
        (true, _) => Audit::Real,
        (false, true) => Audit::Away,
        (false, false) => Audit::Left,
    }
}

/// What the compares of one piece in a landing saw ([`fold_mask`]).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct Folded {
    parts: u16,
    /// Some compare of it gave no usable mask: the piece comes down whole.
    whole: bool,
    /// The parts the landing's ranges hold whole (what it can take).
    covered: u16,
    /// Some compare flagged it, or it was not compared: it comes down.
    flagged: bool,
    /// Parts a rehash found changed as it stored their hashes ([`fold_unseen`]).
    unseen: u16,
    /// The result dword of the last compare of it with a mask: its parts'
    /// hashes are those stored (`host::CARD_PARTS_AT`).
    pub(crate) slot: Option<u32>,
}

impl Folded {
    /// The parts to fetch, `None` for the piece whole.
    pub(crate) fn parts(&self) -> Option<u16> {
        (!self.whole && self.parts != 0).then_some(self.parts)
    }

    /// A range of the landing holds `parts` of the piece whole.
    pub(crate) fn cover(&mut self, parts: u16) {
        self.covered |= parts;
    }
}

/// A rehash after ranges were sent up compared the piece as it stored its
/// hashes: the parts it found changed (`mask`, as the compare gives it) hold
/// what the card's side holds and no compare saw (a write through a view
/// nobody declared), or what was just sent up. Either way they are owed:
/// the first landing whose ranges hold them takes them, and a part that only
/// our own bytes changed is found as held and costs a fetch.
pub(crate) fn fold_unseen(folded: &mut Folded, mask: u32) {
    if mask & 0x8000_0000 != 0 {
        folded.unseen |= (mask & 0xffff) as u16;
    } else if mask & 1 != 0 {
        // No mask (not on a block of title memory), a change: all of it.
        folded.unseen = u16::MAX;
    }
}

/// The hash the compare on the card (`host::CARD_COMPARE`, with masks)
/// makes of part `q` of a piece that begins on a 64 KiB block of title
/// memory, from its 4,096 bytes: each of 64 threads mixes the four 16 bytes
/// it reads there (every 1,024th), and the 64 are mixed in order; 32 bits.
pub(crate) fn part_hash(bytes: &[u8], q: u32) -> u32 {
    fn mix2(s: [u32; 2], v: [u32; 4]) -> [u32; 2] {
        let a = (s[0] ^ v[0]).wrapping_mul(0x9E37_79B1);
        let b = (s[1] ^ v[1]).wrapping_mul(0x85EB_CA77);
        let a = (a ^ v[2]).wrapping_mul(0xC2B2_AE3D);
        let b = (b ^ v[3]).wrapping_mul(0x27D4_EB2F);
        [a ^ (b >> 15), b ^ (a >> 13)]
    }
    let word = |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    let mut p = [0x2545_F491u32.wrapping_add(q), 0x6C8E_9CF5 ^ q.wrapping_mul(0x9E37_79B9)];
    for t in 0..64u32 {
        let mut sub = [t.wrapping_mul(0x0100_0193).wrapping_add(q), q.wrapping_mul(0x27D4_EB2F).wrapping_add(t)];
        for k in 0..4 {
            let at = t as usize * 16 + k * 1024;
            sub = mix2(sub, [word(at), word(at + 4), word(at + 8), word(at + 12)]);
        }
        p = mix2(p, [sub[0], sub[1], t, q]);
    }
    p[0] ^ p[1].wrapping_mul(3)
}

/// Of a landing: the parts of pieces that came down otherwise than their
/// last compare saw them (a writer after it, declared or not), to be owed,
/// and with the audit the hash of every part it put ([`Landed::look`]).
#[derive(Default)]
pub(crate) struct Landed {
    ahead: Vec<((usize, usize), u16)>,
    put: Vec<((usize, usize), u32, u32)>,
    /// With the audit: of each piece, the parts hashed, those not as
    /// compared, those that came down in part.
    took: Vec<((usize, usize), u16, u16, u16)>,
}

impl Landed {
    /// What came down of the piece `key` (copy, block): stretches of title
    /// memory `[from, to)` and where their bytes are; the copy ends at `end`;
    /// `hashes`: its parts' as its last compare made them. A part all of
    /// which came down (in one stretch or more) is hashed, and is owed if
    /// it is not as compared; one that came down only in part is owed (what
    /// came of it cannot be told).
    ///
    /// # Safety
    /// Each stretch's bytes are `to - from` bytes that can be read.
    ///
    /// `held`: where the copy's CPU side is for title address 0 (`wrapping`):
    /// with the audit, what is kept of each part is the hash of what the
    /// merge left there, read back, not of what came down.
    pub(crate) unsafe fn look(&mut self, key: (usize, usize), stretches: &[(usize, usize, usize)], end: usize, held: usize, hashes: &[u32; 16]) {
        let block = key.1 * BLOCK;
        let (mut ahead, mut partly, mut hashed) = (0u16, 0u16, 0u16);
        let mut part = [0u8; PAGE];
        for q in 0..BLOCK / PAGE {
            let (a, b) = (block + q * PAGE, block + (q + 1) * PAGE);
            let mut got = 0;
            for &(from, to, at) in stretches {
                let (x, y) = (from.max(a), to.min(b));
                if x < y {
                    // SAFETY: the caller's; inside the stretch.
                    let bytes = unsafe { std::slice::from_raw_parts((at + (x - from)) as *const u8, y - x) };
                    part[x - a..y - a].copy_from_slice(bytes);
                    got += y - x;
                }
            }
            if got == 0 {
                continue;
            }
            // (Stretches lie apart: `ordered` cut them so.)
            if got < PAGE || b > end {
                partly |= 1 << q;
                continue;
            }
            hashed |= 1 << q;
            let hash = part_hash(&part, q as u32);
            if hash != hashes[q] {
                ahead |= 1 << q;
            }
            if mask() == Mask::Audit {
                // SAFETY: the caller's: the part lies in the copy, whose CPU
                // side is mapped.
                let side = unsafe { std::slice::from_raw_parts(held.wrapping_add(a) as *const u8, PAGE) };
                let put = part_hash(side, q as u32);
                if put != hash {
                    MASKED[PUT_NOT_CARD].fetch_add(1, Ordering::Relaxed);
                }
                self.put.push((key, q as u32, put));
            }
        }
        if ahead | partly != 0 {
            self.ahead.push((key, ahead | partly));
        }
        if mask() == Mask::Audit {
            self.took.push((key, hashed, ahead, partly));
        }
    }

    pub(crate) fn join(&mut self, other: Landed) {
        self.ahead.extend(other.ahead);
        self.put.extend(other.put);
        self.took.extend(other.took);
    }
}

/// What the parts landed hashed to (copy, block) → per part, with the audit.
static PUT: std::sync::Mutex<Option<std::collections::HashMap<(usize, usize), [Option<u32>; 16]>>> = std::sync::Mutex::new(None);

/// A landing is done: what came down after its compare is owed (its hashes
/// are stored with what the compare saw, so a part set back to that would be
/// named by no compare, and the CPU's side keeps the later bytes); with the
/// audit, what each part was put as is kept.
pub(crate) fn landed(landed: Landed) {
    if !landed.ahead.is_empty() {
        let mut all = OWED.lock().unwrap_or_else(|e| e.into_inner());
        let all = all.get_or_insert_with(Default::default);
        for (key, parts) in &landed.ahead {
            *all.entry(*key).or_default() |= parts;
            MASKED[MASK_AHEAD].fetch_add(u64::from(parts.count_ones()), Ordering::Relaxed);
        }
    }
    for (key, hashed, ahead, partly) in &landed.took {
        history(key.0, key.1, Event::Took(*hashed, *ahead, *partly));
    }
    if !landed.put.is_empty() {
        let mut all = PUT.lock().unwrap_or_else(|e| e.into_inner());
        let all = all.get_or_insert_with(Default::default);
        for (key, q, hash) in landed.put {
            all.entry(key).or_insert([None; 16])[q as usize] = Some(hash);
        }
    }
}

/// What the last landing put into part `q` of the piece `key` hashed to.
fn put_as(key: (usize, usize), q: usize) -> Option<u32> {
    PUT.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(&key)?[q]
}

/// The 4 KiB parts that `[from, to)` of title memory (in one 64 KiB block)
/// holds whole, a bit each.
pub(crate) fn parts_held(from: usize, to: usize) -> u16 {
    let block = from & !(BLOCK - 1);
    (0..BLOCK / PAGE)
        .filter(|&k| block + k * PAGE >= from && block + (k + 1) * PAGE <= to)
        .fold(0u16, |m, k| m | 1 << k)
}

/// Parts of pieces a compare found changed and stored the hashes of, that
/// no range of the landing held (a range declared over another part of the
/// piece; one only looked at, `picked`): by copy and block. No later compare
/// names them (their hashes are stored), so a later landing takes them when
/// one of its ranges holds them, as a whole piece did before the masks.
static OWED: std::sync::Mutex<Option<std::collections::HashMap<(usize, usize), u16>>> = std::sync::Mutex::new(None);

/// What is owed and what [`OWED`] becomes, for a block whose landing saw
/// `folded` and where `owed` was owed: the parts to fetch get the owed ones,
/// and those its ranges do not hold stay owed.
pub(crate) fn owed_step(folded: &mut Folded, owed: u16) -> u16 {
    let owed = owed | folded.unseen;
    if !folded.flagged {
        // Not fetched this time: what is owed stays owed.
        return owed | folded.parts;
    }
    folded.parts |= owed;
    folded.parts & !folded.covered
}

/// [`owed_step`] for every block of a landing ([`mask`] on).
pub(crate) fn owed_join(folded: &mut std::collections::HashMap<(usize, usize), Folded>) {
    let mut all = OWED.lock().unwrap_or_else(|e| e.into_inner());
    let all = all.get_or_insert_with(Default::default);
    for (key, f) in folded.iter_mut() {
        let owed = all.get(key).copied().unwrap_or(0);
        match owed_step(f, owed) {
            0 => {
                all.remove(key);
            }
            left => {
                all.insert(*key, left);
            }
        }
    }
    MASKED[MASK_OWED].store(all.len() as u64, Ordering::Relaxed);
}

/// What met a piece, for the audit's account of a real miss ([`history`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    /// Hashed again after ranges were sent up (submission's `sent_as`).
    Rehash(u64),
    /// Compared (`sent_as`, mode: 1 compare, 2 compare and store; picked).
    Compare(u64, u8, bool),
    /// A landing read its compare: `sent_as`, the flag and the mask dword.
    Seen(u64, (bool, u32)),
    /// A landing read a rehash's compare (`sent_as`, its result's mask).
    Rehashed(u64, u32),
    /// What a landing took of it: parts hashed, of them not as compared,
    /// parts that came down in part (both owed).
    Took(u16, u16, u16),
    /// Parts a landing left bytes of out of its merge (the CPU's own).
    Skipped(u16),
    /// Parts a copy at its place in a list wrote, the CPU's side taking the
    /// CPU's bytes ([`placed`]).
    Placed(u16),
}

impl std::fmt::Display for Event {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Event::Rehash(n) => write!(f, "rehash#{n}"),
            Event::Compare(n, mode, picked) => write!(f, "compare#{n} mode {mode}{}", if *picked { " looked" } else { "" }),
            Event::Seen(n, (flag, mask)) => write!(f, "landed#{n} flag {} mask {mask:#010x}", u8::from(*flag)),
            Event::Rehashed(n, mask) => write!(f, "landed#{n} rehash mask {mask:#010x}"),
            Event::Took(hashed, ahead, partly) => write!(f, "took hashed {hashed:#06x} after {ahead:#06x} in part {partly:#06x}"),
            Event::Skipped(parts) => write!(f, "merge left out of {parts:#06x}"),
            Event::Placed(parts) => write!(f, "placed copy into {parts:#06x}"),
        }
    }
}

/// The last events of each piece, with the audit (copy, block).
static HISTORY: std::sync::Mutex<Option<std::collections::HashMap<(usize, usize), std::collections::VecDeque<Event>>>> =
    std::sync::Mutex::new(None);

/// Notes `event` for the piece of `copy` (a pointer) at `block` (title
/// address / 64 KiB), with `VICTORY_LAND_MASK=audit` only.
pub(crate) fn history(copy: usize, block: usize, event: Event) {
    if mask() != Mask::Audit {
        return;
    }
    let mut all = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let events = all.get_or_insert_with(Default::default).entry((copy, block)).or_default();
    if events.len() == 12 {
        events.pop_front();
    }
    events.push_back(event);
}

/// [`history`] of every piece of `span` of `shadow`.
pub(crate) fn history_span(shadow: &crate::shadow::Shadow, span: &crate::shadow::CardSpan, event: Event) {
    if mask() != Mask::Audit {
        return;
    }
    let (start, _) = shadow.title_range();
    let copy = std::ptr::from_ref(shadow) as usize;
    for p in 0..span.pieces {
        history(copy, start / BLOCK + (span.first + p) as usize, event);
    }
}

fn history_text(copy: usize, block: usize) -> String {
    let all = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    all.as_ref()
        .and_then(|all| all.get(&(copy, block)))
        .map(|events| events.iter().map(Event::to_string).collect::<Vec<_>>().join(", "))
        .unwrap_or_default()
}

/// Folds one compare of a piece into what the landing knows of it: `seen`
/// is the compare's flag and mask dword (`None`: the piece was not compared,
/// it comes down whole). The masks of every compare are joined: each names
/// what changed since the hashes it compared with were stored. A compare
/// with no mask (a piece not on a block of title memory), or one that
/// flagged the piece and named no part (its parts' hashes were stored by
/// another group of the same pass first), makes the piece whole.
pub(crate) fn fold_mask(folded: &mut Folded, seen: Option<(bool, u32)>) {
    let Some((flagged, mask)) = seen else {
        folded.whole = true;
        folded.flagged = true;
        return;
    };
    folded.flagged |= flagged;
    if mask & 0x8000_0000 == 0 {
        folded.whole = true;
        return;
    }
    let parts = (mask & 0xffff) as u16;
    if flagged && parts == 0 {
        folded.whole = true;
    }
    folded.parts |= parts;
}

/// A piece of `len` bytes at title address `at` was fetched with the mask
/// `parts` (`None`: whole, as its mask said or for want of one).
pub(crate) fn mask_count(parts: Option<u16>, at: usize, len: usize) {
    if mask() == Mask::Off {
        return;
    }
    match parts {
        Some(parts) => {
            MASKED[0].fetch_add(1, Ordering::Relaxed);
            MASKED[2].fetch_add(u64::from(parts.count_ones()), Ordering::Relaxed);
            MASKED[3].fetch_add(len as u64, Ordering::Relaxed);
            let named: usize = part_runs(at, at + len, parts).iter().map(|r| r.1 - r.0).sum();
            MASKED[4].fetch_add(named as u64, Ordering::Relaxed);
        }
        None => {
            MASKED[1].fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// For the `crate::xfer` line.
pub(crate) fn mask_line(frames: f64) {
    if mask() == Mask::Off {
        return;
    }
    let m: Vec<u64> =
        (0..MASKED.len()).map(|i| if i == MASK_SAID || i == MASK_OWED { 0 } else { MASKED[i].swap(0, Ordering::Relaxed) }).collect();
    if m[0] + m[1] == 0 {
        return;
    }
    let per = |n: u64| n as f64 / frames;
    tracing::info!(
        "xfer: the card's masks of changed 4 KiB parts (VICTORY_LAND_MASK={}): {:.0} pieces a frame fetched with one, {:.0} without; \
         {:.0} parts named; of those pieces {:.1} MB whole, {:.1} MB in the parts named: {:.1} MB {} ({:.0} %){}",
        match mask() {
            Mask::Off => "0",
            Mask::Audit => "audit",
            Mask::On => "1",
        },
        per(m[0]),
        per(m[1]),
        per(m[2]),
        per(m[3]) / 1e6,
        per(m[4]) / 1e6,
        per(m[3].saturating_sub(m[4])) / 1e6,
        if mask() == Mask::On { "of read-back saved" } else { "of read-back the mask would save" },
        100.0 * m[3].saturating_sub(m[4]) as f64 / m[3].max(1) as f64,
        if mask() == Mask::Audit {
            format!(
                "; {} blocks with parts owed (found changed, held by no range yet), {:.0} parts a frame came down after their compare \
                 (owed: the next landing takes them again), {:.0} parts a frame written by copies at their place (owed); \
                 audit since the line before, pages: {} with a new byte the masks named; left out by them: {} REAL MISSES (0 needed), \
                 {} that came down otherwise than their last compare saw them (written after it: not a miss), {} whose CPU side \
                 changed since the last landing put it (ours, or the title's: not a miss, and kept with `1`), {} with bytes the last \
                 landing left out of its merge (the CPU's own, newer: not a miss), \
                 {} a flight still in the line declared (its bytes fetched ahead of its own landing: not a miss), {} away during a \
                 change of mapping and counted new with no new byte (not a miss), {} with nothing new (right)",
                MASKED[MASK_OWED].load(Ordering::Relaxed),
                per(m[MASK_AHEAD]),
                per(m[MASK_PLACED]),
                m[Audit::Named as usize],
                m[Audit::Real as usize],
                m[Audit::After as usize],
                m[Audit::CpuChanged as usize],
                m[Audit::Skipped as usize],
                m[Audit::Later as usize],
                m[Audit::Away as usize],
                m[Audit::Left as usize]
            )
        } else {
            String::new()
        },
    );
    if mask() == Mask::Audit {
        tracing::info!(
            "xfer: right after the merges (VICTORY_LAND_MASK=audit), pages whose CPU side is not the card's: {} through a view of ours, {} \
             through the title's (0 needed); whose title memory is not the card's: {} and {} (the title's own writes since among them); \
             parts whose CPU side after the landing is not what came down: {} (bytes the merge left out: the CPU's own)",
            m[AFTER_HELD[0]],
            m[AFTER_HELD[1]],
            m[AFTER_TITLE[0]],
            m[AFTER_TITLE[1]],
            m[PUT_NOT_CARD],
        );
    }
}

/// With the audit: of a page just merged (`n` bytes at title address `at`,
/// `now` the card's, `held` the CPU's side), whether the CPU's side and
/// title memory are the card's bytes, counted by the way it was put
/// (`beside`: through a view of ours); the first few said with where.
///
/// # Safety
/// `now` and `held` hold `n` bytes.
unsafe fn after_merge(at: usize, now: *const u8, held: *const u8, n: usize, beside: bool, there: bool) {
    let way = usize::from(!beside);
    // SAFETY: the caller's.
    let (now, held) = unsafe { (std::slice::from_raw_parts(now, n), std::slice::from_raw_parts(held, n)) };
    let mut title = [0u8; PAGE];
    let title = &mut title[..n];
    let read = crate::host::read_into(at as *const u8, title);
    let first = |a: &[u8]| a.iter().zip(now).position(|(x, y)| x != y);
    let held_off = first(held);
    let title_off = if read { first(title) } else { None };
    if held_off.is_some() {
        MASKED[AFTER_HELD[way]].fetch_add(1, Ordering::Relaxed);
    }
    if title_off.is_some() {
        MASKED[AFTER_TITLE[way]].fetch_add(1, Ordering::Relaxed);
    }
    if let Some(off) = held_off {
        static SAID: AtomicU64 = AtomicU64::new(0);
        let said = SAID.fetch_add(1, Ordering::Relaxed) + 1;
        if said <= 16 || said.is_power_of_two() {
            tracing::warn!(
                said,
                at = format_args!("{:#x}", at + off),
                way = if beside { "a view of ours" } else { "the title's" },
                there,
                card = format_args!("{:#04x}", now[off]),
                held = format_args!("{:#04x}", held[off]),
                "VICTORY_LAND_MASK=audit: right after the merge the CPU side is not the card's"
            );
        }
    }
}

/// A title buffer copy was done at its place in a list into a copy in the
/// card's memory (`host::place`, `Shadow::placed_copy`): `[from, to)` of
/// title memory. The copy's CPU side took the bytes the CPU sees, and nothing
/// was sent up; the card's side gets what the list copies, out of a source
/// shaders may have written, so the two may differ. When the card's bytes
/// are what it held when its hashes were last stored, no compare names them,
/// and a landing by the masks never put them right, where a whole piece did
/// the next time the piece was flagged (the audits of 2026-11-28: a part
/// named once, then left out landing after landing, each time as compared,
/// on pieces that copies at their place write every frame). The parts are
/// owed: the next landing that fetches the piece takes them.
pub(crate) fn placed(copy: usize, from: usize, to: usize) {
    if mask() == Mask::Off || from >= to {
        return;
    }
    let mut all = OWED.lock().unwrap_or_else(|e| e.into_inner());
    for (block, parts) in owe_range(all.get_or_insert_with(Default::default), copy, from, to) {
        MASKED[MASK_PLACED].fetch_add(u64::from(parts.count_ones()), Ordering::Relaxed);
        history(copy, block, Event::Placed(parts));
    }
}

/// Owes every part `[from, to)` of title memory touches, of `copy`: the
/// blocks and their parts.
fn owe_range(owed: &mut std::collections::HashMap<(usize, usize), u16>, copy: usize, from: usize, to: usize) -> Vec<(usize, u16)> {
    let mut out = Vec::new();
    let mut at = from;
    while at < to {
        let end = ((at / BLOCK + 1) * BLOCK).min(to);
        let parts = gap_parts(at, end);
        *owed.entry((copy, at / BLOCK)).or_default() |= parts;
        out.push((at / BLOCK, parts));
        at = end;
    }
    out
}

/// With the audit: of each piece (copy, block), the parts its last landing
/// left bytes of out of its merge (gaps between `parts`, offsets from
/// `title`): the CPU's own bytes, not sent up or sent after the fetch.
static SKIPPED: std::sync::Mutex<Option<std::collections::HashMap<(usize, usize), (u16, u16)>>> = std::sync::Mutex::new(None);

/// Notes the gaps of a piece's merge (this landing's parts, the one
/// before's kept beside them).
fn skipped_note(copy: usize, title: usize, parts: &[(usize, usize)]) {
    let mut gaps = 0u16;
    for pair in parts.windows(2) {
        let (a, b) = (title + pair[0].1, title + pair[1].0);
        if a < b {
            gaps |= gap_parts(a, b);
        }
    }
    let mut all = SKIPPED.lock().unwrap_or_else(|e| e.into_inner());
    let entry = all.get_or_insert_with(Default::default).entry((copy, title / BLOCK)).or_default();
    *entry = (gaps, entry.0);
    if gaps != 0 {
        history(copy, title / BLOCK, Event::Skipped(gaps));
    }
}

/// The parts of a block that `[a, b)` of title memory touches.
fn gap_parts(a: usize, b: usize) -> u16 {
    let block = a & !(BLOCK - 1);
    (0..BLOCK / PAGE).filter(|&q| block + q * PAGE < b && block + (q + 1) * PAGE > a).fold(0, |m, q| m | 1 << q)
}

/// Whether the last landing of the page's piece (or the one before it) left
/// bytes of it out of its merge.
fn skipped_last(copy: usize, page: usize) -> bool {
    let all = SKIPPED.lock().unwrap_or_else(|e| e.into_inner());
    all.as_ref()
        .and_then(|all| all.get(&(copy, page / BLOCK)))
        .is_some_and(|&(now, before)| (now | before) >> (page % BLOCK / PAGE) & 1 != 0)
}

/// Whether a piece landed through a view of ours (`beside_on`) is looked at
/// page by page first (`crate::safecopy::differ`, AVX2), and its pages that
/// hold what the copy held are left out of the merge (`VICTORY_LAND_CHECK`).
/// A piece through the title's own address was looked at so already (its
/// guard stays when nothing changed). The merge of a page whose bytes are
/// all as held puts nothing and counts nothing, so leaving it out changes
/// nothing; the look reads the two sides, as the merge would.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Check {
    /// `0` (the default): every page merged, as before. Measured, the look
    /// saves nothing: it reads the two sides at 27.4 GB/s, and the merge of
    /// pages as held reads them at 27.3 (`check_tests::timed_look_against_merge`,
    /// 256 MiB, 9950X3D). Kept for an A/B in the title's memory.
    Off,
    /// `1`: pages found as held left out.
    On,
    /// `audit`: looked at and counted, every page merged as before, and a
    /// page the look found as held that the merge found a new byte in said
    /// (`VICTORY_LAND_CHECK=audit: ...`).
    Audit,
}

pub(crate) fn check() -> Check {
    static MODE: OnceLock<Check> = OnceLock::new();
    *MODE.get_or_init(|| parse_check(std::env::var("VICTORY_LAND_CHECK").ok().as_deref()))
}

fn parse_check(value: Option<&str>) -> Check {
    match value.map(str::trim) {
        Some("0" | "off") => Check::Off,
        Some("1" | "on") => Check::On,
        Some("audit") => Check::Audit,
        _ => Check::Off,
    }
}

/// Of [`check`], since the line before: pages looked at, those found as
/// held, ns looking; ns merging pages through views of ours and those
/// pages; misses (audit) and times said.
static CHECKED: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// For the `crate::xfer` line.
pub(crate) fn check_line(frames: f64) {
    let c: Vec<u64> = CHECKED[..6].iter().map(|n| n.swap(0, Ordering::Relaxed)).collect();
    if c[0] == 0 && c[4] == 0 {
        return;
    }
    let per = |n: u64| n as f64 / frames;
    tracing::info!(
        "xfer: landing through views of ours, looked at first (VICTORY_LAND_CHECK={}): {:.0} pages of 4 KiB a frame looked at, {:.0} \
         found as held ({:.2} ms on all threads); {:.0} pages merged ({:.2} ms on all threads){}",
        match check() {
            Check::Off => "0",
            Check::On => "1",
            Check::Audit => "audit",
        },
        per(c[0]),
        per(c[1]),
        per(c[2]) / 1e6,
        per(c[4]),
        per(c[3]) / 1e6,
        if check() == Check::Audit { format!("; audit since the line before: {} pages with a new byte the look missed (0 needed)", c[5]) } else { String::new() },
    );
}

/// One of [`STATS`] as it is (for `crate::xfer`, before the line takes it).
pub(crate) fn peek(which: usize) -> u64 {
    STATS[which].load(Ordering::Relaxed)
}

/// Adds the microseconds since `from` to `which`; now.
pub(crate) fn spent(which: usize, from: std::time::Instant) -> std::time::Instant {
    let now = std::time::Instant::now();
    count(which, (now - from).as_micros() as u64);
    now
}

/// For the frame-rate line: where landing went, per frame.
pub(crate) fn log(frames: f64) {
    let t: Vec<f64> = TAKEN.iter().map(|t| t.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    if t[0] > 0.0 {
        tracing::info!(
            "blocks landed in beside the guards per frame: {:.0}, {:.0} of them held by the copy they were landed through, which takes \
             them no more (VICTORY_LAND_TAKEN={})",
            t[0],
            t[1],
            u8::from(taken()),
        );
    }
    let s: Vec<f64> = STATS.iter().map(|s| s.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    if s[stat::PIECES] == 0.0 && s[stat::REST] == 0.0 {
        return;
    }
    let ms = |i: usize| s[i] / 1000.0;
    let mb = |v: f64| v / (1 << 20) as f64;
    tracing::info!(
        "landing per frame (VICTORY_LAND={}, {} threads): which pieces to fetch {:.2} ms, then the fetches (the relay's line); \
         looking through copies in the PC's memory {:.2} ms beside them and {:.2} ms more; merging what was fetched {:.2} ms \
         ({:.2} ms on all threads, {:.0} jobs), merging the others {:.2} ms ({:.2} on all threads); of the threads' time \
         {:.2} ms waiting for the title's bytes going in, {:.2} ms opening or noting guards; then ranges done with {:.2} ms, \
         read-backs and lists {:.2}, the title told {:.2}, the rest {:.2}",
        u8::from(on()),
        threads(),
        ms(stat::GATHER),
        ms(stat::SCAN_BESIDE),
        ms(stat::SCAN),
        ms(stat::CARD),
        ms(stat::CARD_ALL),
        s[stat::JOBS],
        ms(stat::BACK),
        ms(stat::BACK_ALL),
        ms(stat::LOCK),
        ms(stat::NOTES),
        ms(stat::DONE),
        ms(stat::READ_BACKS),
        ms(stat::TOLD),
        ms(stat::REST),
    );
    tracing::info!(
        "landed per frame: {:.0} pieces, {:.0} with a new byte; of their {:.0} pages of 4 KiB {:.0} with a new byte ({:.1} MB), \
         {:.1} MB in blocks of 32 bytes with one, {:.2} MB put as dwords; {:.0} pieces through a view of ours \
         (VICTORY_LAND_BESIDE={}), {:.0} through the title's; {:.0} pages not there; asked for twice in a landing {:.1} MB; \
         held already by an earlier fetch {:.0} pieces {:.1} MB (VICTORY_LAND_SKIP={})",
        s[stat::PIECES],
        s[stat::NEW_PIECES],
        s[stat::PAGES],
        s[stat::NEW_PAGES],
        mb(s[stat::NEW_PAGES] * PAGE as f64),
        mb(s[stat::NEW_BLOCKS] * 32.0),
        mb(s[stat::DWORDS] * 4.0),
        s[stat::BESIDE],
        u8::from(beside_on()),
        s[stat::DIRECT],
        s[stat::MISSING],
        mb(s[stat::TWICE]),
        s[stat::HAD],
        mb(s[stat::HAD_BYTES]),
        u8::from(skip_on()),
    );
}

/// Threads kept for landing, and the work they are at.
struct Pool {
    state: Mutex<State>,
    more: Condvar,
    idle: Condvar,
    /// One batch at a time.
    turn: Mutex<()>,
    threads: usize,
}

struct State {
    /// What to do with each number below `count`.
    work: Option<Work>,
    next: usize,
    count: usize,
    /// Helpers inside a call.
    running: usize,
    panicked: bool,
}

#[derive(Clone, Copy)]
struct Work(*const (dyn Fn(usize) + Sync));

// SAFETY: the closure may be called from any thread (`Sync`), and
// `Pool::each` keeps it alive until no helper is inside a call.
unsafe impl Send for Work {}

impl Pool {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn new(name: &'static str, threads: usize) -> &'static Pool {
        let pool: &'static Pool = Box::leak(Box::new(Pool {
            state: Mutex::new(State { work: None, next: 0, count: 0, running: 0, panicked: false }),
            more: Condvar::new(),
            idle: Condvar::new(),
            turn: Mutex::new(()),
            threads,
        }));
        for i in 1..threads {
            // (A helper that is not there is only missed.)
            let _ = std::thread::Builder::new().name(format!("{name}-{i}")).spawn(move || {
                if name == "victory-land" {
                    crate::cores::keep_helper_on_fast_cores(name);
                } else {
                    crate::cores::keep_many_on_fast_cores(name);
                }
                pool.help()
            });
        }
        pool
    }

    fn help(&self) {
        let mut state = self.state();
        loop {
            let Some((work, i)) = take(&mut state) else {
                state = self.more.wait(state).unwrap_or_else(|e| e.into_inner());
                continue;
            };
            state.running += 1;
            drop(state);
            let working = crate::timeline::span("a landing's job");
            // SAFETY: counted in `running`, so `each` has not returned.
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { (*work.0)(i) }));
            working.end();
            state = self.state();
            state.running -= 1;
            state.panicked |= ran.is_err();
            if state.running == 0 {
                self.idle.notify_all();
            }
        }
    }

    /// Calls `f` with every number below `count`, on the pool's threads and
    /// this one, and returns when every call has.
    fn each(&self, count: usize, f: &(dyn Fn(usize) + Sync)) {
        if count < 2 || self.threads < 2 {
            (0..count).for_each(f);
            return;
        }
        let _spread = crate::timeline::span("landing: spread over threads");
        let _turn = self.turn.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: the lifetime is left out only until this call returns, and
        // it does not before no helper is inside `f` and none can enter.
        let work = Work(unsafe { std::mem::transmute::<*const (dyn Fn(usize) + Sync + '_), *const (dyn Fn(usize) + Sync + 'static)>(f) });
        let mut state = self.state();
        (state.work, state.next, state.count, state.panicked) = (Some(work), 0, count, false);
        drop(state);
        if count > self.threads {
            self.more.notify_all();
        } else {
            (1..count).for_each(|_| self.more.notify_one());
        }
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            loop {
                let Some((_, i)) = take(&mut self.state()) else { break };
                f(i);
            }
        }));
        let mut state = self.state();
        // (After a panic here: nothing more is begun.)
        state.work = None;
        while state.running > 0 {
            state = self.idle.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        let panicked = state.panicked;
        drop(state);
        if let Err(panic) = ran {
            std::panic::resume_unwind(panic);
        }
        assert!(!panicked, "a job of landing panicked");
    }
}

/// The next number of the batch, if there is one.
fn take(state: &mut State) -> Option<(Work, usize)> {
    let work = state.work?;
    if state.next >= state.count {
        return None;
    }
    state.next += 1;
    Some((work, state.next - 1))
}

/// [`Pool::each`] on the threads kept for landing.
pub(crate) fn each(count: usize, f: &(dyn Fn(usize) + Sync)) {
    static POOL: OnceLock<&'static Pool> = OnceLock::new();
    POOL.get_or_init(|| Pool::new("victory-land", threads())).each(count, f);
}

/// [`Pool::each`] on threads kept for the title's bytes under flights' writes
/// (`VICTORY_UNDER_THREADS`, 6 with this one).
pub(crate) fn each_under(count: usize, f: &(dyn Fn(usize) + Sync)) {
    static POOL: OnceLock<&'static Pool> = OnceLock::new();
    POOL.get_or_init(|| {
        let threads = std::env::var("VICTORY_UNDER_THREADS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(6usize);
        Pool::new("victory-under", threads.clamp(1, 16))
    })
    .each(count, f);
}

/// Calls `f` with every number below `count`, on this thread and on threads
/// kept for making descriptors (`VICTORY_VIEW_THREADS`, 4 with this one, 6 for records; 1:
/// on this one alone). Those for `records`, the heaps' records copied as
/// bytes, are others than those for the views picked by index: submissions
/// wait for the first, lists for the second, and each kept the other waiting.
pub(crate) fn each_view(records: bool, count: usize, f: &(dyn Fn(usize) + Sync)) {
    static POOLS: [OnceLock<&'static Pool>; 2] = [const { OnceLock::new() }; 2];
    POOLS[usize::from(records)]
        .get_or_init(|| {
            let threads = std::env::var("VICTORY_VIEW_THREADS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(if records { 6usize } else { 4 });
            Pool::new(if records { "victory-records" } else { "victory-views" }, threads.clamp(1, 16))
        })
        .each(count, f);
}

/// A piece to land: the copy's number, the title address, its bytes.
pub(crate) type Piece = (u64, usize, usize);

/// `pieces` in the order they are landed: by the 64 KiB block of title
/// memory they lie in, those in one block in the order given (each is
/// within one block). Where one copy alone has pieces in a block, those
/// that overlap or touch are one piece: a landing's flights declare parts
/// of the same memory, and what overlapped came down and was merged twice.
/// Each with the number of the piece given that it begins with.
pub(crate) fn ordered(pieces: &[Piece]) -> Vec<(usize, usize, usize)> {
    let mut order: Vec<usize> = (0..pieces.len()).collect();
    order.sort_by_key(|&i| pieces[i].1 / BLOCK);
    let mut out: Vec<(usize, usize, usize)> = Vec::with_capacity(order.len());
    for group in order.chunk_by(|&a, &b| pieces[a].1 / BLOCK == pieces[b].1 / BLOCK) {
        let alone = group.len() > 1 && group.iter().all(|&i| pieces[i].0 == pieces[group[0]].0);
        if !alone {
            out.extend(group.iter().map(|&i| (i, pieces[i].1, pieces[i].2)));
            continue;
        }
        let mut sorted = group.to_vec();
        sorted.sort_by_key(|&i| pieces[i].1);
        let begun = out.len();
        for i in sorted {
            let (_, at, len) = pieces[i];
            match out[begun..].last_mut() {
                Some(last) if at <= last.1 + last.2 => {
                    let end = (last.1 + last.2).max(at + len);
                    count(stat::TWICE, (last.2 + len - (end - last.1)) as u64);
                    last.2 = end - last.1;
                }
                _ => out.push((i, at, len)),
            }
        }
    }
    out
}

/// Pieces (title address, bytes; in [`ordered`]'s order) as jobs: runs of
/// about [`JOB`] bytes that end where a block ends.
pub(crate) fn jobs(pieces: &[(usize, usize)]) -> Vec<std::ops::Range<usize>> {
    let mut out: Vec<std::ops::Range<usize>> = Vec::new();
    let (mut from, mut bytes) = (0, 0);
    for (i, &(at, len)) in pieces.iter().enumerate() {
        let new_block = i == 0 || pieces[i - 1].0 / BLOCK != at / BLOCK;
        if bytes >= JOB && new_block {
            out.push(from..i);
            (from, bytes) = (i, 0);
        }
        bytes += len;
    }
    if from < pieces.len() {
        out.push(from..pieces.len());
    }
    out
}

/// What earlier fetches brought, for as long as a flight they ran behind
/// has not landed: per fetch, the value the host's fence had been given
/// behind the last flight sent before it, and by copy (its number) and
/// piece the offsets it brought.
///
/// A fetch on the drawing queue runs behind everything sent before it, so
/// it brings what those flights' shaders wrote too, and the merge of it put
/// that into title memory. Their own landings flag the same pieces and
/// fetched them again, to find every byte merged. A piece that a fetch held
/// whole, behind the flight that flags it, has nothing more of that flight.
/// (Bytes left out of that merge, the title's that went up behind the
/// fetch, went up behind that flight too, and stand over what it wrote.)
#[derive(Default)]
pub(crate) struct Had(Vec<(u64, std::collections::HashMap<(u64, usize), (usize, usize)>)>);

impl Had {
    /// Flights from the one behind which `fence` is signalled on are landed
    /// next: what is of no use to them is dropped.
    pub(crate) fn landing(&mut self, fence: u64) {
        self.0.retain(|had| had.0 >= fence);
    }

    /// A fetch that ran behind every flight up to `fence` brought (copy,
    /// title address, bytes) `pieces`. They are merged before the next ask.
    pub(crate) fn fetched(&mut self, fence: u64, pieces: impl Iterator<Item = Piece>) {
        let mut all = std::collections::HashMap::new();
        for (copy, at, len) in pieces {
            // (Two parts of a block that do not touch: the longer one.)
            let had = all.entry((copy, at / BLOCK)).or_insert((at, at + len));
            if len > had.1 - had.0 {
                *had = (at, at + len);
            }
        }
        self.0.push((fence, all));
    }

    /// Whether a fetch behind the flight of `fence` brought all of the
    /// piece.
    pub(crate) fn holds(&self, fence: u64, (copy, at, len): Piece) -> bool {
        self.0.iter().any(|(behind, all)| {
            *behind >= fence && all.get(&(copy, at / BLOCK)).is_some_and(|had| had.0 <= at && at + len <= had.1)
        })
    }
}

/// Whether a piece is put through a view of ours while the runtime changes
/// a mapping too (`VICTORY_LAND_ANYTIME=0`: through the title's address, as
/// before).
///
/// While the world streams a change is under way nearly all the time (pages
/// are mapped in groups, eight threads side by side: 28 of 1,620 pieces a
/// frame went through a view of ours in run textures-4, 630 in run n03). Put
/// through the title's address a piece opens the guards of its blocks, 5,000
/// changes of protection a frame, which wait for the address-space lock the
/// mapping wants as well, and every refresh guards them again: the frame went
/// from 105 to 140 ms. The record names a run of a section only while it is
/// mapped there (it is taken out before a view goes and put in when one is
/// there), so the change is one of other memory, or one the title makes of
/// memory its shaders are writing at that moment, which it may not (its
/// fences are signalled after the landing).
fn anytime() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LAND_ANYTIME").is_none_or(|v| v != "0"))
}

/// What a job wrote beside the guards, to be noted ([`Notes::flush`]).
#[derive(Default)]
pub(crate) struct Notes {
    /// With `VICTORY_LAND_MASK=audit`: the parts the card's masks named, to
    /// check each page with a new byte against ([`mask`]).
    pub(crate) masks: Option<std::sync::Arc<Masks>>,
    /// With the audit: of the pieces this job lands (copy, block), whether
    /// each came down as its last compare saw it (hashed whole,
    /// `host::torn::Check`).
    pub(crate) as_compared: std::collections::HashMap<(usize, usize), bool>,
    /// Pages of 4 KiB, by number.
    pages: Vec<usize>,
    /// Per piece, from the first such page to the last: address, bytes.
    spans: Vec<(usize, usize)>,
    /// Per piece put beside the guards, all of it: its 64 KiB block and the
    /// copy it was landed through (which the job holds until the flush).
    landed: Vec<(usize, *const crate::shadow::Shadow)>,
}

// SAFETY: the pointers are used by the job that has the notes, in `flush`.
unsafe impl Send for Notes {}

/// Whether a copy a landing went through is noted as up to date with it
/// (`VICTORY_LAND_TAKEN=0`: it is not, and the next refresh copies the 64
/// KiB again and sends them up to the card, as before).
///
/// What a landing puts into title memory the copy holds already: the card
/// wrote it there, and a copy in the card's memory was given it on the CPU's
/// side by the same merge. But the block counted as written, for that copy
/// as for every other one, so the next refresh copied the whole block, sent
/// it up and had the card hash it again: some 900 blocks a frame landed
/// beside the guards, of the 103 MB a frame that went up (run record-1).
///
/// Why it may be left out ([`crate::shadow::Shadow::landed`]): the copy held
/// title memory's bytes of the block before the landing, if it had taken it
/// after the block's last noted write and no write was to be noted (the
/// block's bit, `crate::watch::block_published`), and the landing put the
/// same bytes into both. Only where one copy alone landed in the block.
fn taken() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LAND_TAKEN").is_none_or(|v| v != "0"))
}

/// Since the last frame-rate line: blocks landed in beside the guards, and
/// those of them the copy was noted as up to date with.
static TAKEN: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

impl Notes {
    /// At the end of a job: what it wrote beside the guards is noted.
    pub(crate) fn flush(&mut self) {
        if self.pages.is_empty() {
            return;
        }
        let noting = std::time::Instant::now();
        let (now, blocks) = crate::watch::landed_beside(&self.pages, &self.spans);
        TAKEN[0].fetch_add(blocks.len() as u64, Ordering::Relaxed);
        if taken() {
            for (block, before) in blocks {
                let mut through = self.landed.iter().filter(|l| l.0 == block).map(|l| l.1);
                let Some(copy) = through.next() else {
                    continue;
                };
                if !copy.is_null() && through.all(|other| other == copy) {
                    // SAFETY: the job holds its copies until this is done.
                    let copy = unsafe { &*copy };
                    TAKEN[1].fetch_add(u64::from(copy.landed(block, before, now)), Ordering::Relaxed);
                }
            }
        }
        self.pages.clear();
        self.spans.clear();
        self.landed.clear();
        spent(stat::NOTES, noting);
    }
}

/// Lands one piece: `parts` (offsets from and to) of the bytes at `now`,
/// which the card wrote, go into title memory from `title` on and into
/// `held` ([`crate::safecopy::merge`] says how, and what `take` is). The
/// piece lies in one 64 KiB block of title memory. Returns the bytes put.
///
/// # Safety
/// `now` and `held` are ours from 0 to the last part's end, and nothing but
/// the card writes `now` there, nothing but this call `held`.
pub(crate) unsafe fn piece(
    title: usize,
    now: *const u8,
    held: *mut u8,
    parts: &[(usize, usize)],
    take: bool,
    notes: &mut Notes,
    copy: *const crate::shadow::Shadow,
) -> u64 {
    // SAFETY: the caller's.
    unsafe { piece_at(title, now, held, parts, take, notes, beside_on(), copy) }
}

/// [`piece`], and whether a view of ours is looked for.
///
/// # Safety
/// [`piece`]'s.
#[allow(clippy::too_many_arguments)]
unsafe fn piece_at(
    title: usize,
    now: *const u8,
    held: *mut u8,
    parts: &[(usize, usize)],
    take: bool,
    notes: &mut Notes,
    beside: bool,
    copy: *const crate::shadow::Shadow,
) -> u64 {
    let Some(end) = parts.last().map(|p| p.1) else {
        return 0;
    };
    // The canary: a piece stays inside the title memory its copy is of.
    if !copy.is_null() {
        // SAFETY: the caller's copy, alive for the call.
        let (from, to) = unsafe { (*copy).title_range() };
        let first = parts.first().map_or(0, |p| p.0);
        crate::writes::within(crate::writes::Writer::Land, from, to, title + first, title + end, &|| {
            format!("a landed piece of {} parts from its copy's offset {:#x}", parts.len(), title + first - from.min(title + first))
        });
    }
    // From here until the piece is put the runtime changes no mapping: our
    // view's address stays where the title sees `title`. Not waited for: if
    // a change is under way, what the record of the views says now does
    // ([`anytime`]), or the title's own address.
    let reading = beside.then(crate::watch::title_memory_reading_now).flatten();
    let beside = if reading.is_some() || beside && anytime() { crate::inplace::beside(title, end) } else { None };
    count(stat::PIECES, 1);
    count(if beside.is_some() { stat::BESIDE } else { stat::DIRECT }, 1);
    // The pages that differ, before any is written: none, and the guard
    // stays; else it is opened once for the piece. Through a view of ours
    // the same look leaves the pages nothing changed out of the merge
    // ([`check`]).
    let mut differing = [true; BLOCK / PAGE + 1];
    let base = title / PAGE;
    let check_mode = check();
    // With `audit`: the pages the look found the same (merged all the same).
    let mut same_seen = [false; BLOCK / PAGE + 1];
    if beside.is_some() && check_mode != Check::Off {
        let looking = std::time::Instant::now();
        for_pages(title, parts, |from, n| {
            // SAFETY: the caller's.
            let differs = unsafe { crate::safecopy::differ(now.add(from), held.add(from), n) };
            if !differs {
                let page = (title + from) / PAGE - base;
                CHECKED[1].fetch_add(1, Ordering::Relaxed);
                if check_mode == Check::Audit {
                    same_seen[page] = true;
                } else {
                    differing[page] = false;
                }
            }
            CHECKED[0].fetch_add(1, Ordering::Relaxed);
        });
        CHECKED[2].fetch_add(looking.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
    // Through the title's own address: the stretch told before the bytes go
    // in, told again with its other addresses after (`watch::landed_direct`).
    let mut direct: Option<(usize, usize)> = None;
    if beside.is_none() {
        drop(reading);
        differing.fill(false);
        for_pages(title, parts, |from, n| {
            // SAFETY: the caller's.
            if unsafe { crate::safecopy::differ(now.add(from), held.add(from), n) } {
                differing[(title + from) / PAGE - base] = true;
            }
        });
        let Some(first) = differing.iter().position(|&d| d) else {
            for_pages(title, parts, |_, _| count(stat::PAGES, 1));
            return 0;
        };
        let last = differing.iter().rposition(|&d| d).unwrap_or(first);
        let (from, to) = (((base + first) * PAGE).max(title), ((base + last + 1) * PAGE).min(title + end));
        let opening = std::time::Instant::now();
        crate::watch::landing(from, to - from);
        spent(stat::NOTES, opening);
        direct = Some((from, to));
    }
    let into = beside.unwrap_or(title);
    let since = crate::watch::changes();
    let (mut pages, mut new_pages, mut blocks, mut dwords, mut missing) = (0, 0u64, 0, 0, 0);
    let mut span: Option<(usize, usize)> = None;
    for_pages(title, parts, |from, n| {
        pages += 1;
        if !differing[(title + from) / PAGE - base] {
            return;
        }
        // SAFETY: the caller's; title memory, by an address that shows it
        // (`beside`) or the title's own.
        let merge = |take| unsafe { crate::safecopy::merge(into.wrapping_add(from) as *mut u8, now.add(from), held.add(from), n, take) };
        // `VICTORY_WRITE_RING`: the bytes the card changed, before the
        // merge takes them into `held`.
        // SAFETY: the caller's; a page's part (n <= 4 KiB).
        let changed = victory_core::writering::on().then(|| unsafe { changed_in_page(now.add(from), held.add(from), n) }).flatten();
        // The audit of the card's masks: of a page they leave out, whether
        // the card's bytes differ from ours, looked at before the merge
        // writes any (`audit_of`).
        let audited = notes.masks.as_ref().and_then(|m| Some((m, m.named(copy as usize, title + from)?)));
        // SAFETY: the caller's; a page's part.
        let differs_before = audited.filter(|a| !a.1).map(|_| unsafe { crate::safecopy::differ(now.add(from), held.add(from), n) });
        // And then whether the CPU's side is what the last landing put there.
        // (The whole page of the CPU's side, also where this piece merges a
        // stretch of it: the piece's own pages lie in its copy.)
        let whole_page = (title + from) & !(PAGE - 1);
        let page_in_piece = whole_page >= title && whole_page + PAGE <= title + end;
        let held_as_put = (differs_before == Some(true) && page_in_piece)
            .then(|| {
                let was = put_as((copy as usize, whole_page / BLOCK), whole_page % BLOCK / PAGE)?;
                // SAFETY: the caller's; a page of the CPU's side inside the piece.
                let held = unsafe { std::slice::from_raw_parts(held.add(whole_page - title).cast_const(), PAGE) };
                Some(part_hash(held, (whole_page % BLOCK / PAGE) as u32) == was)
            })
            .flatten();
        // (`VICTORY_TAKE_ONCE`: marked before the merges put anything,
        // stamped after them if they put a word.)
        let mut writing = crate::take_once::writing(crate::writes::Writer::Land, title + from, n);
        let merging = std::time::Instant::now();
        let mut done = merge(take && beside.is_some());
        if beside.is_some() {
            CHECKED[3].fetch_add(merging.elapsed().as_nanos() as u64, Ordering::Relaxed);
            CHECKED[4].fetch_add(1, Ordering::Relaxed);
        }
        if same_seen[(title + from) / PAGE - base] && done.new > 0 {
            // The look said the same, the merge found a new byte: the look
            // would have left it out.
            CHECKED[5].fetch_add(1, Ordering::Relaxed);
            let said = CHECKED[6].fetch_add(1, Ordering::Relaxed) + 1;
            if said <= 16 || said.is_power_of_two() {
                tracing::warn!(
                    said,
                    page = format_args!("{:#x}", title + from),
                    "VICTORY_LAND_CHECK=audit: a page the look found as held had a new byte in the merge"
                );
            }
        }
        if !done.there && beside.is_none() {
            // Away only while the runtime changes a mapping beside it: the
            // rest of it when that is done. What is still not there then is
            // taken as the caller says.
            let mut put = done.dwords;
            let again = crate::watch::again_after_change(since, || {
                done = merge(false);
                put += done.dwords;
                done.there
            });
            if !again && take {
                done = merge(true);
                put += done.dwords;
            }
            done.dwords = put;
            // (What was new to the first try was new.)
            done.new = done.new.max(1);
        }
        if done.dwords == 0 {
            writing.nothing();
        }
        drop(writing);
        if done.dwords > 0
            && let Some((a, b)) = changed
        {
            crate::writes::note(crate::writes::Writer::Land, title + from + a, b - a);
        }
        if notes.masks.is_some() {
            // SAFETY: the caller's; a page's part.
            unsafe { after_merge(title + from, now.add(from), held.add(from).cast_const(), n, beside.is_some(), done.there) };
        }
        if let Some((masks, named)) = audited {
            let page = (title + from) & !(PAGE - 1);
            let as_compared = notes.as_compared.get(&(copy as usize, page / BLOCK)).copied();
            let verdict = match audit_of(named, differs_before, done.new > 0, masks.later_covers(copy as usize, page), as_compared) {
                Audit::Real if held_as_put == Some(false) => Audit::CpuChanged,
                Audit::Real if skipped_last(copy as usize, page) => Audit::Skipped,
                verdict => verdict,
            };
            if verdict != Audit::Nothing {
                MASKED[verdict as usize].fetch_add(1, Ordering::Relaxed);
            }
            if verdict == Audit::Real {
                let said = MASKED[MASK_SAID].fetch_add(1, Ordering::Relaxed) + 1;
                if said <= 16 || said.is_power_of_two() {
                    // SAFETY: the caller's copy, alive for the call.
                    let (copy_from, copy_to) = if copy.is_null() { (0, 0) } else { unsafe { (*copy).title_range() } };
                    tracing::warn!(
                        said,
                        page = format_args!("{page:#x}"),
                        part = page % BLOCK / PAGE,
                        copy = format_args!("{copy_from:#x}..{copy_to:#x}"),
                        piece = format_args!("{:#x}..{:#x}", title + parts.first().map_or(0, |p| p.0), title + end),
                        named = format_args!("{:#06x}", masks.parts_of(copy as usize, page)),
                        history = history_text(copy as usize, page / BLOCK),
                        "VICTORY_LAND_MASK=audit: a page with a new byte that the card's masks left out, and no later flight declared it \
                         (a real miss)"
                    );
                }
            }
        }
        blocks += done.new;
        dwords += done.dwords;
        missing += u64::from(!done.there);
        if done.new > 0 {
            new_pages += 1;
            if beside.is_some() {
                let page = (title + from) / PAGE;
                // (Two parts in one page.)
                if notes.pages.last() != Some(&page) {
                    notes.pages.push(page);
                }
                let s = span.get_or_insert((title + from, title + from + n));
                s.1 = title + from + n;
            }
        }
    });
    if let Some((from, to)) = direct {
        let telling = std::time::Instant::now();
        crate::watch::landed_direct(from, to - from);
        spent(stat::NOTES, telling);
    }
    if notes.masks.is_some() {
        skipped_note(copy as usize, title, parts);
    }
    if let Some((from, to)) = span {
        notes.spans.push((from, to - from));
        // Not through a copy that is not to be noted, if that is asked: the
        // block then has two.
        let through = if missing == 0 { copy } else { std::ptr::null() };
        notes.landed.push((title / BLOCK, through));
    }
    count(stat::NEW_PIECES, u64::from(new_pages > 0));
    count(stat::PAGES, pages);
    count(stat::NEW_PAGES, new_pages);
    count(stat::NEW_BLOCKS, blocks);
    count(stat::DWORDS, dwords);
    count(stat::MISSING, missing);
    crate::shadow::PUT[0].fetch_add(u64::from(dwords > 0), Ordering::Relaxed);
    crate::shadow::PUT[2].fetch_add(dwords * 4, Ordering::Relaxed);
    dwords * 4
}

/// The bytes of `now` (the card's, read once) that differ from `held`
/// (ours), as [`crate::writes::changed_span`]; `n` is at most a page.
///
/// # Safety
/// Both hold `n` bytes; nothing but the card writes `now`, nothing else `held`.
unsafe fn changed_in_page(now: *const u8, held: *const u8, n: usize) -> Option<(usize, usize)> {
    // From both ends, 8 bytes at a time then the byte: what the card
    // changed is found without reading the bytes between (a page the card
    // changed is read whole by the merge anyway).
    // SAFETY: inside both (the caller's).
    let differs8 = |i: usize| unsafe {
        now.add(i).cast::<u64>().read_unaligned() != held.add(i).cast::<u64>().read_unaligned()
    };
    // SAFETY: as above.
    let differs = |i: usize| unsafe { now.add(i).read_volatile() != held.add(i).read() };
    let mut i = 0;
    while i + 8 <= n && !differs8(i) {
        i += 8;
    }
    let first = (i..(i + 8).min(n)).find(|&k| differs(k))?;
    let mut j = n;
    while j >= first + 8 && !differs8(j - 8) {
        j -= 8;
    }
    let last = (first..j).rev().find(|&k| differs(k)).unwrap_or(first);
    Some((first, last + 1))
}

/// `parts` of a piece that begins at `title`, cut where 4 KiB pages of title
/// memory end: offset and bytes.
fn for_pages(title: usize, parts: &[(usize, usize)], mut f: impl FnMut(usize, usize)) {
    for &(from, to) in parts {
        let mut at = from;
        while at < to {
            let n = (PAGE - (title + at) % PAGE).min(to - at);
            f(at, n);
            at += n;
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod mask_tests {
    use super::{Audit, BLOCK, Folded, Mask, Masks, PAGE, audit_of, fold_mask, parse_mask, part_runs};

    const KNOWN: u32 = 0x8000_0000;

    /// Two flights landed together, or two ranges of one flight over the same
    /// piece: each compare names what changed since the hashes it compared
    /// with were stored, and the piece's parts are all of them (the first
    /// compare's alone was what the audit of 2026-11-27 23:19 found short).
    #[test]
    fn the_masks_of_every_compare_of_a_piece_are_joined() {
        let mut f = Folded::default();
        fold_mask(&mut f, Some((true, KNOWN | 0b0001)));
        fold_mask(&mut f, Some((true, KNOWN | 0b0110)));
        // A compare that found the piece as it was (after another stored).
        fold_mask(&mut f, Some((false, KNOWN)));
        assert_eq!(f.parts(), Some(0b0111));
    }

    #[test]
    fn a_compare_with_no_mask_or_an_empty_flagged_one_makes_the_piece_whole() {
        // Not compared.
        let mut f = Folded::default();
        fold_mask(&mut f, Some((true, KNOWN | 1)));
        fold_mask(&mut f, None);
        assert_eq!(f.parts(), None);
        // A piece not on a block of title memory: no mask.
        let mut f = Folded::default();
        fold_mask(&mut f, Some((true, 0)));
        assert_eq!(f.parts(), None);
        // Flagged, and no part's hash changed: its parts' hashes were stored
        // by another group of the pass first.
        let mut f = Folded::default();
        fold_mask(&mut f, Some((true, KNOWN | 4)));
        fold_mask(&mut f, Some((true, KNOWN)));
        assert_eq!(f.parts(), None);
        // Nothing at all: whole too (a piece fetched that no mask names).
        assert_eq!(Folded::default().parts(), None);
    }

    /// A flight declared parts 0-3 of a piece and wrote part 9 too (through
    /// another view): its compare named 9 and stored its hash, its range did
    /// not take it. A later landing whose range holds 9 takes it, though no
    /// compare names 9 again: what the audit of 2026-11-27 23:54 would call
    /// a real miss on a page written every frame.
    #[test]
    fn parts_changed_outside_a_landing_s_ranges_are_owed_to_the_next() {
        let block = 3 * BLOCK;
        let mut first = Folded::default();
        fold_mask(&mut first, Some((true, KNOWN | 1 << 1 | 1 << 9)));
        first.cover(super::parts_held(block, block + 4 * PAGE));
        let owed = super::owed_step(&mut first, 0);
        assert_eq!(first.parts(), Some(1 << 1 | 1 << 9));
        assert_eq!(owed, 1 << 9);
        // The next: its compare names 12, its range holds 8-15.
        let mut next = Folded::default();
        fold_mask(&mut next, Some((true, KNOWN | 1 << 12)));
        next.cover(super::parts_held(block + 8 * PAGE, block + BLOCK));
        let owed = super::owed_step(&mut next, owed);
        assert_eq!(next.parts(), Some(1 << 9 | 1 << 12));
        assert_eq!(owed, 0);
        // A landing that does not fetch the piece (no compare flagged it)
        // keeps what is owed, whatever its ranges hold.
        let mut quiet = Folded::default();
        fold_mask(&mut quiet, Some((false, KNOWN)));
        quiet.cover(u16::MAX);
        assert_eq!(super::owed_step(&mut quiet, 1 << 4), 1 << 4);
    }

    /// A part that came down after its compare (a later writer) is owed:
    /// the next landing that fetches the piece takes it again, so that a
    /// part set back to what the compare saw (its hash then as stored, named
    /// by no compare) does not keep the later bytes (the audit of 2026-11-28
    /// 00:46: parts named in one landing, left out in the next, as compared).
    #[test]
    fn parts_that_came_down_after_their_compare_are_owed() {
        let block = 9 * BLOCK;
        let bytes: Vec<u8> = (0..BLOCK).map(|i| (i * 7 % 251) as u8).collect();
        let hashes: [u32; 16] = std::array::from_fn(|q| super::part_hash(&bytes[q * PAGE..(q + 1) * PAGE], q as u32));
        let mut later = bytes.clone();
        later[3 * PAGE + 100] ^= 1;
        let at = |from: usize| later.as_ptr() as usize + from;
        // The CPU side as the merge left it: the bytes compared (read only
        // with the audit).
        let held = bytes.as_ptr() as usize - block;
        let key = (77usize, block / BLOCK);
        // The piece's first half came down; part 3 not as compared.
        let mut l = super::Landed::default();
        // SAFETY (each): stretches of `later`.
        unsafe { l.look(key, &[(block, block + 8 * PAGE, at(0))], usize::MAX, held, &hashes) };
        assert_eq!(l.ahead, [(key, 1 << 3)]);
        // Two stretches cut inside part 5 (two declared ranges where they
        // meet, `ordered`): part 5 is whole, and as compared.
        let mut l = super::Landed::default();
        let cut = 5 * PAGE + 1000;
        unsafe { l.look(key, &[(block + 4 * PAGE, block + cut, at(4 * PAGE)), (block + cut, block + 6 * PAGE, at(cut))], usize::MAX, held, &hashes) };
        assert!(l.ahead.is_empty());
        // Cut so, with part 5 changed in its second stretch: told.
        later[cut + 7] ^= 1;
        let mut l = super::Landed::default();
        let at = |from: usize| later.as_ptr() as usize + from;
        unsafe { l.look(key, &[(block + 4 * PAGE, block + cut, at(4 * PAGE)), (block + cut, block + 6 * PAGE, at(cut))], usize::MAX, held, &hashes) };
        assert_eq!(l.ahead, [(key, 1 << 5)]);
        // A part that came down only in part, or past the copy's end, is
        // owed: what came of it cannot be told (part 5 is still not as
        // compared).
        let mut l = super::Landed::default();
        unsafe { l.look(key, &[(block + 3 * PAGE + 1, block + 8 * PAGE, at(3 * PAGE + 1))], block + 7 * PAGE, held, &hashes) };
        assert_eq!(l.ahead, [(key, 1 << 3 | 1 << 5 | 1 << 7)]);
    }

    /// A copy at its place in a list: the CPU's side took the CPU's bytes,
    /// the card's what the list copied; the parts are owed, and the next
    /// landing of the piece takes them whatever its compare names.
    #[test]
    fn parts_a_copy_at_its_place_wrote_are_owed() {
        let block = 13 * BLOCK;
        let copy = 0x7070usize;
        let mut owed = std::collections::HashMap::new();
        // Across a block's end: two blocks, the parts each touches.
        let went = super::owe_range(&mut owed, copy, block + 2 * PAGE + 8, block + BLOCK + PAGE + 1);
        assert_eq!(went, [(13, 0xfffc), (14, 0b11)]);
        assert_eq!(owed[&(copy, 13)], 0xfffc);
        // The next landing's compare names nothing there (the card's bytes
        // are what it held), its range holds the block: it takes them.
        let mut f = Folded::default();
        fold_mask(&mut f, Some((true, KNOWN | 1)));
        f.cover(u16::MAX);
        assert_eq!(super::owed_step(&mut f, owed[&(copy, 13)]), 0);
        assert_eq!(f.parts(), Some(0xfffd));
    }

    /// Bytes a merge leaves out (between its parts: the CPU's own, not sent
    /// up or sent after the fetch) are the CPU's: a page with them is no
    /// miss in the next landing either.
    #[test]
    fn the_parts_a_merge_left_out_are_noted() {
        let block = 11 * BLOCK;
        assert_eq!(super::gap_parts(block + 100, block + 200), 1);
        assert_eq!(super::gap_parts(block + PAGE - 1, block + PAGE + 1), 0b11);
        let copy = 0x5150usize;
        // A piece merged in two parts, a gap inside part 6.
        super::skipped_note(copy, block, &[(0, 6 * PAGE + 10), (6 * PAGE + 60, BLOCK)]);
        assert!(super::skipped_last(copy, block + 6 * PAGE));
        assert!(!super::skipped_last(copy, block + 7 * PAGE));
        // The next landing merges all of it: the one before's gap still counts.
        super::skipped_note(copy, block, &[(0, BLOCK)]);
        assert!(super::skipped_last(copy, block + 6 * PAGE));
        super::skipped_note(copy, block, &[(0, BLOCK)]);
        assert!(!super::skipped_last(copy, block + 6 * PAGE));
    }

    #[test]
    fn a_range_holds_the_parts_inside_it_whole() {
        let block = 5 * BLOCK;
        assert_eq!(super::parts_held(block, block + BLOCK), u16::MAX);
        assert_eq!(super::parts_held(block + 1, block + 2 * PAGE), 0b10);
        assert_eq!(super::parts_held(block + PAGE, block + PAGE + 100), 0);
    }

    #[test]
    fn events_read_as_the_audit_says_them() {
        assert_eq!(super::Event::Compare(7, 2, false).to_string(), "compare#7 mode 2");
        assert_eq!(super::Event::Seen(8, (true, KNOWN | 4)).to_string(), "landed#8 flag 1 mask 0x80000004");
        assert_eq!(super::Event::Rehash(9).to_string(), "rehash#9");
        assert_eq!(super::Event::Rehashed(9, KNOWN | 8).to_string(), "landed#9 rehash mask 0x80000008");
    }

    #[test]
    fn the_audit_tells_real_misses_from_false_alarms() {
        // Named.
        assert_eq!(audit_of(true, None, true, false, None), Audit::Named);
        assert_eq!(audit_of(true, None, false, true, None), Audit::Nothing);
        // Left out, the card's bytes new, nobody later: a real miss.
        assert_eq!(audit_of(false, Some(true), true, false, None), Audit::Real);
        // Left out, new, a flight still in the line declared it.
        assert_eq!(audit_of(false, Some(true), true, true, None), Audit::Later);
        // Left out, the merge said new, the bytes were ours: away.
        assert_eq!(audit_of(false, Some(false), true, false, None), Audit::Away);
        assert_eq!(audit_of(false, Some(false), true, true, None), Audit::Away);
        // Left out and nothing new.
        assert_eq!(audit_of(false, Some(false), false, false, None), Audit::Left);
        // Hashed whole: not as its last compare saw it, written after it
        // (by a flight that declared it or not); as it saw it, a real miss
        // whatever later flights declared.
        assert_eq!(audit_of(false, Some(true), true, false, Some(false)), Audit::After);
        assert_eq!(audit_of(false, Some(true), true, true, Some(true)), Audit::Real);
        assert_eq!(audit_of(false, Some(false), false, false, Some(false)), Audit::Left);
    }

    #[test]
    fn part_hashes_tell_bytes_and_places_apart() {
        let a: Vec<u8> = (0..PAGE).map(|i| (i.wrapping_mul(2_654_435_761) >> 9) as u8).collect();
        let h = super::part_hash(&a, 4);
        assert_ne!(h, super::part_hash(&a, 5));
        let mut b = a.clone();
        b[4095] ^= 0x80;
        assert_ne!(h, super::part_hash(&b, 4));
        // Two 16-byte runs swapped.
        let mut c = a.clone();
        c.copy_within(0..16, 2048);
        c[..16].copy_from_slice(&a[2048..2064]);
        assert_ne!(h, super::part_hash(&c, 4));
    }

    /// A rehash after ranges went up stores what the card's side holds: a
    /// write no compare saw (a view nobody declared) is in its hashes, and
    /// no later compare names it. What the rehash's compare found changed is
    /// owed, taken by the first landing whose ranges hold it (the histories
    /// of 2026-11-28 00:23: "rehash#116044, compare#116048 mode 2", a part
    /// left out every frame).
    #[test]
    fn what_a_rehash_found_changed_is_owed() {
        let block = 2 * BLOCK;
        let mut f = Folded::default();
        super::fold_unseen(&mut f, KNOWN | 1 << 3);
        // The landing's compare flags other parts; its range holds part 3.
        fold_mask(&mut f, Some((true, KNOWN | 1 << 5)));
        f.cover(super::parts_held(block, block + BLOCK));
        assert_eq!(super::owed_step(&mut f, 0), 0);
        assert_eq!(f.parts(), Some(1 << 3 | 1 << 5));
        // Not fetched: owed.
        let mut quiet = Folded::default();
        super::fold_unseen(&mut quiet, KNOWN | 1 << 3);
        fold_mask(&mut quiet, Some((false, KNOWN)));
        assert_eq!(super::owed_step(&mut quiet, 0), 1 << 3);
        // A rehash of a piece with no mask that changed: all of it.
        let mut all = Folded::default();
        super::fold_unseen(&mut all, 1);
        assert_eq!(super::owed_step(&mut all, 0), u16::MAX);
        // Nothing changed, nothing owed.
        let mut none = Folded::default();
        super::fold_unseen(&mut none, KNOWN);
        super::fold_unseen(&mut none, 0);
        assert_eq!(super::owed_step(&mut none, 0), 0);
    }

    #[test]
    fn later_flights_cover_the_pages_they_declared_of_their_copy() {
        let mut m = Masks::default();
        m.later(vec![(9, 0x20000 + 10, 0x20000 + 20), (2, 0x10000, 0x10000 + 3 * PAGE)]);
        assert!(m.later_covers(2, 0x10000 + 2 * PAGE));
        assert!(!m.later_covers(2, 0x10000 + 3 * PAGE));
        assert!(m.later_covers(9, 0x20000));
        assert!(!m.later_covers(9, 0x20000 + PAGE));
        assert!(!m.later_covers(3, 0x10000));
    }

    #[test]
    fn the_mask_is_off_unless_asked() {
        assert_eq!(parse_mask(None), Mask::Off);
        assert_eq!(parse_mask(Some("1")), Mask::On);
        assert_eq!(parse_mask(Some("audit")), Mask::Audit);
        assert_eq!(parse_mask(Some("x")), Mask::Off);
    }

    #[test]
    fn one_compare_names_parts_only_where_it_is_known_and_not_empty() {
        let one = |flagged: bool, mask: u32| {
            let mut f = Folded::default();
            fold_mask(&mut f, Some((flagged, mask)));
            f.parts()
        };
        assert_eq!(one(true, 0), None);
        assert_eq!(one(true, 0x0000_0005), None);
        assert_eq!(one(true, 0x8000_0000), None);
        assert_eq!(one(true, 0x8000_0005), Some(5));
        assert_eq!(one(true, 0x8000_ffff), Some(0xffff));
    }

    #[test]
    fn parts_are_cut_to_the_piece_and_joined() {
        let block = 7 * BLOCK;
        assert_eq!(part_runs(block, block + BLOCK, 0b11), [(block, block + 2 * PAGE)]);
        assert_eq!(
            part_runs(block, block + BLOCK, 1 | 1 << 15),
            [(block, block + PAGE), (block + 15 * PAGE, block + BLOCK)]
        );
        // A piece cut to a declared range inside its block.
        assert_eq!(part_runs(block + 100, block + 3 * PAGE + 7, 0b1111), [(block + 100, block + 3 * PAGE + 7)]);
        assert!(part_runs(block, block + PAGE, 0b10).is_empty());
    }

    #[test]
    fn masks_say_a_page_is_named_by_its_block() {
        let mut m = Masks::default();
        m.note(1, 3 * BLOCK + 5, 0b100);
        assert_eq!(m.named(1, 3 * BLOCK + 2 * PAGE + 9), Some(true));
        assert_eq!(m.named(1, 3 * BLOCK), Some(false));
        assert_eq!(m.named(2, 3 * BLOCK), None);
        assert_eq!(m.named(1, 4 * BLOCK), None);
    }
}

#[cfg(test)]
mod check_tests {
    use super::{Check, parse_check};

    #[test]
    fn the_look_is_off_unless_asked() {
        assert_eq!(parse_check(None), Check::Off);
        assert_eq!(parse_check(Some("1")), Check::On);
        assert_eq!(parse_check(Some("audit")), Check::Audit);
        assert_eq!(parse_check(Some("x")), Check::Off);
    }

    /// What the look saves: the merge of pages as held against the look at
    /// them, and the merge of pages the card changed, past the caches.
    /// `cargo test --release -p victory-gpu --lib land::check_tests::timed -- --ignored --nocapture`
    #[test]
    #[ignore = "times the landing's merge against the look; run by hand with --nocapture"]
    fn timed_look_against_merge() {
        if !crate::safecopy::on() {
            return;
        }
        const SIZE: usize = 256 << 20;
        let now: Vec<u8> = (0..SIZE).map(|i| (i * 7 % 253) as u8).collect();
        let base = now.clone();
        let mut held = base.clone();
        let mut title = base.clone();
        let best = |f: &mut dyn FnMut() -> std::time::Duration| (0..3).map(|_| f()).min().unwrap();
        let mbs = |d: std::time::Duration| SIZE as f64 / 1e6 / d.as_secs_f64().max(1e-9);
        let look = best(&mut || {
            let t = std::time::Instant::now();
            let mut any = 0usize;
            for at in (0..SIZE).step_by(4096) {
                // SAFETY: inside both.
                any += usize::from(unsafe { crate::safecopy::differ(now.as_ptr().add(at), held.as_ptr().add(at), 4096) });
            }
            std::hint::black_box(any);
            t.elapsed()
        });
        let merge_same = best(&mut || {
            let t = std::time::Instant::now();
            for at in (0..SIZE).step_by(4096) {
                // SAFETY: inside the three.
                std::hint::black_box(unsafe {
                    crate::safecopy::merge(title.as_mut_ptr().add(at), now.as_ptr().add(at), held.as_mut_ptr().add(at), 4096, true)
                });
            }
            t.elapsed()
        });
        // Half the pages with a changed dword each in 32 blocks of 128.
        let mut changed = now.clone();
        for page in (0..SIZE / 4096).filter(|p| p % 2 == 0) {
            for k in 0..32 {
                changed[page * 4096 + k * 128] ^= 1;
            }
        }
        let merge_changed = best(&mut || {
            held.copy_from_slice(&base);
            title.copy_from_slice(&base);
            let t = std::time::Instant::now();
            for at in (0..SIZE).step_by(4096) {
                // SAFETY: inside the three.
                std::hint::black_box(unsafe {
                    crate::safecopy::merge(title.as_mut_ptr().add(at), changed.as_ptr().add(at), held.as_mut_ptr().add(at), 4096, true)
                });
            }
            t.elapsed()
        });
        println!(
            "LANDPROBE: the look {:.0} MB/s; the merge of pages as held {:.0} MB/s; the merge of half the pages changed {:.0} MB/s",
            mbs(look),
            mbs(merge_same),
            mbs(merge_changed)
        );
    }

    /// The merge of a page whose bytes are all as held puts nothing and
    /// counts nothing: leaving it out is the same.
    #[test]
    fn a_page_as_held_merges_to_nothing() {
        if !crate::safecopy::on() {
            return;
        }
        let now = vec![9u8; 4096];
        let mut held = now.clone();
        let mut title = vec![1u8; 4096];
        // SAFETY: three pages of ours.
        let done = unsafe { crate::safecopy::merge(title.as_mut_ptr(), now.as_ptr(), held.as_mut_ptr(), 4096, true) };
        assert_eq!((done.new, done.dwords), (0, 0));
        assert!(title.iter().all(|&b| b == 1));
        // SAFETY: as above.
        assert!(!unsafe { crate::safecopy::differ(now.as_ptr(), held.as_ptr(), 4096) });
    }
}
