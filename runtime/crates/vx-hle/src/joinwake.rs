//! `VICTORYX_JOIN_WAKE=0|off|report|1|on|all` (auto-enabled as `1` on CPUs
//! with 12+ logical threads, off below): when the title's main thread enters a
//! task-graph join (`TaskGraph_WaitAndReset`, title+0x5098940) with the graph
//! not done, job workers sleeping while work sits queued in pools 0 and 1 are
//! woken by the title's own wake loop (`Job_PoolWakeWorkers`, title+0x4da4240),
//! instead of waiting for whatever next signals them.
//!
//! Why: the title's main thread spends a large part of each frame parked in
//! such joins. Its wake rule wakes `min(ceil(weight / 16), workers)` minus the
//! workers whose busy flag is set, and a flag is set at `SetEvent`, before
//! the worker's thread runs: a woken worker that has not run yet stands for
//! a queued job while others sleep, and nothing looks again while the main
//! thread waits.
//!
//! - `report`: nothing woken; a line every 5 s counts the joins, how many
//!   had queued work while a worker slept, and their lengths.
//! - `1` / `on` (default on 12+ logical threads): at such a join, each of
//!   pools 0 and 1 asks the wake loop for `min(busy + queued, workers)` workers
//!   (it signals that minus the busy).
//! - `all`: every worker of pools 0 and 1 is asked for.
//! - `0` / `off`: disabled.
//!
//! No job runs that would not, no order changes: only when the same workers
//! wake. Every byte used is compared first, against the one known build;
//! anything else and nothing is placed.
//!
//! Three more switches, all off by default and for A/B only (they change
//! when threads run, not what they do), each needing the join hook above:
//!
//! - `VICTORYX_JOINWAKE_SPILL=1`: when pool 0 has more busy plus queued
//!   work than workers, the excess also asks for workers of the pool that
//!   pool 0 links to (its +0x28; the title's own pending-signal function,
//!   title+0x4da4200, hands excess over the same way).
//! - `VICTORYX_JOINWAKE_5DF640=1`: the same wake before the main thread
//!   blocks in the title's descriptor wait (the call at title+0x5df640 in
//!   title+0x5df600, to the wait thunk title+0x1784d0), so its job workers
//!   are running while it sleeps there too.
//! - `VICTORYX_MAIN_PRIO=1` (or `2`): the main thread, once identified at
//!   its world join, is raised to above normal (`2`: highest); never
//!   lowered. On the console the main thread has a core to itself; here
//!   it competes with our own workers and the title's job threads.
//!
//! With any of these three in effect, `report`'s line every 5 s is printed
//! in the waking modes too, with the workers asked of the linked pool and
//! the wake calls made at descriptor waits, so their A/B shows how often
//! they acted.
//!
//! Ported from MrEikka/jaxe (`crates/jaxe-hle/src/joinwake.rs`, GPL-3.0-or-later).
//! The spill, the descriptor-wait wake and the main thread's priority are
//! ported from larp-more-better/larp-more-better 2f3d9c9
//! (`crates/larp-hle/src/joinwake.rs`, GPL-3.0-or-later), where they are on
//! by default.

use std::cell::Cell;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize};
use std::time::{Duration, Instant};

use vx_loader::callhook::{self, Regs};

/// Logical-thread floor above which `VICTORYX_JOIN_WAKE` auto-enables as `1`.
const AUTO_JOIN_WAKE_THREADS: usize = 12;

/// The one build whose bytes these are.
const KNOWN_BLAKE3: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

const WAIT_RESET: usize = 0x0509_8940;
const WAIT_RESET_PROLOGUE: [u8; 5] = [0x56, 0x48, 0x83, 0xec, 0x20];
/// The join's end, `mov dword [rcx+0x48], 0` (rcx = the graph), then `jmp`.
const WAIT_END: usize = 0x0509_8990;
const WAIT_END_BYTES: [u8; 7] = [0xc7, 0x41, 0x48, 0x00, 0x00, 0x00, 0x00];
const WAIT_END_AFTER: [u8; 2] = [0xeb, 0xb3];
/// `Job_PoolWakeWorkers` (rcx = pool, edx = workers asked for, busy ones
/// included), compared whole: it is called.
const WAKE_WORKERS: usize = 0x04da_4240;
const WAKE_BYTES: [u8; 150] = [
    0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x20, 0x8b, 0x71, 0x14, 0x48, 0x85, 0xf6,
    0x74, 0x79, 0x48, 0x8b, 0x01, 0x39, 0xf2, 0x49, 0x89, 0xf0, 0x0f, 0x4d, 0xd6, 0x49, 0xc1, 0xe0,
    0x06, 0x45, 0x31, 0xc9, 0x66, 0x66, 0x66, 0x2e, 0x0f, 0x1f, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x46, 0x8b, 0x54, 0x08, 0x10, 0x49, 0x83, 0xc1, 0x40, 0x44, 0x29, 0xd2, 0x4d, 0x39, 0xc8, 0x75,
    0xef, 0x85, 0xd2, 0x7e, 0x46, 0xbf, 0x01, 0x00, 0x00, 0x00, 0xbb, 0x10, 0x00, 0x00, 0x00, 0x48,
    0x8b, 0x01, 0x44, 0x8b, 0x04, 0x18, 0x45, 0x85, 0xc0, 0x75, 0x20, 0xc7, 0x04, 0x18, 0x01, 0x00,
    0x00, 0x00, 0xff, 0xca, 0x49, 0x89, 0xce, 0x48, 0x8b, 0x44, 0x18, 0x08, 0x89, 0xd5, 0x48, 0x89,
    0xc1, 0xe8, 0x7a, 0x16, 0x26, 0xfb, 0x4c, 0x89, 0xf1, 0x89, 0xea, 0x48, 0x39, 0xf7, 0x73, 0x0b,
    0x48, 0xff, 0xc7, 0x48, 0x83, 0xc3, 0x40, 0x85, 0xd2, 0x7f, 0xc4, 0x48, 0x83, 0xc4, 0x20, 0x5b,
    0x5d, 0x5f, 0x5e, 0x41, 0x5e, 0xc3,
];
/// Evidence of the pool layout read below (`Job_CreatePoolN`: pool i at
/// title+0x71bfd00 + i * 0x40; the queue's push cursor +0, pop cursor +4).
const CREATE_POOL: usize = 0x0582_cab0;
const CREATE_POOL_BYTES: [u8; 21] = [
    0x89, 0xc8, 0x49, 0x89, 0xd0, 0x89, 0xca, 0x48, 0x8d, 0x0d, 0x42, 0x32, 0x99, 0x01, 0x48, 0xc1, 0xe0, 0x06,
    0x48, 0x01, 0xc1,
];
const QUEUE_EMPTY: usize = 0x04d9_da50;
const QUEUE_EMPTY_BYTES: [u8; 11] = [0x8b, 0x01, 0x8b, 0x49, 0x04, 0x39, 0xc8, 0x0f, 0x94, 0xc0, 0xc3];
const POOLS: usize = 0x071b_fd00;
const POOL_STRIDE: usize = 0x40;
/// The title's pool count: pool `k` for `k` below this.
const POOL_COUNT: usize = 4;
/// Where a pool keeps the pool its excess goes to.
const POOL_LINK: usize = 0x28;
/// `Job_PoolSignalPending` (rcx = pool, edx = weight): wakes
/// `ceil(weight / 16)` minus the busy, and hands what is left to the pool at
/// `[rcx + 0x28]` (`mov rcx, [rdi+0x28]; test rcx, rcx; jnz`): evidence
/// that +0x28 is the linked pool, compared whole for the spill.
const SIGNAL_PENDING: usize = 0x04da_4200;
const SIGNAL_PENDING_BYTES: [u8; 60] = [
    0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x89, 0xd6, 0x48, 0x89, 0xcf, 0x83, 0xc6, 0x0f, 0xc1, 0xee,
    0x04, 0x89, 0xf2, 0xe8, 0x28, 0x00, 0x00, 0x00, 0x2b, 0x77, 0x14, 0x85, 0xf6, 0x7e, 0x09, 0x48,
    0x8b, 0x4f, 0x28, 0x48, 0x85, 0xc9, 0x75, 0x07, 0x48, 0x83, 0xc4, 0x28, 0x5f, 0x5e, 0xc3, 0x89,
    0xf2, 0x48, 0x83, 0xc4, 0x28, 0x5f, 0x5e, 0xe9, 0x04, 0x00, 0x00, 0x00,
];
/// The descriptor wait (rcx = table, rdx = entries, r8b = slot): drops the
/// entry's count and, when others hold it, waits on its handle through the
/// wait thunk; compared whole, with the call in it that is redirected.
const DESC_WAIT_FN: usize = 0x005d_f600;
const DESC_WAIT_BODY: [u8; 81] = [
    0x56, 0x48, 0x83, 0xec, 0x20, 0x41, 0x0f, 0xb6, 0xc0, 0x48, 0x8d, 0x04, 0x80, 0x83, 0x7c, 0x81,
    0x08, 0x00, 0x78, 0x37, 0x8a, 0x44, 0x81, 0x10, 0x84, 0xc0, 0x78, 0x2f, 0x0f, 0xb6, 0xc0, 0x48,
    0x89, 0xd6, 0xc1, 0xe0, 0x04, 0x8b, 0x0c, 0x02, 0x85, 0xc9, 0x74, 0x1f, 0x48, 0x01, 0xc6, 0xb9,
    0x00, 0x00, 0x00, 0x80, 0xf0, 0x0f, 0xc1, 0x0e, 0x85, 0xc9, 0x74, 0x09, 0x48, 0x8b, 0x4e, 0x08,
    0xe8, 0x8b, 0x8e, 0xb9, 0xff, 0xc7, 0x06, 0x00, 0x00, 0x00, 0x00, 0x48, 0x83, 0xc4, 0x20, 0x5e,
    0xc3,
];
/// The call in it to the wait thunk.
const DESC_WAIT_CALL: usize = 0x005d_f640;
/// The wait thunk: `mov edx, INFINITE; jmp [WaitForSingleObject]`.
const WAIT_THUNK: usize = 0x0017_84d0;
const WAIT_THUNK_BYTES: [u8; 12] = [0xba, 0xff, 0xff, 0xff, 0xff, 0x48, 0xff, 0x25, 0x44, 0xb6, 0x61, 0x06];
/// The world join's return address (its call at title+0x67b774): the
/// thread that makes it is the main thread.
const MAIN_JOIN_RET: u64 = 0x0067_b779;
/// Joins longer than this are counted apart.
const MARK: Duration = Duration::from_millis(12);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Off = 0,
    Report = 1,
    Queued = 2,
    All = 3,
}

static MODE: AtomicU32 = AtomicU32::new(0);
static BASE: AtomicUsize = AtomicUsize::new(0);
static MAIN_TID: AtomicU32 = AtomicU32::new(0);
/// `VICTORYX_JOINWAKE_SPILL` placed (its bytes matched).
static SPILL: AtomicBool = AtomicBool::new(false);
/// `VICTORYX_MAIN_PRIO`: the priority the main thread is raised to (0: none).
static MAIN_PRIO: AtomicI32 = AtomicI32::new(0);
/// `VICTORYX_JOINWAKE_5DF640` placed (its bytes matched, the call redirected).
static DESC_WAIT: AtomicBool = AtomicBool::new(false);

/// Joins, with queued work while a worker slept, wake calls, workers
/// asked to wake, joins ended, of them over [`MARK`], microseconds in all;
/// then workers asked of a linked pool for pool 0's excess, the main
/// thread's descriptor waits, and wake calls made at them.
static COUNTS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
static STARTED: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

thread_local! {
    /// The join this thread is in: graph, microseconds since [`STARTED`].
    static OPEN: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

fn mode() -> Mode {
    match MODE.load(Relaxed) {
        1 => Mode::Report,
        2 => Mode::Queued,
        3 => Mode::All,
        _ => Mode::Off,
    }
}

fn parse_mode(raw: Option<&str>, logical_threads: usize) -> Result<Mode, String> {
    match raw.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") => Ok(if logical_threads >= AUTO_JOIN_WAKE_THREADS {
            Mode::Queued
        } else {
            Mode::Off
        }),
        Some("0" | "off" | "false" | "no") => Ok(Mode::Off),
        Some("report") => Ok(Mode::Report),
        Some("1" | "on" | "true" | "yes") => Ok(Mode::Queued),
        Some("all") => Ok(Mode::All),
        Some(other) => Err(other.to_owned()),
    }
}

fn now_us() -> u64 {
    STARTED.get_or_init(Instant::now).elapsed().as_micros() as u64
}

/// Pool `i`: workers, busy flags set, jobs queued; `None` where it is not
/// made or does not look as the title makes it.
fn pool(i: usize) -> Option<(u32, u32, u32)> {
    if i >= POOL_COUNT {
        return None;
    }
    let p = BASE.load(Relaxed) + POOLS + i * POOL_STRIDE;
    // SAFETY: the pool objects are in the image's data (layout checked at
    // install); the arrays they point to are made once at start and kept.
    unsafe {
        let workers = (p as *const usize).read_volatile();
        let queues = ((p + 8) as *const usize).read_volatile();
        let index = ((p + 0x10) as *const u32).read_volatile();
        let n = ((p + 0x14) as *const u32).read_volatile();
        let levels = ((p + 0x18) as *const i32).read_volatile();
        if workers == 0 || queues == 0 || index as usize != i || !(1..=64).contains(&n) || !(0..16).contains(&levels) {
            return None;
        }
        let busy = (0..n as usize).map(|k| ((workers + k * 0x40 + 0x10) as *const u32).read_volatile().min(1)).sum();
        let queued = (0..=levels as usize)
            .map(|l| {
                let q = queues + l * 0x6008;
                let (push, pop) = ((q as *const u32).read_volatile(), ((q + 4) as *const u32).read_volatile());
                push.wrapping_sub(pop)
            })
            .filter(|&d| d <= 2048)
            .sum();
        Some((n, busy, queued))
    }
}

/// The workers to ask of pools at one wake: `(pool, ask)`, ask counting the
/// busy ones as the wake loop wants it; at most pools 0 and 1 and one
/// linked pool. `pools` are pools 0 and 1 as [`pool`] reads them; `linked`
/// is the pool pool 0 links to, when the spill is placed and the link is
/// one of the title's pools other than 0.
fn plan(m: Mode, pools: [Option<(u32, u32, u32)>; 2], linked: Option<(usize, (u32, u32, u32))>) -> [Option<(usize, u32)>; 3] {
    let mut plan = [None; 3];
    if !matches!(m, Mode::Queued | Mode::All) {
        return plan;
    }
    for (i, p) in pools.iter().enumerate() {
        let Some((n, busy, queued)) = *p else { continue };
        let ask = if m == Mode::All { n } else { (busy + queued).min(n) };
        if ask > busy {
            plan[i] = Some((i, ask));
        }
    }
    // Pool 0's excess (what its workers cannot take now) asks for workers
    // of the linked pool, as the title's pending-signal function does.
    if m == Mode::Queued
        && let (Some((n, busy, queued)), Some((k, (ln, lbusy, _)))) = (pools[0], linked)
    {
        let excess = (busy + queued).saturating_sub(n);
        let ask = (lbusy + excess).min(ln);
        if excess > 0 && ask > lbusy {
            if k == 1 {
                // Pool 1 is asked once, for the larger of the two.
                let have = plan[1].map_or(0, |(_, have)| have);
                plan[1] = Some((1, have.max(ask)));
            } else {
                plan[2] = Some((k, ask));
            }
        }
    }
    plan
}

/// Asks the title's wake loop for each pool's workers in `plan`; the
/// number of calls made.
fn wake(plan: &[Option<(usize, u32)>; 3], busy: [u32; 3]) -> u64 {
    let mut calls = 0;
    for (slot, entry) in plan.iter().enumerate() {
        let Some((i, ask)) = *entry else { continue };
        COUNTS[2].fetch_add(1, Relaxed);
        COUNTS[if slot == 2 { 7 } else { 3 }].fetch_add(u64::from(ask.saturating_sub(busy[slot])), Relaxed);
        calls += 1;
        type Wake = unsafe extern "C" fn(u64, u32);
        // SAFETY: the wake loop compared whole at install; the pool was
        // just read as made.
        unsafe {
            let wake: Wake = std::mem::transmute::<usize, Wake>(BASE.load(Relaxed) + WAKE_WORKERS);
            wake((BASE.load(Relaxed) + POOLS + i * POOL_STRIDE) as u64, ask);
        }
    }
    calls
}

/// Reads the pools and wakes what [`plan`] asks for: whether a pool had
/// queued work while one of its workers slept, and the wake calls made.
fn read_and_wake(m: Mode) -> (bool, u64) {
    let pools = [pool(0), pool(1)];
    let helped = pools.iter().flatten().any(|&(n, busy, queued)| queued > 0 && busy < n);
    let linked = if SPILL.load(Relaxed) {
        // SAFETY: pool 0's object, in the image's data (checked at install).
        let link = unsafe { ((BASE.load(Relaxed) + POOLS + POOL_LINK) as *const usize).read_volatile() };
        (1..POOL_COUNT)
            .find(|&k| link != 0 && BASE.load(Relaxed) + POOLS + k * POOL_STRIDE == link)
            .and_then(|k| pool(k).map(|p| (k, p)))
    } else {
        None
    };
    let plan = plan(m, pools, linked);
    let busy = [pools[0].map_or(0, |p| p.1), pools[1].map_or(0, |p| p.1), linked.map_or(0, |l| l.1.1)];
    (helped, wake(&plan, busy))
}

/// The main thread's priority `VICTORYX_MAIN_PRIO`'s `raw` value asks for:
/// `1`/`on` above normal, `2` highest; unset, `0`, `off` and anything
/// else: none.
fn main_priority(raw: Option<&str>) -> Option<i32> {
    match raw.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => Some(1),
        Some("2") => Some(2),
        _ => None,
    }
}

/// Whether priority `wanted` raises a thread at `before`: it is only ever
/// raised (a title that set it higher keeps that).
fn raises(wanted: i32, before: i32) -> bool {
    wanted > before
}

/// Once, on the main thread when it is identified: raises it to
/// `VICTORYX_MAIN_PRIO`'s priority.
#[cold]
fn identified_main() {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority, SetThreadPriority};
    let wanted = MAIN_PRIO.load(Relaxed);
    if wanted == 0 {
        return;
    }
    // SAFETY: the calling thread's pseudo handle.
    let thread = unsafe { GetCurrentThread() };
    // SAFETY: as above.
    let before = unsafe { GetThreadPriority(thread) };
    if !raises(wanted, before) {
        tracing::info!(priority = before, "join wake: the title's main thread already runs at or above VICTORYX_MAIN_PRIO");
        return;
    }
    // SAFETY: as above.
    if unsafe { SetThreadPriority(thread, wanted) } != 0 {
        tracing::info!(from = before, to = wanted, "join wake: the title's main thread raised (VICTORYX_MAIN_PRIO)");
    } else {
        let error = std::io::Error::last_os_error();
        tracing::warn!(%error, "join wake: the title's main thread not raised (VICTORYX_MAIN_PRIO)");
    }
}

/// Whether the calling thread is the title's main thread, identifying it
/// at its world join (`ret`, the join's return address) the first time.
fn on_main(ret: Option<u64>) -> bool {
    // SAFETY: a plain query.
    let tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    match MAIN_TID.load(Relaxed) {
        0 => {
            if ret.is_none_or(|r| r.wrapping_sub(BASE.load(Relaxed) as u64) != MAIN_JOIN_RET) {
                return false;
            }
            if MAIN_TID.compare_exchange(0, tid, Relaxed, Relaxed).is_ok() {
                identified_main();
                true
            } else {
                MAIN_TID.load(Relaxed) == tid
            }
        }
        main => main == tid,
    }
}

unsafe extern "C" fn entered(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved registers.
    let (graph, ret) = unsafe { ((*regs).rcx, (*regs).ret) };
    if graph == 0 {
        return;
    }
    if !on_main(Some(ret)) {
        return;
    }
    // SAFETY: the graph the title is about to read +0x48 of; +0xb0 is in the
    // same object.
    let (count, nodes) = unsafe {
        (
            ((graph + 0x48) as *const u32).read_volatile(),
            ((graph + 0xb0) as *const u32).read_volatile(),
        )
    };
    if count == 0 || nodes == 0 {
        return;
    }
    COUNTS[0].fetch_add(1, Relaxed);
    if read_and_wake(mode()).0 {
        COUNTS[1].fetch_add(1, Relaxed);
    }
    let _ = OPEN.try_with(|o| o.set((graph, now_us())));
}

/// Before the main thread's descriptor wait (`VICTORYX_JOINWAKE_5DF640`):
/// the join's wake, so the workers run while it sleeps there.
unsafe extern "C" fn descriptor_wait(_regs: *mut Regs) {
    if !on_main(None) {
        return;
    }
    COUNTS[8].fetch_add(1, Relaxed);
    let (_, calls) = read_and_wake(mode());
    COUNTS[9].fetch_add(calls, Relaxed);
}

/// A switch of these that is on: `1`, `on`, `true` or `yes`.
fn asked(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

/// Places `VICTORYX_JOINWAKE_SPILL` and `VICTORYX_JOINWAKE_5DF640` if asked
/// for and their bytes match; each is left out alone if not.
///
/// # Safety
/// `base` is the mapped title image (of the known build) and no title code
/// runs yet.
unsafe fn install_extras(base: usize) {
    let bytes = |off: usize, len: usize| {
        // SAFETY: inside the mapped image (the caller's promise).
        unsafe { std::slice::from_raw_parts((base + off) as *const u8, len) }
    };
    if asked(std::env::var("VICTORYX_JOINWAKE_SPILL").ok().as_deref()) {
        if bytes(SIGNAL_PENDING, SIGNAL_PENDING_BYTES.len()) == SIGNAL_PENDING_BYTES {
            SPILL.store(true, Relaxed);
            tracing::info!("join wake (VICTORYX_JOINWAKE_SPILL=1): pool 0's excess asks for its linked pool's workers");
        } else {
            tracing::warn!("join wake (VICTORYX_JOINWAKE_SPILL): the pending-signal function is not the known bytes; not placed");
        }
    }
    if asked(std::env::var("VICTORYX_JOINWAKE_5DF640").ok().as_deref()) {
        if bytes(DESC_WAIT_FN, DESC_WAIT_BODY.len()) != DESC_WAIT_BODY
            || bytes(WAIT_THUNK, WAIT_THUNK_BYTES.len()) != WAIT_THUNK_BYTES
        {
            tracing::warn!("join wake (VICTORYX_JOINWAKE_5DF640): the descriptor wait is not the known bytes; not placed");
        // SAFETY: the caller's promise; redirect_call checks the call again.
        } else if let Err(e) = unsafe { callhook::redirect_call(base + DESC_WAIT_CALL, base + WAIT_THUNK, descriptor_wait) } {
            tracing::warn!("join wake (VICTORYX_JOINWAKE_5DF640): the descriptor wait not hooked ({e})");
        } else {
            DESC_WAIT.store(true, Relaxed);
            tracing::info!("join wake (VICTORYX_JOINWAKE_5DF640=1): wakes before the main thread's descriptor wait");
        }
    }
    let raw = std::env::var("VICTORYX_MAIN_PRIO").ok();
    if let Some(p) = main_priority(raw.as_deref()) {
        MAIN_PRIO.store(p, Relaxed);
        tracing::info!(priority = p, "join wake (VICTORYX_MAIN_PRIO): the title's main thread is raised once identified");
    } else if raw.as_deref().is_some_and(|v| !matches!(v.trim(), "" | "0" | "off")) {
        tracing::warn!("join wake (VICTORYX_MAIN_PRIO): not 0, 1 or 2; the main thread keeps its priority");
    }
}

unsafe extern "C" fn ended(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved registers.
    let graph = unsafe { (*regs).rcx };
    let Ok((open, at)) = OPEN.try_with(Cell::get) else { return };
    if open == 0 || open != graph {
        return;
    }
    let _ = OPEN.try_with(|o| o.set((0, 0)));
    let us = now_us().saturating_sub(at);
    COUNTS[4].fetch_add(1, Relaxed);
    COUNTS[6].fetch_add(us, Relaxed);
    if us >= MARK.as_micros() as u64 {
        COUNTS[5].fetch_add(1, Relaxed);
    }
}

/// Whether the 5 s count line is printed: in `report` mode, and whenever
/// one of the A/B extras is in effect. Why: those extras are measured in
/// the waking modes, where nothing else would say how often they acted;
/// the plain default (`1` with no extras) stays as quiet as before.
fn reports(m: Mode, spill: bool, descriptor_wait: bool, main_prio: i32) -> bool {
    m == Mode::Report || (m != Mode::Off && (spill || descriptor_wait || main_prio != 0))
}

/// The title's main thread's id once it has been identified at its world
/// join (only while the join hook is placed); `None` before that. Other
/// modules' logs use it to say whether they ran on the main thread.
pub fn main_tid() -> Option<u32> {
    match MAIN_TID.load(Relaxed) {
        0 => None,
        tid => Some(tid),
    }
}

/// Places the join's hooks for `VICTORYX_JOIN_WAKE`, if enabled (auto on 12+
/// logical threads) and the bytes match the known build.
///
/// # Safety
/// `base` is the mapped title image and no title code runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    let logical = std::thread::available_parallelism().map_or(1, |n| n.get());
    let raw = std::env::var("VICTORYX_JOIN_WAKE").ok();
    let m = match parse_mode(raw.as_deref(), logical) {
        Ok(Mode::Off) => return,
        Ok(m) => m,
        Err(other) => {
            tracing::warn!("join wake (VICTORYX_JOIN_WAKE={other}): not 0, report, 1 or all; nothing placed");
            return;
        }
    };
    let refused = |why: String| tracing::warn!("join wake (VICTORYX_JOIN_WAKE): refused: {why}; nothing placed");
    if !blake3_hex.eq_ignore_ascii_case(KNOWN_BLAKE3) {
        return refused(format!("the image {blake3_hex} is not the known build"));
    }
    let checks: [(&str, usize, &[u8]); 5] = [
        ("the pool maker", CREATE_POOL, &CREATE_POOL_BYTES),
        ("the queue-empty test", QUEUE_EMPTY, &QUEUE_EMPTY_BYTES),
        ("the wake loop", WAKE_WORKERS, &WAKE_BYTES),
        ("the join's end", WAIT_END, &WAIT_END_BYTES),
        ("after the join's end", WAIT_END + WAIT_END_BYTES.len(), &WAIT_END_AFTER),
    ];
    for (what, off, want) in checks {
        // SAFETY: inside the mapped image (the caller's promise).
        let found = unsafe { std::slice::from_raw_parts((base + off) as *const u8, want.len()) };
        if found != want {
            return refused(format!("{what} at title+{off:#x} is not the known bytes"));
        }
    }
    BASE.store(base, Relaxed);
    let _ = STARTED.get_or_init(Instant::now);
    // SAFETY: the caller's promise; hook_entry compares the bytes again.
    if let Err(e) = unsafe { callhook::hook_entry(base + WAIT_RESET, &WAIT_RESET_PROLOGUE, entered) } {
        return refused(format!("the join's entry not hooked ({e})"));
    }
    // SAFETY: as above. Without the end only the lengths are missing.
    if let Err(e) = unsafe { callhook::hook_entry(base + WAIT_END, &WAIT_END_BYTES, ended) } {
        tracing::warn!("join wake: the join's end not hooked ({e}); join lengths not counted");
    }
    // SAFETY: the caller's promise.
    unsafe { install_extras(base) };
    MODE.store(m as u32, Relaxed);
    tracing::info!(
        mode = match m {
            Mode::Report => "report",
            Mode::Queued => "1",
            _ => "all",
        },
        logical,
        "join wake (VICTORYX_JOIN_WAKE): placed at the title's task-graph join (0 disables)"
    );
    if reports(m, SPILL.load(Relaxed), DESC_WAIT.load(Relaxed), MAIN_PRIO.load(Relaxed)) {
        let _ = std::thread::Builder::new().name("vx-join-wake".into()).spawn(|| {
            let mut before = [0u64; 10];
            loop {
                std::thread::sleep(Duration::from_secs(5));
                let now: [u64; 10] = std::array::from_fn(|i| COUNTS[i].load(Relaxed));
                let d: [u64; 10] = std::array::from_fn(|i| now[i].wrapping_sub(before[i]));
                before = now;
                tracing::info!(
                    "join wake: main-thread joins with the graph not done {} (work queued while a worker slept in {}); wake calls {}, \
                     workers asked {} (of a linked pool {}); joins ended {}, over 12 ms {}, mean {:.2} ms; \
                     main-thread descriptor waits {} (wake calls there {})",
                    d[0],
                    d[1],
                    d[2],
                    d[3],
                    d[7],
                    d[4],
                    d[5],
                    if d[4] > 0 { d[6] as f64 / d[4] as f64 / 1000.0 } else { 0.0 },
                    d[8],
                    d[9]
                );
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_wake_auto_enables_on_12_plus_threads_and_honors_overrides() {
        assert_eq!(parse_mode(None, 8), Ok(Mode::Off));
        assert_eq!(parse_mode(None, AUTO_JOIN_WAKE_THREADS - 1), Ok(Mode::Off));
        assert_eq!(parse_mode(None, AUTO_JOIN_WAKE_THREADS), Ok(Mode::Queued));
        assert_eq!(parse_mode(None, 32), Ok(Mode::Queued));
        assert_eq!(parse_mode(Some("0"), 32), Ok(Mode::Off));
        assert_eq!(parse_mode(Some("off"), 32), Ok(Mode::Off));
        assert_eq!(parse_mode(Some("1"), 4), Ok(Mode::Queued));
        assert_eq!(parse_mode(Some("all"), 4), Ok(Mode::All));
        assert_eq!(parse_mode(Some("report"), 4), Ok(Mode::Report));
        assert!(parse_mode(Some("bogus"), 16).is_err());
    }

    #[test]
    fn the_count_line_is_printed_in_report_mode_and_with_any_extra() {
        assert!(reports(Mode::Report, false, false, 0));
        // The default waking mode with no extras stays quiet.
        assert!(!reports(Mode::Queued, false, false, 0));
        assert!(!reports(Mode::All, false, false, 0));
        // Each extra alone makes it print in the waking modes.
        assert!(reports(Mode::Queued, true, false, 0));
        assert!(reports(Mode::Queued, false, true, 0));
        assert!(reports(Mode::Queued, false, false, 1));
        assert!(reports(Mode::All, false, false, 2));
        // Off places nothing, so there is nothing to count.
        assert!(!reports(Mode::Off, true, true, 2));
    }

    #[test]
    fn the_extras_are_off_unless_asked() {
        for raw in [None, Some(""), Some("0"), Some(" off "), Some("no"), Some("later")] {
            assert!(!asked(raw), "{raw:?}");
        }
        for raw in ["1", " on ", "TRUE", "yes"] {
            assert!(asked(Some(raw)), "{raw}");
        }
    }

    #[test]
    fn main_priority_is_above_normal_or_highest_and_only_raises() {
        assert_eq!(main_priority(None), None);
        for raw in ["", "0", "off", "-1", "3", "15", "typo"] {
            assert_eq!(main_priority(Some(raw)), None, "{raw}");
        }
        assert_eq!(main_priority(Some(" 1 ")), Some(1));
        assert_eq!(main_priority(Some("on")), Some(1));
        assert_eq!(main_priority(Some("2")), Some(2));
        assert!(raises(1, 0));
        assert!(raises(2, 1));
        assert!(!raises(1, 1));
        assert!(!raises(1, 2), "a title thread set higher keeps its priority");
    }

    #[test]
    fn the_wake_plan_matches_the_join_wake_without_a_spill() {
        // (workers, busy, queued)
        let pools = [Some((8, 2, 3)), Some((4, 4, 9))];
        assert_eq!(plan(Mode::Queued, pools, None), [Some((0, 5)), None, None]);
        assert_eq!(plan(Mode::All, pools, None), [Some((0, 8)), None, None]);
        assert_eq!(plan(Mode::Report, pools, None), [None; 3]);
        assert_eq!(plan(Mode::Off, pools, None), [None; 3]);
        assert_eq!(plan(Mode::Queued, [None, Some((4, 1, 1))], None), [None, Some((1, 2)), None]);
    }

    #[test]
    fn pool_zero_excess_spills_to_the_linked_pool() {
        // Pool 0: 4 workers, 3 busy, 6 queued: excess 5.
        let pools = [Some((4, 3, 6)), Some((4, 0, 0))];
        // Linked pool 2 with 8 workers, 1 busy: asks 1 + 5 = 6.
        assert_eq!(plan(Mode::Queued, pools, Some((2, (8, 1, 0)))), [Some((0, 4)), None, Some((2, 6))]);
        // Capped at its workers.
        assert_eq!(plan(Mode::Queued, pools, Some((3, (3, 1, 0)))), [Some((0, 4)), None, Some((3, 3))]);
        // A link to pool 1 merges into pool 1's own ask: the larger.
        assert_eq!(plan(Mode::Queued, [Some((4, 3, 6)), Some((8, 1, 9))], Some((1, (8, 1, 9)))), [
            Some((0, 4)),
            Some((1, 8)),
            None
        ]);
        assert_eq!(plan(Mode::Queued, pools, Some((1, (8, 1, 0)))), [Some((0, 4)), Some((1, 6)), None]);
        // No excess, or a linked pool all busy: nothing spills.
        assert_eq!(plan(Mode::Queued, [Some((8, 3, 2)), None], Some((2, (8, 1, 0)))), [Some((0, 5)), None, None]);
        assert_eq!(plan(Mode::Queued, pools, Some((2, (2, 2, 0)))), [Some((0, 4)), None, None]);
        // Only in the queued mode: `all` asks every worker of 0 and 1 already.
        assert_eq!(plan(Mode::All, pools, Some((2, (8, 1, 0)))), [Some((0, 4)), Some((1, 4)), None]);
    }

    #[test]
    fn the_descriptor_wait_call_is_inside_the_compared_body_and_calls_the_thunk() {
        let at = DESC_WAIT_CALL - DESC_WAIT_FN;
        let call = &DESC_WAIT_BODY[at..at + 5];
        assert_eq!(call[0], 0xe8);
        let rel = i32::from_le_bytes(call[1..].try_into().unwrap());
        assert_eq!((DESC_WAIT_CALL as i64 + 5 + i64::from(rel)) as usize, WAIT_THUNK);
        assert!(vx_loader::callhook::is_call_to(call, DESC_WAIT_CALL, WAIT_THUNK));
    }

    #[test]
    fn the_pending_signal_function_reads_the_link_at_0x28() {
        // `mov rcx, [rdi+0x28]` in the compared bytes.
        assert!(SIGNAL_PENDING_BYTES.windows(4).any(|w| w == [0x48, 0x8b, 0x4f, POOL_LINK as u8]));
    }
}
