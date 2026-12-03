//! A page of title memory is taken into a host copy once for the
//! submissions that can need it (`VICTORY_TAKE_ONCE`; off by default).
//!
//! Why: at the boats 33 to 37 MB a frame are read from title memory into
//! host copies and compared, and half of them compare equal (sessions 2 and
//! 5 of 2026-12-02). A guard block opened by a
//! title write rests open for 3 ms and counts as written at every asking,
//! so each of the two or three submissions prepared in that time takes the
//! whole 64 KiB again; some eleven submissions wait in the line meanwhile.
//!
//! The rule: a list reads what the title wrote before it submitted the list
//! (what lies behind a wait: before the wait went). A page the copy took
//! after that already holds all of it; what the title writes later is a
//! later submission's. So a stale page is left as it is, still stale, for a
//! submission when
//!
//! 1. the copy took it at an asking after the title submitted every part of
//!    the submission ([`since_now`], carried by the line of submissions:
//!    `crate::queue::behind`), and
//! 2. the runtime itself has not written title memory in that 64 KiB since
//!    ([`writing`]: what a submission's own steps or the card's results put
//!    there is in the order of the submissions, and the next must see it).
//!
//! A later submission, submitted after the take, takes the page as before.
//! A submission whose submit is not known (one not from the line) takes
//! everything, as before.
//!
//! The bytes a submission reads move towards its own submit and never past
//! what they are today: nothing is taken that was not taken before, and a
//! take that is left out writes nothing into a copy a submission on the
//! card may be reading.
//!
//! `VICTORY_TAKE_ONCE=2` is the audit: every take is made as before, and
//! the pages the rule would have left are counted, with those whose bytes
//! in the refreshed range differed from the copy's (what the title wrote
//! after the submit, or a writer of ours that [`writing`] does not know: the
//! number that says what the rule changes). `1` is the rule. `VICTORY_AB`
//! may turn it between off and `1` while the title runs (diagnostics
//! builds): a page left stale is taken by whatever asks next with the rule
//! off, and the stamps are kept in both phases.

use crate::watch::PAGE;
use crate::writes::Writer;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed, Ordering::SeqCst};

/// 0: off; 1: the rule; 2: the audit.
pub(crate) fn mode() -> u8 {
    static AUDIT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *AUDIT.get_or_init(|| std::env::var_os("VICTORY_TAKE_ONCE").is_some_and(|v| v == "2")) {
        return 2;
    }
    u8::from(crate::asked!("VICTORY_TAKE_ONCE"))
}

/// Whether the stamps are kept: the switch is `1` or `2`, or `VICTORY_AB`
/// names it. Off, a write of ours and a submit cost one load each.
pub(crate) fn armed() -> bool {
    #[cfg(test)]
    if tests::ARMED.load(Relaxed) {
        return true;
    }
    static ARMED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ARMED.get_or_init(|| {
        #[cfg(feature = "diagnostics")]
        if crate::ab::bit("VICTORY_TAKE_ONCE").is_some() {
            return true;
        }
        // (`VICTORY_SUBMIT_TAKE` needs the stamps and the submits too.)
        std::env::var_os("VICTORY_TAKE_ONCE").is_some_and(|v| v == "1" || v == "2") || crate::submit_take::on()
    })
}

/// Slots of [`OURS`]: 64 KiB pages by their number's low bits. Two pages in
/// one slot share the higher stamp, which only makes a take.
const SLOTS: usize = 1 << 16;

/// Per slot, the highest asking number read after a write of ours into a
/// page of it.
static OURS: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];
/// Who wrote it last (for the counts only).
static OURS_BY: [AtomicU8; SLOTS] = [const { AtomicU8::new(0) }; SLOTS];

/// Writers ([`Writer`] as a number).
const WRITERS: usize = 9;

/// Per slot, writes of ours into a page of it under way ([`writing`] to
/// the drop of its [`Writing`]): a page with one under way is always taken.
static WRITING: [AtomicU32; SLOTS] = [const { AtomicU32::new(0) }; SLOTS];

/// The runtime is about to write title memory `[at, at + len)`; the bytes
/// go in while the returned [`Writing`] lives, and it is dropped after them.
///
/// Fails safe whatever the threads do (review of 85c5f99, (c)):
/// - Before the write the pages are marked under way (`WRITING`, SeqCst),
///   and a refresh that finds a mark takes the page. A refresh that finds
///   none either comes before the write began, when nothing of it is in
///   title memory to miss, or after the stamp below, which it then sees
///   (the stamp is stored before the mark is taken away).
/// - After the write a SeqCst fence, then the asking number: a take
///   numbered at most that may have read the bytes from before and is kept
///   taken (`taken <= stamp`); one numbered above it drew its number after
///   the bytes were in (`crate::watch::next_asking` is SeqCst).
/// - Every other address the title shows the pages at is stamped too
///   (`crate::inplace::shown_elsewhere`; review (a)): a copy at such an
///   address is told of the write by the watch and must not find it spare.
pub(crate) fn writing(writer: Writer, at: usize, len: usize) -> Writing {
    if !armed() || len == 0 {
        return Writing { writer, pages: Vec::new(), wrote: true };
    }
    let aliases = crate::inplace::shown_elsewhere(at / PAGE * PAGE, at.saturating_add(len));
    writing_at(writer, at, len, &aliases)
}

/// [`writing`] with the other addresses given (`(block, others)` as
/// `crate::inplace::shown_elsewhere` gives them).
fn writing_at(writer: Writer, at: usize, len: usize, aliases: &[(usize, Vec<usize>)]) -> Writing {
    let pages = pages_written(at, len, aliases);
    for &page in &pages {
        WRITING[page % SLOTS].fetch_add(1, SeqCst);
        OURS_BY[page % SLOTS].store(writer as u8, Relaxed);
    }
    Writing { writer, pages, wrote: true }
}

/// The 64 KiB pages of `[at, at + len)` and of the same bytes at every other
/// address in `aliases`.
fn pages_written(at: usize, len: usize, aliases: &[(usize, Vec<usize>)]) -> Vec<usize> {
    let end = at.saturating_add(len);
    let mut pages: Vec<usize> = (at / PAGE..end.div_ceil(PAGE)).collect();
    for (block, others) in aliases {
        let (lo, hi) = (at.max(*block), end.min(block + PAGE));
        if lo >= hi {
            continue;
        }
        for other in others {
            pages.extend((other + (lo - block)) / PAGE..(other + (hi - block)).div_ceil(PAGE));
        }
    }
    pages
}

/// A write of ours under way ([`writing`]): stamped and unmarked when
/// dropped.
pub(crate) struct Writing {
    writer: Writer,
    /// Marked, with the other addresses; empty with the stamps not kept.
    pages: Vec<usize>,
    /// Whether anything was written (not: unmarked only).
    wrote: bool,
}

impl Writing {
    /// Nothing was written after all: unmarked without a stamp.
    pub(crate) fn nothing(&mut self) {
        self.wrote = false;
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        if self.pages.is_empty() {
            return;
        }
        // The bytes are in before the number is read.
        std::sync::atomic::fence(SeqCst);
        let now = crate::watch::asking_now();
        for &page in &self.pages {
            if self.wrote {
                OURS[page % SLOTS].fetch_max(now, SeqCst);
                OURS_BY[page % SLOTS].store(self.writer as u8, Relaxed);
            }
            WRITING[page % SLOTS].fetch_sub(1, SeqCst);
        }
        if self.wrote {
            COUNTS[WROTE].fetch_add(1, Relaxed);
        }
    }
}

/// The watch was told of a write of ours (`crate::watch::wrote`), after it:
/// stamped, as a stop for a writer that is not wrapped in [`writing`] (each
/// that is has stamped already; this only raises the stamp, and does not
/// change who is counted as the writer). Without the mark before, so not
/// safe against a refresh on another thread during the write: every writer
/// known is wrapped (review (b)).
pub(crate) fn told(at: usize, len: usize) {
    if !armed() || len == 0 {
        return;
    }
    let aliases = crate::inplace::shown_elsewhere(at / PAGE * PAGE, at.saturating_add(len));
    std::sync::atomic::fence(SeqCst);
    let now = crate::watch::asking_now();
    for page in pages_written(at, len, &aliases) {
        OURS[page % SLOTS].fetch_max(now, SeqCst);
    }
}

/// The asking number as the title submits (or a wait goes): takes numbered
/// above it read title memory after this. 0 with the stamps not kept.
pub(crate) fn since_now() -> u64 {
    if !armed() {
        return 0;
    }
    // (`VICTORY_SUBMIT_TAKE`: the key of the submission being submitted on
    // this thread, drawn before its looks: no later than now.)
    crate::submit_take::key_here().unwrap_or_else(crate::watch::asking_now)
}

/// `VICTORY_SUBMIT_TAKE`: whether a write of ours into page `page` is under
/// way, or was stamped at `since` or later (a write after the asking number
/// `since` was drawn reads it or a higher one).
pub(crate) fn ours_since(page: usize, since: u64) -> bool {
    WRITING[page % SLOTS].load(SeqCst) > 0 || OURS[page % SLOTS].load(SeqCst) >= since
}

thread_local! {
    /// [`since_now`] of the submission this thread is about to prepare
    /// ([`submitted`]); 0: not known.
    static NEXT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// [`since_now`] of the submission being prepared (under the submission
/// lock; its refreshes run on other threads too); 0: not known.
static NOW: AtomicU64 = AtomicU64::new(0);

/// The line is about to do a submission whose parts were all submitted by
/// asking `since` (0: not known), on this thread.
pub(crate) fn submitted(since: u64) {
    NEXT.set(since);
}

/// The line did it (it may have prepared nothing): what was said is not
/// the next one's.
pub(crate) fn gone() {
    NEXT.set(0);
}

/// A submission's preparing begins, under the submission lock, on the
/// thread [`submitted`] was called on if it was: until this is dropped its
/// refreshes go by the rule.
pub(crate) fn preparing() -> Preparing {
    let since = NEXT.replace(0);
    NOW.store(since, Relaxed);
    crate::submit_take::begin(since);
    Preparing {
        #[cfg(test)]
        since,
    }
}

/// Until dropped; with what was said of the submission.
pub(crate) struct Preparing {
    /// What was said (read by the tests only).
    #[cfg(test)]
    since: u64,
}

impl Drop for Preparing {
    fn drop(&mut self) {
        NOW.store(0, Relaxed);
        crate::submit_take::end();
    }
}

/// What the rule says of a stale page that was taken before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// The submission's submit is not known: taken.
    Unknown,
    /// Taken before the title submitted it: it needs the page.
    Needed,
    /// We wrote in it since the take: taken.
    Ours,
    /// Taken after its submit, and nothing of ours since: left.
    Spare,
}

/// The rule: `taken` is the asking the copy took the page after, `since`
/// the submission's [`since_now`] (0: not known), `ours` the page's stamp
/// in [`OURS`].
pub(crate) fn verdict(taken: u64, since: u64, ours: u64) -> Verdict {
    if since == 0 {
        Verdict::Unknown
    } else if taken <= since {
        Verdict::Needed
    } else if taken <= ours {
        Verdict::Ours
    } else {
        Verdict::Spare
    }
}

/// [`verdict`] of stale page `page` taken at `taken` for a submission
/// submitted at `since`, with what [`writing`] stored: a write of ours
/// under way in the page's slot keeps it taken. (The mark is read before
/// the stamp: a mark gone means its stamp is there.)
fn judge(page: usize, taken: u64, since: u64) -> Verdict {
    let verdict = verdict(taken, since, 0);
    if verdict != Verdict::Spare {
        return verdict;
    }
    if WRITING[page % SLOTS].load(SeqCst) > 0 {
        return Verdict::Ours;
    }
    self::verdict(taken, since, OURS[page % SLOTS].load(SeqCst))
}

/// The rule for one refresh (`crate::shadow`), if the switch is on or
/// audits.
pub(crate) struct Look {
    rule: bool,
    since: u64,
}

/// `None` with the switch off: nothing is looked at.
pub(crate) fn look() -> Option<Look> {
    match mode() {
        0 => None,
        mode => Some(Look {
            rule: mode == 1,
            since: NOW.load(Relaxed),
        }),
    }
}

impl Look {
    /// Whether takes are left out (not the audit).
    pub(crate) fn rule(&self) -> bool {
        self.rule
    }

    /// Of stale page `page` (title memory's 64 KiB page number), taken
    /// before at `taken`: counted; with the writer of ours that keeps it
    /// taken.
    pub(crate) fn stale(&self, page: usize, taken: u64) -> (Verdict, u8) {
        let verdict = judge(page, taken, self.since);
        let by = if verdict == Verdict::Ours { OURS_BY[page % SLOTS].load(Relaxed) } else { 0 };
        match verdict {
            Verdict::Unknown => COUNTS[UNKNOWN].fetch_add(1, Relaxed),
            Verdict::Needed => COUNTS[NEEDED].fetch_add(1, Relaxed),
            Verdict::Ours => BY[(by as usize).min(WRITERS - 1)][0].fetch_add(1, Relaxed),
            Verdict::Spare => COUNTS[SPARE].fetch_add(1, Relaxed),
        };
        (verdict, by)
    }

    /// The audit compared a page the rule had a verdict on with the copy:
    /// `differed` in the refreshed range, or (`None`) the copy has no side
    /// here to compare with.
    pub(crate) fn audited(&self, verdict: Verdict, by: u8, differed: Option<bool>) {
        match (verdict, differed) {
            (Verdict::Spare, Some(true)) => COUNTS[SPARE_DIFFERED].fetch_add(1, Relaxed),
            (Verdict::Spare, None) => COUNTS[SPARE_UNSEEN].fetch_add(1, Relaxed),
            (Verdict::Ours, Some(true)) => BY[(by as usize).min(WRITERS - 1)][1].fetch_add(1, Relaxed),
            _ => 0,
        };
    }

    /// Bytes of pages left untaken by the rule.
    pub(crate) fn left(&self, bytes: usize) {
        COUNTS[LEFT_BYTES].fetch_add(bytes as u64, Relaxed);
    }
}

/// Slots of [`TOOK`].
const TOOK_SLOTS: usize = 1 << 14;
/// Per slot: a page and the write it was taken for, and the copy that took
/// it ([`taking`]).
static TOOK: [[AtomicU64; 2]; TOOK_SLOTS] = [const { [const { AtomicU64::new(0) }; 2] }; TOOK_SLOTS];

/// Copy `copy` takes stale page `page` for the write noted at `write`:
/// counted if another copy took the same page for the same write (windows
/// that lie over one another: the memory worker's `VICTORY_WINDOW_WITHIN`
/// is what removes those).
pub(crate) fn taking(page: usize, write: u64, copy: u64) {
    if write == 0 {
        return;
    }
    let key = (page as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ write;
    let slot = &TOOK[page % TOOK_SLOTS];
    if slot[0].swap(key, Relaxed) == key {
        if slot[1].swap(copy, Relaxed) != copy {
            COUNTS[TWICE].fetch_add(1, Relaxed);
        }
    } else {
        slot[1].store(copy, Relaxed);
    }
    COUNTS[TAKEN].fetch_add(1, Relaxed);
}

/// A step that writes title memory where only it knows ran (`Step::Run`:
/// a title memory copy with overlapping ranges or into a heap of
/// descriptors, which notes its destination itself).
pub(crate) fn ran() {
    if armed() {
        COUNTS[RAN].fetch_add(1, Relaxed);
    }
}

/// Since the last line: stale pages taken before that the rule looked at
/// and found the submit unknown, the page needed, or spare; of the spare
/// (audit) those that differed and those not compared; bytes left untaken;
/// stale pages taken (written before), and of them those another copy took
/// for the same write; writes of ours noted; steps that note their own.
static COUNTS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
const UNKNOWN: usize = 0;
const NEEDED: usize = 1;
const SPARE: usize = 2;
const SPARE_DIFFERED: usize = 3;
const SPARE_UNSEEN: usize = 4;
const LEFT_BYTES: usize = 5;
const TAKEN: usize = 6;
const TWICE: usize = 7;
const WROTE: usize = 8;
const RAN: usize = 9;

/// Per writer of ours: pages kept taken because it wrote since the take,
/// and (audit) those of them that differed.
static BY: [[AtomicU64; 2]; WRITERS] = [const { [const { AtomicU64::new(0) }; 2] }; WRITERS];

/// A writer's short name for the line.
fn short(writer: usize) -> &'static str {
    match writer {
        1 => "land",
        2 => "back",
        3 => "CPU copy",
        4 => "texture back",
        5 => "label",
        6 => "DirectStorage",
        7 => "other (read-back rows, a list's own copy, the arenas' directory and pages)",
        8 => "a shader view",
        _ => "?",
    }
}

/// The counts for the transfer line, per frame.
pub(crate) fn line(frames: f64) -> String {
    if !armed() {
        return "VICTORY_TAKE_ONCE off".to_owned();
    }
    let frames = frames.max(1.0);
    let c = COUNTS.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames);
    let by = (0..WRITERS)
        .map(|w| (w, BY[w][0].swap(0, Relaxed) as f64 / frames, BY[w][1].swap(0, Relaxed) as f64 / frames))
        .filter(|b| b.1 > 0.0)
        .map(|(w, kept, differed)| format!("{} {:.1} ({:.1} differed)", short(w), kept, differed))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "a page taken once for the submissions that can need it (VICTORY_TAKE_ONCE, {} now): of stale pages taken before, a frame: \
         {:.1} spare ({}; {:.2} MB left untaken; audit: {:.1} of them differed from the copy in the refreshed range, {:.1} not compared), \
         {:.1} needed (taken before the submit), {:.1} with the submit not known, kept taken by a write of ours: {}; \
         {:.0} stale pages taken, {:.1} of them by a second copy for the same write (windows over one another); \
         {:.0} writes of ours noted, {:.1} steps that note their own",
        match mode() {
            0 => "off",
            1 => "the rule",
            _ => "audit",
        },
        c[SPARE],
        if mode() == 1 { "left as they were" } else { "taken all the same" },
        c[LEFT_BYTES] / 1e6,
        c[SPARE_DIFFERED],
        c[SPARE_UNSEEN],
        c[NEEDED],
        c[UNKNOWN],
        if by.is_empty() { "none".to_owned() } else { by },
        c[TAKEN],
        c[TWICE],
        c[WROTE],
        c[RAN],
    )
}

/// For the fixtures: pages found spare so far (if no line took the count).
#[cfg(test)]
pub(crate) fn spare_counted() -> u64 {
    COUNTS[SPARE].load(Relaxed)
}

/// For the fixtures: of the spare, those the audit found different in the
/// refreshed range, and those it could not compare.
#[cfg(test)]
pub(crate) fn audit_counted() -> (u64, u64) {
    (COUNTS[SPARE_DIFFERED].load(Relaxed), COUNTS[SPARE_UNSEEN].load(Relaxed))
}

/// For the tests: [`judge`].
#[cfg(test)]
pub(crate) fn judged(page: usize, taken: u64, since: u64) -> Verdict {
    judge(page, taken, since)
}

/// For the tests: the stamps are kept from now on in this process (nothing
/// else changes: the rule and the audit stay off unless the switch says).
#[cfg(test)]
pub(crate) fn arm_for_tests() {
    tests::ARMED.store(true, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`arm_for_tests`].
    pub(super) static ARMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// A submission submitted now, and a take numbered after it.
    fn submitted_then_taken() -> (u64, u64) {
        arm_for_tests();
        let since = crate::watch::next_asking_for_tests();
        (since, crate::watch::next_asking_for_tests())
    }

    /// Review of 85c5f99, (a): a write of ours is told by the watch to every
    /// other address of its pages; a copy there finds the page written and
    /// must not find it spare. (Before: only `at`'s pages were stamped, and
    /// the other address's page was `Spare`.)
    #[test]
    fn a_write_of_ours_keeps_its_pages_taken_at_every_address_they_are_shown_at() {
        let (since, taken) = submitted_then_taken();
        let (here, there, apart) = (0x2001, 0x2003, 0x2005);
        drop(writing_at(Writer::Other, here * PAGE + 100, 64, &[(here * PAGE, vec![there * PAGE])]));
        assert_eq!(judge(here, taken, since), Verdict::Ours);
        assert_eq!(judge(there, taken, since), Verdict::Ours);
        // A page it is not shown at is as it was.
        assert_eq!(judge(apart, taken, since), Verdict::Spare);
        // Taken after the write: spare at both.
        let later = crate::watch::next_asking_for_tests();
        assert_eq!(judge(there, later, since), Verdict::Spare);
        // The pages of a write across a block's end, at both addresses.
        let pages = pages_written(here * PAGE + PAGE - 8, 16, &[(here * PAGE, vec![there * PAGE]), ((here + 1) * PAGE, vec![apart * PAGE])]);
        assert_eq!(pages, [here, here + 1, there, apart]);
    }

    /// Review (b): a writer that tells the watch (`crate::watch::wrote`: the
    /// arenas' directory and pages in `crate::memory`, the title's buffer
    /// copies) is stamped by that alone, so none of them can be forgotten.
    /// (Before: `wrote` did not stamp, and the page was `Spare`.)
    #[test]
    fn a_write_the_watch_is_told_of_is_stamped() {
        let (since, taken) = submitted_then_taken();
        let page = 0x3001;
        crate::watch::wrote(page * PAGE + 8, 8);
        assert_eq!(judge(page, taken, since), Verdict::Ours);
        let later = crate::watch::next_asking_for_tests();
        assert_eq!(judge(page, later, since), Verdict::Spare);
    }

    /// Review (c): while a write of ours is under way on one thread, a
    /// refresh on another that took the page after the submit takes it
    /// again, whatever bytes its take read; once the write is in, the stamp
    /// is (it is stored before the mark goes). (Before: the stamp came only
    /// after the write, and in between the page was `Spare`.)
    #[test]
    fn a_page_being_written_by_us_on_another_thread_is_taken() {
        let (since, taken) = submitted_then_taken();
        let page = 0x4001;
        let (marked, written) = (std::sync::Barrier::new(2), std::sync::Barrier::new(2));
        let during = std::thread::scope(|s| {
            s.spawn(|| {
                let writing = writing_at(Writer::Other, page * PAGE, 8, &[]);
                marked.wait();
                // (The bytes go in here, and another take is numbered.)
                written.wait();
                drop(writing);
            });
            marked.wait();
            let during = judge(page, taken, since);
            let taken_during = crate::watch::next_asking_for_tests();
            written.wait();
            (during, taken_during)
        });
        assert_eq!(during.0, Verdict::Ours, "taken after the submit, while we write");
        // Its take was numbered while the write was under way: kept taken.
        assert_eq!(judge(page, during.1, since), Verdict::Ours);
        assert_eq!(judge(page, taken, since), Verdict::Ours);
        let later = crate::watch::next_asking_for_tests();
        assert_eq!(judge(page, later, since), Verdict::Spare);
        // Nothing written after all: unmarked, no stamp.
        let quiet = 0x4003;
        let mut writing = writing_at(Writer::Other, quiet * PAGE, 8, &[]);
        assert_eq!(judge(quiet, later, since), Verdict::Ours);
        writing.nothing();
        drop(writing);
        assert_eq!(judge(quiet, later, since), Verdict::Spare);
    }

    /// Review (e): what a write of ours costs with the stamps kept (the
    /// switch at `1` or `2`, or named by `VICTORY_AB` in its off phases),
    /// per write of one page and of four; `told` the same per write the
    /// watch is told of. Without views shown twice (the look-up of other
    /// addresses is then one lock and a load).
    #[test]
    #[ignore = "a measurement"]
    fn ours_cost() {
        arm_for_tests();
        const N: usize = 200_000;
        let time = |pages: usize| {
            let started = std::time::Instant::now();
            for i in 0..N {
                drop(writing(Writer::Label, (0x10_000 + i % 4096) * PAGE, pages * PAGE));
            }
            started.elapsed().as_nanos() as f64 / N as f64
        };
        let (one, four) = (time(1), time(4));
        let started = std::time::Instant::now();
        for i in 0..N {
            told((0x10_000 + i % 4096) * PAGE, 8);
        }
        let told = started.elapsed().as_nanos() as f64 / N as f64;
        eprintln!("TAKE_ONCE stamps: a write of one page {one:.0} ns, of four {four:.0} ns; told {told:.0} ns (per write, {N} writes)");
    }

    #[test]
    fn a_page_is_spare_only_when_taken_after_the_submit_and_after_our_last_write() {
        // Not from the line: as before.
        assert_eq!(verdict(50, 0, 0), Verdict::Unknown);
        // Taken before the title submitted (or at the asking it read):
        // what the title wrote in between is this submission's.
        assert_eq!(verdict(50, 60, 0), Verdict::Needed);
        assert_eq!(verdict(60, 60, 0), Verdict::Needed);
        // Taken after the submit: what is written since is a later one's.
        assert_eq!(verdict(61, 60, 0), Verdict::Spare);
        // Unless we wrote: at a number the take may have been numbered by.
        assert_eq!(verdict(61, 60, 61), Verdict::Ours);
        assert_eq!(verdict(61, 60, 70), Verdict::Ours);
        assert_eq!(verdict(71, 60, 70), Verdict::Spare);
        // A later submission, submitted after the take, takes it.
        assert_eq!(verdict(61, 80, 0), Verdict::Needed);
    }

    #[test]
    fn what_is_said_for_a_submission_is_not_the_next_ones() {
        // (By what the guard holds: other tests prepare meanwhile.)
        submitted(7);
        assert_eq!(preparing().since, 7);
        // Nothing said: not known.
        assert_eq!(preparing().since, 0);
        // Said, and nothing prepared: gone with it.
        submitted(9);
        gone();
        assert_eq!(preparing().since, 0);
    }
}
