//! A compile nothing waits for starts only while the host has the memory it
//! may take (`REVIVE_COMPILE_ROOM`, on by default).
//!
//! The driver compiles inside this process: where its compiler (`amdxc64`,
//! NVIDIA's `ptxas`) finds no memory it may end the run, and nothing here can
//! catch that. So before a pipeline worker has the driver compile a pipeline
//! with no draw waiting, it looks whether Windows can still commit, and the
//! PC still hold, what this compile and those under way are reckoned to take
//! ([`reckoned`]), and leave a rest ([`FLOOR_COMMIT`], [`FLOOR_PHYSICAL`]). If
//! not, the worker stands until one of the others has ended.
//!
//! It only ever puts a compile off, and never turns one away: the pipeline is
//! made in every case, so nothing is left out of the picture. It never
//! stands:
//!
//! - for a pipeline a draw or dispatch asked for or the title bound, also one
//!   asked for while its worker stands here (looked at every [`LOOK_AGAIN`]);
//! - on the title's own threads, which only make what they wait for;
//! - for one loaded from its blob, which compiles nothing;
//! - while no other compile is under way, so that some compile always is;
//! - longer than [`LONGEST`], or where the memory is not known.
//!
//! Ported from Xiaohu 4.1.0's `pipeline/compile_room.rs`, after Darner by way
//! of Beddie, and the reckoning of its `pipeline/permits.rs` (all
//! GPL-3.0-or-later). Xiaohu refuses the compile with `E_OUTOFMEMORY` and has
//! it made later; here it waits instead.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

const MIB: u64 = 1 << 20;
/// Left of what Windows can commit once all compiles have what they are
/// reckoned to take.
const FLOOR_COMMIT: u64 = 512 * MIB;
/// The same of the PC's free memory: less, since past it Windows pages where
/// past the commit limit an allocation fails.
const FLOOR_PHYSICAL: u64 = 256 * MIB;
/// The least and the most one compile is reckoned to take.
const LEAST: u64 = 64 * MIB;
const MOST: u64 = 1024 * MIB;
/// The longest a compile is put off: twice the longest compile seen (14 s),
/// and well under the 180 s after which a stuck menu hold is let go.
const LONGEST: Duration = Duration::from_secs(30);
const LOOK_AGAIN: Duration = Duration::from_millis(5);

/// What the host can still give.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Free {
    commit: u64,
    physical: u64,
}

/// A compile under way: the worker's slot (`usize::MAX`: another thread's)
/// and what it is reckoned to take.
struct Entry {
    id: u64,
    slot: usize,
    bytes: u64,
}

/// The compiles under way.
struct Room {
    next: u64,
    entries: Vec<Entry>,
}

impl Room {
    const fn new() -> Room {
        Room { next: 0, entries: Vec::new() }
    }

    fn taken(&self) -> u64 {
        self.entries.iter().fold(0, |sum, e| sum.saturating_add(e.bytes))
    }

    fn add(&mut self, slot: usize, bytes: u64) -> u64 {
        self.next += 1;
        self.entries.push(Entry { id: self.next, slot, bytes });
        self.next
    }
}

static ROOM: Mutex<Room> = Mutex::new(Room::new());
/// Compiles put off, and the ms they stood.
static PUT_OFF: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = vx_core::switch::on_unless_off("REVIVE_COMPILE_ROOM");
        tracing::info!(
            on,
            "pipelines: a compile nothing waits for starts only while there is memory for it (REVIVE_COMPILE_ROOM=0: at once)"
        );
        on
    })
}

/// What compiling one of `kind` from `code` bytes of DXIL is reckoned to
/// take at its peak.
fn reckoned(kind: &str, code: usize) -> u64 {
    let per_byte = if kind == "graphics" { 2048 } else { 3072 };
    (code as u64).saturating_mul(per_byte).clamp(LEAST, MOST)
}

/// Whether one that takes `own` has room beside those that take `taken`.
fn fits(free: Free, taken: u64, own: u64) -> bool {
    let needed = taken.saturating_add(own);
    free.commit >= needed.saturating_add(FLOOR_COMMIT) && free.physical >= needed.saturating_add(FLOOR_PHYSICAL)
}

/// Whether a compile starts now: `waited_for`, something of the title stands
/// for it; `alone`, no other is under way; `stood`, how long it was put off.
fn starts(waited_for: bool, alone: bool, stood: Duration, free: Option<Free>, taken: u64, own: u64) -> bool {
    waited_for || alone || stood >= LONGEST || free.is_none_or(|free| fits(free, taken, own))
}

/// What Windows can still commit and the PC's free memory (about 1 us).
fn free() -> Option<Free> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: a struct of plain numbers, for which zero is valid.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: `m` is writable and has its length set.
    let known = unsafe { GlobalMemoryStatusEx(&mut m) } != 0 && m.ullTotalPageFile != 0;
    known.then_some(Free { commit: m.ullAvailPageFile, physical: m.ullAvailPhys })
}

/// A compile under way; over when it is dropped.
pub(super) struct UnderWay {
    room: &'static Mutex<Room>,
    id: u64,
}

impl Drop for UnderWay {
    fn drop(&mut self) {
        self.room.lock().entries.retain(|e| e.id != self.id);
    }
}

/// Before the driver compiles one of `kind` from `code` bytes of DXIL on this
/// thread: returns once there is room, or at once where it must not stand.
/// Held until the driver has answered.
pub(super) fn enter(kind: &str, code: usize) -> Option<UnderWay> {
    if !on() {
        return None;
    }
    let slot = super::make::worker_slot();
    Some(enter_in(&ROOM, slot, reckoned(kind, code), super::make::waited_for_now, free))
}

fn enter_in(
    room: &'static Mutex<Room>,
    slot: usize,
    own: u64,
    waited_for: impl Fn() -> bool,
    free: impl Fn() -> Option<Free>,
) -> UnderWay {
    let began = Instant::now();
    let mut stood = Duration::ZERO;
    loop {
        // Before the room's lock: it takes the queue's.
        let waited_for = waited_for();
        {
            let mut held = room.lock();
            let taken = held.taken();
            if starts(waited_for, held.entries.is_empty(), stood, free(), taken, own) {
                let id = held.add(slot, own);
                drop(held);
                if !stood.is_zero() {
                    say(began.elapsed(), own, taken, waited_for);
                }
                return UnderWay { room, id };
            }
        }
        std::thread::sleep(LOOK_AGAIN);
        stood = began.elapsed();
    }
}

/// The worker at `slot` never comes back from the driver
/// (`super::make::lost`): what its compile was reckoned to take is no longer
/// held against the others.
pub(super) fn lost(slot: usize) {
    lost_in(&ROOM, slot);
}

fn lost_in(room: &Mutex<Room>, slot: usize) {
    if slot != usize::MAX {
        room.lock().entries.retain(|e| e.slot != slot);
    }
}

/// Says a compile was put off: the first 8 and then each power of two.
#[cold]
fn say(stood: Duration, own: u64, taken: u64, waited_for: bool) {
    let ms = u64::try_from(stood.as_millis()).unwrap_or(u64::MAX);
    let n = PUT_OFF[0].fetch_add(1, Relaxed) + 1;
    let total_ms = PUT_OFF[1].fetch_add(ms, Relaxed).saturating_add(ms);
    if n > 8 && !n.is_power_of_two() {
        return;
    }
    let free = free();
    tracing::info!(
        n,
        ms,
        total_ms,
        own_mib = own / MIB,
        under_way_mib = taken / MIB,
        free_commit_mib = free.map(|f| f.commit / MIB),
        free_memory_mib = free.map(|f| f.physical / MIB),
        then_asked_for = waited_for,
        "pipelines: a compile nothing waited for was put off for want of memory, and is made now \
         (REVIVE_COMPILE_ROOM=0: never put off)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    const ROOMY: Option<Free> = Some(Free { commit: 64 << 30, physical: 32 << 30 });
    const NONE_LEFT: Option<Free> = Some(Free { commit: 0, physical: 0 });

    fn a_room() -> &'static Mutex<Room> {
        Box::leak(Box::new(Mutex::new(Room::new())))
    }

    #[test]
    fn a_compile_is_reckoned_by_its_kind_and_code() {
        assert_eq!(reckoned("graphics", 0), LEAST, "not known: the least");
        assert_eq!(reckoned("graphics", 100 << 10), 200 * MIB);
        assert_eq!(reckoned("compute", 100 << 10), 300 * MIB);
        assert_eq!(reckoned("mesh", 100 << 10), 300 * MIB);
        assert_eq!(reckoned("compute", 16 << 20), MOST);
        assert_eq!(reckoned("compute", usize::MAX), MOST);
    }

    #[test]
    fn room_is_needed_for_all_and_a_rest_of_commit_and_of_memory() {
        let free = |commit: u64, physical: u64| Free { commit: commit * MIB, physical: physical * MIB };
        // 300 under way, 200 asked for.
        assert!(fits(free(1012, 756), 300 * MIB, 200 * MIB));
        assert!(!fits(free(1011, 8192), 300 * MIB, 200 * MIB), "commit short");
        assert!(!fits(free(8192, 755), 300 * MIB, 200 * MIB), "memory short");
        assert!(!fits(free(8192, 8192), u64::MAX, u64::MAX), "no sum wraps");
    }

    #[test]
    fn only_one_nothing_waits_for_is_ever_put_off() {
        let short = |waited_for, alone, stood| starts(waited_for, alone, stood, NONE_LEFT, MIB, LEAST);
        assert!(!short(false, false, Duration::ZERO));
        assert!(short(true, false, Duration::ZERO), "a draw waits for it");
        assert!(short(false, true, Duration::ZERO), "one compile is always under way");
        assert!(!short(false, false, LONGEST - Duration::from_millis(1)));
        assert!(short(false, false, LONGEST), "put off for so long at most");
        assert!(starts(false, false, Duration::ZERO, None, MIB, LEAST), "memory not known");
        assert!(starts(false, false, Duration::ZERO, ROOMY, MIB, LEAST));
    }

    #[test]
    fn what_is_under_way_is_given_back() {
        let room = a_room();
        let a = enter_in(room, 0, 100 * MIB, || false, || ROOMY);
        let b = enter_in(room, usize::MAX, 200 * MIB, || true, || NONE_LEFT);
        assert_eq!(room.lock().taken(), 300 * MIB);
        drop(a);
        assert_eq!(room.lock().taken(), 200 * MIB);
        drop(b);
        assert!(room.lock().entries.is_empty());
    }

    #[test]
    fn a_worker_the_compiler_crashed_under_holds_no_room() {
        let room = a_room();
        std::mem::forget(enter_in(room, 3, LEAST, || false, || ROOMY));
        let other = enter_in(room, usize::MAX, LEAST, || true, || ROOMY);
        lost_in(room, usize::MAX);
        assert_eq!(room.lock().entries.len(), 2, "no slot names every other thread");
        lost_in(room, 3);
        assert_eq!(room.lock().taken(), LEAST);
        drop(other);
        assert!(room.lock().entries.is_empty());
    }

    /// Starts a second compile beside one under way with no memory left, and
    /// says whether it is still put off after 100 ms.
    fn beside_one(asked: &Arc<AtomicBool>) -> (UnderWay, std::thread::JoinHandle<Duration>, bool) {
        let room = a_room();
        let first = enter_in(room, 0, LEAST, || false, || NONE_LEFT);
        let asked = asked.clone();
        let began = Instant::now();
        let second = std::thread::spawn(move || {
            drop(enter_in(room, 1, LEAST, || asked.load(Relaxed), || NONE_LEFT));
            began.elapsed()
        });
        std::thread::sleep(Duration::from_millis(100));
        let put_off = !second.is_finished();
        (first, second, put_off)
    }

    #[test]
    fn a_draw_that_asks_for_one_put_off_has_it_made_at_once() {
        let asked = Arc::new(AtomicBool::new(false));
        let (first, second, put_off) = beside_one(&asked);
        assert!(put_off);
        asked.store(true, Relaxed);
        assert!(second.join().unwrap() < Duration::from_secs(5), "the first is still under way");
        drop(first);
    }

    #[test]
    fn one_put_off_is_made_once_the_other_has_ended() {
        let (first, second, put_off) = beside_one(&Arc::default());
        assert!(put_off);
        drop(first);
        assert!(second.join().unwrap() < Duration::from_secs(5));
    }

    #[test]
    fn this_pc_tells_its_memory() {
        let free = free().expect("GlobalMemoryStatusEx");
        assert!(free.commit > 0 && free.physical > 0, "{free:?}");
    }
}
