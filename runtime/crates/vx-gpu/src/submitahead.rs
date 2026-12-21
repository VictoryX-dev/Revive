//! Opt-in `VICTORYX_SUBMIT_AHEAD=1`: offloads the title's queue submissions and
//! subsequent queue `Signal`/`Wait`/PIX calls onto a dedicated layer thread
//! (`vx-submit-ahead`), preserving strict call order while letting the
//! title's `ExecuteCommandLists` return as soon as host-side command lists are
//! detached.
//!
//! Ported from `iceboerg00/larp-amd` (`crates/larp-gpu/src/submitahead.rs`,
//! after LarpCity PR #5706, GPL-3.0-or-later).
//!
//! What runs where:
//! - On the title's thread, at `ExecuteCommandLists`: what touches the title's
//!   lists (`crate::list::detach`, `detach_parts` from the first list cut at a
//!   memory-value wait, and frame-generation's note of an upscaler dispatch).
//!   The title may reset its lists immediately once the call returns: the
//!   detached host sides (`crate::list::Detached`: its `HostList`, upload
//!   memory and draw state) are owned by the queued call, exactly as with a
//!   submission a waiting queue holds (`Held::Run`, "the title may reset the
//!   list meanwhile").
//! - On `vx-submit-ahead`, in the order of the title's calls across all
//!   queues: submission preparation and host `ExecuteCommandLists`
//!   (`crate::queue::Ahead::run`), plus any queue `Signal`, `Wait`, or PIX
//!   event made while queued calls are still pending.
//!
//! Drain points ([`drain`]) where the title thread waits until every call
//! queued so far has executed: `PresentX`, final queue `Release`, queue
//! `Suspend`, blocking `SetEventOnCompletion` with no event handle, and a
//! null-queue `ExecuteCommandLists`. Fences still signal when their flights
//! land after the worker submits them, so title fence waits remain ordered.
//!
//! Lease lifetimes are thread-independent: host upload holds and
//! `Deferred::copies_held` travel with the detached lists and are kept until
//! the flight the worker's `execute_late` starts lands, whichever thread
//! started it. `cardzones::frame()` runs on the title's present after the
//! present drain, so no detached list can race it.
//!
//! Disabled automatically when `VICTORYX_GPU_TIMING` is enabled (no late
//! flights). Logs a periodic summary line alongside the frame line ([`line`]).

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Instant;

/// Maximum queued calls before the title thread waits for room (counted).
const MOST_QUEUED: usize = 64;

/// Whether an opt-in switch value enables the feature (`1`, `on`, `true`).
fn opted_value(v: &str) -> bool {
    let v = v.trim();
    v == "1" || v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("true")
}

/// Whether `VICTORYX_SUBMIT_AHEAD=1` is active (opt-in, default off).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if !std::env::var("VICTORYX_SUBMIT_AHEAD").is_ok_and(|v| opted_value(&v)) {
            return false;
        }
        if !crate::host::late() {
            tracing::warn!(
                "submit ahead (VICTORYX_SUBMIT_AHEAD): requires late submission, and VICTORYX_GPU_TIMING is set; off"
            );
            return false;
        }
        tracing::info!(
            "submit ahead (VICTORYX_SUBMIT_AHEAD=1): title queue calls run in order on vx-submit-ahead; \
             ExecuteCommandLists returns once host lists are detached"
        );
        true
    })
}

/// A call queued for `vx-submit-ahead`.
enum Work {
    /// A detached title submission.
    Lists(crate::queue::Ahead),
    /// A queue `Signal`, `Wait`, or PIX marker/event.
    Call(Box<dyn FnOnce() + Send>),
}

/// Pending calls in FIFO order, plus monotonic pushed/done counters.
struct Line {
    queue: VecDeque<(Work, Instant)>,
    pushed: u64,
    done: u64,
}

static LINE: Mutex<Line> = Mutex::new(Line { queue: VecDeque::new(), pushed: 0, done: 0 });
/// Signalled when work is pushed to [`LINE`].
static GIVEN: Condvar = Condvar::new();
/// Signalled when the worker completes work (wakes drains and full-queue waiters).
static RAN: Condvar = Condvar::new();
/// Lock-free mirror of [`Line::pushed`] and [`Line::done`] for [`busy`] (updated under [`LINE`]).
static PUSHED: AtomicU64 = AtomicU64::new(0);
static DONE: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// True on the `vx-submit-ahead` worker thread.
    static WORKER: Cell<bool> = const { Cell::new(false) };
}

fn lock() -> std::sync::MutexGuard<'static, Line> {
    LINE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether any queued calls have not yet finished running. False when off.
pub(crate) fn busy() -> bool {
    on() && PUSHED.load(SeqCst) != DONE.load(SeqCst)
}

/// Reason the title thread drained the worker ([`drain`]).
#[derive(Clone, Copy)]
pub(crate) enum Drain {
    Present = 0,
    Fence = 1,
    Release = 2,
    Other = 3,
}

// Per-interval telemetry counters.
const CALLS: usize = 0;
const LISTS: usize = 1;
const OTHER: usize = 2;
const TAKE_US: usize = 3;
const RUN_US: usize = 4;
const DELAY_US: usize = 5;
const DELAY_MOST_US: usize = 6;
const QUEUED_MOST: usize = 7;
const FULL: usize = 8;
const FULL_US: usize = 9;
const RUNS: usize = 10;
/// Drains that waited, and their microseconds, by [`Drain`] (2 slots each).
const DRAINS: usize = 11;
/// Runs begun more than [`LATE_US`] after enqueue.
const LATE: usize = DRAINS + 8;
const N: usize = LATE + 1;

/// Threshold (8 ms, half a 60 FPS frame) past which a queued run is counted late ([`LATE`]).
const LATE_US: u64 = 8_000;

static STATS: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

fn add(i: usize, n: u64) {
    STATS[i].fetch_add(n, Relaxed);
}

/// Spawns `vx-submit-ahead` once; returns false if spawning failed (calls run inline).
fn started() -> bool {
    static STARTED: OnceLock<bool> = OnceLock::new();
    *STARTED.get_or_init(|| match std::thread::Builder::new().name("vx-submit-ahead".into()).spawn(worker) {
        Ok(_) => true,
        Err(e) => {
            tracing::warn!(
                error = %e,
                "submit ahead (VICTORYX_SUBMIT_AHEAD): failed to spawn worker thread; running inline"
            );
            false
        }
    })
}

/// Enqueues `work` in FIFO order behind previously queued calls.
fn push(work: Work) {
    if !started() {
        run(work);
        return;
    }
    let mut line = lock();
    if line.queue.len() >= MOST_QUEUED {
        let began = Instant::now();
        while line.queue.len() >= MOST_QUEUED {
            line = RAN.wait(line).unwrap_or_else(|e| e.into_inner());
        }
        add(FULL, 1);
        add(FULL_US, began.elapsed().as_micros() as u64);
    }
    line.queue.push_back((work, Instant::now()));
    line.pushed += 1;
    PUSHED.store(line.pushed, SeqCst);
    STATS[QUEUED_MOST].fetch_max(line.queue.len() as u64, Relaxed);
    drop(line);
    GIVEN.notify_one();
}

/// Enqueues a detached title submission (taken starting at `began`).
pub(crate) fn push_lists(ahead: crate::queue::Ahead, began: Instant) {
    add(CALLS, 1);
    add(LISTS, ahead.lists() as u64);
    push(Work::Lists(ahead));
    add(TAKE_US, began.elapsed().as_micros() as u64);
}

/// Enqueues a queue `Signal`, `Wait`, or PIX call behind pending calls ([`busy`]).
pub(crate) fn push_call(call: impl FnOnce() + Send + 'static) {
    add(OTHER, 1);
    push(Work::Call(Box::new(call)));
}

/// Waits until every call enqueued before this point has run.
/// No-op on the worker thread itself or when the switch is off.
pub(crate) fn drain(why: Drain) {
    if !busy() || WORKER.get() {
        return;
    }
    wait_all(why);
}

fn wait_all(why: Drain) {
    let began = Instant::now();
    let mut line = lock();
    let target = line.pushed;
    if line.done >= target {
        return;
    }
    while line.done < target {
        line = RAN.wait(line).unwrap_or_else(|e| e.into_inner());
    }
    drop(line);
    add(DRAINS + 2 * why as usize, 1);
    add(DRAINS + 2 * why as usize + 1, began.elapsed().as_micros() as u64);
}

fn run(work: Work) {
    match work {
        Work::Lists(ahead) => ahead.run(),
        Work::Call(call) => call(),
    }
}

/// Worker loop for `vx-submit-ahead`: executes queued calls in strict FIFO order.
fn worker() {
    WORKER.set(true);
    crate::host::frame_thread();
    // Match the title's submit thread priority so queued submissions are not delayed behind bulk workers.
    // SAFETY: GetCurrentThread returns a valid pseudo-handle for this thread.
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    loop {
        let (work, at) = {
            let mut line = lock();
            while line.queue.is_empty() {
                line = GIVEN.wait(line).unwrap_or_else(|e| e.into_inner());
            }
            let Some((work, at)) = line.queue.pop_front() else { continue };
            (work, at)
        };
        let delay = at.elapsed().as_micros() as u64;
        add(RUNS, 1);
        add(DELAY_US, delay);
        STATS[DELAY_MOST_US].fetch_max(delay, Relaxed);
        if delay > LATE_US {
            add(LATE, 1);
        }
        let began = Instant::now();
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(work))).is_err() {
            // Mirror the title-thread FFI boundary where unwinding is impossible.
            tracing::error!(
                "submit ahead (VICTORYX_SUBMIT_AHEAD): a queued title call panicked on vx-submit-ahead; aborting"
            );
            std::process::abort();
        }
        add(RUN_US, began.elapsed().as_micros() as u64);
        {
            let mut line = lock();
            line.done += 1;
            DONE.store(line.done, SeqCst);
        }
        RAN.notify_all();
    }
}

/// Logs per-frame `VICTORYX_SUBMIT_AHEAD` telemetry alongside the periodic frame line.
pub(crate) fn line(frames: f64) {
    if !on() || frames <= 0.0 {
        return;
    }
    let s: [u64; N] = std::array::from_fn(|i| STATS[i].swap(0, Relaxed));
    let per = |v: u64| v as f64 / frames;
    let ms = |us: u64| us as f64 / 1e3 / frames;
    let runs = s[RUNS].max(1);
    let drain = |d: Drain| (per(s[DRAINS + 2 * d as usize]), ms(s[DRAINS + 2 * d as usize + 1]));
    let (present, fence, release, other) = (
        drain(Drain::Present),
        drain(Drain::Fence),
        drain(Drain::Release),
        drain(Drain::Other),
    );
    tracing::info!(
        "submit ahead (VICTORYX_SUBMIT_AHEAD), a frame over {frames:.0} frames: {:.1} title submissions ({:.1} lists) \
         and {:.1} signals and waits behind them; on the title's threads {:.3} ms taking the lists, {:.3} ms waiting \
         at present ({:.1}), {:.3} at a fence ({:.1}), {:.3} at queue release ({:.1}), {:.3} elsewhere ({:.1}), \
         {:.3} for room in a full line ({:.1}); on vx-submit-ahead {:.3} ms running them, begun {:.3} ms after \
         enqueue on average and {:.3} at most, {} runs over 8 ms late; at most {} calls waiting",
        per(s[CALLS]),
        per(s[LISTS]),
        per(s[OTHER]),
        ms(s[TAKE_US]),
        present.1,
        present.0,
        fence.1,
        fence.0,
        release.1,
        release.0,
        other.1,
        other.0,
        ms(s[FULL_US]),
        per(s[FULL]),
        ms(s[RUN_US]),
        s[DELAY_US] as f64 / 1e3 / runs as f64,
        s[DELAY_MOST_US] as f64 / 1e3,
        s[LATE],
        s[QUEUED_MOST],
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    /// The tests that share the worker's line and STATS take this first.
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn opt_in_parsing_accepts_expected_values() {
        assert!(opted_value("1"));
        assert!(opted_value(" 1 "));
        assert!(opted_value("on"));
        assert!(opted_value("ON"));
        assert!(opted_value("true"));
        assert!(!opted_value("0"));
        assert!(!opted_value("off"));
        assert!(!opted_value("false"));
        assert!(!opted_value(""));
        assert!(!opted_value("2"));
    }

    /// Calls run in strict FIFO order even past a full line, and `wait_all` waits for completion.
    #[test]
    fn calls_run_in_order_and_a_drain_waits_for_them() {
        let _one = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let seen = Arc::new(Mutex::new(Vec::new()));
        for i in 0..200u32 {
            let seen = Arc::clone(&seen);
            push(Work::Call(Box::new(move || {
                if i % 50 == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                seen.lock().unwrap().push(i);
            })));
        }
        wait_all(Drain::Other);
        assert_eq!(*seen.lock().unwrap(), (0..200).collect::<Vec<_>>());
    }

    /// Fat-LTO release micro-benchmark measuring enqueue + FIFO drain throughput
    /// for batches of 16 queued calls per frame (typical title submission cadence).
    #[test]
    #[ignore = "Fat-LTO release micro-benchmark"]
    fn bench_submitahead_frame_batch() {
        // Warm up worker thread once before timing.
        push(Work::Call(Box::new(|| {})));
        wait_all(Drain::Present);

        let frames = 500u64;
        let calls_per_frame = 16u64;
        let done = Arc::new(AtomicU64::new(0));
        let t0 = Instant::now();
        for _ in 0..frames {
            for _ in 0..calls_per_frame {
                let d = Arc::clone(&done);
                push(Work::Call(Box::new(move || {
                    d.fetch_add(1, Ordering::Relaxed);
                })));
            }
            wait_all(Drain::Present);
        }
        let elapsed = t0.elapsed();
        assert_eq!(done.load(Ordering::Relaxed), frames * calls_per_frame);
        let us_per_frame = elapsed.as_secs_f64() * 1e6 / frames as f64;
        let us_per_call = elapsed.as_secs_f64() * 1e6 / (frames * calls_per_frame) as f64;
        eprintln!(
            "BENCH submitahead 16calls/frame: {us_per_frame:.2} us/frame ({us_per_call:.2} us/call, {frames} frames)"
        );
    }

    /// The switch, the worker's line and the telemetry counters, end to end on the
    /// real `vx-submit-ahead` worker: `on()` with the switch and late submission on,
    /// `busy()` around a queued call, a late run, `drain` on the title's thread and
    /// on the worker, and `line()` swapping the counters out.
    #[test]
    fn switch_busy_drain_counters_and_line() {
        let _one = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let snap = || -> [u64; N] { std::array::from_fn(|i| STATS[i].load(Ordering::Relaxed)) };

        let saved = std::env::var_os("VICTORYX_SUBMIT_AHEAD");
        // SAFETY: serialized under TEST_LOCK; no other test in this binary reads these variables.
        unsafe {
            std::env::set_var("VICTORYX_SUBMIT_AHEAD", "1");
            std::env::remove_var("VICTORYX_GPU_TIMING");
        }
        assert!(on());
        assert!(on());
        assert!(!busy());
        assert!(!WORKER.with(|w| w.get()));

        // Two calls: the first blocks the worker, the second waits more than LATE_US behind it.
        let before = snap();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        push_call(move || {
            rx.recv().unwrap();
        });
        let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&ran);
        push_call(move || flag.store(true, Ordering::Relaxed));
        // Release the blocked call from another thread so the wait below is inside wait_all first.
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(15));
            let _ = tx.send(());
        });
        wait_all(Drain::Release);
        assert!(ran.load(Ordering::Relaxed));
        assert!(!busy());
        let after = snap();
        assert_eq!(after[OTHER] - before[OTHER], 2);
        assert_eq!(after[RUNS] - before[RUNS], 2);
        assert_eq!(after[CALLS], before[CALLS]);
        assert_eq!(after[LISTS], before[LISTS]);
        assert_eq!(
            after[DRAINS + 2 * Drain::Release as usize]
                - before[DRAINS + 2 * Drain::Release as usize],
            1
        );
        assert!(
            after[LATE] - before[LATE] >= 1,
            "the second call waited more than 8 ms to run"
        );
        assert!(after[DELAY_MOST_US] >= LATE_US);

        // Busy around a queued call; `drain` on the title's thread waits for it.
        let before = snap();
        push_call(|| std::thread::sleep(std::time::Duration::from_millis(25)));
        assert!(busy());
        drain(Drain::Present);
        assert!(!busy());
        let after = snap();
        assert_eq!(after[RUNS] - before[RUNS], 1);
        assert_eq!(
            after[DRAINS + 2 * Drain::Present as usize]
                - before[DRAINS + 2 * Drain::Present as usize],
            1
        );
        assert_eq!(
            after[DRAINS + 2 * Drain::Fence as usize],
            before[DRAINS + 2 * Drain::Fence as usize]
        );

        // On the worker thread `drain` returns at once, even with work still queued.
        let before = snap();
        push_call(|| {
            assert!(WORKER.with(|w| w.get()));
            drain(Drain::Other);
        });
        wait_all(Drain::Fence);
        let after = snap();
        assert_eq!(after[RUNS] - before[RUNS], 1);
        assert_eq!(
            after[DRAINS + 2 * Drain::Fence as usize] - before[DRAINS + 2 * Drain::Fence as usize],
            1
        );
        assert_eq!(
            after[DRAINS + 2 * Drain::Other as usize],
            before[DRAINS + 2 * Drain::Other as usize]
        );

        // `line` with no frames leaves the counters; with frames it swaps them all out.
        let before = snap();
        line(0.0);
        line(-3.0);
        assert_eq!(snap(), before);
        line(4.0);
        assert_eq!(snap(), [0; N]);
        line(1.0);
        assert_eq!(snap(), [0; N]);

        match saved {
            // SAFETY: as above.
            Some(v) => unsafe { std::env::set_var("VICTORYX_SUBMIT_AHEAD", v) },
            // SAFETY: as above.
            None => unsafe { std::env::remove_var("VICTORYX_SUBMIT_AHEAD") },
        }
    }
}
