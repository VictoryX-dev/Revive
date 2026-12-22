//! More room in the title's 48-byte draw-record pool, and a soft end when
//! even that is spent (`VICTORYX_RECORD_POOL`).
//!
//! The title keeps a 48-byte record for each set of resources a draw names
//! (`gpupool_record48_rebuild_q`), from a pool of 20,000 made once at boot.
//! With every record taken its allocator (title+0x4F3_FAD0) looks once more
//! under its lock, gets null and writes the record there: an access
//! violation writing 0x10 at title+0x4F3_FC13, on every thread that wants a
//! record at that moment. The console has the same pool, but a long or
//! crowded session on the PC (more frames in flight, other timing) reaches
//! the end where the console does not.
//!
//! The pool is the last thing the title lays out in a memory region it
//! reserves and commits whole, and the rest of that region stays unused.
//! Right after the title lays the region out, the pool's size is raised into
//! that rest: the title makes the pool, its free list and the card's view of
//! it from this size, and no memory is added. 40,000 records is the most,
//! because the list of records given back in one frame has 40,000 places
//! and nothing checks it (a pool of 80,000, as another runtime makes, could
//! overrun that list).
//!
//! When even that is spent, the allocator hands out the title's own record
//! for none (what each set is created with, never given back) and the
//! record is written to scratch memory of the thread's: the affected draw
//! may lack its textures until the title rebuilds the record, where it would
//! have ended the run.
//!
//! Once a minute a thread of ours counts the records taken and warns from
//! 90 % on, since nothing else shows how near a session comes.
//!
//! Ported from skuza-oss/vodka 15449c1 (`apps/larp/src/record_room.rs`,
//! GPL-3.0-or-later); the fill count after PengVIn bd66bed
//! (`crates/pengvin-loader/src/at_pool.rs`, GPL-3.0-or-later).

use std::cell::UnsafeCell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use vx_game::hooks::RecordRoom;

/// The records asked for when `VICTORYX_RECORD_POOL` is unset: twice the
/// title's, the most ([`RecordRoom::most`]).
const RECORDS: usize = 40_000;

/// How often the pool's fill is counted.
const EVERY: Duration = Duration::from_secs(60);

/// The most records a pool can have: the free list's index has 17 bits.
const MOST_INDEX: u32 = 0x1_FFFF;

struct Room {
    base: usize,
    room: RecordRoom,
    records: usize,
}

static ROOM: OnceLock<Room> = OnceLock::new();

/// A record's worth of scratch memory, one per thread: the allocator
/// releases its lock before the record is written, so each thread needs its
/// own place until its write is done. None of it ever enters the pool.
#[repr(align(64))]
struct Scratch(UnsafeCell<[u8; 64]>);

thread_local! {
    static SCRATCH: Scratch = const { Scratch(UnsafeCell::new([0; 64])) };
}

/// Records asked for with none left.
static REFUSED: AtomicU64 = AtomicU64::new(0);

/// The pool is spent: where this thread's record is written instead. Said
/// at the 1st, 2nd, 4th, 8th time and so on.
extern "system" fn spent() -> *mut u8 {
    let n = REFUSED.fetch_add(1, Ordering::Relaxed) + 1;
    if n.is_power_of_two() {
        tracing::warn!(count = n, "record pool: spent; the draws affected may lack textures for a while");
    }
    SCRATCH.with(|scratch| scratch.0.get().cast())
}

/// What stands in for [`RecordRoom::taken`]: the same two instructions,
/// after a null record has become [`spent`]'s memory and the index of the
/// record for none (at `none`). `rsi` and `rdi` are the allocator's and are
/// kept; the stack is 16-byte aligned at the site, so `sub rsp, 28h` after
/// the call's return address keeps it aligned for the call to `spent`.
///
/// ```text
///     test rdi, rdi
///     jnz  give
///     sub  rsp, 28h
///     mov  rax, spent
///     call rax
///     add  rsp, 28h
///     mov  rdi, rax
///     mov  rcx, none
///     mov  eax, [rcx]
/// give:
///     mov  [rsi], eax
///     mov  rax, rdi
///     ret
/// ```
fn taken_stub(spent: usize, none: usize) -> Vec<u8> {
    let mut stub = vec![0x48, 0x85, 0xFF, 0x75, 0x00];
    stub.extend([0x48, 0x83, 0xEC, 0x28, 0x48, 0xB8]);
    stub.extend((spent as u64).to_le_bytes());
    stub.extend([0xFF, 0xD0, 0x48, 0x83, 0xC4, 0x28, 0x48, 0x89, 0xC7, 0x48, 0xB9]);
    stub.extend((none as u64).to_le_bytes());
    stub.extend([0x8B, 0x01]);
    stub[4] = (stub.len() - 5) as u8;
    stub.extend([0x89, 0x06, 0x48, 0x89, 0xF8, 0xC3]);
    stub
}

/// `VICTORYX_RECORD_POOL`: the records to make room for (more than
/// [`RECORDS`] is taken as it), or `None` (`0`) to leave the title's pool as
/// it is.
fn asked(value: Option<&str>) -> Option<usize> {
    let Some(text) = value.map(str::trim).filter(|text| !text.is_empty()) else {
        return Some(RECORDS);
    };
    match text.parse::<usize>() {
        Ok(0) => None,
        Ok(records) => Some(records.min(RECORDS)),
        Err(_) => {
            tracing::warn!("record pool: VICTORYX_RECORD_POOL={text} is not a number; {RECORDS} records");
            Some(RECORDS)
        }
    }
}

/// The pool's size in bytes for `records`, from its extent as the title laid
/// it out (address, bytes) and the region it lies in (address, bytes): as
/// much of the region's rest as that takes, never past [`RecordRoom::most`],
/// and `None` where the extent is not one the title's code makes, or where
/// it would not grow.
fn bytes(room: &RecordRoom, records: usize, pool: (usize, usize), region: (usize, usize)) -> Option<usize> {
    let end = region.0.checked_add(region.1)?;
    if pool.0 < region.0 || pool.1 == 0 || !pool.1.is_multiple_of(room.record) || pool.0.checked_add(pool.1)? > end {
        return None;
    }
    let wanted = records.min(room.most).checked_mul(room.record)?.min(end - pool.0);
    let wanted = wanted - wanted % room.record;
    (wanted > pool.1).then_some(wanted)
}

/// Right after the title's frame heaps are laid out, on that thread.
fn laid_out(_: usize, _: usize) {
    let Some(Room { base, room, records }) = ROOM.get() else {
        return;
    };
    // SAFETY: globals of the image the table is for, just written by this
    // thread; the pool is made from them later on this thread.
    unsafe {
        let long = |at: usize| ((base + at) as *const usize).read_volatile();
        let size = (base + room.bytes) as *mut u32;
        let was = size.read_volatile() as usize;
        match bytes(room, *records, (long(room.records), was), (long(room.region), long(room.region_size))) {
            Some(now) => {
                size.write_volatile(now as u32);
                tracing::info!("record pool: room for {} records, the title's {}", now / room.record, was / room.record);
            }
            None => tracing::info!("record pool: the title's {} records", was / room.record),
        }
    }
}

/// The records taken and the pool's size, from the pool object at `pool`
/// (+0 a byte per record, bit 0 set while taken; +0x24 the count), or
/// `None` while the pool is not made.
///
/// # Safety
/// `pool` is null or the title's pool object, whose bytes stay mapped.
unsafe fn fill(pool: usize) -> Option<(u32, u32)> {
    if pool == 0 {
        return None;
    }
    // SAFETY: the caller's.
    let (taken, count) = unsafe { ((pool as *const usize).read_volatile(), ((pool + 0x24) as *const u32).read_volatile()) };
    if taken == 0 || count == 0 || count > MOST_INDEX {
        return None;
    }
    // shortcut: read while the title takes and gives back records; a count
    // off by those in flight is fine for a trend.
    // SAFETY: the title made `count` bytes there.
    let used = (0..count as usize).filter(|&i| unsafe { ((taken + i) as *const u8).read_volatile() } & 1 != 0).count();
    Some((used as u32, count))
}

/// The once-a-minute count of the pool's fill, on a thread of ours.
fn watch(global: usize) {
    let spawned = std::thread::Builder::new().name("victoryx record pool".into()).spawn(move || {
        let mut warned = 0;
        loop {
            std::thread::sleep(EVERY);
            // SAFETY: a global of the mapped image; the pool it names is the
            // title's, made once and kept.
            let Some((used, count)) = (unsafe { fill((global as *const usize).read_volatile()) }) else {
                continue;
            };
            let percent = u64::from(used) * 100 / u64::from(count);
            tracing::debug!(used, count, percent, "record pool: records taken");
            if percent >= 90 && percent / 5 > warned {
                warned = percent / 5;
                tracing::warn!(used, count, percent, "record pool: nearly full");
            }
        }
    });
    if let Err(e) = spawned {
        tracing::warn!("record pool: its fill not counted ({e})");
    }
}

/// Raises the record pool of the image at `base` and catches its end, if it
/// is a build there is a table for. Call before the title runs.
pub fn install(hash: &str, base: usize) {
    let Some(records) = asked(std::env::var("VICTORYX_RECORD_POOL").ok().as_deref()) else {
        tracing::info!("record pool: the title's (VICTORYX_RECORD_POOL=0)");
        return;
    };
    let Some(room) = vx_game::hooks::hooks(hash).and_then(|h| h.record_room) else {
        tracing::debug!("hook: none for this build (record pool)");
        return;
    };
    if ROOM.set(Room { base, room, records }).is_err() {
        return;
    }
    // SAFETY: the table names a call of this exact image, whose bytes
    // `call_after` compares; the function it names returns; no title code
    // runs yet.
    match unsafe { vx_loader::call_after(base + room.laid_out.rva, &room.laid_out.bytes, laid_out, 0) } {
        Ok(()) => tracing::info!("record pool: room for up to {records} records once the title lays its heaps out"),
        Err(e) => tracing::warn!("record pool: the title's size kept ({e})"),
    }
    let stub = taken_stub(spent as *const () as usize, base + room.none);
    // SAFETY: two whole instructions of this exact image, compared by
    // `call_stub`, entered by no branch but at the first; the stub does what
    // they did and keeps what the allocator's last lines need (rsi and rdi
    // are its own; rcx, rdx and xmm0 are set again or not read); the stack
    // is aligned there; no title code runs yet.
    match unsafe { vx_loader::call_stub(base + room.taken.rva, room.taken.entry, &stub) } {
        Ok(()) => tracing::info!("record pool: a spent pool gives scratch records instead of a crash"),
        Err(e) => tracing::warn!("record pool: its end not caught ({e})"),
    }
    watch(base + room.pool);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room() -> RecordRoom {
        vx_game::hooks::hooks("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
            .and_then(|h| h.record_room)
            .expect("the retail build's record room")
    }

    // As the title lays it out on the Series X profile.
    const REGION: (usize, usize) = (0x4EBD_0000, 49_283_072);
    const POOL: (usize, usize) = (0x50FD_0000, 20_000 * 48);

    #[test]
    fn the_pool_grows_into_the_rest_of_its_region_only() {
        let r = room();
        assert_eq!(bytes(&r, RECORDS, POOL, REGION), Some(40_000 * 48));
        assert_eq!(bytes(&r, 25_000, POOL, REGION), Some(25_000 * 48));
        // Not past what the title's code is safe with, nor past the region.
        for records in [40_001, 60_000, usize::MAX] {
            assert_eq!(bytes(&r, records, POOL, REGION), Some(40_000 * 48));
        }
        assert_eq!(bytes(&r, RECORDS, POOL, (REGION.0, POOL.0 - REGION.0 + 30_000 * 48 + 7)), Some(30_000 * 48));
        // Never smaller, and nothing to do without room.
        assert_eq!(bytes(&r, 20_000, POOL, REGION), None);
        assert_eq!(bytes(&r, 5_000, POOL, REGION), None);
        assert_eq!(bytes(&r, RECORDS, POOL, (REGION.0, POOL.0 - REGION.0 + POOL.1)), None);
    }

    #[test]
    fn an_extent_the_title_would_not_make_is_left_alone() {
        let r = room();
        for pool in [(0, 0), (POOL.0, 0), (POOL.0, 100), (REGION.0 - 48, POOL.1), (REGION.0 + REGION.1, 48), (usize::MAX - 8, 48)] {
            assert_eq!(bytes(&r, RECORDS, pool, REGION), None, "{pool:x?}");
        }
        assert_eq!(bytes(&r, RECORDS, POOL, (0, 0)), None);
        assert_eq!(bytes(&r, RECORDS, POOL, (usize::MAX - 5, 10)), None);
    }

    #[test]
    fn the_switch_names_records_caps_them_or_turns_it_off() {
        assert_eq!(asked(None), Some(RECORDS));
        assert_eq!(asked(Some(" ")), Some(RECORDS));
        assert_eq!(asked(Some("0")), None);
        assert_eq!(asked(Some(" 30000 ")), Some(30_000));
        assert_eq!(asked(Some("80000")), Some(RECORDS));
        assert_eq!(asked(Some("many")), Some(RECORDS));
    }

    #[test]
    fn the_fill_counts_the_records_marked_taken() {
        let taken = [1u8, 0, 1, 3, 0, 2];
        // Aligned as the title's object is: `fill` reads a pointer at +0 and
        // a count at +0x24, which a byte array on the stack need not align.
        #[repr(C, align(8))]
        struct Pool([u8; 0x28]);
        let mut pool = Pool([0u8; 0x28]);
        pool.0[..8].copy_from_slice(&(taken.as_ptr() as usize).to_le_bytes());
        pool.0[0x24..0x28].copy_from_slice(&6u32.to_le_bytes());
        // SAFETY: a pool object of ours over `taken`.
        assert_eq!(unsafe { fill(pool.0.as_ptr() as usize) }, Some((3, 6)));
        assert_eq!(unsafe { fill(0) }, None);
        pool.0[0x24..0x28].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(unsafe { fill(pool.0.as_ptr() as usize) }, None);
    }

    static NONE: u32 = 77;
    type Allocator = extern "system" fn(&mut u32, *mut u8, u32) -> *mut u8;

    /// Runs the stub as the title does: `rsi` points at the caller's index,
    /// `rdi` is the record or null, `eax` its index.
    fn with_stub(test: impl FnOnce(Allocator)) {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };
        let stub = taken_stub(spent as *const () as usize, &raw const NONE as usize);
        assert_eq!(room().taken.entry, &stub[stub.len() - 6..stub.len() - 1]);
        // push rsi; push rdi; sub rsp, 28h; mov rsi, rcx; mov rdi, rdx;
        // mov eax, r8d; call stub; add rsp, 28h; pop rdi; pop rsi; ret. The
        // call leaves the stack as the title's own does.
        let mut code = vec![0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xCE, 0x48, 0x89, 0xD7, 0x44, 0x89, 0xC0];
        code.extend([0xE8, 7, 0, 0, 0, 0x48, 0x83, 0xC4, 0x28, 0x5F, 0x5E, 0xC3]);
        code.extend(&stub);
        // SAFETY: code of ours in a page of its own, called with the
        // signature it is written for, released after every caller is done.
        unsafe {
            let page = VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
            assert!(!page.is_null());
            std::ptr::copy_nonoverlapping(code.as_ptr(), page, code.len());
            test(std::mem::transmute::<*mut u8, Allocator>(page));
            assert_ne!(VirtualFree(page.cast(), 0, MEM_RELEASE), 0);
        }
    }

    #[test]
    fn a_spent_pool_gives_the_record_for_none_and_scratch_memory() {
        with_stub(|run| {
            let mut index = 0;
            let mut record = [0u8; 48];
            assert_eq!(run(&mut index, record.as_mut_ptr(), 5), record.as_mut_ptr());
            assert_eq!(index, 5);
            let scratch = run(&mut index, std::ptr::null_mut(), 0xDEAD);
            assert_eq!(scratch, SCRATCH.with(|scratch| scratch.0.get().cast()));
            assert_eq!(index, NONE);
        });
    }

    #[test]
    fn threads_with_a_spent_pool_write_distinct_scratch_records() {
        const THREADS: usize = 8;
        assert_eq!(room().record, 48);
        assert_eq!(size_of::<Scratch>(), 64);
        let ready = std::sync::Barrier::new(THREADS);
        with_stub(|run| {
            std::thread::scope(|scope| {
                let threads: Vec<_> = (1..=THREADS as u8)
                    .map(|pattern| {
                        let ready = &ready;
                        scope.spawn(move || {
                            let mut index = 0;
                            let at = run(&mut index, std::ptr::null_mut(), 0xDEAD);
                            // Every thread's scratch lives until all compare.
                            ready.wait();
                            assert_eq!(index, NONE);
                            assert_eq!(at, SCRATCH.with(|scratch| scratch.0.get().cast()));
                            assert_eq!(at.addr() % 64, 0);
                            // SAFETY: this thread's own 64 bytes, checked above.
                            unsafe {
                                at.write_bytes(pattern, 48);
                                assert_eq!(at.cast::<[u8; 48]>().read(), [pattern; 48]);
                            }
                            at.addr()
                        })
                    })
                    .collect();
                let places: std::collections::HashSet<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
                assert_eq!(places.len(), THREADS);
            });
        });
    }
}
