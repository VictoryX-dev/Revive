//! The submission and list work of the processor: what it counts once a
//! second, and the switches of the ports from the forks that change it.
//!
//! Why the counts: each switch below saves the processor (or the card a
//! barrier) a little, and each is in the class of change (submission order,
//! list boundaries, state across submissions) that cost us a week of flicker
//! before. They stay off until a measured run shows the work they save is
//! there on this title, and the counts say how much of it there is: lists per
//! frame and per submission (prelude lists alone), translations that held
//! only state, title submissions whose lists at or behind a cut at a memory
//! wait were still being translated, with lists ahead of the cut that could
//! have gone to the card meanwhile, and the bytes of the alias pool's
//! zeroing done by a clear and by a copy.
//!
//! Every switch is read once. `VICTORYX_THIN_EMPTY_ELIDE`,
//! `VICTORYX_MERGE_PRELUDES`, `VICTORYX_FOLD_PRELUDES`,
//! `VICTORYX_GROUP_MARK_REUSE`, `VICTORYX_QUERY_CHUNK_POOL` and the card's
//! clock without its own signal per title submission
//! (`VICTORYX_CARD_CLOCK_OWN_FENCES=0`, `VICTORYX_CARD_CLOCK=auto`) are on
//! by default after a review of what each changes (fewer lists and calls,
//! the same commands on the card in the same order); the rest are off
//! unless set.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Whether `value` turns a switch that is off by default on: `1`, `on`,
/// `true` or `yes`, trimmed, any case.
fn on_word(value: Option<&str>) -> bool {
    value
        .map(str::trim)
        .is_some_and(|v| ["1", "on", "true", "yes"].iter().any(|w| v.eq_ignore_ascii_case(w)))
}

/// Whether `value` turns a switch that is on by default off: `0`, `off`,
/// `false` or `no`, trimmed, any case.
fn off_word(value: Option<&str>) -> bool {
    value
        .map(str::trim)
        .is_some_and(|v| ["0", "off", "false", "no"].iter().any(|w| v.eq_ignore_ascii_case(w)))
}

fn read_once(cell: &OnceLock<bool>, var: &str, default: bool) -> bool {
    *cell.get_or_init(|| {
        let value = std::env::var(var).ok();
        let on = if default { !off_word(value.as_deref()) } else { on_word(value.as_deref()) };
        if on != default {
            tracing::info!(on, "submission CPU: {var} set");
        }
        on
    })
}

/// `VICTORYX_BUDGET_ZERO_AT_CLOSE=1`: the indirect budget a list's clamps
/// charge is zeroed at the end of the list's run, ready for the next one,
/// instead of in the middle of the list before its first clamp
/// (`crate::host` `HostList::budget`). Off by default.
pub(crate) fn budget_zero_at_close() -> bool {
    #[cfg(test)]
    if let Some(on) = tests::BUDGET_AT_CLOSE.with(std::cell::Cell::get) {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    read_once(&ON, "VICTORYX_BUDGET_ZERO_AT_CLOSE", false)
}

/// `VICTORYX_CARD_CLOCK_OWN_FENCES`: with `1` the card's clock (the busy
/// share of the frame line and the HUD) sends a signal of its own on a
/// queue's clock fence behind every send, as it did before. With `0`, the
/// default: a title submission, which signals the host's fence right behind
/// its lists, is watched by that signal instead (`crate::host` `ClockMark`),
/// one `Signal` call less on the submitting thread each; the clock then
/// waits for both fences (`crate::host` `ClockMarks`). Only the clock's
/// count reads either signal: nothing the card runs changes. As
/// skuza-oss/vodka (GPL-3.0-or-later) runs by default.
pub(crate) fn card_clock_own_fences() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    read_once(&ON, "VICTORYX_CARD_CLOCK_OWN_FENCES", false)
}

/// When the card's clock runs (`VICTORYX_CARD_CLOCK`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClockMode {
    /// `auto`, the default: while something reads the busy share as it
    /// goes (the HUD shown, a diagnostics build, `VICTORYX_CARD_TIMES`,
    /// the bench recorder `VICTORYX_BENCH_CSV`).
    Auto,
    /// `1`: always, as before (the frame line's busy share in every log).
    Always,
    /// `0`: never.
    Never,
}

/// [`ClockMode`] by the switch's value: `1`/`on`/`always` and
/// `0`/`off`/`never`, trimmed, any case; anything else (unset too) is
/// `auto`.
pub(crate) fn clock_mode(value: Option<&str>) -> ClockMode {
    let v = value.map(str::trim).unwrap_or_default();
    let is = |words: &[&str]| words.iter().any(|w| v.eq_ignore_ascii_case(w));
    if is(&["1", "on", "true", "yes", "always"]) {
        ClockMode::Always
    } else if is(&["0", "off", "false", "no", "never"]) {
        ClockMode::Never
    } else {
        ClockMode::Auto
    }
}

/// What reads the card's clock as it goes, for [`clock_wanted`] in `auto`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ClockReaders {
    /// A diagnostics build.
    pub diagnostics: bool,
    /// The HUD is shown.
    pub hud: bool,
    /// The card's times are on (`VICTORYX_CARD_TIMES`).
    pub times: bool,
    /// The per-frame recorder (`VICTORYX_BENCH_CSV`), whose `card_idle_ms`
    /// column is the clock's.
    pub recorder: bool,
}

/// Whether the card's clock runs now, under `mode`: in `auto`, while any of
/// `readers` reads it.
pub(crate) fn clock_wanted(mode: ClockMode, readers: ClockReaders) -> bool {
    match mode {
        ClockMode::Always => true,
        ClockMode::Never => false,
        ClockMode::Auto => readers.diagnostics || readers.hud || readers.times || readers.recorder,
    }
}

/// `VICTORYX_CARD_CLOCK`: whether the card's clock (`crate::host`
/// `CardClock`: a signal on a fence of its own behind each send that does
/// not signal the host's fence, two threads per host queue that wait for
/// them) runs now. Read once; the HUD is asked each time, as it can be
/// shown and hidden in play (F9). Ported after skuza-oss/vodka
/// (GPL-3.0-or-later) `card_clock_enabled`.
pub(crate) fn card_clock_wanted() -> bool {
    static MODE: OnceLock<ClockMode> = OnceLock::new();
    let mode = *MODE.get_or_init(|| {
        let mode = clock_mode(std::env::var("VICTORYX_CARD_CLOCK").ok().as_deref());
        if mode != ClockMode::Auto {
            tracing::info!(?mode, "submission CPU: VICTORYX_CARD_CLOCK set");
        }
        mode
    });
    // The recorder's switch is read once: its check looks at the disk.
    static RECORDER: OnceLock<bool> = OnceLock::new();
    match mode {
        ClockMode::Auto => clock_wanted(
            mode,
            ClockReaders {
                diagnostics: cfg!(feature = "diagnostics"),
                hud: crate::overlay::hud::shown(),
                times: crate::cardzones::times(),
                recorder: *RECORDER.get_or_init(crate::framerec::wanted),
            },
        ),
        _ => clock_wanted(mode, ClockReaders::default()),
    }
}

/// `VICTORYX_THIN_EMPTY_ELIDE`: a deferred recording that holds only state
/// commands since its reset, with nothing handed over, is done at its close
/// with no list of ours and no translation (`crate::list::thin`). On by
/// default (as skuza-oss/vodka runs it, always): D3D12 lists inherit no
/// state, so such a list leaves nothing on the card. `0` sends it as
/// before.
pub(crate) fn thin_empty_elide() -> bool {
    #[cfg(test)]
    if let Some(on) = tests::EMPTY_ELIDE.with(std::cell::Cell::get) {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    read_once(&ON, "VICTORYX_THIN_EMPTY_ELIDE", true)
}

/// `VICTORYX_MERGE_PRELUDES`: a title list submitted again whose waits are
/// recorded again, and that has fills done on the card ahead of it, gets
/// one list of ours ahead of it holding both (the same global barrier, then
/// the same copies), instead of two (`crate::host` `HostList::prelude`). On
/// by default; `0` sends two lists as before.
pub(crate) fn merge_preludes() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    read_once(&ON, "VICTORYX_MERGE_PRELUDES", true)
}

/// `VICTORYX_FOLD_PRELUDES`: the work of the lists of ours ahead of title
/// lists (waits recorded again, fills done on the card) is collected while
/// title lists are not sent and recorded into one list of ours ahead of the
/// next title list sent or of a fence group's end, and a title list holding
/// only title barrier calls folds its barriers into that list where it
/// shares one (`crate::host::fold`). The same barriers, copies and waits in
/// the same order, in fewer lists. On by default; `0` as before. Ported from
/// skuza-oss/vodka (GPL-3.0-or-later), its default path (nothing appended to
/// a title list).
pub(crate) fn fold_preludes() -> bool {
    #[cfg(test)]
    if let Some(on) = tests::FOLD.with(std::cell::Cell::get) {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    read_once(&ON, "VICTORYX_FOLD_PRELUDES", true)
}

/// `VICTORYX_GROUP_MARK_REUSE`: a fence group end of a submission with no
/// list sent since the last one takes that one's fence value instead of a
/// signal of its own (the card reaches both at the same point). On by
/// default; `0` signals each as before. Ported from skuza-oss/vodka
/// `plan_group_actions` (GPL-3.0-or-later).
pub(crate) fn group_mark_reuse() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    read_once(&ON, "VICTORYX_GROUP_MARK_REUSE", true)
}

/// `VICTORYX_QUERY_CHUNK_POOL`: the host occlusion query heaps and their
/// read-back buffers (`crate::query` chunks) go to a shared pool at a host
/// list's reset and are taken from it, instead of each list keeping its
/// own and new ones being made for lists that have none. On by default;
/// `0` as before. Ported from skuza-oss/vodka (GPL-3.0-or-later)
/// `ChunkPool`.
pub(crate) fn query_chunk_pool() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    read_once(&ON, "VICTORYX_QUERY_CHUNK_POOL", true)
}

/// Whether a list may start on a budget the end of its last run zeroed: only
/// when zeroing at close is on and that run was submitted with the zero
/// recorded. Otherwise the list zeroes the budget itself before its first
/// clamp, as before.
pub(crate) fn zero_at_begin(at_close: bool, primed: bool) -> bool {
    !(at_close && primed)
}

/// Counts of the last second, read by [`line`].
static LISTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
const SUBMISSIONS: usize = 0;
const SENT: usize = 1;
const PRELUDES: usize = 2;
const BEHIND: usize = 3;

/// A title submission of ours went to a host queue: `sent` lists in all, of
/// them `preludes` the sync and fill lists before title lists and `behind`
/// the copy-back list after them.
pub(crate) fn submission(sent: usize, preludes: usize, behind: usize) {
    LISTS[SUBMISSIONS].fetch_add(1, Relaxed);
    LISTS[SENT].fetch_add(sent as u64, Relaxed);
    LISTS[PRELUDES].fetch_add(preludes as u64, Relaxed);
    LISTS[BEHIND].fetch_add(behind as u64, Relaxed);
}

/// Deferred lists (`crate::list::thin`): recordings closed with only state
/// commands since their reset, title submissions that held a list cut at a
/// memory wait while lists before it were still being translated, and
/// pure-state recordings marked done without a list of ours.
static THIN: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
const PURE_STATE: usize = 0;
const CUT_IN_FLIGHT: usize = 1;
const ELIDED: usize = 2;

/// A deferred recording was closed holding only state commands.
pub(crate) fn pure_state_closed() {
    THIN[PURE_STATE].fetch_add(1, Relaxed);
}

/// A pure-state recording was marked done without a list of ours
/// (`VICTORYX_THIN_EMPTY_ELIDE`).
pub(crate) fn empty_elided() {
    THIN[ELIDED].fetch_add(1, Relaxed);
}

/// A title submission's lists had a cut at a memory wait with lists ahead
/// of it, and a list at or behind the cut was still being translated when
/// the submission began to wait for them: the lists ahead of the cut could
/// have gone to the card meanwhile (VODKA's prefix send, G094).
pub(crate) fn cut_in_flight() {
    THIN[CUT_IN_FLIGHT].fetch_add(1, Relaxed);
}

/// `VICTORYX_FOLD_PRELUDES` and `VICTORYX_GROUP_MARK_REUSE`: title lists
/// folded, lists of ours that took the work of more than one run, fence
/// group ends that took the last one's value.
static FOLD: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
const FOLDED: usize = 0;
const SHARED: usize = 1;
const MARKS_REUSED: usize = 2;

/// A title submission sent with the fold: `folded` title lists not sent
/// (their barriers in a list of ours), `shared` lists of ours with the work
/// of more than one run.
pub(crate) fn folded(folded: usize, shared: usize) {
    if folded != 0 {
        FOLD[FOLDED].fetch_add(folded as u64, Relaxed);
    }
    if shared != 0 {
        FOLD[SHARED].fetch_add(shared as u64, Relaxed);
    }
}

/// A fence group end took the value of the one before it.
pub(crate) fn mark_reused() {
    FOLD[MARKS_REUSED].fetch_add(1, Relaxed);
}

/// The prefix send (`VICTORYX_THIN_PREFIX_SEND`, `crate::queue` `ThinBatch`):
/// prefixes sent; refused because a global table rewrite was under way
/// (or on the thread itself), because another call held the title queue,
/// because the queue held work; rewrites that waited at the gate for a
/// submission whose prefix went, and their microseconds; refused because a
/// pipeline asked for was still being made; the longest gate wait
/// (microseconds, the most over the line's frames, not a sum).
static PREFIX: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
/// What [`prefix`] counts.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum Prefix {
    Sent = 0,
    Rewriting = 1,
    QueueBusy = 2,
    QueueHeld = 3,
    GateWaits = 4,
    GateWaitUs = 5,
    PipelinePending = 6,
    GateWaitMaxUs = 7,
}

/// Counts `n` of `what` for the frame line ([`Prefix::GateWaitMaxUs`]: keeps
/// the most `n` seen).
pub(crate) fn prefix(what: Prefix, n: u64) {
    match what {
        Prefix::GateWaitMaxUs => PREFIX[what as usize].fetch_max(n, Relaxed),
        _ => PREFIX[what as usize].fetch_add(n, Relaxed),
    };
}

/// The alias pool's zeroing of textures taken into use after a discard
/// (`crate::barriers` `zero_textures`): bytes by a render target clear, then
/// bytes by a copy from a buffer of zeros.
static ZEROED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// `bytes` of a subresource zeroed by a clear (`copied` false) or a copy.
pub(crate) fn zeroed(bytes: u64, copied: bool) {
    ZEROED[usize::from(copied)].fetch_add(bytes, Relaxed);
}

/// The frame line's part of these counts, per frame, over `frames` frames.
pub(crate) fn line(frames: f64) {
    let lists = LISTS.each_ref().map(|c| c.swap(0, Relaxed));
    let thin = THIN.each_ref().map(|c| c.swap(0, Relaxed));
    let zeroed = ZEROED.each_ref().map(|c| c.swap(0, Relaxed));
    let fold = FOLD.each_ref().map(|c| c.swap(0, Relaxed));
    let prefix = PREFIX.each_ref().map(|c| c.swap(0, Relaxed));
    if lists[SUBMISSIONS] == 0 && thin.iter().all(|&n| n == 0) && zeroed.iter().all(|&n| n == 0) {
        return;
    }
    let per = |n: u64| n as f64 / frames.max(1.0);
    let text = format!(
        "submission CPU per frame: {:.1} submissions of title lists sending {:.1} host lists ({:.1} a submission), of them \
         {:.1} prelude lists and {:.2} copy-back lists; deferred recordings with only state commands {:.1} (of them {:.1} \
         elided), submissions waiting on translations at or behind a cut at a memory wait with lists ahead of it \
         {:.2}; alias pool zeroed by clears {:.2} MB, by copies {:.2} MB; barrier-only title lists folded {:.1}, \
         prelude lists shared by runs {:.1}, fence values reused {:.2}; prefixes sent {:.2}, refused for a table \
         rewrite {:.2}, a busy queue {:.2}, held work {:.2}, a pipeline being made {:.2}; rewrites waiting for a \
         prefix's submission {:.2} ({:.3} ms, the longest {:.3} ms)",
        per(lists[SUBMISSIONS]),
        per(lists[SENT]),
        lists[SENT] as f64 / (lists[SUBMISSIONS].max(1)) as f64,
        per(lists[PRELUDES]),
        per(lists[BEHIND]),
        per(thin[PURE_STATE]),
        per(thin[ELIDED]),
        per(thin[CUT_IN_FLIGHT]),
        per(zeroed[0]) / 1e6,
        per(zeroed[1]) / 1e6,
        per(fold[FOLDED]),
        per(fold[SHARED]),
        per(fold[MARKS_REUSED]),
        per(prefix[Prefix::Sent as usize]),
        per(prefix[Prefix::Rewriting as usize]),
        per(prefix[Prefix::QueueBusy as usize]),
        per(prefix[Prefix::QueueHeld as usize]),
        per(prefix[Prefix::PipelinePending as usize]),
        per(prefix[Prefix::GateWaits as usize]),
        per(prefix[Prefix::GateWaitUs as usize]) / 1e3,
        prefix[Prefix::GateWaitMaxUs as usize] as f64 / 1e3,
    );
    // At info while a switch whose A/B reads it is on.
    if fold_preludes() || group_mark_reuse() || crate::list::thin_prefix_send() {
        tracing::info!("{text}");
    } else {
        tracing::debug!("{text}");
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    thread_local! {
        /// A test's own value of [`budget_zero_at_close`] on its thread.
        pub(crate) static BUDGET_AT_CLOSE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
        /// A test's own value of [`thin_empty_elide`] on its thread.
        pub(crate) static EMPTY_ELIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
        /// A test's own value of [`fold_preludes`] on its thread.
        pub(crate) static FOLD: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    }

    /// Runs `f` with [`fold_preludes`] as `on` on this thread.
    pub(crate) fn with_fold_preludes<R>(on: bool, f: impl FnOnce() -> R) -> R {
        struct Restore(Option<bool>);
        impl Drop for Restore {
            fn drop(&mut self) {
                FOLD.with(|c| c.set(self.0));
            }
        }
        let _restore = Restore(FOLD.with(|c| c.replace(Some(on))));
        f()
    }

    /// Runs `f` with [`thin_empty_elide`] as `on` on this thread.
    pub(crate) fn with_empty_elide<R>(on: bool, f: impl FnOnce() -> R) -> R {
        struct Restore(Option<bool>);
        impl Drop for Restore {
            fn drop(&mut self) {
                EMPTY_ELIDE.with(|c| c.set(self.0));
            }
        }
        let _restore = Restore(EMPTY_ELIDE.with(|c| c.replace(Some(on))));
        f()
    }

    /// Runs `f` with [`budget_zero_at_close`] as `on` on this thread.
    pub(crate) fn with_budget_zero_at_close<R>(on: bool, f: impl FnOnce() -> R) -> R {
        struct Restore(Option<bool>);
        impl Drop for Restore {
            fn drop(&mut self) {
                BUDGET_AT_CLOSE.with(|c| c.set(self.0));
            }
        }
        let _restore = Restore(BUDGET_AT_CLOSE.with(|c| c.replace(Some(on))));
        f()
    }

    #[test]
    fn off_by_default_switches_take_only_on_words() {
        for v in ["1", "on", " TRUE ", "Yes"] {
            assert!(on_word(Some(v)), "{v}");
        }
        for v in [None, Some(""), Some("0"), Some("off"), Some("2"), Some("auto")] {
            assert!(!on_word(v), "{v:?}");
        }
    }

    #[test]
    fn on_by_default_switches_take_only_off_words() {
        for v in ["0", "off", " FALSE ", "No"] {
            assert!(off_word(Some(v)), "{v}");
        }
        for v in [None, Some(""), Some("1"), Some("on"), Some("2")] {
            assert!(!off_word(v), "{v:?}");
        }
    }

    #[test]
    fn the_card_clock_mode_is_auto_unless_said() {
        for v in ["1", " on ", "TRUE", "yes", "Always"] {
            assert_eq!(clock_mode(Some(v)), ClockMode::Always, "{v}");
        }
        for v in ["0", "off", " FALSE ", "No", "never"] {
            assert_eq!(clock_mode(Some(v)), ClockMode::Never, "{v}");
        }
        for v in [None, Some(""), Some("auto"), Some("2"), Some("hud")] {
            assert_eq!(clock_mode(v), ClockMode::Auto, "{v:?}");
        }
    }

    #[test]
    fn the_card_clock_runs_in_auto_only_while_something_reads_it() {
        use ClockMode::*;
        let none = ClockReaders::default();
        let all = ClockReaders { diagnostics: true, hud: true, times: true, recorder: true };
        // Always and never ignore what reads the clock.
        for r in [none, all] {
            assert!(clock_wanted(Always, r));
            assert!(!clock_wanted(Never, r));
        }
        // Auto: off with nothing reading it, on with any reader.
        assert!(!clock_wanted(Auto, none));
        assert!(clock_wanted(Auto, ClockReaders { diagnostics: true, ..none }));
        assert!(clock_wanted(Auto, ClockReaders { hud: true, ..none }));
        assert!(clock_wanted(Auto, ClockReaders { times: true, ..none }));
        // The bench recorder's card_idle_ms column is the clock's.
        assert!(clock_wanted(Auto, ClockReaders { recorder: true, ..none }));
    }

    #[test]
    fn a_list_zeroes_its_own_budget_unless_a_zeroed_run_was_submitted() {
        assert!(zero_at_begin(false, false));
        assert!(zero_at_begin(false, true));
        assert!(zero_at_begin(true, false));
        assert!(!zero_at_begin(true, true));
    }
}

#[cfg(test)]
mod counters_more_tests {
    use super::*;
    use std::sync::atomic::Ordering::Relaxed;

    #[test]
    fn submitcpu_more_submission_and_thin_counts() {
        let lists = LISTS.each_ref().map(|c| c.load(Relaxed));
        submission(5, 2, 1);
        submission(0, 0, 0);
        assert_eq!(
            LISTS.each_ref().map(|c| c.load(Relaxed)),
            [
                lists[SUBMISSIONS] + 2,
                lists[SENT] + 5,
                lists[PRELUDES] + 2,
                lists[BEHIND] + 1
            ]
        );
        for (c, b) in LISTS.each_ref().iter().zip(lists) {
            c.store(b, Relaxed);
        }
        let thin = THIN.each_ref().map(|c| c.load(Relaxed));
        pure_state_closed();
        pure_state_closed();
        empty_elided();
        cut_in_flight();
        cut_in_flight();
        cut_in_flight();
        assert_eq!(
            THIN.each_ref().map(|c| c.load(Relaxed)),
            [
                thin[PURE_STATE] + 2,
                thin[CUT_IN_FLIGHT] + 3,
                thin[ELIDED] + 1
            ]
        );
        for (c, b) in THIN.each_ref().iter().zip(thin) {
            c.store(b, Relaxed);
        }
    }

    #[test]
    fn submitcpu_more_folded_skips_zero_and_mark_reuse_counts() {
        let fold = FOLD.each_ref().map(|c| c.load(Relaxed));
        folded(3, 2);
        folded(0, 0);
        folded(0, 4);
        mark_reused();
        mark_reused();
        assert_eq!(
            FOLD.each_ref().map(|c| c.load(Relaxed)),
            [fold[FOLDED] + 3, fold[SHARED] + 6, fold[MARKS_REUSED] + 2]
        );
        for (c, b) in FOLD.each_ref().iter().zip(fold) {
            c.store(b, Relaxed);
        }
    }

    #[test]
    fn submitcpu_more_prefix_keeps_the_longest_gate_wait_and_sums_the_rest() {
        assert_eq!(
            [
                Prefix::Sent as usize,
                Prefix::Rewriting as usize,
                Prefix::QueueBusy as usize,
                Prefix::QueueHeld as usize,
                Prefix::GateWaits as usize,
                Prefix::GateWaitUs as usize,
                Prefix::PipelinePending as usize,
                Prefix::GateWaitMaxUs as usize,
            ],
            [0, 1, 2, 3, 4, 5, 6, 7]
        );
        let before = PREFIX.each_ref().map(|c| c.load(Relaxed));
        prefix(Prefix::Sent, 3);
        prefix(Prefix::Sent, 4);
        prefix(Prefix::Rewriting, 9);
        prefix(Prefix::QueueBusy, 2);
        prefix(Prefix::QueueHeld, 1);
        prefix(Prefix::GateWaits, 2);
        prefix(Prefix::GateWaitUs, 500);
        prefix(Prefix::PipelinePending, 4);
        prefix(Prefix::GateWaitMaxUs, 100);
        prefix(Prefix::GateWaitMaxUs, 40);
        assert_eq!(
            PREFIX[Prefix::GateWaitMaxUs as usize].load(Relaxed),
            before[7] + 100
        );
        prefix(Prefix::GateWaitMaxUs, 250);
        prefix(Prefix::GateWaitMaxUs, 0);
        let added: Vec<u64> = PREFIX
            .each_ref()
            .iter()
            .zip(before)
            .map(|(c, b)| c.load(Relaxed) - b)
            .collect();
        assert_eq!(added, [7, 9, 2, 1, 2, 500, 4, 250]);
        for (c, b) in PREFIX.each_ref().iter().zip(before) {
            c.store(b, Relaxed);
        }
    }

    #[test]
    fn submitcpu_more_zeroed_mb_splits_clears_from_copies() {
        let before = ZEROED.each_ref().map(|c| c.load(Relaxed));
        zeroed(10, false);
        zeroed(5, false);
        zeroed(7, true);
        assert_eq!(
            ZEROED.each_ref().map(|c| c.load(Relaxed)),
            [before[0] + 15, before[1] + 7]
        );
        for (c, b) in ZEROED.each_ref().iter().zip(before) {
            c.store(b, Relaxed);
        }
    }

    #[test]
    fn submitcpu_more_test_overrides_are_nested_and_restored() {
        super::tests::with_fold_preludes(false, || {
            assert!(!fold_preludes());
            super::tests::with_fold_preludes(true, || assert!(fold_preludes()));
            assert!(!fold_preludes());
        });
        assert_eq!(super::tests::FOLD.with(std::cell::Cell::get), None);

        super::tests::with_empty_elide(false, || {
            assert!(!thin_empty_elide());
            super::tests::with_empty_elide(true, || assert!(thin_empty_elide()));
            assert!(!thin_empty_elide());
        });
        assert_eq!(super::tests::EMPTY_ELIDE.with(std::cell::Cell::get), None);

        super::tests::with_budget_zero_at_close(true, || {
            assert!(budget_zero_at_close());
            super::tests::with_budget_zero_at_close(false, || assert!(!budget_zero_at_close()));
            assert!(budget_zero_at_close());
        });
        assert_eq!(
            super::tests::BUDGET_AT_CLOSE.with(std::cell::Cell::get),
            None
        );
    }
}
