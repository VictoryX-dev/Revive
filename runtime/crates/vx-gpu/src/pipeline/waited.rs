//! `REVIVE_WARM_BY_WAITS` orders listed graphics pipelines by earlier
//! first-draw waits. By default the title waits for the entire startup
//! queue, so this changes the order within that wait. The optional in-play
//! lane also consults these scores, but normally excludes previously drawn
//! pipelines. Its entries usually tie unless the two histories differ.
//!
//! The warm order of the listed pipelines knows which were drawn before
//! (`super::created`), not which of them cost a frame. A pipeline a draw
//! stood 600 ms for in each of the last runs goes ahead of one drawn once
//! and found made. Each run's first ask of a pipeline is noted ([`note`]);
//! at the end the file beside the blobs takes them in ([`save`]): the worst
//! wait decays by 1/8 a run unless a longer one comes, and the runs that
//! drew it are counted.
//!
//! Ported from PengVIn 9293224 (GPL-3.0-or-later), the wait history of its
//! object catalog (`History::priority`, `learn`); kept here as a text file of
//! our own rather than in a database.

use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use parking_lot::Mutex;
use rustc_hash::FxHashMap;

/// Beside the pipelines' blobs (`super::blobs::dir`): its first line
/// [`HEADER`], then a line a pipeline: its key, its worst wait in ms and the
/// runs that drew it.
const FILE: &str = "pipeline-waits.txt";
const HEADER: &str = "VICWAITS1";
const SEEDS_FILE: &str = "session-seeds.txt";
const SEEDS_HEADER: &str = "VICSEED1";
const MAX_SEED_SAMPLES: usize = 64;

/// Live-gameplay PSO wait threshold (>= 25 ms) recorded for `zip-logs` and
/// `launcher-web` diagnostics regardless of `REVIVE_WARM_BY_WAITS`.
pub(super) const LIVE_STALL_MS: u32 = 25;
pub(super) const LIVE_STALL: Duration = Duration::from_millis(LIVE_STALL_MS as u64);

/// A wait counts for no more than this: a pipeline that stood for minutes
/// behind a stuck worker says nothing more than one that stood for two.
const LONGEST_MS: u32 = 120_000;
/// Nor do more runs than these.
const RUNS_COUNTED: u32 = 100;

/// What earlier runs say of one pipeline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Past {
    /// The longest a first draw stood for it, decayed by 1/8 a run.
    pub(super) worst_ms: u32,
    /// The runs that drew with it.
    pub(super) runs: u32,
}

impl Past {
    /// Where it goes in the warm order, the higher the sooner: its worst wait
    /// (1 ms more, so that one never waited for still counts its runs) times
    /// its runs and one.
    pub(super) fn priority(self) -> u64 {
        (u64::from(self.worst_ms.min(LONGEST_MS)) + 1) * (u64::from(self.runs.min(RUNS_COUNTED)) + 1)
    }

    /// A run drew with it and its first draw stood `waited_ms` for it.
    fn learn(&mut self, waited_ms: u32) {
        let decayed = u32::try_from(u64::from(self.worst_ms) * 7 / 8).unwrap_or(u32::MAX);
        self.worst_ms = decayed.max(waited_ms.min(LONGEST_MS));
        self.runs = self.runs.saturating_add(1);
    }
}

/// `REVIVE_WARM_BY_WAITS=1`: the waits are noted, kept and used. Off,
/// nothing of this module runs and the file is neither read nor written.
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("REVIVE_WARM_BY_WAITS")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"));
        if on {
            tracing::info!(
                pipelines = past().len(),
                "pipelines: those first draws of earlier runs waited for longest are made first (REVIVE_WARM_BY_WAITS)"
            );
        }
        on
    })
}

/// What the file says, read once.
fn past() -> &'static FxHashMap<String, Past> {
    static PAST: OnceLock<FxHashMap<String, Past>> = OnceLock::new();
    PAST.get_or_init(|| {
        super::blobs::dir()
            .and_then(|dir| std::fs::read_to_string(dir.join(FILE)).ok())
            .map_or_else(FxHashMap::default, |text| parse(&text))
    })
}

/// Where the pipeline with `key` goes in the warm order ([`Past::priority`]).
pub(super) fn priority_of(key: &str) -> u64 {
    past().get(key).copied().unwrap_or_default().priority()
}

/// This run's first draws: the longest each stood, in ms.
static THIS_RUN: Mutex<Option<FxHashMap<String, u32>>> = Mutex::new(None);
/// Live-gameplay PSO stalls (>= [`LIVE_STALL_MS`]) observed in this session.
static LIVE_STALLS: Mutex<Option<FxHashMap<String, u32>>> = Mutex::new(None);

/// The first draw with the pipeline with `key` in this run stood `waited`
/// for it (nothing if it was made already).
pub(super) fn note(key: &str, waited: Duration) {
    let ms = u32::try_from(waited.as_millis()).unwrap_or(u32::MAX);
    let mut run = THIS_RUN.lock();
    let worst = run.get_or_insert_with(FxHashMap::default).entry(key.to_owned()).or_insert(0);
    *worst = (*worst).max(ms);
}

/// Records an uncached/delayed PSO wait of at least [`LIVE_STALL_MS`] during
/// live gameplay (outside menu hold) so testers and `launcher-web` can see
/// newly captured pipeline stall seeds.
pub(super) fn note_live_stall(key: &str, waited: Duration) {
    let ms = u32::try_from(waited.as_millis()).unwrap_or(u32::MAX).min(LONGEST_MS);
    if ms < LIVE_STALL_MS {
        return;
    }
    let mut stalls = LIVE_STALLS.lock();
    let worst = stalls.get_or_insert_with(FxHashMap::default).entry(key.to_owned()).or_insert(0);
    *worst = (*worst).max(ms);
}

/// Returns `(waited_pipelines, longest_wait_ms)` for live-gameplay stalls >= 25 ms.
pub(super) fn live_stall_summary() -> (usize, u32) {
    let stalls = LIVE_STALLS.lock();
    let Some(map) = stalls.as_ref() else { return (0, 0) };
    let longest = map.values().copied().max().unwrap_or(0);
    (map.len(), longest)
}

fn format_session_seeds(
    new_pipelines: u64,
    catalogue_pipelines: u64,
    stalls: &FxHashMap<String, u32>,
) -> String {
    let mut sorted: Vec<(&String, &u32)> = stalls.iter().collect();
    sorted.sort_unstable_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
    let longest = sorted.first().map_or(0, |(_, ms)| **ms);
    let mut text = String::with_capacity(128 + sorted.len().min(MAX_SEED_SAMPLES) * 48);
    text.push_str(SEEDS_HEADER);
    text.push('\n');
    text.push_str(&format!("new_pipelines={new_pipelines}\n"));
    text.push_str(&format!("waited_pipelines={}\n", stalls.len()));
    text.push_str(&format!("longest_wait_ms={longest}\n"));
    text.push_str(&format!("catalogue_pipelines={catalogue_pipelines}\n"));
    for (key, ms) in sorted.into_iter().take(MAX_SEED_SAMPLES) {
        text.push_str(&format!("stall {key} {ms}\n"));
    }
    text
}

/// Atomically writes `session-seeds.txt` beside `created-pipelines.bin` when
/// this session discovered new pipelines or hit live PSO waits >= 25 ms.
pub(super) fn flush_session_seeds(new_pipelines: u64, catalogue_pipelines: u64) {
    let Some(dir) = super::blobs::dir() else { return };
    let body = {
        let empty = FxHashMap::default();
        let guard = LIVE_STALLS.lock();
        let map = guard.as_ref().unwrap_or(&empty);
        if new_pipelines == 0 && map.is_empty() {
            return;
        }
        format_session_seeds(new_pipelines, catalogue_pipelines, map)
    };
    if let Err(error) = write_whole_named(&dir.join(SEEDS_FILE), SEEDS_FILE, body.as_bytes()) {
        tracing::warn!(%error, "pipelines: session pipeline seeds were not kept");
    }
}

/// At the end of a run: exports any newly discovered/stalled pipeline seeds and,
/// when `REVIVE_WARM_BY_WAITS` is enabled, updates `pipeline-waits.txt`.
pub(super) fn save() {
    let new_pipelines = super::blobs::new_created_this_run();
    let catalogue_pipelines = super::blobs::last_catalogue_total();
    let (waited_pipelines, longest_wait_ms) = live_stall_summary();
    if new_pipelines > 0 || waited_pipelines > 0 {
        flush_session_seeds(new_pipelines, catalogue_pipelines);
        tracing::info!(
            new_pipelines,
            waited_pipelines,
            longest_wait_ms,
            catalogue_pipelines,
            "pipelines: session pipeline seeds summary"
        );
    }
    if !on() {
        return;
    }
    let Some(dir) = super::blobs::dir() else { return };
    let Some(run) = THIS_RUN.lock().take() else { return };
    let merged = merged(past(), &run);
    match write_whole(&dir.join(FILE), format(&merged).as_bytes()) {
        Ok(()) => tracing::info!(drawn_this_run = run.len(), known = merged.len(), "pipelines: waits of first draws kept"),
        Err(error) => tracing::warn!(%error, "pipelines: the waits of first draws were not kept"),
    }
}

/// `past` with what `run` drew ([`Past::learn`]); the rest as it was.
fn merged(past: &FxHashMap<String, Past>, run: &FxHashMap<String, u32>) -> FxHashMap<String, Past> {
    let mut merged = past.clone();
    for (key, &ms) in run {
        merged.entry(key.clone()).or_default().learn(ms);
    }
    merged
}

/// The file's lines; one that does not read is left out, and a file of
/// another format is read as empty.
fn parse(text: &str) -> FxHashMap<String, Past> {
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some(HEADER) {
        return FxHashMap::default();
    }
    lines
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let key = fields.next()?;
            let worst_ms = fields.next()?.parse().ok()?;
            let runs = fields.next()?.parse().ok()?;
            (fields.next().is_none() && key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| (key.to_owned(), Past { worst_ms, runs }))
        })
        .collect()
}

/// The file for `entries`, sorted by key: one content is one file.
fn format(entries: &FxHashMap<String, Past>) -> String {
    let mut sorted: Vec<_> = entries.iter().collect();
    sorted.sort_unstable_by(|a, b| a.0.cmp(b.0));
    let mut text = String::with_capacity(16 + sorted.len() * 48);
    text.push_str(HEADER);
    text.push('\n');
    for (key, past) in sorted {
        text.push_str(&format!("{key} {} {}\n", past.worst_ms, past.runs));
    }
    text
}

/// Writes `bytes` beside `path` and renames it over it once whole.
fn write_whole(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_whole_named(path, FILE, bytes)
}

fn write_whole_named(path: &Path, base: &str, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_file_name(format!("{base}.{}.tmp", std::process::id()));
    let written = std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "0123456789abcdef0123456789abcdef";
    const B: &str = "fedcba9876543210fedcba9876543210";

    #[test]
    fn longer_and_more_often_waited_for_goes_first() {
        let never = Past::default();
        let once_long = Past { worst_ms: 600, runs: 1 };
        let often_short = Past { worst_ms: 40, runs: 20 };
        assert_eq!(never.priority(), 1);
        assert_eq!(once_long.priority(), 601 * 2);
        assert_eq!(often_short.priority(), 41 * 21);
        assert!(Past { worst_ms: 0, runs: 3 }.priority() > never.priority(), "drawn, never waited for");
        // Bounded: a stuck worker's minutes and a hundred runs count no more.
        assert_eq!(Past { worst_ms: u32::MAX, runs: u32::MAX }.priority(), 120_001 * 101);
    }

    #[test]
    fn the_worst_wait_decays_by_an_eighth_a_run_unless_a_longer_comes() {
        let mut past = Past { worst_ms: 800, runs: 2 };
        past.learn(0);
        assert_eq!(past, Past { worst_ms: 700, runs: 3 });
        past.learn(650);
        assert_eq!(past, Past { worst_ms: 650, runs: 4 }, "7/8 of 700 is 612");
        past.learn(5_000);
        assert_eq!(past.worst_ms, 5_000);
        past.learn(u32::MAX);
        assert_eq!(past.worst_ms, LONGEST_MS);
    }

    #[test]
    fn the_file_round_trips_and_reads_safely() {
        let mut entries = FxHashMap::default();
        entries.insert(A.to_owned(), Past { worst_ms: 612, runs: 4 });
        entries.insert(B.to_owned(), Past { worst_ms: 0, runs: 1 });
        let text = format(&entries);
        assert_eq!(text, format!("{HEADER}\n{A} 612 4\n{B} 0 1\n"));
        assert_eq!(parse(&text), entries);
        assert_eq!(parse(&text.replace('\n', "\r\n")), entries, "CRLF");
        // Another format, or none: nothing known.
        assert!(parse(&text.replacen(HEADER, "VICWAITS0", 1)).is_empty());
        assert!(parse("").is_empty());
        // A torn or strange line is left out, the rest kept.
        let torn = format!("{HEADER}\n{A} 612 4\n{B} 0\nnot-a-key 1 1\n{B} 1 1 1\n");
        assert_eq!(parse(&torn).len(), 1);
    }

    #[test]
    fn a_run_adds_to_what_it_drew_and_leaves_the_rest() {
        let mut past = FxHashMap::default();
        past.insert(A.to_owned(), Past { worst_ms: 800, runs: 2 });
        past.insert(B.to_owned(), Past { worst_ms: 100, runs: 9 });
        let mut run = FxHashMap::default();
        run.insert(A.to_owned(), 0);
        run.insert("c".repeat(32), 300);
        let merged = merged(&past, &run);
        assert_eq!(merged[A], Past { worst_ms: 700, runs: 3 });
        assert_eq!(merged[B], past[B], "not drawn in this run: as it was");
        assert_eq!(merged[&"c".repeat(32)], Past { worst_ms: 300, runs: 1 });
    }

    #[test]
    fn the_file_is_written_whole() {
        let dir = std::env::temp_dir().join(format!("vx-waited-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE);
        write_whole(&path, b"one").unwrap();
        write_whole(&path, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temporary file left");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn live_stall_seeds_order_by_worst_wait_and_skip_sub_threshold_waits() {
        let mut stalls = FxHashMap::default();
        stalls.insert(A.to_owned(), 68);
        stalls.insert(B.to_owned(), 142);
        let text = format_session_seeds(14, 84_210, &stalls);
        assert_eq!(
            text,
            format!(
                "{SEEDS_HEADER}\n\
                 new_pipelines=14\n\
                 waited_pipelines=2\n\
                 longest_wait_ms=142\n\
                 catalogue_pipelines=84210\n\
                 stall {B} 142\n\
                 stall {A} 68\n"
            )
        );
    }
}
