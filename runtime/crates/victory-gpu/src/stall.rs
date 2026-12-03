//! A watchdog of our own long waits and work (`VICTORY_STALL_MS`, 2000; `0`:
//! off), in every build.
//!
//! Run of 2026-11-28 05:06: the card was lost (`DXGI_ERROR_DEVICE_HUNG`)
//! after the submitting thread had been preparing one submission for 12.9 s,
//! and nothing in the log said where it stood. Now the places where a thread
//! of ours (or a title's thread in a wait of ours) can stand for long say so
//! while they do ([`enter`]): a submission being prepared, a wait for
//! landings, a landing, the relay's waits for the card and for its fetches,
//! a read of title memory or a change of its mapping waiting for the other,
//! a texture copied back, a lock held by another thread, the title's present
//! and its room in the line. A thread looks at them four times a second; one
//! that has gone on for longer than the limit gets one report, before the
//! card's own timeout ends the run: every such place under way with its
//! thread and age and what it waits for, the spike recorder's sums of the
//! frame so far, and every thread's stack (`victory_loader::dump_stacks`,
//! through [`on_stall`]). At most one report in 10 s.
//!
//! Each place costs a compare-and-swap and four stores going in, two
//! stores going out, and a clock read; none is on a path taken more than a
//! few hundred times a frame.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use std::sync::OnceLock;
use std::time::Instant;

/// What a place is (the first number of [`enter`]).
pub(crate) mod what {
    pub(crate) const SUBMIT: u32 = 1;
    pub(crate) const SETTLE: u32 = 2;
    pub(crate) const SETTLE_CARD: u32 = 3;
    pub(crate) const LANDING: u32 = 4;
    pub(crate) const RELAY_CARD: u32 = 5;
    pub(crate) const RELAY_FETCH: u32 = 6;
    pub(crate) const MAP_READ: u32 = 7;
    pub(crate) const MAP_CHANGE: u32 = 8;
    pub(crate) const TEXBACK: u32 = 9;
    pub(crate) const LOCK: u32 = 10;
    pub(crate) const TITLE_PRESENT: u32 = 11;
    pub(crate) const TITLE_ROOM: u32 = 12;
    pub(crate) const MAP_HELD: u32 = 13;
    pub(crate) const RECORDING: u32 = 14;
}

/// What a place under way says of itself, from its two numbers.
fn describe(what: u32, a: u64, b: u64) -> String {
    match what {
        what::SUBMIT => format!("preparing a submission of {a} lists"),
        what::SETTLE => format!("waiting for landings ({})", why(a as usize)),
        what::SETTLE_CARD => format!("waiting for the card to run {b} flights ({})", why(a as usize)),
        what::LANDING => format!("landing {a} flights ({b} things of the line)"),
        what::RELAY_CARD => format!("the relay waiting for the card to reach {a} (it is at {b})"),
        what::RELAY_FETCH => format!("the relay waiting for its fetch of {a} pieces of card copies"),
        what::MAP_READ => format!("a read of title memory {a:#x}..{b:#x} waiting for a change of its mapping"),
        what::MAP_CHANGE => format!("a change of mapping at {a:#x} ({b} ranges) waiting for reads under way"),
        what::MAP_HELD => format!("a change of mapping at {a:#x} ({b} ranges) holding the mapping"),
        what::TEXBACK => format!("a texture copied back into title memory at {a:#x} +{b:#x}"),
        what::LOCK => format!("waiting for {}", crate::spikes::label(a as usize)),
        what::TITLE_PRESENT => String::from("the title's present waiting for ours to send the one before"),
        what::TITLE_ROOM => String::from("the title's submission waiting for room in the line"),
        what::RECORDING => format!("waiting for {a} lists' recording by threads of ours (VICTORY_THIN)"),
        _ => format!("something ({what}, {a:#x}, {b:#x})"),
    }
}

/// The settle causes (`host.rs` `WHY_`), by number.
fn why(why: usize) -> &'static str {
    match why {
        2 => "a synchronous submission, a present or the sweep",
        3 => "the card had run them",
        4 => "a memory value",
        5 => "title memory changed under shader writes",
        6 => "title memory read",
        7 => "a step of ours",
        8 => "lists in the air",
        9 => "bottom-of-pipe writes",
        10 => "a blocking fence wait",
        _ => "another reason",
    }
}

const SLOTS: usize = 256;

struct Slot {
    taken: AtomicBool,
    thread: AtomicU32,
    what: AtomicU32,
    a: AtomicU64,
    b: AtomicU64,
    /// When it began (µs since [`epoch`], 0: not under way).
    since: AtomicU64,
    /// The `since` already reported.
    said: AtomicU64,
}

static SLOT: [Slot; SLOTS] = [const {
    Slot {
        taken: AtomicBool::new(false),
        thread: AtomicU32::new(0),
        what: AtomicU32::new(0),
        a: AtomicU64::new(0),
        b: AtomicU64::new(0),
        since: AtomicU64::new(0),
        said: AtomicU64::new(0),
    }
}; SLOTS];

/// The limit in µs (`VICTORY_STALL_MS`, 2000 ms; 0: off).
fn limit_us() -> u64 {
    static LIMIT: OnceLock<u64> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        std::env::var("VICTORY_STALL_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(2000) * 1000
    })
}

fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

fn now_us() -> u64 {
    epoch().elapsed().as_micros() as u64 + 1
}

/// What reports a stall beside the log: every thread's stack.
static DUMP: OnceLock<fn()> = OnceLock::new();

/// Sets what a stall's report does beside its lines (the runtime's dump of
/// every thread's stack).
pub fn on_stall(dump: fn()) {
    let _ = DUMP.set(dump);
    // Started here, at the device's making: [`enter`] is also called from
    // the write-fault handler, where no thread may be made (nor the
    // environment read).
    limit_us();
    remap_slow_us();
    epoch();
    if limit_us() != 0 || remap_slow_us() != 0 {
        watchdog();
    }
}

/// A place under way, until dropped.
pub(crate) struct Stall(usize);

impl Drop for Stall {
    fn drop(&mut self) {
        if let Some(slot) = SLOT.get(self.0) {
            slot.since.store(0, Release);
            slot.taken.store(false, Release);
        }
    }
}

/// The calling thread is at place `what` (with its two numbers) until what
/// this returns is dropped.
#[inline]
pub(crate) fn enter(what: u32, a: u64, b: u64) -> Stall {
    // (Not watched before [`on_stall`] started the watchdog.)
    if !STARTED.load(Relaxed) {
        return Stall(usize::MAX);
    }
    let thread = thread_id();
    let first = thread as usize % SLOTS;
    for k in 0..SLOTS {
        let i = (first + k) % SLOTS;
        let slot = &SLOT[i];
        if slot.taken.compare_exchange(false, true, Acquire, Relaxed).is_ok() {
            slot.thread.store(thread, Relaxed);
            slot.what.store(what, Relaxed);
            slot.a.store(a, Relaxed);
            slot.b.store(b, Relaxed);
            slot.since.store(now_us(), Release);
            return Stall(i);
        }
    }
    // All taken: not watched.
    Stall(usize::MAX)
}

#[cfg(windows)]
fn thread_id() -> u32 {
    // SAFETY: a plain query.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

#[cfg(not(windows))]
fn thread_id() -> u32 {
    0
}

/// Whether the watchdog runs ([`on_stall`]).
static STARTED: AtomicBool = AtomicBool::new(false);

/// Starts the thread that looks, once.
fn watchdog() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        STARTED.store(true, Release);
        let _ = std::thread::Builder::new().name("victory-stall-watch".into()).spawn(|| {
            let mut said_at = 0u64;
            let mut slow = Slow::default();
            // Every 250 ms; every 5 ms while slow changes of mapping are
            // caught (`VICTORY_REMAP_SLOW_MS`), which last tens of ms.
            let (step, stalls_every) = if remap_slow_us() != 0 { (5, 50) } else { (250, 1) };
            let mut round = 0u64;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(step));
                round += 1;
                let now = now_us();
                let report = look_slow_remap(now, remap_slow_us(), &mut slow).or_else(|| {
                    if round % stalls_every == 0 { look(now, limit_us(), &mut said_at) } else { None }
                });
                if let Some(report) = report {
                    for line in report {
                        tracing::warn!("{line}");
                    }
                    if let Some(dump) = DUMP.get() {
                        dump();
                    }
                }
            }
        });
    });
}

/// The places under way now: (slot, thread, what, a, b, since).
fn under_way() -> Vec<(usize, u32, u32, u64, u64, u64)> {
    let mut found = Vec::new();
    for (i, slot) in SLOT.iter().enumerate() {
        let since = slot.since.load(Acquire);
        if since == 0 {
            continue;
        }
        found.push((i, slot.thread.load(Relaxed), slot.what.load(Relaxed), slot.a.load(Relaxed), slot.b.load(Relaxed), since));
    }
    found
}

/// At `now`: the report's lines if a place has gone on for longer than
/// `limit` µs and was not reported yet, none within 10 s of the last
/// (`said_at`).
fn look(now: u64, limit: u64, said_at: &mut u64) -> Option<Vec<String>> {
    if limit == 0 {
        return None;
    }
    let places = under_way();
    let new: Vec<_> = places
        .iter()
        .filter(|p| now.saturating_sub(p.5) > limit && SLOT[p.0].said.load(Relaxed) != p.5)
        .collect();
    if new.is_empty() || *said_at != 0 && now < *said_at + 10_000_000 {
        return None;
    }
    *said_at = now;
    for p in &new {
        SLOT[p.0].said.store(p.5, Relaxed);
    }
    let longest = new.iter().map(|p| now - p.5).max().unwrap_or(0);
    let mut lines = vec![format!(
        "a stall (VICTORY_STALL_MS={}): a wait or work of ours has gone on for {:.0} ms; what is under way, longest first:",
        limit / 1000,
        longest as f64 / 1000.0
    )];
    let mut all = places.clone();
    all.sort_unstable_by_key(|p| p.5);
    for (_, thread, what, a, b, since) in all {
        lines.push(format!("  thread {thread}: {} for {:.1} ms", describe(what, a, b), (now - since) as f64 / 1000.0));
    }
    lines.push(format!("  the frame so far: {}", crate::spikes::frame_so_far()));
    lines.push(String::from("  every thread's stack follows (on stderr)"));
    Some(lines)
}

/// The limit in µs past which a change of title memory's mapping that holds
/// the mapping is caught while it lasts (`VICTORY_REMAP_SLOW_MS`; unset or
/// `0`: off).
///
/// Runs of 2026-11-28 11:24-11:47: in the worst 5 s the title's changes of
/// mapping held it 4.9 s, but their thread was on the CPU 0.2 s of it, in
/// `UnmapViewOfFile2` that waited inside the kernel (420 µs each, 9.8 ms the
/// longest), with some 460,000 page faults of the process in those 5 s.
/// Neither the title trim (`VICTORY_TITLE_TRIM=0`) nor the V-Cache cores
/// made it shorter (they made it longer). What the kernel waits for is
/// another thread's work on the process's memory; every thread's stack taken
/// while one such change waits says which (a page fault, a protection
/// change, a query of the write watch, a view mapped or freed elsewhere).
fn remap_slow_us() -> u64 {
    static LIMIT: OnceLock<u64> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        std::env::var("VICTORY_REMAP_SLOW_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0) * 1000
    })
}

/// Of the slow changes of mapping caught: how many reports, and when the
/// last was.
#[derive(Default)]
struct Slow {
    reports: u32,
    said_at: u64,
}

/// At most this many reports of slow changes of mapping a run, 15 s apart
/// (each stops every thread for its stacks).
const SLOW_REPORTS: u32 = 3;
const SLOW_APART_US: u64 = 15_000_000;

/// At `now`: the report's lines if a change of mapping has held it for
/// longer than `limit` µs, and the run's reports allow one now.
fn look_slow_remap(now: u64, limit: u64, slow: &mut Slow) -> Option<Vec<String>> {
    if limit == 0 || slow.reports >= SLOW_REPORTS || slow.said_at != 0 && now < slow.said_at + SLOW_APART_US {
        return None;
    }
    let places = under_way();
    let held = places.iter().filter(|p| p.2 == what::MAP_HELD && now.saturating_sub(p.5) > limit).min_by_key(|p| p.5)?;
    slow.reports += 1;
    slow.said_at = now;
    let mut lines = vec![format!(
        "a slow change of mapping (VICTORY_REMAP_SLOW_MS={}, {} of at most {SLOW_REPORTS}): thread {} {} for {:.1} ms;          every thread's stack follows (on stderr), taken while it waits: a thread in the kernel on the process's memory          is what it waits for. What is under way:",
        limit / 1000,
        slow.reports,
        held.1,
        describe(held.2, held.3, held.4),
        (now - held.5) as f64 / 1000.0
    )];
    let mut all = places.clone();
    all.sort_unstable_by_key(|p| p.5);
    for (_, thread, what, a, b, since) in all {
        lines.push(format!("  thread {thread}: {} for {:.1} ms", describe(what, a, b), (now - since) as f64 / 1000.0));
    }
    lines.push(format!("  the frame so far: {}", crate::spikes::frame_so_far()));
    Some(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The places are global: one test at a time.
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A change of mapping held past the limit is caught while it lasts,
    /// at most three times a run, 15 s apart; other places are not caught
    /// by it.
    #[test]
    fn a_slow_change_of_mapping_is_caught_three_times_at_most() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        STARTED.store(true, Release);
        let mut slow = Slow::default();
        let other = enter(what::SUBMIT, 1, 0);
        let since = SLOT[other.0].since.load(Relaxed);
        assert!(look_slow_remap(since + 100_000, 50_000, &mut slow).is_none(), "not a change of mapping");
        let held = enter(what::MAP_HELD, 0x5000_0000, 2);
        let at = SLOT[held.0].since.load(Relaxed);
        assert!(look_slow_remap(at + 10_000, 50_000, &mut slow).is_none(), "not yet");
        let text = look_slow_remap(at + 60_000, 50_000, &mut slow).expect("caught").join("
");
        assert!(text.contains("a change of mapping at 0x50000000 (2 ranges) holding the mapping"), "{text}");
        assert!(text.contains("1 of at most 3"), "{text}");
        // Within 15 s: not again.
        assert!(look_slow_remap(at + 1_000_000, 50_000, &mut slow).is_none());
        let mut t = at + 60_000;
        for n in 2..=3 {
            t += SLOW_APART_US + 1;
            let text = look_slow_remap(t, 50_000, &mut slow).expect("later").join("
");
            assert!(text.contains(&format!("{n} of at most 3")), "{text}");
        }
        t += SLOW_APART_US + 1;
        assert!(look_slow_remap(t, 50_000, &mut slow).is_none(), "three a run");
        // Off.
        assert!(look_slow_remap(t, 0, &mut Slow::default()).is_none());
        drop(held);
        drop(other);
    }

    /// A place that goes on past the limit is reported once, with every
    /// place under way; one that ended is not; a second stall within 10 s
    /// waits.
    #[test]
    fn a_long_place_is_reported_once_with_the_others() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        STARTED.store(true, Release);
        let mut said_at = 0;
        let long = enter(what::SUBMIT, 34, 0);
        let short = enter(what::MAP_READ, 0x1000, 0x2000);
        let since = SLOT[long.0].since.load(Relaxed);
        // Not yet.
        assert!(look(since + 1_000_000, 2_000_000, &mut said_at).is_none());
        // Past the limit: both said, the long one first among ours.
        let report = look(since + 3_000_000, 2_000_000, &mut said_at).expect("a report");
        let text = report.join("\n");
        assert!(text.contains("preparing a submission of 34 lists for"), "{text}");
        assert!(text.contains("a read of title memory 0x1000..0x2000 waiting for a change of its mapping"), "{text}");
        // Once.
        assert!(look(since + 4_000_000, 2_000_000, &mut said_at).is_none());
        drop(short);
        drop(long);
        let again = enter(what::LANDING, 3, 9);
        // Within 10 s of the last report: not yet; after: said.
        let at = said_at;
        assert!(look(at + 5_000_000, 1, &mut said_at).is_none());
        let text = look(at + 11_000_000, 1, &mut said_at).expect("after 10 s").join("\n");
        assert!(text.contains("landing 3 flights (9 things of the line)"), "{text}");
        drop(again);
    }
}
