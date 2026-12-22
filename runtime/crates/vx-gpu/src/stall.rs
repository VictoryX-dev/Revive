//! What our threads are waiting for when the title stops making frames.
//!
//! Each thread that waits at one of our locks or conditions notes what it
//! waits for in a slot of its own ([`doing`]: a word, an address or number,
//! and since when), and puts back what it noted before when the wait ends.
//! The noting is a few atomic stores, made only where a thread is about to
//! block (a lock found held, a condition waited on), so it costs nothing
//! on the paths that do not wait.
//!
//! A thread of ours ([`start`]) looks at the frame count once a second.
//! When no frame has begun for `VICTORYX_STALL_S` seconds (20 by default; 0
//! turns it off) it says, once per stall, every slot that is not idle: the
//! thread (its id and name), what it waits for, where, and for how long;
//! and the state of the locks it can look at without waiting (the guards'
//! and the journal's: held or free, and the thread that last took each).
//! One run stopped for 4 min 30 s with nothing said; this says who waits for
//! whom.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

/// What a thread is doing, as noted in its slot.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub(crate) enum Doing {
    /// Nothing noted (running, or never waited).
    Nothing = 0,
    /// A kept thread with nothing to do (`crate::shadow`'s wide refresh).
    Idle,
    /// Waiting for the guards' lock (`crate::watch`).
    GuardsLock,
    /// Waiting for the write-watch journal's lock.
    JournalLock,
    /// Waiting to read title memory in place while the runtime changes its
    /// mapping (argument: the address).
    ReadingWait,
    /// The runtime waiting to change title memory's mapping until reads in
    /// place end (argument: the address).
    ChangeWait,
    /// Our handler of a write to a guarded block (argument: the address).
    Handler,
    /// Waiting for the card (a fence).
    CardWait,
    /// Waiting for the line of submissions sent ahead to move (a flight
    /// landed, joined, or the relay moved).
    LineWait,
    /// Waiting for the other threads' jobs of a wide refresh.
    WideWait,
    /// Waiting for a pipeline another thread makes.
    PipelineWait,
    /// Making a pipeline on this thread (a draw or dispatch waits for it).
    PipelineMake,
}

impl Doing {
    fn from(n: u32) -> Doing {
        const ALL: [Doing; 12] = [
            Doing::Nothing,
            Doing::Idle,
            Doing::GuardsLock,
            Doing::JournalLock,
            Doing::ReadingWait,
            Doing::ChangeWait,
            Doing::Handler,
            Doing::CardWait,
            Doing::LineWait,
            Doing::WideWait,
            Doing::PipelineWait,
            Doing::PipelineMake,
        ];
        ALL.get(n as usize).copied().unwrap_or(Doing::Nothing)
    }
}

/// Threads with a slot at most; later ones note nothing.
const SLOTS: usize = 256;

/// A cache line of its own: only its thread writes it, and a slot shared
/// a line with two others before (each store of one thread took the line
/// from the others).
#[repr(align(64))]
struct Slot {
    /// The thread's id (0: free).
    thread: AtomicU32,
    what: AtomicU32,
    arg: AtomicU64,
    /// Milliseconds since the process's clock began, as [`COARSE`] had it.
    since: AtomicU64,
    /// Coarse timestamp when this thread last took the shared journal read lock,
    /// kept in its private cache line to avoid bouncing [`TAKER`] across readers.
    journal_at: AtomicU64,
    /// Notes made ([`doing`]) and locks taken ([`took`]) by the thread
    /// (diagnostics; only the thread itself counts, with a plain store).
    #[cfg(feature = "diagnostics")]
    counts: [AtomicU64; 2],
}

static SLOT: [Slot; SLOTS] = [const {
    Slot {
        thread: AtomicU32::new(0),
        what: AtomicU32::new(0),
        arg: AtomicU64::new(0),
        since: AtomicU64::new(0),
        journal_at: AtomicU64::new(0),
        #[cfg(feature = "diagnostics")]
        counts: [const { AtomicU64::new(0) }; 2],
    }
}; SLOTS];

/// The process's clock in milliseconds ([`now_ms`]) as the thread that
/// watches for stalls last read it (every 100 ms): what a note stores,
/// with no clock read of its own. One run: 8,346 notes and 26,239 locks
/// taken a frame, each with a read of the clock.
static COARSE: AtomicU64 = AtomicU64::new(0);

/// [`COARSE`], or the clock itself while nothing keeps it (the watching
/// thread not started, or `VICTORYX_STALL_S=0`).
fn coarse() -> u64 {
    match COARSE.load(Relaxed) {
        0 => now_ms(),
        at => at,
    }
}
static TAKEN: AtomicU32 = AtomicU32::new(0);

/// The slots that note a wait now (not nothing, not idle): thread id, what
/// ([`Doing`] as a number) and the argument, for the benchmark's wait
/// sampler (`crate::framerec`). Relaxed loads only.
pub(crate) fn waits_now(out: &mut Vec<(u32, u32, u64)>) {
    out.clear();
    let n = (TAKEN.load(Relaxed) as usize).min(SLOTS);
    for slot in &SLOT[..n] {
        let thread = slot.thread.load(Relaxed);
        let what = slot.what.load(Relaxed);
        if thread != 0 && what > Doing::Idle as u32 {
            out.push((thread, what, slot.arg.load(Relaxed)));
        }
    }
}

/// [`Doing`] by its number, as a word (`crate::framerec`).
pub(crate) fn doing_name(what: u32) -> &'static str {
    match Doing::from(what) {
        Doing::Nothing => "nothing",
        Doing::Idle => "idle",
        Doing::GuardsLock => "guards_lock",
        Doing::JournalLock => "journal_lock",
        Doing::ReadingWait => "reading_wait",
        Doing::ChangeWait => "change_wait",
        Doing::Handler => "write_handler",
        Doing::CardWait => "card_wait",
        Doing::LineWait => "line_wait",
        Doing::WideWait => "wide_wait",
        Doing::PipelineWait => "pipeline_wait",
        Doing::PipelineMake => "pipeline_make",
    }
}

thread_local! {
    /// This thread's slot (`u32::MAX`: none yet; `SLOTS`: none left).
    static MINE: std::cell::Cell<u32> = const { std::cell::Cell::new(u32::MAX) };
}

fn now_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

fn thread_id() -> u32 {
    // SAFETY: a plain query.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

fn slot() -> Option<&'static Slot> {
    let i = MINE.try_with(|m| {
        if m.get() == u32::MAX {
            let i = TAKEN.fetch_add(1, Relaxed).min(SLOTS as u32);
            if (i as usize) < SLOTS {
                SLOT[i as usize].thread.store(thread_id(), Relaxed);
            }
            m.set(i);
        }
        m.get()
    });
    i.ok().and_then(|i| SLOT.get(i as usize))
}

/// What [`doing`] returns: puts the slot back as it was when dropped.
pub(crate) struct Noted {
    before: Option<(u32, u64, u64)>,
    /// The profiler's zone of it (`vx_tracy`).
    #[allow(dead_code)]
    zone: vx_tracy::Zone,
}

/// The profiler's zone of `what`.
fn zone(what: Doing) -> vx_tracy::Zone {
    use vx_tracy::location as at;
    if !vx_tracy::connected() {
        return vx_tracy::Zone::off();
    }
    vx_tracy::Zone::at(match what {
        Doing::Nothing => return vx_tracy::Zone::off(),
        Doing::Idle => at!("idle"),
        Doing::GuardsLock => at!("wait: the guards' lock"),
        Doing::JournalLock => at!("wait: the write-watch journal's lock"),
        Doing::ReadingWait => at!("wait: reading in place while the mapping changes"),
        Doing::ChangeWait => at!("wait: a mapping change until reads in place end"),
        Doing::Handler => at!("guard fault: a write to a guarded block"),
        Doing::CardWait => at!("wait: the card (a fence)"),
        Doing::LineWait => at!("wait: the line of flights"),
        Doing::WideWait => at!("wait: the other threads' refresh jobs"),
        Doing::PipelineWait => at!("pipeline: wait for another thread's"),
        Doing::PipelineMake => at!("pipeline: make here"),
    })
}

impl Drop for Noted {
    fn drop(&mut self) {
        if let (Some((what, arg, since)), Some(s)) = (self.before, slot()) {
            s.what.store(what, Relaxed);
            s.arg.store(arg, Relaxed);
            s.since.store(since, Relaxed);
        }
    }
}

/// Notes in this thread's slot that it is doing `what` (at `arg`) until
/// what this returns is dropped: plain stores into the thread's own cache
/// line, the time from [`COARSE`].
pub(crate) fn doing(what: Doing, arg: u64) -> Noted {
    let zone = zone(what);
    let Some(s) = slot() else {
        return Noted { before: None, zone };
    };
    #[cfg(feature = "diagnostics")]
    s.counts[0].store(s.counts[0].load(Relaxed) + 1, Relaxed);
    let before = (s.what.load(Relaxed), s.arg.load(Relaxed), s.since.load(Relaxed));
    s.arg.store(arg, Relaxed);
    s.since.store(coarse(), Relaxed);
    s.what.store(what as u32, Relaxed);
    Noted { before: Some(before), zone }
}

/// Diagnostics: notes made ([`doing`]) and locks taken ([`took`]) since
/// the last call, all threads: summed from the slots.
#[cfg(feature = "diagnostics")]
pub(crate) fn notes() -> [u64; 2] {
    static LAST: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    let taken = (TAKEN.load(Relaxed) as usize).min(SLOTS);
    std::array::from_fn(|i| {
        let all: u64 = SLOT[..taken].iter().map(|s| s.counts[i].load(Relaxed)).sum();
        all.saturating_sub(LAST[i].swap(all, Relaxed))
    })
}

/// Cache-line-isolated record of the thread that last took an exclusive lock
/// of [`crate::watch`] (0 the guards', 1 the journal's) and when ([`COARSE`]).
#[repr(align(64))]
pub(crate) struct Taker([AtomicU64; 2]);

pub(crate) static TAKER: [Taker; 2] = [const { Taker([const { AtomicU64::new(0) }; 2]) }; 2];

/// This thread took exclusive lock `which` of [`TAKER`]. Stored only where it
/// changes: a thread that takes the lock again and again within the same
/// tenth of a second reads the line and leaves it shared.
pub(crate) fn took(which: usize) {
    #[cfg(feature = "diagnostics")]
    if let Some(s) = slot() {
        s.counts[1].store(s.counts[1].load(Relaxed) + 1, Relaxed);
    }
    let (thread, at) = (u64::from(thread_id()), coarse());
    let entry = &TAKER[which].0;
    if entry[0].load(Relaxed) != thread {
        entry[0].store(thread, Relaxed);
    }
    if entry[1].load(Relaxed) != at {
        entry[1].store(at, Relaxed);
    }
}

/// This thread took the shared read lock of the journal (`which == 1`):
/// records the coarse timestamp in its own cache-padded [`Slot`] so concurrent
/// readers never bounce a shared [`TAKER`] cache line between cores.
pub(crate) fn took_shared(which: usize) {
    if let Some(s) = slot() {
        #[cfg(feature = "diagnostics")]
        s.counts[1].store(s.counts[1].load(Relaxed) + 1, Relaxed);
        if which == 1 {
            let at = coarse();
            if s.journal_at.load(Relaxed) != at {
                s.journal_at.store(at, Relaxed);
            }
            return;
        }
    }
    took(which);
}

/// The seconds without a new frame after which the stall is said
/// (`VICTORYX_STALL_S`, 20 by default; 0: never).
fn after_s() -> u64 {
    static S: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *S.get_or_init(|| parse_stall_s(std::env::var("VICTORYX_STALL_S").ok().as_deref()))
}

/// `VICTORYX_STALL_S`'s value in seconds, 20 when unset or not a number.
/// Trimmed like the other env numbers: `set VICTORYX_STALL_S=0 && ...` in
/// cmd keeps the space, and a padded `0` must still turn the watcher off.
fn parse_stall_s(value: Option<&str>) -> u64 {
    value.and_then(|v| v.trim().parse().ok()).unwrap_or(20)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_stall_s_reads_a_padded_number_and_defaults_to_20() {
        assert_eq!(parse_stall_s(None), 20);
        assert_eq!(parse_stall_s(Some("30")), 30);
        assert_eq!(parse_stall_s(Some(" 30 ")), 30);
        assert_eq!(parse_stall_s(Some("0 ")), 0); // padded 0 still disables: start() checks == 0
        assert_eq!(parse_stall_s(Some("soon")), 20);
        assert_eq!(parse_stall_s(Some("-1")), 20);
    }

    #[test]
    fn title_threads_are_sampled_at_5_s_or_at_an_earlier_report() {
        assert_eq!(sample_after_s(20), 5);
        assert_eq!(sample_after_s(60), 5);
        assert_eq!(sample_after_s(3), 3);
    }

    #[test]
    fn sampling_without_a_sampler_does_nothing() {
        // No sampler registered in unit tests: returns at once.
        sample_title("test");
    }

    #[test]
    fn taker_and_slot_are_cache_line_isolated_and_took_shared_stays_local() {
        assert_eq!(align_of::<Taker>(), 64);
        assert_eq!(size_of::<Taker>(), 64);
        assert_eq!(align_of::<Slot>(), 64);
        assert_eq!(size_of::<Slot>(), 64);

        COARSE.store(12345, Relaxed);
        let before = (TAKER[1].0[0].load(Relaxed), TAKER[1].0[1].load(Relaxed));
        took_shared(1);
        let after = (TAKER[1].0[0].load(Relaxed), TAKER[1].0[1].load(Relaxed));
        assert_eq!(before, after, "took_shared(1) must not write shared TAKER[1]");
        assert_eq!(slot().unwrap().journal_at.load(Relaxed), 12345);
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_atomics_and_took_shared() {
        use std::sync::Barrier;
        use std::time::Instant;

        const THREADS: usize = 8;
        const ITERS: usize = 2_000_000;

        // 1. stall::took(1) vs stall::took_shared(1) across 8 concurrent reader threads.
        COARSE.store(99_999, Relaxed);
        let run_stall = |shared: bool| -> f64 {
            let barrier = Barrier::new(THREADS);
            let t0 = Instant::now();
            std::thread::scope(|s| {
                for _ in 0..THREADS {
                    let b = &barrier;
                    s.spawn(move || {
                        let _ = slot();
                        b.wait();
                        if shared {
                            for _ in 0..ITERS {
                                took_shared(1);
                            }
                        } else {
                            for _ in 0..ITERS {
                                took(1);
                            }
                        }
                    });
                }
            });
            t0.elapsed().as_secs_f64() * 1e3
        };
        let took_ms = run_stall(false);
        let shared_ms = run_stall(true);

        // 2. Per-draw global fetch_add(1) vs per-list local counter flushed every 64 draws.
        static UNBATCHED: AtomicU64 = AtomicU64::new(0);
        #[repr(align(64))]
        struct Pad(AtomicU64);
        static BATCHED: Pad = Pad(AtomicU64::new(0));

        let run_draws = |batched: bool| -> f64 {
            let barrier = Barrier::new(THREADS);
            let t0 = Instant::now();
            std::thread::scope(|s| {
                for _ in 0..THREADS {
                    let b = &barrier;
                    s.spawn(move || {
                        b.wait();
                        if batched {
                            let mut local = 0u64;
                            for i in 0..ITERS {
                                local += 1;
                                if (i & 63) == 63 {
                                    BATCHED.0.fetch_add(local, Relaxed);
                                    local = 0;
                                }
                            }
                            if local != 0 {
                                BATCHED.0.fetch_add(local, Relaxed);
                            }
                        } else {
                            for _ in 0..ITERS {
                                UNBATCHED.fetch_add(1, Relaxed);
                            }
                        }
                    });
                }
            });
            t0.elapsed().as_secs_f64() * 1e3
        };
        let unbatched_ms = run_draws(false);
        let batched_ms = run_draws(true);

        // 3. False-shared adjacent read-mostly flag + hot counter vs 64B-padded.
        #[repr(C)]
        struct SharedLine {
            flag: AtomicU64,
            hot: AtomicU64,
        }
        #[repr(C)]
        struct PaddedLines {
            flag: Pad,
            hot: Pad,
        }
        let false_shared = SharedLine { flag: AtomicU64::new(1), hot: AtomicU64::new(0) };
        let padded = PaddedLines { flag: Pad(AtomicU64::new(1)), hot: Pad(AtomicU64::new(0)) };

        let run_fs = |use_pad: bool| -> f64 {
            let barrier = Barrier::new(THREADS);
            let t0 = Instant::now();
            std::thread::scope(|s| {
                for tid in 0..THREADS {
                    let b = &barrier;
                    let fs = &false_shared;
                    let p = &padded;
                    s.spawn(move || {
                        b.wait();
                        let mut sum = 0u64;
                        if tid < THREADS / 2 {
                            // Readers polling the read-mostly flag (e.g. STATE / OWNED_WAITING / HAS_WAITING).
                            for _ in 0..ITERS {
                                sum += if use_pad { p.flag.0.load(Relaxed) } else { fs.flag.load(Relaxed) };
                            }
                        } else {
                            // Writers updating adjacent counter (e.g. PENDING / FINISHED / OWNED_UPLOADS).
                            for _ in 0..ITERS {
                                sum += if use_pad {
                                    p.hot.0.fetch_add(1, Relaxed)
                                } else {
                                    fs.hot.fetch_add(1, Relaxed)
                                };
                            }
                        }
                        std::hint::black_box(sum);
                    });
                }
            });
            t0.elapsed().as_secs_f64() * 1e3
        };
        let fs_ms = run_fs(false);
        let pad_ms = run_fs(true);

        eprintln!(
            "8-thread atomic contention benchmarks ({ITERS} ops/thread):\n  \
             stall::took(1) vs took_shared(1): {took_ms:.1} ms -> {shared_ms:.1} ms ({:.2}x)\n  \
             DRAWN per-draw vs per-list(64)  : {unbatched_ms:.1} ms -> {batched_ms:.1} ms ({:.2}x)\n  \
             False-shared vs align(64) flag  : {fs_ms:.1} ms -> {pad_ms:.1} ms ({:.2}x)",
            took_ms / shared_ms,
            unbatched_ms / batched_ms,
            fs_ms / pad_ms,
        );
    }
}

/// Starts the thread that watches for stalls, once.
pub(crate) fn start() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    if after_s() == 0 {
        return;
    }
    ONCE.call_once(|| {
        COARSE.store(now_ms(), Relaxed);
        let _ = std::thread::Builder::new().name("vx-stall".into()).spawn(|| {
            let mut frame = crate::frame::current();
            let mut since = std::time::Instant::now();
            // Said at the time, and once more at three times it (what
            // moved between the two tells a slow wait from a stuck one).
            let mut said = 0;
            // The title's threads sampled this stall ([`sample_title`]).
            let mut sampled = false;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(100));
                COARSE.store(now_ms(), Relaxed);
                crate::host::tick();
                let now = crate::frame::current();
                if now != frame {
                    (frame, since, said, sampled) = (now, std::time::Instant::now(), 0, false);
                    continue;
                }
                let s = since.elapsed().as_secs();
                if !sampled && s >= sample_after_s(after_s()) {
                    sampled = true;
                    sample_title(&format!("no frame begun for {s} s (frame {frame})"));
                }
                if (said == 0 && s >= after_s()) || (said == 1 && s >= 3 * after_s()) {
                    said += 1;
                    say(&format!("no frame begun for {s} s (frame {frame})"));
                    if said == 2 {
                        stacks("still no frame");
                    }
                }
            }
        });
    });
}

/// The seconds without a frame after which the title's threads are
/// sampled: 5, well before the report at `VICTORYX_STALL_S` (20) and the
/// title's own watchdog (which ended four of our runs after about 20 s,
/// with nothing to say which title job had stopped); never later than the
/// report when `VICTORYX_STALL_S` is set below 5.
const SAMPLE_AFTER_S: u64 = 5;

fn sample_after_s(report_s: u64) -> u64 {
    SAMPLE_AFTER_S.min(report_s)
}

/// What samples the title's threads (`vx_loader::sample_title_threads`,
/// [`title_samples_with`]): a line per thread in title code.
static TITLE_SAMPLES: std::sync::OnceLock<fn() -> Vec<String>> = std::sync::OnceLock::new();

/// Keeps `sample` for [`sample_title`].
pub(crate) fn title_samples_with(sample: fn() -> Vec<String>) {
    let _ = TITLE_SAMPLES.set(sample);
}

/// Where each title thread is, once per stall: its instruction pointer and
/// the title return addresses on its stack, the known title functions
/// named (the vehicle pool's, the title's lock). Each thread is stopped for
/// a few microseconds, once; nothing runs until a stall.
fn sample_title(why: &str) {
    let Some(sample) = TITLE_SAMPLES.get() else { return };
    let lines = sample();
    if lines.is_empty() {
        return;
    }
    let head = format!("stall: {why}; where the title's threads are");
    to_stalls_log(&head, &lines);
    tracing::warn!("{head}");
    for line in &lines {
        tracing::warn!("  stall: {line}");
    }
}

/// Appends `head` and `lines` to `stalls.log` in `VICTORYX_DATA_DIR`, if
/// set: first, since if what stopped the title is the log itself (a writer
/// that no longer reads the output), the log lines never come out.
fn to_stalls_log<'a>(head: &str, lines: impl IntoIterator<Item = &'a String>) {
    let Some(dir) = std::env::var_os("VICTORYX_DATA_DIR") else { return };
    use std::io::Write;
    if let Ok(mut file) =
        std::fs::OpenOptions::new().create(true).append(true).open(std::path::Path::new(&dir).join("stalls.log"))
    {
        let _ = writeln!(file, "{head}");
        for line in lines {
            let _ = writeln!(file, "  {line}");
        }
    }
}

/// What prints every thread's stack (`vx_loader::dump_stacks`,
/// [`stacks_with`]).
static STACKS: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Keeps `dump` for [`stacks`].
pub(crate) fn stacks_with(dump: fn()) {
    let _ = STACKS.set(dump);
}

/// Every thread's stack, once per run: where each thread waits during a
/// stall (at a lock of ours, the title's, or in the system). At the second
/// report of a stall, three times `VICTORYX_STALL_S` without a frame: a
/// title that has stopped for good says nothing else, and no debugger
/// attaches from outside under Proton. `VICTORYX_STACKS` (diagnostics
/// builds) prints them at set times instead.
fn stacks(why: &str) {
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let Some(dump) = STACKS.get() else { return };
    if DONE.swap(true, Relaxed) {
        return;
    }
    tracing::warn!("stall: {why}; every thread's stack follows (said once)");
    dump();
}

/// The name a thread was given (`SetThreadDescription`), if any.
fn name_of(thread: u32) -> String {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{GetThreadDescription, OpenThread, THREAD_QUERY_LIMITED_INFORMATION};
    // SAFETY: a handle opened and closed here; the description is the
    // system's string, freed with `LocalFree`.
    unsafe {
        let handle = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, thread);
        if handle.is_null() {
            return String::new();
        }
        let mut text: *mut u16 = std::ptr::null_mut();
        let ok = GetThreadDescription(handle, &mut text) >= 0 && !text.is_null();
        let mut name = String::new();
        if ok {
            let mut n = 0;
            while *text.add(n) != 0 && n < 256 {
                n += 1;
            }
            name = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
            windows_sys::Win32::Foundation::LocalFree(text.cast());
        }
        CloseHandle(handle);
        name
    }
}

/// Says what every thread with a slot is waiting for, and the locks'
/// state, under `why`.
pub(crate) fn say(why: &str) {
    let now = now_ms();
    let taken = (TAKEN.load(Relaxed) as usize).min(SLOTS);
    let mut lines = Vec::new();
    let mut idle = 0;
    for s in &SLOT[..taken] {
        let what = Doing::from(s.what.load(Relaxed));
        match what {
            Doing::Nothing => continue,
            Doing::Idle => {
                idle += 1;
                continue;
            }
            _ => {}
        }
        let thread = s.thread.load(Relaxed);
        let arg = s.arg.load(Relaxed);
        let at = format!("at {arg:#x}");
        lines.push(format!(
            "thread {thread} \"{}\": {what:?} {at} for {} ms",
            name_of(thread),
            now.saturating_sub(s.since.load(Relaxed))
        ));
    }
    // What waiting queues hold: a title thread may wait for a fence whose
    // signal a queue holds behind a wait (`crate::queue::held_report`).
    let queues = crate::queue::held_report();
    let locks = crate::watch::locks_state();
    let taker = |w: usize| {
        let (mut t, mut at) = (TAKER[w].0[0].load(Relaxed), TAKER[w].0[1].load(Relaxed));
        if w == 1 {
            for s in &SLOT[..taken] {
                let s_at = s.journal_at.load(Relaxed);
                if s_at > at {
                    at = s_at;
                    t = u64::from(s.thread.load(Relaxed));
                }
            }
        }
        format!("last taken by thread {t} \"{}\" {} ms ago", name_of(t as u32), now.saturating_sub(at))
    };
    let head = format!(
        "stall: {why}; {}; {} threads of ours noted a wait ({idle} more idle); guards' lock {} ({}), journal's {} ({}); {}",
        crate::host::submitting_now(),
        lines.len(),
        if locks.0 { "held" } else { "free" },
        taker(0),
        if locks.1 { "held" } else { "free" },
        taker(1),
        locks.2
    );
    // Into a file of its own first ([`to_stalls_log`]).
    to_stalls_log(&head, lines.iter().chain(&queues));
    tracing::warn!("{head}");
    for line in lines.iter().chain(&queues) {
        tracing::warn!("  stall: {line}");
    }
}
