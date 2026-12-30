//! Last-run figures using the same sample as runtime/tools/frame-report/history.py.
//! Each headline covers several one-second buckets and gets one vote.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;

const MAX_WINDOWS: usize = 10_000; // About 14 hours at the usual five seconds per report.
const MAX_LINE: usize = 64 * 1024;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Performance {
    pub samples: u32,
    pub avg_fps: f64,
    pub mean_draws: f64,
    pub peak_local_mib: Option<u64>,
    /// Highest local usage as a percentage of that same window's budget.
    pub peak_budget_pct: Option<f64>,
    pub median_busy_pct: Option<f64>,
    /// Qualifying reports with at least one interval of 50 ms or longer.
    pub slow_reports: u32,
    pub worst_ms: f64,
    /// Median of the qualifying windows' 95th percentiles.
    pub p95_ms: f64,
    /// Percentage of headlines reaching 59.5 FPS, independent of the configured cap.
    pub at_target_percent: f64,
    pub trend: Vec<f64>,
    /// Input and target from the first upscaler dispatch.
    pub render: Option<String>,
    pub upscale: Option<String>,
    /// The swap-chain size, independent of the upscaler target.
    pub output: Option<String>,
    pub series: Option<String>,
    /// True for confirmed generation, false for explicit off, unknown for setup alone.
    pub frame_generation: Option<bool>,
    pub ray_tracing: Option<bool>,
    pub pipeline_wait_ms: Option<u64>,
    pub uncached: Option<u64>,
    /// The frame-rate cap from the title's first settings apply.
    pub target_fps: Option<u32>,
}

struct Window {
    fps: f64,
    p95: f64,
    worst: f64,
    draws: u32,
    busy_pct: Option<f64>,
    local_mib: Option<u64>,
    budget_pct: Option<f64>,
}

enum Pending {
    Headline { p95: f64, worst: f64 },
    Memory,
}

/// Ok(None) means the file was read but contained no complete qualifying reports.
pub fn read(path: &Path) -> io::Result<Option<Performance>> {
    parse(BufReader::new(File::open(path)?))
}

fn parse(mut input: impl BufRead) -> io::Result<Option<Performance>> {
    let mut report = Performance::default();
    let mut generation = Generation::Unknown;
    let mut windows = VecDeque::new();
    let mut pending = None;
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let n = input.by_ref().take(MAX_LINE as u64).read_until(b'\n', &mut buf)?;
        if n == 0 {
            break;
        }
        if n == MAX_LINE && !buf.ends_with(b"\n") {
            input.skip_until(b'\n')?;
            pending = None;
            continue;
        }
        // Detached runs can contain tracing's ANSI colours around field names.
        if buf.contains(&0x1b) {
            let mut in_colour = false;
            buf.retain(|&byte| {
                let hide = in_colour || byte == 0x1b;
                in_colour = hide && byte != b'm';
                !hide
            });
        }
        let line = String::from_utf8_lossy(&buf);
        let line = line.trim_start_matches('\u{feff}').trim();
        if let Some((_, rest)) = line.split_once("times between presents") {
            pending = rest.strip_prefix(" over ").and_then(intervals);
        } else if line.contains("dropped per frame:") || line.contains(" fps,") || line.contains(" draws/frame;") {
            // Consume even a menu or broken headline so a later one cannot reuse its timings.
            if let Some(Pending::Headline { p95, worst }) = pending.take()
                && let Some(window) = headline(line, p95, worst)
            {
                if windows.len() == MAX_WINDOWS {
                    windows.pop_front();
                }
                windows.push_back(window);
                pending = Some(Pending::Memory);
            }
        } else if line.contains("card memory,") {
            // Even a malformed memory row ends the report. Never reuse an earlier window.
            if let Some(Pending::Memory) = pending.take()
                && let Some(window) = windows.back_mut()
            {
                window.note_memory(line);
            }
        } else {
            report.note(line);
            if generation != Generation::Confirmed {
                generation = generation.max(Generation::observe(line));
            }
        }
    }

    let n = windows.len();
    if n == 0 {
        return Ok(None);
    }
    report.frame_generation = match generation {
        Generation::Confirmed => Some(true),
        Generation::Off => Some(false),
        Generation::Unknown | Generation::Requested => None,
    };
    report.samples = n as u32;
    // Runtime headlines have one decimal place. Sum in tenths so, for example,
    // a mean of 59.75 doesn't drift below the display's rounding boundary.
    let tenths = windows.iter().map(|w| w.fps * 10.0).sum::<f64>();
    report.avg_fps = tenths / (10 * n) as f64;
    report.mean_draws = windows.iter().map(|w| w.draws as f64).sum::<f64>() / n as f64;
    report.peak_local_mib = windows.iter().filter_map(|w| w.local_mib).max();
    report.peak_budget_pct = windows.iter().filter_map(|w| w.budget_pct).reduce(f64::max);
    report.median_busy_pct = median(windows.iter().filter_map(|w| w.busy_pct).collect());
    report.slow_reports = windows.iter().filter(|w| w.worst >= 50.0).count() as u32;
    report.worst_ms = windows.iter().map(|w| w.worst).fold(0.0, f64::max);
    report.p95_ms = median(windows.iter().map(|w| w.p95).collect()).expect("every window has a P95");
    let at_target = windows.iter().filter(|w| w.fps >= 59.5).count();
    report.at_target_percent = 100.0 * at_target as f64 / n as f64;
    report.trend = windows.iter().skip(n.saturating_sub(48)).map(|w| w.fps).collect();
    Ok(Some(report))
}

fn median(mut values: Vec<f64>) -> Option<f64> {
    let n = values.len();
    if n == 0 {
        return None;
    }
    values.sort_unstable_by(f64::total_cmp);
    Some((values[(n - 1) / 2] + values[n / 2]) / 2.0)
}

// Match the unsigned report fields in frame-report/history.py, including the
// digit limits. A truncated decimal or an extra sign can change a whole mean.
fn digits(text: &str, max: usize) -> bool {
    !text.is_empty() && text.len() <= max && text.bytes().all(|b| b.is_ascii_digit())
}

fn count(text: &str) -> Option<u32> {
    if !digits(text, 10) {
        return None;
    }
    text.parse().ok()
}

fn decimal(text: &str) -> Option<f64> {
    let mut parts = text.splitn(2, '.');
    if !digits(parts.next()?, 10) || parts.next().is_some_and(|s| !digits(s, 9)) {
        return None;
    }
    text.parse().ok()
}

fn intervals(text: &str) -> Option<Pending> {
    // The part after the semicolon describes changes between frames and has a second P95.
    let (frames, times) = text.split(';').next()?.split_once(" frames: ")?;
    let times = if let Some(shortest) = times.strip_prefix("shortest ") {
        let (ms, rest) = shortest.split_once(" ms, ")?;
        decimal(ms)?;
        rest
    } else {
        times
    };
    let values = times.strip_prefix("median ")?;
    let (median, tail) = values.split_once(", 95th percentile ")?;
    let (p95, tail) = tail.split_once(", ")?;
    let p95 = decimal(p95)?;
    let tail = if let Some(p99) = tail.strip_prefix("99th ") {
        let (ms, rest) = p99.split_once(", ")?;
        decimal(ms)?;
        rest
    } else {
        tail
    };
    let worst = decimal(tail.strip_prefix("longest ")?)?;
    (count(frames)? > 0 && decimal(median)? <= p95 && p95 > 0.0 && p95 <= worst)
        .then_some(Pending::Headline { p95, worst })
}

fn headline(line: &str, p95: f64, worst: f64) -> Option<Window> {
    let (prefix, rest) = line.split_once(" fps, ")?;
    let fps = decimal(prefix.split_ascii_whitespace().next_back()?)?;
    let (ms, totals) = rest.split_once(" ms/frame")?;
    let (before, dropped) = totals.split_once(" draws/frame; dropped per frame: ")?;
    let (details, draws) = before.rsplit_once(", ")?;
    if !details.is_empty() && !(details.starts_with(" (") && details.ends_with(')')) {
        return None;
    }
    let draws = count(draws)?;
    let first = dropped.split_ascii_whitespace().next()?;
    decimal(first.strip_suffix(';').unwrap_or(first))?;
    if draws < 3000 || fps <= 0.0 || decimal(ms)? <= 0.0 {
        return None;
    }
    let busy_pct = dropped
        .split_once("the card about ")
        .and_then(|(_, tail)| tail.strip_suffix("% busy"))
        .and_then(decimal)
        .filter(|&pct| pct <= 100.0);
    Some(Window {
        fps,
        p95,
        worst,
        draws,
        busy_pct,
        local_mib: None,
        budget_pct: None,
    })
}

impl Window {
    fn note_memory(&mut self, line: &str) {
        // The runtime labels these MB but reports bytes shifted right by 20.
        let Some((_, own)) = line.split_once("the card's own in use ") else {
            return;
        };
        let own = own.split_once(',').map_or(own, |(local, _)| local);
        let mut amounts = own.split(" of a budget of ");
        let mib = |s: &str| s.strip_suffix(" MB")?.parse::<u64>().ok();
        self.local_mib = amounts.next().and_then(mib);
        if let (Some(used), Some(limit)) = (self.local_mib, amounts.next().and_then(mib))
            && limit > 0
        {
            self.budget_pct = Some(100.0 * used as f64 / limit as f64);
        }
    }
}

fn field<'a>(line: &'a str, prefix: &str) -> Option<&'a str> {
    line.split_ascii_whitespace().find_map(|word| word.strip_prefix(prefix))
}

fn size(width: &str, height: &str) -> Option<String> {
    let (w, h) = (count(width)?, count(height)?);
    (w > 0 && h > 0).then(|| format!("{w}x{h}"))
}

impl Performance {
    fn note(&mut self, line: &str) {
        if let Some(console) = line.strip_prefix("console")
            && let Some(series @ ("X" | "S")) = console.trim_start().strip_prefix("Xbox Series ")
        {
            self.series = Some(series.to_owned());
        } else if self.target_fps.is_none()
            && line.starts_with("settings")
            && line.contains("the title's first settings apply:")
        {
            self.target_fps = line
                .split_once(" frame_rate ")
                .and_then(|(_, tail)| count(tail.split([',', ' ']).next()?))
                .filter(|&n| n > 0);
        } else if self.render.is_none()
            && let Some((_, dispatch)) = line.split_once("first upscaler dispatch")
        {
            let dimensions = |key| {
                let (w, h) = field(dispatch, key)?.split_once('x')?;
                size(w, h)
            };
            // A partial dispatch can't establish a scale. Keep both sizes
            // together from the first complete dispatch, never from a span.
            if let (Some(render), Some(upscale)) = (dimensions("render="), dimensions("upscale=")) {
                self.render = Some(render);
                self.upscale = Some(upscale);
            }
        } else if self.output.is_none()
            && let Some((_, window)) = line.split_once("swap chain: presenting to a window")
        {
            if let (Some(w), Some(h)) = (field(window, "width="), field(window, "height=")) {
                self.output = size(w, h);
            }
        } else if let Some((_, state)) = line.split_once("host ray tracing: ") {
            // rt::make_ready logs "on" before the last allocations. Its
            // caller emits a definitive "off" if initialisation then fails.
            match state.split([',', ' ']).next() {
                Some("on") if self.ray_tracing.is_none() => self.ray_tracing = Some(true),
                Some("off") => self.ray_tracing = Some(false),
                _ if state.starts_with("turned off ") || state == "turned off" => self.ray_tracing = Some(false),
                _ => {}
            }
        } else if line.contains("pipelines: every queued one is made") {
            self.uncached = field(line, "created_without_blob=").and_then(|s| s.parse().ok());
        } else if line.contains("BENCH_WAIT_PIPELINES: done, input released") {
            // Worker totals are thread-seconds. Only this marker measures the actual input hold.
            self.pipeline_wait_ms = field(line, "waited_s=")
                .and_then(decimal)
                .map(|s| (s * 1000.0).round())
                .filter(|&ms| ms < u64::MAX as f64)
                .map(|ms| ms as u64);
        }
    }
}

// Keep the strongest evidence across settings changes. A request can fail, and
// a swap-chain proxy can be installed even while frame generation is off.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Generation {
    Unknown,
    Off,
    Requested,
    Confirmed,
}

impl Generation {
    fn observe(line: &str) -> Self {
        if !line.contains("generat") && !line.contains("Frame Generation") && !line.contains("pictures a second shown")
        {
            return Self::Unknown;
        }
        // The pacer emits its summary only if it showed generated pictures.
        if line.contains("frame generation shown:") || line.contains("XeFG: SDK reported generated frames") {
            return Self::Confirmed;
        }
        // Older reports give two rates, even with no generated pictures.
        if let Some((_, shown)) = line.split_once(" pictures a second shown (")
            && let Some((_, rates)) = shown.split_once(" the title's, ")
            && let Some((generated, _)) = rates.split_once(" generated)")
            && decimal(generated).is_some_and(|rate| rate > 0.0)
        {
            return Self::Confirmed;
        }
        if let Some((_, row)) = line.split_once("Streamline frame generation: ") {
            // DLSS-G's count includes the title frames too.
            let presents = row.split_ascii_whitespace().next().and_then(|n| n.parse::<u64>().ok());
            let shown = row
                .split_once(" frames shown by DLSS-G")
                .and_then(|(prefix, _)| prefix.split_ascii_whitespace().next_back()?.parse::<u64>().ok());
            if matches!((presents, shown), (Some(p), Some(s)) if s > p && p > 0) {
                return Self::Confirmed;
            }
        }
        // Diagnostic builds also report actual generation rates. Some backends
        // share a line, with the FSR rate following the DLSS rate.
        if let Some((_, rates)) = line.split_once(": per second ")
            && let Some((rate, rest)) = rates.split_once(" frames generated")
        {
            let fsr = rest
                .strip_prefix(" by DLSS and ")
                .and_then(|s| s.split_once(" by FSR"))
                .map(|(r, _)| r);
            if decimal(rate).is_some_and(|n| n > 0.0) || fsr.and_then(decimal).is_some_and(|n| n > 0.0) {
                return Self::Confirmed;
            }
        }
        if line.contains("frame generation: on")
            || line.contains("frame generation: context made")
            || line.contains("frame generation: feature made")
            || line.contains("frame generation (proxy): context made")
            || line.contains("frame generation active")
            || line.contains("frame generation was turned on or off")
            || (line.contains("menu: frame_generation ")
                && line.contains(" -> ")
                && !line.contains("at the next start"))
            || (line.contains("frame generation by ") && line.contains(" at the start"))
            || (line.contains("DLSS Frame Generation switched") && field(line, "on=") != Some("false"))
            || (line.contains("generated_each=")
                && field(line, "generated_each=")
                    .and_then(|n| n.parse::<u32>().ok())
                    .is_some_and(|n| n > 0))
            || line.contains("pictures a second shown")
        {
            return Self::Requested;
        }
        if line.contains("frame generation off at the start")
            || line.contains("frame generation: off;")
            || line.ends_with("frame generation: off")
        {
            return Self::Off;
        }
        Self::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTERVALS: &str = "INFO vx_gpu::host: times between presents over 300 frames: shortest 10.7 ms, \
        median 16.7, 95th percentile 20.3, 99th 22.0, longest 22.6; change from one to the next: \
        median 0.1 ms, 95th percentile 7.2, largest 11.7\n";
    const HEADLINE: &str = "INFO vx_gpu::host: 59.8 fps, 16.7 ms/frame (1.9 ms preparing: copies 0.0 ms \
        1.2 MB; 2.1 ms on the GPU; 0.0 ms copying back 0.0 MB), 6193 draws/frame; dropped per frame: 0\n";
    const MEMORY: &str = "INFO vx_gpu::host:   card memory, the system's count: the card's own in use \
        900 MB of a budget of 2000 MB, the PC's shared with the card in use 4096 MB of 15200 MB\n";

    fn with_busy(value: &str) -> String {
        format!(
            "{} without a host pipeline (0 being made), 0 indirect executions; the card about {value}% busy\n",
            HEADLINE.trim_end()
        )
    }

    fn parsed(bytes: &[u8]) -> Performance {
        parse(bytes).expect("readable log").expect("complete report")
    }

    #[test]
    fn distinguishes_open_and_read_errors_from_missing_timings() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("injected read failure"))
            }
        }
        assert!(read(Path::new("")).is_err());
        assert_eq!(parse(INTERVALS.as_bytes()).unwrap(), None);
        let log = format!("{INTERVALS}{HEADLINE}");
        let interrupted = BufReader::new(log.as_bytes().chain(Broken));
        assert!(parse(interrupted).is_err());
    }

    #[test]
    fn averages_headlines_and_takes_the_median_of_interval_p95s() {
        let menu = HEADLINE.replace("6193", "2999");
        let log = format!(
            "{INTERVALS}{menu}{INTERVALS}{HEADLINE}\
             times between presents over 229 frames: shortest 16.5 ms, median 20.0, 95th percentile 29.6, \
             99th 41.1, longest 520.7; change from one to the next: median 0.3 ms, 95th percentile 1.9\n\
             INFO other: interleaved diagnostics\n\
             43.9 fps, 22.8 ms/frame (...), 3000 draws/frame; dropped per frame: 0\n"
        );
        let p = parsed(log.as_bytes());
        assert_eq!(p.samples, 2);
        assert_eq!(p.trend, [59.8, 43.9]);
        assert!((p.avg_fps - 51.85).abs() < 1e-8);
        assert_eq!(p.mean_draws, 4596.5);
        assert_eq!(p.slow_reports, 1);
        assert_eq!(p.median_busy_pct, None);
        assert_eq!(p.peak_local_mib, None);
        assert_eq!(p.peak_budget_pct, None);
        assert!((p.p95_ms - 24.95).abs() < 1e-8);
        assert_eq!(p.worst_ms, 520.7);
        assert_eq!(p.at_target_percent, 50.0);
    }

    #[test]
    fn preserves_half_tenths_when_averaging_logged_fps() {
        let lower = HEADLINE.replace("59.8", "59.7");
        let a = format!("{INTERVALS}{lower}").repeat(6);
        let b = format!("{INTERVALS}{HEADLINE}").repeat(6);
        for log in [format!("{a}{b}"), format!("{b}{a}")] {
            assert_eq!(parsed(log.as_bytes()).avg_fps, 59.75);
        }
    }

    #[test]
    fn only_complete_report_fields_contribute_to_the_means() {
        let compact = "50 fps, 20 ms/frame, 3000 draws/frame; dropped per frame: 0;";
        let mut log =
            format!("times between presents over 250 frames: median 19, 95th percentile 21, longest 27\n{compact}\n");
        for broken in [
            INTERVALS.replace("300 frames", "+300 frames"),
            INTERVALS.replace("shortest 10.7", "shortest NaN"),
            INTERVALS.replace("99th 22.0", "99th "),
            INTERVALS.replace("longest", "second longest"),
        ] {
            log.push_str(&format!("{broken}{HEADLINE}"));
        }
        for broken in [
            HEADLINE.replace("59.8", "59."),
            HEADLINE.replace("59.8", "10000000000"),
            HEADLINE.replace("), 6193", ", 6193"),
            HEADLINE.replace("6193", "+6193"),
            HEADLINE.replace("6193", "6 6193"),
            HEADLINE.replace("frame: 0", "frame: 0;;"),
        ] {
            log.push_str(&format!("{INTERVALS}{broken}"));
        }
        let p = parsed(log.as_bytes());
        assert_eq!(p.samples, 1);
        assert_eq!(p.avg_fps, 50.0);
        assert_eq!(p.mean_draws, 3000.0);
    }

    #[test]
    fn measures_busy_and_budget_per_qualifying_report() {
        let slow = INTERVALS.replace("22.6", "50.0");
        let menu = with_busy("100").replace("6193", "2999");
        let large = MEMORY.replace("900 MB", "1900 MB");
        let over = MEMORY.replace("900 MB", "600 MB").replace("2000 MB", "500 MB");
        let low = with_busy("0");
        let high = with_busy("91");
        let log = format!(
            "{slow}{menu}{large}{slow}{low}INFO other: diagnostics\n{MEMORY}{large}\
             {INTERVALS}{HEADLINE}{INTERVALS}{high}{over}"
        );
        let p = parsed(log.as_bytes());
        assert_eq!(p.samples, 3);
        assert_eq!(p.slow_reports, 1);
        assert_eq!(p.median_busy_pct, Some(45.5));
        assert_eq!(p.peak_local_mib, Some(900));
        assert_eq!(p.peak_budget_pct, Some(120.0));
    }

    #[test]
    fn unusable_optional_values_do_not_skew_or_discard_reports() {
        let mut log = String::new();
        for (rate, used) in [
            ("NaN", "NaN"),
            ("inf", "inf"),
            ("1e300", "1e300"),
            ("-1", "-1"),
            ("101", "1.5"),
        ] {
            let busy = with_busy(rate);
            let memory = MEMORY.replace("900", used);
            log.push_str(&format!("{INTERVALS}{busy}{memory}"));
        }
        let p = parsed(log.as_bytes());
        assert_eq!(p.samples, 5);
        assert_eq!(p.median_busy_pct, None);
        assert_eq!(p.peak_local_mib, None);
        assert_eq!(p.peak_budget_pct, None);

        let busy = with_busy("100");
        for budget in ["0", "NaN", "18446744073709551616"] {
            let memory = MEMORY.replace("2000", budget);
            let log = format!("{log}{INTERVALS}{busy}{memory}");
            let p = parsed(log.as_bytes());
            assert_eq!(p.median_busy_pct, Some(100.0));
            assert_eq!(p.peak_local_mib, Some(900));
            assert_eq!(p.peak_budget_pct, None);
        }
    }

    #[test]
    fn never_attaches_memory_across_broken_or_unpaired_rows() {
        for barrier in [
            HEADLINE.to_owned(),
            HEADLINE.replace("6193", "2999"),
            INTERVALS.to_owned(),
            INTERVALS.replace("20.3", "NaN"),
            format!("{INTERVALS}59.8 fps, 16.7 ms/frame\n{HEADLINE}"),
            format!("{INTERVALS}{}", HEADLINE.replace("frame: 0", "frame:")),
            "card memory, the system's\n".to_owned(),
            MEMORY.replace("900 MB", "unknown"),
            format!("{}\n", "x".repeat(MAX_LINE)),
        ] {
            let log = format!("{INTERVALS}{HEADLINE}{barrier}{MEMORY}");
            let p = parsed(log.as_bytes());
            assert_eq!(p.samples, 1);
            assert_eq!(p.peak_local_mib, None);
            assert_eq!(p.peak_budget_pct, None);
        }
    }

    #[test]
    fn reads_observed_sizes_and_completed_input_hold() {
        let log = format!(
            "\u{feff}console        Xbox Series S\r\n\
             dlss           frame generation off at the start; changed in the layer's menu\n\
             settings       the title's first settings apply: ours put in: frame_rate 120 (the title's 30)\n\
             swap chain: presenting to a window width=3840 height=2160 format=28\n\
             host ray tracing: off, the title's build calls make no structures\n\
             pipelines: every queued one is made, the title gets its input \
             created_without_blob=0 workers_making_s=19.9\n\
             BENCH_WAIT_PIPELINES: done, input released waited_s=2.4\n\
             FSR: first upscaler dispatch inputs audited \x1b[2mrender\x1b[0m=1280x720 upscale=2560x1440\n\
             {INTERVALS}{HEADLINE}"
        );
        let p = parsed(log.as_bytes());
        assert_eq!(p.series.as_deref(), Some("S"));
        assert_eq!(p.target_fps, Some(120));
        assert_eq!(p.render.as_deref(), Some("1280x720"));
        assert_eq!(p.upscale.as_deref(), Some("2560x1440"));
        assert_eq!(p.output.as_deref(), Some("3840x2160"));
        assert_eq!(p.frame_generation, Some(false));
        assert_eq!(p.ray_tracing, Some(false));
        assert_eq!(p.uncached, Some(0));
        assert_eq!(p.pipeline_wait_ms, Some(2400));
    }

    #[test]
    fn keeps_the_first_dispatch_and_never_assumes_a_matching_swap_chain() {
        let log = format!(
            "upscaler: first upscaler dispatch succeeded upscaler=\"XeSS\" render=1920x1080 upscale=1920x1080\n\
             upscaler: first upscaler dispatch succeeded upscaler=\"DLSS\" render=1280x720 upscale=2560x1440\n\
             {INTERVALS}{HEADLINE}"
        );
        let p = parsed(log.as_bytes());
        assert_eq!(p.render.as_deref(), Some("1920x1080"));
        assert_eq!(p.upscale.as_deref(), Some("1920x1080"));
        assert_eq!(p.output, None);
        let log = format!("{log}swap chain: presenting to a window width=3840 height=2160\n");
        let p = parsed(log.as_bytes());
        assert_eq!(p.render, p.upscale);
        assert_eq!(p.output.as_deref(), Some("3840x2160"));
    }

    #[test]
    fn uses_only_complete_sizes_from_the_corresponding_message() {
        let log = format!(
            "render=1920x1080 first upscaler dispatch upscale=1920x1080\n\
             first upscaler dispatch render=1920x1080 upscale=+1920x1080\n\
             width=1920 swap chain: presenting to a window height=1080\n\
             {INTERVALS}{HEADLINE}"
        );
        let p = parsed(log.as_bytes());
        assert_eq!((p.render, p.upscale, p.output), (None, None, None));
        let log = format!(
            "{log}first upscaler dispatch render=1280x720 upscale=1920x1080\n\
             swap chain: presenting to a window width=1920 height=1080\n"
        );
        let p = parsed(log.as_bytes());
        assert_eq!(p.render.as_deref(), Some("1280x720"));
        assert_eq!(p.upscale.as_deref(), Some("1920x1080"));
        assert_eq!(p.output, p.upscale);
    }

    #[test]
    fn keeps_initial_cap_and_explicit_rt_failure() {
        let log = format!(
            "settings    the title's first settings apply: frame_rate 60, resolution 1280x720\n\
             settings    the title's first settings apply: frame_rate 120\n\
             host ray tracing: the device's ray-tracing tier tier=1.1\n\
             {INTERVALS}{HEADLINE}"
        );
        let p = parsed(log.as_bytes());
        assert_eq!(p.target_fps, Some(60));
        assert_eq!(p.ray_tracing, None);
        let on = "host ray tracing: on, the triangles' positions are copied into a pool\n";
        assert_eq!(parsed(format!("{log}{on}").as_bytes()).ray_tracing, Some(true));
        for off in [
            "host ray tracing: off, the title's build calls make no structures",
            "host ray tracing: turned off by REVIVE_RT",
        ] {
            for states in [format!("{on}{off}\n"), format!("{off}\n{on}")] {
                assert_eq!(parsed(format!("{log}{states}").as_bytes()).ray_tracing, Some(false));
            }
        }
    }

    #[test]
    fn distinguishes_generation_switches_from_delivered_pictures() {
        let log = format!(
            "frame generation off at the start\n\
             Streamline: DLSS Frame Generation switched on=false times=1 code=0\n\
             settings    menu: frame_generation off -> 2x, at the next start\n\
             {INTERVALS}{HEADLINE}"
        );
        assert_eq!(parsed(log.as_bytes()).frame_generation, Some(false));
        for request in [
            "DLSS frame generation: feature made",
            "XeSS frame generation active (2x).",
            "swap chain: made again on another queue, frame generation was turned on or off",
            "settings    menu: frame_generation off -> 2x, at once, by the layer",
            "Streamline: DLSS Frame Generation switched",
            "frame generation: 45.0 pictures a second shown (45.0 the title's, 0.0 generated)",
        ] {
            let log = format!("{log}{request}\nframe generation: off;\n");
            assert_eq!(parsed(log.as_bytes()).frame_generation, None, "{request}");
        }
        let log = format!("{log}frame generation: 90.0 pictures a second shown (45.0 the title's, 45.0 generated)\n");
        let p = parsed(log.as_bytes());
        assert_eq!(p.frame_generation, Some(true));
        assert_eq!(p.avg_fps, 59.8);
    }

    #[test]
    fn proxy_setup_and_switch_requests_do_not_prove_frames_were_generated() {
        let log = format!(
            "XeFG: proxy swap chain initialized active_multiplier=2\n\
             Streamline: our swap chain is Streamline's proxy; DLSS Frame Generation runs on its presents\n\
             {INTERVALS}{HEADLINE}"
        );
        assert_eq!(parsed(log.as_bytes()).frame_generation, None);
        let log = format!(
            "{log}frame generation off at the start\n\
             Streamline: DLSS Frame Generation switched on=true times=2 code=1\n\
             frame generation: off; the title's frames are presented as they are\n"
        );
        assert_eq!(parsed(log.as_bytes()).frame_generation, None);
        for marker in [
            "XeFG: SDK reported generated frames frames_presented=2",
            "Streamline frame generation: 30 presents (1.00 per title frame), 60 frames shown by DLSS-G",
            "frame generation FSR 2x: per second 0.0 frames generated by DLSS and 50.4 by FSR, 101.0 presented",
            "frame generation by MVFG: per second 35.1 frames generated; per frame of the title 0.00 failed",
        ] {
            let confirmed = format!("{log}{marker}\nframe generation: off;\n");
            assert_eq!(parsed(confirmed.as_bytes()).frame_generation, Some(true));
        }
    }

    #[test]
    fn keeps_evidence_of_generation_and_leaves_missing_measurements_unknown() {
        let log = format!(
            "dlss           frame generation by DLSS available: at most 3 generated\n\
             swap chain: presenting to a window width=1920 height=1080\n\
             FSR: the title's upscaler context made max_render=3840x2160 max_upscale=3840x2160\n\
             BENCH_WAIT_PIPELINES: still making pipelines waited_s=8.0\n\
             pipelines: every queued one is made, the title gets its input created_without_blob=17 translating_s=3.0\n\
             {INTERVALS}{HEADLINE}"
        );
        let p = parsed(log.as_bytes());
        assert_eq!(p.frame_generation, None);
        assert_eq!(p.pipeline_wait_ms, None);
        assert_eq!(p.uncached, Some(17));
        assert_eq!(p.render, None);
        assert_eq!(p.output.as_deref(), Some("1920x1080"));
        let log = format!(
            "{log}frame generation off at the start\nframe generation shown: 120.0 pictures/s\n\
             frame generation: off; the title's frames are presented as they are\n"
        );
        let p = parsed(log.as_bytes());
        assert_eq!(p.frame_generation, Some(true));
        assert_eq!(p.avg_fps, 59.8);
    }

    #[test]
    fn rejects_incomplete_malformed_and_reused_pairs() {
        let bad = HEADLINE.replace("59.8", "NaN");
        let broken = INTERVALS.replace("20.3", "1e300");
        let log = format!("{HEADLINE}{INTERVALS}{bad}{HEADLINE}{INTERVALS}{broken}{HEADLINE}{INTERVALS}");
        assert!(parse(log.as_bytes()).unwrap().is_none());
    }

    #[test]
    fn skips_an_oversized_line_and_recovers_at_the_next_report() {
        let mut log = vec![0xff; MAX_LINE + 1];
        log.extend_from_slice(format!("{INTERVALS}{HEADLINE}").as_bytes());
        assert!(parse(log.as_slice()).unwrap().is_none());
        log.extend_from_slice(format!("{INTERVALS}{HEADLINE}").as_bytes());
        assert_eq!(parsed(log.as_slice()).samples, 1);
    }

    #[test]
    fn keeps_only_recent_samples_in_order() {
        let first = with_busy("75").replace("59.8", "35.0").replace("6193", "3000");
        let slow = INTERVALS.replace("22.6", "50.0");
        let last = HEADLINE.replace("59.8", "59.5");
        let mut log = format!("{slow}{first}{MEMORY}").into_bytes();
        log.extend_from_slice(format!("{INTERVALS}{HEADLINE}").repeat(MAX_WINDOWS - 1).as_bytes());
        log.extend_from_slice(format!("{INTERVALS}{last}").as_bytes());
        let p = parsed(log.as_slice());
        assert_eq!(p.samples as usize, MAX_WINDOWS);
        assert_eq!(p.trend.len(), 48);
        assert_eq!(p.trend[0], 59.8);
        assert_eq!(p.trend[47], 59.5);
        assert_eq!(p.at_target_percent, 100.0);
        assert_eq!(p.mean_draws, 6193.0);
        assert_eq!(p.slow_reports, 0);
        assert_eq!(p.median_busy_pct, None);
        assert_eq!(p.peak_local_mib, None);
        assert_eq!(p.peak_budget_pct, None);
    }
}
