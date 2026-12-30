//! Menus and loading screens at a screen's rate, not the card's
//! (`REVIVE_LOADING_REST`, on: 125 pictures a second). Ported from Xiaohu
//! (GPL-3.0-or-later; its `XIAOHU_NO_WORLD_FPS`).
//!
//! Where no world has been drawn for [`WORLD_STAYS`], a present waits until the
//! last one is 8 ms old: the menu before the game, the start and the loading
//! screens, a map over the whole picture. There the title presents a picture
//! that hardly changes 400 to 1,700 times a second: a processor core's worth of
//! presents beside the threads that load and make pipelines, and a card that
//! gets hot and loud over nothing. A wait is a plain sleep: nothing spins.
//!
//! **What is a world**: a frame that makes the pass over the view heap's buffer
//! views (`crate::draw::last_heap_pass`), which every frame that draws the world
//! makes and a menu or loading screen none; or, to be sure of gameplay, one with
//! [`WORLD_DRAWS`] draws or [`WORLD_DISPATCHES`] dispatches since the present
//! before. A scene with a world is never held, nor anything for a quarter of a
//! second after one, and a picture that took longer than 8 ms anyway does not
//! wait.
//!
//! **Benchmarks are never held**: with `REVIVE_BENCH` set at all,
//! `REVIVE_BENCH_COORDS=1` or `REVIVE_BENCH_CSV` the switch is off, whatever
//! it says (as `vx_hle::bench::enabled`, which this crate cannot call, and
//! stricter).
//!
//! `REVIVE_LOADING_REST=0`/`off`: at full speed, as before; a number: so
//! many a second (30 to 240). The switch goes once the default was seen to cost
//! no load time on the launcher's runs, as it did not where it came from.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const SWITCH: &str = "REVIVE_LOADING_REST";
/// The rate unasked.
const MENU_FPS: u32 = 125;
/// A world drawn so short a time ago is still there.
const WORLD_STAYS: Duration = Duration::from_millis(250);
/// So many draws, or dispatches, since the present before are a world's.
const WORLD_DRAWS: u64 = 1_000;
const WORLD_DISPATCHES: u64 = 200;
/// Lines about stretches without a world in a session.
const MOST_LINES: u64 = 40;

/// The rate asked for: [`MENU_FPS`] unasked, for an on word or what cannot be
/// read; `None` for an off word and 0; else the number between 30 and 240.
pub(crate) fn fps_of(value: Option<&str>) -> Option<u32> {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Some(MENU_FPS);
    };
    if matches!(value.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no") {
        return None;
    }
    match value.parse::<u32>() {
        Ok(fps) if fps > 1 => Some(fps.clamp(30, 240)),
        _ => Some(MENU_FPS),
    }
}

/// Whether a benchmark is asked for, by `var`: `REVIVE_BENCH` there at all,
/// `REVIVE_BENCH_COORDS=1`, or `REVIVE_BENCH_CSV` naming somewhere.
fn benchmarking(var: impl Fn(&str) -> Option<String>) -> bool {
    var("REVIVE_BENCH").is_some()
        || var("REVIVE_BENCH_COORDS").is_some_and(|v| v.trim() == "1")
        || var("REVIVE_BENCH_CSV").is_some_and(|v| !v.trim().is_empty())
}

/// The least time from one present without a world to the next; `None`: any.
fn interval_of(asked: Option<&str>, bench: bool) -> Option<Duration> {
    if bench {
        return None;
    }
    fps_of(asked).map(|fps| Duration::from_secs(1) / fps)
}

fn interval() -> Option<Duration> {
    static INTERVAL: OnceLock<Option<Duration>> = OnceLock::new();
    *INTERVAL.get_or_init(|| {
        let bench = benchmarking(|name| std::env::var_os(name).map(|v| v.to_string_lossy().into_owned()));
        let asked = std::env::var(SWITCH).ok();
        let interval = interval_of(asked.as_deref(), bench);
        match interval {
            Some(least) => tracing::info!(
                fps = (Duration::from_secs(1).as_secs_f64() / least.as_secs_f64()).round() as u32,
                "menus and loading screens, pictures without a world: at most so many a second ({SWITCH}=0: at full speed)"
            ),
            None if bench => tracing::info!("a benchmark runs: menus and loading screens at full speed ({SWITCH} left out)"),
            None => tracing::info!("menus and loading screens at full speed ({SWITCH}=0)"),
        }
        interval
    })
}

/// A stretch without a world: its first present, how many there were, and how
/// many waited for how long.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stretch {
    since: Instant,
    presents: u64,
    held: u64,
    waited: Duration,
}

/// What the presents have shown so far.
struct Rest {
    /// The frame of the last heap pass seen.
    pass: Option<u64>,
    /// Draws and dispatches at the present before.
    counts: [u64; 2],
    /// When a world was last seen.
    drawn: Option<Instant>,
    /// The end of the last present's wait.
    last: Option<Instant>,
    /// The stretch without a world under way.
    empty: Option<Stretch>,
}

impl Rest {
    const fn new() -> Rest {
        Rest { pass: None, counts: [0; 2], drawn: None, last: None, empty: None }
    }

    /// A present at `now`; `pass`: the frame of the newest heap pass, `counts`:
    /// draws and dispatches so far. Until when the title's thread is to wait,
    /// and the stretch without a world this present ended.
    fn present(&mut self, now: Instant, pass: Option<u64>, counts: [u64; 2], least: Duration) -> (Option<Instant>, Option<Stretch>) {
        let [draws, dispatches] = [0, 1].map(|i| counts[i].wrapping_sub(self.counts[i]));
        self.counts = counts;
        if pass != self.pass || draws >= WORLD_DRAWS || dispatches >= WORLD_DISPATCHES {
            self.pass = pass;
            self.drawn = Some(now);
        }
        let last = self.last.replace(now);
        if self.drawn.is_some_and(|at| now.saturating_duration_since(at) < WORLD_STAYS) {
            return (None, self.empty.take());
        }
        self.empty.get_or_insert(Stretch { since: now, presents: 0, held: 0, waited: Duration::ZERO }).presents += 1;
        (last.map(|last| last + least).filter(|&until| until > now), None)
    }

    /// The present that began at `from` waited until `to`.
    fn waited(&mut self, from: Instant, to: Instant) {
        self.last = Some(to);
        if let Some(stretch) = &mut self.empty {
            stretch.held += 1;
            stretch.waited += to.saturating_duration_since(from);
        }
    }
}

static REST: Mutex<Rest> = Mutex::new(Rest::new());

/// At the end of each present of the title's, on its thread, with no lock of
/// ours held. One load where it is off.
pub(crate) fn presented() {
    let Some(least) = interval() else {
        return;
    };
    let now = Instant::now();
    let counts = [crate::draw::drawn(), crate::draw::dispatched()];
    let (until, gone) =
        REST.lock().unwrap_or_else(|e| e.into_inner()).present(now, crate::draw::last_heap_pass(), counts, least);
    if let Some(gone) = gone.filter(|gone| gone.held > 0) {
        static LINES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if LINES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < MOST_LINES {
            tracing::info!(
                seconds = format_args!("{:.1}", now.saturating_duration_since(gone.since).as_secs_f32()),
                pictures = gone.presents,
                held = gone.held,
                waited_s = format_args!("{:.1}", gone.waited.as_secs_f32()),
                "a world is there again; the pictures without one were held back ({SWITCH}=0: at full speed)"
            );
        }
    }
    if let Some(until) = until {
        std::thread::sleep(until.saturating_duration_since(now));
        REST.lock().unwrap_or_else(|e| e.into_inner()).waited(now, Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);
    /// As it comes: 125 a second.
    const LEAST: Duration = Duration::from_millis(8);

    /// What a present sees of the frame before it.
    #[derive(Clone, Copy)]
    enum Shows {
        /// A menu: a few draws, no heap pass.
        Menu,
        /// The world: its heap pass, few draws counted (a late list).
        World,
        /// Many draws and no heap pass.
        Busy,
    }

    /// Presents a millisecond of work apart for `secs`, each as `shows`.
    fn play(rest: &mut Rest, at: &mut Instant, frame: &mut u64, secs: u64, shows: Shows) -> (u64, Option<Stretch>) {
        let (mut presents, mut gone) = (0, None);
        let end = *at + Duration::from_secs(secs);
        while *at < end {
            *at += MS;
            *frame += 1;
            presents += 1;
            let pass = match shows {
                Shows::World => Some(*frame),
                Shows::Menu | Shows::Busy => rest.pass,
            };
            let draws = if matches!(shows, Shows::Busy) { WORLD_DRAWS } else { 40 };
            let counts = [rest.counts[0] + draws, rest.counts[1] + 3];
            let (until, g) = rest.present(*at, pass, counts, LEAST);
            gone = gone.or(g);
            if let Some(until) = until {
                let from = std::mem::replace(at, until);
                rest.waited(from, until);
            }
        }
        (presents, gone)
    }

    #[test]
    fn a_menu_goes_at_125_and_the_world_is_left_alone() {
        let (mut rest, mut at, mut frame) = (Rest::new(), Instant::now(), 0);
        let (shown, gone) = play(&mut rest, &mut at, &mut frame, 10, Shows::Menu);
        assert!((1_100..=1_255).contains(&shown), "a menu: {shown}");
        assert_eq!(gone, None);
        let (shown, gone) = play(&mut rest, &mut at, &mut frame, 5, Shows::World);
        assert_eq!(shown, 5_000, "the world, at full speed");
        let gone = gone.expect("said once there is a world");
        assert!(gone.held + 1 >= gone.presents && gone.waited > Duration::from_secs(8), "{gone:?}");
        // A menu over the world: from a quarter of a second behind the last one on.
        let (shown, _) = play(&mut rest, &mut at, &mut frame, 1, Shows::Menu);
        assert!((325..=346).contains(&shown), "{shown}");
    }

    #[test]
    fn many_draws_are_a_world_without_its_heap_pass() {
        let (mut rest, mut at, mut frame) = (Rest::new(), Instant::now(), 0);
        play(&mut rest, &mut at, &mut frame, 1, Shows::Menu);
        assert_eq!(play(&mut rest, &mut at, &mut frame, 2, Shows::Busy).0, 2_000);
    }

    #[test]
    fn a_picture_that_took_longer_anyway_does_not_wait() {
        let (mut rest, start) = (Rest::new(), Instant::now());
        for n in 0..5 {
            assert_eq!(rest.present(start + LEAST * n, None, [0; 2], LEAST).0, None);
        }
        assert_eq!(rest.present(start + LEAST * 4 + MS, None, [0; 2], LEAST).0, Some(start + LEAST * 5));
        assert_eq!(rest.present(start + LEAST * 20, None, [0; 2], LEAST).0, None, "a late one");
    }

    #[test]
    fn the_first_pictures_are_left_alone() {
        let (mut rest, start) = (Rest::new(), Instant::now());
        // What was drawn before the first present (the start's own loading) is a world's.
        assert_eq!(rest.present(start, None, [50_000, 900], LEAST), (None, None));
        assert_eq!(rest.present(start + MS, None, [50_010, 900], LEAST).0, None);
    }

    #[test]
    fn the_rate_is_125_unless_asked_otherwise() {
        for on in [None, Some(""), Some(" "), Some("1"), Some("on"), Some(" Yes "), Some("slow")] {
            assert_eq!(fps_of(on), Some(125), "{on:?}");
        }
        for off in ["0", "off", "False", " no "] {
            assert_eq!(fps_of(Some(off)), None, "{off}");
        }
        assert_eq!((fps_of(Some("60")), fps_of(Some("5")), fps_of(Some("999"))), (Some(60), Some(30), Some(240)));
        assert_eq!(interval_of(None, false), Some(LEAST));
        assert_eq!(interval_of(Some("off"), false), None);
    }

    #[test]
    fn a_benchmark_is_never_held() {
        let with = |vars: &'static [(&'static str, &'static str)]| {
            benchmarking(move |name| vars.iter().find(|(n, _)| *n == name).map(|(_, v)| (*v).to_owned()))
        };
        assert!(!with(&[]));
        assert!(with(&[("REVIVE_BENCH", "builtin:smoke")]));
        assert!(with(&[("REVIVE_BENCH", "")]), "set at all");
        assert!(with(&[("REVIVE_BENCH_COORDS", "1")]));
        assert!(!with(&[("REVIVE_BENCH_COORDS", "0")]));
        assert!(with(&[("REVIVE_BENCH_CSV", "frames.csv")]));
        assert!(!with(&[("REVIVE_BENCH_CSV", " ")]));
        for asked in [None, Some("1"), Some("240")] {
            assert_eq!(interval_of(asked, true), None, "{asked:?}");
        }
    }
}
