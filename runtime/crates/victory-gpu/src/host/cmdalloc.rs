//! Command allocators that host lists share (`VICTORY_SHARED_ALLOCATORS`,
//! on unless `0`).
//!
//! **Why.** Every host list had a command allocator of its own, and its
//! prelude another, kept for as long as the list lived, in the pool of idle
//! lists too. A D3D12 allocator keeps the memory it ever grew to after a
//! reset, and the AMD driver's is write-combined memory of the PC, counted
//! by nothing of ours: the owner's run of 2026-11-27 had 1,459 host lists,
//! "the rest" of the private bytes at 13.2 GB, and 16.2 GB of the census's
//! host private memory write-combined (about 9 MB per host list, two
//! allocators each, the largest list each of them ever recorded).
//!
//! **How.** A list takes an allocator when it is opened (made or reset) and
//! has it to itself while it records (D3D12: one recording list per
//! allocator); when it is closed the allocator records the next list that
//! opens. Each list recorded on an allocator holds a [`Use`] of it until
//! the list's submission has run (the host list is reset or dropped then,
//! the rule a list's own allocator followed: nothing reset it earlier). An
//! allocator that recorded [`most_lists`] lists, or about [`most_calls`]
//! calls, is retired: it takes no more and is reset when the last of its
//! lists has run, then kept for reuse ([`spare_most`] at most); one that
//! recorded many more calls than that is let go instead, so that no
//! allocator keeps a peak it reached once. The memory held is then about
//! the commands of the lists in flight, not the largest list each of a
//! thousand allocators ever saw.
//!
//! **The spares.** Retirements come in bursts (a frame's lists finish
//! together) and so do the lists that open: with 24 spares the run of
//! 2026-11-30 15:58 made about 80 allocators a second and let as many go,
//! nineteen in twenty of them because the spares were full. How many are kept
//! is `VICTORY_ALLOCATOR_SPARES` (24; `auto`: [`auto_most`]). Every ten
//! seconds a line says what the pool did ("command allocator pool"), with
//! what making, resetting and destroying allocators cost.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

/// Whether host lists share allocators (on unless `VICTORY_SHARED_ALLOCATORS=0`).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SHARED_ALLOCATORS").is_none_or(|v| v != "0"))
}

fn knob(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|&v| v > 0).unwrap_or(default)
}

/// Lists an allocator records before it is retired (`VICTORY_ALLOCATOR_LISTS`, 16).
pub(crate) fn most_lists() -> u64 {
    static N: OnceLock<u64> = OnceLock::new();
    *N.get_or_init(|| knob("VICTORY_ALLOCATOR_LISTS", 16))
}

/// Calls an allocator records before it is retired (`VICTORY_ALLOCATOR_CALLS`, 24,576).
pub(crate) fn most_calls() -> u64 {
    static N: OnceLock<u64> = OnceLock::new();
    *N.get_or_init(|| knob("VICTORY_ALLOCATOR_CALLS", 24_576))
}

/// Reset allocators kept for the next list, unless asked otherwise.
const SPARE_DEFAULT: usize = 24;
/// The most `auto` keeps.
const SPARE_AUTO_MOST: usize = 128;
/// What `auto` changes its most by, each time.
const SPARE_AUTO_STEP: usize = 8;

/// `VICTORY_ALLOCATOR_SPARES`: a number (1 to 1024), or `auto`.
fn spares_asked() -> (usize, bool) {
    static ASKED: OnceLock<(usize, bool)> = OnceLock::new();
    *ASKED.get_or_init(|| match std::env::var("VICTORY_ALLOCATOR_SPARES").ok().as_deref().map(str::trim) {
        Some("auto") => (SPARE_DEFAULT, true),
        Some(v) => (v.parse::<usize>().ok().filter(|&n| n > 0).map_or(SPARE_DEFAULT, |n| n.min(1024)), false),
        None => (SPARE_DEFAULT, false),
    })
}

/// The most of `auto` now.
static AUTO_MOST: AtomicU64 = AtomicU64::new(SPARE_DEFAULT as u64);

/// Reset allocators kept for the next list at most, now
/// (`VICTORY_ALLOCATOR_SPARES`; with `VICTORY_AB` naming it, the default in
/// the phases it is off).
pub(crate) fn spare_most() -> usize {
    #[cfg(feature = "diagnostics")]
    if crate::ab::pick("VICTORY_ALLOCATOR_SPARES") == Some(false) {
        return SPARE_DEFAULT;
    }
    match spares_asked() {
        (_, true) => AUTO_MOST.load(Relaxed) as usize,
        (n, false) => n,
    }
}

/// What one ten-second window of the pool saw, for [`auto_most`].
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Window {
    /// Allocators made for want of a spare, let go for want of room.
    pub(crate) made: u64,
    pub(crate) full: u64,
    /// The fewest spares a take left.
    pub(crate) low: u64,
    /// The PC is short of memory now, or the spares were trimmed for it
    /// lately ([`TRIM_QUIET_MS`]).
    pub(crate) pressured: bool,
    /// The calls the spares' last cycles recorded, and the most allowed
    /// before growing ([`retained_most`]).
    pub(crate) retained: u64,
    pub(crate) retained_most: u64,
}

/// `auto`'s most after window `w`: back to the default while the PC is
/// short of memory (and for a while after a trim for it, so that it does not
/// grow back at once); +8 when allocators were both made for want of a spare
/// and let go for want of room and what the spares hold is under its most;
/// -8 when none was let go for room and at least 8 spares were never taken;
/// between 24 and 128.
pub(crate) fn auto_most(most: usize, w: Window) -> usize {
    if w.pressured {
        SPARE_DEFAULT
    } else if w.made > 0 && w.full > 0 && w.retained < w.retained_most {
        (most + SPARE_AUTO_STEP).min(SPARE_AUTO_MOST)
    } else if w.full == 0 && w.low >= SPARE_AUTO_STEP as u64 {
        most.saturating_sub(SPARE_AUTO_STEP).max(SPARE_DEFAULT)
    } else {
        most
    }
}

/// What the spares may hold, in calls their last cycles recorded, before
/// `auto` grows: 64 full cycles (the run of 2026-11-30 17:03 held at most
/// 110,697 with 96 spares).
fn retained_most() -> u64 {
    most_calls().saturating_mul(64)
}

/// After a trim for memory, `auto` does not grow for this long.
const TRIM_QUIET_MS: u64 = 30_000;
/// When the spares were last trimmed for memory (`coarse_ms`).
static TRIMMED_AT: AtomicU64 = AtomicU64::new(0);

/// What making, resetting and destroying allocators took: microseconds and
/// times, each (destroying: the allocator's last reference let go).
pub(crate) static COSTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
const CREATE: usize = 0;
const RESET: usize = 2;
const DESTROY: usize = 4;

fn cost(which: usize, began: std::time::Instant) {
    COSTS[which].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
    COSTS[which + 1].fetch_add(1, Relaxed);
}

/// `Reset`, timed.
fn reset(allocator: &ID3D12CommandAllocator) -> windows::core::Result<()> {
    let began = std::time::Instant::now();
    // SAFETY: the callers': no list recorded on it runs or records.
    let r = unsafe { allocator.Reset() };
    cost(RESET, began);
    r
}

/// Allocators let go, timed: their last references.
fn destroy(gone: Vec<SpareAllocator>) {
    let began = std::time::Instant::now();
    let n = gone.len() as u64;
    drop(gone);
    if n > 0 {
        COSTS[DESTROY].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        COSTS[DESTROY + 1].fetch_add(n, Relaxed);
    }
}

/// What one allocator's cycle (from one reset to the next) did, and what
/// becomes of it when its last list has run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Cycle {
    pub(crate) lists: u64,
    pub(crate) calls: u64,
}

/// Whether an allocator that recorded `cycle` takes no more lists.
pub(crate) fn retires(cycle: Cycle, most_lists: u64, most_calls: u64) -> bool {
    cycle.lists >= most_lists || cycle.calls >= most_calls
}

/// What is done with a retired allocator whose lists have all run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum After {
    /// Reset and kept for reuse.
    Keep,
    /// Let go: it grew far past what a cycle should hold (a D3D12 allocator
    /// keeps its peak), or enough are kept already.
    LetGo,
}

/// [`After`] for an allocator that recorded `cycle`, with `spare` kept now.
pub(crate) fn after(cycle: Cycle, most_calls: u64, spare: usize, spare_most: usize) -> After {
    if cycle.calls > most_calls.saturating_mul(4) || spare >= spare_most { After::LetGo } else { After::Keep }
}

struct Inner {
    /// Lists recorded (or recording) on it whose run is not over.
    outstanding: u32,
    /// A list records on it now.
    recording: bool,
    retired: bool,
    cycle: Cycle,
}

/// An allocator lists share.
pub(crate) struct Shared {
    allocator: std::mem::ManuallyDrop<ID3D12CommandAllocator>,
    inner: Mutex<Inner>,
    /// Given to the spares (another reference lives on there).
    kept: AtomicBool,
}

impl Shared {
    fn new(allocator: ID3D12CommandAllocator) -> Arc<Shared> {
        COUNTS[ALIVE].fetch_add(1, Relaxed);
        Arc::new(Shared {
            allocator: std::mem::ManuallyDrop::new(allocator),
            inner: Mutex::new(Inner { outstanding: 0, recording: false, retired: false, cycle: Cycle::default() }),
            kept: AtomicBool::new(false),
        })
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        COUNTS[ALIVE].fetch_sub(1, Relaxed);
        // SAFETY: taken once, here, and not used after.
        let allocator = unsafe { std::mem::ManuallyDrop::take(&mut self.allocator) };
        if self.kept.load(Relaxed) {
            drop(allocator);
        } else {
            // Its last reference: the allocator is destroyed now.
            let began = std::time::Instant::now();
            drop(allocator);
            cost(DESTROY, began);
        }
    }
}

// SAFETY: a free-threaded D3D12 object behind a lock.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Allocators that take a list now (not retired, none recording on them).
static OPEN: Mutex<Vec<Arc<Shared>>> = Mutex::new(Vec::new());
/// Reset allocators nobody uses.
static SPARE: Mutex<Vec<SpareAllocator>> = Mutex::new(Vec::new());

/// A spare, and the calls its last cycle recorded (what it may hold on to:
/// a D3D12 allocator keeps its peak).
struct SpareAllocator(ID3D12CommandAllocator, u64);
// SAFETY: a free-threaded D3D12 object nobody uses.
unsafe impl Send for SpareAllocator {}

/// Counters: allocators alive, made since the start, retired ones whose lists
/// still run, let go grown too large, reset for reuse, lists recorded.
pub(crate) static COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
pub(crate) const ALIVE: usize = 0;
pub(crate) const MADE: usize = 1;
pub(crate) const DRAINING: usize = 2;
pub(crate) const LET_GO: usize = 3;
pub(crate) const RESETS: usize = 4;
pub(crate) const LISTS: usize = 5;

/// One list recorded on a shared allocator: alive until the list's run is
/// over (its host list reset or dropped).
pub(crate) struct Use {
    shared: Arc<Shared>,
    recording: AtomicBool,
}

impl Use {
    pub(crate) fn allocator(&self) -> &ID3D12CommandAllocator {
        &self.shared.allocator
    }

    /// The list closed after `calls` calls: the allocator takes the next
    /// list, or is retired.
    pub(crate) fn closed(&self, calls: u64) {
        if !self.recording.swap(false, Relaxed) {
            return;
        }
        let open = {
            let mut inner = held(&self.shared.inner);
            inner.recording = false;
            inner.cycle.lists += 1;
            inner.cycle.calls += calls;
            if retires(inner.cycle, most_lists(), most_calls()) {
                inner.retired = true;
                COUNTS[DRAINING].fetch_add(1, Relaxed);
                false
            } else {
                true
            }
        };
        COUNTS[LISTS].fetch_add(1, Relaxed);
        if open {
            held(&OPEN).push(self.shared.clone());
        }
    }
}

impl Drop for Use {
    fn drop(&mut self) {
        let still_recording = self.recording.load(Relaxed);
        let mut inner = held(&self.shared.inner);
        inner.outstanding = inner.outstanding.saturating_sub(1);
        if still_recording {
            // Dropped open (a list let go before it was closed): it is in
            // no line of open allocators, so it drains as a retired one.
            inner.recording = false;
            if !inner.retired {
                inner.retired = true;
                COUNTS[DRAINING].fetch_add(1, Relaxed);
            }
        }
        if inner.outstanding > 0 {
            return;
        }
        // Every list recorded on it has run.
        let cycle = std::mem::take(&mut inner.cycle);
        if !inner.retired {
            // In the line of open ones (or about to be taken from it, which
            // waits for this lock): reset where it is.
            // (No list recorded on it runs or records.)
            match reset(&self.shared.allocator) {
                Ok(()) => {
                    COUNTS[RESETS].fetch_add(1, Relaxed);
                }
                Err(e) => {
                    // Not reset: it takes no other list. Retired, the line
                    // of open ones passes it by ([`begin`]) and lets it go;
                    // its lists have all run, so nothing on the card uses it.
                    inner.retired = true;
                    let_go(RESET_FAILED);
                    reset_failed(&e);
                }
            }
            return;
        }
        COUNTS[DRAINING].fetch_sub(1, Relaxed);
        drop(inner);
        let most = spare_most();
        // (A statement of its own: a guard in the match's expression would
        // be held through the arms, which take the lock again.)
        let spare = held(&SPARE).len();
        let why = match after(cycle, most_calls(), spare, most) {
            After::LetGo if cycle.calls > most_calls().saturating_mul(4) => GROWN,
            After::LetGo => SPARES_FULL,
            // (As above.)
            After::Keep => match reset(&self.shared.allocator) {
                Ok(()) => {
                    COUNTS[RESETS].fetch_add(1, Relaxed);
                    // Room is looked at again under the lock it is taken in:
                    // two retirements at once may both have seen one place.
                    let mut spares = held(&SPARE);
                    if spares.len() < most {
                        self.shared.kept.store(true, Relaxed);
                        spares.push(SpareAllocator((*self.shared.allocator).clone(), cycle.calls));
                        SPARE_CALLS.fetch_add(cycle.calls, Relaxed);
                        let n = spares.len() as u64;
                        drop(spares);
                        WINDOW[HIGH].fetch_max(n, Relaxed);
                        report();
                        return;
                    }
                    SPARES_FULL
                }
                Err(e) => {
                    reset_failed(&e);
                    RESET_FAILED
                }
            },
        };
        let_go(why);
        report();
        // (The `Shared` goes with its last `Arc`; a kept allocator lives on
        // in the spares.)
    }
}

/// One allocator let go, for `why` ([`LET_GO_WHY`]).
fn let_go(why: usize) {
    COUNTS[LET_GO].fetch_add(1, Relaxed);
    LET_GO_WHY[why].fetch_add(1, Relaxed);
    if why == SPARES_FULL {
        WINDOW[FULL].fetch_add(1, Relaxed);
    }
}

/// A reset that failed: said (the first few).
fn reset_failed(e: &windows::core::Error) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Relaxed) < 8 {
        tracing::warn!(error = %e, "a command allocator's reset failed: let go, not used again");
    }
}

/// An allocator for a list that opens now, to itself until [`Use::closed`].
pub(crate) fn begin(device: &ID3D12Device) -> windows::core::Result<Use> {
    let shared = loop {
        let taken = held(&OPEN).pop();
        let Some(shared) = taken else { break None };
        let mut inner = held(&shared.inner);
        // (Only open ones are in the line; one retired since is passed by.)
        if inner.retired || inner.recording {
            continue;
        }
        inner.recording = true;
        inner.outstanding += 1;
        drop(inner);
        break Some(shared);
    };
    let shared = match shared {
        Some(shared) => shared,
        None => {
            let taken = {
                let mut spares = held(&SPARE);
                let taken = spares.pop();
                WINDOW[LOW].fetch_min(spares.len() as u64, Relaxed);
                taken
            };
            let allocator = match taken {
                Some(SpareAllocator(a, calls)) => {
                    SPARE_CALLS.fetch_sub(calls, Relaxed);
                    WINDOW[TOOK].fetch_add(1, Relaxed);
                    a
                }
                None => {
                    let began = std::time::Instant::now();
                    // SAFETY: plain object creation.
                    let a: ID3D12CommandAllocator = unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)? };
                    cost(CREATE, began);
                    COUNTS[MADE].fetch_add(1, Relaxed);
                    WINDOW[MADE_NEW].fetch_add(1, Relaxed);
                    a
                }
            };
            let shared = Shared::new(allocator);
            {
                let mut inner = held(&shared.inner);
                inner.recording = true;
                inner.outstanding = 1;
            }
            shared
        }
    };
    Ok(Use { shared, recording: AtomicBool::new(true) })
}

/// For the memory line: allocators alive, of them open (taking lists),
/// retired and draining, spare; made since the start, let go for their
/// size, lists recorded.
///
/// Each lock is taken in a statement of its own: a guard made in an
/// expression lives to the end of the statement, and this was one array
/// expression that took `SPARE`, then `OPEN`, then `SPARE` again, waiting
/// for itself for ever while it held both. Every list opened after that
/// waited for `OPEN` in [`begin`]: the owner's run of 2026-11-27 hung at
/// the loading screen until the title's watchdog ended it (0xC0000005 at
/// its deliberate write to address 0).
pub(crate) fn census() -> [u64; 7] {
    let spare = held(&SPARE).len() as u64;
    let open = held(&OPEN).len() as u64;
    [
        COUNTS[ALIVE].load(Relaxed) + spare,
        open,
        COUNTS[DRAINING].load(Relaxed),
        spare,
        COUNTS[MADE].load(Relaxed),
        COUNTS[LET_GO].load(Relaxed),
        COUNTS[LISTS].load(Relaxed),
    ]
}

/// Allocators let go since the start, by why: grown far past a cycle, the
/// spares full, trimmed when the PC was short of memory, a reset that failed,
/// spares past a lower most of `auto`.
pub(crate) static LET_GO_WHY: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
pub(crate) const GROWN: usize = 0;
pub(crate) const SPARES_FULL: usize = 1;
pub(crate) const TRIMMED: usize = 2;
pub(crate) const RESET_FAILED: usize = 3;
pub(crate) const SHRUNK: usize = 4;

/// The calls the spares' last cycles recorded, in all: what they may hold on
/// to, in calls (a D3D12 allocator's bytes are not told).
pub(crate) static SPARE_CALLS: AtomicU64 = AtomicU64::new(0);

/// Since the last pool line: allocators made for want of a spare, spares
/// taken, let go for want of room, the fewest spares left by a take, the
/// most kept.
static WINDOW: [AtomicU64; 5] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(u64::MAX),
    AtomicU64::new(0),
];
const MADE_NEW: usize = 0;
const TOOK: usize = 1;
const FULL: usize = 2;
const LOW: usize = 3;
const HIGH: usize = 4;
/// When the last pool line was said (`coarse_ms`).
static SAID_AT: AtomicU64 = AtomicU64::new(0);

/// Every ten seconds: what the pool did, and `auto`'s most adjusted.
fn report() {
    let now = crate::host::coarse_ms();
    let last = SAID_AT.load(Relaxed);
    if now.saturating_sub(last) < 10_000 || SAID_AT.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let [made, took, full] = [MADE_NEW, TOOK, FULL].map(|i| WINDOW[i].swap(0, Relaxed));
    let low = WINDOW[LOW].swap(u64::MAX, Relaxed);
    let high = WINDOW[HIGH].swap(0, Relaxed);
    if last == 0 {
        return;
    }
    let (_, auto) = spares_asked();
    let most = spare_most();
    let pressured = crate::residency::pressured() || now < TRIMMED_AT.load(Relaxed).saturating_add(TRIM_QUIET_MS);
    if auto {
        let retained = SPARE_CALLS.load(Relaxed);
        let next = auto_most(most, Window { made, full, low, pressured, retained, retained_most: retained_most() });
        AUTO_MOST.store(next as u64, Relaxed);
        // A lower most lets the spares past it go now, not as they would
        // have been taken.
        let past: Vec<SpareAllocator> = {
            let mut spares = held(&SPARE);
            let keep = spares.len().min(next);
            spares.split_off(keep)
        };
        if !past.is_empty() {
            COUNTS[LET_GO].fetch_add(past.len() as u64, Relaxed);
            LET_GO_WHY[SHRUNK].fetch_add(past.len() as u64, Relaxed);
            SPARE_CALLS.fetch_sub(past.iter().map(|s| s.1).sum::<u64>(), Relaxed);
            destroy(past);
        }
    }
    let spare = held(&SPARE).len();
    let us = |i: usize| COSTS[i].swap(0, Relaxed);
    let [create_us, create_n, reset_us, reset_n, destroy_us, destroy_n] = [0, 1, 2, 3, 4, 5].map(us);
    tracing::info!(
        create_us,
        create_n,
        reset_us,
        reset_n,
        destroy_us,
        destroy_n,
        pressured,
        let_go_shrunk = LET_GO_WHY[SHRUNK].load(Relaxed),
        made_for_want_of_a_spare = made,
        spares_taken = took,
        let_go_spares_full = full,
        fewest_spares = if low == u64::MAX { -1 } else { low as i64 },
        most_spares = high,
        spares_now = spare,
        spare_most = most,
        auto,
        next_most = spare_most(),
        spare_calls = SPARE_CALLS.load(Relaxed),
        let_go_grown = LET_GO_WHY[GROWN].load(Relaxed),
        let_go_reset_failed = LET_GO_WHY[RESET_FAILED].load(Relaxed),
        "command allocator pool in the last 10 s (VICTORY_ALLOCATOR_SPARES; let go grown and reset failed: since the start)"
    );
}

/// When the PC is short of memory: the spare allocators go (and `auto`
/// starts again from the default).
pub(crate) fn trim_spares() {
    let gone = std::mem::take(&mut *held(&SPARE));
    TRIMMED_AT.store(crate::host::coarse_ms(), Relaxed);
    COUNTS[LET_GO].fetch_add(gone.len() as u64, Relaxed);
    LET_GO_WHY[TRIMMED].fetch_add(gone.len() as u64, Relaxed);
    SPARE_CALLS.fetch_sub(gone.iter().map(|s| s.1).sum::<u64>(), Relaxed);
    AUTO_MOST.store(SPARE_DEFAULT as u64, Relaxed);
    destroy(gone);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The census takes each lock once and lets it go: it returns (it used
    /// to wait for itself on `SPARE`), and a list can open after it.
    #[test]
    fn the_census_returns_and_leaves_the_locks_free() {
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let counts = census();
            done.send(counts).unwrap();
        });
        let counts = finished
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the census did not return (a lock taken twice)");
        assert_eq!(counts[3], held(&SPARE).len() as u64);
        // Neither lock is left held.
        assert!(OPEN.try_lock().is_ok());
        assert!(SPARE.try_lock().is_ok());
    }

    #[test]
    fn allocators_retire_by_lists_or_calls() {
        assert!(!retires(Cycle { lists: 15, calls: 100 }, 16, 24_576));
        assert!(retires(Cycle { lists: 16, calls: 100 }, 16, 24_576));
        assert!(retires(Cycle { lists: 1, calls: 24_576 }, 16, 24_576));
        assert!(!retires(Cycle::default(), 16, 24_576));
    }

    #[test]
    fn auto_grows_with_churn_and_shrinks_when_the_spares_stay_unused() {
        let w = |made, full, low| Window { made, full, low, pressured: false, retained: 0, retained_most: 100 };
        // Made for want of a spare and let go for want of room: more.
        assert_eq!(auto_most(24, w(5, 5, 0)), 32);
        assert_eq!(auto_most(SPARE_AUTO_MOST - 4, w(5, 5, 0)), SPARE_AUTO_MOST);
        // Only one of the two: as it is.
        assert_eq!(auto_most(48, w(5, 0, 0)), 48);
        assert_eq!(auto_most(48, w(0, 5, 20)), 48);
        // None let go and at least 8 never taken: fewer, not below 24.
        assert_eq!(auto_most(48, w(0, 0, 8)), 40);
        assert_eq!(auto_most(28, w(0, 0, 30)), SPARE_DEFAULT);
        assert_eq!(auto_most(48, w(0, 0, 7)), 48);
    }

    #[test]
    fn auto_stays_down_under_pressure_and_when_the_spares_hold_much() {
        let churn = Window { made: 50, full: 50, low: 0, pressured: false, retained: 0, retained_most: 1000 };
        // Short of memory (or trimmed for it lately): the default, whatever
        // the churn.
        assert_eq!(auto_most(96, Window { pressured: true, ..churn }), SPARE_DEFAULT);
        // What the spares hold at its most: no more growth.
        assert_eq!(auto_most(64, Window { retained: 1000, ..churn }), 64);
        assert_eq!(auto_most(64, Window { retained: 999, ..churn }), 72);
    }

    #[test]
    fn grown_allocators_are_let_go_and_spares_are_bounded() {
        assert_eq!(after(Cycle { lists: 16, calls: 20_000 }, 24_576, 0, 24), After::Keep);
        // Four times what a cycle should hold: a peak it would keep.
        assert_eq!(after(Cycle { lists: 2, calls: 24_576 * 4 + 1 }, 24_576, 0, 24), After::LetGo);
        assert_eq!(after(Cycle { lists: 16, calls: 1 }, 24_576, 24, 24), After::LetGo);
    }

    /// On the host: lists share allocators, one recording at a time; an
    /// allocator is reset only when every list recorded on it has run, and
    /// a retired one is used again after that.
    #[test]
    fn lists_share_allocators_and_reset_them_when_all_ran() {
        let Some(host) = crate::host::host() else { return };
        let device = &host.device;
        let a = begin(device).unwrap();
        // A second list while the first records: another allocator.
        let b = begin(device).unwrap();
        assert_ne!(a.allocator().as_raw_ptr(), b.allocator().as_raw_ptr());
        a.closed(10);
        // The first is open again: the next list records on it.
        let c = begin(device).unwrap();
        assert_eq!(c.allocator().as_raw_ptr(), a.allocator().as_raw_ptr());
        assert_eq!(held(&a.shared.inner).outstanding, 2);
        c.closed(10);
        drop(a);
        assert_eq!(held(&c.shared.inner).outstanding, 1);
        drop(c);
        assert_eq!(held(&b.shared.inner).outstanding, 1);
        b.closed(most_calls());
        assert!(held(&b.shared.inner).retired);
        drop(b);
    }

    trait Raw {
        fn as_raw_ptr(&self) -> usize;
    }
    impl Raw for ID3D12CommandAllocator {
        fn as_raw_ptr(&self) -> usize {
            windows::core::Interface::as_raw(self) as usize
        }
    }
}
