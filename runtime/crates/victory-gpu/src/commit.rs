//! The system's commit as a budget of its own (`VICTORY_COMMIT_FLOOR_MB`),
//! apart from physical RAM (`crate::residency`).
//!
//! Commit is what Windows has promised to back with RAM or the page file:
//! every private page of every process, committed or not touched yet, and
//! the page-file-backed sections. When it runs out, allocations fail and
//! processes die. The owner's ray-tracing run of 2026-11-27 17:58 had 2,186
//! MB of a 72,896 MB limit left, while 899 MB of RAM were free: this process
//! held 30.7 GB of private commit and 7.5 GB of shared commit (the title's
//! physical pages), and the card's 12 GB in use was charged to it a second
//! time (`crate::memprobe`: every allocation of ours in the card's memory is
//! backed by as much write-combined private commit).
//!
//! Below the floor (the larger of 4 GiB and 6 % of the limit, unless
//! `VICTORY_COMMIT_FLOOR_MB` says another; `0`: never) the process is
//! **short of commit** until it has 2 GiB more than the floor again. While
//! short, once a second, what is ours goes in order of cheapness
//! ([`shed`]): empty staging blocks, spare scratch chunks, spare command
//! allocators and indirect batch buffers, idle host lists, the snapshot
//! pool, empty texture blocks and the open block of card buffers (both
//! charged twice), idle windows on the card (charged twice; none go there
//! meanwhile); and the card's texture line comes down by
//! `VICTORY_COMMIT_CARD_POINTS` (10) points, so idle textures go and
//! sparse blocks drain: every byte off the card is a byte of commit. Below
//! half the floor (**critical**) no new arena of ray-tracing structures is
//! made either (`crate::shadow::by_address`): its pages would be missing
//! (rays read zeros there) rather than the process killed.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

/// The system's commit: in use, the limit, the peak, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct System {
    pub(crate) total: u64,
    pub(crate) limit: u64,
    pub(crate) peak: u64,
}

impl System {
    pub(crate) fn left(&self) -> u64 {
        self.limit.saturating_sub(self.total)
    }
}

/// The system's commit now (`GetPerformanceInfo`).
#[cfg(windows)]
pub(crate) fn system() -> Option<System> {
    use windows_sys::Win32::System::ProcessStatus::{K32GetPerformanceInfo, PERFORMANCE_INFORMATION};
    // SAFETY: plain data the call fills in.
    let mut info: PERFORMANCE_INFORMATION = unsafe { std::mem::zeroed() };
    info.cb = size_of::<PERFORMANCE_INFORMATION>() as u32;
    // SAFETY: a sized structure.
    if unsafe { K32GetPerformanceInfo(&mut info, info.cb) } == 0 {
        return None;
    }
    let page = info.PageSize as u64;
    Some(System { total: info.CommitTotal as u64 * page, limit: info.CommitLimit as u64 * page, peak: info.CommitPeak as u64 * page })
}

/// The floor for a commit limit of `limit` bytes, or `set` MiB (0: none).
pub(crate) fn floor_for(limit: u64, set: Option<u64>) -> u64 {
    match set {
        Some(mb) => mb * MIB,
        None => (4 * GIB).max(limit / 100 * 6),
    }
}

/// What it is to be short of commit, after `was`, with `left` bytes left
/// and the floor at `floor`: in below the floor, out above it and 2 GiB.
pub(crate) fn next_short(was: bool, left: u64, floor: u64) -> bool {
    if floor == 0 {
        return false;
    }
    if was { left < floor.saturating_add(2 * GIB) } else { left < floor }
}

/// Whether `left` bytes are critical: under half the floor.
pub(crate) fn critical_at(left: u64, floor: u64) -> bool {
    floor > 0 && left < floor / 2
}

fn floor_set() -> Option<u64> {
    static SET: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *SET.get_or_init(|| std::env::var("VICTORY_COMMIT_FLOOR_MB").ok().and_then(|v| v.trim().parse().ok()))
}

/// Points of the budget the card's texture line comes down by while short
/// (`VICTORY_COMMIT_CARD_POINTS`, 10).
pub(crate) fn card_points() -> u64 {
    if !short() {
        return 0;
    }
    static POINTS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *POINTS.get_or_init(|| std::env::var("VICTORY_COMMIT_CARD_POINTS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(10).min(40))
}

static SHORT: AtomicBool = AtomicBool::new(false);
static CRITICAL: AtomicBool = AtomicBool::new(false);
/// Since the start: times short, seconds short, bytes shed (as counted by
/// what shed them), new ray-tracing arenas refused.
pub(crate) static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
const TIMES: usize = 0;
const SECONDS: usize = 1;
const SHED: usize = 2;
pub(crate) const ARENAS_REFUSED: usize = 3;

/// Whether the process is short of commit now.
pub(crate) fn short() -> bool {
    SHORT.load(Relaxed)
}

/// Whether commit is critical now.
pub(crate) fn critical() -> bool {
    CRITICAL.load(Relaxed)
}

/// For the memory line: times short, seconds short, bytes shed, arenas refused.
pub(crate) fn counts() -> [u64; 4] {
    COUNTS.each_ref().map(|a| a.load(Relaxed))
}

/// Once a second (`crate::host::sweep`): samples, says when it goes short
/// or comes out, and sheds while short.
#[cfg(windows)]
pub(crate) fn tick() {
    let Some(s) = system() else { return };
    let left = s.left();
    let floor = floor_for(s.limit, floor_set());
    let was = short();
    let now = next_short(was, left, floor);
    SHORT.store(now, Relaxed);
    CRITICAL.store(now && critical_at(left, floor), Relaxed);
    if now && !was {
        COUNTS[TIMES].fetch_add(1, Relaxed);
    }
    if !now {
        if was {
            tracing::info!(
                left_mb = left >> 20,
                floor_mb = floor >> 20,
                shed_mb = COUNTS[SHED].load(Relaxed) >> 20,
                "commit short no more (crate::commit)"
            );
        }
        return;
    }
    COUNTS[SECONDS].fetch_add(1, Relaxed);
    let seconds = COUNTS[SECONDS].load(Relaxed);
    let shed = if !was || seconds.is_multiple_of(SHED_EVERY_S) { shed() } else { 0 };
    COUNTS[SHED].fetch_add(shed, Relaxed);
    // Said when it begins and every 30 s while it lasts.
    if !was || seconds.is_multiple_of(30) {
        let ours = crate::membreak::our_commit();
        tracing::warn!(
            left_mb = left >> 20,
            total_mb = s.total >> 20,
            limit_mb = s.limit >> 20,
            floor_mb = floor >> 20,
            critical = critical(),
            ours_private_mb = ours[0] >> 20,
            ours_shared_mb = ours[1] >> 20,
            others_mb = s.total.saturating_sub(ours[0] + ours[1]) >> 20,
            card_charged_mb = ours[2] >> 20,
            shed_now_mb = shed >> 20,
            shed_mb = COUNTS[SHED].load(Relaxed) >> 20,
            card_line_down_points = card_points(),
            "commit short: what is ours goes (spares, staging, idle lists, snapshot pool, empty card blocks, windows on the card, idle textures; crate::commit)"
        );
    }
}

/// [`shed`], for the PC short of RAM (`crate::host::ram_short_shed`); not
/// counted as commit-short's.
#[cfg(windows)]
pub(crate) fn shed_for_ram() -> u64 {
    shed()
}

/// What goes while short, in order of cheapness: bytes let go (those the
/// steps can count).
#[cfg(windows)]
fn shed() -> u64 {
    let mut bytes = 0;
    bytes += crate::pool::shed_staging();
    bytes += crate::host::shed_spares();
    bytes += crate::host::shed_send_spares();
    bytes += crate::list::shed_idle();
    bytes += crate::shadow::shed_snapshot_pool();
    bytes += crate::pool::shed_card_blocks();
    // Windows on the card and idle textures: `crate::vram`'s plan, with the
    // line lower (`card_points`), at its own sweep.
    bytes
}

/// Whether the spares kept "just in case" follow the commit left
/// (`VICTORY_SPARES_BY_COMMIT=1`; off unless set): send memory spares and
/// list scratch spares are scaled by [`spares_for`], and send spares unused
/// for 10 s go.
pub(crate) fn spares_by_commit() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SPARES_BY_COMMIT").is_some_and(|v| v == "1"))
}

/// Of `most` bytes of spares, what may be kept with `left` bytes of commit
/// left: none under 4 GiB, a quarter under 8, half under 16, all from 16 on
/// (none known: all).
pub(crate) fn spares_for(most: u64, left: Option<u64>) -> u64 {
    match left {
        None => most,
        Some(l) if l < 4 * GIB => 0,
        Some(l) if l < 8 * GIB => most / 4,
        Some(l) if l < 16 * GIB => most / 2,
        Some(_) => most,
    }
}

/// [`spares_for`] with the commit left now, if [`spares_by_commit`]; else
/// `most`; never under `floor` (at most `most`): a pool of things made and
/// let go hundreds of times a second keeps a few, since making them again
/// takes the commit at once all the same (the run of 2026-11-27 21:27 kept
/// no read-back buffer with 3.6 GB of commit left, and made 284 a second).
#[cfg(windows)]
pub(crate) fn spares_now(most: u64, floor: u64) -> u64 {
    if !spares_by_commit() {
        return most;
    }
    spares_floored(most, floor, system().map(|s| s.left()))
}

/// [`spares_for`], never under `floor` (and never over `most`).
pub(crate) fn spares_floored(most: u64, floor: u64, left: Option<u64>) -> u64 {
    spares_for(most, left).max(floor.min(most))
}

/// What spares keep while short of commit, by kind: read-back buffers,
/// send memory, list scratch chunks.
pub(crate) const FLOOR_READ_BACKS: u64 = 32 << 20;
pub(crate) const FLOOR_SEND: u64 = 64 << 20;
pub(crate) const FLOOR_SCRATCH: u64 = 32 << 20;

/// Seconds between two sheddings while short (the first goes at once):
/// shed every second, what was let go was made again the next (35 GB shed in
/// 279 s of the run of 2026-11-27 21:27).
const SHED_EVERY_S: u64 = 15;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spares_keep_their_floor() {
        assert_eq!(spares_floored(64 * MIB, 32 * MIB, Some(3 * GIB)), 32 * MIB);
        assert_eq!(spares_floored(64 * MIB, 32 * MIB, Some(20 * GIB)), 64 * MIB);
        assert_eq!(spares_floored(16 * MIB, 32 * MIB, Some(3 * GIB)), 16 * MIB);
        assert_eq!(spares_floored(768 * MIB, 64 * MIB, Some(6 * GIB)), 192 * MIB);
    }

    #[test]
    fn spares_shrink_with_the_commit_left() {
        let most = 768 * MIB;
        assert_eq!(spares_for(most, None), most);
        assert_eq!(spares_for(most, Some(2186 * MIB)), 0);
        assert_eq!(spares_for(most, Some(6 * GIB)), 192 * MIB);
        assert_eq!(spares_for(most, Some(12 * GIB)), 384 * MIB);
        assert_eq!(spares_for(most, Some(39 * GIB)), most);
    }

    #[test]
    fn the_floor_is_four_gib_or_six_percent() {
        // The owner's limit: 31.9 GB of RAM and a 40 GB page file.
        assert_eq!(floor_for(72_896 * MIB, None) / MIB, 4373);
        assert_eq!(floor_for(32 * GIB, None), 4 * GIB);
        assert_eq!(floor_for(72_896 * MIB, Some(0)), 0);
        assert_eq!(floor_for(72_896 * MIB, Some(8192)), 8 * GIB);
    }

    #[test]
    fn short_comes_in_under_the_floor_and_goes_two_gib_over_it() {
        let floor = 4 * GIB;
        // The run: 2,186 MB left.
        assert!(next_short(false, 2186 * MIB, floor));
        assert!(!next_short(false, 5 * GIB, floor));
        assert!(next_short(true, 5 * GIB, floor));
        assert!(!next_short(true, 6 * GIB + 1, floor));
        assert!(!next_short(false, 0, 0));
        assert!(critical_at(1900 * MIB, floor));
        assert!(!critical_at(2186 * MIB, floor));
        assert!(!critical_at(0, 0));
    }

    #[cfg(windows)]
    #[test]
    fn the_system_says_its_commit() {
        let s = system().unwrap();
        assert!(s.limit > 0 && s.total > 0 && s.total <= s.limit && s.peak >= s.total);
    }
}
