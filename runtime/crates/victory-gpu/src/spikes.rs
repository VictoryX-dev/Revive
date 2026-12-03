//! Long frames, in every build (`VICTORY_SPIKES`; on, `0`: off).
//!
//! The 5 s lines give averages a frame, and an average cannot say what one
//! frame of 700 ms was made of: in the run of 2026-11-28 01:48 34 of 60
//! windows of 5 s had a frame over 100 ms, and the window with the longest
//! (1,162 ms) had its settles, its landing and its first binds at the run's
//! usual levels. So the main waits and our own work on the threads the
//! title's frame stands behind are added up between two of the title's
//! presents, and when the time between them is over three times the median
//! of the last [`RING`] (and over 100 ms) one line says what that time held:
//! the largest of them, each with how often and the longest one, and what
//! the longest was for.
//!
//! Each place adds what it waited or worked with a few relaxed atomic adds
//! and no allocation; the sums are taken and cleared at every present. What
//! two threads did at once is in both sums, so the parts may add up to more
//! than the frame. A wait is counted in the frame it ends in.

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock, TryLockError};
use std::time::Instant;

/// What is added up, one place each in the sums.
pub(crate) mod k {
    // The thread that submits (ours with `VICTORY_ASYNC_SUBMIT`) waits for
    // flights to land, by why (the settle causes, `host.rs` `WHY_` 2..=10).
    pub(crate) const SETTLE: usize = 0;
    // The thread that lands flights (`VICTORY_RELAY`).
    pub(crate) const LAND_FETCH: usize = 9;
    pub(crate) const LAND_MERGE: usize = 10;
    pub(crate) const TEXBACK: usize = 11;
    pub(crate) const LAND_READBACKS: usize = 12;
    pub(crate) const LAND_TOLD: usize = 13;
    // Pipelines.
    pub(crate) const PIPE_WAIT: usize = 14;
    pub(crate) const PIPE_CREATE: usize = 15;
    pub(crate) const PIPE_BUILD: usize = 16;
    pub(crate) const PIPE_ASKED: usize = 17;
    // Textures.
    pub(crate) const TEX_REFRESH: usize = 18;
    pub(crate) const TEX_AHEAD: usize = 19;
    // Memory.
    pub(crate) const MEM_MAPPED: usize = 20;
    pub(crate) const MEM_RESIDENT: usize = 21;
    pub(crate) const MAP_CHANGE: usize = 22;
    pub(crate) const MAP_READ: usize = 23;
    pub(crate) const GUARD: usize = 24;
    // Locks, counted only when taken by another thread.
    pub(crate) const LOCK_SUBMISSION: usize = 25;
    pub(crate) const LOCK_LINE: usize = 26;
    pub(crate) const LOCK_CARD_WORK: usize = 27;
    pub(crate) const LOCK_TICKETS: usize = 28;
    // The title's threads in our waits.
    pub(crate) const TITLE_PRESENT: usize = 29;
    pub(crate) const TITLE_ROOM: usize = 30;
    pub(crate) const FENCE_EVENT: usize = 31;
    // The host's present.
    pub(crate) const HOST_PRESENT: usize = 32;
    // Added for the mapping lock's stall (run 2026-11-28 02:33).
    pub(crate) const LOCK_GUARDS: usize = 33;
    pub(crate) const TEXBACK_READ: usize = 34;
    pub(crate) const TEXBACK_WRITE: usize = 35;
    pub(crate) const LAND_BURY: usize = 36;
    // A change of mapping from within (run 2026-11-28 03:41): how long it
    // held the mapping, how much of that its thread was on the CPU, the
    // system calls in it (on all the threads that make them), our own part,
    // and the views it took away and mapped again.
    pub(crate) const MAP_HELD: usize = 37;
    pub(crate) const MAP_HELD_CPU: usize = 38;
    pub(crate) const REMAP_UNMAP: usize = 39;
    pub(crate) const REMAP_MAP: usize = 40;
    pub(crate) const REMAP_SPLIT: usize = 41;
    pub(crate) const REMAP_COMMIT: usize = 42;
    pub(crate) const REMAP_OURS: usize = 43;
    pub(crate) const REMAP_VIEWS: usize = 44;
    pub(crate) const REMAP_AGAIN: usize = 45;
    pub(crate) const REMAP_BYTES: usize = 46;
    // A texture copied back, the part with the mapping held.
    pub(crate) const TEXBACK_HELD_CPU: usize = 47;
    pub(crate) const TEXBACK_COPY: usize = 48;
    // What else takes the address space's locks while changes of mapping
    // wait inside Windows (run 2026-11-28 04:28: their thread on the CPU
    // for 5-10 % of what they held, a change 6 us in some windows and 300 us
    // in others): the guards' protection changes, the write watch's kernel
    // askings, working-set trims; and the views alive, the page faults, the
    // changes that changed nothing.
    pub(crate) const PROTECT: usize = 49;
    pub(crate) const ASK: usize = 50;
    pub(crate) const TRIM: usize = 51;
    pub(crate) const ALIVE: usize = 52;
    pub(crate) const FAULTS: usize = 53;
    pub(crate) const NOOP: usize = 54;
    pub(crate) const NOOP_SKIPPED: usize = 55;
    // Pages changed a page at a time (`XMemMapPhysicalPagesScatter`, the
    // GPU's page-mapping copies), and of them the runs of consecutive pages
    // at consecutive addresses that could be one view each.
    pub(crate) const PAGE_OPS: usize = 56;
    pub(crate) const PAGE_RUNS: usize = 57;
    // Pages the title unmapped, and of them those it mapped back at the
    // same address, the same page, within a second: what an unmapping left
    // for later would have saved two system calls each for.
    pub(crate) const UNMAPPED_PAGES: usize = 58;
    pub(crate) const BACK_AGAIN: usize = 59;
    // Our part of a change of mapping ([`REMAP_OURS`]) by step (run of
    // 2026-11-30 16:11: 135 of a 208 ms frame's 146 ms of changes was ours):
    // the texture read-backs told (every ticket looked at, and how many),
    // placed textures' descriptors told, the views forgotten, what was in
    // place let go, the guards' blocks looked through and opened.
    pub(crate) const OURS_TEXBACK: usize = 60;
    pub(crate) const OURS_PLACED: usize = 61;
    pub(crate) const OURS_VIEWS: usize = 62;
    pub(crate) const OURS_FREEING: usize = 63;
    pub(crate) const OURS_GUARDS: usize = 64;
    pub(crate) const OURS_TICKETS: usize = 65;
    // In "what was in place let go" (run of 2026-11-30 17:09: nearly all of
    // ours, the thread on the CPU for 5 % of it): looking under the
    // windows' and the buffers' read locks, taking them out under the write
    // locks, and the changes that found anything in place.
    pub(crate) const FREE_LOOSE_LOOK: usize = 66;
    pub(crate) const FREE_LOOSE_TAKE: usize = 67;
    pub(crate) const FREE_BUFFERS_LOOK: usize = 68;
    pub(crate) const FREE_BUFFERS_TAKE: usize = 69;
    pub(crate) const FREE_FOUND: usize = 70;
    // The windows' and the buffers' write locks, held: by whom (where it was
    // taken), so that the readers' waits above have a name.
    pub(crate) const LOOSE_HELD: usize = 71;
    pub(crate) const BUFFERS_HELD: usize = 72;
    pub(crate) const COUNT: usize = 73;
}

/// What the two numbers kept with the longest of a kind say.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Detail {
    Nothing,
    /// A settle: what read title memory (the high byte, [`read`]) and
    /// where; the flights in the air when it began.
    Settle,
    /// An address and a length.
    Range,
    /// An address.
    At,
    /// A fence and the value asked for.
    Fence,
    /// Where a lock was taken (a `&'static Location`, [`site`]).
    Holder,
    /// A pipeline key's first 16 hex digits.
    Key,
    /// The place in our code that made the memory (a `Location`).
    Site,
    /// Flights landed together, and things of the line in all.
    Flights,
    /// A change of mapping: the kinds of reads holding when it began to
    /// wait (a bit each, `watch::reader`) and its length (from bit 8); where.
    Remap,
    /// A read in place: its kind (`watch::reader`) and the kinds holding
    /// (from bit 8); the changes of mapping waiting when it began to.
    MapRead,
    /// The guards' lock: 1 if taken alone, 0 shared.
    Guards,
    /// A change of mapping held: the bytes of its first range (the number
    /// of ranges from bit 48), where it began.
    Held,
}

/// How a kind is said.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Unit {
    /// By time, among the largest.
    Ms,
    /// As a count (`also: ...`).
    Count,
    /// As bytes (`also: ...`): what is added is bytes, not microseconds.
    Bytes,
    /// The most of what is added (a count of things alive).
    Most,
}

struct Kind {
    label: &'static str,
    detail: Detail,
    unit: Unit,
    /// Said in the 5 s line of changes of mapping ([`summary`]).
    mapping: bool,
    /// Said in a long frame's line too.
    frame: bool,
}

const fn kind(label: &'static str, detail: Detail) -> Kind {
    Kind { label, detail, unit: Unit::Ms, mapping: false, frame: true }
}

/// [`kind`] of the 5 s line of changes of mapping.
const fn mapping(label: &'static str, detail: Detail, unit: Unit) -> Kind {
    Kind { label, detail, unit, mapping: true, frame: true }
}

/// [`mapping`] said in the 5 s line alone.
const fn five_s(label: &'static str, unit: Unit) -> Kind {
    Kind { label, detail: Detail::Nothing, unit, mapping: true, frame: false }
}

static KINDS: [Kind; k::COUNT] = [
    kind("settles for a synchronous submission, a present or the sweep", Detail::Settle),
    kind("settles once the card had run them (helper thread)", Detail::Settle),
    kind("settles for a memory value", Detail::Settle),
    kind("settles for title memory changed under shader writes", Detail::Settle),
    kind("settles for title memory read", Detail::Settle),
    kind("settles for a step of ours", Detail::Settle),
    kind("settles for lists in the air", Detail::Settle),
    kind("settles for bottom-of-pipe writes", Detail::Settle),
    kind("settles for a blocking fence wait", Detail::Settle),
    kind("landing: waiting for the fetch of card copies' pieces", Detail::Flights),
    kind("landing: what shaders wrote merged into title memory", Detail::Flights),
    kind("textures copied back into title memory", Detail::Range),
    kind("landing: the flights' other read-backs and lists", Detail::Flights),
    kind("landing: bottom-of-pipe writes, fence signals and the rest", Detail::Flights),
    kind("first uses that waited for their host pipeline", Detail::Key),
    kind("the title's pipeline creations", Detail::Nothing),
    kind("host pipelines made or loaded by the workers", Detail::Key),
    Kind { label: "first uses of pipelines not made yet", detail: Detail::Nothing, unit: Unit::Count, mapping: false, frame: true },
    kind("texture refreshes (all threads)", Detail::Range),
    kind("lists that waited for a texture uploaded ahead", Detail::Nothing),
    kind("new card memory waited for until it is mapped", Detail::Site),
    kind("new memory made resident", Detail::Site),
    mapping("changes of title memory's mappings that waited for reads under way", Detail::Remap, Unit::Ms),
    mapping("reads of title memory that waited for a change of its mappings", Detail::MapRead, Unit::Ms),
    kind("write faults on guarded title memory", Detail::At),
    kind("the submission lock, held by another thread", Detail::Nothing),
    kind("the lock of the line of flights, held by another thread", Detail::Nothing),
    kind("the lock of the card's compare work, held by another thread", Detail::Nothing),
    kind("the lock of texture read-backs, held by another thread", Detail::Nothing),
    kind("the title's presents that waited for ours to send the one before", Detail::Nothing),
    kind("the title's submissions that waited for room in the line", Detail::Nothing),
    kind("the title's fence events, from asking until set", Detail::Fence),
    kind("the host's Present (frame generation's pacing in it)", Detail::Nothing),
    mapping("the guards' lock, held by another thread", Detail::Guards, Unit::Ms),
    kind("textures copied back: title memory read and tiled, the mapping not held", Detail::Range),
    mapping("textures copied back: the mapping held (title memory read again and written)", Detail::Range, Unit::Ms),
    // (With `VICTORY_REAPER`, on by default, only their hand-off to its thread.)
    kind("landing: objects let go behind the flights, or handed to the reaper (after the title was told)", Detail::Flights),
    mapping("changes of title memory's mappings, holding it", Detail::Held, Unit::Ms),
    mapping("of the changes' holding, their thread on the CPU", Detail::Nothing, Unit::Ms),
    mapping("in changes: views unmapped (UnmapViewOfFile2, all threads)", Detail::Nothing, Unit::Ms),
    mapping("in changes: views mapped (MapViewOfFile3, all threads)", Detail::Nothing, Unit::Ms),
    mapping("in changes: placeholders cut (VirtualFree, all threads)", Detail::Nothing, Unit::Ms),
    mapping("in changes: pages committed (VirtualAlloc)", Detail::Nothing, Unit::Ms),
    mapping("in changes: ours (guards, copies and views told)", Detail::Nothing, Unit::Ms),
    mapping("views taken away by changes", Detail::Nothing, Unit::Count),
    mapping("views mapped again around what changed", Detail::Nothing, Unit::Count),
    mapping("bytes of the views taken away", Detail::Nothing, Unit::Bytes),
    mapping("of the copies back's holding, their thread on the CPU", Detail::Nothing, Unit::Ms),
    mapping("textures copied back: the write itself (copy_into_title)", Detail::Range, Unit::Ms),
    mapping("the guards' protection changes (VirtualProtect, all threads)", Detail::Nothing, Unit::Ms),
    mapping("kernel askings about title memory (GetWriteWatch, NtQueryVirtualMemory, all threads)", Detail::Nothing, Unit::Ms),
    mapping("working-set trims of title memory (VirtualUnlock)", Detail::Nothing, Unit::Ms),
    five_s("views of title memory alive", Unit::Most),
    five_s("page faults of the process", Unit::Count),
    five_s("changes of mapping that changed nothing (the same pages there already, or nothing to unmap)", Unit::Count),
    five_s("of them left out (VICTORY_MAP_SKIP_SAME=1)", Unit::Count),
    five_s("pages changed a page at a time (scatter, the GPU's page-mapping copies)", Unit::Count),
    five_s("runs of them, consecutive pages at consecutive addresses", Unit::Count),
    five_s("pages the title unmapped", Unit::Count),
    five_s("pages it mapped back where they were within a second (the same page at the same address)", Unit::Count),
    mapping("in ours: texture read-backs told", Detail::Nothing, Unit::Ms),
    mapping("in ours: placed textures' descriptors told", Detail::Nothing, Unit::Ms),
    mapping("in ours: views forgotten", Detail::Nothing, Unit::Ms),
    mapping("in ours: what was in place let go", Detail::Nothing, Unit::Ms),
    mapping("in ours: the guards' blocks looked through and opened (their lock's waits in it)", Detail::Nothing, Unit::Ms),
    five_s("texture read-back tickets looked at by changes", Unit::Count),
    mapping("in let go: looked for under the windows' read lock (its waits in it)", Detail::Nothing, Unit::Ms),
    mapping("in let go: taken out under the windows' write lock (its waits in it)", Detail::Nothing, Unit::Ms),
    mapping("in let go: looked for under the buffers' read lock (its waits in it)", Detail::Nothing, Unit::Ms),
    mapping("in let go: taken out under the buffers' write lock (its waits in it)", Detail::Nothing, Unit::Ms),
    five_s("changes that found something in place to let go", Unit::Count),
    mapping("the windows' write lock held (the longest: where it was taken)", Detail::Holder, Unit::Ms),
    mapping("the buffers' write lock held (the longest: where it was taken)", Detail::Holder, Unit::Ms),
];

/// Microseconds, times, the longest, and the two numbers of the longest.
static US: [AtomicU64; k::COUNT] = [const { AtomicU64::new(0) }; k::COUNT];
static TIMES: [AtomicU64; k::COUNT] = [const { AtomicU64::new(0) }; k::COUNT];
static LONGEST: [AtomicU64; k::COUNT] = [const { AtomicU64::new(0) }; k::COUNT];
static WHAT: [[AtomicU64; 2]; k::COUNT] = [const { [const { AtomicU64::new(0) }; 2] }; k::COUNT];

/// The same since the last 5 s line ([`summary`]), for the kinds it says.
static US_5S: [AtomicU64; k::COUNT] = [const { AtomicU64::new(0) }; k::COUNT];
static TIMES_5S: [AtomicU64; k::COUNT] = [const { AtomicU64::new(0) }; k::COUNT];
static LONGEST_5S: [AtomicU64; k::COUNT] = [const { AtomicU64::new(0) }; k::COUNT];
static WHAT_5S: [[AtomicU64; 2]; k::COUNT] = [const { [const { AtomicU64::new(0) }; 2] }; k::COUNT];

/// Whether the recorder is on (`VICTORY_SPIKES`: unset or anything but `0`).
#[inline]
pub(crate) fn on() -> bool {
    // 0: not asked yet, 1: on, 2: off.
    static ON: AtomicU8 = AtomicU8::new(0);
    match ON.load(Relaxed) {
        1 => true,
        2 => false,
        _ => {
            let on = std::env::var_os("VICTORY_SPIKES").is_none_or(|v| v != "0");
            ON.store(if on { 1 } else { 2 }, Relaxed);
            on
        }
    }
}

/// When a timed thing begins, if the recorder is on (no clock read if not).
#[inline]
pub(crate) fn now() -> Option<Instant> {
    on().then(Instant::now)
}

/// `us` of kind `k`; `what` (called only if this may be the longest of the
/// frame) the two numbers that say what it was for.
#[inline]
pub(crate) fn add_with(k: usize, us: u64, what: impl FnOnce() -> (u64, u64)) {
    if !on() || k >= k::COUNT {
        return;
    }
    US[k].fetch_add(us, Relaxed);
    TIMES[k].fetch_add(1, Relaxed);
    // (Two threads at once may leave the numbers of the other: a few words
    // of a diagnostic line, not worth a lock.)
    let mut said = None;
    if us >= LONGEST[k].load(Relaxed) && LONGEST[k].fetch_max(us, Relaxed) <= us {
        let (a, b) = what();
        said = Some((a, b));
        WHAT[k][0].store(a, Relaxed);
        WHAT[k][1].store(b, Relaxed);
    }
    if KINDS[k].mapping {
        US_5S[k].fetch_add(us, Relaxed);
        TIMES_5S[k].fetch_add(1, Relaxed);
        if us >= LONGEST_5S[k].load(Relaxed) && LONGEST_5S[k].fetch_max(us, Relaxed) <= us {
            let (a, b) = said.unwrap_or_else(|| (WHAT[k][0].load(Relaxed), WHAT[k][1].load(Relaxed)));
            WHAT_5S[k][0].store(a, Relaxed);
            WHAT_5S[k][1].store(b, Relaxed);
        }
    }
}

/// When the thread's time on the CPU is counted from (µs), if on.
#[inline]
pub(crate) fn cpu_now() -> Option<u64> {
    if on() { thread_cpu_us() } else { None }
}

/// The thread's time on the CPU since [`cpu_now`], as kind `k`.
#[inline]
pub(crate) fn cpu_since(k: usize, began: Option<u64>) {
    if let (Some(began), Some(now)) = (began, thread_cpu_us()) {
        add(k, now.saturating_sub(began));
    }
}

/// This thread's time on the CPU in µs: its cycles (`QueryThreadCycleTime`,
/// which counts at the processor's constant rate) over that rate, measured
/// once against the clock.
#[cfg(windows)]
fn thread_cpu_us() -> Option<u64> {
    use windows_sys::Win32::System::Threading::GetCurrentThread;
    #[link(name = "kernel32", kind = "raw-dylib")]
    unsafe extern "system" {
        /// The cycles the thread has run (`WindowsProgramming`, a feature
        /// the crate does not take for this one call).
        fn QueryThreadCycleTime(thread: *mut std::ffi::c_void, cycles: *mut u64) -> i32;
    }
    static PER_US: OnceLock<f64> = OnceLock::new();
    let per_us = *PER_US.get_or_init(|| {
        #[cfg(target_arch = "x86_64")]
        {
            // SAFETY: reads the time-stamp counter.
            let (t0, c0) = (Instant::now(), unsafe { core::arch::x86_64::_rdtsc() });
            while t0.elapsed().as_micros() < 2000 {
                std::hint::spin_loop();
            }
            // SAFETY: as above.
            let c1 = unsafe { core::arch::x86_64::_rdtsc() };
            (c1 - c0) as f64 / t0.elapsed().as_micros() as f64
        }
        #[cfg(not(target_arch = "x86_64"))]
        0.0
    });
    let mut cycles = 0u64;
    // SAFETY: this thread's own handle and a plain out value.
    (per_us > 0.0 && unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut cycles) } != 0).then(|| (cycles as f64 / per_us) as u64)
}

#[cfg(not(windows))]
fn thread_cpu_us() -> Option<u64> {
    None
}

/// A step of a change of mapping made by `victory-hle` (`xmem.rs`): 0
/// unmapping a view, 1 mapping one, 2 cutting a placeholder, 3 committing.
pub fn remap_step(step: u8, began: Option<Instant>) {
    let k = match step {
        0 => k::REMAP_UNMAP,
        1 => k::REMAP_MAP,
        2 => k::REMAP_SPLIT,
        _ => k::REMAP_COMMIT,
    };
    since(k, began, || (0, 0));
}

/// A change of mapping took `gone` views (of `bytes` in all) away and
/// mapped `again` of them again in part (`xmem.rs` `unmap`).
pub fn remap_views(gone: u64, bytes: u64, again: u64) {
    if !on() {
        return;
    }
    count(k::REMAP_VIEWS, gone);
    count(k::REMAP_AGAIN, again);
    add_with(k::REMAP_BYTES, bytes, || (0, 0));
}

/// When a step of a change of mapping begins, if the recorder is on.
pub fn remap_clock() -> Option<Instant> {
    now()
}

/// Views of title memory alive (`xmem.rs`), at a change of mapping.
pub fn remap_alive(views: usize) {
    add(k::ALIVE, views as u64);
}

/// A change of mapping that would change nothing; `skipped`: left out.
pub fn remap_noop(skipped: bool) {
    count(k::NOOP, 1);
    if skipped {
        count(k::NOOP_SKIPPED, 1);
    }
}

/// A group of `pages` changed a page at a time that holds `runs` runs of
/// consecutive pages at consecutive addresses (`xmem.rs`).
pub fn remap_runs(pages: usize, runs: usize) {
    count(k::PAGE_OPS, pages as u64);
    count(k::PAGE_RUNS, runs as u64);
}

/// `unmapped` pages unmapped by the title, `back` mapped back where they
/// were within a second (`xmem.rs`).
pub fn remap_back(unmapped: u64, back: u64) {
    count(k::UNMAPPED_PAGES, unmapped);
    count(k::BACK_AGAIN, back);
}

/// A working-set trim of title memory (`VirtualUnlock`) began at `began`.
pub fn title_trimmed(began: Option<Instant>) {
    since(k::TRIM, began, || (0, 0));
}

/// [`add_with`] without anything to say.
#[inline]
pub(crate) fn add(k: usize, us: u64) {
    add_with(k, us, || (0, 0));
}

/// [`add_with`] of the time since `began` (from [`now`]).
#[inline]
pub(crate) fn since(k: usize, began: Option<Instant>, what: impl FnOnce() -> (u64, u64)) {
    if let Some(began) = began {
        add_with(k, began.elapsed().as_micros() as u64, what);
    }
}

/// `n` more of a kind said as a count.
#[inline]
pub(crate) fn count(k: usize, n: u64) {
    if on() && k < k::COUNT {
        TIMES[k].fetch_add(n, Relaxed);
        if KINDS[k].mapping {
            TIMES_5S[k].fetch_add(n, Relaxed);
        }
    }
}

/// Times from here until it is dropped as kind `k`.
pub(crate) struct Timer(usize, Option<Instant>);

impl Drop for Timer {
    fn drop(&mut self) {
        since(self.0, self.1, || (0, 0));
    }
}

#[inline]
pub(crate) fn timer(k: usize) -> Timer {
    Timer(k, now())
}

impl Timer {
    /// A timer of kind `k` begun at `began` (from [`now`]).
    pub(crate) fn at(k: usize, began: Option<Instant>) -> Timer {
        Timer(k, began)
    }
}

/// `m` locked; the wait counted as kind `k` only if another thread held it
/// (the lock is tried first, which costs what locking costs). As the
/// callers did, a lock poisoned by a panic is taken as it is.
#[inline]
pub(crate) fn lock<T>(m: &Mutex<T>, k: usize) -> MutexGuard<'_, T> {
    match m.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => {
            let began = now();
            let _stall = crate::stall::enter(crate::stall::what::LOCK, k as u64, 0);
            let guard = m.lock().unwrap_or_else(|e| e.into_inner());
            since(k, began, || (0, 0));
            guard
        }
    }
}

/// Who holds a read of title memory in place (`watch::Reading`), by kind, for the
/// spike line: a change of mapping that waits names the kinds holding it up.
pub(crate) mod reader {
    /// Anything not named below (a landing's put through a view of ours, a
    /// put beside the guards, a caller of the public functions).
    pub(crate) const OTHER: usize = 0;
    /// A texture copied back into title memory (`crate::texback::land`).
    pub(crate) const TEXBACK: usize = 1;
    /// A texture to be copied back, looked up as a list records
    /// (`crate::texback::Target::new`).
    pub(crate) const TEXBACK_TARGET: usize = 2;
    /// A texture's refresh reading title memory in place.
    pub(crate) const TEXTURE: usize = 3;
    pub(crate) const COUNT: usize = 4;
    pub(crate) const NAMES: [&str; COUNT] =
        ["another read", "a texture copied back", "a texture to copy back looked up", "a texture's refresh"];
}

/// What read title memory, for a settle's first number (its high byte).
pub(crate) mod read {
    pub(crate) const COPY_SOURCE: u64 = 1;
    pub(crate) const COPY_DESTINATION: u64 = 2;
    pub(crate) const FILL: u64 = 3;
    pub(crate) const TEXTURE: u64 = 4;
    pub(crate) const PLACED: u64 = 5;
    pub(crate) const PLACED_WRITES: u64 = 6;
    pub(crate) const CARD_COPY: u64 = 7;
    pub(crate) const SIZES: u64 = 8;
    pub(crate) const STEP: u64 = 9;
    pub(crate) const VALUE: u64 = 10;
}

thread_local! {
    /// What the next settle of this thread is for ([`read`], the address).
    static READ: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
}

/// The thread's next settle for title memory read is for a read of kind
/// `what` ([`read`]) at `at`.
#[inline]
pub(crate) fn reading(what: u64, at: usize) {
    if on() {
        READ.set((what, at as u64));
    }
}

/// What [`reading`] said last on this thread, as a settle's first number.
pub(crate) fn read_said() -> u64 {
    let (what, at) = READ.replace((0, 0));
    what << 56 | at & ((1 << 56) - 1)
}

/// A pipeline key as a number: its first 16 hex digits.
pub(crate) fn key_number(key: &str) -> u64 {
    key.get(..16.min(key.len())).and_then(|h| u64::from_str_radix(h, 16).ok()).unwrap_or(0)
}

/// How many intervals the median is taken of.
const RING: usize = 32;

/// Spikes are judged from this many intervals on.
const JUDGED_FROM: usize = 8;

/// At most one line in this many microseconds.
const LINE_EVERY_US: u64 = 1_000_000;

struct State {
    /// The last present (µs since [`epoch`]), 0 before the first.
    last: u64,
    ring: [u32; RING],
    filled: usize,
    at: usize,
    /// The page faults counted at the last present.
    faults: u64,
    /// The last line said, and the long frames since that were not said.
    said: u64,
    unsaid: u64,
    unsaid_longest: u64,
}

static STATE: Mutex<State> = Mutex::new(State {
    last: 0,
    ring: [0; RING],
    filled: 0,
    at: 0,
    faults: 0,
    said: 0,
    unsaid: 0,
    unsaid_longest: 0,
});

fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

fn parse_detail_threshold(value: &str) -> Option<u64> {
    value.trim().parse::<u64>().ok().filter(|&ms| ms > 0)?.checked_mul(1_000)
}

fn detail_threshold() -> Option<u64> {
    static THRESHOLD: OnceLock<Option<u64>> = OnceLock::new();
    *THRESHOLD.get_or_init(|| {
        let value = std::env::var("VICTORY_SPIKE_MS").ok()?;
        let threshold = parse_detail_threshold(&value);
        if threshold.is_none() {
            tracing::warn!(%value, "VICTORY_SPIKE_MS expects positive whole milliseconds; using the automatic threshold");
        }
        threshold
    })
}

/// A fixed threshold is useful when the slow frames themselves set the median.
fn is_spike(interval: u64, median: u64, fixed: Option<u64>) -> bool {
    interval > fixed.unwrap_or_else(|| median.saturating_mul(3).max(100_000))
}

/// The median of `ring`'s first `filled`.
fn median(ring: &[u32; RING], filled: usize) -> u64 {
    let mut sorted = *ring;
    let part = &mut sorted[..filled.min(RING)];
    if part.is_empty() {
        return 0;
    }
    let mid = part.len() / 2;
    u64::from(*part.select_nth_unstable(mid).1)
}

/// One kind's sums for a frame, taken (and cleared).
#[derive(Clone, Copy, Default)]
struct Taken {
    us: u64,
    times: u64,
    longest: u64,
    what: [u64; 2],
}

fn take(k: usize) -> Taken {
    Taken {
        us: US[k].swap(0, Relaxed),
        times: TIMES[k].swap(0, Relaxed),
        longest: LONGEST[k].swap(0, Relaxed),
        what: [WHAT[k][0].load(Relaxed), WHAT[k][1].load(Relaxed)],
    }
}

/// The title presents: the frame since its present before is judged, and
/// the sums start again. Called at the start of the title's present.
pub(crate) fn presented() {
    if !on() {
        return;
    }
    let now = epoch().elapsed().as_micros() as u64 + 1;
    let mut taken = [Taken::default(); k::COUNT];
    for (k, t) in taken.iter_mut().enumerate() {
        *t = take(k);
    }
    let faults = page_faults();
    summary(now);
    let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let (last, faults_before) = (s.last, s.faults);
    if last != 0 {
        TIMES_5S[k::FAULTS].fetch_add(faults.saturating_sub(faults_before), Relaxed);
    }
    s.last = now;
    s.faults = faults;
    let threshold = detail_threshold();
    if last == 0 {
        if let Some(us) = threshold {
            tracing::info!(threshold_ms = us / 1_000, "long frames are logged at a fixed threshold (VICTORY_SPIKE_MS), at most one a second");
        } else {
            tracing::info!(
                "long frames are logged (VICTORY_SPIKES=0: not): a frame over three times the median of the last {RING} and over 100 ms \
                 gets a line of what its time held, at most one a second"
            );
        }
        return;
    }
    let interval = now - last;
    let median = median(&s.ring, s.filled);
    let judged = s.filled >= JUDGED_FROM;
    let at = s.at;
    s.ring[at] = interval.min(u64::from(u32::MAX)) as u32;
    s.at = (at + 1) % RING;
    s.filled = (s.filled + 1).min(RING);
    if !judged || !is_spike(interval, median, threshold) {
        return;
    }
    if s.said != 0 && now < s.said + LINE_EVERY_US {
        s.unsaid += 1;
        s.unsaid_longest = s.unsaid_longest.max(interval);
        return;
    }
    let (unsaid, unsaid_longest) = (s.unsaid, s.unsaid_longest);
    s.said = now;
    s.unsaid = 0;
    s.unsaid_longest = 0;
    drop(s);
    let line = describe(interval, median, &taken, faults.saturating_sub(faults_before), (unsaid, unsaid_longest));
    tracing::info!("{line}");
}

/// Every 5 s (µs since [`epoch`] `now`), a line of the changes of title
/// memory's mappings and what waited for them, if any did.
fn summary(now: u64) {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let last = LAST.load(Relaxed);
    if last == 0 {
        LAST.store(now, Relaxed);
        return;
    }
    if now < last + 5_000_000 || LAST.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let mut taken = [Taken::default(); k::COUNT];
    for (k, t) in taken.iter_mut().enumerate().filter(|(k, _)| KINDS[*k].mapping) {
        *t = Taken {
            us: US_5S[k].swap(0, Relaxed),
            times: TIMES_5S[k].swap(0, Relaxed),
            longest: LONGEST_5S[k].swap(0, Relaxed),
            what: [WHAT_5S[k][0].load(Relaxed), WHAT_5S[k][1].load(Relaxed)],
        };
    }
    if taken[k::MAP_HELD].times == 0 && taken[k::MAP_READ].times == 0 {
        return;
    }
    tracing::info!("{}", summary_line((now - last) as f64 / 1e6, &taken));
}

/// The 5 s line ([`summary`]) of `taken` over `seconds`.
fn summary_line(seconds: f64, taken: &[Taken; k::COUNT]) -> String {
    use std::fmt::Write;
    let mut line = format!("changes of title memory's mappings in the last {seconds:.1} s (VICTORY_SPIKES)");
    let mut first = true;
    for k in (0..k::COUNT).filter(|&k| KINDS[k].mapping && taken[k].times > 0) {
        let t = &taken[k];
        let sep = if first { ": " } else { "; " };
        first = false;
        let _ = match KINDS[k].unit {
            Unit::Ms => write!(
                line,
                "{sep}{} {:.1} ms in {} (the longest {:.1} ms{})",
                KINDS[k].label,
                t.us as f64 / 1000.0,
                t.times,
                t.longest as f64 / 1000.0,
                what(KINDS[k].detail, t.what)
            ),
            Unit::Count => write!(line, "{sep}{} {}", t.times, KINDS[k].label),
            Unit::Bytes => write!(line, "{sep}{:.1} MB {} (the largest {:.1} MB)", t.us as f64 / 1e6, KINDS[k].label, t.longest as f64 / 1e6),
            Unit::Most => write!(line, "{sep}at most {} {}", t.longest, KINDS[k].label),
        };
    }
    line
}

/// A kind's label (for the stall watchdog's report).
pub(crate) fn label(k: usize) -> &'static str {
    KINDS.get(k).map_or("a lock", |kind| kind.label)
}

#[cfg(all(test, feature = "diagnostics"))]
pub(crate) fn test_total(k: usize) -> (u64, u64) {
    (US[k].load(Relaxed), TIMES[k].load(Relaxed))
}

/// The frame since the title's last present as far as it has gone, as a
/// long frame's line says it (nothing taken: for the stall watchdog).
pub(crate) fn frame_so_far() -> String {
    let taken: [Taken; k::COUNT] = std::array::from_fn(|k| Taken {
        us: US[k].load(Relaxed),
        times: TIMES[k].load(Relaxed),
        longest: LONGEST[k].load(Relaxed),
        what: [WHAT[k][0].load(Relaxed), WHAT[k][1].load(Relaxed)],
    });
    let now = epoch().elapsed().as_micros() as u64 + 1;
    let (interval, median) = {
        let s = STATE.lock().unwrap_or_else(|e| e.into_inner());
        (if s.last == 0 { 0 } else { now - s.last }, median(&s.ring, s.filled))
    };
    describe(interval, median, &taken, 0, (0, 0))
}

/// The line for a long frame of `interval` µs.
fn describe(interval: u64, median: u64, taken: &[Taken; k::COUNT], faults: u64, (unsaid, unsaid_longest): (u64, u64)) -> String {
    use std::fmt::Write;
    let ms = |us: u64| us as f64 / 1000.0;
    let mut line = format!(
        "a long frame (VICTORY_SPIKES): {:.0} ms since the title's present before, the median of the last {RING} {:.1} ms, frame {}; in it",
        ms(interval),
        ms(median),
        crate::frame::current()
    );
    let mut order: Vec<usize> = (0..k::COUNT).filter(|&k| KINDS[k].frame && KINDS[k].unit == Unit::Ms && taken[k].us >= 1000).collect();
    order.sort_unstable_by_key(|&k| std::cmp::Reverse(taken[k].us));
    if order.is_empty() {
        line.push_str(" nothing of ours took a millisecond");
    }
    for (i, &k) in order.iter().take(6).enumerate() {
        let t = &taken[k];
        let _ = write!(
            line,
            "{} {} {:.1} ms in {} (the longest {:.1} ms{})",
            if i == 0 { ":" } else { "," },
            KINDS[k].label,
            ms(t.us),
            t.times,
            ms(t.longest),
            what(KINDS[k].detail, t.what)
        );
    }
    let counted: Vec<String> = (0..k::COUNT)
        .filter(|&k| KINDS[k].frame && KINDS[k].unit != Unit::Ms && taken[k].times > 0)
        .map(|k| match KINDS[k].unit {
            Unit::Bytes => format!("{:.1} MB {} (the largest {:.1} MB)", taken[k].us as f64 / 1e6, KINDS[k].label, taken[k].longest as f64 / 1e6),
            Unit::Most => format!("at most {} {}", taken[k].longest, KINDS[k].label),
            _ => format!("{} {}", taken[k].times, KINDS[k].label),
        })
        .collect();
    let _ = write!(line, "; also {}{faults} page faults of the process", counted.iter().map(|c| format!("{c}, ")).collect::<String>());
    if let Some(free) = free_mb() {
        let _ = write!(line, ", the PC's memory free {free} MB");
    }
    if unsaid > 0 {
        let _ = write!(line, "; {unsaid} long frames since the last line were not logged (the longest {:.0} ms)", ms(unsaid_longest));
    }
    line
}

/// What the longest of a kind was for, from its two numbers.
fn what(detail: Detail, [a, b]: [u64; 2]) -> String {
    match detail {
        Detail::Nothing => String::new(),
        Detail::Settle => {
            let at = a & ((1 << 56) - 1);
            let read = match a >> 56 {
                read::COPY_SOURCE => "a title buffer copy's source",
                read::COPY_DESTINATION => "a title buffer copy's destination",
                read::FILL => "a fill of upload memory",
                read::TEXTURE => "a texture",
                read::PLACED => "a buffer copy at its place",
                read::PLACED_WRITES => "what a copy at its place writes",
                read::CARD_COPY => "a host copy of what a copy done on the card wrote",
                read::SIZES => "a structure's size the title asked for",
                read::STEP => "a step of ours",
                read::VALUE => "a memory value a queue waits for",
                _ => "",
            };
            match (read.is_empty(), at) {
                (true, _) => format!(": {b} flights in the air"),
                (false, 0) => format!(": {read}, {b} flights in the air"),
                (false, at) => format!(": {read} at {at:#x}, {b} flights in the air"),
            }
        }
        Detail::Range => format!(": {a:#x} +{b:#x}"),
        Detail::At => format!(": at {a:#x}"),
        Detail::Fence => format!(": fence {a:#x} at {b}"),
        Detail::Key => format!(": {a:016x}"),
        Detail::Site => {
            if a == 0 {
                String::new()
            } else {
                // SAFETY: what `site` stored: a `&'static Location`.
                let site = unsafe { &*(a as usize as *const std::panic::Location<'static>) };
                format!(": made at {}:{}", site.file().rsplit(['/', '\\']).next().unwrap_or(""), site.line())
            }
        }
        Detail::Holder => {
            if a == 0 {
                String::new()
            } else {
                // SAFETY: what `site` stored: a `&'static Location`.
                let site = unsafe { &*(a as usize as *const std::panic::Location<'static>) };
                format!(": taken at {}:{}", site.file().rsplit(['/', '\\']).next().unwrap_or(""), site.line())
            }
        }
        Detail::Flights => format!(": {a} flights landed together"),
        Detail::Remap => {
            let len = a >> 8;
            let place = match (b, len) {
                (0, _) => String::from("a change of mapping"),
                (at, len) => format!("the title's change of mapping at {at:#x} +{len:#x}"),
            };
            format!(": {place}, reads held then: {}", readers(a & 0xff))
        }
        Detail::MapRead => {
            let kind = (a & 0xff) as usize;
            let name = reader::NAMES.get(kind).copied().unwrap_or("a read");
            format!(": {name}, behind {b} changes of mapping waiting; reads held then: {}", readers(a >> 8))
        }
        Detail::Guards => String::from(if a == 1 { ": taken alone" } else { ": taken shared" }),
        Detail::Held => match (a & ((1 << 48) - 1), a >> 48) {
            (0, _) => String::from(": all of memory held"),
            (len, ranges) => format!(": {b:#x} +{len:#x}, {ranges} ranges held"),
        },
    }
}

/// The kinds of reads of title memory in place a mask names.
fn readers(mask: u64) -> String {
    let names: Vec<&str> =
        reader::NAMES.iter().enumerate().filter(|(i, _)| mask & 1 << i != 0).map(|(_, n)| *n).collect();
    if names.is_empty() { String::from("none") } else { names.join(", ") }
}

/// A `&'static Location` as a number for [`Detail::Site`].
pub(crate) fn site(site: &'static std::panic::Location<'static>) -> u64 {
    std::ptr::from_ref(site) as usize as u64
}

#[cfg(windows)]
fn page_faults() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    u64::from(c.PageFaultCount)
}

#[cfg(not(windows))]
fn page_faults() -> u64 {
    0
}

#[cfg(windows)]
fn free_mb() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then_some(m.ullAvailPhys >> 20)
}

#[cfg(not(windows))]
fn free_mb() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spike_is_three_medians_and_a_tenth_of_a_second() {
        assert!(!is_spike(99_000, 20_000, None));
        assert!(is_spike(101_000, 20_000, None));
        assert!(!is_spike(140_000, 50_000, None));
        assert!(is_spike(151_000, 50_000, None));
        assert_eq!(parse_detail_threshold(" 75 "), Some(75_000));
        assert_eq!(parse_detail_threshold("0"), None);
        assert_eq!(parse_detail_threshold("18446744073709551615"), None);
        assert!(!is_spike(75_000, 60_000, Some(75_000)));
        assert!(is_spike(75_001, 60_000, Some(75_000)));
    }

    #[test]
    fn the_median_is_of_the_intervals_kept() {
        let mut ring = [0u32; RING];
        assert_eq!(median(&ring, 0), 0);
        ring[..5].copy_from_slice(&[40, 10, 30, 20, 50]);
        assert_eq!(median(&ring, 5), 30);
        assert_eq!(median(&ring, 2), 40);
    }

    #[test]
    fn the_longest_keeps_what_it_was_for() {
        // A kind no other test or place adds to.
        let k = k::LOCK_TICKETS;
        add_with(k, 10, || (1, 2));
        add_with(k, 30, || (3, 4));
        add_with(k, 20, || (5, 6));
        count(k, 2);
        let t = take(k);
        assert_eq!((t.us, t.times, t.longest, t.what), (60, 5, 30, [3, 4]));
        assert_eq!(take(k).us, 0);
    }

    #[test]
    fn a_settle_says_what_read_and_where() {
        reading(read::FILL, 0xc1b9_0000);
        let a = read_said();
        assert_eq!(what(Detail::Settle, [a, 5]), ": a fill of upload memory at 0xc1b90000, 5 flights in the air");
        assert_eq!(read_said(), 0);
        assert_eq!(what(Detail::Settle, [0, 2]), ": 2 flights in the air");
        assert_eq!(key_number("0629334fc89d66f8cd24f4f5d4b88871"), 0x0629_334f_c89d_66f8);
        assert_eq!(key_number("zz"), 0);
    }

    #[test]
    fn a_change_of_mapping_says_where_and_who_held_it() {
        let a = 0b10 | 0x40000 << 8;
        assert_eq!(
            what(Detail::Remap, [a, 0xdba6_0000]),
            ": the title's change of mapping at 0xdba60000 +0x40000, reads held then: a texture copied back"
        );
        assert_eq!(what(Detail::Remap, [0, 0]), ": a change of mapping, reads held then: none");
        assert_eq!(
            what(Detail::MapRead, [1 | 0b1010 << 8, 1]),
            ": a texture copied back, behind 1 changes of mapping waiting; reads held then: a texture copied back, a texture's refresh"
        );
    }

    #[test]
    fn the_five_second_line_splits_a_change_of_mapping() {
        let mut taken = [Taken::default(); k::COUNT];
        taken[k::MAP_HELD] = Taken { us: 282_000, times: 40, longest: 150_000, what: [0x10000 | 3 << 48, 0xd000_0000] };
        taken[k::MAP_HELD_CPU] = Taken { us: 20_000, times: 40, longest: 3_000, what: [0, 0] };
        taken[k::REMAP_UNMAP] = Taken { us: 250_000, times: 64, longest: 9_000, what: [0, 0] };
        taken[k::REMAP_VIEWS] = Taken { us: 0, times: 64, longest: 0, what: [0, 0] };
        taken[k::REMAP_BYTES] = Taken { us: 64 << 20, times: 64, longest: 32 << 20, what: [0, 0] };
        let line = summary_line(5.0, &taken);
        assert!(line.contains("changes of title memory's mappings, holding it 282.0 ms in 40 (the longest 150.0 ms: 0xd0000000 +0x10000, 3 ranges held)"), "{line}");
        assert!(line.contains("their thread on the CPU 20.0 ms"), "{line}");
        assert!(line.contains("views unmapped (UnmapViewOfFile2, all threads) 250.0 ms in 64"), "{line}");
        assert!(line.contains("64 views taken away by changes"), "{line}");
        assert!(line.contains("67.1 MB bytes of the views taken away (the largest 33.6 MB)"), "{line}");
        assert!(!line.contains("settles"), "{line}");
    }

    #[test]
    fn a_line_names_the_largest_first() {
        let mut taken = [Taken::default(); k::COUNT];
        taken[k::SETTLE + 4] = Taken { us: 410_200, times: 3, longest: 380_100, what: [read::FILL << 56 | 0x1000, 4] };
        taken[k::TEXBACK] = Taken { us: 220_500, times: 12, longest: 150_000, what: [0x2000, 0x10000] };
        taken[k::PIPE_ASKED] = Taken { us: 0, times: 120, longest: 0, what: [0, 0] };
        taken[k::GUARD] = Taken { us: 500, times: 9, longest: 100, what: [0, 0] };
        let line = describe(742_000, 33_000, &taken, 23_100, (2, 640_000));
        let settle = line.find("settles for title memory read 410.2 ms in 3 (the longest 380.1 ms: a fill of upload memory at 0x1000, 4 flights").unwrap();
        let tex = line.find("textures copied back into title memory 220.5 ms in 12 (the longest 150.0 ms: 0x2000 +0x10000)").unwrap();
        assert!(settle < tex, "{line}");
        assert!(line.starts_with("a long frame (VICTORY_SPIKES): 742 ms since the title's present before, the median of the last 32 33.0 ms"));
        assert!(line.contains("also 120 first uses of pipelines not made yet, 23100 page faults"), "{line}");
        assert!(!line.contains("write faults"), "under a millisecond: {line}");
        assert!(line.ends_with("2 long frames since the last line were not logged (the longest 640 ms)"), "{line}");
    }
}
