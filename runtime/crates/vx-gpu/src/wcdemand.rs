//! The title's write-combined heap, committed as it is used.
//!
//! The title commits the whole heap at start (`xmem_init_memtype_heaps`,
//! the console's size for it) and its allocator hands out ranges of it;
//! an allocation that finds no room stops the title at a break. The
//! allocator keeps its books beside the heap, not in it, and takes and
//! frees through two entries of its class (`xmem_extheap_alloc_vfn`,
//! `xmem_extheap_free_vfn`).
//! Nothing of the title's needs a byte of the heap
//! outside a live allocation, and none relies on an allocation's memory
//! being cleared.
//!
//! So the heap is only reserved here ([`on_demand`], asked by
//! `XMemVirtualAlloc`), at a size no quality option reaches, and the two
//! entries are detoured: an allocation's pages are committed when the
//! allocator hands it out ([`allocated`]), and when it is freed the pages
//! no neighbour shares are given back ([`freeing`]). The process then
//! holds what the title has allocated, not the console's worst case.
//!
//! The pages are given back before the allocator hears of the free: until
//! then no other allocation can be handed their range, and one handed a
//! neighbouring range meanwhile commits its own pages again before its
//! caller has the address.
//!
//! On the console a freed range stays readable. A read or write of the
//! heap outside a live allocation (the title's after a free, or one of
//! ours of a buffer just released) faults here; the handler commits the
//! page and has the instruction run again, and the count is in the memory
//! line ([`figures`]).
//!
//! On AMD APUs (`crate::host::uma_opt`), where title memory and the card's
//! are one pool, a buffer the GPU owns (`crate::wcheap`, taken) that the
//! creation gave no initial data has the pages only it holds given back
//! when its creation returns ([`decommit_owned`]): its copy is in the
//! card's memory and those pages hold nothing but zeros the title never
//! wrote. A write lock over it commits them again before the title has
//! its pointer ([`ensure_committed`]).

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed, Ordering::SeqCst};

use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_DECOMMIT, VirtualAlloc, VirtualFree};

/// The host's page.
const PAGE: usize = 4096;

/// The title's allocator object for the heap, 0 until [`arm`].
static ALLOCATOR: AtomicUsize = AtomicUsize::new(0);
/// The heap's reservation and the protection its pages are committed with,
/// zeros until [`reserved`].
static RANGE: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static PROTECT: AtomicUsize = AtomicUsize::new(0);
/// Live allocation entry tracking length, early-decommitted bytes, and whether
/// the initial `VirtualAlloc` commit succeeded and was counted in `COUNTS[0]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Allocation {
    len: usize,
    given: usize,
    counted: bool,
}

/// Live allocations by address.
static LIVE: Mutex<BTreeMap<usize, Allocation>> = Mutex::new(BTreeMap::new());
/// Whether [`decommit_owned`] ever gave pages back: until then
/// [`ensure_committed`] asks nothing. Set before the pages go.
static EVER_DECOMMITTED: AtomicBool = AtomicBool::new(false);
/// Bytes committed now and at most, pages committed by the handler, and
/// commits the host refused; then, since [`figures`] last took them, the
/// commits of [`allocated`] and [`ensure_committed`], nanoseconds in them,
/// the decommits of [`freeing`] and [`decommit_owned`] and nanoseconds in
/// them (each under the live allocations' lock, in every build).
static COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
const COMMITS: usize = 4;
const COMMIT_NS: usize = 5;
const DECOMMITS: usize = 6;
const DECOMMIT_NS: usize = 7;
/// Frames presented when [`figures`] last took the per-frame counts.
static FIGURES_FRAME: AtomicU64 = AtomicU64::new(0);

/// The detours on the allocator's entries are in place for the allocator
/// object at `allocator`: from now on the heap's reservation is not
/// committed. Call before the title runs.
pub fn arm(allocator: usize) {
    ALLOCATOR.store(allocator, Relaxed);
}

/// Whether a reservation with these arguments of `XMemVirtualAlloc` is the
/// heap's and is to be made without its commit.
pub fn on_demand(kind: u32, flags: u64, protect: u32) -> bool {
    ALLOCATOR.load(Relaxed) != 0 && crate::regions::is_wc_heap(kind, flags, protect)
}

/// The heap was reserved at `[base, base + len)`, its pages to be
/// committed with the host protection `protect`.
pub fn reserved(base: usize, len: usize, protect: u32) {
    PROTECT.store(protect as usize, Relaxed);
    RANGE[1].store(base + len, Relaxed);
    RANGE[0].store(base, Relaxed);
    install();
}

fn in_range(at: usize) -> bool {
    let base = RANGE[0].load(Relaxed);
    base != 0 && base <= at && at < RANGE[1].load(Relaxed)
}

fn live() -> std::sync::MutexGuard<'static, BTreeMap<usize, Allocation>> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The whole pages `[from, to)` the allocation `[start, start + len)`
/// touches that no other live allocation of `neighbours` (which may hold
/// the allocation itself) shares; `None` if there are none. A page part
/// of the allocation and part of no live allocation is the allocation's.
/// Ported from neon-agi/tequila `3b383a4` (without its sub-range: here the
/// buffer is the whole allocation).
fn unshared_interior_pages(
    start: usize,
    len: usize,
    neighbours: &BTreeMap<usize, Allocation>,
) -> Option<(usize, usize)> {
    if len == 0 {
        return None;
    }
    let end = start.checked_add(len)?;
    let below = neighbours
        .range(..start)
        .next_back()
        .map_or(0, |(&a, entry)| a + entry.len);
    let above = neighbours
        .range(start + 1..)
        .next()
        .map_or(usize::MAX, |(&a, _)| a);
    let from = (start & !(PAGE - 1)).max(below.next_multiple_of(PAGE));
    let to = end.next_multiple_of(PAGE).min(above & !(PAGE - 1));
    (from < to).then_some((from, to))
}

/// The live allocation at `start`, a buffer the GPU owns whose creation
/// gave it no initial data and just returned (`crate::wcheap`), on an AMD
/// APU: the pages only it holds are given back, once. Its copy is in the
/// card's memory; title memory is a duplicate the title has not written.
///
/// **The zero-page guarantee.** A page given back reads as zeros when it
/// is touched again (committed by [`ensure_committed`], or by the heap's
/// fault handler on a CPU access). Those zeros are what the page
/// held: the allocation's pages are committed fresh by [`allocated`] (a
/// page no live allocation held was given back at its last free,
/// [`freeing`]; one the handler committed meanwhile holds no live buffer's
/// bytes), the creation copied no initial data in, and this runs at the
/// creation's return, before the title has the buffer to lock or write.
/// So every reader of title memory there (a lock close's
/// upload or direct copy of the whole buffer, `crate::shadow`; a read
/// lock; the title's own reads; the layer's diagnostics) sees the bytes it
/// would have seen with the pages kept, and nothing that goes up to the
/// copy differs. Pages a live neighbour shares are kept. A write lock
/// commits the whole allocation again before the title has its pointer
/// ([`ensure_committed`]), and nothing gives it back a second time.
///
/// Writes into title memory must keep the bytes they put there: a CPU
/// store faults into the handler, which commits the page and has the store
/// run again; a write through the kernel does not fault (the kernel
/// reports the page missing and writes nothing), so each of the layer's
/// kernel writers into title memory commits the pages first
/// ([`ensure_committed`]): the title copies the layer carries out
/// (`crate::host::copy_mapped` with a title destination), the copies of
/// what shaders wrote back into title memory (`crate::host::write_mapped`),
/// and the runtime's file and storage reads into title memory
/// (`crate::watch::kernel_write_begins`, from `vx-hle`'s file reads and
/// DirectStorage requests).
///
/// TEQUILA also gives back a buffer with initial data after its first
/// upload; that is not done here: a later write lock that rewrites only
/// part of the buffer would send zeros over the untouched initial data,
/// since each close sends the whole buffer up from title memory.
/// Ported from neon-agi/tequila `3b383a4`.
pub(crate) fn decommit_owned(start: usize) {
    if start == 0 || !in_range(start) {
        return;
    }
    let mut live = live();
    let Some(&entry) = live.get(&start) else {
        // The buffer's memory is not where an allocation of the heap
        // starts: nothing is given back (said once).
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!(
                start = format_args!("{start:#x}"),
                "write-combined heap: a buffer the GPU owns does not start an allocation; its pages are \
                 kept (said once)"
            );
        });
        return;
    };
    let (len, given) = (entry.len, entry.given);
    if given != 0 || !entry.counted {
        return;
    }
    let Some((from, to)) = unshared_interior_pages(start, len, &live) else {
        return;
    };
    // Before the pages go: a lock asking after them sees it
    // ([`ensure_committed`]).
    EVER_DECOMMITTED.store(true, SeqCst);
    let started = std::time::Instant::now();
    // SAFETY: whole pages of the heap's reservation that no other live
    // allocation reaches, of an allocation the title has no pointer to yet.
    let ok = unsafe { VirtualFree(from as *mut _, to - from, MEM_DECOMMIT) } != 0;
    COUNTS[DECOMMIT_NS].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
    COUNTS[DECOMMITS].fetch_add(1, Relaxed);
    if !ok {
        return;
    }
    live.insert(start, Allocation { len, given: to - from, counted: entry.counted });
    COUNTS[0].fetch_sub((to - from) as u64, Relaxed);
}

/// A write lock over `[start, start + len)` is about to give the title its
/// pointer, or the layer is about to write there through the kernel
/// (`crate::host::copy_mapped`, `crate::host::write_mapped`,
/// `crate::watch::kernel_write_begins`), whose writes
/// do not fault into the heap's handler: every live allocation it meets
/// whose pages were given back early ([`decommit_owned`]) is committed
/// again, whole (the pages come back zero-filled, which is what they
/// held). Nothing is asked until a page was given back early.
/// Ported from neon-agi/tequila `3b383a4`.
pub(crate) fn ensure_committed(start: usize, len: usize) {
    if !EVER_DECOMMITTED.load(SeqCst) || start == 0 || len == 0 || !in_range(start) {
        return;
    }
    let end = start.saturating_add(len);
    let mut live = live();
    let first = live
        .range(..=start)
        .next_back()
        .filter(|&(&a, entry)| a + entry.len > start)
        .map(|(&a, _)| a);
    let rest = live.range(start + 1..end).map(|(&a, _)| a);
    let early: Vec<usize> = first
        .into_iter()
        .chain(rest)
        .filter(|a| live[a].given != 0)
        .collect();
    for at in early {
        let entry = live[&at];
        let (n, given) = (entry.len, entry.given);
        let (from, to) = (at & !(PAGE - 1), (at + n).next_multiple_of(PAGE));
        let started = std::time::Instant::now();
        // SAFETY: pages of the heap's reservation; committing a committed
        // page leaves it as it is.
        let done = unsafe {
            VirtualAlloc(
                from as *const _,
                to - from,
                MEM_COMMIT,
                PROTECT.load(Relaxed) as u32,
            )
        };
        COUNTS[COMMIT_NS].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
        COUNTS[COMMITS].fetch_add(1, Relaxed);
        if done.is_null() {
            let error = std::io::Error::last_os_error();
            COUNTS[3].fetch_add(1, Relaxed);
            tracing::error!(at = format_args!("{at:#x}"), len = n, %error, "write-combined heap: pages given back early could not be committed again");
            continue;
        }
        live.insert(at, Allocation { len: n, given: 0, counted: entry.counted });
        if entry.counted {
            let now = COUNTS[0].fetch_add(given as u64, Relaxed) + given as u64;
            COUNTS[1].fetch_max(now, Relaxed);
        }
    }
}

/// The allocator object `allocator` handed out `[at, at + len)`: its pages
/// are committed before the caller has the address.
pub fn allocated(allocator: usize, at: usize, len: usize) {
    if at == 0 || allocator != ALLOCATOR.load(Relaxed) || !in_range(at) {
        return;
    }
    allocated_with(at, len, |from, bytes| {
        // SAFETY: pages of the heap's reservation; committing a committed page
        // leaves it as it is.
        unsafe { VirtualAlloc(from as *const _, bytes, MEM_COMMIT, PROTECT.load(Relaxed) as u32) != std::ptr::null_mut() }
    });
}

fn allocated_with(at: usize, len: usize, commit: impl FnOnce(usize, usize) -> bool) {
    let len = len.max(1);
    let (from, to) = (at & !(PAGE - 1), (at + len).next_multiple_of(PAGE));
    let mut live = live();
    let started = std::time::Instant::now();
    let ok = commit(from, to - from);
    COUNTS[COMMIT_NS].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
    COUNTS[COMMITS].fetch_add(1, Relaxed);
    live.insert(at, Allocation { len, given: 0, counted: ok });
    if !ok {
        let error = std::io::Error::last_os_error();
        COUNTS[3].fetch_add(1, Relaxed);
        tracing::error!(at = format_args!("{at:#x}"), len, %error, "write-combined heap: an allocation's pages could not be committed");
        return;
    }
    let now = COUNTS[0].fetch_add((to - from) as u64, Relaxed) + (to - from) as u64;
    COUNTS[1].fetch_max(now, Relaxed);
}

/// The allocator object `allocator` is about to free the allocation at
/// `at`: the pages no live neighbour shares are given back.
pub fn freeing(allocator: usize, at: usize) {
    if at == 0 || allocator != ALLOCATOR.load(Relaxed) || !in_range(at) {
        return;
    }
    freeing_with(at, |from, bytes| {
        // SAFETY: whole pages of the heap's reservation that no live
        // allocation reaches; the allocator has not freed the range yet,
        // so none is handed it meanwhile.
        unsafe {
            VirtualFree(from as *mut _, bytes, MEM_DECOMMIT);
        }
    });
}

fn freeing_with(at: usize, decommit: impl FnOnce(usize, usize)) {
    let mut live = live();
    let Some(entry) = live.remove(&at) else {
        return;
    };
    let (len, given) = (entry.len, entry.given);
    let below = live
        .range(..at)
        .next_back()
        .map_or(0, |(&a, e)| a + e.len);
    let above = live.range(at..).next().map_or(usize::MAX, |(&a, _)| a);
    let from = (at & !(PAGE - 1)).max(below.next_multiple_of(PAGE));
    let to = (at + len).next_multiple_of(PAGE).min(above & !(PAGE - 1));
    if entry.counted {
        let counted = (at + len).next_multiple_of(PAGE) - (at & !(PAGE - 1));
        COUNTS[0].fetch_sub(counted.saturating_sub(given) as u64, Relaxed);
    }
    if from < to {
        let started = std::time::Instant::now();
        decommit(from, to - from);
        COUNTS[DECOMMIT_NS].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
        COUNTS[DECOMMITS].fetch_add(1, Relaxed);
    }
}

/// Bytes of the heap committed for live allocations now and at most (a
/// page two allocations share counted for each), pages the handler
/// committed for an access outside a live allocation, and commits the host
/// refused; then per frame since the last call, commits, milliseconds in
/// them, decommits and milliseconds in them. `None` while the heap is the
/// title's own commit.
pub(crate) fn figures() -> Option<([u64; 4], [f64; 4])> {
    if RANGE[0].load(Relaxed) == 0 {
        return None;
    }
    let now = crate::queue::presented();
    let frames = now.saturating_sub(FIGURES_FRAME.swap(now, Relaxed)).max(1) as f64;
    let per_frame = [COMMITS, COMMIT_NS, DECOMMITS, DECOMMIT_NS].map(|i| {
        let n = COUNTS[i].swap(0, Relaxed) as f64 / frames;
        if i == COMMIT_NS || i == DECOMMIT_NS { n / 1e6 } else { n }
    });
    Some((std::array::from_fn(|i| COUNTS[i].load(Relaxed)), per_frame))
}

/// Installs the handler for an access of the heap outside a live
/// allocation, once.
fn install() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn outside(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched.
        let r = unsafe { &*(*info).ExceptionRecord };
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS || r.NumberParameters < 2 {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let (what, at) = (r.ExceptionInformation[0], r.ExceptionInformation[1]);
        if what > 1 || !in_range(at) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let page = at & !(PAGE - 1);
        // SAFETY: a page of the heap's reservation. No lock is taken: a
        // free giving the same page back at this moment leaves it to fault
        // once more.
        if unsafe { VirtualAlloc(page as *const _, PAGE, MEM_COMMIT, PROTECT.load(Relaxed) as u32) }.is_null() {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        if COUNTS[2].fetch_add(1, Relaxed) < 8 {
            // With pages given back early ([`decommit_owned`]), the page may
            // be one of a live buffer's (no lock is taken here to tell).
            if EVER_DECOMMITTED.load(Relaxed) {
                tracing::warn!(
                    at = format_args!("{at:#x}"),
                    code = format_args!("{:#x}", r.ExceptionAddress as usize),
                    write = what == 1,
                    "write-combined heap: an access to a page not committed (outside a live allocation, or \
                     given back early from a buffer the GPU owns), its page committed"
                );
            } else {
                tracing::warn!(
                    at = format_args!("{at:#x}"),
                    code = format_args!("{:#x}", r.ExceptionAddress as usize),
                    write = what == 1,
                    "write-combined heap: an access outside a live allocation, its page committed"
                );
            }
        }
        EXCEPTION_CONTINUE_EXECUTION
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: a handler that reads the record it is given and commits
    // memory of ours.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(outside));
    });
}

#[cfg(test)]
mod tests {
    use super::{
        Allocation, COUNTS, LIVE, PAGE, allocated, allocated_with, arm, decommit_owned,
        ensure_committed, freeing, freeing_with, live, reserved, unshared_interior_pages,
    };
    use std::collections::BTreeMap;
    use std::sync::atomic::Ordering::Relaxed;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_READWRITE,
        VirtualAlloc, VirtualFree, VirtualQuery,
    };

    /// The tests that arm the heap's state (one reservation at a time).
    static HEAP: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Live allocations as `LIVE` holds them, none given back early.
    fn map(allocations: &[(usize, usize)]) -> BTreeMap<usize, Allocation> {
        allocations
            .iter()
            .map(|&(at, len)| (at, Allocation { len, given: 0, counted: true }))
            .collect()
    }

    // Ported from neon-agi/tequila `3b383a4` (`unshared_interior_pages_preserves_neighbor_and_header_boundaries`),
    // without its sub-range: the whole allocation is the buffer.
    #[test]
    fn unshared_interior_pages_page_aligned_lone_allocation_is_all_given_back() {
        let live = map(&[
            (0x08_000 - 0x100, 0x100),
            (0x10_000, 0x10_000),
            (0x30_000, 0x100),
        ]);
        assert_eq!(
            unshared_interior_pages(0x10_000, 0x10_000, &live),
            Some((0x10_000, 0x20_000))
        );
    }

    #[test]
    fn unshared_interior_pages_keeps_boundary_pages_a_neighbour_shares() {
        let live = map(&[(0x10_000, 0x800), (0x10_800, 0x4_000), (0x14_800, 0x100)]);
        assert_eq!(
            unshared_interior_pages(0x10_800, 0x4_000, &live),
            Some((0x11_000, 0x14_000))
        );
        // Only the page below shared: the last page, no one else's, goes too.
        let live = map(&[(0x10_000, 0x800), (0x10_800, 0x4_000)]);
        assert_eq!(
            unshared_interior_pages(0x10_800, 0x4_000, &live),
            Some((0x11_000, 0x15_000))
        );
    }

    #[test]
    fn unshared_interior_pages_lone_unaligned_allocation_gives_every_page_it_touches() {
        let live = map(&[(0x10_800, 0x4_000)]);
        assert_eq!(
            unshared_interior_pages(0x10_800, 0x4_000, &live),
            Some((0x10_000, 0x15_000))
        );
    }

    #[test]
    fn unshared_interior_pages_under_three_pages_between_neighbours_gives_none() {
        // Sub-page, touching both neighbours.
        let live = map(&[(0x10_000, 0x100), (0x10_100, PAGE / 2), (0x10_900, 0x100)]);
        assert_eq!(unshared_interior_pages(0x10_100, PAGE / 2, &live), None);
        // Two pages, each shared with a neighbour.
        let live = map(&[(0x10_000, 0x800), (0x10_800, 0x1_000), (0x11_800, 0x100)]);
        assert_eq!(unshared_interior_pages(0x10_800, 0x1_000, &live), None);
        // Three pages: the middle one is its own.
        let live = map(&[(0x10_000, 0x800), (0x10_800, 0x2_000), (0x12_800, 0x100)]);
        assert_eq!(
            unshared_interior_pages(0x10_800, 0x2_000, &live),
            Some((0x11_000, 0x12_000))
        );
    }

    #[test]
    fn unshared_interior_pages_of_nothing_is_none() {
        let live = map(&[(0x10_000, 0)]);
        assert_eq!(unshared_interior_pages(0x10_000, 0, &live), None);
    }

    fn committed(at: usize) -> bool {
        // SAFETY: a query that fills a local structure.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let n = unsafe {
            VirtualQuery(
                at as *const _,
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        assert_ne!(n, 0);
        info.State == MEM_COMMIT
    }

    /// A reservation armed as the heap for the closure, then given back
    /// with the heap's state as it was.
    fn with_heap(len: usize, f: impl FnOnce(usize, usize)) {
        let _held = HEAP.lock().unwrap_or_else(|e| e.into_inner());
        const ALLOCATOR: usize = 0x5157_0000;
        // SAFETY: a fresh reservation of ours.
        let base =
            unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0);
        arm(ALLOCATOR);
        reserved(base, len, PAGE_READWRITE);
        f(base, ALLOCATOR);
        live().clear();
        super::RANGE[0].store(0, Relaxed);
        super::RANGE[1].store(0, Relaxed);
        arm(0);
        // SAFETY: the reservation made above.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn decommit_owned_gives_back_unshared_pages_and_ensure_committed_brings_them_back() {
        with_heap(1 << 20, |base, allocator| {
            let before = COUNTS[0].load(Relaxed);
            // A: one page and a half, sharing B's first page.
            let (a, a_len) = (base + 0x800, 0x1000);
            // B: pages 1..=9 of the reservation, its first shared with A,
            // nothing above it.
            let (b, b_len) = (base + 0x1800, 0x8000);
            allocated(allocator, a, a_len);
            allocated(allocator, b, b_len);
            // SAFETY: both allocations' pages were committed just above.
            unsafe {
                std::ptr::write_bytes(a as *mut u8, 0xA5, a_len);
                std::ptr::write_bytes(b as *mut u8, 0x5A, b_len);
            }
            let committed_both = COUNTS[0].load(Relaxed);

            decommit_owned(b);
            assert!(committed(base + PAGE), "the page B shares with A stays");
            for page in 2..10 {
                assert!(!committed(base + page * PAGE), "page {page} given back");
            }
            assert_eq!(live()[&b], Allocation { len: b_len, given: 8 * PAGE, counted: true });
            assert_eq!(COUNTS[0].load(Relaxed), committed_both - (8 * PAGE) as u64);
            // SAFETY: A's bytes, committed.
            assert!(
                unsafe { std::slice::from_raw_parts(a as *const u8, a_len) }
                    .iter()
                    .all(|&x| x == 0xA5)
            );

            // Given back once.
            decommit_owned(b);
            assert_eq!(COUNTS[0].load(Relaxed), committed_both - (8 * PAGE) as u64);

            // A lock over A alone leaves B as it is.
            ensure_committed(a, a_len);
            assert!(!committed(base + 2 * PAGE));

            // A lock inside B commits all of it again, zero-filled.
            ensure_committed(b + 0x10, 0x100);
            for page in 1..10 {
                assert!(committed(base + page * PAGE), "page {page} committed again");
            }
            assert_eq!(live()[&b], Allocation { len: b_len, given: 0, counted: true });
            assert_eq!(COUNTS[0].load(Relaxed), committed_both);
            // SAFETY: B's pages, committed again.
            let bytes = unsafe { std::slice::from_raw_parts(b as *const u8, b_len) };
            assert!(
                bytes[..PAGE / 2].iter().all(|&x| x == 0x5A),
                "on the shared page B's bytes stay"
            );
            assert!(
                bytes[PAGE / 2..].iter().all(|&x| x == 0),
                "the pages given back come back as zeros"
            );

            freeing(allocator, b);
            freeing(allocator, a);
            assert_eq!(COUNTS[0].load(Relaxed), before);
        });
    }

    /// The layer's kernel writes into title memory (which do not fault into
    /// the heap's handler) land in an allocation given back early.
    #[test]
    fn kernel_writes_into_pages_given_back_early_land() {
        with_heap(1 << 20, |base, allocator| {
            let b = base + 0x10_000;
            let len = 0x8000;
            let bytes: Vec<u8> = (0..0x1000u32).map(|i| (i % 251) as u8 + 1).collect();
            // A copy of what shaders wrote (`crate::host::write_mapped`).
            allocated(allocator, b, len);
            decommit_owned(b);
            assert!(!committed(b + 0x2000));
            crate::host::write_mapped((b + 0x2000) as *mut u8, bytes.as_ptr(), bytes.len());
            // SAFETY: B's pages, committed again by the write.
            let now = unsafe { std::slice::from_raw_parts(b as *const u8, len) };
            assert_eq!(&now[0x2000..0x3000], &bytes[..]);
            assert!(now[..0x2000].iter().chain(&now[0x3000..]).all(|&x| x == 0));
            freeing(allocator, b);
            // A title copy the layer carries out (`crate::host::copy_mapped`).
            allocated(allocator, b, len);
            decommit_owned(b);
            assert!(!committed(b + 0x4000));
            crate::host::copy_mapped((b + 0x4000) as *mut u8, bytes.as_ptr(), bytes.len(), true);
            // SAFETY: as above.
            let now = unsafe { std::slice::from_raw_parts(b as *const u8, len) };
            assert_eq!(&now[0x4000..0x5000], &bytes[..]);
            freeing(allocator, b);
        });
    }

    /// The runtime's file reads into title memory (`vx-hle`'s `ReadFile`,
    /// told by `crate::watch::kernel_write_begins`) write through the
    /// kernel too: they land in an allocation given back early.
    #[test]
    fn file_reads_into_pages_given_back_early_land() {
        use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        with_heap(1 << 20, |base, allocator| {
            let b = base + 0x10_000;
            let len = 0x8000;
            let bytes: Vec<u8> = (0..0x1000u32).map(|i| (i % 251) as u8 + 1).collect();
            allocated(allocator, b, len);
            decommit_owned(b);
            assert!(!committed(b + 0x2000));
            crate::watch::kernel_write_begins(b + 0x2000, bytes.len());
            assert!(committed(b + 0x2000), "committed again before the kernel writes");
            // The kernel's write, as a file read's: it does not fault.
            let mut done = 0;
            // SAFETY: our own process; `bytes` is readable and the
            // destination committed read-write memory of `len` bytes.
            let ok = unsafe {
                ReadProcessMemory(
                    GetCurrentProcess(),
                    bytes.as_ptr().cast(),
                    (b + 0x2000) as *mut _,
                    bytes.len(),
                    &mut done,
                )
            };
            assert!(ok != 0 && done == bytes.len(), "the kernel's write lands");
            crate::watch::kernel_wrote(b + 0x2000, bytes.len());
            // SAFETY: B's pages, committed again above.
            let now = unsafe { std::slice::from_raw_parts(b as *const u8, len) };
            assert_eq!(&now[0x2000..0x3000], &bytes[..]);
            assert!(now[..0x2000].iter().chain(&now[0x3000..]).all(|&x| x == 0));
            freeing(allocator, b);
        });
    }

    #[test]
    fn freeing_an_allocation_given_back_early_counts_only_what_it_still_held() {
        with_heap(1 << 20, |base, allocator| {
            let before = COUNTS[0].load(Relaxed);
            let b = base + 0x10_000;
            allocated(allocator, b, 0x10_000);
            decommit_owned(b);
            assert!(!committed(b));
            freeing(allocator, b);
            assert_eq!(COUNTS[0].load(Relaxed), before);
            assert!(LIVE.lock().unwrap().is_empty());
        });
    }

    #[test]
    fn ensure_committed_outside_the_heap_or_with_nothing_given_back_does_nothing() {
        with_heap(1 << 20, |base, allocator| {
            let b = base + 0x10_000;
            allocated(allocator, b, 0x10_000);
            let now = COUNTS[0].load(Relaxed);
            ensure_committed(b, 0x10_000);
            ensure_committed(0x1000, 0x1000);
            assert_eq!(COUNTS[0].load(Relaxed), now);
            freeing(allocator, b);
        });
    }

    #[test]
    fn failed_commit_does_not_underflow_committed_bytes_and_preserves_shared_neighbour() {
        with_heap(1 << 20, |base, _allocator| {
            let before = COUNTS[0].load(Relaxed);
            let a = base + 0x10_800;
            let b = base + 0x11_000;
            // A succeeds and spans [0x10_000, 0x12_000).
            allocated_with(a, 0x1000, |_, _| true);
            assert_eq!(COUNTS[0].load(Relaxed), before + 2 * PAGE as u64);
            // B fails to commit: COUNTS[0] must not change, and freeing B must not subtract.
            allocated_with(b, 0x2000, |_, _| false);
            assert_eq!(COUNTS[0].load(Relaxed), before + 2 * PAGE as u64);
            let mut freed = None;
            freeing_with(b, |from, bytes| freed = Some((from, bytes)));
            assert_eq!(COUNTS[0].load(Relaxed), before + 2 * PAGE as u64);
            // Shared page 0x11_000 belongs to A; only B's unshared tail page goes.
            assert_eq!(freed, Some((base + 0x12_000, PAGE)));
            freeing_with(a, |_, _| {});
            assert_eq!(COUNTS[0].load(Relaxed), before);
        });
    }

    /// Synthetic micro-benchmark: 1000 allocations of 256 KiB laid end to
    /// end at a half-page offset (each shares its first and last page with
    /// a neighbour) in one reservation, through the heap's own entries:
    /// commit ([`allocated`]), giving the interior back
    /// ([`decommit_owned`]), committing it again ([`ensure_committed`]),
    /// and giving it back after the title wrote every page
    /// (`decommit_touched`, the pages then hold memory). `saved`: the
    /// interior bytes given back.
    #[test]
    #[ignore = "benchmark"]
    fn decommit_recommit_bench() {
        const N: usize = 1000;
        const LEN: usize = 256 << 10;
        with_heap(N * LEN + 4 * PAGE, |base, allocator| {
            let at = |i: usize| base + PAGE / 2 + i * LEN;
            let per_op = |t: std::time::Duration| t.as_secs_f64() * 1e6 / N as f64;
            let timed = |f: &dyn Fn(usize)| {
                let started = std::time::Instant::now();
                for i in 0..N {
                    f(at(i));
                }
                started.elapsed()
            };
            let commit = timed(&|a| allocated(allocator, a, LEN));
            let decommit = timed(&|a| decommit_owned(a));
            let saved: usize = live().values().map(|e| e.given).sum();
            let recommit = timed(&|a| ensure_committed(a, LEN));
            assert!(live().values().all(|e| e.given == 0));
            for i in 0..N {
                // SAFETY: the allocation's pages, committed again above.
                unsafe { std::ptr::write_bytes(at(i) as *mut u8, 1, LEN) };
            }
            let decommit_touched = timed(&|a| decommit_owned(a));
            for i in 0..N {
                freeing(allocator, at(i));
            }
            println!("BENCH wcheap/commit {:.3} us/op", per_op(commit));
            println!("BENCH wcheap/decommit {:.3} us/op", per_op(decommit));
            println!("BENCH wcheap/recommit {:.3} us/op", per_op(recommit));
            println!(
                "BENCH wcheap/decommit_touched {:.3} us/op",
                per_op(decommit_touched)
            );
            println!("BENCH wcheap/saved {:.3} MB", saved as f64 / 1e6);
            // 63 pages each; the first and last allocations also have an outer
            // page no neighbour shares.
            assert_eq!(saved, N * (LEN - PAGE) + 2 * PAGE);
        });
    }
}
