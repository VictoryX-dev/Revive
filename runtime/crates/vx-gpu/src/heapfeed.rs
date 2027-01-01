//! The title's graphics heap as one buffer in the card's memory, fed from
//! title memory at the moments the title states a range of it written.
//!
//! Title memory stays what the title reads and writes. The heap's title
//! buffer (the title's resource over its transient pool, frame heaps and
//! pools) gets one buffer in the card's memory, which shaders bind and
//! which is the layer's only copy of it (`crate::shadow`, the fed heap).
//! Its whole range goes up once when it is made ([`fill`]). After that the
//! title-side hooks call [`written`] with each range the title announces:
//! direct feed writes the mapped card buffer on the caller's thread under
//! range locks. Otherwise the bytes are taken into upload memory and a
//! copy of them into the card buffer is queued.
//! Ahead of every host submission the copies queued so far go to the copy
//! queue (`crate::host`, `Host::copy_send`), and the submission's queue
//! waits for them (`Host::behind_copies`). Nothing comes back from the card
//! and nothing is compared: the card's own writes live in the card buffer
//! alone, and the ranges the card alone writes (the title's frame heaps 4
//! and 5, [`cards_own`]) are never a copy's destination.
//!
//! The feed knows nothing of the title's structures: the hooks turn the
//! title's calls into byte ranges.
//!
//! The feed's lock protects what the feed holds; upload memory is made with
//! no lock held, since every submission takes the lock, and the range it
//! was made for is worked out again under the lock before it is cut
//! (`Feed`).
//!
//! Diagnostics builds, `REVIVE_HEAP_CHECK=1`: the feed keeps a model in
//! the PC's memory of every byte it queued, the first fill's included, and
//! at each flip ([`flipped`]) compares title memory with it over the heap's
//! range but the transient pool ([`transient_pool`]), whose pages of
//! contexts still recording differ rightly. A difference is a CPU write no
//! announcement carried; one in the card's own ranges is a CPU write where
//! the design has the CPU write nothing. And at each list's submission
//! ([`Reads`]) it compares title memory with the model over the ranges of
//! the heap the list's binds read, the transient pool's included: a
//! difference there is bytes a list is sent to read that had not gone up
//! as they are, announced after the list or written after their
//! announcement.
//!
//! Such a difference is one of three things, which the submission alone
//! cannot tell apart: bytes the title wrote for the list's frame and
//! announced only after the submission (the card is stale for the list);
//! bytes inside a wide view that no shader of the list reads; bytes the
//! title already wrote for a later frame, or a list submitted late (a part
//! a queue held behind a wait). So each differing range is said with the
//! list's host queue, whether it is a released part, how many frame-heap
//! flips lie between the recording of its binds and its submission, the
//! program whose bind asked and the runs of differing bytes in it (where in
//! a view they lie); and it is followed ([`Follow`]) to the announcements
//! that cover its runs afterwards: which announcement, before the list's
//! flight landed or by which flip, and whether it carried the bytes the
//! list was sent beside, or never within [`FOLLOW_FLIPS`] flips.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::{CopyClass, CopyRef};
use crate::shadow::Shadow;
use crate::staging::{Made, Piece, Staging, Want, store_fence};

/// What the title's announcement was (for the counts only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// A cache write-back of cached heap memory.
    WriteBack,
    /// The frame heaps' flip: what was allocated after the write-back job.
    Flip,
    /// A transient page released.
    TransientRelease,
    /// A kept transient page at a kick, up to its cursor.
    TransientKick,
    /// A transient page its context retired and still holds, at the enqueue
    /// of lists that read it.
    TransientRetired,
    /// The material constants pool.
    Material,
    /// The record pool.
    RecordPool,
    /// The instance lists a view's finish job fills (frame heap 5).
    InstanceLists,
    /// A write of the layer's own into title memory ([`layer_wrote`]).
    Layer,
}

#[cfg(feature = "diagnostics")]
impl Event {
    /// The announcement in words, for the check's lines.
    fn words(self) -> &'static str {
        match self {
            Event::WriteBack => "a cache write-back",
            Event::Flip => "the frame heaps' flip",
            Event::TransientRelease => "a transient release",
            Event::TransientKick => "a transient kick",
            Event::TransientRetired => "a retired transient page at an enqueue",
            Event::Material => "the material constants",
            Event::RecordPool => "the record pool",
            Event::InstanceLists => "a view's instance lists",
            Event::Layer => "a write of ours",
        }
    }
}

/// How many [`Event`]s there are.
const EVENTS: usize = 9;

/// Whether the title-side hooks are all in ([`hooked`]).
static HOOKED: AtomicBool = AtomicBool::new(false);

/// Whether the heap is not fed: said once, at the first ask for its title
/// buffer that finds it cannot be ([`feeding`], [`refused`]).
static NOT_FED: AtomicBool = AtomicBool::new(false);

/// The title-side hooks are all in: announcements will come. Without this
/// the heap is not fed.
pub fn hooked() {
    HOOKED.store(true, Ordering::Relaxed);
}

/// Whether the heap is fed here (or is to be, once its title buffer is
/// asked for): otherwise a hook has nothing to tell.
pub fn on() -> bool {
    HOOKED.load(Ordering::Relaxed) && !NOT_FED.load(Ordering::Acquire)
}

/// A title buffer `[start, start + len)` of the graphics heap is asked for
/// a copy (`crate::shadow`): whether the heap is fed. Says once why not.
pub(crate) fn feeding(start: u64, len: u64) -> bool {
    if NOT_FED.load(Ordering::Acquire) {
        return false;
    }
    if made() {
        return true;
    }
    if !HOOKED.load(Ordering::Relaxed) {
        refused(
            start,
            len,
            "the heap events' hooks, the title's statements that a range of the heap is written, are not all in \
             for this build (`apps/victory` `heap_events`)",
        );
        return false;
    }
    if !crate::titleviews::shown(start as usize, len as usize) {
        refused(
            start,
            len,
            "the runtime's views do not show all of its memory",
        );
        return false;
    }
    true
}

/// The heap is not fed from now on, for `why`: each title buffer in it has
/// a host copy of its own, as other title memory (said once).
pub(crate) fn refused(start: u64, len: u64, why: &str) {
    if !NOT_FED.swap(true, Ordering::AcqRel) {
        tracing::warn!(
            "the title's graphics heap {start:#x}+{len:#x} is not fed, its buffers have host copies of their own: {why}"
        );
    }
}

/// Whether the card buffer is made ([`fill`]).
pub(crate) fn made() -> bool {
    RANGE[1].load(Ordering::Acquire) != 0
}

/// A title buffer `[start, start + len)` of the graphics heap that the fed
/// heap does not hold has a host copy of its own beside it (said once: the
/// heap has one title buffer over all of it, and that is what is fed).
pub(crate) fn beside(start: u64, len: u64) {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::warn!(
            "the title's graphics heap: a title buffer {start:#x}+{len:#x} outside the fed heap's range has a host copy of its own (said once)"
        )
    });
}

/// A named part of the heap's title memory, `[from, to)`, for the check's
/// report ([`regions`]).
#[derive(Clone, Copy, Debug)]
pub struct Region {
    pub name: &'static str,
    pub from: usize,
    pub to: usize,
}

/// A copy queued: `len` bytes from `offset` of upload buffer `buffer` (cut
/// from arena `arena`, `crate::staging::Piece`), to offset `at` of the card
/// buffer.
pub(crate) struct Queued<B = ID3D12Resource> {
    pub(crate) buffer: B,
    pub(crate) offset: u64,
    pub(crate) arena: Option<usize>,
    pub(crate) at: u64,
    pub(crate) len: u64,
    /// Number of [`Staging`] arena cuts coalesced into this copy, so
    /// [`Staging::taken_many`] can discharge all of them together.
    pieces: u32,
}

/// The card buffer and what it is of.
struct Heap {
    /// Title memory `[start, end)`: the heap's title buffer.
    start: usize,
    end: usize,
    /// Its copy, the fed heap (`Shadow::fed`), which holds the card buffer.
    shadow: Arc<Shadow>,
}

/// What the feed holds, under one lock: an announcement takes its bytes and
/// queues its copy under it, so the copies are queued in the order the
/// bytes were taken, whatever threads announce.
///
/// The lock protects what the feed holds; the host's calls that make memory
/// (upload memory, `crate::staging`) are made with no lock held, since every
/// submission takes this lock ([`send`]). Where a range needs upload memory
/// not yet made, the announcement lets the lock go, has it made, takes the
/// lock again and goes on from that range ([`written`], [`fill`]).
/// Maximum single announcement size buffered in `PendingBatch` when unlocked
/// direct copying (`REVIVE_FEED_COPY`) is enabled: small writes (`<= 4 KiB`)
/// still coalesce in cached RAM, while larger writes copy straight from title
/// memory into write-combined upload memory with the `FEED` lock released.
const UNLOCKED_DIRECT_THRESHOLD: usize = 4096;

/// Since the last frame line: announcements that found the feed's lock taken,
/// the microseconds they waited for it, and the longest wait.
static LOCK_WAITS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Since the last frame line: sends that waited for announcements still taking
/// their bytes with the lock released (`copy_unlocked`), and the microseconds.
static SEND_WAITS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Announcements that have queued direct copies whose bytes they are still
/// copying with the `FEED` lock released: raised under `FEED`, lowered unlocked.
static TAKING: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

thread_local! {
    /// While [`written`] holds `FEED`: the direct copies [`Feed::queue`] deferred
    /// to execute after `FEED` is released `(src_addr, dst_ptr, len)`.
    static DEFERRED: std::cell::RefCell<Option<Vec<(usize, usize, usize)>>> = const { std::cell::RefCell::new(None) };
}

/// `REVIVE_FEED_COPY=unlocked`: large fed-heap announcements (`> 4 KiB`)
/// reserve upload memory and their queue position under `FEED`, then copy from
/// title memory with `FEED` released (opt-in, off by default so `PendingBatch`
/// keeps full 512 KiB coalescing without extra lock flushes).
/// Ported from `Edynu/larp-amd-rdna` (`3b2f716a`).
fn copy_unlocked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("REVIVE_FEED_COPY")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "unlocked" | "1" | "on" | "true"));
        tracing::info!(
            on,
            "the fed graphics heap: large announcements copy their bytes with the feed's lock let go (REVIVE_FEED_COPY=unlocked)"
        );
        on
    })
}

/// Acquires `FEED` for an announcement, recording lock contention stats when blocked.
fn feed_counted() -> std::sync::MutexGuard<'static, Feed> {
    match FEED.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let began = std::time::Instant::now();
            let g = feed();
            let us = began.elapsed().as_micros() as u64;
            LOCK_WAITS[0].fetch_add(1, Ordering::Relaxed);
            LOCK_WAITS[1].fetch_add(us, Ordering::Relaxed);
            LOCK_WAITS[2].fetch_max(us, Ordering::Relaxed);
            g
        }
    }
}

/// Waits until all in-flight unlocked copies finish writing their upload pieces
/// (called under `FEED` in [`drain_for_send`] so no new unlocked copy can start).
/// Escalates spin -> yield -> 1 ms sleep backoff to avoid Windows priority-inversion
/// starvation (ported from recompdev / VODKA Wave 7).
fn wait_taking() {
    if TAKING.load(Ordering::Acquire) != 0 {
        let began = std::time::Instant::now();
        let mut spins = 0u32;
        while TAKING.load(Ordering::Acquire) != 0 {
            spins += 1;
            if spins < 64 {
                std::hint::spin_loop();
            } else if spins < 320 {
                std::thread::yield_now();
            } else {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        SEND_WAITS[0].fetch_add(1, Ordering::Relaxed);
        SEND_WAITS[1].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
    }
}

/// Maximum single announcement size buffered in the CPU coalescing batch
/// before flushing directly to upload staging.
const PENDING_MAX_SPAN: usize = 512 << 10;
/// Maximum buffered CPU bytes in `PendingBatch` before forcing a flush.
const PENDING_MAX_BYTES: usize = 16 << 20;
/// Maximum buffered span count in `PendingBatch` before forcing a flush.
const PENDING_MAX_SPANS: usize = 32_768;

/// Clears of a batch over which [`Retain`] looks for its largest use: about
/// a second of sends.
const RETAIN_CLEARS: u32 = 512;

/// What a batch's emptied memory is kept at: the most it held over the last
/// [`RETAIN_CLEARS`] clears. Given back at every clear instead, a load whose
/// sends hold a few MB each frees and grows (and copies) the same memory at
/// every send, under the feed's lock.
struct Retain {
    peak: usize,
    clears: u32,
}

impl Retain {
    const fn new() -> Self {
        Self { peak: 0, clears: 0 }
    }

    /// The batch is emptied: it held `used` of `capacity`. What to shrink it
    /// to (never under `floor`), once a window ends that needed less than
    /// half of what it has.
    fn cleared(&mut self, used: usize, capacity: usize, floor: usize) -> Option<usize> {
        self.peak = self.peak.max(used);
        self.clears += 1;
        if self.clears < RETAIN_CLEARS {
            return None;
        }
        let keep = self.peak.max(floor);
        *self = Self::new();
        (capacity > keep.saturating_mul(2)).then_some(keep)
    }
}

/// One small announcement buffered in CPU memory for overlap/adjacency
/// coalescing before staging to the copy queue.
#[derive(Clone, Copy, Debug)]
struct PendingSpan {
    /// Destination byte offset from the fed heap start.
    at: u64,
    /// Byte length (`> 0`).
    len: u32,
    /// Offset in `PendingBatch::bytes`.
    buf_off: u32,
    /// Chronological sequence number so later announcements overwrite earlier ones.
    seq: u32,
}

/// CPU-side staging buffer for small fed-heap announcements.
///
/// Accumulates out-of-order and overlapping small announcements in cached RAM
/// and flattens them into strictly disjoint, ascending, maximally coalesced
/// destination runs at submission time (`flatten_pending`), eliminating
/// intra-send `CopyBufferRegion` overlaps and copy-queue barriers.
struct PendingBatch {
    bytes: Vec<u8>,
    spans: Vec<PendingSpan>,
    next_seq: u32,
    /// For `bytes`, then `spans`.
    retain: [Retain; 2],
}

impl PendingBatch {
    const fn new() -> Self {
        Self {
            bytes: Vec::new(),
            spans: Vec::new(),
            next_seq: 0,
            retain: [const { Retain::new() }; 2],
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    #[inline]
    fn can_fit(&self, len: usize) -> bool {
        len <= PENDING_MAX_SPAN
            && self.bytes.len().saturating_add(len) <= PENDING_MAX_BYTES
            && self.spans.len() < PENDING_MAX_SPANS
    }

    /// Returns whether any buffered span intersects `[at, at + len)`.
    #[inline]
    fn overlaps(&self, at: u64, len: u64) -> bool {
        let end = at.saturating_add(len);
        self.spans
            .iter()
            .any(|s| s.at < end && s.at + u64::from(s.len) > at)
    }

    /// Reserves `len` bytes for destination offset `at` and returns the
    /// writable slice pointer.
    #[inline]
    fn alloc(&mut self, at: u64, len: usize) -> *mut u8 {
        let buf_off = self.bytes.len();
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        self.bytes.resize(buf_off + len, 0);
        self.spans.push(PendingSpan {
            at,
            len: len as u32,
            buf_off: buf_off as u32,
            seq,
        });
        // SAFETY: `buf_off + len == self.bytes.len()`.
        unsafe { self.bytes.as_mut_ptr().add(buf_off) }
    }

    #[cfg(feature = "diagnostics")]
    #[inline]
    fn push_slice(&mut self, at: u64, data: &[u8]) {
        let buf_off = self.bytes.len();
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        self.bytes.extend_from_slice(data);
        self.spans.push(PendingSpan {
            at,
            len: data.len() as u32,
            buf_off: buf_off as u32,
            seq,
        });
    }

    fn clear(&mut self) {
        let bytes = self.retain[0].cleared(self.bytes.len(), self.bytes.capacity(), 1 << 20);
        let spans = self.retain[1].cleared(self.spans.len(), self.spans.capacity(), 4096);
        self.bytes.clear();
        self.spans.clear();
        self.next_seq = 0;
        if let Some(keep) = bytes {
            self.bytes.shrink_to(keep);
        }
        if let Some(keep) = spans {
            self.spans.shrink_to(keep);
        }
    }
}

/// Flattened, disjoint, ascending destination runs waiting to finish staging
/// into upload memory (`Feed::flushing`). Keeping this inside `Feed` ensures
/// exact chronological ordering (`queued < flushing < pending`) even when the
/// lock is temporarily dropped to allocate a new upload arena.
struct FlushingBatch {
    bytes: Vec<u8>,
    runs: Vec<(u64, usize, usize)>,
    /// For `bytes`, then `runs`.
    retain: [Retain; 2],
}

impl FlushingBatch {
    const fn new() -> Self {
        Self {
            bytes: Vec::new(),
            runs: Vec::new(),
            retain: [const { Retain::new() }; 2],
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    fn clear(&mut self) {
        let bytes = self.retain[0].cleared(self.bytes.len(), self.bytes.capacity(), 1 << 20);
        let runs = self.retain[1].cleared(self.runs.len(), self.runs.capacity(), 2048);
        self.bytes.clear();
        self.runs.clear();
        if let Some(keep) = bytes {
            self.bytes.shrink_to(keep);
        }
        if let Some(keep) = runs {
            self.runs.shrink_to(keep);
        }
    }
}

/// Flattens arbitrary (possibly overlapping, out-of-order, or adjacent)
/// `spans` referencing `src_bytes` into strictly sorted, strictly disjoint,
/// non-touching destination runs `(dst_at, out_off, run_len)` in `out_runs`
/// with their merged bytes in `out_bytes` (later `seq` overwrites earlier).
fn flatten_pending(
    spans: &mut [PendingSpan],
    src_bytes: &[u8],
    out_bytes: &mut Vec<u8>,
    out_runs: &mut Vec<(u64, usize, usize)>,
) {
    out_bytes.clear();
    out_runs.clear();
    if spans.is_empty() {
        return;
    }
    spans.sort_unstable_by_key(|s| (s.at, s.seq));
    let mut i = 0usize;
    while i < spans.len() {
        let comp_start = spans[i].at;
        let mut comp_end = comp_start + u64::from(spans[i].len);
        let mut has_overlap = false;
        let mut j = i + 1;
        while j < spans.len() && spans[j].at <= comp_end {
            if spans[j].at < comp_end {
                has_overlap = true;
            }
            let end = spans[j].at + u64::from(spans[j].len);
            if end > comp_end {
                comp_end = end;
            }
            j += 1;
        }
        let comp_len = (comp_end - comp_start) as usize;
        let out_off = out_bytes.len();
        if j == i + 1 {
            let s = spans[i];
            let bo = s.buf_off as usize;
            out_bytes.extend_from_slice(&src_bytes[bo..bo + s.len as usize]);
        } else if !has_overlap {
            out_bytes.reserve(comp_len);
            for s in &spans[i..j] {
                let bo = s.buf_off as usize;
                out_bytes.extend_from_slice(&src_bytes[bo..bo + s.len as usize]);
            }
        } else {
            let comp = &mut spans[i..j];
            comp.sort_unstable_by_key(|s| s.seq);
            out_bytes.resize(out_off + comp_len, 0);
            let dst = &mut out_bytes[out_off..out_off + comp_len];
            for s in comp.iter() {
                let rel = (s.at - comp_start) as usize;
                let len = s.len as usize;
                let bo = s.buf_off as usize;
                dst[rel..rel + len].copy_from_slice(&src_bytes[bo..bo + len]);
            }
        }
        out_runs.push((comp_start, out_off, comp_len));
        i = j;
    }
}

struct Feed {
    heap: Option<Heap>,
    queued: Vec<Queued>,
    flushing: FlushingBatch,
    pending: PendingBatch,
    staging: Staging,
    /// The ranges the card alone writes, `[from, to)`, sorted and apart
    /// ([`cards_own`]).
    cards_own: Vec<(usize, usize)>,
    /// The heap's named parts ([`regions`]), for the check's report.
    #[cfg(feature = "diagnostics")]
    regions: Vec<Region>,
    /// With the check ([`check_on`]): the heap's bytes as the feed queued
    /// them, from the heap's start.
    #[cfg(feature = "diagnostics")]
    model: Option<Vec<u8>>,
    /// With the check: the differing ranges of lists' reads being followed
    /// to the announcements that cover them.
    #[cfg(feature = "diagnostics")]
    follow: Follow,
}

static FEED: Mutex<Feed> = Mutex::new(Feed {
    heap: None,
    queued: Vec::new(),
    flushing: FlushingBatch::new(),
    pending: PendingBatch::new(),
    staging: Staging::new("upload memory of the fed graphics heap", uploads_made),
    cards_own: Vec::new(),
    #[cfg(feature = "diagnostics")]
    regions: Vec::new(),
    #[cfg(feature = "diagnostics")]
    model: None,
    #[cfg(feature = "diagnostics")]
    follow: Follow::new(),
});

/// The transient pool's title range `[from, to)` ([`transient_pool`]).
static TRANSIENT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The title's transient pool is `[range.0, range.1)` of title memory: the
/// check leaves it out ([`flipped`]).
pub fn transient_pool(range: (usize, usize)) {
    TRANSIENT[0].store(range.0 as u64, Ordering::Relaxed);
    TRANSIENT[1].store(range.1 as u64, Ordering::Relaxed);
}

/// `REVIVE_HEAP_CHECK=1` (diagnostics builds): the check of what went up
/// against title memory, at each flip and at each list's submission.
#[cfg(feature = "diagnostics")]
pub(crate) fn check_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("REVIVE_HEAP_CHECK").is_some_and(|v| v == "1"))
}

fn feed() -> std::sync::MutexGuard<'static, Feed> {
    FEED.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn trim_uploads(finished: u64, now: u64) {
    let released = match FEED.try_lock() {
        Ok(mut feed) => feed.staging.trim(finished, now),
        Err(_) => return,
    };
    if !released.is_empty() {
        tracing::debug!(
            arenas = released.len(),
            "fed graphics heap: released idle upload arenas"
        );
    }
}

/// The heap's title range `[start, end)` once its card buffer is made (0, 0
/// before): asked with no lock. Set once, under the feed's lock.
static RANGE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Whether copies are queued (asked at every submission).
static QUEUED: AtomicBool = AtomicBool::new(false);

/// Since the last frame line: per [`Event`], direct or staged writes and their bytes;
/// then ranges refused (in the card's own memory) and their bytes; ranges
/// dropped before the card buffer was made and their bytes; reads of title
/// memory that faulted and went through the kernel; microseconds the
/// feed's lock was held by announcements.
static COUNTS: [AtomicU64; 2 * EVENTS + 6] = [const { AtomicU64::new(0) }; 2 * EVENTS + 6];
const REFUSED: usize = 2 * EVENTS;
const DROPPED: usize = 2 * EVENTS + 2;
const FAULTED: usize = 2 * EVENTS + 4;
const HELD_US: usize = 2 * EVENTS + 5;

fn count(at: usize, n: u64) {
    COUNTS[at].fetch_add(n, Ordering::Relaxed);
}

/// Upload buffers made for the feed since the start: arenas, buffers of
/// their own; and their bytes.
static MADE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// [`Staging`]'s note of an upload buffer made.
fn uploads_made(arena: bool, bytes: u64) {
    let i = usize::from(!arena);
    MADE[i].fetch_add(1, Ordering::Relaxed);
    MADE[2 + i].fetch_add(bytes, Ordering::Relaxed);
}

/// Copies `len` bytes of title memory at `src` into `dst` (upload memory
/// of ours). The source lies in the heap's range, which the runtime's views
/// showed whole when the card buffer was made and which stays reserved for
/// the run, so it is read where it is; a fault all the same goes to the
/// kernel's read, and a range the kernel cannot read either is zeros.
fn take(src: usize, dst: *mut u8, len: usize) {
    if crate::safecopy::copy_known(src as *const u8, dst, len) {
        return;
    }
    count(FAULTED, 1);
    // SAFETY: `dst` is mapped upload memory of `len` bytes, written only
    // by this thread under the feed's lock.
    let into = unsafe { std::slice::from_raw_parts_mut(dst, len) };
    if !crate::host::read_title(src as *const u8, into) {
        into.fill(0);
    }
}

/// Whether a consecutive queued copy `(arena, offset, at, len)` from the same
/// staging arena buffer can be coalesced into `prev` without any gap.
#[inline]
fn can_coalesce_span<B>(
    prev: &Queued<B>,
    arena: Option<usize>,
    offset: u64,
    at: u64,
    len: u64,
) -> Option<u64> {
    if arena.is_some()
        && prev.arena == arena
        && prev.offset.checked_add(prev.len) == Some(offset)
        && prev.at.checked_add(prev.len) == Some(at)
        && prev.pieces < u32::MAX
    {
        prev.len.checked_add(len)
    } else {
        None
    }
}

impl Feed {
    /// Appends a queued copy, coalescing with the previous entry when both
    /// come from the same staging arena and touch contiguously in both upload
    /// offset and card-buffer destination.
    fn push_queued(
        &mut self,
        buffer: ID3D12Resource,
        offset: u64,
        arena: Option<usize>,
        at: u64,
        len: u64,
    ) {
        if let Some(prev) = self.queued.last_mut()
            && prev.buffer == buffer
            && let Some(merged_len) = can_coalesce_span(prev, arena, offset, at, len)
        {
            prev.len = merged_len;
            prev.pieces += 1;
            return;
        }
        let was_empty = self.queued.is_empty();
        self.queued.push(Queued {
            buffer,
            offset,
            arena,
            at,
            len,
            pieces: 1,
        });
        if was_empty {
            QUEUED.store(true, Ordering::Release);
        }
    }

    /// Stages all in-flight `flushing` runs, then flattens `pending` into
    /// `flushing` and stages it into `queued`. Returns `Err(want)` without
    /// losing any progress if upload staging needs a new arena.
    fn flush_pending(&mut self, made: &mut Option<Made>) -> Result<(), Want> {
        loop {
            if !self.flushing.is_empty() {
                // flatten_pending packs the disjoint destinations back-to-back
                // in cached RAM. One cut and one sequential WC write for the
                // batch, with no alignment gaps between CopyBufferRegion sources.
                let bytes = &self.flushing.bytes;
                debug_assert!(bytes.len() <= PENDING_MAX_BYTES);
                let Piece {
                    buffer,
                    offset,
                    data,
                    arena,
                } = self.staging.cut_from(bytes.len() as u64, made)?;
                // SAFETY: the cut covers the entire batch and is disjoint from it.
                unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len()) };
                store_fence();
                let last = self.flushing.runs.len() - 1;
                for i in 0..last {
                    let (at, off, len) = self.flushing.runs[i];
                    self.staging.shared(arena);
                    self.push_queued(buffer.clone(), offset + off as u64, arena, at, len as u64);
                }
                let (at, off, len) = self.flushing.runs[last];
                self.push_queued(buffer, offset + off as u64, arena, at, len as u64);
                self.flushing.clear();
            }
            if self.pending.is_empty() {
                return Ok(());
            }
            flatten_pending(
                &mut self.pending.spans,
                &self.pending.bytes,
                &mut self.flushing.bytes,
                &mut self.flushing.runs,
            );
            self.pending.clear();
        }
    }

    /// Title bytes `[from, to)` of the heap into upload memory (or the CPU
    /// coalescing batch for small announcements), and their copy queued, in
    /// this one section of the feed's lock. `made`: upload memory made for
    /// this range's [`Want`] with the lock let go, taken first; what of it is
    /// not used stays there for the caller to drop with the lock let go.
    /// `Err`: the range needs upload memory not yet made, and nothing was
    /// taken or queued.
    fn queue(
        &mut self,
        start: usize,
        from: usize,
        to: usize,
        made: &mut Option<Made>,
    ) -> Result<(), Want> {
        let len_usize = to - from;
        let at = (from - start) as u64;
        let defer_large = DEFERRED.with(|d| d.borrow().is_some());
        let buffer_small = if defer_large {
            len_usize <= UNLOCKED_DIRECT_THRESHOLD && self.pending.can_fit(len_usize)
        } else {
            self.pending.can_fit(len_usize)
        };
        if buffer_small {
            let was_empty =
                self.queued.is_empty() && self.flushing.is_empty() && self.pending.is_empty();
            #[cfg(feature = "diagnostics")]
            if let Some(model) = &mut self.model {
                let beside = &mut model[from - start..to - start];
                take(from, beside.as_mut_ptr(), len_usize);
                self.pending.push_slice(at, beside);
            } else {
                let dst = self.pending.alloc(at, len_usize);
                take(from, dst, len_usize);
            }
            #[cfg(not(feature = "diagnostics"))]
            {
                let dst = self.pending.alloc(at, len_usize);
                take(from, dst, len_usize);
            }
            if was_empty {
                QUEUED.store(true, Ordering::Release);
            }
            return Ok(());
        }
        // Large announcement or pending batch cap reached: only flush earlier
        // small announcements when `flushing` is non-empty, the batch is full,
        // or the direct write actually overlaps a buffered span (avoiding
        // needless `flush_pending` lock storms under `REVIVE_FEED_COPY=unlocked`).
        let len = len_usize as u64;
        if !self.flushing.is_empty()
            || (!self.pending.is_empty()
                && (!defer_large || !self.pending.can_fit(1) || self.pending.overlaps(at, len)))
        {
            self.flush_pending(made)?;
        }
        let Piece {
            buffer,
            offset,
            data,
            arena,
        } = self.staging.cut_from(len, made)?;
        // With the check: taken into the model, and from there into the
        // upload memory (write-combined: not read back).
        #[cfg(feature = "diagnostics")]
        if let Some(model) = &mut self.model {
            let beside = &mut model[from - start..to - start];
            take(from, beside.as_mut_ptr(), len_usize);
            // SAFETY: `data` is mapped upload memory of `len_usize` bytes,
            // apart from the model.
            unsafe { std::ptr::copy_nonoverlapping(beside.as_ptr(), data, len_usize) };
            store_fence();
            self.push_queued(buffer, offset, arena, at, len);
            return Ok(());
        }
        let deferred = DEFERRED.with(|d| match d.borrow_mut().as_mut() {
            Some(list) => {
                list.push((from, data as usize, len_usize));
                true
            }
            None => false,
        });
        if !deferred {
            take(from, data, len_usize);
            store_fence();
        }
        self.push_queued(buffer, offset, arena, at, len);
        Ok(())
    }
}

/// No upload memory could be made for a range of the heap: it did not go
/// up (said once).
fn no_upload_memory() {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::warn!("the fed graphics heap: no upload memory; a range did not go up (said once)")
    });
}

/// The fed heap `shadow` (`Shadow::fed`) is made: it is registered, and its
/// whole range goes up from title memory, under the feed's lock (an
/// announcement is then either before it, and inside it, or after it, and
/// queued). Its upload memory is made first with no lock held
/// ([`Feed`]); the lock is then taken again, and if another fill came first
/// what was made is dropped with the lock let go. False if no upload memory
/// could be had for it (the heap is then not fed), or if another fill came
/// first.
pub(crate) fn fill(shadow: &Arc<Shadow>, mapped: Option<Mapped>) -> bool {
    let (start, len) = shadow.span();
    let (start, end) = (start as usize, (start + len) as usize);
    if let Some(mapped) = mapped.filter(|m| m.len >= end - start) {
        return fill_direct(shadow, start, end, mapped);
    }
    let mut made: Option<Made> = None;
    loop {
        let mut feed = feed();
        if feed.heap.is_some() {
            drop(feed);
            drop(made);
            return false;
        }
        #[cfg(feature = "diagnostics")]
        if check_on() {
            feed.model = Some(vec![0; end - start]);
        }
        if let Err(want) = feed.queue(start, start, end, &mut made) {
            #[cfg(feature = "diagnostics")]
            {
                feed.model = None;
            }
            drop(feed);
            drop(made.take());
            match want.make() {
                Some(m) => {
                    made = Some(m);
                    continue;
                }
                None => {
                    no_upload_memory();
                    return false;
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        if check_on() {
            tracing::debug!(
                "the fed graphics heap's check (REVIVE_HEAP_CHECK=1): title memory against what went up, at each flip and at \
                 each list's submission over the ranges its binds read"
            );
        }
        feed.heap = Some(Heap {
            start,
            end,
            shadow: shadow.clone(),
        });
        // (Before the range: a caller that finds the range finds the copy.)
        let _ = FED.set(shadow.clone());
        RANGE[0].store(start as u64, Ordering::Release);
        RANGE[1].store(end as u64, Ordering::Release);
        drop(feed);
        drop(made);
        tracing::info!(
            "the title's graphics heap {start:#x}+{len:#x}: one buffer in the card's memory, fed from title memory at the \
             title's announcements through the copy queue; nothing compared, nothing fetched back, no guards"
        );
        return true;
    }
}

/// The fed heap, if it holds title memory `[start, start + len)`: another
/// title buffer inside the heap's shares its copy. Lock-free via [`FED`] and
/// [`RANGE`] (set once in [`fill`] before [`RANGE`] is published).
pub(crate) fn holding(start: u64, len: u64) -> Option<Arc<Shadow>> {
    holds(start, len).then(|| FED.get().cloned()).flatten()
}

/// Whether title memory `[at, at + len)` lies in the fed heap (two loads).
pub(crate) fn holds(at: u64, len: u64) -> bool {
    let end = RANGE[1].load(Ordering::Acquire);
    end != 0 && at >= RANGE[0].load(Ordering::Acquire) && at.saturating_add(len) <= end
}

/// The fed heap's copy once its card buffer is made, with no lock: it is
/// made once and never let go (the feed holds it for the run), so what
/// is made on its buffer or answers with it needs no count of its own.
static FED: OnceLock<Arc<Shadow>> = OnceLock::new();

/// [`FED`], if title memory `[at, at + len)` lies in the fed heap.
pub(crate) fn copy_holding(at: u64, len: u64) -> Option<&'static Arc<Shadow>> {
    if !holds(at, len) {
        return None;
    }
    FED.get()
}

/// The card buffer, with the title range it is of (start, bytes), once it
/// is made. Lock-free: `fill` initializes [`FED`] and `RANGE[0]` before
/// releasing `RANGE[1]`.
pub(crate) fn card_buffer() -> Option<(ID3D12Resource, u64, u64)> {
    let end = RANGE[1].load(Ordering::Acquire);
    if end == 0 {
        return None;
    }
    let start = RANGE[0].load(Ordering::Acquire);
    let fed = FED.get()?;
    Some((fed.buffer.clone(), start, end - start))
}

const OUTSIDE_INLINE: usize = 4;

/// Stack-first storage for the disjoint pieces returned by [`outside`].
/// `cards_own` holds only frame heaps 4 and 5 (typically 2–4 ranges), so
/// announcements never heap-allocate under `FEED`.
struct OutsidePieces {
    inline: [(usize, usize); OUTSIDE_INLINE],
    inline_len: usize,
    spilled: Vec<(usize, usize)>,
}

impl OutsidePieces {
    #[inline]
    fn new() -> Self {
        Self {
            inline: [(0, 0); OUTSIDE_INLINE],
            inline_len: 0,
            spilled: Vec::new(),
        }
    }

    #[inline]
    fn push(&mut self, piece: (usize, usize)) {
        if self.inline_len < OUTSIDE_INLINE {
            self.inline[self.inline_len] = piece;
            self.inline_len += 1;
        } else {
            self.spilled.push(piece);
        }
    }

    #[cfg(any(feature = "diagnostics", test))]
    fn iter(&self) -> impl Iterator<Item = &(usize, usize)> {
        self.inline[..self.inline_len]
            .iter()
            .chain(self.spilled.iter())
    }
}

struct OutsideIntoIter {
    inline: [(usize, usize); OUTSIDE_INLINE],
    inline_idx: usize,
    inline_len: usize,
    spilled: std::vec::IntoIter<(usize, usize)>,
}

impl Iterator for OutsideIntoIter {
    type Item = (usize, usize);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.inline_idx < self.inline_len {
            let item = self.inline[self.inline_idx];
            self.inline_idx += 1;
            Some(item)
        } else {
            self.spilled.next()
        }
    }
}

impl IntoIterator for OutsidePieces {
    type Item = (usize, usize);
    type IntoIter = OutsideIntoIter;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        OutsideIntoIter {
            inline: self.inline,
            inline_idx: 0,
            inline_len: self.inline_len,
            spilled: self.spilled.into_iter(),
        }
    }
}

/// `[from, to)` without the ranges in `skip` (sorted and apart), in order.
fn outside(from: usize, to: usize, skip: &[(usize, usize)]) -> OutsidePieces {
    let mut out = OutsidePieces::new();
    visit_outside(from, to, skip, |piece| out.push(piece));
    out
}

/// Direct writes can consume each piece under the same ownership read lock.
/// Staged writes collect them first so they can mutably borrow the feed.
#[inline]
fn visit_outside(
    from: usize,
    to: usize,
    skip: &[(usize, usize)],
    mut visit: impl FnMut((usize, usize)),
) {
    if from >= to {
        return;
    }
    if skip.is_empty() || to <= skip[0].0 || from >= skip[skip.len() - 1].1 {
        visit((from, to));
        return;
    }
    let mut at = from;
    for &(a, b) in skip {
        if b <= at {
            continue;
        }
        if a >= to {
            break;
        }
        if a > at {
            visit((at, a));
        }
        at = at.max(b);
        if at >= to {
            break;
        }
    }
    if at < to {
        visit((at, to));
    }
}

/// These bytes of title memory, `[address, address + len)`, are final now
/// (`event`: what the title's announcement was). Cut to the heap's range:
/// their copy into the card buffer is queued, with the bytes as they are
/// now, ahead of the next host submission; what lies in the card's own
/// ranges ([`cards_own`]) is refused (counted). Before the card buffer is
/// made they are dropped (counted): its first fill carries them. Called
/// from any title thread.
///
/// Where a range needs upload memory not yet made, the feed's lock is let
/// go while it is made ([`Feed`]) and the announcement goes on from that
/// range with the lock taken again, the ranges worked out again with the
/// card's own ranges as they are then. Each range's bytes are taken and
/// its copy queued in one section of the lock, so a later copy of the same
/// bytes holds later bytes.
pub fn written(address: usize, len: usize, event: Event) {
    if len == 0 || !on() {
        return;
    }
    let end = address.saturating_add(len);
    // Outside the heap, once its range is known: no lock.
    let (start, stop) = (
        RANGE[0].load(Ordering::Acquire) as usize,
        RANGE[1].load(Ordering::Acquire) as usize,
    );
    if stop != 0 && (address >= stop || end <= start) {
        return;
    }
    // Direct feed writes straight into the mapped GPU_UPLOAD buffer without
    // taking the global feed lock or queuing copy-queue work.
    if let Some(base) = direct() {
        written_direct(address, end, event, base);
        return;
    }
    // Where the bytes not yet queued begin, and upload memory made for the
    // range there.
    let mut at = address;
    let mut made: Option<Made> = None;
    // Whether this announcement is counted among those refused in part.
    let mut refused = false;
    let unlocked = copy_unlocked();
    loop {
        let mut feed = feed_counted();
        if let Some(base) = direct() {
            drop(feed);
            drop(made);
            written_direct(at, end, event, base);
            return;
        }
        let held = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        let checked = feed.model.is_some();
        #[cfg(not(feature = "diagnostics"))]
        let checked = false;
        if unlocked && !checked {
            DEFERRED.with(|d| *d.borrow_mut() = Some(Vec::new()));
        }
        let Some(heap) = &feed.heap else {
            DEFERRED.with(|d| *d.borrow_mut() = None);
            drop(feed);
            drop(made);
            count(DROPPED, 1);
            count(DROPPED + 1, len as u64);
            return;
        };
        let (start, from, to) = (heap.start, at.max(heap.start), end.min(heap.end));
        // The range that wants upload memory, and where it begins.
        let mut wanted: Option<(Want, usize)> = None;
        if from < to {
            let pieces = outside(from, to, &feed.cards_own);
            let mut kept = 0;
            for (a, b) in pieces {
                match feed.queue(start, a, b, &mut made) {
                    Ok(()) => {
                        kept += b - a;
                        count(2 * event as usize, 1);
                        count(2 * event as usize + 1, (b - a) as u64);
                        // With the check: the differing runs this covers are stated.
                        #[cfg(feature = "diagnostics")]
                        if let Feed {
                            follow,
                            model: Some(model),
                            ..
                        } = &mut *feed
                        {
                            follow.stated(a, b, event, model, start);
                        }
                    }
                    Err(want) => {
                        wanted = Some((want, a));
                        break;
                    }
                }
            }
            // The card's own bytes passed over in this section.
            let passed = wanted.as_ref().map_or(to, |w| w.1) - from;
            if kept < passed {
                if !refused {
                    count(REFUSED, 1);
                    refused = true;
                }
                count(REFUSED + 1, (passed - kept) as u64);
            }
        }
        let deferred = DEFERRED
            .with(|d| d.borrow_mut().take())
            .filter(|list| !list.is_empty());
        if deferred.is_some() {
            TAKING.fetch_add(1, Ordering::AcqRel);
        }
        drop(feed);
        count(HELD_US, held.elapsed().as_micros() as u64);
        if let Some(list) = deferred {
            for (src, dst, copy_len) in list {
                take(src, dst as *mut u8, copy_len);
            }
            store_fence();
            TAKING.fetch_sub(1, Ordering::AcqRel);
        }
        // Made for a range that came out otherwise: dropped unlocked.
        drop(made.take());
        let Some((want, a)) = wanted else { return };
        match want.make() {
            Some(m) => made = Some(m),
            None => {
                no_upload_memory();
                return;
            }
        }
        at = a;
    }
}

/// The layer itself wrote title memory `[at, at + len)` on the CPU (a value
/// a title list writes when it has run, what a card wrote put back, a title
/// copy carried out in memory: `crate::watch::our_write`,
/// `crate::queue::Written`): what of it lies in the fed heap goes up to the
/// card buffer as an announcement does, since title memory is the truth of
/// every byte the CPU writes there.
pub(crate) fn layer_wrote(at: usize, len: usize) {
    let (start, end) = (
        RANGE[0].load(Ordering::Acquire) as usize,
        RANGE[1].load(Ordering::Acquire) as usize,
    );
    if end != 0 && at < end && at.saturating_add(len) > start {
        written(at, len, Event::Layer);
    }
}

/// The set of title address ranges `[from, to)` the card alone writes (the
/// title's frame heaps 4 and 5) is now `ranges`: what an announcement holds
/// there is refused ([`written`]). The hooks tell it at each frame flip.
pub fn cards_own(ranges: &[(usize, usize)]) {
    let mut own: Vec<(usize, usize)> = ranges.iter().copied().filter(|&(a, b)| a < b).collect();
    own.sort_unstable();
    let mut joined: Vec<(usize, usize)> = Vec::with_capacity(own.len());
    for (a, b) in own {
        match joined.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => joined.push((a, b)),
        }
    }
    CARDS_OWN
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .clone_from(&joined);
    CARDS_OWN_ANY.store(!joined.is_empty(), Ordering::Release);
    feed().cards_own = joined;
}

/// Whether `[at, at + len)` intersects any range the card alone writes
/// (`cards_own`: frame heaps 4 and 5). Before the first flip has published
/// those ranges ([`CARDS_OWN_ANY`]) every read that is not empty answers
/// yes: the loading screen's reads then take the card's copy, not the CPU's
/// copy of bytes only the card wrote. A range past the end of the address
/// space answers yes too. Ported from skuza-oss/vodka 60e4ffd
/// (GPL-3.0-or-later).
pub(crate) fn touches_cards_own(at: u64, len: u64) -> bool {
    if len == 0 {
        return false;
    }
    if !CARDS_OWN_ANY.load(Ordering::Acquire) {
        return true;
    }
    let own = CARDS_OWN.read().unwrap_or_else(|e| e.into_inner());
    touches_ranges(at, len, &own)
}

/// [`touches_cards_own`] against the joined, sorted ranges `own`.
fn touches_ranges(at: u64, len: u64, own: &[(usize, usize)]) -> bool {
    let Some(to) = at.checked_add(len) else {
        return true;
    };
    let (Ok(from), Ok(to)) = (usize::try_from(at), usize::try_from(to)) else {
        return true;
    };
    let i = own.partition_point(|&(_, b)| b <= from);
    own.get(i).is_some_and(|&(a, _)| a < to)
}

/// The heap's named parts are now `named` (the title's frame heaps' buffers
/// and pools, as the hooks know them): the check reports the bytes that
/// differ by them. The hooks tell it at each frame flip.
pub fn regions(named: &[Region]) {
    #[cfg(feature = "diagnostics")]
    if check_on() {
        let mut feed = feed();
        if feed.regions.len() != named.len()
            || feed
                .regions
                .iter()
                .zip(named)
                .any(|(a, b)| (a.from, a.to) != (b.from, b.to))
        {
            feed.regions = named.to_vec();
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = named;
}

/// The title's frame heaps flipped (after the flip's own [`written`]
/// calls): with the check, title memory is compared with what went up, the
/// flip is counted ([`FLIPS`]), and the differing ranges of lists' reads
/// that are followed far enough are settled ([`Follow::flipped`]).
pub fn flipped() {
    #[cfg(feature = "diagnostics")]
    crate::passrec::flip();
    #[cfg(feature = "diagnostics")]
    if check_on() && on() {
        check();
        let flips = FLIPS.fetch_add(1, Ordering::Relaxed) + 1;
        let lines = feed().follow.flipped(flips);
        for line in lines {
            tracing::debug!("{line}");
        }
    }
}

/// The check's counts since the last report: flips checked, bytes that
/// differed, the 4 KiB pages they lay in, and of the bytes those in the
/// card's own ranges.
#[cfg(feature = "diagnostics")]
static CHECKED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// At a flip, with the check: title memory over the heap's range but the
/// transient pool against the model, under the feed's lock (no announcement
/// changes either meanwhile). One line when something differs: the bytes,
/// the 4 KiB pages they lie in, those in the card's own ranges, and the
/// first sixteen differing bytes with what went up and what is there now.
#[cfg(feature = "diagnostics")]
fn check() {
    const CHUNK: usize = 1 << 20;
    let feed = feed();
    let (Some(heap), Some(model)) = (&feed.heap, &feed.model) else {
        return;
    };
    let transient = (
        TRANSIENT[0].load(Ordering::Relaxed) as usize,
        TRANSIENT[1].load(Ordering::Relaxed) as usize,
    );
    // Not before the transient pool is known: its pages would be compared.
    if transient.0 >= transient.1 {
        return;
    }
    let skip = [transient];
    // The bytes that differ, by named part; the last count is of those in
    // none.
    let mut by_part = vec![0u64; feed.regions.len() + 1];
    let own = |at: usize| {
        let i = feed.cards_own.partition_point(|&(_, b)| b <= at);
        feed.cards_own.get(i).is_some_and(|&(a, _)| a <= at)
    };
    let mut now = vec![0u8; CHUNK];
    let (mut bytes, mut pages, mut in_own, mut unread) = (0u64, 0u64, 0u64, 0u64);
    let mut last_page = usize::MAX;
    // The first differing bytes: the address, what went up, what title
    // memory holds.
    let mut first: Vec<(usize, u8, u8)> = Vec::new();
    for (a, b) in outside(heap.start, heap.end, &skip) {
        let mut at = a;
        while at < b {
            let n = (b - at).min(CHUNK);
            let now = &mut now[..n];
            if !crate::safecopy::copy_known(at as *const u8, now.as_mut_ptr(), n)
                && !crate::host::read_title(at as *const u8, now)
            {
                unread += n as u64;
                at += n;
                continue;
            }
            let was = &model[at - heap.start..at - heap.start + n];
            if now != was {
                for (i, (&is, &went)) in
                    now.iter().zip(was).enumerate().filter(|(_, (x, y))| x != y)
                {
                    let address = at + i;
                    bytes += 1;
                    if address >> 12 != last_page {
                        last_page = address >> 12;
                        pages += 1;
                    }
                    in_own += u64::from(own(address));
                    let part = feed
                        .regions
                        .iter()
                        .position(|r| (r.from..r.to).contains(&address));
                    by_part[part.unwrap_or(feed.regions.len())] += 1;
                    if first.len() < 16 {
                        first.push((address, went, is));
                    }
                }
            }
            at += n;
        }
    }
    let parts: Vec<String> = by_part
        .iter()
        .enumerate()
        .filter(|(_, n)| **n > 0)
        .map(|(i, n)| {
            format!(
                "{} {n}",
                feed.regions
                    .get(i)
                    .map_or("elsewhere in the heap", |r| r.name)
            )
        })
        .collect();
    drop(feed);
    for (c, v) in CHECKED.iter().zip([1, bytes, pages, in_own]) {
        c.fetch_add(v, Ordering::Relaxed);
    }
    if bytes > 0 || unread > 0 {
        let first: Vec<String> = first
            .iter()
            .map(|(a, went, is)| format!("{a:#x} {went:02x}>{is:02x}"))
            .collect();
        tracing::debug!(
            "the fed graphics heap at the flip: {bytes} bytes of title memory differ from what went up, in {pages} pages \
             of 4 KiB, {in_own} of them in the card's own ranges; by part: {}; the first (address, the byte that went \
             up > the byte there now) {}; {unread} bytes could not be read",
            parts.join(", "),
            first.join(", ")
        );
    }
}

/// The frame heaps' flips since the check began ([`flipped`]): the clock
/// the check measures lists and announcements by. The title records the
/// lists of frame k between the flip that begins k and the next one, and
/// states frame k's frame-heap bytes final at its write-back job (after
/// the first flip) and at the next flip's ranges.
#[cfg(feature = "diagnostics")]
static FLIPS: AtomicU64 = AtomicU64::new(0);

/// A program whose bind asked for a range: its stage and the first 8 bytes
/// of its hash, as other lines print programs.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Program {
    stage: &'static str,
    hash: u64,
}

#[cfg(feature = "diagnostics")]
fn program_words(program: Option<Program>) -> String {
    match program {
        Some(p) => format!("{} {:016x}", p.stage, p.hash),
        None => "no program (a bind outside a stage's roots and tables)".to_owned(),
    }
}

#[cfg(feature = "diagnostics")]
thread_local! {
    /// With the check: the program whose stage this thread binds
    /// ([`Binding`]).
    static PROGRAM: std::cell::Cell<Option<Program>> = const { std::cell::Cell::new(None) };
    /// With the check: the submission this thread prepares: its host
    /// queue ([`Submitting`], `usize::MAX` none), and whether its lists are
    /// a part a queue held behind a wait and released ([`Released`]).
    static SUBMITTING: std::cell::Cell<(usize, bool)> = const { std::cell::Cell::new((usize::MAX, false)) };
}

/// With the check, while a stage of a draw or dispatch is bound
/// (`crate::draw`, `State::bind`): the asks of the fed heap this thread
/// makes meanwhile are that stage's program's. Nothing without the check.
#[cfg(feature = "diagnostics")]
#[must_use]
pub(crate) struct Binding(Option<Option<Program>>);

#[cfg(feature = "diagnostics")]
impl Binding {
    /// The stage `stage` of the program whose hash is `hash` (as logged).
    pub(crate) fn stage(stage: &'static str, hash: &str) -> Binding {
        if !check_on() {
            return Binding(None);
        }
        let hash = hash
            .get(..16)
            .and_then(|h| u64::from_str_radix(h, 16).ok())
            .unwrap_or(0);
        Binding(Some(PROGRAM.replace(Some(Program { stage, hash }))))
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Binding {
    fn drop(&mut self) {
        if let Some(before) = self.0.take() {
            PROGRAM.set(before);
        }
    }
}

/// With the check, while `Host::submit` prepares a submission on this
/// thread: the host queue its lists go to (`crate::queues`).
#[cfg(feature = "diagnostics")]
#[must_use]
pub(crate) struct Submitting(Option<usize>);

#[cfg(feature = "diagnostics")]
impl Submitting {
    pub(crate) fn to(queue: usize) -> Submitting {
        if !check_on() {
            return Submitting(None);
        }
        let (before, held) = SUBMITTING.get();
        SUBMITTING.set((queue, held));
        Submitting(Some(before))
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Submitting {
    fn drop(&mut self) {
        if let Some(before) = self.0.take() {
            SUBMITTING.set((before, SUBMITTING.get().1));
        }
    }
}

/// With the check, while a part a queue held behind a wait is submitted
/// (`crate::queue::release_held`): its lists are such a part.
#[cfg(feature = "diagnostics")]
#[must_use]
pub(crate) struct Released(Option<bool>);

#[cfg(feature = "diagnostics")]
impl Released {
    pub(crate) fn part() -> Released {
        if !check_on() {
            return Released(None);
        }
        let (queue, before) = SUBMITTING.get();
        SUBMITTING.set((queue, true));
        Released(Some(before))
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Released {
    fn drop(&mut self) {
        if let Some(before) = self.0.take() {
            SUBMITTING.set((SUBMITTING.get().0, before));
        }
    }
}

/// Who asked for a range: the bind's kind (`crate::askwhy`), and the
/// program whose bind it was.
#[cfg(feature = "diagnostics")]
type Asker = (&'static str, Option<Program>);

/// With the check: the ranges of the fed heap a list's binds read (each
/// ask of the fed heap's copy, `Shadow::refresh`), each once, compared with
/// the model at the list's submission ([`Reads::check`]). Left out: asks
/// that declare no size, asks of what the card writes (unordered views, a
/// copy's destination), asks spanning a whole copy, and asks of more than
/// [`reads::WIDEST`] bytes (a view of a pool, a frame heap or the heap
/// itself that its stage reads a part of by an index: most of it is other
/// lists' memory, some still being written), each counted. A range asked
/// for twice in a list is its first asker's.
#[cfg(feature = "diagnostics")]
#[derive(Default)]
pub(crate) struct Reads {
    /// The first address, the bytes, and who asked.
    ranges: Vec<(u64, u64, Asker)>,
    seen: std::collections::HashSet<(u64, u64)>,
    /// [`FLIPS`] when the first range was noted: the frame the list's
    /// binds were recorded in.
    recorded: u64,
}

/// The reads' counts since the last report: ranges compared and their
/// bytes; ranges that differed, their differing bytes, and of the ranges
/// those in the transient pool; asks left out for no size, for their kind;
/// ranges cut for the card's own memory; ranges that could not be read;
/// asks left out for their width.
#[cfg(feature = "diagnostics")]
static READS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
#[cfg(feature = "diagnostics")]
mod reads {
    pub(super) const RANGES: usize = 0;
    pub(super) const BYTES: usize = 1;
    pub(super) const DIFFER: usize = 2;
    pub(super) const DIFFER_BYTES: usize = 3;
    pub(super) const DIFFER_TRANSIENT: usize = 4;
    pub(super) const NO_SIZE: usize = 5;
    pub(super) const KIND: usize = 6;
    pub(super) const OWN: usize = 7;
    pub(super) const UNREAD: usize = 8;
    pub(super) const WIDE: usize = 9;
    /// The bytes of the widest ask compared.
    pub(super) const WIDEST: u64 = 1 << 20;
    /// The differing ranges said in full between two reports, at most:
    /// this many for each part of the heap, none of them said before (the
    /// ranges of a run's start do not use up the world's).
    pub(super) const SAID_MOST: u32 = 8;
    /// And in a whole run, at most: each differing range is looked for
    /// among those said.
    pub(super) const SAID_IN_ALL: usize = 1024;
    /// The readers the report names, the most differing ranges first.
    pub(super) const READERS_SAID: usize = 16;
}

/// The list being submitted, for the check ([`Reads::check`]): its host
/// queue (`usize::MAX`: not known), whether it is a part a queue held and
/// released, its submission's number (`crate::host::started`), and
/// [`FLIPS`] when its binds were recorded.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
struct Sent {
    queue: usize,
    held: bool,
    number: u64,
    recorded: u64,
}

/// A reader of a differing range in the tally: who asked, the heap's part,
/// the host queue, whether the list was a released part, and whether it was
/// submitted after a flip that followed the recording of its binds.
#[cfg(feature = "diagnostics")]
type ReaderKey = (Asker, &'static str, usize, bool, bool);

/// The differing ranges and their differing bytes since the last report, by
/// reader.
#[cfg(feature = "diagnostics")]
static READS_BY: Mutex<Vec<(ReaderKey, (u64, u64))>> = Mutex::new(Vec::new());

/// The differing ranges said in full so far (their first address and
/// bytes), and how many of each part of the heap since the last report
/// ([`reads::SAID_MOST`]).
#[cfg(feature = "diagnostics")]
type Said = (Vec<(usize, usize)>, Vec<(&'static str, u32)>);
#[cfg(feature = "diagnostics")]
static READS_SAID: Mutex<Said> = Mutex::new((Vec::new(), Vec::new()));

/// Whether the differing range `[a, b)` in `part` is to be said in full:
/// not said before, and its part's count not full.
#[cfg(feature = "diagnostics")]
fn say(a: usize, b: usize, part: &'static str) -> bool {
    let mut said = READS_SAID.lock().unwrap_or_else(|e| e.into_inner());
    let (ranges, parts) = &mut *said;
    if ranges.len() >= reads::SAID_IN_ALL || ranges.contains(&(a, b - a)) {
        return false;
    }
    let at = match parts.iter().position(|(p, _)| *p == part) {
        Some(at) => at,
        None => {
            parts.push((part, 0));
            parts.len() - 1
        }
    };
    if parts[at].1 >= reads::SAID_MOST {
        return false;
    }
    parts[at].1 += 1;
    ranges.push((a, b - a));
    true
}

#[cfg(feature = "diagnostics")]
impl Reads {
    /// A bind asks for `len` bytes at title address `address` of the fed
    /// heap (cut to the heap's end), by `ask`, for the program this thread
    /// binds ([`Binding`]).
    pub(crate) fn note(&mut self, address: u64, len: u64, ask: crate::askwhy::Ask) {
        use crate::askwhy::Who;
        if matches!(
            ask.who(),
            Who::RootUav | Who::TableUav | Who::CopyDest | Who::HeapViews | Who::RtWhole
        ) {
            READS[reads::KIND].fetch_add(1, Ordering::Relaxed);
            return;
        }
        let Some(declared) = ask.declared() else {
            READS[reads::NO_SIZE].fetch_add(1, Ordering::Relaxed);
            return;
        };
        let len = len.min(declared);
        if len > reads::WIDEST {
            READS[reads::WIDE].fetch_add(1, Ordering::Relaxed);
            return;
        }
        if len != 0 && self.seen.insert((address, len)) {
            if self.ranges.is_empty() {
                self.recorded = FLIPS.load(Ordering::Relaxed);
            }
            self.ranges
                .push((address, len, (ask.who_words(), PROGRAM.get())));
        }
    }

    /// At the list's submission, before the copies queued are sent: each
    /// range's bytes in title memory against the model, the submission
    /// as this thread prepares it ([`Submitting`], [`Released`]).
    pub(crate) fn check(&mut self) {
        if !self.ranges.is_empty() {
            let (queue, held) = SUBMITTING.get();
            compare(
                &self.ranges,
                Sent {
                    queue,
                    held,
                    number: crate::host::started(),
                    recorded: self.recorded,
                },
            );
        }
        self.ranges.clear();
        self.seen.clear();
    }

    /// At the list's reset.
    pub(crate) fn reuse(&mut self) {
        use crate::host::Reuse;
        self.ranges.reuse();
        self.seen.reuse();
    }
}

/// Differing bytes less than this far apart are one run.
#[cfg(feature = "diagnostics")]
const RUN_GAP: usize = 16;
/// The runs of a differing range said and followed, at most: its first.
#[cfg(feature = "diagnostics")]
const RUNS: usize = 8;
/// The bytes of title memory kept from a run's start at the submission,
/// against which an announcement's are held ([`Stated::same`]).
#[cfg(feature = "diagnostics")]
const SAMPLE: usize = 16;
/// The flips after a submission over which its differing ranges are
/// followed: as many as a frame heap has buffers at most, so a range of a
/// frame heap is not followed into its buffer's next frame.
#[cfg(feature = "diagnostics")]
const FOLLOW_FLIPS: u64 = 3;
/// The differing ranges followed at once, at most; more are counted.
#[cfg(feature = "diagnostics")]
const FOLLOW_MOST: usize = 4096;

/// An announcement ([`written`]) that covered the first byte of a run of
/// differing bytes after the list's submission.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
struct Stated {
    event: Event,
    /// Whether the list's flight had landed (`crate::host::finished`).
    landed: bool,
    /// Flips between the submission and the announcement.
    flips: u64,
    /// Whether the announcement carried, from the run's start, the bytes
    /// title memory held at the submission: the bytes the list was sent
    /// beside are the ones the title stated final then.
    same: bool,
}

/// A run of differing bytes of a followed range: title memory `[from, to)`,
/// the first [`SAMPLE`] bytes from `from` at the submission (`n` of them),
/// and the first announcement that covered `from`.
#[cfg(feature = "diagnostics")]
struct Run {
    from: usize,
    to: usize,
    now: [u8; SAMPLE],
    n: u8,
    stated: Option<Stated>,
}

/// A differing range of a list's reads, followed from the list's
/// submission until each of its runs is stated or [`FOLLOW_FLIPS`] flips
/// have passed.
#[cfg(feature = "diagnostics")]
struct Followed {
    /// Its number in the lines.
    id: u64,
    /// Whether the range was said in full: its outcome is said too.
    said: bool,
    /// Title memory `[at, at + len)`, in the heap's part `part`.
    at: usize,
    len: usize,
    part: &'static str,
    asker: Asker,
    sent: Sent,
    /// [`FLIPS`] at the submission.
    flip: u64,
    runs: Vec<Run>,
    /// The range's runs beyond those followed.
    more: u32,
}

#[cfg(feature = "diagnostics")]
impl Followed {
    /// The line said when a range said in full is settled.
    fn line(&self) -> String {
        let stated = self.runs.iter().filter(|r| r.stated.is_some()).count();
        let runs: Vec<String> = self
            .runs
            .iter()
            .map(|r| {
                let place = format!("+{:#x} ({} bytes)", r.from - self.at, r.to - r.from);
                match r.stated {
                    None => format!("{place}: not stated"),
                    Some(s) => format!(
                        "{place}: {} {} {} flips after the submission, {} bytes",
                        s.event.words(),
                        if s.landed {
                            "after its flight landed,"
                        } else {
                            "before its flight landed,"
                        },
                        s.flips,
                        if s.same { "the same" } else { "other" },
                    ),
                }
            })
            .collect();
        format!(
            "the fed graphics heap's range {} ({:#x} bytes at {:#x} in {}, read by a {} of {}, submission {}) followed to the \
             title's statements: {stated} of its first {} runs of differing bytes (of {}) stated by the flip {FOLLOW_FLIPS} \
             after the submission: {}",
            self.id,
            self.len,
            self.at,
            self.part,
            self.asker.0,
            program_words(self.asker.1),
            self.sent.number,
            self.runs.len(),
            self.runs.len() + self.more as usize,
            runs.join(", "),
        )
    }
}

/// The outcome of a settled range, by its first run: stated before the
/// list's flight landed (the same bytes, other bytes), after it landed and
/// before the next flip (same, other), by flip [`FOLLOW_FLIPS`] (same,
/// other), or not by then.
#[cfg(feature = "diagnostics")]
const OUTCOMES: usize = 7;

#[cfg(feature = "diagnostics")]
fn outcome(stated: Option<Stated>) -> usize {
    match stated {
        Some(s) if !s.landed => usize::from(!s.same),
        Some(s) if s.flips == 0 => 2 + usize::from(!s.same),
        Some(s) => 4 + usize::from(!s.same),
        None => 6,
    }
}

/// The ranges settled since the last report, by the heap's part, whether
/// the list was submitted after a flip that followed its recording, and
/// whether it was a released part ([`outcome`]); and the differing ranges
/// not followed ([`FOLLOW_MOST`]).
#[cfg(feature = "diagnostics")]
type OutcomeKey = (&'static str, bool, bool);
#[cfg(feature = "diagnostics")]
static SETTLED: Mutex<Vec<(OutcomeKey, [u64; OUTCOMES])>> = Mutex::new(Vec::new());
#[cfg(feature = "diagnostics")]
static UNFOLLOWED: AtomicU64 = AtomicU64::new(0);

/// The differing ranges being followed, under the feed's lock: a range is
/// added at its list's submission ([`compare`]), every announcement queued
/// marks the runs whose first byte it covers ([`Follow::stated`]), and at
/// each flip the ranges whose runs are all stated, or whose
/// [`FOLLOW_FLIPS`] flips have passed, are settled ([`Follow::flipped`]).
#[cfg(feature = "diagnostics")]
struct Follow {
    ranges: Vec<Followed>,
    /// Each followed run's first byte, its range's place in `ranges` and
    /// its place in that range's runs; sorted by the first byte when
    /// `sorted`.
    index: Vec<(usize, u32, u8)>,
    sorted: bool,
    next: u64,
}

#[cfg(feature = "diagnostics")]
impl Follow {
    const fn new() -> Follow {
        Follow {
            ranges: Vec::new(),
            index: Vec::new(),
            sorted: true,
            next: 0,
        }
    }

    /// A differing range `[at, at + now.len())` of a list's reads at its
    /// submission: `runs` its first runs of differing bytes (offsets from
    /// `at`), `more` the others, `now` title memory over it. Its number,
    /// unless [`FOLLOW_MOST`] are followed already.
    #[allow(clippy::too_many_arguments)]
    fn add(
        &mut self,
        at: usize,
        now: &[u8],
        part: &'static str,
        asker: Asker,
        sent: Sent,
        runs: &[(usize, usize)],
        more: u32,
        said: bool,
    ) -> Option<u64> {
        if self.ranges.len() >= FOLLOW_MOST {
            UNFOLLOWED.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        let id = self.next;
        self.next += 1;
        let place = self.ranges.len() as u32;
        let index = &mut self.index;
        let runs = runs
            .iter()
            .enumerate()
            .map(|(k, &(from, to))| {
                let n = SAMPLE.min(now.len() - from);
                let mut sample = [0; SAMPLE];
                sample[..n].copy_from_slice(&now[from..from + n]);
                index.push((at + from, place, k as u8));
                Run {
                    from: at + from,
                    to: at + to,
                    now: sample,
                    n: n as u8,
                    stated: None,
                }
            })
            .collect();
        self.sorted = false;
        self.ranges.push(Followed {
            id,
            said,
            at,
            len: now.len(),
            part,
            asker,
            sent,
            flip: FLIPS.load(Ordering::Relaxed),
            runs,
            more,
        });
        Some(id)
    }

    /// An announcement `event` of `[from, to)` was queued, its bytes now in
    /// `model` (the heap's from `start`): each followed run whose first
    /// byte it covers and that nothing stated yet is stated by it.
    fn stated(&mut self, from: usize, to: usize, event: Event, model: &[u8], start: usize) {
        if self.index.is_empty() {
            return;
        }
        if !self.sorted {
            self.index.sort_unstable_by_key(|r| r.0);
            self.sorted = true;
        }
        let Follow { ranges, index, .. } = self;
        let (flips, finished) = (FLIPS.load(Ordering::Relaxed), crate::host::finished());
        let first = index.partition_point(|r| r.0 < from);
        for &(at, place, k) in index[first..].iter().take_while(|r| r.0 < to) {
            let range = &mut ranges[place as usize];
            let run = &mut range.runs[usize::from(k)];
            if run.stated.is_some() {
                continue;
            }
            let n = usize::from(run.n).min(to - at);
            run.stated = Some(Stated {
                event,
                landed: finished >= range.sent.number,
                flips: flips.saturating_sub(range.flip),
                same: model[at - start..at - start + n] == run.now[..n],
            });
        }
    }

    /// Flip `now` ([`FLIPS`]): the ranges whose runs are all stated, or
    /// whose [`FOLLOW_FLIPS`] flips have passed, are settled and counted;
    /// the lines of those said in full come back.
    fn flipped(&mut self, now: u64) -> Vec<String> {
        let mut lines = Vec::new();
        let before = self.ranges.len();
        let mut settled = SETTLED.lock().unwrap_or_else(|e| e.into_inner());
        self.ranges.retain(|r| {
            if now < r.flip + FOLLOW_FLIPS && r.runs.iter().any(|run| run.stated.is_none()) {
                return true;
            }
            let key = (r.part, r.flip > r.sent.recorded, r.sent.held);
            let at = match settled.iter().position(|(k, _)| *k == key) {
                Some(at) => at,
                None => {
                    settled.push((key, [0; OUTCOMES]));
                    settled.len() - 1
                }
            };
            settled[at].1[outcome(r.runs.first().and_then(|run| run.stated))] += 1;
            if r.said {
                lines.push(r.line());
            }
            false
        });
        if self.ranges.len() != before {
            self.index.clear();
            for (place, r) in self.ranges.iter().enumerate() {
                for (k, run) in r.runs.iter().enumerate() {
                    self.index.push((run.from, place as u32, k as u8));
                }
            }
            self.sorted = false;
        }
        lines
    }
}

/// The ranges a list being submitted reads in the fed heap (the first
/// address, the bytes, who asked), outside the card's own: title memory now
/// against the model, under the feed's lock (every announcement so far is
/// in the model, and its copy goes ahead of the submission). A range that
/// differs is counted by its reader ([`ReaderKey`]), followed ([`Follow`]),
/// and the first [`reads::SAID_MOST`] apart ones of each part since the
/// last report are said with
/// the list's submission, the runs of differing bytes, and sixteen bytes of
/// both from the first that differs.
#[cfg(feature = "diagnostics")]
fn compare(ranges: &[(u64, u64, Asker)], sent: Sent) {
    let add = |at: usize, n: u64| {
        READS[at].fetch_add(n, Ordering::Relaxed);
    };
    let mut feed = feed();
    let Feed {
        heap,
        model,
        follow,
        cards_own,
        regions,
        ..
    } = &mut *feed;
    let (Some(heap), Some(model)) = (heap.as_ref(), model.as_ref()) else {
        return;
    };
    let transient = (
        TRANSIENT[0].load(Ordering::Relaxed) as usize,
        TRANSIENT[1].load(Ordering::Relaxed) as usize,
    );
    let late = FLIPS.load(Ordering::Relaxed).saturating_sub(sent.recorded);
    let mut now: Vec<u8> = Vec::new();
    for &(address, len, asker) in ranges {
        let (from, to) = (
            (address as usize).max(heap.start),
            (address.saturating_add(len) as usize).min(heap.end),
        );
        if from >= to {
            continue;
        }
        let pieces = outside(from, to, cards_own.as_slice());
        if pieces.iter().map(|&(a, b)| b - a).sum::<usize>() < to - from {
            add(reads::OWN, 1);
        }
        for (a, b) in pieces {
            now.resize(b - a, 0);
            if !crate::safecopy::copy_known(a as *const u8, now.as_mut_ptr(), b - a)
                && !crate::host::read_title(a as *const u8, &mut now)
            {
                add(reads::UNREAD, 1);
                continue;
            }
            add(reads::RANGES, 1);
            add(reads::BYTES, (b - a) as u64);
            let went = &model[a - heap.start..b - heap.start];
            if now.as_slice() == went {
                continue;
            }
            // The differing bytes, and their runs (offsets from `a`): the
            // first [`RUNS`] kept, the others counted.
            let mut runs: Vec<(usize, usize)> = Vec::new();
            let (mut differing, mut more, mut end, mut kept) = (0u64, 0u32, None::<usize>, false);
            for (i, _) in now
                .iter()
                .zip(went)
                .enumerate()
                .filter(|(_, (x, y))| x != y)
            {
                differing += 1;
                if end.is_some_and(|e| i < e + RUN_GAP) {
                    if kept && let Some(run) = runs.last_mut() {
                        run.1 = i + 1;
                    }
                } else {
                    kept = runs.len() < RUNS;
                    if kept {
                        runs.push((i, i + 1));
                    } else {
                        more += 1;
                    }
                }
                end = Some(i + 1);
            }
            let first = runs.first().map_or(0, |r| r.0);
            let in_transient = (transient.0..transient.1).contains(&a);
            let part = if in_transient {
                "the transient pool"
            } else {
                regions
                    .iter()
                    .find(|r| (r.from..r.to).contains(&a))
                    .map_or("elsewhere in the heap", |r| r.name)
            };
            add(reads::DIFFER, 1);
            add(reads::DIFFER_BYTES, differing);
            add(reads::DIFFER_TRANSIENT, u64::from(in_transient));
            {
                let key = (asker, part, sent.queue, sent.held, late > 0);
                let mut by = READS_BY.lock().unwrap_or_else(|e| e.into_inner());
                match by.iter_mut().find(|(k, _)| *k == key) {
                    Some((_, n)) => {
                        n.0 += 1;
                        n.1 += differing;
                    }
                    None => by.push((key, (1, differing))),
                }
            }
            let said = say(a, b, part);
            let id = follow.add(a, &now, part, asker, sent, &runs, more, said);
            if said {
                let hex = |bytes: &[u8]| {
                    bytes[first..bytes.len().min(first + 16)]
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect::<String>()
                };
                let places: Vec<String> = runs
                    .iter()
                    .map(|&(x, y)| format!("+{x:#x} ({} bytes)", y - x))
                    .collect();
                tracing::warn!(
                    "the fed graphics heap at a list's submission (frame {}, submission {} to the {} queue{}, {late} flips after \
                     its binds were recorded): the {:#x} bytes at {a:#x} in {part} that a {} of {} reads differ from what \
                     went up in {differing} bytes, in {} runs (bytes under {RUN_GAP} apart are one run), the first {}; at \
                     +{first:#x}: went up {}, there now {}; the ask was {len:#x} bytes at {address:#x}; {}",
                    crate::frame::current(),
                    sent.number,
                    queue_words(sent.queue),
                    if sent.held {
                        ", a part held behind a wait and released"
                    } else {
                        ""
                    },
                    b - a,
                    asker.0,
                    program_words(asker.1),
                    runs.len() + more as usize,
                    places.join(", "),
                    hex(went),
                    hex(&now),
                    match id {
                        Some(id) => format!("followed as range {id}"),
                        None => format!("not followed ({FOLLOW_MOST} are)"),
                    },
                );
            }
        }
    }
}

/// A host queue's name for the check's lines.
#[cfg(feature = "diagnostics")]
fn queue_words(queue: usize) -> &'static str {
    if queue == usize::MAX {
        "unknown"
    } else {
        crate::queues::name(queue)
    }
}

/// The diagnostics report's lines of the check ([`CHECKED`], [`READS`],
/// [`SETTLED`]), per frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if !check_on() {
        return;
    }
    let [flips, bytes, pages, own] = CHECKED
        .each_ref()
        .map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    tracing::debug!(
        "the fed graphics heap's check per frame: {flips:.2} flips checked, {bytes:.0} bytes of title memory differing \
         from what went up, in {pages:.1} pages of 4 KiB, {own:.0} of the bytes in the card's own ranges"
    );
    let r = READS
        .each_ref()
        .map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    let mut by = std::mem::take(&mut *READS_BY.lock().unwrap_or_else(|e| e.into_inner()));
    by.sort_unstable_by_key(|&(_, (ranges, _))| std::cmp::Reverse(ranges));
    let (named, rest) = by.split_at(by.len().min(reads::READERS_SAID));
    let mut readers: Vec<String> = named
        .iter()
        .map(
            |&(((who, program), part, queue, held, late), (ranges, bytes))| {
                format!(
                    "a {who} of {} in {part}, {} queue{}{}: {ranges} ({bytes} bytes)",
                    program_words(program),
                    queue_words(queue),
                    if held { ", released parts" } else { "" },
                    if late {
                        ", submitted after a flip since their recording"
                    } else {
                        ""
                    },
                )
            },
        )
        .collect();
    if !rest.is_empty() {
        readers.push(format!(
            "{} other readers: {} ({} bytes)",
            rest.len(),
            rest.iter().map(|(_, (n, _))| n).sum::<u64>(),
            rest.iter().map(|(_, (_, b))| b).sum::<u64>()
        ));
    }
    tracing::debug!(
        "the fed graphics heap's reads at lists' submissions per frame: {:.1} ranges ({:.2} MB) of binds compared with \
         what went up, {:.2} differing ({:.1} bytes), {:.2} of them in the transient pool; not compared: {:.1} asks with \
         no size, {:.1} of what the card writes or of a whole copy, {:.1} wider than {} bytes, {:.2} ranges cut for the \
         card's own memory, {:.2} not readable; differing since the last line, by reader (ranges, not per frame): [{}]; \
         said in full since the start {} (at most {} apart ones of each part between two lines)",
        r[reads::RANGES],
        r[reads::BYTES] / 1e6,
        r[reads::DIFFER],
        r[reads::DIFFER_BYTES],
        r[reads::DIFFER_TRANSIENT],
        r[reads::NO_SIZE],
        r[reads::KIND],
        r[reads::WIDE],
        reads::WIDEST,
        r[reads::OWN],
        r[reads::UNREAD],
        readers.join(", "),
        READS_SAID.lock().unwrap_or_else(|e| e.into_inner()).0.len(),
        reads::SAID_MOST,
    );
    READS_SAID
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .1
        .clear();
    let settled = std::mem::take(&mut *SETTLED.lock().unwrap_or_else(|e| e.into_inner()));
    let settled: Vec<String> = settled
        .iter()
        .map(|&((part, late, held), n)| {
            format!(
                "{part}, lists submitted {}{}: before their flights landed {}/{}, after and before the next flip {}/{}, by \
                 flip {FOLLOW_FLIPS} {}/{}, not stated {}",
                if late { "after a flip since their recording" } else { "in the frame they were recorded in" },
                if held { ", released parts" } else { "" },
                n[0],
                n[1],
                n[2],
                n[3],
                n[4],
                n[5],
                n[6],
            )
        })
        .collect();
    tracing::debug!(
        "the fed graphics heap's differing ranges settled since the last line (ranges, not per frame), by the first \
         announcement after the submission that covered the first byte of their first run of differing bytes, the \
         same/other bytes as title memory held there at the submission: [{}]; {} differing ranges not followed",
        settled.join("; "),
        UNFOLLOWED.swap(0, Ordering::Relaxed),
    );
}

/// For the frame line, when the heap is fed: per frame, the writes
/// and their megabytes by [`Event`], the ranges refused and dropped, and
/// the microseconds announcements held the feed's lock. (What the copy
/// queue was sent, and the submissions put behind it: `crate::host`
/// `copy_line`.)
pub(crate) fn line(frames: f64) {
    let c: [u64; 2 * EVENTS + 6] = std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed));
    if !made() {
        return;
    }
    let n = |v: u64| v as f64 / frames;
    let mb = |v: u64| v as f64 / 1e6 / frames;
    let e = |event: Event| (n(c[2 * event as usize]), mb(c[2 * event as usize + 1]));
    let [w, f, r, k, t, m, p, i, l] = [
        Event::WriteBack,
        Event::Flip,
        Event::TransientRelease,
        Event::TransientKick,
        Event::TransientRetired,
        Event::Material,
        Event::RecordPool,
        Event::InstanceLists,
        Event::Layer,
    ]
    .map(e);
    let waits: [u64; 3] = std::array::from_fn(|i| LOCK_WAITS[i].swap(0, Ordering::Relaxed));
    let sends: [u64; 2] = std::array::from_fn(|i| SEND_WAITS[i].swap(0, Ordering::Relaxed));
    // Both paths count written ranges. Only staging can send copy commands,
    // and several staged ranges can coalesce into one command.
    let writes = if direct().is_some() {
        "direct writes"
    } else {
        "staged writes"
    };
    if crate::cardzones::times() {
        let copies: f64 = (0..EVENTS).map(|k| n(c[2 * k])).sum();
        let bytes: f64 = (0..EVENTS).map(|k| mb(c[2 * k + 1])).sum();
        tracing::info!(
            "the fed graphics heap per frame (REVIVE_CARD_TIMES): {writes} {copies:.0} ({bytes:.2} MB), at cache \
             write-backs {:.0} ({:.2} MB); the feed's lock held by announcements {:.0} us, waited for by announcements \
             {:.0} us in {:.1} waits (the longest {} us since the last line); sends that waited for copies still \
             taken with the lock let go {:.2}, {:.0} us",
            w.0,
            w.1,
            n(c[HELD_US]),
            n(waits[1]),
            n(waits[0]),
            waits[2],
            n(sends[0]),
            n(sends[1]),
        );
    }
    tracing::debug!(
        "the fed graphics heap per frame: {writes} (MB) at cache write-backs {:.1} ({:.2}), the frame heaps' flip \
         {:.1} ({:.2}), transient releases {:.1} ({:.2}), transient kicks {:.1} ({:.2}), retired transient pages still held at an \
         enqueue {:.1} ({:.2}), the material constants {:.1} \
         ({:.2}), the record pool {:.1} ({:.2}), views' instance lists {:.1} ({:.2}), writes of ours {:.1} ({:.2}); ranges refused in the card's own \
         memory {:.2} ({:.3} MB), dropped before \
         the card buffer was made {:.2} ({:.3} MB); the feed's lock held by announcements {:.0} microseconds; reads of \
         title memory that faulted {:.2}",
        w.0,
        w.1,
        f.0,
        f.1,
        r.0,
        r.1,
        k.0,
        k.1,
        t.0,
        t.1,
        m.0,
        m.1,
        p.0,
        p.1,
        i.0,
        i.1,
        l.0,
        l.1,
        n(c[REFUSED]),
        mb(c[REFUSED + 1]),
        n(c[DROPPED]),
        mb(c[DROPPED + 1]),
        n(c[HELD_US]),
        n(c[FAULTED]),
    );
    lie_line(frames);
}

/// How the copies of the sends since the last line lie in the card buffer
/// ([`lie`]): sends, their copies; of the copies, sorted by where they go
/// in their send and each held against the furthest byte those before it
/// reach, those that begin before it, at it (and of these, those whose
/// upload piece also begins where that copy's ends), within [`LIE_NEAR`]
/// bytes behind it and those bytes, within [`LIE_CLOSE`] and those bytes,
/// and further.
static LIE: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
const LIE_NEAR: u64 = 64;
const LIE_CLOSE: u64 = 4096;

/// Counts how the copies of one send lie in the card buffer ([`LIE`]), for
/// what fewer and larger copies could be: copies that touch are one copy
/// if their upload pieces touch as well; copies with a gap between are one
/// only by a copy that writes the gap too.
fn lie(queued: &[Queued]) {
    let mut order: Vec<&Queued> = queued.iter().collect();
    order.sort_unstable_by_key(|q| q.at);
    let mut counts = [0u64; 10];
    (counts[0], counts[1]) = (1, order.len() as u64);
    // The copy before that reaches furthest.
    let mut reach: Option<&Queued> = None;
    for q in order {
        if let Some(r) = reach {
            let end = r.at + r.len;
            match q.at.checked_sub(end) {
                None => counts[2] += 1,
                Some(0) => {
                    counts[3] += 1;
                    counts[4] += u64::from(q.buffer == r.buffer && q.offset == r.offset + r.len);
                }
                Some(gap) if gap <= LIE_NEAR => {
                    (counts[5], counts[6]) = (counts[5] + 1, counts[6] + gap)
                }
                Some(gap) if gap <= LIE_CLOSE => {
                    (counts[7], counts[8]) = (counts[7] + 1, counts[8] + gap)
                }
                Some(_) => counts[9] += 1,
            }
            if q.at + q.len <= end {
                continue;
            }
        }
        reach = Some(q);
    }
    for (sum, n) in LIE.iter().zip(counts) {
        sum.fetch_add(n, Ordering::Relaxed);
    }
}

/// Behind [`line`], where sends were counted ([`lie`]).
fn lie_line(frames: f64) {
    let c = LIE
        .each_ref()
        .map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    if c[0] == 0.0 {
        return;
    }
    tracing::info!(
        "the fed graphics heap's copies by where they lie (REVIVE_CARD_TIMES), per frame: {:.1} sends of {:.1} copies; sorted by where they go in their send, each against the furthest byte those before it reach: {:.1} begin          before it, {:.1} at it ({:.1} of them with their upload pieces touching too), {:.1} within {LIE_NEAR} bytes          behind it ({:.0} bytes between), {:.1} within {LIE_CLOSE} ({:.1} KB between), {:.1} further; the first of          each send and those further make {:.1} blocks",
        c[0],
        c[1],
        c[2],
        c[3],
        c[4],
        c[5],
        c[6],
        c[7],
        c[8] / 1e3,
        c[9],
        c[0] + c[9],
    );
}

/// Whether copies wait for a submission ([`send`]).
pub(crate) fn queued() -> bool {
    QUEUED.load(Ordering::Acquire)
}

/// Finish accounting *before* pruning. Deferred writes are done and every
/// arena cut, including obsolete ones, stays protected by this submission.
/// A superseded standalone source can now be dropped outside FEED.
fn finish_queue(
    mut feed: std::sync::MutexGuard<'_, Feed>,
    number: u64,
) -> Option<(Vec<Queued>, ID3D12Resource)> {
    let mut queued = std::mem::take(&mut feed.queued);
    take_queued_pieces(&queued, |arena, cuts| {
        feed.staging.taken_many(arena, number, cuts)
    });
    let buffer = feed.heap.as_ref()?.shadow.buffer.clone();
    drop(feed);
    prune_overwritten(&mut queued);
    Some((queued, buffer))
}

fn take_queued_pieces<B>(queued: &[Queued<B>], mut taken: impl FnMut(Option<usize>, u32)) {
    for q in queued {
        taken(q.arena, q.pieces);
    }
}

/// Consecutive large announcements (including prefixes of the same
/// transient page) can bypass the CPU batch. No GPU work observes the
/// earlier copy in this drain if the next one covers its entire range.
/// Keep partial overlaps in their original order.
fn prune_overwritten<B>(queued: &mut Vec<Queued<B>>) {
    queued.dedup_by(|later, earlier| {
        if later.at <= earlier.at && later.at + later.len >= earlier.at + earlier.len {
            std::mem::swap(earlier, later);
            true
        } else {
            false
        }
    });
}

/// Flushes any CPU-buffered small announcements into staging (allocating upload
/// arenas unlocked if needed) and drains all queued copies for submission `number`.
fn drain_for_send(number: u64) -> Option<(Vec<Queued>, ID3D12Resource)> {
    let mut made: Option<Made> = None;
    loop {
        let mut feed = feed();
        if feed.queued.is_empty() && feed.flushing.is_empty() && feed.pending.is_empty() {
            QUEUED.store(false, Ordering::Release);
            drop(feed);
            drop(made);
            return None;
        }
        if let Err(want) = feed.flush_pending(&mut made) {
            drop(feed);
            drop(made.take());
            match want.make() {
                Some(m) => {
                    made = Some(m);
                    continue;
                }
                None => {
                    no_upload_memory();
                    let mut guard = self::feed();
                    wait_taking();
                    // Never replay CPU snapshots in another submission. The
                    // current one can overwrite their destinations on the GPU.
                    guard.flushing.clear();
                    guard.pending.clear();
                    QUEUED.store(false, Ordering::Release);
                    if guard.queued.is_empty() {
                        return None;
                    }
                    return finish_queue(guard, number);
                }
            }
        }
        wait_taking();
        QUEUED.store(false, Ordering::Release);
        if feed.queued.is_empty() {
            drop(feed);
            drop(made);
            return None;
        }
        return finish_queue(feed, number);
    }
}

/// Drains queued fed-heap copies for submission `number` so `Host::submit`
/// can batch them with disjoint `small_send` copies in one `copy_send` call.
pub(crate) fn take_for_send(number: u64) -> Option<(Vec<Queued>, ID3D12Resource)> {
    let (queued, buffer) = drain_for_send(number)?;
    if crate::cardzones::times() {
        lie(&queued);
    }
    Some((queued, buffer))
}

/// Ahead of host submission `number`'s lists: every copy queued so far goes
/// to the copy queue (`Host::copy_send`), in the order queued, the staging
/// pieces taken by `number`. The submission's queue goes behind them where
/// its lists are sent (`Host::behind_copies`).
pub(crate) fn send(host: &crate::host::Host, number: u64) {
    let Some((queued, buffer)) = drain_for_send(number) else {
        return;
    };
    if crate::cardzones::times() {
        lie(&queued);
    }
    // Borrow both destination (`&buffer`) and source (`&q.buffer`) via `CopyRef`
    // so `copy_send_refs` performs zero per-copy COM AddRef/Release traffic.
    let copies: Vec<CopyRef<'_>> = queued
        .iter()
        .map(|q| CopyRef {
            class: CopyClass::Heap,
            to: &buffer,
            from: &q.buffer,
            offset: q.offset,
            at: q.at,
            len: q.len,
        })
        .collect();
    host.copy_send_refs(number, &copies);
    // A buffer of its own is kept until this submission has finished (its
    // queue ran behind the copy); an arena's piece by its arena.
    for q in queued {
        if q.arena.is_none() {
            crate::host::retire(q.buffer);
        }
    }
}

#[cfg(test)]
#[expect(
    clippy::items_after_test_module,
    reason = "direct feed implementation follows its tests"
)]
mod tests {
    use super::*;

    /// Before a flip publishes the card's ranges, a read that is not empty
    /// touches them; an empty one never does. After skuza-oss/vodka 60e4ffd
    /// (GPL-3.0-or-later). (No test publishes ranges: `cards_own` would
    /// change the answer for every test.)
    #[test]
    fn reads_before_the_first_flip_touch_the_cards_ranges() {
        assert!(!touches_cards_own(u64::MAX, 0));
        assert!(touches_cards_own(100, 4));
    }

    /// Half-open ranges; a read past the end of the address space touches.
    #[test]
    fn card_ranges_are_half_open_and_overflow_touches() {
        let own = [(100, 200), (300, 400)];
        assert!(!touches_ranges(220, 16, &own));
        assert!(!touches_ranges(96, 4, &own));
        assert!(!touches_ranges(200, 4, &own));
        assert!(touches_ranges(96, 5, &own));
        assert!(touches_ranges(399, 1, &own));
        assert!(!touches_ranges(400, 1, &own));
        assert!(!touches_ranges(100, 4, &[]));
        assert!(touches_ranges(u64::MAX - 1, 4, &own));
    }

    fn old_outside(from: usize, to: usize, skip: &[(usize, usize)]) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut at = from;
        for &(a, b) in skip.iter().filter(|&&(a, b)| a < to && b > from) {
            if a > at {
                out.push((at, a));
            }
            at = at.max(b);
        }
        if at < to {
            out.push((at, to));
        }
        out
    }

    #[test]
    fn direct_feed_visits_each_writable_piece_once_in_order() {
        // Include both edges of every card range, and more pieces than fit inline.
        let own = [(1, 3), (4, 5), (7, 8), (9, 10), (11, 12)];
        for from in 0..=13 {
            for to in from..=13 {
                let mut expected = old_outside(from, to, &own).into_iter();
                visit_outside(from, to, &own, |piece| {
                    assert_eq!(expected.next(), Some(piece), "{from}..{to}");
                });
                assert_eq!(expected.next(), None, "{from}..{to}");
            }
        }
    }

    #[test]
    fn outside_stack_first_matches_reference_and_avoids_heap_alloc() {
        // Common no-overlap fast path: 0 heap allocation.
        let skip = [(0x1000, 0x2000), (0x5000, 0x6000)];
        let pieces = outside(0x2000, 0x5000, &skip);
        assert_eq!(pieces.spilled.capacity(), 0);
        assert_eq!(
            pieces.into_iter().collect::<Vec<_>>(),
            vec![(0x2000, 0x5000)]
        );

        // Empty range or fully skipped range.
        assert!(
            outside(0x1200, 0x1800, &skip)
                .into_iter()
                .collect::<Vec<_>>()
                .is_empty()
        );
        assert!(
            outside(0x3000, 0x3000, &skip)
                .into_iter()
                .collect::<Vec<_>>()
                .is_empty()
        );

        // Spill past OUTSIDE_INLINE (7 disjoint pieces).
        let many_skip: Vec<(usize, usize)> = (0..6).map(|i| (100 + i * 20, 110 + i * 20)).collect();
        let got: Vec<_> = outside(90, 230, &many_skip).into_iter().collect();
        let expected = old_outside(90, 230, &many_skip);
        assert_eq!(got, expected);
        assert_eq!(got.len(), 7);

        // Randomized equivalence over 500 cases.
        let mut seed = 0xCAFE_BABE_1357_2468u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..500 {
            let mut skip = Vec::new();
            let mut cur = (next() % 40) as usize;
            let n = (next() % 10) as usize;
            for _ in 0..n {
                let len = 1 + (next() % 20) as usize;
                skip.push((cur, cur + len));
                cur += len + 1 + (next() % 20) as usize;
            }
            let from = (next() % 250) as usize;
            let to = from + (next() % 200) as usize;
            let pieces = outside(from, to, &skip);
            let got: Vec<_> = pieces.iter().copied().collect();
            let got_into: Vec<_> = pieces.into_iter().collect();
            let expected = old_outside(from, to, &skip);
            assert_eq!(got, expected, "from={from} to={to} skip={skip:?}");
            assert_eq!(got_into, expected);
        }
    }

    #[test]
    fn coalesce_span_merges_only_contiguous_arena_copies_and_tracks_pieces() {
        let prev = |arena, len, pieces| Queued {
            buffer: (),
            arena,
            offset: 0,
            at: 1024,
            len,
            pieces,
        };
        let full = prev(Some(0), 256, 1);
        // Touching arena cuts merge cleanly.
        assert_eq!(can_coalesce_span(&full, Some(0), 256, 1280, 512), Some(768));
        // Non-16-aligned previous length -> next staging cut padded, offset does not touch -> no merge.
        assert_eq!(
            can_coalesce_span(&prev(Some(0), 20, 1), Some(0), 32, 1044, 16),
            None
        );
        // Destination gap -> no merge (never overwrites gap bytes).
        assert_eq!(can_coalesce_span(&full, Some(0), 256, 1280 + 64, 256), None);
        // Overlapping / out-of-order destination -> no merge.
        assert_eq!(can_coalesce_span(&full, Some(0), 256, 1024, 256), None);
        // Different staging arena -> no merge.
        assert_eq!(can_coalesce_span(&full, Some(1), 256, 1280, 256), None);
        // Standalone upload buffer (`arena: None`) -> never merged (each must retire separately).
        assert_eq!(
            can_coalesce_span(&prev(None, 256, 1), None, 256, 1280, 256),
            None
        );
        // Piece count saturation guard.
        assert_eq!(
            can_coalesce_span(&prev(Some(0), 256, u32::MAX), Some(0), 256, 1280, 256),
            None
        );

        // Simulate a stream of cuts and verify total `pieces` equals total cuts (preserving Staging::waiting).
        let mut q: Vec<Queued<()>> = Vec::new();
        let mut staging_offset = 0u64;
        let mut total_cuts = 0u32;
        for i in 0..200u64 {
            let len: u64 = if i % 11 == 0 { 20 } else { 256 };
            let at = if i % 25 == 0 {
                i * 1024
            } else {
                q.last().map_or(0, |p| p.at + p.len)
            };
            let offset = staging_offset;
            staging_offset += len.next_multiple_of(16);
            total_cuts += 1;
            if let Some(prev) = q.last_mut()
                && let Some(merged_len) = can_coalesce_span(prev, Some(0), offset, at, len)
            {
                prev.len = merged_len;
                prev.pieces += 1;
            } else {
                q.push(Queued {
                    buffer: (),
                    arena: Some(0),
                    offset,
                    at,
                    len,
                    pieces: 1,
                });
            }
        }
        assert!(
            q.len() < 40,
            "expected substantial coalescing, got {} entries from 200 cuts",
            q.len()
        );
        assert_eq!(q.iter().map(|e| e.pieces).sum::<u32>(), total_cuts);
    }

    #[test]
    fn staging_taken_decremented_once_per_coalesced_cut() {
        // Mirrors `Staging::cut_current` (+1 waiting per cut) and `Staging::taken`
        // (one batched decrement per copy) across 2 arenas plus standalone cuts,
        // exercising the exact `take_queued_pieces` drain helper used by `take_for_send` and `send`.
        let mut waiting = [0u32; 2];
        let mut cuts_per_arena = [0u32; 2];
        let mut standalone_cuts = 0u32;
        let mut arena_off = [0u64; 2];
        let mut queued: Vec<Queued<()>> = Vec::new();

        let mut push_cut = |arena: Option<usize>, at: u64, len: u64| {
            let offset = match arena {
                Some(i) => {
                    waiting[i] += 1;
                    cuts_per_arena[i] += 1;
                    let off = arena_off[i];
                    arena_off[i] += len.max(1).next_multiple_of(16);
                    off
                }
                None => {
                    standalone_cuts += 1;
                    0
                }
            };
            if let Some(prev) = queued.last_mut()
                && let Some(merged_len) = can_coalesce_span(prev, arena, offset, at, len)
            {
                prev.len = merged_len;
                prev.pieces += 1;
            } else {
                queued.push(Queued {
                    buffer: (),
                    arena,
                    offset,
                    at,
                    len,
                    pieces: 1,
                });
            }
        };

        // 5 contiguous cuts in arena 0 -> coalesced into 1 entry with pieces == 5.
        for i in 0..5u64 {
            push_cut(Some(0), 0x1000 + i * 256, 256);
        }
        // Standalone cut (`arena: None`) -> never merges.
        push_cut(None, 0x1500, 256);
        // 4 contiguous cuts in arena 1 -> coalesced into 1 entry with pieces == 4.
        for i in 0..4u64 {
            push_cut(Some(1), 0x4000 + i * 512, 512);
        }
        // Non-16-aligned tail merges into the preceding aligned run, while the cut
        // AFTER it (offset padded to 16 bytes) does NOT merge across the 12-byte pad.
        push_cut(Some(1), 0x4800, 20);
        push_cut(Some(1), 0x4814, 64);

        assert_eq!(queued.len(), 4);
        assert_eq!(queued[0].pieces, 5);
        assert_eq!(queued[1].pieces, 1);
        assert_eq!(queued[2].pieces, 5);
        assert_eq!(queued[3].pieces, 1);
        assert_eq!(waiting, [5, 6]);

        let mut taken_per_arena = [0u32; 2];
        let mut taken_none = 0u32;
        take_queued_pieces(&queued, |arena, cuts| match arena {
            Some(i) => {
                assert!(waiting[i] >= cuts, "Staging::taken underflow on arena {i}");
                waiting[i] -= cuts;
                taken_per_arena[i] += cuts;
            }
            None => taken_none += cuts,
        });
        assert_eq!(waiting, [0, 0]);
        assert_eq!(taken_per_arena, cuts_per_arena);
        assert_eq!(taken_none, standalone_cuts);
    }

    #[test]
    fn overwritten_copies_keep_latest_source_and_partial_overlaps() {
        let entry = |id, at, len| Queued {
            buffer: id,
            arena: Some(id),
            pieces: 2,
            offset: 16,
            at,
            len,
        };
        let mut q = vec![
            entry(1, 120, 10),
            entry(2, 120, 25),
            entry(3, 100, 50),
            entry(4, 140, 50),
            entry(5, 140, 50),
            entry(6, 190, 10),
        ];
        let mut cuts = 0;
        take_queued_pieces(&q, |_, n| cuts += n);
        prune_overwritten(&mut q);
        assert_eq!(cuts, 12);
        assert_eq!(q.iter().map(|q| q.buffer).collect::<Vec<_>>(), [3, 5, 6]);
    }

    #[test]
    fn queued_mirror_concurrent_append_and_drain_never_hides_nonempty_queue() {
        use std::sync::atomic::AtomicUsize;

        // Mirrors the exact `FEED` + `QUEUED` protocol:
        // - Producers hold mutex, either coalesce into `last_mut()` or push and
        //   set `flag.store(true, Release)` only when transitioning empty -> non-empty.
        // - Drainers gate on `flag.load(Acquire)`, take mutex, store `flag.store(false, Release)`,
        //   and drain via `mem::take`.
        struct MockFeed {
            flag: AtomicBool,
            queue: Mutex<Vec<(u64, u64, u32)>>, // (at, len, pieces)
        }

        let feed = Arc::new(MockFeed {
            flag: AtomicBool::new(false),
            queue: Mutex::new(Vec::new()),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let drained_pieces = Arc::new(AtomicUsize::new(0));

        const PRODUCERS: usize = 4;
        const ITEMS_PER_PRODUCER: usize = 4_000;

        let mut consumers = Vec::new();
        for _ in 0..2 {
            let f = Arc::clone(&feed);
            let stop = Arc::clone(&stop);
            let drained = Arc::clone(&drained_pieces);
            consumers.push(std::thread::spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    if f.flag.load(Ordering::Acquire) {
                        let batch = {
                            let mut q = f.queue.lock().unwrap();
                            f.flag.store(false, Ordering::Release);
                            if q.is_empty() {
                                continue;
                            }
                            std::mem::take(&mut *q)
                        };
                        let pieces: usize = batch.iter().map(|&(_, _, p)| p as usize).sum();
                        drained.fetch_add(pieces, Ordering::Relaxed);
                    } else {
                        std::thread::yield_now();
                    }
                }
            }));
        }

        let mut producers = Vec::new();
        for tid in 0..PRODUCERS {
            let f = Arc::clone(&feed);
            producers.push(std::thread::spawn(move || {
                for i in 0..ITEMS_PER_PRODUCER {
                    let mut q = f.queue.lock().unwrap();
                    let at = ((tid * ITEMS_PER_PRODUCER + i) as u64) * 256;
                    // Exercise both the coalescing branch (no flag write) and the empty -> non-empty branch.
                    if let Some(prev) = q.last_mut()
                        && prev.0 + prev.1 == at
                    {
                        prev.1 += 256;
                        prev.2 += 1;
                    } else {
                        let was_empty = q.is_empty();
                        q.push((at, 256, 1));
                        if was_empty {
                            f.flag.store(true, Ordering::Release);
                        }
                    }
                }
            }));
        }

        for p in producers {
            p.join().unwrap();
        }
        stop.store(true, Ordering::Release);
        for c in consumers {
            c.join().unwrap();
        }

        // One final check using ONLY the `QUEUED` mirror: if anything remained in the queue,
        // `flag` MUST be true (never hidden behind `false`).
        if feed.flag.load(Ordering::Acquire) {
            let batch = {
                let mut q = feed.queue.lock().unwrap();
                feed.flag.store(false, Ordering::Release);
                std::mem::take(&mut *q)
            };
            let pieces: usize = batch.iter().map(|&(_, _, p)| p as usize).sum();
            drained_pieces.fetch_add(pieces, Ordering::Relaxed);
        }

        assert!(
            feed.queue.lock().unwrap().is_empty(),
            "non-empty queue was hidden behind QUEUED == false"
        );
        assert!(!feed.flag.load(Ordering::Acquire));
        assert_eq!(
            drained_pieces.load(Ordering::Relaxed),
            PRODUCERS * ITEMS_PER_PRODUCER
        );
    }

    #[test]
    fn batch_memory_is_kept_through_a_load_and_given_back_after_it() {
        const LOAD: usize = 6 << 20;
        let mut batch = PendingBatch::new();
        batch.alloc(0, LOAD);
        batch.clear();
        let kept = batch.bytes.capacity();
        assert!(kept >= LOAD);
        // Exercise the long burst against the counter without filling
        // gigabytes of throwaway memory in this test.
        for _ in 0..2 * RETAIN_CLEARS {
            assert_eq!(batch.retain[0].cleared(LOAD, kept, 1 << 20), None);
        }
        // Small sends after it: given back within two windows.
        for _ in 0..2 * RETAIN_CLEARS {
            batch.alloc(0, 256);
            batch.clear();
        }
        assert!(batch.bytes.capacity() < LOAD);
        assert!(batch.bytes.capacity() >= 1 << 20);
    }

    #[test]
    fn flatten_pending_merges_overlaps_and_touching_with_latest_wins() {
        let mut batch = PendingBatch::new();
        let mut push = |at: u64, data: &[u8]| {
            let dst = batch.alloc(at, data.len());
            // SAFETY: `dst` points to `data.len()` freshly allocated bytes.
            unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len()) };
        };

        // Out-of-order touching + overlapping writes:
        // seq 0: [100..108) = 1
        // seq 1: [108..116) = 2 (touches [100..108))
        // seq 2: [104..112) = 3 (overlaps both seq 0 and seq 1 -> wins on [104..112))
        // seq 3: [200..204) = 4 (separate island)
        // seq 4: [196..200) = 5 (out-of-order touching before [200..204))
        // seq 5: [102..106) = 6 (later partial overwrite of seq 0 & seq 2)
        push(100, &[1; 8]);
        push(108, &[2; 8]);
        push(104, &[3; 8]);
        push(200, &[4; 4]);
        push(196, &[5; 4]);
        push(102, &[6; 4]);

        let mut out_bytes = Vec::new();
        let mut out_runs = Vec::new();
        flatten_pending(
            &mut batch.spans,
            &batch.bytes,
            &mut out_bytes,
            &mut out_runs,
        );

        assert_eq!(out_runs.len(), 2);
        assert_eq!(out_runs[0].0, 100);
        assert_eq!(out_runs[0].2, 16);
        assert_eq!(
            &out_bytes[out_runs[0].1..out_runs[0].1 + out_runs[0].2],
            &[1, 1, 6, 6, 6, 6, 3, 3, 3, 3, 3, 3, 2, 2, 2, 2]
        );
        assert_eq!(out_runs[1].0, 196);
        assert_eq!(out_runs[1].2, 8);
        assert_eq!(
            &out_bytes[out_runs[1].1..out_runs[1].1 + out_runs[1].2],
            &[5, 5, 5, 5, 4, 4, 4, 4]
        );
    }

    #[test]
    fn flatten_pending_randomized_matches_reference_memory_image() {
        const MEM_LEN: usize = 8192;
        let mut expected = vec![0u8; MEM_LEN];
        let mut written = vec![false; MEM_LEN];
        let mut batch = PendingBatch::new();
        let mut state = 0x1234_5678_9abc_def0u64;
        let mut next_u64 = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };

        for step in 0..500u32 {
            let at = (next_u64() as usize) % (MEM_LEN - 128);
            let len = 1 + ((next_u64() as usize) % 128);
            let val = ((step & 0xff) as u8).wrapping_add(1);
            let dst = batch.alloc(at as u64, len);
            for i in 0..len {
                let b = val.wrapping_add(i as u8);
                // SAFETY: `dst` has `len` bytes.
                unsafe { *dst.add(i) = b };
                expected[at + i] = b;
                written[at + i] = true;
            }
        }

        let mut out_bytes = Vec::new();
        let mut out_runs = Vec::new();
        flatten_pending(
            &mut batch.spans,
            &batch.bytes,
            &mut out_bytes,
            &mut out_runs,
        );

        // Verify strictly sorted, strictly non-touching runs.
        for pair in out_runs.windows(2) {
            assert!(
                pair[0].0 + (pair[0].2 as u64) < pair[1].0,
                "runs must be strictly disjoint and non-touching"
            );
        }

        let mut actual = vec![0u8; MEM_LEN];
        let mut actual_written = vec![false; MEM_LEN];
        for &(at, off, len) in &out_runs {
            let at = at as usize;
            actual[at..at + len].copy_from_slice(&out_bytes[off..off + len]);
            for f in &mut actual_written[at..at + len] {
                assert!(!*f, "overlapping byte emitted");
                *f = true;
            }
        }
        assert_eq!(actual_written, written);
        assert_eq!(actual, expected);
    }

    #[test]
    #[ignore = "manual release benchmark"]
    fn benchmark_heapfeed_flatten_workload() {
        use std::hint::black_box;
        use std::time::Instant;

        // Reproduce live gameplay workload: 8 sends/frame x 1,000 small copies/send
        // with ~23% overlaps and ~55% adjacent/touching clusters.
        const SENDS: usize = 800; // 100 frames
        const PER_SEND: usize = 1000;
        let mut template: Vec<(u64, Vec<u8>)> = Vec::with_capacity(PER_SEND);
        let mut state = 0xfeed_face_cafe_babeu64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut cursor = 0u64;
        for i in 0..PER_SEND {
            let r = next() % 100;
            let len = 32 + ((next() as usize) % 224);
            let at = if r < 23 && i > 0 {
                // Overlap an earlier hot slot.
                let back = (next() as usize) % i.min(32) + 1;
                template[i - back].0.saturating_add((next() % 16) * 4)
            } else if r < 78 {
                // Touching cluster.
                cursor
            } else {
                // Jump to a new block.
                cursor += 4096 + (next() % 16384);
                cursor
            };
            cursor = at + len as u64;
            template.push((at, vec![(i & 0xff) as u8; len]));
        }

        let mut batch = PendingBatch::new();
        let mut out_bytes = Vec::new();
        let mut out_runs = Vec::new();
        let mut total_in = 0usize;
        let mut total_out = 0usize;

        let t0 = Instant::now();
        for _ in 0..SENDS {
            batch.clear();
            for (at, data) in &template {
                let dst = batch.alloc(*at, data.len());
                // SAFETY: `dst` has `data.len()` bytes.
                unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len()) };
            }
            total_in += batch.spans.len();
            flatten_pending(
                &mut batch.spans,
                &batch.bytes,
                &mut out_bytes,
                &mut out_runs,
            );
            total_out += out_runs.len();
            black_box((out_runs.len(), out_bytes.len()));
        }
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1e3;
        println!(
            "PR A2 heapfeed flatten --release benchmark ({SENDS} sends = 100 frames):\n\
             Input copies:  {total_in} ({:.1}/send)\n\
             Output copies: {total_out} ({:.1}/send, {:.1}x fewer CopyBufferRegions, 0 overlaps -> 0 SYNC_COPY barriers)\n\
             Total CPU:     {elapsed_ms:.2} ms ({:.3} ms/frame, {:.1} us/send)",
            total_in as f64 / SENDS as f64,
            total_out as f64 / SENDS as f64,
            total_in as f64 / total_out.max(1) as f64,
            elapsed_ms / 100.0,
            elapsed_ms * 1000.0 / SENDS as f64,
        );
    }

    #[test]
    #[ignore = "manual release benchmark"]
    fn benchmark_heapfeed_outside_and_coalesce() {
        use std::hint::black_box;
        use std::time::Instant;

        const ANNOUNCE: usize = 2_000_000;
        let skip = [
            (0x10_0000, 0x20_0000),
            (0x40_0000, 0x50_0000),
            (0x80_0000, 0x90_0000),
            (0xC0_0000, 0xD0_0000),
        ];
        let single = [
            (0x25_0000, 0x25_1000),
            (0x35_0000, 0x45_0000),
            (0x01_0000, 0x02_0000),
            (0xE0_0000, 0xE1_0000),
        ];
        // Zero, two, three and five pieces. The last spills the inline list.
        let split = [
            (0x10_0000, 0x20_0000),
            (0x08_0000, 0x28_0000),
            (0x08_0000, 0x58_0000),
            (0x08_0000, 0xD8_0000),
        ];
        for (case, ranges) in [("single", single), ("mixed", split)] {
            let start = Instant::now();
            let mut collected = 0usize;
            for i in 0..ANNOUNCE {
                let (from, to) = black_box(ranges[i & 3]);
                for piece in outside(from, to, black_box(&skip)) {
                    let (a, b) = black_box(piece);
                    collected += b - a;
                }
            }
            let collected_ms = start.elapsed().as_secs_f64() * 1000.0;

            let start = Instant::now();
            let mut visited = 0usize;
            for i in 0..ANNOUNCE {
                let (from, to) = black_box(ranges[i & 3]);
                visit_outside(from, to, black_box(&skip), |piece| {
                    let (a, b) = black_box(piece);
                    visited += b - a;
                });
            }
            let direct_ms = start.elapsed().as_secs_f64() * 1000.0;
            assert_eq!(visited, collected);
            println!(
                "heapfeed {case} ({ANNOUNCE} ranges): collected={collected_ms:.2} ms direct={direct_ms:.2} ms ({:.2}x)",
                collected_ms / direct_ms
            );
        }
    }

    #[test]
    fn direct_switch_is_machine_adaptive_with_env_overrides() {
        // Unset: auto-enabled when GPU_UPLOAD is supported, off otherwise.
        assert!(direct_switch(None, true));
        assert!(!direct_switch(None, false));
        // Explicit off disables even on GPU_UPLOAD hosts.
        for off in ["0", "off", "OFF", "false", "no"] {
            assert!(!direct_switch(Some(off), true), "{off}");
            assert!(!direct_switch(Some(off), false), "{off}");
        }
        // Explicit on requests direct feed (still gated by gpu_upload_supported in direct_wanted).
        for on in ["1", "on", "ON", "true", "yes"] {
            assert!(direct_switch(Some(on), true), "{on}");
            assert!(!direct_switch(Some(on), false), "{on}");
        }
    }

    #[test]
    fn direct_stripes_cover_range_in_ascending_order_without_duplicates() {
        let s = stripes(0, 1);
        let order: Vec<usize> = s.collect();
        assert_eq!(order, vec![0]);

        let s = stripes(0x0001_FFF0, 0x0003_0010);
        let order: Vec<usize> = s.collect();
        assert_eq!(order, vec![1, 2, 3]);

        // The old 16 MiB period no longer serializes disjoint pages.
        assert_eq!(stripes(16 << 20, (16 << 20) + 1).next(), Some(256));
        let n = STRIPE_COUNT;
        let s = stripes((n - 1) << STRIPE_SHIFT, (n + 2) << STRIPE_SHIFT);
        assert_eq!(s.collect::<Vec<_>>(), [0, 1, n - 1]);

        // A span longer than the period takes every lock exactly once.
        assert!(stripes(123456, (n * 2) << STRIPE_SHIFT).eq(0..n));
    }

    #[test]
    fn direct_write_holds_every_intersecting_lock_through_the_callback() {
        for (a, b) in [
            (7, 8),
            (65535, 65537),
            (1, 12 << STRIPE_SHIFT),
            (
                (STRIPE_COUNT << STRIPE_SHIFT) - 1,
                (STRIPE_COUNT << STRIPE_SHIFT) + 1,
            ),
        ] {
            direct_write(0, a, b, |_| {
                for i in stripes(a, b) {
                    assert!(matches!(
                        STRIPES[i].try_lock(),
                        Err(std::sync::TryLockError::WouldBlock)
                    ));
                }
            });
        }
    }

    #[test]
    fn mapped_unmaps_on_drop_unless_kept() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let unmapped = Arc::new(AtomicUsize::new(0));
        let mut buf = [0u8; 64];

        let u1 = unmapped.clone();
        let m = Mapped::new(
            buf.as_mut_ptr(),
            buf.len(),
            Box::new(move || {
                u1.fetch_add(1, Ordering::SeqCst);
            }),
        )
        .expect("non-null");
        drop(m);
        assert_eq!(unmapped.load(Ordering::SeqCst), 1);

        let u2 = unmapped.clone();
        let m = Mapped::new(
            buf.as_mut_ptr(),
            buf.len(),
            Box::new(move || {
                u2.fetch_add(1, Ordering::SeqCst);
            }),
        )
        .expect("non-null");
        assert_eq!(m.keep(), buf.as_mut_ptr() as usize);
        assert_eq!(unmapped.load(Ordering::SeqCst), 1);
    }

    #[test]
    #[ignore = "requires a D3D12 device and an unused feed"]
    fn hardware_packed_staging_preserves_odd_offsets_across_retry() {
        use windows::Win32::Graphics::Direct3D12::*;
        let host = crate::host::host().expect("host device");
        let back = host
            .read_back_buffer(crate::hostmem::Pool::ReadBack, 64)
            .unwrap();
        let mut f = feed();
        assert!(f.heap.is_none() && !queued());
        for (at, data) in [(32, &[9u8, 8, 7, 6, 5][..]), (4, &[1, 2, 3]), (33, &[4])] {
            let dst = f.pending.alloc(at, data.len());
            // SAFETY: alloc returned this many bytes in cached memory.
            unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len()) };
        }
        let mut made = None;
        if let Err(want) = f.flush_pending(&mut made) {
            drop(f);
            made = Some(want.make().expect("upload arena"));
            f = feed();
            assert!(f.flush_pending(&mut made).is_ok());
        }
        let uploads = std::mem::take(&mut f.queued);
        QUEUED.store(false, Ordering::Release);
        drop(f);
        assert_eq!(uploads.len(), 2);
        assert_eq!(uploads[0].buffer, uploads[1].buffer);
        assert_eq!(uploads[1].offset, uploads[0].offset + 3);
        // SAFETY: keep all resources alive through completion. Read only
        // the GPU's READBACK result, never the mapped upload source.
        unsafe {
            let alloc: ID3D12CommandAllocator = host
                .device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .unwrap();
            let list: ID3D12GraphicsCommandList = host
                .device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .unwrap();
            for q in &uploads {
                list.CopyBufferRegion(&back, q.at, &q.buffer, q.offset, q.len);
            }
            list.Close().unwrap();
            let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            host.run_own(&list, &fence, 1).unwrap();
            fence.SetEventOnCompletion(1, Default::default()).unwrap();
            host.device.GetDeviceRemovedReason().unwrap();
            let mut ptr = std::ptr::null_mut();
            back.Map(0, None, Some(&mut ptr)).unwrap();
            let bytes = ptr.cast::<u8>();
            assert_eq!(std::slice::from_raw_parts(bytes.add(4), 3), &[1, 2, 3]);
            assert_eq!(
                std::slice::from_raw_parts(bytes.add(32), 5),
                &[9, 4, 7, 6, 5]
            );
            back.Unmap(0, None);
        }
        let mut f = feed();
        take_queued_pieces(&uploads, |arena, cuts| f.staging.taken_many(arena, 0, cuts));
    }

    #[test]
    #[ignore = "real GPU validation of GPU_UPLOAD fed-heap allocation, LEAD aliasing, and direct_write"]
    fn hardware_gpu_upload_fed_heap_maps_and_aliases_cleanly() {
        use windows::Win32::Graphics::Direct3D12::{D3D12_HEAP_TYPE_GPU_UPLOAD, D3D12_RANGE};
        let host = crate::host::host().expect("host device");
        if !host.gpu_upload_supported() {
            eprintln!("skipping: host GPU does not advertise D3D12_HEAP_TYPE_GPU_UPLOAD");
            return;
        }
        const LEAD: u64 = 3 * (64 << 10);
        const SIZE: u64 = 4 * (64 << 10);
        let (buffer, heap) = host
            .uav_buffer_in_heap_of(
                crate::hostmem::Pool::FedHeap,
                SIZE,
                LEAD,
                D3D12_HEAP_TYPE_GPU_UPLOAD,
            )
            .expect("GPU_UPLOAD heap + placed UAV buffer at LEAD");
        // Verify Shadow::on_element alias placement at offset 0 of the same GPU_UPLOAD heap succeeds.
        let alias = host
            .uav_buffer_from(&heap, 0, LEAD + SIZE)
            .expect("aliased UAV buffer at offset 0 of GPU_UPLOAD heap");
        assert_ne!(unsafe { buffer.GetGPUVirtualAddress() }, 0);
        assert_ne!(unsafe { alias.GetGPUVirtualAddress() }, 0);
        let mut at: *mut std::ffi::c_void = std::ptr::null_mut();
        unsafe {
            buffer
                .Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut at))
                .expect("Map GPU_UPLOAD UAV buffer");
        }
        assert!(!at.is_null());
        let pattern = [0xA5u8; 4096];
        direct_write(
            at as usize,
            64 << 10,
            (64 << 10) + pattern.len(),
            |dst| unsafe {
                std::ptr::copy_nonoverlapping(pattern.as_ptr(), dst, pattern.len());
            },
        );
        unsafe { buffer.Unmap(0, None) };
    }
}

/// Parses `REVIVE_FEED_DIRECT`: auto-on when `gpu_upload_supported` is true
/// (Resizable BAR / Smart Access Memory), off when unsupported; explicit `0`/`1`
/// overrides. Ported from MrEikka/jaxe (GPL-3.0-or-later).
fn direct_switch(value: Option<&str>, gpu_upload_supported: bool) -> bool {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false" | "no") => false,
        Some("1" | "on" | "true" | "yes") => gpu_upload_supported,
        _ => gpu_upload_supported,
    }
}

/// Explicit `REVIVE_FEED_DIRECT` value from the environment, read once.
fn direct_env() -> Option<&'static str> {
    static RAW: OnceLock<Option<String>> = OnceLock::new();
    RAW.get_or_init(|| std::env::var("REVIVE_FEED_DIRECT").ok())
        .as_deref()
}

/// Whether the fed heap should be placed in a `GPU_UPLOAD` heap and mapped
/// directly (`crate::shadow::Shadow::fed_copy`). Auto-enabled on devices that
/// advertise `D3D12_HEAP_TYPE_GPU_UPLOAD`; `REVIVE_FEED_DIRECT=0` disables.
/// Ported from MrEikka/jaxe (GPL-3.0-or-later).
pub(crate) fn direct_wanted(gpu_upload_supported: bool) -> bool {
    let raw = direct_env();
    let explicitly_on = raw
        .map(|v| v.trim().to_ascii_lowercase())
        .is_some_and(|v| matches!(v.as_str(), "1" | "on" | "true" | "yes"));
    let explicitly_off = raw
        .map(|v| v.trim().to_ascii_lowercase())
        .is_some_and(|v| matches!(v.as_str(), "0" | "off" | "false" | "no"));
    let chosen = direct_switch(raw, gpu_upload_supported);
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        if explicitly_off {
            tracing::info!("the fed graphics heap: REVIVE_FEED_DIRECT=0; fed through staged copies");
        } else if explicitly_on && !chosen {
            tracing::info!(
                "the fed graphics heap: REVIVE_FEED_DIRECT asked for, but the host has no D3D12 GPU upload heaps; fed through copies"
            );
        }
    });
    chosen
}

/// Persistently mapped `GPU_UPLOAD` card buffer owned by the direct feed.
/// Unmaps automatically on drop if not adopted via [`Mapped::keep`].
/// Ported from MrEikka/jaxe (GPL-3.0-or-later).
pub(crate) struct Mapped {
    at: usize,
    len: usize,
    unmap: Option<Box<dyn FnOnce() + Send>>,
}

impl Mapped {
    pub(crate) fn new(at: *mut u8, len: usize, unmap: Box<dyn FnOnce() + Send>) -> Option<Mapped> {
        if at.is_null() {
            unmap();
            return None;
        }
        Some(Mapped {
            at: at as usize,
            len,
            unmap: Some(unmap),
        })
    }

    fn keep(mut self) -> usize {
        self.unmap = None;
        self.at
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        if let Some(unmap) = self.unmap.take() {
            unmap();
        }
    }
}

/// Base address of the persistently mapped card buffer once [`fill_direct`]
/// completes, or 0 when using staged copy-queue uploads.
static DIRECT: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn direct() -> Option<usize> {
    match DIRECT.load(Ordering::Acquire) {
        0 => None,
        at => Some(at),
    }
}

/// Read-mostly copy of `Feed::cards_own` held across direct-feed writes so
/// frame flips cannot transfer a range to the card while a write is active.
static CARDS_OWN: RwLock<Vec<(usize, usize)>> = RwLock::new(Vec::new());
/// Whether a flip has published the ranges the card alone writes
/// ([`cards_own`]): until then [`touches_cards_own`] answers yes.
static CARDS_OWN_ANY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// One lock per 64 KiB segment through 256 MiB. The old 16 MiB period
/// serialized unrelated transient pages in different parts of the heap.
/// Larger heaps wrap, always acquiring distinct locks in ascending order.
const STRIPE_COUNT: usize = 4096;
const STRIPE_SHIFT: u32 = 16;
static STRIPES: [Mutex<()>; STRIPE_COUNT] = [const { Mutex::new(()) }; STRIPE_COUNT];

/// A contiguous interval wraps at most once after capping its length.
/// Visit the wrapped (low) part first, without building a bitset.
fn stripes(a: usize, b: usize) -> impl Iterator<Item = usize> {
    debug_assert!(a < b);
    let first = a >> STRIPE_SHIFT;
    let count = (((b - 1) >> STRIPE_SHIFT) - first + 1).min(STRIPE_COUNT);
    let lo = first % STRIPE_COUNT;
    let hi = lo + count;
    (0..hi.saturating_sub(STRIPE_COUNT)).chain(lo..hi.min(STRIPE_COUNT))
}

fn direct_write(base: usize, a: usize, b: usize, write: impl FnOnce(*mut u8)) {
    let lock = |i: usize| STRIPES[i].lock().unwrap_or_else(|e| e.into_inner());
    let first = a >> STRIPE_SHIFT;
    if first == (b - 1) >> STRIPE_SHIFT {
        let _guard = lock(first % STRIPE_COUNT);
        write((base + a) as *mut u8);
        store_fence();
        return;
    }
    let indices = stripes(a, b);
    let mut guards = smallvec::SmallVec::<[_; 8]>::with_capacity(indices.size_hint().0);
    guards.extend(indices.map(lock));
    write((base + a) as *mut u8);
    // Flush on this worker while all intersecting segments remain locked.
    store_fence();
    drop(guards);
}

fn fill_direct(shadow: &Arc<Shadow>, start: usize, end: usize, mapped: Mapped) -> bool {
    let mut feed = feed();
    if feed.heap.is_some() {
        return false;
    }
    let dst = mapped.at as *mut u8;
    #[cfg(feature = "diagnostics")]
    if check_on() {
        let mut model = vec![0; end - start];
        take(start, model.as_mut_ptr(), end - start);
        // SAFETY: `dst` covers `[start, end)` and is disjoint from `model`.
        unsafe { std::ptr::copy_nonoverlapping(model.as_ptr(), dst, end - start) };
        feed.model = Some(model);
    }
    #[cfg(feature = "diagnostics")]
    let modelled = feed.model.is_some();
    #[cfg(not(feature = "diagnostics"))]
    let modelled = false;
    if !modelled {
        take(start, dst, end - start);
    }
    store_fence();
    feed.heap = Some(Heap {
        start,
        end,
        shadow: shadow.clone(),
    });
    let _ = FED.set(shadow.clone());
    RANGE[0].store(start as u64, Ordering::Release);
    RANGE[1].store(end as u64, Ordering::Release);
    let megabytes = mapped.len >> 20;
    DIRECT.store(mapped.keep(), Ordering::Release);
    drop(feed);
    tracing::info!(
        "the title's graphics heap {start:#x}+{:#x}: one buffer in a GPU upload heap, {} MB, written straight from title \
         memory at the title's announcements (REVIVE_FEED_DIRECT; 0 disables); nothing queued, nothing copied at submissions",
        end - start,
        megabytes
    );
    true
}

fn written_direct(address: usize, end: usize, event: Event, base: usize) {
    let (hs, he) = (
        RANGE[0].load(Ordering::Acquire) as usize,
        RANGE[1].load(Ordering::Acquire) as usize,
    );
    let (from, to) = (address.max(hs), end.min(he));
    if from >= to {
        return;
    }
    let own = CARDS_OWN.read().unwrap_or_else(|e| e.into_inner());
    #[cfg(feature = "diagnostics")]
    let mut checked = if check_on() { Some(feed()) } else { None };
    let mut kept = 0;
    visit_outside(from, to, &own, |(a, b)| {
        #[cfg(feature = "diagnostics")]
        if let Some(Feed {
            model: Some(model),
            follow,
            ..
        }) = checked.as_deref_mut()
        {
            let beside = &mut model[a - hs..b - hs];
            take(a, beside.as_mut_ptr(), b - a);
            // SAFETY: `[a, b)` lies inside `[hs, he)` and is disjoint from `model`.
            direct_write(base, a - hs, b - hs, |dst| unsafe {
                std::ptr::copy_nonoverlapping(beside.as_ptr(), dst, b - a)
            });
            follow.stated(a, b, event, model, hs);
            kept += b - a;
            count(2 * event as usize, 1);
            count(2 * event as usize + 1, (b - a) as u64);
            return;
        }
        direct_write(base, a - hs, b - hs, |dst| take(a, dst, b - a));
        kept += b - a;
        count(2 * event as usize, 1);
        count(2 * event as usize + 1, (b - a) as u64);
    });
    if kept < to - from {
        count(REFUSED, 1);
        count(REFUSED + 1, (to - from - kept) as u64);
    }
    #[cfg(feature = "diagnostics")]
    drop(checked);
    drop(own);
}
