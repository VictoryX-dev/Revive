//! Split a large immediate title submission at dependency-closed list
//! boundaries so the GPU can run one group while the CPU prepares the next.
//! Each group uses the normal late flight path. The title queue and host
//! submission locks keep the groups ordered across concurrent calls.
//!
//! Ported from `iceboerg00/larp-amd` (`crates/larp-gpu/src/host/sendprep.rs`,
//! GPL-3.0-or-later).
//!
//! A cut must keep unknown title writes and setup syncs in the first group.
//! Later preparations must neither change what an earlier preparation
//! reads nor consume writes produced by an earlier group's flight. Duplicate
//! title lists use the original batch so they share their detached recording.
//!
//! `REVIVE_SEND_AS_PREPARED` defaults to live. Set it to `0` or `off` to
//! disable splitting, or `report` to time proposed cuts in a single
//! submission. `REVIVE_SEND_AS_PREPARED_PARTS` allows two or three groups.
//! The default three target a quarter, a quarter and a half of the batch's
//! preparation weight (two groups on <=12T frame CPUs).
//! With work still on the same queue, automatic scheduling uses at most
//! two groups. An explicit parts setting overrides this soft limit.
//!
//! `REVIVE_SEND_AS_PREPARED_MAX_INFLIGHT` (default 2) sends a call whole,
//! exactly as with splitting off, while that many fence values or more are
//! still outstanding on its host queue: the card has work queued, so an early
//! group gains nothing and its extra `ExecuteCommandLists` boundary costs card
//! time. `0` splits whatever the queue depth. The in-flight gate and the 512
//! weight default up to 16 frame threads are ported from `skuza-oss/vodka`
//! (`crates/larp-gpu/src/host/sendprep.rs`, GPL-3.0-or-later).
//!
//! `REVIVE_SEND_AS_PREPARED_REFILL` (default off; `1` is 24 lists,
//! another number that many) opens that gate again for a queue about to run
//! dry. The gate counts fence values, and a value may stand for one list of
//! ours or none. For [`REFILL_FRAMES`] frames after a call found its queue
//! dry, or a call sent whole outlasted what the queue held, a call is also
//! split with at most that many lists outstanding. The cuts, their checks
//! and the order of the sends are those of any other split.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{
    AtomicU64,
    Ordering::{Acquire, Relaxed},
};
use std::sync::{Mutex, MutexGuard, OnceLock, TryLockError};
use std::time::Instant;

use crate::object::This;

const OFF: u8 = 0;
const REPORT: u8 = 1;
const LIVE: u8 = 2;

/// Default minimum preparation weight for splitting given the effective frame
/// logical thread count (`<=16T` uses 512 to avoid over-splitting into 10-12
/// submissions a frame; `>16T` uses 256). Ported from `skuza-oss/vodka`
/// (GPL-3.0-or-later).
fn default_min_weight_for(frame_threads: usize) -> u64 {
    if frame_threads <= 16 { 512 } else { 256 }
}

/// `REVIVE_SEND_AS_PREPARED_MAX_INFLIGHT`: at this many outstanding
/// fence values on the host queue, or more, a call is sent whole (default 2;
/// `0` turns the gate off).
fn split_max_inflight() -> u64 {
    static MAX: OnceLock<u64> = OnceLock::new();
    *MAX.get_or_init(|| {
        parse_max_inflight(
            std::env::var("REVIVE_SEND_AS_PREPARED_MAX_INFLIGHT")
                .ok()
                .as_deref(),
        )
    })
}

/// The gate's value from the switch's text: a whole number (`off` is 0),
/// else 2.
fn parse_max_inflight(value: Option<&str>) -> u64 {
    match value.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("off") => 0,
        v => v.and_then(|v| v.parse().ok()).unwrap_or(2),
    }
}

/// Outstanding fence values on this queue, or None to send the call whole.
/// One submission can signal more than once. This snapshot only chooses
/// a scheduling policy. Every cut must still pass the dependency checks.
/// Based on the gate from `skuza-oss/vodka` (GPL-3.0-or-later).
fn split_depth(sent: u64, max_inflight: u64, completed: impl FnOnce() -> u64) -> Option<u64> {
    if sent == 0 {
        return Some(0);
    }
    let depth = sent.saturating_sub(completed());
    (max_inflight == 0 || depth < max_inflight).then_some(depth)
}

/// `REVIVE_SEND_AS_PREPARED_REFILL`'s lists when it is only turned on.
const REFILL_LISTS: u64 = 24;

/// How long a dry queue keeps the refill gate open. Card idle time comes in
/// runs of frames: on the measured route eight frames reach most of it and
/// leave about three frames in four as they were.
const REFILL_FRAMES: u64 = 8;

/// Outstanding lists at which a call may still refill a queue that lately ran
/// dry; 0 with the switch off.
fn refill_lists() -> u64 {
    static LISTS: OnceLock<u64> = OnceLock::new();
    *LISTS.get_or_init(|| {
        parse_refill(
            std::env::var("REVIVE_SEND_AS_PREPARED_REFILL")
                .ok()
                .as_deref(),
        )
    })
}

/// Unset, `0`, `off` and anything unknown are off.
fn parse_refill(value: Option<&str>) -> u64 {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => REFILL_LISTS,
        v => v.and_then(|v| v.parse().ok()).unwrap_or(0),
    }
}

const MARKS: usize = 64;

/// The title-path lists sent to a host queue, and how many had been sent at
/// each of its latest fence values. Written under the submission lock, read
/// without it. A torn look only chooses a scheduling policy.
struct Backlog {
    sent: AtomicU64,
    marks: [AtomicU64; MARKS],
}

impl Backlog {
    const fn new() -> Self {
        Self {
            sent: AtomicU64::new(0),
            marks: [const { AtomicU64::new(0) }; MARKS],
        }
    }

    fn queued(&self, lists: usize) {
        self.sent.fetch_add(lists as u64, Relaxed);
    }

    fn marked(&self, value: u64) {
        self.marks[value as usize % MARKS].store(self.sent.load(Relaxed), Relaxed);
    }

    /// The lists between two fence values. None if the marks do not reach
    /// back that far. A submission the card is part way through counts whole.
    fn outstanding(&self, sent: u64, completed: u64) -> Option<u64> {
        let depth = sent.saturating_sub(completed);
        if depth == 0 {
            return Some(0);
        }
        let at = |value: u64| self.marks[value as usize % MARKS].load(Relaxed);
        (depth < MARKS as u64).then(|| at(sent).saturating_sub(at(completed)))
    }
}

static BACKLOG: [Backlog; 2] = [const { Backlog::new() }; 2];

/// Per host queue, one above the last frame it was seen dry; 0 for never.
static DRY: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn ran_dry(queue: usize) {
    DRY[queue].store(crate::frame::current() + 1, Relaxed);
}

/// Whether a call the depth gate would send whole refills its queue instead.
fn refills(limit: u64, dry: u64, frame: u64, lists: impl FnOnce() -> Option<u64>) -> bool {
    limit != 0
        && dry != 0
        && (frame + 1).saturating_sub(dry) <= REFILL_FRAMES
        && lists().is_some_and(|lists| lists <= limit)
}

/// `Host::send_groups`: `lists` went to the queue, under the submission lock.
pub(super) fn queued(queue: usize, lists: usize) {
    if refill_lists() != 0 {
        BACKLOG[queue].queued(lists);
    }
}

/// `Host::signal`: `value` is signalled behind everything queued so far.
/// Called before the value is published.
pub(super) fn marked(queue: usize, value: u64) {
    if refill_lists() != 0 {
        BACKLOG[queue].marked(value);
    }
}

/// The submission lock, the wait for it counted if another thread has it.
pub(super) fn lock(submitted: &Mutex<[u64; 2]>) -> MutexGuard<'_, [u64; 2]> {
    match submitted.try_lock() {
        Ok(held) => return held,
        Err(TryLockError::Poisoned(e)) => return e.into_inner(),
        Err(TryLockError::WouldBlock) => {}
    }
    let waiting = Instant::now();
    let held = submitted.lock().unwrap_or_else(|e| e.into_inner());
    add(LOCK_WAITS, 1);
    add(LOCK_US, waiting.elapsed().as_micros() as u64);
    held
}

/// Default maximum groups given the effective frame logical thread count
/// (`<=12T` uses 2 to limit extra `ExecuteCommandLists` overhead; `>12T` uses 3).
fn default_parts_for(frame_threads: usize) -> usize {
    if frame_threads <= 12 { 2 } else { 3 }
}

/// A call below this weight (steps and 64 KiB units of bytes) is not split.
/// Defaults to 512 on <=16T CPUs to avoid over-splitting into 10-12 submits/frame,
/// and 256 on larger CPUs (`REVIVE_SEND_AS_PREPARED_MIN_WEIGHT`).
fn min_weight() -> u64 {
    static MIN: OnceLock<u64> = OnceLock::new();
    *MIN.get_or_init(|| {
        std::env::var("REVIVE_SEND_AS_PREPARED_MIN_WEIGHT")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or_else(|| default_min_weight_for(super::effective_frame_threads()))
    })
}

/// Boundaries looked at and found not closed, at most, in one call.
const MAX_TRIES: usize = 4;

/// The switch's value, read once.
fn mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        let m = match std::env::var("REVIVE_SEND_AS_PREPARED")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "0" | "off" => OFF,
            "report" => REPORT,
            _ => LIVE,
        };
        if m != OFF {
            FIRST_FRAME.store(crate::frame::current(), Relaxed);
            tracing::info!(
                mode = name(m),
                parts = parts().limit,
                adaptive = parts().adaptive,
                min_weight = min_weight(),
                max_inflight = split_max_inflight(),
                "send as prepared: {}",
                if m == REPORT {
                    "groups planned and timed, behaviour unchanged"
                } else {
                    "each group of a submission goes to the queue once prepared"
                }
            );
        }
        m
    })
}

fn name(m: u8) -> &'static str {
    match m {
        REPORT => "report",
        LIVE => "1",
        _ => "off",
    }
}

/// `REVIVE_SEND_AS_PREPARED_PARTS`: the most groups a call is split into.
/// Defaults to 2 on <=12T CPUs (cuts extra ExecuteCommandLists overhead while
/// still overlapping GPU work) and 3 on >12T CPUs.
struct Parts {
    limit: usize,
    adaptive: bool,
}

impl Parts {
    fn for_depth(&self, depth: u64) -> usize {
        if self.adaptive && depth != 0 {
            2
        } else {
            self.limit
        }
    }
}

fn parts() -> &'static Parts {
    static PARTS: OnceLock<Parts> = OnceLock::new();
    PARTS.get_or_init(|| {
        let configured = std::env::var("REVIVE_SEND_AS_PREPARED_PARTS")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok());
        let limit = configured
            .unwrap_or_else(|| default_parts_for(super::effective_frame_threads()))
            .clamp(2, 3);
        Parts {
            limit,
            adaptive: configured.is_none() && limit > 2,
        }
    })
}

// The counters, since the start.
const CALLS: usize = 0;
const SMALL: usize = 1;
const SPLIT: usize = 2;
const GROUPS: usize = 3;
const EARLY: usize = 4;
const ADVANCE_US: usize = 5;
const SUBMITS: usize = 6;
const OUTSIDE_US: usize = 7;
const PLAN_US: usize = 8;
// Cut-offs: a boundary where a cut was due and could not be made, by the
// first reason found (in this order).
const CUT_TWICE: usize = 9;
const CUT_RUN: usize = 10;
const CUT_TITLE_WRITE: usize = 11;
const CUT_READ_REFRESH: usize = 12;
const CUT_READ_FILL: usize = 13;
const CUT_READ_HOST: usize = 14;
const CUT_READ_COPY: usize = 15;
const MISSED: usize = 16;
const LATER_BLOCKED: usize = 17;
const UNMATCHED: usize = 18;
const ORDER_BAD: usize = 19;
const DEP_UNSENT: usize = 20;
/// Calls sent whole because the host queue already had enough in flight.
const BUSY: usize = 21;
/// Heavy calls planned with two groups instead of three while already busy.
const LIMITED: usize = 22;
/// Calls split only because the queue lately ran dry and holds few lists.
const REFILLED: usize = 23;
/// Busy calls sent whole whose queue had run dry when they were ready.
const DRAINED: usize = 24;
/// Submissions that found the submission lock taken, and how long they stood.
const LOCK_WAITS: usize = 25;
const LOCK_US: usize = 26;
const N: usize = 27;

static TOTAL: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];
static FIRST_FRAME: AtomicU64 = AtomicU64::new(0);

fn add(i: usize, n: u64) {
    TOTAL[i].fetch_add(n, Relaxed);
}

/// Says a must-be-zero event, the first few times.
fn said(counter: &str, what: std::fmt::Arguments) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Relaxed) < 40 {
        tracing::warn!(
            "send as prepared (REVIVE_SEND_AS_PREPARED={}): {counter}: {what}",
            name(mode())
        );
    }
}

fn reason_name(r: usize) -> &'static str {
    match r {
        CUT_TWICE => "a list named twice",
        CUT_RUN => {
            "a later list may write unknown title memory or order the submission across queues"
        }
        CUT_TITLE_WRITE => "a later preparation writes what an earlier list reads",
        CUT_READ_REFRESH => {
            "a later refresh of another copy over what an earlier list's shaders write"
        }
        CUT_READ_FILL => "a later fill reads what an earlier list writes",
        CUT_READ_HOST => "a later read on the CPU of what an earlier list writes",
        CUT_READ_COPY => "a later title buffer copy touches what an earlier list writes",
        _ => "?",
    }
}

// Read kinds of a list's steps.
const K_REFRESH: u8 = 0;
const K_FILL: u8 = 1;
const K_HOST: u8 = 2;
const K_COPY: u8 = 3;

/// What a title list's host lists do at submission, as the checks need it.
#[derive(Default)]
struct Summary {
    weight: u64,
    /// A step that may write title memory anywhere.
    run: bool,
    /// What its steps read: (copy for a refresh, else 0; from; to; kind).
    reads: Vec<(usize, usize, usize, u8)>,
    /// What it writes for later preparation to see: shaders' declared
    /// writes, read-backs, card copies (owner, from, to; owner 0 matches
    /// every copy).
    writes: Vec<(usize, usize, usize)>,
    /// Title memory its buffer copies write (from, to).
    title_writes: Vec<(usize, usize)>,
}

/// The summary of `hosts` (one title list's host lists). With `line` (the
/// flights' writes in the air, joined, and by copy), what planning may take
/// to the card is counted among the writes: copies that meet the flights'
/// writes, and the bytes other copies' flights write under a refresh (a
/// refresh followed by card copies closes them as that copy's writes).
fn summary(
    hosts: &[&super::HostList],
    line: Option<(&[(usize, usize)], &[(usize, usize, usize)])>,
) -> Summary {
    use super::Step;
    let mut s = Summary::default();
    for h in hosts {
        let d = h.deferred();
        s.weight += 1;
        for step in &d.copies {
            s.weight += 1;
            match step {
                &Step::Copy(dst, src, len, _) => {
                    s.weight += (len >> 16) as u64;
                    s.reads.push((0, src, src + len, K_COPY));
                    s.reads.push((0, dst, dst + len, K_COPY));
                    s.title_writes.push((dst, dst + len));
                    // A copy may move to the card when it meets a flight.
                    s.writes.push((0, dst, dst + len));
                }
                &Step::Fill(_, src, len, _) => {
                    s.weight += (len >> 16) as u64;
                    s.reads.push((0, src, src + len, K_FILL));
                }
                &Step::HostRead(src, len, _) => s.reads.push((0, src, src + len, K_HOST)),
                Step::Refresh(copy, address, len, _) | Step::Exact(copy, address, len, _) => {
                    let (from, to) = (*address, *address + *len);
                    let mine = std::sync::Arc::as_ptr(copy) as usize;
                    s.reads.push((mine, from, to, K_REFRESH));
                    if matches!(step, Step::Refresh(..))
                        && let Some((w, by)) = line
                        && super::touches_other(w, by, mine, from, to)
                    {
                        // This may update a GPU-visible copy during
                        // preparation, ahead of every list in the group.
                        s.title_writes.push((from, to));
                        for &(o, a, b) in by
                            .iter()
                            .filter(|&&(o, a, b)| o != mine && a < to && from < b)
                        {
                            s.writes.push((o, a.max(from), b.min(to)));
                        }
                    }
                }
                Step::GpuWrite(copy, address, len) => {
                    s.writes.push((
                        std::sync::Arc::as_ptr(copy) as usize,
                        *address,
                        *address + *len,
                    ));
                }
                Step::Run(_) => s.run = true,
                Step::Host(_) => {}
            }
        }
        s.writes.extend(
            d.writes
                .iter()
                .map(|&(at, _, len)| (0, at, at.saturating_add(len))),
        );
        for &(_, at, [row, rows, pitch]) in d.backs.iter() {
            if row > 0 && rows > 0 {
                let span = rows
                    .saturating_sub(1)
                    .saturating_mul(pitch)
                    .saturating_add(row);
                s.writes.push((0, at, at.saturating_add(span)));
            }
        }
    }
    s
}

/// The prefix's writes and reads, joined, for the checks of what follows.
#[derive(Default)]
struct Prefix {
    written: Vec<(usize, usize)>,
    by_copy: Vec<(usize, usize, usize)>,
    read: Vec<(usize, usize)>,
}

impl Prefix {
    fn take(&mut self, summaries: &[Summary]) {
        let writes = || summaries.iter().flat_map(|s| s.writes.iter().copied());
        super::join_ranges(&mut self.written, writes().map(|(_, a, b)| (a, b)));
        super::join_copy_ranges(&mut self.by_copy, writes());
        super::join_ranges(
            &mut self.read,
            summaries
                .iter()
                .flat_map(|s| s.reads.iter().map(|&(_, a, b, _)| (a, b))),
        );
    }
}

/// Whether `copy`'s refresh of `[from, to)` meets a write of another copy
/// (owner 0, a read-back or a card copy of unknown copy, is another to every
/// copy: a copy is never at address 0).
fn meets_other(p: &Prefix, copy: usize, from: usize, to: usize) -> bool {
    super::touches_other(&p.written, &p.by_copy, copy, from, to)
}

/// Why `rest` is not closed against the prefix `p`, if it is not.
fn rest_reason(p: &Prefix, rest: &[Summary]) -> Option<usize> {
    if rest.iter().any(|s| s.run) {
        return Some(CUT_RUN);
    }
    if rest
        .iter()
        .flat_map(|s| s.title_writes.iter())
        .any(|&(a, b)| super::touches(&p.read, a, b))
    {
        return Some(CUT_TITLE_WRITE);
    }
    if p.written.is_empty() {
        return None;
    }
    for s in rest {
        for &(copy, a, b, kind) in &s.reads {
            let hit = match kind {
                K_REFRESH => meets_other(p, copy, a, b),
                _ => super::touches(&p.written, a, b),
            };
            if hit {
                return Some(match kind {
                    K_REFRESH => CUT_READ_REFRESH,
                    K_FILL => CUT_READ_FILL,
                    K_HOST => CUT_READ_HOST,
                    _ => CUT_READ_COPY,
                });
            }
        }
    }
    None
}

/// The groups of a call: title-list boundaries `[0, .., n]`, and per title
/// list its host lists' count.
struct Plan {
    bounds: Vec<usize>,
    hosts: Vec<usize>,
    summaries: Vec<Summary>,
}

/// Allocation-free threshold check. Each visited title recording is locked
/// once to read its parts' atomic weights. Without a batch aggregate a light
/// multi-list call must visit every part (the last alone can tip it over).
/// This runs after the constant-time count and depth gates so
/// small submissions (~85%+ of calls, or ~100% under `FEED_DIRECT=1`) skip
/// `FastSet`, `line()` locking/cloning, per-list `Vec` allocations, and
/// `deferred()` mutex locks completely.
fn quick_weight(lists: &[This], threshold: u64) -> u64 {
    let mut total = 0u64;
    for &l in lists {
        let keep_going = crate::list::for_each_host_list(l, |h| {
            total += h.prep_weight();
            total < threshold
        });
        if !keep_going {
            return total;
        }
    }
    total
}

/// Plans the cuts of `lists` (the call's lists that run at once).
#[cfg(test)]
fn plan(lists: &[This]) -> Plan {
    plan_with(lists, min_weight(), parts().limit)
}

fn plan_with(lists: &[This], threshold: u64, group_limit: usize) -> Plan {
    let n = lists.len();
    let mut seen = super::FastSet::<This>::default();
    if lists
        .iter()
        .copied()
        .filter(|list| !list.is_null())
        .any(|list| !seen.insert(list))
    {
        add(CUT_TWICE, 1);
        return Plan {
            bounds: vec![0, n],
            hosts: Vec::new(),
            summaries: Vec::new(),
        };
    }
    // Pin exactly the same recordings as host_lists_of in one flat buffer.
    // Release every recording lock before inspecting deferred work.
    let mut hosts = Vec::with_capacity(n);
    let mut counts = Vec::with_capacity(n);
    let mut setup = Vec::with_capacity(n);
    for &list in lists {
        let start = hosts.len();
        setup.push(crate::list::append_host_lists(list, &mut hosts));
        counts.push(hosts.len() - start);
    }
    let (written, by_copy) = {
        let line = super::line();
        (line.written.clone(), line.by_copy.clone())
    };
    let mut rest = hosts.as_slice();
    let mut sums = Vec::with_capacity(n);
    for (&count, sync) in counts.iter().zip(setup) {
        let (batch, tail) = rest.split_at(count);
        let mut sum = summary(batch, Some((&written, &by_copy)));
        // Setup orders the entire submission behind work on the other queue.
        sum.run |= sync;
        sums.push(sum);
        rest = tail;
    }
    let bounds = cut_bounds_with(&sums, group_limit, threshold);
    Plan {
        bounds,
        hosts: counts,
        summaries: sums,
    }
}

#[cfg(test)]
fn cut_bounds(sums: &[Summary], groups: usize) -> Vec<usize> {
    cut_bounds_with(sums, groups, 256)
}

fn cut_bounds_with(sums: &[Summary], groups: usize, threshold: u64) -> Vec<usize> {
    let n = sums.len();
    let total: u64 = sums.iter().map(|s| s.weight).sum();
    if total < threshold {
        add(SMALL, 1);
        return vec![0, n];
    }
    let targets: Vec<u64> = (1..groups).map(|k| total >> (groups - k)).collect();
    let mut bounds = vec![0];
    let mut t = 0;
    let mut weight = 0u64;
    let mut prefix = Prefix::default();
    let mut covered = 0;
    let mut tries = 0;
    for j in 1..n {
        weight += sums[j - 1].weight;
        if t >= targets.len() {
            break;
        }
        if weight < targets[t] {
            continue;
        }
        prefix.take(&sums[covered..j]);
        covered = j;
        match rest_reason(&prefix, &sums[j..]) {
            None => {
                bounds.push(j);
                while t < targets.len() && weight >= targets[t] {
                    t += 1;
                }
            }
            Some(why) => {
                add(why, 1);
                // Each look scans what follows: a few, then the rest goes
                // as one group.
                tries += 1;
                if tries >= MAX_TRIES {
                    break;
                }
            }
        }
    }
    add(MISSED, (targets.len() - t) as u64);
    bounds.push(n);
    bounds
}

/// The call this thread is sending, for the hooks in `Host::submit`.
struct Call {
    mode: u8,
    bounds: Vec<usize>,
    summaries: Vec<Summary>,
    /// Report: where each group's runs end in the one submission.
    run_ends: Vec<usize>,
    /// Live: the group being submitted.
    group: usize,
    /// The last group sent, and the fence value behind it.
    last_sent: Option<(usize, u64)>,
    /// Live: when each group was sent.
    sends: Vec<Instant>,
    /// The submission under way: its start, and each run's preparation's end.
    begun: Option<Instant>,
    prepared: Vec<Instant>,
}

thread_local! {
    static CALL: RefCell<Option<Call>> = const { RefCell::new(None) };
    /// A busy call about to be sent whole: its host queue, and that queue's
    /// last fence value when the call began.
    static WHOLE: Cell<Option<(usize, u64)>> = const { Cell::new(None) };
}

/// Clears this thread's call when the send is over, however it ends.
struct Clear;
impl Drop for Clear {
    fn drop(&mut self) {
        CALL.with(|c| *c.borrow_mut() = None);
    }
}

/// From `crate::queue`'s `submit_cut`, for the lists of a call that run at
/// once, sent ahead ([`super::late`]): `false` with the switch off (the
/// caller sends them as before), else they are sent here.
pub(crate) fn execute(host: &super::Host, lists: &[This], queue: usize) -> bool {
    let m = mode();
    if m == OFF {
        return false;
    }
    line_due();
    WHOLE.set(None);
    add(CALLS, 1);
    if lists.len() < 2 {
        add(SMALL, 1);
        return false;
    }
    let sent = host.signalled[queue].load(Acquire);
    let mut completed = 0;
    let gate = split_depth(sent, split_max_inflight(), || {
        // SAFETY: a plain query of the live host queue's fence.
        completed = unsafe { host.fences[queue].GetCompletedValue() };
        completed
    });
    // No recording locks, weight walk or backlog reads on the usual busy path.
    let refill = gate.is_none()
        && refill_lists() != 0
        && refills(
            refill_lists(),
            DRY[queue].load(Relaxed),
            crate::frame::current(),
            || BACKLOG[queue].outstanding(sent, completed),
        );
    let depth = match gate {
        Some(depth) => {
            if depth == 0 {
                ran_dry(queue);
            }
            depth
        }
        None if refill => sent.saturating_sub(completed),
        None => {
            // Sent whole by the caller, as with the switch off.
            add(BUSY, 1);
            WHOLE.set(Some((queue, sent)));
            return false;
        }
    };
    let threshold = min_weight();
    if quick_weight(lists, threshold) < threshold {
        add(SMALL, 1);
        return false;
    }
    // Run incremental staged-descriptor sweep once outside `host.submitted`.
    crate::submitzones::to(crate::submitzones::Place::Sweep);
    super::sweep_staged_outside_lock();
    let planning = Instant::now();
    let mut submitted = Some(lock(&host.submitted));
    let limit = parts().for_depth(depth);
    if limit < parts().limit {
        add(LIMITED, 1);
    }
    let plan = plan_with(lists, threshold, limit);
    add(PLAN_US, planning.elapsed().as_micros() as u64);
    let groups = plan.bounds.len() - 1;
    if groups == 1 {
        return false;
    }
    if refill {
        add(REFILLED, 1);
    }
    let _clear = Clear;
    if m == REPORT {
        let (taken, order) = crate::list::detach(lists);
        let mut run_ends = Vec::with_capacity(groups);
        let mut at = 0;
        for g in 0..groups {
            at += plan.hosts[plan.bounds[g]..plan.bounds[g + 1]]
                .iter()
                .sum::<usize>();
            run_ends.push(at);
        }
        if at == order.len() && order.iter().enumerate().all(|(i, &o)| i == o) {
            CALL.with(|c| {
                *c.borrow_mut() = Some(Call {
                    mode: m,
                    bounds: plan.bounds,
                    summaries: Vec::new(),
                    run_ends,
                    group: 0,
                    last_sent: None,
                    sends: Vec::new(),
                    begun: None,
                    prepared: Vec::new(),
                })
            });
        } else {
            add(UNMATCHED, 1);
        }
        drop(host.execute_late_group(taken, order, queue, [0; 2], submitted));
        return true;
    }
    CALL.with(|c| {
        *c.borrow_mut() = Some(Call {
            mode: m,
            bounds: plan.bounds.clone(),
            summaries: plan.summaries,
            run_ends: Vec::new(),
            group: 0,
            last_sent: None,
            sends: Vec::new(),
            begun: None,
            prepared: Vec::new(),
        })
    });
    for g in 0..groups {
        CALL.with(|c| {
            if let Some(call) = c.borrow_mut().as_mut() {
                call.group = g;
            }
        });
        let (taken, order) = crate::list::detach(&lists[plan.bounds[g]..plan.bounds[g + 1]]);
        submitted = host.execute_late_group(taken, order, queue, [0; 2], submitted);
    }
    drop(submitted);
    let sends = CALL
        .with(|c| {
            c.borrow_mut()
                .as_mut()
                .map(|call| std::mem::take(&mut call.sends))
        })
        .unwrap_or_default();
    add(GROUPS, sends.len() as u64);
    if sends.len() > 1 {
        add(SPLIT, 1);
        add(EARLY, (sends.len() - 1) as u64);
        let last = sends[sends.len() - 1];
        let advance: u64 = sends[..sends.len() - 1]
            .iter()
            .map(|&t| last.duration_since(t).as_micros() as u64)
            .sum();
        add(ADVANCE_US, advance);
    }
    true
}

/// `Host::submit`, on entry.
pub(super) fn begin() {
    if mode() == OFF {
        return;
    }
    CALL.with(|c| {
        if let Some(call) = c.borrow_mut().as_mut() {
            call.begun = Some(Instant::now());
            call.prepared.clear();
        }
    });
}

/// `Host::submit`: a run's steps have run.
pub(super) fn prepared(index: usize, runs: usize) {
    // Live measurements use only the two endpoints. Report mode also needs
    // the intermediate timestamps at each hypothetical cut.
    let m = mode();
    if m == OFF || (index != 0 && index + 1 != runs && m != REPORT) {
        return;
    }
    CALL.with(|c| {
        if let Some(call) = c.borrow_mut().as_mut() {
            call.prepared.push(Instant::now());
        }
    });
}

/// `Host::submit`: the submission's preparing waits for flights or settles
/// them (a read of what they write, a step that may write title memory, a
/// stale refresh under their writes, a fill's wait, the card's compare
/// results low). Counted for the later groups of a split call: the cost the
/// checks did not foresee.
pub(super) fn blocked() {
    if mode() != LIVE {
        return;
    }
    CALL.with(|c| {
        if let Some(call) = c.borrow().as_ref()
            && call.group > 0
        {
            add(LATER_BLOCKED, 1);
        }
    });
}

/// `Host::submit`: a title submission is prepared and goes to `queue` now. If
/// it is a call the depth gate sent whole and the queue has meanwhile finished
/// all it held, the card stood still for the rest of the preparing.
pub(super) fn sending(host: &super::Host, queue: usize) {
    let Some((on, sent)) = WHOLE.take() else {
        return;
    };
    // SAFETY: a plain query of the live host queue's fence.
    if on == queue && unsafe { host.fences[queue].GetCompletedValue() } >= sent {
        add(DRAINED, 1);
        ran_dry(queue);
    }
}

/// `Host::submit`: the group was sent with its fence signalled behind it.
pub(super) fn sent(sent: &super::Sent, runs: usize) {
    if mode() == OFF {
        return;
    }
    let super::Sent {
        queue,
        fence,
        back,
        backs,
        closed,
        ..
    } = sent;
    CALL.with(|c| {
        let mut c = c.borrow_mut();
        let Some(call) = c.as_mut() else { return };
        let now = Instant::now();
        if let Some(begun) = call.begun.take() {
            let outside = match (call.prepared.first(), call.prepared.last()) {
                (Some(&first), Some(&last)) => first.duration_since(begun) + now.duration_since(last),
                _ => now.duration_since(begun),
            };
            add(SUBMITS, 1);
            add(OUTSIDE_US, outside.as_micros() as u64);
        }
        if call.mode == REPORT {
            let groups = call.run_ends.len();
            add(GROUPS, groups as u64);
            if groups > 1 {
                add(SPLIT, 1);
                add(EARLY, (groups - 1) as u64);
            }
            if call.prepared.len() != runs || call.run_ends.last() != Some(&runs) {
                add(UNMATCHED, 1);
                return;
            }
            let advance: u64 = call.run_ends[..groups - 1]
                .iter()
                .filter(|&&end| end > 0)
                .map(|&end| now.duration_since(call.prepared[end - 1]).as_micros() as u64)
                .sum();
            add(ADVANCE_US, advance);
            return;
        }
        // Live: in order, above the group before.
        let g = call.group;
        if let Some((before, value)) = call.last_sent
            && (g <= before || *fence <= value)
        {
            add(ORDER_BAD, 1);
            said(
                "order_violations",
                format_args!(
                    "group {g} sent after group {before} (fence {fence} after {value}) on host queue {queue}"
                ),
            );
        }
        call.last_sent = Some((g, *fence));
        call.sends.push(now);
        let end = call.bounds[g + 1];
        let rest = &call.summaries[end..];
        if rest.is_empty() {
            return;
        }
        // Check against this group's actual write ranges, including
        // the card copies that preparation added.
        let mut p = Prefix::default();
        p.take(&call.summaries[call.bounds[g]..end]);
        let more: Vec<(usize, usize, usize)> = back
            .iter()
            .flat_map(|(s, r)| {
                let o = std::sync::Arc::as_ptr(s) as usize;
                r.iter().map(move |&(a, b)| (o, a, b))
            })
            .chain(backs.iter().map(|&(a, b)| (0, a, b)))
            .chain(super::closed_in_line(closed))
            .collect();
        super::join_ranges(&mut p.written, more.iter().map(|&(_, a, b)| (a, b)));
        super::join_copy_ranges(&mut p.by_copy, more);
        if let Some(why) = rest_reason(&p, rest) {
            add(DEP_UNSENT, 1);
            said(
                "sent_with_unsent_dependency",
                format_args!("group {g} of {}: {}", call.bounds.len() - 1, reason_name(why)),
            );
        }
        add(PLAN_US, now.elapsed().as_micros() as u64);
    });
}

/// The interval's line every 5 s; called at each call with the switch on.
fn line_due() {
    static LINE_MS: AtomicU64 = AtomicU64::new(0);
    static SHOWN: Mutex<([u64; N], u64, u64)> = Mutex::new(([0; N], 0, 0));
    let now = super::now_ms();
    let last = LINE_MS.load(Relaxed);
    if now < last + 5_000
        || LINE_MS
            .compare_exchange(last, now, Relaxed, Relaxed)
            .is_err()
    {
        return;
    }
    let total: [u64; N] = std::array::from_fn(|i| TOTAL[i].load(Relaxed));
    let frame = crate::frame::current();
    let (d, frames, secs) = {
        let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
        let d: [u64; N] = std::array::from_fn(|i| total[i].saturating_sub(shown.0[i]));
        let since = if shown.2 == 0 {
            FIRST_FRAME.load(Relaxed)
        } else {
            shown.1
        };
        let secs = (if shown.2 == 0 {
            0
        } else {
            now.saturating_sub(shown.2)
        }) as f64
            / 1e3;
        *shown = (total, frame, now.max(1));
        (d, frame.saturating_sub(since).max(1) as f64, secs)
    };
    say(&d, frames, &format!("last {secs:.0} s"));
}

fn say(d: &[u64; N], frames: f64, when: &str) {
    let per = |n: u64| n as f64 / frames;
    let ms = |us: u64| us as f64 / 1e3 / frames;
    let outside = if d[SUBMITS] == 0 {
        0.0
    } else {
        d[OUTSIDE_US] as f64 / 1e3 / d[SUBMITS] as f64
    };
    tracing::info!(
        "send as prepared (REVIVE_SEND_AS_PREPARED={}) {when}: frames={frames:.0} calls={} split_calls={} small_calls={} \
         busy_calls={} limited_to_two={} groups_per_frame={:.2} sent_early_per_frame={:.2} ms_gained_per_frame={:.2} ({}) \
         outside_steps_ms_per_submission={outside:.3} submissions={} plan_check_ms_per_frame={:.3} \
         later_groups_waited_for_flights={} unmatched={} refill_lists={} refilled_calls={} whole_calls_drained={} \
         lock_waits={} lock_wait_ms_per_frame={:.3}; cut-offs: named_twice={} run={} title_write={} read_refresh={} \
         read_fill={} read_host={} read_copy={} targets_missed={}; must be zero: order_violations={} \
         sent_with_unsent_dependency={}",
        name(mode()),
        d[CALLS],
        d[SPLIT],
        d[SMALL],
        d[BUSY],
        d[LIMITED],
        per(d[GROUPS]),
        per(d[EARLY]),
        ms(d[ADVANCE_US]),
        if mode() == REPORT {
            "upper bound: planned groups' last list prepared to the send"
        } else {
            "early groups on the queue ahead of their call's last"
        },
        d[SUBMITS],
        ms(d[PLAN_US]),
        d[LATER_BLOCKED],
        d[UNMATCHED],
        refill_lists(),
        d[REFILLED],
        d[DRAINED],
        d[LOCK_WAITS],
        ms(d[LOCK_US]),
        d[CUT_TWICE],
        d[CUT_RUN],
        d[CUT_TITLE_WRITE],
        d[CUT_READ_REFRESH],
        d[CUT_READ_FILL],
        d[CUT_READ_HOST],
        d[CUT_READ_COPY],
        d[MISSED],
        d[ORDER_BAD],
        d[DEP_UNSENT],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_heavy_batches_are_split_at_title_list_boundaries() {
        let mut lists = [63, 64, 128].map(|weight| Summary {
            weight,
            ..Summary::default()
        });
        assert_eq!(cut_bounds(&lists, 3), [0, 3]);
        lists[0].weight += 1;
        assert_eq!(cut_bounds(&lists, 3), [0, 1, 2, 3]);
        assert_eq!(cut_bounds(&lists, 2), [0, 2, 3]);
    }

    #[test]
    fn duplicate_title_lists_keep_their_single_submission() {
        // The duplicate guard returns before the title lists are inspected.
        let list: This = std::ptr::dangling();
        assert_eq!(plan(&[list, list]).bounds, [0, 2]);
    }

    #[test]
    fn rejects_a_cut_with_a_dependency_in_either_direction() {
        let mut prefix = Prefix::default();
        prefix.take(&[Summary {
            reads: vec![(1, 10, 20, K_REFRESH)],
            writes: vec![(1, 30, 40)],
            ..Summary::default()
        }]);
        assert_eq!(
            rest_reason(
                &prefix,
                &[Summary {
                    run: true,
                    ..Summary::default()
                }]
            ),
            Some(CUT_RUN)
        );
        let write = Summary {
            title_writes: vec![(19, 22)],
            ..Summary::default()
        };
        assert_eq!(rest_reason(&prefix, &[write]), Some(CUT_TITLE_WRITE));
        for (kind, reason) in [
            (K_REFRESH, CUT_READ_REFRESH),
            (K_FILL, CUT_READ_FILL),
            (K_HOST, CUT_READ_HOST),
            (K_COPY, CUT_READ_COPY),
        ] {
            let read = Summary {
                reads: vec![(2, 35, 45, kind)],
                ..Summary::default()
            };
            assert_eq!(rest_reason(&prefix, &[read]), Some(reason));
        }
        let read = Summary {
            reads: vec![(1, 35, 45, K_REFRESH), (0, 40, 50, K_HOST)],
            ..Summary::default()
        };
        assert_eq!(rest_reason(&prefix, &[read]), None);
    }

    #[test]
    fn defaults_adapt_by_frame_thread_count() {
        assert_eq!(default_min_weight_for(8), 512);
        assert_eq!(default_min_weight_for(12), 512);
        assert_eq!(default_min_weight_for(16), 512);
        assert_eq!(default_min_weight_for(24), 256);
        assert_eq!(default_parts_for(8), 2);
        assert_eq!(default_parts_for(12), 2);
        assert_eq!(default_parts_for(16), 3);
    }

    #[test]
    fn in_flight_gate_sends_whole_once_the_queue_is_deep() {
        // Gate off still reports depth to the automatic parts policy.
        assert_eq!(split_depth(100, 0, || 95), Some(5));
        assert_eq!(split_depth(0, 2, || panic!("nothing sent yet")), Some(0));
        assert_eq!(split_depth(1, 2, || 0), Some(1));
        // In flight = sent - completed.
        assert!(split_depth(10, 2, || 10).is_some());
        assert!(split_depth(10, 2, || 9).is_some());
        assert!(split_depth(10, 2, || 8).is_none());
        assert!(split_depth(10, 2, || 0).is_none());
        assert!(split_depth(10, 3, || 8).is_some());
        // A completed value read after a later signal (overtaken snapshot).
        assert!(split_depth(10, 2, || 11).is_some());
    }

    #[test]
    fn queued_work_batches_the_tail_without_crossing_setup_or_overriding_explicit_parts() {
        let auto = Parts {
            limit: 3,
            adaptive: true,
        };
        let fixed = Parts {
            limit: 3,
            adaptive: false,
        };
        let lists = [128, 128, 256].map(|weight| Summary {
            weight,
            ..Summary::default()
        });
        let plan = |parts: &Parts, done| {
            let depth = split_depth(12, 2, || done)?;
            Some(cut_bounds_with(&lists, parts.for_depth(depth), 512))
        };
        assert_eq!(plan(&auto, 12).unwrap(), [0, 1, 2, 3]);
        assert_eq!(plan(&auto, 11).unwrap(), [0, 2, 3]);
        assert_eq!(plan(&fixed, 11).unwrap(), [0, 1, 2, 3]);
        assert!(plan(&auto, 10).is_none());
        let mut setup = lists;
        setup[2].run = true;
        assert_eq!(cut_bounds_with(&setup, auto.for_depth(1), 512), [0, 3]);
    }

    #[test]
    fn in_flight_gate_switch_parses() {
        assert_eq!(parse_max_inflight(None), 2);
        assert_eq!(parse_max_inflight(Some("")), 2);
        assert_eq!(parse_max_inflight(Some("off")), 0);
        assert_eq!(parse_max_inflight(Some("many")), 2);
        assert_eq!(parse_max_inflight(Some(" 0 ")), 0);
        assert_eq!(parse_max_inflight(Some("3")), 3);
    }

    #[test]
    fn refill_switch_parses() {
        for off in [
            None,
            Some(""),
            Some("0"),
            Some("off"),
            Some("many"),
            Some("-1"),
        ] {
            assert_eq!(parse_refill(off), 0);
        }
        assert_eq!(parse_refill(Some("1")), REFILL_LISTS);
        assert_eq!(parse_refill(Some(" ON ")), REFILL_LISTS);
        assert_eq!(parse_refill(Some("40")), 40);
    }

    #[test]
    fn backlog_counts_lists_and_not_fence_values() {
        let b = Backlog::new();
        assert_eq!(b.outstanding(0, 0), Some(0));
        b.queued(20);
        b.marked(1);
        b.marked(2); // a signal with no list behind the last
        b.queued(1);
        b.marked(3);
        assert_eq!(b.outstanding(3, 0), Some(21));
        assert_eq!(b.outstanding(3, 1), Some(1));
        assert_eq!(b.outstanding(3, 3), Some(0));
        // The fence passed the value read before it.
        assert_eq!(b.outstanding(2, 3), Some(0));
        for value in 4..200 {
            b.queued(2);
            b.marked(value);
        }
        assert_eq!(b.outstanding(199, 199 - 63), Some(126));
        assert_eq!(b.outstanding(199, 199 - 64), None);
    }

    #[test]
    fn disabled_or_stale_refill_skips_backlog_inspection() {
        let unread = || panic!("busy gate consulted the list backlog");
        assert!(!refills(0, 101, 100, unread));
        assert!(!refills(24, 0, 100, unread));
        assert!(!refills(24, 101, 101 + REFILL_FRAMES, unread));
    }

    #[test]
    fn refills_only_a_shallow_queue_that_lately_ran_dry() {
        // Dry on frame 100 (stored one above).
        assert!(refills(24, 101, 100, || Some(24)));
        assert!(refills(24, 101, 100 + REFILL_FRAMES, || Some(1)));
        assert!(!refills(24, 101, 101 + REFILL_FRAMES, || Some(1)));
        assert!(!refills(24, 101, 100, || Some(25)));
        assert!(!refills(24, 101, 100, || None));
        assert!(!refills(24, 0, 0, || Some(0)));
        assert!(!refills(0, 101, 100, || Some(0)));
        // Another thread noted a later frame than this one read.
        assert!(refills(24, 102, 100, || Some(0)));
    }

    #[test]
    fn the_submission_lock_is_taken_free_held_and_poisoned() {
        let m = Mutex::new([1u64, 2]);
        *lock(&m) = [3, 4];
        std::thread::scope(|s| {
            let held = m.lock().unwrap();
            let waiter = s.spawn(|| *lock(&m));
            std::thread::sleep(std::time::Duration::from_millis(5));
            drop(held);
            assert_eq!(waiter.join().unwrap(), [3, 4]);
            let poisoner = s.spawn(|| {
                let _held = m.lock().unwrap();
                panic!("poison")
            });
            assert!(poisoner.join().is_err());
        });
        assert_eq!(*lock(&m), [3, 4]);
    }

    /// Fat-LTO release micro-benchmark measuring `cut_bounds_with` planning cost
    /// on heavy dependency-closed and dependency-constrained title-list batches.
    #[test]
    #[ignore = "Fat-LTO release micro-benchmark"]
    fn bench_sendprep_planning() {
        use std::hint::black_box;
        // 32 title lists, each with 8 disjoint reads + 2 disjoint writes (typical heavy submission).
        let clean: Vec<Summary> = (0..32usize)
            .map(|i| {
                let base = (i + 1) * 0x10_0000;
                Summary {
                    weight: 24,
                    run: false,
                    reads: (0..8)
                        .map(|r| (i + 1, base + r * 0x1000, base + (r + 1) * 0x1000, K_REFRESH))
                        .collect(),
                    writes: vec![
                        (i + 1, base + 0x8_0000, base + 0x8_2000),
                        (i + 1, base + 0x9_0000, base + 0x9_2000),
                    ],
                    title_writes: Vec::new(),
                }
            })
            .collect();
        // Same 32 lists, but list 31 reads a range written by list 0 (triggers MAX_TRIES cut-offs).
        let mut constrained = clean
            .iter()
            .map(|s| Summary {
                weight: s.weight,
                run: s.run,
                reads: s.reads.clone(),
                writes: s.writes.clone(),
                title_writes: s.title_writes.clone(),
            })
            .collect::<Vec<_>>();
        constrained[31]
            .reads
            .push((999, 0x18_0000, 0x18_1000, K_REFRESH));

        let small: Vec<Summary> = (0..8)
            .map(|_| Summary {
                weight: 12,
                ..Summary::default()
            })
            .collect();

        let iters = 20_000u64;
        for (label, sums, parts, expected_groups) in [
            ("small_skip_8lists", &small, 3, 1),
            ("clean_32lists_3parts", &clean, 3, 3),
            ("clean_32lists_2parts", &clean, 2, 2),
            ("constrained_32lists_3parts", &constrained, 3, 1),
        ] {
            let t0 = Instant::now();
            let mut groups_sum = 0usize;
            for _ in 0..iters {
                let b = cut_bounds_with(black_box(sums), parts, 256);
                groups_sum += b.len() - 1;
            }
            let elapsed = t0.elapsed();
            let us_per_op = elapsed.as_secs_f64() * 1e6 / iters as f64;
            assert_eq!(groups_sum / iters as usize, expected_groups);
            eprintln!(
                "BENCH sendprep {label}: {us_per_op:.3} us/plan ({iters} iters, groups={expected_groups})"
            );
        }
    }

    #[test]
    #[ignore = "D3D12 microbenchmark: lock-free quick_weight vs Vec+Mutex scan"]
    fn bench_sendprep_quick_weight() {
        use std::hint::black_box;
        use std::time::Instant;

        let Some(host) = crate::host::host() else {
            eprintln!("sendprep quick_weight benchmark skipped (no D3D12 host)");
            return;
        };
        let mut lists = Vec::new();
        for _ in 0..16 {
            let h = host.new_list().unwrap();
            // Simulate a few deferred host/copy steps.
            h.defer_host(|| {});
            h.defer_copy(
                std::ptr::null_mut(),
                std::ptr::null(),
                128 << 10,
                crate::host::StepFrom::CopyRegion,
            );
            // Verify lock-free `prep_weight` matches `summary().weight` exactly.
            let expected = summary(&[&h], None).weight;
            assert_eq!(h.prep_weight(), expected);
            lists.push(h);
        }

        const ITERS: usize = 50_000;
        let t0 = Instant::now();
        let mut old_sum = 0u64;
        for _ in 0..ITERS {
            let mut total = 0u64;
            for h in &lists {
                let d = h.deferred();
                total += 1 + d.copies.len() as u64;
                for step in &d.copies {
                    if let &crate::host::Step::Copy(_, _, len, _)
                    | &crate::host::Step::Fill(_, _, len, _) = step
                    {
                        total += (len >> 16) as u64;
                    }
                }
            }
            old_sum = old_sum.wrapping_add(black_box(total));
        }
        let old_us = t0.elapsed().as_secs_f64() * 1e6;

        let t1 = Instant::now();
        let mut new_sum = 0u64;
        for _ in 0..ITERS {
            let mut total = 0u64;
            for h in &lists {
                total += h.prep_weight();
            }
            new_sum = new_sum.wrapping_add(black_box(total));
        }
        let new_us = t1.elapsed().as_secs_f64() * 1e6;
        assert_eq!(old_sum, new_sum);

        for h in lists {
            h.close();
            h.release();
        }
        eprintln!(
            "sendprep quick_weight (16 lists x {ITERS}): old Mutex+scan={old_us:.1} us vs lock-free={new_us:.1} us, speedup={:.2}x",
            old_us / new_us.max(0.01),
        );
    }
}
