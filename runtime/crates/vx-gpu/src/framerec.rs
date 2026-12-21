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
pub(crate) const COUNTERS: usize = 26;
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
    // Settles' waits for the card by why they settled (`host`'s `WHY_` places).
    ("settle_sync_ms", 1e-3),
    ("settle_value_ms", 1e-3),
    ("settle_stale_ms", 1e-3),
    ("settle_read_ms", 1e-3),
    ("settle_run_ms", 1e-3),
    ("settle_most_ms", 1e-3),
    ("settle_fence_ms", 1e-3),
    // Waits to take the queues' releasing lock (at the title's presents too).
    ("release_wait_ms", 1e-3),
    // Changes of title memory's mapping, and their waits for reads in place.
    ("remaps", 1.0),
    ("remap_wait_ms", 1e-3),
    // The pager: the system's commits and decommits, hand-outs refused.
    ("pager_sys_ms", 1e-6),
    ("pager_refused_mb", 1e-6),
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
    drop(s);
    start_wait_sampler();
    tracing::info!(first_segment, "BENCH_RECORD_START: recording every frame (VICTORYX_BENCH_CSV)");
}

/// A wait of one of our threads, as the sampler saw it: when it began (ms
/// from [`start`]), how long it lasted, the thread, what it waited for
/// (`crate::stall`'s `Doing`) and its argument (an address or a number).
#[derive(Clone, Copy)]
struct Wait {
    at_ms: f64,
    ms: f64,
    thread: u32,
    what: u32,
    arg: u64,
}

/// Waits shorter than this are not kept.
const WAIT_KEPT_MS: f64 = 8.0;
static WAITS: Mutex<Vec<Wait>> = Mutex::new(Vec::new());
static SAMPLER: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);

/// While recording, every 2 ms: which of our threads wait, and for what
/// (`crate::stall`'s slots); a wait seen for [`WAIT_KEPT_MS`] or longer is
/// kept, with its own clock (the slots' time is coarse, 100 ms).
fn start_wait_sampler() {
    WAITS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    let started = state().started.unwrap_or_else(Instant::now);
    let spawned = std::thread::Builder::new().name("vx-bench-waits".to_owned()).spawn(move || {
        let mut now_waiting: Vec<(u32, u32, u64)> = Vec::with_capacity(64);
        let mut open: std::collections::HashMap<(u32, u32, u64), Instant> = std::collections::HashMap::new();
        while ON.load(Relaxed) {
            let now = Instant::now();
            crate::stall::waits_now(&mut now_waiting);
            for key in &now_waiting {
                open.entry(*key).or_insert(now);
            }
            let mut ended = Vec::new();
            open.retain(|key, since| {
                if now_waiting.contains(key) {
                    return true;
                }
                ended.push((*key, *since));
                false
            });
            for ((thread, what, arg), since) in ended {
                let ms = now.saturating_duration_since(since).as_secs_f64() * 1e3;
                if ms >= WAIT_KEPT_MS {
                    let at_ms = since.saturating_duration_since(started).as_secs_f64() * 1e3;
                    let mut waits = WAITS.lock().unwrap_or_else(|e| e.into_inner());
                    if waits.len() < 1 << 20 {
                        waits.push(Wait { at_ms, ms, thread, what, arg });
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    });
    if let Ok(handle) = spawned {
        *SAMPLER.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
    }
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
    if let Some(sampler) = SAMPLER.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = sampler.join();
    }
    let waits = std::mem::take(&mut *WAITS.lock().unwrap_or_else(|e| e.into_inner()));
    let waits_path = path.with_file_name(format!(
        "{}-waits.csv",
        path.file_stem().map_or_else(|| "frames".into(), |s| s.to_string_lossy())
    ));
    if let Err(e) = write_waits(&waits_path, &waits) {
        tracing::warn!(path = %waits_path.display(), error = %e, "BENCH_RECORD_FAILED (waits)");
    }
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

fn write_waits(path: &std::path::Path, waits: &[Wait]) -> std::io::Result<()> {
    let mut out = std::io::BufWriter::new(std::fs::File::create(path)?);
    writeln!(out, "t_ms,wait_ms,thread,what,arg")?;
    for w in waits {
        writeln!(
            out,
            "{:.1},{:.1},{},{},{:#x}",
            w.at_ms,
            w.ms,
            w.thread,
            crate::stall::doing_name(w.what),
            w.arg
        )?;
    }
    out.flush()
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

    /// The two tests that read or write `VICTORYX_BENCH_CSV` take this first.
    static BENCH_CSV_ENV: Mutex<()> = Mutex::new(());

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

    #[test]
    fn target_reads_the_bench_csv_env_and_names_a_folder_run() {
        let _env = BENCH_CSV_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let saved = std::env::var_os("VICTORYX_BENCH_CSV");
        // SAFETY: held under BENCH_CSV_ENV, the only tests that touch it.
        unsafe { std::env::remove_var("VICTORYX_BENCH_CSV") };
        assert!(!wanted());
        assert!(target().is_none());

        // SAFETY: as above.
        unsafe { std::env::set_var("VICTORYX_BENCH_CSV", "   ") };
        assert!(target().is_none());
        // SAFETY: as above.
        unsafe { std::env::set_var("VICTORYX_BENCH_CSV", "\"\"") };
        assert!(target().is_none());

        // A file path: trimmed and unquoted as given.
        // SAFETY: as above.
        unsafe { std::env::set_var("VICTORYX_BENCH_CSV", " \"C:\\tmp\\run.csv\" ") };
        assert!(wanted());
        assert_eq!(target(), Some(std::path::PathBuf::from("C:\\tmp\\run.csv")));

        // An existing folder gets a stamped file inside.
        let dir = std::env::temp_dir().join(format!("vx-framerec-target-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // SAFETY: as above.
        unsafe { std::env::set_var("VICTORYX_BENCH_CSV", dir.as_os_str()) };
        let stamped = target().unwrap();
        assert_eq!(stamped.parent(), Some(dir.as_path()));
        let name = stamped.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            name.starts_with("frames-") && name.ends_with(".csv"),
            "{name}"
        );
        let _ = std::fs::remove_dir_all(&dir);

        // A path without an extension is taken as a folder too.
        // SAFETY: as above.
        unsafe { std::env::set_var("VICTORYX_BENCH_CSV", "C:\\noext\\run") };
        let stamped = target().unwrap();
        assert_eq!(
            stamped.parent(),
            Some(std::path::Path::new("C:\\noext\\run"))
        );
        assert!(
            stamped
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("frames-")
        );

        match saved {
            // SAFETY: as above.
            Some(v) => unsafe { std::env::set_var("VICTORYX_BENCH_CSV", v) },
            // SAFETY: as above.
            None => unsafe { std::env::remove_var("VICTORYX_BENCH_CSV") },
        }
    }

    #[test]
    fn write_csv_scales_columns_and_names_them_in_counter_order() {
        let dir = std::env::temp_dir().join(format!("vx-framerec-cols-{}", std::process::id()));
        let path = dir.join("nested").join("frames.csv");
        let mut row = Row {
            at_us: 2_500_000,
            frame_us: 33_333,
            segment: 5,
            title_frame: 7,
            pso_waiting: 2,
            vram_used_mb: 300,
            vram_budget_mb: 700,
            reaper_mb: 12,
            ..Row::default()
        };
        row.moved[0] = 2500; // submit_cpu_ms, microseconds
        row.moved[1] = 0; // gpu_wait_ms
        row.moved[3] = 3_500_000; // copy_mb, bytes
        row.moved[6] = 5; // settles, a count
        row.moved[12] = 1; // draws, a count
        row.moved[24] = 5000; // pager_sys_ms, microseconds at 1e-6
        row.moved[25] = 2_000_000; // pager_refused_mb, bytes
        write_csv(&path, &[row], &["world".into()]).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        let mut lines = text.lines();
        let header: Vec<&str> = lines.next().unwrap().split(',').collect();
        assert_eq!(header[..4], ["t_ms", "frame_ms", "segment", "title_frame"]);
        let expected: Vec<&str> = COLUMNS.iter().map(|(name, _)| *name).collect();
        assert_eq!(&header[4..4 + COUNTERS], &expected[..]);
        assert_eq!(
            &header[4 + COUNTERS..],
            ["pso_waiting", "vram_used_mb", "vram_budget_mb", "reaper_mb"]
        );

        let first: Vec<&str> = lines.next().unwrap().split(',').collect();
        assert_eq!(first.len(), header.len());
        let col = |name: &str| first[header.iter().position(|h| *h == name).unwrap()];
        assert_eq!(col("t_ms"), "2500.000");
        assert_eq!(col("frame_ms"), "33.333");
        // A segment index past the list is named `?`.
        assert_eq!(col("segment"), "?");
        assert_eq!(col("title_frame"), "7");
        assert_eq!(col("submit_cpu_ms"), "2.500");
        assert_eq!(col("gpu_wait_ms"), "0.000");
        assert_eq!(col("copy_mb"), "3.500");
        assert_eq!(col("settles"), "5");
        assert_eq!(col("draws"), "1");
        assert_eq!(col("pager_sys_ms"), "0.005");
        assert_eq!(col("pager_refused_mb"), "2.000");
        assert_eq!(col("pso_waiting"), "2");
        assert_eq!(col("vram_used_mb"), "300");
        assert_eq!(col("vram_budget_mb"), "700");
        assert_eq!(col("reaper_mb"), "12");
    }

    #[test]
    fn write_waits_writes_its_header_and_rows() {
        let dir = std::env::temp_dir().join(format!("vx-framerec-waits-{}", std::process::id()));
        let path = dir.join("run-waits.csv");
        std::fs::create_dir_all(&dir).unwrap();
        let waits = [
            Wait {
                at_ms: 12.34,
                ms: 9.87,
                thread: 42,
                what: 7,
                arg: 0x7ff6_1234_5678,
            },
            Wait {
                at_ms: 0.0,
                ms: 100.0,
                thread: 1,
                what: 4,
                arg: 0,
            },
        ];
        write_waits(&path, &waits).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "t_ms,wait_ms,thread,what,arg");
        assert_eq!(lines[1], "12.3,9.9,42,card_wait,0x7ff612345678");
        assert_eq!(lines[2], "0.0,100.0,1,reading_wait,0x0");

        // No waits still writes the header.
        let dir = std::env::temp_dir().join(format!("vx-framerec-waits0-{}", std::process::id()));
        let path = dir.join("empty-waits.csv");
        std::fs::create_dir_all(&dir).unwrap();
        write_waits(&path, &[]).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(text, "t_ms,wait_ms,thread,what,arg\n");
    }

    #[test]
    fn start_segment_frames_and_finish_write_the_run() {
        let _env = BENCH_CSV_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("vx-framerec-run-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let csv = dir.join("run.csv");
        // SAFETY: held under BENCH_CSV_ENV, the only tests that touch it.
        unsafe { std::env::set_var("VICTORYX_BENCH_CSV", csv.as_os_str()) };

        start("first");
        assert!(ON.load(Relaxed));
        // A step already named keeps its index; a new one is appended.
        segment("second");
        assert_eq!(SEGMENT.load(Relaxed), 1);
        segment("first");
        assert_eq!(SEGMENT.load(Relaxed), 0);
        segment("second");
        assert_eq!(SEGMENT.load(Relaxed), 1);

        // The first frame only sets the baseline; the next two make rows.
        let t1 = Instant::now();
        frame(t1);
        frame(t1 + std::time::Duration::from_millis(16));
        frame(t1 + std::time::Duration::from_millis(24));

        finish();
        assert!(!ON.load(Relaxed));
        // After finish, a segment name changes nothing.
        segment("third");
        assert_eq!(SEGMENT.load(Relaxed), 1);
        // SAFETY: as above.
        unsafe { std::env::remove_var("VICTORYX_BENCH_CSV") };

        let text = std::fs::read_to_string(&csv).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3, "{text}");
        let first: Vec<&str> = lines[1].split(',').collect();
        let second: Vec<&str> = lines[2].split(',').collect();
        assert_eq!(first[1], "16.000");
        assert_eq!(first[2], "second");
        assert_eq!(first[3], crate::frame::current().to_string());
        assert_eq!(second[1], "8.000");
        assert_eq!(second[2], "second");
        assert_eq!(first.len(), lines[0].split(',').count());

        let waits = csv.with_file_name("run-waits.csv");
        let waits_text = std::fs::read_to_string(&waits).unwrap();
        assert!(
            waits_text.starts_with("t_ms,wait_ms,thread,what,arg\n"),
            "{waits_text}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
