//! The copy and scan work between title memory and the card, by path, in a
//! release build (`VICTORY_XFER`; the diagnostics build has more in
//! `crate::copystat`).
//!
//! Every refresh, copy and read-back path adds what it did here: calls,
//! ranges, bytes considered (the ranges it was asked about), scanned (read
//! and compared or hashed), copied (written), skipped (proven unchanged and
//! left), 4 KiB pages, CPU time and waits. Copies the write watch could not
//! narrow are counted by why ([`Why`]). The preparing of a submission is
//! split by stage ([`Stage`]). Counters the runtime already kept for its
//! own lines are sampled each second ([`second`]) before those lines take
//! them.
//!
//! Every 5 s one line `xfer per frame` (up, down, waits, the preparing's
//! split, the five hottest paths); `VICTORY_XFER=2` adds a line per path,
//! the reasons and the upload arenas; `0` logs nothing. The counters are
//! relaxed atomic adds, each path on a cache line of its own: a few
//! thousand adds a frame.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// `VICTORY_XFER`: 0 nothing, 1 the compact line (the default), 2 verbose.
pub(crate) fn level() -> u8 {
    static LEVEL: OnceLock<u8> = OnceLock::new();
    *LEVEL.get_or_init(|| parse_level(std::env::var("VICTORY_XFER").ok().as_deref()))
}

fn parse_level(value: Option<&str>) -> u8 {
    match value.map(str::trim) {
        Some("0" | "off") => 0,
        Some("2" | "verbose" | "all") => 2,
        _ => 1,
    }
}

/// A path that moves or scans title memory.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Path {
    /// A refresh the kernel's write watch narrowed to the pages written.
    RefreshWatched,
    /// A refresh of view memory (physical pages), narrowed by our guards
    /// to the 64 KiB blocks written.
    RefreshGuarded,
    /// A refresh copied whole: neither watched nor guarded.
    RefreshWhole,
    /// A refresh known to copy nothing, nothing asked.
    RefreshKnown,
    /// A refresh of title memory in place: nothing to copy.
    RefreshInPlace,
    /// Of copies in the card's memory: the page read and compared, only the
    /// changed words taken.
    RefreshCompare,
    /// Pages a landing may alone have written, compared and left.
    RefreshEcho,
    /// The title's buffer copies into title memory (list steps).
    TitleCopy,
    /// Fills of upload memory (list steps).
    Fill,
    /// Copies at their place in the lists.
    Placed,
    /// Textures' staging brought up to date (read, hashed, detiled).
    Texture,
    /// Ranges sent up to copies in the card's memory.
    CardUp,
    /// Submissions' own bytes taken out of the CPU sides.
    SendOwn,
    /// Title bytes put in under flights' shader writes.
    LatePut,
    /// Pieces the card's compare found changed, fetched.
    Fetch,
    /// Fetched pieces merged into title memory.
    Land,
    /// What shaders wrote, copied back (not through the relay's landing).
    CopyBack,
    /// Textures read back into title memory.
    TexBack,
}

impl Path {
    pub(crate) const ALL: [Path; 18] = [
        Path::RefreshWatched,
        Path::RefreshGuarded,
        Path::RefreshWhole,
        Path::RefreshKnown,
        Path::RefreshInPlace,
        Path::RefreshCompare,
        Path::RefreshEcho,
        Path::TitleCopy,
        Path::Fill,
        Path::Placed,
        Path::Texture,
        Path::CardUp,
        Path::SendOwn,
        Path::LatePut,
        Path::Fetch,
        Path::Land,
        Path::CopyBack,
        Path::TexBack,
    ];
    const COUNT: usize = Path::ALL.len();

    pub(crate) fn name(self) -> &'static str {
        match self {
            Path::RefreshWatched => "refresh watched",
            Path::RefreshGuarded => "refresh guarded",
            Path::RefreshWhole => "refresh whole",
            Path::RefreshKnown => "refresh known",
            Path::RefreshInPlace => "in place",
            Path::RefreshCompare => "refresh compare",
            Path::RefreshEcho => "refresh echo",
            Path::TitleCopy => "title copies",
            Path::Fill => "fills",
            Path::Placed => "placed copies",
            Path::Texture => "textures",
            Path::CardUp => "card up",
            Path::SendOwn => "send own",
            Path::LatePut => "late put-in",
            Path::Fetch => "fetch",
            Path::Land => "land",
            Path::CopyBack => "copy back",
            Path::TexBack => "texback",
        }
    }

    /// Whether it moves bytes towards the card (else back to title memory).
    pub(crate) fn up(self) -> bool {
        !matches!(self, Path::Fetch | Path::Land | Path::CopyBack | Path::TexBack)
    }

    /// Whether its copied bytes count once in the line's sums: the CPU's
    /// writes into our copies or into title memory. (The compares and echoes
    /// look again at what a refresh took; what goes to the card and what is
    /// fetched are the card's copies.)
    pub(crate) fn moves(self) -> bool {
        !matches!(self, Path::RefreshCompare | Path::RefreshEcho | Path::CardUp | Path::SendOwn | Path::Fetch)
    }
}

/// The counters of a path.
pub(crate) mod f {
    pub(crate) const CALLS: usize = 0;
    pub(crate) const RANGES: usize = 1;
    pub(crate) const CONSIDERED: usize = 2;
    pub(crate) const SCANNED: usize = 3;
    pub(crate) const COPIED: usize = 4;
    pub(crate) const SKIPPED: usize = 5;
    pub(crate) const PAGES: usize = 6;
    pub(crate) const NS: usize = 7;
    pub(crate) const WAIT_NS: usize = 8;
    /// Of `NS`: asking the write watch or the guards (refreshes).
    pub(crate) const ASK_NS: usize = 9;
    pub(crate) const COUNT: usize = 10;
}

#[repr(align(64))]
struct Line([AtomicU64; f::COUNT]);

static PATHS: [Line; Path::COUNT] = [const { Line([const { AtomicU64::new(0) }; f::COUNT]) }; Path::COUNT];

/// What one call of a path did.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct Work {
    pub(crate) calls: u64,
    pub(crate) ranges: u64,
    pub(crate) considered: u64,
    pub(crate) scanned: u64,
    pub(crate) copied: u64,
    pub(crate) skipped: u64,
    pub(crate) pages: u64,
    pub(crate) ns: u64,
    pub(crate) wait_ns: u64,
    pub(crate) ask_ns: u64,
}

impl Work {
    fn fields(&self) -> [u64; f::COUNT] {
        [self.calls, self.ranges, self.considered, self.scanned, self.copied, self.skipped, self.pages, self.ns, self.wait_ns, self.ask_ns]
    }
}

/// Adds `work` to `path`.
#[inline]
pub(crate) fn record(path: Path, work: Work) {
    if level() == 0 {
        return;
    }
    let line = &PATHS[path as usize].0;
    for (i, n) in work.fields().into_iter().enumerate() {
        if n != 0 {
            line[i].fetch_add(n, Relaxed);
        }
    }
}

/// Adds `n` to one counter of `path`.
#[inline]
pub(crate) fn add(path: Path, field: usize, n: u64) {
    if n != 0 && level() != 0 {
        PATHS[path as usize].0[field].fetch_add(n, Relaxed);
    }
}

/// A refresh that copied `copied` of `considered` bytes in `ranges` runs.
#[inline]
pub(crate) fn refreshed(path: Path, considered: usize, copied: usize, ranges: usize) {
    record(
        path,
        Work {
            calls: 1,
            ranges: ranges as u64,
            considered: considered as u64,
            copied: copied as u64,
            skipped: considered.saturating_sub(copied) as u64,
            pages: copied.div_ceil(4096) as u64,
            ..Work::default()
        },
    );
}

/// Why bytes were copied that the title may not have changed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Why {
    /// Neither write-watched nor a view we guard: the whole range.
    NotWatched,
    /// Pages the copy never took: whole 64 KiB pages.
    FirstTake,
    /// View memory: the guards know 64 KiB blocks, not 4 KiB pages.
    GuardBlock,
    /// Gaps around ranges shaders write, refreshed one by one.
    AroundShaderWrites,
    /// A step of ours wrote where it is not known: the next refreshes ask
    /// anew.
    UnknownWriter,
    /// Title bytes under flights' writes the journal could not narrow (the
    /// flights are settled instead).
    LateUnknown,
}

impl Why {
    const ALL: [Why; 6] = [Why::NotWatched, Why::FirstTake, Why::GuardBlock, Why::AroundShaderWrites, Why::UnknownWriter, Why::LateUnknown];

    fn name(self) -> &'static str {
        match self {
            Why::NotWatched => "not watched",
            Why::FirstTake => "first take",
            Why::GuardBlock => "guard blocks",
            Why::AroundShaderWrites => "around shader writes",
            Why::UnknownWriter => "unknown writer",
            Why::LateUnknown => "late: journal silent",
        }
    }
}

/// Per reason: times, bytes.
static WHY: [[AtomicU64; 2]; Why::ALL.len()] = [const { [const { AtomicU64::new(0) }; 2] }; Why::ALL.len()];

#[inline]
pub(crate) fn why(why: Why, bytes: usize) {
    if level() != 0 {
        WHY[why as usize][0].fetch_add(1, Relaxed);
        WHY[why as usize][1].fetch_add(bytes as u64, Relaxed);
    }
}

/// The stages of preparing a submission, in order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Stage {
    /// Waiting for the submission lock.
    Lock,
    /// Planning the steps done on the card.
    CardSteps,
    /// Waiting for flights the submission reads from.
    Flights,
    /// Descriptor heaps' sync begun, the sweep.
    Sweep,
    /// The submission's write-watch asking.
    Ask,
    /// Title bytes under flights' writes (settles counted apart).
    Late,
    /// Refreshes in front of the steps.
    Front,
    /// The lists' steps (copies, fills, refreshes before shader writes).
    Steps,
    /// The last fills and refreshes.
    Last,
    /// Snapshots of ranges shaders write.
    Snapshots,
    /// Copies in the card's memory: what goes up, the compare.
    Card,
    /// Waiting for the heaps' records, slots that waited for textures.
    Heaps,
    /// Sending the lists.
    Send,
}

impl Stage {
    const ALL: [Stage; 13] = [
        Stage::Lock,
        Stage::CardSteps,
        Stage::Flights,
        Stage::Sweep,
        Stage::Ask,
        Stage::Late,
        Stage::Front,
        Stage::Steps,
        Stage::Last,
        Stage::Snapshots,
        Stage::Card,
        Stage::Heaps,
        Stage::Send,
    ];

    fn name(self) -> &'static str {
        match self {
            Stage::Lock => "lock",
            Stage::CardSteps => "card steps",
            Stage::Flights => "flights",
            Stage::Sweep => "sweep",
            Stage::Ask => "write watch",
            Stage::Late => "late",
            Stage::Front => "front",
            Stage::Steps => "steps",
            Stage::Last => "last refreshes",
            Stage::Snapshots => "snapshots",
            Stage::Card => "card copies",
            Stage::Heaps => "heaps",
            Stage::Send => "send",
        }
    }
}

static STAGES: [AtomicU64; Stage::ALL.len()] = [const { AtomicU64::new(0) }; Stage::ALL.len()];

/// Microseconds of `stage` since the line took them (never, without
/// `VICTORY_XFER`), for `crate::frame_metrics::costs`.
pub(crate) fn stage_us(stage: Stage) -> u64 {
    STAGES[stage as usize].load(Relaxed) / 1000
}

/// The parts of [`Stage::Front`], the refreshes in front of a submission's
/// steps, in order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum FrontPart {
    /// The lists' steps gathered (on the threads beside, joined here).
    Plan,
    /// Their spans per copy.
    Spans,
    /// Spans known to copy nothing told so (on this thread, when few).
    Known,
    /// One write-watch asking for the spans that are asked ahead.
    Ask,
    /// The refreshes and textures, on the threads beside and this one (the
    /// wall time).
    Refresh,
    /// The asking ended, the rest.
    Done,
}

impl FrontPart {
    const ALL: [FrontPart; 6] = [FrontPart::Plan, FrontPart::Spans, FrontPart::Known, FrontPart::Ask, FrontPart::Refresh, FrontPart::Done];

    fn name(self) -> &'static str {
        match self {
            FrontPart::Plan => "gathering steps",
            FrontPart::Spans => "spans",
            FrontPart::Known => "known clean",
            FrontPart::Ask => "write watch",
            FrontPart::Refresh => "refreshes and textures",
            FrontPart::Done => "the rest",
        }
    }
}

/// Of [`FrontPart`]: nanoseconds; then fronts, spans, textures due, spans
/// left after the known-clean ones, fronts that went the many way.
static FRONT: [AtomicU64; FrontPart::ALL.len() + 5] = [const { AtomicU64::new(0) }; FrontPart::ALL.len() + 5];

/// Counts of a front, after its parts.
pub(crate) mod front {
    pub(crate) const FRONTS: usize = 6;
    pub(crate) const SPANS: usize = 7;
    pub(crate) const TEXTURES: usize = 8;
    pub(crate) const LEFT: usize = 9;
    pub(crate) const MANY: usize = 10;
}

/// Times the parts of one front, as [`Stages`] does the stages.
pub(crate) struct Front(std::time::Instant);

impl Front {
    pub(crate) fn begin() -> Front {
        Front(std::time::Instant::now())
    }

    #[inline]
    pub(crate) fn to(&mut self, ended: FrontPart) {
        let now = std::time::Instant::now();
        FRONT[ended as usize].fetch_add((now - self.0).as_nanos() as u64, Relaxed);
        self.0 = now;
    }
}

/// Adds `n` to a count of [`front`].
#[inline]
pub(crate) fn front_count(which: usize, n: u64) {
    FRONT[which].fetch_add(n, Relaxed);
}

/// Times the stages of one submission: each [`Stages::to`] gives the time
/// since the last one to the stage that ended.
pub(crate) struct Stages(std::time::Instant);

impl Stages {
    pub(crate) fn begin() -> Stages {
        Stages(std::time::Instant::now())
    }

    /// The stage `ended` is over; the next begins now.
    #[inline]
    pub(crate) fn to(&mut self, ended: Stage) {
        let now = std::time::Instant::now();
        STAGES[ended as usize].fetch_add((now - self.0).as_nanos() as u64, Relaxed);
        self.0 = now;
    }

    /// Time since the last stage ended is left out of every stage (a settle,
    /// which the frame line counts apart).
    pub(crate) fn skip(&mut self) {
        self.0 = std::time::Instant::now();
    }
}

// Which refresh path the last refresh on this thread took, for the
// caller that times it ([`take_class`]).
thread_local! {
    static CLASS: std::cell::Cell<Option<Path>> = const { std::cell::Cell::new(None) };
}

#[inline]
pub(crate) fn class(path: Path) {
    CLASS.with(|c| c.set(Some(path)));
}

#[inline]
pub(crate) fn take_class() -> Option<Path> {
    CLASS.with(|c| c.take())
}

/// What the runtime's own counters held, of a second, before their lines
/// took them (microseconds and bytes, summed).
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Second {
    pub(crate) frames: f64,
    /// The frame line: preparing, waiting for the card in sync submissions.
    pub(crate) preparing_us: u64,
    pub(crate) gpu_us: u64,
    pub(crate) copies_us: u64,
    pub(crate) copies_bytes: u64,
    pub(crate) textures_us: u64,
    pub(crate) textures_bytes: u64,
    pub(crate) back_us: u64,
    pub(crate) back_bytes: u64,
    /// Waiting for the card in settles of flights.
    pub(crate) settle_us: u64,
    /// The relay: waiting for the card, waiting for fetches, landing.
    pub(crate) relay_idle_us: u64,
    pub(crate) relay_fetch_us: u64,
    pub(crate) relay_us: u64,
    /// Copies in the card's memory: bytes and ranges sent up, pieces
    /// compared on the card, pieces fetched and their bytes, more waits for
    /// the card and their microseconds; hash passes' pieces.
    pub(crate) card_up_bytes: u64,
    pub(crate) card_up_ranges: u64,
    pub(crate) card_compared: u64,
    pub(crate) card_fetched: u64,
    pub(crate) card_fetched_bytes: u64,
    pub(crate) card_waits: u64,
    pub(crate) card_wait_us: u64,
    pub(crate) card_hashed: u64,
    /// Submissions' own: bytes, runs, microseconds.
    pub(crate) own_bytes: u64,
    pub(crate) own_runs: u64,
    pub(crate) own_us: u64,
    /// The landing: merge wall time and all threads', pieces, pages, pages
    /// with a new byte, dwords put, guard notes' time.
    pub(crate) land_us: u64,
    pub(crate) land_all_us: u64,
    pub(crate) land_pieces: u64,
    pub(crate) land_pages: u64,
    pub(crate) land_new_pages: u64,
    pub(crate) land_dwords: u64,
    pub(crate) land_rest_us: u64,
    /// Title bytes under flights' writes: pages compared, bytes put, ns.
    pub(crate) late_pages: u64,
    pub(crate) late_bytes: u64,
    pub(crate) late_ns: u64,
    /// Read-back buffers made, and read-backs given a kept one.
    pub(crate) read_backs_made: u64,
    pub(crate) read_backs_reused: u64,
    /// Spare read-back buffers kept and their bytes (at the 5 s sample
    /// only: a level, not a sum).
    pub(crate) read_back_spares: u64,
    pub(crate) read_back_spare_bytes: u64,
    /// Seconds sampled (for the rate a second).
    pub(crate) seconds: f64,
}

/// The window of the line: seconds' samples summed.
static WINDOW: std::sync::Mutex<Option<Second>> = std::sync::Mutex::new(None);

/// A second's sample, once a second; logs every 5 s (`five`).
pub(crate) fn second(s: Second, five: bool) {
    if level() == 0 {
        return;
    }
    let mut window = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    let w = window.get_or_insert_with(Second::default);
    sum_into(w, &s);
    if !five {
        return;
    }
    let w = window.take().unwrap_or_default();
    drop(window);
    line(&w);
}

fn sum_into(w: &mut Second, s: &Second) {
    macro_rules! sum {
        ($($f:ident),*) => { $( w.$f += s.$f; )* };
    }
    sum!(
        frames, preparing_us, gpu_us, copies_us, copies_bytes, textures_us, textures_bytes, back_us, back_bytes, settle_us, relay_idle_us,
        relay_fetch_us, relay_us, card_up_bytes, card_up_ranges, card_compared, card_fetched, card_fetched_bytes, card_waits, card_wait_us,
        card_hashed, own_bytes, own_runs, own_us, land_us, land_all_us, land_pieces, land_pages, land_new_pages, land_dwords, land_rest_us,
        late_pages, late_bytes, late_ns, read_backs_made, read_backs_reused, read_back_spares, read_back_spare_bytes, seconds
    );
}

/// The paths' counters, taken: per path its fields.
fn take_paths() -> [[u64; f::COUNT]; Path::COUNT] {
    std::array::from_fn(|p| std::array::from_fn(|i| PATHS[p].0[i].swap(0, Relaxed)))
}

/// The sampled counters folded into the paths they belong to.
fn fold(paths: &mut [[u64; f::COUNT]; Path::COUNT], s: &Second) {
    let mut put = |path: Path, work: Work| {
        for (i, n) in work.fields().into_iter().enumerate() {
            paths[path as usize][i] += n;
        }
    };
    put(Path::Texture, Work { copied: s.textures_bytes, ns: s.textures_us * 1000, ..Work::default() });
    put(
        Path::CardUp,
        Work { ranges: s.card_up_ranges, copied: s.card_up_bytes, scanned: s.card_hashed << 16, ..Work::default() },
    );
    put(Path::SendOwn, Work { ranges: s.own_runs, copied: s.own_bytes, ns: s.own_us * 1000, ..Work::default() });
    put(
        Path::Fetch,
        Work {
            ranges: s.card_fetched,
            considered: s.card_compared << 16,
            copied: s.card_fetched_bytes,
            skipped: (s.card_compared.saturating_sub(s.card_fetched)) << 16,
            wait_ns: (s.card_wait_us + s.relay_fetch_us) * 1000,
            ..Work::default()
        },
    );
    put(
        Path::Land,
        Work {
            ranges: s.land_pieces,
            considered: s.land_pages * 4096,
            scanned: s.land_pages * 4096,
            copied: s.land_dwords * 4,
            skipped: s.land_pages.saturating_sub(s.land_new_pages) * 4096,
            pages: s.land_new_pages,
            ns: (s.land_us + s.land_rest_us) * 1000,
            ..Work::default()
        },
    );
    put(Path::CopyBack, Work { copied: s.back_bytes, ns: s.back_us * 1000, ..Work::default() });
    put(
        Path::LatePut,
        Work { scanned: s.late_pages << 16, copied: s.late_bytes, pages: s.late_pages * 16, ns: s.late_ns, ..Work::default() },
    );
}

/// The `n` paths of most CPU time: (path, ms per frame, MB moved per frame).
pub(crate) fn hottest(paths: &[[u64; f::COUNT]; Path::COUNT], frames: f64, n: usize) -> Vec<(Path, f64, f64)> {
    let mut all: Vec<(Path, f64, f64)> = Path::ALL
        .iter()
        .map(|&p| {
            let c = &paths[p as usize];
            (p, c[f::NS] as f64 / 1e6 / frames, c[f::COPIED] as f64 / 1e6 / frames)
        })
        .filter(|&(_, ms, mb)| ms > 0.0 || mb > 0.0)
        .collect();
    all.sort_by(|a, b| b.1.total_cmp(&a.1).then(b.2.total_cmp(&a.2)));
    all.truncate(n);
    all
}

/// The front's parts for the line: ms a frame each (the wall time of the
/// submitting thread), then its counts.
fn front_text(fronts: &[u64], frames: f64) -> String {
    let parts = FrontPart::ALL
        .iter()
        .map(|&p| format!("{} {:.1}", p.name(), fronts[p as usize] as f64 / 1e6 / frames))
        .collect::<Vec<_>>()
        .join(", ");
    let per = |i: usize| fronts[i] as f64 / frames;
    format!(
        "{parts} ({:.0} fronts, {:.0} spans, {:.0} after the known clean, {:.0} textures, {:.0} fronts of many spans)",
        per(front::FRONTS),
        per(front::SPANS),
        per(front::LEFT),
        per(front::TEXTURES),
        per(front::MANY)
    )
}

fn line(s: &Second) {
    let frames = s.frames.max(1.0);
    let mut paths = take_paths();
    fold(&mut paths, s);
    let whys: Vec<[u64; 2]> = WHY.iter().map(|w| [w[0].swap(0, Relaxed), w[1].swap(0, Relaxed)]).collect();
    let stages: Vec<u64> = STAGES.iter().map(|t| t.swap(0, Relaxed)).collect();
    let fronts: Vec<u64> = FRONT.iter().map(|t| t.swap(0, Relaxed)).collect();
    let mb = |b: u64| b as f64 / 1e6 / frames;
    let ms = |ns: u64| ns as f64 / 1e6 / frames;
    let sum = |up: bool, i: usize| Path::ALL.iter().filter(|p| p.up() == up && (i != f::COPIED || p.moves())).map(|&p| paths[p as usize][i]).sum::<u64>();
    let refresh = |p: Path, i: usize| paths[p as usize][i];
    let considered = [Path::RefreshWatched, Path::RefreshGuarded, Path::RefreshWhole, Path::RefreshKnown, Path::RefreshInPlace]
        .iter()
        .map(|&p| refresh(p, f::CONSIDERED))
        .sum::<u64>();
    let skipped = [Path::RefreshWatched, Path::RefreshGuarded, Path::RefreshKnown, Path::RefreshInPlace]
        .iter()
        .map(|&p| refresh(p, f::SKIPPED))
        .sum::<u64>();
    let refresh_copied = [Path::RefreshWatched, Path::RefreshGuarded, Path::RefreshWhole].iter().map(|&p| refresh(p, f::COPIED)).sum::<u64>();
    let stage_text = Stage::ALL
        .iter()
        .zip(&stages)
        .filter(|&(_, &ns)| ms(ns) >= 0.05)
        .map(|(st, &ns)| format!("{} {:.1}", st.name(), ms(ns)))
        .collect::<Vec<_>>()
        .join(", ");
    let hot = hottest(&paths, frames, 5)
        .into_iter()
        .map(|(p, t, m)| format!("{} {t:.1} ms {m:.1} MB", p.name()))
        .collect::<Vec<_>>()
        .join("; ");
    let why_text = Why::ALL
        .iter()
        .zip(&whys)
        .filter(|(_, w)| w[1] > 0)
        .map(|(why, w)| format!("{} {:.1}", why.name(), mb(w[1])))
        .collect::<Vec<_>>()
        .join(", ");
    // (`VICTORY_LIST_FOLD`, `VICTORY_TAKE_ONCE`: their counts end the line.)
    #[cfg(windows)]
    let (folds, once) = (crate::host::fold::line(frames), crate::take_once::line(frames));
    #[cfg(not(windows))]
    let (folds, once) = ("", "");
    tracing::info!(
        "xfer per frame (VICTORY_XFER=1; 2: by path): UP {:.1} MB written by the CPU ({:.1} ms); refreshes asked about {:.0} MB, copied {:.1} MB \
         (watched {:.1}, guarded {:.1}, whole {:.1}), {:.0} MB proven unchanged and left (by the watch {:.0}, by the guards {:.0}, known {:.0}, \
         in place {:.0}); of the copied, why more than the changed bytes: {}; to the card {:.1} MB in {:.0} ranges, {:.1} MB own; \
         DOWN {:.1} MB put into title memory ({:.1} ms; land {:.1} ms of {:.0} pages, {:.0} with a new byte; copy back {:.1} MB), \
         {:.1} MB fetched of {:.0} MB compared on the card; WAITS for the card: settles {:.1} ms, sync submissions {:.1}, fetches {:.1}, \
         the relay idle {:.1}; READ-BACK BUFFERS made {:.1} a frame ({:.0} a second), {:.1} a frame taken from spares, {} kept ({:.1} MB) (VICTORY_READ_BACK_POOL); \
         PREPARING {:.1} ms: {}; FRONT {}; asking the watch or guards in refreshes (all threads): watched {:.1} ms, \
         guarded {:.1}; HOTTEST: {}; {}; {}",
        mb(sum(true, f::COPIED)),
        ms(sum(true, f::NS)),
        mb(considered),
        mb(refresh_copied),
        mb(refresh(Path::RefreshWatched, f::COPIED)),
        mb(refresh(Path::RefreshGuarded, f::COPIED)),
        mb(refresh(Path::RefreshWhole, f::COPIED)),
        mb(skipped),
        mb(refresh(Path::RefreshWatched, f::SKIPPED)),
        mb(refresh(Path::RefreshGuarded, f::SKIPPED)),
        mb(refresh(Path::RefreshKnown, f::SKIPPED)),
        mb(refresh(Path::RefreshInPlace, f::SKIPPED)),
        if why_text.is_empty() { "none".to_owned() } else { why_text },
        mb(s.card_up_bytes),
        s.card_up_ranges as f64 / frames,
        mb(s.own_bytes),
        mb(sum(false, f::COPIED)),
        ms(sum(false, f::NS)),
        ms((s.land_us + s.land_rest_us) * 1000),
        s.land_pages as f64 / frames,
        s.land_new_pages as f64 / frames,
        mb(s.back_bytes),
        mb(s.card_fetched_bytes),
        mb(s.card_compared << 16),
        ms(s.settle_us * 1000),
        ms(s.gpu_us * 1000),
        ms((s.card_wait_us + s.relay_fetch_us) * 1000),
        ms(s.relay_idle_us * 1000),
        s.read_backs_made as f64 / frames,
        s.read_backs_made as f64 / s.seconds.max(1.0),
        s.read_backs_reused as f64 / frames,
        s.read_back_spares,
        s.read_back_spare_bytes as f64 / 1e6,
        ms(s.preparing_us * 1000),
        stage_text,
        front_text(&fronts, frames),
        ms(refresh(Path::RefreshWatched, f::ASK_NS)),
        ms(refresh(Path::RefreshGuarded, f::ASK_NS)),
        hot,
        folds,
        once,
    );
    // (The audits' counts of misses, which `VICTORY_UNDER_PARTS=1` and
    // `VICTORY_GUARD_DIFF` need at 0.)
    #[cfg(windows)]
    {
        crate::shadow::under_parts_line(frames);
        crate::shadow::guard_diff_line(frames);
        crate::land::check_line(frames);
        crate::land::mask_line(frames);
    }
    if level() < 2 {
        return;
    }
    for &p in &Path::ALL {
        let c = &paths[p as usize];
        if c.iter().all(|&n| n == 0) {
            continue;
        }
        tracing::info!(
            "xfer per frame, {} ({}): {:.0} calls, {:.0} ranges, {:.2} MB considered, {:.2} MB scanned, {:.2} MB copied, {:.2} MB skipped, \
             {:.0} pages of 4 KiB, {:.2} ms CPU ({:.2} of it asking the watch or guards), {:.2} ms waiting",
            p.name(),
            if p.up() { "up" } else { "down" },
            c[f::CALLS] as f64 / frames,
            c[f::RANGES] as f64 / frames,
            mb(c[f::CONSIDERED]),
            mb(c[f::SCANNED]),
            mb(c[f::COPIED]),
            mb(c[f::SKIPPED]),
            c[f::PAGES] as f64 / frames,
            ms(c[f::NS]),
            ms(c[f::ASK_NS]),
            ms(c[f::WAIT_NS]),
        );
    }
    for (why, w) in Why::ALL.iter().zip(&whys) {
        if w[0] > 0 {
            tracing::info!("xfer per frame, copied for want of better ({}): {:.1} times, {:.2} MB", why.name(), w[0] as f64 / frames, mb(w[1]));
        }
    }
    #[cfg(windows)]
    {
        let u = crate::upload::stats();
        tracing::info!(
            "xfer: upload arenas (VICTORY_UPLOAD_LOW): {} arenas, {} MB reserved and committed, {} MB handed out (at most {} MB), {} MB free \
             inside them, the largest free run {} KB; kept for the process (the directory of memory by address holds their copies)",
            u.arenas,
            u.reserved >> 20,
            u.taken >> 20,
            u.most >> 20,
            u.reserved.saturating_sub(u.taken) >> 20,
            u.largest_free >> 10,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_level_is_compact_unless_asked() {
        assert_eq!(parse_level(None), 1);
        assert_eq!(parse_level(Some("1")), 1);
        assert_eq!(parse_level(Some("0")), 0);
        assert_eq!(parse_level(Some("off")), 0);
        assert_eq!(parse_level(Some("2")), 2);
        assert_eq!(parse_level(Some(" verbose ")), 2);
        assert_eq!(parse_level(Some("x")), 1);
    }

    #[test]
    fn the_hottest_are_by_time_then_bytes() {
        let mut paths = [[0u64; f::COUNT]; Path::COUNT];
        paths[Path::Land as usize][f::NS] = 5_000_000;
        paths[Path::RefreshWatched as usize][f::NS] = 9_000_000;
        paths[Path::CardUp as usize][f::COPIED] = 1_000_000;
        paths[Path::Fill as usize][f::NS] = 1_000_000;
        let hot = hottest(&paths, 1.0, 3);
        assert_eq!(hot.iter().map(|h| h.0).collect::<Vec<_>>(), [Path::RefreshWatched, Path::Land, Path::Fill]);
        assert!((hot[0].1 - 9.0).abs() < 1e-9);
    }

    #[test]
    fn samples_fold_into_their_paths() {
        let mut paths = [[0u64; f::COUNT]; Path::COUNT];
        let s = Second { land_pages: 10, land_new_pages: 4, land_dwords: 100, land_us: 3, card_compared: 5, card_fetched: 2, ..Second::default() };
        fold(&mut paths, &s);
        let land = paths[Path::Land as usize];
        assert_eq!(land[f::SCANNED], 40960);
        assert_eq!(land[f::SKIPPED], 6 * 4096);
        assert_eq!(land[f::COPIED], 400);
        assert_eq!(land[f::NS], 3000);
        let fetch = paths[Path::Fetch as usize];
        assert_eq!(fetch[f::CONSIDERED], 5 << 16);
        assert_eq!(fetch[f::SKIPPED], 3 << 16);
    }

    #[test]
    fn a_refresh_counts_what_it_left() {
        let before = PATHS[Path::RefreshGuarded as usize].0[f::SKIPPED].load(Relaxed);
        refreshed(Path::RefreshGuarded, 65536, 4096, 1);
        let after = PATHS[Path::RefreshGuarded as usize].0[f::SKIPPED].load(Relaxed);
        assert_eq!(after - before, 61440);
    }

    #[test]
    fn the_front_is_said_part_by_part() {
        let mut fronts = vec![0u64; FrontPart::ALL.len() + 5];
        fronts[FrontPart::Refresh as usize] = 6_000_000;
        fronts[front::SPANS] = 300;
        let text = front_text(&fronts, 2.0);
        assert!(text.contains("refreshes and textures 3.0"), "{text}");
        assert!(text.contains("150 spans"), "{text}");
    }

    #[test]
    fn every_path_is_listed_once() {
        for (i, p) in Path::ALL.iter().enumerate() {
            assert_eq!(*p as usize, i);
        }
        for (i, s) in Stage::ALL.iter().enumerate() {
            assert_eq!(*s as usize, i);
        }
        for (i, w) in Why::ALL.iter().enumerate() {
            assert_eq!(*w as usize, i);
        }
        for (i, p) in FrontPart::ALL.iter().enumerate() {
            assert_eq!(*p as usize, i);
        }
    }
}
