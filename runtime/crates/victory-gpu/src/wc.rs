//! Title memory the title asked for as write-combined, which the console's
//! CPU writes and does not read back.
//!
//! - `VICTORY_WC_NO_BACK=1` (off by default): what shaders write into such
//!   memory stays on the card ([`no_back`], [`decide`]).
//! - `VICTORY_WC_STATS=1` (off by default): a line every second of what is
//!   copied up and back by the kind of title memory it lies in ([`line`]).
//!
//! `xmem` reports the protection of every allocation the title makes
//! ([`title_memory_protection`]); the newest one asked for an address
//! holds. Off (neither switch set), nothing is noted and every call here
//! returns at once.
//!
//! Ported from luisaugustz/VIctory `belo-rx-v10` (icecreammule277-dot:
//! cab8a6d, a78f788, 8b12def, 5cd64b2, 79c9566, 0834177; merged in
//! ce57e9f), compared with MTrv0/VIctory-AMD-UM d541332 and
//! advantyx/VIctyx 69b3f09, 7086565 (readmet3xt-lab), whose 1 MiB minimum
//! is the default here.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{OnceLock, RwLock};

/// What the title asked a range of its memory to be.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum Kind {
    /// Nothing noted there (host memory, the image, memory not from `xmem`).
    Unknown = 0,
    /// Cached for the CPU (neither bit below).
    Cached = 1,
    /// The console's write-combined bit (0x400): the CPU writes it only.
    WriteCombined = 2,
    /// The console's uncached bit (0x200).
    Uncached = 3,
    /// A placeholder physical pages are mapped into: views of sections,
    /// which no write watch sees (copied whole, never left on the card).
    Views = 4,
}

const KINDS: usize = 5;
const NAMES: [&str; KINDS] = ["unknown", "cached", "write-combined", "uncached", "page views"];

/// The console's protection bits for how the CPU reaches memory.
const UNCACHED: u32 = 0x200;
const WRITE_COMBINED: u32 = 0x400;
/// The host's `MEM_RESERVE_PLACEHOLDER`.
const MEM_RESERVE_PLACEHOLDER: u32 = 0x4_0000;

/// The kind of memory asked for with the console's `protect` and the host's
/// allocation type `host_kind`.
pub(crate) fn kind_of(protect: u32, host_kind: u32) -> Kind {
    if host_kind & MEM_RESERVE_PLACEHOLDER != 0 {
        Kind::Views
    } else if protect & WRITE_COMBINED != 0 {
        Kind::WriteCombined
    } else if protect & UNCACHED != 0 {
        Kind::Uncached
    } else {
        Kind::Cached
    }
}

/// `VICTORY_WC_NO_BACK=1` (off by default; A/B-able in diagnostics builds):
/// what shaders write into a title buffer's copy in the card's memory, in a
/// range that lies all in write-combined title memory, is not copied back:
/// no snapshot, no compare, no fetch, no merge. The card keeps it, as a PC
/// title keeps what its GPU writes; title memory there keeps older bytes.
/// The console's CPU does not read write-combined memory back (belorx_8:
/// all 46 MB a frame of the copy-back went there; MTrv0 on an RX 9070 XT:
/// 47.6 -> 40.7 ms a frame standing).
///
/// Kept on the card only where it holds ([`decide`]): ranges of
/// [`no_back_min`] or more (smaller results the CPU does read: with 64 KiB
/// cutscenes went near black, VIctyx 7086565), in a copy with a side in the
/// card's memory (a copy in the PC's memory is what shaders write, and a
/// refresh would go over it), whose memory is known to be watched by the
/// kernel or by our guards (else a refresh cannot tell what the CPU wrote
/// there, 0834177), and that no CPU work of ours was found reading (a
/// buffer copy, a fill, a texture of the title's would read older bytes:
/// [`cpu_read`]).
pub(crate) fn no_back() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_WC_NO_BACK") {
        return on;
    }
    no_back_asked()
}

fn no_back_asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_WC_NO_BACK"))
}

/// `VICTORY_WC_STATS=1`: the line of copies up and back by kind.
fn stats() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_WC_STATS"))
}

/// Whether the title's memory is sorted by kind: for the stats, or because
/// [`no_back`] is or may be on (named in `VICTORY_AB`).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        #[cfg(feature = "diagnostics")]
        if crate::ab::bit("VICTORY_WC_NO_BACK").is_some() {
            return true;
        }
        stats() || no_back_asked()
    })
}

/// `VICTORY_WC_NO_BACK_MIN_KB` (1024 unless set): smaller ranges are
/// copied back as before.
pub(crate) fn no_back_min() -> usize {
    static MIN: OnceLock<usize> = OnceLock::new();
    *MIN.get_or_init(|| {
        std::env::var("VICTORY_WC_NO_BACK_MIN_KB").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(1024) << 10
    })
}

/// `VICTORY_WC_KEEP_STORES=1` (off): a copy the card keeps ranges of sends up
/// only the dwords the title changed (`Shadow::keep_stores`, the path of
/// `VICTORY_SEND_CHANGED` for that copy). Off, the 64 KiB pages written since
/// go up whole, as for any copy, and take back what shaders wrote in them
/// beside the CPU's bytes. On, a value the title writes over the same value
/// is not seen (79c9566, made a switch of its own in 0834177).
pub(crate) fn keep_stores() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_WC_KEEP_STORES"))
}

/// Why shaders' writes into write-combined title memory are copied back.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Back {
    /// Not all of the range is write-combined title memory.
    NotWriteCombined,
    /// Under [`no_back_min`].
    Small,
    /// The copy has no side in the card's memory apart from the CPU's.
    NotOnCard,
    /// The copy's memory is not known to be write-watched (by the kernel or
    /// the guards): its refreshes could not tell what the CPU wrote.
    NotWatched,
    /// CPU work of ours read memory the copy left on the card ([`cpu_read`]).
    ReadByCpu,
}

const REASONS: usize = 5;

/// What is known of a range shaders are declared to write.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Asked {
    pub(crate) len: usize,
    pub(crate) write_combined: bool,
    /// A copy with two sides, the card's apart from the CPU's.
    pub(crate) on_card: bool,
    /// Its memory is write-watched, by the kernel or the guards.
    pub(crate) watched: bool,
    /// CPU work of ours was found reading what it left on the card.
    pub(crate) read_by_cpu: bool,
}

/// Whether shaders' writes stay on the card (`Ok`) or are copied back, and
/// why; `min` is [`no_back_min`].
pub(crate) fn decide(asked: Asked, min: usize) -> Result<(), Back> {
    if asked.len == 0 || !asked.write_combined {
        Err(Back::NotWriteCombined)
    } else if asked.len < min {
        Err(Back::Small)
    } else if !asked.on_card {
        Err(Back::NotOnCard)
    } else if !asked.watched {
        Err(Back::NotWatched)
    } else if asked.read_by_cpu {
        Err(Back::ReadByCpu)
    } else {
        Ok(())
    }
}

/// [`decide`], counted for the line: declarations and their bytes left on
/// the card, and by reason those copied back (of write-combined memory).
pub(crate) fn decide_counted(asked: Asked) -> bool {
    let decided = decide(asked, no_back_min());
    let slot = match decided {
        Ok(()) => 0,
        Err(Back::NotWriteCombined) => return false,
        Err(why) => why as usize,
    };
    DECIDED[slot][0].fetch_add(1, Relaxed);
    DECIDED[slot][1].fetch_add(asked.len as u64, Relaxed);
    decided.is_ok()
}

/// By [`decide`]'s answer (0: left on the card, else [`Back`]'s number):
/// declarations and declared bytes, since the last line.
static DECIDED: [[AtomicU64; 2]; REASONS] = [const { [const { AtomicU64::new(0) }; 2] }; REASONS];

/// Refreshes of copies whose memory turned out not to be watched that left
/// out what the card keeps (title memory there is older), and their bytes:
/// what the CPU wrote there does not go up.
static UNWATCHED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// CPU work of ours (buffer copies, fills, textures' staging) that read
/// title memory the card keeps, and its bytes: it read older bytes. Each
/// copy is counted once: it is copied back from then on.
static CPU_READS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Copies let go while the card kept ranges of theirs, and those bytes:
/// title memory there is older than what the card held.
static GONE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// A refresh left out `bytes` the card keeps, the memory not being watched.
pub(crate) fn unwatched(bytes: u64) {
    UNWATCHED[0].fetch_add(1, Relaxed);
    UNWATCHED[1].fetch_add(bytes, Relaxed);
}

/// A copy that kept `bytes` on the card was let go.
pub(crate) fn gone(bytes: u64) {
    GONE[0].fetch_add(1, Relaxed);
    GONE[1].fetch_add(bytes, Relaxed);
}

/// A set of disjoint `[start, end)` ranges, joined where they touch.
#[derive(Default, Debug)]
pub(crate) struct Ranges(BTreeMap<usize, usize>);

impl Ranges {
    pub(crate) const fn new() -> Ranges {
        Ranges(BTreeMap::new())
    }

    pub(crate) fn add(&mut self, from: usize, to: usize) {
        if from >= to {
            return;
        }
        let (mut from, mut to) = (from, to);
        // One that starts before and reaches `from` is joined.
        if let Some((&s, &e)) = self.0.range(..=from).next_back()
            && e >= from
        {
            if e >= to {
                return;
            }
            from = s;
        }
        let inside: Vec<usize> = self.0.range(from..=to).map(|(&s, _)| s).collect();
        for s in inside {
            if let Some(e) = self.0.remove(&s) {
                to = to.max(e);
            }
        }
        self.0.insert(from, to);
    }

    /// The ranges that overlap `[from, to)`.
    pub(crate) fn overlapping(&self, from: usize, to: usize) -> impl Iterator<Item = (usize, usize)> + '_ {
        let first = self.0.range(..from).next_back().filter(|(_, e)| **e > from).map(|(&s, &e)| (s, e));
        first.into_iter().chain(self.0.range(from..to.max(from)).map(|(&s, &e)| (s, e)))
    }

    pub(crate) fn overlaps(&self, from: usize, to: usize) -> bool {
        from < to && self.overlapping(from, to).next().is_some()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether all of `[from, to)` is in the set.
    pub(crate) fn covers(&self, from: usize, to: usize) -> bool {
        from >= to || self.0.range(..=from).next_back().is_some_and(|(_, &e)| e >= to)
    }

    /// Takes `[from, to)` out, cutting the ranges it overlaps.
    pub(crate) fn remove(&mut self, from: usize, to: usize) {
        if from >= to {
            return;
        }
        let cut: Vec<(usize, usize)> = self.overlapping(from, to).collect();
        for (s, e) in cut {
            self.0.remove(&s);
            if s < from {
                self.0.insert(s, from);
            }
            if e > to {
                self.0.insert(to, e);
            }
        }
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.0.iter().map(|(&s, &e)| (s, e))
    }

    pub(crate) fn bytes(&self) -> usize {
        self.0.iter().map(|(s, e)| e - s).sum()
    }
}

/// What the title asked its memory to be, by address.
struct Noted {
    /// Start -> (end, kind); ranges never overlap, the newest asked wins.
    kinds: BTreeMap<usize, (usize, Kind)>,
    /// Reservations made at an address of the host's choice: start -> end
    /// (a release names the start alone).
    reserved: BTreeMap<usize, usize>,
}

static NOTED: RwLock<Noted> = RwLock::new(Noted { kinds: BTreeMap::new(), reserved: BTreeMap::new() });

/// Title memory left on the card by any copy ([`Shadow::card_keeps`]),
/// joined: the look of [`cpu_read`].
static KEPT: RwLock<Ranges> = RwLock::new(Ranges::new());
/// Whether [`KEPT`] holds anything.
static ANY_KEPT: AtomicBool = AtomicBool::new(false);

fn noted() -> std::sync::RwLockReadGuard<'static, Noted> {
    NOTED.read().unwrap_or_else(|e| e.into_inner())
}

fn noted_mut() -> std::sync::RwLockWriteGuard<'static, Noted> {
    NOTED.write().unwrap_or_else(|e| e.into_inner())
}

/// `xmem` gave the title `[at, at + len)` (reserved, committed or both) as
/// it asked with the console's `protect`, made with the host's allocation
/// type `host_kind`; `reserved`: a new reservation (no address asked).
pub fn title_memory_protection(at: usize, len: usize, protect: u32, host_kind: u32, reserved: bool) {
    if !on() || at == 0 || len == 0 {
        return;
    }
    let end = at.saturating_add(len);
    note(&mut noted_mut(), at, end, kind_of(protect, host_kind), reserved);
}

fn note(noted: &mut Noted, at: usize, end: usize, kind: Kind, reserved: bool) {
    insert(&mut noted.kinds, at, end, kind);
    if reserved {
        noted.reserved.insert(at, end);
    }
}

/// The title frees `[at, at + len)` (`len` 0: the whole reservation at
/// `at`): what was noted of it is forgotten.
pub(crate) fn freed(at: usize, len: usize) {
    if on() {
        forget(&mut noted_mut(), at, len);
    }
}

fn forget(noted: &mut Noted, at: usize, len: usize) {
    let end = if len != 0 {
        at.saturating_add(len)
    } else {
        match noted.reserved.remove(&at) {
            Some(end) => end,
            None => return,
        }
    };
    cut(&mut noted.kinds, at, end);
}

/// Puts `[from, to)` as `kind`, cutting what it overlaps.
fn insert(map: &mut BTreeMap<usize, (usize, Kind)>, from: usize, to: usize, kind: Kind) {
    cut(map, from, to);
    map.insert(from, (to, kind));
}

/// Takes `[from, to)` out, cutting what it overlaps.
fn cut(map: &mut BTreeMap<usize, (usize, Kind)>, from: usize, to: usize) {
    if from >= to {
        return;
    }
    // One that starts before `from` and reaches into it keeps its head (and
    // its tail past `to`, if it reaches past).
    if let Some((&start, &(end, k))) = map.range(..from).next_back()
        && end > from
    {
        map.insert(start, (from, k));
        if end > to {
            map.insert(to, (end, k));
        }
    }
    // Those that start inside go; the last may keep its tail.
    let inside: Vec<usize> = map.range(from..to).map(|(&s, _)| s).collect();
    for start in inside {
        if let Some((end, k)) = map.remove(&start)
            && end > to
        {
            map.insert(to, (end, k));
        }
    }
}

fn kind_in(map: &BTreeMap<usize, (usize, Kind)>, at: usize) -> Kind {
    match map.range(..=at).next_back() {
        Some((_, &(end, k))) if at < end => k,
        _ => Kind::Unknown,
    }
}

/// Whether all of `[from, to)` is noted as `kind`, without a gap.
fn all_of(map: &BTreeMap<usize, (usize, Kind)>, from: usize, to: usize, kind: Kind) -> bool {
    if from >= to {
        return false;
    }
    let mut at = from;
    let Some((_, &(end, k))) = map.range(..=at).next_back() else {
        return false;
    };
    if end <= at || k != kind {
        return false;
    }
    at = end;
    // The ranges after it, as long as they follow without a gap.
    for (&start, &(end, k)) in map.range(from + 1..) {
        if at >= to {
            break;
        }
        if start != at || k != kind {
            return false;
        }
        at = end;
    }
    at >= to
}

/// Whether all of `[from, to)` is title memory asked for as write-combined.
pub(crate) fn write_combined(from: usize, to: usize) -> bool {
    all_of(&noted().kinds, from, to, Kind::WriteCombined)
}

fn kind(at: usize) -> Kind {
    kind_in(&noted().kinds, at)
}

/// A copy left `[from, to)` on the card.
pub(crate) fn kept(from: usize, to: usize) {
    KEPT.write().unwrap_or_else(|e| e.into_inner()).add(from, to);
    ANY_KEPT.store(true, Relaxed);
}

/// A copy no longer stands for `[from, to)` on the card (let go, or read by
/// the CPU). Another copy of the same memory may: it is then not looked for.
pub(crate) fn unkept(from: usize, to: usize) {
    let mut kept = KEPT.write().unwrap_or_else(|e| e.into_inner());
    kept.remove(from, to);
    ANY_KEPT.store(!kept.is_empty(), Relaxed);
}

/// CPU work of ours reads title memory `[at, at + len)` (a buffer copy, a
/// fill of upload memory, a copy at its place, a texture's staging);
/// `up`: it goes to the card (counted for [`stats`]). Where the card keeps
/// some of it, the CPU reads older bytes than the card holds: counted, and
/// the copies that kept it copy back from now on.
pub(crate) fn cpu_read(at: usize, len: usize, up: bool) {
    if !on() || len == 0 {
        return;
    }
    if up && stats() {
        UP[kind(at) as usize].fetch_add(len as u64, Relaxed);
    }
    if !ANY_KEPT.load(Relaxed) {
        return;
    }
    let end = at.saturating_add(len);
    let hit: Vec<(usize, usize)> = {
        let kept = KEPT.read().unwrap_or_else(|e| e.into_inner());
        kept.overlapping(at, end).map(|(s, e)| (s.max(at), e.min(end))).collect()
    };
    if hit.is_empty() {
        return;
    }
    CPU_READS[0].fetch_add(1, Relaxed);
    CPU_READS[1].fetch_add(hit.iter().map(|(s, e)| (e - s) as u64).sum(), Relaxed);
    for (from, to) in hit {
        crate::shadow::read_by_cpu(from, to);
    }
}

/// Bytes copied up to the card by kind (refreshes of copies, buffer copies,
/// fills, copies at their place), and put back into title memory from what
/// shaders wrote, since the last line.
static UP: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
static BACK: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];

/// `bytes` of title memory at `at` were copied up (a copy's refresh).
pub(crate) fn up(at: usize, bytes: u64) {
    if bytes != 0 && stats() {
        UP[kind(at) as usize].fetch_add(bytes, Relaxed);
    }
}

/// `bytes` were put back into title memory at `at`.
pub(crate) fn back(at: usize, bytes: u64) {
    if bytes != 0 && stats() {
        BACK[kind(at) as usize].fetch_add(bytes, Relaxed);
    }
}

/// The lines, with the frame-rate line (every second, over its frames).
pub(crate) fn line(frames: f64) {
    if !on() {
        return;
    }
    let frames = frames.max(1.0);
    let mb = |v: u64| v as f64 / 1e6 / frames;
    if stats() {
        let take = |a: &[AtomicU64; KINDS]| -> [u64; KINDS] { std::array::from_fn(|i| a[i].swap(0, Relaxed)) };
        let (up, back) = (take(&UP), take(&BACK));
        let mut asked = [0u64; KINDS];
        for (start, (end, k)) in noted().kinds.iter() {
            asked[*k as usize] += (end - start) as u64;
        }
        let part = |v: &[u64; KINDS]| (0..KINDS).map(|i| format!("{} {:.1}", NAMES[i], mb(v[i]))).collect::<Vec<_>>().join(", ");
        tracing::info!(
            "title memory by what the title asked for (VICTORY_WC_STATS), MB per frame: copied up {}; copied back {}; \
             noted now: {}",
            part(&up),
            part(&back),
            (1..KINDS).map(|i| format!("{} {} MB", NAMES[i], asked[i] >> 20)).collect::<Vec<_>>().join(", ")
        );
    }
    let taken: [[u64; 2]; REASONS] = std::array::from_fn(|i| [0, 1].map(|j| DECIDED[i][j].swap(0, Relaxed)));
    let [unwatched, cpu_reads, gone] = [&UNWATCHED, &CPU_READS, &GONE].map(|a| [0, 1].map(|j| a[j].swap(0, Relaxed)));
    let all = taken.iter().chain([&unwatched, &cpu_reads, &gone]).any(|v| v[0] != 0);
    if !no_back() && !all {
        return;
    }
    let n = |v: [u64; 2]| v[0] as f64 / frames;
    let kept_now = KEPT.read().unwrap_or_else(|e| e.into_inner()).bytes();
    tracing::info!(
        "shaders' writes into write-combined title memory (VICTORY_WC_NO_BACK {}, ranges of {} KiB or more), per frame, \
         declarations each counted (and their declared MB): left on the card {:.0} ({:.1} MB); copied back as before: \
         small {:.0} ({:.1} MB), the copy not in the card's memory {:.0} ({:.1} MB), its memory not known to be watched {:.0} \
         ({:.1} MB), read by our CPU work before {:.0} ({:.1} MB); refreshes that left the card's bytes out, the memory not \
         watched (what the CPU wrote there did not go up) {:.1} ({:.2} MB); our CPU work that read older bytes than the card's \
         {:.2} ({:.2} MB); copies let go with bytes on the card {:.2} ({:.2} MB); on the card now {} MB",
        if no_back() { "on" } else { "off" },
        no_back_min() >> 10,
        n(taken[0]),
        mb(taken[0][1]),
        n(taken[Back::Small as usize]),
        mb(taken[Back::Small as usize][1]),
        n(taken[Back::NotOnCard as usize]),
        mb(taken[Back::NotOnCard as usize][1]),
        n(taken[Back::NotWatched as usize]),
        mb(taken[Back::NotWatched as usize][1]),
        n(taken[Back::ReadByCpu as usize]),
        mb(taken[Back::ReadByCpu as usize][1]),
        n(unwatched),
        mb(unwatched[1]),
        n(cpu_reads),
        mb(cpu_reads[1]),
        n(gone),
        mb(gone[1]),
        kept_now >> 20,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(map: &BTreeMap<usize, (usize, Kind)>) -> Vec<(usize, usize, Kind)> {
        map.iter().map(|(&s, &(e, k))| (s, e, k)).collect()
    }

    #[test]
    fn protection_bits_pick_the_kind() {
        // As the title asks: 0x2404 GPU write-combined, 0x2204 uncached,
        // 0x2004 GPU cached, 0x4 the CPU's; a placeholder is views whatever.
        assert_eq!(kind_of(0x2404, 0x2000), Kind::WriteCombined);
        assert_eq!(kind_of(0x2204, 0x2000), Kind::Uncached);
        assert_eq!(kind_of(0x2004, 0x2000), Kind::Cached);
        assert_eq!(kind_of(0x4, 0x3000), Kind::Cached);
        assert_eq!(kind_of(0x2404, 0x4_2000), Kind::Views);
    }

    #[test]
    fn newest_protection_wins_and_cuts_older_ranges() {
        let mut map = BTreeMap::new();
        insert(&mut map, 0x1000, 0x9000, Kind::Cached);
        insert(&mut map, 0x3000, 0x5000, Kind::WriteCombined);
        assert_eq!(
            listed(&map),
            [(0x1000, 0x3000, Kind::Cached), (0x3000, 0x5000, Kind::WriteCombined), (0x5000, 0x9000, Kind::Cached)]
        );
        insert(&mut map, 0x2000, 0x6000, Kind::Uncached);
        assert_eq!(
            listed(&map),
            [(0x1000, 0x2000, Kind::Cached), (0x2000, 0x6000, Kind::Uncached), (0x6000, 0x9000, Kind::Cached)]
        );
        cut(&mut map, 0x1800, 0x7000);
        assert_eq!(listed(&map), [(0x1000, 0x1800, Kind::Cached), (0x7000, 0x9000, Kind::Cached)]);
    }

    /// A range is write-combined only if every byte of it is, across the
    /// pieces a commit cut a reservation into, and not over a gap or another
    /// kind.
    #[test]
    fn a_range_is_write_combined_only_all_through() {
        let mut map = BTreeMap::new();
        // A reservation, then commits in it with the same protection.
        insert(&mut map, 0x10_0000, 0x50_0000, Kind::WriteCombined);
        insert(&mut map, 0x20_0000, 0x30_0000, Kind::WriteCombined);
        assert_eq!(map.len(), 3);
        assert!(all_of(&map, 0x10_0000, 0x50_0000, Kind::WriteCombined));
        assert!(all_of(&map, 0x1f_f000, 0x30_1000, Kind::WriteCombined));
        assert!(!all_of(&map, 0x0f_f000, 0x10_1000, Kind::WriteCombined), "before its start");
        assert!(!all_of(&map, 0x4f_f000, 0x50_1000, Kind::WriteCombined), "past its end");
        assert!(!all_of(&map, 0x20_0000, 0x20_0000, Kind::WriteCombined), "empty");
        // Committed as cached in the middle: not all of it any more.
        insert(&mut map, 0x28_0000, 0x29_0000, Kind::Cached);
        assert!(!all_of(&map, 0x20_0000, 0x30_0000, Kind::WriteCombined));
        assert!(all_of(&map, 0x29_0000, 0x30_0000, Kind::WriteCombined));
        // Decommitted in the middle: a gap.
        cut(&mut map, 0x40_0000, 0x40_1000);
        assert!(!all_of(&map, 0x3f_0000, 0x41_0000, Kind::WriteCombined));
        assert_eq!(kind_in(&map, 0x40_0800), Kind::Unknown);
        assert_eq!(kind_in(&map, 0x28_0800), Kind::Cached);
        assert_eq!(kind_in(&map, 0x4f_ffff), Kind::WriteCombined);
        assert_eq!(kind_in(&map, 0x50_0000), Kind::Unknown);
    }

    /// Decommitted memory, and a released reservation (named by its start
    /// alone), are forgotten; a commit at an address keeps the reservation.
    #[test]
    fn freed_memory_is_forgotten() {
        let mut noted = Noted { kinds: BTreeMap::new(), reserved: BTreeMap::new() };
        note(&mut noted, 0x100_0000, 0x200_0000, Kind::WriteCombined, true);
        note(&mut noted, 0x110_0000, 0x120_0000, Kind::WriteCombined, false);
        note(&mut noted, 0x300_0000, 0x310_0000, Kind::Cached, true);
        forget(&mut noted, 0x180_0000, 0x1_0000);
        assert_eq!(kind_in(&noted.kinds, 0x180_8000), Kind::Unknown);
        assert!(all_of(&noted.kinds, 0x100_0000, 0x180_0000, Kind::WriteCombined));
        // Released: everything of the reservation goes, commits in it too.
        forget(&mut noted, 0x100_0000, 0);
        assert!(noted.kinds.range(0x100_0000..0x200_0000).next().is_none());
        assert_eq!(kind_in(&noted.kinds, 0x100_0000), Kind::Unknown);
        assert_eq!(kind_in(&noted.kinds, 0x300_0000), Kind::Cached);
        // An address that is no reservation's start: nothing.
        forget(&mut noted, 0x300_1000, 0);
        assert_eq!(kind_in(&noted.kinds, 0x300_1000), Kind::Cached);
    }

    #[test]
    fn ranges_join_cut_and_answer_overlaps() {
        let mut r = Ranges::default();
        r.add(10, 20);
        r.add(30, 40);
        r.add(20, 25);
        r.add(12, 15);
        assert_eq!(r.iter().collect::<Vec<_>>(), [(10, 25), (30, 40)]);
        assert_eq!(r.overlapping(0, 11).collect::<Vec<_>>(), [(10, 25)]);
        assert!(!r.overlaps(25, 30) && r.overlaps(24, 31) && !r.overlaps(26, 26));
        assert_eq!(r.overlapping(24, 31).collect::<Vec<_>>(), [(10, 25), (30, 40)]);
        assert!(r.covers(10, 25) && r.covers(12, 20) && !r.covers(10, 26) && !r.covers(24, 31) && r.covers(7, 7));
        r.remove(15, 35);
        assert_eq!(r.iter().collect::<Vec<_>>(), [(10, 15), (35, 40)]);
        assert_eq!(r.bytes(), 10);
        r.add(5, 50);
        assert_eq!(r.iter().collect::<Vec<_>>(), [(5, 50)]);
        r.remove(0, 100);
        assert!(r.is_empty());
    }

    fn asked(len: usize) -> Asked {
        Asked { len, write_combined: true, on_card: true, watched: true, read_by_cpu: false }
    }

    /// Kept on the card only when every condition holds; else the first that
    /// fails says why.
    #[test]
    fn writes_stay_on_the_card_only_where_it_holds() {
        const MIN: usize = 1 << 20;
        assert_eq!(decide(asked(MIN), MIN), Ok(()));
        assert_eq!(decide(asked(64 << 20), MIN), Ok(()));
        assert_eq!(decide(asked(MIN - 1), MIN), Err(Back::Small));
        assert_eq!(decide(asked(0), MIN), Err(Back::NotWriteCombined));
        assert_eq!(decide(Asked { write_combined: false, ..asked(MIN) }, MIN), Err(Back::NotWriteCombined));
        assert_eq!(decide(Asked { on_card: false, ..asked(MIN) }, MIN), Err(Back::NotOnCard));
        // Not watched: a refresh cannot tell what the CPU wrote (0834177).
        assert_eq!(decide(Asked { watched: false, ..asked(MIN) }, MIN), Err(Back::NotWatched));
        assert_eq!(decide(Asked { read_by_cpu: true, ..asked(MIN) }, MIN), Err(Back::ReadByCpu));
        // Small comes before the copy's own reasons.
        assert_eq!(decide(Asked { on_card: false, watched: false, ..asked(4096) }, MIN), Err(Back::Small));
    }
}
