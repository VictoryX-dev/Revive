//! Opt-in application present cadence, independent of host presentation and frame generation.

pub(crate) mod costs;
mod sample;

use sample::Capture;
pub use sample::{FrameSamples, finish_frame_samples, start_frame_samples};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

const WINDOW: usize = 1_200;
const SIXTY_FPS_US: u64 = 16_667;
const FORTY_FIVE_FPS_US: u64 = 22_222;

struct Window {
    last: Option<Instant>,
    first_present: u64,
    presents: u64,
    len: usize,
    intervals: [u64; WINDOW],
    samples: Option<Capture>,
    /// The frame line's counters at the last present, and each frame's
    /// costs by them (`costs`; only while summarizing).
    counters: Option<([u64; costs::COSTS], u64)>,
    costs: Vec<Option<[u32; costs::COSTS]>>,
}

static SAMPLING: AtomicBool = AtomicBool::new(false);
static STATE: Mutex<Window> = Mutex::new(Window {
    last: None,
    first_present: 0,
    presents: 0,
    len: 0,
    intervals: [0; WINDOW],
    samples: None,
    counters: None,
    costs: Vec::new(),
});

pub(crate) fn presented() {
    static ON: OnceLock<bool> = OnceLock::new();
    let summarizing =
        *ON.get_or_init(|| std::env::var_os("VICTORY_FRAME_METRICS").is_some_and(|v| v == "1"));
    if !summarizing && !SAMPLING.load(Ordering::Acquire) {
        return;
    }
    let mut window = STATE.lock().unwrap_or_else(|e| e.into_inner());
    // Take timestamps in recorder order when two threads call Present concurrently.
    let now = Instant::now();
    window.presents += 1;
    // What the frame since the present before cost, by the frame line's counters.
    let cost = summarizing.then(|| {
        let counters = costs::now();
        window.counters.replace(counters).and_then(|before| costs::between(&before, &counters))
    });
    let Some(last) = window.last.replace(now) else {
        return;
    };
    let present = window.presents;
    let interval_us = (now - last).as_micros() as u64;
    if let Some(samples) = &mut window.samples {
        samples
            .sender
            .send(present, crate::frame::current(), now, interval_us);
    }
    if !summarizing {
        return;
    }
    let len = window.len;
    if len == 0 {
        window.first_present = window.presents;
    }
    window.intervals[len] = interval_us;
    window.len += 1;
    window.costs.push(cost.flatten());
    if window.len != WINDOW {
        return;
    }
    let first_present = window.first_present;
    let last_present = window.presents;
    let mut intervals = window.intervals;
    let frame_costs = std::mem::replace(&mut window.costs, Vec::with_capacity(WINDOW));
    window.len = 0;
    drop(window);
    let tail = costs::tail(&intervals, &frame_costs);

    let misses = intervals.iter().filter(|&&us| us > SIXTY_FPS_US).count();
    let misses_45_fps = intervals
        .iter()
        .filter(|&&us| us > FORTY_FIVE_FPS_US)
        .count();
    let over_two_budgets = intervals
        .iter()
        .filter(|&&us| us > 2 * SIXTY_FPS_US)
        .count();
    let slowest = intervals
        .iter()
        .enumerate()
        .max_by_key(|&(_, us)| us)
        .unwrap()
        .0;
    let metrics = Metrics::of(&mut intervals);
    tracing::info!(
        first_present,
        last_present,
        samples = WINDOW,
        mean_us = metrics.mean,
        p50_us = metrics.p50,
        p95_us = metrics.p95,
        p99_us = metrics.p99,
        p99_9_us = metrics.p99_9,
        max_us = metrics.max,
        variance_us2 = metrics.variance,
        app_present_fps = fps(metrics.mean),
        low_1pct_fps = fps(metrics.tail_1pct),
        low_0_1pct_fps = fps(metrics.tail_0_1pct),
        misses,
        misses_45_fps,
        over_two_budgets,
        slowest_present = first_present + slowest as u64,
        title_frame = crate::frame::current(),
        "application present cadence (VICTORY_FRAME_METRICS)"
    );
    tracing::info!("{}", tail.text(first_present, last_present));
}

struct Metrics {
    mean: f64,
    p50: u64,
    p95: u64,
    p99: u64,
    p99_9: u64,
    max: u64,
    variance: f64,
    tail_1pct: f64,
    tail_0_1pct: f64,
}

fn mean(intervals: &[u64]) -> f64 {
    intervals.iter().map(|&us| us as f64).sum::<f64>() / intervals.len() as f64
}

fn fps(interval_us: f64) -> Option<f64> {
    (interval_us > 0.0).then(|| 1_000_000.0 / interval_us)
}

impl Metrics {
    /// Nearest-rank percentiles, and mean of the slowest ceil(N*p) intervals.
    fn of(intervals: &mut [u64]) -> Self {
        intervals.sort_unstable();
        let len = intervals.len();
        let percentile = |per_mille: usize| intervals[(len * per_mille).div_ceil(1_000) - 1];
        let tail = |denominator| mean(&intervals[len - len.div_ceil(denominator)..]);
        let average = mean(intervals);
        let variance = intervals
            .iter()
            .map(|&us| (us as f64 - average).powi(2))
            .sum::<f64>()
            / len as f64;
        Self {
            mean: average,
            p50: percentile(500),
            p95: percentile(950),
            p99: percentile(990),
            p99_9: percentile(999),
            max: intervals[len - 1],
            variance,
            tail_1pct: tail(100),
            tail_0_1pct: tail(1_000),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_metrics_keep_all_stalls_in_the_distribution() {
        let mut intervals = [16_000; WINDOW];
        intervals[..13].fill(40_000);
        intervals[0] = 200_000;
        let metrics = Metrics::of(&mut intervals);
        assert_eq!(
            (metrics.p50, metrics.p95, metrics.p99, metrics.max),
            (16_000, 16_000, 40_000, 200_000)
        );
        assert!(metrics.variance > 0.0);
        assert_eq!(metrics.p99_9, 40_000);
        assert!((metrics.mean - 16_393.333_333_333_332).abs() < 0.001);
        assert!((fps(metrics.tail_1pct).unwrap() - 18.75).abs() < 0.001);
        assert!((fps(metrics.tail_0_1pct).unwrap() - 8.333_333).abs() < 0.001);
    }

    #[test]
    fn frame_metrics_do_not_invent_rates_for_zero_duration() {
        let metrics = Metrics::of(&mut [0; WINDOW]);
        assert_eq!(metrics.variance, 0.0);
        assert_eq!(fps(metrics.mean), None);
    }

    #[test]
    fn frame_metrics_emit_with_capture_filter_in_a_warn_environment() {
        const CHILD: &str = "VX_TEST_FRAME_METRICS_CHILD";
        if std::env::var_os(CHILD).is_some() {
            victory_core::logging::init("warn");
            for _ in 0..=WINDOW {
                presented();
            }
            return;
        }

        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "frame_metrics::tests::frame_metrics_emit_with_capture_filter_in_a_warn_environment",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("RUST_LOG", "warn")
            .env("VICTORY_LOG", "info")
            .env("VICTORY_FRAME_METRICS", "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        // (The log may be coloured: escapes cut the field from its value.)
        let mut stderr = String::new();
        let mut escape = false;
        for c in String::from_utf8_lossy(&output.stderr).chars() {
            match (escape, c) {
                (false, '\u{1b}') => escape = true,
                (true, 'm') => escape = false,
                (true, _) => {}
                (false, c) => stderr.push(c),
            }
        }
        assert!(stderr.contains("application present cadence"), "{stderr}");
        assert!(stderr.contains("samples=1200"), "{stderr}");
        assert!(stderr.contains("p99_9_us="), "{stderr}");
        assert!(stderr.contains("frames over 1.8 times their window's median"), "{stderr}");
        assert!(stderr.contains("look for textures to let go 0.00 against 0.00"), "{stderr}");
    }
}
