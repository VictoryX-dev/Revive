//! Per-frame recorder for the benchmark harness (`VICTORYX_BENCH` with
//! `VICTORYX_BENCH_CSV=<file or folder>`): one row per title frame shown,
//! from the moment the harness starts it ([`start`]) to the end of the run
//! ([`finish`]), written as CSV. Each row holds the frame time, the step of
//! the run it fell in ([`segment`]) and how much of each of the layer's own
//! counters moved during that frame, so that a long frame can be put down to
//! what happened in it (a pipeline the title waited for, a settle with the
//! card, a burst of copies, the card standing idle, ...).
//!
//! The counters are the ones the frame meter already keeps
//! (`host::rec_counters`). Most of them are set back to 0 once a second (or
//! every 5 s) by their own log lines; a counter found lower than at the frame
//! before was set back, and its whole value counts for this frame. What moved
//! between the last read and the reset is lost, a few microseconds a second.
//!
//! Cost: one relaxed load per present while nothing records. Recording takes
//! one uncontended lock and about twenty relaxed loads per present, into rows
//! allocated at [`start`] (never grown while recording).

use std::io::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::Instant;

/// Rows one run can hold: 262144, over 70 minutes at 60 fps.
const CAPACITY: usize = 1 << 18;

/// The counters of `host::rec_counters`, in its order.
pub(crate) const COUNTERS: usize = 14;
/// Their CSV columns, and the scale from the counter's unit to the column's:
/// microseconds to ms, bytes to MB, or counts as they are.
const COLUMNS: [(&str, f64); COUNTERS] = [
    ("submit_cpu_ms", 1e-3),
    ("gpu_wait_ms", 1e-3),
    ("copy_ms", 1e-3),
    ("copy_mb", 1e-6),
    ("copyback_ms", 1e-3),
    ("copyback_mb", 1e-6),
    ("settles", 1.0),
    ("settle_wait_ms", 1e-3),
    ("card_idle_ms", 1e-3),
    ("submissions", 1.0),
    ("pso_blocked_ms", 1e-3),
    ("pso_in_play", 1.0),
    ("draws", 1.0),
    ("dropped_draws", 1.0),
];

#[derive(Clone, Copy, Default)]
struct Row {
    /// Microseconds from [`start`] to this present.
    at_us: u64,
    /// Microseconds since the present before.
    frame_us: u32,
    segment: u16,
    title_frame: u64,
    moved: [u64; COUNTERS],
    pso_waiting: u32,
    vram_used_mb: u32,
    vram_budget_mb: u32,
    reaper_mb: u32,
}

struct State {
    rows: Vec<Row>,
    before: [u64; COUNTERS],
    started: Option<Instant>,
    last: Option<Instant>,
    segments: Vec<String>,
}

static ON: AtomicBool = AtomicBool::new(false);
static SEGMENT: AtomicU32 = AtomicU32::new(0);
static OVERFLOWED: AtomicU64 = AtomicU64::new(0);
static STATE: Mutex<State> =
    Mutex::new(State { rows: Vec::new(), before: [0; COUNTERS], started: None, last: None, segments: Vec::new() });

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Where the rows go (`VICTORYX_BENCH_CSV`): `None` records nothing.
fn target() -> Option<std::path::PathBuf> {
    let raw = std::env::var_os("VICTORYX_BENCH_CSV")?;
    let raw = raw.to_string_lossy().trim().trim_matches('"').to_owned();
    if raw.is_empty() {
        return None;
    }
    let path = std::path::PathBuf::from(raw);
    if path.is_dir() || path.extension().is_none() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        return Some(path.join(format!("frames-{stamp}.csv")));
    }
    Some(path)
}

/// Whether `VICTORYX_BENCH_CSV` asks for a recording.
pub fn wanted() -> bool {
    target().is_some()
}

/// Starts recording (the harness: once the player is in the world). Does
/// nothing without `VICTORYX_BENCH_CSV`.
pub fn start(first_segment: &str) {
    if !wanted() {
        return;
    }
    let mut s = state();
    s.rows = Vec::with_capacity(CAPACITY);
    s.before = crate::host::rec_counters();
    s.started = Some(Instant::now());
    s.last = None;
    s.segments = vec![first_segment.to_owned()];
    SEGMENT.store(0, Relaxed);
    OVERFLOWED.store(0, Relaxed);
    ON.store(true, Relaxed);
    tracing::info!(first_segment, "BENCH_RECORD_START: recording every frame (VICTORYX_BENCH_CSV)");
}

/// The frames from now on belong to the run's step `name`.
pub fn segment(name: &str) {
    if !ON.load(Relaxed) {
        return;
    }
    let mut s = state();
    let index = match s.segments.iter().position(|n| n == name) {
        Some(i) => i,
        None => {
            s.segments.push(name.to_owned());
            s.segments.len() - 1
        }
    };
    SEGMENT.store(index as u32, Relaxed);
}

/// One title frame shown (the frame meter, after `Present` returned).
#[inline]
pub(crate) fn frame(now: Instant) {
    if !ON.load(Relaxed) {
        return;
    }
    frame_on(now);
}

#[cold]
#[inline(never)]
fn frame_on(now: Instant) {
    let counters = crate::host::rec_counters();
    let figures = crate::cardmem::figures();
    let waiting = crate::pipeline::make_waiting();
    let reaper = crate::host::reaper_bytes();
    let mut s = state();
    let Some(started) = s.started else { return };
    let Some(last) = s.last.replace(now) else {
        s.before = counters;
        return;
    };
    let mut moved = [0; COUNTERS];
    for (i, m) in moved.iter_mut().enumerate() {
        let (now_v, then_v) = (counters[i], s.before[i]);
        *m = if now_v >= then_v { now_v - then_v } else { now_v };
    }
    s.before = counters;
    if s.rows.len() >= s.rows.capacity() {
        OVERFLOWED.fetch_add(1, Relaxed);
        return;
    }
    let mb = |b: u64| (b >> 20).min(u64::from(u32::MAX)) as u32;
    let row = Row {
        at_us: now.saturating_duration_since(started).as_micros() as u64,
        frame_us: now.saturating_duration_since(last).as_micros().min(u128::from(u32::MAX)) as u32,
        segment: SEGMENT.load(Relaxed).min(u32::from(u16::MAX)) as u16,
        title_frame: crate::frame::current(),
        moved,
        pso_waiting: waiting.min(u64::from(u32::MAX)) as u32,
        vram_used_mb: figures.map_or(0, |f| mb(f.used)),
        vram_budget_mb: figures.map_or(0, |f| mb(f.budget)),
        reaper_mb: mb(reaper as u64),
    };
    s.rows.push(row);
}

/// Stops recording and writes the rows (the harness: at the end of the run).
pub fn finish() {
    if !ON.swap(false, Relaxed) {
        return;
    }
    let Some(path) = target() else { return };
    let (rows, segments) = {
        let mut s = state();
        (std::mem::take(&mut s.rows), std::mem::take(&mut s.segments))
    };
    match write_csv(&path, &rows, &segments) {
        Ok(()) => tracing::info!(
            path = %path.display(),
            frames = rows.len(),
            overflowed = OVERFLOWED.load(Relaxed),
            "BENCH_RECORD_WRITTEN"
        ),
        Err(e) => tracing::warn!(path = %path.display(), error = %e, "BENCH_RECORD_FAILED"),
    }
}

fn write_csv(path: &std::path::Path, rows: &[Row], segments: &[String]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut out = std::io::BufWriter::new(std::fs::File::create(path)?);
    write!(out, "t_ms,frame_ms,segment,title_frame")?;
    for (name, _) in COLUMNS {
        write!(out, ",{name}")?;
    }
    writeln!(out, ",pso_waiting,vram_used_mb,vram_budget_mb,reaper_mb")?;
    for r in rows {
        let seg = segments.get(usize::from(r.segment)).map_or("?", String::as_str);
        write!(out, "{:.3},{:.3},{seg},{}", r.at_us as f64 / 1e3, f64::from(r.frame_us) / 1e3, r.title_frame)?;
        for (i, (_, scale)) in COLUMNS.iter().enumerate() {
            let v = r.moved[i] as f64 * scale;
            if *scale == 1.0 {
                write!(out, ",{}", r.moved[i])?;
            } else {
                write!(out, ",{v:.3}")?;
            }
        }
        writeln!(out, ",{},{},{},{}", r.pso_waiting, r.vram_used_mb, r.vram_budget_mb, r.reaper_mb)?;
    }
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_csv_has_one_column_per_value() {
        let dir = std::env::temp_dir().join(format!("vx-framerec-{}", std::process::id()));
        let path = dir.join("frames.csv");
        let row = Row { at_us: 1500, frame_us: 16_667, segment: 1, title_frame: 42, ..Row::default() };
        write_csv(&path, &[row], &["world".into(), "cruise".into()]).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let mut lines = text.lines();
        let header = lines.next().unwrap();
        let first = lines.next().unwrap();
        assert_eq!(header.split(',').count(), first.split(',').count());
        assert!(first.starts_with("1.500,16.667,cruise,42,"), "{first}");
    }

    #[test]
    fn a_counter_set_back_counts_whole() {
        // The rule `frame_on` applies to each counter.
        let delta = |now: u64, then: u64| if now >= then { now - then } else { now };
        assert_eq!(delta(150, 100), 50);
        assert_eq!(delta(20, 100), 20);
    }
}
