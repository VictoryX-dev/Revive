//! The submit path's zones in the profiler (builds that are its client,
//! `vx_tracy::ON`; nothing otherwise): the title's queue calls and
//! present, the frame event wait, the layer's places around a submission
//! ([`enter`]), the stages of a submission one after another inside it
//! ([`submission`], [`to`]), and the waits and host calls inside those
//! ([`within`], [`host`]).
//!
//! A place entered is a zone until its guard goes; a stage is a zone from
//! its [`to`] until the next one or the end of the place it is in. A place
//! entered inside a stage is a zone inside the stage's, its own stages end
//! with it, and the stage goes on after it: zones end in the order they
//! began.
//! A reader of the trace finds the frames by "the title's present".

use std::cell::RefCell;
use vx_tracy::Zone;

/// Diagnostics builds: each submission's stages timed on the CPU, and a submission whose
/// stages took `VICTORYX_SLOW_SUBMIT_MS` (15 by default) or more logged with them, the
/// longest first (`slow submission stages`).
#[cfg(feature = "diagnostics")]
mod timed {
    use super::Place;
    use std::cell::RefCell;
    use std::sync::OnceLock;
    use std::time::Instant;

    const STAGES: usize = 32;

    struct Clock {
        start: Instant,
        mark: Instant,
        stage: usize,
        ns: [u64; STAGES],
    }

    thread_local! {
        static CLOCK: RefCell<Option<Clock>> = const { RefCell::new(None) };
    }

    fn threshold_ns() -> u64 {
        static MS: OnceLock<u64> = OnceLock::new();
        *MS.get_or_init(|| {
            std::env::var("VICTORYX_SLOW_SUBMIT_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(15)
        }) * 1_000_000
    }

    /// Starts timing this thread's submission; false if one is timed already (nested).
    pub(super) fn start() -> bool {
        CLOCK.with(|c| {
            let mut c = c.borrow_mut();
            if c.is_some() {
                return false;
            }
            let now = Instant::now();
            *c = Some(Clock { start: now, mark: now, stage: Place::Lock as usize, ns: [0; STAGES] });
            true
        })
    }

    pub(super) fn to(place: Place) {
        CLOCK.with(|c| {
            if let Some(c) = c.borrow_mut().as_mut() {
                let now = Instant::now();
                c.ns[c.stage] += (now - c.mark).as_nanos() as u64;
                c.mark = now;
                c.stage = (place as usize).min(STAGES - 1);
            }
        });
    }

    pub(super) fn end() {
        let Some(mut c) = CLOCK.with(|c| c.borrow_mut().take()) else { return };
        let now = Instant::now();
        c.ns[c.stage] += (now - c.mark).as_nanos() as u64;
        let total = (now - c.start).as_nanos() as u64;
        if total < threshold_ns() {
            return;
        }
        let mut stages: Vec<(u64, usize)> = c.ns.iter().copied().zip(0..).filter(|&(ns, _)| ns >= 200_000).collect();
        stages.sort_unstable_by(|a, b| b.0.cmp(&a.0));
        let text: Vec<String> =
            stages.iter().map(|&(ns, s)| format!("{} {:.1}", super::short(s), ns as f64 / 1e6)).collect();
        tracing::info!("slow submission stages: {:.1} ms in all; {}", total as f64 / 1e6, text.join(", "));
    }
}

/// A stage's short name, by its place's number (diagnostics reports).
#[cfg(feature = "diagnostics")]
fn short(stage: usize) -> &'static str {
    const NAMES: [&str; 17] = [
        "lock", "plan", "blocked", "sweep", "begin", "ask_once", "steps", "preludes", "flush", "snapshots",
        "pieces_send", "texture_send", "small_send", "card_before", "execute", "after", "sync",
    ];
    NAMES.get(stage).copied().unwrap_or("other")
}

/// A place or stage that has a zone.
#[derive(Clone, Copy)]
pub(crate) enum Place {
    // `Host::submit`, stage by stage.
    /// Waiting for the submission lock.
    Lock,
    /// `plan_card_order`.
    Plan,
    /// `late_blocked` and the settle or wait it asks for.
    Blocked,
    /// The sweep, with the settle made for it.
    Sweep,
    /// `make_waiting`, `shadow::preparing`.
    Begin,
    /// The one write-watch asking, its rechecks and the settles they ask for.
    AskOnce,
    /// `run_deferred` of each list (with its planned fills' wait).
    Steps,
    /// `prelude` of each list.
    Preludes,
    /// `Batch::flush`.
    Flush,
    /// `ask_once_end`, `take_snapshots`, the settle for card results.
    Snapshots,
    PiecesSend,
    TextureSend,
    SmallSend,
    CardBefore,
    /// The host's `ExecuteCommandLists` of the lists, its `Signal`, the
    /// card clock's signal.
    Execute,
    /// After the send: the ranges the flight declares, until the return.
    After,
    /// A submission that is waited for: from its execute to the return.
    Sync,
    // Outside `Host::submit`.
    /// The title's `ExecuteCommandLists`, outside what is below.
    Queue,
    /// `execute_late` around its submission: joining the line of flights.
    Join,
    /// `execute_late` after the join: the settle or wait it asks for
    /// (fewer than 256 lists in the air; bottom-of-pipe writes).
    Most,
    /// `land`: landed flights' lists reset and kept.
    Land,
    /// `queue::release_held`, outside the submissions it makes.
    Release,
    /// The title's present, outside the above.
    Present,
    /// The title's queue `Signal`.
    Signal,
    /// The title's queue `Wait`.
    Wait,
    /// The frame event wait (`frame::wait`, sleeping to the tick).
    FrameWait,
}

/// A wait or host call inside a place ([`within`]).
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    /// Waiting for flights to land, or for the card.
    Landings,
    /// Waiting for the submission lock outside a submission.
    Lock,
    /// A host call of the layer's own: list resets and closes,
    /// `ExecuteCommandLists`, `UpdateTileMappings`, signals.
    Host,
}

thread_local! {
    /// The zone of the stage this thread is in.
    static STAGE: RefCell<Option<Zone>> = const { RefCell::new(None) };
}

fn of(place: Place) -> Zone {
    use vx_tracy::location as at;
    if !vx_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match place {
        Place::Lock => at!("submit: the submission lock"),
        Place::Plan => at!("submit: plan_card_order"),
        Place::Blocked => at!("submit: late_blocked"),
        Place::Sweep => at!("submit: sweep"),
        Place::Begin => at!("submit: make_waiting"),
        Place::AskOnce => at!("submit: the write-watch asking"),
        Place::Steps => at!("submit: steps (copies, refreshes, fills)"),
        Place::Preludes => at!("submit: preludes"),
        Place::Flush => at!("submit: flushes"),
        Place::Snapshots => at!("submit: snapshots"),
        Place::PiecesSend => at!("submit: pieces_send"),
        Place::TextureSend => at!("submit: texture_send"),
        Place::SmallSend => at!("submit: small_send"),
        Place::CardBefore => at!("submit: card_before"),
        Place::Execute => at!("submit: execute and signal"),
        Place::After => at!("submit: after the send"),
        Place::Sync => at!("submit: waited-for submission"),
        Place::Queue => at!("the title's ExecuteCommandLists"),
        Place::Join => at!("execute_late: join the line"),
        Place::Most => at!("execute_late: the wait under 256 lists"),
        Place::Land => at!("land: lists reset"),
        Place::Release => at!("release_held"),
        Place::Present => at!("the title's present"),
        Place::Signal => at!("the title's queue Signal"),
        Place::Wait => at!("the title's queue Wait"),
        Place::FrameWait => at!("frame event wait"),
    })
}

/// A place's zone and the stage it interrupts, until the guard goes.
#[must_use]
pub(crate) struct Opened {
    zone: Option<Zone>,
    outer: Option<Zone>,
    /// Diagnostics builds: this guard's submission is timed stage by stage.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    timed: bool,
}

/// In `place` until the guard goes.
pub(crate) fn enter(place: Place) -> Opened {
    if !vx_tracy::ON {
        return Opened { zone: None, outer: None, timed: false };
    }
    let zone = of(place);
    let outer = STAGE.with(|s| s.take());
    Opened { zone: Some(zone), outer, timed: false }
}

/// `Host::submit` until the guard goes: its first stage is the lock.
pub(crate) fn submission() -> Opened {
    #[cfg(feature = "diagnostics")]
    let timed = timed::start();
    #[cfg(not(feature = "diagnostics"))]
    let timed = false;
    if !vx_tracy::ON {
        return Opened { zone: None, outer: None, timed };
    }
    let zone = vx_tracy::zone!("submission");
    let outer = STAGE.with(|s| s.replace(Some(of(Place::Lock))));
    Opened { zone: Some(zone), outer, timed }
}

impl Drop for Opened {
    fn drop(&mut self) {
        #[cfg(feature = "diagnostics")]
        if self.timed {
            timed::end();
        }
        if !vx_tracy::ON {
            return;
        }
        // Its last stage, then itself, then the stage it interrupted
        // goes on: zones end in the order they began.
        drop(STAGE.with(|s| s.take()));
        drop(self.zone.take());
        let outer = self.outer.take();
        STAGE.with(|s| *s.borrow_mut() = outer);
    }
}

/// The next stage of a submission (or the next part of a place).
pub(crate) fn to(place: Place) {
    #[cfg(feature = "diagnostics")]
    timed::to(place);
    if !vx_tracy::ON {
        return;
    }
    drop(STAGE.with(|s| s.take()));
    let next = of(place);
    STAGE.with(|s| *s.borrow_mut() = Some(next));
}

/// A wait or host call, a zone until it goes.
pub(crate) fn within(kind: Kind) -> Zone {
    use vx_tracy::location as at;
    if !vx_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match kind {
        Kind::Landings => at!("wait: landings or the card"),
        Kind::Lock => at!("wait: the submission lock"),
        Kind::Host => at!("host call"),
    })
}

/// `f`, a host call of the layer's own ([`Kind::Host`]).
pub(crate) fn host<R>(f: impl FnOnce() -> R) -> R {
    let _host = within(Kind::Host);
    f()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stage() -> Option<Zone> {
        STAGE.with(|s| s.borrow_mut().take())
    }

    #[test]
    fn host_runs_its_closure() {
        let mut ran = false;
        let out = host(|| {
            ran = true;
            7
        });
        assert_eq!(out, 7);
        assert!(ran);
    }

    #[test]
    fn places_open_and_close_without_leaving_a_stage() {
        drop(stage());
        {
            let opened = enter(Place::Lock);
            // With a profiler build the place still has a zone handle (off without a client).
            assert_eq!(opened.zone.is_some(), vx_tracy::ON);
            assert!(opened.outer.is_none());
        }
        assert!(stage().is_none());
        {
            let opened = submission();
            assert_eq!(opened.zone.is_some(), vx_tracy::ON);
            assert!(opened.outer.is_none());
        }
        assert!(stage().is_none());
        to(Place::Execute);
        assert_eq!(stage().is_some(), vx_tracy::ON);
        drop(stage());
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    fn short_names_each_stage_and_other() {
        const NAMES: [&str; 17] = [
            "lock",
            "plan",
            "blocked",
            "sweep",
            "begin",
            "ask_once",
            "steps",
            "preludes",
            "flush",
            "snapshots",
            "pieces_send",
            "texture_send",
            "small_send",
            "card_before",
            "execute",
            "after",
            "sync",
        ];
        for (i, name) in NAMES.iter().enumerate() {
            assert_eq!(short(i), *name);
        }
        assert_eq!(short(17), "other");
        assert_eq!(short(usize::MAX), "other");
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    fn timed_submission_is_not_nested_and_ends_cleanly() {
        timed::end();
        assert!(timed::start());
        // A submission inside a timed one is not timed itself.
        assert!(!timed::start());
        timed::to(Place::Execute);
        timed::to(Place::Sync);
        timed::end();
        // The clock is gone: a new submission starts again, and ending twice is harmless.
        assert!(timed::start());
        timed::to(Place::Plan);
        timed::end();
        timed::end();
        timed::to(Place::Plan);
        // A whole submission guard keeps the timing to its own drop.
        let opened = submission();
        drop(opened);
        assert!(timed::start());
        timed::end();
    }
}
