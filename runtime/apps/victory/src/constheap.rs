//! A watch on the title's heap of per-instance shader constants
//! (`VICTORYX_CONSTANT_HEAP_WATCH`).
//!
//! Every shader of a drawable takes its constant buffers from one heap: a
//! lock-free bitmap allocator (title+0xF_9F00) over some 18 MiB of 16-byte
//! units, filled as drawables stream in. When no run of free units is left
//! the title's own code does not fail: it marks the whole heap used, hands
//! out the 16 bytes before the heap, and no caller checks, so constants are
//! written over other memory; a far camera with a narrow field of view is
//! where another runtime saw it run dry, ending in freezes of seconds, a
//! trap at title+0x3E4_2D40 or a device loss. Whether our freezes include
//! this is not known: nothing else shows how near a session comes.
//!
//! So a thread of ours counts the heap's free units four times a second
//! (reads only), says the lowest once a minute, warns when fewer than 5 %
//! were free, and the device-removal report says where the heap stood.
//! Nothing of the title changes.
//!
//! Ported from PengVIn bd66bed (`crates/pengvin-loader/src/constant_heap.rs`,
//! its watch alone; GPL-3.0-or-later).

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// The one build whose globals these are.
const KNOWN_BLAKE3: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// The allocator's globals, from the title's base: the bitmap (a pointer;
/// a set bit is a free unit), its length in 32-bit words, the units it
/// stands for, and the byte the title sets once all of it is made.
const BITMAP: usize = 0x760_E170;
const WORDS: usize = 0x760_E178;
const UNITS: usize = 0x760_E17C;
const MADE: usize = 0x760_E1E0;

/// More words than a heap under 2 GiB has (the allocator's offsets are
/// signed 32-bit): a count above it is not the allocator's.
const MOST_WORDS: u32 = 1 << 22;

const EVERY: Duration = Duration::from_millis(250);
const SAID_EVERY: Duration = Duration::from_secs(60);
/// Under this share free (in percent) the minute's line is a warning.
const LOW_PERCENT: u64 = 5;

static BASE: AtomicUsize = AtomicUsize::new(0);
static LOWEST: AtomicU32 = AtomicU32::new(u32::MAX);

/// The heap's free units and its size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Free {
    free: u32,
    units: u32,
}

impl Free {
    fn percent(self) -> u64 {
        u64::from(self.free) * 100 / u64::from(self.units.max(1))
    }
}

/// `VICTORYX_CONSTANT_HEAP_WATCH`: on unless `0` or an off word.
fn enabled(value: Option<&str>) -> bool {
    !matches!(value.map(|v| v.trim().to_ascii_lowercase()).as_deref(), Some("0" | "off" | "false" | "no"))
}

/// The free units in `bitmap`.
fn free_in(bitmap: &[AtomicU32]) -> u32 {
    bitmap.iter().map(|word| word.load(Ordering::Relaxed).count_ones()).sum()
}

/// The heap now, read from the globals at `base`, once the title has made
/// it.
///
/// # Safety
/// `base` is 0 or the mapped title image of the retail build.
unsafe fn free_at(base: usize) -> Option<Free> {
    if base == 0 {
        return None;
    }
    // SAFETY: the title's own globals, inside its image; it writes them once,
    // before it sets the made byte.
    let (made, bitmap, words, units) = unsafe {
        (
            ((base + MADE) as *const u8).read_volatile(),
            ((base + BITMAP) as *const usize).read_volatile(),
            ((base + WORDS) as *const u32).read_volatile(),
            ((base + UNITS) as *const u32).read_volatile(),
        )
    };
    if made == 0 || bitmap == 0 || words == 0 || words > MOST_WORDS || units == 0 {
        return None;
    }
    // SAFETY: the bitmap is `words` 32-bit words the title made once and
    // never gives back; it changes them with locked instructions, beside
    // which an atomic read sits.
    let bitmap = unsafe { std::slice::from_raw_parts(bitmap as *const AtomicU32, words as usize) };
    Some(Free { free: free_in(bitmap), units })
}

/// The device-removal report's note: where the heap stands and the lowest
/// any sample saw.
fn at_removal() -> String {
    // SAFETY: `BASE` is 0 or the retail image, which stays mapped.
    match unsafe { free_at(BASE.load(Ordering::Acquire)) } {
        Some(now) => format!(
            "the title's constant heap {} of {} units free ({} %), the lowest seen {}",
            now.free,
            now.units,
            now.percent(),
            LOWEST.load(Ordering::Relaxed).min(now.free)
        ),
        None => "the title's constant heap not made yet".to_owned(),
    }
}

/// The minute's line for the lowest sample.
fn say(lowest: Free) {
    if lowest.percent() < LOW_PERCENT {
        tracing::warn!(
            free = lowest.free,
            units = lowest.units,
            "constant heap: nearly full in the last minute; when it runs dry the title writes constants over other memory"
        );
    } else {
        tracing::info!(free = lowest.free, units = lowest.units, "constant heap: its lowest in the last minute");
    }
}

/// Starts the watch on the image at `base`, if it is the retail build.
pub fn install(hash: &str, base: usize) {
    if !enabled(std::env::var("VICTORYX_CONSTANT_HEAP_WATCH").ok().as_deref()) {
        return;
    }
    if !hash.eq_ignore_ascii_case(KNOWN_BLAKE3) {
        tracing::debug!("constant heap: not watched, no globals for this build");
        return;
    }
    BASE.store(base, Ordering::Release);
    vx_gpu::pipeline::notes_at_removal(at_removal);
    let spawned = std::thread::Builder::new().name("victoryx constant heap".into()).spawn(move || {
        let mut lowest: Option<Free> = None;
        let mut since = Instant::now();
        loop {
            std::thread::sleep(EVERY);
            // SAFETY: the retail image, mapped for the whole run.
            let Some(now) = (unsafe { free_at(base) }) else {
                continue;
            };
            LOWEST.fetch_min(now.free, Ordering::Relaxed);
            if lowest.is_none_or(|lowest| now.free < lowest.free) {
                lowest = Some(now);
            }
            if since.elapsed() >= SAID_EVERY {
                since = Instant::now();
                if let Some(lowest) = lowest.take() {
                    say(lowest);
                }
            }
        }
    });
    if let Err(e) = spawned {
        tracing::warn!("constant heap: not watched, no thread ({e})");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_watch_is_on_unless_turned_off() {
        assert!(enabled(None));
        assert!(enabled(Some("1")));
        assert!(!enabled(Some("0")));
        assert!(!enabled(Some("off")));
    }

    #[test]
    fn free_units_are_the_set_bits() {
        let bitmap = [AtomicU32::new(0), AtomicU32::new(u32::MAX), AtomicU32::new(0b1011)];
        assert_eq!(free_in(&bitmap), 35);
        assert_eq!(Free { free: 5, units: 100 }.percent(), 5);
        assert_eq!(Free { free: 4, units: 100 }.percent(), 4);
    }

    /// The globals read from an image of ours laid out as the title's.
    #[test]
    fn the_heap_is_read_once_made() {
        let bitmap = [AtomicU32::new(0xFF), AtomicU32::new(1)];
        let mut image = vec![0u8; MADE + 1];
        image[BITMAP..BITMAP + 8].copy_from_slice(&(bitmap.as_ptr() as usize).to_le_bytes());
        image[WORDS..WORDS + 4].copy_from_slice(&2u32.to_le_bytes());
        image[UNITS..UNITS + 4].copy_from_slice(&64u32.to_le_bytes());
        let base = image.as_ptr() as usize;
        // SAFETY: an image of ours, as large as the globals need.
        assert_eq!(unsafe { free_at(base) }, None, "not made yet");
        image[MADE] = 1;
        assert_eq!(unsafe { free_at(base) }, Some(Free { free: 9, units: 64 }));
        image[WORDS..WORDS + 4].copy_from_slice(&(MOST_WORDS + 1).to_le_bytes());
        assert_eq!(unsafe { free_at(base) }, None, "not the allocator's count");
        assert_eq!(unsafe { free_at(0) }, None);
    }
}
