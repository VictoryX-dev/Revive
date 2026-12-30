//! How much of the game's dedicated VRAM Windows WDDM has quietly paged out
//! to system RAM (`Demoted`), plus kernel-counted resident VRAM (including page
//! tables), for observability alone: nothing ever acts on these figures.
//!
//! DXGI `QueryVideoMemoryInfo` keeps reporting the process's allocated usage
//! even after Windows WDDM demotes blocks to system RAM, and omits kernel
//! page-table overhead. Windows' graphics kernel exposes both via
//! `D3DKMTQueryStatistics` (`D3DKMT_QUERYSTATISTICS_PROCESS_SEGMENT_GROUP` /
//! `D3DKMT_MEMORY_SEGMENT_GROUP_LOCAL`), the same entry point Task Manager
//! queries.
//!
//! Polling runs on a dedicated low-frequency background thread (`vx-moved-out`,
//! <= 4 Hz) and NEVER on a frame, render, or `Present` thread so a kernel lock
//! stall inside `D3DKMTQueryStatistics` can never block `Present`. All readers
//! observe lock-free atomic snapshots. Degrades silently on non-Windows hosts,
//! under Wine, or whenever `gdi32.dll` lacks `D3DKMTQueryStatistics` or refuses
//! queries.
//!
//! `REVIVE_MOVED_OUT` (default on via `vx_core::switch::on_unless_off`).
//!
//! Ported/adapted from `xiaohu-ref/crates/xiaohu-gpu/src/moved_out.rs` (after
//! KittenSX, GPL-3.0-or-later).

use std::sync::OnceLock;
use std::sync::atomic::{
    AtomicBool, AtomicU32, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
#[cfg(windows)]
use std::time::Duration;

#[cfg(windows)]
use windows::Wdk::Graphics::Direct3D::{
    D3DKMT_MEMORY_SEGMENT_GROUP_LOCAL, D3DKMT_QUERYSTATISTICS,
    D3DKMT_QUERYSTATISTICS_PROCESS_SEGMENT_GROUP,
};
#[cfg(windows)]
use windows::Win32::Foundation::LUID;

/// Sleep between one kernel answer and the next question (<= 4 Hz).
#[cfg(windows)]
const EVERY: Duration = Duration::from_millis(250);
/// Minimum delta in demoted VRAM bytes that emits an immediate change line.
const STEP: u64 = 16 << 20;
/// Maximum immediate change lines per session (periodic `card memory` line continues).
#[cfg_attr(not(windows), allow(dead_code))]
const MOST_LINES: u32 = 40;
/// Query duration threshold above which the change line notes kernel stall time.
#[cfg_attr(not(windows), allow(dead_code))]
const STOOD_US: u64 = 100_000;
/// Consecutive negative NTSTATUS results before silently retiring the sensor.
#[cfg_attr(not(windows), allow(dead_code))]
const REFUSED: u32 = 8;

/// Guards one-time lazy startup from `host::presented`.
static STARTED: AtomicBool = AtomicBool::new(false);
/// Latest answer, encoded as `bytes.saturating_add(1)`; `0` means none yet.
static MOVED: AtomicU64 = AtomicU64::new(0);
static THERE: AtomicU64 = AtomicU64::new(0);
/// Session peak demoted bytes and count of >= [`STEP`] transitions.
static MOST: AtomicU64 = AtomicU64::new(0);
static CHANGES: AtomicU32 = AtomicU32::new(0);

/// Lock-free snapshot of the latest WDDM local video-memory residency query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Snapshot {
    /// Bytes WDDM reports truly resident on the card (including kernel page tables).
    pub(crate) resident_bytes: u64,
    /// Bytes of the process's dedicated VRAM allocations WDDM has demoted to system RAM.
    pub(crate) moved_out_bytes: u64,
    /// Session peak of `moved_out_bytes`.
    pub(crate) peak_moved_out_bytes: u64,
    /// Number of session changes of [`STEP`] (16 MiB) or more.
    pub(crate) changes: u32,
}

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = vx_core::switch::on_unless_off("REVIVE_MOVED_OUT");
        tracing::info!(
            on,
            "card memory: what Windows moves out of it is told (REVIVE_MOVED_OUT)"
        );
        on
    })
}

/// Starts the low-frequency background sensor thread once.
/// Called from `host::presented`; after the first call this is a single relaxed
/// atomic load and never performs any kernel query on the calling thread.
#[inline]
pub(crate) fn start() {
    if STARTED.load(Relaxed) {
        return;
    }
    start_cold();
}

#[cold]
fn start_cold() {
    if STARTED.swap(true, Relaxed) {
        return;
    }
    if !on() {
        return;
    }
    #[cfg(windows)]
    if let Err(error) = std::thread::Builder::new().name("vx-moved-out".into()).spawn(watch) {
        tracing::warn!(
            %error,
            "card memory: what Windows moves out of it is not told: no thread for it"
        );
    }
}

/// Latest lock-free WDDM residency snapshot, or `None` when disabled, unsupported,
/// or before the first kernel response.
#[inline]
pub(crate) fn snapshot() -> Option<Snapshot> {
    // Acquire pairs with `publish`'s Release store to `MOVED` so `THERE`,
    // `MOST`, and `CHANGES` are visible whenever `MOVED != 0`.
    let moved_out_bytes = MOVED.load(Acquire).checked_sub(1)?;
    let resident_bytes = THERE.load(Relaxed).checked_sub(1)?;
    Some(Snapshot {
        resident_bytes,
        moved_out_bytes,
        peak_moved_out_bytes: MOST.load(Relaxed),
        changes: CHANGES.load(Relaxed),
    })
}

/// Suffix appended to the periodic 5-second `card memory` log line in `host.rs`.
/// Empty when unavailable or disabled so non-Windows / Wine degrades silently.
pub(crate) fn status_line() -> String {
    snapshot().map_or_else(String::new, format_status)
}

fn format_status(snap: Snapshot) -> String {
    format!(
        "; by Windows' own count: {} MB really on the card (page tables too), {} MB moved out to RAM (at most {} MB, \
         {} changes of {} MB or more)",
        snap.resident_bytes >> 20,
        snap.moved_out_bytes >> 20,
        snap.peak_moved_out_bytes >> 20,
        snap.changes,
        STEP >> 20
    )
}

#[cfg_attr(not(windows), allow(dead_code))]
fn publish(there: u64, moved: u64, changes: u32) {
    THERE.store(there.saturating_add(1), Relaxed);
    MOST.fetch_max(moved, Relaxed);
    CHANGES.store(changes, Relaxed);
    MOVED.store(moved.saturating_add(1), Release);
}

#[cfg_attr(not(windows), allow(dead_code))]
fn clear_published() {
    MOVED.store(0, Release);
    THERE.store(0, Relaxed);
}

/// Tracks reported >= [`STEP`] transitions in demoted VRAM.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Default)]
struct Told {
    /// Demoted bytes at the last transition that met [`STEP`].
    last: u64,
    changes: u32,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl Told {
    /// Records `moved`; returns `Some(before)` when the delta from the last
    /// reported value reaches [`STEP`].
    fn change(&mut self, moved: u64) -> Option<u64> {
        if moved.abs_diff(self.last) < STEP {
            return None;
        }
        self.changes = self.changes.saturating_add(1);
        Some(std::mem::replace(&mut self.last, moved))
    }
}

/// Tracks consecutive query refusals before silently retiring the sensor.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Default)]
struct Refusals(u32);

#[cfg_attr(not(windows), allow(dead_code))]
impl Refusals {
    fn ok(&mut self) {
        self.0 = 0;
    }

    fn failed(&mut self) -> bool {
        self.0 = self.0.saturating_add(1);
        self.0 >= REFUSED
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn change_line(before: u64, moved: u64, there: u64, asked_us: u64, changes: u32) -> String {
    let mut out = format!(
        "card memory: Windows moved {} MB of the game's {}: {} MB are out now, {} MB before; {} MB really on the card",
        moved.abs_diff(before) >> 20,
        if moved > before { "out to RAM" } else { "back (or it was let go)" },
        moved >> 20,
        before >> 20,
        there >> 20
    );
    if asked_us >= STOOD_US {
        out += &format!("; the question itself stood for {:.0} ms", asked_us as f64 / 1e3);
    }
    if changes >= MOST_LINES {
        out += "; no more such lines, the usual one of the card's memory counts on";
    }
    out
}

/// Dedicated low-frequency sensor loop; exits silently if `D3DKMTQueryStatistics`
/// is unavailable or repeatedly refused (e.g. under Wine).
#[cfg(windows)]
fn watch() {
    let Some(ask) = question() else {
        tracing::info!("card memory: Windows does not tell what it moves out");
        return;
    };
    let (mut told, mut card, mut refusals) = (Told::default(), None, Refusals::default());
    loop {
        std::thread::sleep(EVERY);
        // SAFETY: plain query on a live initialized D3D12 device; never creates one.
        let Some(luid) =
            card.or_else(|| crate::host::host_if_initialized().map(|h| unsafe { h.device.GetAdapterLuid() }))
        else {
            continue;
        };
        card = Some(luid);
        let asked = crate::host::now_us();
        let result = answer(ask, luid);
        let took = crate::host::now_us().saturating_sub(asked);
        let (there, moved) = match result {
            Ok(figures) => figures,
            Err(status) => {
                if refusals.failed() {
                    clear_published();
                    tracing::info!(
                        status = format_args!("{status:#010x}"),
                        "card memory: Windows does not tell what it moves out"
                    );
                    return;
                }
                continue;
            }
        };
        refusals.ok();
        let changed = told.change(moved);
        publish(there, moved, told.changes);
        if let Some(before) = changed
            && told.changes <= MOST_LINES
        {
            tracing::info!("{}", change_line(before, moved, there, took, told.changes));
        }
    }
}

#[cfg(windows)]
type Question = unsafe extern "system" fn(*mut D3DKMT_QUERYSTATISTICS) -> i32;

/// Dynamically resolves `D3DKMTQueryStatistics` from System32's `gdi32.dll` so
/// environments without it still launch cleanly.
#[cfg(windows)]
fn question() -> Option<Question> {
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    // SAFETY: Windows system library kept for process lifetime; its
    // `D3DKMTQueryStatistics` export matches `Question`.
    unsafe {
        let gdi = LoadLibraryExW(
            windows_sys::w!("gdi32.dll"),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        if gdi.is_null() {
            return None;
        }
        let found = GetProcAddress(gdi, c"D3DKMTQueryStatistics".as_ptr().cast())?;
        Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, Question>(found))
    }
}

/// Queries WDDM local segment-group resident bytes (with page tables) and total
/// demoted bytes for this process on adapter `card`.
#[cfg(windows)]
fn answer(ask: Question, card: LUID) -> Result<(u64, u64), i32> {
    let mut q = D3DKMT_QUERYSTATISTICS {
        Type: D3DKMT_QUERYSTATISTICS_PROCESS_SEGMENT_GROUP,
        AdapterLuid: card,
        // SAFETY: pseudo-handle of the current process.
        hProcess: unsafe { windows::Win32::System::Threading::GetCurrentProcess() },
        ..Default::default()
    };
    q.Anonymous.QueryProcessSegmentGroup = D3DKMT_MEMORY_SEGMENT_GROUP_LOCAL;
    // SAFETY: `q` is initialized for `PROCESS_SEGMENT_GROUP` / `LOCAL`; on
    // non-negative NTSTATUS `ProcessSegmentGroupInformation` holds plain integer counts.
    unsafe {
        let status = ask(&raw mut q);
        if status < 0 {
            return Err(status);
        }
        let told = q.QueryResult.ProcessSegmentGroupInformation;
        Ok((
            told.Usage,
            told.Demoted.iter().fold(0u64, |sum, &b| sum.saturating_add(b)),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    #[test]
    fn a_change_counts_from_16_mb_on_against_the_last_that_counted() {
        let mut told = Told::default();
        assert_eq!(told.change(0), None);
        assert_eq!(told.change(15 * MB), None);
        assert_eq!(told.change(16 * MB - 1), None);
        // Small steps add up against the last reported value.
        assert_eq!(told.change(16 * MB), Some(0));
        assert_eq!(told.change(31 * MB), None);
        assert_eq!(told.change(500 * MB), Some(16 * MB));
        assert_eq!(told.change(0), Some(500 * MB));
        assert_eq!(told.changes, 3);
    }

    #[test]
    fn the_lines_name_the_direction_and_both_figures() {
        let out = change_line(16 * MB, 144 * MB, 7_000 * MB, 90, 1);
        assert_eq!(
            out,
            "card memory: Windows moved 128 MB of the game's out to RAM: 144 MB are out now, 16 MB before; 7000 MB \
             really on the card"
        );
        let back = change_line(144 * MB, 0, 7_000 * MB, 1_300_000, MOST_LINES);
        assert!(
            back.contains("144 MB of the game's back (or it was let go): 0 MB are out now, 144 MB before"),
            "{back}"
        );
        assert!(back.contains("the question itself stood for 1300 ms"), "{back}");
        assert!(
            back.ends_with("the usual one of the card's memory counts on"),
            "{back}"
        );
    }

    #[test]
    fn status_line_formats_snapshot_and_is_empty_when_cleared() {
        let line = format_status(Snapshot {
            resident_bytes: 7_200 * MB,
            moved_out_bytes: 256 * MB,
            peak_moved_out_bytes: 512 * MB,
            changes: 3,
        });
        assert_eq!(
            line,
            "; by Windows' own count: 7200 MB really on the card (page tables too), 256 MB moved out to RAM (at most \
             512 MB, 3 changes of 16 MB or more)"
        );
    }

    #[test]
    fn refusals_retire_only_after_consecutive_cap() {
        let mut r = Refusals::default();
        for _ in 0..REFUSED - 1 {
            assert!(!r.failed());
        }
        r.ok();
        for _ in 0..REFUSED - 1 {
            assert!(!r.failed());
        }
        assert!(r.failed());
    }

    static ATOMIC_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn lock_free_publish_snapshot_and_clear_round_trip() {
        let _guard = ATOMIC_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_published();
        MOST.store(0, Relaxed);
        CHANGES.store(0, Relaxed);
        assert_eq!(snapshot(), None);
        assert_eq!(status_line(), "");

        publish(6_400 * MB, 0, 0);
        let snap = snapshot().expect("snapshot after first publish");
        assert_eq!(snap.resident_bytes, 6_400 * MB);
        assert_eq!(snap.moved_out_bytes, 0);
        assert_eq!(snap.peak_moved_out_bytes, 0);
        assert_eq!(snap.changes, 0);
        let line = status_line();
        assert!(line.contains("6400 MB really on the card (page tables too)"), "{line}");
        assert!(line.contains("0 MB moved out to RAM"), "{line}");

        publish(5_800 * MB, 512 * MB, 1);
        publish(6_100 * MB, 128 * MB, 2);
        let snap = snapshot().expect("snapshot after recovery");
        assert_eq!(snap.resident_bytes, 6_100 * MB);
        assert_eq!(snap.moved_out_bytes, 128 * MB);
        assert_eq!(snap.peak_moved_out_bytes, 512 * MB);
        assert_eq!(snap.changes, 2);

        clear_published();
        assert_eq!(snapshot(), None);
        assert_eq!(status_line(), "");
    }

    #[test]
    fn concurrent_publish_and_snapshot_never_observe_uninitialized_resident() {
        let _guard = ATOMIC_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_published();
        MOST.store(0, Relaxed);
        CHANGES.store(0, Relaxed);
        let barrier = std::sync::Barrier::new(5);
        std::thread::scope(|s| {
            let b = &barrier;
            s.spawn(move || {
                b.wait();
                for i in 1..=2000u64 {
                    publish((4_000 + i) * MB, (i % 512) * MB, (i % 40) as u32);
                }
            });
            for _ in 0..4 {
                s.spawn(move || {
                    b.wait();
                    for _ in 0..4000 {
                        if let Some(snap) = snapshot() {
                            assert!(snap.resident_bytes >= 4_000 * MB);
                            assert!(snap.moved_out_bytes < 512 * MB);
                        }
                    }
                });
            }
        });
        clear_published();
    }

    #[cfg(windows)]
    #[test]
    fn answer_sums_all_five_demoted_buckets_with_saturation() {
        unsafe extern "system" fn fake_ok(q: *mut D3DKMT_QUERYSTATISTICS) -> i32 {
            // SAFETY: test-owned initialized struct passed by `answer`.
            unsafe {
                (*q).QueryResult.ProcessSegmentGroupInformation.Usage = 7_500 * MB;
                (*q).QueryResult.ProcessSegmentGroupInformation.Demoted =
                    [10 * MB, 20 * MB, 30 * MB, 40 * MB, 50 * MB];
            }
            0
        }
        unsafe extern "system" fn fake_err(_q: *mut D3DKMT_QUERYSTATISTICS) -> i32 {
            -1_073_741_811
        }
        unsafe extern "system" fn fake_overflow(q: *mut D3DKMT_QUERYSTATISTICS) -> i32 {
            // SAFETY: test-owned initialized struct passed by `answer`.
            unsafe {
                (*q).QueryResult.ProcessSegmentGroupInformation.Usage = u64::MAX;
                (*q).QueryResult.ProcessSegmentGroupInformation.Demoted = [u64::MAX, 1, 0, 0, 0];
            }
            0
        }

        assert_eq!(answer(fake_ok, LUID::default()), Ok((7_500 * MB, 150 * MB)));
        assert_eq!(answer(fake_err, LUID::default()), Err(-1_073_741_811));
        assert_eq!(answer(fake_overflow, LUID::default()), Ok((u64::MAX, u64::MAX)));
    }

    /// Windows knows the query: a process with a zero LUID is refused cleanly, not misread.
    #[cfg(windows)]
    #[test]
    fn windows_answers_or_refuses() {
        let Some(ask) = question() else { return };
        match answer(ask, LUID::default()) {
            Ok((there, moved)) => assert!(there < 1 << 50 && moved < 1 << 50, "{there} {moved}"),
            Err(status) => assert!(status < 0),
        }
    }
}
