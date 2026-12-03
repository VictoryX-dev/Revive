//! A submission's vertex and index bytes as the title had them when it
//! submitted (`VICTORY_SUBMIT_TAKE`; off by default).
//!
//! Why: with the line of submissions (`crate::queue::behind`) the title's
//! submit call only puts its recordings in the line, and title memory is read
//! for them when our thread prepares them, some ten submissions and up to a
//! frame later at the boats (8.8 ms a frame waiting for flights, 19-20 ms of
//! preparing; checkpoint 3). What the title writes in between reaches the
//! earlier submission (`crate::host::late`'s own words: "memory the title
//! rewrites between two of its submissions ... may be seen by the first's
//! shaders"). If the title refills a ring of dynamic vertices or indices it
//! holds free by then, a draw reads the next frame's vertices: stretched
//! triangles, more of them the further the line is behind.
//!
//! What is done, for the vertex and index views of thin recordings
//! (`crate::list::thin`, which note each view at the title's call):
//!
//! 1. At the submit, on the title's thread ([`submitted`]): the views'
//!    ranges, merged, are looked at (`crate::watch::submit_look`: the
//!    kernel's written pages without a reset, or the guards' state of view
//!    memory, and the journal's notes, with the pages held from askings);
//!    pages written and not asked about yet, or noted since the last
//!    preparation began, are copied into the submission's snapshot. Before
//!    the looks a fresh asking number is drawn: the submission's key, and
//!    its `since` in the line (`crate::take_once::since_now`). Any asking
//!    that finds a later write numbers it above the key.
//! 2. At its preparation ([`begin`], from `crate::take_once::preparing`):
//!    the snapshot whose key is the submission's `since` is in force. A
//!    `since` raised by a wait the queue went past (bytes written before the
//!    wait went are the submission's, as on the console) finds none: as
//!    before.
//! 3. In `Shadow::copy_stale`, of a window with one side (what draws take
//!    vertices and indices from), a stale page of the submission's views
//!    ([`Snap::verdict`]):
//!    - a page one of our writes changed since the submit (a landing, a copy
//!      done at preparing: `crate::take_once` stamps) is taken from title
//!      memory, as before: it is an earlier submission's result, which this
//!      one must see;
//!    - a captured page is taken, and the snapshot's bytes put over it
//!      ([`Snap::bytes_of`]); it is stamped as taken at the key, so the next
//!      submission takes it again;
//!    - a page not written at the submit, which the window already held
//!      then (taken after its last note) and which the title wrote only
//!      after the submit, is left: the window holds the submission's bytes;
//!    - anything else is taken as before (counted as missed).
//!
//! `VICTORY_SUBMIT_TAKE=2` is the audit: steps 1 and 2 and the verdicts, and
//! every page taken as before. The line says how many geometry pages were
//! written between a submission's submit and its preparing, and for the
//! captured ones whether their bytes in the views' range differ: the number
//! that says whether the title does this at all.

use crate::watch::PAGE;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, RwLock};

/// 0: off; 1: the correction; 2: the audit. Only the audit (2) is reviewed
/// for use: the correction (1) is not reviewed as safe
/// and must not be used; the first read of it says so.
pub(crate) fn mode() -> u8 {
    #[cfg(test)]
    {
        let forced = tests::MODE.load(Relaxed);
        if forced != 0 {
            return forced - 1;
        }
    }
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("VICTORY_SUBMIT_TAKE").as_deref() {
        Ok("1") => {
            tracing::warn!(
                "VICTORY_SUBMIT_TAKE=1 (the rule: a submission's geometry served from its snapshot) is NOT reviewed as safe and must not                  be used; only VICTORY_SUBMIT_TAKE=2 (the audit) is"
            );
            1
        }
        Ok("2") => 2,
        _ => 0,
    })
}

pub(crate) fn on() -> bool {
    mode() != 0
}

/// The most bytes one submission's snapshot holds; pages past it are
/// counted, and taken as before.
const MOST_ONE: usize = 8 << 20;
/// The most bytes all snapshots not yet prepared hold together.
const MOST_ALL: usize = 256 << 20;
/// Snapshots not prepared within this many milliseconds are let go (their
/// submission was joined with a later one, or it never comes).
const OLDEST_MS: u64 = 2000;
/// A recording keeps at most this many views; past it the submission has
/// no snapshot.
pub(crate) const MOST_VIEWS: usize = 1 << 16;

/// What was seen of one 64 KiB page of title memory at the submit.
pub(crate) struct Page {
    /// The journal's last note of it then (0: none).
    note: u64,
    /// Written and not asked about then (or not known: the range was being
    /// asked about).
    dirty: bool,
    /// Its bytes then, if captured: the whole page.
    bytes: Option<Box<[u8]>>,
    /// The part of the page the views read: `[lo, hi)` offsets.
    lo: u32,
    hi: u32,
}

/// One submission's snapshot.
pub(crate) struct Snap {
    /// The asking number drawn after the looks: the submission's `since`.
    key: u64,
    pages: HashMap<usize, Page>,
    bytes: usize,
    made_ms: u64,
}

/// Snapshots by key, until their preparing.
static WAITING: Mutex<Option<HashMap<u64, Arc<Snap>>>> = Mutex::new(None);
static WAITING_BYTES: AtomicU64 = AtomicU64::new(0);

/// The snapshot of the submission being prepared (under the submission
/// lock: one at a time), and whether there is one.
static CURRENT: RwLock<Option<Arc<Snap>>> = RwLock::new(None);
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// The `since` of the last preparation begun: notes above it may not be in
/// a window yet, so such pages are captured.
static LAST_BEGUN: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// The key of the submission the title is submitting on this thread
    /// ([`submitted`] until its [`Submitting`] is dropped).
    static KEY: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn now_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

/// The key of the submission being submitted on this thread, if any: what
/// the line takes as its `since` (`crate::take_once::since_now`).
pub(crate) fn key_here() -> Option<u64> {
    let key = KEY.get();
    (key != 0).then_some(key)
}

/// Until dropped, the line's entries put on this thread are the submission
/// [`submitted`] looked at.
pub(crate) struct Submitting(());

impl Drop for Submitting {
    fn drop(&mut self) {
        KEY.set(0);
    }
}

/// Merged `(start, end)` ranges of `views` (`(address, len)`).
fn merged(mut views: Vec<(u64, u64)>) -> Vec<(usize, usize)> {
    views.retain(|v| v.0 != 0 && v.1 != 0);
    views.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (at, len) in views {
        let (s, e) = (at as usize, at.saturating_add(len) as usize);
        match out.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => out.push((s, e)),
        }
    }
    out
}

/// The title submits lists whose recordings read the vertex and index views
/// `views` (`(address, len)`; `None`: too many to note): their pages are
/// looked at and the written ones captured. Hold the result until the
/// submission is in the line.
pub(crate) fn submitted(views: Option<Vec<(u64, u64)>>) -> Option<Submitting> {
    if !on() {
        return None;
    }
    let began = std::time::Instant::now();
    let Some(views) = views else {
        COUNTS[TOO_MANY].fetch_add(1, Relaxed);
        return None;
    };
    let ranges = merged(views);
    if ranges.is_empty() {
        return None;
    }
    SUBMISSIONS.fetch_add(1, Relaxed);
    let snap = look(&ranges);
    COUNTS[LOOK_NS].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
    let key = snap.key;
    KEY.set(key);
    let bytes = snap.bytes;
    let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
    let all = waiting.get_or_insert_with(HashMap::new);
    let now = now_ms();
    let mut gone = 0u64;
    all.retain(|_, s| {
        let keep = now.saturating_sub(s.made_ms) <= OLDEST_MS;
        if !keep {
            gone += s.bytes as u64;
            COUNTS[NEVER_PREPARED].fetch_add(1, Relaxed);
        }
        keep
    });
    WAITING_BYTES.fetch_sub(gone, Relaxed);
    WAITING_BYTES.fetch_add(bytes as u64, Relaxed);
    all.insert(key, Arc::new(snap));
    Some(Submitting(()))
}

/// The looks and the captures of [`submitted`]. The key is drawn first: a
/// write of ours after it is stamped at least the key
/// (`crate::take_once::ours_since`), and an asking that finds a page written
/// before the looks either is still asking (the look of its range then
/// finds it held, and the whole range is taken as before) or has noted it,
/// which the look reads.
fn look(ranges: &[(usize, usize)]) -> Snap {
    let key = crate::watch::fresh_asking();
    let mut pages: HashMap<usize, Page> = HashMap::new();
    let mut bytes = 0usize;
    let low = LAST_BEGUN.load(Relaxed);
    let room = MOST_ALL.saturating_sub(WAITING_BYTES.load(Relaxed) as usize).min(MOST_ONE);
    for &(start, end) in ranges {
        COUNTS[RANGES].fetch_add(1, Relaxed);
        let (first, last) = (start / PAGE, end.div_ceil(PAGE));
        let seen = crate::watch::submit_look(start, end);
        if seen.is_none() {
            COUNTS[UNCERTAIN].fetch_add(1, Relaxed);
        }
        let (dirty, notes) = seen.unwrap_or_else(|| ((first..last).collect(), Vec::new()));
        let (mut d, mut n) = (dirty.iter().peekable(), notes.iter().peekable());
        for page in first..last {
            let is_dirty = d.next_if(|&&p| p == page).is_some();
            let note = n.next_if(|&&(p, _)| p == page).map_or(0, |&(_, w)| w);
            let lo = start.max(page * PAGE) - page * PAGE;
            let hi = end.min((page + 1) * PAGE) - page * PAGE;
            let entry = pages.entry(page).or_insert(Page { note, dirty: is_dirty, bytes: None, lo: lo as u32, hi: hi as u32 });
            entry.lo = entry.lo.min(lo as u32);
            entry.hi = entry.hi.max(hi as u32);
            COUNTS[PAGES].fetch_add(1, Relaxed);
            if entry.bytes.is_some() || !(is_dirty || note > low) {
                continue;
            }
            if is_dirty {
                COUNTS[DIRTY].fetch_add(1, Relaxed);
            }
            if bytes + PAGE > room {
                COUNTS[OVER].fetch_add(1, Relaxed);
                // Not captured: its verdict is "take as before".
                entry.dirty = true;
                continue;
            }
            let mut copy = vec![0u8; PAGE].into_boxed_slice();
            // (Pages that are not there read as zeros, as in a refresh.)
            crate::host::copy_mapped(copy.as_mut_ptr(), (page * PAGE) as *const u8, PAGE, false);
            entry.bytes = Some(copy);
            bytes += PAGE;
            COUNTS[CAPTURED].fetch_add(1, Relaxed);
        }
    }
    Snap { key, pages, bytes, made_ms: now_ms() }
}

/// A preparation begins with the line's `since` for it (0: not known): its
/// snapshot, if it has one, is in force until [`end`].
pub(crate) fn begin(since: u64) {
    if !on() {
        return;
    }
    if since != 0 {
        LAST_BEGUN.fetch_max(since, Relaxed);
    }
    let snap = (since != 0)
        .then(|| WAITING.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|all| all.remove(&since)))
        .flatten();
    if let Some(snap) = &snap {
        WAITING_BYTES.fetch_sub(snap.bytes as u64, Relaxed);
        COUNTS[PREPARED].fetch_add(1, Relaxed);
    } else if since != 0 {
        COUNTS[PREPARED_WITHOUT].fetch_add(1, Relaxed);
    }
    ACTIVE.store(snap.is_some(), Relaxed);
    *CURRENT.write().unwrap_or_else(|e| e.into_inner()) = snap;
}

/// The preparation is over.
pub(crate) fn end() {
    if !on() {
        return;
    }
    ACTIVE.store(false, Relaxed);
    *CURRENT.write().unwrap_or_else(|e| e.into_inner()) = None;
}

/// The snapshot in force, for a refresh of a window with one side.
pub(crate) fn current() -> Option<Arc<Snap>> {
    if !ACTIVE.load(Relaxed) {
        return None;
    }
    CURRENT.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// What [`Snap::verdict`] says of a stale page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Taken from the snapshot, stamped as taken at the key.
    Serve,
    /// Left as it is: the window holds the submission's bytes.
    Leave,
    /// Taken from title memory, as before.
    Take,
}

impl Snap {
    /// The submission's `since` (the stamp of a page served).
    pub(crate) fn key(&self) -> u64 {
        self.key
    }

    /// Of stale page `page` of a window with one side: `write` the asking
    /// that last noted it written, `taken` the one after which the window
    /// took it (0: never). `None`: not one of the submission's pages.
    /// Counted; in the audit the caller takes it as before whatever this
    /// says.
    pub(crate) fn verdict(&self, page: usize, write: u64, taken: u64) -> Option<Verdict> {
        let p = self.pages.get(&page)?;
        let after = write > self.key;
        if after {
            COUNTS[WRITTEN_AFTER].fetch_add(1, Relaxed);
        }
        if crate::take_once::ours_since(page, self.key) {
            COUNTS[TAKE_OURS].fetch_add(1, Relaxed);
            return Some(Verdict::Take);
        }
        if let Some(bytes) = &p.bytes {
            COUNTS[SERVE].fetch_add(1, Relaxed);
            // Whether the views' bytes in title memory changed since the
            // submit: what the submission reads differently from before.
            let (lo, hi) = (p.lo as usize, p.hi as usize);
            let mut now = vec![0u8; hi - lo];
            if crate::host::read_into((page * PAGE + lo) as *const u8, &mut now) && now[..] != bytes[lo..hi] {
                COUNTS[SERVE_DIFFERED].fetch_add(1, Relaxed);
                COUNTS[SERVE_DIFFERED_BYTES].fetch_add((hi - lo) as u64, Relaxed);
            }
            return Some(Verdict::Serve);
        }
        if !p.dirty && after && taken != 0 && taken <= self.key && taken >= p.note {
            COUNTS[LEAVE].fetch_add(1, Relaxed);
            return Some(Verdict::Leave);
        }
        COUNTS[if after { TAKE_MISSED } else { TAKE_BEFORE }].fetch_add(1, Relaxed);
        Some(Verdict::Take)
    }

    /// A page of the submission's views that is not stale in the window, but
    /// that the window took after the submit and the title wrote after it
    /// too: the window may hold bytes later than the submit (an earlier
    /// submission's refresh took them). Counted, not corrected.
    pub(crate) fn fresh_but_later(&self, page: usize, write: u64, taken: u64) {
        if self.pages.contains_key(&page) && write > self.key && taken > self.key {
            COUNTS[ADVANCED].fetch_add(1, Relaxed);
        }
    }
}

impl Snap {
    /// The bytes of `page` at the submit, if captured (the whole page).
    pub(crate) fn bytes_of(&self, page: usize) -> Option<&[u8]> {
        self.pages.get(&page)?.bytes.as_deref()
    }
}

/// `n` bytes of a snapshot were put over a window's take.
pub(crate) fn put(n: usize) {
    COUNTS[READ_BYTES].fetch_add(n as u64, Relaxed);
}

/// Counts since the last line.
static COUNTS: [AtomicU64; 21] = [const { AtomicU64::new(0) }; 21];
const LOOK_NS: usize = 0;
const RANGES: usize = 1;
const PAGES: usize = 2;
const DIRTY: usize = 3;
const CAPTURED: usize = 4;
const OVER: usize = 5;
const UNCERTAIN: usize = 6;
const TOO_MANY: usize = 7;
const PREPARED: usize = 8;
const PREPARED_WITHOUT: usize = 9;
const NEVER_PREPARED: usize = 10;
const WRITTEN_AFTER: usize = 11;
const SERVE: usize = 12;
const SERVE_DIFFERED: usize = 13;
const SERVE_DIFFERED_BYTES: usize = 14;
const LEAVE: usize = 15;
const TAKE_OURS: usize = 16;
const TAKE_MISSED: usize = 17;
const TAKE_BEFORE: usize = 18;
const ADVANCED: usize = 19;
const READ_BYTES: usize = 20;
/// Submissions looked at.
static SUBMISSIONS: AtomicU64 = AtomicU64::new(0);

/// The line, every frame-rate line, with the switch on.
pub(crate) fn line(frames: f64) {
    if !on() {
        return;
    }
    let frames = frames.max(1.0);
    let c = COUNTS.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames);
    let s = SUBMISSIONS.swap(0, Relaxed) as f64 / frames;
    tracing::info!(
        "SUBMIT_TAKE geometry at the submit (VICTORY_SUBMIT_TAKE={}; only 2, the audit, is reviewed: 1 is not reviewed as safe and must not be used), a frame: {:.1} submissions looked at, {:.1} ranges, {:.0} pages \
         ({:.1} written and not asked about, {:.1} captured, {:.1} over the bound, {:.2} ranges being asked about, {:.2} recordings with too \
         many views), {:.2} ms on the title's threads; prepared {:.1} with a snapshot, {:.1} without (a wait raised it, or joined), {:.2} \
         never prepared; GEOMETRY PAGES WRITTEN AFTER THEIR SUBMIT, stale at preparing: {:.2}; of the stale pages of windows: served from \
         the snapshot {:.2} ({:.2} of them with the views' bytes changed since the submit, {:.3} MB), left {:.2}, taken for a write of ours \
         {:.2}, taken although written after the submit (missed) {:.2}, taken, written before {:.2}; not stale but taken after the submit \
         and written after it {:.2}; {:.3} MB put from snapshots",
        mode(),
        s,
        c[RANGES],
        c[PAGES],
        c[DIRTY],
        c[CAPTURED],
        c[OVER],
        c[UNCERTAIN],
        c[TOO_MANY],
        c[LOOK_NS] / 1e6,
        c[PREPARED],
        c[PREPARED_WITHOUT],
        c[NEVER_PREPARED],
        c[WRITTEN_AFTER],
        c[SERVE],
        c[SERVE_DIFFERED],
        c[SERVE_DIFFERED_BYTES] / 1e6,
        c[LEAVE],
        c[TAKE_OURS],
        c[TAKE_MISSED],
        c[TAKE_BEFORE],
        c[ADVANCED],
        c[READ_BYTES] / 1e6,
    );
}

/// For the fixtures: the counts so far (not taken by a line).
#[cfg(test)]
pub(crate) fn peek_counts() -> [u64; 21] {
    COUNTS.each_ref().map(|c| c.load(Relaxed))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Forced mode + 1 (0: the variable says).
    pub(crate) static MODE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

    fn snap(key: u64, pages: Vec<(usize, Page)>) -> Snap {
        Snap { key, pages: pages.into_iter().collect(), bytes: 0, made_ms: 0 }
    }

    fn page(note: u64, dirty: bool, captured: bool) -> Page {
        Page { note, dirty, bytes: captured.then(|| vec![0u8; PAGE].into_boxed_slice()), lo: 0, hi: 0 }
    }

    #[test]
    fn views_merge_into_ranges() {
        let r = merged(vec![(0x2000, 0x100), (0x1000, 0x1000), (0x2080, 0x200), (0, 5), (0x9000, 0)]);
        assert_eq!(r, vec![(0x1000, 0x2280)]);
    }

    #[test]
    fn the_rule_serves_leaves_and_takes() {
        // Pages far apart from anything our writes stamp in the tests.
        let base = 0x7ff0_0000_0000usize / PAGE;
        let s = snap(
            100,
            vec![
                (base, page(90, true, true)),
                (base + 1, page(80, false, false)),
                (base + 2, page(80, true, false)),
                (base + 3, page(95, false, false)),
            ],
        );
        // Not one of its pages.
        assert_eq!(s.verdict(base + 9, 120, 50), None);
        // Captured: served whatever the stamps.
        assert_eq!(s.verdict(base, 120, 50), Some(Verdict::Serve));
        // Clean at the submit, held by the window then (taken 85 >= note 80),
        // written after: left.
        assert_eq!(s.verdict(base + 1, 120, 85), Some(Verdict::Leave));
        // The window took it after the submit: not known to hold the
        // submit's bytes.
        assert_eq!(s.verdict(base + 1, 120, 110), Some(Verdict::Take));
        // Written at the submit but not captured (over the bound): as before.
        assert_eq!(s.verdict(base + 2, 120, 85), Some(Verdict::Take));
        // The window was stale at the submit (taken 85 < note 95): as before.
        assert_eq!(s.verdict(base + 3, 120, 85), Some(Verdict::Take));
        // Written only before the submit: as before.
        assert_eq!(s.verdict(base + 1, 90, 85), Some(Verdict::Take));
        // Never taken: as before.
        assert_eq!(s.verdict(base + 1, 120, 0), Some(Verdict::Take));
    }
}
