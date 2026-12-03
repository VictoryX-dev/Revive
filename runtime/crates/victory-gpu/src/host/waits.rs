//! The waits for new memory ([`super::resident`], [`super::mapped`]) by the
//! place that made the memory and the thread that waited, so that a run says
//! which of them the frame stood behind: in session run-20261127-231923 the
//! two waits took 61 s of 6 minutes (134,000 and 118,400 of them, the
//! longest 93 ms) and no line said whose they were. Every 5 s a line of the
//! last 5 s; the lines since the start name the places that waited most.

use std::collections::HashMap;
use std::panic::Location;
use std::sync::Mutex;

/// Which wait.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Kind {
    /// `MakeResident` of memory made not resident.
    Resident,
    /// The copy on the queue aside, until the system has mapped it.
    Mapped,
    /// Not waited for: only lists sent from now on can name the memory
    /// (`VICTORY_RESIDENT_BATCH=1`).
    Skipped,
}

const KINDS: [Kind; 3] = [Kind::Resident, Kind::Mapped, Kind::Skipped];

/// Times, microseconds and the longest.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct Stat {
    pub(crate) times: u64,
    pub(crate) us: u64,
    pub(crate) longest: u64,
}

impl Stat {
    fn add(&mut self, us: u64) {
        self.times += 1;
        self.us += us;
        self.longest = self.longest.max(us);
    }

    fn join(&mut self, other: &Stat) {
        self.times += other.times;
        self.us += other.us;
        self.longest = self.longest.max(other.longest);
    }
}

/// The waits by where the memory was made, the thread's group and the kind.
#[derive(Default)]
pub(crate) struct Tally {
    by: HashMap<(&'static Location<'static>, &'static str, Kind), Stat>,
}

impl Tally {
    pub(crate) fn add(&mut self, kind: Kind, site: &'static Location<'static>, thread: &'static str, us: u64) {
        self.by.entry((site, thread, kind)).or_default().add(us);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.by.is_empty()
    }

    /// All of one kind.
    pub(crate) fn total(&self, kind: Kind) -> Stat {
        let mut all = Stat::default();
        for (_, s) in self.by.iter().filter(|((_, _, k), _)| *k == kind) {
            all.join(s);
        }
        all
    }

    /// The `most` places and threads that waited longest (of `kinds`), most
    /// first, ties by more waits, then by place: one entry each, its kinds
    /// together.
    pub(crate) fn places(&self, kinds: &[Kind], most: usize) -> String {
        let mut joined: HashMap<(&'static Location<'static>, &'static str), [Stat; 3]> = HashMap::new();
        for (&(site, thread, kind), s) in &self.by {
            if kinds.contains(&kind) {
                let at = KINDS.iter().position(|&k| k == kind).unwrap_or(0);
                joined.entry((site, thread)).or_default()[at].join(s);
            }
        }
        let mut rows: Vec<_> = joined.into_iter().collect();
        let us = |s: &[Stat; 3]| s.iter().map(|s| s.us).sum::<u64>();
        let times = |s: &[Stat; 3]| s.iter().map(|s| s.times).sum::<u64>();
        rows.sort_by(|a, b| {
            us(&b.1)
                .cmp(&us(&a.1))
                .then(times(&b.1).cmp(&times(&a.1)))
                .then_with(|| (place(a.0.0), a.0.0.line(), a.0.1).cmp(&(place(b.0.0), b.0.0.line(), b.0.1)))
        });
        let shown = rows.len().min(most);
        let mut text: Vec<String> = rows[..shown]
            .iter()
            .map(|((site, thread), s)| {
                let mut parts = Vec::new();
                for (kind, s) in KINDS.iter().zip(s) {
                    if s.times == 0 {
                        continue;
                    }
                    parts.push(match kind {
                        Kind::Resident => format!("made resident {} in {}", s.times, ms(s)),
                        Kind::Mapped => format!("mapped {} in {}", s.times, ms(s)),
                        Kind::Skipped => format!("{} not waited for", s.times),
                    });
                }
                format!("{}:{} on {}: {}", place(site), site.line(), thread, parts.join(", "))
            })
            .collect();
        if rows.len() > shown {
            text.push(format!("{} more", rows.len() - shown));
        }
        if text.is_empty() { "none".into() } else { text.join("; ") }
    }
}

/// "12.3 ms (the longest 4.5)".
fn ms(s: &Stat) -> String {
    format!("{:.1} ms (the longest {:.1})", s.us as f64 / 1000.0, s.longest as f64 / 1000.0)
}

/// The file of `site` from the crate's `src` on, with forward slashes.
pub(crate) fn place(site: &Location<'_>) -> String {
    let file = site.file().replace('\\', "/");
    match file.rfind("src/") {
        Some(at) => file[at + 4..].to_owned(),
        None => file,
    }
}

/// The group a thread of this name is counted in: ours by their name without
/// the number (`victory-list-3`: `victory-list`); a thread without a name is
/// the title's (the title's threads are not made by Rust), or one of ours
/// that has none.
pub(crate) fn group(name: Option<&str>) -> String {
    let Some(name) = name else {
        return "a thread without a name (the title's)".into();
    };
    let short = name.trim_end_matches(|c: char| c.is_ascii_digit()).trim_end_matches(['-', '_', ' ']);
    if short.is_empty() { name.to_owned() } else { short.to_owned() }
}

/// This thread's [`group`], kept for its life (the names made once each).
fn this_group() -> &'static str {
    static NAMES: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    thread_local! {
        static GROUP: &'static str = {
            let name = group(std::thread::current().name());
            let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
            match names.iter().find(|n| **n == name) {
                Some(n) => *n,
                None => {
                    let n: &'static str = Box::leak(name.into_boxed_str());
                    names.push(n);
                    n
                }
            }
        };
    }
    GROUP.with(|g| *g)
}

/// The last 5 s (and when they began, in ms since the first note) and the
/// time since the start.
struct Tallies {
    window: Tally,
    began: u64,
    all: Tally,
}

static TALLIES: Mutex<Option<Tallies>> = Mutex::new(None);

/// Milliseconds since the first call.
fn now_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

const EVERY_MS: u64 = 5_000;

/// Counts a wait of `us` microseconds for memory made at `site`; every 5 s
/// the line of the last 5 s.
pub(crate) fn note(kind: Kind, site: &'static Location<'static>, us: u64) {
    let thread = this_group();
    let now = now_ms();
    let due = {
        let mut t = TALLIES.lock().unwrap_or_else(|e| e.into_inner());
        let t = t.get_or_insert_with(|| Tallies { window: Tally::default(), began: now, all: Tally::default() });
        t.window.add(kind, site, thread, us);
        t.all.add(kind, site, thread, us);
        (now >= t.began + EVERY_MS).then(|| {
            let ms = now - std::mem::replace(&mut t.began, now);
            (std::mem::take(&mut t.window), ms)
        })
    };
    if let Some((window, ms)) = due {
        tracing::info!("{}", window_line(&window, ms, super::resident_batch()));
        let [reused, made] = super::BUDGETS_REUSED.each_ref().map(|n| n.load(std::sync::atomic::Ordering::Relaxed));
        tracing::info!(
            "host lists' budget buffers since the start (VICTORY_LIST_BUDGET_POOL=0: none kept): {reused} taken from those of lists let go, {made} made new"
        );
    }
}

/// The line of a window of `ms` milliseconds.
pub(crate) fn window_line(window: &Tally, ms: u64, batch: bool) -> String {
    let [r, m, s] = KINDS.map(|k| window.total(k));
    format!(
        "new memory waited for in the last {:.1} s (VICTORY_RESIDENT_BATCH={}): made resident {} times in {}, mapped {} times in {}, \
         {} not waited for (only lists sent later name it); by where it was made and the thread that waited, most ms first: {}",
        ms as f64 / 1000.0,
        u8::from(batch),
        r.times,
        self::ms(&r),
        m.times,
        self::ms(&m),
        s.times,
        window.places(&KINDS, 12)
    )
}

/// The places that waited most since the start, for waits of `kind`.
pub(crate) fn most_since_start(kind: Kind) -> String {
    let t = TALLIES.lock().unwrap_or_else(|e| e.into_inner());
    match t.as_ref() {
        Some(t) if !t.all.is_empty() => t.all.places(&[kind], 5),
        _ => "none".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn here() -> &'static Location<'static> {
        Location::caller()
    }

    #[test]
    fn threads_are_grouped_by_name_without_their_number() {
        assert_eq!(group(Some("victory-list-3")), "victory-list");
        assert_eq!(group(Some("victory-list-12")), "victory-list");
        assert_eq!(group(Some("victory-relay")), "victory-relay");
        assert_eq!(group(Some("main")), "main");
        assert_eq!(group(Some("42")), "42", "a name of digits alone stays");
        assert_eq!(group(None), "a thread without a name (the title's)");
    }

    #[test]
    fn places_are_named_from_the_source_folder_on() {
        let site = here();
        assert_eq!(place(site), "host/waits.rs");
    }

    #[test]
    fn the_places_that_waited_longest_come_first_with_their_kinds_together() {
        let (a, b, c) = (here(), here(), here());
        let mut t = Tally::default();
        t.add(Kind::Resident, a, "victory-list", 3_000);
        t.add(Kind::Mapped, a, "victory-list", 1_000);
        t.add(Kind::Mapped, b, "victory-relay", 10_000);
        t.add(Kind::Skipped, c, "victory-list", 0);
        t.add(Kind::Skipped, c, "victory-list", 0);
        assert_eq!(t.total(Kind::Mapped), Stat { times: 2, us: 11_000, longest: 10_000 });
        assert_eq!(t.total(Kind::Skipped).times, 2);
        let text = t.places(&KINDS, 12);
        let (first, second) = (text.find(&format!(":{} on victory-relay", b.line())), text.find(&format!(":{} on victory-list", a.line())));
        assert!(first.is_some() && second.is_some() && first < second, "{text}");
        assert!(text.contains("made resident 1 in 3.0 ms (the longest 3.0), mapped 1 in 1.0 ms"), "{text}");
        assert!(text.contains("2 not waited for"), "{text}");
        // Only the kinds asked for, and no more places than asked.
        let mapped = t.places(&[Kind::Mapped], 1);
        assert!(mapped.contains("victory-relay") && !mapped.contains("made resident") && mapped.ends_with("1 more"), "{mapped}");
    }

    #[test]
    fn the_window_line_has_the_totals_and_the_switch() {
        let mut t = Tally::default();
        t.add(Kind::Resident, here(), "x", 2_500);
        t.add(Kind::Resident, here(), "x", 500);
        let line = window_line(&t, 5_000, true);
        assert!(line.starts_with("new memory waited for in the last 5.0 s (VICTORY_RESIDENT_BATCH=1): made resident 2 times in 3.0 ms (the longest 2.5)"), "{line}");
        assert!(line.contains("mapped 0 times in 0.0 ms"), "{line}");
        assert!(window_line(&Tally::default(), 5_000, false).ends_with("most ms first: none"));
    }
}
