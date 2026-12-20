//! The submission and list work of the processor: what it counts once a
//! second, and the switches of the ports from the forks that change it.
//!
//! Why the counts: each switch here saves the processor (or the card a
//! barrier) a little, and each is in the class of change (submission order,
//! list boundaries, state across submissions) that cost us a week of flicker
//! before. They stay off until a measured run shows the work they save is
//! there on this title, and the counts say how much of it there is: lists per
//! frame and per submission (prelude lists alone), translations that held
//! only state, title submissions whose lists were still being translated
//! when a cut at a memory wait was known, and the bytes of the alias pool's
//! zeroing done by a clear and by a copy.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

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

/// A pure-state recording was marked done without a list of ours.
#[allow(dead_code)]
pub(crate) fn empty_elided() {
    THIN[ELIDED].fetch_add(1, Relaxed);
}

/// A title submission's lists had a cut at a memory wait and some lists
/// before the cut were still being translated when it was known.
pub(crate) fn cut_in_flight() {
    THIN[CUT_IN_FLIGHT].fetch_add(1, Relaxed);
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
    if lists[SUBMISSIONS] == 0 && thin.iter().all(|&n| n == 0) && zeroed.iter().all(|&n| n == 0) {
        return;
    }
    let per = |n: u64| n as f64 / frames.max(1.0);
    tracing::debug!(
        "submission CPU per frame: {:.1} submissions of title lists sending {:.1} host lists ({:.1} a submission), of them \
         {:.1} prelude lists and {:.2} copy-back lists; deferred recordings with only state commands {:.1} (of them {:.1} \
         elided), submissions waiting on translations ahead of a cut at a memory wait {:.2}; alias pool zeroed by clears \
         {:.2} MB, by copies {:.2} MB",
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
    );
}
