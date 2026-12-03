//! The runtime's own writes into title memory, kept in a ring for the crash
//! report (`VICTORY_WRITE_RING=1`, off by default).
//!
//! **Why.** A title crash on data it wrote itself and found changed (the
//! run of 2026-11-27 18:31: a list node in the tail of a recycled GPU block
//! whose `next`, always written 0, read as an address of the same heap)
//! cannot name who changed it from the dump: the title's minidump holds a
//! few hundred bytes around the registers, not the node. Every runtime path
//! that stores into title memory (what shaders wrote landing, copies run on
//! the CPU, texture readbacks, label writes, DirectStorage reads) notes the
//! range here; the unhandled-exception report lists the notes near the
//! faulting address and the registers' (`victory_loader::crash`).
//!
//! **How.** A fixed ring of [`SLOTS`] slots in static memory, written
//! without a lock: a note takes the next number (`fetch_add` on one
//! counter), stores its fields, then the number plus one as the slot's
//! sequence (release). A reader keeps a slot whose sequence is the same
//! before and after its fields were read; one being rewritten meanwhile is
//! left out. Off, a note is one relaxed load.
//!
//! **Canary** (always on): [`past_end`] says once per writer that it wrote
//! past the end of the range it was asked for, for the caller to log.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::{Acquire, Relaxed, Release}};

/// Who wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Writer {
    /// What shaders wrote, merged from a host copy (`victory_gpu::land`).
    Land = 1,
    /// What shaders wrote, put back from a host copy in the PC's memory
    /// (`victory_gpu::shadow`, `host::write_mapped`).
    Back = 2,
    /// A title copy (or a placed resource's bytes) run on the CPU
    /// (`host::copy_mapped` into title memory).
    CpuCopy = 3,
    /// A texture shaders wrote, tiled back into its title memory
    /// (`victory_gpu::texback`).
    TexBack = 4,
    /// A value a list's command stores at an address (labels, fences,
    /// timestamps: `queue::Written`).
    Label = 5,
    /// A DirectStorage read into its destination.
    DStorage = 6,
    /// Anything else of the runtime's.
    Other = 7,
    /// Not a write: a host view shaders write through, for the canary (its
    /// bytes past the title's view would land as shader writes).
    ShaderView = 8,
}

impl Writer {
    pub fn name(self) -> &'static str {
        match self {
            Writer::Land => "land (shader writes merged from a host copy)",
            Writer::Back => "back (shader writes put back from a host copy)",
            Writer::CpuCopy => "cpu copy (a title copy run on the CPU)",
            Writer::TexBack => "texback (a texture tiled back)",
            Writer::Label => "label (a value a command stores)",
            Writer::DStorage => "dstorage (a read into its destination)",
            Writer::Other => "other",
            Writer::ShaderView => "shader view (an unordered access view of a host copy)",
        }
    }

    fn from_u8(n: u8) -> Writer {
        match n {
            1 => Writer::Land,
            2 => Writer::Back,
            3 => Writer::CpuCopy,
            4 => Writer::TexBack,
            5 => Writer::Label,
            6 => Writer::DStorage,
            8 => Writer::ShaderView,
            _ => Writer::Other,
        }
    }

    const COUNT: usize = 9;
}

/// Slots in the ring (2 MiB of static memory, touched only when on).
pub const SLOTS: usize = 1 << 16;

struct Slot {
    /// The note's number plus one (0: never written).
    seq: AtomicU64,
    address: AtomicU64,
    /// Length (low 32 bits, saturated), writer (bits 32..40).
    what: AtomicU64,
    frame: AtomicU64,
}

static RING: [Slot; SLOTS] = [const {
    Slot { seq: AtomicU64::new(0), address: AtomicU64::new(0), what: AtomicU64::new(0), frame: AtomicU64::new(0) }
}; SLOTS];
static NEXT: AtomicU64 = AtomicU64::new(0);
static FRAME: AtomicU64 = AtomicU64::new(0);

/// 0: not read yet, 1: off, 2: on.
static STATE: AtomicU8 = AtomicU8::new(0);

/// Whether the ring is kept (`VICTORY_WRITE_RING=1`).
#[inline]
pub fn on() -> bool {
    match STATE.load(Relaxed) {
        2 => true,
        1 => false,
        _ => {
            let on = std::env::var_os("VICTORY_WRITE_RING").is_some_and(|v| v == "1");
            STATE.store(if on { 2 } else { 1 }, Relaxed);
            on
        }
    }
}

/// For tests and tools: switches the ring on or off.
pub fn set_on(on: bool) {
    STATE.store(if on { 2 } else { 1 }, Relaxed);
}

/// The title's present the notes from now on belong to.
#[inline]
pub fn set_frame(frame: u64) {
    FRAME.store(frame, Relaxed);
}

/// Notes `len` bytes the runtime wrote (or is about to write) at `address`
/// of title memory.
#[inline]
pub fn note(writer: Writer, address: usize, len: usize) {
    if on() {
        put(writer, address, len);
    }
}

#[inline(never)]
fn put(writer: Writer, address: usize, len: usize) {
    let n = NEXT.fetch_add(1, Relaxed);
    let slot = &RING[n as usize % SLOTS];
    // Being rewritten: a reader leaves it out.
    slot.seq.store(0, Relaxed);
    slot.address.store(address as u64, Relaxed);
    slot.what.store(len.min(u32::MAX as usize) as u64 | u64::from(writer as u8) << 32, Relaxed);
    slot.frame.store(FRAME.load(Relaxed), Relaxed);
    slot.seq.store(n + 1, Release);
}

/// A note read back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Note {
    /// Its number: later notes have larger ones.
    pub number: u64,
    pub address: usize,
    pub len: usize,
    pub writer: Writer,
    pub frame: u64,
}

impl Note {
    pub fn end(&self) -> usize {
        self.address.saturating_add(self.len)
    }
}

/// Notes since the ring was last full, newest first, whose bytes come
/// within `within` of `[address, address + len)`; at most `most`.
pub fn near(address: usize, len: usize, within: usize, most: usize) -> Vec<Note> {
    near_any(&[(address, len)], within, most).into_iter().map(|(note, _)| note).collect()
}

/// [`near`] for several ranges in one pass over the ring: each note with
/// the first of `targets` it comes near (its index), newest first.
pub fn near_any(targets: &[(usize, usize)], within: usize, most: usize) -> Vec<(Note, usize)> {
    let spans: Vec<(usize, usize)> = targets
        .iter()
        .map(|&(address, len)| (address.saturating_sub(within), address.saturating_add(len).saturating_add(within)))
        .collect();
    let mut found = Vec::new();
    for note in snapshot() {
        let end = note.end().max(note.address + 1);
        if let Some(i) = spans.iter().position(|&(from, to)| note.address < to && end > from) {
            found.push((note, i));
        }
    }
    found.sort_unstable_by(|a, b| b.0.number.cmp(&a.0.number));
    found.truncate(most);
    found
}

/// Every whole note the ring holds now.
fn snapshot() -> Vec<Note> {
    let mut found = Vec::new();
    for slot in &RING {
        let seq = slot.seq.load(Acquire);
        if seq == 0 {
            continue;
        }
        let at = slot.address.load(Relaxed) as usize;
        let what = slot.what.load(Relaxed);
        let frame = slot.frame.load(Relaxed);
        std::sync::atomic::fence(Acquire);
        if slot.seq.load(Relaxed) != seq {
            continue;
        }
        found.push(Note {
            number: seq - 1,
            address: at,
            len: (what & 0xffff_ffff) as usize,
            writer: Writer::from_u8((what >> 32) as u8),
            frame,
        });
    }
    found
}

/// Notes taken since the start (the ring keeps the last [`SLOTS`]).
pub fn taken() -> u64 {
    NEXT.load(Relaxed)
}

static PAST_END: [AtomicBool; Writer::COUNT] = [const { AtomicBool::new(false) }; Writer::COUNT];
static PAST_END_TIMES: [AtomicU64; Writer::COUNT] = [const { AtomicU64::new(0) }; Writer::COUNT];

/// The canary: a writer asked to write `[asked_from, asked_to)` writes
/// `[from, to)`. True the first time a writer goes outside the range it
/// was asked for (the caller logs it, with what it knows); counted always.
#[inline]
pub fn past_end(writer: Writer, asked_from: usize, asked_to: usize, from: usize, to: usize) -> bool {
    if from >= asked_from && to <= asked_to {
        return false;
    }
    PAST_END_TIMES[writer as usize].fetch_add(1, Relaxed);
    !PAST_END[writer as usize].swap(true, Relaxed)
}

/// Times each writer went past its range since the start, for the report.
pub fn past_end_counts() -> Vec<(Writer, u64)> {
    (1..Writer::COUNT as u8)
        .map(Writer::from_u8)
        .map(|w| (w, PAST_END_TIMES[w as usize].load(Relaxed)))
        .filter(|&(_, n)| n > 0)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One test owns the ring (the harness runs tests on threads).
    static RING_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn notes_near_an_address_come_back_newest_first() {
        let _owned = RING_TEST.lock().unwrap_or_else(|e| e.into_inner());
        set_on(true);
        set_frame(7);
        let base = 0x7777_0000_0000usize;
        note(Writer::Land, base + 0x70e0, 0x20);
        note(Writer::TexBack, base + 0x1_0000, 0x100);
        set_frame(8);
        note(Writer::CpuCopy, base + 0x7000, 0x100);
        let found = near(base + 0x70e8, 0x18, 0x40, 8);
        let writers: Vec<_> = found.iter().map(|n| (n.writer, n.frame)).collect();
        assert_eq!(writers, [(Writer::CpuCopy, 8), (Writer::Land, 7)]);
        assert_eq!(found[1].address, base + 0x70e0);
        assert_eq!(found[1].len, 0x20);
        // Far from anything noted.
        assert!(near(base + 0x5_0000, 8, 0x40, 8).is_empty());
        set_on(false);
        let before = taken();
        note(Writer::Land, base, 4);
        assert_eq!(taken(), before, "off: nothing is noted");
    }

    #[test]
    fn the_ring_keeps_the_last_notes_under_many_writers() {
        let _owned = RING_TEST.lock().unwrap_or_else(|e| e.into_inner());
        set_on(true);
        let base = 0x6666_0000_0000usize;
        let threads: Vec<_> = (0..4)
            .map(|t| {
                std::thread::spawn(move || {
                    for i in 0..SLOTS {
                        note(Writer::Land, base + t * 0x1000_0000 + i * 16, 16);
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        // The ring holds SLOTS of the 4 * SLOTS notes; whatever it holds is
        // whole (a note's fields are its own).
        let all = near(base, 4 * 0x1000_0000, 0, usize::MAX);
        assert!(all.len() <= SLOTS && all.len() > SLOTS / 2, "{}", all.len());
        assert!(all.iter().all(|n| n.len == 16 && n.writer == Writer::Land && (n.address - base) % 16 == 0));
        set_on(false);
    }

    /// The cost of a note, on and off (printed; `--nocapture` shows it).
    #[test]
    fn a_note_is_cheap() {
        let _owned = RING_TEST.lock().unwrap_or_else(|e| e.into_inner());
        let n = 2_000_000;
        let time = |on: bool, threads: usize| {
            set_on(on);
            let began = std::time::Instant::now();
            let handles: Vec<_> = (0..threads)
                .map(|t| {
                    std::thread::spawn(move || {
                        for i in 0..n {
                            note(Writer::Back, 0x5555_0000_0000 + t * 0x100_0000 + i * 8, 8);
                        }
                    })
                })
                .collect();
            for h in handles {
                h.join().unwrap();
            }
            began.elapsed().as_nanos() as f64 / n as f64
        };
        let off = time(false, 1);
        let one = time(true, 1);
        let four = time(true, 4);
        set_on(false);
        println!("a note: off {off:.1} ns, on {one:.1} ns on one thread, {four:.1} ns each on four at once");
        assert!(off < 50.0 && one < 2_000.0, "off {off} ns, on {one} ns");
    }

    #[test]
    fn the_canary_says_once_per_writer_and_counts_every_time() {
        assert!(!past_end(Writer::DStorage, 100, 200, 100, 200));
        assert!(!past_end(Writer::DStorage, 100, 200, 150, 160));
        assert!(past_end(Writer::DStorage, 100, 200, 100, 201));
        assert!(!past_end(Writer::DStorage, 100, 200, 99, 200));
        assert!(past_end_counts().contains(&(Writer::DStorage, 2)));
    }
}
