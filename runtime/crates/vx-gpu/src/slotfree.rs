//! The title's view slots go back to its pool only when no list in flight
//! can name them, and their host slots keep what they showed until then.
//!
//! The title gives a view slot back with `desc_view_pool_free`, a lock-free
//! push onto a list that is last in, first out, with no frame count and no
//! fence: the slot freed last is the next one handed out.
//! Two of its paths free a slot
//! while frames in flight still pick it by the index in their data (a
//! material's parameter change, the mip record's release): lists recorded
//! before the free, and for the mip record's release lists of the frame
//! being recorded at the free, recorded after it, carry the index (the same
//! section). On the console that shows nothing: at most one frame is in
//! flight, and a slot handed out again names nothing until its texture's
//! reads are complete, then complete memory. Here the slot's next view is of
//! a host texture whose bytes are copied in at the next submission, and a
//! list sent before reads the texture's piece of the heap as it was left.
//!
//! So the push waits: [`defer`] (from the detour of `desc_view_pool_free`,
//! on the title's thread) queues the slot, and it is pushed ([`send`], and
//! at each later free) when [`FRAMES`] frames have begun since and every
//! submission started by then has finished (with [`two_phase`], the default:
//! [`FRAMES_TWO_PHASE`] frames, and the submission that took the stamp).
//! The frames counted are the
//! title's submit thread's (`crate::frame::current`: the frame-begin items it
//! has processed), not its render thread's, and a frame's lists are all
//! submitted once the submit thread begins the next frame. While the render
//! thread records frame M, the last frame whose lists can name the slot is
//! M, and the count is M-2 at least: the render thread waits for the present
//! before the last, no more.
//! Once it has recorded M, that last frame is M+1, which the update thread
//! builds then and whose draw data may name the slot, and the count is M-1
//! at least. Either way the count rises by three before every such list is
//! submitted. Until the
//! push no view can be written in the slot: the pool does not have it. The
//! layer's own state is as before: the detour tells it at the title's call
//! that the slot is freed (`crate::descriptor` `view_slot_freeing`,
//! `view_slot_freed`), and its record reads as no view from then
//! ([`defer`] clears the word the push will overwrite with the list's link;
//! no title code reads a freed slot's record).
//!
//! The same wait keeps the host slot: a slot freed while it showed a texture
//! of `crate::texevents`' registry keeps showing it while the slot waits here
//! (`crate::texevents::freed_held`), for the lists above, which may run up to
//! the push. Just before the push [`send`] ends that hold, and the host slot
//! is made from its record, null (`crate::texevents::slot_returning`): after
//! the push the pool may give the slot to a view on any thread at once, and
//! that view's making must find the hold over. So no record is ever written
//! in a slot whose hold stands, and one clock, this module's, ends both.
//!
//! The pool has no count of its own and `desc_view_pool_alloc` returns 0
//! from an empty list, untested by its callers. More than [`LIMIT`] slots
//! waiting ([`LIMIT_TWO_PHASE`] with [`two_phase`]) is taken as a fault of
//! this module's: the oldest are pushed
//! early, their holds ended first all the same, counted and said once.
//!
//! What the push calls is the title's function as it was, which is a
//! compare-and-exchange loop on the pool's globals and may run on any
//! thread.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::{Acquire, Relaxed, Release}};

/// Frames the submit thread must have begun since a free before its stamp
/// is taken (module comment), with [`two_phase`] off: the count rises by
/// three before every list that can name the slot is submitted.
const FRAMES: u64 = 3;

/// The same with [`two_phase`] on: one frame more, for a list held
/// detached, or sent ahead (`VICTORYX_SUBMIT_AHEAD`), past its frame. About
/// 2,800 slots more wait, of a pool of 327,680.
const FRAMES_TWO_PHASE: u64 = 4;

/// Slots waiting at most, with [`two_phase`] off (as before). The pool
/// holds 327,680; a driven run frees up to some 2,800 a frame, so some
/// 11,000 wait normally. Past it the oldest go back early, so that the
/// pool, whose empty list hands out slot 0 to callers that do not test for
/// it, never runs dry: a valve for a fault of this module's, said once.
const LIMIT: usize = 65_536;

/// The same with [`two_phase`] on: higher, so the frame more of waiting
/// (some 2,800 slots) and a burst of frees at an area change stay well
/// clear of the valve, which gives slots back before their lists are done.
/// Not higher: the valve must still fire while the pool has slots to hand
/// out, and what the title holds live at once is not measured; this leaves
/// 196,608 for it, where 65,536 left 262,144 (200,000 would leave only
/// 127,680, which nothing shows is enough).
const LIMIT_TWO_PHASE: usize = 131_072;

/// The valve in force: [`LIMIT_TWO_PHASE`] with [`two_phase`], else
/// [`LIMIT`].
fn limit() -> usize {
    if two_phase() { LIMIT_TWO_PHASE } else { LIMIT }
}

/// `VICTORYX_SLOT_TWO_PHASE` (default on; `0` the stamp as before): a
/// freed slot's stamp is the submission about to start, taken only by the
/// submission ([`send`], just before it counts as started), after
/// [`FRAMES_TWO_PHASE`] frames. Before, a free on a title thread ([`defer`])
/// also stamped, with the last submission started by any thread: a list
/// recorded before the free but sent after that submission could still
/// name the slot once its stamp had finished. Reuse only comes later, never
/// earlier. Ported from skuza-oss/vodka 8df4d24 (GPL-3.0-or-later), after
/// recompdev/tequila 49973e7.
fn two_phase() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let off = matches!(
            vx_core::switch::word("VICTORYX_SLOT_TWO_PHASE", &["0", "1", "off", "on"]),
            Some("0" | "off")
        );
        if off {
            tracing::info!("freed view slots: stamped by any free with the last submission started (VICTORYX_SLOT_TWO_PHASE=0)");
        }
        !off
    })
}

struct Waiting {
    slot: u64,
    /// The frame of the free.
    frame: u64,
    /// The submission to wait for, taken once enough frames had begun since
    /// the free ([`Queue::stamp`]); 0 until then.
    stamp: u64,
}

struct Queue {
    entries: VecDeque<Waiting>,
    /// Length of the stamped prefix `entries[0..stamped]` whose entries all
    /// have `stamp != 0`; every entry at `stamped..` still has `stamp == 0`.
    /// Advancing this cursor avoids rescanning thousands of already-stamped
    /// entries on every `defer` / `send`.
    stamped: usize,
}

impl Queue {
    const fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            stamped: 0,
        }
    }

    fn push(&mut self, slot: u64, frame: u64) {
        self.entries.push_back(Waiting { slot, frame, stamp: 0 });
    }

    /// Stamps the entries, from `self.stamped` on, freed `frames` or more
    /// frames before `frame`, with submission `stamp` (at least 1).
    fn stamp(&mut self, frame: u64, frames: u64, stamp: u64) {
        // Oldest first, so the frames and the stamps rise along the queue.
        let stamp = stamp.max(1);
        while let Some(w) = self.entries.get_mut(self.stamped) {
            if frame < w.frame.saturating_add(frames) {
                break;
            }
            w.stamp = stamp;
            self.stamped += 1;
        }
    }

    /// Drains the entries whose wait is over: stamped with a submission
    /// `finished` covers (or, past `limit` waiting, the oldest). The slots,
    /// those given back early, and the frames they waited in all.
    fn take_ready(&mut self, frame: u64, finished: u64, limit: usize) -> (Vec<u64>, u64, u64) {
        if self.entries.is_empty() {
            return (Vec::new(), 0, 0);
        }
        let mut ready = Vec::new();
        let mut early = 0u64;
        let mut waited_frames = 0u64;
        while let Some(w) = self.entries.front() {
            let over = self.entries.len() > limit;
            if !over && (w.stamp == 0 || finished < w.stamp) {
                break;
            }
            let was_stamped = w.stamp != 0;
            early += u64::from(over && (!was_stamped || finished < w.stamp));
            waited_frames += frame.saturating_sub(w.frame);
            ready.push(w.slot);
            self.entries.pop_front();
            if was_stamped {
                self.stamped -= 1;
            }
        }
        (ready, early, waited_frames)
    }
}

#[repr(align(64))]
struct Aligned<T>(T);

impl<T> std::ops::Deref for Aligned<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        &self.0
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
/// Lock-free mirror of `!QUEUE.entries.is_empty()` so [`send`] skips locking
/// `QUEUE` when idle. Isolated on its own cache line away from [`FRAME`].
static HAS_WAITING: Aligned<AtomicBool> = Aligned(AtomicBool::new(false));

/// `desc_view_pool_free` as it was (`apps/victory` `hooks`), as an address;
/// 0 until the detour is placed. Write-once, isolated from hot counters.
static PUSH: Aligned<AtomicUsize> = Aligned(AtomicUsize::new(0));

const DEFERRED: usize = 0;
const PUSHED: usize = 1;
const EARLY: usize = 2;
const WAITED_FRAMES: usize = 3;
/// Host slots made null while their slot waits here: of texture and other
/// views (must be 0: `crate::texevents::freed_held` keeps a registry
/// texture's), of buffer views (the draws' pass over the buffer views picked
/// by index, `crate::draw`, looks at a freed one again and makes it null).
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
const NULLED_WAITING: usize = 4;
const COUNTS: usize = 6;
static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
static MOST: AtomicU64 = AtomicU64::new(0);
static EARLY_SAID: AtomicU64 = AtomicU64::new(0);
/// Freed slots held until their in-flight submissions finish.
static WAITING: Mutex<Option<std::collections::HashSet<u64>>> = Mutex::new(None);
static WAITING_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Whether the slot at `slot` (its record's address) waits here for its push.
#[allow(dead_code)]
pub(crate) fn waits(slot: u64) -> bool {
    WAITING_COUNT.load(Acquire) != 0
        && WAITING.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|w| w.contains(&slot))
}

/// The detour is placed: `push` is `desc_view_pool_free` as it was.
pub fn placed(push: usize) {
    PUSH.store(push, Relaxed);
}

/// Whether frees are held back from the title's pool: the detour is
/// placed. Until then no free is held, and no host slot is kept for one
/// (`crate::descriptor::view_slot_freeing`).
/// Ported from `larpcity/larp#6652` (GPL-3.0-or-later).
pub(crate) fn active() -> bool {
    PUSH.load(Relaxed) != 0
}

/// The title freed the view slot at `slot` (its record's address), and the
/// layer has been told: the record reads as no view from here on, and the
/// slot goes back to the title's pool when no list in flight can name it
/// (module comment). The slots that can go back now do.
pub fn defer(slot: u64) {
    // Publish the hold before the title's slot record is cleared.
    {
        let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
        if waiting.get_or_insert_with(Default::default).insert(slot) {
            WAITING_COUNT.fetch_add(1, Release);
        }
    }
    // A write of the record, counted as the layer's writes are
    // (`crate::descriptor::writing`).
    {
        let _writing = crate::descriptor::writing(slot);
        // SAFETY: the slot's record, which the title gave up with this call
        // and which no thread writes until the pool hands the slot out
        // again; the push writes this word.
        unsafe { (slot as *mut u32).write_unaligned(0) };
    }
    FRAME[DEFERRED].fetch_add(1, Relaxed);
    let push = PUSH.load(Relaxed);
    let (ready, early, waited_frames) = {
        let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        let frame = crate::frame::current();
        q.push(slot, frame);
        MOST.fetch_max(q.entries.len() as u64, Relaxed);
        let out = if push != 0 {
            // With [`two_phase`] a free only drains: the stamp is the
            // submission's to take.
            if !two_phase() {
                q.stamp(frame, FRAMES, crate::host::started());
            }
            q.take_ready(frame, crate::host::finished(), limit())
        } else {
            (Vec::new(), 0, 0)
        };
        HAS_WAITING.store(!q.entries.is_empty(), Release);
        out
    };
    if push != 0 {
        finish_send(push, ready, early, waited_frames);
    }
}

/// Stamps the slots that waited their frames (with [`two_phase`] only here,
/// with the submission about to start) and pushes those whose wait is over
/// (module comment), each after the
/// layer's hold on its host slot is ended; from [`defer`] and once a
/// submission (`Host::submit`). The holds are ended outside the queue's
/// lock: ending one takes the registry's lock and makes the host slot.
pub(crate) fn send() {
    let push = PUSH.load(Relaxed);
    if push == 0 || !HAS_WAITING.load(Acquire) {
        return;
    }
    let (ready, early, waited_frames) = {
        let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if q.entries.is_empty() {
            HAS_WAITING.store(false, Release);
            return;
        }
        let frame = crate::frame::current();
        let started = crate::host::started();
        if two_phase() {
            // Called by the submission, under the submission lock, just
            // before it counts as started: the one after the last started
            // is this one, the last that can hold a list naming the slot.
            q.stamp(frame, FRAMES_TWO_PHASE, started + 1);
        } else {
            q.stamp(frame, FRAMES, started);
        }
        let out = q.take_ready(frame, crate::host::finished(), limit());
        if q.entries.is_empty() {
            HAS_WAITING.store(false, Release);
        }
        out
    };
    finish_send(push, ready, early, waited_frames);
}

fn finish_send(push: usize, ready: Vec<u64>, early: u64, waited_frames: u64) {
    if waited_frames > 0 {
        FRAME[WAITED_FRAMES].fetch_add(waited_frames, Relaxed);
    }
    if early > 0 {
        FRAME[EARLY].fetch_add(early, Relaxed);
        if EARLY_SAID.swap(1, Relaxed) == 0 {
            tracing::warn!(
                "freed view slots: more than {} wait to go back to the title's pool; the oldest go back before \
                 their lists have finished (said once; counted in the periodic line)",
                limit()
            );
        }
    }
    if ready.is_empty() {
        return;
    }
    FRAME[PUSHED].fetch_add(ready.len() as u64, Relaxed);
    if let Some(w) = WAITING.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        let removed = ready.iter().filter(|&&slot| w.remove(&slot)).count();
        if removed != 0 {
            WAITING_COUNT.fetch_sub(removed, Release);
        }
    }
    // SAFETY: `desc_view_pool_free(slot)` as it was, for a slot the title
    // freed and nothing has taken since; a compare-and-exchange loop on the
    // pool's list, on any thread.
    let push: extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(push) };
    for slot in ready {
        // Before the push: once the pool has the slot, a view written there
        // on another thread is made at once and must find no hold.
        crate::texevents::slot_returning(slot);
        crate::descriptor::view_slot_returning(slot);
        push(slot);
    }
}

/// Diagnostics: the host slot of the title slot at `handle` was made null;
/// `buffer`: it held a buffer view. Counted if the slot waits here; of
/// texture and other views, counted by `what` it showed (the texture's
/// description) for the periodic line, and the first [`SAID`] since the
/// start or the title's last frame reset ([`frame_reset`]) said with `how`
/// (who made it null). What it showed, if it was so counted.
#[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
pub(crate) fn nulled(handle: u64, buffer: bool, what: impl FnOnce() -> String, how: impl FnOnce() -> String) -> Option<String> {
    #[cfg(feature = "diagnostics")]
    if PUSH.load(Relaxed) != 0 && waits(handle) {
        FRAME[NULLED_WAITING + usize::from(buffer)].fetch_add(1, Relaxed);
        if !buffer {
            let what = what();
            if NULLED_SAID.fetch_add(1, Relaxed) < SAID {
                tracing::trace!(
                    "freed view slots: the host slot of {handle:#x} made null while the slot is held back: it showed \
                     {what}; {} (frame {})",
                    how(),
                    crate::frame::current()
                );
            }
            *NULLED_BY.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).entry(what.clone()).or_insert(0) += 1;
            return Some(what);
        }
    }
    None
}

/// The title's frame reset begins (`crate::dlss::resetting`): diagnostics
/// builds say the next [`SAID`] nulls of [`nulled`] again, those of what the
/// reset releases.
pub(crate) fn frame_reset() {
    #[cfg(feature = "diagnostics")]
    {
        NULLED_SAID.store(0, Relaxed);
        tracing::debug!("freed view slots: the title's frame reset begins (frame {})", crate::frame::current());
    }
}

/// The nulls [`nulled`] says at most, from the start and from each frame
/// reset.
#[cfg(feature = "diagnostics")]
const SAID: u64 = 200;
#[cfg(feature = "diagnostics")]
static NULLED_SAID: AtomicU64 = AtomicU64::new(0);
/// Since the last line: the nulls [`nulled`] counted of texture and other
/// views, by what the slot showed.
#[cfg(feature = "diagnostics")]
static NULLED_BY: Mutex<Option<std::collections::HashMap<String, u64>>> = Mutex::new(None);

/// The periodic line (diagnostics builds): per frame, the frees held back
/// and the slots pushed, how long they waited, those pushed early for the
/// limit (must be 0), and the host slots made null while they waited
/// ([`nulled`]), then those of texture and other views by what they showed.
pub(crate) fn line(frames: f64) {
    #[cfg(feature = "diagnostics")]
    {
        let c: [f64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed) as f64);
        let waiting = QUEUE.lock().unwrap_or_else(|e| e.into_inner()).entries.len();
        if c[DEFERRED] > 0.0 || waiting > 0 {
            tracing::debug!(
                "freed view slots per frame: {:.1} held back from the title's pool, {:.1} given back (after {:.1} frames \
                 on average), {:.2} given back early for the limit of {} waiting (expected 0); host slots made \
                 null while their slot was held back: of texture and other views {:.2} (expected 0), of buffer views \
                 {:.2} (expected 0 but after a replaced alias pool); now {waiting} wait, the most since the start {}",
                c[DEFERRED] / frames,
                c[PUSHED] / frames,
                if c[PUSHED] > 0.0 { c[WAITED_FRAMES] / c[PUSHED] } else { 0.0 },
                c[EARLY] / frames,
                limit(),
                c[NULLED_WAITING] / frames,
                c[NULLED_WAITING + 1] / frames,
                MOST.load(Relaxed),
            );
        }
        let by = NULLED_BY.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        if !by.is_empty() {
            let mut by: Vec<(String, u64)> = by.into_iter().collect();
            by.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let kinds = by.len();
            let most: Vec<String> = by.iter().take(16).map(|(what, n)| format!("{n} of {what}")).collect();
            tracing::debug!(
                "freed view slots: host slots of texture and other views made null while held back since the last \
                 line, by what they showed ({kinds} kinds, the 16 most): {}",
                most.join("; ")
            );
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = frames;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The stamp and drain of a free or a submission with
    /// `VICTORYX_SLOT_TWO_PHASE=0`.
    fn both(q: &mut Queue, frame: u64, started: u64, finished: u64) -> (Vec<u64>, u64, u64) {
        q.stamp(frame, FRAMES, started);
        q.take_ready(frame, finished, LIMIT)
    }

    /// The valve: with `VICTORYX_SLOT_TWO_PHASE=0` the limit is the one of
    /// before, and on, it leaves well over half the pool for the slots the
    /// title holds live.
    #[test]
    fn the_valve_is_as_before_off_and_leaves_most_of_the_pool_on() {
        const POOL: usize = 327_680;
        assert_eq!(LIMIT, 65_536);
        const { assert!(LIMIT_TWO_PHASE > LIMIT) };
        const { assert!(POOL - LIMIT_TWO_PHASE > POOL / 2) };
        // Past the limit, unstamped slots go back early, oldest first.
        let mut q = Queue::new();
        for i in 0..(LIMIT_TWO_PHASE as u64 + 3) {
            q.push(0x1000 + i * 0x20, 1);
        }
        let (ready, early, _) = q.take_ready(1, 0, LIMIT_TWO_PHASE);
        assert_eq!((ready.len(), early), (3, 3));
        assert_eq!(ready[0], 0x1000);
        assert_eq!(q.entries.len(), LIMIT_TWO_PHASE);
        // The same queue under the lower limit sheds down to it.
        let (ready, early, _) = q.take_ready(1, 0, LIMIT);
        assert_eq!((ready.len() as u64, early), ((LIMIT_TWO_PHASE - LIMIT) as u64, (LIMIT_TWO_PHASE - LIMIT) as u64));
        assert_eq!(q.entries.len(), LIMIT);
    }

    /// Two-phase: a free's drain stamps nothing, however many frames pass;
    /// the submission stamps with itself (the one after the last started),
    /// so the slot waits for that submission, not only the one before.
    #[test]
    fn two_phase_waits_for_the_submission_that_stamped() {
        let mut q = Queue::new();
        q.push(0x100, 10);
        // A free 20 frames later: drains only, and nothing is stamped.
        assert_eq!(q.take_ready(30, u64::MAX, LIMIT_TWO_PHASE).0, Vec::<u64>::new());
        assert_eq!(q.stamped, 0);
        // A submission three frames after the free: too early.
        q.stamp(13, FRAMES_TWO_PHASE, 6);
        assert_eq!(q.stamped, 0);
        // Four frames after: submission 6 (5 started) is the stamp.
        q.stamp(14, FRAMES_TWO_PHASE, 6);
        assert_eq!(q.entries[0].stamp, 6);
        // Submission 5 finished is not enough.
        assert_eq!(q.take_ready(14, 5, LIMIT_TWO_PHASE).0, Vec::<u64>::new());
        assert_eq!(q.take_ready(15, 6, LIMIT_TWO_PHASE), (vec![0x100], 0, 5));
        assert_eq!(q.stamped, 0);
        assert!(q.entries.is_empty());
    }

    /// A later stamp leaves an earlier one: the queue's stamps rise.
    #[test]
    fn stamps_are_taken_once_and_rise_along_the_queue() {
        let mut q = Queue::new();
        q.push(0x100, 1);
        q.push(0x200, 2);
        q.stamp(5, FRAMES_TWO_PHASE, 7);
        assert_eq!((q.entries[0].stamp, q.entries[1].stamp, q.stamped), (7, 0, 1));
        q.stamp(6, FRAMES_TWO_PHASE, 9);
        assert_eq!((q.entries[0].stamp, q.entries[1].stamp, q.stamped), (7, 9, 2));
        assert_eq!(q.take_ready(6, 8, LIMIT_TWO_PHASE).0, vec![0x100]);
        assert_eq!(q.take_ready(6, 9, LIMIT_TWO_PHASE).0, vec![0x200]);
    }

    fn ref_take_ready(
        q: &mut VecDeque<Waiting>,
        frame: u64,
        started: u64,
        finished: u64,
    ) -> (Vec<u64>, u64, u64) {
        if q.is_empty() {
            return (Vec::new(), 0, 0);
        }
        for w in q.iter_mut() {
            if w.stamp != 0 {
                continue;
            }
            if frame < w.frame.saturating_add(FRAMES) {
                break;
            }
            w.stamp = started.max(1);
        }
        let mut ready = Vec::new();
        let mut early = 0u64;
        let mut waited_frames = 0u64;
        while let Some(w) = q.front() {
            let over = q.len() > LIMIT;
            if !over && (w.stamp == 0 || finished < w.stamp) {
                break;
            }
            early += u64::from(over && (w.stamp == 0 || finished < w.stamp));
            waited_frames += frame.saturating_sub(w.frame);
            ready.push(w.slot);
            q.pop_front();
        }
        (ready, early, waited_frames)
    }

    #[test]
    fn queue_stamp_cursor_matches_full_scan_and_limit_eviction() {
        let mut fast = Queue::new();
        let mut reference: VecDeque<Waiting> = VecDeque::new();
        let mut slot = 0x1000u64;
        let mut frame = 1u64;
        let mut started = 1u64;
        let mut finished = 0u64;

        let check_invariant = |q: &Queue, r: &VecDeque<Waiting>| {
            assert_eq!(q.entries.len(), r.len());
            assert!(q.stamped <= q.entries.len());
            for (i, (a, b)) in q.entries.iter().zip(r.iter()).enumerate() {
                assert_eq!((a.slot, a.frame, a.stamp), (b.slot, b.frame, b.stamp));
                if i < q.stamped {
                    assert_ne!(a.stamp, 0, "prefix index {i} must be stamped");
                } else {
                    assert_eq!(a.stamp, 0, "suffix index {i} must be unstamped");
                }
            }
        };

        // Steady-state frames with staggered submissions & finishes.
        for step in 0..400u64 {
            if step % 20 == 0 {
                frame += 1;
            }
            if step % 7 == 0 {
                started += 1;
            }
            if step % 11 == 0 && finished < started {
                finished += 1;
            }
            for _ in 0..5 {
                slot += 0x20;
                fast.push(slot, frame);
                reference.push_back(Waiting { slot, frame, stamp: 0 });
                let got = both(&mut fast, frame, started, finished);
                let exp = ref_take_ready(&mut reference, frame, started, finished);
                assert_eq!(got, exp);
                check_invariant(&fast, &reference);
            }
        }

        // Drain everything.
        frame += FRAMES + 1;
        started += 1;
        finished = started;
        let got = both(&mut fast, frame, started, finished);
        let exp = ref_take_ready(&mut reference, frame, started, finished);
        assert_eq!(got, exp);
        assert!(fast.entries.is_empty());
        assert_eq!(fast.stamped, 0);

        // Exceed LIMIT while stamped == 0 (all unstamped -> early eviction must not underflow stamped).
        for _ in 0..=LIMIT + 10 {
            slot += 0x20;
            fast.push(slot, frame);
            reference.push_back(Waiting { slot, frame, stamp: 0 });
        }
        let got = both(&mut fast, frame, started, finished);
        let exp = ref_take_ready(&mut reference, frame, started, finished);
        assert_eq!(got, exp);
        assert_eq!(got.1, 11);
        assert_eq!(fast.stamped, 0);
        check_invariant(&fast, &reference);

        // Exceed LIMIT with a mix of stamped (unfinished) and unstamped entries.
        frame += FRAMES;
        started += 10;
        let got = both(&mut fast, frame, started, finished);
        let exp = ref_take_ready(&mut reference, frame, started, finished);
        assert_eq!(got, exp);
        assert_eq!(fast.stamped, LIMIT);
        for _ in 0..5 {
            slot += 0x20;
            fast.push(slot, frame);
            reference.push_back(Waiting { slot, frame, stamp: 0 });
        }
        let got = both(&mut fast, frame, started, finished);
        let exp = ref_take_ready(&mut reference, frame, started, finished);
        assert_eq!(got, exp);
        assert_eq!(got.1, 5);
        assert_eq!(fast.stamped, LIMIT - 5);
        check_invariant(&fast, &reference);
    }

    #[test]
    fn defer_publishes_waiting_before_and_after_record_clear() {
        let mut word = 0xDEAD_BEEFu32;
        let slot = std::ptr::from_mut(&mut word) as u64;
        assert!(!waits(slot));
        defer(slot);
        assert_eq!(word, 0);
        assert!(waits(slot));
        // Clean up global test entry so other tests see clean state.
        if let Some(w) = WAITING.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
            && w.remove(&slot)
        {
            WAITING_COUNT.fetch_sub(1, Release);
        }
        {
            let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            q.entries.retain(|e| e.slot != slot);
            q.stamped = q.stamped.min(q.entries.len());
            HAS_WAITING.store(!q.entries.is_empty(), Release);
        }
        assert!(!waits(slot));
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_slotfree_cursor_vs_full_scan() {
        use std::time::Instant;

        // Driven run: ~2,800 frees/frame x 3+ frames queued (~8,400 entries, first 2,800 stamped waiting on GPU finish).
        let mut fast = Queue::new();
        let mut old: VecDeque<Waiting> = VecDeque::new();
        for f in 1..=4u64 {
            for i in 0..2_800u64 {
                let s = (f << 20) + i * 32;
                fast.push(s, f);
                old.push_back(Waiting { slot: s, frame: f, stamp: 0 });
            }
        }
        // Frame 4: frame-1 entries get stamped with stamp=10 (still in flight, finished=9).
        let _ = both(&mut fast, 4, 10, 9);
        let _ = ref_take_ready(&mut old, 4, 10, 9);

        let defers = 2_800u64;
        let t0 = Instant::now();
        for i in 0..defers {
            let s = (5u64 << 20) + i * 32;
            old.push_back(Waiting { slot: s, frame: 4, stamp: 0 });
            let (ready, _, _) = ref_take_ready(&mut old, 4, 10, 9);
            std::hint::black_box(ready);
        }
        let old_dt = t0.elapsed();

        let t1 = Instant::now();
        for i in 0..defers {
            let s = (5u64 << 20) + i * 32;
            fast.push(s, 4);
            let (ready, _, _) = both(&mut fast, 4, 10, 9);
            std::hint::black_box(ready);
        }
        let new_dt = t1.elapsed();

        eprintln!(
            "{defers} defers in one frame (2,800 stamped + 8,400 queued): old(O(N^2) rescan)={:.3} ms -> new(O(1) cursor)={:.3} ms, speedup={:.1}x",
            old_dt.as_secs_f64() * 1e3,
            new_dt.as_secs_f64() * 1e3,
            old_dt.as_secs_f64() / new_dt.as_secs_f64(),
        );
    }
}
