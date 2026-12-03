//! `VICTORY_PREBUILT_ONLY`: a run that takes what `victory shaders` and
//! `victory warm --all` made ahead of it and makes nothing of its own on the
//! title's or the submission's threads.
//!
//! Three kinds of work can still be asked for while the title runs:
//!
//! * a **shader** whose translation is not in the store (a translation key
//!   that changed: another switch, another card; a container no archive
//!   holds);
//! * a **pipeline** the host pipeline library does not hold (one the title
//!   created that no earlier run wrote into the book, or one `warm` has not
//!   made yet);
//! * a **pass of our own** (`crate::own`) whose bytecode is not stored.
//!
//! With the switch on, each such miss is logged once with its key, counted
//! ([`misses`], for the diagnostics panel) and written to
//! `prebuilt-misses.txt` beside the pipeline library, which `victory warm
//! --all` reads (those pipelines first) and `victory verify-store` reports.
//! The pipeline book (`VICTORY_PIPELINE_BOOK`) is kept too, so that the next
//! `warm` has the description of every pipeline the run met.
//!
//! What a miss does (never worse than a run without the switch):
//!
//! * `VICTORY_PREBUILT_ONLY=1`: anything the store cannot give gets **one
//!   attempt in the run**, on the background pipeline workers, as a run
//!   without the switch makes it: a pipeline `warm` did not prebuild, one
//!   `warm` recorded with no host pipeline, one on the bad list
//!   (`warm-bad.txt`: [`retry_bad`]) and a shader the store's index knows
//!   does not translate ([`retry_failing_shader`]). A first use waits for
//!   it within the frame's budget (`VICTORY_PIPELINE_WAIT_MS`), as without
//!   the switch: a pass the title draws once is not lost. What is made is
//!   written back (the host pipeline library and `prebuilt-pipelines.txt`,
//!   the shader store and its index; a bad entry made is cleared), so the
//!   next `warm --all` and run have it. A pass of our own is compiled where
//!   it is asked for (a few small HLSL programs, once; counted).
//!
//! Every draw or dispatch that finds no host pipeline is counted by why
//! ([`Missing`], [`dropped`]); each pipeline dropped for a reason that does
//! not pass by itself is logged once and recorded in `prebuilt-misses.txt`.
//! * `VICTORY_PREBUILT_ONLY=strict` (or `2`): nothing is translated or
//!   compiled at all: a missing shader leaves its pipelines without a host
//!   pipeline for the run (their draws are skipped, as an untranslatable
//!   shader's are), and a pipeline the library does not hold is refused.
//!   Passes of our own are still compiled (the layer does not work without
//!   them) and counted.
//!
//! Off by default. `victory shaders`, `victory warm` and `victory
//! verify-store` turn it off for themselves ([`suspend`]): they are where the
//! work is meant to happen.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// What a run does with work that was not done ahead of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// As always: translated and compiled when first asked for.
    Off,
    /// Misses go to the background workers; nothing waits for them.
    Background,
    /// Misses are not translated or compiled at all.
    Strict,
}

/// The mode a value of `VICTORY_PREBUILT_ONLY` names.
pub fn parse_mode(value: Option<&str>) -> Mode {
    match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("1" | "on" | "yes" | "true" | "background") => Mode::Background,
        Some("2" | "strict") => Mode::Strict,
        _ => Mode::Off,
    }
}

static SUSPENDED: AtomicBool = AtomicBool::new(false);

/// Turns the mode off for this process (the offline commands).
pub fn suspend() {
    SUSPENDED.store(true, Ordering::Relaxed);
}

/// Whether this process is one of the offline commands ([`suspend`]), not
/// a run.
pub fn suspended() -> bool {
    SUSPENDED.load(Ordering::Relaxed)
}

/// The mode of this run (`VICTORY_PREBUILT_ONLY`, read once).
pub fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    if SUSPENDED.load(Ordering::Relaxed) {
        return Mode::Off;
    }
    *MODE.get_or_init(|| {
        let mode = parse_mode(std::env::var("VICTORY_PREBUILT_ONLY").ok().as_deref());
        if mode != Mode::Off {
            tracing::info!(?mode, "VICTORY_PREBUILT_ONLY: shaders and pipelines come from the store and the library; misses are counted and recorded for the next `victory warm --all`");
        }
        mode
    })
}

/// Whether the mode is on (either form).
pub fn on() -> bool {
    mode() != Mode::Off
}

/// Whether nothing at all is translated or compiled for a miss.
pub fn strict() -> bool {
    mode() == Mode::Strict
}

/// Kinds of work met at run time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Shader,
    Pipeline,
    Own,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Shader, Kind::Pipeline, Kind::Own];

    pub fn tag(self) -> &'static str {
        match self {
            Kind::Shader => "shader",
            Kind::Pipeline => "pipeline",
            Kind::Own => "own",
        }
    }

    pub fn parse(tag: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.tag() == tag)
    }

    fn at(self) -> usize {
        self as usize
    }
}

/// Misses since the start of the run: every one met, and of those how many
/// distinct keys, by kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Misses {
    pub shaders: u64,
    pub pipelines: u64,
    pub own: u64,
    /// Distinct keys of all kinds (each logged and recorded once).
    pub distinct: u64,
}

impl Misses {
    pub fn total(&self) -> u64 {
        self.shaders + self.pipelines + self.own
    }
}

/// Deduplicates misses by kind and key and counts them.
pub struct MissBook {
    seen: Mutex<Option<HashSet<(Kind, String)>>>,
    counts: [AtomicU64; 3],
    distinct: AtomicU64,
}

impl MissBook {
    pub const fn new() -> MissBook {
        MissBook {
            seen: Mutex::new(None),
            counts: [const { AtomicU64::new(0) }; 3],
            distinct: AtomicU64::new(0),
        }
    }

    /// Counts a miss; whether its key is new (to be logged and recorded).
    pub fn note(&self, kind: Kind, key: &str) -> bool {
        self.counts[kind.at()].fetch_add(1, Ordering::Relaxed);
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        let first = seen.get_or_insert_with(HashSet::new).insert((kind, key.to_owned()));
        if first {
            self.distinct.fetch_add(1, Ordering::Relaxed);
        }
        first
    }

    pub fn counts(&self) -> Misses {
        let at = |k: Kind| self.counts[k.at()].load(Ordering::Relaxed);
        Misses {
            shaders: at(Kind::Shader),
            pipelines: at(Kind::Pipeline),
            own: at(Kind::Own),
            distinct: self.distinct.load(Ordering::Relaxed),
        }
    }
}

impl Default for MissBook {
    fn default() -> Self {
        MissBook::new()
    }
}

static MISSES: MissBook = MissBook::new();

/// The misses of this run (for the diagnostics panel and the end-of-run
/// line). Zero while the mode is off: misses are only counted with it on.
pub fn misses() -> Misses {
    MISSES.counts()
}

/// Where misses are written down: set with the pipeline library's folder.
static FOLDER: OnceLock<PathBuf> = OnceLock::new();

/// The file misses are recorded in, beside the pipeline library.
pub const MISSES_FILE: &str = "prebuilt-misses.txt";
/// What `victory warm --all` put into the host pipeline library, by the
/// fingerprint (translator settings, driver and D3D12 runtime) it was made under.
pub const PREBUILT_FILE: &str = "prebuilt-pipelines.txt";

/// Records misses in `dir` from now on (the pipeline library's folder).
pub fn use_folder(dir: PathBuf) {
    let _ = FOLDER.set(dir);
}

/// One recorded miss as a line of [`MISSES_FILE`].
pub fn format_miss(kind: Kind, key: &str, what: &str) -> String {
    let what = what.replace(['\r', '\n'], " ");
    if what.is_empty() { format!("{} {key}", kind.tag()) } else { format!("{} {key} {what}", kind.tag()) }
}

/// The distinct (kind, key) pairs of a [`MISSES_FILE`], in file order.
pub fn parse_misses(text: &str) -> Vec<(Kind, String)> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for line in text.lines() {
        let mut words = line.split_whitespace();
        let (Some(kind), Some(key)) = (words.next().and_then(Kind::parse), words.next()) else {
            continue;
        };
        if seen.insert((kind, key.to_owned())) {
            out.push((kind, key.to_owned()));
        }
    }
    out
}

/// A miss of `kind` with `key` was met: counted; the first time logged with
/// `what` and recorded for the next `victory warm --all`. Only with the mode
/// on (the counts of an ordinary run stay where they were).
pub(crate) fn miss(kind: Kind, key: &str, what: impl FnOnce() -> String) {
    if !on() || !MISSES.note(kind, key) {
        return;
    }
    let what = what();
    tracing::warn!(kind = kind.tag(), key, what, "VICTORY_PREBUILT_ONLY: not prebuilt (recorded for the next `victory warm --all`)");
    record(&format_miss(kind, key, &what));
}

/// Appends `line` to [`MISSES_FILE`] (once the folder is known).
fn record(line: &str) {
    append(MISSES_FILE, line);
}

/// Why a draw or dispatch found no host pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Missing {
    /// Queued or being made: a load from the library, or a translation and
    /// compile on the background workers. Passes by itself.
    BeingMade,
    /// On the bad list (`warm-bad.txt`) and not made in this run.
    BadList,
    /// The driver's compiler crashed making it in this run.
    Crashed,
    /// A shader of it does not translate.
    ShaderFails,
    /// The host refused it (its state, root signature or compile), or
    /// `=strict` left it uncompiled.
    Refused,
    /// Left out by a switch (`VICTORY_WATER_LIGHT=0`): not recorded as a
    /// miss for `warm`.
    Asked,
}

impl Missing {
    pub const ALL: [Missing; 6] =
        [Missing::BeingMade, Missing::BadList, Missing::Crashed, Missing::ShaderFails, Missing::Refused, Missing::Asked];

    pub fn tag(self) -> &'static str {
        match self {
            Missing::BeingMade => "being made",
            Missing::BadList => "on the bad list",
            Missing::Crashed => "the compiler crashed on it in this run",
            Missing::ShaderFails => "a shader does not translate",
            Missing::Refused => "refused by the host",
            Missing::Asked => "left out by a switch",
        }
    }

    /// Whether its draws are dropped for the rest of the run.
    pub fn lasting(self) -> bool {
        self != Missing::BeingMade
    }

    fn at(self) -> usize {
        self as usize
    }
}

/// Why a pipeline has no host pipeline: `made` is `None` while it is not
/// made yet, else whether it has one; `left_out` what kept it from being
/// made (the bad list, a crash); `shader_failed` whether one of its shaders
/// does not translate. `None`: it has a host pipeline.
pub fn classify(made: Option<bool>, left_out: Option<Missing>, shader_failed: bool) -> Option<Missing> {
    match made {
        Some(true) => None,
        None => Some(Missing::BeingMade),
        Some(false) => Some(left_out.unwrap_or(if shader_failed { Missing::ShaderFails } else { Missing::Refused })),
    }
}

/// Draws and dispatches without a host pipeline since [`take_dropped`], by
/// [`Missing`]; and the pipelines dropped for a lasting reason, once each.
static DROPPED: [AtomicU64; Missing::ALL.len()] = [const { AtomicU64::new(0) }; Missing::ALL.len()];
static DROPPED_KEYS: MissBook = MissBook::new();

/// A draw or dispatch of the title pipeline `key` found no host pipeline
/// for `why`: counted; the first time for a lasting reason logged with
/// `what` (its shaders) and, with the mode on, recorded in [`MISSES_FILE`]
/// for the next `victory warm --all` (which tries such pipelines first).
pub(crate) fn dropped(key: &str, why: Missing, what: impl FnOnce() -> String) {
    DROPPED[why.at()].fetch_add(1, Ordering::Relaxed);
    if !why.lasting() || !DROPPED_KEYS.note(Kind::Pipeline, key) {
        return;
    }
    let what = what();
    tracing::warn!(key, why = why.tag(), shaders = what, "draws and dispatches of a pipeline are dropped: it has no host pipeline (logged once a pipeline)");
    if on() && why != Missing::Asked {
        record(&format_miss(Kind::Pipeline, key, &format!("dropped ({}): {what}", why.tag())));
    }
}

/// The draws and dispatches dropped since the last call, by [`Missing`] (in
/// [`Missing::ALL`]'s order), and the pipelines dropped for a lasting
/// reason since the start.
pub fn take_dropped() -> ([u64; Missing::ALL.len()], u64) {
    (DROPPED.each_ref().map(|n| n.swap(0, Ordering::Relaxed)), DROPPED_KEYS.counts().distinct)
}

/// The frame line's companion: draws and dispatches without a host
/// pipeline per frame by why, from [`take_dropped`] over `frames` frames;
/// `None` when there were none.
pub fn drop_line((counts, distinct): ([u64; Missing::ALL.len()], u64), frames: f64) -> Option<String> {
    if counts.iter().all(|&n| n == 0) {
        return None;
    }
    let by: Vec<String> = Missing::ALL
        .iter()
        .zip(counts)
        .filter(|(_, n)| *n > 0)
        .map(|(why, n)| format!("{} {:.1}", why.tag(), n as f64 / frames.max(1.0)))
        .collect();
    Some(format!(
        "draws and dispatches that asked for a host pipeline and had none, per frame: {}; {distinct} pipelines dropped for good so far (logged once each{})",
        by.join(", "),
        if on() { ", in prebuilt-misses.txt" } else { "" }
    ))
}

/// Whether a pipeline on the bad list is made anyway, once in this run:
/// only with `=1` (the bad list stands without the switch, as it did, and
/// `=strict` makes nothing), when this run has not tried it yet and no
/// earlier run's attempt under this fingerprint was left unfinished or
/// ended in the compiler ([`parse_blocked_attempts`]: then a run does not
/// try again, `victory warm`'s calm pass does), and `warm`'s calm pass did
/// not see it end a process of its own (`pipeline::known::calm_confirmed`:
/// a crash with nothing else compiling is the driver's, every time, and
/// the run's guard catches only some crashes: `blocked` covers both).
pub fn retry_bad(mode: Mode, blocked: bool, tried_this_run: bool) -> bool {
    mode == Mode::Background && !blocked && !tried_this_run
}

/// Whether a run translates a container the store's index knows does not
/// translate (once: the shader table keeps the answer for the run), as a
/// run did before the index: in every mode but `=strict`. The offline
/// commands (`suspended`) take the index's word.
pub fn retry_failing_shader(mode: Mode, suspended: bool) -> bool {
    !suspended && mode != Mode::Strict
}

/// Where a run notes its attempts at pipelines of the bad list, beside the
/// library: `<fingerprint> <key> begin`, then `made`, `none` or `crashed`.
pub const ATTEMPTS_FILE: &str = "run-attempts.txt";

/// How an attempt at a pipeline of the bad list went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attempt {
    Begun,
    Made,
    None,
    Crashed,
}

impl Attempt {
    fn tag(self) -> &'static str {
        match self {
            Attempt::Begun => "begin",
            Attempt::Made => "made",
            Attempt::None => "none",
            Attempt::Crashed => "crashed",
        }
    }
}

/// A line of [`ATTEMPTS_FILE`].
pub fn format_attempt(fingerprint: &str, key: &str, attempt: Attempt) -> String {
    format!("{fingerprint} {key} {}", attempt.tag())
}

/// The keys of [`ATTEMPTS_FILE`] a run must not try again under
/// `fingerprint`: their last attempt began and never ended (the run ended
/// in it: a crash the guard did not catch) or ended the compiler.
pub fn parse_blocked_attempts(text: &str, fingerprint: &str) -> HashSet<String> {
    let mut last = std::collections::HashMap::new();
    for line in text.lines() {
        let mut words = line.split_whitespace();
        let (Some(fp), Some(key), Some(how)) = (words.next(), words.next(), words.next()) else { continue };
        if fp != fingerprint {
            continue;
        }
        let how = match how {
            "begin" => Attempt::Begun,
            "made" => Attempt::Made,
            "none" => Attempt::None,
            "crashed" => Attempt::Crashed,
            _ => continue,
        };
        last.insert(key.to_owned(), how);
    }
    last.into_iter().filter(|(_, how)| matches!(how, Attempt::Begun | Attempt::Crashed)).map(|(key, _)| key).collect()
}

/// Appends `line` to `file` in the misses' folder.
pub(crate) fn append(file: &str, line: &str) {
    let Some(dir) = FOLDER.get() else { return };
    use std::io::Write;
    let written = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(file))
        .and_then(|mut f| writeln!(f, "{line}"));
    if let Err(e) = written {
        tracing::warn!(error = %e, file, "not written down");
    }
}

/// The text of `file` in the misses' folder (empty if none).
pub(crate) fn read(file: &str) -> String {
    FOLDER.get().and_then(|d| std::fs::read_to_string(d.join(file)).ok()).unwrap_or_default()
}

/// The keys of [`PREBUILT_FILE`] put into the library under `fingerprint`.
/// (Lines `<fingerprint> <key>`; `<fingerprint> <key> none` names one that
/// has no host pipeline at all: [`parse_prebuilt_none`].)
pub fn parse_prebuilt<'a>(text: &'a str, fingerprint: &str) -> HashSet<&'a str> {
    prebuilt_lines(text, fingerprint).filter(|(_, none)| !none).map(|(key, _)| key).collect()
}

/// The keys of [`PREBUILT_FILE`] that have no host pipeline under
/// `fingerprint` (a shader that does not translate, a state the host
/// refuses): nothing to prebuild.
pub fn parse_prebuilt_none<'a>(text: &'a str, fingerprint: &str) -> HashSet<&'a str> {
    prebuilt_lines(text, fingerprint).filter(|(_, none)| *none).map(|(key, _)| key).collect()
}

fn prebuilt_lines<'a>(text: &'a str, fingerprint: &str) -> impl Iterator<Item = (&'a str, bool)> {
    let fingerprint = fingerprint.to_owned();
    text.lines().filter_map(move |l| {
        let mut words = l.split_whitespace();
        if words.next()? != fingerprint {
            return None;
        }
        let key = words.next()?;
        Some((key, words.next() == Some("none")))
    })
}

/// A line of [`PREBUILT_FILE`].
pub fn format_prebuilt(fingerprint: &str, key: &str, made: bool) -> String {
    if made { format!("{fingerprint} {key}") } else { format!("{fingerprint} {key} none") }
}

/// How much of the work a run may ask for was done ahead of it
/// (`victory verify-store`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Coverage {
    /// Shader containers known: those the archives hold and those the
    /// pipeline book holds.
    pub shaders: usize,
    /// Of those, translated into the store under the current settings.
    pub shaders_translated: usize,
    /// Of those, known not to translate (their pipelines' draws are dropped
    /// whatever is done; not work left).
    pub shaders_failing: usize,
    /// Title pipelines the book knows.
    pub pipelines: usize,
    /// Of those, in the host pipeline library under the current fingerprint.
    pub pipelines_prebuilt: usize,
    /// Of those, ones the driver's compiler crashes or hangs on, or that get
    /// no host pipeline (left out; not work left).
    pub pipelines_excluded: usize,
    /// Pipelines earlier runs drew with (the early list), and how many of
    /// them are neither prebuilt nor excluded.
    pub used: usize,
    pub used_missing: usize,
    /// Of the used ones, those the book has no description of: only a run
    /// with the book on (`VICTORY_PIPELINE_BOOK=1` or this mode) can let
    /// `warm` make them.
    pub used_unknown: usize,
    /// Pipelines of the book a run is known to get no host pipeline for as
    /// the store stands (on the bad list, recorded with none, or with a
    /// shader that does not translate): their draws are dropped unless the
    /// run's one attempt at them succeeds. Of them, those earlier runs drew
    /// with.
    pub pipelines_dropping: usize,
    pub used_dropping: usize,
    /// Pipelines of the bad list made from a fallback translation instead
    /// (`crate::fallback`): not dropped.
    pub fallbacks: usize,
    /// Passes of our own: how many there are and how many are stored.
    pub own: usize,
    pub own_compiled: usize,
    /// Misses earlier runs recorded that are still not covered.
    pub misses_open: usize,
}

impl Coverage {
    pub fn shaders_missing(&self) -> usize {
        self.shaders.saturating_sub(self.shaders_translated + self.shaders_failing)
    }

    pub fn pipelines_missing(&self) -> usize {
        self.pipelines.saturating_sub(self.pipelines_prebuilt + self.pipelines_excluded)
    }

    pub fn own_missing(&self) -> usize {
        self.own.saturating_sub(self.own_compiled)
    }

    /// Nothing left to do ahead of a run that can be done offline: every
    /// known shader translated (or known not to), every pipeline of the book
    /// prebuilt (or excluded), every pass of our own compiled. Used pipelines
    /// the book has no description of ([`Coverage::used_unknown`]) do not
    /// count against it: no offline step can make them; a run with the book
    /// on writes them down (reported apart, for the launcher to decide).
    /// Nor is it ready while a pipeline earlier runs drew with is known to
    /// get no host pipeline ([`Coverage::used_dropping`]): a run would drop
    /// its draws. With no shader known at all (no `victory shaders` yet) it
    /// is not ready.
    pub fn ready(&self) -> bool {
        self.shaders > 0
            && self.shaders_missing() == 0
            && self.pipelines_missing() == 0
            && self.used_missing.saturating_sub(self.used_unknown) == 0
            && self.used_dropping == 0
            && self.own_missing() == 0
    }

    /// Per mille of the work done, for a progress bar (1000 when nothing is
    /// known, i.e. nothing to do of that kind).
    pub fn permille(done: usize, of: usize) -> u32 {
        if of == 0 { 1000 } else { ((done.min(of) as u64 * 1000) / of as u64) as u32 }
    }

    /// The machine-readable line (`key=value`, space separated) the
    /// launcher parses.
    pub fn line(&self) -> String {
        format!(
            "coverage shaders={}/{} shaders_failing={} shaders_missing={} pipelines={}/{} pipelines_excluded={} pipelines_missing={} used={}/{} used_unknown={} pipelines_dropping={} used_dropping={} fallbacks={} own={}/{} misses_open={} ready={}",
            self.shaders_translated,
            self.shaders,
            self.shaders_failing,
            self.shaders_missing(),
            self.pipelines_prebuilt,
            self.pipelines,
            self.pipelines_excluded,
            self.pipelines_missing(),
            self.used - self.used_missing.min(self.used),
            self.used,
            self.used_unknown,
            self.pipelines_dropping,
            self.used_dropping,
            self.fallbacks,
            self.own_compiled,
            self.own,
            self.misses_open,
            if self.ready() { "yes" } else { "no" }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_names_three_modes() {
        assert_eq!(parse_mode(None), Mode::Off);
        assert_eq!(parse_mode(Some("0")), Mode::Off);
        assert_eq!(parse_mode(Some("")), Mode::Off);
        assert_eq!(parse_mode(Some("1")), Mode::Background);
        assert_eq!(parse_mode(Some(" On ")), Mode::Background);
        assert_eq!(parse_mode(Some("strict")), Mode::Strict);
        assert_eq!(parse_mode(Some("2")), Mode::Strict);
        assert_eq!(parse_mode(Some("sometimes")), Mode::Off);
    }

    #[test]
    fn misses_are_counted_each_time_and_recorded_once_per_key() {
        let book = MissBook::new();
        assert!(book.note(Kind::Pipeline, "aa"));
        assert!(!book.note(Kind::Pipeline, "aa"));
        assert!(book.note(Kind::Shader, "aa"), "another kind, the same key");
        assert!(book.note(Kind::Pipeline, "bb"));
        assert!(book.note(Kind::Own, "cc"));
        assert_eq!(
            book.counts(),
            Misses { shaders: 1, pipelines: 3, own: 1, distinct: 4 }
        );
        assert_eq!(book.counts().total(), 5);
    }

    #[test]
    fn recorded_misses_read_back_once_each() {
        let text = [
            format_miss(Kind::Pipeline, "k1", "vertex 0123 + pixel 4567"),
            format_miss(Kind::Shader, "s1", "line\nbreak"),
            "garbage".to_owned(),
            "nokind k9".to_owned(),
            format_miss(Kind::Pipeline, "k1", ""),
            format_miss(Kind::Own, "o1", ""),
        ]
        .join("\n");
        assert!(!format_miss(Kind::Shader, "s1", "line\nbreak").contains('\n'));
        assert_eq!(
            parse_misses(&text),
            vec![
                (Kind::Pipeline, "k1".to_owned()),
                (Kind::Shader, "s1".to_owned()),
                (Kind::Own, "o1".to_owned())
            ]
        );
    }

    #[test]
    fn prebuilt_keys_are_those_of_the_fingerprint() {
        let text = [
            format_prebuilt("fp1", "aaa", true),
            format_prebuilt("fp2", "bbb", true),
            "fp1 ccc ".to_owned(),
            "fp1".to_owned(),
            String::new(),
            format_prebuilt("fp1", "ddd", false),
            format_prebuilt("fp2", "eee", false),
        ]
        .join("\n");
        assert_eq!(parse_prebuilt(&text, "fp1"), HashSet::from(["aaa", "ccc"]));
        assert_eq!(parse_prebuilt_none(&text, "fp1"), HashSet::from(["ddd"]));
        assert!(parse_prebuilt(&text, "fp3").is_empty());
    }

    #[test]
    fn coverage_counts_what_is_left() {
        let mut c = Coverage {
            shaders: 100,
            shaders_translated: 90,
            shaders_failing: 5,
            pipelines: 50,
            pipelines_prebuilt: 45,
            pipelines_excluded: 2,
            used: 10,
            used_missing: 1,
            used_unknown: 0,
            pipelines_dropping: 0,
            used_dropping: 0,
            fallbacks: 0,
            own: 4,
            own_compiled: 3,
            misses_open: 2,
        };
        assert_eq!((c.shaders_missing(), c.pipelines_missing(), c.own_missing()), (5, 3, 1));
        assert!(!c.ready());
        let line = c.line();
        assert!(line.starts_with("coverage shaders=90/100 shaders_failing=5 shaders_missing=5 pipelines=45/50"), "{line}");
        assert!(line.contains(" used=9/10 ") && line.ends_with(" ready=no"), "{line}");
        assert!(line.contains(" pipelines_dropping=0 used_dropping=0 fallbacks=0 "), "{line}");
        c.shaders_translated = 95;
        c.pipelines_prebuilt = 48;
        c.own_compiled = 4;
        assert!(!c.ready(), "a used pipeline the book knows is not prebuilt");
        // One the book does not know cannot be made offline: not held against it.
        c.used_unknown = 1;
        assert!(c.ready());
        c.used_unknown = 0;
        c.used_missing = 0;
        assert!(c.ready());
        assert!(c.line().ends_with("ready=yes"));
        // A pipeline the book knows that a run gets no host pipeline for is
        // no work left, but one earlier runs drew with drops draws: not ready.
        c.pipelines_dropping = 3;
        assert!(c.ready(), "never drawn with: reported, not held against it");
        c.used_dropping = 1;
        assert!(!c.ready());
        assert!(c.line().contains(" pipelines_dropping=3 used_dropping=1 "));
        c.used_dropping = 0;
        // More done than known (a store shared by two builds) is not negative.
        c.shaders_translated = 200;
        assert_eq!(c.shaders_missing(), 0);
        // Nothing known is not ready: `victory shaders` has not run.
        assert!(!Coverage::default().ready());
    }

    #[test]
    fn a_pipeline_without_a_host_pipeline_is_told_why() {
        use Missing::*;
        assert_eq!(classify(Some(true), None, false), None);
        assert_eq!(classify(Some(true), Some(BadList), true), None, "made after all");
        assert_eq!(classify(None, None, false), Some(BeingMade));
        assert_eq!(classify(None, Some(BadList), true), Some(BeingMade), "not settled yet");
        assert_eq!(classify(Some(false), Some(BadList), false), Some(BadList));
        assert_eq!(classify(Some(false), Some(Crashed), true), Some(Crashed), "what kept it from being made first");
        assert_eq!(classify(Some(false), None, true), Some(ShaderFails));
        assert_eq!(classify(Some(false), None, false), Some(Refused));
        assert!(!BeingMade.lasting());
        assert_eq!(classify(Some(false), Some(Asked), false), Some(Asked), "left out by a switch");
        assert!(Missing::ALL.iter().filter(|m| m.lasting()).count() == 5);
        // `ALL` is in the order of the counts.
        for (n, m) in Missing::ALL.iter().enumerate() {
            assert_eq!(m.at(), n);
        }
    }

    #[test]
    fn dropped_draws_are_all_counted_and_each_pipeline_noted_once() {
        let before = take_dropped();
        dropped("k-made", Missing::BeingMade, || unreachable!("passes by itself: not logged"));
        dropped("k-bad", Missing::BadList, || "compute 0".into());
        dropped("k-bad", Missing::BadList, || unreachable!("logged once"));
        dropped("k-shader", Missing::ShaderFails, || "vertex 1".into());
        let (counts, distinct) = take_dropped();
        // (Tests run in parallel: at least these.)
        assert!(counts[Missing::BeingMade.at()] >= 1);
        assert!(counts[Missing::BadList.at()] >= 2);
        assert!(counts[Missing::ShaderFails.at()] >= 1);
        assert!(distinct >= before.1 + 2);
    }

    #[test]
    fn the_drop_line_says_why_per_frame() {
        assert_eq!(drop_line(([0; 6], 3), 30.0), None);
        let line = drop_line(([0, 5400, 0, 30, 0, 0], 2), 30.0).unwrap();
        assert!(line.contains("on the bad list 180.0, a shader does not translate 1.0;"), "{line}");
        assert!(!line.contains("being made"), "{line}");
        assert!(line.contains("2 pipelines dropped for good"), "{line}");
    }

    #[test]
    fn retries_are_one_a_run_with_the_switch_on() {
        // A bad entry: only `=1`, once, and not after a run ended in it.
        assert!(retry_bad(Mode::Background, false, false));
        assert!(!retry_bad(Mode::Background, false, true), "tried in this run already");
        assert!(!retry_bad(Mode::Background, true, false), "an earlier run ended in it");
        assert!(!retry_bad(Mode::Strict, false, false));
        assert!(!retry_bad(Mode::Off, false, false), "the bad list stands without the switch");
        // A container the index says does not translate: tried in runs as
        // before the index, not in `=strict` or the offline commands.
        assert!(retry_failing_shader(Mode::Background, false));
        assert!(retry_failing_shader(Mode::Off, false));
        assert!(!retry_failing_shader(Mode::Strict, false));
        assert!(!retry_failing_shader(Mode::Off, true));
    }

    #[test]
    fn an_attempt_left_unfinished_or_crashed_blocks_the_next_runs() {
        let fp = "e9cc66c4ece2c90a";
        let text = [
            format_attempt(fp, "made", Attempt::Begun),
            format_attempt(fp, "made", Attempt::Made),
            format_attempt(fp, "died", Attempt::Begun),
            format_attempt(fp, "crash", Attempt::Begun),
            format_attempt(fp, "crash", Attempt::Crashed),
            format_attempt(fp, "none", Attempt::Begun),
            format_attempt(fp, "none", Attempt::None),
            format_attempt(fp, "again", Attempt::Crashed),
            format_attempt(fp, "again", Attempt::Begun),
            format_attempt(fp, "again", Attempt::Made),
            format_attempt("0011223344556677", "other", Attempt::Begun),
            "garbage".into(),
            format!("{fp} short"),
        ]
        .join("\n");
        assert_eq!(parse_blocked_attempts(&text, fp), HashSet::from(["died".to_owned(), "crash".to_owned()]));
        assert_eq!(parse_blocked_attempts(&text, "0011223344556677"), HashSet::from(["other".to_owned()]));
    }

    #[test]
    fn permille_is_bounded() {
        assert_eq!(Coverage::permille(0, 0), 1000);
        assert_eq!(Coverage::permille(1, 3), 333);
        assert_eq!(Coverage::permille(5, 3), 1000);
        assert_eq!(Coverage::permille(0, 7), 0);
    }
}
