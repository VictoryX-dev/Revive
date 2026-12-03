//! Native pre-build: every shader translated and every known pipeline
//! compiled ahead of time, so that nothing is translated or compiled while
//! the game runs.
//!
//! Steps: `victory shaders <game dir>`, then `victory warm --all` (or
//! `--used` on runtimes without `--all`), then `victory verify-store` where
//! the runtime has it. What finished is kept in
//! `%LOCALAPPDATA%\VictoryX\state.json` under a key of the runtime exe's hash,
//! the GPU driver version, the adapter, the cache folder and the switches
//! that change translated shaders: a change of any is a new key, so the
//! store is built again before the next launch. The steps themselves are
//! resumable in the runtime (both go on where they were stopped); finished
//! steps are skipped here.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::process::{self, Event, Running, Spec, Wake};

/// The `victory shaders` total of the 1.0.2.1 dump (README: 25,985 shaders the
/// title uses), the estimate until a run has counted its own.
pub const SHADER_TOTAL_ESTIMATE: u64 = 26_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub enum StepKind {
    Shaders,
    Warm,
    Verify,
}

impl StepKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Shaders => "Shaders (translate every shader)",
            Self::Warm => "Pipelines (compile with the driver)",
            Self::Verify => "Verify store coverage",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub runtime_hash: String,
    pub verify_store: bool,
    pub warm_all: bool,
    pub prebuilt_only_hint: bool,
}

/// Which pre-build commands this runtime build has (`--help` output).
pub fn probe_capabilities(runtime: &Path, runtime_hash: &str) -> Capabilities {
    let top = process::output(runtime, &["--help"]).unwrap_or_default();
    let warm = process::output(runtime, &["warm", "--help"]).unwrap_or_default();
    caps_from_help(&top, &warm, runtime_hash)
}

pub fn caps_from_help(top: &str, warm: &str, runtime_hash: &str) -> Capabilities {
    let has_command = |name: &str| top.lines().any(|l| l.split_whitespace().next() == Some(name));
    Capabilities {
        runtime_hash: runtime_hash.to_owned(),
        verify_store: has_command("verify-store"),
        warm_all: warm.lines().any(|l| l.split_whitespace().any(|w| w == "--all")),
        prebuilt_only_hint: top.contains("VICTORY_PREBUILT_ONLY") || warm.contains("VICTORY_PREBUILT_ONLY"),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub kind: StepKind,
    pub args: Vec<String>,
}

/// The exact commands, in order.
pub fn steps(caps: &Capabilities, game_dir: &Path) -> Vec<Step> {
    let mut v = vec![
        Step {
            kind: StepKind::Shaders,
            args: vec!["shaders".into(), game_dir.display().to_string()],
        },
        Step {
            kind: StepKind::Warm,
            args: vec!["warm".into(), if caps.warm_all { "--all" } else { "--used" }.into()],
        },
    ];
    if caps.verify_store {
        v.push(Step {
            kind: StepKind::Verify,
            args: vec!["verify-store".into()],
        });
    }
    v
}

/// What makes a store valid for a launch.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreKey {
    pub runtime_hash: String,
    pub driver_version: String,
    pub adapter: String,
    pub cache_dir: String,
    pub game_exe: String,
    pub store_env: BTreeMap<String, String>,
    /// The console profile the pre-build ran under, when not Series X
    /// (`series-s`). Translations and pipelines are the same for both,
    /// but each profile's runs draw pipelines the other's never did (the
    /// book they write down), and the pre-build runs with the profile's
    /// environment; so a switch is a store change, and each profile keeps
    /// its own record. Series X keys leave it out, so that records made
    /// before it keep their ids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub console: Option<String>,
}

impl StoreKey {
    pub fn id(&self) -> String {
        let json = serde_json::to_string(self).unwrap_or_default();
        blake3::hash(json.as_bytes()).to_hex()[..16].to_owned()
    }

    /// Why `self` (now) differs from `old` (the last complete store), in words.
    pub fn changes_from(&self, old: &StoreKey) -> Vec<String> {
        let mut why = Vec::new();
        if self.runtime_hash != old.runtime_hash {
            why.push("the runtime exe changed".to_owned());
        }
        if self.driver_version != old.driver_version {
            why.push(format!(
                "the GPU driver changed ({} -> {})",
                old.driver_version, self.driver_version
            ));
        }
        if self.adapter != old.adapter {
            why.push("the GPU changed".to_owned());
        }
        if self.cache_dir != old.cache_dir {
            why.push("the cache folder changed".to_owned());
        }
        if self.game_exe != old.game_exe {
            why.push("the game exe changed".to_owned());
        }
        if self.store_env != old.store_env {
            why.push("shader-affecting switches changed".to_owned());
        }
        if self.console != old.console {
            let name = |c: &Option<String>| c.clone().unwrap_or_else(|| "series-x".into());
            why.push(format!(
                "the console profile changed ({} -> {}): its pipelines are made under it",
                name(&old.console),
                name(&self.console)
            ));
        }
        why
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StepRecord {
    pub done: bool,
    pub exit_code: Option<i32>,
    pub count: u64,
    pub total: Option<u64>,
    pub failed: u64,
    pub finished_at: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Coverage {
    pub shaders: Option<(u64, u64)>,
    pub pipelines: Option<(u64, u64)>,
    pub percent: Option<f32>,
    /// Pipelines earlier runs drew with that no offline step can make
    /// (`used_dropping` of verify-store's `coverage` line).
    #[serde(default)]
    pub driver_gaps: u64,
    /// Not ready only because of [`Coverage::driver_gaps`]: nothing missing,
    /// no open misses.
    #[serde(default)]
    pub only_driver_gaps: bool,
}

impl Coverage {
    /// verify-store's summary line:
    /// `coverage shaders=T/K ... used_dropping=n ... misses_open=n ready=yes|no`.
    fn take_summary(&mut self, line: &str) {
        let kv: BTreeMap<&str, &str> = line
            .split_whitespace()
            .skip(1)
            .filter_map(|w| w.split_once('='))
            .collect();
        let n = |k: &str| kv.get(k).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        let ready = kv.get("ready") == Some(&"yes");
        self.driver_gaps = n("used_dropping");
        let other = n("shaders_missing") + n("pipelines_missing") + n("misses_open");
        self.only_driver_gaps = !ready && self.driver_gaps > 0 && other == 0;
    }

    pub fn text(&self) -> String {
        let pct = |(a, b): (u64, u64)| if b == 0 { 100.0 } else { a as f64 * 100.0 / b as f64 };
        let mut parts = Vec::new();
        if let Some(s) = self.shaders {
            parts.push(format!("shaders {}/{} ({:.1}%)", s.0, s.1, pct(s)));
        }
        if let Some(p) = self.pipelines {
            parts.push(format!("pipelines {}/{} ({:.1}%)", p.0, p.1, pct(p)));
        }
        if parts.is_empty()
            && let Some(p) = self.percent
        {
            parts.push(format!("{p:.1}%"));
        }
        if self.driver_gaps > 0 {
            parts.push(format!(
                "{} pipeline(s) the GPU driver cannot compile: their effect is missing in game",
                self.driver_gaps
            ));
        }
        if parts.is_empty() {
            "no coverage figures".into()
        } else {
            parts.join(", ")
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StoreRecord {
    pub key: StoreKey,
    pub steps: BTreeMap<StepKind, StepRecord>,
    pub coverage: Option<Coverage>,
    pub complete: bool,
    pub updated_at: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub stores: BTreeMap<String, StoreRecord>,
    pub capabilities: Option<Capabilities>,
    /// Shader count the last full `shaders` run reported (for the progress bar).
    pub last_shader_total: Option<u64>,
    pub launches: u64,
    /// Where it is kept (None: [`state_path`]); tests point it elsewhere.
    #[serde(skip)]
    pub path: Option<PathBuf>,
}

pub fn state_path() -> PathBuf {
    crate::settings::app_dir().join("state.json")
}

impl State {
    pub fn load() -> Self {
        std::fs::read_to_string(state_path())
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    fn logs_dir(&self) -> PathBuf {
        match &self.path {
            Some(p) => p.parent().unwrap_or(Path::new(".")).join("logs"),
            None => logs_dir(),
        }
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let p = self.path.clone().unwrap_or_else(state_path);
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(&p, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }

    pub fn record(&self, key: &StoreKey) -> Option<&StoreRecord> {
        self.stores.get(&key.id())
    }

    /// The store moved from `old` to `new` (the same files): its records go
    /// with it, so it stays complete. `true`: one or more moved.
    pub fn cache_moved(&mut self, old: &Path, new: &Path) -> bool {
        let (old, new) = (
            old.display().to_string().to_lowercase(),
            new.display().to_string().to_lowercase(),
        );
        let moved: Vec<String> = self
            .stores
            .iter()
            .filter(|(_, r)| r.key.cache_dir == old)
            .map(|(id, _)| id.clone())
            .collect();
        for id in &moved {
            if let Some(mut r) = self.stores.remove(id) {
                r.key.cache_dir = new.clone();
                self.stores.insert(r.key.id(), r);
            }
        }
        !moved.is_empty()
    }

    pub fn last_complete(&self) -> Option<&StoreRecord> {
        self.stores.values().filter(|r| r.complete).max_by_key(|r| r.updated_at)
    }

    pub fn status(&self, key: &StoreKey) -> StoreStatus {
        match self.record(key) {
            Some(r) if r.complete => StoreStatus::Complete(r.coverage.clone()),
            Some(r) => StoreStatus::Partial(r.steps.iter().filter(|(_, s)| s.done).map(|(k, _)| *k).collect()),
            None => match self.last_complete() {
                Some(old) => StoreStatus::Stale(key.changes_from(&old.key)),
                None => StoreStatus::Missing,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum StoreStatus {
    Complete(Option<Coverage>),
    Partial(Vec<StepKind>),
    Stale(Vec<String>),
    Missing,
}

impl StoreStatus {
    pub fn is_complete(&self) -> bool {
        matches!(self, Self::Complete(_))
    }
    pub fn text(&self) -> String {
        match self {
            Self::Complete(Some(c)) => format!("complete: {}", c.text()),
            Self::Complete(None) => "complete for this runtime + driver".into(),
            Self::Partial(done) if done.is_empty() => "started, not finished (resumable)".into(),
            Self::Partial(done) => format!(
                "partial: {} done (resumable)",
                done.iter()
                    .map(|k| format!("{k:?}").to_lowercase())
                    .collect::<Vec<_>>()
                    .join(" + ")
            ),
            Self::Stale(why) if why.is_empty() => "needs a rebuild".into(),
            Self::Stale(why) => format!("needs a rebuild: {}", why.join(", ")),
            Self::Missing => "never built for this PC".into(),
        }
    }
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// `YYYYMMDD-HHMMSS` (UTC) for log file names.
pub fn stamp() -> String {
    let secs = now() as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil from days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

pub fn logs_dir() -> PathBuf {
    crate::settings::app_dir().join("logs")
}

/// BLAKE3 of a file, hex.
pub fn file_hash(p: &Path) -> Option<String> {
    let mut h = blake3::Hasher::new();
    let mut f = std::fs::File::open(p).ok()?;
    std::io::copy(&mut f, &mut h).ok()?;
    Some(h.finalize().to_hex().to_string())
}

// ---------------------------------------------------------------------------
// Output parsing.

fn num(tok: &str) -> Option<u64> {
    let t = tok.trim_matches(|c: char| !c.is_ascii_digit());
    if t.is_empty() || !t.chars().all(|c| c.is_ascii_digit() || c == ',') {
        return None;
    }
    t.replace(',', "").parse().ok()
}

/// `A of B` or `A/B` anywhere in the line.
pub fn fraction_in(line: &str) -> Option<(u64, u64)> {
    let toks: Vec<&str> = line.split_whitespace().collect();
    for w in toks.windows(3) {
        if w[1] == "of"
            && let (Some(a), Some(b)) = (num(w[0]), num(w[2]))
        {
            return Some((a, b));
        }
    }
    for t in &toks {
        if let Some((a, b)) = t.split_once('/')
            && let (Some(a), Some(b)) = (num(a), num(b))
            && !a.to_string().is_empty()
        {
            return Some((a, b));
        }
    }
    None
}

/// Pipelines a game run compiled itself, at which the launcher offers the
/// pipelines' pre-build after it. A friend's first run of a new build
/// (2026-11-29, an RX 9060 XT on six cores), launched without the
/// pre-build, compiled 779 and had 1100 more waiting: 3.6 frames a second,
/// the card 1% busy.
pub const IN_GAME_COMPILES_OFFER: u64 = 200;

/// `(loaded, compiled)` pipelines of a game run, from its "work of the run"
/// line (written when it ends): from the pre-built library, and made by the
/// driver in game.
pub fn pipelines_of_run(line: &str) -> Option<(u64, u64)> {
    if !line.contains("work of the run") {
        return None;
    }
    let field = |name: &str| {
        line.split_whitespace()
            .find_map(|t| t.strip_prefix(name)?.strip_prefix('=')?.parse::<u64>().ok())
    };
    Some((field("pipelines_loaded")?, field("pipelines_compiled")?))
}

fn percent_in(line: &str) -> Option<f32> {
    line.split_whitespace().find_map(|t| {
        let t = t.trim_matches(|c: char| c == '(' || c == ')' || c == ',' || c == ';');
        t.strip_suffix('%')?.parse::<f32>().ok()
    })
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StepProgress {
    pub count: u64,
    pub total: Option<u64>,
    pub failed: u64,
    pub finished: bool,
    pub coverage: Coverage,
    pub status: String,
}

impl StepProgress {
    pub fn fraction(&self, kind: StepKind, shader_total: u64) -> Option<f32> {
        if self.finished {
            return Some(1.0);
        }
        let total = match kind {
            StepKind::Shaders => self.total.unwrap_or(shader_total),
            _ => self.total?,
        };
        if total == 0 {
            return Some(if self.finished { 1.0 } else { 0.0 });
        }
        Some((self.count as f32 / total as f32).clamp(0.0, 0.999))
    }
}

/// Updates `p` from one output line of a step.
pub fn parse_line(kind: StepKind, line: &str, p: &mut StepProgress) {
    let l = line.trim();
    match kind {
        StepKind::Shaders => {
            // "N shaders in the cache, S s" every 1000; at the end
            // "N shaders in the cache, F do not translate, S s".
            if let Some(at) = l.find(" shaders in the cache") {
                if let Some(n) = l[..at].split_whitespace().last().and_then(num) {
                    p.count = n;
                }
                if l.contains("do not translate") {
                    let after = &l[at..];
                    if let Some(f) = after
                        .split(',')
                        .nth(1)
                        .and_then(|s| s.split_whitespace().next())
                        .and_then(num)
                    {
                        p.failed = f;
                    }
                    p.total = Some(p.count + p.failed);
                    p.finished = true;
                }
                p.status = l.to_owned();
            }
        }
        StepKind::Warm => {
            // "K pipelines known, D made before (fp), B bad; T to make, J processes"
            if l.contains("pipelines known") {
                if let Some(seg) = l.split(';').nth(1)
                    && let Some(t) = seg.split_whitespace().next().and_then(num)
                {
                    p.total = Some(t);
                    p.count = 0;
                }
                p.status = l.to_owned();
            } else if l.contains(" made in ") {
                // "M made in S s (R have no host pipeline, C ended their process); ..."
                if let Some(m) = l.split_whitespace().next().and_then(num) {
                    p.count = m;
                }
                p.finished = true;
                p.status = l.split(';').next().unwrap_or(l).to_owned();
            } else if l.starts_with("pipeline ") && l.contains(':') {
                p.failed += 1;
            } else if let Some((a, b)) = fraction_in(l)
                && l.ends_with(" s")
            {
                // "C of T, S s"
                p.count = a;
                p.total = Some(b);
                p.status = l.to_owned();
            }
        }
        StepKind::Verify => {
            let low = l.to_ascii_lowercase();
            if l.starts_with("coverage ") {
                p.coverage.take_summary(l);
            }
            if let Some(f) = fraction_in(l) {
                if low.contains("shader") {
                    p.coverage.shaders = Some(f);
                } else if low.contains("pipeline") {
                    p.coverage.pipelines = Some(f);
                }
            }
            if let Some(pct) = percent_in(l) {
                p.coverage.percent = Some(pct);
            }
            if !l.is_empty() {
                p.status = l.to_owned();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The runner, shared by the GUI and `--pretranslate`.

#[derive(Clone, Debug, PartialEq)]
pub enum RunnerState {
    Idle,
    Running(usize),
    Done { complete: bool },
    Failed(String),
    Cancelled,
}

pub struct Prebuild {
    pub runtime: PathBuf,
    pub workdir: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
    pub key: StoreKey,
    pub steps: Vec<Step>,
    pub progress: Vec<StepProgress>,
    pub skipped: Vec<bool>,
    pub state: RunnerState,
    pub log_file: PathBuf,
    pub lines: Vec<String>,
    running: Option<Running>,
    wake: Wake,
    shader_total: u64,
}

impl Prebuild {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        runtime: PathBuf,
        workdir: Option<PathBuf>,
        env: BTreeMap<String, String>,
        key: StoreKey,
        steps: Vec<Step>,
        state: &State,
        rebuild: bool,
        wake: Wake,
    ) -> Self {
        let rec = state.record(&key);
        let skipped: Vec<bool> = steps
            .iter()
            .map(|s| {
                !rebuild && s.kind != StepKind::Verify && rec.and_then(|r| r.steps.get(&s.kind)).is_some_and(|r| r.done)
            })
            .collect();
        let progress = steps
            .iter()
            .zip(&skipped)
            .map(|(s, &sk)| {
                let mut p = StepProgress::default();
                if sk {
                    p.finished = true;
                    p.status = "done before (skipped)".into();
                    if let Some(r) = rec.and_then(|r| r.steps.get(&s.kind)) {
                        p.count = r.count;
                        p.total = r.total;
                        p.failed = r.failed;
                    }
                }
                p
            })
            .collect();
        Prebuild {
            runtime,
            workdir,
            env,
            key,
            steps,
            progress,
            skipped,
            state: RunnerState::Idle,
            log_file: state.logs_dir().join(format!("prebuild-{}.log", stamp())),
            lines: Vec::new(),
            running: None,
            wake,
            shader_total: state.last_shader_total.unwrap_or(SHADER_TOTAL_ESTIMATE),
        }
    }

    pub fn shader_total(&self) -> u64 {
        self.shader_total
    }

    /// Runs `kind` again although it was done (before [`Prebuild::start`]):
    /// the pipelines' step after a run compiled many in game, which it
    /// recorded for the next `warm --all`.
    pub fn redo(&mut self, kind: StepKind) {
        for (i, s) in self.steps.iter().enumerate() {
            if s.kind == kind {
                self.skipped[i] = false;
                self.progress[i] = StepProgress::default();
            }
        }
    }

    pub fn is_running(&self) -> bool {
        matches!(self.state, RunnerState::Running(_))
    }

    /// Overall progress 0..1 (each step weighs the same).
    pub fn overall(&self) -> f32 {
        if self.steps.is_empty() {
            return 1.0;
        }
        let sum: f32 = self
            .steps
            .iter()
            .zip(&self.progress)
            .map(|(s, p)| p.fraction(s.kind, self.shader_total).unwrap_or(0.0))
            .sum();
        sum / self.steps.len() as f32
    }

    pub fn start(&mut self, state: &mut State) {
        let first = self.skipped.iter().position(|s| !s).unwrap_or(self.steps.len());
        self.start_step(first, state);
    }

    fn start_step(&mut self, i: usize, state: &mut State) {
        if i >= self.steps.len() {
            self.finish(state);
            return;
        }
        let step = self.steps[i].clone();
        self.lines.push(format!("> victory {}", step.args.join(" ")));
        match process::spawn(
            Spec {
                program: &self.runtime,
                args: &step.args,
                workdir: self.workdir.as_deref(),
                env: &self.env,
                kill_on_close: true,
                log_file: Some(self.log_file.clone()),
            },
            self.wake.clone(),
        ) {
            Ok(r) => {
                if !r.discarded.is_empty() {
                    self.lines
                        .push(format!("(inherited values discarded: {})", r.discarded.join(", ")));
                }
                self.running = Some(r);
                self.state = RunnerState::Running(i);
            }
            Err(e) => self.state = RunnerState::Failed(e.to_string()),
        }
    }

    pub fn cancel(&mut self) {
        if let Some(r) = &self.running {
            r.cancel();
        }
        self.running = None;
        self.state = RunnerState::Cancelled;
        self.lines
            .push("cancelled: run it again to go on where it stopped".into());
    }

    /// Drains output; moves to the next step on an exit. Returns new lines.
    pub fn poll(&mut self, state: &mut State) -> Vec<String> {
        let RunnerState::Running(i) = self.state else {
            return Vec::new();
        };
        let mut new = Vec::new();
        let mut exit = None;
        if let Some(r) = &self.running {
            while let Ok(ev) = r.rx.try_recv() {
                match ev {
                    Event::Line(l) => {
                        parse_line(self.steps[i].kind, &l, &mut self.progress[i]);
                        new.push(l);
                    }
                    Event::Exit(code) => exit = Some(code),
                }
            }
        }
        self.lines.extend(new.iter().cloned());
        if self.lines.len() > 20_000 {
            self.lines.drain(..self.lines.len() - 20_000);
        }
        if let Some(code) = exit {
            self.running = None;
            let kind = self.steps[i].kind;
            // verify-store's "not ready" because of pipelines the GPU driver
            // itself cannot compile (no offline step can make them) is not a
            // gap of the pre-build: the store counts as complete, with a
            // warning shown beside Launch.
            let ok = code == Some(0)
                || (kind == StepKind::Verify && self.progress[i].coverage.only_driver_gaps);
            let p = &mut self.progress[i];
            if ok {
                p.finished = true;
            }
            let rec = state.stores.entry(self.key.id()).or_insert_with(|| StoreRecord {
                key: self.key.clone(),
                ..Default::default()
            });
            rec.updated_at = now();
            rec.steps.insert(
                kind,
                StepRecord {
                    done: ok,
                    exit_code: code,
                    count: p.count,
                    total: p.total,
                    failed: p.failed,
                    finished_at: now(),
                },
            );
            if kind == StepKind::Shaders
                && ok
                && let Some(t) = p.total
            {
                state.last_shader_total = Some(t);
                self.shader_total = t;
            }
            if kind == StepKind::Verify {
                rec.coverage = Some(p.coverage.clone());
            }
            let _ = state.save();
            if ok {
                self.start_step(i + 1, state);
            } else if kind == StepKind::Verify {
                // The store is not complete: say so, but the commands ran.
                let rec = state.stores.get_mut(&self.key.id()).unwrap();
                rec.complete = false;
                let _ = state.save();
                self.state = RunnerState::Done { complete: false };
            } else {
                self.state = RunnerState::Failed(format!("{:?} exited with {:?}", kind, code));
            }
        }
        new
    }

    fn finish(&mut self, state: &mut State) {
        let rec = state.stores.entry(self.key.id()).or_insert_with(|| StoreRecord {
            key: self.key.clone(),
            ..Default::default()
        });
        let complete = self
            .steps
            .iter()
            .all(|s| rec.steps.get(&s.kind).is_some_and(|r| r.done));
        rec.complete = complete;
        rec.updated_at = now();
        let _ = state.save();
        self.state = RunnerState::Done { complete };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn driver_only_gaps_do_not_block() {
        let mut p = StepProgress::default();
        parse_line(
            StepKind::Verify,
            "coverage shaders=25874/26069 shaders_failing=195 shaders_missing=0 pipelines=83582/83586 \
             pipelines_excluded=4 pipelines_missing=0 used=3822/4252 used_unknown=430 pipelines_dropping=4 \
             used_dropping=1 own=19/19 misses_open=0 ready=no",
            &mut p,
        );
        assert!(p.coverage.only_driver_gaps);
        assert_eq!(p.coverage.driver_gaps, 1);
        assert!(p.coverage.text().contains("GPU driver cannot compile"));

        // Something an offline step can still make: a real gap.
        let mut q = StepProgress::default();
        parse_line(
            StepKind::Verify,
            "coverage shaders=1/2 shaders_missing=1 pipelines_missing=0 used_dropping=1 misses_open=0 ready=no",
            &mut q,
        );
        assert!(!q.coverage.only_driver_gaps);

        let mut r = StepProgress::default();
        parse_line(StepKind::Verify, "coverage shaders=2/2 used_dropping=0 ready=yes", &mut r);
        assert!(!r.coverage.only_driver_gaps);
    }

    #[test]
    fn help_probe() {
        let old_top =
            "Commands:\n  shaders      Translate every shader\n  warm         Make the host pipelines\n  run   x\n";
        let old_warm = "Options:\n      --jobs <JOBS>\n      --used           Only the pipelines\n";
        let c = caps_from_help(old_top, old_warm, "h");
        assert!(!c.verify_store && !c.warm_all);
        let new_top = format!("{old_top}  verify-store  Coverage of the store\n");
        let new_warm = format!("{old_warm}      --all   Every pipeline\n");
        let c = caps_from_help(&new_top, &new_warm, "h");
        assert!(c.verify_store && c.warm_all);
        let g = PathBuf::from(r"E:\game");
        assert_eq!(steps(&c, &g).len(), 3);
        assert_eq!(steps(&c, &g)[1].args, vec!["warm", "--all"]);
        let c = caps_from_help(old_top, old_warm, "h");
        assert_eq!(
            steps(&c, &g)[0].args,
            vec!["shaders".to_string(), r"E:\game".to_string()]
        );
        assert_eq!(steps(&c, &g)[1].args, vec!["warm", "--used"]);
        assert_eq!(steps(&c, &g).len(), 2);
    }

    #[test]
    fn shader_lines() {
        let mut p = StepProgress::default();
        parse_line(StepKind::Shaders, "3000 shaders in the cache, 41 s", &mut p);
        assert_eq!(p.count, 3000);
        assert!(!p.finished);
        assert!((p.fraction(StepKind::Shaders, 26_000).unwrap() - 3000.0 / 26_000.0).abs() < 1e-4);
        parse_line(
            StepKind::Shaders,
            "25790 shaders in the cache, 195 do not translate, 312 s",
            &mut p,
        );
        assert_eq!((p.count, p.failed, p.total), (25_790, 195, Some(25_985)));
        assert!(p.finished);
    }

    #[test]
    fn warm_lines() {
        let mut p = StepProgress::default();
        parse_line(
            StepKind::Warm,
            "20039 pipelines known, 12000 made before (abc-123), 4 bad; 8035 to make, 21 processes",
            &mut p,
        );
        assert_eq!(p.total, Some(8035));
        parse_line(StepKind::Warm, "2000 of 8035, 64 s", &mut p);
        assert_eq!(p.count, 2000);
        parse_line(StepKind::Warm, "pipeline 17 0123456789abcdef: crashed", &mut p);
        assert_eq!(p.failed, 1);
        parse_line(
            StepKind::Warm,
            "8030 made in 250 s (3 have no host pipeline, 1 ended their process); ms each: median 20.1, p90 40.0",
            &mut p,
        );
        assert!(p.finished);
        assert_eq!(p.count, 8030);
    }

    #[test]
    fn a_moved_store_keeps_its_records() {
        let old = Path::new(r"C:\Users\u\AppData\Local\victory\cache-victoryx");
        let new = Path::new(r"C:\Users\u\AppData\Local\VictoryX\cache");
        let key = StoreKey {
            runtime_hash: "h".into(),
            cache_dir: old.display().to_string().to_lowercase(),
            ..Default::default()
        };
        let mut state = State::default();
        state.stores.insert(
            key.id(),
            StoreRecord {
                key: key.clone(),
                steps: BTreeMap::new(),
                coverage: None,
                complete: true,
                updated_at: 1,
            },
        );
        assert!(state.cache_moved(old, new));
        let moved = StoreKey {
            cache_dir: new.display().to_string().to_lowercase(),
            ..key
        };
        assert!(state.status(&moved).is_complete());
        assert!(!state.cache_moved(old, new));
    }

    #[test]
    fn pipelines_of_a_run_come_from_its_last_line() {
        let line = "2026-11-29T14:31:07.690103Z  INFO victory_gpu::pipeline: work of the run: from the stores, and done \
                    in the run shaders_from_store=1004 shaders_translated=3 shaders_known_failing=0 pipelines_loaded=61 \
                    pipelines_compiled=779 own_from_store=4 own_compiled=0 prebuilt_misses=790 prebuilt_distinct=789";
        assert_eq!(pipelines_of_run(line), Some((61, 779)));
        assert_eq!(pipelines_of_run("pipelines_loaded=1 pipelines_compiled=2"), None);
        assert_eq!(pipelines_of_run("work of the run: pipelines_loaded=1"), None);
    }

    #[test]
    fn redo_runs_a_done_step_again() {
        let key = StoreKey {
            runtime_hash: "h".into(),
            ..Default::default()
        };
        let mut state = State::default();
        let mut steps = BTreeMap::new();
        for k in [StepKind::Shaders, StepKind::Warm] {
            steps.insert(
                k,
                StepRecord {
                    done: true,
                    ..Default::default()
                },
            );
        }
        state.stores.insert(
            key.id(),
            StoreRecord {
                key: key.clone(),
                steps,
                coverage: None,
                complete: true,
                updated_at: 1,
            },
        );
        let caps = Capabilities {
            warm_all: true,
            ..Default::default()
        };
        let mut pb = Prebuild::new(
            PathBuf::from("victory.exe"),
            None,
            BTreeMap::new(),
            key,
            super::steps(&caps, Path::new("game")),
            &state,
            false,
            process::no_wake(),
        );
        assert_eq!(pb.skipped, vec![true, true]);
        pb.redo(StepKind::Warm);
        assert_eq!(pb.skipped, vec![true, false]);
        assert!(!pb.progress[1].finished);
    }

    #[test]
    fn verify_lines_are_parsed_generically() {
        let mut p = StepProgress::default();
        parse_line(StepKind::Verify, "shaders: 25790 of 25985 translated", &mut p);
        parse_line(StepKind::Verify, "pipelines: 20000/20039 prebuilt (99.8%)", &mut p);
        assert_eq!(p.coverage.shaders, Some((25_790, 25_985)));
        assert_eq!(p.coverage.pipelines, Some((20_000, 20_039)));
        assert_eq!(p.coverage.percent, Some(99.8));
        assert!(p.coverage.text().contains("shaders 25790/25985"));
    }

    #[test]
    fn store_status_and_key_changes() {
        let key = StoreKey {
            runtime_hash: "a".into(),
            driver_version: "1".into(),
            ..Default::default()
        };
        let mut st = State::default();
        assert_eq!(st.status(&key), StoreStatus::Missing);
        let mut rec = StoreRecord {
            key: key.clone(),
            complete: true,
            updated_at: 1,
            ..Default::default()
        };
        rec.steps.insert(
            StepKind::Shaders,
            StepRecord {
                done: true,
                ..Default::default()
            },
        );
        st.stores.insert(key.id(), rec);
        assert!(st.status(&key).is_complete());
        let newer = StoreKey {
            driver_version: "2".into(),
            ..key.clone()
        };
        match st.status(&newer) {
            StoreStatus::Stale(why) => assert_eq!(why, vec!["the GPU driver changed (1 -> 2)".to_string()]),
            other => panic!("{other:?}"),
        }
        let other_exe = StoreKey {
            runtime_hash: "b".into(),
            ..key.clone()
        };
        assert!(matches!(st.status(&other_exe), StoreStatus::Stale(w) if w[0].contains("runtime")));
        // Switching to the Series S profile is a store change, said as such;
        // its own record then stands beside the Series X one.
        let series_s = StoreKey {
            console: Some("series-s".into()),
            ..key.clone()
        };
        assert_ne!(series_s.id(), key.id());
        match st.status(&series_s) {
            StoreStatus::Stale(why) => assert_eq!(
                why,
                vec!["the console profile changed (series-x -> series-s): its pipelines are made under it".to_string()]
            ),
            other => panic!("{other:?}"),
        }
        st.stores.insert(
            series_s.id(),
            StoreRecord {
                key: series_s.clone(),
                complete: true,
                updated_at: 2,
                ..Default::default()
            },
        );
        assert!(st.status(&series_s).is_complete());
        // Back to Series X: its record is still complete.
        assert!(st.status(&key).is_complete());
    }

    /// A Series X key serializes as it did before the console field, so
    /// records in an existing state.json keep their ids.
    #[test]
    fn series_x_keys_keep_their_ids() {
        let key = StoreKey {
            runtime_hash: "a".into(),
            driver_version: "1".into(),
            ..Default::default()
        };
        let json = serde_json::to_string(&key).unwrap();
        assert!(!json.contains("console"), "{json}");
        assert_eq!(
            json,
            r#"{"runtime_hash":"a","driver_version":"1","adapter":"","cache_dir":"","game_exe":"","store_env":{}}"#
        );
        // An old record without the field reads as Series X.
        let back: StoreKey = serde_json::from_str(&json).unwrap();
        assert_eq!(back.console, None);
    }

    /// The runner against a stand-in runtime that prints what the real commands print.
    #[cfg(windows)]
    #[test]
    fn runner_chains_steps_records_state_and_resumes() {
        let dir = std::env::temp_dir().join(format!("victoryx-prebuild-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("victory.cmd");
        std::fs::write(
            &fake,
            "@echo off\r\ngoto %1\r\n\
             :shaders\r\necho 1000 shaders in the cache, 1 s\r\necho 2000 shaders in the cache, 3 do not translate, 2 s\r\nexit /b 0\r\n\
             :warm\r\necho 10 pipelines known, 0 made before (fp), 0 bad; 10 to make, 2 processes\r\necho 10 of 10, 1 s\r\n\
             echo 10 made in 1 s (0 have no host pipeline, 0 ended their process); ms each: median 1.0\r\nexit /b 0\r\n\
             :verify-store\r\necho shaders: 2000 of 2003 translated\r\necho pipelines: 10/10 prebuilt\r\nexit /b 0\r\n",
        )
        .unwrap();
        let mut state = State {
            path: Some(dir.join("state.json")),
            ..Default::default()
        };
        let caps = Capabilities {
            runtime_hash: "h".into(),
            verify_store: true,
            warm_all: true,
            prebuilt_only_hint: false,
        };
        let key = StoreKey {
            runtime_hash: "h".into(),
            driver_version: "1".into(),
            ..Default::default()
        };
        let run = |state: &mut State, rebuild: bool| {
            let mut pb = Prebuild::new(
                fake.clone(),
                None,
                BTreeMap::new(),
                key.clone(),
                steps(&caps, Path::new("X")),
                state,
                rebuild,
                crate::process::no_wake(),
            );
            pb.start(state);
            let t = std::time::Instant::now();
            while pb.is_running() {
                pb.poll(state);
                std::thread::sleep(std::time::Duration::from_millis(20));
                assert!(t.elapsed().as_secs() < 30, "runner hung");
            }
            pb
        };
        let pb = run(&mut state, false);
        assert_eq!(pb.state, RunnerState::Done { complete: true }, "{:?}", pb.lines);
        assert!(state.status(&key).is_complete());
        assert_eq!(state.last_shader_total, Some(2003));
        assert_eq!(pb.progress[1].count, 10);
        assert!((pb.overall() - 1.0).abs() < 1e-6);
        let cov = state.record(&key).unwrap().coverage.clone().unwrap();
        assert_eq!(cov.shaders, Some((2000, 2003)));
        assert_eq!(cov.pipelines, Some((10, 10)));
        // Saved where pointed, and read back.
        let back: State = serde_json::from_str(&std::fs::read_to_string(dir.join("state.json")).unwrap()).unwrap();
        assert!(back.status(&key).is_complete());
        // Again: the finished steps are skipped, verify runs.
        let pb = run(&mut state, false);
        assert_eq!(pb.skipped, vec![true, true, false]);
        assert_eq!(pb.state, RunnerState::Done { complete: true });
        let pb = run(&mut state, true);
        assert_eq!(pb.skipped, vec![false, false, false]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stamp_is_well_formed() {
        let s = stamp();
        assert_eq!(s.len(), 15);
        assert_eq!(&s[8..9], "-");
    }
}
