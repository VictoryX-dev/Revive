//! Compares that read a declared range whole only once in a while
//! (`VICTORY_CARD_COMPARE_EVERY=<D>`; off by default). Ported from
//! crossducking/RAZDA4A-XEN 521ab884de (GPL-3.0), with what our relay, the
//! masks of `crate::land` and the relay's waits need besides.
//!
//! After each submission the card compares every 64 KiB piece of every range
//! its shaders were declared to write (`CARD_COMPARE`). Of a copy the title
//! declares whole again and again (the 182 MB heap the skinning passes write
//! through, some seven times a frame) that is about 1.1 GB read a frame, of
//! which a few dozen pieces are found changed, and the same few frame after
//! frame. With the switch a declared range is read whole by a compare at most
//! once in `D` submissions; the compares between read only its pieces found
//! changed lately ([`hot_span`] submissions).
//!
//! What it costs: a shader's write to a piece nobody found changed lately
//! reaches title memory at the range's next whole read, at most `D`
//! submissions after its own flight landed (a range not declared again is
//! read whole by the first plan `D` submissions on: [`Lean::overdue`]). The
//! card's own side holds the write at once, so every list on the card sees it
//! as before; what is late is what the CPU sees in title memory: the title's
//! own reads, and the steps of ours that read title memory (fills of upload
//! memory, buffer copies, textures). That cannot be made safe here (the title's
//! reads are not seen, and ours happen before the compare that would find the
//! write could run), so the kind of range the title reads back is left out:
//! ranges of fewer than [`LEAST`] pieces are read whole every time. Those are
//! the small outputs (counters, indirect arguments, read-back sources); the
//! big ranges this is for are views over whole heaps.
//!
//! What may not happen is a piece's stored hash being replaced before a
//! compare looked at it: whatever stores the hash of a piece stores the
//! shader's bytes in it with it, and no compare would flag them again. Three
//! things store hashes:
//!
//! - the hash passes after title bytes went up (mode 0; with
//!   `VICTORY_LAND_MASK` mode 2, whose finds are only owed, which a lean
//!   piece no compare flags again would never pay): [`Lean::pending`] says
//!   which pieces a send is about to hash again that a compare left, and the
//!   host compares those first, in a list of its own ahead of the sends;
//! - the compares after the lists of another declared range over the same
//!   piece (two spans of one copy share a piece where they meet, and ranges
//!   of later submissions cover pieces of earlier ones): those pieces are
//!   fetched whole by that plan, under the other range's result dword
//!   ([`Lean::pending`] again);
//! - nothing else (the first hashing of a copy has nothing left before it;
//!   compares that are not flown, and those of ranges only looked at, do not
//!   store).
//!
//! Whatever is fetched so is declared for the flight (counted, closed to
//! refreshes and in the relay's written ranges until it lands), as every
//! range a merge may write must be.
//!
//! The book is pure: the host keeps it under a lock (`super::LEAN`), records
//! the compares it asks for and tells it what compares found.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// The fewest pieces of a declared range read in part (64 pieces, 4 MiB);
/// smaller ones are read whole every time. See the file.
pub(super) const LEAST: u32 = 64;

/// What `VICTORY_AB=<s>,VICTORY_CARD_COMPARE_EVERY` turns the switch on
/// with: 4 submissions. The count is of submissions (13 a frame in the run of
/// 2026-11-29 00:35), not of declarations of the range (the heap, about seven
/// a frame): about every other declaration is read whole, and a write is at
/// most a third of a frame late.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(super) const AB_ON: u64 = 4;

/// `VICTORY_CARD_COMPARE_HOT_SPAN` (40, about three frames): for how many
/// submissions after a compare found a piece changed the piece is compared
/// after every submission that declares it. (Upstream's 90 is three frames of
/// theirs.)
pub(super) fn hot_span() -> u64 {
    static SPAN: OnceLock<u64> = OnceLock::new();
    *SPAN.get_or_init(|| {
        std::env::var("VICTORY_CARD_COMPARE_HOT_SPAN").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(40)
    })
}

/// `VICTORY_CARD_COMPARE_EVERY=<D>`: a declared range of a copy is read
/// whole by a compare at most once in `D` submissions (0, unset: every time,
/// as before). Only with the relay, whose compares store the hashes they
/// make. In a diagnostics build `VICTORY_AB` may name it: on is [`AB_ON`].
pub(super) fn every() -> u64 {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_CARD_COMPARE_EVERY") {
        return if on { AB_ON } else { 0 };
    }
    static EVERY: OnceLock<u64> = OnceLock::new();
    *EVERY.get_or_init(|| {
        let every = std::env::var("VICTORY_CARD_COMPARE_EVERY").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0);
        if every > 0 {
            tracing::info!(
                every,
                hot = hot_span(),
                least = LEAST,
                ahead = ahead_on(),
                "compares read a declared range of {LEAST} pieces or more whole once in so many submissions, and its pieces found \
                 changed lately between (VICTORY_CARD_COMPARE_EVERY; needs the relay); a shader's write may reach title memory \
                 that many submissions late"
            );
        }
        every
    })
}

/// Whether the pieces a compare left that a send is about to hash again are
/// compared first ([`Lean::pending`]; on, `VICTORY_CARD_COMPARE_EVERY_AHEAD=0`
/// leaves them out, to measure what they cost: shaders' writes to such
/// pieces may then never reach title memory).
pub(super) fn ahead_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CARD_COMPARE_EVERY_AHEAD").is_none_or(|v| v != "0"))
}

/// Since the last frame-rate line ([`lean_line`]): declared ranges read
/// whole, ranges read in their hot pieces only, the pieces read of those,
/// the pieces left; pieces compared ahead of sends that hash them again, of
/// those found changed, and fetched whole for want of room in the
/// compare's results; pieces another range's compare met (fetched whole);
/// ranges read whole because they were due.
pub(crate) static LEAN_STATS: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];

pub(crate) mod lean_stat {
    pub(crate) const WHOLE: usize = 0;
    pub(crate) const HOT_ONLY: usize = 1;
    pub(crate) const HOT_PIECES: usize = 2;
    pub(crate) const LEFT: usize = 3;
    pub(crate) const AHEAD: usize = 4;
    pub(crate) const AHEAD_FOUND: usize = 5;
    pub(crate) const AHEAD_UNCOMPARED: usize = 6;
    pub(crate) const MET: usize = 7;
    pub(crate) const OVERDUE: usize = 8;
}

fn count(which: usize, n: u64) {
    LEAN_STATS[which].fetch_add(n, Ordering::Relaxed);
}

/// What the plans go by.
#[derive(Clone, Copy, Debug)]
pub(super) struct Knobs {
    /// [`every`]; 0: off (ranges left in part are read whole as soon as a
    /// plan can, [`Lean::overdue`]).
    pub(super) every: u64,
    /// [`hot_span`].
    pub(super) span: u64,
    /// [`LEAST`].
    pub(super) least: u32,
}

/// A declared range of a copy as the book knows it: its first piece and its
/// pieces. The title declares the same ranges frame after frame.
type Key = (u32, u32);

/// What [`every`] goes by: for each declared range the submission whose
/// compare last read all of it, and for each copy the pieces found changed
/// and when; and the ranges a compare left pieces of since their last whole
/// read (`cold`), with the pieces compared since the range was last declared.
#[derive(Default)]
pub(super) struct Lean {
    whole: HashMap<(u64, u32, u32), u64>,
    changed: HashMap<u64, HashMap<u32, u64>>,
    cold: HashMap<u64, HashMap<Key, Cold>>,
    plans: u64,
}

/// A range a compare left pieces of ([`Lean`]).
#[derive(Debug)]
struct Cold {
    /// Its offsets in the copy.
    from: u32,
    to: u32,
    /// The submission that last read it whole.
    whole_at: u64,
    /// Its pieces compared since it was last declared (after that
    /// submission's lists, or ahead of a send, or by another range's
    /// compare): a write there was found.
    seen: HashSet<u32>,
}

/// A range [`Lean::overdue`] gives: copy, first piece, pieces, offsets.
pub(super) type Due = (u64, u32, u32, u32, u32);

impl Lean {
    /// Whether ranges are left in part: then [`Lean::pending`] and
    /// [`Lean::overdue`] have work, the switch on or not.
    pub(super) fn has_cold(&self) -> bool {
        !self.cold.is_empty()
    }

    /// Whether a range of `copy` is left in part.
    pub(super) fn holds(&self, copy: u64) -> bool {
        self.cold.contains_key(&copy)
    }

    /// What submission `number`'s compare reads of the declared range
    /// (`copy`, from piece `first`, `pieces` of them, offsets `bytes` of the
    /// copy): `None` for all of it, else each piece's yes or no. Called
    /// after [`Lean::pending`] for the same submission's sends, before it for
    /// its compares.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn plan(&mut self, number: u64, knobs: Knobs, copy: u64, first: u32, pieces: u32, bytes: (u32, u32)) -> Option<Vec<bool>> {
        self.plans += 1;
        if self.plans.is_multiple_of(1024) {
            self.prune(number, knobs.every.max(1));
        }
        if knobs.every == 0 || pieces < knobs.least {
            self.settled(copy, first, pieces);
            return None;
        }
        let whole = self.whole.entry((copy, first, pieces)).or_insert(0);
        if *whole == 0 || *whole + knobs.every <= number {
            *whole = number;
            // (What changed long ago is forgotten at these.)
            if let Some(changed) = self.changed.get_mut(&copy) {
                changed.retain(|_, n| *n + 4 * knobs.span >= number);
            }
            self.settled(copy, first, pieces);
            count(lean_stat::WHOLE, 1);
            return None;
        }
        let whole_at = *whole;
        let mut chosen = vec![false; pieces as usize];
        let mut hot = 0u64;
        if let Some(changed) = self.changed.get(&copy) {
            for (&p, &n) in changed {
                if n + knobs.span >= number && p >= first && p - first < pieces {
                    chosen[(p - first) as usize] = true;
                    hot += 1;
                }
            }
        }
        if hot < u64::from(pieces) {
            // Left in part: what this submission's shaders write there is
            // found by a compare ahead of any send or other compare that
            // would hash it again, or by the range's next whole read.
            let cold = self.cold.entry(copy).or_default();
            let c = cold.entry((first, pieces)).or_insert_with(|| Cold { from: bytes.0, to: bytes.1, whole_at, seen: HashSet::new() });
            (c.from, c.to, c.whole_at) = (bytes.0, bytes.1, whole_at);
            c.seen.clear();
            c.seen.extend((first..first + pieces).zip(&chosen).filter(|(_, c)| **c).map(|(p, _)| p));
        } else {
            // Read all of it after this submission's lists, as a whole read.
            self.settled(copy, first, pieces);
        }
        count(lean_stat::HOT_ONLY, 1);
        count(lean_stat::HOT_PIECES, hot);
        count(lean_stat::LEFT, u64::from(pieces) - hot);
        Some(chosen)
    }

    /// A compare reads all of the range after this submission's lists: what
    /// earlier ones left of it is found there.
    fn settled(&mut self, copy: u64, first: u32, pieces: u32) {
        if let Some(cold) = self.cold.get_mut(&copy) {
            cold.remove(&(first, pieces));
            if cold.is_empty() {
                self.cold.remove(&copy);
            }
        }
    }

    /// Of `copy`'s pieces in `runs` (`[a, b)` of pieces; `None`: all of
    /// them), which a pass is about to hash again (a send's, ahead of it; or
    /// a compare of another range, `except` that range itself): those that
    /// lie in a range a compare left in part since its last whole read, and
    /// that no compare has read since the range was last declared. They are
    /// to be compared, and fetched whole when they differ; taken as seen
    /// here. In order, each once.
    pub(super) fn pending(&mut self, copy: u64, runs: Option<&[(u32, u32)]>, except: Option<Key>) -> Vec<u32> {
        let Some(cold) = self.cold.get_mut(&copy) else {
            return Vec::new();
        };
        let mut out: Vec<u32> = Vec::new();
        for (&(first, pieces), c) in cold.iter_mut() {
            if except == Some((first, pieces)) {
                continue;
            }
            let (lo, hi) = (first, first + pieces);
            let mut take = |p: u32| {
                if c.seen.insert(p) {
                    out.push(p);
                }
            };
            match runs {
                None => (lo..hi).for_each(&mut take),
                Some(runs) => {
                    for &(a, b) in runs {
                        (a.max(lo)..b.min(hi)).for_each(&mut take);
                    }
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// The ranges left in part whose last whole read is `every` submissions
    /// (or more) before `number`, of any copy, declared again or not: they
    /// are read whole by this plan, and taken as read. With the switch off
    /// (`every` 0) all of them. Without this a range the title stopped
    /// declaring would keep what shaders last wrote there on the card.
    pub(super) fn overdue(&mut self, number: u64, every: u64) -> Vec<Due> {
        let mut out = Vec::new();
        for (&copy, cold) in &mut self.cold {
            cold.retain(|&(first, pieces), c| {
                if c.whole_at + every > number {
                    return true;
                }
                out.push((copy, first, pieces, c.from, c.to));
                false
            });
        }
        self.cold.retain(|_, c| !c.is_empty());
        for &(copy, first, pieces, _, _) in &out {
            self.whole.insert((copy, first, pieces), number);
        }
        count(lean_stat::OVERDUE, out.len() as u64);
        out
    }

    /// A copy is gone: what the book knew of it goes.
    pub(super) fn forget(&mut self, copy: u64) {
        self.cold.remove(&copy);
        self.changed.remove(&copy);
        self.whole.retain(|&(c, _, _), _| c != copy);
    }

    /// Ranges not declared for long go, and copies with nothing found lately
    /// (their numbers are never given again; the book would only grow). A
    /// range left in part stays until it is read whole: a write there may
    /// still be on the card only.
    fn prune(&mut self, number: u64, every: u64) {
        let cold = &self.cold;
        self.whole.retain(|&(copy, first, pieces), n| {
            *n + 64 * every >= number || cold.get(&copy).is_some_and(|c| c.contains_key(&(first, pieces)))
        });
        self.changed.retain(|_, c| !c.is_empty());
    }

    /// Submission `number`'s compare found `piece` of `copy` changed.
    pub(super) fn found(&mut self, copy: u64, piece: u32, number: u64) {
        let at = self.changed.entry(copy).or_default().entry(piece).or_insert(number);
        *at = (*at).max(number);
    }
}

/// Since the last frame-rate line, of the compares after the lists (not those
/// of ranges only looked at): pieces read, pieces lean compares left; and
/// pieces compared ahead of sends. For the line of our passes over copies in
/// the card's memory, with the switch on or off, so that both sides of an
/// A/B run say what they read.
pub(crate) static COMPARED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// MB a frame of [`COMPARED`] (64 KiB a piece): read after the lists, left
/// by lean compares, read ahead of sends.
pub(super) fn compared_mb(frames: f64) -> [f64; 3] {
    [0, 1, 2].map(|i| COMPARED[i].swap(0, Ordering::Relaxed) as f64 * 65536.0 / 1e6 / frames)
}

/// The frame-rate line's part ([`LEAN_STATS`]), if anything was counted.
pub(super) fn lean_line(frames: f64) {
    let s: Vec<f64> = LEAN_STATS.iter().map(|n| n.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    if s.iter().all(|&n| n == 0.0) {
        return;
    }
    tracing::info!(
        "declared ranges read whole once in {} submissions (VICTORY_CARD_COMPARE_EVERY, hot for {} submissions, {LEAST} pieces or \
         more) per frame: {:.1} read whole, {:.1} read in their hot pieces only, {:.0} pieces read of those, {:.0} left; {:.1} pieces \
         left so compared ahead of sends that hash them again, {:.1} of them found changed, {:.1} fetched whole for want of room; \
         {:.1} pieces left so met by another range's compare (fetched whole if changed); {:.2} ranges read whole when due",
        every(),
        hot_span(),
        s[lean_stat::WHOLE],
        s[lean_stat::HOT_ONLY],
        s[lean_stat::HOT_PIECES],
        s[lean_stat::LEFT],
        s[lean_stat::AHEAD],
        s[lean_stat::AHEAD_FOUND],
        s[lean_stat::AHEAD_UNCOMPARED],
        s[lean_stat::MET],
        s[lean_stat::OVERDUE],
    );
}

#[cfg(test)]
mod tests {
    use super::{Knobs, Lean};

    const B: (u32, u32) = (0, 0);

    fn knobs(every: u64, span: u64) -> Knobs {
        Knobs { every, span, least: 1 }
    }

    #[test]
    fn a_range_is_read_whole_once_in_so_many_submissions_and_in_its_hot_pieces_between() {
        let mut lean = Lean::default();
        let k = knobs(30, 90);
        // The first time, and again when the count has passed: whole.
        assert_eq!(lean.plan(10, k, 7, 100, 8, B), None);
        assert_eq!(lean.plan(11, k, 7, 100, 8, B), Some(vec![false; 8]), "nothing found changed yet");
        // Another range of the same copy has its own count.
        assert_eq!(lean.plan(11, k, 7, 0, 4, B), None);
        // A piece found changed is read by every compare for the span, in the ranges that hold it.
        lean.found(7, 103, 11);
        lean.found(7, 2, 11);
        let mut hot = vec![false; 8];
        hot[3] = true;
        assert_eq!(lean.plan(12, k, 7, 100, 8, B), Some(hot.clone()));
        assert_eq!(lean.plan(39, k, 7, 100, 8, B), Some(hot.clone()));
        assert_eq!(lean.plan(40, k, 7, 100, 8, B), None, "thirty submissions after the last whole one");
        assert_eq!(lean.plan(41, k, 7, 100, 8, B), Some(hot));
        // Past the span it is cold again.
        assert_eq!(lean.plan(41 + 61, k, 7, 100, 8, B), None);
        assert_eq!(lean.plan(41 + 62, k, 7, 100, 8, B), Some(vec![false; 8]));
        // Another copy knows nothing of it.
        assert_eq!(lean.plan(12, k, 8, 100, 8, B), None);
    }

    /// Off (`every` 0), and ranges under the least: whole every time, and
    /// what was left in part is settled by it.
    #[test]
    fn off_and_small_ranges_are_read_whole_every_time() {
        let mut lean = Lean::default();
        let k = Knobs { every: 30, span: 90, least: 64 };
        assert_eq!(lean.plan(1, k, 7, 0, 63, B), None);
        assert_eq!(lean.plan(2, k, 7, 0, 63, B), None, "under the least");
        assert_eq!(lean.plan(1, k, 7, 100, 64, B), None);
        assert_eq!(lean.plan(2, k, 7, 100, 64, B), Some(vec![false; 64]));
        assert!(lean.has_cold());
        assert_eq!(lean.plan(3, Knobs { every: 0, ..k }, 7, 100, 64, B), None, "off");
        assert!(!lean.has_cold(), "read whole: nothing left");
        assert_eq!(lean.plan(4, Knobs { every: 0, ..k }, 7, 100, 64, B), None);
    }

    /// `Lean::pending`: of a range left in part, the pieces a pass hashes
    /// again, each once until the range is declared again; none once the
    /// range was read whole, or all of it was hot; not those of the range
    /// the pass is for.
    #[test]
    fn pieces_left_by_a_compare_are_compared_before_they_are_hashed_again_once() {
        let mut lean = Lean::default();
        let k = knobs(30, 90);
        assert_eq!(lean.plan(1, k, 7, 10, 8, (100, 900)), None);
        assert!(lean.pending(7, Some(&[(0, 100)]), None).is_empty(), "read whole after its lists");
        assert_eq!(lean.plan(2, k, 7, 10, 8, (100, 900)), Some(vec![false; 8]));
        assert!(lean.pending(8, None, None).is_empty(), "another copy");
        assert!(lean.pending(7, Some(&[(0, 100)]), Some((10, 8))).is_empty(), "the range's own compare");
        assert_eq!(lean.pending(7, Some(&[(0, 11), (12, 14), (17, 40)]), None), vec![10, 12, 13, 17]);
        assert!(lean.pending(7, Some(&[(10, 11)]), None).is_empty(), "compared already");
        // Declared again: its pieces may be written again.
        assert_eq!(lean.plan(3, k, 7, 10, 8, (100, 900)), Some(vec![false; 8]));
        assert_eq!(lean.pending(7, Some(&[(10, 11)]), None), vec![10]);
        // Two ranges hold a piece: once.
        assert_eq!(lean.plan(3, k, 7, 12, 2, (2000, 3000)), None);
        assert_eq!(lean.plan(4, k, 7, 12, 2, (2000, 3000)), Some(vec![false; 2]));
        assert_eq!(lean.pending(7, Some(&[(12, 13)]), None), vec![12]);
        // All of it hot: read after its lists, nothing left of it.
        lean.found(7, 12, 4);
        lean.found(7, 13, 4);
        assert_eq!(lean.plan(5, k, 7, 12, 2, (2000, 3000)), Some(vec![true; 2]));
        assert_eq!(lean.pending(7, Some(&[(13, 14)]), None), vec![13], "of the first range only");
        // Hot pieces of a range left in part were compared after its lists.
        lean.found(7, 15, 5);
        let mut hot = vec![false; 8];
        (hot[2], hot[3], hot[5]) = (true, true, true);
        assert_eq!(lean.plan(6, k, 7, 10, 8, (100, 900)), Some(hot));
        assert_eq!(lean.pending(7, Some(&[(12, 17)]), None), vec![14, 16]);
        // Read whole: nothing left of it.
        assert_eq!(lean.plan(32, k, 7, 10, 8, (100, 900)), None);
        assert!(lean.pending(7, None, None).is_empty());
    }

    /// A range left in part and not declared again is read whole by the plan
    /// `every` submissions after its last whole read, and once; with the
    /// switch off, by the next plan.
    #[test]
    fn a_range_left_in_part_is_read_whole_when_due_declared_or_not() {
        let mut lean = Lean::default();
        let k = knobs(4, 90);
        assert_eq!(lean.plan(10, k, 7, 0, 8, (0, 8 << 16)), None);
        assert_eq!(lean.plan(11, k, 7, 0, 8, (0, 8 << 16)), Some(vec![false; 8]));
        assert_eq!(lean.plan(11, k, 9, 0, 2, (0, 2 << 16)), None);
        assert_eq!(lean.plan(12, k, 9, 0, 2, (0, 2 << 16)), Some(vec![false; 2]));
        assert!(lean.overdue(13, 4).is_empty());
        assert_eq!(lean.overdue(14, 4), vec![(7, 0, 8, 0, 8 << 16)]);
        assert_eq!(lean.overdue(15, 4), vec![(9, 0, 2, 0, 2 << 16)]);
        assert!(lean.overdue(15, 4).is_empty(), "once");
        // Read whole at 14: the count goes from there.
        assert_eq!(lean.plan(16, k, 7, 0, 8, (0, 8 << 16)), Some(vec![false; 8]));
        assert_eq!(lean.plan(16, k, 9, 0, 2, (0, 2 << 16)), Some(vec![false; 2]));
        // Off: all of it, at once.
        let mut due = lean.overdue(16, 0);
        due.sort_unstable();
        assert_eq!(due, vec![(7, 0, 8, 0, 8 << 16), (9, 0, 2, 0, 2 << 16)]);
        assert!(!lean.has_cold());
        lean.plan(17, k, 9, 0, 2, (0, 2 << 16));
        lean.forget(9);
        assert!(!lean.has_cold(), "a copy gone");
    }

    /// One piece in the model: the shader's bytes and the title's bytes in
    /// it, each a version.
    type Cells = (u64, u64);

    /// The lean compare with the relay, as `Host::card_before` and the
    /// landing thread go with it: the title's bytes go up and are hashed
    /// again before each submission's lists, which write some pieces of the
    /// ranges they declare; the compare after them reads what the book
    /// chose; flights land some time later. `fix`: the compares ahead of the
    /// sends, of pieces other compares meet, and of ranges due.
    fn lean_model(seed: u64, every: u64, fix: bool) -> Result<u32, String> {
        const PIECES: usize = 10;
        const RANGES: [(u32, u32); 5] = [(0, 10), (2, 3), (5, 4), (8, 2), (4, 3)];
        type Line = std::collections::VecDeque<(u64, Vec<u32>, Vec<(u32, u32)>)>;
        let mut seed = seed | 1;
        let mut rand = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let k = knobs(every, 6);
        let mut lean = Lean::default();
        let (mut card, mut stored, mut held, mut title) =
            ([(0u64, 0u64); PIECES], [(0, 0); PIECES], [(0, 0); PIECES], [(0, 0); PIECES]);
        // A compare: the pieces flagged, the hashes stored.
        let compare = |pieces: &[u32], card: &[Cells; PIECES], stored: &mut [Cells; PIECES]| -> Vec<u32> {
            let flagged = pieces.iter().copied().filter(|&p| card[p as usize] != stored[p as usize]).collect();
            for &p in pieces {
                stored[p as usize] = card[p as usize];
            }
            flagged
        };
        let mut version = 0u64;
        let mut dirty: Vec<u32> = Vec::new();
        // Every shader write: piece, version, flight.
        let mut writes: Vec<(u32, u64, u64)> = Vec::new();
        // Flights in the line: number, flagged pieces, ranges read whole.
        let mut line: Line = Default::default();
        let mut landings = 0;
        let mut land = |line: &mut Line,
                        card: &[Cells; PIECES],
                        held: &mut [Cells; PIECES],
                        title: &mut [Cells; PIECES],
                        lean: &mut Lean,
                        writes: &[(u32, u64, u64)]|
         -> Result<(), String> {
            while let Some((flight, flagged, wholes)) = line.pop_front() {
                for &p in &flagged {
                    let p = p as usize;
                    if card[p].0 != held[p].0 {
                        (title[p].0, held[p].0) = (card[p].0, card[p].0);
                    }
                    lean.found(1, p as u32, flight);
                }
                for &(first, pieces) in &wholes {
                    let late = writes
                        .iter()
                        .find(|&&(p, v, by)| by <= flight && first <= p && p < first + pieces && title[p as usize].0 < v);
                    if let Some((p, v, by)) = late {
                        return Err(format!(
                            "flight {flight} read piece {first}+{pieces} whole and landed, flight {by}'s write {v} of piece {p} is not in title memory"
                        ));
                    }
                }
                landings += 1;
            }
            Ok(())
        };
        let mut number = 0u64;
        for _ in 0..600 {
            number += 1;
            // The title writes its bytes of a piece: into title memory and
            // the CPU's side, to go up with the next send.
            if rand(3) != 0 {
                let p = rand(PIECES as u64) as u32;
                version += 1;
                (title[p as usize].1, held[p as usize].1) = (version, version);
                if !dirty.contains(&p) {
                    dirty.push(p);
                }
            }
            let mut flagged = Vec::new();
            // Ahead of the sends, the pieces they hash again that a compare left.
            if fix && !dirty.is_empty() {
                let runs: Vec<(u32, u32)> = dirty.iter().map(|&p| (p, p + 1)).collect();
                let ahead = lean.pending(1, Some(&runs), None);
                flagged.extend(compare(&ahead, &card, &mut stored));
            }
            // The sends hash the pieces again.
            for p in dirty.drain(..).map(|p| p as usize) {
                card[p].1 = held[p].1;
                stored[p] = card[p];
            }
            let mut ranges: Vec<(u32, u32)> = (0..1 + rand(2)).map(|_| RANGES[rand(RANGES.len() as u64) as usize]).collect();
            ranges.dedup();
            // As the host: every range planned, then what is due, then the
            // pieces other compares meet.
            let mut read: Vec<(u32, (u32, u32))> = Vec::new();
            let mut wholes = Vec::new();
            for &(first, pieces) in &ranges {
                let bytes = (first * 65536, (first + pieces) * 65536);
                match lean.plan(number, k, 1, first, pieces, bytes) {
                    None => {
                        read.extend((first..first + pieces).map(|p| (p, (first, pieces))));
                        wholes.push((first, pieces));
                    }
                    Some(chosen) => read.extend(
                        (first..first + pieces).zip(chosen).filter(|(_, c)| *c).map(|(p, _)| (p, (first, pieces))),
                    ),
                }
            }
            if fix {
                for (_, first, pieces, _, _) in lean.overdue(number, every) {
                    read.extend((first..first + pieces).map(|p| (p, (first, pieces))));
                    wholes.push((first, pieces));
                }
                let met: Vec<u32> = read
                    .iter()
                    .flat_map(|&(p, own)| lean.pending(1, Some(&[(p, p + 1)]), Some(own)))
                    .collect();
                read.extend(met.into_iter().map(|p| (p, (p, 1))));
            }
            let mut read: Vec<u32> = read.into_iter().map(|(p, _)| p).collect();
            read.sort_unstable();
            read.dedup();
            // The lists write some declared pieces.
            for &(first, pieces) in &ranges {
                for p in first..first + pieces {
                    if rand(4) == 0 {
                        version += 1;
                        card[p as usize].0 = version;
                        writes.push((p, version, number));
                    }
                }
            }
            flagged.extend(compare(&read, &card, &mut stored));
            line.push_back((number, flagged, wholes));
            if rand(3) == 0 {
                land(&mut line, &card, &mut held, &mut title, &mut lean, &writes)?;
            }
        }
        // Nothing declared for a while: what is due is read whole, nothing sent.
        for _ in 0..2 {
            number += every.max(1);
            let mut read = Vec::new();
            let mut wholes = Vec::new();
            for (_, first, pieces, _, _) in lean.overdue(number, every) {
                read.extend(first..first + pieces);
                wholes.push((first, pieces));
            }
            read.sort_unstable();
            read.dedup();
            let flagged = compare(&read, &card, &mut stored);
            line.push_back((number, flagged, wholes));
            land(&mut line, &card, &mut held, &mut title, &mut lean, &writes)?;
        }
        if let Some(p) = (0..PIECES).find(|&p| title[p].0 != card[p].0) {
            return Err(format!("at the end piece {p} holds the shaders' {} on the card and {} in title memory", card[p].0, title[p].0));
        }
        Ok(landings)
    }

    /// With the compares ahead of the sends, of the pieces other compares
    /// meet and of the ranges due, no write is lost and none lands later than
    /// its range's next whole read; without them the model sees writes the
    /// hashes took in, never to land.
    #[test]
    fn no_write_is_lost_with_ranges_read_whole_once_in_so_many() {
        let seeds = [0x9e37_79b9_7f4a_7c15u64, 0x2545_f491_4f6c_dd1d, 0xd1b5_4a32_d192_ed03, 7, 12345, 99, 31337];
        for every in [1u64, 2, 3, 4, 5, 8, 30] {
            for &seed in &seeds {
                let landed = lean_model(seed, every, true);
                assert!(landed.as_ref().is_ok_and(|&n| n > 100), "every {every}, seed {seed}: {landed:?}");
            }
        }
        let caught = seeds.iter().any(|&seed| [2u64, 3, 4, 5, 8, 30].iter().any(|&every| lean_model(seed, every, false).is_err()));
        assert!(caught, "the model sees a write lost without the compares the book asks for");
    }
}
