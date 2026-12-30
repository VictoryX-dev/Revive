//! List calls that only write down their arguments (`REVIVE_DEFER_LISTS=1`);
//! what they mean is worked out by threads of ours, beside the title's.
//!
//! Ported from `iceboerg00/larp-amd` (`crates/larp-gpu/src/list/thin.rs`,
//! after ReVictory's thin lists, VODKA Wave 8 + v0.7.3 demand-boosted LPT
//! scheduling and `#438` hoisted translation, GPL-3.0-or-later).
//!
//! Why: the title's render workers spend most of their time inside our
//! translation of its list calls while extra CPU threads sit idle. On the
//! console such a call writes a few words into the list's memory and the card
//! reads them when the list runs. So it is here: a call appends its arguments
//! (and copies of what they point at) to a stream of words; threads of ours
//! run the stream, call by call and in order, through the list methods there
//! were before, on a list of ours ([`Recording::back`]) the title never sees.
//! They begin while the title still records (every [`CHUNK`] words are handed
//! over), many lists at a time. A submission waits until its lists are
//! translated (`crate::queue` takes the lists of ours in their place).
//!
//! What may be looked at later than before, and why that is all right: all
//! that the console's card looks at when the list runs (descriptor heaps,
//! tables, constants, upload memory, indirect arguments) must stay as it is
//! until the list has run. What D3D12 reads at the call is copied at the
//! call: the arrays and structures passed, and the render target, depth and
//! clear views, whose slots may be written again right after. What the
//! title's thread told us just before the call (a table it filled,
//! `crate::tablefill::noted`; a root view's size, `crate::rootsize`) is
//! taken at the call. A rewrite of a global block's table, once a frame,
//! excludes draws taking snapshots of that table until the rewrite ends
//! ([`drain`]). The rewrite puts a null entry there for a moment.
//!
//! A method not written down here still works: its function reaches the
//! list through `with_state` / `host_list`, which wait until the stream so
//! far is translated and give it the list of ours ([`for_external`]).
//!
//! `REVIVE_DEFER_LISTS=auto`: lists are written down, and whether threads of
//! ours or the title's own translate them is tried and chosen while the
//! title runs ([`adapt`]).
//!
//! Translating threads: half the logical processors clamped to `2..=8`
//! (`REVIVE_THIN_THREADS` overrides, up to 32).

use super::*;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use crate::draw::{IndexView, VertexView};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

/// Words after which a stream is handed to the translating threads (384:
/// the best of 128, 384, 1024 and 4096 at a heavy spot).
const CHUNK: usize = 384;

fn chunk() -> usize {
    CHUNK
}

/// Translating threads with a lock of their own of each table ([`LOCKS`]);
/// more share the last.
const MOST_THREADS: usize = 32;

/// Whether list calls are only written down (`REVIVE_DEFER_LISTS=1` or
/// `auto`, opt-in, default off, with a host device).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = std::env::var("REVIVE_DEFER_LISTS").ok().map(|v| v.trim().to_ascii_lowercase());
        let auto = asked.as_deref() == Some("auto");
        if !(auto || matches!(asked.as_deref(), Some("1" | "on" | "true" | "yes"))) {
            return false;
        }
        if crate::host::host().is_none() {
            tracing::warn!(
                asked = asked.as_deref(),
                "REVIVE_DEFER_LISTS asked for before the host device was made: off for this run"
            );
            return false;
        }
        let _ = AUTO.set(auto);
        start();
        true
    })
}

mod adapt;
mod waits;

/// `REVIVE_DEFER_LISTS=auto` ([`adapt`]).
static AUTO: OnceLock<bool> = OnceLock::new();
/// Whether threads of ours translate what is handed over now (always with
/// `REVIVE_DEFER_LISTS=1`; as [`adapt`] decides with `auto`).
static DEFERRING: AtomicBool = AtomicBool::new(true);
static ADAPT: Mutex<Option<adapt::Adapt>> = Mutex::new(None);

fn deferring() -> bool {
    DEFERRING.load(Relaxed)
}

/// A frame the title presented (`crate::host`'s meter): with
/// `REVIVE_DEFER_LISTS=auto`, tells [`adapt`], which may switch who translates.
pub(crate) fn frame(now: std::time::Instant) {
    if !AUTO.get().copied().unwrap_or(false) {
        return;
    }
    let mut adapt = held(&ADAPT);
    let adapt = adapt.get_or_insert_with(|| {
        tracing::info!("deferred lists (auto): trying threads of ours and the title's own in turn");
        adapt::Adapt::new(now)
    });
    let verdict = adapt.frame(now, crate::draw::drawn());
    DEFERRING.store(adapt.defer(), Relaxed);
    if let Some(v) = verdict {
        tracing::info!(
            ours = v.defer,
            pairs = v.pairs,
            ours_better_in = v.wins,
            score_ours_over_titles = format_args!("{:.3}", v.ratio),
            "deferred lists (auto): {} translate for the next {} s",
            if v.defer { "threads of ours" } else { "the title's threads" },
            adapt::HOLD.as_secs(),
        );
    }
}

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Calls COM `IUnknown::AddRef` (vtable slot 1) on a non-null object pointer.
///
/// # Safety
/// `ptr` must be null or point to a live COM `Object` whose vtable slot 1 is `AddRef`.
#[inline]
unsafe fn com_add_ref(ptr: This) {
    if ptr.is_null() {
        return;
    }
    // SAFETY: every console/host COM object starts with a vtable pointer whose
    // slot 1 is `extern "system" fn(This) -> u32` (`AddRef`).
    let vtable = unsafe { (*ptr).table() };
    let add_ref: extern "system" fn(This) -> u32 = unsafe { std::mem::transmute(*vtable.add(1)) };
    add_ref(ptr);
}

/// Calls COM `IUnknown::Release` (vtable slot 2) on a non-null object pointer.
///
/// # Safety
/// `ptr` must match a prior [`com_add_ref`] call on a live COM `Object`.
#[inline]
unsafe fn com_release(ptr: This) {
    if ptr.is_null() {
        return;
    }
    let vtable = unsafe { (*ptr).table() };
    let release: extern "system" fn(This) -> u32 = unsafe { std::mem::transmute(*vtable.add(2)) };
    release(ptr);
}

fn release_refs(refs: Vec<usize>) {
    for ptr in refs {
        // SAFETY: every entry came from `Front::retain`, which called `com_add_ref`.
        unsafe { com_release(ptr as This) };
    }
}

/// What a title list keeps: the recording being written and its words not
/// handed over yet.
#[derive(Default)]
pub(super) struct Front {
    recording: Option<Arc<Recording>>,
    words: Vec<u64>,
    /// COM objects (`Pipeline`, `Resource`, `Heap`, `Signature`, ...) referenced
    /// by `words` that have been `AddRef`d on the title thread and will move
    /// into [`Recording`]'s `inner.refs` at [`Self::hand_over`].
    refs: Vec<usize>,
    /// Direct-mapped cache of COM objects already retained for the current
    /// recording (avoids redundant `AddRef`/`Release` atomics on repeated
    /// binds of PSOs, descriptor heaps, buffers, and textures).
    /// Entries stay pinned in `refs` or `inner.refs` across worker pauses.
    /// Only `CLOSE` or abandonment releases them, and `begin` clears the
    /// cache via `leave` before accepting binds for a new recording.
    retained_cache: [usize; 32],
    /// A command of this recording is not pure state ([`is_pure_state_op`]):
    /// its translation may be seen outside the list.
    has_work: bool,
    /// Words of this recording were handed over before its close: a list of
    /// ours may hold them, or work recorded on it from outside the stream.
    handed_any: bool,
    closed: bool,
    submitted: bool,
    /// Blocks [`allocate_upload`] handed out while nothing was recorded (the
    /// list closed): kept until the next reset, as without the deferral.
    unrecorded: Vec<Vec<u8>>,
}

impl Drop for Front {
    fn drop(&mut self) {
        self.leave();
    }
}

impl Front {
    /// Pins a COM object pointer (`Pipeline`, `Resource`, `Heap`, `Signature`, ...)
    /// until this recording finishes translating or drops, preventing UAF on
    /// `vx-list-*` translator threads if the title frees the object early.
    #[inline]
    fn retain(&mut self, ptr: This) {
        if self.closed || self.recording.is_none() || ptr.is_null() {
            return;
        }
        let addr = ptr as usize;
        // Shift out 16-byte COM allocation alignment and take the top 5 bits of
        // a Knuth multiplicative hash for a 32-entry direct-mapped cache.
        let slot = (((addr >> 4) as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 59) as usize;
        if self.retained_cache[slot] == addr {
            return;
        }
        // SAFETY: title is actively passing this COM pointer into a list call.
        unsafe { com_add_ref(ptr) };
        self.refs.push(addr);
        self.retained_cache[slot] = addr;
    }

    /// Lets go of the recording there is: one never submitted is not run
    /// any further (its calls are passed over).
    fn leave(&mut self) {
        if let Some(recording) = self.recording.take()
            && !self.submitted
        {
            recording.abandoned.store(true, Release);
        }
        self.words.clear();
        self.retained_cache.fill(0);
        if !self.refs.is_empty() {
            for &ptr in &self.refs {
                // SAFETY: every entry came from `Front::retain`, which called `com_add_ref`.
                unsafe { com_release(ptr as This) };
            }
            self.refs.clear();
            if self.refs.capacity() > 1024 {
                self.refs.shrink_to(256);
            }
        }
    }

    /// Begins a recording, with `pipeline` bound.
    pub(super) fn begin(&mut self, kind: u32, pipeline: This) {
        self.leave();
        if self.words.capacity() == 0 {
            self.words = take_word_buf();
        }
        let recording = Arc::new(Recording::new(kind));
        self.recording = Some(recording);
        self.unrecorded.clear();
        self.has_work = false;
        self.handed_any = false;
        self.closed = false;
        self.submitted = false;
        self.retain(pipeline);
        self.put(RESET, &[pipeline as u64]);
    }

    #[inline]
    fn put(&mut self, op: u64, args: &[u64]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        self.has_work |= !is_pure_state_op(op);
        self.words.push(op | (args.len() as u64) << 16);
        self.words.extend_from_slice(args);
        if self.words.len() >= chunk() {
            self.hand_over();
        }
    }

    /// Appends raw bytes padded to an 8-byte word boundary without zero-filling
    /// words that will be immediately overwritten.
    ///
    /// Caller must have reserved at least `blob.len().div_ceil(8)` words in
    /// `self.words`.
    #[inline]
    fn push_blob_reserved(&mut self, blob: &[u8]) {
        let words = blob.len().div_ceil(8);
        if words == 0 {
            return;
        }
        let from = self.words.len();
        assert!(self.words.capacity() - from >= words);
        // SAFETY: caller reserved `words` u64s; when `blob.len()` is not a
        // multiple of 8 we zero the trailing word before copying `blob.len()`
        // bytes, so every byte in `from..from + words` is initialized before
        // advancing `len`.
        unsafe {
            let dst = self.words.as_mut_ptr().add(from);
            if blob.len() & 7 != 0 {
                dst.add(words - 1).write(0);
            }
            std::ptr::copy_nonoverlapping(blob.as_ptr(), dst.cast::<u8>(), blob.len());
            self.words.set_len(from + words);
        }
    }

    /// [`Self::put`] of some words and then the bytes of some things.
    fn put_with(&mut self, op: u64, args: &[u64], blobs: &[&[u8]]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        self.has_work |= !is_pure_state_op(op);
        let mut payload_words = args.len();
        for blob in blobs {
            payload_words += blob.len().div_ceil(8);
        }
        self.words.reserve(1 + payload_words);
        self.words.push(op | (payload_words as u64) << 16);
        self.words.extend_from_slice(args);
        for blob in blobs {
            self.push_blob_reserved(blob);
        }
        if self.words.len() >= chunk() {
            self.hand_over();
        }
    }

    fn hand_over(&mut self) {
        let Some(recording) = &self.recording else { return };
        if self.words.is_empty() {
            return;
        }
        // Closed fronts will not record again until `begin()`; leave them empty
        // instead of holding a warm 5 KiB chunk buffer idle on every closed list.
        let words = if self.closed {
            std::mem::take(&mut self.words)
        } else {
            self.handed_any = true;
            std::mem::replace(&mut self.words, take_word_buf())
        };
        let word_count = words.len() as u64;
        let schedule = {
            let mut inner = held(&recording.inner);
            inner.chunks.push_back(words);
            inner.advance_by(&recording.handed_words, word_count);
            inner.advance(&recording.handed);
            inner.refs.append(&mut self.refs);
            !std::mem::replace(&mut inner.scheduled, true)
        };
        if !schedule {
            // A thread (of ours, or the title's) is on it and takes this
            // chunk too, in order.
            return;
        }
        // Not deferring: translated here, at once, as without the deferral
        // ([`adapt`]). Not while this thread rewrites a global table: the
        // translation would wait for the rewrite it is inside.
        if !deferring() && !REWRITING.get() {
            recording.clone().run_guarded();
            return;
        }
        let wake = {
            let mut ready = held(&READY);
            if recording.required.load(Acquire) {
                ready.queue.push_front(recording.clone());
            } else {
                ready.queue.push_back(recording.clone());
            }
            ready.idle != 0
        };
        if wake {
            WORK.notify_one();
        }
    }

    fn close(&mut self) {
        if self.closed {
            return;
        }
        // Counted for the frame line (`crate::submitcpu`): a recording that holds
        // only state commands since its reset, with nothing handed over.
        if !self.has_work
            && !self.handed_any
            && let Some(recording) = &self.recording
        {
            crate::submitcpu::pure_state_closed();
            // With `REVIVE_THIN_EMPTY_ELIDE=1`: such a recording leaves
            // nothing on the card (state does not pass from one list to the
            // next), so it is done here, with no list of ours and no turn on
            // a translating thread; a submission of it names no list. Not with
            // the profiler or the card's zones on: a list's reset marks it
            // there. Ported from skuza-oss/vodka b96831a (GPL-3.0-or-later).
            if crate::submitcpu::thin_empty_elide() && !vx_tracy::ON && !crate::cardzones::times() {
                self.closed = true;
                recording.mark_empty_done();
                self.retained_cache.fill(0);
                self.words.clear();
                give_back(vec![std::mem::take(&mut self.words)]);
                release_refs(std::mem::take(&mut self.refs));
                crate::submitcpu::empty_elided();
                return;
            }
        }
        self.put(CLOSE, &[]);
        self.closed = true;
        self.hand_over();
    }
}

/// Streams' memory to use again.
static WORDS: Mutex<Pool> = Mutex::new(Pool::new());

/// The most bytes of streams [`WORDS`] keeps: a stream is usually made with
/// `chunk() + 256` words (5 KiB), so 1,024 of them are 5 MiB. Without a
/// ceiling in bytes, 1,024 streams grown to `16 * CHUNK` words would be kept
/// for good (48 MiB).
const POOL_BYTES: usize = 8 << 20;

/// Streams kept to use again, at most 1,024 and [`POOL_BYTES`].
struct Pool {
    streams: Vec<Vec<u64>>,
    bytes: usize,
}

impl Pool {
    const fn new() -> Self {
        Pool { streams: Vec::new(), bytes: 0 }
    }

    fn take(&mut self) -> Option<Vec<u64>> {
        let s = self.streams.pop()?;
        self.bytes -= s.capacity() * 8;
        Some(s)
    }

    /// Keeps `s` if it fits; else it is freed.
    fn keep(&mut self, mut s: Vec<u64>) {
        let bytes = s.capacity() * 8;
        if self.streams.len() < 1024 && s.capacity() <= 16 * CHUNK && self.bytes + bytes <= POOL_BYTES {
            s.clear();
            self.bytes += bytes;
            self.streams.push(s);
        }
    }
}

/// Thread-local word-buffer cache so recording & translator threads recycle
/// 384-word chunks without hitting the global `WORDS` mutex on every hand-over.
const TLS_WORDS_MAX: usize = 8;
const TLS_WORDS_BATCH: usize = 4;

thread_local! {
    static TLS_WORDS: std::cell::RefCell<Vec<Vec<u64>>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn take_word_buf() -> Vec<u64> {
    if let Ok(Some(buf)) = TLS_WORDS.try_with(|c| c.borrow_mut().pop()) {
        return buf;
    }
    let mut pulled = [const { None }; TLS_WORDS_BATCH];
    let mut n = 0;
    {
        let mut pool = held(&WORDS);
        while n < TLS_WORDS_BATCH {
            if let Some(s) = pool.take() {
                pulled[n] = Some(s);
                n += 1;
            } else {
                break;
            }
        }
    }
    if n == 0 {
        return Vec::with_capacity(chunk() + 256);
    }
    let first = pulled[0].take().unwrap();
    if n > 1 {
        let _ = TLS_WORDS.try_with(|c| {
            let mut local = c.borrow_mut();
            for slot in &mut pulled[1..n] {
                if let Some(s) = slot.take() {
                    local.push(s);
                }
            }
        });
    }
    first
}

fn give_back(streams: Vec<Vec<u64>>) {
    if streams.is_empty() {
        return;
    }
    let mut spill = Vec::new();
    let kept_local = TLS_WORDS.try_with(|c| {
        let mut local = c.borrow_mut();
        for mut s in streams {
            if s.capacity() <= 16 * CHUNK && local.len() < TLS_WORDS_MAX {
                s.clear();
                local.push(s);
            } else {
                spill.push(s);
            }
        }
    });
    if kept_local.is_err() || !spill.is_empty() {
        let mut words = held(&WORDS);
        for s in spill {
            words.keep(s);
        }
    }
}

/// Ready queue plus sleeping-worker count under one mutex so `hand_over()` and
/// `promote_pending()` skip `WakeConditionVariable` when every worker is busy
/// without any lost-wakeup window.
struct ReadyQueue {
    queue: VecDeque<Arc<Recording>>,
    idle: usize,
}

impl ReadyQueue {
    const fn new() -> Self {
        Self { queue: VecDeque::new(), idle: 0 }
    }
}

/// Recordings with words to translate, waiting for a thread.
static READY: Mutex<ReadyQueue> = Mutex::new(ReadyQueue::new());
static WORK: Condvar = Condvar::new();

// Ordinary hand-offs stay FIFO. When a blocking submission is waiting, a worker
// draining a non-required background list yields at the very next chunk boundary
// (1 chunk) so required work never waits behind multi-chunk future-frame lists.
const WORKER_QUANTUM: usize = 1;
static SUBMITTING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn default_on_flag(asked: Option<&str>) -> bool {
    !asked.map(str::trim).is_some_and(|v| {
        v == "0"
            || v.eq_ignore_ascii_case("off")
            || v.eq_ignore_ascii_case("false")
            || v.eq_ignore_ascii_case("no")
    })
}

fn early_priority() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| default_on_flag(std::env::var("REVIVE_THIN_EARLY_PRIORITY").ok().as_deref()))
}

fn largest_first() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| default_on_flag(std::env::var("REVIVE_THIN_LARGEST_FIRST").ok().as_deref()))
}

fn default_off_flag(asked: Option<&str>) -> bool {
    asked.map(str::trim).is_some_and(|v| {
        v == "1" || v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes")
    })
}

/// `REVIVE_THIN_STEAL_SMALLEST` (on by default): a submission waiting for
/// its lists' translation leaves the queued ones to idle translating threads
/// and, when none is idle, takes the smallest left itself instead of the
/// largest, so the submitting thread is not held by one long list while the
/// others finish. Only who translates which list changes, never what is
/// translated or the order lists are sent in. Ported from `skuza-oss/vodka`
/// (`list/thin.rs` `claim_pending`, GPL-3.0-or-later).
fn steal_smallest() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| default_on_flag(std::env::var("REVIVE_THIN_STEAL_SMALLEST").ok().as_deref()))
}

/// `REVIVE_THIN_PREFIX_SEND` (off by default, `1` on): the lists of a
/// submission ahead of its first cut at a memory wait go to the card as soon
/// as they are translated, while the lists at and behind the cut still are
/// (with `REVIVE_READBACKS_WHOLE`, only once the cut list is translated and
/// has host lists). The order of sends and signals is that of the whole
/// submission: the title queue's guest order is held from that send until the
/// rest is on the queue's line.
///
/// That guest order is held while the submission waits for translation,
/// which waits for no table write lock: a prefix goes only through the
/// [`Gate`] ([`try_open`]), which it passes only while no global table
/// rewrite is under way, and a rewrite takes its first table lock only once
/// every submission whose prefix went has its rest translated
/// ([`Rewriting::begin`]). The prefix is never waited for: the gate and the
/// queue's guest order are only tried, and on a refusal the submission goes
/// as it does with the switch off. So no title thread inside a rewrite can
/// keep a submission holding the guest order from finishing, and no wait of
/// a title thread on that guest order or the gate waits for a title thread.
/// Nor does a prefix go while a pipeline asked for is being made
/// (`crate::pipeline::asked_unmade`): the rest's translation could wait for
/// that compile with the gate open.
///
/// Off by default: while on, the title queue's signals, waits and presents
/// take its guest order, and a rewrite may wait at the gate; on until an A/B
/// shows the gain outweighs those waits (the frame line's gate waits, the
/// frame waits' signal, wait and present times). Ported from
/// `skuza-oss/vodka` (`list/thin.rs`, `queue.rs`, GPL-3.0-or-later); the gate
/// is ours.
pub(crate) fn prefix_send() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| default_off_flag(std::env::var("REVIVE_THIN_PREFIX_SEND").ok().as_deref()))
}

/// Between submissions whose prefix went to the card ahead of their rest
/// ([`prefix_send`]) and global table rewrites ([`Rewriting`]): either a
/// prefix's submission is open, or a rewrite holds table locks, never both.
/// A rewrite registers first (from then on no prefix opens), then waits for
/// the open submissions to have their rests translated; a prefix never
/// waits here.
pub(crate) struct Gate {
    state: std::sync::Mutex<GateState>,
    /// The last open submission closed.
    closed: std::sync::Condvar,
}

#[derive(Default)]
struct GateState {
    /// Submissions whose prefix went and whose rest is not queued yet.
    open: usize,
    /// Rewrites registered (waiting for `open` to reach 0, or under way).
    rewriting: usize,
}

/// A submission whose prefix went, until its rest is translated (dropped).
pub(crate) struct Open(&'static Gate);

impl Gate {
    pub(crate) const fn new() -> Self {
        Gate { state: std::sync::Mutex::new(GateState { open: 0, rewriting: 0 }), closed: std::sync::Condvar::new() }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, GateState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// An open submission, unless a rewrite is registered. Never waits
    /// (beyond the gate's own lock, held for a moment only).
    pub(crate) fn try_open(&'static self) -> Option<Open> {
        let mut state = self.state();
        if state.rewriting > 0 {
            return None;
        }
        state.open += 1;
        Some(Open(self))
    }

    /// A rewrite registers, then waits until no submission is open: the
    /// time it waited, if it did.
    fn rewrite_enter(&self) -> Option<std::time::Duration> {
        let mut state = self.state();
        state.rewriting += 1;
        if state.open == 0 {
            return None;
        }
        let began = std::time::Instant::now();
        let state = self.closed.wait_while(state, |s| s.open > 0).unwrap_or_else(|e| e.into_inner());
        drop(state);
        Some(began.elapsed())
    }

    /// A rewrite has let its table locks go.
    fn rewrite_leave(&self) {
        let mut state = self.state();
        state.rewriting = state.rewriting.saturating_sub(1);
    }

    #[cfg(test)]
    fn counts(&self) -> (usize, usize) {
        let state = self.state();
        (state.open, state.rewriting)
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        let mut state = self.0.state();
        state.open = state.open.saturating_sub(1);
        if state.open == 0 {
            self.0.closed.notify_all();
        }
    }
}

/// The gate of the prefix send and the rewrites ([`Gate`]).
static GATE: Gate = Gate::new();

/// A submission whose prefix may go now ([`Gate::try_open`]); held until its
/// rest is translated.
pub(crate) fn try_open() -> Option<Open> {
    GATE.try_open()
}

struct Submission;

impl Submission {
    fn begin() -> Self {
        SUBMITTING.fetch_add(1, AcqRel);
        Self
    }
}

impl Drop for Submission {
    fn drop(&mut self) {
        SUBMITTING.fetch_sub(1, AcqRel);
    }
}

fn take_required(ready: &mut VecDeque<Arc<Recording>>, by_size: bool) -> Option<Arc<Recording>> {
    if !by_size {
        let index = ready.iter().position(|r| r.required.load(Acquire))?;
        return ready.remove(index);
    }
    let mut best: Option<(usize, u64)> = None;
    for (i, r) in ready.iter().enumerate() {
        if !r.required.load(Acquire) {
            continue;
        }
        let work = r.remaining_work();
        // Strict `>` preserves FIFO order among equal-sized recordings.
        if best.is_none_or(|(_, best_work)| work > best_work) {
            best = Some((i, work));
        }
    }
    let (index, _) = best?;
    ready.remove(index)
}

fn take_ready(ready: &mut VecDeque<Arc<Recording>>, submitting: bool, by_size: bool) -> Option<Arc<Recording>> {
    if submitting
        && let Some(required) = take_required(ready, by_size)
    {
        return Some(required);
    }
    ready.pop_front()
}

fn handoff(ready: &mut VecDeque<Arc<Recording>>, current: &Arc<Recording>, by_size: bool) -> Option<Arc<Recording>> {
    if current.required.load(Acquire) || current.waiters.load(Acquire) != 0 {
        return None;
    }
    let next = take_required(ready, by_size)?;
    ready.push_back(current.clone());
    Some(next)
}

/// Translator priority policy (`REVIVE_THIN_PRIORITY`):
/// - `Demand` (default / `demand` / `auto`): steady-state `NORMAL` (0) so idle or
///   background list translation never preempts title job/recording threads on busy
///   CPUs, with instant priority inheritance to `ABOVE_NORMAL` (+1) only while
///   translating a `required` recording for a blocked submission.
/// - `Normal` (`0` / `normal` / `off`): strictly `NORMAL` (0) at all times.
/// - `NormalUnthrottled` (`normal-unthrottled`): normal priority with EcoQoS disabled.
/// - `AboveNormal` (`1` / `on` / `true` / `above` / `above_normal` / `always`):
///   permanently `ABOVE_NORMAL` (+1).
/// - `Highest` (`2` / `highest`): permanently `HIGHEST` (+2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PriorityMode {
    Normal,
    NormalUnthrottled,
    Demand,
    AboveNormal,
    Highest,
}

impl PriorityMode {
    fn parse(asked: Option<&str>) -> Self {
        match asked.map(str::trim) {
            Some("0" | "normal" | "off" | "NORMAL" | "OFF") => Self::Normal,
            Some("2" | "highest" | "HIGHEST") => Self::Highest,
            Some(
                "1" | "on" | "true" | "above" | "above_normal" | "always" | "ON" | "TRUE" | "ABOVE"
                | "ABOVE_NORMAL" | "ALWAYS",
            ) => Self::AboveNormal,
            Some(s) if s.eq_ignore_ascii_case("normal-unthrottled") => Self::NormalUnthrottled,
            _ => Self::Demand,
        }
    }

    fn disable_throttling(self) -> bool {
        self != Self::Normal
    }

    fn peak_priority(self) -> i32 {
        match self {
            Self::Normal | Self::NormalUnthrottled => 0,
            Self::Demand | Self::AboveNormal => 1,
            Self::Highest => 2,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::NormalUnthrottled => "normal-unthrottled",
            Self::Demand => "demand_above_normal",
            Self::AboveNormal => "above_normal",
            Self::Highest => "highest",
        }
    }
}

fn priority_mode() -> PriorityMode {
    static MODE: OnceLock<PriorityMode> = OnceLock::new();
    *MODE.get_or_init(|| PriorityMode::parse(std::env::var("REVIVE_THIN_PRIORITY").ok().as_deref()))
}

#[inline]
fn pack_owner(slot: usize, epoch: u64) -> u64 {
    ((slot as u64) + 1) | (epoch << 8)
}

#[inline]
fn unpack_owner(packed: u64) -> Option<(usize, u64)> {
    let tag = (packed & 0xff) as usize;
    if tag == 0 || tag > MOST_THREADS {
        return None;
    }
    Some((tag - 1, packed >> 8))
}

#[cfg(windows)]
fn duplicate_current_thread_handle() -> usize {
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread, THREAD_SET_INFORMATION};
    let mut handle: HANDLE = std::ptr::null_mut();
    // SAFETY: pseudo-handles refer to the current process/thread; `vx-list-*`
    // workers run for the life of the process so the duplicated handle stays valid.
    let ok = unsafe {
        let proc = GetCurrentProcess();
        DuplicateHandle(proc, GetCurrentThread(), proc, &raw mut handle, THREAD_SET_INFORMATION, 0, 0)
    };
    if ok != 0 {
        return handle as usize;
    }
    // SAFETY: same as above with `DUPLICATE_SAME_ACCESS` fallback.
    let ok = unsafe {
        let proc = GetCurrentProcess();
        DuplicateHandle(proc, GetCurrentThread(), proc, &raw mut handle, 0, 0, DUPLICATE_SAME_ACCESS)
    };
    if ok != 0 { handle as usize } else { 0 }
}

#[cfg(not(windows))]
fn duplicate_current_thread_handle() -> usize {
    0
}

/// `THREAD_PRIORITY_ABOVE_NORMAL`, `THREAD_PRIORITY_HIGHEST`.
const ABOVE_NORMAL: i32 = 1;
const HIGHEST: i32 = 2;

/// The level of [`PriorityMode::Demand`]'s boost, from `REVIVE_THIN_BOOST`.
fn boost_level_for(asked: Option<&str>) -> i32 {
    match asked.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("2" | "highest") => HIGHEST,
        _ => ABOVE_NORMAL,
    }
}

/// The priority a translator has while a submission waits for what it
/// translates (`REVIVE_THIN_BOOST`): above normal, which the title's own
/// threads can have too, or with `highest` ahead of them. After
/// `ByBogdy/victory-bogdy` V2.4 (`BOGDY_THIN_BOOST`, GPL-3.0-or-later).
fn boost_level() -> i32 {
    static LEVEL: OnceLock<i32> = OnceLock::new();
    *LEVEL.get_or_init(|| boost_level_for(std::env::var("REVIVE_THIN_BOOST").ok().as_deref()))
}

/// The demand boost ([`boost_level`]) of a translator, or normal again.
fn set_demand_priority_os(handle: usize, is_self: bool, boosted: bool) -> bool {
    set_thread_level_os(handle, is_self, if boosted { boost_level() } else { 0 })
}

fn set_thread_priority_os(handle: usize, is_self: bool, above_normal: bool) -> bool {
    set_thread_level_os(handle, is_self, if above_normal { ABOVE_NORMAL } else { 0 })
}

#[cfg(windows)]
fn set_thread_level_os(handle: usize, is_self: bool, level: i32) -> bool {
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
    let target: HANDLE = if handle != 0 {
        handle as HANDLE
    } else if is_self {
        // SAFETY: pseudo-handle used synchronously on the calling thread.
        unsafe { GetCurrentThread() }
    } else {
        return false;
    };
    // SAFETY: `target` is either this thread's pseudo-handle or a live worker handle.
    unsafe { SetThreadPriority(target, level) != 0 }
}

#[cfg(not(windows))]
fn set_thread_level_os(_handle: usize, _is_self: bool, _level: i32) -> bool {
    false
}

struct WorkerCtrl {
    handle: usize,
    boosted: bool,
}

/// Per-worker priority-inheritance slot.
///
/// `epoch` is even while the worker is between recordings and odd while it is
/// translating one. External callers (`submitted()`, `Recording::wait()`) can
/// safely raise a preempted worker mid-chunk by matching its active odd `epoch`,
/// using Dekker `SeqCst` ordering so a finishing worker cannot miss the boost.
#[repr(align(64))]
struct WorkerSlot {
    epoch: AtomicU64,
    boosted: AtomicBool,
    ctrl: Mutex<WorkerCtrl>,
}

impl WorkerSlot {
    const fn new() -> Self {
        Self {
            epoch: AtomicU64::new(0),
            boosted: AtomicBool::new(false),
            ctrl: Mutex::new(WorkerCtrl { handle: 0, boosted: false }),
        }
    }

    fn register_current_thread(&self) {
        let handle = duplicate_current_thread_handle();
        held(&self.ctrl).handle = handle;
    }

    #[inline]
    fn is_boosted(&self) -> bool {
        // After end_recording(), even the gate before dropping READY must
        // participate in the booster's SeqCst ordering.
        self.boosted.load(SeqCst)
    }

    fn begin_recording(&self) -> u64 {
        self.epoch.fetch_add(1, SeqCst) + 1
    }

    fn end_recording(&self) {
        self.epoch.fetch_add(1, SeqCst);
    }

    fn boost_if_epoch(&self, ep: u64, is_self: bool) -> bool {
        self.boost_if_epoch_with(ep, is_self, set_demand_priority_os)
    }

    fn boost_if_epoch_with(
        &self,
        ep: u64,
        is_self: bool,
        set_prio: impl FnOnce(usize, bool, bool) -> bool,
    ) -> bool {
        if ep & 1 == 0 || self.epoch.load(Acquire) != ep || self.boosted.load(Acquire) {
            return false;
        }
        let mut ctrl = held(&self.ctrl);
        if ctrl.boosted || self.epoch.load(SeqCst) != ep {
            return false;
        }
        // Publish `boosted` before re-checking `epoch` (Dekker ordering): if
        // the worker finishes `ep` after this point, its subsequent `ensure_normal`
        // observes the boost and attempts to restore NORMAL once this lock drops.
        self.boosted.store(true, SeqCst);
        if self.epoch.load(SeqCst) != ep {
            self.boosted.store(false, Release);
            return false;
        }
        if set_prio(ctrl.handle, is_self, true) {
            ctrl.boosted = true;
            true
        } else {
            self.boosted.store(false, Release);
            false
        }
    }

    fn ensure_normal(&self) -> bool {
        self.ensure_normal_with(set_thread_priority_os)
    }

    fn ensure_normal_with(&self, mut set_prio: impl FnMut(usize, bool, bool) -> bool) -> bool {
        if !self.is_boosted() {
            return false;
        }
        let mut ctrl = held(&self.ctrl);
        if !ctrl.boosted {
            self.boosted.store(false, Release);
            return false;
        }
        // Only this worker restores its own priority. A zero handle selects
        // GetCurrentThread, also used directly when duplication failed.
        let restored = set_prio(ctrl.handle, true, false) || (ctrl.handle != 0 && set_prio(0, true, false));
        if !restored {
            drop(ctrl);
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| tracing::warn!("deferred lists: could not restore normal worker priority"));
            return false;
        }
        ctrl.boosted = false;
        self.boosted.store(false, Release);
        true
    }
}

static WORKER_SLOTS: [WorkerSlot; MOST_THREADS] = [const { WorkerSlot::new() }; MOST_THREADS];

struct OwnerGuard<'a> {
    owner: &'a AtomicU64,
    worker: &'a WorkerSlot,
    token: u64,
}

impl Drop for OwnerGuard<'_> {
    fn drop(&mut self) {
        // Handoff or rescheduling can publish a successor before we unwind.
        let _ = self.owner.compare_exchange(self.token, 0, Release, Relaxed);
        self.worker.end_recording();
    }
}

fn boost_owner(rec: &Recording) {
    if priority_mode() != PriorityMode::Demand {
        return;
    }
    let packed = rec.owner.load(Acquire);
    if let Some((slot, ep)) = unpack_owner(packed) {
        WORKER_SLOTS[slot].boost_if_epoch(ep, false);
    }
}

fn wake_workers(wake_count: usize) {
    if wake_count > 1 {
        WORK.notify_all();
    } else if wake_count == 1 {
        WORK.notify_one();
    }
}

/// Maximum cached back-lists per host list type (`[0]` direct, `[1]` compute):
/// `BACKS_MOST * 2 <= 96` total so idle back-lists never hoard `Pool::Bind` /
/// allocator VRAM (ported from `skuza-oss/vodka` `60e4ffd`, GPL-3.0-or-later).
const BACKS_MOST: usize = 48;

/// Lists of ours no recording uses, bucketed by host allocator kind
/// (`DIRECT` vs `COMPUTE`) so async-compute lists keep matching allocators.
static BACKS: [Mutex<Vec<usize>>; 2] = [Mutex::new(Vec::new()), Mutex::new(Vec::new())];

/// A title list's calls, handed over in chunks, and the list of ours they
/// are made on.
pub(crate) struct Recording {
    kind: u32,
    inner: Mutex<Inner>,
    /// Translated to its end.
    done: AtomicBool,
    /// A memory wait was translated (`REVIVE_THIN_PREFIX_SEND`): the list
    /// will be cut there, so the lists ahead of it may go without it.
    cut: AtomicBool,
    /// Part of a blocking submission currently waiting for translation.
    required: AtomicBool,
    /// Number of threads currently waiting on [`Self::moved`]; avoids calling
    /// `Condvar::notify_all()` on every chunk when no submitter is waiting.
    waiters: std::sync::atomic::AtomicU32,
    /// Mirror of `inner.back` for lock-free reads once created.
    back_ptr: std::sync::atomic::AtomicUsize,
    /// Told when chunks are translated and when it is done.
    moved: Condvar,
    abandoned: AtomicBool,
    /// Chunks handed over, and translated.
    handed: AtomicU64,
    translated: AtomicU64,
    /// Command words handed over, and translated (finer-grained LPT estimate).
    handed_words: AtomicU64,
    translated_words: AtomicU64,
    /// Packed `(slot + 1) | (epoch << 8)` of the worker currently translating
    /// this recording (0 when none), for instant priority inheritance.
    owner: AtomicU64,
    /// When a submission first waited for it, and when it was done
    /// ([`waits::now`]; 0: not yet).
    asked_at: AtomicU64,
    finished: AtomicU64,
}

#[derive(Default)]
struct Inner {
    chunks: VecDeque<Vec<u64>>,
    /// Streams translated (commands may name places in them until the end).
    kept: Vec<Vec<u64>>,
    /// COM objects (`This`) pinned via `AddRef` for the duration of this
    /// recording; released after `CLOSE` finishes translating or on `Drop`.
    refs: Vec<usize>,
    /// It is among [`READY`] or being translated.
    scheduled: bool,
    /// The list of ours (0: none yet).
    back: usize,
    /// That list was closed by the stream.
    closed: bool,
}

impl Inner {
    fn advance(&mut self, count: &AtomicU64) {
        self.advance_by(count, 1);
    }

    fn advance_by(&mut self, count: &AtomicU64, delta: u64) {
        count.store(count.load(Relaxed).wrapping_add(delta), Release);
    }

    fn has_pending(&self) -> bool {
        !self.chunks.is_empty()
    }

    fn next_chunk(&mut self) -> Option<Vec<u64>> {
        self.chunks.pop_front()
    }

    fn finish_chunk(&mut self, chunk: Vec<u64>) {
        self.kept.push(chunk);
    }
}

impl Recording {
    fn new(kind: u32) -> Self {
        Recording {
            kind,
            inner: Mutex::default(),
            done: AtomicBool::new(false),
            cut: AtomicBool::new(false),
            required: AtomicBool::new(false),
            waiters: std::sync::atomic::AtomicU32::new(0),
            back_ptr: std::sync::atomic::AtomicUsize::new(0),
            moved: Condvar::new(),
            abandoned: AtomicBool::new(false),
            handed: AtomicU64::new(0),
            translated: AtomicU64::new(0),
            handed_words: AtomicU64::new(0),
            translated_words: AtomicU64::new(0),
            owner: AtomicU64::new(0),
            asked_at: AtomicU64::new(0),
            finished: AtomicU64::new(0),
        }
    }

    /// Remaining untranslated work for LPT (`largest_first`) scheduling:
    /// prefers exact command word count when populated, falling back to chunk count.
    #[inline]
    fn remaining_work(&self) -> u64 {
        let words = self.handed_words.load(Relaxed).saturating_sub(self.translated_words.load(Relaxed));
        if words != 0 {
            words
        } else {
            self.handed.load(Relaxed).saturating_sub(self.translated.load(Relaxed))
        }
    }

    fn done(&self) -> bool {
        self.done.load(Acquire)
    }

    /// Says a memory wait was translated, under `inner` so a submitter that
    /// checks it under the same lock before it waits is told.
    fn publish_cut(&self) {
        let inner = held(&self.inner);
        self.cut.store(true, Release);
        let wake = self.waiters.load(Acquire) != 0;
        drop(inner);
        if wake {
            self.moved.notify_all();
        }
    }

    /// Done with nothing handed over and no list of ours
    /// (`REVIVE_THIN_EMPTY_ELIDE`): closed, and whoever waits for it is
    /// told. Its back stays null, which a submission passes over
    /// ([`submitted`]).
    fn mark_empty_done(&self) {
        let mut inner = held(&self.inner);
        debug_assert!(!inner.scheduled && inner.back == 0 && inner.chunks.is_empty());
        inner.closed = true;
        self.finished.store(waits::now(), Relaxed);
        self.done.store(true, Release);
        let wake = self.waiters.load(Acquire) != 0;
        drop(inner);
        if wake {
            self.moved.notify_all();
        }
    }

    /// The list of ours it went to (null: none yet).
    fn back(&self) -> This {
        let p = self.back_ptr.load(Acquire);
        if p != 0 {
            return p as This;
        }
        held(&self.inner).back as This
    }

    /// Takes it out of [`READY`] if no thread has taken it yet: the caller
    /// translates it ([`Self::run_inner`]).
    fn claim(self: &Arc<Self>) -> bool {
        let mut ready = held(&READY);
        match ready.queue.iter().position(|r| Arc::ptr_eq(r, self)) {
            Some(i) => {
                ready.queue.remove(i);
                true
            }
            None => false,
        }
    }

    fn wait_for_change(&self, inner: std::sync::MutexGuard<'_, Inner>, timeout: std::time::Duration) -> bool {
        self.waiters.fetch_add(1, AcqRel);
        let (guard, res) = self.moved.wait_timeout(inner, timeout).unwrap_or_else(|e| e.into_inner());
        drop(guard);
        self.waiters.fetch_sub(1, Release);
        !res.timed_out()
    }

    /// Waits until the chunks handed over so far are translated (and with
    /// `whole`, until it is done); translates it here if no thread of ours
    /// has taken it.
    fn wait(self: &Arc<Self>, whole: bool) {
        let target = self.handed.load(Acquire);
        loop {
            let finished = if whole { self.done() } else { self.translated.load(Acquire) >= target };
            if finished {
                return;
            }
            if self.claim() {
                self.run_guarded();
                continue;
            }
            boost_owner(self);
            let inner = held(&self.inner);
            let finished = if whole { self.done() } else { self.translated.load(Acquire) >= target };
            if finished {
                return;
            }
            // (Timed: a chunk handed after the check is told too, but a
            // claim of ours races the thread that takes it.)
            let _ = self.wait_for_change(inner, std::time::Duration::from_millis(2));
        }
    }

    fn run_guarded(self: &Arc<Self>) {
        // An inline caller must finish its work before returning.
        let _ = self.run_slice(None);
    }

    fn run_slice(self: &Arc<Self>, slot: Option<usize>) -> Option<Arc<Self>> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.run_inner(slot.is_some(), slot)))
            .unwrap_or_else(|_| crate::host::fail(format_args!("a thread that translates lists panicked")))
    }

    #[cfg(test)]
    fn run(self: &Arc<Self>, worker: bool) -> Option<Arc<Self>> {
        self.run_inner(worker, None)
    }

    /// Translates what there is. Combines recording the previous chunk's
    /// completion with popping the next chunk under a single `self.inner` lock.
    fn run_inner(self: &Arc<Self>, worker: bool, slot: Option<usize>) -> Option<Arc<Self>> {
        let demand_prio = slot.is_some() && priority_mode() == PriorityMode::Demand;
        let active_epoch = slot.map(|s| (s, WORKER_SLOTS[s].begin_recording()));
        let _owner_guard = active_epoch.map(|(s, ep)| {
            let token = pack_owner(s, ep);
            self.owner.store(token, Release);
            OwnerGuard { owner: &self.owner, worker: &WORKER_SLOTS[s], token }
        });
        if demand_prio
            && let Some((s, ep)) = active_epoch
            && self.required.load(Acquire)
            && SUBMITTING.load(Acquire) != 0
        {
            WORKER_SLOTS[s].boost_if_epoch(ep, true);
        }

        let by_size = largest_first();
        let mut completed = 0usize;
        let mut prev: Option<(Vec<u64>, bool)> = None;
        let mut back: This = std::ptr::null();
        loop {
            let (chunk, wake_done, need_back) = {
                let mut inner = held(&self.inner);
                if let Some((done_chunk, closed)) = prev.take() {
                    let done_words = done_chunk.len() as u64;
                    inner.finish_chunk(done_chunk);
                    inner.advance_by(&self.translated_words, done_words);
                    inner.advance(&self.translated);
                    let wake = self.waiters.load(Acquire) != 0;
                    if closed {
                        inner.closed = true;
                        let kept = std::mem::take(&mut inner.kept);
                        let next_chunk = inner.next_chunk();
                        let refs = if next_chunk.is_none() {
                            inner.scheduled = false;
                            std::mem::take(&mut inner.refs)
                        } else {
                            Vec::new()
                        };
                        self.finished.store(waits::now(), Relaxed);
                        self.done.store(true, Release);
                        drop(inner);
                        give_back(kept);
                        if !refs.is_empty() {
                            release_refs(refs);
                        }
                        if wake {
                            self.moved.notify_all();
                        }
                        (next_chunk?, false, false)
                    } else {
                        completed += 1;
                        if worker
                            && SUBMITTING.load(Acquire) != 0
                            && completed.is_multiple_of(WORKER_QUANTUM)
                            && !self.required.load(Acquire)
                            && inner.has_pending()
                            && !wake
                            && let Ok(mut ready) = READY.try_lock()
                            && let Some(next) = handoff(&mut ready.queue, self, by_size)
                        {
                            // Exchange one active recording for one queued one.
                            // The number of runnable jobs has not changed.
                            return Some(next);
                        }
                        let next_chunk = inner.next_chunk();
                        if next_chunk.is_none() {
                            inner.scheduled = false;
                            drop(inner);
                            if wake {
                                self.moved.notify_all();
                            }
                            return None;
                        }
                        (next_chunk.unwrap(), wake, false)
                    }
                } else {
                    let Some(chunk) = inner.next_chunk() else {
                        inner.scheduled = false;
                        let wake = self.waiters.load(Acquire) != 0;
                        drop(inner);
                        if wake {
                            self.moved.notify_all();
                        }
                        return None;
                    };
                    let existing_back = inner.back;
                    if existing_back != 0 {
                        back = existing_back as This;
                    }
                    (chunk, false, existing_back == 0)
                }
            };
            if wake_done {
                self.moved.notify_all();
            }
            let timed = waits::Chunk::begin(chunk.len());
            // Allocate/pop the host back-list off `self.inner` so recording and
            // submitting threads never stall behind `BACKS` or `CreateCommandList`.
            if need_back {
                let b = back_list(self.kind) as usize;
                self.back_ptr.store(b, Release);
                held(&self.inner).back = b;
                back = b as This;
            }
            // Self-boost between chunks if this recording became `required` mid-flight.
            if demand_prio
                && let Some((s, ep)) = active_epoch
                && !WORKER_SLOTS[s].is_boosted()
                && self.required.load(Acquire)
                && SUBMITTING.load(Acquire) != 0
            {
                WORKER_SLOTS[s].boost_if_epoch(ep, true);
            }
            // (A global table is read under [`reading`], at each draw.)
            let (_calls, closed) = translate(
                back,
                &chunk,
                &self.abandoned,
                #[cfg(test)]
                None,
            );
            timed.end(self.asked_at.load(Relaxed), !TRANSLATOR.get());
            // A memory wait in what was translated: the list is cut there
            // whatever comes after (a wait recorded stays until the reset,
            // which starts a new recording).
            if prefix_send()
                && !closed
                && !back.is_null()
                && !self.cut.load(Relaxed)
                // SAFETY: the translator's own back; `translate` returned and
                // no borrow of its recording is live.
                && super::waits_in(unsafe { super::recording(back) })
            {
                self.publish_cut();
            }
            prev = Some((chunk, closed));
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        let inner = self.inner.get_mut().unwrap_or_else(|e| e.into_inner());
        give_back(inner.chunks.drain(..).chain(std::mem::take(&mut inner.kept)).collect());
        if inner.back != 0 {
            // Frame generation's inputs are kept by the list of ours a
            // submission will name; that list's next reset would let go of
            // the inputs of a recording the title gave up, but with empty
            // recordings done without one it may be long in coming. Ported
            // from skuza-oss/vodka b96831a (GPL-3.0-or-later).
            if *self.abandoned.get_mut() {
                crate::dlssfg::discard_recording(inner.back as This);
            }
            if !inner.closed {
                // Left in the middle.
                super::close(inner.back as This);
            }
            let bucket = super::host_kind(self.kind);
            let keep = {
                let mut backs = held(&BACKS[bucket]);
                (backs.len() < BACKS_MOST).then(|| backs.push(inner.back)).is_some()
            };
            if !keep {
                // SAFETY: `back_list` made it with `Box::into_raw`; nobody uses it.
                unsafe { drop(Box::from_raw(inner.back as *mut List)) };
            }
        }
        let refs = std::mem::take(&mut inner.refs);
        if !refs.is_empty() {
            release_refs(refs);
        }
    }
}

/// A list of ours, closed (opened by its stream's first call, a reset).
fn back_list(kind: u32) -> This {
    let bucket = super::host_kind(kind);
    if let Some(back) = held(&BACKS[bucket]).pop() {
        // SAFETY: a list of ours nobody uses.
        unsafe { (*(back as *mut List)).kind = kind };
        return back as This;
    }
    Box::into_raw(super::back_list_boxed(kind)).cast_const().cast()
}

thread_local! {
    /// This thread is one of ours that translates.
    static TRANSLATOR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn fast_cores_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        matches!(
            std::env::var("REVIVE_THIN_CORES").ok().as_deref().map(str::trim),
            Some("1" | "fast" | "pcores" | "FAST" | "PCORES")
        )
    })
}

fn threads() -> usize {
    if let Ok(raw) = std::env::var("REVIVE_THIN_THREADS")
        && let Ok(n) = raw.trim().parse::<usize>()
        && n >= 1
    {
        return n.min(MOST_THREADS);
    }
    let cpus = if fast_cores_enabled() {
        crate::host::effective_frame_threads()
    } else {
        std::thread::available_parallelism().map_or(8, |n| n.get())
    };
    // Half logical cores (6 on 12T, 8 on 16T+) avoids oversubscribing cores
    // alongside the title's own recording threads.
    (cpus / 2).clamp(2, 8)
}

#[cfg(test)]
fn priority_for(asked: Option<&str>) -> i32 {
    PriorityMode::parse(asked).peak_priority()
}

pub(super) fn priority() -> i32 {
    priority_mode().peak_priority()
}

/// Opts the calling translator thread out of Windows 11 EcoQoS throttling.
fn disable_thread_power_throttling() {
    // SAFETY: plain call on our own thread; `state` outlives the call.
    unsafe {
        use windows::Win32::System::Threading::{
            GetCurrentThread, SetThreadInformation, THREAD_POWER_THROTTLING_CURRENT_VERSION,
            THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE, ThreadPowerThrottling,
        };
        let state = THREAD_POWER_THROTTLING_STATE {
            Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: 0,
        };
        let _ = SetThreadInformation(
            GetCurrentThread(),
            ThreadPowerThrottling,
            (&raw const state).cast(),
            size_of_val(&state) as u32,
        );
    }
}

fn start() {
    let n = threads();
    let prio_mode = priority_mode();
    let fast_cores = fast_cores_enabled();
    let by_size = largest_first();
    for i in 0..n {
        let worker = move || {
            TRANSLATOR.set(true);
            let slot = i.min(MOST_THREADS - 1);
            SHARD.set(slot);
            if fast_cores {
                crate::host::frame_thread();
            }
            if prio_mode.disable_throttling() {
                disable_thread_power_throttling();
            }
            match prio_mode {
                PriorityMode::AboveNormal => {
                    let _ = set_thread_priority_os(0, true, true);
                }
                PriorityMode::Highest => {
                    // SAFETY: plain call on our own translator thread.
                    unsafe {
                        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY};
                        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY(2));
                    }
                }
                PriorityMode::Demand => {
                    WORKER_SLOTS[slot].register_current_thread();
                }
                PriorityMode::Normal | PriorityMode::NormalUnthrottled => {}
            }
            loop {
                let mut recording = {
                    let mut ready = held(&READY);
                    // Try once per idle transition, off READY. Recheck the queue
                    // after relocking, then sleep even if the restore failed.
                    if ready.queue.is_empty()
                        && prio_mode == PriorityMode::Demand
                        && WORKER_SLOTS[slot].is_boosted()
                    {
                        drop(ready);
                        WORKER_SLOTS[slot].ensure_normal();
                        ready = held(&READY);
                    }
                    loop {
                        if let Some(r) = take_ready(&mut ready.queue, SUBMITTING.load(Acquire) != 0, by_size) {
                            break r;
                        }
                        ready.idle += 1;
                        ready = WORK.wait(ready).unwrap_or_else(|e| e.into_inner());
                        ready.idle -= 1;
                    }
                };
                loop {
                    if prio_mode == PriorityMode::Demand
                        && WORKER_SLOTS[slot].is_boosted()
                        && (!recording.required.load(Acquire) || SUBMITTING.load(Acquire) == 0)
                    {
                        WORKER_SLOTS[slot].ensure_normal();
                    }
                    match recording.run_slice(Some(slot)) {
                        Some(next) => recording = next,
                        None => break,
                    }
                }
            }
        };
        if let Err(e) = std::thread::Builder::new().name(format!("vx-list-{i}")).spawn(worker) {
            tracing::warn!(error = %e, "deferred lists: a thread less to translate them");
        }
    }
    tracing::info!(
        threads = n,
        early_priority = early_priority(),
        largest_first = by_size,
        priority = prio_mode.label(),
        disable_throttling = prio_mode.disable_throttling(),
        cores = if fast_cores { "fast" } else { "all" },
        "deferred lists: list calls are written down and translated by threads of ours \
         (REVIVE_DEFER_LISTS=1, or auto: as tried; their priority: REVIVE_THIN_PRIORITY)"
    );
}

/// The front of a title list whose calls are written down.
fn front<'a>(this: This) -> &'a mut Front {
    // SAFETY: only open-list recording methods call this. The title gives
    // one thread exclusive recording access until close. All submission
    // paths (including the priority pass) use `locked_front` instead.
    unsafe { (*this.cast_mut().cast::<List>()).thin.get_mut() }
}

fn locked_front<'a>(this: This) -> parking_lot::MutexGuard<'a, Front> {
    // SAFETY: a live front. Serialize only this list's handoff, and release
    // the guard before waiting for translation or touching another front.
    unsafe { &(*this.cast::<List>()).thin }.lock()
}

/// Whether `this` is a title list whose calls are written down.
pub(crate) fn is_front(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    // SAFETY: an object whose first field is its function table.
    let table = unsafe { this.cast::<*const ()>().read() };
    table == super::THIN_FUNCTIONS.0.as_ptr().cast() || table == super::NEWER_THIN_FUNCTIONS.0.as_ptr().cast()
}

/// The list of ours to use for `this` now, for a call made outside the
/// stream (a method not written down, an upscaler's or a ray tracing
/// build's recording): what was handed over before is translated first, so
/// the call takes its place in order. `this` itself if it is not a title
/// list written down; null if it has no recording.
pub(crate) fn for_external(this: This) -> This {
    if !is_front(this) {
        return this;
    }
    let recording = {
        let mut front = locked_front(this);
        front.hand_over();
        front.recording.clone()
    };
    let Some(recording) = recording else {
        return std::ptr::null();
    };
    // Timed for the deferred lists' line (`REVIVE_THIN_EXTERNAL_METER`);
    // the wait is the same either way.
    if waits::external_metered() {
        let at = std::time::Instant::now();
        recording.wait(false);
        waits::external(at.elapsed());
    } else {
        recording.wait(false);
    }
    recording.back()
}

/// The list a submission of `this` will name in its place ([`submitted`]):
/// the list of ours of its recording so far (no wait), else `this`.
pub(crate) fn submitted_as(this: This) -> This {
    if !is_front(this) {
        return this;
    }
    match &locked_front(this).recording {
        Some(recording) => recording.back(),
        None => this,
    }
}

/// Moves the batch's queued recordings to the front of `queue`, largest first
/// with `by_size`, and returns the first to translate here (none with
/// `workers_first`: all go to the workers) and how many workers to wake.
fn promote_pending(
    pending: &mut [Arc<Recording>],
    queue: &Mutex<ReadyQueue>,
    by_size: bool,
    workers_first: bool,
) -> (Option<Arc<Recording>>, usize) {
    if by_size && pending.len() > 1 {
        pending.sort_by_cached_key(|r| std::cmp::Reverse(r.remaining_work()));
    }
    let mut promoted = smallvec::SmallVec::<[Arc<Recording>; 8]>::new();
    let mut ready = held(queue);
    if ready.queue.is_empty() {
        return (None, 0);
    }
    for rec in pending {
        if !rec.done()
            && let Some(pos) = ready.queue.iter().position(|r| Arc::ptr_eq(r, rec))
            && let Some(r) = ready.queue.remove(pos)
        {
            promoted.push(r);
        }
    }
    let mut ordered = promoted.into_iter();
    let first = if workers_first { None } else { ordered.next() };
    let remaining = ordered.len();
    for r in ordered.rev() {
        ready.queue.push_front(r);
    }
    let wake = remaining.min(ready.idle);
    (first, wake)
}

/// Takes one of the batch's `pending` recordings out of the `ready` queue for
/// the submitting thread to translate: the first queued in `pending`'s order,
/// or with `smallest` the one with the least work left, and then only when
/// more of the batch is queued than there are idle workers (`idle`) to take
/// it, unless `even_with_idle` (a wait for the workers has timed out). A
/// worker woken for the batch counts as idle until it holds the queue's lock
/// again, so it is counted against one queued recording, not as a reason to
/// leave the surplus queued while this thread sleeps. Only who translates
/// changes. Ported from `skuza-oss/vodka` (`list/thin.rs` `claim_pending`,
/// GPL-3.0-or-later).
fn claim_pending(
    ready: &mut VecDeque<Arc<Recording>>,
    pending: &[Arc<Recording>],
    smallest: bool,
    idle: usize,
    even_with_idle: bool,
) -> Option<Arc<Recording>> {
    if ready.is_empty() {
        return None;
    }
    if smallest && !even_with_idle && idle > 0 {
        let queued = ready.iter().filter(|r| pending.iter().any(|p| Arc::ptr_eq(p, r))).count();
        if queued <= idle {
            return None;
        }
    }
    if !smallest {
        for rec in pending {
            if let Some(pos) = ready.iter().position(|r| Arc::ptr_eq(r, rec)) {
                return ready.remove(pos);
            }
        }
        return None;
    }
    // The lightest is usually still queued: one search for it first.
    if let Some(lightest) = pending.iter().min_by_key(|r| r.remaining_work())
        && let Some(pos) = ready.iter().position(|r| Arc::ptr_eq(r, lightest))
    {
        return ready.remove(pos);
    }
    let mut best: Option<(usize, u64)> = None;
    for rec in pending {
        let size = rec.remaining_work();
        if best.is_some_and(|(_, weight)| size >= weight) {
            continue;
        }
        if let Some(pos) = ready.iter().position(|r| Arc::ptr_eq(r, rec)) {
            best = Some((pos, size));
            if size == 0 {
                break;
            }
        }
    }
    ready.remove(best?.0)
}

/// What the prefix walk sees at one entry of a submission's lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
    /// A list to send (a plain list, or a translated recording's list):
    /// whether it is cut at a memory wait, and whether it has host lists.
    Ready { list: This, cut: bool, lists: bool },
    /// A translated recording with no list of ours: nothing to send.
    Skip,
    /// A recording still being translated: whether a memory wait in it was
    /// translated already.
    Pending { cut: bool },
}

/// Where the prefix walk stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stop {
    /// At a list still being translated, with no cut known in it: walk again
    /// later.
    Wait,
    /// At the first cut: the lists walked are the prefix to send.
    Cut,
    /// The prefix cannot be sent early (no cut, or a cut list with no host
    /// lists while readbacks are kept for a submission's last part).
    Never,
}

/// The lists of a submission ahead of its first cut at a memory wait, in
/// order: exactly the lists `submit_cut` would send at once (`first`), for
/// the prefix send (`REVIVE_THIN_PREFIX_SEND`). Walks on from `next`,
/// appending to `out`; never looks past a list still being translated.
/// `tail_lists`: the cut list must be translated and have host lists
/// (`REVIVE_READBACKS_WHOLE` holds the prefix's readbacks for a part
/// behind it, which must exist).
#[derive(Default)]
struct Prefix {
    next: usize,
    out: Vec<This>,
}

impl Prefix {
    fn advance(&mut self, len: usize, tail_lists: bool, mut look: impl FnMut(usize) -> Look) -> Stop {
        while self.next < len {
            match look(self.next) {
                Look::Pending { cut } => {
                    return if cut && !tail_lists { Stop::Cut } else { Stop::Wait };
                }
                Look::Skip => {}
                Look::Ready { cut: true, lists, .. } => {
                    return if lists || !tail_lists { Stop::Cut } else { Stop::Never };
                }
                Look::Ready { list, cut: false, .. } => self.out.push(list),
            }
            self.next += 1;
        }
        Stop::Never
    }
}

fn resolve_slots(out: &mut Vec<This>, slots: Vec<(usize, Arc<Recording>)>) {
    if !slots.is_empty() {
        // Only a missing translated back is dropped. Plain lists may themselves be null.
        let mut slots = slots.into_iter().peekable();
        let mut index = 0;
        out.retain_mut(|entry| {
            let slot = slots.next_if(|(at, _)| *at == index);
            index += 1;
            if let Some((_, recording)) = slot {
                *entry = recording.back();
                !entry.is_null()
            } else {
                true
            }
        });
    }
}

/// Whether sending a submission's lists ahead of its first cut at a memory
/// wait early (VODKA's prefix send, G094) could have put work on the card
/// sooner: `lists` are the submission's in order, each as (cut at a memory
/// wait, a list to send, still being translated when the submission began).
/// Only when there is a list to send ahead of the cut and a list at or
/// behind it was still being translated; lists being translated ahead of
/// the cut alone hold the prefix back as much as the whole submission.
fn prefix_could_go_first(lists: impl IntoIterator<Item = (bool, bool, bool)>) -> bool {
    let mut ahead = false;
    let mut cut = false;
    for (is_cut, present, pending) in lists {
        if !cut {
            if !is_cut {
                ahead |= present;
                continue;
            }
            if !ahead {
                return false;
            }
            cut = true;
        }
        if pending {
            return true;
        }
    }
    false
}

/// The lists of ours for the title lists of a submission, in order, each
/// translated to its end (lists not written down as they are).
///
/// Batch-aware submission drain (VODKA Wave 8 + v0.7.3 + `#438`): marks the
/// entire batch `required` upfront so workers immediately preempt background
/// lists and inherit `ABOVE_NORMAL` priority on demand, promotes still-queued
/// recordings largest-first to the front of [`READY`], wakes idle workers, and
/// lets the submitting thread steal & translate queued work before waiting.
pub(crate) fn submitted(lists: &[This]) -> Vec<This> {
    submitted_with(lists, None::<fn(&[This])>)
}

/// [`submitted`], and `send` is given the lists ahead of the submission's
/// first cut at a memory wait once they are translated while lists at or
/// behind the cut still are (`REVIVE_THIN_PREFIX_SEND`, [`Prefix`]); at
/// most once, and not at all if they never are. What is returned is the
/// same either way, the prefix given to `send` first.
pub(crate) fn submitted_prefix(lists: &[This], send: impl FnOnce(&[This])) -> Vec<This> {
    submitted_with(lists, Some(send))
}

fn submitted_with(lists: &[This], mut send: Option<impl FnOnce(&[This])>) -> Vec<This> {
    let began = std::time::Instant::now();
    let mut prefix = Prefix::default();
    let mut prefix_sent = 0usize;
    let mut send_time = std::time::Duration::ZERO;
    let tail_lists = send.is_some() && crate::copyback::buffers::whole_enabled();
    let prioritize = early_priority();
    let by_size = largest_first();
    let demand_boost = priority_mode() == PriorityMode::Demand;
    let mut _priority = None;
    let mut out = Vec::with_capacity(lists.len());
    let mut slots: Vec<(usize, Arc<Recording>)> = Vec::new();
    let mut pending: Vec<Arc<Recording>> = Vec::new();
    // Pre-mark every incomplete recording in this batch before closing any list
    // so workers waking or hitting a chunk boundary immediately see the full
    // batch (including large recordings near the end of `lists`).
    if prioritize && lists.len() > 1 {
        for &l in lists {
            if is_front(l)
                && let Some(r) = &locked_front(l).recording
                && !r.done()
            {
                _priority.get_or_insert_with(Submission::begin);
                r.required.store(true, Release);
            }
        }
    }
    for &l in lists {
        if !is_front(l) {
            out.push(l);
            continue;
        }
        let mut front = locked_front(l);
        // Workers may take work while this loop closes the rest of the batch.
        if prioritize
            && let Some(r) = &front.recording
            && !r.done()
        {
            _priority.get_or_insert_with(Submission::begin);
            r.required.store(true, Release);
        }
        front.close();
        front.submitted = true;
        if let Some(recording) = &front.recording {
            if !recording.done() {
                pending.push(recording.clone());
                slots.push((out.len(), recording.clone()));
                out.push(std::ptr::null());
            } else {
                let back = recording.back();
                if !back.is_null() {
                    out.push(back);
                }
            }
        }
    }
    if !pending.is_empty() {
        waits::add(waits::Count::Waited, 1);
        waits::add(waits::Count::Lists, pending.len() as u64);
        let asked = waits::now();
        for r in &pending {
            let _ = r.asked_at.compare_exchange(0, asked, Relaxed, Relaxed);
        }
        let left = || {
            pending.iter().map(|r| r.handed_words.load(Relaxed).saturating_sub(r.translated_words.load(Relaxed)))
        };
        waits::add(waits::Count::Words, left().sum());
        waits::add(waits::Count::Largest, left().max().unwrap_or(0));
        // Immediately elevate any worker already translating an in-flight
        // recording from this batch so it runs in parallel with our inline work.
        if demand_boost {
            for rec in &pending {
                boost_owner(rec);
            }
        }
        // Claim the first (largest) queued recording and leave the rest at the
        // front of `READY` for workers, waking any idle workers immediately.
        // With `steal_smallest` the whole batch goes to the workers first.
        let smallest = steal_smallest();
        let (mut first, wake) = promote_pending(&mut pending, &READY, by_size, smallest);
        wake_workers(wake);
        // Drain all remaining incomplete recordings: prefer stealing any
        // queued item in this batch over sleeping on an in-flight item.
        let mut check_ready = true;
        // A wait for the workers timed out: claim even with idle workers.
        let mut timed_out = false;
        loop {
            pending.retain(|r| !r.done());
            if pending.is_empty() {
                break;
            }
            // The lists ahead of the first cut, once translated, go now: only
            // the group before a memory wait is independent of what follows.
            if send.is_some() {
                let stop = prefix.advance(out.len(), tail_lists, |i| look_at(&out, &slots, i));
                match stop {
                    Stop::Wait => {}
                    Stop::Never => send = None,
                    Stop::Cut => {
                        let flush = send.take().expect("checked above");
                        if !prefix.out.is_empty() {
                            let at = std::time::Instant::now();
                            flush(&prefix.out);
                            send_time = at.elapsed();
                            prefix_sent = prefix.out.len();
                        }
                    }
                }
            }
            if let Some(rec) = first.take() {
                let at = std::time::Instant::now();
                rec.run_guarded();
                waits::add_time(waits::Count::Own, at.elapsed());
                continue;
            }
            if check_ready {
                let (claimed, queued) = {
                    let mut ready = held(&READY);
                    let idle = ready.idle;
                    let claimed = claim_pending(&mut ready.queue, &pending, smallest, idle, timed_out);
                    (claimed, !ready.queue.is_empty())
                };
                if let Some(rec) = claimed {
                    let at = std::time::Instant::now();
                    rec.run_guarded();
                    waits::add_time(waits::Count::Own, at.elapsed());
                    continue;
                }
                // All remaining recordings are closed and actively running on
                // workers (or, stealing the smallest, left to idle workers
                // that are waking); skip re-locking `READY` unless a wait
                // times out or work is still queued.
                check_ready = smallest && queued;
            }
            if demand_boost {
                for rec in &pending {
                    boost_owner(rec);
                }
            }
            // All remaining recordings are actively running on `vx-list-*`
            // threads; wait on the first (largest) one, or while a prefix may
            // still be sent, on the first still being translated in order.
            let gap = if send.is_some() { slot_at(&slots, prefix.next) } else { None };
            let target = gap.unwrap_or(&pending[0]);
            let at = waits::now();
            let inner = held(&target.inner);
            // A cut published in the gap sends the prefix at the next turn.
            let prefix_due = gap.is_some() && !tail_lists && target.cut.load(Acquire);
            if !target.done() && !prefix_due {
                let notified = target.wait_for_change(inner, std::time::Duration::from_millis(5));
                let ends = pending.iter().map(|r| if r.done() { r.finished.load(Relaxed) } else { u64::MAX });
                waits::asleep(at, waits::now(), ends);
                if !notified {
                    check_ready = true;
                    timed_out = true;
                }
            }
        }
    }
    // For the frame line (`crate::submitcpu`): the submission is cut at a memory
    // wait with lists ahead of the cut, and a list at or behind the cut was still
    // being translated when this call began, so the lists ahead of the cut could
    // have gone to the card while it was. Taken before the slots are resolved,
    // whose indices are of `out` as it is now.
    if !slots.is_empty() {
        let mut at_slot = slots.iter().map(|(at, r)| (*at, r)).peekable();
        let lists = out.iter().enumerate().map(|(i, &l)| match at_slot.next_if(|(at, _)| *at == i) {
            Some((_, recording)) => {
                let back = recording.back();
                (super::cut_list(back), !back.is_null(), true)
            }
            None => (super::cut_list(l), !l.is_null(), false),
        });
        if prefix_could_go_first(lists) {
            crate::submitcpu::cut_in_flight();
        }
    }
    resolve_slots(&mut out, slots);
    debug_assert!(prefix_sent == 0 || out[..prefix_sent] == prefix.out[..]);
    waits::add(waits::Count::Calls, 1);
    waits::waited(began.elapsed().saturating_sub(send_time));
    waits::line_due();
    out
}

/// The recording at `out` index `at` of a submission being translated, if
/// that entry is one (`slots` are in index order).
fn slot_at(slots: &[(usize, Arc<Recording>)], at: usize) -> Option<&Arc<Recording>> {
    slots.binary_search_by_key(&at, |(i, _)| *i).ok().map(|k| &slots[k].1)
}

/// What the prefix walk sees at `out` index `i` ([`Prefix`]).
fn look_at(out: &[This], slots: &[(usize, Arc<Recording>)], i: usize) -> Look {
    let list = match slot_at(slots, i) {
        Some(rec) if !rec.done() => return Look::Pending { cut: rec.cut.load(Acquire) },
        Some(rec) => {
            let back = rec.back();
            if back.is_null() {
                return Look::Skip;
            }
            back
        }
        None => out[i],
    };
    let cut = super::cut_list(list);
    Look::Ready { list, cut, lists: cut && !super::host_lists_of(list).is_empty() }
}

/// The time the rest of a submission took, its lists translated.
pub(crate) fn sent(time: std::time::Duration) {
    waits::add_time(waits::Count::Rest, time);
}

/// Before the title rewrites a global block's table (once a frame): while the
/// returned guard lives, each persistent table this thread writes is kept from
/// the draws being translated, from its first write on ([`table_writing`]).
/// The caller lets one rewrite run at a time (the front end's lock): a rewrite
/// takes tables' locks in the order it writes them.
pub(crate) fn drain() -> Option<Rewriting> {
    on().then(Rewriting::begin)
}

/// The title's persistent tables: 62 global blocks, two frame halves each. A
/// set of them is a `u128`; more tables would share locks.
const TABLES: usize = 128;

/// Per persistent table, a lock per translating thread (and one for the
/// others), each on its own cache line: a draw being translated reads a table
/// under its thread's ([`reading`]); a rewrite takes them all. A draw holds
/// one table's lock at a time and waits for no other, so a rewrite may take
/// them in any order.
#[repr(align(64))]
struct Shard(std::sync::RwLock<()>);
const SHARDS: usize = MOST_THREADS + 1;
static LOCKS: [[Shard; SHARDS]; TABLES] =
    [const { [const { Shard(std::sync::RwLock::new(())) }; SHARDS] }; TABLES];

/// The locks a table has in use: one for each translating thread and one for
/// the others.
fn lanes() -> usize {
    static LANES: OnceLock<usize> = OnceLock::new();
    *LANES.get_or_init(|| threads().min(MOST_THREADS) + 1)
}

thread_local! {
    /// This thread's lock of each table.
    static SHARD: std::cell::Cell<usize> = const { std::cell::Cell::new(MOST_THREADS) };
    /// A rewrite is under way on this thread (what it hands over then goes to
    /// threads of ours, whatever [`adapt`] says), the tables it has locked,
    /// and their locks.
    static REWRITING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static LOCKED: std::cell::Cell<u128> = const { std::cell::Cell::new(0) };
    static HELD: std::cell::RefCell<Vec<std::sync::RwLockWriteGuard<'static, ()>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// A rewrite of a global table under way on this thread (not `Send`: the locks
/// it takes are the thread's).
pub(crate) struct Rewriting {
    _thread: std::marker::PhantomData<*const ()>,
    /// Dropped once the locks are ([`Drop::drop`] runs before the fields').
    _raised: Option<Raised>,
    /// The gate it passed ([`Gate::rewrite_enter`]) with the prefix send on,
    /// left once the locks are.
    gated: Option<&'static Gate>,
}

/// This thread of the title's at the highest normal priority
/// (`REVIVE_THIN_REWRITE_BOOST=1`), at its own again when dropped: while it
/// holds a global table's locks, every draw being translated that reads the
/// table waits for it. After `ByBogdy/victory-bogdy` V2.4
/// (`BOGDY_THIN_REWRITE_BOOST`, GPL-3.0-or-later).
struct Raised(i32);

impl Raised {
    #[cfg(windows)]
    fn begin() -> Option<Self> {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};
        static ON: OnceLock<bool> = OnceLock::new();
        if !*ON.get_or_init(|| {
            std::env::var("REVIVE_THIN_REWRITE_BOOST")
                .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
        }) {
            return None;
        }
        // SAFETY: this thread's pseudo-handle, used at once.
        let was = unsafe { GetThreadPriority(GetCurrentThread()) };
        // Only up, and only from a level a title's thread has: not an idle or
        // a time critical one, nor the value that says the query failed.
        ((-2..HIGHEST).contains(&was) && set_thread_level_os(0, true, HIGHEST)).then_some(Raised(was))
    }

    #[cfg(not(windows))]
    fn begin() -> Option<Self> {
        None
    }
}

impl Drop for Raised {
    fn drop(&mut self) {
        set_thread_level_os(0, true, self.0);
    }
}

impl Rewriting {
    fn begin() -> Self {
        Self::begin_at(prefix_send().then_some(&GATE))
    }

    /// With `gate` (the prefix send on): through it first, holding no table
    /// lock yet ([`table_writing`] takes them only once `REWRITING` is set),
    /// so that no submission waiting for translation with the guest order
    /// held ever waits for this rewrite.
    fn begin_at(gate: Option<&'static Gate>) -> Self {
        if let Some(gate) = gate
            && let Some(waited) = gate.rewrite_enter()
        {
            crate::submitcpu::prefix(crate::submitcpu::Prefix::GateWaits, 1);
            crate::submitcpu::prefix(crate::submitcpu::Prefix::GateWaitUs, waited.as_micros() as u64);
            crate::submitcpu::prefix(crate::submitcpu::Prefix::GateWaitMaxUs, waited.as_micros() as u64);
        }
        REWRITING.set(true);
        Rewriting { _thread: std::marker::PhantomData, _raised: Raised::begin(), gated: gate }
    }
}

impl Drop for Rewriting {
    fn drop(&mut self) {
        REWRITING.set(false);
        LOCKED.set(0);
        HELD.with_borrow_mut(Vec::clear);
        // Every table lock is let go: prefixes may open again.
        if let Some(gate) = self.gated {
            gate.rewrite_leave();
        }
    }
}

/// Whether this thread is rewriting a global table.
pub(crate) fn rewriting() -> bool {
    REWRITING.get()
}

/// Persistent table `i` is about to be written on this thread: in a rewrite,
/// no draw reads it until the rewrite ends.
pub(crate) fn table_writing(i: u32) {
    if i as usize >= TABLES {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!(
                table = i,
                locks = TABLES,
                "deferred lists: a table past the lock count; it shares a lock"
            )
        });
    }
    let table = i as usize % TABLES;
    if !REWRITING.get() || (LOCKED.get() & (1u128 << table)) != 0 {
        return;
    }
    HELD.with_borrow_mut(|held| {
        let shards = &LOCKS[table][..lanes()];
        // Grow before taking the first lane so allocation never stalls
        // readers behind a partially acquired table.
        held.reserve(shards.len());
        held.extend(shards.iter().map(|s| s.0.write().unwrap_or_else(|e| e.into_inner())));
    });
    LOCKED.set(LOCKED.get() | 1 << table);
}

/// Protect a draw's snapshot of table `i` and its write count.
pub(crate) fn reading(i: u32) -> Option<std::sync::RwLockReadGuard<'static, ()>> {
    if !on() {
        return None;
    }
    let lane = SHARD.get().min(lanes() - 1);
    Some(LOCKS[i as usize % TABLES][lane].0.read().unwrap_or_else(|e| e.into_inner()))
}

// ---------------------------------------------------------------------------
// The words of a call.

/// An argument as a word.
trait Word: Copy {
    fn word(self) -> u64;
    fn unword(w: u64) -> Self;
    /// Retain any COM object pointer carried by this argument.
    #[inline]
    fn retain(self, _front: &mut Front) {}
}
macro_rules! words {
    ($($t:ty),*) => { $(impl Word for $t {
        #[inline]
        fn word(self) -> u64 { self as u64 }
        #[inline]
        fn unword(w: u64) -> Self { w as $t }
    })* };
}
words!(u8, u32, i32, u64);
impl Word for This {
    #[inline]
    fn word(self) -> u64 {
        self as u64
    }
    #[inline]
    fn unword(w: u64) -> Self {
        w as This
    }
    #[inline]
    fn retain(self, front: &mut Front) {
        front.retain(self);
    }
}
impl Word for f32 {
    #[inline]
    fn word(self) -> u64 {
        u64::from(self.to_bits())
    }
    #[inline]
    fn unword(w: u64) -> Self {
        f32::from_bits(w as u32)
    }
}

/// The methods whose arguments are all plain values: the one the title
/// calls, and the call made of it later.
macro_rules! plain {
    ($($op:ident $name:ident = $was:path, ($($a:ident: $t:ty),*);)*) => {
        #[allow(clippy::upper_case_acronyms, non_camel_case_types)]
        #[repr(u64)]
        enum Plain { $($op),* , END }
        $(extern "system" fn $name(this: This $(, $a: $t)*) {
            let f = front(this);
            $(Word::retain($a, f);)*
            f.put(Plain::$op as u64, &[$(Word::word($a)),*]);
        })*
        /// Whether `op` was one of them; made on `list`.
        #[inline]
        fn run_plain(op: u64, list: This, w: &[u64]) -> bool {
            match op {
                $(n if n == Plain::$op as u64 => {
                    let mut words = w.iter();
                    $(let $a: $t = Word::unword(words.next().copied().unwrap_or(0));)*
                    let _ = words;
                    let _ = $was(list $(, $a)*);
                })*
                _ => return false,
            }
            true
        }
    };
}

plain! {
    TOPOLOGY topology = state::topology, (v: u32);
    STENCIL_REF stencil_ref = state::stencil_ref, (v: u32);
    DEPTH_BOUNDS depth_bounds = state::depth_bounds, (min: f32, max: f32);
    QUAD_MASK quad_mask = state::quad_mask, (mask: u64);
    COMPUTE_CONSTANT compute_constant = state::compute_constant, (slot: u32, value: u32, offset: u32);
    GRAPHICS_CONSTANT graphics_constant = state::graphics_constant, (slot: u32, value: u32, offset: u32);
    COMPUTE_VIEW compute_view = state::compute_view, (slot: u32, address: u64);
    GRAPHICS_VIEW graphics_view = state::graphics_view, (slot: u32, address: u64);
    SET_PIPELINE set_pipeline_put = super::set_pipeline, (pipeline: This);
    DRAW draw = state::draw, (vertices: u32, instances: u32, first: u32, first_instance: u32);
    DRAW_INDEXED draw_indexed = state::draw_indexed, (indices: u32, instances: u32, first: u32, base: i32, first_instance: u32);
    DISPATCH dispatch = state::dispatch, (x: u32, y: u32, z: u32);
    DISPATCH_X dispatch_x = super::dispatch_x, (x: u32, y: u32, z: u32, flags: u32);
    DISPATCH_MESH dispatch_mesh = state::dispatch_mesh, (x: u32, y: u32, z: u32);
    DISPATCH_MESH_X dispatch_mesh_x = state::dispatch_mesh_x, (x: u32, flags: u64, indirect: u64, payload: u64);
    COPY_BUFFER copy_buffer_region = super::copy_buffer_region, (dst: This, dst_offset: u64, src: This, src_offset: u64, len: u64);
    COPY_RESOURCE copy_resource = super::copy_resource, (dst: This, src: This);
    COPY_RESOURCE_X copy_resource_x = super::copy_resource_x, (dst: This, src: This, flags: u32);
    COPY_MEMORY copy_memory = super::copy_memory, (dst: u64, src: u64, len: u64, flags: u32);
    RESOLVE resolve = super::resolve, (dst: This, dst_sub: u32, src: This, src_sub: u32, format: u32);
    BEGIN_QUERY begin_query = super::begin_query, (heap: This, kind: u32, index: u32);
    END_QUERY end_query = super::end_query, (heap: This, kind: u32, index: u32);
    RESOLVE_QUERIES resolve_queries = super::resolve_queries, (heap: This, kind: u32, first: u32, count: u32, buffer: This, offset: u64);
    EXECUTE_INDIRECT execute_indirect = super::execute_indirect, (signature: This, max: u32, arguments: This, offset: u64, count: This, count_offset: u64);
    WRITE32 write32 = super::write32, (address: u64, value: u32, flush: u32, flags: u32);
    WRITE64 write64 = super::write64, (address: u64, value: u64, flush: u32, flags: u32);
    WAIT_VALUE wait_value = super::wait_value, (address: u64, comparison: u32, reference: u32, mask: u32, flags: u32);
    WAIT_VALUE64 wait_value64 = super::wait_value64, (address: u64, comparison: u32, reference: u64, flags: u32);
    SYNC_CACHE sync_cache = super::sync_cache, (flags: u32, control: u32, address: u64, size: u64);
    SYNC_WAIT sync_wait = super::sync_wait, (flags: u32, control: u32, address: u64, size: u64);
}

/// The title's setting of a pipeline (vtable slot 25): its host pipeline is
/// asked for at once ([`crate::pipeline::ask_ahead`], no wait), while the
/// call is only written down and translated later, so a list's missing
/// pipelines are made together before its draws reach them; then written
/// down as every plain call ([`set_pipeline_put`]).
extern "system" fn set_pipeline(this: This, pipeline: This) {
    crate::pipeline::ask_ahead(pipeline);
    set_pipeline_put(this, pipeline);
}

const fn after(n: u64) -> u64 {
    Plain::END as u64 + n
}
const RESET: u64 = after(0);
const CLOSE: u64 = after(1);
const UPLOAD: u64 = after(2);
const BARRIER: u64 = after(3);
const BARRIER_GROUPS: u64 = after(4);
const VIEWPORTS: u64 = after(5);
const SCISSORS: u64 = after(6);
const BLEND_FACTOR: u64 = after(7);
const HEAPS: u64 = after(8);
const COMPUTE_CONSTANTS: u64 = after(9);
const GRAPHICS_CONSTANTS: u64 = after(10);
const INDEX_BUFFER: u64 = after(11);
const VERTEX_BUFFERS: u64 = after(12);
const TARGETS: u64 = after(13);
const CLEAR_RTV: u64 = after(14);
const CLEAR_DSV: u64 = after(15);
const COPY_TEXTURE: u64 = after(16);
const TABLE: u64 = after(17);
const ROOT_VIEW: u64 = after(18);

/// Whether translating `op` only changes the state of the list of ours it is
/// made on: a list that records nothing else does nothing when run (D3D12
/// lists inherit no state), and nothing outside it sees the translation.
/// The reset only keeps its pipeline. Not pure: setting a pipeline (first
/// use, warming), the topology (says once), tables (persistent layouts),
/// targets (the views behind them), uploads (blocks handed to the title),
/// barriers (layouts), every command the card runs, and any op not named.
/// Diagnostics builds count quad masks and note root views and their
/// writers at translation, so those are not pure there. Ported from
/// skuza-oss/vodka b96831a (GPL-3.0-or-later) `is_pure_state_op`, checked
/// against what our translation of each does.
const fn is_pure_state_op(op: u64) -> bool {
    matches!(
        op,
        RESET
            | CLOSE
            | VIEWPORTS
            | SCISSORS
            | BLEND_FACTOR
            | HEAPS
            | COMPUTE_CONSTANTS
            | GRAPHICS_CONSTANTS
            | INDEX_BUFFER
            | VERTEX_BUFFERS
            | ROOT_VIEW
    ) || op == Plain::COMPUTE_CONSTANT as u64
        || op == Plain::GRAPHICS_CONSTANT as u64
        || (!cfg!(feature = "diagnostics")
            && (op == Plain::STENCIL_REF as u64
                || op == Plain::DEPTH_BOUNDS as u64
                || op == Plain::QUAD_MASK as u64
                || op == Plain::COMPUTE_VIEW as u64
                || op == Plain::GRAPHICS_VIEW as u64))
}

/// The bytes of `count` things at `items` (none if null).
fn bytes_of<'a, T>(items: *const T, count: usize) -> &'a [u8] {
    if items.is_null() || count == 0 {
        return &[];
    }
    // SAFETY: the title passes `count` items.
    unsafe { std::slice::from_raw_parts(items.cast(), count * size_of::<T>()) }
}

/// Where the things are in a stream (null for none).
fn at<T>(w: &[u64], from: usize, count: usize) -> *const T {
    if count == 0 || from >= w.len() { std::ptr::null() } else { w[from..].as_ptr().cast() }
}

/// [`at`] where an empty array is not null.
fn at_or<T>(w: &[u64], from: usize) -> *const T {
    // SAFETY: at most one past the end.
    unsafe { w.as_ptr().add(from.min(w.len())).cast() }
}

/// A render target or depth view's record: as large as `RtvRecord` (the
/// title's view slots are 128 bytes apart).
const RECORD: usize = size_of::<crate::descriptor::RtvRecord>().div_ceil(8);
fn record(handle: u64) -> [u64; RECORD] {
    let mut words = [0u64; RECORD];
    if handle != 0 {
        // SAFETY: a view slot the title passes (larger than a record).
        unsafe {
            std::ptr::copy_nonoverlapping(
                handle as *const u8,
                words.as_mut_ptr().cast(),
                size_of::<crate::descriptor::RtvRecord>(),
            )
        };
    }
    words
}

// ---------------------------------------------------------------------------
// The methods that write their calls down.

extern "system" fn list_close(this: This) -> HRESULT {
    locked_front(this).close();
    S_OK
}
extern "system" fn list_reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes one of our lists.
    let kind = unsafe { (*this.cast::<List>()).kind };
    locked_front(this).begin(kind, pipeline);
    S_OK
}
extern "system" fn list_reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    list_reset(this, allocator, pipeline)
}

/// A block handed out by [`allocate_upload`]: ours until the list of ours
/// takes it (its stream's `UPLOAD`).
struct Upload(Vec<u8>, u64, u64);

/// As [`super::allocate_upload`]: the block is made now (the title writes
/// it at once); the list of ours keeps it and its state is told its range
/// in order.
extern "system" fn allocate_upload(this: This, size: u32, alignment: u32) -> *mut u8 {
    let (size, align) = (u64::from(size), (alignment as usize).max(16));
    let Some(len) = usize::try_from(size).ok().and_then(|s| s.checked_add(align)) else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let mut f = locked_front(this);
    let mut block = vec![0u8; len];
    let start = block.as_mut_ptr();
    // SAFETY: the offset is below `align`, so `size` bytes fit after it.
    let place = unsafe { start.add(start.align_offset(align)) };
    if f.closed || f.recording.is_none() {
        // Not null: without the deferral a block is handed out whatever the
        // list's state, and the title reads through what it is given.
        f.unrecorded.push(block);
        return place;
    }
    // (Moving the vector keeps its heap block where it is.)
    let upload = Box::new(Upload(block, place as u64, size));
    f.put(UPLOAD, &[Box::into_raw(upload) as u64]);
    place
}

extern "system" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    if !barriers.is_null() {
        let f = front(this);
        // SAFETY: the title passes `count` barriers.
        let slice = unsafe { std::slice::from_raw_parts(barriers, count as usize) };
        for b in slice {
            f.retain(b.first);
            if b.kind == 1 {
                f.retain(b.second as This);
            }
        }
        f.put_with(BARRIER, &[u64::from(count)], &[bytes_of(barriers, count as usize)]);
    }
    0
}

/// `D3D12_BARRIER_GROUP` as the title builds it (`crate::barriers`): its
/// records' size by kind (global, texture, buffer).
#[repr(C)]
#[derive(Clone, Copy)]
struct Group {
    kind: u32,
    count: u32,
    records: *const u8,
}
const _: () = assert!(size_of::<Group>() == 16);
fn group_record_size(kind: u32) -> Option<usize> {
    match kind {
        0 => Some(16),
        1 => Some(64),
        2 => Some(40),
        _ => None,
    }
}
/// The most groups and records a call has (as `crate::barriers` reads them).
const MOST_GROUPS: u32 = 256;
const MOST_RECORDS: u32 = 1024;

/// The groups and their records copied: `(count, carried)`, then per group
/// its kind and count, then the records. Not carried (a group of a kind
/// unknown, too many): null groups, which `crate::barriers` takes as a full
/// barrier.
extern "system" fn barrier_groups(this: This, count: u32, groups: *const u8) {
    let f = front(this);
    if f.closed || f.recording.is_none() {
        return;
    }
    let mut payload_words = 2usize;
    let carried = !groups.is_null() && count > 0 && count <= MOST_GROUPS && {
        // SAFETY: the title passes `count` groups.
        let gs = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
        let mut ok = true;
        payload_words += gs.len();
        for g in gs {
            let Some(size) = group_record_size(g.kind) else {
                ok = false;
                break;
            };
            if g.count != 0 && (g.records.is_null() || g.count > MOST_RECORDS) {
                ok = false;
                break;
            }
            payload_words += (size * g.count as usize).div_ceil(8);
        }
        ok
    };
    if !carried {
        f.put(BARRIER_GROUPS, &[u64::from(count), 0]);
        return;
    }
    // SAFETY: as above.
    let gs = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
    // Write header, `[count, 1]`, group heads, and record blobs straight into
    // `f.words` with zero intermediate `Vec` allocations.
    f.has_work = true;
    f.words.reserve(1 + payload_words);
    f.words.push(BARRIER_GROUPS | (payload_words as u64) << 16);
    f.words.push(u64::from(count));
    f.words.push(1);
    for g in gs {
        f.words.push(u64::from(g.kind) | u64::from(g.count) << 32);
    }
    for g in gs {
        let size = group_record_size(g.kind).unwrap_or(0);
        let bytes = bytes_of(g.records, size * g.count as usize);
        // Retain every `ID3D12Resource*` referenced by texture (offset 24, stride 64)
        // or buffer (offset 16, stride 40) barrier records.
        let res_off = match g.kind {
            1 => Some(24usize),
            2 => Some(16usize),
            _ => None,
        };
        if let Some(off) = res_off
            && size >= off + size_of::<usize>()
        {
            for rec in bytes.chunks_exact(size) {
                let raw = usize::from_ne_bytes(rec[off..off + size_of::<usize>()].try_into().unwrap());
                f.retain(raw as This);
            }
        }
        f.push_blob_reserved(bytes);
    }
    if f.words.len() >= chunk() {
        f.hand_over();
    }
}

extern "system" fn viewports(this: This, count: u32, items: *const D3D12_VIEWPORT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(VIEWPORTS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn scissors(this: This, count: u32, items: *const RECT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(SCISSORS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
    let given = !factor.is_null();
    front(this).put_with(BLEND_FACTOR, &[u64::from(given)], &[bytes_of(factor, usize::from(given))]);
}
extern "system" fn heaps(this: This, count: u32, items: *const This) {
    let count = if items.is_null() { 0 } else { count };
    let f = front(this);
    if count > 0 {
        // SAFETY: the title passes `count` descriptor heap pointers.
        for &heap in unsafe { std::slice::from_raw_parts(items, count as usize) } {
            f.retain(heap);
        }
    }
    f.put_with(HEAPS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
fn constants(this: This, op: u64, slot: u32, count: u32, values: *const u32, offset: u32) {
    let count = if values.is_null() { 0 } else { count };
    front(this).put_with(
        op,
        &[u64::from(slot) | u64::from(offset) << 32, u64::from(count)],
        &[bytes_of(values, count as usize)],
    );
}
extern "system" fn compute_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, COMPUTE_CONSTANTS, slot, count, values, offset);
}
extern "system" fn graphics_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, GRAPHICS_CONSTANTS, slot, count, values, offset);
}

/// A table bound: with the layout of the fill this thread made just before
/// (`crate::tablefill::noted`, taken now: it is this thread's).
fn bind_table(this: This, compute: bool, slot: u32, handle: u64) {
    let noted = crate::tablefill::noted(handle);
    front(this).put(
        TABLE,
        &[
            u64::from(compute) | u64::from(noted.is_some()) << 1 | u64::from(slot) << 32,
            handle,
            noted.unwrap_or(0),
        ],
    );
}
extern "system" fn compute_table(this: This, slot: u32, handle: u64) {
    bind_table(this, true, slot, handle);
}
extern "system" fn graphics_table(this: This, slot: u32, handle: u64) {
    bind_table(this, false, slot, handle);
}

/// A root shader resource or unordered access view: with the size the
/// engine's setter stored on this thread (`crate::rootsize`, taken now).
fn root_view(this: This, compute: bool, uav: bool, slot: u32, address: u64) {
    let size = state::root_size(compute, uav, slot, address);
    front(this).put(ROOT_VIEW, &[u64::from(compute) | u64::from(slot) << 32, address, size]);
}
extern "system" fn compute_srv(this: This, slot: u32, address: u64) {
    root_view(this, true, false, slot, address);
}
extern "system" fn graphics_srv(this: This, slot: u32, address: u64) {
    root_view(this, false, false, slot, address);
}
extern "system" fn compute_uav(this: This, slot: u32, address: u64) {
    root_view(this, true, true, slot, address);
}
extern "system" fn graphics_uav(this: This, slot: u32, address: u64) {
    root_view(this, false, true, slot, address);
}

extern "system" fn index_buffer(this: This, view: *const IndexView) {
    let given = !view.is_null();
    front(this).put_with(INDEX_BUFFER, &[u64::from(given)], &[bytes_of(view, usize::from(given))]);
}
extern "system" fn vertex_buffers(this: This, start: u32, count: u32, views: *const VertexView) {
    let given = !views.is_null();
    front(this).put_with(
        VERTEX_BUFFERS,
        &[u64::from(start) | u64::from(count) << 32, u64::from(given)],
        &[bytes_of(views, if given { count as usize } else { 0 })],
    );
}
extern "system" fn targets(this: This, count: u32, handles: *const u64, one_range: i32, depth: *const u64) {
    let count = if handles.is_null() { 0 } else { (count as usize).min(8) };
    // SAFETY: the title passes a handle or null.
    let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
    let mut records = [0u64; RECORD * 9];
    let mut present = 0u64;
    for i in 0..count {
        // SAFETY: the title passes `count` handles, or the first of a range
        // of views 128 bytes apart.
        let handle = unsafe { if one_range != 0 { *handles + 128 * i as u64 } else { *handles.add(i) } };
        present |= u64::from(handle != 0) << i;
        records[i * RECORD..(i + 1) * RECORD].copy_from_slice(&record(handle));
    }
    records[count * RECORD..(count + 1) * RECORD].copy_from_slice(&record(depth));
    let records = &records[..(count + 1) * RECORD];
    front(this).put_with(
        TARGETS,
        &[count as u64, present, u64::from(depth != 0)],
        &[bytes_of(records.as_ptr(), records.len())],
    );
}
extern "system" fn clear_rtv(this: This, handle: u64, color: *const [f32; 4], count: u32, rects: *const Rect) {
    if handle == 0 || color.is_null() {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_RTV,
        &[u64::from(count)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(color, 1), bytes_of(rects, count as usize)],
    );
}
extern "system" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    if handle == 0 {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_DSV,
        &[u64::from(count), u64::from(flags) | u64::from(stencil) << 32, Word::word(depth)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(rects, count as usize)],
    );
}
extern "system" fn copy_texture_region(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    if dst.is_null() || src.is_null() {
        return;
    }
    let f = front(this);
    // SAFETY: checked non-null; the title passes copy locations.
    unsafe {
        f.retain((*dst).resource);
        f.retain((*src).resource);
    }
    let boxed = !source_box.is_null();
    f.put_with(
        COPY_TEXTURE,
        &[u64::from(x) | u64::from(y) << 32, u64::from(z) | u64::from(boxed) << 32],
        &[bytes_of(dst, 1), bytes_of(src, 1), bytes_of(source_box, usize::from(boxed))],
    );
}
#[allow(clippy::too_many_arguments)] // the method's own arguments
extern "system" fn copy_texture_region_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region(this, dst, x, y, z, src, source_box);
}

// ---------------------------------------------------------------------------
// The calls made of the words.

#[inline]
fn w_at(w: &[u64], i: usize) -> u64 {
    w.get(i).copied().unwrap_or(0)
}

/// Arguments at the point of dispatch, borrowed only during the call.
#[cfg(test)]
#[allow(non_camel_case_types)]
#[derive(Debug, PartialEq)]
enum StateCall<'a> {
    set_topology(u32),
    set_stencil_ref(u32),
    set_depth_bounds(f32, f32),
    set_quad_mask(u64),
    set_constants(bool, u32, &'a [u32], u32),
    set_view(bool, u32, u64, u64),
    set_pipeline(This),
    draw(u32, u32, u32, u32),
    draw_indexed(u32, u32, u32, i32, u32),
    dispatch(u32, u32, u32, bool),
    dispatch_mesh(u32),
    set_table_noted(bool, u32, u64, Option<u64>),
    set_viewports(&'a [D3D12_VIEWPORT]),
    set_scissors(&'a [RECT]),
    set_blend_factor(Option<&'a [f32; 4]>),
    set_heaps(&'a [This]),
    set_index_buffer(Option<&'a IndexView>),
    clear_vertex_buffers(u32, u32),
    set_vertex_buffers(u32, &'a [VertexView]),
    set_targets(&'a [u64], u64),
}

/// Scans forward from `from_cmd` across a barrier-free, compute-dispatch-free,
/// UAV-store-free graphics/mesh render-pass segment of `stream`, collecting up
/// to 512 eligible `EXECUTE_INDIRECT` calls so their GPU argument/count clamps
/// run in one batch with a single `Wait::ClampAfter` barrier. Returns the last
/// stream command index visited by the segment.
fn scan_indirect_segment(
    stream: &[u64],
    from_cmd: usize,
    mut pipeline: This,
    mut topology: u32,
    batch: &mut Vec<crate::draw::IndirectPreclamp>,
) -> usize {
    batch.clear();
    let mut pos = from_cmd;
    let mut last_visited = from_cmd;
    while pos < stream.len() && batch.len() < 512 {
        let cmd_at = pos;
        let (op, len) = (stream[pos] & 0xffff, (stream[pos] >> 16) as usize);
        let w = &stream[pos + 1..(pos + 1 + len).min(stream.len())];
        pos += 1 + len;
        match op {
            n if n == Plain::TOPOLOGY as u64 => {
                topology = w_at(w, 0) as u32;
                last_visited = cmd_at;
            }
            n if n == Plain::SET_PIPELINE as u64 => {
                pipeline = This::unword(w_at(w, 0));
                last_visited = cmd_at;
            }
            VIEWPORTS
            | SCISSORS
            | BLEND_FACTOR
            | HEAPS
            | COMPUTE_CONSTANTS
            | GRAPHICS_CONSTANTS
            | INDEX_BUFFER
            | VERTEX_BUFFERS
            | ROOT_VIEW
            | TABLE
            | TARGETS
            | CLEAR_RTV
            | CLEAR_DSV => {
                last_visited = cmd_at;
            }
            n if n == Plain::STENCIL_REF as u64
                || n == Plain::DEPTH_BOUNDS as u64
                || n == Plain::QUAD_MASK as u64
                || n == Plain::COMPUTE_CONSTANT as u64
                || n == Plain::GRAPHICS_CONSTANT as u64
                || n == Plain::COMPUTE_VIEW as u64
                || n == Plain::GRAPHICS_VIEW as u64
                || n == Plain::BEGIN_QUERY as u64
                || n == Plain::END_QUERY as u64 =>
            {
                last_visited = cmd_at;
            }
            n if n == Plain::DRAW as u64
                || n == Plain::DRAW_INDEXED as u64
                || n == Plain::DISPATCH_MESH as u64
                || n == Plain::DISPATCH_MESH_X as u64 =>
            {
                if op == Plain::DISPATCH_MESH_X as u64 && w_at(w, 2) != 0 {
                    break;
                }
                last_visited = cmd_at;
            }
            n if n == Plain::EXECUTE_INDIRECT as u64 => {
                let max = w_at(w, 1) as u32;
                if max == 0 {
                    last_visited = cmd_at;
                    continue;
                }
                let Some((spec, address, counter)) = super::resolve_indirect_call(
                    This::unword(w_at(w, 0)),
                    max,
                    This::unword(w_at(w, 2)),
                    w_at(w, 3),
                    This::unword(w_at(w, 4)),
                    w_at(w, 5),
                ) else {
                    last_visited = cmd_at;
                    continue;
                };
                let Some((expand_rects, must_break_before, needs_clamp)) =
                    crate::draw::pipeline_indirect_info(pipeline, spec, counter.is_some(), topology)
                else {
                    last_visited = cmd_at;
                    continue;
                };
                if must_break_before {
                    break;
                }
                if needs_clamp {
                    batch.push(crate::draw::IndirectPreclamp {
                        cmd_at,
                        spec,
                        address,
                        counter,
                        expand_rects,
                    });
                }
                last_visited = cmd_at;
            }
            _ => break,
        }
    }
    last_visited
}

/// Makes the calls of a stream on `list`: how many, and whether the last
/// one closed it. A recording let go of passes its calls over (all but
/// its reset and close, and the upload blocks it took).
fn translate(
    list: This,
    stream: &[u64],
    abandoned: &AtomicBool,
    #[cfg(test)] mut observe: Option<&mut dyn FnMut(StateCall<'_>)>,
) -> (u64, bool) {
    let (mut i, mut calls, mut closed) = (0, 0, false);
    let mut counts = super::ChunkCounts::default();
    let mut skip = abandoned.load(Acquire);
    let clamp_indirect = crate::indirect::clamp_indirect_enabled();
    let mut preclamped_until: Option<usize> = None;
    let mut preclamp_scratch: Vec<crate::draw::IndirectPreclamp> = Vec::new();
    // Helper re-borrows `back` freshly per opcode with ZERO mutex locking
    // (`List::recorded.get_mut()`), while ensuring cold `super::*` calls
    // (`RESET`, `CLOSE`, `WAIT_*`, `WRITE*`, barriers, clears, copies) never
    // alias an active `&mut Recorded` borrow.
    let back_mut = || -> &mut super::Recorded {
        // SAFETY: `list` is always a non-thin back `List` owned exclusively by this translator.
        unsafe { super::recording(list) }
    };
    macro_rules! issue {
        ($method:ident(host, $($arg:expr),+)) => {
            issue!(@call h, [h,], $method($($arg),+))
        };
        ($method:ident($($arg:expr),+)) => {
            issue!(@call _, [], $method($($arg),+))
        };
        (@call $host:tt, [$($prefix:tt)*], $method:ident($($arg:expr),+)) => {{
            #[cfg(test)]
            if let Some(record) = &mut observe {
                record(StateCall::$method($($arg),+));
            }
            super::with_back_state(back_mut(), |$host, s| s.$method($($prefix)* $($arg),+));
        }};
    }
    if clamp_indirect {
        back_mut().state.clear_preclamped_indirect();
    }
    while i < stream.len() {
        let cmd_at = i;
        let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
        let w = &stream[i + 1..(i + 1 + len).min(stream.len())];
        i += 1 + len;
        calls += 1;
        if calls % 64 == 0 {
            skip = abandoned.load(Acquire);
        }
        if op == UPLOAD {
            // SAFETY: made by `allocate_upload`, named once.
            let Upload(block, place, size) = *unsafe { Box::from_raw(w[0] as *mut Upload) };
            let back = back_mut();
            back.uploads.push(block);
            if back.host.is_some() && !skip {
                back.state.upload_block(place, size);
            }
            continue;
        }
        if skip && op != CLOSE && op != RESET {
            continue;
        }
        // Hot draw-state opcodes: dispatch directly onto lock-free
        // `(&HostList, &mut State)` without `for_external` / `is_front` or
        // any mutex lock/unlock.
        match op {
            n if n == Plain::TOPOLOGY as u64 => {
                let v = w_at(w, 0) as u32;
                issue!(set_topology(host, v));
                continue;
            }
            n if n == Plain::STENCIL_REF as u64 => {
                let v = w_at(w, 0) as u32;
                issue!(set_stencil_ref(host, v));
                continue;
            }
            n if n == Plain::DEPTH_BOUNDS as u64 => {
                let (min, max) = (f32::unword(w_at(w, 0)), f32::unword(w_at(w, 1)));
                issue!(set_depth_bounds(host, min, max));
                continue;
            }
            n if n == Plain::QUAD_MASK as u64 => {
                let mask = w_at(w, 0);
                issue!(set_quad_mask(mask));
                continue;
            }
            n if n == Plain::COMPUTE_CONSTANT as u64 => {
                let (slot, value, offset) = (w_at(w, 0) as u32, w_at(w, 1) as u32, w_at(w, 2) as u32);
                issue!(set_constants(true, slot, &[value], offset));
                continue;
            }
            n if n == Plain::GRAPHICS_CONSTANT as u64 => {
                let (slot, value, offset) = (w_at(w, 0) as u32, w_at(w, 1) as u32, w_at(w, 2) as u32);
                issue!(set_constants(false, slot, &[value], offset));
                continue;
            }
            n if n == Plain::COMPUTE_VIEW as u64 => {
                let _zone = vx_tracy::zone_fine!("list: root view");
                let (slot, address) = (w_at(w, 0) as u32, w_at(w, 1));
                #[cfg(feature = "diagnostics")]
                crate::writers::view(true, slot, address, false);
                issue!(set_view(true, slot, address, 0));
                continue;
            }
            n if n == Plain::GRAPHICS_VIEW as u64 => {
                let _zone = vx_tracy::zone_fine!("list: root view");
                let (slot, address) = (w_at(w, 0) as u32, w_at(w, 1));
                #[cfg(feature = "diagnostics")]
                crate::writers::view(false, slot, address, false);
                issue!(set_view(false, slot, address, 0));
                continue;
            }
            n if n == Plain::SET_PIPELINE as u64 => {
                let _zone = vx_tracy::zone_fine!("list: set pipeline");
                let pipeline = This::unword(w_at(w, 0));
                crate::pipeline::bound(pipeline);
                issue!(set_pipeline(pipeline));
                continue;
            }
            n if n == Plain::DRAW as u64 => {
                let _zone = vx_tracy::zone_fine!("list: draw");
                counts.draws += 1;
                let (v, inst, first, first_inst) =
                    (w_at(w, 0) as u32, w_at(w, 1) as u32, w_at(w, 2) as u32, w_at(w, 3) as u32);
                issue!(draw(host, v, inst, first, first_inst));
                continue;
            }
            n if n == Plain::DRAW_INDEXED as u64 => {
                let _zone = vx_tracy::zone_fine!("list: draw");
                counts.draws += 1;
                let (idx, inst, first, base, first_inst) = (
                    w_at(w, 0) as u32,
                    w_at(w, 1) as u32,
                    w_at(w, 2) as u32,
                    i32::unword(w_at(w, 3)),
                    w_at(w, 4) as u32,
                );
                issue!(draw_indexed(host, idx, inst, first, base, first_inst));
                continue;
            }
            n if n == Plain::DISPATCH as u64 => {
                let _zone = vx_tracy::zone_fine!("list: dispatch");
                counts.dispatches += 1;
                let (x, y, z) = (w_at(w, 0) as u32, w_at(w, 1) as u32, w_at(w, 2) as u32);
                issue!(dispatch(host, x, y, z, false));
                continue;
            }
            n if n == Plain::DISPATCH_X as u64 => {
                let _zone = vx_tracy::zone_fine!("list: dispatch");
                let (x, y, z, flags) = (w_at(w, 0) as u32, w_at(w, 1) as u32, w_at(w, 2) as u32, w_at(w, 3) as u32);
                #[cfg(feature = "diagnostics")]
                super::count_dispatch_x(flags);
                counts.dispatches += 1;
                let threads = flags & super::USE_THREAD_DIMENSIONS != 0;
                issue!(dispatch(host, x, y, z, threads));
                continue;
            }
            n if n == Plain::DISPATCH_MESH as u64 => {
                let _zone = vx_tracy::zone_fine!("list: mesh dispatch");
                counts.draws += 1;
                let (x, y, z) = (w_at(w, 0) as u32, w_at(w, 1) as u32, w_at(w, 2) as u32);
                if y * z != 1 {
                    static ONCE: std::sync::Once = std::sync::Once::new();
                    ONCE.call_once(|| {
                        tracing::warn!(x, y, z, "mesh dispatches: one with y or z groups; only x is run (said once)")
                    });
                }
                issue!(dispatch_mesh(host, x));
                continue;
            }
            n if n == Plain::DISPATCH_MESH_X as u64 => {
                let _zone = vx_tracy::zone_fine!("list: mesh dispatch");
                counts.draws += 1;
                let (x, indirect) = (w_at(w, 0) as u32, w_at(w, 2));
                if indirect != 0 {
                    static ONCE: std::sync::Once = std::sync::Once::new();
                    ONCE.call_once(|| tracing::warn!("mesh dispatches: an indirect one dropped (said once)"));
                    continue;
                }
                issue!(dispatch_mesh(host, x));
                continue;
            }
            n if n == Plain::EXECUTE_INDIRECT as u64 => {
                let _zone = vx_tracy::zone_fine!("list: ExecuteIndirect");
                let max = w_at(w, 1) as u32;
                if max == 0 {
                    continue;
                }
                counts.draws += 1;
                if clamp_indirect && preclamped_until.is_none_or(|until| cmd_at > until) {
                    super::with_back_state(back_mut(), |h, s| {
                        let (cur_pipe, cur_topo) = s.current_pipeline_and_topology();
                        let until = scan_indirect_segment(
                            stream,
                            cmd_at,
                            cur_pipe,
                            cur_topo,
                            &mut preclamp_scratch,
                        );
                        preclamped_until = Some(until);
                        if preclamp_scratch.len() >= 2 {
                            s.preclamp_indirect_batch(h, &preclamp_scratch);
                        }
                    });
                }
                super::execute_indirect_with(
                    This::unword(w_at(w, 0)),
                    max,
                    This::unword(w_at(w, 2)),
                    w_at(w, 3),
                    This::unword(w_at(w, 4)),
                    w_at(w, 5),
                    |spec, address, counter| {
                        const DISPATCH: u32 = 2;
                        let mut ran = false;
                        super::with_back_state(back_mut(), |h, s| {
                            ran = s.execute_indirect_at(h, spec, address, counter, Some(cmd_at));
                            if spec.0 != DISPATCH {
                                s.queried(h, ran);
                            }
                        });
                        ran
                    },
                );
                continue;
            }
            TABLE => {
                let _zone = vx_tracy::zone_fine!("list: table");
                let (compute, noted, slot) = (w[0] & 1 != 0, w[0] & 2 != 0, (w[0] >> 32) as u32);
                let (handle, layout) = (w[1], noted.then_some(w[2]));
                issue!(set_table_noted(compute, slot, handle, layout));
                continue;
            }
            ROOT_VIEW => {
                let _zone = vx_tracy::zone_fine!("list: root view");
                let (compute, slot) = (w[0] & 1 != 0, (w[0] >> 32) as u32);
                let (address, size) = (w[1], w[2]);
                issue!(set_view(compute, slot, address, size));
                continue;
            }
            COMPUTE_CONSTANTS => {
                let _zone = vx_tracy::zone_fine!("list: constants");
                let (slot, offset, count) = (w[0] as u32, (w[0] >> 32) as u32, w[1] as u32);
                let values = state::items(at::<u32>(w, 2, count as usize), count);
                issue!(set_constants(true, slot, values, offset));
                continue;
            }
            GRAPHICS_CONSTANTS => {
                let _zone = vx_tracy::zone_fine!("list: constants");
                let (slot, offset, count) = (w[0] as u32, (w[0] >> 32) as u32, w[1] as u32);
                let values = state::items(at::<u32>(w, 2, count as usize), count);
                issue!(set_constants(false, slot, values, offset));
                continue;
            }
            VIEWPORTS => {
                let n = w.first().map_or(0, |&n| n as usize);
                let slice = state::items(at::<D3D12_VIEWPORT>(w, 1, n), n as u32);
                issue!(set_viewports(host, slice));
                continue;
            }
            SCISSORS => {
                let n = w.first().map_or(0, |&n| n as usize);
                let slice = state::items(at::<RECT>(w, 1, n), n as u32);
                issue!(set_scissors(host, slice));
                continue;
            }
            BLEND_FACTOR => {
                let n = w.first().map_or(0, |&n| n as usize);
                // SAFETY: `at` points to four floats in `w` or null.
                let factor = unsafe { at::<[f32; 4]>(w, 1, n).as_ref() };
                issue!(set_blend_factor(host, factor));
                continue;
            }
            HEAPS => {
                let n = w.first().map_or(0, |&n| n as usize);
                let slice = state::items(at::<This>(w, 1, n), n as u32);
                issue!(set_heaps(slice));
                continue;
            }
            INDEX_BUFFER => {
                let _zone = vx_tracy::zone_fine!("list: index buffer");
                let n = w.first().map_or(0, |&n| n as usize);
                // SAFETY: `at` points to an `IndexView` in `w` or null.
                let view = unsafe { at::<IndexView>(w, 1, n).as_ref() };
                issue!(set_index_buffer(view));
                continue;
            }
            VERTEX_BUFFERS => {
                let _zone = vx_tracy::zone_fine!("list: vertex buffers");
                let (start, count) = (w[0] as u32, (w[0] >> 32) as u32);
                let views: *const VertexView = if w[1] != 0 { at_or(w, 2) } else { std::ptr::null() };
                if views.is_null() {
                    issue!(clear_vertex_buffers(start, count));
                } else {
                    let views = state::items(views, count);
                    issue!(set_vertex_buffers(start, views));
                }
                continue;
            }
            TARGETS => {
                let _zone = vx_tracy::zone_fine!("list: targets");
                let n = w.first().map_or(0, |&n| (n as usize).min(8));
                let mut handles = [0u64; 8];
                let place = |k: usize| w[3 + k * RECORD..].as_ptr() as u64;
                for (k, h) in handles.iter_mut().enumerate().take(n) {
                    if w[1] >> k & 1 != 0 {
                        *h = place(k);
                    }
                }
                let depth = if w[2] != 0 { place(n) } else { 0 };
                issue!(set_targets(host, &handles[..n], depth));
                continue;
            }
            _ => {}
        }
        if run_plain(op, list, w) {
            continue;
        }
        let n = w.first().map_or(0, |&n| n as usize);
        match op {
            RESET => {
                preclamped_until = None;
                // (Only whether there is an allocator is looked at.)
                let allocator: This = std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast();
                super::reset(list, allocator, w[0] as This);
            }
            CLOSE => {
                super::close(list);
                closed = true;
            }
            BARRIER => {
                super::barrier(list, n as u32, at_or(w, 1));
            }
            BARRIER_GROUPS => {
                let carried = w.get(1) == Some(&1);
                if !carried {
                    super::barrier_groups(list, n as u32, std::ptr::null());
                    continue;
                }
                const STACK_GROUPS: usize = 16;
                let mut stack = [Group { kind: 0, count: 0, records: std::ptr::null() }; STACK_GROUPS];
                let mut heap: Vec<Group>;
                let groups: &mut [Group] = if n <= STACK_GROUPS {
                    &mut stack[..n]
                } else {
                    heap = vec![Group { kind: 0, count: 0, records: std::ptr::null() }; n];
                    &mut heap
                };
                let mut from = 2 + n;
                for (k, slot) in groups.iter_mut().enumerate() {
                    let head = w[2 + k];
                    let (kind, count) = (head as u32, (head >> 32) as u32);
                    let bytes = group_record_size(kind).unwrap_or(0) * count as usize;
                    *slot = Group { kind, count, records: at(w, from, bytes) };
                    from += bytes.div_ceil(8);
                }
                super::barrier_groups(list, n as u32, groups.as_ptr().cast());
            }
            CLEAR_RTV => {
                super::clear_rtv(
                    list,
                    w[1..].as_ptr() as u64,
                    at_or(w, 1 + RECORD),
                    n as u32,
                    at(w, 1 + RECORD + 2, n),
                );
            }
            CLEAR_DSV => {
                super::clear_dsv(
                    list,
                    w[3..].as_ptr() as u64,
                    w[1] as u32,
                    Word::unword(w[2]),
                    (w[1] >> 32) as u8,
                    n as u32,
                    at(w, 3 + RECORD, n),
                );
            }
            COPY_TEXTURE => {
                let step = size_of::<CopyLocation>().div_ceil(8);
                let boxed = (w[1] >> 32) as usize;
                super::copy_texture_region(
                    list,
                    at_or(w, 2),
                    w[0] as u32,
                    (w[0] >> 32) as u32,
                    w[1] as u32,
                    at_or(w, 2 + step),
                    at(w, 2 + 2 * step, boxed),
                );
            }
            _ => {}
        }
    }
    if clamp_indirect {
        back_mut().state.clear_preclamped_indirect();
    }
    (calls, closed)
}

/// The table of a list whose calls are written down: that of the others
/// with the methods that record replaced (slots as in [`super::METHODS`]).
pub(super) const fn table(newer: bool) -> [*const (); 160] {
    let mut f = super::list_table(newer);
    let mut i = 0;
    while i < MINE.len() {
        let (slot, method) = MINE[i];
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    if newer {
        f[142] = quad_mask as *const ();
        f[146] = barrier_groups as *const ();
        f[148] = allocate_upload as *const ();
    }
    f
}

const MINE: [(usize, *const ()); 56] = [
    (9, list_close as *const ()),
    (10, list_reset as *const ()),
    (12, draw as *const ()),
    (13, draw_indexed as *const ()),
    (14, dispatch as *const ()),
    (15, copy_buffer_region as *const ()),
    (16, copy_texture_region as *const ()),
    (17, copy_resource as *const ()),
    (19, resolve as *const ()),
    (20, topology as *const ()),
    (21, viewports as *const ()),
    (22, scissors as *const ()),
    (23, blend_factor as *const ()),
    (24, stencil_ref as *const ()),
    (25, set_pipeline as *const ()),
    (26, barrier as *const ()),
    (28, begin_query as *const ()),
    (29, end_query as *const ()),
    (30, resolve_queries as *const ()),
    (32, heaps as *const ()),
    (35, compute_table as *const ()),
    (36, graphics_table as *const ()),
    (37, compute_constant as *const ()),
    (38, graphics_constant as *const ()),
    (39, compute_constants as *const ()),
    (40, graphics_constants as *const ()),
    (41, compute_view as *const ()),
    (42, graphics_view as *const ()),
    (43, compute_srv as *const ()),
    (44, graphics_srv as *const ()),
    (45, compute_uav as *const ()),
    (46, graphics_uav as *const ()),
    (47, index_buffer as *const ()),
    (48, vertex_buffers as *const ()),
    (50, targets as *const ()),
    (51, clear_dsv as *const ()),
    (52, clear_rtv as *const ()),
    (59, execute_indirect as *const ()),
    (60, copy_memory as *const ()),
    (68, depth_bounds as *const ()),
    (69, write32 as *const ()),
    (70, write64 as *const ()),
    (71, wait_value as *const ()),
    (72, wait_value64 as *const ()),
    (78, dispatch_x as *const ()),
    (83, copy_texture_region_x as *const ()),
    (84, copy_resource_x as *const ()),
    (98, dispatch_mesh_x as *const ()),
    (127, dispatch_mesh as *const ()),
    (129, sync_cache as *const ()),
    (130, sync_wait as *const ()),
    (137, list_reset_x as *const ()),
    // (Kept as they are, written here so the table says so: they do not
    // touch the list.)
    (33, super::ignored_state as *const ()),
    (34, super::ignored_state as *const ()),
    (73, super::ignored_state as *const ()),
    (124, super::ignored_state as *const ()),
];

#[cfg(test)]
mod pool_tests {
    use super::*;

    #[test]
    fn the_boost_goes_past_above_normal_only_when_asked() {
        for asked in [None, Some(""), Some("1"), Some("above"), Some("time critical")] {
            assert_eq!(boost_level_for(asked), ABOVE_NORMAL, "{asked:?}");
        }
        for asked in ["2", "highest", " Highest "] {
            assert_eq!(boost_level_for(Some(asked)), HIGHEST, "{asked:?}");
        }
    }

    #[test]
    fn the_pool_keeps_at_most_its_bytes() {
        let mut pool = Pool::new();
        // 1,024 streams grown to the most a stream may be kept at: 48 MiB
        // without the ceiling.
        for _ in 0..1024 {
            pool.keep(Vec::with_capacity(16 * CHUNK));
        }
        assert!(pool.bytes <= POOL_BYTES, "{} bytes kept", pool.bytes);
        assert_eq!(pool.bytes, pool.streams.iter().map(|s| s.capacity() * 8).sum::<usize>());
        // Bigger than a stream is kept at: freed.
        let before = pool.streams.len();
        let mut pool2 = Pool::new();
        pool2.keep(Vec::with_capacity(16 * CHUNK + 1));
        assert!(pool2.streams.is_empty() && pool2.bytes == 0);
        // Taking gives the bytes back, and room for another.
        let s = pool.take().expect("a stream kept");
        assert!(s.is_empty());
        assert_eq!(pool.streams.len(), before - 1);
        assert_eq!(pool.bytes, pool.streams.iter().map(|s| s.capacity() * 8).sum::<usize>());
        pool.keep(s);
        assert_eq!(pool.streams.len(), before);
        assert!(pool.bytes <= POOL_BYTES);
    }

    #[test]
    fn streams_of_the_usual_size_are_kept_as_before() {
        let mut pool = Pool::new();
        for _ in 0..2000 {
            pool.keep(Vec::with_capacity(chunk() + 256));
        }
        // The count, not the bytes, is what stops them (5 MiB < 8 MiB).
        assert_eq!(pool.streams.len(), 1024);
        assert!(pool.bytes <= POOL_BYTES);
        while pool.take().is_some() {}
        assert_eq!(pool.bytes, 0);
    }
}

#[cfg(test)]
mod table_tests {
    use super::*;

    /// Methods of the list table that a list written down may keep as they
    /// are: they do not touch the list's host side, or only for PIX (a
    /// front list has no host list, so its markers are logged only).
    fn kept_as_is() -> [*const (); 11] {
        [
            super::super::list_query as *const (),
            super::super::list_release as *const (),
            object::parent_device as *const (),
            super::super::list_type as *const (),
            super::super::ignored_state as *const (),
            super::super::driver_hint as *const (),
            super::super::set_marker as *const (),
            super::super::begin_event as *const (),
            super::super::end_event as *const (),
            super::super::insert_gpu_marker as *const (),
            super::super::insert_timing_marker as *const (),
        ]
    }

    /// Every method the list table implements is written down by a list
    /// whose calls are written down, or is one of [`kept_as_is`]: a method
    /// added to the table later and not written down would reach the front
    /// list, which has no host list, and its call would be lost.
    #[test]
    fn every_implemented_list_method_is_written_down_or_kept_on_purpose() {
        let missing = object::d3d12_object(object::missing_table::<LIST, 160>());
        let kept = kept_as_is();
        for newer in [false, true] {
            let plain = super::super::list_table(newer);
            let thin = table(newer);
            for slot in 0..160 {
                if plain[slot] == missing[slot] {
                    assert_eq!(
                        thin[slot], missing[slot],
                        "slot {slot} (newer {newer}) is new in the thin table only"
                    );
                    continue;
                }
                if kept.contains(&plain[slot]) {
                    continue;
                }
                assert_ne!(
                    thin[slot], plain[slot],
                    "slot {slot} (newer {newer}): implemented by the list table but not written down (thin::MINE)"
                );
            }
        }
    }
}

#[cfg(test)]
mod table_lock_tests {
    use super::*;

    /// No lock of table `i` is held for writing.
    fn free(i: usize) -> bool {
        LOCKS[i][..lanes()].iter().all(|s| s.0.try_read().is_ok())
    }

    #[test]
    fn a_rewrite_covers_the_inline_lane_and_every_worker_until_drop() {
        const TABLE: usize = 23;
        let rewrite = Rewriting::begin();
        table_writing(TABLE as u32);
        table_writing(TABLE as u32);
        assert_eq!(HELD.with_borrow(Vec::len), lanes());
        for shard in &LOCKS[TABLE][..lanes()] {
            assert!(matches!(shard.0.try_read(), Err(std::sync::TryLockError::WouldBlock)));
        }
        drop(rewrite);
        assert!(free(TABLE));
        assert!(HELD.with_borrow(Vec::is_empty));
    }

    #[test]
    fn a_rewrite_keeps_draws_from_the_tables_it_writes_and_no_others() {
        // Outside a rewrite nothing is taken.
        table_writing(6);
        assert!(free(6));
        let rewrite = Rewriting::begin();
        assert!(free(6) && free(9));
        table_writing(6);
        table_writing(6);
        assert!(!free(6) && free(9));
        // A second table of the same rewrite (a block's setter binding another).
        table_writing(9);
        assert!(!free(6) && !free(9));
        drop(rewrite);
        assert!(free(6) && free(9) && !rewriting());
    }

    /// A gate of the test's own, so no other test's rewrite meets it.
    fn own_gate() -> &'static Gate {
        Box::leak(Box::new(Gate::new()))
    }

    /// Waits up to 5 s for `f`.
    fn until(f: impl Fn() -> bool) -> bool {
        let began = std::time::Instant::now();
        while began.elapsed() < std::time::Duration::from_secs(5) {
            if f() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        f()
    }

    #[test]
    fn gate_refuses_open_while_a_rewrite_is_registered() {
        let gate = own_gate();
        assert_eq!(gate.rewrite_enter(), None, "nothing open: no wait");
        assert!(gate.try_open().is_none());
        gate.rewrite_leave();
        let open = gate.try_open().expect("no rewrite: open");
        assert_eq!(gate.counts(), (1, 0));
        drop(open);
        assert_eq!(gate.counts(), (0, 0));
    }

    #[test]
    fn rewrite_waits_for_open_batches_and_new_opens_fail_meanwhile() {
        let gate = own_gate();
        let open = gate.try_open().expect("open");
        let (tx, rx) = std::sync::mpsc::channel();
        let rewrite = std::thread::spawn(move || {
            let waited = gate.rewrite_enter();
            tx.send(waited.is_some()).unwrap();
            gate.rewrite_leave();
        });
        assert!(until(|| gate.counts() == (1, 1)), "the rewrite registers");
        assert!(rx.recv_timeout(std::time::Duration::from_millis(100)).is_err(), "it waits for the open one");
        assert!(gate.try_open().is_none(), "no new one opens while it waits");
        drop(open);
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)), Ok(true), "the close lets it in");
        rewrite.join().unwrap();
        assert_eq!(gate.counts(), (0, 0));
        assert!(gate.try_open().is_some());
    }

    #[test]
    fn no_table_write_lock_while_a_batch_is_open() {
        const TABLE: usize = 41;
        let gate = own_gate();
        let open = gate.try_open().expect("open");
        let (locked_tx, locked) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel::<()>();
        let rewrite = std::thread::spawn(move || {
            let rewriting = Rewriting::begin_at(Some(gate));
            table_writing(TABLE as u32);
            locked_tx.send(()).unwrap();
            let _ = release_rx.recv();
            drop(rewriting);
        });
        assert!(until(|| gate.counts() == (1, 1)), "the rewrite registers");
        assert!(locked.recv_timeout(std::time::Duration::from_millis(100)).is_err());
        assert!(free(TABLE), "no write lock while a submission is open");
        drop(open);
        assert!(locked.recv_timeout(std::time::Duration::from_secs(5)).is_ok());
        assert!(!free(TABLE), "taken once it closed");
        release.send(()).unwrap();
        rewrite.join().unwrap();
        assert!(free(TABLE));
        assert_eq!(gate.counts(), (0, 0));
    }

    /// The hang the gate rules out, in a model: A (a submission whose prefix
    /// went) holds the queue's guest order and translates a draw reading
    /// table 42; B (a title thread in a rewrite) writes table 42, then calls
    /// the same queue. Without the gate B would hold the table while waiting
    /// for the guest order, and A the guest order while waiting for the table.
    #[test]
    fn prefix_send_then_rewrite_then_signal_completes() {
        const TABLE: usize = 42;
        let gate = own_gate();
        let order: &'static std::sync::Mutex<()> = Box::leak(Box::new(std::sync::Mutex::new(())));
        let (done_tx, done) = std::sync::mpsc::channel();
        let (ready_tx, ready) = std::sync::mpsc::channel();
        let b_done = done_tx.clone();
        // (Neither is joined: a hang must fail the test, not stop it.)
        std::thread::spawn(move || {
            // A first: its prefix went.
            let open = gate.try_open().expect("open");
            let held = order.try_lock().expect("the guest order is free");
            ready_tx.send(()).unwrap();
            // The rest is translated once B is in the rewrite (registered).
            assert!(until(|| gate.counts().1 == 1));
            let read = LOCKS[TABLE][0].0.read().unwrap_or_else(|e| e.into_inner());
            drop(read);
            // The rest is translated: the gate goes, the guest order stays
            // until the rest is queued. B takes its table meanwhile: it no
            // longer waits for the queueing.
            drop(open);
            assert!(until(|| !free(TABLE)), "the rewrite goes once the rest is translated");
            done_tx.send("submission").unwrap();
            // The rest is queued.
            drop(held);
        });
        ready.recv_timeout(std::time::Duration::from_secs(5)).expect("A is open");
        std::thread::spawn(move || {
            let rewriting = Rewriting::begin_at(Some(gate));
            table_writing(TABLE as u32);
            // Signals the queue: the guest order.
            let signal = order.lock().unwrap_or_else(|e| e.into_inner());
            drop(signal);
            drop(rewriting);
            b_done.send("rewrite").unwrap();
        });
        let mut finished = Vec::new();
        for _ in 0..2 {
            finished.push(done.recv_timeout(std::time::Duration::from_secs(5)).expect("both finish"));
        }
        assert_eq!(finished, ["submission", "rewrite"]);
        assert!(free(TABLE));
    }

    /// Fat-LTO release micro-benchmark measuring sharded persistent-table read
    /// lock contention across 8 translator threads vs a single global RwLock,
    /// plus thin word-stream encoding + TLS buffer pool throughput.
    #[test]
    #[ignore = "Fat-LTO release micro-benchmark"]
    fn bench_thin_stream_and_sharded_locks() {
        use std::hint::black_box;
        use std::time::Instant;

        // 1. Word-stream encoding + TLS pool recycle (200 typical draw/state ops per chunk).
        let chunks = 5_000u64;
        let t0 = Instant::now();
        let mut words_written = 0usize;
        for _ in 0..chunks {
            let mut buf = take_word_buf();
            for k in 0..64u32 {
                buf.push(Plain::GRAPHICS_CONSTANT as u64 | (3u64 << 16));
                buf.extend_from_slice(&[u64::from(k & 7), u64::from(k), 0]);
                buf.push(Plain::DRAW_INDEXED as u64 | (5u64 << 16));
                buf.extend_from_slice(&[3600, 1, 0, 0, 0]);
            }
            words_written += buf.len();
            give_back(vec![buf]);
        }
        let enc_us = t0.elapsed().as_secs_f64() * 1e6 / chunks as f64;
        let ns_per_op = t0.elapsed().as_secs_f64() * 1e9 / (chunks * 128) as f64;
        eprintln!(
            "BENCH thin encode+recycle 128ops/chunk: {enc_us:.3} us/chunk ({ns_per_op:.2} ns/op, words={words_written})"
        );

        // 2. 8-thread read-lock throughput on per-thread cache-line-aligned `LOCKS` vs single shared RwLock.
        let iters = 200_000u64;
        let t1 = Instant::now();
        std::thread::scope(|s| {
            for lane in 0..8usize {
                s.spawn(move || {
                    for i in 0..iters {
                        let _g = LOCKS[(i as usize) & 63][lane].0.read().unwrap();
                        black_box(&*_g);
                    }
                });
            }
        });
        let sharded_ns = t1.elapsed().as_secs_f64() * 1e9 / (iters * 8) as f64;

        let shared = std::sync::RwLock::new(());
        let t2 = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..8usize {
                s.spawn(|| {
                    for _ in 0..iters {
                        let _g = shared.read().unwrap();
                        black_box(&*_g);
                    }
                });
            }
        });
        let unsharded_ns = t2.elapsed().as_secs_f64() * 1e9 / (iters * 8) as f64;
        eprintln!(
            "BENCH thin table_locks 8t: sharded={sharded_ns:.2} ns/op vs unsharded={unsharded_ns:.2} ns/op ({:.1}x faster)",
            unsharded_ns / sharded_ns.max(0.01)
        );
    }
}

#[cfg(test)]
mod upload_tests {
    use super::super::*;

    fn closed_list() -> Box<List> {
        let mut list = boxed(0, std::ptr::null(), Made::Front);
        list.object = Object::new(&NEWER_LIST_FUNCTIONS);
        list.thin.get_mut().closed = true;
        list
    }

    /// A list closed (or never recorded) still gets a block, aligned and
    /// kept until its next reset, as without the deferral: the title reads
    /// through the pointer it is given.
    #[test]
    fn a_closed_list_still_gets_an_upload_block() {
        let mut list = closed_list();
        let this: This = (&*list as *const List).cast();
        let place = super::allocate_upload(this, 100, 256);
        assert!(!place.is_null());
        assert_eq!(place as usize % 256, 0);
        // SAFETY: 100 bytes were handed out.
        unsafe { std::ptr::write_bytes(place, 0xab, 100) };
        assert_eq!(list.thin.get_mut().unrecorded.len(), 1);
        assert!(list.thin.get_mut().words.is_empty(), "nothing is written down on a closed list");
    }

    #[test]
    fn deferred_recording_pins_com_objects_until_drop() {
        use std::sync::atomic::{AtomicBool, Ordering};
        #[repr(C)]
        struct Dummy {
            object: Object,
            dropped: *const AtomicBool,
        }
        impl Drop for Dummy {
            fn drop(&mut self) {
                unsafe { (*self.dropped).store(true, Ordering::SeqCst) };
            }
        }
        extern "system" fn dummy_release(this: This) -> u32 {
            object::release_boxed::<Dummy>(this)
        }
        static DUMMY_TABLE: Table<8> = {
            let mut f = object::missing_table::<{ object::PIPELINE }, 8>();
            f[2] = dummy_release as *const ();
            Table(f)
        };

        let dropped = AtomicBool::new(false);
        let dummy = Box::into_raw(Box::new(Dummy {
            object: Object::new(&DUMMY_TABLE),
            dropped: &dropped,
        }))
        .cast_const()
        .cast::<Object>();
        object::add_ref(dummy); // title's initial ref = 1

        let mut list = closed_list();
        let this: This = (&*list as *const List).cast();
        // Closed list must not retain.
        list.thin.get_mut().retain(dummy);
        assert!(list.thin.get_mut().refs.is_empty());

        // Begin a recording and bind `dummy` as pipeline.
        list.thin.get_mut().begin(0, dummy);
        // Repeated consecutive bind is deduplicated (still 1 retained ref).
        // The plain write-down, not slot 25's `set_pipeline`: that asks for
        // the pipeline ahead (`crate::pipeline::ask_ahead`), which reads the
        // pointer as a whole `Pipeline`, and `Dummy` is far smaller.
        super::set_pipeline_put(this, dummy);
        assert_eq!(list.thin.get_mut().refs.len(), 1);

        // Simulate title releasing its own reference while the deferred recording is still live.
        assert_eq!(dummy_release(dummy), 1);
        assert!(!dropped.load(Ordering::SeqCst), "recording must keep COM object alive");

        // Leaving/dropping the recording must release the pinned ref and free `Dummy`.
        list.thin.get_mut().leave();
        assert!(
            dropped.load(Ordering::SeqCst),
            "pinned COM object must be released when recording ends"
        );
    }

    #[test]
    fn put_with_packs_unaligned_blobs_with_zero_trailing_padding() {
        let mut list = closed_list();
        let f = list.thin.get_mut();
        f.begin(0, std::ptr::null());
        f.words.clear();
        // Pre-dirty spare capacity so any missed tail-zero would show up as 0xAA.
        f.words.resize(128, 0xaaaa_aaaa_aaaa_aaaa);
        f.words.clear();

        let lengths = [0usize, 1, 3, 7, 8, 9, 13, 16, 25];
        let mut blobs_owned: Vec<Vec<u8>> = Vec::new();
        for (idx, &len) in lengths.iter().enumerate() {
            blobs_owned.push((0..len).map(|i| ((idx * 31 + i + 1) & 0xff) as u8).collect());
        }
        let blob_refs: Vec<&[u8]> = blobs_owned.iter().map(Vec::as_slice).collect();
        let args = [0x1111_2222_3333_4444u64, 0x5555_6666_7777_8888u64];
        f.put_with(0x0042, &args, &blob_refs);

        let expected_payload: usize = args.len() + lengths.iter().map(|l| l.div_ceil(8)).sum::<usize>();
        assert_eq!(f.words.len(), 1 + expected_payload);
        assert_eq!(f.words[0], 0x0042 | (expected_payload as u64) << 16);
        assert_eq!(&f.words[1..3], &args);

        let mut cursor = 3usize;
        for blob in &blobs_owned {
            let wcount = blob.len().div_ceil(8);
            let word_slice = &f.words[cursor..cursor + wcount];
            // SAFETY: `word_slice` is valid initialized u64 words.
            let byte_slice = unsafe { std::slice::from_raw_parts(word_slice.as_ptr().cast::<u8>(), wcount * 8) };
            assert_eq!(&byte_slice[..blob.len()], blob.as_slice());
            assert!(
                byte_slice[blob.len()..].iter().all(|&b| b == 0),
                "trailing padding bytes for len={} must be zeroed",
                blob.len()
            );
            cursor += wcount;
        }
        f.leave();
    }

    #[test]
    fn retain_cache_deduplicates_interleaved_com_objects_and_preserves_capacity() {
        use std::sync::atomic::{AtomicU32, Ordering};
        #[repr(C)]
        struct CounterObj {
            object: Object,
            drops: *const AtomicU32,
        }
        impl Drop for CounterObj {
            fn drop(&mut self) {
                // SAFETY: `drops` lives on the test stack past drop.
                unsafe { (*self.drops).fetch_add(1, Ordering::SeqCst) };
            }
        }
        extern "system" fn counter_release(this: This) -> u32 {
            object::release_boxed::<CounterObj>(this)
        }
        static COUNTER_TABLE: Table<8> = {
            let mut f = object::missing_table::<{ object::PIPELINE }, 8>();
            f[2] = counter_release as *const ();
            Table(f)
        };

        let drops = AtomicU32::new(0);
        let objs: Vec<This> = (0..4)
            .map(|_| {
                let p = Box::into_raw(Box::new(CounterObj {
                    object: Object::new(&COUNTER_TABLE),
                    drops: &drops,
                }))
                .cast_const()
                .cast::<Object>();
                object::add_ref(p);
                p
            })
            .collect();

        let mut list = closed_list();
        let f = list.thin.get_mut();
        f.begin(0, std::ptr::null());
        for &obj in &objs {
            f.retain(obj);
        }
        let cached = f.retained_cache;
        for &obj in objs.iter().rev() {
            if cached.contains(&(obj as usize)) {
                f.retain(obj);
            }
        }
        assert_eq!(f.refs.len(), objs.len());
        let cap_before = f.refs.capacity();
        assert!(cap_before > 0);
        for &obj in &objs {
            counter_release(obj);
        }
        assert_eq!(drops.load(Ordering::SeqCst), 0, "all objects must remain pinned");
        f.leave();
        assert_eq!(drops.load(Ordering::SeqCst), 4, "leave must release every pinned object");
        assert!(f.refs.is_empty());
        assert_eq!(f.refs.capacity(), cap_before, "leave preserves refs capacity");
    }

    #[test]
    fn barrier_groups_encodes_stream_and_retains_resources() {
        use std::sync::atomic::{AtomicBool, Ordering};
        #[repr(C)]
        struct ResObj {
            object: Object,
            dropped: *const AtomicBool,
        }
        impl Drop for ResObj {
            fn drop(&mut self) {
                // SAFETY: `dropped` lives on the test stack past drop.
                unsafe { (*self.dropped).store(true, Ordering::SeqCst) };
            }
        }
        extern "system" fn res_release(this: This) -> u32 {
            object::release_boxed::<ResObj>(this)
        }
        static RES_TABLE: Table<8> = {
            let mut f = object::missing_table::<{ object::RESOURCE }, 8>();
            f[2] = res_release as *const ();
            Table(f)
        };

        let tex_dropped = AtomicBool::new(false);
        let buf_dropped = AtomicBool::new(false);
        let tex = Box::into_raw(Box::new(ResObj { object: Object::new(&RES_TABLE), dropped: &tex_dropped }))
            .cast_const()
            .cast::<Object>();
        let buf = Box::into_raw(Box::new(ResObj { object: Object::new(&RES_TABLE), dropped: &buf_dropped }))
            .cast_const()
            .cast::<Object>();
        object::add_ref(tex);
        object::add_ref(buf);

        let global_rec = [0x11u8; 16];
        let mut tex_rec = [0x22u8; 64];
        tex_rec[24..24 + size_of::<usize>()].copy_from_slice(&(tex as usize).to_ne_bytes());
        let mut buf_rec = [0x33u8; 40];
        buf_rec[16..16 + size_of::<usize>()].copy_from_slice(&(buf as usize).to_ne_bytes());

        let groups = [
            super::Group { kind: 0, count: 1, records: global_rec.as_ptr() },
            super::Group { kind: 1, count: 1, records: tex_rec.as_ptr() },
            super::Group { kind: 2, count: 1, records: buf_rec.as_ptr() },
        ];

        let mut list = closed_list();
        let this: This = (&raw mut *list).cast_const().cast();
        list.thin.get_mut().begin(0, std::ptr::null());
        list.thin.get_mut().words.clear();

        super::barrier_groups(this, groups.len() as u32, groups.as_ptr().cast());

        assert_eq!(list.thin.get_mut().words.len(), 21);
        assert_eq!(list.thin.get_mut().words[0], super::BARRIER_GROUPS | (20u64 << 16));
        assert_eq!(list.thin.get_mut().words[1], 3);
        assert_eq!(list.thin.get_mut().words[2], 1);
        assert_eq!(list.thin.get_mut().words[3], 1u64 << 32);
        assert_eq!(list.thin.get_mut().words[4], 1u64 | (1u64 << 32));
        assert_eq!(list.thin.get_mut().words[5], 2u64 | (1u64 << 32));
        assert_eq!(list.thin.get_mut().refs.len(), 2);

        let collision = !list.thin.get_mut().retained_cache.contains(&(tex as usize));
        super::barrier_groups(this, groups.len() as u32, groups.as_ptr().cast());
        assert_eq!(list.thin.get_mut().refs.len(), if collision { 4 } else { 2 });

        res_release(tex);
        res_release(buf);
        assert!(!tex_dropped.load(Ordering::SeqCst));
        assert!(!buf_dropped.load(Ordering::SeqCst));
        list.thin.get_mut().leave();
        assert!(tex_dropped.load(Ordering::SeqCst));
        assert!(buf_dropped.load(Ordering::SeqCst));
    }

    // batch B10
    /// The G094 count: (cut at a memory wait, a list to send, still being
    /// translated) per list, in order.
    #[test]
    fn a_prefix_counts_only_with_translations_at_or_behind_the_cut() {
        let plain = (false, true, false);
        let pending = (false, true, true);
        let cut = (true, true, false);
        let cut_pending = (true, true, true);
        let gone = (false, false, true);
        // Behind the cut, or the cut list itself, still being translated.
        assert!(super::prefix_could_go_first([plain, cut, pending]));
        assert!(super::prefix_could_go_first([plain, cut_pending]));
        assert!(super::prefix_could_go_first([pending, plain, cut, plain, gone]));
        // Only lists ahead of the cut were: nothing could have gone sooner.
        assert!(!super::prefix_could_go_first([pending, cut, plain]));
        assert!(!super::prefix_could_go_first([plain, pending, cut]));
        // Nothing to send ahead of the cut (none, or only lists that are no list).
        assert!(!super::prefix_could_go_first([cut, pending]));
        assert!(!super::prefix_could_go_first([gone, (false, false, false), cut, pending]));
        // No cut.
        assert!(!super::prefix_could_go_first([plain, pending, pending]));
        // Only the first cut counts as the one the prefix ends at.
        assert!(super::prefix_could_go_first([plain, cut, plain, cut, pending]));
    }

    #[test]
    fn mixed_slots_keep_plain_nulls_and_skip_missing_backs() {
        let plain = std::ptr::null();
        let back = 0x1234_5670usize as This;
        let missing = std::sync::Arc::new(super::Recording::new(0));
        let ready = std::sync::Arc::new(super::Recording::new(0));
        ready.back_ptr.store(back as usize, std::sync::atomic::Ordering::Release);
        let mut out = vec![plain; 5];
        super::resolve_slots(&mut out, vec![(1, missing), (3, ready)]);
        assert_eq!(out, [plain, plain, back, plain]);
    }

    #[test]
    fn submitted_fast_path_handles_done_front_and_plain_null_lists() {
        let mut front_list = closed_list();
        front_list.object = Object::new(&NEWER_THIN_FUNCTIONS);
        front_list.thin.get_mut().begin(0, std::ptr::null());
        let fake_back: This = 0x1234_5670usize as This;
        {
            let f = front_list.thin.get_mut();
            let rec = f.recording.as_ref().unwrap();
            rec.back_ptr.store(fake_back as usize, std::sync::atomic::Ordering::Release);
            rec.done.store(true, std::sync::atomic::Ordering::Release);
            f.closed = true;
        }
        let front_this: This = (&raw mut *front_list).cast_const().cast();
        let plain_null: This = std::ptr::null();
        let out = super::submitted(&[plain_null, front_this]);
        assert_eq!(out, vec![plain_null, fake_back]);
        front_list.thin.get_mut().leave();
    }

    #[test]
    fn retained_address_is_pinned_across_a_pause_and_rebound_after_reset() {
        static TABLE: Table<8> = Table(object::missing_table::<{ object::PIPELINE }, 8>());
        let object = Object::new(&TABLE);
        let ptr = &raw const object;
        assert_eq!(object::add_ref(ptr), 1);
        let mut front = super::Front::default();
        front.begin(0, std::ptr::null());
        let recording = front.recording.clone().unwrap();
        super::held(&recording.inner).scheduled = true;
        front.retain(ptr);
        front.hand_over();
        assert!(recording.run(true).is_none());
        assert!(!recording.done());
        assert_eq!(object::add_ref(ptr), 3, "the worker still holds its pin");
        assert_eq!(object::release(ptr), 2);
        front.retain(ptr);
        assert!(front.refs.is_empty(), "the recording already owns this reference");

        super::held(&recording.inner).scheduled = true;
        front.close();
        assert!(recording.run(false).is_none());
        assert!(recording.done());
        assert_eq!(object::release(ptr), 0, "CLOSE released the recording's pin");

        assert_eq!(object::add_ref(ptr), 1);
        front.begin(0, std::ptr::null());
        front.retain(ptr);
        assert_eq!(object::release(ptr), 1, "new recording must take a fresh pin");
        front.leave();
        assert_eq!(object::add_ref(ptr), 1);
        assert_eq!(object::release(ptr), 0);
    }

    #[test]
    fn translated_state_calls_preserve_recorded_arguments_and_order() {
        use super::StateCall as Call;
        let mut front = closed_list();
        front.thin.get_mut().begin(0, std::ptr::null());
        front.thin.get_mut().words.clear();
        let this: This = (&raw mut *front).cast();
        super::topology(this, 7);
        super::stencil_ref(this, 13);
        super::depth_bounds(this, 0.125, 0.875);
        super::quad_mask(this, 0x1234_5678_9abc_def0);
        super::compute_constant(this, 3, 41, 5);
        super::graphics_constant(this, 7, 43, 9);
        super::compute_view(this, 2, 0x1_0000_1000);
        super::graphics_view(this, 4, 0x2_0000_2000);
        super::set_pipeline(this, std::ptr::null());
        super::draw(this, 31, 32, 33, 34);
        super::draw_indexed(this, 41, 42, 43, -44, 45);
        super::dispatch(this, 1, 2, 3);
        super::dispatch_x(this, 4, 5, 6, USE_THREAD_DIMENSIONS);
        super::dispatch_x(this, 7, 8, 9, 1);
        super::dispatch_mesh(this, 17, 1, 1);
        super::dispatch_mesh_x(this, 19, 20, 0, 21);
        super::dispatch_mesh_x(this, 22, 0, 23, 24);
        super::front(this).put(super::TABLE, &[3 | (6 << 32), 0x1234, 0x5678]);
        super::front(this).put(super::ROOT_VIEW, &[8 << 32, 0x3_0000_0000, 256]);
        let values = [61, 62, 63];
        super::compute_constants(this, 11, 3, values.as_ptr(), 12);
        super::graphics_constants(this, 13, 2, values.as_ptr(), 14);
        let viewport = super::D3D12_VIEWPORT { Width: 17.0, Height: 19.0, ..Default::default() };
        let rect = super::RECT { left: 2, top: 3, right: 7, bottom: 11 };
        let factor = [0.25, 0.5, 0.75, 1.0];
        let index = super::IndexView::default();
        let vertex = super::VertexView::default();
        super::viewports(this, 1, &viewport);
        super::scissors(this, 1, &rect);
        super::blend_factor(this, &factor);
        super::heaps(this, 0, std::ptr::null());
        super::index_buffer(this, &index);
        super::vertex_buffers(this, 3, 1, &vertex);
        super::vertex_buffers(this, 5, 2, std::ptr::null());
        super::targets(this, 9, [0; 9].as_ptr(), 0, std::ptr::null());

        let expected = [
            Call::set_topology(7),
            Call::set_stencil_ref(13),
            Call::set_depth_bounds(0.125, 0.875),
            Call::set_quad_mask(0x1234_5678_9abc_def0),
            Call::set_constants(true, 3, &[41], 5),
            Call::set_constants(false, 7, &[43], 9),
            Call::set_view(true, 2, 0x1_0000_1000, 0),
            Call::set_view(false, 4, 0x2_0000_2000, 0),
            Call::set_pipeline(std::ptr::null()),
            Call::draw(31, 32, 33, 34),
            Call::draw_indexed(41, 42, 43, -44, 45),
            Call::dispatch(1, 2, 3, false),
            Call::dispatch(4, 5, 6, true),
            Call::dispatch(7, 8, 9, false),
            Call::dispatch_mesh(17),
            Call::dispatch_mesh(19),
            Call::set_table_noted(true, 6, 0x1234, Some(0x5678)),
            Call::set_view(false, 8, 0x3_0000_0000, 256),
            Call::set_constants(true, 11, &values, 12),
            Call::set_constants(false, 13, &values[..2], 14),
            Call::set_viewports(std::slice::from_ref(&viewport)),
            Call::set_scissors(std::slice::from_ref(&rect)),
            Call::set_blend_factor(Some(&factor)),
            Call::set_heaps(&[]),
            Call::set_index_buffer(Some(&index)),
            Call::set_vertex_buffers(3, std::slice::from_ref(&vertex)),
            Call::clear_vertex_buffers(5, 2),
            Call::set_targets(&[0; 8], 0),
        ];
        let mut back = closed_list();
        let mut remaining = expected.iter();
        let (calls, closed) = super::translate(
            (&raw mut *back).cast(),
            &front.thin.get_mut().words,
            &std::sync::atomic::AtomicBool::new(false),
            Some(&mut |call| assert_eq!(Some(&call), remaining.next())),
        );
        assert_eq!(calls, expected.len() as u64 + 1);
        assert!(!closed);
        assert_eq!(remaining.len(), 0);
        front.thin.get_mut().leave();
    }

    #[test]
    fn normal_unthrottled_changes_only_priority() {
        assert!(!super::PriorityMode::Normal.disable_throttling());
        assert!(super::PriorityMode::Demand.disable_throttling());
        for asked in ["normal-unthrottled", " NORMAL-UNTHROTTLED "] {
            let mode = super::PriorityMode::parse(Some(asked));
            assert_eq!(mode, super::PriorityMode::NormalUnthrottled);
            assert_eq!(mode.peak_priority(), 0);
            assert!(mode.disable_throttling());
            assert_eq!(mode.label(), "normal-unthrottled");
        }
    }

    #[test]
    fn backs_cache_is_tightly_bounded_well_below_whiskey() {
        // Direct + compute back-list cache stays <= 96 total so idle back-lists
        // cannot hoard Bind/upload VRAM.
        const {
            assert!(super::BACKS_MOST <= 48);
            assert!(super::BACKS_MOST * 2 <= 96);
        }
    }

    #[test]
    fn concurrent_thin_handoff_detach_and_tables_done_share_one_recording() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mut back = closed_list();
        let data = back.recorded.get_mut();
        data.uploads.push(vec![42]);
        data.state.set_quad_mask(0x1234);
        let addr = (&raw mut *back) as usize;
        let mut front = closed_list();
        front.object = Object::new(&THIN_FUNCTIONS);
        let recording = std::sync::Arc::new(super::Recording::new(0));
        // Publish a completed, fixture-owned back without putting it in
        // the worker pool. Both lists live until all submitters have joined.
        recording.back_ptr.store(addr, Ordering::Release);
        recording.done.store(true, Ordering::Release);
        front.thin.get_mut().recording = Some(recording);
        let title = (&raw mut *front) as usize;
        let barrier = std::sync::Barrier::new(4);
        let transfers = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for worker in 0..4 {
                let barrier = &barrier;
                let transfers = &transfers;
                scope.spawn(move || {
                    barrier.wait();
                    for _ in 0..64 {
                        let lists = super::submitted(&[title as This, title as This]);
                        assert_eq!(lists, [addr as This; 2]);
                        assert_eq!(super::submitted_as(title as This), addr as This);
                        if worker < 2 {
                            tables_done(&lists);
                            continue;
                        }
                        if worker == 2 {
                            assert!(detach(&lists).0.is_empty());
                        } else {
                            assert!(detach_parts(&lists).is_empty());
                        }
                        // A hostless fixture cannot swap a D3D12 list. Exercise
                        // the same payload transfer under the production guard.
                        let (uploads, _state) = locked_recording(lists[0]).take_payload();
                        if !uploads.is_empty() {
                            assert_eq!(uploads, [vec![42]]);
                            transfers.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                });
            }
        });
        assert!(front.thin.get_mut().submitted);
        assert_eq!(transfers.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn sharded_list_counters_and_direct_translate_accumulate_draws_and_dispatches() {
        // Keep the unwind check in this test so no parallel counter drain
        // can consume its increments.
        let _ = super::super::take_counts();
        let unwound = std::panic::catch_unwind(|| {
            let _counts = ChunkCounts { draws: 7, dispatches: 3 };
            panic!("interrupted translation");
        });
        assert!(unwound.is_err());
        let (draws, dispatches) = super::super::take_counts();
        assert!(draws >= 7 && dispatches >= 3);

        let barrier = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let mut front_list = closed_list();
                    front_list.thin.get_mut().begin(0, std::ptr::null());
                    let front_this: This = (&raw mut *front_list).cast_const().cast();
                    super::draw(front_this, 3, 1, 0, 0);
                    super::draw_indexed(front_this, 6, 1, 0, 0, 0);
                    super::dispatch_mesh(front_this, 2, 1, 1);
                    super::dispatch(front_this, 4, 1, 1);
                    super::dispatch_x(front_this, 64, 1, 1, super::super::USE_THREAD_DIMENSIONS);
                    let stream = std::mem::take(&mut front_list.thin.get_mut().words);

                    let mut back = closed_list();
                    let back_this: This = (&raw mut *back).cast_const().cast();
                    let abandoned = std::sync::atomic::AtomicBool::new(false);

                    barrier.wait();
                    let (calls, closed) = super::translate(back_this, &stream, &abandoned, None);
                    assert_eq!(calls, 6); // RESET + 3 draws + 2 dispatches
                    assert!(!closed);
                });
            }
        });
        let (draws, dispatches) = super::super::take_counts();
        assert!(draws >= 12, "expected at least 12 sharded draws across 4 threads, got {draws}");
        assert!(dispatches >= 8, "expected at least 8 sharded dispatches across 4 threads, got {dispatches}");
    }

    #[test]
    fn stack_barrier_groups_round_trips_inline_and_spilled_batches() {
        for group_count in [1usize, 4, 8, 12, 20] {
            let mut list = closed_list();
            list.thin.get_mut().begin(0, std::ptr::null());
            list.thin.get_mut().words.clear();
            let this: This = (&raw mut *list).cast_const().cast();

            let global_recs: Vec<[u32; 4]> = (0..group_count)
                .map(|i| [i as u32, (i as u32) + 1, 0x10, 0x20])
                .collect();
            let groups: Vec<super::Group> = global_recs
                .iter()
                .map(|rec| super::Group {
                    kind: 0, // global barrier (16 bytes)
                    count: 1,
                    records: rec.as_ptr().cast(),
                })
                .collect();
            super::barrier_groups(this, group_count as u32, groups.as_ptr().cast());
            let stream = std::mem::take(&mut list.thin.get_mut().words);

            let (op, len) = (stream[0] & 0xffff, (stream[0] >> 16) as usize);
            let w = &stream[1..1 + len];
            assert_eq!(op, super::BARRIER_GROUPS);
            assert_eq!(w[0], group_count as u64);
            assert_eq!(w[1], 1);
            for k in 0..group_count {
                let head = w[2 + k];
                assert_eq!(head as u32, 0);
                assert_eq!((head >> 32) as u32, 1);
            }

            // Translate on a hostless back list (verifies inline stack & heap decode without panic/OOB).
            let mut back = closed_list();
            let back_this: This = (&raw mut *back).cast_const().cast();
            let abandoned = std::sync::atomic::AtomicBool::new(false);
            let (calls, closed) = super::translate(back_this, &stream, &abandoned, None);
            assert_eq!(calls, 1);
            assert!(!closed);
        }
    }

    #[test]
    fn scheduler_priority_lpt_handoff_and_worker_slot_invariants() {
        use std::collections::VecDeque;
        use std::sync::{Arc, Mutex};
        use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering::*};

        for asked in [None, Some("fast"), Some("Normal"), Some(""), Some("demand"), Some("auto")] {
            assert_eq!(super::priority_for(asked), 1);
            assert_eq!(super::PriorityMode::parse(asked), super::PriorityMode::Demand);
        }
        for asked in ["normal", "NORMAL", " normal ", "0", "off", "OFF"] {
            assert_eq!(super::priority_for(Some(asked)), 0);
            assert_eq!(super::PriorityMode::parse(Some(asked)), super::PriorityMode::Normal);
        }
        for asked in ["1", "on", "true", "above", "above_normal", "always", " ABOVE "] {
            assert_eq!(super::priority_for(Some(asked)), 1);
            assert_eq!(super::PriorityMode::parse(Some(asked)), super::PriorityMode::AboveNormal);
        }
        assert_eq!(super::priority_for(Some("highest")), 2);
        assert_eq!(super::PriorityMode::parse(Some("2")), super::PriorityMode::Highest);
        assert!(super::default_on_flag(None));
        assert!(!super::default_on_flag(Some("off")));

        let job = |req: bool| {
            let r = Arc::new(super::Recording::new(0));
            r.required.store(req, Release);
            r
        };

        // LPT promotion caps wake count to idle workers and prefers word volume.
        let [tiny, heavy, multi] = std::array::from_fn(|_| job(true));
        tiny.handed.store(1, Release);
        tiny.handed_words.store(4, Release);
        heavy.handed.store(1, Release);
        heavy.handed_words.store(360, Release);
        multi.handed.store(3, Release);
        multi.handed_words.store(1100, Release);
        multi.translated_words.store(384, Release);
        let mut pending = [tiny.clone(), heavy.clone(), multi.clone()];
        let queue = Mutex::new(super::ReadyQueue {
            queue: VecDeque::from([tiny.clone(), heavy.clone(), multi.clone()]),
            idle: 1,
        });
        let (first, wake) = super::promote_pending(&mut pending, &queue, true, false);
        assert!(Arc::ptr_eq(&first.unwrap(), &multi));
        assert_eq!(wake, 1);
        let ready = super::held(&queue);
        assert!(Arc::ptr_eq(&ready.queue[0], &heavy));
        assert!(Arc::ptr_eq(&ready.queue[1], &tiny));
        drop(ready);

        // `take_required` largest-first picks heaviest and breaks ties FIFO.
        let [bg, small, tie_a, huge, tie_b] = [job(false), job(true), job(true), job(true), job(true)];
        bg.handed_words.store(9999, Release);
        small.handed_words.store(100, Release);
        tie_a.handed_words.store(500, Release);
        huge.handed_words.store(2000, Release);
        tie_b.handed_words.store(500, Release);
        let mut q = VecDeque::from([bg.clone(), small.clone(), tie_a.clone(), huge.clone(), tie_b.clone()]);
        for expected in [&huge, &tie_a, &tie_b, &small, &bg] {
            assert!(Arc::ptr_eq(&super::take_ready(&mut q, true, true).unwrap(), expected));
        }
        assert!(q.is_empty());

        // Closed front frees chunk buffer instead of hoarding it (handed
        // over at its close: not the elision of a state-only recording,
        // `REVIVE_THIN_EMPTY_ELIDE`, which its own tests cover).
        crate::submitcpu::tests::with_empty_elide(false, || {
            let mut front = super::Front::default();
            front.begin(0, std::ptr::null());
            assert!(front.words.capacity() >= super::chunk());
            let rec = front.recording.clone().unwrap();
            super::held(&rec.inner).scheduled = true;
            front.close();
            assert!(front.words.is_empty());
            assert_eq!(front.words.capacity(), 0);
            assert!(rec.remaining_work() > 0);
        });

        // Dekker WorkerSlot priority inheritance never stays stuck boosted.
        let slot = super::WorkerSlot::new();
        super::held(&slot.ctrl).handle = 0x5678;
        let level = AtomicI32::new(0);
        let mock_set = |_handle: usize, _is_self: bool, above: bool| {
            level.store(i32::from(above), Release);
            true
        };
        let owner = AtomicU64::new(0);
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let booster = scope.spawn(|| {
                while !done.load(Acquire) {
                    if let Some((_, ep)) = super::unpack_owner(owner.load(Acquire)) {
                        slot.boost_if_epoch_with(ep, false, mock_set);
                    }
                    std::hint::spin_loop();
                }
            });
            for _ in 0..2_000 {
                let ep = slot.begin_recording();
                owner.store(super::pack_owner(0, ep), Release);
                std::hint::spin_loop();
                owner.store(0, Release);
                slot.end_recording();
                slot.ensure_normal_with(mock_set);
                let ctrl = super::held(&slot.ctrl);
                assert!(!ctrl.boosted);
                assert!(!slot.is_boosted());
                assert_eq!(level.load(Acquire), 0);
            }
            done.store(true, Release);
            booster.join().unwrap();
        });
    }

    #[test]
    #[ignore = "Fat-LTO release micro-benchmark"]
    fn bench_thin_retain_barrier_and_hoisted_translate() {
        use std::hint::black_box;
        use std::time::Instant;

        // 1. Interleaved COM retain (8 alternating resources x 50k ops): single last_ref vs 32-entry cache.
        static NOOP_TABLE: Table<8> = Table(object::missing_table::<{ object::RESOURCE }, 8>());
        let objs: Vec<Object> = (0..8).map(|_| Object::new(&NOOP_TABLE)).collect();
        let ptrs: Vec<This> = objs.iter().map(|o| (&raw const *o)).collect();
        const RETAIN_ITERS: usize = 50_000;

        let t0 = Instant::now();
        let mut last_ref = 0usize;
        let mut old_refs = Vec::with_capacity(RETAIN_ITERS);
        for i in 0..RETAIN_ITERS {
            let ptr = ptrs[i & 7];
            let addr = ptr as usize;
            if addr != last_ref {
                // SAFETY: `NOOP_TABLE` has valid AddRef in slot 1.
                unsafe { super::com_add_ref(ptr) };
                old_refs.push(addr);
                last_ref = addr;
            }
        }
        let old_retain_us = t0.elapsed().as_secs_f64() * 1e6;
        for addr in old_refs {
            // SAFETY: matches AddRef above.
            unsafe { super::com_release(addr as This) };
        }

        let mut front = closed_list();
        front.thin.get_mut().begin(0, std::ptr::null());
        let t1 = Instant::now();
        for i in 0..RETAIN_ITERS {
            front.thin.get_mut().retain(ptrs[i & 7]);
        }
        let new_retain_us = t1.elapsed().as_secs_f64() * 1e6;
        let kept_refs = front.thin.get_mut().refs.len();
        front.thin.get_mut().leave();
        eprintln!(
            "thin::Front::retain 8-obj interleaved ({RETAIN_ITERS} calls): old last_ref={old_retain_us:.1} us vs 32-slot cache={new_retain_us:.1} us (refs={kept_refs}), speedup={:.2}x",
            old_retain_us / new_retain_us.max(0.01),
        );

        // 2. Zero-alloc barrier_groups stream encoding vs legacy Vec-per-call encoding (10k calls).
        let mut tex_rec = [0x22u8; 64];
        tex_rec[24..24 + size_of::<usize>()].copy_from_slice(&(ptrs[0] as usize).to_ne_bytes());
        let recs = [tex_rec, tex_rec];
        let groups = [super::Group { kind: 1, count: 2, records: recs.as_ptr().cast() }];
        const BG_ITERS: usize = 10_000;
        let mut list = closed_list();
        let this: This = (&raw mut *list).cast_const().cast();
        list.thin.get_mut().begin(0, std::ptr::null());

        let t2 = Instant::now();
        for _ in 0..BG_ITERS {
            let f = list.thin.get_mut();
            f.words.clear();
            let mut heads: Vec<u64> = Vec::with_capacity(1);
            let mut blobs: Vec<&[u8]> = Vec::with_capacity(1);
            for g in &groups {
                heads.push(u64::from(g.kind) | u64::from(g.count) << 32);
                blobs.push(super::bytes_of(g.records, 64 * g.count as usize));
            }
            let mut args = vec![1u64, 1];
            args.extend_from_slice(&heads);
            f.put_with(super::BARRIER_GROUPS, &args, &blobs);
            black_box(f.words.len());
        }
        let old_bg_us = t2.elapsed().as_secs_f64() * 1e6;

        let t3 = Instant::now();
        for _ in 0..BG_ITERS {
            list.thin.get_mut().words.clear();
            super::barrier_groups(this, 1, groups.as_ptr().cast());
            black_box(list.thin.get_mut().words.len());
        }
        let new_bg_us = t3.elapsed().as_secs_f64() * 1e6;
        list.thin.get_mut().leave();
        eprintln!(
            "thin::barrier_groups encode ({BG_ITERS} calls): old 3xVec={old_bg_us:.1} us vs zero-alloc={new_bg_us:.1} us, speedup={:.2}x",
            old_bg_us / new_bg_us.max(0.01),
        );

        // 3. Lock-free `Recorded` direct `translate()` vs per-command `run_plain` on a real D3D12 back list.
        let Some(host) = crate::host::host() else {
            eprintln!("thin::translate benchmark skipped (no D3D12 host)");
            return;
        };
        let mut back = super::super::back_list_boxed(0);
        back.recorded.get_mut().host = host.new_list().ok().map(|l| HostLease::new(Box::new(l)));
        let back_this: This = (&raw mut *back).cast_const().cast();
        // Build a 128-command stream of state setters (constants, root views, tables, index buffer).
        let mut rec_list = closed_list();
        rec_list.thin.get_mut().begin(0, std::ptr::null());
        rec_list.thin.get_mut().words.clear();
        let rec_this: This = (&raw mut *rec_list).cast_const().cast();
        for k in 0..32u32 {
            super::graphics_constant(rec_this, 0, k, 0);
            super::graphics_view(rec_this, 1, 0x1000_0000 + u64::from(k) * 256);
            super::quad_mask(rec_this, u64::from(k));
            super::set_pipeline(rec_this, std::ptr::null());
        }
        let stream = rec_list.thin.get_mut().words.clone();
        rec_list.thin.get_mut().leave();

        const TRANSLATE_ITERS: usize = 2_000;
        let abandoned = std::sync::atomic::AtomicBool::new(false);
        // Baseline: per-op `run_plain` (each command calls `with_state` -> `is_front` + indirect dispatch).
        let t4 = Instant::now();
        for _ in 0..TRANSLATE_ITERS {
            let mut i = 0;
            while i < stream.len() {
                let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
                let w = &stream[i + 1..(i + 1 + len).min(stream.len())];
                i += 1 + len;
                black_box(super::run_plain(op, back_this, w));
            }
        }
        let old_tr_us = t4.elapsed().as_secs_f64() * 1e6;

        // Lock-free direct translate: zero mutex locks, zero `is_front` checks.
        let t5 = Instant::now();
        for _ in 0..TRANSLATE_ITERS {
            black_box(super::translate(back_this, &stream, &abandoned, None));
        }
        let new_tr_us = t5.elapsed().as_secs_f64() * 1e6;

        if let Some(h) = back.recorded.get_mut().host.take() {
            h.close();
            h.release();
        }
        eprintln!(
            "thin::translate 128 state ops x {TRANSLATE_ITERS}: old per-op={old_tr_us:.1} us vs lock-free direct={new_tr_us:.1} us, speedup={:.2}x",
            old_tr_us / new_tr_us.max(0.01),
        );

        // 4. Sharded 128B-aligned LIST_COUNTERS vs single global atomic across 4 threads (200k draws/thread).
        const DRAW_ITERS: usize = 200_000;
        let single_atomic = std::sync::atomic::AtomicU64::new(0);
        let b_old = std::sync::Barrier::new(4);
        let t6 = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..4 {
                let b = &b_old;
                let a = &single_atomic;
                s.spawn(move || {
                    b.wait();
                    for _ in 0..DRAW_ITERS {
                        a.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                });
            }
        });
        let old_cnt_us = t6.elapsed().as_secs_f64() * 1e6;

        let b_new = std::sync::Barrier::new(4);
        let t7 = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..4 {
                let b = &b_new;
                s.spawn(move || {
                    b.wait();
                    for _ in 0..DRAW_ITERS {
                        super::super::count_draws(1);
                    }
                });
            }
        });
        let new_cnt_us = t7.elapsed().as_secs_f64() * 1e6;
        let _ = super::super::take_counts();
        eprintln!(
            "list::LIST_COUNTERS 4T x {DRAW_ITERS} draws: shared atomic={old_cnt_us:.1} us vs 16x128B sharded={new_cnt_us:.1} us, speedup={:.2}x",
            old_cnt_us / new_cnt_us.max(0.01),
        );
    }
}

#[cfg(test)]
mod pure_state_tests {
    use super::*;

    /// Every op up to the last one of ours, with the ones whose translation
    /// may be seen outside the list named by hand.
    #[test]
    fn only_state_setters_are_pure_state() {
        let mut work = vec![
            Plain::TOPOLOGY as u64,
            Plain::SET_PIPELINE as u64,
            Plain::DRAW as u64,
            Plain::DRAW_INDEXED as u64,
            Plain::DISPATCH as u64,
            Plain::DISPATCH_X as u64,
            Plain::DISPATCH_MESH as u64,
            Plain::DISPATCH_MESH_X as u64,
            Plain::COPY_BUFFER as u64,
            Plain::COPY_RESOURCE as u64,
            Plain::COPY_RESOURCE_X as u64,
            Plain::COPY_MEMORY as u64,
            Plain::RESOLVE as u64,
            Plain::BEGIN_QUERY as u64,
            Plain::END_QUERY as u64,
            Plain::RESOLVE_QUERIES as u64,
            Plain::EXECUTE_INDIRECT as u64,
            Plain::WRITE32 as u64,
            Plain::WRITE64 as u64,
            Plain::WAIT_VALUE as u64,
            Plain::WAIT_VALUE64 as u64,
            Plain::SYNC_CACHE as u64,
            Plain::SYNC_WAIT as u64,
            UPLOAD,
            BARRIER,
            BARRIER_GROUPS,
            TARGETS,
            CLEAR_RTV,
            CLEAR_DSV,
            COPY_TEXTURE,
            TABLE,
        ];
        if cfg!(feature = "diagnostics") {
            work.extend([
                Plain::STENCIL_REF as u64,
                Plain::DEPTH_BOUNDS as u64,
                Plain::QUAD_MASK as u64,
                Plain::COMPUTE_VIEW as u64,
                Plain::GRAPHICS_VIEW as u64,
            ]);
        }
        for op in 0..=ROOT_VIEW {
            assert_eq!(is_pure_state_op(op), !work.contains(&op), "op {op}");
        }
        assert!((ROOT_VIEW + 1..0x1_0000).all(|op| !is_pure_state_op(op)));
    }

    #[test]
    fn a_front_knows_whether_it_holds_only_state_and_whether_it_handed_any() {
        let mut f = Front::default();
        f.begin(0, std::ptr::null());
        let recording = f.recording.clone().unwrap();
        f.put(VIEWPORTS, &[0]);
        f.put(Plain::GRAPHICS_CONSTANT as u64, &[0, 1, 0]);
        f.put_with(GRAPHICS_CONSTANTS, &[0, 0], &[]);
        assert!(!f.has_work && !f.handed_any);
        // Kept from the translating threads: this test only looks at the front.
        held(&recording.inner).scheduled = true;
        f.hand_over();
        assert!(f.handed_any && !f.has_work);
        f.put(Plain::DRAW as u64, &[3, 1, 0, 0]);
        assert!(f.has_work);
        f.begin(0, std::ptr::null());
        assert!(!f.has_work && !f.handed_any, "a new recording starts with neither");
    }
}

/// `REVIVE_THIN_EMPTY_ELIDE`: which recordings are done at their close
/// with no list of ours, and what a submission of them names. After
/// skuza-oss/vodka b96831a's tests (GPL-3.0-or-later), for our fronts.
#[cfg(test)]
mod empty_elide_tests {
    use super::super::*;
    use super::*;
    use crate::submitcpu::tests::with_empty_elide;

    fn elided_here() -> bool {
        !vx_tracy::ON && !crate::cardzones::times()
    }

    #[test]
    fn a_recording_of_state_only_is_done_at_its_close_with_nothing_handed() {
        with_empty_elide(true, || {
            let mut f = Front::default();
            f.begin(0, std::ptr::null());
            let recording = f.recording.clone().unwrap();
            f.put(VIEWPORTS, &[0]);
            f.put(Plain::COMPUTE_CONSTANT as u64, &[0, 42, 0]);
            if !elided_here() {
                return;
            }
            f.close();
            assert!(recording.done() && held(&recording.inner).closed);
            assert_eq!(recording.handed.load(Acquire), 0);
            assert!(recording.back().is_null());
            assert!(!held(&READY).queue.iter().any(|r| Arc::ptr_eq(r, &recording)));
            assert_eq!(f.words.capacity(), 0, "the stream went back to the pool");
            assert!(f.refs.is_empty() && f.retained_cache.iter().all(|&p| p == 0));
            // A second close changes nothing.
            f.close();
            assert_eq!(recording.handed.load(Acquire), 0);
        });
    }

    #[test]
    fn work_or_a_hand_over_keeps_the_translation() {
        for on in [false, true] {
            with_empty_elide(on, || {
                // Off: every recording is handed over at its close.
                let mut f = Front::default();
                f.begin(0, std::ptr::null());
                let recording = f.recording.clone().unwrap();
                held(&recording.inner).scheduled = true;
                f.put(VIEWPORTS, &[0]);
                if on {
                    f.put(Plain::DRAW as u64, &[3, 1, 0, 0]);
                }
                f.close();
                assert!(!recording.done(), "on {on}");
                assert_eq!(recording.handed.load(Acquire), 1);
                assert_eq!(held(&recording.inner).chunks.back().and_then(|c| c.last()), Some(&CLOSE));
            });
        }
        with_empty_elide(true, || {
            // Words handed over before the close (a list of ours may hold
            // work recorded on it from outside the stream).
            let mut f = Front::default();
            f.begin(0, std::ptr::null());
            let recording = f.recording.clone().unwrap();
            held(&recording.inner).scheduled = true;
            f.put(VIEWPORTS, &[0]);
            f.hand_over();
            f.close();
            assert!(!recording.done());
            assert_eq!(recording.handed.load(Acquire), 2);
        });
    }

    #[test]
    fn a_submission_names_no_list_for_an_elided_recording() {
        with_empty_elide(true, || {
            let mut list = boxed(0, std::ptr::null(), Made::Front);
            let this: This = (&raw mut *list).cast_const().cast();
            assert_eq!(list_reset(this, this, std::ptr::null()), S_OK);
            viewports(this, 1, &D3D12_VIEWPORT::default());
            let recording = locked_front(this).recording.clone().unwrap();
            assert_eq!(list_close(this), S_OK);
            if !elided_here() {
                return;
            }
            assert!(recording.done());
            assert!(submitted(&[this]).is_empty());
            assert!(super::submitted_as(this).is_null());
            // Reset again and given up: nothing is left behind.
            assert_eq!(list_reset(this, this, std::ptr::null()), S_OK);
            assert_eq!(Arc::strong_count(&recording), 1);
        });
    }
}

#[cfg(test)]
mod prefix_send_tests {
    use super::*;

    fn list(n: usize) -> This {
        (n * 0x10) as This
    }

    fn walk(looks: &[Look], tail_lists: bool) -> (Stop, Vec<This>, usize) {
        let mut prefix = Prefix::default();
        let stop = prefix.advance(looks.len(), tail_lists, |i| looks[i]);
        (stop, prefix.out, prefix.next)
    }

    #[test]
    fn the_prefix_is_the_lists_ahead_of_the_first_cut() {
        let plain = |n| Look::Ready { list: list(n), cut: false, lists: false };
        let cut = |n| Look::Ready { list: list(n), cut: true, lists: true };
        // Translated lists, a list of no list of ours, then the cut.
        let (stop, out, next) = walk(&[plain(1), Look::Skip, plain(2), cut(3), plain(4)], false);
        assert_eq!(stop, Stop::Cut);
        assert_eq!(out, [list(1), list(2)]);
        assert_eq!(next, 3);
        // A cut first: nothing ahead of it.
        let (stop, out, _) = walk(&[cut(1), plain(2)], false);
        assert_eq!((stop, out.len()), (Stop::Cut, 0));
        // No cut: nothing goes early.
        assert_eq!(walk(&[plain(1), plain(2)], false).0, Stop::Never);
        // Plain null lists stay in order, as the submission keeps them.
        let null = Look::Ready { list: std::ptr::null(), cut: false, lists: false };
        let (_, out, _) = walk(&[null, plain(1), cut(2)], false);
        assert_eq!(out, [std::ptr::null(), list(1)]);
    }

    #[test]
    fn the_walk_never_looks_past_a_list_being_translated() {
        let plain = |n| Look::Ready { list: list(n), cut: false, lists: false };
        let cut = |n| Look::Ready { list: list(n), cut: true, lists: true };
        // Pending with no cut known: wait, even if a cut follows.
        let (stop, out, next) = walk(&[plain(1), Look::Pending { cut: false }, cut(3)], false);
        assert_eq!((stop, out, next), (Stop::Wait, vec![list(1)], 1));
        // Pending with a memory wait already translated: the cut is there.
        let (stop, out, _) = walk(&[plain(1), Look::Pending { cut: true }, plain(3)], false);
        assert_eq!((stop, out), (Stop::Cut, vec![list(1)]));
        // A walk goes on from where it stopped.
        let mut looks = vec![plain(1), Look::Pending { cut: false }, cut(3)];
        let mut prefix = Prefix::default();
        assert_eq!(prefix.advance(3, false, |i| looks[i]), Stop::Wait);
        looks[1] = plain(2);
        assert_eq!(prefix.advance(3, false, |i| looks[i]), Stop::Cut);
        assert_eq!(prefix.out, [list(1), list(2)]);
    }

    #[test]
    fn readbacks_kept_for_the_last_part_need_a_translated_cut_with_lists() {
        let plain = |n| Look::Ready { list: list(n), cut: false, lists: false };
        // A cut still being translated: its host lists are not known yet.
        assert_eq!(walk(&[plain(1), Look::Pending { cut: true }], true).0, Stop::Wait);
        // Translated, with host lists: the hold has a part behind it.
        let cut = Look::Ready { list: list(2), cut: true, lists: true };
        assert_eq!(walk(&[plain(1), cut], true).0, Stop::Cut);
        // Translated with none: no early send at all.
        let bare = Look::Ready { list: list(2), cut: true, lists: false };
        assert_eq!(walk(&[plain(1), bare], true).0, Stop::Never);
        assert_eq!(walk(&[plain(1), bare], false).0, Stop::Cut);
    }

    fn recording(words: u64) -> Arc<Recording> {
        let r = Arc::new(Recording::new(0));
        r.handed_words.store(words, Relaxed);
        r
    }

    #[test]
    fn the_submitter_claims_the_smallest_only_without_idle_workers() {
        let (big, mid, small, other) = (recording(900), recording(50), recording(10), recording(1));
        let pending = vec![big.clone(), mid.clone(), small.clone()];
        let fresh = || VecDeque::from(vec![other.clone(), big.clone(), mid.clone(), small.clone()]);
        // Idle workers enough for the queued batch take it (another
        // submission's recording does not count).
        for idle in [3, 4] {
            let mut ready = fresh();
            assert!(claim_pending(&mut ready, &pending, true, idle, false).is_none());
            assert_eq!(ready.len(), 4);
        }
        // Unless a wait for them timed out.
        let mut ready = fresh();
        let got = claim_pending(&mut ready, &pending, true, 3, true).unwrap();
        assert!(Arc::ptr_eq(&got, &small));
        // Fewer idle workers (woken ones count as idle until they run) than
        // queued recordings of the batch: the submitter takes the surplus,
        // smallest first, and stops once each queued one has a worker.
        let mut ready = fresh();
        let got = claim_pending(&mut ready, &pending, true, 1, false).unwrap();
        assert!(Arc::ptr_eq(&got, &small));
        let got = claim_pending(&mut ready, &pending, true, 1, false).unwrap();
        assert!(Arc::ptr_eq(&got, &mid));
        assert!(claim_pending(&mut ready, &pending, true, 1, false).is_none());
        assert_eq!(ready.len(), 2);
        // None idle: the smallest of the batch, never another submission's.
        let mut ready = fresh();
        let got = claim_pending(&mut ready, &pending, true, 0, false).unwrap();
        assert!(Arc::ptr_eq(&got, &small));
        assert_eq!(ready.len(), 3);
        // The smallest taken by a worker already: the smallest still queued.
        let mut ready = VecDeque::from(vec![big.clone(), mid.clone()]);
        let got = claim_pending(&mut ready, &pending, true, 0, false).unwrap();
        assert!(Arc::ptr_eq(&got, &mid));
        // Without stealing the smallest: the first queued in batch order,
        // idle workers or not (as before).
        let mut ready = fresh();
        let got = claim_pending(&mut ready, &pending, false, 4, false).unwrap();
        assert!(Arc::ptr_eq(&got, &big));
        // Nothing of the batch queued.
        let mut ready = VecDeque::from(vec![other.clone()]);
        assert!(claim_pending(&mut ready, &pending, true, 0, true).is_none());
        assert!(claim_pending(&mut ready, &pending, false, 0, false).is_none());
    }

    #[test]
    fn workers_first_leaves_the_whole_batch_queued() {
        let queue = Mutex::new(ReadyQueue::new());
        let (a, b) = (recording(5), recording(7));
        {
            let mut ready = held(&queue);
            ready.queue.push_back(a.clone());
            ready.queue.push_back(b.clone());
            ready.idle = 1;
        }
        let mut pending = vec![a.clone(), b.clone()];
        let (first, wake) = promote_pending(&mut pending, &queue, true, true);
        assert!(first.is_none());
        assert_eq!(wake, 1);
        assert_eq!(held(&queue).queue.len(), 2);
        // Largest first at the front.
        assert!(Arc::ptr_eq(&held(&queue).queue[0], &b));
        let (first, _) = promote_pending(&mut pending, &queue, true, false);
        assert!(first.is_some_and(|f| Arc::ptr_eq(&f, &b)));
        assert_eq!(held(&queue).queue.len(), 1);
    }

    #[test]
    fn a_published_cut_wakes_a_waiting_submitter() {
        let rec = recording(1);
        assert!(!rec.cut.load(Acquire));
        std::thread::scope(|s| {
            let waiter = s.spawn(|| {
                let inner = held(&rec.inner);
                if rec.cut.load(Acquire) {
                    return true;
                }
                rec.wait_for_change(inner, std::time::Duration::from_secs(10))
            });
            while rec.waiters.load(Acquire) == 0 && !waiter.is_finished() {
                std::thread::yield_now();
            }
            rec.publish_cut();
            assert!(waiter.join().unwrap());
        });
        assert!(rec.cut.load(Acquire));
    }

    #[test]
    fn switch_defaults() {
        assert!(!default_off_flag(None));
        assert!(!default_off_flag(Some("")));
        assert!(!default_off_flag(Some("0")));
        assert!(default_off_flag(Some(" 1 ")));
        assert!(default_off_flag(Some("ON")));
        assert!(default_on_flag(None));
        assert!(!default_on_flag(Some("off")));
    }

    #[test]
    fn slots_are_found_by_index() {
        let (a, b) = (recording(1), recording(2));
        let slots = vec![(1, a.clone()), (4, b.clone())];
        assert!(slot_at(&slots, 0).is_none());
        assert!(Arc::ptr_eq(slot_at(&slots, 1).unwrap(), &a));
        assert!(Arc::ptr_eq(slot_at(&slots, 4).unwrap(), &b));
        assert!(slot_at(&slots, 5).is_none());
    }
}
