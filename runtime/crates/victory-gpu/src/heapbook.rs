//! `VICTORY_HEAP_BREAKDOWN=1`: who holds the process heap, in release
//! builds (1E of `docs/memory-and-remap-review.md`).
//!
//! The `memory breakdown` line says the process heap's committed and
//! allocated bytes (`HeapSummary`), 3.5 GB on Series S, but not whose they
//! are: Rust's allocator (`std::alloc::System`) and the graphics runtime,
//! the driver and FidelityFX all allocate from the same heap. Diagnostics
//! builds count ours in `copystat::Counting`; this is the same count for
//! release builds, behind a switch read without allocating on the first
//! allocation of the process, so every block is counted from the start
//! and none is released uncounted. Off, each allocation costs one load.
//!
//! The parts of ours named apart ([`Part`]) are noted by the code that
//! allocates them: the title's heaps and descriptor heaps given out of our
//! allocator, and the title's audio memory.

use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicU64, AtomicU8, AtomicUsize};

/// Parts of our allocations named in the line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// The title's D3D12 heaps and descriptor heaps from our allocator
    /// (`resource::Memory`).
    TitleHeaps = 0,
    /// The title's audio memory (`ApuAlloc`, `XApuConnect`).
    TitleAudio = 1,
}

const PARTS: usize = 2;
/// Sizes of block counted apart: under 4 KiB, to 64 KiB, to 1 MiB, larger.
const CLASSES: usize = 4;
/// Blocks of this size and more are listed one by one.
const BIG: usize = 32 << 20;
const BIGS: usize = 64;
const BANKS: usize = 32;

/// One set of counters per thread group: bytes then blocks per class.
struct Bank([AtomicU64; CLASSES * 2]);

/// Our blocks alive now, by size class.
struct Counts {
    banks: [Bank; BANKS],
    parts: [AtomicU64; PARTS],
    big_at: [AtomicUsize; BIGS],
    big_bytes: [AtomicU64; BIGS],
    /// The most bytes of ours alive at once (sampled with each line).
    peak: AtomicU64,
}

impl Counts {
    const fn new() -> Self {
        Counts {
            banks: [const { Bank([const { AtomicU64::new(0) }; CLASSES * 2]) }; BANKS],
            parts: [const { AtomicU64::new(0) }; PARTS],
            big_at: [const { AtomicUsize::new(0) }; BIGS],
            big_bytes: [const { AtomicU64::new(0) }; BIGS],
            peak: AtomicU64::new(0),
        }
    }

    fn count(&self, bank: usize, at: usize, size: usize, made: bool) {
        let class = class(size);
        let b = &self.banks[bank % BANKS].0;
        if made {
            b[class].fetch_add(size as u64, Relaxed);
            b[CLASSES + class].fetch_add(1, Relaxed);
        } else {
            b[class].fetch_sub(size as u64, Relaxed);
            b[CLASSES + class].fetch_sub(1, Relaxed);
        }
        if size >= BIG {
            for (place, bytes) in self.big_at.iter().zip(&self.big_bytes) {
                if made {
                    if place.compare_exchange(0, at, Relaxed, Relaxed).is_ok() {
                        bytes.store(size as u64, Relaxed);
                        return;
                    }
                } else if place.load(Relaxed) == at {
                    bytes.store(0, Relaxed);
                    place.store(0, Relaxed);
                    return;
                }
            }
        }
    }

    /// Bytes and blocks per class, all banks together (a block made on one
    /// thread and released on another leaves one bank below zero: the
    /// sum is right).
    #[cfg_attr(all(windows, feature = "diagnostics"), allow(dead_code))]
    fn classes(&self) -> [[u64; 2]; CLASSES] {
        let mut out = [[0u64; 2]; CLASSES];
        for b in &self.banks {
            for (c, o) in out.iter_mut().enumerate() {
                o[0] = o[0].wrapping_add(b.0[c].load(Relaxed));
                o[1] = o[1].wrapping_add(b.0[CLASSES + c].load(Relaxed));
            }
        }
        out
    }

    fn big(&self) -> Vec<u64> {
        let mut sizes: Vec<u64> = self.big_bytes.iter().map(|b| b.load(Relaxed)).filter(|&b| b != 0).collect();
        sizes.sort_unstable_by(|a, b| b.cmp(a));
        sizes
    }

    fn part(&self, p: Part, bytes: u64, made: bool) {
        if made {
            self.parts[p as usize].fetch_add(bytes, Relaxed);
        } else {
            self.parts[p as usize].fetch_sub(bytes, Relaxed);
        }
    }
}

fn class(size: usize) -> usize {
    match size {
        0..0x1000 => 0,
        0x1000..0x1_0000 => 1,
        0x1_0000..0x10_0000 => 2,
        _ => 3,
    }
}

static COUNTS: Counts = Counts::new();

/// 0: not read yet, 1: off, 2: on.
static STATE: AtomicU8 = AtomicU8::new(0);

/// The switch, read once without allocating (this runs inside the
/// allocator, before `main`).
#[inline]
fn on() -> bool {
    match STATE.load(Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let on = read_switch();
            STATE.store(if on { 2 } else { 1 }, Relaxed);
            on
        }
    }
}

#[cfg(windows)]
fn read_switch() -> bool {
    use windows_sys::Win32::System::Environment::GetEnvironmentVariableW;
    const NAME: [u16; 23] = {
        let s = b"VICTORY_HEAP_BREAKDOWN\0";
        let mut out = [0u16; 23];
        let mut i = 0;
        while i < s.len() {
            out[i] = s[i] as u16;
            i += 1;
        }
        out
    };
    let mut value = [0u16; 8];
    // SAFETY: a terminated name and a sized buffer on the stack.
    let n = unsafe { GetEnvironmentVariableW(NAME.as_ptr(), value.as_mut_ptr(), value.len() as u32) } as usize;
    n < value.len() && switch_value(&value[..n])
}

#[cfg(not(windows))]
fn read_switch() -> bool {
    false
}

/// `1`, `on` or `true` (any case) turn it on.
fn switch_value(v: &[u16]) -> bool {
    let s: [u8; 8] = std::array::from_fn(|i| v.get(i).map_or(0, |&c| (c as u8).to_ascii_lowercase()));
    let len = v.len().min(8);
    matches!(&s[..len], b"1" | b"on" | b"true")
}

/// Whether the breakdown is counted in this run.
pub fn enabled() -> bool {
    on()
}

/// This thread's bank (nothing here allocates).
#[inline]
fn bank() -> usize {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    thread_local!(static MINE: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) });
    MINE.try_with(|mine| {
        if mine.get() == usize::MAX {
            mine.set(NEXT.fetch_add(1, Relaxed) % BANKS);
        }
        mine.get()
    })
    .unwrap_or(0)
}

/// Our allocations alive now, if they are counted in this run (diagnostics
/// builds always; release builds with the switch on).
pub(crate) fn ours() -> Option<u64> {
    #[cfg(all(windows, feature = "diagnostics"))]
    return Some(crate::copystat::own_classes().iter().map(|c| c[0]).fold(0, u64::wrapping_add));
    #[cfg(not(all(windows, feature = "diagnostics")))]
    return on().then(|| COUNTS.classes().iter().map(|c| c[0]).fold(0, u64::wrapping_add));
}

/// A part of ours named apart: `bytes` made (or released).
pub fn note(part: Part, bytes: u64, made: bool) {
    if on() {
        COUNTS.part(part, bytes, made);
    }
}

/// The system's allocator, every block counted in [`COUNTS`] while the
/// switch is on.
pub struct Book;

// SAFETY: every call goes to the system's allocator unchanged; only
// counters are kept beside it.
unsafe impl std::alloc::GlobalAlloc for Book {
    #[inline]
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        let at = unsafe { std::alloc::System.alloc(layout) };
        if !at.is_null() && on() {
            COUNTS.count(bank(), at as usize, layout.size(), true);
        }
        at
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: std::alloc::Layout) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        let at = unsafe { std::alloc::System.alloc_zeroed(layout) };
        if !at.is_null() && on() {
            COUNTS.count(bank(), at as usize, layout.size(), true);
        }
        at
    }

    #[inline]
    unsafe fn dealloc(&self, at: *mut u8, layout: std::alloc::Layout) {
        if on() {
            COUNTS.count(bank(), at as usize, layout.size(), false);
        }
        // SAFETY: the caller's contract, passed on.
        unsafe { std::alloc::System.dealloc(at, layout) };
    }

    #[inline]
    unsafe fn realloc(&self, at: *mut u8, layout: std::alloc::Layout, size: usize) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        let moved = unsafe { std::alloc::System.realloc(at, layout, size) };
        if !moved.is_null() && on() {
            let bank = bank();
            COUNTS.count(bank, at as usize, layout.size(), false);
            COUNTS.count(bank, moved as usize, size, true);
        }
        moved
    }
}

/// What the line is made of, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Split {
    /// Ours alive, then of it the parts named apart.
    ours: u64,
    title_heaps: u64,
    title_audio: u64,
    /// Shader containers, translations and the pipeline library's file.
    shaders: u64,
    /// The heap's allocated bytes not ours (graphics runtime, driver,
    /// other libraries), and its committed bytes not allocated (free
    /// space inside its segments).
    not_ours: u64,
    free_in_heap: u64,
    /// Ours beyond the heap's allocated bytes (ours allocated outside the
    /// summary, or the summary missing big blocks): 0 when it adds up.
    ours_beyond: u64,
}

fn split(heap: [u64; 2], ours: u64, parts: [u64; PARTS], shaders: u64) -> Split {
    let [committed, allocated] = heap;
    Split {
        ours,
        title_heaps: parts[Part::TitleHeaps as usize],
        title_audio: parts[Part::TitleAudio as usize],
        shaders,
        not_ours: allocated.saturating_sub(ours),
        free_in_heap: committed.saturating_sub(allocated),
        ours_beyond: ours.saturating_sub(allocated),
    }
}

fn mb(b: u64) -> u64 {
    b >> 20
}

fn text(heap: [u64; 2], s: &Split, classes: &[[u64; 2]; CLASSES], big: &[u64], peak: u64) -> String {
    let names = ["under 4 KiB", "4-64 KiB", "64 KiB-1 MiB", "1 MiB and more"];
    let by_class: Vec<String> = names
        .iter()
        .zip(classes)
        .map(|(n, c)| format!("{n} {} MB in {} blocks", mb(c[0]), c[1] as i64))
        .collect();
    let big: Vec<String> = big.iter().map(|&b| mb(b).to_string()).collect();
    let rest = s.ours.saturating_sub(s.title_heaps + s.title_audio + s.shaders);
    format!(
        "process heap {} MB committed ({} MB allocated). OURS (Rust, every crate) {} MB (peak {} MB): the title's heaps and descriptor \
         heaps {} MB, the title's audio memory {} MB, shader containers, translations and the pipeline library {} MB, the rest of ours {} MB; \
         by block size: {}; blocks of 32 MB and more: {}. NOT OURS (graphics runtime, driver, FidelityFX, other libraries) {} MB. \
         Free inside the heap's segments {} MB. Ours outside the heap's summary {} MB",
        mb(heap[0]),
        mb(heap[1]),
        mb(s.ours),
        mb(peak),
        mb(s.title_heaps),
        mb(s.title_audio),
        mb(s.shaders),
        mb(rest),
        by_class.join(", "),
        if big.is_empty() { "none".into() } else { big.join(", ") },
        mb(s.not_ours),
        mb(s.free_in_heap),
        mb(s.ours_beyond),
    )
}

/// The line `process heap breakdown (VICTORY_HEAP_BREAKDOWN)`, beside each
/// `memory breakdown` line. `heap` is `HeapSummary`'s committed and
/// allocated bytes; `shaders` what the pipeline module keeps.
pub(crate) fn line(heap: [u64; 2], shaders: u64) {
    if !on() {
        return;
    }
    // Diagnostics builds count ours in `copystat::Counting`, the allocator
    // there; [`Book`] counts nothing in them (the run of 2026-11-30 17:09
    // said "OURS 0 MB" and called all 2.5 GB of the heap not ours).
    #[cfg(all(windows, feature = "diagnostics"))]
    let classes = crate::copystat::own_classes();
    #[cfg(not(all(windows, feature = "diagnostics")))]
    let classes = COUNTS.classes();
    let ours: u64 = classes.iter().map(|c| c[0]).fold(0, u64::wrapping_add);
    let peak = COUNTS.peak.fetch_max(ours, Relaxed).max(ours);
    let parts = std::array::from_fn(|i| COUNTS.parts[i].load(Relaxed));
    let s = split(heap, ours, parts, shaders);
    let message = text(heap, &s, &classes, &COUNTS.big(), peak);
    tracing::info!(target: "victory_gpu::membreak", "process heap breakdown (VICTORY_HEAP_BREAKDOWN): {message}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_are_counted_by_size_and_big_ones_listed() {
        let c = Counts::new();
        c.count(0, 0x1000, 100, true);
        c.count(1, 0x2000, 8 << 10, true);
        c.count(2, 0x3000, 40 << 20, true);
        c.count(3, 0x4000, 64 << 20, true);
        // Released on another thread's bank: the sum stays right.
        c.count(5, 0x1000, 100, false);
        let k = c.classes();
        assert_eq!(k[0], [0, 0]);
        assert_eq!(k[1], [8 << 10, 1]);
        assert_eq!(k[3], [104 << 20, 2]);
        assert_eq!(c.big(), vec![64 << 20, 40 << 20]);
        c.count(0, 0x3000, 40 << 20, false);
        assert_eq!(c.big(), vec![64 << 20]);
        c.part(Part::TitleAudio, 5, true);
        c.part(Part::TitleAudio, 2, false);
        assert_eq!(c.parts[Part::TitleAudio as usize].load(Relaxed), 3);
    }

    #[test]
    fn the_heap_is_split_into_ours_and_the_rest() {
        let s = split([3500 << 20, 3000 << 20], 1200 << 20, [500 << 20, 100 << 20], 300 << 20);
        assert_eq!(s.not_ours, 1800 << 20);
        assert_eq!(s.free_in_heap, 500 << 20);
        assert_eq!(s.ours_beyond, 0);
        // More of ours than the summary says: never below zero.
        let s = split([100, 50], 80, [0, 0], 0);
        assert_eq!((s.not_ours, s.ours_beyond), (0, 30));
        let t = text([3500 << 20, 3000 << 20], &split([3500 << 20, 3000 << 20], 1200 << 20, [500 << 20, 100 << 20], 300 << 20), &[[0; 2]; 4], &[544 << 20], 0);
        assert!(t.contains("the rest of ours 300 MB"), "{t}");
        assert!(t.contains("NOT OURS (graphics runtime, driver, FidelityFX, other libraries) 1800 MB"), "{t}");
        assert!(t.contains("32 MB and more: 544"), "{t}");
    }

    #[test]
    fn switch_values() {
        let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        assert!(switch_value(&w("1")));
        assert!(switch_value(&w("ON")));
        assert!(switch_value(&w("true")));
        assert!(!switch_value(&w("0")));
        assert!(!switch_value(&w("")));
        assert!(!switch_value(&w("10")));
    }
}
