//! Host-heap guard against stale title `VirtualFree` calls (adapted from
//! `skuza-oss/vodka` `#2116`, GPL-3.0-or-later).
//!
//! The layer's own heap (Rust's global allocator, mimalloc) shares the
//! process's address space with the title's `VirtualAlloc` memory, its
//! system heaps and the driver's. A stale `VirtualFree` the title makes on
//! an address it previously freed (whose virtual range was since reused by
//! mimalloc) would release pages under live Rust objects (`Arc`s, tables,
//! shader caches) and fault later with `MEM_FREE`.
//!
//! The binary registers mimalloc v3's O(1) page-map check (`mi_is_in_heap_region`)
//! via [`set_check`] before the title runs. [`touches`] checks committed regions
//! of a proposed `VirtualFree` range at 64 KiB mimalloc slice granularity, and
//! `modules::vmem::VirtualFree` refuses any release overlapping live allocator
//! pages with `ERROR_INVALID_ADDRESS`.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Whether an address lies in a page the allocator has in use.
pub type Check = fn(*const c_void) -> bool;

static CHECK: OnceLock<Check> = OnceLock::new();

/// Registers the allocator's page-map predicate ([`Check`]); set once by the
/// binary before the title runs. Without it nothing is checked (tools, tests).
pub fn set_check(check: Check) {
    if CHECK.set(check).is_ok() {
        tracing::info!(
            "host heap guard: title VirtualFree calls overlapping the layer's allocator are refused"
        );
    }
}

/// Sampling step: mimalloc v3's 64 KiB slice (every slice of a page in use
/// maps to its page in the allocator's page map).
const GRAIN: usize = 64 << 10;

/// Whether `address` lies in a page the allocator has in use (`false` with no
/// check registered).
pub fn holds(address: usize) -> bool {
    CHECK.get().is_some_and(|check| check(address as *const c_void))
}

/// Whether any page the allocator has in use lies in `[from, to)` using an
/// already-loaded [`Check`] predicate.
#[inline]
fn holds_any_with(check: Check, from: usize, to: usize) -> bool {
    if from >= to {
        return false;
    }
    let mut at = from & !(GRAIN - 1);
    while at < to {
        if check(at.max(from) as *const c_void) {
            return true;
        }
        let Some(next) = at.checked_add(GRAIN) else {
            break;
        };
        at = next;
    }
    check((to - 1) as *const c_void)
}

/// Whether any page the allocator has in use lies in `[from, to)`.
pub fn holds_any(from: usize, to: usize) -> bool {
    let Some(&check) = CHECK.get() else {
        return false;
    };
    holds_any_with(check, from, to)
}

const MEM_DECOMMIT: u32 = 0x4000;
const MEM_RELEASE: u32 = 0x8000;

/// The address range `VirtualFree(address, size, kind)` would affect: with
/// `MEM_RELEASE` and `size == 0`, the entire reservation starting at `address`
/// (`None` if `address` is not `AllocationBase`); with non-zero `size`,
/// `[address, address + size)`; with `MEM_DECOMMIT` and `size == 0`, the rest
/// of the reservation from `address`.
#[cfg(windows)]
fn span(address: usize, size: usize, kind: u32) -> Option<(usize, usize)> {
    use windows_sys::Win32::System::Memory::{MEM_FREE, MEMORY_BASIC_INFORMATION, VirtualQuery};
    if address == 0 || kind & (MEM_DECOMMIT | MEM_RELEASE) == 0 {
        return None;
    }
    if size != 0 {
        return Some((address, address.checked_add(size)?));
    }
    let query = |at: usize| {
        // SAFETY: zeroed MEMORY_BASIC_INFORMATION is valid; VirtualQuery only
        // reads OS address-space bookkeeping.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let got = unsafe {
            VirtualQuery(
                at as *const c_void,
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        (got != 0 && info.State != MEM_FREE).then_some(info)
    };
    let first = query(address)?;
    let base = first.AllocationBase as usize;
    if kind & MEM_RELEASE != 0 && base != address {
        return None;
    }
    let mut end = first.BaseAddress as usize + first.RegionSize;
    while let Some(info) = query(end).filter(|i| i.AllocationBase as usize == base) {
        end = info.BaseAddress as usize + info.RegionSize;
    }
    Some((address, end))
}

#[cfg(not(windows))]
fn span(_: usize, _: usize, _: u32) -> Option<(usize, usize)> {
    None
}

/// Whether `VirtualFree(address, size, kind)` would free or decommit pages the
/// allocator has in use. Only committed sub-regions are sampled.
pub fn touches(address: usize, size: usize, kind: u32) -> bool {
    let Some(&check) = CHECK.get() else {
        return false;
    };
    let Some((from, to)) = span(address, size, kind) else {
        return false;
    };
    committed_held(check, from, to)
}

/// Checks whether any committed sub-region of `[from, to)` contains an active
/// allocator page without performing any heap allocations.
#[cfg(windows)]
fn committed_held(check: Check, from: usize, to: usize) -> bool {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};
    let mut at = from;
    while at < to {
        // SAFETY: zeroed MEMORY_BASIC_INFORMATION is valid; VirtualQuery reads
        // address-space bookkeeping only.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `VirtualQuery` inspects OS address-space metadata without dereferencing `at`.
        if unsafe {
            VirtualQuery(
                at as *const c_void,
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        } == 0
        {
            return holds_any_with(check, at, to);
        }
        let end = (info.BaseAddress as usize)
            .saturating_add(info.RegionSize)
            .min(to);
        if end <= at {
            return holds_any_with(check, at, to);
        }
        if info.State == MEM_COMMIT && holds_any_with(check, at, end) {
            return true;
        }
        at = end;
    }
    false
}

#[cfg(not(windows))]
fn committed_held(check: Check, from: usize, to: usize) -> bool {
    holds_any_with(check, from, to)
}

/// Refused title `VirtualFree` calls since startup.
static REFUSED: AtomicU64 = AtomicU64::new(0);

/// Records and logs a refused release (first 32 times, then every 1024th).
pub fn refused(address: usize, size: usize, kind: u32, caller: &str) {
    let n = REFUSED.fetch_add(1, Relaxed) + 1;
    if n <= 32 || n.is_multiple_of(1024) {
        let (from, to) = span(address, size, kind).unwrap_or((address, address.saturating_add(size)));
        tracing::error!(
            address = format_args!("{address:#x}"),
            size = format_args!("{size:#x}"),
            kind = format_args!("{kind:#x}"),
            range = format_args!("{from:#x}..{to:#x}"),
            caller,
            count = n,
            "host heap guard: refused title VirtualFree over memory held by the layer's allocator \
             (caller attempted to release an address it no longer owns)"
        );
    }
}

/// Refused releases since startup ([`refused`]).
pub fn refused_count() -> u64 {
    REFUSED.load(Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    static HEAP_FROM: AtomicUsize = AtomicUsize::new(0);
    static HEAP_TO: AtomicUsize = AtomicUsize::new(0);

    fn fake_heap(p: *const c_void) -> bool {
        (HEAP_FROM.load(Relaxed)..HEAP_TO.load(Relaxed)).contains(&(p as usize))
    }

    #[cfg(windows)]
    #[test]
    fn a_release_over_the_heap_is_caught_and_one_beside_it_is_not() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        set_check(fake_heap);
        // SAFETY: reservations of our own, released below.
        unsafe {
            let heap = VirtualAlloc(
                std::ptr::null(),
                8 * GRAIN,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE,
            ) as usize;
            let title = VirtualAlloc(
                std::ptr::null(),
                4 * GRAIN,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE,
            ) as usize;
            assert!(heap != 0 && title != 0);
            HEAP_FROM.store(heap + 3 * GRAIN, Relaxed);
            HEAP_TO.store(heap + 4 * GRAIN, Relaxed);

            assert!(touches(heap, 0, MEM_RELEASE));
            assert!(touches(heap + 2 * GRAIN, 2 * GRAIN, MEM_DECOMMIT));
            assert!(!touches(heap, 2 * GRAIN, MEM_DECOMMIT));
            assert!(!touches(title, 0, MEM_RELEASE));
            assert!(!touches(title, GRAIN, MEM_DECOMMIT));
            assert!(!touches(heap + GRAIN, 0, MEM_RELEASE));

            // Reserved-only pages cannot hold live allocator objects.
            let reserved = VirtualAlloc(
                std::ptr::null(),
                4 * GRAIN,
                MEM_RESERVE,
                PAGE_READWRITE,
            ) as usize;
            assert_ne!(reserved, 0);
            HEAP_FROM.store(reserved + 2 * GRAIN, Relaxed);
            HEAP_TO.store(reserved + 3 * GRAIN, Relaxed);
            assert!(!touches(reserved, 0, MEM_RELEASE));
            assert!(!touches(reserved + GRAIN, 2 * GRAIN, MEM_DECOMMIT));

            // Once committed, the same range is protected.
            assert_ne!(
                VirtualAlloc(
                    (reserved + 2 * GRAIN) as *const c_void,
                    GRAIN,
                    MEM_COMMIT,
                    PAGE_READWRITE
                ),
                std::ptr::null_mut()
            );
            assert!(touches(reserved, 0, MEM_RELEASE));
            assert!(touches(reserved + GRAIN, 2 * GRAIN, MEM_DECOMMIT));
            assert_ne!(VirtualFree(reserved as *mut c_void, 0, MEM_RELEASE), 0);

            HEAP_FROM.store(heap + 3 * GRAIN, Relaxed);
            HEAP_TO.store(heap + 4 * GRAIN, Relaxed);
            refused(heap, 0, MEM_RELEASE, "test");
            assert!(refused_count() >= 1);

            HEAP_FROM.store(0, Relaxed);
            HEAP_TO.store(0, Relaxed);
            assert_ne!(VirtualFree(heap as *mut c_void, 0, MEM_RELEASE), 0);
            assert_ne!(VirtualFree(title as *mut c_void, 0, MEM_RELEASE), 0);
        }
    }

    #[cfg(windows)]
    #[test]
    fn span_of_a_release_is_the_whole_reservation() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        // SAFETY: reservation owned by this test, released below.
        unsafe {
            let base = VirtualAlloc(
                std::ptr::null(),
                4 * GRAIN,
                MEM_RESERVE,
                PAGE_READWRITE,
            ) as usize;
            assert_ne!(base, 0);
            assert_ne!(
                VirtualAlloc(
                    (base + GRAIN) as *const c_void,
                    GRAIN,
                    MEM_COMMIT,
                    PAGE_READWRITE
                ),
                std::ptr::null_mut()
            );
            assert_eq!(span(base, 0, MEM_RELEASE), Some((base, base + 4 * GRAIN)));
            assert_eq!(span(base + GRAIN, 0, MEM_RELEASE), None);
            assert_eq!(
                span(base + GRAIN, GRAIN, MEM_DECOMMIT),
                Some((base + GRAIN, base + 2 * GRAIN))
            );
            assert_eq!(span(base, 0, 0), None);
            assert_ne!(VirtualFree(base as *mut c_void, 0, MEM_RELEASE), 0);
        }
    }

    #[test]
    fn holds_any_with_handles_unaligned_endpoints_and_high_address_without_overflow() {
        fn match_tail(p: *const c_void) -> bool {
            p as usize == usize::MAX - 1
        }
        assert!(!holds_any_with(match_tail, 100, 100));
        assert!(!holds_any_with(match_tail, 200, 100));
        assert!(holds_any_with(match_tail, usize::MAX - 2 * GRAIN, usize::MAX));
        assert!(!holds_any_with(match_tail, usize::MAX - 2 * GRAIN, usize::MAX - 1));
    }
}

#[cfg(test)]
mod hostheap_more_tests {
    use super::*;
    use std::sync::atomic::Ordering::Relaxed;

    #[cfg(windows)]
    #[test]
    fn hostheap_more_span_nonzero_size_bounds_and_overflow() {
        assert_eq!(span(0, 0x40, MEM_DECOMMIT), None);
        assert_eq!(span(0x1000, 0x40, 0), None);
        assert_eq!(
            span(0x1000, 0x40, 0x1000),
            None,
            "MEM_COMMIT alone is not a free kind"
        );
        assert_eq!(span(0x1000, 0x20, MEM_DECOMMIT), Some((0x1000, 0x1020)));
        assert_eq!(span(0x1000, 0x20, MEM_RELEASE), Some((0x1000, 0x1020)));
        assert_eq!(
            span(0x1000, 0x20, MEM_DECOMMIT | MEM_RELEASE),
            Some((0x1000, 0x1020))
        );
        assert_eq!(span(usize::MAX - 0x0F, 0x20, MEM_DECOMMIT), None);
        assert_eq!(span(usize::MAX, 1, MEM_DECOMMIT), None);
        assert_eq!(span(0x1000, usize::MAX, MEM_RELEASE), None);
        assert_eq!(
            span(usize::MAX - 0x0F, 0x0F, MEM_DECOMMIT),
            Some((usize::MAX - 0x0F, usize::MAX))
        );
    }

    static SEEN: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
    static HIT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(usize::MAX);

    fn record(p: *const c_void) -> bool {
        let at = p as usize;
        SEEN.lock().unwrap().push(at);
        at == HIT.load(Relaxed)
    }

    fn sampled(from: usize, to: usize, hit: usize) -> (bool, Vec<usize>) {
        SEEN.lock().unwrap().clear();
        HIT.store(hit, Relaxed);
        let held = holds_any_with(record, from, to);
        let seen = SEEN.lock().unwrap().clone();
        (held, seen)
    }

    #[test]
    fn hostheap_more_holds_any_with_samples_grain_starts_from_and_last_byte() {
        assert_eq!(sampled(100, 100, usize::MAX), (false, vec![]));
        assert_eq!(sampled(200, 100, usize::MAX), (false, vec![]));

        assert_eq!(
            sampled(0x100, 0x102, usize::MAX),
            (false, vec![0x100, 0x101])
        );
        assert_eq!(
            sampled(0x1_2345, 0x1_2360, usize::MAX),
            (false, vec![0x1_2345, 0x1_235f])
        );
        assert_eq!(
            sampled(0x100, 0x1_0000, usize::MAX),
            (false, vec![0x100, 0xffff]),
            "a page at the exclusive end is not sampled"
        );
        assert_eq!(
            sampled(0x1_2345, 0x2_0010, usize::MAX),
            (false, vec![0x1_2345, 0x2_0000, 0x2_000f])
        );
        assert_eq!(
            sampled(0x100, 0x1_2000, 0x1_0000),
            (true, vec![0x100, 0x1_0000]),
            "stops at the first held page"
        );
    }

    #[test]
    fn hostheap_more_refused_counts_every_call_and_keeps_invalid_spans_safe() {
        let before = refused_count();
        refused(0, 0, MEM_DECOMMIT, "zero");
        refused(0x1000, 0x20, 0, "bad kind");
        refused(usize::MAX, 0x20, MEM_RELEASE, "overflow");
        let after = refused_count();
        assert!(after >= before + 3, "{before} -> {after}");
    }
}
