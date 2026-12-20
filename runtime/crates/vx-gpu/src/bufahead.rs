//! Host copies of title buffers made ahead of the draws that bind them
//! (`VICTORYX_BUFFER_AHEAD`).
//!
//! A buffer view's host copy is made at the first bind that needs it
//! (`crate::shadow::find`): on a recording thread, in the middle of a
//! frame, with the kernel calls and the first upload the making costs. At
//! area changes many new buffers are bound in the same few frames, and
//! those makings land on the recording threads all at once. The title
//! writes a buffer view's record before it draws with it (a device call:
//! `crate::descriptor::host`'s `make_from`, which leaves buffer views to
//! their first bind). From that write on the range is known, so a worker of
//! its own, below the recording threads' priority, can find (and so make)
//! the copy before the draw comes.
//!
//! The copy made ahead is the copy the draw would make: `find` is the same
//! call, and what it gives for an address is the same whichever thread
//! asks first. Its bytes are the title's at the making; what the title
//! writes after that is brought up to date at the submission that reads
//! the copy, as for any copy made earlier in the frame (the copies' write
//! watch). So the picture is the same. What it costs: memory for copies of
//! ranges never drawn (bounded below, and let go as any idle copy is) and a
//! thread that takes the copies' locks while the recording threads may.
//!
//! - `0` (default): nothing is noted, nothing runs.
//! - `report`: the writes are noted and the binds' makings timed, nothing
//!   is made ahead; the log says how many of the slow makings a worker
//!   would have had time for (the share to expect from `1`).
//! - `1`: a worker makes the copies ahead, within [`FRAME_BYTES`] and
//!   [`FRAME_ITEMS`] a frame and [`IDLE_BYTES`] made but not bound yet.
//!   Both are charged with the copy made ([`charge`]), which can be far
//!   larger than the range noted (a constant view's 64 KiB finds the copy
//!   of its whole title buffer). A range is started only if its whole
//!   title buffer fits what is left of the frame's bytes (one larger than
//!   them is left to its draw); a copy larger than its buffer (a 4 MiB
//!   window outside buffers, a heap's shared copy) can pass the limit by
//!   that one copy, the copy the draw would have made anyway.
//!
//! Ported from larp-more-better/larp-more-better 2f3d9c9
//! (`crates/larp-gpu/src/bufahead.rs`, GPL-3.0-or-later), written anew: its
//! limits and counts; the hook is in our `make_from` and makings.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};

use crate::shadow::Shadow;

/// What `VICTORYX_BUFFER_AHEAD` says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Off,
    Report,
    On,
}

/// The mode from the variable's value (unset or unknown: off).
fn mode_of(word: Option<&str>) -> Mode {
    match word {
        Some("1" | "on") => Mode::On,
        Some("report") => Mode::Report,
        _ => Mode::Off,
    }
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let word = vx_core::switch::word("VICTORYX_BUFFER_AHEAD", &["0", "off", "report", "1", "on"]);
        let mode = mode_of(word.map(str::to_ascii_lowercase).as_deref());
        if mode != Mode::Off {
            tracing::info!(
                ?mode,
                "VICTORYX_BUFFER_AHEAD: buffer views the title writes are noted{}; at most {} MB and {} copies a frame, \
                 {} MB made and not bound yet",
                if mode == Mode::On { " and their host copies made ahead on a worker" } else { " (report only)" },
                FRAME_BYTES >> 20,
                FRAME_ITEMS,
                IDLE_BYTES >> 20,
            );
        }
        mode
    })
}

/// Whether the writes of buffer views are noted at all.
#[inline]
pub(crate) fn on() -> bool {
    mode() != Mode::Off
}

/// Bytes of copies the worker makes in one frame, at most.
const FRAME_BYTES: u64 = 32 << 20;
/// Copies the worker makes in one frame, at most.
const FRAME_ITEMS: u64 = 32;
/// Bytes of copies made ahead that no bind has found yet, at most: past it
/// the worker makes none until binds find them or they go.
const IDLE_BYTES: u64 = 128 << 20;
/// A range noted again within this time is not handed again (the title
/// writes the same views every frame).
const REHAND: Duration = Duration::from_secs(2);
/// Ranges waiting for the worker, at most; past it a write is dropped.
const QUEUE_MOST: usize = 4096;
/// Noted ranges kept, at most; past it the notes start again.
const NOTED_MOST: usize = 32_768;
/// Copies made ahead and never found are forgotten after this many frames
/// (they live on as any idle copy does).
const AGE_FRAMES: u64 = 300;
/// A bind's making slower than this is counted as slow.
const SLOW: Duration = Duration::from_millis(1);
/// A slow making whose range was noted this long before would have been
/// covered: the worker had time for it.
const LEAD: Duration = Duration::from_millis(5);
/// Between two reports in the log.
const REPORT_MS: u64 = 30_000;

/// The counts, from the start.
#[derive(Clone, Copy)]
enum C {
    /// Ranges noted at the title's writes, and their bytes.
    Handed,
    HandedBytes,
    /// Writes dropped for a full queue.
    QueueFull,
    /// Times the notes started again ([`NOTED_MOST`]).
    NotesCleared,
    /// Copies the worker made, their bytes and time.
    Made,
    MadeBytes,
    MadeNs,
    /// Ranges the worker found a copy for already.
    Found,
    /// Ranges with no copy to make (not title memory, refused).
    NoCopy,
    /// Ranges skipped for the frame's or the idle limit.
    PastFrame,
    PastIdle,
    /// Copies made ahead that a bind found: the makings it saved.
    HitAtBind,
    /// Copies made ahead let go, or forgotten, before any bind.
    GoneUnbound,
    AgedUnbound,
    /// Makings at binds slower than [`SLOW`], and their time.
    Slow,
    SlowNs,
    /// Of those: noted at least [`LEAD`] before (time to make it ahead).
    SlowCovered,
    /// Of those: never noted (made by a bind of a view not written since).
    SlowUnnoted,
    /// With the worker on: the worker had not got to it yet, or skipped it.
    SlowNotYet,
    SlowSkipped,
    End,
}
const COUNTS: usize = C::End as usize;
static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

#[inline]
fn add(c: C, n: u64) {
    COUNT[c as usize].fetch_add(n, Relaxed);
}

/// What became of a noted range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Queued,
    Making,
    /// Made by the worker, or found made already.
    Done,
    NoCopy,
    Skipped,
}

struct Note {
    end: u64,
    at: Instant,
    state: State,
}

/// Noted ranges by start.
static NOTED: Mutex<BTreeMap<u64, Note>> = Mutex::new(BTreeMap::new());

/// A copy the worker made, until a bind finds it.
struct Ahead {
    copy: Weak<Shadow>,
    bytes: u64,
    frame: u64,
}
/// By the copy's address.
static AHEAD: Mutex<Option<HashMap<usize, Ahead>>> = Mutex::new(None);
/// Bytes of [`AHEAD`].
static UNBOUND: AtomicU64 = AtomicU64::new(0);

static QUEUE: Mutex<VecDeque<(u64, u64)>> = Mutex::new(VecDeque::new());
static WAKE: Condvar = Condvar::new();

thread_local! {
    /// On the worker's thread.
    static WORKER: Cell<bool> = const { Cell::new(false) };
    /// A copy was made on this thread since the flag was last cleared
    /// ([`creating`]).
    static MADE: Cell<bool> = const { Cell::new(false) };
}

/// `crate::shadow` is about to make a host copy on this thread: the worker
/// tells a copy it made from one it found.
#[inline]
pub(crate) fn creating() {
    MADE.set(true);
}

/// The title wrote a buffer view of `[address, address + len)` (the range
/// its host copy is found by). Noted; with the worker on, handed to it.
pub(crate) fn written(address: u64, len: u64) {
    if address == 0 || len == 0 || !on() {
        return;
    }
    let now = Instant::now();
    if !note(&mut NOTED.lock(), address, len, now) {
        return;
    }
    add(C::Handed, 1);
    add(C::HandedBytes, len);
    report_now_and_then();
    if mode() != Mode::On {
        return;
    }
    start_worker();
    {
        let mut queue = QUEUE.lock();
        if queue.len() >= QUEUE_MOST {
            add(C::QueueFull, 1);
            return;
        }
        queue.push_back((address, len));
    }
    WAKE.notify_one();
}

/// Notes `[address, address + len)` at `now` unless it was noted within
/// [`REHAND`]; whether it is to be handed.
fn note(noted: &mut BTreeMap<u64, Note>, address: u64, len: u64, now: Instant) -> bool {
    let end = address.saturating_add(len);
    if let Some(n) = noted.get(&address)
        && n.end == end
        && now.saturating_duration_since(n.at) < REHAND
    {
        return false;
    }
    if noted.len() >= NOTED_MOST {
        noted.clear();
        add(C::NotesCleared, 1);
    }
    noted.insert(address, Note { end, at: now, state: State::Queued });
    true
}

fn set_state(address: u64, state: State) {
    if let Some(n) = NOTED.lock().get_mut(&address) {
        n.state = state;
    }
}

fn start_worker() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        if let Err(e) = std::thread::Builder::new().name("vx-bufahead".into()).spawn(worker) {
            tracing::warn!(error = %e, "VICTORYX_BUFFER_AHEAD: the worker did not start; nothing is made ahead");
        }
    });
}

/// What a frame lets the worker make.
#[derive(Default)]
struct Budget {
    frame: u64,
    bytes: u64,
    items: u64,
}

impl Budget {
    /// Whether `len` more bytes fit the frame `frame` (a new frame starts
    /// the budget again).
    fn fits(&mut self, frame: u64, len: u64) -> bool {
        if frame != self.frame {
            *self = Budget { frame, ..Default::default() };
        }
        self.items < FRAME_ITEMS && self.bytes.saturating_add(len) <= FRAME_BYTES
    }

    fn spend(&mut self, len: u64) {
        self.bytes = self.bytes.saturating_add(len);
        self.items += 1;
    }
}

fn worker() {
    WORKER.set(true);
    // Below the recording threads, whose binds would make the copy anyway.
    // SAFETY: the pseudo handle of the calling thread.
    unsafe {
        let _ = windows_sys::Win32::System::Threading::SetThreadPriority(
            windows_sys::Win32::System::Threading::GetCurrentThread(),
            windows_sys::Win32::System::Threading::THREAD_PRIORITY_BELOW_NORMAL,
        );
    }
    let mut budget = Budget::default();
    loop {
        let (address, len) = {
            let mut queue = QUEUE.lock();
            loop {
                if let Some(next) = queue.pop_front() {
                    break next;
                }
                let _ = WAKE.wait_for(&mut queue, Duration::from_millis(500));
            }
        };
        let frame = crate::frame::current();
        age(frame);
        // The copy `find` makes is of the whole title buffer holding the
        // range: one larger than a frame's bytes is left to its draw.
        let whole = crate::shadow::extent(address).map_or(len, |(_, bytes)| charge(len, bytes));
        if whole > FRAME_BYTES || !budget.fits(frame, whole) {
            add(C::PastFrame, 1);
            set_state(address, State::Skipped);
            continue;
        }
        if UNBOUND.load(Relaxed).saturating_add(whole) > IDLE_BYTES {
            add(C::PastIdle, 1);
            set_state(address, State::Skipped);
            continue;
        }
        set_state(address, State::Making);
        MADE.set(false);
        let began = Instant::now();
        let copy = crate::shadow::find(address, len);
        let ns = began.elapsed().as_nanos() as u64;
        let Some(copy) = copy else {
            add(C::NoCopy, 1);
            set_state(address, State::NoCopy);
            continue;
        };
        if MADE.get() {
            let bytes = charge(len, copy.span().1);
            add(C::Made, 1);
            add(C::MadeBytes, bytes);
            add(C::MadeNs, ns);
            budget.spend(bytes);
            UNBOUND.fetch_add(bytes, Relaxed);
            AHEAD
                .lock()
                .get_or_insert_with(HashMap::new)
                .insert(Arc::as_ptr(&copy) as usize, Ahead { copy: Arc::downgrade(&copy), bytes, frame });
        } else {
            add(C::Found, 1);
        }
        set_state(address, State::Done);
    }
}

/// The bytes a making ahead of `asked` bytes is charged against the frame's
/// and the unbound limits, its copy being `copy` bytes of title memory
/// (`Shadow::span`): the copy's, which is what the making cost in memory
/// and upload. `find` copies the innermost title buffer holding the range
/// whole, or a 4 MiB window outside buffers, so a small constant view's
/// range can make a copy of hundreds of MB; charged with the range alone,
/// the limits would let a frame make GBs. Never less than the range asked.
/// (A copy fed in a heap's shared copy is charged whole too: the limits
/// then only hold the worker back sooner.)
fn charge(asked: u64, copy: u64) -> u64 {
    asked.max(copy)
}

/// Forgets the copies made ahead that went, or that no bind found for
/// [`AGE_FRAMES`] frames: they no longer count against [`IDLE_BYTES`].
fn age(frame: u64) {
    let mut ahead = AHEAD.lock();
    let Some(map) = ahead.as_mut() else { return };
    map.retain(|_, a| {
        let gone = a.copy.strong_count() == 0;
        let old = frame.saturating_sub(a.frame) > AGE_FRAMES;
        if gone || old {
            add(if gone { C::GoneUnbound } else { C::AgedUnbound }, 1);
            unbound_less(a.bytes);
            return false;
        }
        true
    });
}

fn unbound_less(bytes: u64) {
    let _ = UNBOUND.fetch_update(Relaxed, Relaxed, |n| Some(n.saturating_sub(bytes)));
}

/// Before a view's making looks for its host copy: the time, on any thread
/// but the worker, while the writes are noted.
#[inline]
pub(crate) fn find_begin() -> Option<Instant> {
    (on() && !WORKER.get()).then(Instant::now)
}

/// After it, with the copy found (its address; 0 none) for `[address,
/// address + len)`: a copy made ahead counted as found, a slow making
/// counted by how long before its range was noted.
pub(crate) fn find_end(began: Option<Instant>, address: u64, len: u64, copy: usize) {
    let Some(began) = began else { return };
    let took = began.elapsed();
    if copy != 0
        && let Some(a) = AHEAD.lock().as_mut().and_then(|m| m.remove(&copy))
    {
        add(C::HitAtBind, 1);
        unbound_less(a.bytes);
    }
    if took < SLOW {
        return;
    }
    add(C::Slow, 1);
    add(C::SlowNs, took.as_nanos() as u64);
    let noted = NOTED
        .lock()
        .range(..=address)
        .next_back()
        .filter(|(_, n)| n.end > address)
        .map(|(&start, n)| (start, n.end, n.at, n.state));
    let Some((start, end, at, state)) = noted else {
        add(C::SlowUnnoted, 1);
        return;
    };
    if began.saturating_duration_since(at) >= LEAD {
        add(C::SlowCovered, 1);
    }
    if mode() != Mode::On || (start, end) != (address, address.saturating_add(len)) {
        return;
    }
    match state {
        State::Queued | State::Making => add(C::SlowNotYet, 1),
        State::Skipped => add(C::SlowSkipped, 1),
        State::Done | State::NoCopy => {}
    }
}

/// The counts in the log every [`REPORT_MS`], from a noting thread.
fn report_now_and_then() {
    static NEXT: AtomicU64 = AtomicU64::new(REPORT_MS);
    let now = crate::host::now_ms();
    let next = NEXT.load(Relaxed);
    if now < next || NEXT.compare_exchange(next, now + REPORT_MS, Relaxed, Relaxed).is_err() {
        return;
    }
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].load(Relaxed));
    let n = |c_: C| c[c_ as usize];
    let ms = |c_: C| c[c_ as usize] as f64 / 1e6;
    tracing::info!(
        "VICTORYX_BUFFER_AHEAD ({:?}), from the start: {} ranges noted ({:.0} MB), {} dropped for a full queue; \
         made ahead {} ({:.0} MB, {:.0} ms), found made {}, none to make {}, skipped {} for the frame's limit and {} \
         for the unbound limit; found at a bind {}, let go unbound {}, forgotten unbound {}, {:.0} MB unbound now; \
         binds' makings over 1 ms: {} ({:.0} ms), of them noted 5 ms or more before {}, never noted {}, \
         the worker not there yet {}, skipped {}",
        mode(),
        n(C::Handed),
        n(C::HandedBytes) as f64 / 1e6,
        n(C::QueueFull),
        n(C::Made),
        n(C::MadeBytes) as f64 / 1e6,
        ms(C::MadeNs),
        n(C::Found),
        n(C::NoCopy),
        n(C::PastFrame),
        n(C::PastIdle),
        n(C::HitAtBind),
        n(C::GoneUnbound),
        n(C::AgedUnbound),
        UNBOUND.load(Relaxed) as f64 / 1e6,
        n(C::Slow),
        ms(C::SlowNs),
        n(C::SlowCovered),
        n(C::SlowUnnoted),
        n(C::SlowNotYet),
        n(C::SlowSkipped),
    );
    if n(C::NotesCleared) > 0 {
        tracing::info!(times = n(C::NotesCleared), "VICTORYX_BUFFER_AHEAD: the notes started again (full)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_words_and_the_default() {
        assert_eq!(mode_of(None), Mode::Off);
        assert_eq!(mode_of(Some("0")), Mode::Off);
        assert_eq!(mode_of(Some("off")), Mode::Off);
        assert_eq!(mode_of(Some("report")), Mode::Report);
        assert_eq!(mode_of(Some("1")), Mode::On);
        assert_eq!(mode_of(Some("on")), Mode::On);
    }

    #[test]
    fn a_range_is_handed_again_only_after_the_rehand_time_or_changed() {
        let mut noted = BTreeMap::new();
        let t = Instant::now();
        assert!(note(&mut noted, 0x1000, 0x100, t));
        assert!(!note(&mut noted, 0x1000, 0x100, t + Duration::from_millis(1999)));
        // Another length at the same start: another view, handed.
        assert!(note(&mut noted, 0x1000, 0x200, t + Duration::from_millis(10)));
        assert!(!note(&mut noted, 0x1000, 0x200, t + Duration::from_millis(20)));
        assert!(note(&mut noted, 0x1000, 0x200, t + Duration::from_millis(10) + REHAND));
    }

    #[test]
    fn the_notes_start_again_when_full() {
        let mut noted = BTreeMap::new();
        let t = Instant::now();
        for i in 0..NOTED_MOST as u64 {
            assert!(note(&mut noted, 0x1_0000 + i * 0x100, 0x100, t));
        }
        assert_eq!(noted.len(), NOTED_MOST);
        assert!(note(&mut noted, 0x10, 0x10, t));
        assert_eq!(noted.len(), 1);
    }

    #[test]
    fn a_frame_budget_caps_bytes_and_copies_and_starts_again() {
        let mut b = Budget::default();
        assert!(b.fits(1, FRAME_BYTES));
        b.spend(FRAME_BYTES);
        assert!(!b.fits(1, 1));
        // The next frame.
        assert!(b.fits(2, 1));
        for _ in 0..FRAME_ITEMS {
            assert!(b.fits(2, 1));
            b.spend(1);
        }
        assert!(!b.fits(2, 1));
        assert!(b.fits(3, 1));
    }

    #[test]
    fn a_making_is_charged_with_its_copy_not_the_range_asked() {
        // A constant view's 64 KiB in a 256 MiB title buffer: the copy.
        assert_eq!(charge(64 << 10, 256 << 20), 256 << 20);
        // A window outside buffers: 4 MiB.
        assert_eq!(charge(256, 4 << 20), 4 << 20);
        // Never less than asked.
        assert_eq!(charge(0x2000, 0x1000), 0x2000);
        // Charged, one such copy closes the frame and the unbound room.
        let mut b = Budget::default();
        assert!(b.fits(1, 64 << 10));
        b.spend(charge(64 << 10, 256 << 20));
        assert!(!b.fits(1, 256));
        assert!(charge(64 << 10, 256 << 20) > IDLE_BYTES);
    }

    #[test]
    fn unbound_bytes_never_go_below_zero() {
        // (The process's count: only this test and the worker move it, and
        // no worker runs in tests.)
        let before = UNBOUND.load(Relaxed);
        unbound_less(before + 10);
        assert_eq!(UNBOUND.load(Relaxed), 0);
    }
}
