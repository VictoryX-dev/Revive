//! A watch, and optionally a guard, on the title's record sets reaching
//! their 16-bit size (`VICTORYX_RECSET_GUARD=report|1|0`, default `report`).
//!
//! A record set (0x30 bytes: +8 its buffer, +0x24 the records, +0x26 the
//! bytes in use, +0x28 the capacity, +0x2A flags, u16 each) grows in
//! title+0x4DA_2E30: the new capacity is worked out in 32 bits but stored
//! with `mov [r14+28h], di` (title+0x4DA_2EB0), so a set whose live records
//! pass 0xFFE0 bytes gets a capacity of 0xE0 and the next pushes write some
//! 64 KiB below its buffer. Records of type 0x1A (48 bytes, pushed only by
//! title+0x4E4_E010) are never dropped by the compaction's deduplication, so
//! a long enough session reaches that at 1,365 of them and corrupts memory
//! somewhere else: the kind of late, scattered access violation no stack
//! explains. On the console the same code runs; whether its sessions get
//! there is not known.
//!
//! An entry hook on that pusher reads the set it pushes into. When the push
//! would take the live bytes past [`NEAR`]:
//! - `report` (default): the first such set is said once, with the frame,
//!   the time and the caller; nothing changes.
//! - `1`: the set's oldest live records are killed down to [`KEEP`] bytes
//!   with the title's own kill (title+0x4E4_E790) and the set compacted with
//!   its own compaction (title+0x529_6600), before the push. Records of one
//!   type are lost where retail would write over foreign memory.
//! - `0`: nothing is placed.
//!
//! Every instruction relied on is compared with the retail build's bytes
//! first; any other build places nothing.
//!
//! Ported from larp-more-better/larp-more-better 2f3d9c9
//! (`crates/larp-hle/src/recguard.rs`, GPL-3.0-or-later).

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use vx_loader::callhook::{self, Regs};

/// The one build whose bytes these are.
const KNOWN_BLAKE3: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// The type-0x1A pusher `(set, _, _, _) -> record` and its first whole
/// instructions (four pushes and `sub rsp, 28h`), which the hook displaces.
const PUSHER: usize = 0x04E4_E010;
const PUSHER_PROLOGUE: [u8; 9] = [0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x28];
/// The title's `record_kill(record)` and `set_compact(set)`.
const KILL: usize = 0x04E4_E790;
const COMPACT: usize = 0x0529_6600;
/// Where the pusher's one wrapper resumes after calling it; the wrapper's
/// caller's return address lies 0x40 above the pusher's own.
const WRAPPED_AT: usize = 0x04E4_DF4E;

/// What the guard relies on, compared before anything is placed.
const CHECKS: &[(usize, &[u8], &str)] = &[
    (
        PUSHER,
        &[
            0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x4D, 0x89, 0xCE, 0x4C, 0x89, 0xC3, 0x41, 0xB0, 0x1A,
            0x41, 0xB1, 0x20, 0x48, 0x89, 0xCE, 0xE8, 0x63, 0x4D, 0xF5, 0xFF,
        ],
        "the type-0x1a pusher",
    ),
    (
        KILL,
        &[
            0x56, 0x48, 0x83, 0xEC, 0x20, 0x0F, 0xB7, 0x41, 0x0C, 0xA9, 0x00, 0x10, 0x00, 0x00, 0x75, 0x1A, 0x25, 0xFF,
            0xEF, 0x00, 0x00, 0xC7, 0x41, 0x08, 0x00, 0x00, 0x00, 0x00, 0xC6, 0x41, 0x0F, 0x00, 0x66, 0x89, 0x41, 0x0C,
        ],
        "the record kill",
    ),
    (0x04E4_E7BA, &[0x48, 0x89, 0xCE, 0xE8, 0xDE, 0x34, 0xF8, 0xFF], "the record kill's release call"),
    (
        COMPACT,
        &[0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x18],
        "the set compaction",
    ),
    (0x04DA_2EAC, &[0x49, 0x89, 0x5E, 0x08, 0x66, 0x41, 0x89, 0x7E, 0x28], "the grow's 16-bit capacity store"),
    (0x04E4_E59E, &[0x80, 0xFB, 0x1A, 0x74, 0xB8], "the deduplication's type-0x1a exemption"),
    (0x04E4_DF49, &[0xE8, 0xC2, 0x00, 0x00, 0x00], "the pusher's wrapper's call"),
];

/// Live bytes past which a push is near the 16-bit end, and down to which
/// `1` kills.
const NEAR: u32 = 0xFF00;
const KEEP: u32 = 0x8000;
/// A record's header: its size at +0xE and its type (0: dead) at +0xF.
const HEADER: u64 = 0x10;
/// The largest record type the title has.
const MOST_TYPE: u8 = 0x24;
/// A type-0x1A record's bytes.
const PUSHED: u32 = 0x30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Report,
    Act,
}

/// `VICTORYX_RECSET_GUARD`: `report` when unset or empty, `1`/`on` acts,
/// `0`/off words place nothing; anything else is `report`.
fn parse(value: Option<&str>) -> Option<Mode> {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false" | "no") => None,
        Some("1" | "on" | "true" | "yes") => Some(Mode::Act),
        _ => Some(Mode::Report),
    }
}

/// A set's head as the title keeps it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Head {
    buffer: u64,
    count: u16,
    used: u16,
    cap: u16,
    flags: u16,
}

impl Head {
    fn from(bytes: &[u8; 0x30]) -> Self {
        let half = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
        Self {
            buffer: u64::from_le_bytes(bytes[8..16].try_into().expect("eight bytes")),
            count: half(0x24),
            used: half(0x26),
            cap: half(0x28),
            flags: half(0x2A),
        }
    }

    fn text(&self) -> String {
        format!(
            "{} records, {:#x} bytes used of {:#x}, flags {:#x}, buffer {:#x}",
            self.count, self.used, self.cap, self.flags, self.buffer
        )
    }
}

/// The records of a set from oldest to newest (the used bytes end at the
/// buffer's capacity), `(address, size, type)`, read through `header`;
/// `None` when the walk does not end exactly where the set says, which a
/// set the title is pushing into always does.
fn records(h: &Head, header: impl Fn(u64) -> [u8; 16]) -> Option<Vec<(u64, u8, u8)>> {
    if h.cap == 0
        || h.used > h.cap
        || h.buffer < 1 << 16
        || h.buffer >= 1 << 47
        || u64::from(h.count) * HEADER > u64::from(h.used)
    {
        return None;
    }
    let end = h.buffer + u64::from(h.cap);
    let mut at = end - u64::from(h.used);
    let mut found = Vec::with_capacity(usize::from(h.count));
    for _ in 0..h.count {
        if at + HEADER > end {
            return None;
        }
        let bytes = header(at);
        let (size, kind) = (bytes[0xE], bytes[0xF]);
        if u64::from(size) < HEADER || kind > MOST_TYPE || at + u64::from(size) > end {
            return None;
        }
        found.push((at, size, kind));
        at += u64::from(size);
    }
    (at == end).then_some(found)
}

/// The bytes of the live records (type not 0).
fn live(records: &[(u64, u8, u8)]) -> u32 {
    records.iter().filter(|r| r.2 != 0).map(|r| u32::from(r.1)).sum()
}

/// The oldest live records to kill so the live bytes are `keep` or fewer,
/// and the live bytes then left. A set grows down from its buffer's end, so
/// the oldest records are the last of [`records`]' list.
fn oldest_to_kill(records: &[(u64, u8, u8)], keep: u32) -> (Vec<u64>, u32) {
    let mut left = live(records);
    let mut kill = Vec::new();
    for &(at, size, kind) in records.iter().rev() {
        if left <= keep {
            break;
        }
        if kind != 0 {
            kill.push(at);
            left -= u32::from(size);
        }
    }
    (kill, left)
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static ACT: OnceLock<bool> = OnceLock::new();
static SINCE: OnceLock<Instant> = OnceLock::new();
static NEARS: AtomicU64 = AtomicU64::new(0);
static ACTED: AtomicU64 = AtomicU64::new(0);
static BROKEN: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// This thread is inside the guard's own calls of the title's kill and
    /// compaction.
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

/// Who called the pusher's wrapper, as an offset in the image, when the
/// pusher returns into it (its return address is in `ret_slot`).
fn caller(ret: u64, ret_slot: u64) -> Option<usize> {
    let base = BASE.load(Relaxed);
    if ret != (base + WRAPPED_AT) as u64 {
        return None;
    }
    // SAFETY: this thread's stack, the wrapper's frame above the pusher's
    // return address (checked to be the wrapper's above).
    let back = unsafe { ((ret_slot + 0x40) as *const u64).read_unaligned() } as usize;
    back.checked_sub(base)
}

/// What a near set calls for: the records to kill (`Act`), or nothing.
fn near(set: u64, h: &Head, from: Option<usize>) -> Option<Vec<u64>> {
    // SAFETY: the headers of the set's own records, inside its buffer as
    // `records` checks before each read.
    let Some(walked) = records(h, |at| unsafe { (at as *const [u8; 16]).read_volatile() }) else {
        if BROKEN.fetch_add(1, Relaxed) == 0 {
            tracing::warn!("recset guard: a set near its 16-bit end does not walk (nothing done): {}", h.text());
        }
        return None;
    };
    let live = live(&walked);
    if live + PUSHED <= NEAR {
        // Dead records the compaction will drop: not near after all.
        return None;
    }
    let n = NEARS.fetch_add(1, Relaxed) + 1;
    let (kill, left) = oldest_to_kill(&walked, KEEP);
    let act = ACT.get().copied().unwrap_or(false);
    if n == 1 || (act && n.is_power_of_two()) {
        tracing::warn!(
            "recset guard: set {set:#x} near its 16-bit end at frame {} ({:.1} s): {}, {live:#x} live; {} {} records \
             (to {left:#x} live); called from {}",
            vx_gpu::frame::current(),
            SINCE.get().map_or(0.0, |t| t.elapsed().as_secs_f64()),
            h.text(),
            if act { "dropping the oldest" } else { "VICTORYX_RECSET_GUARD=1 would drop the oldest" },
            kill.len(),
            from.map_or_else(|| "an unknown place".to_owned(), |at| format!("title+{at:#x}")),
        );
    } else if n.is_power_of_two() {
        tracing::debug!("recset guard: {n} pushes so far near a set's 16-bit end");
    }
    act.then_some(kill)
}

/// At the pusher's entry, on the pushing thread.
unsafe extern "C" fn pushing(regs: *mut Regs) {
    if BUSY.try_with(Cell::get).unwrap_or(true) {
        return;
    }
    // SAFETY: the thunk's saved registers; `ret` is the stack slot itself.
    let (set, ret, ret_slot) = unsafe { ((*regs).rcx, (*regs).ret, (&raw const (*regs).ret) as u64) };
    if set == 0 || set & 7 != 0 || set >= 1 << 47 {
        return;
    }
    // SAFETY: the set the title is about to push into on this thread.
    let h = Head::from(&unsafe { (set as *const [u8; 0x30]).read_volatile() });
    if u32::from(h.used) + PUSHED <= NEAR {
        return;
    }
    let Some(kill) = near(set, &h, caller(ret, ret_slot)) else {
        return;
    };
    let base = BASE.load(Relaxed);
    // SAFETY: the title's own kill and compaction (their bytes compared at
    // install), `(record)` and `(set)`, on the thread that owns the push.
    let (kill_record, compact): (unsafe extern "system" fn(u64), unsafe extern "system" fn(u64)) =
        unsafe { (std::mem::transmute(base + KILL), std::mem::transmute(base + COMPACT)) };
    let _ = BUSY.try_with(|busy| busy.set(true));
    for &record in &kill {
        // SAFETY: a live record of this set, found by the walk.
        unsafe { kill_record(record) };
    }
    // SAFETY: as above.
    unsafe { compact(set) };
    let _ = BUSY.try_with(|busy| busy.set(false));
    // SAFETY: as above.
    let after = Head::from(&unsafe { (set as *const [u8; 0x30]).read_volatile() });
    let n = ACTED.fetch_add(1, Relaxed) + 1;
    if u32::from(after.used) + PUSHED > NEAR {
        tracing::warn!("recset guard: still near its end after dropping {} records: {}", kill.len(), after.text());
    } else if n.is_power_of_two() {
        tracing::info!("recset guard: {n} sets kept from their 16-bit end; this one now {}", after.text());
    }
}

/// The checks that differ in the image at `base` of `size` bytes.
fn differences(base: usize, size: usize, checks: &[(usize, &[u8], &str)]) -> Vec<String> {
    let mut differ = Vec::new();
    for &(rva, want, what) in checks {
        if rva + want.len() > size {
            differ.push(format!("title+{rva:#x} ({what}): outside the image"));
            continue;
        }
        // SAFETY: inside the mapped image (its size checked above).
        let got = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, want.len()) };
        if got != want {
            differ.push(format!("title+{rva:#x} ({what}): {got:02x?}"));
        }
    }
    differ
}

/// Places the watch (`VICTORYX_RECSET_GUARD`).
///
/// # Safety
/// `base` is the mapped title image of `size` bytes and of the build
/// `blake3_hex` names, and no title thread runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize, size: usize) {
    let Some(mode) = parse(std::env::var("VICTORYX_RECSET_GUARD").ok().as_deref()) else {
        tracing::info!("recset guard: off (VICTORYX_RECSET_GUARD=0)");
        return;
    };
    if !blake3_hex.eq_ignore_ascii_case(KNOWN_BLAKE3) {
        tracing::debug!("recset guard: none for this build");
        return;
    }
    let differ = differences(base, size, CHECKS);
    if !differ.is_empty() {
        tracing::warn!("recset guard: not placed, the image differs: {}", differ.join("; "));
        return;
    }
    BASE.store(base, Relaxed);
    let _ = ACT.set(mode == Mode::Act);
    let _ = SINCE.set(Instant::now());
    // SAFETY: the caller's; the prologue was compared above and is again by
    // `hook_entry`.
    match unsafe { callhook::hook_entry(base + PUSHER, &PUSHER_PROLOGUE, pushing) } {
        Ok(()) => tracing::info!(
            mode = if mode == Mode::Act { "1" } else { "report" },
            "recset guard: watching the type-0x1a pushes for a set near its 16-bit end"
        ),
        Err(e) => tracing::warn!("recset guard: not placed ({e})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mode_is_report_unless_asked() {
        assert_eq!(parse(None), Some(Mode::Report));
        assert_eq!(parse(Some("")), Some(Mode::Report));
        assert_eq!(parse(Some("report")), Some(Mode::Report));
        assert_eq!(parse(Some(" 1 ")), Some(Mode::Act));
        assert_eq!(parse(Some("on")), Some(Mode::Act));
        assert_eq!(parse(Some("0")), None);
        assert_eq!(parse(Some("off")), None);
    }

    /// A set of `n` type-0x1A records filling its buffer's end, as the title
    /// lays one out.
    fn set(n: usize, cap: u16) -> (Vec<u8>, Head) {
        let mut buffer = vec![0u8; usize::from(cap)];
        let used = n * PUSHED as usize;
        let start = usize::from(cap) - used;
        for i in 0..n {
            let at = start + i * PUSHED as usize;
            buffer[at + 0xE] = PUSHED as u8;
            buffer[at + 0xF] = 0x1A;
        }
        let head = Head { buffer: 0x10_0000, count: n as u16, used: used as u16, cap, flags: 0x5000 };
        (buffer, head)
    }

    fn reader(buffer: &[u8], at: u64) -> impl Fn(u64) -> [u8; 16] + '_ {
        move |address| {
            let o = (address - at) as usize;
            buffer[o..o + 16].try_into().unwrap()
        }
    }

    #[test]
    fn the_head_is_read_at_the_titles_offsets() {
        let mut bytes = [0u8; 0x30];
        bytes[8..16].copy_from_slice(&0x1234_5678_9ABCu64.to_le_bytes());
        bytes[0x24..0x2C].copy_from_slice(&[0x55, 0x05, 0xF0, 0xFF, 0xE0, 0xFF, 0x00, 0x50]);
        let h = Head::from(&bytes);
        assert_eq!(h, Head { buffer: 0x1234_5678_9ABC, count: 0x555, used: 0xFFF0, cap: 0xFFE0, flags: 0x5000 });
    }

    #[test]
    fn a_full_set_walks_and_its_oldest_go_first() {
        let (buffer, h) = set(1364, 0xFFE0);
        let walked = records(&h, reader(&buffer, h.buffer)).expect("walks");
        assert_eq!(walked.len(), 1364);
        assert_eq!(live(&walked), 1364 * PUSHED);
        let (kill, left) = oldest_to_kill(&walked, KEEP);
        assert!(left <= KEEP && left + PUSHED > KEEP);
        assert_eq!(kill[0], walked.last().unwrap().0);
        assert_eq!(kill.len() + (left / PUSHED) as usize, 1364);
    }

    #[test]
    fn dead_records_are_neither_counted_nor_killed() {
        let (mut buffer, h) = set(4, 0x100);
        let start = 0x100 - 4 * PUSHED as usize;
        buffer[start + 3 * PUSHED as usize + 0xF] = 0;
        let walked = records(&h, reader(&buffer, h.buffer)).expect("walks");
        assert_eq!(live(&walked), 3 * PUSHED);
        let (kill, left) = oldest_to_kill(&walked, PUSHED);
        assert_eq!(kill, [walked[2].0, walked[1].0]);
        assert_eq!(left, PUSHED);
    }

    #[test]
    fn a_walk_that_does_not_end_at_the_capacity_is_refused() {
        let (mut buffer, h) = set(10, 0x200);
        let start = 0x200 - 10 * PUSHED as usize;
        buffer[start + PUSHED as usize + 0xE] = 0x08;
        assert!(records(&h, reader(&buffer, h.buffer)).is_none());
        let (buffer, mut h) = set(10, 0x200);
        h.count = 11;
        assert!(records(&h, reader(&buffer, h.buffer)).is_none());
        let (buffer, mut h) = set(10, 0x200);
        h.used = 0x201;
        assert!(records(&h, reader(&buffer, h.buffer)).is_none());
    }

    #[test]
    fn checks_name_what_differs() {
        let image = [0x41u8, 0x56, 0x56, 0x57, 0x53];
        let base = image.as_ptr() as usize;
        assert!(differences(base, image.len(), &[(0, &[0x41, 0x56], "a")]).is_empty());
        assert_eq!(differences(base, image.len(), &[(1, &[0x41], "b"), (4, &[0x53, 0], "c")]).len(), 2);
    }
}
