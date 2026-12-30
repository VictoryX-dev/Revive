//! The title's recursive lock, its job-queue pop and its frame heaps'
//! allocator, each done as the title does it but kinder to a PC's cores
//! (`VICTORYX_TTAS_SPINFIX`, `heap` on by default; `0`/`off` for none,
//! `1`/`all` for all three, or any of `lock,pop,heap`).
//!
//! - `lock` (title+0x4B40, `sys_cs_lock`): the title tries a locked
//!   compare-exchange on every spin, which on a PC with many cores keeps the
//!   lock's cache line moving between them while one thread holds it. Ours
//!   reads the owner word first and tries only when it looks free, with a
//!   `pause` backoff of 1, 2, 4; its spins are the title's count at most
//!   1,024, then the title's own slow waiter (title+0xA7_C330) as before. The
//!   owner word (thread id << 32 | 1, free `0xFFFF_FFFF_0000_0000`), the
//!   recursion count at +0x10 and the thread id the title caches in its TLS
//!   block are the title's, so title code that takes or lets go of the lock
//!   meets the same state.
//! - `pop` (title+0x4D9_DA60): the 2,048-slot bounded queue's pop, the same
//!   steps, with a `pause` before each retry where the title retries at once.
//! - `heap` (title+0x3_1E30, the frame heaps' allocator): the title works out
//!   the least common multiple of two alignments and aligns with three 64-bit
//!   divisions on every allocation. Ours gives the same numbers with no
//!   division in the common cases (powers of two, the table's 0x30) and the
//!   same bump of the heap's packed state; anything it does not cover, and a
//!   full heap, goes to the title's function.
//!
//! Every result is the title's; `heap` is pure deterministic arithmetic and
//! enabled by default, while `lock` and `pop` alter spin backoff timing and
//! stay opt-in unless asked for.
//!
//! Ported from larp-more-better/larp-more-better 2f3d9c9
//! (`apps/larp/src/hooks.rs`, its spin fixes; GPL-3.0-or-later).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use vx_game::hooks::SpinFixes;

/// The owner word of a free lock.
const FREE: u64 = 0xFFFF_FFFF_0000_0000;
/// The most spins before the slow waiter, whatever the lock's own count.
const MOST_SPINS: u32 = 1024;
/// The queue's slots and the step its sequences go on by.
const SLOTS: u32 = 0x800;

/// Which of the three are replaced.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Parts {
    lock: bool,
    pop: bool,
    heap: bool,
}

/// `VICTORYX_TTAS_SPINFIX`: unset or empty enables `heap` only; `0`/`off`
/// disables all three; `1`/`all` enables all three; otherwise a comma list of
/// `lock`, `pop`, `heap`. A word it does not know is returned so it can be
/// said.
fn parse(value: Option<&str>) -> (Parts, Vec<String>) {
    let mut parts = Parts::default();
    let mut unknown = Vec::new();
    let Some(raw) = value.map(|v| v.trim().to_ascii_lowercase()).filter(|v| !v.is_empty()) else {
        return (Parts { lock: false, pop: false, heap: true }, unknown);
    };
    match raw.as_str() {
        "0" | "off" | "false" | "no" => {}
        "1" | "on" | "true" | "yes" | "all" => parts = Parts { lock: true, pop: true, heap: true },
        list => {
            for word in list.split(',').map(str::trim).filter(|w| !w.is_empty()) {
                match word {
                    "lock" => parts.lock = true,
                    "pop" => parts.pop = true,
                    "heap" => parts.heap = true,
                    other => unknown.push(other.to_owned()),
                }
            }
        }
    }
    (parts, unknown)
}

struct State {
    fixes: SpinFixes,
    base: usize,
}

static STATE: OnceLock<State> = OnceLock::new();
/// The allocator as it was (the detour's trampoline).
static HEAP_ALLOC: AtomicUsize = AtomicUsize::new(0);

/// The title's lock token's fields we touch: the owner word at +0, the
/// recursion count at +0x10 and the spin count at +0x1C.
///
/// # Safety
/// `lock` is a token of the title's (or a test's of the same layout).
unsafe fn token(lock: usize) -> (&'static AtomicU64, *mut u32, u32) {
    // SAFETY: the caller's; the owner word is 8-aligned in every token.
    unsafe { (&*(lock as *const AtomicU64), (lock + 0x10) as *mut u32, ((lock + 0x1C) as *const u32).read_volatile()) }
}

/// Takes the title's recursive lock at `lock` for thread `tid`, as
/// title+0x4B40 does: recursion if the thread holds it, else the free owner
/// word swapped for `tid << 32 | 1` and the recursion set to 1, else spins,
/// then `slow_wait(lock, tid, seen)` (its low byte not 0: it took the lock
/// itself) until it is free.
///
/// # Safety
/// `lock` is a lock token of the title's layout.
unsafe fn acquire(lock: usize, tid: u32, mut slow_wait: impl FnMut(usize, u32, u64) -> u64) {
    // SAFETY: the caller's.
    let (owner, recursion, spins) = unsafe { token(lock) };
    let mut seen = owner.load(Ordering::Relaxed);
    if (seen >> 32) as u32 == tid {
        // SAFETY: this thread holds the lock; the count is its alone.
        unsafe { recursion.write(recursion.read().wrapping_add(1)) };
        return;
    }
    let mine = (u64::from(tid) << 32) | 1;
    let take = |seen: &mut u64, weak: bool| {
        let swapped = if weak {
            owner.compare_exchange_weak(FREE, mine, Ordering::Acquire, Ordering::Relaxed)
        } else {
            owner.compare_exchange(FREE, mine, Ordering::Acquire, Ordering::Relaxed)
        };
        match swapped {
            Ok(_) => {
                // SAFETY: just taken by this thread.
                unsafe { recursion.write(1) };
                true
            }
            Err(now) => {
                *seen = now;
                false
            }
        }
    };
    if seen == FREE && take(&mut seen, false) {
        return;
    }
    let mut left = spins.min(MOST_SPINS);
    let mut backoff = 1;
    while left > 0 {
        if seen == FREE {
            if take(&mut seen, true) {
                return;
            }
        } else {
            for _ in 0..backoff {
                std::hint::spin_loop();
            }
            backoff = (backoff * 2).min(4);
            seen = owner.load(Ordering::Relaxed);
            left -= 1;
        }
    }
    loop {
        while seen != FREE {
            if slow_wait(lock, tid, seen) as u8 != 0 {
                return;
            }
            seen = owner.load(Ordering::Relaxed);
        }
        if take(&mut seen, false) {
            return;
        }
    }
}

/// The thread id the title uses for its locks: the one its TLS block
/// caches at `thread_id_at`, fetched and cached as the title does when the
/// block has none yet.
fn title_thread_id(state: &State) -> u32 {
    // SAFETY: the title's thread id function (an import thunk), no arguments.
    let fetch: extern "system" fn() -> u32 = unsafe { std::mem::transmute(state.base + state.fixes.thread_id) };
    let block = crate::hooks::title_tls_block();
    if block == 0 {
        return fetch();
    }
    let at = (block + state.fixes.thread_id_at) as *mut u32;
    // SAFETY: the calling thread's own title TLS block, as the title's lock
    // reads and fills it.
    unsafe {
        let cached = at.read();
        if cached != u32::MAX {
            return cached;
        }
        let tid = fetch();
        at.write(tid);
        tid
    }
}

/// In place of the title's lock, `(lock)`.
extern "system" fn lock_taken(lock: usize) {
    let state = STATE.get().expect("placed after the state is kept");
    let tid = title_thread_id(state);
    // SAFETY: the title's slow waiter `(lock, tid, seen) -> al`.
    let slow_wait: extern "system" fn(usize, u32, u64) -> u64 =
        unsafe { std::mem::transmute(state.base + state.fixes.slow_wait) };
    // SAFETY: a token the title passes its lock.
    unsafe { acquire(lock, tid, |l, t, s| slow_wait(l, t, s)) }
}

/// The title's queue pop, `(queue) -> item or 0`: the pop position at +4,
/// a sequence per slot from +8, the items from +0x2008.
///
/// # Safety
/// `queue` is a queue of that layout.
unsafe fn pop(queue: usize) -> u64 {
    // SAFETY: the caller's.
    let position = unsafe { &*((queue + 4) as *const AtomicU32) };
    let mut at = position.load(Ordering::Relaxed);
    loop {
        let slot = (at & (SLOTS - 1)) as usize;
        // SAFETY: a slot of the queue's 2,048.
        let sequence = unsafe { &*((queue + 8 + slot * 4) as *const AtomicU32) };
        let want = at.wrapping_add(1);
        let differs = sequence.load(Ordering::Acquire).wrapping_sub(want) as i32;
        if differs == 0 {
            match position.compare_exchange_weak(at, want, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => {
                    // SAFETY: the slot is this thread's until its sequence moves on.
                    let item = unsafe { ((queue + 0x2008 + slot * 8) as *const u64).read() };
                    sequence.store(at.wrapping_add(SLOTS), Ordering::Release);
                    return item;
                }
                Err(now) => at = now,
            }
        } else if differs < 0 {
            return 0;
        } else {
            at = position.load(Ordering::Relaxed);
        }
        std::hint::spin_loop();
    }
}

extern "system" fn popped(queue: usize) -> u64 {
    // SAFETY: a queue the title passes its pop.
    unsafe { pop(queue) }
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// The least common multiple the allocator works out of the class's
/// alignment and the caller's (`a * c / gcd`, the product wrapping as its
/// `imul` does); `None` where the title's would divide by zero.
fn lcm(table: u64, caller: u64) -> Option<u64> {
    if table == 0 || caller == 0 {
        return None;
    }
    if table.is_power_of_two() && caller.is_power_of_two() {
        // gcd is the smaller; the product does not wrap below 2^64 / 2^64.
        if table.trailing_zeros() + caller.trailing_zeros() < 64 {
            return Some(table.max(caller));
        }
    }
    if table == 0x30 && caller.is_power_of_two() && caller <= 1 << 57 {
        return Some(if caller <= 16 { 0x30 } else { caller * 3 });
    }
    let lcm = table.wrapping_mul(caller) / gcd(table, caller);
    (lcm != 0).then_some(lcm)
}

/// `x % align`, with no division for a power of two.
fn rem(x: u64, align: u64) -> u64 {
    if align.is_power_of_two() { x & (align - 1) } else { x % align }
}

/// The title's align-up (title+0x55B_0890): `off` such that `delta + off`
/// is a multiple of `align`, wrapping as its code does.
fn align_up(off: u64, delta: u64, align: u64) -> u64 {
    let sum = delta.wrapping_add(off);
    if rem(sum, align) == 0 {
        off
    } else {
        align.wrapping_add(off).wrapping_sub(1).wrapping_sub(rem(align.wrapping_add(sum).wrapping_sub(1), align))
    }
}

/// The title's align-down (title+0x55B_0C00).
fn align_down(off: u64, delta: u64, align: u64) -> u64 {
    off.wrapping_sub(rem(delta.wrapping_add(off), align))
}

/// One allocation from a heap's packed state (low 32 bits the head going
/// up, high 32 the top coming down): the offset, or `None` when the heap
/// has no room, as the title's bump does.
fn bump(state: &AtomicU64, size: u32, reverse: bool, delta: u64, lcm: u64) -> Option<u32> {
    let mut now = state.load(Ordering::Relaxed);
    loop {
        let (offset, next) = if reverse {
            let top = ((now >> 32) as u32).wrapping_sub(size) & 0xFFFF_FF80;
            let at = align_down(u64::from(top), delta, lcm) as u32;
            if (now as i32) > (at as i32) {
                return None;
            }
            // The head sign-extended and or-ed in, as the title's `movsxd` does.
            (at, (now as i32 as i64 as u64) | (u64::from(at) << 32))
        } else {
            let at = align_up(u64::from(now as u32), delta, lcm) as u32;
            let end = at.wrapping_add(size);
            if (end as i32) > ((now >> 32) as u32 as i32) {
                return None;
            }
            (at, (end as i32 as i64 as u64) | (now & 0xFFFF_FFFF_0000_0000))
        };
        match state.compare_exchange_weak(now, next, Ordering::AcqRel, Ordering::Relaxed) {
            Ok(_) => return Some(offset),
            Err(seen) => {
                now = seen;
                std::hint::spin_loop();
            }
        }
    }
}

/// In place of the frame heaps' allocator, `(size, reverse, class, align,
/// heap) -> address`.
extern "system" fn heap_allocated(size: u64, reverse: u64, class: u64, align: u64, heap: u64) -> u64 {
    // SAFETY: the detour's trampoline to the allocator as it was.
    let original: extern "system" fn(u64, u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(HEAP_ALLOC.load(Ordering::Acquire)) };
    let Some(state) = STATE.get() else {
        return original(size, reverse, class, align, heap);
    };
    let (f, base) = (&state.fixes, state.base);
    // SAFETY: the title's table of a u64 alignment per class.
    let table = unsafe { ((base + f.frame_heap_aligns + (class as u32 as usize) * 8) as *const u64).read() };
    let Some(lcm) = lcm(table, align) else {
        return original(size, reverse, class, align, heap);
    };
    let heap_index = heap as u32 as usize;
    // SAFETY: the title's per-heap arrays, read as its allocator reads them.
    let (delta, heap_base, packed) = unsafe {
        let bias = u64::from(((base + f.frame_heap_bias + heap_index * 4) as *const u32).read());
        let heap_base = ((base + f.frame_heap_base + heap_index * 8) as *const u64).read();
        let buffer = ((base + f.frame_heap_buffers + heap_index * f.frame_heap_buffer_stride) as *const u64).read();
        let packed = &*((base + f.frame_heap_state + heap_index * 8) as *const AtomicU64);
        (bias.wrapping_add(heap_base).wrapping_sub(buffer), heap_base, packed)
    };
    match bump(packed, size as u32, reverse as u8 != 0, delta, lcm) {
        Some(offset) => u64::from(offset).wrapping_add(heap_base),
        // A full heap: the title's own end of it.
        None => original(size, reverse, class, align, heap),
    }
}

/// Places the parts `VICTORYX_TTAS_SPINFIX` asks for in the image at
/// `base`, if it is a build we have them for. Call before the title runs.
pub fn install(hash: &str, base: usize) {
    let (parts, unknown) = parse(std::env::var("VICTORYX_TTAS_SPINFIX").ok().as_deref());
    if !unknown.is_empty() {
        tracing::warn!("spin fixes: VICTORYX_TTAS_SPINFIX words not known, ignored: {}", unknown.join(", "));
    }
    if parts == Parts::default() {
        return;
    }
    let Some(fixes) = vx_game::hooks::hooks(hash).and_then(|h| h.spin_fixes) else {
        tracing::info!("spin fixes: none for this build");
        return;
    };
    if STATE.set(State { fixes, base }).is_err() {
        return;
    }
    let mut placed = Vec::new();
    let mut place = |name: &str, rva: usize, result: Result<(), vx_loader::DetourError>| match result {
        Ok(()) => placed.push(name.to_owned()),
        Err(e) => tracing::warn!("spin fixes: the {name} at title+{rva:#x} not placed ({e}); the title's"),
    };
    // SAFETY (all three): the table is for this exact image (its hash),
    // mapped at `base`; each call compares the entry's bytes before it
    // writes; the hooks have the functions' signatures and do all they do;
    // no title code runs yet.
    if parts.lock {
        let f = fixes.lock;
        place("lock", f.rva, unsafe { vx_loader::replace(base + f.rva, f.entry, lock_taken as *const () as usize) });
    }
    if parts.pop {
        let f = fixes.pop;
        place("pop", f.rva, unsafe { vx_loader::replace(base + f.rva, f.entry, popped as *const () as usize) });
    }
    if parts.heap {
        let f = fixes.frame_heap_alloc;
        let hook = heap_allocated as *const () as usize;
        place("heap", f.rva, unsafe { vx_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, &HEAP_ALLOC) });
    }
    if !placed.is_empty() {
        tracing::info!("spin fixes: {} (VICTORYX_TTAS_SPINFIX)", placed.join(", "));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heap_is_default_and_explicit_overrides_select_requested_parts() {
        let none = Parts::default();
        let heap_only = Parts { lock: false, pop: false, heap: true };
        let all = Parts { lock: true, pop: true, heap: true };
        assert_eq!(parse(None).0, heap_only);
        assert_eq!(parse(Some("")).0, heap_only);
        assert_eq!(parse(Some("   ")).0, heap_only);
        for off in ["0", "off", " OFF ", "false", "no"] {
            assert_eq!(parse(Some(off)).0, none, "{off:?}");
        }
        for on in ["1", "on", "true", "yes", "all", " ALL "] {
            assert_eq!(parse(Some(on)).0, all, "{on:?}");
        }
        assert_eq!(parse(Some("lock")).0, Parts { lock: true, pop: false, heap: false });
        assert_eq!(parse(Some("pop")).0, Parts { lock: false, pop: true, heap: false });
        assert_eq!(parse(Some("heap")).0, heap_only);
        assert_eq!(parse(Some("lock, heap")).0, Parts { lock: true, pop: false, heap: true });
        assert_eq!(parse(Some("lock, pop")).0, Parts { lock: true, pop: true, heap: false });
        let (parts, unknown) = parse(Some("pop,spin"));
        assert_eq!(parts, Parts { lock: false, pop: true, heap: false });
        assert_eq!(unknown, ["spin"]);
    }

    /// A lock token of the title's layout.
    #[repr(C, align(8))]
    struct Token {
        owner: AtomicU64,
        _8: u64,
        recursion: u32,
        _14: [u32; 2],
        spins: u32,
    }

    impl Token {
        fn new(spins: u32) -> Self {
            Self { owner: AtomicU64::new(FREE), _8: 0, recursion: 0, _14: [0; 2], spins }
        }
        fn at(&self) -> usize {
            self as *const Self as usize
        }
    }

    #[test]
    fn the_token_is_laid_out_as_the_titles() {
        assert_eq!(std::mem::offset_of!(Token, recursion), 0x10);
        assert_eq!(std::mem::offset_of!(Token, spins), 0x1C);
    }

    #[test]
    fn a_free_lock_is_taken_and_a_held_one_nests() {
        let token = Token::new(100);
        // SAFETY: a token of ours.
        unsafe { acquire(token.at(), 42, |_, _, _| unreachable!("free")) };
        assert_eq!(token.owner.load(Ordering::Relaxed), (42 << 32) | 1);
        assert_eq!(token.recursion, 1);
        unsafe { acquire(token.at(), 42, |_, _, _| unreachable!("held by this thread")) };
        assert_eq!(token.recursion, 2);
        assert_eq!(token.owner.load(Ordering::Relaxed), (42 << 32) | 1, "the owner word as it was");
    }

    #[test]
    fn a_lock_held_elsewhere_goes_to_the_slow_waiter_after_its_spins() {
        // Spins spent: the waiter is asked with what was seen; it lets the
        // holder go (frees the word), and the lock is then taken.
        let token = Token::new(3);
        token.owner.store((7 << 32) | 1, Ordering::Relaxed);
        let mut asked = Vec::new();
        unsafe {
            acquire(token.at(), 9, |lock, tid, seen| {
                asked.push((lock, tid, seen));
                token.owner.store(FREE, Ordering::Relaxed);
                0
            })
        };
        assert_eq!(asked, [(token.at(), 9, (7 << 32) | 1)]);
        assert_eq!(token.owner.load(Ordering::Relaxed), (9 << 32) | 1);
        assert_eq!(token.recursion, 1);
        // A waiter that takes the lock itself (al != 0) ends it there.
        let token = Token::new(0);
        token.owner.store((7 << 32) | 1, Ordering::Relaxed);
        unsafe { acquire(token.at(), 9, |_, _, _| 0x101) };
        assert_eq!(token.owner.load(Ordering::Relaxed), (7 << 32) | 1, "left to the waiter");
    }

    #[test]
    fn the_spins_are_capped() {
        let token = Token::new(u32::MAX);
        token.owner.store((7 << 32) | 1, Ordering::Relaxed);
        let start = std::time::Instant::now();
        unsafe {
            acquire(token.at(), 9, |_, _, _| {
                token.owner.store(FREE, Ordering::Relaxed);
                0
            })
        };
        assert!(start.elapsed() < std::time::Duration::from_secs(1), "not 4 billion spins");
    }

    #[test]
    fn threads_take_the_lock_one_at_a_time() {
        let token = Token::new(64);
        let inside = AtomicU32::new(0);
        let sum = AtomicU64::new(0);
        std::thread::scope(|scope| {
            for tid in 1..=4u32 {
                let (token, inside, sum) = (&token, &inside, &sum);
                scope.spawn(move || {
                    for _ in 0..2000 {
                        // The slow waiter of a test: yield and look again.
                        unsafe {
                            acquire(token.at(), tid, |_, _, _| {
                                std::thread::yield_now();
                                0
                            })
                        };
                        assert_eq!(inside.fetch_add(1, Ordering::Relaxed), 0);
                        sum.fetch_add(1, Ordering::Relaxed);
                        inside.fetch_sub(1, Ordering::Relaxed);
                        // The title's release, for a holder of one.
                        token.owner.store(FREE, Ordering::Release);
                    }
                });
            }
        });
        assert_eq!(sum.load(Ordering::Relaxed), 8000);
    }

    /// A queue of the title's layout, filled as its push fills one.
    fn queue(items: &[u64]) -> Vec<u64> {
        let mut q = vec![0u64; (0x2008 + SLOTS as usize * 8) / 8 + 1];
        let base = q.as_mut_ptr() as usize;
        for slot in 0..SLOTS as usize {
            let seq = (base + 8 + slot * 4) as *mut u32;
            let filled = slot < items.len();
            unsafe { seq.write(if filled { slot as u32 + 1 } else { slot as u32 }) };
            if filled {
                unsafe { ((base + 0x2008 + slot * 8) as *mut u64).write(items[slot]) };
            }
        }
        q
    }

    #[test]
    fn the_pop_takes_items_in_order_then_finds_none() {
        let q = queue(&[11, 22, 33]);
        let at = q.as_ptr() as usize;
        assert_eq!(unsafe { [pop(at), pop(at), pop(at), pop(at)] }, [11, 22, 33, 0]);
        let position = unsafe { ((at + 4) as *const u32).read() };
        assert_eq!(position, 3);
        assert_eq!(unsafe { ((at + 8) as *const u32).read() }, SLOTS, "the slot's sequence moved on a lap");
    }

    #[test]
    fn the_lcm_is_the_titles() {
        let title = |a: u64, c: u64| a.wrapping_mul(c) / gcd(a.max(c), a.min(c));
        for a in [1u64, 2, 8, 16, 0x30, 0x40, 0x60, 0xC0, 0x100, 24, 1 << 40] {
            for c in [1u64, 4, 16, 32, 0x30, 0x80, 0x1000, 12, 1 << 30] {
                // A product that wraps to 0 is a division by zero in the title's
                // alignment: left to its function.
                let want = Some(title(a, c)).filter(|&l| l != 0);
                assert_eq!(lcm(a, c), want, "{a:#x} {c:#x}");
            }
        }
        assert_eq!(lcm(0, 16), None);
        assert_eq!(lcm(0x30, 0), None);
    }

    #[test]
    fn the_alignments_are_the_titles() {
        // The title's helpers, step by step as its code does them.
        let up = |off: u64, delta: u64, a: u64| {
            let s = delta.wrapping_add(off);
            if s % a == 0 { off } else { a.wrapping_add(off).wrapping_sub(1).wrapping_sub(a.wrapping_add(s).wrapping_sub(1) % a) }
        };
        let down = |off: u64, delta: u64, a: u64| off.wrapping_sub(delta.wrapping_add(off) % a);
        for a in [16u64, 0x30, 0x40, 0x60, 0x100, 0xC0] {
            for delta in [0u64, 8, 0x1234_5678, u64::MAX - 7] {
                for off in [0u64, 1, 0x2F, 0x30, 0x1000, 0xFFFF_FFF0] {
                    assert_eq!(align_up(off, delta, a), up(off, delta, a));
                    assert_eq!(align_down(off, delta, a), down(off, delta, a));
                    assert_eq!(delta.wrapping_add(align_up(off, delta, a)) % a, 0);
                }
            }
        }
    }

    #[test]
    fn the_bump_goes_up_and_down_and_stops_when_full() {
        // Head 0, top 0x1000.
        let state = AtomicU64::new(0x1000 << 32);
        assert_eq!(bump(&state, 0x20, false, 0, 0x40), Some(0));
        assert_eq!(bump(&state, 0x20, false, 0, 0x40), Some(0x40));
        assert_eq!(state.load(Ordering::Relaxed), (0x1000 << 32) | 0x60);
        // From the top: (0x1000 - 0x100) & !0x7F, aligned down.
        assert_eq!(bump(&state, 0x100, true, 0, 0x40), Some(0xF00));
        assert_eq!(state.load(Ordering::Relaxed), (0xF00 << 32) | 0x60);
        // No room either way.
        assert_eq!(bump(&state, 0x1000, false, 0, 0x40), None);
        assert_eq!(bump(&state, 0xF00, true, 0, 0x40), None);
        assert_eq!(state.load(Ordering::Relaxed), (0xF00 << 32) | 0x60, "a failure changes nothing");
        // A delta moves where the alignment falls.
        let state = AtomicU64::new(0x1000 << 32 | 0x10);
        assert_eq!(bump(&state, 0x10, false, 0x8, 0x30), Some(0x28));
    }
}
