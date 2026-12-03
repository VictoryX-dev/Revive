//! Diagnostics (`VICTORY_LATE_REFRESH_TRACE=1`; diagnostics builds only, off
//! by default): whether a buffer refresh that the line's thread prepared for
//! a submission ([`crate::queue`]'s line, `VICTORY_ASYNC_SUBMIT`) copied title
//! pages that a page mapping had changed after that submission was put in the
//! line. Refresh level only: nothing says which draw read the pages. The line
//! gives counts per frame; no address, range, queue or content is said.
//!
//! What is known, and how:
//!
//! - A note is taken in `watch::title_memory_unmapping` and
//!   `title_memory_remapped`, which run inside the change of mapping (the
//!   change count is odd then). A read is bracketed: the note sequence, then
//!   the change count, before; the change count, then the sequence, after. A
//!   note below the first sequence, seen with an even change count that is
//!   the same after the read and with no note taken meanwhile, belongs to a
//!   change that was over before the read began.
//! - Any other read (odd count before, count or sequence moved) met a change:
//!   "during a change", never a late map that was over.
//! - The submission's sequence is taken when it is put in the line and kept
//!   through unfolding; joined parts keep the lowest and the highest. A note
//!   between the two is unknown. So is a note of a change that was under way
//!   when the entry was put in the line (the stamp keeps the odd change count,
//!   read after the sequence): that map began before the entry.
//! - Origin is known only for `CopyPageMappings` notes taken on the thread
//!   that called it (its queue, and the line's next entry number at the
//!   call). CPU maps, the runtime's own and maps done on other threads are
//!   unknown. A map of either queue called before the entry (or its last
//!   joined part) was put in the line is unknown: the line's next number at
//!   the call must lie past it.
//! - Queue releases are counted before the object is let go, at every
//!   release call: a queue released, or possibly released, since the entry
//!   was stamped makes the note's queue unknown (its address may name another
//!   queue now).
//! - A source read that was not whole, anywhere, during the bracket makes the
//!   read "not whole". A card copy without a CPU side copies nothing on the
//!   CPU (its sends read title memory later): its runs are "not read here".
//! - Those sends' own reads of title memory (`host::send::take`, run by the
//!   submission that sends them, ahead of its lists) are bracketed the same
//!   way and counted apart ([`after_send`]): with the sending submission's
//!   provenance. The card's list of changed ranges is one for all copies, so
//!   nothing says which refresh noted a range, nor which draw reads it.
//! - Notes are kept in a ring of [`RING`], in sequence order: an entry older
//!   than what the ring let go is unknown, and so is a read whose window
//!   holds more than [`SCAN`] notes (told from the sequence numbers, without
//!   the lock). The window is found by halving, so notes taken after the
//!   bracket are never walked; under the lock only its notes are copied out
//!   (at most [`SCAN`]), and the runs are matched after it is let go.
//! - With the trace off nothing here takes a lock or changes a thread local.

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::atomic::{
    AtomicU64,
    Ordering::{Relaxed, SeqCst},
};
use std::sync::{Mutex, OnceLock};

/// Notes kept.
const RING: usize = 4096;
/// Notes looked at for one read at most.
const SCAN: usize = 256;

/// Whether the trace is on (`VICTORY_LATE_REFRESH_TRACE=1`).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LATE_REFRESH_TRACE").is_some_and(|v| v == "1"))
}

/// Who made a page mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    /// `CopyPageMappings` on `queue` (the line's key), when the line's next
    /// entry was to get number `next`.
    Queue { queue: usize, next: u64 },
    /// Not known.
    Unknown,
}

#[derive(Clone, Copy, Debug)]
struct Note {
    seq: u64,
    origin: Origin,
    /// Queues released when the note was taken.
    releases: u64,
    /// The change count then (odd: the change the note is of).
    change: u64,
    from: usize,
    to: usize,
}

/// What an entry of the line was put there with: the next note's sequence
/// (0: not traced), the queues released by then, and the change count read
/// after the sequence.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Stamp {
    seq: u64,
    releases: u64,
    change: u64,
}

impl Stamp {
    /// The change under way when the entry was put in the line, if one was.
    fn in_flight(&self) -> Option<u64> {
        (self.change % 2 == 1).then_some(self.change)
    }
}

/// The submission the line's thread is preparing: its queue, the highest
/// entry number of its parts, and the lowest and highest of their stamps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Provenance {
    queue: usize,
    last: u64,
    lo: Stamp,
    hi: Stamp,
}

struct Ring {
    notes: VecDeque<Note>,
    /// Notes below this sequence may have been let go.
    gone_below: u64,
}

static NOTES: Mutex<Ring> = Mutex::new(Ring {
    notes: VecDeque::new(),
    gone_below: 0,
});
/// The sequence the next note gets (0 is "not traced").
static SEQ: AtomicU64 = AtomicU64::new(1);
/// Title queues released.
static RELEASES: AtomicU64 = AtomicU64::new(0);
/// Source reads that were not whole.
static NOT_WHOLE: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static PREPARING: Cell<Option<Provenance>> = const { Cell::new(None) };
    static ORIGIN: Cell<Option<Origin>> = const { Cell::new(None) };
}

/// The stamp of an entry put in the line now.
pub(crate) fn stamp() -> Stamp {
    if !on() {
        return Stamp::default();
    }
    // The sequence first, then the change count: a change begun in between
    // is taken as under way (unknown), never as over before the entry.
    let seq = SEQ.load(SeqCst);
    let releases = RELEASES.load(SeqCst);
    let change = crate::watch::changes();
    Stamp {
        seq,
        releases,
        change,
    }
}

/// `range` (lowest, highest) with a joined part's `stamp`; an untraced part
/// makes the whole untraced.
pub(crate) fn widen((lo, hi): (Stamp, Stamp), stamp: Stamp) -> (Stamp, Stamp) {
    if lo.seq == 0 || stamp.seq == 0 {
        return (Stamp::default(), Stamp::default());
    }
    (
        if stamp.seq < lo.seq { stamp } else { lo },
        if stamp.seq > hi.seq { stamp } else { hi },
    )
}

/// A title queue is about to be released (at every release call, before the
/// object may be let go: a later object at its address finds the count
/// moved).
pub(crate) fn queue_releasing() {
    if on() {
        RELEASES.fetch_add(1, SeqCst);
    }
}

/// A source read was not whole (`crate::host::copy_mapped`).
pub(crate) fn not_whole() {
    if on() {
        NOT_WHOLE.fetch_add(1, SeqCst);
    }
}

/// Maps made by this thread until it drops are `CopyPageMappings`'.
pub(crate) struct QueueMap(Option<Origin>);

impl Drop for QueueMap {
    fn drop(&mut self) {
        ORIGIN.set(self.0);
    }
}

/// `None` with the trace off: `next` (the line's next entry number, which
/// takes the line's lock) is not asked, and the thread local is not touched.
pub(crate) fn queue_map(queue: usize, next: impl FnOnce() -> u64) -> Option<QueueMap> {
    if !on() {
        return None;
    }
    let next = next();
    Some(QueueMap(
        ORIGIN.replace(Some(Origin::Queue { queue, next })),
    ))
}

/// This thread prepares the submission until it drops.
pub(crate) struct Preparing(Option<Provenance>);

impl Drop for Preparing {
    fn drop(&mut self) {
        PREPARING.set(self.0);
    }
}

/// `None` with the trace off (the thread local is not touched).
pub(crate) fn preparing(queue: usize, last: u64, (lo, hi): (Stamp, Stamp)) -> Option<Preparing> {
    if !on() {
        return None;
    }
    Some(Preparing(PREPARING.replace(Some(Provenance {
        queue,
        last,
        lo,
        hi,
    }))))
}

/// Title memory `[at, at + len)` is unmapped or mapped again (inside the
/// change of mapping).
pub(crate) fn mapped(at: usize, len: usize) {
    if !on() {
        return;
    }
    let origin = ORIGIN.get().unwrap_or(Origin::Unknown);
    let releases = RELEASES.load(SeqCst);
    let change = crate::watch::changes();
    let mut ring = NOTES.lock().unwrap_or_else(|e| e.into_inner());
    // (Numbered under the lock: the ring is in sequence order.)
    let seq = SEQ.fetch_add(1, SeqCst);
    push(
        &mut ring,
        Note {
            seq,
            origin,
            releases,
            change,
            from: at,
            to: at.saturating_add(len),
        },
    );
}

fn push(ring: &mut Ring, note: Note) {
    if ring.notes.len() == RING
        && let Some(old) = ring.notes.pop_front()
    {
        ring.gone_below = old.seq + 1;
    }
    ring.notes.push_back(note);
}

/// The first half of a read's bracket ([`after`]).
pub(crate) struct Before {
    provenance: Option<Provenance>,
    seq: u64,
    changes: u64,
    not_whole: u64,
    /// False: the runs are not read on the CPU here (a card copy without a
    /// CPU side).
    observed: bool,
}

/// `None` with the trace off. `observed`: the runs are read from title
/// memory on this thread now.
pub(crate) fn before(observed: bool) -> Option<Before> {
    if !on() {
        return None;
    }
    let provenance = PREPARING.get();
    // The sequence first, then the change count (module text).
    let seq = SEQ.load(SeqCst);
    let changes = crate::watch::changes();
    let not_whole = NOT_WHOLE.load(SeqCst);
    Some(Before {
        provenance,
        seq,
        changes,
        not_whole,
        observed,
    })
}

/// How a read met the page mappings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Class {
    /// No mapping since the entry was put in the line met it.
    Early,
    /// A mapping on the submission's own queue, called after its entry was
    /// put in the line and over before the read, met it.
    LateSameQueue,
    /// The same from another queue (ordered only by fences).
    LateOtherQueue,
    /// A change of mapping was under way, or came, during the read.
    DuringRead,
    /// A source read was not whole during it.
    NotWhole,
    /// Not read on the CPU here (a card copy without a CPU side).
    Unobserved,
    Unknown(Why),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    /// No submission of the line, or one put there untraced.
    Untracked,
    /// Notes since the entry were let go.
    Overflow,
    /// More than [`SCAN`] notes since the entry (told from the sequence
    /// numbers alone, so a long window whose oldest notes were let go is
    /// counted here too).
    Scan,
    /// A mapping of unknown origin met it.
    Origin,
    /// A mapping between joined parts' entries met it.
    Joined,
    /// A queue was released since the entry: the queue may not be the same.
    QueueReused,
    /// A mapping called before its entry (or its last joined part) was put in
    /// the line, noted after; or one of a change under way when it was put
    /// there.
    Overlap,
}

struct Bracket {
    seq: (u64, u64),
    changes: (u64, u64),
    not_whole: bool,
    observed: bool,
}

/// The second half: classifies and counts each of `runs` (title addresses,
/// from and to) the read copied, and returns the classes.
pub(crate) fn after(before: Before, runs: &[(usize, usize)]) -> Vec<Class> {
    bracketed(before, runs, &REFRESHES)
}

/// [`after`] for a send's read of title memory (a card copy without a CPU
/// side), counted apart from the refreshes.
pub(crate) fn after_send(before: Before, runs: &[(usize, usize)]) -> Vec<Class> {
    bracketed(before, runs, &SENDS)
}

fn bracketed(before: Before, runs: &[(usize, usize)], tally: &Tally) -> Vec<Class> {
    // The change count first, then the sequence (module text).
    let changes = crate::watch::changes();
    let seq = SEQ.load(SeqCst);
    let not_whole = NOT_WHOLE.load(SeqCst);
    let bracket = Bracket {
        seq: (before.seq, seq),
        changes: (before.changes, changes),
        not_whole: not_whole != before.not_whole,
        observed: before.observed,
    };
    let classes = judge(
        before.provenance.as_ref(),
        &bracket,
        || NOTES.lock().unwrap_or_else(|e| e.into_inner()),
        runs,
    );
    tally.add(&classes, runs);
    classes
}

/// What the bracket and the provenance alone say, without the ring: in
/// this order, not read here, a change met, not whole, untracked, and a
/// window of more notes than [`SCAN`] (every sequence number is a note in
/// the ring until it is let go, so the window has exactly as many notes as
/// the numbers between the stamp and the first look).
fn settled(p: Option<&Provenance>, b: &Bracket) -> Option<Class> {
    if !b.observed {
        return Some(Class::Unobserved);
    }
    // Odd at the first look, or moved: a change met the read part-way.
    if b.changes.0 % 2 == 1 || b.changes.0 != b.changes.1 || b.seq.0 != b.seq.1 {
        return Some(Class::DuringRead);
    }
    if b.not_whole {
        return Some(Class::NotWhole);
    }
    let Some(p) = p.filter(|p| p.lo.seq != 0) else {
        return Some(Class::Unknown(Why::Untracked));
    };
    if b.seq.0.saturating_sub(p.lo.seq) > SCAN as u64 {
        return Some(Class::Unknown(Why::Scan));
    }
    None
}

/// The notes from the entry's stamp to the read's first look, by index in
/// the ring, and before the stamp those of a change under way at it; found
/// by halving (the ring is in sequence order), so notes taken after the
/// first look are never walked. More than [`SCAN`] in all: `Scan`.
fn window(p: &Provenance, b: &Bracket, ring: &Ring) -> Result<std::ops::Range<usize>, Class> {
    if p.lo.seq < ring.gone_below {
        return Err(Class::Unknown(Why::Overflow));
    }
    let in_flight = p.lo.in_flight();
    // That change's earlier notes may be among those let go.
    if in_flight.is_some()
        && ring.gone_below > 0
        && ring
            .notes
            .front()
            .is_some_and(|n| Some(n.change) == in_flight)
    {
        return Err(Class::Unknown(Why::Overflow));
    }
    let notes = &ring.notes;
    let end = notes.partition_point(|n| n.seq < b.seq.0);
    let mut start = notes.partition_point(|n| n.seq < p.lo.seq).min(end);
    if end - start > SCAN {
        return Err(Class::Unknown(Why::Scan));
    }
    if let Some(change) = in_flight {
        while start > 0 && notes[start - 1].change == change {
            if end - start == SCAN {
                return Err(Class::Unknown(Why::Scan));
            }
            start -= 1;
        }
    }
    Ok(start..end)
}

/// Each of `runs` classed. What the bracket alone says takes no lock; the
/// ring is held only to find the window and copy out its notes that touch
/// the runs' span (at most [`SCAN`]), once for all of the runs, and the runs
/// are matched against them after it is let go.
fn judge<R: std::ops::Deref<Target = Ring>>(
    p: Option<&Provenance>,
    b: &Bracket,
    ring: impl FnOnce() -> R,
    runs: &[(usize, usize)],
) -> Vec<Class> {
    if let Some(class) = settled(p, b) {
        return vec![class; runs.len()];
    }
    let Some(p) = p else {
        return vec![Class::Unknown(Why::Untracked); runs.len()];
    };
    let low = runs.iter().map(|r| r.0).min().unwrap_or(0);
    let high = runs.iter().map(|r| r.1).max().unwrap_or(0);
    let notes = {
        let ring = ring();
        window(p, b, &ring).map(|window| {
            ring.notes
                .range(window)
                .filter(|n| n.to > low && n.from < high)
                .copied()
                .collect::<Vec<Note>>()
        })
    };
    match notes {
        Ok(notes) => runs.iter().map(|&run| met(p, &notes, run)).collect(),
        Err(class) => vec![class; runs.len()],
    }
}

/// One run against the notes of the window.
fn met(p: &Provenance, window: &[Note], (from, to): (usize, usize)) -> Class {
    let in_flight = p.lo.in_flight();
    let (mut same, mut other) = (false, false);
    for n in window {
        if n.to <= from || n.from >= to {
            continue;
        }
        // Of a map begun before the entry was put in the line.
        if in_flight == Some(n.change) {
            return Class::Unknown(Why::Overlap);
        }
        // Late for the joined parts put in the line before it only.
        if n.seq < p.hi.seq {
            return Class::Unknown(Why::Joined);
        }
        let Origin::Queue { queue, next } = n.origin else {
            return Class::Unknown(Why::Origin);
        };
        if n.releases != p.lo.releases {
            return Class::Unknown(Why::QueueReused);
        }
        // Called after every part of the submission was put in the line,
        // on whichever queue: the line's next number at the call is past
        // its last (numbers are given under the line's lock).
        if next <= p.last {
            return Class::Unknown(Why::Overlap);
        }
        if queue == p.queue {
            same = true;
        } else {
            other = true;
        }
    }
    if same {
        Class::LateSameQueue
    } else if other {
        Class::LateOtherQueue
    } else {
        Class::Early
    }
}

/// One run, for the tests.
#[cfg(test)]
fn classify(p: Option<&Provenance>, b: &Bracket, ring: &Ring, run: (usize, usize)) -> Class {
    judge(p, b, || ring, &[run])[0]
}

const CLASSES: usize = 13;

/// Runs and their bytes by class, since the last line.
struct Tally {
    counts: [AtomicU64; CLASSES],
    bytes: [AtomicU64; CLASSES],
}

impl Tally {
    const fn new() -> Tally {
        Tally {
            counts: [const { AtomicU64::new(0) }; CLASSES],
            bytes: [const { AtomicU64::new(0) }; CLASSES],
        }
    }

    fn add(&self, classes: &[Class], runs: &[(usize, usize)]) {
        for (&class, &(from, to)) in classes.iter().zip(runs) {
            let at = index(class);
            self.counts[at].fetch_add(1, Relaxed);
            self.bytes[at].fetch_add(to.saturating_sub(from) as u64, Relaxed);
        }
    }

    /// Per frame since the last take, runs and KB by class; `None` if none.
    fn take(&self, frames: f64) -> Option<(Vec<f64>, Vec<f64>)> {
        let frames = frames.max(1.0);
        let n: Vec<f64> = self
            .counts
            .iter()
            .map(|c| c.swap(0, Relaxed) as f64 / frames)
            .collect();
        let kb: Vec<f64> = self
            .bytes
            .iter()
            .map(|b| b.swap(0, Relaxed) as f64 / 1024.0 / frames)
            .collect();
        (!n.iter().all(|&v| v == 0.0)).then_some((n, kb))
    }

    /// Runs counted in `class` so far (not taken).
    #[cfg(test)]
    fn count(&self, class: Class) -> u64 {
        self.counts[index(class)].load(Relaxed)
    }
}

/// Refreshes' reads ([`after`]) and sends' reads ([`after_send`]).
static REFRESHES: Tally = Tally::new();
static SENDS: Tally = Tally::new();

/// Runs counted in `class` so far: by refreshes, by sends.
#[cfg(test)]
pub(crate) fn counted(class: Class) -> (u64, u64) {
    (REFRESHES.count(class), SENDS.count(class))
}

fn index(class: Class) -> usize {
    match class {
        Class::Early => 0,
        Class::LateSameQueue => 1,
        Class::LateOtherQueue => 2,
        Class::DuringRead => 3,
        Class::NotWhole => 4,
        Class::Unknown(Why::Untracked) => 5,
        Class::Unknown(Why::Overflow) => 6,
        Class::Unknown(Why::Scan) => 7,
        Class::Unknown(Why::Origin) => 8,
        Class::Unknown(Why::Joined) => 9,
        Class::Unknown(Why::QueueReused) => 10,
        Class::Unknown(Why::Overlap) => 11,
        Class::Unobserved => 12,
    }
}

/// The unknown part of a line: the runs per frame in all, then by reason.
fn unknown_text(n: &[f64]) -> String {
    format!(
        "unknown {:.2} (untracked {:.2}, history let go {:.2}, scan cut {:.2}, origin {:.2}, joined {:.2}, \
         queue released {:.2}, map called before the entry {:.2})",
        n[5..12].iter().sum::<f64>(),
        n[5],
        n[6],
        n[7],
        n[8],
        n[9],
        n[10],
        n[11],
    )
}

/// For the frame-rate line: the counts since the last one.
pub(crate) fn line(frames: f64) {
    if !on() {
        return;
    }
    if let Some((n, kb)) = REFRESHES.take(frames) {
        tracing::info!(
            "refresh runs by the page mappings they met, per frame (VICTORY_LATE_REFRESH_TRACE; refresh level, no draw): early {:.1}, \
             late on their own queue {:.2} ({:.1} KB), late from another queue {:.2} ({:.1} KB), during a change {:.2}, not whole {:.2}, \
             not read here (card copies without a CPU side) {:.2}, {}",
            n[0],
            n[1],
            kb[1],
            n[2],
            kb[2],
            n[3],
            n[4],
            n[12],
            unknown_text(&n),
        );
    }
    if let Some((n, kb)) = SENDS.take(frames) {
        tracing::info!(
            "card sends' reads of title memory by the page mappings they met, per frame (VICTORY_LATE_REFRESH_TRACE; \
             sending submission provenance): early {:.1} ({:.1} KB), \
             late on their own queue {:.2} ({:.1} KB), late from another queue {:.2} ({:.1} KB), during a change {:.2}, \
             not whole {:.2}, {}",
            n[0],
            kb[0],
            n[1],
            kb[1],
            n[2],
            kb[2],
            n[3],
            n[4],
            unknown_text(&n),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: usize = 0x10_0000;
    const RUN: (usize, usize) = (AT, AT + 0x1_0000);

    fn stamp(seq: u64) -> Stamp {
        Stamp {
            seq,
            releases: 0,
            change: 4,
        }
    }

    fn note(seq: u64, origin: Origin, change: u64) -> Note {
        Note {
            seq,
            origin,
            releases: 0,
            change,
            from: AT,
            to: AT + 0x1_0000,
        }
    }

    /// The read's submission: queue 1, entry 5, put in the line at note 10.
    fn provenance() -> Provenance {
        Provenance {
            queue: 1,
            last: 5,
            lo: stamp(10),
            hi: stamp(10),
        }
    }

    /// A read begun at note sequence 13 with no change met.
    fn quiet() -> Bracket {
        Bracket {
            seq: (13, 13),
            changes: (4, 4),
            not_whole: false,
            observed: true,
        }
    }

    fn ring(notes: &[(u64, Origin)]) -> Ring {
        let mut ring = Ring {
            notes: VecDeque::new(),
            gone_below: 0,
        };
        for &(seq, origin) in notes {
            push(&mut ring, note(seq, origin, 3));
        }
        ring
    }

    fn queue(queue: usize, next: u64) -> Origin {
        Origin::Queue { queue, next }
    }

    /// Unordered (`VICTORY_PAGE_MAP_ORDER=0`) and ordered parked: the map
    /// of the read's own queue was called after its entry and was over
    /// before the read.
    #[test]
    fn a_map_of_its_queue_over_before_the_read_is_late() {
        let r = ring(&[(12, queue(1, 7))]);
        assert_eq!(
            classify(Some(&provenance()), &quiet(), &r, RUN),
            Class::LateSameQueue
        );
        let r = ring(&[(12, queue(2, 7))]);
        assert_eq!(
            classify(Some(&provenance()), &quiet(), &r, RUN),
            Class::LateOtherQueue
        );
    }

    /// Ordered, unparked: the map waited for the read, so its note is newer
    /// than the read's first look; and maps before the entry, or elsewhere,
    /// are not counted.
    #[test]
    fn maps_after_the_read_before_the_entry_or_elsewhere_are_early() {
        let r = ring(&[(9, queue(1, 7)), (13, queue(1, 7)), (14, queue(1, 7))]);
        assert_eq!(
            classify(Some(&provenance()), &quiet(), &r, RUN),
            Class::Early
        );
        let mut elsewhere = ring(&[]);
        push(
            &mut elsewhere,
            Note {
                from: AT + 0x2_0000,
                to: AT + 0x3_0000,
                ..note(12, queue(1, 7), 3)
            },
        );
        assert_eq!(
            classify(Some(&provenance()), &quiet(), &elsewhere, RUN),
            Class::Early
        );
    }

    /// A change under way at the first look, one that came during the read,
    /// or a note taken meanwhile: never a late map that was over.
    #[test]
    fn a_change_during_the_read_is_never_late() {
        let r = ring(&[(12, queue(1, 7))]);
        for b in [
            Bracket {
                seq: (13, 13),
                changes: (5, 5),
                not_whole: false,
                observed: true,
            },
            Bracket {
                seq: (13, 13),
                changes: (4, 6),
                not_whole: false,
                observed: true,
            },
            Bracket {
                seq: (13, 14),
                changes: (4, 4),
                not_whole: false,
                observed: true,
            },
        ] {
            assert_eq!(
                classify(Some(&provenance()), &b, &r, RUN),
                Class::DuringRead
            );
        }
        let b = Bracket {
            not_whole: true,
            ..quiet()
        };
        assert_eq!(classify(Some(&provenance()), &b, &r, RUN), Class::NotWhole);
    }

    /// A full ring lets the oldest notes go: an entry stamped before them is
    /// unknown, never early, even when its window is short (the notes let go
    /// were pushed out by later ones).
    #[test]
    fn a_wrapped_history_is_unknown() {
        let mut r = ring(&[]);
        for seq in 1..=(RING as u64 + 1) {
            push(
                &mut r,
                Note {
                    from: 0,
                    to: 1,
                    ..note(seq, queue(1, 7), 3)
                },
            );
        }
        assert_eq!(r.notes.len(), RING);
        assert_eq!(r.gone_below, 2);
        let old = Provenance {
            lo: stamp(1),
            hi: stamp(1),
            ..provenance()
        };
        let short = Bracket {
            seq: (3, 3),
            ..quiet()
        };
        assert_eq!(
            classify(Some(&old), &short, &r, RUN),
            Class::Unknown(Why::Overflow)
        );
        // More than a scan's worth of notes is cut, unknown, without the
        // ring (let go or not).
        let long = Bracket {
            seq: (RING as u64 + 2, RING as u64 + 2),
            ..quiet()
        };
        let new = Provenance {
            lo: stamp(2),
            hi: stamp(2),
            ..provenance()
        };
        for p in [&old, &new] {
            assert_eq!(settled(Some(p), &long), Some(Class::Unknown(Why::Scan)));
            assert_eq!(classify(Some(p), &long, &r, RUN), Class::Unknown(Why::Scan));
        }
    }

    /// Notes taken after the read's first look neither count toward the cap
    /// nor are walked: a window of one note, with a full ring after it, is
    /// classed by that note.
    #[test]
    fn notes_after_the_first_look_are_not_scanned() {
        let mut r = ring(&[(12, queue(1, 7))]);
        for seq in 13..(13 + RING as u64 - 1) {
            push(&mut r, note(seq, Origin::Unknown, 3));
        }
        assert_eq!(r.notes.len(), RING);
        assert_eq!(
            classify(Some(&provenance()), &quiet(), &r, RUN),
            Class::LateSameQueue
        );
        // At the cap and one past it (a read begun at note 1000).
        let far = Bracket {
            seq: (1000, 1000),
            ..quiet()
        };
        let from = |seq: u64| Provenance {
            lo: stamp(seq),
            hi: stamp(seq),
            ..provenance()
        };
        let cap = 1000 - SCAN as u64;
        let mut full = ring(&[]);
        for seq in cap..1000 {
            push(
                &mut full,
                Note {
                    from: 0,
                    to: 1,
                    ..note(seq, queue(1, 7), 3)
                },
            );
        }
        assert_eq!(classify(Some(&from(cap)), &far, &full, RUN), Class::Early);
        assert_eq!(
            classify(Some(&from(cap - 1)), &far, &full, RUN),
            Class::Unknown(Why::Scan)
        );
        // A change under way at the stamp widens the window back, within the
        // same cap.
        let in_flight = Provenance {
            lo: Stamp {
                change: 5,
                ..stamp(cap)
            },
            hi: Stamp {
                change: 5,
                ..stamp(cap)
            },
            ..provenance()
        };
        let mut before = ring(&[]);
        push(
            &mut before,
            Note {
                from: 0,
                to: 1,
                ..note(cap - 1, queue(1, 7), 5)
            },
        );
        for seq in cap..1000 {
            push(
                &mut before,
                Note {
                    from: 0,
                    to: 1,
                    ..note(seq, queue(1, 7), 7)
                },
            );
        }
        assert_eq!(
            classify(Some(&in_flight), &far, &before, RUN),
            Class::Unknown(Why::Scan)
        );
    }

    /// A card copy without a CPU side reads nothing at the refresh: its runs
    /// are not observed, whatever met them, and the ring is not looked at.
    #[test]
    fn a_run_not_read_here_is_unobserved() {
        let late = ring(&[(12, queue(1, 7))]);
        let unread = Bracket {
            observed: false,
            ..quiet()
        };
        assert_eq!(
            classify(Some(&provenance()), &unread, &late, RUN),
            Class::Unobserved
        );
        let changing = Bracket {
            changes: (5, 6),
            observed: false,
            ..quiet()
        };
        assert_eq!(
            settled(Some(&provenance()), &changing),
            Some(Class::Unobserved)
        );
        assert_eq!(settled(None, &unread), Some(Class::Unobserved));
    }

    /// A map of either queue called before the submission's entry, or
    /// between its joined parts' entries (the line's next number at the call
    /// not past the last part's), is never late.
    #[test]
    fn a_map_called_before_the_last_part_is_not_late() {
        for origin in [queue(1, 5), queue(2, 5), queue(2, 3)] {
            let r = ring(&[(12, origin)]);
            assert_eq!(
                classify(Some(&provenance()), &quiet(), &r, RUN),
                Class::Unknown(Why::Overlap),
                "{origin:?}"
            );
        }
        let joined = Provenance {
            last: 8,
            ..provenance()
        };
        for origin in [queue(1, 7), queue(2, 7), queue(2, 8)] {
            let r = ring(&[(12, origin)]);
            assert_eq!(
                classify(Some(&joined), &quiet(), &r, RUN),
                Class::Unknown(Why::Overlap),
                "{origin:?}"
            );
        }
        let r = ring(&[(12, queue(2, 9))]);
        assert_eq!(
            classify(Some(&joined), &quiet(), &r, RUN),
            Class::LateOtherQueue
        );
    }

    #[test]
    fn what_cannot_be_told_is_unknown() {
        let late = ring(&[(12, queue(1, 7))]);
        assert_eq!(
            classify(None, &quiet(), &late, RUN),
            Class::Unknown(Why::Untracked)
        );
        let untraced = Provenance {
            lo: Stamp::default(),
            hi: Stamp::default(),
            ..provenance()
        };
        assert_eq!(
            classify(Some(&untraced), &quiet(), &late, RUN),
            Class::Unknown(Why::Untracked)
        );
        let r = ring(&[(12, Origin::Unknown)]);
        assert_eq!(
            classify(Some(&provenance()), &quiet(), &r, RUN),
            Class::Unknown(Why::Origin)
        );
        let joined = Provenance {
            hi: stamp(12),
            ..provenance()
        };
        let r = ring(&[(11, queue(1, 7))]);
        assert_eq!(
            classify(Some(&joined), &quiet(), &r, RUN),
            Class::Unknown(Why::Joined)
        );
        let r = ring(&[(12, queue(1, 5))]);
        assert_eq!(
            classify(Some(&provenance()), &quiet(), &r, RUN),
            Class::Unknown(Why::Overlap)
        );
        let mut r = ring(&[]);
        push(
            &mut r,
            Note {
                releases: 1,
                ..note(12, queue(1, 7), 3)
            },
        );
        assert_eq!(
            classify(Some(&provenance()), &quiet(), &r, RUN),
            Class::Unknown(Why::QueueReused)
        );
    }

    /// The entry was put in the line while change 5 was under way: that
    /// change's notes, before or after the stamp, are of a map begun before
    /// the entry.
    #[test]
    fn a_map_under_way_when_the_entry_was_stamped_is_unknown() {
        let stamped = Provenance {
            lo: Stamp {
                change: 5,
                ..stamp(10)
            },
            hi: Stamp {
                change: 5,
                ..stamp(10)
            },
            ..provenance()
        };
        for at in [9, 11] {
            let mut r = ring(&[]);
            push(&mut r, note(at, queue(1, 7), 5));
            assert_eq!(
                classify(Some(&stamped), &quiet(), &r, RUN),
                Class::Unknown(Why::Overlap),
                "note {at}"
            );
        }
        // A later change of the same queue is late as usual.
        let mut r = ring(&[]);
        push(&mut r, note(9, queue(1, 7), 5));
        push(
            &mut r,
            Note {
                from: 0,
                to: 1,
                ..note(11, queue(1, 7), 5)
            },
        );
        push(&mut r, note(12, queue(1, 7), 7));
        assert_eq!(
            classify(Some(&stamped), &quiet(), &r, RUN),
            Class::Unknown(Why::Overlap)
        );
        let mut later = ring(&[]);
        push(&mut later, note(12, queue(1, 7), 7));
        assert_eq!(
            classify(Some(&stamped), &quiet(), &later, RUN),
            Class::LateSameQueue
        );
    }

    /// A send's read is counted apart from the refreshes' (the existing
    /// numbers keep their meaning), with its own classes: one outside the
    /// line is untracked, and an observed send is never "not read here".
    #[test]
    fn sends_are_counted_apart_from_refreshes() {
        let (refreshes, sends) = (Tally::new(), Tally::new());
        let late = ring(&[(12, queue(1, 7))]);
        let outside = judge(None, &quiet(), || &late, &[RUN]);
        assert_eq!(outside, [Class::Unknown(Why::Untracked)]);
        sends.add(&outside, &[RUN]);
        let read = judge(Some(&provenance()), &quiet(), || &late, &[RUN]);
        assert_eq!(read, [Class::LateSameQueue]);
        sends.add(&read, &[RUN]);
        let noted = judge(
            Some(&provenance()),
            &Bracket {
                observed: false,
                ..quiet()
            },
            || &late,
            &[RUN],
        );
        refreshes.add(&noted, &[RUN]);
        assert_eq!(sends.count(Class::Unknown(Why::Untracked)), 1);
        assert_eq!(sends.count(Class::LateSameQueue), 1);
        assert_eq!(sends.count(Class::Unobserved), 0);
        assert_eq!(refreshes.count(Class::Unobserved), 1);
        assert_eq!(refreshes.count(Class::LateSameQueue), 0);
        let (n, kb) = sends.take(1.0).expect("counted");
        assert_eq!((n[1], n[5], n[12]), (1.0, 1.0, 0.0));
        assert_eq!(kb[1], 64.0);
        assert!(sends.take(1.0).is_none(), "taken");
        assert!(refreshes.take(1.0).is_some());
    }

    #[test]
    fn joined_stamps_keep_the_lowest_and_highest() {
        let (lo, hi) = widen((stamp(10), stamp(10)), stamp(12));
        assert_eq!((lo.seq, hi.seq), (10, 12));
        let (lo, hi) = widen((lo, hi), stamp(8));
        assert_eq!((lo.seq, hi.seq), (8, 12));
        assert_eq!(
            widen((lo, hi), Stamp::default()),
            (Stamp::default(), Stamp::default())
        );
    }
}
