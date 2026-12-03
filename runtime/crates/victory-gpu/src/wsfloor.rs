//! A floor under the process's working set (`VICTORY_WS_FLOOR`; off).
//!
//! Kernel trace of the owner's run of 2026-11-28 14:01 (`xperf`, context
//! switches and wake-ups with stacks, the worst 21 s): the title's changes of
//! mapping (`NtUnmapViewOfSectionEx`, `NtMapViewOfSectionEx`) left the CPU on
//! a push lock (`WrPushLock`) some 2,500 times for 2.0 s in all, up to 6 ms
//! each, and in 98 % of them the thread that let them go on was one of the
//! System process's: Windows' working-set manager, trimming this process (the
//! RAM was nearly full), holds the working set's lock while it takes pages
//! out. In the same 21 s the process faulted 2.36 million pages back from the
//! standby and modified lists (`Transition`) and read 210,000 from the page
//! file (`HardFault`). Our own threads woke those changes almost never.
//!
//! With the floor the working set has a hard minimum
//! (`SetProcessWorkingSetSizeEx`, `QUOTA_LIMITS_HARDWS_MIN_ENABLE`): Windows
//! does not trim it below that. Every second the floor follows what the
//! working set holds, up to the cap: `VICTORY_WS_FLOOR=<MB>`, or `auto`, the
//! PC's memory less 12 GiB (the rest of the PC keeps that much). When the
//! system refuses a higher floor, no floor goes over 10 % under the refused
//! one for the rest of the run (but where locked pages hold it up): the next
//! look asks for that, or, refused with under 4 GiB of the PC's memory free,
//! the first look with that much free again. The maximum stays soft
//! (`QUOTA_LIMITS_HARDWS_MAX_DISABLE`) and is set over the working set. Every
//! change is said in a line.

use std::sync::OnceLock;

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;
/// The PC's memory `auto` leaves to the rest of it. (8 GiB was too little:
/// the run of 2026-11-28 14:05 held 20.7 GB under the floor with 1.1 GB of
/// the PC's memory free, and the card was lost in the second Windows refused
/// the next floor.)
const AUTO_LEAVES: u64 = 12 * GIB;
/// Below this much of the PC's memory free the floor gives back what is
/// missing and a GiB more, at once: the graphics driver needs the PC's memory
/// too (the card was lost at 1.1 GB free).
const FREE_MIN: u64 = 4 * GIB;
/// A change of the floor smaller than this is not made.
const STEP: u64 = 256 * MIB;
/// The lowest floor tried.
const LOWEST: u64 = GIB;

/// What `VICTORY_WS_FLOOR` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Asked {
    Off,
    Auto,
    Mib(u64),
}

pub(crate) fn parse(value: Option<&str>) -> Asked {
    match value.map(str::trim) {
        None | Some("" | "0" | "off") => Asked::Off,
        Some("auto") => Asked::Auto,
        Some(v) => v.parse::<u64>().map_or(Asked::Off, Asked::Mib),
    }
}

fn asked() -> Asked {
    static ASKED: OnceLock<Asked> = OnceLock::new();
    *ASKED.get_or_init(|| parse(std::env::var("VICTORY_WS_FLOOR").ok().as_deref()))
}

/// Whether `VICTORY_WS_FLOOR` asks for a floor, read as the floor reads it
/// (`off`, `0`, nothing or what does not parse: no floor).
pub fn floor_on() -> bool {
    asked() != Asked::Off
}

/// The cap for what is asked on a PC of `total` bytes of memory.
pub(crate) fn cap(asked: Asked, total: u64) -> u64 {
    match asked {
        Asked::Off => 0,
        Asked::Auto => total.saturating_sub(AUTO_LEAVES),
        Asked::Mib(mb) => mb.saturating_mul(MIB),
    }
}

/// The floor for a working set of `held` bytes under `cap` with `free` bytes
/// of the PC's memory free, on 64 MiB steps; [`LOWEST`] at least. Below
/// [`FREE_MIN`] free it gives back what is missing and a GiB more.
pub(crate) fn floor(held: u64, cap: u64, free: u64) -> u64 {
    let mut f = held.min(cap);
    if free < FREE_MIN {
        f = f.saturating_sub(FREE_MIN - free + GIB);
    }
    (f & !(64 * MIB - 1)).max(LOWEST)
}

/// Bytes of the title's pages locked in RAM (`VICTORY_LOCK_SECTIONS`,
/// `xmem::lock_range`): the floor never goes under them and a margin, or the
/// next lock is refused for the working set's quota (the run of 2026-11-28
/// 14:26 locked 47 MB and no more once the floor came down).
static LOCKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Room above the locked pages the floor keeps for the next locks.
const LOCK_MARGIN: u64 = 512 * MIB;

/// Held around every read and write of the process's working-set limits:
/// the floor's and the locks' raises (`xmem::lock_range`), so that neither
/// writes over a minimum the other has just set from a stale reading.
pub fn limits_lock() -> std::sync::MutexGuard<'static, ()> {
    static LIMITS: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LIMITS.lock().unwrap_or_else(|e| e.into_inner())
}

/// `bytes` more of the title's pages are locked in RAM.
pub fn note_locked(bytes: u64) {
    LOCKED.fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
}

/// `bytes` of the title's locked pages went (their section with them).
pub fn note_unlocked(bytes: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    let _ = LOCKED.fetch_update(Relaxed, Relaxed, |l| Some(l.saturating_sub(bytes)));
}

/// The floor for `held` under `cap` with `free` bytes free ([`floor`]), never
/// under `locked` and [`LOCK_MARGIN`] when anything is locked: [`floor_asked`]
/// with nothing refused.
#[cfg(test)]
pub(crate) fn floor_with_locked(held: u64, cap: u64, free: u64, locked: u64) -> u64 {
    floor_asked(held, cap, free, locked, u64::MAX)
}

/// The highest floor asked for once Windows refused the floor `refused`:
/// 10 % under it, on 64 MiB steps, [`LOWEST`] at least.
pub(crate) fn after_refusal(refused: u64) -> u64 {
    ((refused / 10 * 9) & !(64 * MIB - 1)).max(LOWEST)
}

/// The floor to ask for: [`floor`]'s for `held` under `cap` with `free`
/// bytes free, no higher than `ceiling` (what a refusal left,
/// [`after_refusal`]; `u64::MAX` without one), and never under `locked` and
/// [`LOCK_MARGIN`] when anything is locked.
///
/// The ceiling bounds the floor, not the cap the floor is worked out from:
/// as a cap, what the floor gives back under [`FREE_MIN`] came off it a
/// second time (a floor of 15,872 MB refused with 1.3 GB free was tried next
/// at 10,496 MB, where the line said 14,284 MB).
pub(crate) fn floor_asked(held: u64, cap: u64, free: u64, locked: u64, ceiling: u64) -> u64 {
    let f = floor(held, cap, free).min(ceiling.max(LOWEST));
    if locked == 0 { f } else { f.max((locked + LOCK_MARGIN).next_multiple_of(64 * MIB)) }
}

/// Whether the floor `now` is worth setting over `set`: lower at once,
/// higher by a [`STEP`] at least.
pub(crate) fn worth(now: u64, set: u64) -> bool {
    now < set || now >= set + STEP
}

/// Starts the thread that keeps the floor, once, if it is asked for.
pub fn start() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    if asked() == Asked::Off {
        return;
    }
    ONCE.call_once(|| {
        let _ = std::thread::Builder::new().name("victory-ws-floor".into()).spawn(keep);
    });
}

#[cfg(windows)]
fn keep() {
    use windows_sys::Win32::System::Memory::{
        GetProcessWorkingSetSizeEx, QUOTA_LIMITS_HARDWS_MAX_DISABLE, QUOTA_LIMITS_HARDWS_MIN_ENABLE,
        SetProcessWorkingSetSizeEx,
    };
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // The last floor set, the floors refused so far, and the highest floor
    // asked for since Windows refused a higher one ([`after_refusal`]).
    let (mut set, mut refused, mut ceiling) = (0u64, 0u32, u64::MAX);
    // A raise was refused while the PC was short of memory ([`FREE_MIN`]):
    // no other is asked until it has that much free again. (A raise asked at
    // every look of a shortage took 10 % off the ceiling each time, for the
    // rest of the run: three looks, and a floor of 12 GB in force came down
    // to 11.5 GB and stayed there with 10 GiB free.)
    let mut refused_short = false;
    loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
        // Every reading and the call under the lock the writers of the limits
        // take: the locks raise the minimum too (`xmem::lock_range`).
        let _limits = limits_lock();
        // SAFETY: plain data the calls fill in, for our own process.
        let (held, total, free, in_force) = unsafe {
            let mut c: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
            c.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb);
            let mut m: MEMORYSTATUSEX = std::mem::zeroed();
            m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
            GlobalMemoryStatusEx(&mut m);
            let (mut min, mut max, mut flags) = (0usize, 0usize, 0u32);
            let known = GetProcessWorkingSetSizeEx(GetCurrentProcess(), &mut min, &mut max, &mut flags) != 0;
            // (Without a reading of the minimum in force: the last floor set.)
            (c.WorkingSetSize as u64, m.ullTotalPhys, m.ullAvailPhys, if known { min as u64 } else { set })
        };
        if held == 0 || total == 0 {
            // No reading of the working set or of the PC's memory: nothing to
            // follow (a floor worked out from 0 would be the lowest, with a
            // maximum to match).
            continue;
        }
        refused_short &= free < FREE_MIN;
        let locked = LOCKED.load(std::sync::atomic::Ordering::Relaxed);
        let now = floor_asked(held, cap(asked(), total), free, locked, ceiling);
        if !worth(now, set) {
            continue;
        }
        // A raise is a floor over the minimum in force. A floor over the last
        // one that the minimum in force covers already (a lock raised it) is
        // not set: it would take the minimum down, under pages locked since
        // the last count, and Windows refuses that as it refuses a raise.
        let raise = now > in_force;
        if now > set && !raise {
            continue;
        }
        if raise && refused_short {
            continue;
        }
        // SAFETY: our own process; the maximum is soft, above the floor (one
        // equal to it is refused as invalid) and above the working set
        // (Windows trims the process to a maximum under it at this call:
        // `held` was read a moment ago, hence the room).
        let ok = unsafe {
            SetProcessWorkingSetSizeEx(
                GetCurrentProcess(),
                now as usize,
                (held.max(now) + STEP) as usize,
                QUOTA_LIMITS_HARDWS_MIN_ENABLE | QUOTA_LIMITS_HARDWS_MAX_DISABLE,
            )
        } != 0;
        if ok {
            tracing::info!(
                "working-set floor (VICTORY_WS_FLOOR): {} MB now, Windows does not trim the process below it \
                 (working set {} MB, the PC's memory free {} MB of {} MB; {refused} floors refused so far)",
                now / MIB,
                held / MIB,
                free / MIB,
                total / MIB
            );
            set = now;
        } else {
            let error = std::io::Error::last_os_error().raw_os_error();
            refused += 1;
            if raise {
                // Windows has no more to promise: 10 % under what it refused
                // from the next look on. (A floor in force above that comes
                // down to it then.)
                ceiling = ceiling.min(after_refusal(now));
                refused_short = free < FREE_MIN;
                if refused <= 5 {
                    tracing::warn!(
                        error,
                        "working-set floor (VICTORY_WS_FLOOR): {} MB refused; from the next look no floor over {} MB for the rest of the run (but where the locked pages hold it up){}",
                        now / MIB,
                        ceiling / MIB,
                        if refused_short { ", and none raised while the PC has under 4 GiB free" } else { "" }
                    );
                }
            } else if refused <= 5 {
                // A lower minimum is refused only under the pages locked
                // (more of them than were counted a moment ago): the next
                // look counts again. Nothing to learn from it for later
                // floors.
                tracing::warn!(
                    error,
                    "working-set floor (VICTORY_WS_FLOOR): lowering it to {} MB refused; tried again at the next look",
                    now / MIB
                );
            }
        }
    }
}

#[cfg(not(windows))]
fn keep() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_reads_off_auto_or_megabytes() {
        assert_eq!(parse(None), Asked::Off);
        assert_eq!(parse(Some("0")), Asked::Off);
        assert_eq!(parse(Some("auto")), Asked::Auto);
        assert_eq!(parse(Some(" 12000 ")), Asked::Mib(12000));
        assert_eq!(parse(Some("lots")), Asked::Off);
    }

    /// The floor follows the working set up to the cap; `auto` leaves the
    /// PC 12 GiB; nothing under 1 GiB; small changes are not made.
    #[test]
    fn the_floor_follows_the_working_set_up_to_the_cap() {
        let total = 31 * GIB;
        assert_eq!(cap(Asked::Auto, total), 19 * GIB);
        assert_eq!(cap(Asked::Mib(12000), total), 12000 * MIB);
        assert_eq!(cap(Asked::Off, total), 0);
        let plenty = 10 * GIB;
        assert_eq!(floor(16 * GIB + 5 * MIB, 19 * GIB, plenty), 16 * GIB);
        assert_eq!(floor(30 * GIB, 19 * GIB, plenty), 19 * GIB);
        assert_eq!(floor(512 * MIB, 19 * GIB, plenty), LOWEST);
        assert!(worth(16 * GIB, 0));
        assert!(!worth(16 * GIB + 100 * MIB, 16 * GIB));
        assert!(worth(16 * GIB + 300 * MIB, 16 * GIB));
        assert!(worth(16 * GIB - 64 * MIB, 16 * GIB), "lower at once");
    }

    /// Locked pages hold the floor up: never under them and the margin.
    #[test]
    fn the_floor_stays_over_the_locked_pages() {
        let held = 18 * GIB;
        // Short of memory, it would give back to 14 GiB...
        assert_eq!(floor(held, 19 * GIB, GIB), 14 * GIB);
        // ...but 15 GiB are locked: 15.5 GiB at least.
        assert_eq!(floor_with_locked(held, 19 * GIB, GIB, 15 * GIB), 15 * GIB + 512 * MIB);
        // Nothing locked: as before.
        assert_eq!(floor_with_locked(held, 19 * GIB, GIB, 0), floor(held, 19 * GIB, GIB));
        // Plenty free: the working set itself, already over the locked.
        assert_eq!(floor_with_locked(held, 19 * GIB, 10 * GIB, 5 * GIB), 18 * GIB);
    }

    /// A refused floor is tried 10 % lower, also while the PC is short of
    /// memory: what the floor gives back comes off once, not again off the
    /// lower figure. The locked pages hold the floor over it.
    #[test]
    fn a_refused_floor_is_tried_ten_percent_lower() {
        let (held, cap, free) = (20_000 * MIB, 19_648 * MIB, 1_344 * MIB);
        let refused = floor_asked(held, cap, free, 0, u64::MAX);
        assert_eq!(refused, 15_872 * MIB);
        let ceiling = after_refusal(refused);
        assert_eq!(ceiling, 14_272 * MIB);
        assert_eq!(floor_asked(held, cap, free, 0, ceiling), 14_272 * MIB, "not 10,496");
        // With plenty free: 10 % under the refused floor, and no higher.
        assert_eq!(floor_asked(held, cap, 10 * GIB, 0, ceiling), 14_272 * MIB);
        // A floor that is lower by itself is not touched.
        assert_eq!(floor_asked(16_000 * MIB, cap, 512 * MIB, 0, ceiling), 11_392 * MIB);
        // 15 GiB locked: 15.5 GiB at least, whatever was refused.
        assert_eq!(floor_asked(held, cap, free, 15 * GIB, ceiling), 15 * GIB + 512 * MIB);
        // Never under the lowest floor.
        assert_eq!(after_refusal(LOWEST), LOWEST);
        assert_eq!(floor_asked(held, cap, free, 0, 0), LOWEST);
        // Without a refusal: as before.
        assert_eq!(floor_asked(held, cap, free, 0, u64::MAX), floor(held, cap, free));
    }

    /// The run of 2026-11-28 14:05: 20.7 GB held with 1.1 GB of the PC's
    /// memory free. The floor now gives back 3.9 GB at once, and `auto`
    /// keeps 12 GiB of a 31 GB PC.
    #[test]
    fn short_of_free_memory_the_floor_gives_back() {
        let held = 20_700 * MIB;
        let low = floor(held, cap(Asked::Auto, 31_936 * MIB), 1_118 * MIB);
        assert!(low <= held - (4 * GIB - 1_118 * MIB) - GIB, "{}", low / MIB);
        assert_eq!(cap(Asked::Auto, 31 * GIB), 19 * GIB);
        assert_eq!(floor(held, 19 * GIB, 4 * GIB), 19 * GIB);
    }
}
