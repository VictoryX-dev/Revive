//! Per-frame present times for the benchmark harness (`VICTORYX_BENCH`,
//! `vx_hle::bench`): average FPS, 1 % / 0.1 % lows and frame-time
//! percentiles per measured spot.
//!
//! [`record_present`] is called once per title frame shown, by the host's
//! frame meter (`host::Meter::frame`) right after `IDXGISwapChain::Present`
//! returned (or after frame generation took the frame). With frame
//! generation (FidelityFX, DLSS or Streamline frame generation) the
//! generated frames are not counted, only the title's own. (ReVIve's copy
//! counts only presents that returned `S_OK`; ReVIve's meter counts every
//! title frame it presents, which is the same unless a present fails.)
//!
//! The harness opens a window at `BENCH_SPOT_START` ([`open`]) and closes it
//! at `BENCH_SPOT_END` ([`close`]); in between each present stores one
//! `QueryPerformanceCounter` value into a buffer allocated at [`open`]
//! (never grown while the window is open). With no window open a present
//! costs one relaxed atomic load.
//!
//! Definitions (the same in every fork that carries this file):
//! - frame times: the intervals between consecutive recorded presents, so
//!   `frames` is the number of presents in the window minus one;
//! - `avg_fps` = 1000 / mean frame time;
//! - `low1_fps` / `low01_fps` = 1000 / mean of the slowest 1 % / 0.1 % of the
//!   frame times (at least one frame time);
//! - `pNN_ms`: nearest-rank percentile of the frame times; `max_ms` the
//!   longest.
//!
//! Appended after those (ReVIve only; the A/B scripts parse fields by name,
//! so the fields before them keep their order and format):
//! - `hitches`: frame times longer than `max(2 × p50, p50 + 8 ms)`
//!   ([`hitch_threshold_ms`]). A rule relative to the window's own median,
//!   so a slow spot and a fast spot are judged alike, and the fixed 8 ms
//!   floor keeps the frame-to-frame jitter of a fast spot (a 4 ms median
//!   doubles at 8 ms) from counting as hitches. The rule is PengVIn's
//!   benchmark summary's;
//! - `worst_hitch_ms`: the longest of those (0 without hitches);
//! - `n50` / `n100`: frame times longer than 50 / 100 ms, the absolute
//!   freezes a player notices whatever the spot's frame rate.
//!
//! Ported from PengVIn (rad:z2K8fticzSEZb5PF9YDFk2GHY3V3b) bd66bed
//! (GPL-3.0-or-later): the hitch rule of its `hud/results.rs`, written fresh.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

/// Presents one window can hold: 131072, over two minutes at 1000 fps.
const CAPACITY: usize = 1 << 17;

static OPEN: AtomicBool = AtomicBool::new(false);
static STAMPS: Mutex<Vec<i64>> = Mutex::new(Vec::new());
/// Presents not stored because the window's buffer was full.
static OVERFLOWED: AtomicU64 = AtomicU64::new(0);

/// Counts one present. One relaxed load unless a window is open.
#[inline]
pub fn record_present() {
    if !OPEN.load(Relaxed) {
        return;
    }
    record_open();
}

#[cold]
#[inline(never)]
fn record_open() {
    let now = ticks();
    let mut stamps = STAMPS.lock().unwrap_or_else(|e| e.into_inner());
    if stamps.len() < stamps.capacity() {
        stamps.push(now);
    } else {
        OVERFLOWED.fetch_add(1, Relaxed);
    }
}

/// Opens a measurement window, forgetting what an earlier one stored.
pub fn open() {
    let mut stamps = STAMPS.lock().unwrap_or_else(|e| e.into_inner());
    stamps.clear();
    if stamps.capacity() < CAPACITY {
        stamps.reserve_exact(CAPACITY);
    }
    OVERFLOWED.store(0, Relaxed);
    OPEN.store(true, Relaxed);
}

/// Closes the window: its frame-time statistics (`None` with fewer than two
/// presents) and the presents the buffer had no room for.
pub fn close() -> (Option<FrameStats>, u64) {
    OPEN.store(false, Relaxed);
    let stamps = std::mem::take(&mut *STAMPS.lock().unwrap_or_else(|e| e.into_inner()));
    let times = frame_times_ms(&stamps, frequency());
    (stats(&times), OVERFLOWED.swap(0, Relaxed))
}

/// The `BENCH_FRAMES` log line for `spot` (all values 0 without stats).
pub fn line(spot: &str, stats: Option<&FrameStats>) -> String {
    let s = stats.copied().unwrap_or_default();
    format!(
        "BENCH_FRAMES spot={spot} frames={} avg_fps={:.2} low1_fps={:.2} low01_fps={:.2} p50_ms={:.3} p95_ms={:.3} p99_ms={:.3} max_ms={:.3} hitches={} worst_hitch_ms={:.3} n50={} n100={}",
        s.frames,
        s.avg_fps,
        s.low1_fps,
        s.low01_fps,
        s.p50_ms,
        s.p95_ms,
        s.p99_ms,
        s.max_ms,
        s.hitches,
        s.worst_hitch_ms,
        s.n50,
        s.n100
    )
}

/// The frame time above which a frame of a window whose median frame time
/// is `median_ms` counts as a hitch: `max(2 × median, median + 8 ms)`. Twice
/// the median alone would call every 9 ms frame of a 4.5 ms spot a hitch;
/// the 8 ms floor asks for a pause a player can see.
pub fn hitch_threshold_ms(median_ms: f64) -> f64 {
    (2.0 * median_ms).max(median_ms + HITCH_FLOOR_MS)
}

/// The least a hitch stands out from the median ([`hitch_threshold_ms`]).
const HITCH_FLOOR_MS: f64 = 8.0;

/// What a window's frame times come to.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameStats {
    pub frames: usize,
    pub avg_fps: f64,
    pub low1_fps: f64,
    pub low01_fps: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
    /// Frame times over [`hitch_threshold_ms`] of `p50_ms`.
    pub hitches: usize,
    /// The longest hitch, 0 without hitches.
    pub worst_hitch_ms: f64,
    /// Frame times over 50 ms.
    pub n50: usize,
    /// Frame times over 100 ms.
    pub n100: usize,
}

/// The intervals between consecutive timestamps of `stamps` (ticks of
/// `frequency` per second), in milliseconds.
pub fn frame_times_ms(stamps: &[i64], frequency: i64) -> Vec<f64> {
    if frequency <= 0 {
        return Vec::new();
    }
    let per_ms = frequency as f64 / 1000.0;
    stamps
        .windows(2)
        .map(|w| (w[1] - w[0]) as f64 / per_ms)
        .collect()
}

/// The statistics of `frame_ms` (frame times in milliseconds); `None` if
/// there are none.
pub fn stats(frame_ms: &[f64]) -> Option<FrameStats> {
    if frame_ms.is_empty() {
        return None;
    }
    let mut sorted = frame_ms.to_vec();
    sorted.sort_by(f64::total_cmp);
    let n = sorted.len();
    let total: f64 = sorted.iter().sum();
    let fps = |ms: f64| if ms > 0.0 { 1000.0 / ms } else { 0.0 };
    // The mean of the slowest `fraction` of the frame times (at least one).
    let slowest = |fraction: f64| {
        let k = ((n as f64 * fraction).ceil() as usize).clamp(1, n);
        sorted[n - k..].iter().sum::<f64>() / k as f64
    };
    // Nearest rank: the smallest value with at least `p` % at or below it.
    let percentile = |p: f64| {
        let rank = ((p / 100.0 * n as f64).ceil() as usize).clamp(1, n);
        sorted[rank - 1]
    };
    // Sorted ascending: every count is the length of a tail.
    let longer_than = |ms: f64| n - sorted.partition_point(|&t| t <= ms);
    let p50_ms = percentile(50.0);
    let hitches = longer_than(hitch_threshold_ms(p50_ms));
    Some(FrameStats {
        frames: n,
        avg_fps: fps(total / n as f64),
        low1_fps: fps(slowest(0.01)),
        low01_fps: fps(slowest(0.001)),
        p50_ms,
        p95_ms: percentile(95.0),
        p99_ms: percentile(99.0),
        max_ms: sorted[n - 1],
        hitches,
        worst_hitch_ms: if hitches > 0 { sorted[n - 1] } else { 0.0 },
        n50: longer_than(50.0),
        n100: longer_than(100.0),
    })
}

#[cfg(windows)]
fn ticks() -> i64 {
    let mut t = 0i64;
    // SAFETY: writes one i64 we own.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut t) };
    t
}

#[cfg(windows)]
fn frequency() -> i64 {
    let mut f = 0i64;
    // SAFETY: writes one i64 we own.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut f) };
    f
}

#[cfg(not(windows))]
fn ticks() -> i64 {
    static ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    ORIGIN
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_nanos() as i64
}

#[cfg(not(windows))]
fn frequency() -> i64 {
    1_000_000_000
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close_to(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn steady_frames_give_equal_average_and_lows() {
        let s = stats(&[10.0; 200]).unwrap();
        assert_eq!(s.frames, 200);
        assert!(close_to(s.avg_fps, 100.0));
        assert!(close_to(s.low1_fps, 100.0));
        assert!(close_to(s.low01_fps, 100.0));
        assert!(close_to(s.p50_ms, 10.0) && close_to(s.p99_ms, 10.0) && close_to(s.max_ms, 10.0));
    }

    #[test]
    fn lows_are_the_mean_of_the_slowest_frames() {
        // 1000 frame times: 990 of 10 ms, 10 of 30..=39 ms (the slowest 1 %).
        let mut t: Vec<f64> = vec![10.0; 990];
        t.extend((30..40).map(f64::from));
        let s = stats(&t).unwrap();
        assert_eq!(s.frames, 1000);
        let mean = t.iter().sum::<f64>() / 1000.0;
        assert!(close_to(s.avg_fps, 1000.0 / mean));
        // Slowest 1 % = 10 frame times, mean 34.5 ms.
        assert!(close_to(s.low1_fps, 1000.0 / 34.5));
        // Slowest 0.1 % = 1 frame time, 39 ms.
        assert!(close_to(s.low01_fps, 1000.0 / 39.0));
        assert!(close_to(s.p50_ms, 10.0));
        assert!(close_to(s.p95_ms, 10.0));
        // Nearest rank 990 is the last 10 ms frame time.
        assert!(close_to(s.p99_ms, 10.0));
        assert!(close_to(s.max_ms, 39.0));
    }

    #[test]
    fn small_windows_take_at_least_one_frame_for_the_lows() {
        let s = stats(&[5.0, 20.0, 10.0]).unwrap();
        assert_eq!(s.frames, 3);
        assert!(close_to(s.low1_fps, 50.0));
        assert!(close_to(s.low01_fps, 50.0));
        assert!(close_to(s.p50_ms, 10.0));
        assert!(close_to(s.p95_ms, 20.0));
        assert!(stats(&[]).is_none());
    }

    #[test]
    fn frame_times_are_the_intervals_between_presents() {
        let t = frame_times_ms(&[1_000, 11_000, 31_000], 1_000_000);
        assert_eq!(t, vec![10.0, 20.0]);
        assert!(frame_times_ms(&[5], 1_000_000).is_empty());
        assert!(frame_times_ms(&[1, 2], 0).is_empty());
    }

    #[test]
    fn line_has_the_fixed_format() {
        let s = stats(&[10.0, 20.0]).unwrap();
        assert_eq!(
            line("downtown_idle", Some(&s)),
            "BENCH_FRAMES spot=downtown_idle frames=2 avg_fps=66.67 low1_fps=50.00 low01_fps=50.00 p50_ms=10.000 p95_ms=20.000 p99_ms=20.000 max_ms=20.000 hitches=0 worst_hitch_ms=0.000 n50=0 n100=0"
        );
        assert_eq!(
            line("x", None),
            "BENCH_FRAMES spot=x frames=0 avg_fps=0.00 low1_fps=0.00 low01_fps=0.00 p50_ms=0.000 p95_ms=0.000 p99_ms=0.000 max_ms=0.000 hitches=0 worst_hitch_ms=0.000 n50=0 n100=0"
        );
    }

    #[test]
    fn line_keeps_the_old_fields_first() {
        // The A/B scripts read the old fields; the new ones only follow them.
        let s = stats(&[10.0, 20.0]).unwrap();
        let l = line("a", Some(&s));
        let old = "BENCH_FRAMES spot=a frames=2 avg_fps=66.67 low1_fps=50.00 low01_fps=50.00 p50_ms=10.000 p95_ms=20.000 p99_ms=20.000 max_ms=20.000 ";
        assert!(l.starts_with(old), "{l}");
    }

    #[test]
    fn hitch_threshold_is_twice_the_median_or_8_ms_over_it() {
        // Fast spot: the 8 ms floor decides.
        assert!(close_to(hitch_threshold_ms(4.0), 12.0));
        // At 8 ms both rules agree.
        assert!(close_to(hitch_threshold_ms(8.0), 16.0));
        // Slow spot: twice the median decides.
        assert!(close_to(hitch_threshold_ms(25.0), 50.0));
    }

    #[test]
    fn hitches_are_frames_strictly_over_the_threshold() {
        // Median 20 ms, threshold 40 ms: 40.0 is no hitch, 40.5 and 90 are.
        let mut t = vec![20.0; 97];
        t.extend([40.0, 40.5, 90.0]);
        let s = stats(&t).unwrap();
        assert!(close_to(s.p50_ms, 20.0));
        assert_eq!(s.hitches, 2);
        assert!(close_to(s.worst_hitch_ms, 90.0));
        assert_eq!(s.n50, 1);
        assert_eq!(s.n100, 0);
    }

    #[test]
    fn fast_spot_jitter_is_no_hitch() {
        // 5 ms median: 10 ms frames are twice the median but under 13 ms.
        let mut t = vec![5.0; 90];
        t.extend([10.0; 10]);
        let s = stats(&t).unwrap();
        assert_eq!(s.hitches, 0);
        assert!(close_to(s.worst_hitch_ms, 0.0));
    }

    #[test]
    fn long_freezes_count_in_n50_and_n100() {
        // 50.0 and 100.0 exactly are not counted: "over" means strictly longer.
        let t = [
            16.0, 16.0, 16.0, 16.0, 16.0, 50.0, 50.1, 100.0, 100.1, 250.0,
        ];
        let s = stats(&t).unwrap();
        assert_eq!(s.n50, 4);
        assert_eq!(s.n100, 2);
        // Median (nearest rank 5) 16 ms, threshold 32 ms: all five long frames.
        assert_eq!(s.hitches, 5);
        assert!(close_to(s.worst_hitch_ms, 250.0));
    }

    #[test]
    fn presents_count_only_while_a_window_is_open() {
        let _ = close();
        record_present();
        assert!(STAMPS.lock().unwrap().is_empty(), "closed: nothing stored");
        open();
        for _ in 0..4 {
            record_present();
        }
        let (s, overflowed) = close();
        assert_eq!(s.map(|s| s.frames), Some(3));
        assert_eq!(overflowed, 0);
        record_present();
        assert!(
            STAMPS.lock().unwrap().is_empty(),
            "closed again: nothing stored"
        );
    }
}
