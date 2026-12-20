//! Which title memory the title wrote since a host copy took it (decision
//! 0007, "Copies of title memory"). The runtime reserves title GPU memory
//! with write watching (`vx-hle` xmem), so the kernel keeps a dirty bit
//! per 4 KiB page; asking for a range's written pages also clears them. Host
//! copies of the same memory can overlap (nested buffers, textures in
//! buffers), so what one asks is kept here for the others: a journal of
//! each page's last write, numbered by the asking.
//!
//! Physical-page views (xmem's sections) cannot be write-watched. There a
//! copy leaves each 64 KiB block it took read-only, and our vectored handler
//! takes the first write to it: it notes the block as written and gives the
//! write access back. The runtime tells us when it maps or unmaps views
//! ([`title_memory_remapped`]), which resets their protection. Blocks found
//! wholly uncommitted are skipped while they remain so; one query can
//! confirm a whole region, including ordinary reservations between views.
//!
//! A system call writing into a guarded block fails (none is known to).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, RwLock};

use crate::pagetable::{PageBits, PageU64};

/// The unit tracked and copied: 64 KiB, the console's page (the kernel's
/// 4 KiB pages fold into it). Finer units made the checks of the world's
/// big buffers cost more than the copies they saved.
pub(crate) const PAGE: usize = 64 << 10;
/// The kernel's page, the unit of its answers.
const KERNEL_PAGE: usize = 4096;

struct Journal {
    /// Numbers the askings; 0 is "never".
    asked: u64,
    /// Page number → the asking that last found it written.
    written: PageU64,
    /// Room for the kernel's answer.
    found: Vec<usize>,
    /// Page ranges asked ahead for a submission's refreshes ([`ask_ahead`])
    /// and the asking that did: `writes` answers for a range inside one
    /// from the journal, without another kernel call.
    ahead: Vec<(usize, usize)>,
    ahead_asked: u64,
    /// The ahead asking stands for a whole submission ([`ask_once`]): no
    /// other ahead asking is made, and `ahead` stays, until
    /// [`ask_once_end`].
    kept: bool,
    /// An [`ask_once`] is between its ahead asking ([`ask_ahead`], which
    /// sets `ahead_asked`) and the end of its own askings of the ranges that
    /// asking left out, which note what they find under that same, older
    /// `ahead_asked`: [`writes_fresh`] answers are not fresh meanwhile
    /// ([`fresh_answer`]). A count, should two submissions ask at once.
    once_in_flight: u32,
}

static JOURNAL: RwLock<Journal> = RwLock::new(Journal {
    asked: 0,
    written: PageU64::new(),
    found: Vec::new(),
    ahead: Vec::new(),
    ahead_asked: 0,
    kept: false,
    once_in_flight: 0,
});

/// Mirrors `Journal::kept` so callers can skip redundant `ask_ahead` /
/// `ask_ahead_done` work without acquiring `GUARDS` or `JOURNAL`.
static KEPT: AtomicBool = AtomicBool::new(false);

/// Whether a submission-wide `ask_once` is currently active.
pub(crate) fn kept() -> bool {
    KEPT.load(Ordering::Acquire)
}

/// Ranges of one submission closer than this are asked about together:
/// walking the pages between them costs less than another kernel call (a
/// call that resets written pages costs 30-70 microseconds whatever the
/// range).
const AHEAD_GAP: usize = (8 << 20) / PAGE;
/// The most one asking covers (its answer needs 8 bytes per 4 KiB page).
const AHEAD_MAX: usize = (1 << 30) / PAGE;

/// Asks the kernel about many ranges `(start, end)` at once, before the
/// [`writes`] of each: ranges close together are one asking, and `writes`
/// then answers from the journal until [`ask_ahead_done`]. The world's
/// submissions refresh thousands of host copies (6,664 askings a frame,
/// 456 ms, in one run). Ranges that are not write-watched, or lie alone, are
/// left to `writes`.
pub(crate) fn ask_ahead(ranges: &[(usize, usize)]) {
    ask_ahead_marked(ranges, false);
}

/// [`ask_ahead`]; `once`: for an [`ask_once`], which marks the journal
/// (`Journal::once_in_flight`) under the lock that sets `ahead_asked`.
/// Whether it marked it.
fn ask_ahead_marked(ranges: &[(usize, usize)], once: bool) -> bool {
    if kept() {
        return false;
    }
    let _zone = vx_tracy::zone!("write watch: ask ahead");
    let mut pieces: Vec<(usize, usize)> = ranges
        .iter()
        .filter(|r| r.0 < r.1)
        .map(|&(start, end)| (start / PAGE, end.div_ceil(PAGE)))
        .collect();
    // Known views would fail the asking of every run they are in: left to
    // `writes`, which guards them.
    {
        let g = guards_read();
        let before = pieces.len();
        pieces.retain(|p| !known_view(&g, p.0));
        for _ in pieces.len()..before {
            crate::vmcalls::spared();
        }
    }
    if pieces.len() < 2 {
        return false;
    }
    pieces.sort_unstable();
    let mut j = journal_write();
    // The submission's one asking stands ([`ask_once`]): what it does not
    // hold is left to `writes`.
    if j.kept {
        return false;
    }
    let j = &mut *j;
    j.asked += 1;
    j.ahead_asked = j.asked;
    j.ahead.clear();
    if once {
        j.once_in_flight += 1;
    }
    let mut i = 0;
    while i < pieces.len() {
        let first = pieces[i].0;
        let mut last = pieces[i].1;
        let mut k = i + 1;
        while k < pieces.len()
            && pieces[k].0 <= last + AHEAD_GAP
            && last.max(pieces[k].1) - first <= AHEAD_MAX
        {
            last = last.max(pieces[k].1);
            k += 1;
        }
        ask_run(j, &pieces[i..k]);
        i = k;
    }
    #[cfg(feature = "diagnostics")]
    calls::covering(&j.ahead, ranges);
    normalize_ahead(&mut j.ahead);
    once
}

/// Sorts and merges overlapping or adjacent `[first, last)` page runs in
/// `ahead` so `ahead_covers` can answer queries in O(log K) via binary search.
/// Merging is sound because every run in `ahead` was queried under the same
/// `Journal::ahead_asked` timestamp, so the union of `ahead` is the exact set
/// of pages whose `Journal::written` entries are current for `ahead_asked`.
fn normalize_ahead(ahead: &mut Vec<(usize, usize)>) {
    if ahead.len() <= 1 {
        return;
    }
    ahead.sort_unstable();
    let mut write = 0usize;
    for read in 1..ahead.len() {
        let (start, end) = ahead[read];
        if start <= ahead[write].1 {
            ahead[write].1 = ahead[write].1.max(end);
        } else {
            write += 1;
            ahead[write] = (start, end);
        }
    }
    ahead.truncate(write + 1);
}

/// Inserts `[first, last)` into an already-normalized (sorted, disjoint,
/// non-adjacent) `ahead` vector, merging any overlapping or adjacent runs in
/// place so `ahead_covers` remains valid immediately after every insert.
fn insert_ahead_run(ahead: &mut Vec<(usize, usize)>, mut first: usize, mut last: usize) {
    if first >= last {
        return;
    }
    // First index whose end >= first (could overlap or touch on the left).
    let lo = ahead.partition_point(|&(_, b)| b < first);
    let mut hi = lo;
    while hi < ahead.len() && ahead[hi].0 <= last {
        first = first.min(ahead[hi].0);
        last = last.max(ahead[hi].1);
        hi += 1;
    }
    if lo == hi {
        ahead.insert(lo, (first, last));
    } else {
        ahead[lo] = (first, last);
        if hi > lo + 1 {
            ahead.drain(lo + 1..hi);
        }
    }
}

/// Whether the normalized (sorted, disjoint) page runs in `ahead` cover
/// `[first, last)`.
#[inline]
fn ahead_covers(ahead: &[(usize, usize)], first: usize, last: usize) -> bool {
    let i = ahead.partition_point(|&(a, _)| a <= first);
    i > 0 && first <= last && last <= ahead[i - 1].1
}

/// Asks about any non-view byte ranges in `ranges` not yet covered by `ahead`
/// (already normalized), merging each successful ask into `ahead` immediately
/// so later ranges covered by the union of earlier asks in the same batch do
/// not trigger redundant kernel calls. Returns the raw `(first, last)` page
/// pairs passed to `ask` for `calls::covering` diagnostics.
fn ask_once_uncovered(
    ahead: &mut Vec<(usize, usize)>,
    ranges: &[(usize, usize)],
    mut is_known_view: impl FnMut(usize) -> bool,
    mut ask: impl FnMut(usize, usize) -> bool,
) -> Vec<(usize, usize)> {
    let mut added = Vec::new();
    for &(start, end) in ranges {
        if start >= end {
            continue;
        }
        let (first, last) = (start / PAGE, end.div_ceil(PAGE));
        if ahead_covers(ahead, first, last) {
            continue;
        }
        if is_known_view(first) {
            continue;
        }
        if ask(first, last) {
            added.push((first, last));
            insert_ahead_run(ahead, first, last);
        }
    }
    added
}

/// Since the last frame line: the kernel askings that took a millisecond
/// or more, their microseconds, and the longest asking's. An asking walks
/// page tables, some ten microseconds for most ranges; in one run the 2,644
/// askings of a frame took 219 ms in the lines where the pass over the
/// heap's views ran long, 25-50 ms in the others. These numbers say
/// whether a few askings wait for something or all of them are slow.
#[cfg(feature = "diagnostics")]
static SLOW: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

#[cfg(feature = "diagnostics")]
fn slow(us: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    if us >= 1000 {
        SLOW[0].fetch_add(1, Relaxed);
        SLOW[1].fetch_add(us, Relaxed);
    }
    SLOW[2].fetch_max(us, Relaxed);
}

/// [`SLOW`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn slow_asks() -> [u64; 3] {
    [0, 1, 2].map(|i| SLOW[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

/// The submission's refreshes are done: `writes` asks the kernel again.
pub(crate) fn ask_ahead_done() {
    if kept() {
        return;
    }
    let mut j = journal_write();
    if !j.kept {
        j.ahead.clear();
    }
}

/// A submission asks the kernel once, before its first refresh, about
/// every range its lists refresh: asks about `ranges` as [`ask_ahead`]
/// does, and lets that asking stand until [`ask_once_end`].
///
/// A submission's refreshes are done in groups, between the title's own
/// buffer copies (each copy flushes the refreshes recorded before it), and
/// every group asked the kernel again: 2,644 askings a frame, 70 a
/// submission. The journal answers all of them from one asking made when
/// the submission starts (one run, with card buffers: 375-450 ms a frame
/// against 573-647, the picture unchanged over four minutes).
///
/// What changes: memory the title's other threads write while the
/// submission is being prepared is seen by the next submission's asking,
/// not by this one's later groups. What this submission's lists read was
/// written before they were submitted, so before the asking. Our own
/// writes into title memory while preparing are told to the journal
/// ([`wrote`]) or end the asking ([`ask_once_end`]).
///
/// The journal is let go between the ahead asking and the askings of the
/// ranges it left out, which note the pages they find under the ahead
/// asking's number `A`. A [`writes_fresh`] in between asks the kernel under
/// a later number `N > A`; were that answer fresh, a direct copy would move
/// its watermark to `N` (`crate::shadow` `watch_plan`), and a page the title
/// wrote after it, found here and noted under `A < N`, would be skipped by
/// the copy's next pages-only update: lost. So the ahead asking marks the
/// journal (`Journal::once_in_flight`) under the lock that sets `A`, and the
/// mark is cleared only under the lock that ends this asking: a
/// `writes_fresh` in between is not fresh ([`fresh_answer`]), and its
/// copy diffs whole and keeps its watermark. One taken before the mark
/// has `N < A`, so what this asking notes is past it; one taken after,
/// over a range this asking holds, answers from the journal (not fresh),
/// and over any other range asks under a number past `A`. Only that flag
/// changes: every caller's answers and kernel askings are as before.
pub(crate) fn ask_once(ranges: &[(usize, usize)]) {
    let _zone = vx_tracy::zone!("write watch: one asking");
    let marked = ask_once_begin(ranges);
    ask_once_finish(ranges, marked);
}

/// [`ask_once`]'s ahead asking: any asking standing ends, and `ranges` are
/// asked as [`ask_ahead`] does, marking the journal. Whether it marked it
/// (it asked under the lock and let it go).
fn ask_once_begin(ranges: &[(usize, usize)]) -> bool {
    ask_once_end();
    ask_ahead_marked(ranges, true)
}

/// [`ask_once`] after [`ask_once_begin`]: the ranges its asking left out
/// are asked, the asking made to stand, and the journal's mark (`marked`)
/// taken off.
fn ask_once_finish(ranges: &[(usize, usize)], marked: bool) {
    let mut j = journal_write();
    let j = &mut *j;
    if j.ahead.is_empty() {
        // `ask_ahead` asked nothing (fewer than two ranges).
        j.asked += 1;
        j.ahead_asked = j.asked;
    }
    // `ask_ahead` leaves a range that lies alone to `writes`, which asks
    // once per flush: with one asking for the submission that was every
    // such range asked again at each of its 70 flushes (one run: 2,300
    // askings a frame with the switch on, as without it). They are asked
    // here, once; what is not write-watched stays with `writes`.
    let mut ahead = std::mem::take(&mut j.ahead);
    let added = ask_once_uncovered(
        &mut ahead,
        ranges,
        |first| {
            if known_view(&guards_read(), first) {
                crate::vmcalls::spared();
                true
            } else {
                false
            }
        },
        |first, last| ask_kernel(j, first, last),
    );
    j.ahead = ahead;
    #[cfg(feature = "diagnostics")]
    if !added.is_empty() {
        calls::covering(&added, ranges);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = added;
    j.kept = !j.ahead.is_empty();
    if marked {
        j.once_in_flight -= 1;
    }
    KEPT.store(j.kept, Ordering::Release);
}

/// Whether a [`writes_fresh`] answer that asked the kernel now may be told
/// fresh: not while an [`ask_once`] is in flight (`Journal::once_in_flight`),
/// whose later askings note pages under an older number than this answer's.
fn fresh_answer(once_in_flight: u32) -> bool {
    once_in_flight == 0
}

/// The submission's one asking stands no longer: its refreshes are done,
/// or title memory was written in a way the journal was not told.
pub(crate) fn ask_once_end() {
    if !kept() {
        return;
    }
    let mut j = journal_write();
    if j.kept {
        j.kept = false;
        KEPT.store(false, Ordering::Release);
        j.ahead.clear();
    }
}

/// We wrote title memory `[at, at + len)` while a submission's one asking
/// stands (the title's buffer copies, done at submission): its pages count
/// as written after that asking, so the refreshes that follow copy them.
pub(crate) fn wrote(at: usize, len: usize) {
    if !kept() || len == 0 {
        return;
    }
    let mut j = journal_write();
    if !j.kept {
        return;
    }
    j.asked += 1;
    let now = j.asked;
    j.ahead_asked = now;
    for page in at / PAGE..at.saturating_add(len).div_ceil(PAGE) {
        j.written.insert(page, now);
    }
}

/// One kernel asking for `pieces` (page ranges in order); by halves if it
/// fails, as a run across two reservations or into memory that is not
/// write-watched does. A piece alone is left to [`writes`].
fn ask_run(j: &mut Journal, pieces: &[(usize, usize)]) {
    if pieces.len() < 2 {
        return;
    }
    let first = pieces[0].0;
    let last = pieces.iter().map(|p| p.1).max().unwrap_or(first);
    if ask_kernel(j, first, last) {
        j.ahead.push((first, last));
        return;
    }
    let (a, b) = pieces.split_at(pieces.len() / 2);
    ask_run(j, a);
    ask_run(j, b);
}

/// Asks the kernel for the written pages of pages `[first, last)` and notes
/// them in the journal under the ahead asking; false (and nothing changed)
/// if the range is not write-watched memory of one reservation.
fn ask_kernel(j: &mut Journal, first: usize, last: usize) -> bool {
    let _zone = vx_tracy::zone!("write watch: GetWriteWatch over the asked run");
    use windows_sys::Win32::System::Memory::GetWriteWatch;
    const WRITE_WATCH_FLAG_RESET: u32 = 1;
    let mut count = (last - first) * PAGE / KERNEL_PAGE;
    j.found.resize(count.max(j.found.len()), 0);
    let mut granularity = 0;
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    // SAFETY: the answer buffer holds `count` entries.
    let failed = crate::vmcalls::timed(
        || unsafe {
            GetWriteWatch(
                WRITE_WATCH_FLAG_RESET,
                (first * PAGE) as *const _,
                (last - first) * PAGE,
                j.found.as_mut_ptr().cast(),
                &mut count,
                &mut granularity,
            )
        },
        |r| if *r == 0 { crate::vmcalls::Vm::Watch } else { crate::vmcalls::Vm::WatchFailed },
    ) != 0;
    #[cfg(feature = "diagnostics")]
    calls::note(0, first, last, failed);
    if failed {
        return false;
    }
    #[cfg(feature = "diagnostics")]
    {
        use crate::copystat::{C, add};
        add(C::Watches, 1);
        add(C::WatchUs, started.elapsed().as_micros() as u64);
        slow(started.elapsed().as_micros() as u64);
    }
    let now = j.ahead_asked;
    let Journal { found, written, .. } = j;
    let mut last_page = usize::MAX;
    for &at in &found[..count] {
        let page = at / PAGE;
        if page != last_page {
            last_page = page;
            written.insert(page, now);
        }
    }
    true
}

/// What [`writes`] would say of `[start, end)` from the journal alone, if
/// the range lies in one asked ahead ([`ask_ahead`], [`ask_once`]): the
/// pages written since tracking began and the asking that last found each
/// written, with the number of the asking that stands (as [`writes`] gives
/// it). `None` if the kernel would have to be asked. The layer asks
/// [`asked_any`]; the tests compare the two.
#[cfg(test)]
pub(crate) fn asked(start: usize, end: usize) -> Option<(u64, Vec<(usize, u64)>)> {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let j = journal_read();
    ahead_covers(&j.ahead, first, last).then(|| (j.ahead_asked, j.written.collect_range(first, last)))
}

/// The pages of `[start, end)` (whole pages) as last written, for pages
/// written since tracking began: `(page number, asking)` in page order, and
/// this asking's number, which is higher than any in the list but those the
/// kernel just reported. `None` if the memory is neither write-watched nor
/// view memory, which is guarded.
pub(crate) fn writes(start: usize, end: usize) -> Option<(u64, Vec<(usize, u64)>)> {
    writes_fresh_marked(start, end, None).map(|(now, written, _)| (now, written))
}

/// Fast read-only probe for `VICTORYX_COLD_SKIP`: if `[start, end)` is already
/// covered by the submission's `ask_ahead` snapshot, appends only its per-2 MiB
/// chunk write marks (skipping `PageU64::collect_range` completely) and returns
/// `true`.
pub(crate) fn ahead_chunk_marks(start: usize, end: usize, marks: &mut Vec<(usize, u64)>) -> bool {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let j = journal_read();
    if ahead_covers(&j.ahead, first, last) {
        j.written.collect_chunk_marks(first, last, marks);
        true
    } else {
        false
    }
}

/// [`writes`], and whether the answer is of an asking made now (`true`)
/// rather than of the asking made ahead for the submission being prepared
/// ([`ask_once`]), which does not see what was written after it. An asking
/// made now while an [`ask_once`] is in flight is not fresh either
/// ([`fresh_answer`]).
pub(crate) fn writes_fresh(start: usize, end: usize) -> Option<(u64, Vec<(usize, u64)>, bool)> {
    writes_fresh_marked(start, end, None)
}

/// Whether `pred(page, asking)` holds for any page of `[start, end)` that the
/// journal has as written, answered from the journal alone as [`asked`]
/// would: `None` if the range is not in one asked ahead. Unlike [`asked`] it
/// builds no list and stops at the first page that matches: the refresh's
/// staleness check (`Shadow::stale_why`) only wants to know whether one
/// exists, and runs per range shaders may write, on recording threads.
///
/// Ported from `skuza-oss/vodka` `ec760fe` (GPL-3.0-or-later).
pub(crate) fn asked_any(start: usize, end: usize, pred: impl FnMut(usize, u64) -> bool) -> Option<bool> {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let j = journal_read();
    ahead_covers(&j.ahead, first, last).then(|| j.written.any_in_range(first, last, pred))
}

/// [`writes`] into `out` (emptied first) in place of a new list, its
/// asking's number returned; when `marks` is `Some`, the per-2 MiB chunk
/// write marks are appended to it under the same journal lock
/// (`VICTORYX_COLD_SKIP`, `crate::shadow::cold_skip`). A refresh asks this per range it copies, on
/// recording threads, so a caller that keeps `out` between calls allocates
/// nothing once it has grown.
///
/// Ported from `skuza-oss/vodka` `ec760fe` (GPL-3.0-or-later).
pub(crate) fn writes_marked_into(
    start: usize,
    end: usize,
    marks: Option<&mut Vec<(usize, u64)>>,
    out: &mut Vec<(usize, u64)>,
) -> Option<u64> {
    writes_fresh_marked_into(start, end, marks, out).map(|(now, _)| now)
}

fn writes_fresh_marked(
    start: usize,
    end: usize,
    marks: Option<&mut Vec<(usize, u64)>>,
) -> Option<(u64, Vec<(usize, u64)>, bool)> {
    let mut written = Vec::new();
    writes_fresh_marked_into(start, end, marks, &mut written).map(|(now, fresh)| (now, written, fresh))
}

fn writes_fresh_marked_into(
    start: usize,
    end: usize,
    mut marks: Option<&mut Vec<(usize, u64)>>,
    out: &mut Vec<(usize, u64)>,
) -> Option<(u64, bool)> {
    let _zone = vx_tracy::zone_fine!("write watch: writes in a range");
    use windows_sys::Win32::System::Memory::GetWriteWatch;
    const WRITE_WATCH_FLAG_RESET: u32 = 1;
    out.clear();
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    // Fast read-only path: when asked ahead for the submission, parallel
    // refresh threads share the journal without serializing on a mutex.
    {
        let j = journal_read();
        if ahead_covers(&j.ahead, first, last) {
            if let Some(m) = marks.as_deref_mut() {
                j.written.collect_chunk_marks(first, last, m);
            }
            j.written.collect_range_into(first, last, out);
            return Some((j.ahead_asked, false));
        }
    }
    let mut j = journal_write();
    let j = &mut *j;
    // Re-check after acquiring the write lock.
    if ahead_covers(&j.ahead, first, last) {
        if let Some(m) = marks.as_deref_mut() {
            j.written.collect_chunk_marks(first, last, m);
        }
        j.written.collect_range_into(first, last, out);
        return Some((j.ahead_asked, false));
    }
    let mut count = (last - first) * PAGE / KERNEL_PAGE;
    j.found.resize(count.max(j.found.len()), 0);
    let mut granularity = 0;
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    // A known view: the asking would fail.
    let view = known_view(&guards_read(), first);
    if view {
        crate::vmcalls::spared();
    }
    // SAFETY: the answer buffer holds `count` entries.
    let failed = view || crate::vmcalls::timed(
        || unsafe {
            GetWriteWatch(
                WRITE_WATCH_FLAG_RESET,
                (first * PAGE) as *const _,
                (last - first) * PAGE,
                j.found.as_mut_ptr().cast(),
                &mut count,
                &mut granularity,
            )
        },
        |r| if *r == 0 { crate::vmcalls::Vm::Watch } else { crate::vmcalls::Vm::WatchFailed },
    ) != 0;
    #[cfg(feature = "diagnostics")]
    if !view {
        calls::note(1, first, last, failed);
        calls::covered(first, last, start, end);
    }
    let guarded = if failed {
        count = 0;
        #[cfg(feature = "diagnostics")]
        let guarding = std::time::Instant::now();
        let written = guard(first * PAGE, last * PAGE);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::GuardUs, guarding.elapsed().as_micros() as u64);
        written?
    } else {
        Vec::new()
    };
    #[cfg(feature = "diagnostics")]
    {
        use crate::copystat::{C, add};
        add(C::Watches, 1);
        add(C::WatchUs, started.elapsed().as_micros() as u64);
        slow(started.elapsed().as_micros() as u64);
    }
    j.asked += 1;
    let now = j.asked;
    let fresh = fresh_answer(j.once_in_flight);
    let Journal { found, written, .. } = j;
    let mut last_page = usize::MAX;
    for &at in &found[..count] {
        let page = at / PAGE;
        if page != last_page {
            last_page = page;
            written.insert(page, now);
        }
    }
    for page in guarded {
        written.insert(page, now);
    }
    if let Some(m) = marks.as_deref_mut() {
        written.collect_chunk_marks(first, last, m);
    }
    written.collect_range_into(first, last, out);
    Some((now, fresh))
}

/// Guarded blocks of view memory.
const BLOCK: usize = PAGE;

/// Blocks per [`BLOCK_LOCKS`] stripe (`16 * 64 KiB = 1 MiB`), and stripes
/// protecting off-lock `VirtualProtect` calls.
const STRIPE_BLOCKS: usize = 16;
const BLOCK_STRIPES: usize = u64::BITS as usize;
static BLOCK_LOCKS: [Mutex<()>; BLOCK_STRIPES] = [const { Mutex::new(()) }; BLOCK_STRIPES];
/// Number of off-lock `VirtualProtect(PAGE_READWRITE)` calls in flight per stripe.
static OFF_LOCK_OPEN: [AtomicUsize; BLOCK_STRIPES] = [const { AtomicUsize::new(0) }; BLOCK_STRIPES];
/// Incremented whenever [`views_mapped`] or [`unguarded`] runs so off-lock
/// arming re-checks for newly mapped aliases.
static VIEW_EPOCH: AtomicU64 = AtomicU64::new(0);

#[inline]
fn block_stripe(block: usize) -> usize {
    (block / STRIPE_BLOCKS) & (BLOCK_STRIPES - 1)
}

/// Bounded backoff replacing unbounded `spin_loop()` so smaller-core CPUs never
/// livelock waiting on a preempted thread.
#[inline]
fn bounded_spin(spins: &mut u32) {
    let n = *spins;
    *spins = n.wrapping_add(1);
    if n < 64 {
        std::hint::spin_loop();
    } else if n < 256 {
        std::thread::yield_now();
    } else {
        std::thread::sleep(std::time::Duration::from_micros(50));
    }
}

/// Waits until all off-lock `VirtualProtect(PAGE_READWRITE)` calls in flight
/// on stripes overlapping `[from, to)` blocks have finished.
fn wait_off_lock_open_range(from: usize, to: usize) {
    if from >= to {
        return;
    }
    let s0 = from / STRIPE_BLOCKS;
    let s1 = (to - 1) / STRIPE_BLOCKS;
    if s1 - s0 + 1 >= BLOCK_STRIPES {
        for slot in &OFF_LOCK_OPEN {
            let mut spins = 0u32;
            while slot.load(Ordering::Acquire) != 0 {
                bounded_spin(&mut spins);
            }
        }
        return;
    }
    for s in s0..=s1 {
        let slot = &OFF_LOCK_OPEN[s & (BLOCK_STRIPES - 1)];
        let mut spins = 0u32;
        while slot.load(Ordering::Acquire) != 0 {
            bounded_spin(&mut spins);
        }
    }
}

#[allow(dead_code)]
enum BlockStripeGuard {
    One(std::sync::MutexGuard<'static, ()>),
    Many(Vec<std::sync::MutexGuard<'static, ()>>),
}

/// One bit per lock for the byte range `[start, end)`. Consecutive stripes
/// wrap from the highest lock back to zero.
fn block_stripe_mask(start: usize, end: usize) -> u64 {
    if start >= end {
        return 0;
    }
    let first = start / BLOCK / STRIPE_BLOCKS;
    let last = (end - 1) / BLOCK / STRIPE_BLOCKS;
    let count = last - first + 1;
    if count >= BLOCK_STRIPES {
        return u64::MAX;
    }
    ((1u64 << count) - 1).rotate_left((first % BLOCK_STRIPES) as u32)
}

/// Yields each set stripe index in ascending lock order even when a range wraps.
fn block_stripe_indices(mut mask: u64) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        if mask == 0 {
            return None;
        }
        let index = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        Some(index)
    })
}

fn lock_block_mask(mask: u64) -> BlockStripeGuard {
    let lock = |i: usize| BLOCK_LOCKS[i].lock().unwrap_or_else(|e| e.into_inner());
    if mask.is_power_of_two() {
        return BlockStripeGuard::One(lock(mask.trailing_zeros() as usize));
    }
    if mask == u64::MAX {
        return BlockStripeGuard::Many(
            BLOCK_LOCKS
                .iter()
                .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()))
                .collect(),
        );
    }
    let mut guards = Vec::with_capacity(mask.count_ones() as usize);
    for i in block_stripe_indices(mask) {
        guards.push(lock(i));
    }
    BlockStripeGuard::Many(guards)
}

fn lock_block_stripes(start: usize, end: usize) -> BlockStripeGuard {
    // Keep the common single-stripe write off the batch path.
    if start < end && start / BLOCK / STRIPE_BLOCKS == (end - 1) / BLOCK / STRIPE_BLOCKS {
        let i = block_stripe(start / BLOCK);
        return BlockStripeGuard::One(BLOCK_LOCKS[i].lock().unwrap_or_else(|e| e.into_inner()));
    }
    lock_block_mask(block_stripe_mask(start, end))
}

// An alias list belongs to a single block and usually has just one peer.
// Keep these tiny adjacency lists sorted and unique without a heap BTree
// per block. Iteration order matters when releasing overlapping guards.
#[derive(Default)]
struct Aliases(smallvec::SmallVec<[usize; 2]>);

impl Aliases {
    fn insert(&mut self, block: usize) {
        if let Err(i) = self.0.binary_search(&block) {
            self.0.insert(i, block);
        }
    }

    fn remove(&mut self, block: &usize) {
        if let Ok(i) = self.0.binary_search(block) {
            self.0.remove(i);
        }
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

struct Guards {
    /// Blocks we made read-only.
    protected: PageBits,
    /// Of those, the ones not written since a copy took them.
    clean: PageBits,
    /// Blocks already copied as zeros. While they remain wholly uncommitted,
    /// the copy can skip hundreds of MB of failing kernel reads per world frame.
    absent: PageBits,
    /// Incremented whenever [`unguarded`] invalidates guarded ranges.
    remap_epoch: u64,
    /// Other addresses of guarded blocks' bytes, made read-only with them:
    /// alias block → the guarded blocks whose bytes it shows. The title
    /// maps some physical pages twice and writes them through the other
    /// address (Bink decodes its video planes 0x600000000 below the
    /// textures the GPU samples); guarding only the texture's address saw
    /// none of those writes, and the planes changed only at the hash every
    /// eighth frame (three decode slots shown in turn, two of them stale).
    alias: BTreeMap<usize, Aliases>,
    /// Guarded block → its alias blocks (the reverse of `alias`).
    alias_of: BTreeMap<usize, Aliases>,
    /// Blocks found to be view memory by a guarding,
    /// kept until the runtime maps or unmaps them ([`title_memory_remapped`]).
    views: PageBits,
    /// When each guarded block was last made read-only, kept only with
    /// [`hot`] on: a write fault soon after makes the block hot.
    guarded_at: BTreeMap<usize, std::time::Instant>,
    /// Hot blocks → until when they rest unguarded ([`hot`]).
    hot: BTreeMap<usize, std::time::Instant>,
}

/// How long a block the title writes again soon after it was guarded is
/// left open (`VICTORYX_GUARD_HOT=<ms>`; 20 under Wine unless set, off
/// elsewhere; `0`: off). Ported from the Darner fork (`DARNER_GUARD_HOT`,
/// commit de5c6f678): a write fault that opens a block within that time of
/// its guarding makes it rest that long unguarded. Meanwhile every
/// guarding of a range holding it reports it written (it is not clean), so
/// its copy takes it at every refresh: no write is missed, with no fault and
/// no change of protection. Under Wine both cost far more than on Windows
/// (a fault is a signal, and each protection change waits for Wine's one
/// lock over the address space); the prologue's streaming makes thousands a
/// second. Measured there (RTX 5070 Ti, Proton): frames over 70 ms 331 ->
/// 286 with 20 ms, the frame rate after it unchanged; 50 ms cut as many
/// but cost 1.4 fps.
fn hot() -> Option<std::time::Duration> {
    static HOT: std::sync::OnceLock<Option<std::time::Duration>> = std::sync::OnceLock::new();
    *HOT.get_or_init(|| {
        let given = std::env::var("VICTORYX_GUARD_HOT").ok().and_then(|v| v.trim().parse::<f64>().ok());
        let ms = match given {
            Some(ms) => ms,
            None if crate::host::on_wine() => 20.0,
            None => 0.0,
        };
        let keep = (ms > 0.0 && ms.is_finite()).then(|| std::time::Duration::from_secs_f64(ms.min(10_000.0) / 1000.0));
        tracing::info!(ms = keep.map_or(0.0, |d| d.as_secs_f64() * 1000.0), "guards: hot blocks rest unguarded");
        keep
    })
}

static GUARDS: RwLock<Guards> = RwLock::new(Guards {
    protected: PageBits::new(),
    clean: PageBits::new(),
    absent: PageBits::new(),
    remap_epoch: 0,
    alias: BTreeMap::new(),
    alias_of: BTreeMap::new(),
    views: PageBits::new(),
    guarded_at: BTreeMap::new(),
    hot: BTreeMap::new(),
});

// The other addresses of a guarded block's bytes. The title shows some
// physical pages at more than one address and writes them through one the
// copy did not take (see [`Guards::alias`]); the runtime's own writes into
// physical pages are told at every address they show at (`vx-hle`
// xmem `written`), so only the title's threads' writes are in question.
// Every other address of a guarded block is made read-only too, and a
// write through one faults and marks the block written
// ([`protect_aliases`]): one more protection change per alias when the
// block is guarded, and per alias when it is written.

/// A page shown at more addresses than this is guarded at the address a
/// copy took alone (the fork vx-amd's bound, c6dc4d8c:
/// the title shows one page wherever it has nothing, at thousands of
/// addresses, and guarding all of them would be thousands of protection
/// changes for a page nothing writes).
pub(crate) const MANY_VIEWS: usize = 64;

/// Diagnostics, since the start: blocks found to have other views when
/// they were guarded (those views were made read-only), guarded blocks
/// noted written because a view of their bytes was mapped
/// ([`views_mapped`]), and pages left to one view because they have more
/// than [`MANY_VIEWS`].
pub(crate) static ALIASES: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Whether block `block` is known view memory: memory found to be a view
/// stays known as one until the runtime changes its mapping.
///
/// Physical-page views cannot be write-watched, so every asking of the
/// kernel about one fails, and a failing asking costs as much as one that
/// answers: under Wine it waits for the lock over the process's memory map,
/// which the title's changes of mapping hold (about a millisecond each in
/// the world, `crate::vmcalls`). A texture in view memory was asked about
/// twice before its guards were looked at (`texture.rs`: `writes(.., false)`
/// then `writes(.., true)`), at every submission that samples it; a
/// submission's one asking split runs holding a view in halves until they
/// failed alone. So a range whose first block is a known view
/// goes straight to the guards (or is answered "not write-watched"), and is
/// left out of the askings ahead; nothing else changes: the guards decide
/// what was written, as they did after the failing askings.
///
/// What is known: blocks a guarding took as a view (by the guards' own
/// notes, or `is_view`), and blocks the guards hold read-only or absent.
/// What forgets: [`title_memory_remapped`] over the block. If a block known
/// as a view became write-watched memory without the runtime telling us, it
/// is guarded instead of watched: writes by the title's threads still fault
/// and are noted, and the kernel's are opened by [`kernel_write_begins`].
fn known_view(g: &Guards, block: usize) -> bool {
    g.views.contains(block) || g.protected.contains(block) || g.absent.contains(block)
}

fn guards_read() -> std::sync::RwLockReadGuard<'static, Guards> {
    let g = match GUARDS.try_read() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let started = std::time::Instant::now();
            let _noted = crate::stall::doing(crate::stall::Doing::GuardsLock, 0);
            let g = GUARDS.read().unwrap_or_else(|e| e.into_inner());
            let us = started.elapsed().as_micros() as u64;
            LOCK_WAITS[0].fetch_add(us, Ordering::Relaxed);
            if us >= 100 {
                LOCK_WAITS[2].fetch_add(1, Ordering::Relaxed);
            }
            g
        }
    };
    crate::stall::took(0);
    g
}

fn guards_mut() -> std::sync::RwLockWriteGuard<'static, Guards> {
    let g = match GUARDS.try_write() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let started = std::time::Instant::now();
            let _noted = crate::stall::doing(crate::stall::Doing::GuardsLock, 0);
            let g = GUARDS.write().unwrap_or_else(|e| e.into_inner());
            let us = started.elapsed().as_micros() as u64;
            LOCK_WAITS[0].fetch_add(us, Ordering::Relaxed);
            if us >= 100 {
                LOCK_WAITS[2].fetch_add(1, Ordering::Relaxed);
            }
            g
        }
    };
    crate::stall::took(0);
    g
}

/// The write-watch journal, shared read lock taken.
fn journal_read() -> std::sync::RwLockReadGuard<'static, Journal> {
    let g = match JOURNAL.try_read() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let started = std::time::Instant::now();
            let _noted = crate::stall::doing(crate::stall::Doing::JournalLock, 0);
            // batch B5: the wait in a profile, beside `LOCK_WAITS`' sum.
            let _zone = vx_tracy::zone!("write watch: waiting for the journal's lock");
            let g = JOURNAL.read().unwrap_or_else(|e| e.into_inner());
            let us = started.elapsed().as_micros() as u64;
            LOCK_WAITS[1].fetch_add(us, std::sync::atomic::Ordering::Relaxed);
            if us >= 100 {
                LOCK_WAITS[3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            g
        }
    };
    crate::stall::took_shared(1);
    g
}

/// The write-watch journal, exclusive write lock taken.
fn journal_write() -> std::sync::RwLockWriteGuard<'static, Journal> {
    let g = match JOURNAL.try_write() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let started = std::time::Instant::now();
            let _noted = crate::stall::doing(crate::stall::Doing::JournalLock, 0);
            // batch B5: the wait in a profile, beside `LOCK_WAITS`' sum.
            let _zone = vx_tracy::zone!("write watch: waiting for the journal's lock");
            let g = JOURNAL.write().unwrap_or_else(|e| e.into_inner());
            let us = started.elapsed().as_micros() as u64;
            LOCK_WAITS[1].fetch_add(us, std::sync::atomic::Ordering::Relaxed);
            if us >= 100 {
                LOCK_WAITS[3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            g
        }
    };
    crate::stall::took(1);
    g
}

/// Diagnostics, since the last frame-rate line: the time threads waited
/// for the guards' lock and the journal's (microseconds), and the waits of
/// 100 us or more.
pub(crate) static LOCK_WAITS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// For [`crate::stall`]: whether the guards' lock and the journal's are
/// held now, and what can be seen without waiting (reads in place and
/// changes of mapping).
pub(crate) fn locks_state() -> (bool, bool, String) {
    let mut text = String::new();
    let guards_held = matches!(GUARDS.try_write(), Err(std::sync::TryLockError::WouldBlock));
    let journal_held = matches!(JOURNAL.try_write(), Err(std::sync::TryLockError::WouldBlock));
    match SPANS.try_lock() {
        Ok(s) => {
            text += &format!(
                "reads in place {} (first {:x?}), changes of mapping {:x?}, threads waiting {}",
                s.reads.len(),
                s.reads.iter().take(6).collect::<Vec<_>>(),
                s.changes.iter().take(6).collect::<Vec<_>>(),
                s.waiting
            );
        }
        Err(_) => text += "the spans' lock held",
    }
    (guards_held, journal_held, text)
}

/// First block in `[first, last)` absent from `set`, or `last` if every block
/// in `[first, last)` is present. Allocates nothing and stops at the first gap.
#[inline]
fn first_missing(set: &PageBits, first: usize, last: usize) -> usize {
    set.first_missing(first, last)
}

/// Maximal contiguous runs `[d_start, d_end)` of blocks in `[first, last)`
/// that are absent from `set`. Returns an empty `Vec` (zero heap allocation)
/// when every block in `[first, last)` is present.
fn missing_runs(set: &PageBits, first: usize, last: usize) -> Vec<(usize, usize)> {
    set.missing_runs(first, last)
}

/// For view memory: the pages of `[start, end)`'s blocks written since
/// they were last guarded (all of a block's pages), guarding them again
/// before the caller copies them. `None` if the memory is not a view.
fn guard(start: usize, end: usize) -> Option<Vec<usize>> {
    let _zone = vx_tracy::zone_fine!("guards: guard a range");
    // A range whose first block the guards hold already (read-only by our
    // hand, or noted absent) is a view: no question to Windows. The
    // question walks the page tables to the end of the pages that share the
    // first one's state, and a guarded view is one long run of read-only
    // pages: 0.6 ms for the title's 174 MB heap, 16 times a frame, and most
    // of the 68 ms a frame of "guards".
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    // Shared read-lock fast path: when every block in `[first, last)` is
    // already clean (and therefore protected, non-absent, and known view),
    // return immediately with zero write-lock contention or heap allocation.
    if HANDLER_INSTALLED.load(Ordering::Acquire) {
        let g = guards_read();
        if first_missing(&g.clean, first, last) == last {
            return Some(Vec::new());
        }
    }
    let known = {
        let g = guards_read();
        known_view(&g, first)
    };
    if !known && !is_view(start, end) {
        return None;
    }
    // Never invoke AddVectoredExceptionHandler while holding GUARDS
    // (on_write acquires GUARDS inside RtlDispatchException).
    if !HANDLER_INSTALLED.load(Ordering::Acquire) {
        install();
    }
    let mut g = guards_mut();
    if !g.views.contains(first) {
        g.views.insert_range(first, last);
    }
    Some(guard_view_locked(g, first, last))
}

/// [`guard`] for memory known to be a view, with `GUARDS` write lock held.
fn guard_view_locked(mut g: std::sync::RwLockWriteGuard<'static, Guards>, first: usize, last: usize) -> Vec<usize> {
    let _zone = vx_tracy::zone_fine!("guards: guard a view");
    let mut written = Vec::new();
    // Nearly all blocks queried per frame (~150,000) are clean: extract only
    // the missing (dirty) runs via 64-block bitwise scans — zero heap
    // allocation when all blocks are clean.
    let dirty_runs = missing_runs(&g.clean, first, last);
    if dirty_runs.is_empty() {
        // Nothing written, mapped or new since the range was last taken.
        return written;
    }
    let mut to_arm: Vec<usize> = Vec::new();
    let mut uncommitted_until = first;
    for (d_start, d_end) in dirty_runs {
        for block in d_start..d_end {
            let mut open = true;
            if g.absent.contains(block) {
                // Ordinary commits need no runtime mapping notification. Reuse
                // this asking's query for the following blocks in the same region.
                if block >= uncommitted_until {
                    uncommitted_until = uncommitted_end(block);
                }
                open = block >= uncommitted_until;
                if open {
                    g.absent.remove(block);
                }
            }
            if open {
                if g.protected.contains(block) {
                    // Written through the runtime, still read-only.
                    g.clean.insert(block);
                    // A view of its bytes mapped since ([`views_mapped`]) is
                    // guarded now (none changes if all are read-only already).
                    protect_aliases(&mut g, block, block + 1);
                    written.extend(block * BLOCK / PAGE..(block + 1) * BLOCK / PAGE);
                } else if !g.hot.is_empty() && still_hot(&mut g, block) {
                    // Resting unguarded ([`hot`]): reported written, not made read-only.
                    written.extend(block * BLOCK / PAGE..(block + 1) * BLOCK / PAGE);
                } else {
                    to_arm.push(block);
                }
            }
        }
    }
    if !to_arm.is_empty() {
        arm_blocks(g, to_arm, &mut written);
    }
    written
}

/// Arms dirty blocks `to_arm` (already sorted): aliased blocks are protected
/// under `GUARDS`; unaliased runs are split at [`BLOCK_LOCKS`] stripe
/// boundaries and re-armed with `GUARDS` unlocked across `VirtualProtect`.
fn arm_blocks(
    mut g: std::sync::RwLockWriteGuard<'static, Guards>,
    to_arm: Vec<usize>,
    written: &mut Vec<usize>,
) {
    let mut single_runs: Vec<(usize, usize)> = Vec::new();
    let mut aliased_blocks: Vec<usize> = Vec::new();
    for block in to_arm {
        let is_aliased = g.alias.contains_key(&block)
            || g.alias_of.contains_key(&block)
            || !crate::titleviews::aliases_of_block(block * BLOCK).is_empty();
        if is_aliased {
            aliased_blocks.push(block);
        } else {
            match single_runs.last_mut() {
                Some((_, r_to))
                    if *r_to == block && block_stripe(*r_to - 1) == block_stripe(block) =>
                {
                    *r_to = block + 1;
                }
                _ => single_runs.push((block, block + 1)),
            }
        }
    }
    for b in aliased_blocks {
        written.extend(b * BLOCK / PAGE..(b + 1) * BLOCK / PAGE);
        protect(&mut g, b, b + 1);
    }
    if !single_runs.is_empty() {
        let epoch = g.remap_epoch;
        let snap_view = VIEW_EPOCH.load(Ordering::Acquire);
        drop(g);
        arm_stripes_off_lock(&single_runs, epoch, snap_view, written);
    }
}

/// Re-arms unaliased dirty block runs `[r_from, r_to)` per [`BLOCK_LOCKS`]
/// stripe with `GUARDS` unlocked across `VirtualProtect`.
fn arm_stripes_off_lock(
    runs: &[(usize, usize)],
    epoch: u64,
    snap_view: u64,
    written: &mut Vec<usize>,
) {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    let now = hot().map(|_| std::time::Instant::now());
    for &(r_from, r_to) in runs {
        let stripe_idx = block_stripe(r_from);
        let _stripe = BLOCK_LOCKS[stripe_idx]
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut protected_blocks = Vec::new();
        let mut absent_blocks = Vec::new();
        let mut failed_blocks = Vec::new();
        let mut old = 0;
        let ok = crate::vmcalls::timed(
            // SAFETY: title view memory; serialized by `_stripe` off `GUARDS`.
            || unsafe {
                VirtualProtect(
                    (r_from * BLOCK) as *const _,
                    (r_to - r_from) * BLOCK,
                    PAGE_READONLY,
                    &mut old,
                )
            },
            |_| crate::vmcalls::Vm::Protect,
        ) != 0;
        if ok {
            protected_blocks.extend(r_from..r_to);
        } else {
            for b in r_from..r_to {
                if set_block(b, PAGE_READONLY) {
                    protected_blocks.push(b);
                } else if b < uncommitted_end(b) {
                    absent_blocks.push(b);
                } else {
                    failed_blocks.push(b);
                }
            }
        }
        let mut to_undo = Vec::new();
        {
            let mut g = guards_mut();
            let valid_epoch =
                g.remap_epoch == epoch && VIEW_EPOCH.load(Ordering::Acquire) == snap_view;
            for b in absent_blocks {
                written.extend(b * BLOCK / PAGE..(b + 1) * BLOCK / PAGE);
                if valid_epoch && !g.clean.contains(b) && !g.protected.contains(b) {
                    g.absent.insert(b);
                }
            }
            for b in failed_blocks {
                written.extend(b * BLOCK / PAGE..(b + 1) * BLOCK / PAGE);
            }
            for b in protected_blocks {
                written.extend(b * BLOCK / PAGE..(b + 1) * BLOCK / PAGE);
                if valid_epoch
                    && !g.clean.contains(b)
                    && !g.absent.contains(b)
                    && !g.protected.contains(b)
                    && !g.alias.contains_key(&b)
                    && !g.alias_of.contains_key(&b)
                    && (g.hot.is_empty() || !still_hot(&mut g, b))
                {
                    g.protected.insert(b);
                    g.clean.insert(b);
                    if let Some(now) = now {
                        g.guarded_at.insert(b, now);
                    }
                } else if !g.protected.contains(b) && !g.alias.contains_key(&b) {
                    to_undo.push(b);
                }
            }
            if !to_undo.is_empty() {
                OFF_LOCK_OPEN[stripe_idx].fetch_add(1, Ordering::SeqCst);
            }
        }
        if !to_undo.is_empty() {
            for b in to_undo {
                set_block(b, PAGE_READWRITE);
            }
            OFF_LOCK_OPEN[stripe_idx].fetch_sub(1, Ordering::Release);
        }
    }
}

/// Whether `block` rests unguarded ([`hot`]) now; a rest that ended is
/// forgotten.
fn still_hot(g: &mut Guards, block: usize) -> bool {
    match g.hot.get(&block) {
        Some(&until) if std::time::Instant::now() < until => true,
        Some(_) => {
            g.hot.remove(&block);
            false
        }
        None => false,
    }
}

/// A title write fault opened `block` ([`install`]'s handler): if it was
/// guarded less than [`hot`]'s time ago, it rests unguarded that long.
fn faulted(g: &mut Guards, block: usize) {
    let Some(keep) = hot() else { return };
    if let Some(at) = g.guarded_at.remove(&block) {
        let now = std::time::Instant::now();
        if now.duration_since(at) < keep {
            g.hot.insert(block, now + keep);
        }
    }
}

/// Whether `[start, end)` is view memory. The title's views lie in
/// placeholders, mapped and unmapped block by block as it streams, so a
/// range can begin in a block that is not mapped right now: the first
/// pages of the range that are there decide. A range with nothing there
/// counts as a view (its blocks are noted absent, and looked at again when
/// the runtime maps them).
///
/// Looking at the first address only took such a range for "not a view":
/// its copy was marked not watched for good and copied whole at every
/// refresh, around its unmapped pages (one run: 300 such ranges, 570 MB
/// copied a frame for them, 255 copies a frame reading around holes).
fn is_view(start: usize, end: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    let mut at = start;
    loop {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let n = crate::vmcalls::timed(
            || unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) },
            |_| crate::vmcalls::Vm::Query,
        );
        if n == 0 {
            return false;
        }
        if info.Type == MEM_MAPPED {
            return true;
        }
        // Committed memory that is no view (the title's heaps, ours).
        if info.State == MEM_COMMIT {
            return false;
        }
        // A hole (a placeholder, or free): on to what follows it.
        let next = (info.BaseAddress as usize).saturating_add(info.RegionSize);
        if next <= at || next >= end {
            return true;
        }
        at = next;
    }
}

/// Makes blocks `[from, to)` read-only and notes them guarded and clean;
/// block by block if they span views, leaving out any that fail, and
/// noting those not committed (unmapped) absent.
fn protect(g: &mut Guards, from: usize, to: usize) {
    let _zone = vx_tracy::zone!("guards: protect blocks");
    wait_off_lock_open_range(from, to);
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, VirtualProtect};
    let set = |from: usize, to: usize| {
        let mut old = 0;
        // SAFETY: title view memory; only its protection changes.
        crate::vmcalls::timed(
            || unsafe {
                VirtualProtect((from * BLOCK) as *const _, (to - from) * BLOCK, PAGE_READONLY, &mut old)
            },
            |_| crate::vmcalls::Vm::Protect,
        ) != 0
    };
    let now = hot().map(|_| std::time::Instant::now());
    let note = |g: &mut Guards, from: usize, to: usize| {
        g.protected.insert_range(from, to);
        g.clean.insert_range(from, to);
        if let Some(now) = now {
            g.guarded_at.extend((from..to).map(|b| (b, now)));
        }
    };
    if set(from, to) {
        note(g, from, to);
    } else {
        for block in from..to {
            if set(block, block + 1) {
                note(g, block, block + 1);
            } else if block < uncommitted_end(block) {
                g.absent.insert(block);
            }
        }
    }
    protect_aliases(g, from, to);
}

/// The runtime mapped a view at `[at, at + len)` of bytes that other views
/// show (`crate::titleviews::title_memory_view`): it is read-write, so a guarded
/// block at another address of the same bytes can be written through it
/// unseen. Such blocks are noted written (no protection changes: they stay
/// read-only, and their next check reports them and guards the new view).
pub(crate) fn views_mapped(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    VIEW_EPOCH.fetch_add(1, Ordering::Release);
    // The guards' lock, then the views' (the order `protect_aliases`
    // takes them in). With no block noted clean there is none to note
    // written: a frame reset maps some 28,000 views, of 5 to 33 or more
    // blocks each, whose aliases are not looked up then.
    let mut g = guards_mut();
    if g.clean.is_empty() {
        return;
    }
    let g = &mut *g;
    crate::titleviews::aliases_of_range(at, len, MANY_VIEWS, |a| {
        let block = a / BLOCK;
        if g.protected.contains(block) && g.clean.remove(block) {
            ALIASES[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    });
}

/// Whether every block of `[at, at + len)` is one we made read-only
/// ourselves ([`protect`]: a `VirtualProtect` to `PAGE_READONLY` that
/// succeeded, so all its pages were committed, and no guard page or other
/// protection of the title's is left on them) and that has not been
/// remapped since: [`title_memory_remapped`] takes a block off before the
/// runtime changes its mapping, under a [`title_memory_remapping`] that a
/// caller holding [`title_memory_reading_now`] over the range excludes.
/// Opening a block ([`open_into`]) takes it off before making it
/// read-write. So while the caller holds that reading, the bytes can be
/// read in place with no fault and no side effect (`crate::safecopy`).
///
/// What it assumes, as the guards do: the title changes the protection of
/// view memory only through the runtime (no protection call of the title's
/// on a guarded block: one would already break the guards).
///
/// Not if the guards' lock is held (by this thread, or another): the
/// caller reads through the kernel.
///
/// 0 if it is; else why not: 1 the guards'
/// lock is held, 2 some block is view memory the guards know but not
/// read-only by us now (open for writing, absent, an alias), 3 some block
/// is memory the guards do not keep (write-watched heaps, windows outside
/// title memory, anything else).
pub(crate) fn read_only_why(at: usize, len: usize) -> u8 {
    if len == 0 {
        return 3;
    }
    let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    let g = match GUARDS.try_read() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return 1,
    };
    if first_missing(&g.protected, first, last) == last {
        return 0;
    }
    let known = |b: usize| {
        g.protected.contains(b) || g.absent.contains(b) || g.views.contains(b) || g.alias.contains_key(&b) || g.alias_of.contains_key(&b)
    };
    if (first..last).all(known) { 2 } else { 3 }
}

/// Sets one block's protection; true if it was set.
fn set_block(block: usize, protection: u32) -> bool {
    use windows_sys::Win32::System::Memory::VirtualProtect;
    let mut old = 0;
    // SAFETY: title view memory; only its protection changes.
    crate::vmcalls::timed(
        || unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, protection, &mut old) },
        |_| crate::vmcalls::Vm::Protect,
    ) != 0
}

/// Makes the other addresses of the guarded blocks among `[from, to)`
/// read-only too (see [`Guards::alias`]), so that a write through any of
/// them faults and marks the block written.
fn protect_aliases(g: &mut Guards, from: usize, to: usize) {
    use windows_sys::Win32::System::Memory::PAGE_READONLY;
    for block in from..to {
        if !g.protected.contains(block) {
            continue;
        }
        let aliases = crate::titleviews::aliases_of_block(block * BLOCK);
        if aliases.len() >= MANY_VIEWS {
            ALIASES[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            continue;
        }
        if !aliases.is_empty() && !g.alias_of.contains_key(&block) {
            ALIASES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        for alias in aliases {
            let a = alias / BLOCK;
            // Read-only already: guarded itself, or an alias of another.
            let read_only = g.protected.contains(a) || g.alias.contains_key(&a);
            if !read_only {
                wait_off_lock_open_range(a, a + 1);
                if !set_block(a, PAGE_READONLY) {
                    continue;
                }
            }
            g.alias.entry(a).or_default().insert(block);
            g.alias_of.entry(block).or_default().insert(a);
        }
    }
}

/// Forgets the alias links of guarded block `block`, giving write access
/// back to aliases that guard nothing else (and are not guarded blocks).
/// The number of aliases whose protection changed.
fn release_aliases(g: &mut Guards, block: usize) -> usize {
    use windows_sys::Win32::System::Memory::PAGE_READWRITE;
    let mut opened = 0;
    for a in g.alias_of.remove(&block).unwrap_or_default().0 {
        let Some(shown) = g.alias.get_mut(&a) else { continue };
        shown.remove(&block);
        if shown.is_empty() {
            g.alias.remove(&a);
            if !g.protected.contains(a) {
                opened += usize::from(set_block(a, PAGE_READWRITE));
            }
        }
    }
    opened
}

/// The end (exclusive) of the whole uncommitted blocks starting at `block`.
fn uncommitted_end(block: usize) -> usize {
    use windows_sys::Win32::System::Memory::{
        MEM_FREE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = crate::vmcalls::timed(
        || unsafe { VirtualQuery((block * BLOCK) as *const _, &mut info, size_of_val(&info)) },
        |_| crate::vmcalls::Vm::Query,
    );
    if n != 0 && matches!(info.State, MEM_RESERVE | MEM_FREE) {
        (info.BaseAddress as usize).saturating_add(info.RegionSize) / BLOCK
    } else {
        block
    }
}

/// Gives write access back to the guarded blocks of `[start, end)` and
/// notes them written; true if any was guarded.
fn open(g: &mut Guards, start: usize, end: usize) -> bool {
    if start >= end || (g.protected.is_empty() && g.alias.is_empty()) {
        return false;
    }
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    // Zero-allocation fast path for single-block writes (every VEH fault in
    // `on_write` and single-piece `writing`/`our_write`) when no aliases exist.
    if first + 1 == last && g.alias.is_empty() {
        if g.protected.remove(first) {
            g.clean.remove(first);
            set_block(first, windows_sys::Win32::System::Memory::PAGE_READWRITE);
            return true;
        }
        return false;
    }
    let mut to_open = Vec::new();
    let opened = open_into(g, start, end, &mut to_open);
    open_blocks(to_open);
    opened
}

/// Before our writes into title memory at `ranges` (address, length), all
/// their guarded blocks are given write access back together, one
/// protection change per run of adjoining blocks across all of them; the
/// `writing` of each that follows then finds nothing to open.
///
/// What shaders wrote goes back by 64 KiB piece (927 pieces a frame in
/// one run); opened piece by piece, each protection change waited for the lock
/// over the process's memory map that the title's changes of mapping hold
/// under Wine (`crate::vmcalls`). What it costs: a piece opened ahead whose
/// bytes turn out to need no write counts as written at its copy's next
/// refresh, which then copies it once more.
pub(crate) fn opening(ranges: impl Iterator<Item = (usize, usize)>) {
    // What shaders wrote goes back there: not final any longer
    // (`crate::finals`).
    let mut spans: smallvec::SmallVec<[(usize, usize); 8]> = ranges.collect();
    let stripes = opening_stripes(&mut spans, |at, len| crate::finals::written(at, len, true));
    if stripes == 0 {
        return;
    }
    let _stripes = lock_block_mask(stripes);
    let mut g = guards_mut();
    // Every opening under one hold (a block taken off the guards here is
    // read-only until `open_blocks` below, and a write to it meanwhile must
    // find the lock held).
    let mut to_open = Vec::new();
    for &(a, b) in &spans {
        open_into(&mut g, a, b, &mut to_open);
    }
    open_blocks(to_open);
}

/// Report each original range before taking the stripe locks. Reuse its
/// storage for the half-open span for `open_into` and collect the locks.
fn opening_stripes(spans: &mut [(usize, usize)], mut written: impl FnMut(usize, usize)) -> u64 {
    let mut stripes = 0;
    for span in spans {
        let (at, len) = *span;
        written(at, len);
        let end = at.saturating_add(len);
        *span = (at, end);
        stripes |= block_stripe_mask(at, end);
    }
    stripes
}

/// [`open`]'s notes; the blocks to give write access back to are put in
/// `to_open` if `later`, else opened here one by one.
fn open_into(g: &mut Guards, start: usize, end: usize, to_open: &mut Vec<usize>) -> bool {
    if start >= end || (g.protected.is_empty() && g.alias.is_empty()) {
        return false;
    }
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    // Single-block fast path (e.g. 64 KiB pieces in `opening`) when `first` is
    // not itself an alias: avoids allocating `blocks` and `shown` `Vec`s.
    if first + 1 == last && (g.alias.is_empty() || !g.alias.contains_key(&first)) {
        if g.protected.remove(first) {
            g.clean.remove(first);
            to_open.push(first);
            let _ = release_aliases(g, first);
            return true;
        }
        return false;
    }
    let range = first..last;
    let mut blocks = Vec::new();
    g.protected.for_each_in_range(first, last, |b| blocks.push(b));
    // Aliases in the range: the guarded blocks whose bytes they show are
    // written as well.
    let shown: Vec<usize> = if g.alias.is_empty() {
        Vec::new()
    } else {
        g.alias.range(range).flat_map(|(_, s)| s.0.iter().copied()).collect()
    };
    let mut opened = false;
    for block in blocks.into_iter().chain(shown) {
        if g.protected.remove(block) {
            g.clean.remove(block);
            // A block we made read-only.
            to_open.push(block);
            opened = true;
        }
        // Written: its aliases need no guard until it is guarded again.
        // Leaving them guarded for a write of ours at the block's own
        // address made the relay's protection changes fewer (one run: about
        // 7,000 a frame to 2,000-2,900) but their time did not fall: the
        // calls it saved were the cheap ones.
        opened |= release_aliases(g, block) > 0;
    }
    opened
}

/// Gives write access back to `to_open` (blocks [`open_into`] took off the
/// guards), one protection change per run of adjoining blocks.
fn open_blocks(mut to_open: Vec<usize>) {
    let _zone = vx_tracy::zone!("guards: open blocks");
    use windows_sys::Win32::System::Memory::PAGE_READWRITE;
    if !to_open.is_empty() {
        to_open.sort_unstable();
        to_open.dedup();
        let mut i = 0;
        while i < to_open.len() {
            let mut k = i + 1;
            while k < to_open.len() && to_open[k] == to_open[k - 1] + 1 {
                k += 1;
            }
            // One call for the run; block by block if it spans views and
            // fails (as `protect` does when it guards).
            if !set_blocks(to_open[i], to_open[k - 1] + 1, PAGE_READWRITE) {
                for &block in &to_open[i..k] {
                    set_block(block, PAGE_READWRITE);
                }
            }
            i = k;
        }
    }
}

/// Sets blocks `[from, to)`'s protection in one call; true if it was set.
fn set_blocks(from: usize, to: usize, protection: u32) -> bool {
    use windows_sys::Win32::System::Memory::VirtualProtect;
    let mut old = 0;
    // SAFETY: title view memory; only its protection changes.
    crate::vmcalls::timed(
        || unsafe { VirtualProtect((from * BLOCK) as *const _, (to - from) * BLOCK, protection, &mut old) },
        |_| crate::vmcalls::Vm::Protect,
    ) != 0
}

/// Before our own write into title memory `[at, at + len)` through the
/// kernel (which does not fault into our handler): opens its guarded blocks
/// ([`write_begins`]). The consumers are told ([`write_told`]) when what it
/// returns is dropped, so it is held until the bytes are in, whole or in
/// part.
#[must_use]
pub(crate) fn writing(at: usize, len: usize) -> Writing {
    write_begins(at, len);
    Writing(at, len)
}

/// Our write into title memory that [`writing`] opened: dropped once the
/// bytes are in.
pub(crate) struct Writing(usize, usize);

impl Drop for Writing {
    fn drop(&mut self) {
        write_told(self.0, self.1);
    }
}

/// What has to come before a write of ours into title memory `[at, at +
/// len)`: what is final there stops being so, and its guarded blocks are
/// opened. It tells no consumer of the bytes: [`write_told`] does, once they are
/// in.
fn write_begins(at: usize, len: usize) {
    // Not final any longer (`crate::finals`): the guards see this write.
    crate::finals::written(at, len, false);
    // The length is the title's (`fread`'s size times count, saturated).
    let end = at.saturating_add(len);
    let _stripes = lock_block_stripes(at, end);
    let mut g = guards_mut();
    open(&mut g, at, end);
    #[cfg(feature = "diagnostics")]
    unobserve(at, end);
}

/// A write of ours into title memory `[at, at + len)` is done (after
/// [`write_begins`]): the consumers that take the bytes at their own pace
/// are told. Each reads title memory when it acts, so told before the bytes
/// are in, one that acts meanwhile takes them half written and nothing
/// tells it again.
fn write_told(at: usize, len: usize) {
    // Textures of the title's events (`crate::texevents`) there: counted, and
    // uploaded again.
    crate::texevents::ours(at, len);
}

/// [`writing`] and then our own write `write` into title memory `[at, at +
/// len)` (`crate::host::write_mapped` of what shaders wrote), with the
/// guards' lock held from the opening until the bytes are in. `write` may
/// store only runs of the range (`crate::shadow`'s merge of what the card
/// changed): the range is what is told and opened, once.
///
/// Between the two another thread's guarding ([`guard`]: a refresh, the
/// submission's asking) could find the blocks just opened, report them
/// written, and make them read-only again, before our bytes went in.
/// Under Wine the write (a read of our own process into the title page,
/// which checks the page is writable first) then failed, piece by piece,
/// and what the shaders wrote never reached title memory; on Windows the
/// kernel's write goes through a read-only page and no guard sees it, so
/// the copies that took the block before it keep the old bytes. Either
/// way for good: the block stays clean.
pub(crate) fn our_write<R>(at: usize, len: usize, write: impl FnOnce() -> R) -> R {
    // What shaders wrote, put back: not final any longer
    // (`crate::finals`; a title copy done here was told so already).
    crate::finals::written(at, len, true);
    // Buffer objects of `crate::bufobj`'s class there leave it.
    crate::bufobj::layer_writes(at, len);
    // Textures of the title's events (`crate::texevents`) there: what the
    // card wrote through a view of the memory is in title memory only now,
    // so they are counted and uploaded again, as for [`writing`].
    crate::texevents::ours(at, len);
    let end = at.saturating_add(len);
    // Committed title heaps (`XMemVirtualAlloc`) are never protected by `watch`
    // read-only guards (they use OS `MEM_WRITE_WATCH` instead). Skip acquiring
    // the global `GUARDS` lock when writing into committed heaps (unless
    // diagnostics `writers::observing()` is active).
    #[cfg(feature = "diagnostics")]
    let skip_guards = crate::regions::in_committed_heap(at, len) && !crate::writers::observing();
    #[cfg(not(feature = "diagnostics"))]
    let skip_guards = crate::regions::in_committed_heap(at, len);
    let r = if skip_guards {
        write()
    } else {
        let _stripes = lock_block_stripes(at, end);
        let mut g = guards_mut();
        open(&mut g, at, end);
        #[cfg(feature = "diagnostics")]
        unobserve(at, end);
        let r = write();
        drop(g);
        drop(_stripes);
        r
    };
    // In the heap fed in the card's memory: the bytes go up to it too.
    crate::heapfeed::layer_wrote(at, len);
    r
}

/// Before the runtime writes title memory `[at, at + len)` (a file read into
/// it, a storage read and its decode into the destination): the guarded
/// blocks are opened and nothing is told yet. [`kernel_wrote`] follows when
/// the bytes are in.
///
/// The kernel's write does not fault into the write-combined heap's
/// handler: pages given back early there (`crate::wcdemand::decommit_owned`)
/// are committed again first, or the read would fail on them and the title
/// would ask again for good. One atomic load while none was ever given back.
pub fn kernel_write_begins(at: usize, len: usize) {
    crate::wcdemand::ensure_committed(at, len);
    write_begins(at, len);
}

/// After [`kernel_write_begins`]: the runtime's write into title memory
/// `[at, at + len)` is done, whole or in part.
pub fn kernel_wrote(at: usize, len: usize) {
    write_told(at, len);
}

/// [`kernel_wrote`] for a DirectStorage request's fill of title memory, done
/// (whole, or in part after a failure), its bytes in: the textures there may
/// be read by the texture thread as they land
/// (`crate::texevents::storage_ours`, `VICTORYX_STORAGE_WRITES_AHEAD`).
/// Only the DirectStorage completion calls it; every other write of the
/// runtime's stays [`kernel_wrote`].
///
/// Ported from `larp-more-better/larp-more-better` `2f3d9c9`
/// (`watch.rs` `storage_wrote`, GPL-3.0-or-later).
pub fn storage_wrote(at: usize, len: usize) {
    crate::texevents::storage_ours(at, len);
}

// Reads of title memory in place and changes of its mapping keep apart
// where their bytes meet.
//
// The runtime does not change a mapping in one step. To unmap one page of
// a view it unmaps the whole view and maps what stays again
// (`xmem.rs` `unmap`), and a view it maps is a reservation until the next
// call commits it (`map`, then `commit`). For that moment pages the title
// never gave up are "reserved, never committed", and a thread reading
// them in place takes an access violation: two runs, in a read of
// a texture's memory that had asked whether it was all mapped and been
// told yes. Asking cannot help; not changing the mapping while such a read
// is under way does.
//
// Only where their bytes meet, not whatever memory each touches: with one
// lock over all of title memory each read in place waited for every
// change of mapping anywhere, and each change for the read under way.
// While the world streams in the title changes mappings 650-1,100 times a
// frame, many a page at a time (`XMemMapPhysicalPagesScatter` maps each
// page on its own). With the one lock the refreshes waited 203 ms of an 801
// ms frame for title memory to hold still; holding only the bytes touched,
// 0 ms of a 486 ms frame (medians, a pair of runs).

/// Reads of title memory in place under way, and changes of its mapping,
/// by the bytes they touch.
struct Spans {
    /// To tell them apart.
    next: u64,
    /// Reads under way: number, start and end.
    reads: Vec<(u64, usize, usize)>,
    /// Changes: number, start, end, and whether under way (else waiting for
    /// the reads over its bytes to end; no read begins over them meanwhile,
    /// so that one read after another cannot keep a change waiting).
    changes: Vec<(u64, usize, usize, bool)>,
    /// Threads waiting on [`SPANS_LEFT`].
    waiting: usize,
}

static SPANS: Mutex<Spans> = Mutex::new(Spans {
    next: 0,
    reads: Vec::new(),
    changes: Vec::new(),
    waiting: 0,
});

/// Told when a read or a change ends while a thread waits.
static SPANS_LEFT: std::sync::Condvar = std::sync::Condvar::new();

fn spans() -> std::sync::MutexGuard<'static, Spans> {
    SPANS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Waits until a read or a change ends (`what`: a read waiting, or a
/// change, at `at`, for [`crate::stall`]).
fn spans_wait(
    mut s: std::sync::MutexGuard<'static, Spans>,
    what: crate::stall::Doing,
    at: usize,
) -> std::sync::MutexGuard<'static, Spans> {
    let _noted = crate::stall::doing(what, at as u64);
    s.waiting += 1;
    let mut s = SPANS_LEFT.wait(s).unwrap_or_else(|e| e.into_inner());
    s.waiting -= 1;
    s
}

/// Whether `[a, b)` and `[c, d)` share a byte.
fn meet(a: usize, b: usize, c: usize, d: usize) -> bool {
    a < d && c < b
}

impl Spans {
    fn read(&mut self, at: usize, end: usize) -> Span {
        self.next += 1;
        self.reads.push((self.next, at, end));
        Span(self.next, false)
    }
}

/// Cache-line-isolated count of active or pending remaps in [`SPANS`].
/// Readers check this after publishing their private [`ReaderSlot`], avoiding
/// the global [`SPANS`] mutex whenever no remap is in flight.
#[repr(align(64))]
struct ActiveChanges(std::sync::atomic::AtomicU32);

static ACTIVE_CHANGES: ActiveChanges = ActiveChanges(std::sync::atomic::AtomicU32::new(0));

/// Maximum concurrent threads using the lock-free reader fast path; any excess
/// threads fall back cleanly to the [`SPANS`] mutex.
const READER_SLOTS: usize = 64;

/// Cache-line-isolated per-thread slot for lock-free in-place read tracking.
#[repr(align(64))]
struct ReaderSlot {
    /// Non-zero while the owning thread holds a fast-path [`Reading`] guard.
    active: std::sync::atomic::AtomicU32,
    /// True while owned by a live thread's TLS lease; recycled on thread exit.
    claimed: std::sync::atomic::AtomicBool,
}

static READER_SLOTS_TABLE: [ReaderSlot; READER_SLOTS] = [const {
    ReaderSlot {
        active: std::sync::atomic::AtomicU32::new(0),
        claimed: std::sync::atomic::AtomicBool::new(false),
    }
}; READER_SLOTS];

struct ReaderSlotLease(Option<usize>);

impl Drop for ReaderSlotLease {
    fn drop(&mut self) {
        if let Some(idx) = self.0 {
            READER_SLOTS_TABLE[idx].claimed.store(false, std::sync::atomic::Ordering::Release);
        }
    }
}

thread_local! {
    static READER_LEASE: ReaderSlotLease = {
        use std::sync::atomic::Ordering::{AcqRel, Relaxed};
        let mut found = None;
        for (i, slot) in READER_SLOTS_TABLE.iter().enumerate() {
            if slot.claimed.compare_exchange(false, true, AcqRel, Relaxed).is_ok() {
                found = Some(i);
                break;
            }
        }
        ReaderSlotLease(found)
    };
}

/// Tries to acquire a lock-free fast-path [`Reading`] guard using this thread's
/// cache-padded [`ReaderSlot`] and a Dekker `SeqCst` handshake with
/// [`ACTIVE_CHANGES`]. Returns `None` if a remap is active, this thread is
/// already inside a fast-path read (reentrant), or all slots are claimed.
#[inline]
fn try_fast_read() -> Option<Reading> {
    use std::sync::atomic::Ordering::{Relaxed, SeqCst};
    let idx = READER_LEASE.try_with(|lease| lease.0).ok().flatten()?;
    let slot = &READER_SLOTS_TABLE[idx];
    if slot.active.load(Relaxed) != 0 {
        return None;
    }
    slot.active.store(1, SeqCst);
    if ACTIVE_CHANGES.0.load(SeqCst) == 0 {
        return Some(Reading {
            inner: ReadingInner::Fast(idx),
            _not_send: std::marker::PhantomData,
        });
    }
    // A remap is in flight: release our fast-path claim and wake any remapper
    // waiting on READER_SLOTS_TABLE before falling back to exact range checks
    // under SPANS.
    release_fast_slot(idx);
    None
}

#[inline]
fn release_fast_slot(idx: usize) {
    use std::sync::atomic::Ordering::SeqCst;
    READER_SLOTS_TABLE[idx].active.store(0, SeqCst);
    if ACTIVE_CHANGES.0.load(SeqCst) != 0 {
        let s = spans();
        if s.waiting > 0 {
            SPANS_LEFT.notify_all();
        }
    }
}

/// A read's or a change's place in [`SPANS`] (its number, and whether a
/// change), given up when dropped.
struct Span(u64, bool);

impl Drop for Span {
    fn drop(&mut self) {
        let mut s = spans();
        if self.1 {
            s.changes.retain(|c| c.0 != self.0);
            ACTIVE_CHANGES.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        } else if let Some(i) = s.reads.iter().position(|r| r.0 == self.0) {
            s.reads.swap_remove(i);
        }
        if s.waiting > 0 {
            SPANS_LEFT.notify_all();
        }
    }
}

/// Since the last frame-rate line: changes of title memory's mapping, the
/// microseconds they waited for reads in place, and those they were under
/// way.
pub(crate) static REMAPS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Since the last frame-rate line: views of title memory mapped and the
/// pages they show, views taken away and their pages, of those the views
/// taken away for a part of them only (the rest mapped again) and the
/// pages mapped again; then the faults of title threads in such a view's
/// gap, waited out and run again, and those that found the change ended
/// and the address mapped again ([`install_gap`]); then the views that
/// ended where the next page was of another section, where it was not at
/// the next place of the same section, and the pages mapped one by one
/// for lying over placeholders that could not be joined; then the views
/// taken away to be mapped again as part of a longer one.
pub(crate) static VIEW_CALLS: [std::sync::atomic::AtomicU64; 12] = [const { std::sync::atomic::AtomicU64::new(0) }; 12];
/// The lowest and the end of the highest address a change of mapping ever
/// held: a fault outside is not a gap's.
static CHANGED: [std::sync::atomic::AtomicUsize; 2] =
    [std::sync::atomic::AtomicUsize::new(usize::MAX), std::sync::atomic::AtomicUsize::new(0)];

/// Why a view of title memory ended short of the pages asked for
/// ([`title_memory_view_short`]).
#[derive(Clone, Copy)]
pub enum ViewShort {
    /// The next page is of another section (another allocation).
    Section,
    /// The next page is of the same section, not at the next place.
    Place,
    /// The pages lie over placeholders that could not be joined: mapped
    /// one by one.
    Placeholders,
    /// Not short: a neighbouring view was taken away and mapped again as
    /// part of this one.
    Joined,
}

/// A view of title memory ended short `n` times (or pages) for `why`.
pub fn title_memory_view_short(why: ViewShort, n: usize) {
    let i = match why {
        ViewShort::Section => 8,
        ViewShort::Place => 9,
        ViewShort::Placeholders => 10,
        ViewShort::Joined => 11,
    };
    VIEW_CALLS[i].fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
}
/// The runtime's views of title memory alive now.
pub(crate) static VIEWS_ALIVE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The runtime mapped (`map`) or took away a view of `pages` pages of
/// title memory, and `alive` views are mapped now.
pub fn title_memory_view_call(map: bool, pages: usize, alive: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    let i = if map { 0 } else { 2 };
    VIEW_CALLS[i].fetch_add(1, Relaxed);
    VIEW_CALLS[i + 1].fetch_add(pages as u64, Relaxed);
    VIEWS_ALIVE.store(alive as u64, Relaxed);
}

/// The runtime took a view away for a part of it only and maps `again`
/// pages of it again where they were.
pub fn title_memory_view_cut(again: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    VIEW_CALLS[4].fetch_add(1, Relaxed);
    VIEW_CALLS[5].fetch_add(again as u64, Relaxed);
}

thread_local! {
    /// The changes of mapping this thread has under way or waits to make.
    static CHANGING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Windows cannot cut a mapped view: to change one page of a view of
/// several, the runtime takes the whole view away and maps the rest again
/// where it was, and for that moment the rest is not mapped either. On
/// the console those pages never stop being mapped. A thread that touches
/// one of them in the gap faults; this handler waits until the change over
/// the address has ended and has the instruction run again. The change may
/// have ended before the handler looks (the fault takes its time to get
/// here; one run died of a read whose page was mapped again by then):
/// an address inside what changes ever held that can be read, or written,
/// now is run again too. Anything else is not ours and goes on to the
/// next handler.
fn install_gap() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn on_gap(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched.
        let r = unsafe { &*(*info).ExceptionRecord };
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS || r.NumberParameters < 2 {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        #[cfg(target_arch = "x86_64")]
        // SAFETY: `ContextRecord` is valid for the faulting thread.
        if crate::safecopy::is_in_place_rip(unsafe { (*(*info).ContextRecord).Rip }) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        // (The thread that makes a change touches none of its bytes.)
        if CHANGING.get() != 0 {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        use std::sync::atomic::Ordering::Relaxed;
        let (what, at) = (r.ExceptionInformation[0], r.ExceptionInformation[1]);
        const READ: usize = 0;
        const WRITE: usize = 1;
        if (what != READ && what != WRITE) || at < CHANGED[0].load(Relaxed) || at >= CHANGED[1].load(Relaxed) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let held = |s: &Spans| s.changes.iter().any(|c| c.1 <= at && at < c.2);
        let mut s = spans();
        if held(&s) {
            while held(&s) {
                s = spans_wait(s, crate::stall::Doing::Handler, at);
            }
            drop(s);
            VIEW_CALLS[6].fetch_add(1, Relaxed);
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        // Looked at under the spans' lock: no change begins meanwhile.
        let again = accessible(at, what == WRITE);
        drop(s);
        if again {
            VIEW_CALLS[7].fetch_add(1, Relaxed);
            EXCEPTION_CONTINUE_EXECUTION
        } else {
            EXCEPTION_CONTINUE_SEARCH
        }
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: the handler only reads the spans and waits on them.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(on_gap));
    });
}

/// What the runtime holds while it changes what title memory shows
/// ([`title_memory_remapping`]).
pub struct Remapping {
    _held: Span,
    since: std::time::Instant,
}

impl Drop for Remapping {
    fn drop(&mut self) {
        REMAPS[2].fetch_add(self.since.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
        CHANGING.set(CHANGING.get().saturating_sub(1));
    }
}

/// The runtime is about to map, unmap or move physical pages of title
/// memory `[at, at + len)`: until what it returns is dropped, no read of
/// those bytes in place is under way and none begins
/// ([`title_memory_reading`]). Taken around the whole change, the unmapping
/// and the mapping again, over all the bytes whose mapping it changes.
///
/// The caller (`vx_hle` `XMemMapPhysicalPages`) holds its mapping table
/// across this wait, so one change waiting for a reader holds up every
/// other mapping call; the time spent here shows as "ms of them waiting for
/// reads in place" in the mapping line of the frame report. The comment at
/// the call has the steps that lift it.
pub fn title_memory_remapping(at: usize, len: usize) -> Remapping {
    use std::sync::atomic::Ordering::Relaxed;
    install_gap();
    CHANGED[0].fetch_min(at, Relaxed);
    CHANGED[1].fetch_max(at.saturating_add(len), Relaxed);
    CHANGING.set(CHANGING.get() + 1);
    let started = std::time::Instant::now();
    let held = {
        let end = at.saturating_add(len);
        let mut s = spans();
        s.next += 1;
        let id = s.next;
        s.changes.push((id, at, end, false));
        ACTIVE_CHANGES.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        while s.reads.iter().any(|r| meet(r.1, r.2, at, end))
            || s.changes.iter().any(|c| c.3 && meet(c.1, c.2, at, end))
            || READER_SLOTS_TABLE
                .iter()
                .any(|r| r.active.load(std::sync::atomic::Ordering::SeqCst) != 0)
        {
            s = spans_wait(s, crate::stall::Doing::ChangeWait, at);
        }
        if let Some(c) = s.changes.iter_mut().find(|c| c.0 == id) {
            c.3 = true;
        }
        Span(id, true)
    };
    REMAPS[0].fetch_add(1, Relaxed);
    REMAPS[1].fetch_add(started.elapsed().as_micros() as u64, Relaxed);
    Remapping {
        _held: held,
        since: std::time::Instant::now(),
    }
}

enum ReadingInner {
    Fast(usize),
    Slow(#[allow(dead_code)] Span),
}

impl Drop for ReadingInner {
    fn drop(&mut self) {
        if let ReadingInner::Fast(idx) = *self {
            release_fast_slot(idx);
        }
    }
}

/// What a read of title memory in place holds ([`title_memory_reading`]).
/// Bound to the acquiring thread (`!Send` / `!Sync`) so its fast-path slot
/// lease cannot outlive the thread.
pub struct Reading {
    #[allow(dead_code)]
    inner: ReadingInner,
    _not_send: std::marker::PhantomData<*const ()>,
}

/// For reading title memory `[at, at + len)` in place: until what it
/// returns is dropped, the runtime changes no mapping of those bytes, so
/// memory found mapped stays mapped. Not to be taken twice by one thread,
/// nor held across anything that maps title memory.
pub fn title_memory_reading(at: usize, len: usize) -> Reading {
    if let Some(fast) = try_fast_read() {
        return fast;
    }
    let end = at.saturating_add(len);
    let mut s = spans();
    while s.changes.iter().any(|c| meet(c.1, c.2, at, end)) {
        s = spans_wait(s, crate::stall::Doing::ReadingWait, at);
    }
    Reading {
        inner: ReadingInner::Slow(s.read(at, end)),
        _not_send: std::marker::PhantomData,
    }
}

/// [`title_memory_reading`] if it can be had at once: `None` while the
/// runtime changes a mapping of those bytes (or waits to), for a caller
/// that has another way to read and would rather not wait.
pub fn title_memory_reading_now(at: usize, len: usize) -> Option<Reading> {
    if let Some(fast) = try_fast_read() {
        return Some(fast);
    }
    let end = at.saturating_add(len);
    let mut s = spans();
    if s.changes.iter().any(|c| meet(c.1, c.2, at, end)) {
        return None;
    }
    Some(Reading {
        inner: ReadingInner::Slow(s.read(at, end)),
        _not_send: std::marker::PhantomData,
    })
}

/// The runtime mapped or unmapped title memory `[at, at + len)`: what it
/// shows is new and read-write, so it is no longer guarded (nor known
/// unmapped).
pub fn title_memory_remapped(at: usize, len: usize) {
    crate::finals::remapped(at, len);
    #[cfg(feature = "diagnostics")]
    let _counted = crate::vmcalls::remapped(len);
    unguarded(at, len);
}

/// The runtime takes the view over title memory `[at, at + len)` away and
/// maps the same pages again at the same addresses, as a part of another
/// view (Windows cannot cut a mapped view or make one longer: to change a
/// page beside these the runtime takes their view away whole). What the
/// bytes show does not change, for the title or for the card: no placed
/// texture arrives or goes. Only the protection is the new view's, read-write: the
/// guards there are given up, and the views the runtime told us of are
/// forgotten until it tells them again. Called before the view goes.
pub fn title_memory_view_again(at: usize, len: usize) {
    unguarded(at, len);
}

/// [`title_memory_remapped`] and [`title_memory_view_again`]: the views
/// told of `[at, at + len)` are forgotten and its guards given up.
fn unguarded(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    let end = at.saturating_add(len);
    let (first, last) = (at / BLOCK, end.div_ceil(BLOCK));
    let range = first..last;
    let _stripes = lock_block_stripes(at, end);
    let mut g = guards_mut();
    // The views the runtime told us of there are no longer what it shows.
    crate::titleviews::views_gone(at, len);
    g.remap_epoch = g.remap_epoch.wrapping_add(1);
    VIEW_EPOCH.fetch_add(1, Ordering::Release);
    // Other bytes now, with their own protection.
    #[cfg(feature = "diagnostics")]
    if crate::writers::observing() {
        OBSERVED.lock().unwrap_or_else(|e| e.into_inner()).retain(|block, _| !range.contains(block));
    }
    // Single-block fast path (common for `XMemMapPhysicalPagesScatter`
    // single-page remaps): zero `Vec` allocations under `GUARDS`.
    if first + 1 == last {
        g.absent.remove(first);
        g.views.remove(first);
        if !g.hot.is_empty() {
            g.hot.remove(&first);
        }
        if !g.guarded_at.is_empty() {
            g.guarded_at.remove(&first);
        }
        if g.protected.remove(first) {
            g.clean.remove(first);
            let _opened = release_aliases(&mut g, first);
            #[cfg(feature = "diagnostics")]
            crate::vmcalls::aliases_released(_opened);
        }
        if !g.alias.is_empty()
            && let Some(shown) = g.alias.remove(&first)
        {
            for block in shown.0 {
                if let Some(set) = g.alias_of.get_mut(&block) {
                    set.remove(&first);
                    if set.is_empty() {
                        g.alias_of.remove(&block);
                    }
                }
            }
        }
        return;
    }
    g.absent.remove_range(first, last);
    g.views.remove_range(first, last);
    if !g.hot.is_empty() || !g.guarded_at.is_empty() {
        let gone: Vec<usize> = g.hot.range(range.clone()).map(|(&b, _)| b).collect();
        for block in gone {
            g.hot.remove(&block);
        }
        let gone: Vec<usize> = g.guarded_at.range(range.clone()).map(|(&b, _)| b).collect();
        for block in gone {
            g.guarded_at.remove(&block);
        }
    }
    if !g.protected.is_empty() {
        if g.alias_of.is_empty() {
            g.protected.remove_range(first, last);
            g.clean.remove_range(first, last);
        } else {
            let mut blocks = Vec::new();
            g.protected.for_each_in_range(first, last, |b| blocks.push(b));
            g.protected.remove_range(first, last);
            g.clean.remove_range(first, last);
            for block in blocks {
                // Its aliases elsewhere still show the old pages, read-only by us.
                let _opened = release_aliases(&mut g, block);
                #[cfg(feature = "diagnostics")]
                crate::vmcalls::aliases_released(_opened);
            }
        }
    }
    // Aliases mapped anew here are read-write and show other bytes now.
    if !g.alias.is_empty() {
        let aliases: Vec<usize> = g.alias.range(range).map(|(&a, _)| a).collect();
        for a in aliases {
            for block in g.alias.remove(&a).unwrap_or_default().0 {
                if let Some(set) = g.alias_of.get_mut(&block) {
                    set.remove(&a);
                    if set.is_empty() {
                        g.alias_of.remove(&block);
                    }
                }
            }
        }
    }
}

/// Whether [`install`] has registered the write-fault vectored handler.
static HANDLER_INSTALLED: AtomicBool = AtomicBool::new(false);

/// Opens a single unaliased guarded `block`, releasing `GUARDS` before calling
/// `VirtualProtect` while caller holds `BLOCK_LOCKS[stripe_idx]`.
fn open_unaliased_block(
    mut g: std::sync::RwLockWriteGuard<'static, Guards>,
    block: usize,
    stripe_idx: usize,
) {
    g.clean.remove(block);
    faulted(&mut g, block);
    OFF_LOCK_OPEN[stripe_idx].fetch_add(1, Ordering::SeqCst);
    drop(g);
    let _ = set_block(block, windows_sys::Win32::System::Memory::PAGE_READWRITE);
    OFF_LOCK_OPEN[stripe_idx].fetch_sub(1, Ordering::Release);
}

/// Opens a guarded block at `at` (or returns `true` if another thread already
/// made it read-write). Returns `(handled, guard_fault, observed_fault)`.
fn try_open_guarded_inner(at: usize) -> (bool, bool, bool) {
    let block = at / BLOCK;
    let stripe_idx = block_stripe(block);
    // Preserve `BLOCK_LOCKS -> GUARDS` across re-check, VirtualProtect, and writable().
    let _stripe = BLOCK_LOCKS[stripe_idx]
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    #[allow(unused_mut)]
    let mut observed_any = false;
    for _ in 0..2 {
        let mut g = guards_mut();
        // A block read-only only to name its writer ([`observe`]): it has
        // its protection back; a guard on it is still opened below.
        #[cfg(feature = "diagnostics")]
        {
            observed_any |= unobserve(at, at + 1);
        }
        let is_aliased = g.alias.contains_key(&block) || g.alias_of.contains_key(&block);
        if is_aliased {
            if open(&mut g, at, at + 1) {
                faulted(&mut g, block);
                return (true, true, observed_any);
            }
            drop(g);
            if observed_any {
                return (true, false, true);
            }
            if writable(at) {
                return (true, false, false);
            }
            return (false, false, false);
        }
        if g.protected.remove(block) {
            open_unaliased_block(g, block, stripe_idx);
            return (true, true, observed_any);
        }
        drop(g);
        if observed_any {
            return (true, false, true);
        }
        if writable(at) {
            return (true, false, false);
        }
    }
    (false, false, false)
}

/// Registers the handler that takes writes to guarded blocks, once, ahead
/// of the crash reporter's.
fn install() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
        EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn on_write(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched.
        let r = unsafe { &*(*info).ExceptionRecord };
        const WRITE: usize = 1;
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            || r.NumberParameters < 2
            || r.ExceptionInformation[0] != WRITE
        {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        #[cfg(target_arch = "x86_64")]
        // SAFETY: `ContextRecord` is valid for the faulting thread.
        if crate::safecopy::is_in_place_rip(unsafe { (*(*info).ContextRecord).Rip }) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let at = r.ExceptionInformation[1];
        let _noted = crate::stall::doing(crate::stall::Doing::Handler, at as u64);
        let (handled, guard_fault, observed_fault) = try_open_guarded_inner(at);
        #[cfg(feature = "diagnostics")]
        {
            if guard_fault {
                crate::copystat::add(crate::copystat::C::GuardFaults, 1);
                *FAULTED.lock().unwrap_or_else(|e| e.into_inner()).entry(at / BLOCK).or_insert(0) += 1;
            }
            if guard_fault || observed_fault {
                // SAFETY: the system passes the faulting thread's context.
                crate::writers::fault(unsafe { (*info).ContextRecord }, at);
            }
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = (guard_fault, observed_fault);
        if handled {
            EXCEPTION_CONTINUE_EXECUTION
        } else {
            EXCEPTION_CONTINUE_SEARCH
        }
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: the handler only touches our guard state and protections.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(on_write));
        HANDLER_INSTALLED.store(true, Ordering::Release);
    });
}

/// Diagnostics, with `crate::writers::observing`: blocks of write-watched
/// memory made read-only after a refresh took them, with the protection
/// they had, only so that the first write to each is a fault whose writer
/// can be named. Nothing a copy holds depends on them.
#[cfg(feature = "diagnostics")]
static OBSERVED: Mutex<BTreeMap<usize, u32>> = Mutex::new(BTreeMap::new());

/// A refresh asked about title memory `[start, end)`: with
/// `crate::writers::observing`, its blocks that are not view memory (which
/// has its guards) are made read-only until their next write.
///
/// A write the kernel makes for the title into such a block fails, as into
/// a guarded one; the runtime's own are announced ([`writing`]), and one
/// that races a refresh on another thread can still find the block
/// read-only again.
#[cfg(feature = "diagnostics")]
pub(crate) fn observe(start: usize, end: usize) {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    if !crate::writers::observing() || start >= end {
        return;
    }
    let g = guards_read();
    let mut observed = OBSERVED.lock().unwrap_or_else(|e| e.into_inner());
    for block in start / BLOCK..end.div_ceil(BLOCK) {
        if g.protected.contains(block) || g.absent.contains(block) || g.views.contains(block) || observed.contains_key(&block) {
            continue;
        }
        wait_off_lock_open_range(block, block + 1);
        let mut old = 0;
        // SAFETY: title memory; only its protection changes.
        if unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READONLY, &mut old) } == 0 {
            continue;
        }
        if old == PAGE_READWRITE {
            observed.insert(block, old);
        } else {
            // Not plain read-write memory: as it was.
            // SAFETY: as above.
            unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, old, &mut old) };
        }
    }
}

/// Gives the blocks of `[start, end)` made read-only by [`observe`] their
/// protection back; whether any was.
#[cfg(feature = "diagnostics")]
fn unobserve(start: usize, end: usize) -> bool {
    use windows_sys::Win32::System::Memory::VirtualProtect;
    if !crate::writers::observing() {
        return false;
    }
    let mut observed = OBSERVED.lock().unwrap_or_else(|e| e.into_inner());
    let blocks: Vec<(usize, u32)> = observed.range(start / BLOCK..end.div_ceil(BLOCK)).map(|(&b, &p)| (b, p)).collect();
    for &(block, protection) in &blocks {
        observed.remove(&block);
        let mut old = 0;
        // SAFETY: title memory; only its protection changes.
        unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, protection, &mut old) };
    }
    !blocks.is_empty()
}

/// Diagnostics: guard faults taken per block since the start.
#[cfg(feature = "diagnostics")]
static FAULTED: Mutex<std::collections::BTreeMap<usize, u64>> = Mutex::new(std::collections::BTreeMap::new());

/// Whether `at` is committed memory that can be read now, or written with
/// `write` (read-only memory is another handler's: a guard's).
fn accessible(at: usize, write: bool) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_READONLY, PAGE_READWRITE,
        VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    let can = match info.Protect {
        PAGE_READWRITE | PAGE_EXECUTE_READWRITE => true,
        PAGE_READONLY | PAGE_EXECUTE_READ => !write,
        _ => false,
    };
    n != 0 && info.State == MEM_COMMIT && can
}

/// Whether `at` is committed read-write memory now.
fn writable(at: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    n != 0 && info.State == MEM_COMMIT && info.Protect == PAGE_READWRITE
}

/// Diagnostics: every call of the kernel's write watch by the page range it
/// asked about, so the calls a report counts are named: each range by the
/// host copies' spans asked in it and the creation each lies in.
#[cfg(feature = "diagnostics")]
pub(crate) mod calls {
    use std::collections::{BTreeSet, HashMap};
    use std::sync::Mutex;

    use super::PAGE;

    /// (site, first page, last page, failed) -> calls since the last report.
    static CALLS: Mutex<Option<HashMap<(u8, usize, usize, bool), u64>>> = Mutex::new(None);

    /// (first page, last page) -> the spans `(start, end)` of the host
    /// copies asked about in that range since the last report (at most
    /// [`SPANS`]), and whether others were left out.
    type Covered = HashMap<(usize, usize), (BTreeSet<(usize, usize)>, bool)>;
    static COVERED: Mutex<Option<Covered>> = Mutex::new(None);

    /// The spans kept per range.
    const SPANS: usize = 4;

    pub(super) fn note(site: u8, first: usize, last: usize, failed: bool) {
        let mut map = CALLS.lock().unwrap_or_else(|e| e.into_inner());
        *map.get_or_insert_with(HashMap::new).entry((site, first, last, failed)).or_insert(0) += 1;
    }

    /// A host copy's span `[start, end)` was asked about in the kernel call
    /// over pages `[first, last)`.
    pub(super) fn covered(first: usize, last: usize, start: usize, end: usize) {
        let mut map = COVERED.lock().unwrap_or_else(|e| e.into_inner());
        let (spans, more) = map.get_or_insert_with(HashMap::new).entry((first, last)).or_default();
        if spans.len() < SPANS || spans.contains(&(start, end)) {
            spans.insert((start, end));
        } else {
            *more = true;
        }
    }

    /// The spans `ranges` of an asking ahead, each under the page range of
    /// `ahead` (the kernel calls that asking made) that holds it.
    pub(super) fn covering(ahead: &[(usize, usize)], ranges: &[(usize, usize)]) {
        for &(start, end) in ranges {
            if start >= end {
                continue;
            }
            let (first, last) = (start / PAGE, end.div_ceil(PAGE));
            if let Some(&(a, b)) = ahead.iter().find(|&&(a, b)| a <= first && last <= b) {
                covered(a, b, start, end);
            }
        }
    }

    /// A span in words: its start and size, and the creation it lies in
    /// (`crate::bufobj::seen`: start, size, flags, what became of it, its
    /// creator), or none.
    fn span_words(start: usize, end: usize) -> String {
        let at = format!("{start:#x}+{:#x}", end - start);
        match crate::bufobj::seen::holding(start) {
            Some(d) if d.start == start && d.len == end - start => format!("{at}, the creation of {}", d.words()),
            Some(d) => format!("{at}, in the creation of {}", d.words()),
            None => format!("{at}, in no creation"),
        }
    }

    /// The ranges asked most since the last report, with where they lie and
    /// the copies asked about in them.
    pub(crate) fn report(frames: f64) {
        let Some(map) = CALLS.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
        let covered = COVERED.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let total: u64 = map.values().sum();
        let mut rows: Vec<_> = map.into_iter().collect();
        rows.sort_by_key(|&(k, n)| (std::cmp::Reverse(n), k));
        let distinct = rows.len();
        let words: Vec<String> = rows
            .iter()
            .take(16)
            .map(|&((site, first, last, failed), n)| {
                let (start, len) = (first * PAGE, (last - first) * PAGE);
                let copies = match covered.get(&(first, last)) {
                    Some((spans, more)) if !spans.is_empty() => format!(
                        "copies {}{}",
                        spans.iter().map(|&(a, b)| span_words(a, b)).collect::<Vec<_>>().join(" | "),
                        if *more { " | and others" } else { "" },
                    ),
                    _ => "no copy named".to_owned(),
                };
                format!(
                    "{:.2} a frame {start:#x}+{len:#x} {} ({}{}; {copies})",
                    n as f64 / frames,
                    if site == 0 { "in the submission's one asking" } else { "by a refresh alone" },
                    crate::regions::describe(crate::regions::base_of(start)),
                    if failed { ", refused by the kernel" } else { "" },
                )
            })
            .collect();
        tracing::debug!(
            "  write watch calls by the range asked, per frame {:.1} over {distinct} distinct ranges; the most asked: {}",
            total as f64 / frames,
            words.join("; "),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_guards() -> Guards {
        Guards {
            protected: PageBits::new(),
            clean: PageBits::new(),
            absent: PageBits::new(),
            remap_epoch: 0,
            alias: BTreeMap::new(),
            alias_of: BTreeMap::new(),
            views: PageBits::new(),
            guarded_at: BTreeMap::new(),
            hot: BTreeMap::new(),
        }
    }

    #[test]
    fn block_stripes_match_sorted_unique_locks_across_wraps() {
        const WIDTH: usize = STRIPE_BLOCKS * BLOCK;
        for first in 0..BLOCK_STRIPES {
            for count in 1..=BLOCK_STRIPES + 1 {
                let start = (first + 1) * WIDTH - 1;
                let end = (first + count) * WIDTH;
                let mut expected: Vec<_> = (first..first + count)
                    .map(|i| block_stripe(i * STRIPE_BLOCKS))
                    .collect();
                expected.sort_unstable();
                expected.dedup();
                assert!(block_stripe_indices(block_stripe_mask(start, end)).eq(expected));
            }
        }
    }

    #[test]
    fn copy_back_stripes_deduplicate_overlaps_and_skip_empty_ranges() {
        const WIDTH: usize = STRIPE_BLOCKS * BLOCK;
        let wrap = BLOCK_STRIPES * WIDTH;
        let mut spans = [
            (wrap - 1, 2),
            (0, WIDTH),
            (2 * WIDTH, WIDTH),
            (4 * WIDTH, 0),
            (usize::MAX - 1, 8),
        ];
        let original = spans;
        let mut reported = Vec::new();
        let mask = opening_stripes(&mut spans, |at, len| reported.push((at, len)));
        assert_eq!(reported, original);
        assert!(block_stripe_indices(mask).eq([0, 2, BLOCK_STRIPES - 1]));
        assert_eq!(spans[0], (wrap - 1, wrap + 1));
        assert_eq!(spans[2], (2 * WIDTH, 3 * WIDTH));
        assert_eq!(spans[3], (4 * WIDTH, 4 * WIDTH));
        assert_eq!(spans[4], (usize::MAX - 1, usize::MAX));
        assert_eq!(opening_stripes(&mut [], |_, _| unreachable!()), 0);
        let mut empty = [(usize::MAX, 1), (0, 0)];
        assert_eq!(opening_stripes(&mut empty, |_, _| {}), 0);
        assert_eq!(block_stripe_mask(1, 0), 0);
        assert_eq!(block_stripe_mask(0, usize::MAX), u64::MAX);
    }

    #[test]
    fn aliases_smallvec_maintains_sorted_unique_order() {
        let mut a = Aliases::default();
        assert!(a.is_empty());
        for blk in [30, 10, 20, 10, 5, 20, 40] {
            a.insert(blk);
        }
        assert_eq!(a.0.as_slice(), &[5, 10, 20, 30, 40]);
        a.remove(&20);
        a.remove(&999);
        assert_eq!(a.0.as_slice(), &[5, 10, 30, 40]);
        for blk in [5, 10, 30, 40] {
            a.remove(&blk);
        }
        assert!(a.is_empty());
    }

    #[test]
    fn guards_rwlock_clean_fast_path_and_off_lock_open_real_view() {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
        };
        const SIZE: usize = 3 * BLOCK;
        // SAFETY: anonymous pagefile-backed section of `SIZE` bytes, unmapped and closed below.
        let mapping = unsafe {
            CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE, 0, SIZE as u32, std::ptr::null())
        };
        assert!(!mapping.is_null());
        // SAFETY: mapping is a valid section handle of `SIZE` bytes.
        let view = unsafe { MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, SIZE) };
        let base = view.Value as usize;
        assert_ne!(base, 0);
        assert_eq!(base % BLOCK, 0);

        // 1. Initial guard arms all 3 blocks via off-lock stripe VirtualProtect.
        let first = guard(base, base + SIZE).expect("MEM_MAPPED view must be guarded");
        assert_eq!(first.len(), 3);
        assert_eq!(read_only_why(base, SIZE), 0);

        // 2. Second guard hits the shared RwLock read-only clean fast path (no dirty pages).
        let second = guard(base, base + SIZE).expect("clean view");
        assert!(second.is_empty());

        // 3. Direct write into block 1 faults into VEH -> try_open_guarded_inner -> off-lock PAGE_READWRITE.
        // SAFETY: committed mapped view; VEH handler restores PAGE_READWRITE on block 1.
        unsafe { ((base + BLOCK) as *mut u8).write_volatile(0x5A) };
        assert_eq!(read_only_why(base + BLOCK, BLOCK), 2);
        assert_eq!(read_only_why(base, BLOCK), 0);
        assert_eq!(read_only_why(base + 2 * BLOCK, BLOCK), 0);

        // 4. Re-guard reports only block 1 and re-arms it cleanly.
        let dirty = guard(base, base + SIZE).expect("re-guarded view");
        assert_eq!(dirty, vec![(base + BLOCK) / PAGE]);
        assert_eq!(read_only_why(base, SIZE), 0);

        // 5. Concurrent clean readers do not block each other under RwLock<Guards>.
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    for _ in 0..64 {
                        let got = guard(base, base + SIZE).expect("concurrent clean read");
                        assert!(got.is_empty());
                    }
                });
            }
        });

        // 6. Remap invalidation clears guard state before unmapping.
        unguarded(base, SIZE);
        assert_eq!(read_only_why(base, SIZE), 3);

        // SAFETY: unmap and close the temporary section created above.
        unsafe {
            UnmapViewOfFile(view);
            CloseHandle(mapping);
        }
    }

    #[test]
    fn an_answer_is_fresh_only_with_no_ask_once_in_flight() {
        assert!(fresh_answer(0));
        assert!(!fresh_answer(1));
        assert!(!fresh_answer(2));
    }

    /// The journal's standing asking is one for the process: the tests that
    /// make one run one at a time.
    static ASK_ONCE_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// `asked_any` and `writes_marked_into` answer as `asked` and the
    /// listing `writes` do, from the standing asking, and `None` where it does
    /// not reach; `writes_marked_into` empties and refills the caller's list.
    #[test]
    fn asked_any_and_writes_into_agree_with_the_listing_answers() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        let _one = ASK_ONCE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        const SIZE: usize = 8 << 20;
        // SAFETY: a reservation of our own, written only below and freed at the end.
        let base = unsafe {
            VirtualAlloc(std::ptr::null(), SIZE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert_ne!(base, 0);
        let (start, end) = (base, base + 3 * PAGE);
        let ranges = [(base, base + PAGE), (base + 2 * PAGE, base + 3 * PAGE)];
        // SAFETY: committed read-write memory of the reservation above.
        unsafe { ((base + 2 * PAGE + 10) as *mut u8).write_volatile(1) };
        let written_page = (base + 2 * PAGE) / PAGE;
        let marked = ask_once_begin(&ranges);
        assert!(marked, "two ranges close together are asked ahead");
        ask_once_finish(&ranges, marked);

        let (a, pages) = asked(start, end).expect("held by the standing asking");
        assert!(pages.iter().any(|&(p, _)| p == written_page));
        assert_eq!(asked_any(start, end, |p, _| p == written_page), Some(true));
        assert_eq!(asked_any(start, end, |_, w| w > a), Some(false));
        assert_eq!(asked_any(start, base + PAGE, |p, _| p == written_page), Some(false));
        // Out of the standing asking: the kernel would have to be asked.
        assert_eq!(asked_any(base + (6 << 20), base + (7 << 20), |_, _| true), None);

        let mut out = vec![(0, 0); 3];
        let mut marks = Vec::new();
        assert_eq!(writes_marked_into(start, end, Some(&mut marks), &mut out), Some(a));
        assert_eq!(out, pages);
        let mut marks_old = Vec::new();
        let (n, listed, _) = writes_fresh_marked(start, end, Some(&mut marks_old)).expect("write-watched");
        assert_eq!((n, &listed), (a, &pages));
        assert_eq!(marks, marks_old);
        let room = out.capacity();
        assert_eq!(writes_marked_into(start, end, None, &mut out), Some(a));
        assert_eq!(out, pages);
        assert_eq!(out.capacity(), room);
        ask_once_end();
        // SAFETY: the reservation above, no longer used.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    /// The race [`ask_once`] closes: a `writes_fresh` between its ahead
    /// asking and its askings of the ranges that asking left out asks the
    /// kernel under a number `n` past the ahead asking's `a`, and a page the
    /// title writes after it is noted under `a < n`. Were that answer fresh,
    /// a direct copy's watermark would move to `n` and its next pages-only
    /// update would skip the page.
    #[test]
    fn a_writes_answer_between_an_ask_onces_askings_is_not_fresh() {
        let _one = ASK_ONCE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        const SIZE: usize = 32 << 20;
        // SAFETY: a reservation of our own, written only below and freed at the end.
        let base = unsafe {
            VirtualAlloc(std::ptr::null(), SIZE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert_ne!(base, 0);
        // Two ranges close together (one ahead asking) and one lying alone,
        // which the ahead asking leaves to `ask_once`'s own askings.
        let alone = (base + (20 << 20), base + (20 << 20) + 4 * PAGE);
        let ranges = [(base, base + PAGE), (base + 2 * PAGE, base + 3 * PAGE), alone];
        let written_page = (alone.0 + PAGE) / PAGE;

        // Asked before the ask_once: fresh, and below what it notes.
        let (n0, _, fresh) = writes_fresh(alone.0, alone.1).expect("write-watched");
        assert!(fresh);
        let marked = ask_once_begin(&ranges);
        assert!(marked, "two ranges close together are asked ahead");
        let a = journal_read().ahead_asked;
        assert!(n0 < a);
        // In the gap: the kernel is asked now, but the answer is not fresh.
        let (n, _, fresh) = writes_fresh(alone.0, alone.1).expect("write-watched");
        assert!(a < n);
        assert!(!fresh, "an answer while an ask_once is in flight must not be fresh");
        // The title writes the lone range after that answer.
        // SAFETY: committed read-write memory of the reservation above.
        unsafe { ((alone.0 + PAGE) as *mut u8).write_volatile(1) };
        ask_once_finish(&ranges, marked);
        // Found by the ask_once's own asking, under `a`: past `n0`, below `n`.
        let (_, pages) = asked(alone.0, alone.1).expect("held by the standing asking");
        let w = pages.iter().find(|&&(p, _)| p == written_page).map(|&(_, w)| w);
        assert_eq!(w, Some(a));
        assert_eq!(journal_read().once_in_flight, 0);
        // An answer from the standing asking is not fresh; once it ends, an
        // asking made now is again.
        assert!(!writes_fresh(alone.0, alone.1).expect("write-watched").2);
        ask_once_end();
        assert!(writes_fresh(alone.0, alone.1).expect("write-watched").2);
        // SAFETY: the reservation above, no longer used.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn normalize_ahead_and_ahead_covers_match_page_union() {
        // Empty
        let mut ahead = Vec::new();
        normalize_ahead(&mut ahead);
        assert!(ahead.is_empty());
        assert!(!ahead_covers(&ahead, 0, 1));
        assert!(!ahead_covers(&ahead, 0, 0));

        // Unsorted, overlapping, nested, and adjacent runs normalize to disjoint sorted spans.
        let mut ahead = vec![(20, 30), (5, 10), (10, 15), (7, 12), (25, 40), (50, 55)];
        normalize_ahead(&mut ahead);
        assert_eq!(ahead, vec![(5, 15), (20, 40), (50, 55)]);

        assert!(ahead_covers(&ahead, 5, 15));
        assert!(ahead_covers(&ahead, 8, 12));
        assert!(ahead_covers(&ahead, 20, 40));
        assert!(ahead_covers(&ahead, 50, 55));
        assert!(!ahead_covers(&ahead, 4, 10));
        assert!(!ahead_covers(&ahead, 14, 16));
        assert!(!ahead_covers(&ahead, 15, 20));
        assert!(!ahead_covers(&ahead, 54, 56));
        // Explicit boundary cases: empty, reversed, spanning two adjacent runs,
        // touching an endpoint without containment, and arithmetic near usize::MAX.
        assert!(ahead_covers(&ahead, 5, 5));
        assert!(ahead_covers(&ahead, 15, 15));
        assert!(!ahead_covers(&ahead, 16, 16));
        assert!(!ahead_covers(&ahead, 0, 0));
        assert!(!ahead_covers(&ahead, 12, 8));
        assert!(!ahead_covers(&ahead, 20, 19));
        // Touching endpoints without being contained:
        assert!(!ahead_covers(&ahead, 4, 5));
        assert!(!ahead_covers(&ahead, 15, 16));
        assert!(!ahead_covers(&ahead, 4, 6));
        assert!(!ahead_covers(&ahead, 14, 16));
        assert!(!ahead_covers(&ahead, 19, 21));
        assert!(!ahead_covers(&ahead, 39, 41));
        // Spanning two adjacent runs merged by normalize_ahead ((5, 10) + (10, 15) -> (5, 15)):
        assert!(ahead_covers(&ahead, 8, 12));
        assert!(ahead_covers(&ahead, 5, 15));
        // Spanning across a 1-page gap between disjoint runs ((15, 20) gap):
        assert!(!ahead_covers(&ahead, 14, 21));

        // Arithmetic near usize::MAX:
        let max = usize::MAX;
        let mut hi = vec![(max - 20, max - 10), (max - 10, max), (max - 15, max - 5)];
        normalize_ahead(&mut hi);
        assert_eq!(hi, vec![(max - 20, max)]);
        assert!(ahead_covers(&hi, max - 20, max));
        assert!(ahead_covers(&hi, max - 1, max));
        assert!(ahead_covers(&hi, max, max));
        assert!(!ahead_covers(&hi, max - 21, max));
        assert!(!ahead_covers(&hi, max, max - 1));
        let mut hi_set = PageBits::new();
        hi_set.insert_range(max - 4, max);
        assert_eq!(first_missing(&hi_set, max - 4, max), max);
        assert_eq!(missing_runs(&hi_set, max - 4, max), Vec::new());
        hi_set.remove(max - 2);
        assert_eq!(first_missing(&hi_set, max - 4, max), max - 2);
        assert_eq!(missing_runs(&hi_set, max - 4, max), vec![(max - 2, max - 1)]);
        assert_eq!(first_missing(&hi_set, max, max), max);
        assert_eq!(missing_runs(&hi_set, max, max), Vec::new());

        // Randomized equivalence: normalize_ahead, incremental insert_ahead_run,
        // and ahead_covers vs exact page-union coverage.
        let mut seed = 0x5EED_CAFE_1234_5678u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..500 {
            let mut covered = [false; 128];
            let mut raw = Vec::new();
            let mut incremental = Vec::new();
            let count = (next() % 16) as usize;
            for _ in 0..count {
                let a = (next() % 120) as usize;
                let len = 1 + (next() % 16) as usize;
                let b = (a + len).min(128);
                raw.push((a, b));
                insert_ahead_run(&mut incremental, a, b);
                for slot in &mut covered[a..b] {
                    *slot = true;
                }
            }
            let mut norm = raw;
            normalize_ahead(&mut norm);
            assert_eq!(incremental, norm);
            for w in norm.windows(2) {
                assert!(w[0].0 < w[0].1);
                assert!(w[0].1 < w[1].0);
            }
            for _ in 0..64 {
                let a = (next() % 128) as usize;
                let b = (a + 1 + (next() % 20) as usize).min(128);
                let expected = covered[a..b].iter().all(|&c| c);
                assert_eq!(ahead_covers(&norm, a, b), expected, "norm={norm:?} query=({a},{b})");
            }
        }
    }

    #[test]
    fn ask_once_uncovered_normalizes_incrementally_and_counts_kernel_asks() {
        let p = |page: usize| page * PAGE;

        // 1. Adjacent asks merge immediately so a later query spanning their union issues 0 extra asks.
        let mut ahead = Vec::new();
        let mut asks = 0usize;
        let added = ask_once_uncovered(
            &mut ahead,
            &[(p(10), p(20)), (p(20), p(30)), (p(15), p(25))],
            |_| false,
            |_, _| {
                asks += 1;
                true
            },
        );
        assert_eq!(ahead, vec![(10, 30)]);
        assert_eq!(asks, 2);
        assert_eq!(added, vec![(10, 20), (20, 30)]);

        // 2. Partially overlapping asks merge immediately so a third range covered by their union issues 0 asks.
        let mut ahead = Vec::new();
        let mut asks = 0usize;
        let added = ask_once_uncovered(
            &mut ahead,
            &[(p(10), p(22)), (p(18), p(30)), (p(12), p(28))],
            |_| false,
            |_, _| {
                asks += 1;
                true
            },
        );
        assert_eq!(ahead, vec![(10, 30)]);
        assert_eq!(asks, 2);
        assert_eq!(added, vec![(10, 22), (18, 30)]);

        // 3. Nested, disjoint, empty, reversed, out-of-order, pre-existing ahead, and known-view ranges.
        let mut ahead = vec![(100, 110)];
        let mut asks = 0usize;
        let mut views = 0usize;
        let added = ask_once_uncovered(
            &mut ahead,
            &[
                (p(50), p(50)),       // empty -> ignored
                (p(60), p(55)),       // reversed -> ignored
                (p(102), p(108)),     // nested inside pre-existing ahead -> 0 asks
                (p(40), p(50)),       // out-of-order disjoint -> ask #1
                (p(42), p(48)),       // nested inside newly added (40, 50) -> 0 asks
                (p(10), p(20)),       // out-of-order before (40, 50) -> ask #2
                (p(70), p(75)),       // known view -> skipped without ask
                (p(110), p(120)),     // adjacent to pre-existing (100, 110) -> ask #3, merges to (100, 120)
                (p(105), p(115)),     // spans pre-existing + newly added -> covered, 0 asks
                (p(200), p(210)),     // failed kernel ask -> not added
            ],
            |first| {
                if first == 70 {
                    views += 1;
                    true
                } else {
                    false
                }
            },
            |first, _last| {
                asks += 1;
                first != 200
            },
        );
        assert_eq!(ahead, vec![(10, 20), (40, 50), (100, 120)]);
        assert_eq!(views, 1);
        assert_eq!(asks, 4); // (40,50), (10,20), (110,120), failed (200,210)
        assert_eq!(added, vec![(40, 50), (10, 20), (110, 120)]);

        // 4. Address arithmetic near usize::MAX (div_ceil(PAGE) must not overflow).
        let mut ahead = Vec::new();
        let mut asks = 0usize;
        let top_start = usize::MAX - 2 * PAGE + 1;
        let added = ask_once_uncovered(
            &mut ahead,
            &[(top_start, usize::MAX)],
            |_| false,
            |_, _| {
                asks += 1;
                true
            },
        );
        assert_eq!(asks, 1);
        let expected_pair = (top_start / PAGE, usize::MAX.div_ceil(PAGE));
        assert_eq!(ahead, vec![expected_pair]);
        assert_eq!(added, vec![expected_pair]);
        assert!(ahead_covers(&ahead, expected_pair.0, expected_pair.1));
    }

    #[test]
    fn first_missing_and_missing_runs_match_reference() {
        let mut full = PageBits::new();
        full.insert_range(100, 200);
        assert_eq!(first_missing(&full, 100, 200), 200);
        let runs = missing_runs(&full, 100, 200);
        assert!(runs.is_empty());
        // All-clean fast path must perform zero heap allocation.
        assert_eq!(runs.capacity(), 0);

        // Empty or inverted ranges.
        assert_eq!(first_missing(&full, 150, 150), 150);
        assert_eq!(first_missing(&full, 160, 150), 150);
        assert_eq!(missing_runs(&full, 150, 150).capacity(), 0);
        assert_eq!(missing_runs(&full, 160, 150).capacity(), 0);

        // Randomized equivalence against element-by-element scan.
        let mut seed = 0xDEAD_BEEF_9876_5432u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..500 {
            let mut set = PageBits::new();
            let density = (next() % 101) as usize;
            for b in 0..128usize {
                if ((next() % 100) as usize) < density {
                    set.insert(b);
                }
            }
            let first = (next() % 128) as usize;
            let last = first + (next() % (129 - first) as u64) as usize;
            let expected_first = (first..last).find(|&b| !set.contains(b)).unwrap_or(last);
            assert_eq!(first_missing(&set, first, last), expected_first);

            let runs = missing_runs(&set, first, last);
            let mut expanded = Vec::new();
            for &(a, b) in &runs {
                assert!(a < b);
                expanded.extend(a..b);
            }
            for w in runs.windows(2) {
                assert!(w[0].1 < w[1].0, "runs must be non-adjacent: {runs:?}");
            }
            let expected_missing: Vec<usize> = (first..last).filter(|&b| !set.contains(b)).collect();
            assert_eq!(expanded, expected_missing);
            if expected_missing.is_empty() {
                assert_eq!(runs.capacity(), 0);
            }
        }
    }

    #[test]
    fn open_into_single_block_and_multi_block_match() {
        let mut g = empty_guards();
        // Empty guards -> fast false, no pushes.
        let mut to_open = Vec::new();
        assert!(!open_into(&mut g, 4 * BLOCK, 5 * BLOCK, &mut to_open));
        assert!(to_open.is_empty());

        // Single-block hit (no aliases).
        g.protected.insert_range(4, 7);
        g.clean.insert_range(4, 7);
        assert!(open_into(&mut g, 5 * BLOCK + 128, 5 * BLOCK + 129, &mut to_open));
        assert_eq!(to_open, vec![5]);
        assert!(!g.protected.contains(5));
        assert!(!g.clean.contains(5));
        assert!(g.protected.contains(4) && g.protected.contains(6));

        // Single-block miss (already opened).
        to_open.clear();
        assert!(!open_into(&mut g, 5 * BLOCK, 5 * BLOCK + 1, &mut to_open));
        assert!(to_open.is_empty());

        // Alias-block write opens the shown guarded block even if alias itself is also protected
        // (protected alias skips VirtualProtect in release_aliases so this is pure state test).
        g.protected.insert(10);
        g.clean.insert(10);
        g.protected.insert(20);
        g.clean.insert(20);
        g.alias.entry(20).or_default().insert(10);
        g.alias_of.entry(10).or_default().insert(20);
        to_open.clear();
        assert!(open_into(&mut g, 20 * BLOCK, 20 * BLOCK + 1, &mut to_open));
        assert!(to_open.contains(&20));
        assert!(to_open.contains(&10));
        assert!(!g.protected.contains(10));
        assert!(!g.protected.contains(20));
        assert!(g.alias.is_empty());
        assert!(g.alias_of.is_empty());
    }

    #[test]
    #[ignore = "manual release benchmark"]
    fn benchmark_watch_clean_guard_and_ahead_bsearch() {
        use std::collections::BTreeSet;
        use std::hint::black_box;
        use std::time::Instant;

        // 1. Clean & sparse-dirty 174 MiB view heap (2,784 x 64 KiB blocks).
        const BLOCKS: usize = 2_784;
        const ITERS_GUARD: usize = 20_000;
        let clean_all_bt: BTreeSet<usize> = (0..BLOCKS).collect();
        let mut clean_sparse_bt = clean_all_bt.clone();
        clean_sparse_bt.remove(&10);
        clean_sparse_bt.remove(&1_392);
        clean_sparse_bt.remove(&2_780);
        let mut clean_all = PageBits::new();
        clean_all.insert_range(0, BLOCKS);
        let mut clean_sparse = PageBits::new();
        clean_sparse.insert_range(0, BLOCKS);
        clean_sparse.remove(10);
        clean_sparse.remove(1_392);
        clean_sparse.remove(2_780);

        let old_guard_scan = |set: &BTreeSet<usize>| -> usize {
            let clean: Vec<usize> = set.range(0..BLOCKS).copied().collect();
            let mut next_clean = 0;
            let mut dirty = 0usize;
            for block in 0..=BLOCKS {
                while next_clean < clean.len() && clean[next_clean] < block {
                    next_clean += 1;
                }
                let is_clean = next_clean < clean.len() && clean[next_clean] == block;
                if block < BLOCKS && !is_clean {
                    dirty += 1;
                }
            }
            dirty
        };

        let t0 = Instant::now();
        let mut old_clean_sum = 0usize;
        for _ in 0..ITERS_GUARD {
            old_clean_sum += old_guard_scan(black_box(&clean_all_bt));
        }
        let old_clean_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        let mut new_clean_sum = 0usize;
        for _ in 0..ITERS_GUARD {
            let runs = missing_runs(black_box(&clean_all), 0, BLOCKS);
            new_clean_sum += runs.len();
        }
        let new_clean_ms = t1.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(old_clean_sum, 0);
        assert_eq!(new_clean_sum, 0);

        let t2 = Instant::now();
        let mut old_sparse_sum = 0usize;
        for _ in 0..ITERS_GUARD {
            old_sparse_sum += old_guard_scan(black_box(&clean_sparse_bt));
        }
        let old_sparse_ms = t2.elapsed().as_secs_f64() * 1000.0;

        let t3 = Instant::now();
        let mut new_sparse_sum = 0usize;
        for _ in 0..ITERS_GUARD {
            let runs = missing_runs(black_box(&clean_sparse), 0, BLOCKS);
            for (a, b) in runs {
                new_sparse_sum += b - a;
            }
        }
        let new_sparse_ms = t3.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(old_sparse_sum, new_sparse_sum);

        // 2. ahead_covers binary search vs linear scan over 256 runs.
        let mut ahead: Vec<(usize, usize)> = (0..256).map(|i| (i * 100, i * 100 + 80)).collect();
        normalize_ahead(&mut ahead);
        let queries: Vec<(usize, usize)> = (0..1024)
            .map(|i| {
                let run = (i * 37) % 256;
                if i % 5 == 0 {
                    (run * 100 + 85, run * 100 + 90) // miss
                } else {
                    (run * 100 + 10, run * 100 + 40) // hit
                }
            })
            .collect();
        const ROUNDS: usize = 4_000;

        let t4 = Instant::now();
        let mut old_hits = 0usize;
        for _ in 0..ROUNDS {
            for &(first, last) in &queries {
                if black_box(&ahead).iter().any(|&(a, b)| a <= first && last <= b) {
                    old_hits += 1;
                }
            }
        }
        let old_ahead_ms = t4.elapsed().as_secs_f64() * 1000.0;

        let t5 = Instant::now();
        let mut new_hits = 0usize;
        for _ in 0..ROUNDS {
            for &(first, last) in &queries {
                if ahead_covers(black_box(&ahead), first, last) {
                    new_hits += 1;
                }
            }
        }
        let new_ahead_ms = t5.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(old_hits, new_hits);

        println!(
            "watch all-clean guard (2784 blks x {ITERS_GUARD}): old={old_clean_ms:.2} ms -> new={new_clean_ms:.2} ms ({:.2}x)",
            old_clean_ms / new_clean_ms
        );
        println!(
            "watch sparse-dirty guard (3/2784 dirty x {ITERS_GUARD}): old={old_sparse_ms:.2} ms -> new={new_sparse_ms:.2} ms ({:.2}x)",
            old_sparse_ms / new_sparse_ms
        );
        println!(
            "watch ahead lookup (256 runs x {} queries): old={old_ahead_ms:.2} ms -> new={new_ahead_ms:.2} ms ({:.2}x)",
            ROUNDS * queries.len(),
            old_ahead_ms / new_ahead_ms
        );
    }

    #[test]
    fn lock_free_reading_slots_enforce_strict_mutual_exclusion_with_remaps() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

        const BASE: usize = 0x7000_0000;
        const LEN: usize = 0x10_0000;
        let stop = AtomicBool::new(false);
        let active_readers = AtomicUsize::new(0);
        let active_remappers = AtomicUsize::new(0);
        let violations = AtomicUsize::new(0);

        // Verify reentrant nested read falls back cleanly without clobbering outer fast slot.
        {
            let outer = title_memory_reading_now(BASE, 4096).expect("outer fast read");
            let inner = title_memory_reading_now(BASE + 4096, 4096).expect("nested slow read");
            drop(inner);
            drop(outer);
        }

        std::thread::scope(|s| {
            // 6 reader threads pounding both title_memory_reading_now and title_memory_reading.
            for tid in 0..6usize {
                let stop = &stop;
                let active_readers = &active_readers;
                let active_remappers = &active_remappers;
                let violations = &violations;
                s.spawn(move || {
                    let mut i = 0usize;
                    while !stop.load(SeqCst) {
                        let off = ((i.wrapping_mul(4096) + tid * 8192) % (LEN - 4096)) & !4095;
                        let guard = if i & 3 == 0 {
                            Some(title_memory_reading(BASE + off, 4096))
                        } else {
                            title_memory_reading_now(BASE + off, 4096)
                        };
                        if let Some(_g) = guard {
                            active_readers.fetch_add(1, SeqCst);
                            if active_remappers.load(SeqCst) != 0 {
                                violations.fetch_add(1, SeqCst);
                            }
                            std::hint::spin_loop();
                            if active_remappers.load(SeqCst) != 0 {
                                violations.fetch_add(1, SeqCst);
                            }
                            active_readers.fetch_sub(1, SeqCst);
                        }
                        i += 1;
                    }
                });
            }
            // 2 remapper threads covering the entire [BASE, BASE + LEN) range.
            for _ in 0..2 {
                let active_readers = &active_readers;
                let active_remappers = &active_remappers;
                let violations = &violations;
                s.spawn(move || {
                    for _ in 0..400 {
                        let _remap = title_memory_remapping(BASE, LEN);
                        active_remappers.fetch_add(1, SeqCst);
                        if active_readers.load(SeqCst) != 0 {
                            violations.fetch_add(1, SeqCst);
                        }
                        std::hint::spin_loop();
                        if active_readers.load(SeqCst) != 0 {
                            violations.fetch_add(1, SeqCst);
                        }
                        active_remappers.fetch_sub(1, SeqCst);
                    }
                });
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
            stop.store(true, SeqCst);
        });

        assert_eq!(violations.load(SeqCst), 0, "reader and overlapping remapper overlapped!");
        assert_eq!(ACTIVE_CHANGES.0.load(SeqCst), 0);
        assert!(READER_SLOTS_TABLE.iter().all(|r| r.active.load(SeqCst) == 0));
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_reading_now_lockfree_vs_mutex() {
        use std::sync::Barrier;
        use std::time::Instant;

        const THREADS: usize = 6;
        const ITERS: usize = 1_000_000;

        // Baseline: locking SPANS mutex twice per read (old title_memory_reading_now).
        let run_mutex = || -> f64 {
            let barrier = Barrier::new(THREADS);
            let t0 = Instant::now();
            std::thread::scope(|s| {
                for tid in 0..THREADS {
                    let b = &barrier;
                    s.spawn(move || {
                        let at = 0x1000_0000 + tid * 0x10_0000;
                        b.wait();
                        for _ in 0..ITERS {
                            let guard = {
                                let mut sp = spans();
                                if sp.changes.iter().any(|c| meet(c.1, c.2, at, at + 4096)) {
                                    None
                                } else {
                                    Some(sp.read(at, at + 4096))
                                }
                            };
                            std::hint::black_box(&guard);
                            drop(guard);
                        }
                    });
                }
            });
            t0.elapsed().as_secs_f64() * 1e3
        };

        // New: lock-free per-thread ReaderSlot + ACTIVE_CHANGES handshake.
        let run_fast = || -> f64 {
            let barrier = Barrier::new(THREADS);
            let t0 = Instant::now();
            std::thread::scope(|s| {
                for tid in 0..THREADS {
                    let b = &barrier;
                    s.spawn(move || {
                        let at = 0x1000_0000 + tid * 0x10_0000;
                        b.wait();
                        for _ in 0..ITERS {
                            let guard = title_memory_reading_now(at, 4096);
                            std::hint::black_box(&guard);
                            drop(guard);
                        }
                    });
                }
            });
            t0.elapsed().as_secs_f64() * 1e3
        };

        let mutex_ms = run_mutex();
        let fast_ms = run_fast();
        eprintln!(
            "6-thread title_memory_reading_now ({ITERS} reads/thread): mutex={mutex_ms:.1} ms | \
             lock-free={fast_ms:.1} ms ({:.2}x)",
            mutex_ms / fast_ms
        );
    }
}
