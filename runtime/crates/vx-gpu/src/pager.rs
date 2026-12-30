//! The layer's allocator of streamed memory, in place of the title's pager.
//!
//! **What it replaces.** The title's pager hands streamed resources
//! address ranges in two windows (A for the CPU, B for the GPU) and
//! maps pool pages under them with page-mapping calls on its own copy
//! queue. Here the windows are one
//! arena of ordinary title memory, write-watched like any plain reservation
//! (`crate::watch`), and nothing is mapped or unmapped in it: the
//! front end replaces the pager's entry points whole (`apps/victory`
//! `hooks::stream_pager`) and they call this module. `xmem_pager_init`
//! publishes the arena as both windows, so every address the title derives
//! from them (window B to A and back) is the arena address itself; the
//! title's own windows stay reserved and idle.
//!
//! **The arena.** A reservation of the window's size in the title's own
//! window's address range, made by the runtime as the title's plain
//! reservations are (`vx_hle` xmem `XMemVirtualAlloc`, registered in
//! `crate::regions`). Its pages are committed where the title's pager
//! mapped pool pages and decommitted where it unmapped them: a block's
//! first pages, as many as its chunk's size rounded to 64 KiB (the title
//! maps no more of a block), and a small page, at the hand-out; all of them
//! when the block or the emptied small page goes back to the free ones
//! (one a storage read still writes: when it leaves its rest). So what the
//! process has committed of the arena is what is handed out, and a title
//! or layer access to memory given back faults as it would on the console
//! once the unmap ran, where it read whatever the next owner wrote. The
//! layer's own reads of title memory at an address it holds from before a
//! release go through the kernel and fail there (`crate::safecopy`). Two
//! of its accesses come after the recording. The rectangle expansion
//! (`crate::draw`) reads its vertices at the submission: a streamed
//! buffer's only where a pipeline got no rectangle stage and its vertex
//! buffer is a piece (the pieces' line counts those reads). It reads a
//! piece's system copy with a copy that fails instead of faulting
//! (`crate::safecopy` `copy_known`): a page decommitted by then leaves the
//! rectangles zeroed and not drawn (counted in the pieces' line), and one
//! handed out again holds the next owner's bytes, as on the console. A
//! read-back's rows (`crate::host` `read_backs`) are written to the
//! address of the title's buffer object, which for a streamed buffer is
//! its piece's and no memory at all (`crate::pieces`).
//!
//! **The shapes.** As the title's pager hands them out:
//! - A chunk of over 61441 bytes gets a block of its own: 64 KiB pages, a
//!   power of two of them, aligned to the block's size, from a buddy
//!   allocator over the arena's pages ([`Buddy`]); the lowest free address
//!   that fits is taken.
//! - A smaller chunk gets 4 KiB slots in a small page (one 64 KiB page of 16
//!   slots); a chunk of the CPU (a resource map's virtual chunk) and one of
//!   the GPU (a physical chunk) never share a page. The first run of free
//!   slots that fits is taken, in the lowest page that has one.
//! - A map with a page count (`small_pages`, the trim of its last virtual
//!   chunk) gives back all of that chunk but its first slots: its page
//!   becomes a small page whose first `small_pages` slots stay handed out.
//!
//! **The budget.** The title's counter `g_mem_stream_pool_used` is kept as
//! the title's pager keeps it, under the title's own lock
//! (`g_xmem_pager_lock`, through the title's lock functions): a block adds
//! its chunk's size rounded to 64 KiB at the map's success, a new small
//! page adds 64 KiB, a small page emptied takes it back. A map whose
//! estimate does not fit under `g_mem_stream_pool_budget` is refused and
//! sets `g_mem_stream_starved`; a new small page is refused when the
//! counter stands at the budget. The peak is kept. This module keeps its
//! own count from what it holds, for the frame line beside the title's.
//!
//! **The GPU side.** Nothing of the arena is on the card: a buffer whose
//! memory lies in it has a piece of the layer's buffers (`crate::pieces`),
//! made from its bytes there and released when the memory comes back here
//! (a block, a small page's slots), and the ray-tracing structures named
//! in that memory end with it (`crate::rt::released`). Mip levels hold no
//! range of the arena: they are held under handles (`crate::mips`). A
//! loaded texture's bytes come with its chunk and go to the card under a
//! handle at the place; the pages that hold nothing else stay handed out
//! and committed, their content given up (`crate::streamed::placed`). Where
//! the title's pager would have unmapped pages of window B, the texture
//! events hear it (`crate::texevents::unmapped`).
//!
//! **Reads in flight.** The title's pager counts a block's users: a storage
//! read into a block holds it from its enqueue to its batch's poll, so a
//! block released meanwhile is not handed out again until the read is done.
//! Here a block or an emptied small page that a read the layer serves still
//! writes ([`install`]'s question, answered by the storage queue) rests
//! until it does not, and is looked at again before the next block is taken.
//! On a small page that other chunks still hold, only the slots given back
//! that a read writes rest ([`Small::resting`]), and they are looked at
//! again when their class would otherwise need another page
//! (`VICTORYX_PAGER_SLOT_REST`).
//! The title's count leaves at the release, as the title's does.
//!
//! **Checks.** A wrong hand-out corrupts memory silently. Every hand-out is
//! taken from free space only, so two live ones cannot overlap; every
//! release is checked against what is live there (a block of that shape, or
//! slots all handed out), and one that does not match is refused and said
//! loudly ([`breach`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering::{self, Relaxed}};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

use rustc_hash::FxHashMap;

/// The pager's page and a small page's slot.
pub const PAGE: usize = 64 << 10;
const SLOT: usize = 4 << 10;
/// The smallest chunk that gets a block of its own (the title's
/// `xmem_pager_alloc_resource_map`: a chunk of 0 to 61441 bytes gets slots).
const BIG: u64 = 61442;
/// Orders of the buddy allocator: blocks of 1 to 2^MAX_ORDER pages.
const MAX_ORDER: usize = 20;

/// Maximum committed bytes retained in the per-order warm LIFO pool on > 16 GiB hosts
/// under healthy commit headroom (ported from `larpcity/larp#6758`, GPL-3.0-or-later).
const WARM_CAP_NORMAL: u64 = 512 << 20;
/// Reduced warm pool cap on <= 16 GiB hosts or when system commit headroom drops below [`HEADROOM_LOW`].
const WARM_CAP_LOW: u64 = 128 << 20;
/// Warm pool cap when system commit headroom drops below [`HEADROOM_CRITICAL`].
const WARM_CAP_CRITICAL: u64 = 0;
const SMALL_HOST_RAM: u64 = 16 << 30;
const HEADROOM_LOW: u64 = 6 << 30;
const HEADROOM_CRITICAL: u64 = 3 << 30;
const HEADROOM_REFRESH: Duration = Duration::from_millis(250);

static ARENA_GEN: AtomicU64 = AtomicU64::new(0);
static ARENA_LIFECYCLE: Mutex<()> = Mutex::new(());
// Absolute committed pages that outlived their arena (storage writes or
// failed decommits). Only an overlapping reservation can adopt them.
static RETIRED_PAGES: Mutex<BTreeSet<usize>> = Mutex::new(BTreeSet::new());
static ACTIVE_DECOMMITS: AtomicUsize = AtomicUsize::new(0);
static DECOMMIT_WAIT: Mutex<()> = Mutex::new(());
static DECOMMIT_CV: Condvar = Condvar::new();
static WARM_CAP_CACHE: Mutex<Option<WarmCapCache>> = Mutex::new(None);
static LAST_WARM_CAP: AtomicU64 = AtomicU64::new(WARM_CAP_NORMAL);
const MAX_RECLAIM_RETRIES: usize = 2;

#[cfg(test)]
const TEST_HEADROOM_LIVE: u64 = u64::MAX;
#[cfg(test)]
const TEST_HEADROOM_NONE: u64 = u64::MAX - 1;
#[cfg(test)]
static TEST_HEADROOM: AtomicU64 = AtomicU64::new(TEST_HEADROOM_LIVE);

#[derive(Clone, Copy)]
struct WarmCapCache {
    checked: std::time::Instant,
    cap: u64,
}

fn explicit_warm_cap() -> Option<u64> {
    static OVERRIDE: OnceLock<Option<u64>> = OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        std::env::var("VICTORYX_PAGER_WARM_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(|mb| mb.min(1 << 20) << 20)
    })
}

fn warm_cap_for_memory(headroom: Option<u64>, total_phys: Option<u64>, explicit: Option<u64>) -> u64 {
    let normal = explicit.unwrap_or_else(|| {
        if total_phys.is_some_and(|n| n <= SMALL_HOST_RAM) {
            WARM_CAP_LOW
        } else {
            WARM_CAP_NORMAL
        }
    });
    if normal == 0 {
        return 0;
    }
    match headroom {
        None => normal,
        Some(h) if h < HEADROOM_CRITICAL => WARM_CAP_CRITICAL,
        Some(h) if h < HEADROOM_LOW => normal.min(WARM_CAP_LOW),
        Some(_) => normal,
    }
}

fn query_host_memory() -> (Option<u64>, Option<u64>) {
    #[cfg(test)]
    {
        let v = TEST_HEADROOM.load(Relaxed);
        if v == TEST_HEADROOM_NONE {
            return (None, None);
        }
        if v != TEST_HEADROOM_LIVE {
            return (Some(v), Some(32 << 30));
        }
    }
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `dwLength` matches the writable `MEMORYSTATUSEX` struct.
    if unsafe { GlobalMemoryStatusEx(&mut status) } != 0 {
        (Some(status.ullAvailPageFile), Some(status.ullTotalPhys))
    } else {
        (None, None)
    }
}

/// Samples the warm pool byte cap using a 250 ms cached system memory reading.
/// Must be called outside `STATE` and `Locked`.
fn cached_warm_cap() -> u64 {
    #[cfg(test)]
    if TEST_HEADROOM.load(Relaxed) != TEST_HEADROOM_LIVE {
        let (headroom, phys) = query_host_memory();
        return warm_cap_for_memory(headroom, phys, None);
    }
    let now = std::time::Instant::now();
    if let Ok(guard) = WARM_CAP_CACHE.try_lock() {
        if let Some(c) = *guard
            && now.saturating_duration_since(c.checked) < HEADROOM_REFRESH
        {
            return c.cap;
        }
        drop(guard);
        let (headroom, phys) = query_host_memory();
        let cap = warm_cap_for_memory(headroom, phys, explicit_warm_cap());
        LAST_WARM_CAP.store(cap, Relaxed);
        if let Ok(mut guard) = WARM_CAP_CACHE.try_lock() {
            *guard = Some(WarmCapCache { checked: now, cap });
        }
        return cap;
    }
    LAST_WARM_CAP.load(Relaxed)
}

const WARM_NONE: u32 = u32::MAX;

#[derive(Clone, Copy, Debug)]
struct WarmNode {
    page: u32,
    order: u8,
    committed: u32,
    age_prev: u32,
    age_next: u32,
    ord_prev: u32,
    ord_next: u32,
    exact_prev: u32,
    exact_next: u32,
}

#[derive(Clone, Copy, Debug)]
struct PendingDecommit {
    page: u32,
    order: Option<usize>,
    committed: u32,
}

struct DecommitGuard;

impl DecommitGuard {
    fn acquire() -> Self {
        ACTIVE_DECOMMITS.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for DecommitGuard {
    fn drop(&mut self) {
        if ACTIVE_DECOMMITS.fetch_sub(1, Ordering::AcqRel) == 1 {
            let _guard = DECOMMIT_WAIT.lock().unwrap_or_else(|e| e.into_inner());
            DECOMMIT_CV.notify_all();
        }
    }
}

fn wait_pending_decommits() {
    if ACTIVE_DECOMMITS.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut guard = DECOMMIT_WAIT.lock().unwrap_or_else(|e| e.into_inner());
    while ACTIVE_DECOMMITS.load(Ordering::Acquire) != 0 {
        guard = DECOMMIT_CV.wait(guard).unwrap_or_else(|e| e.into_inner());
    }
}

struct PendingBatch {
    base: usize,
    arena_gen: u64,
    items: Vec<PendingDecommit>,
    _guard: DecommitGuard,
}

/// Per-order LIFO pool of committed-but-unused arena blocks with O(1) exact
/// `(order, committed)` lookup and O(1) global oldest eviction.
/// Ported from `larpcity/larp#6758` (`a6030fe`, GPL-3.0-or-later).
struct WarmPool {
    nodes: Vec<WarmNode>,
    free_indices: Vec<u32>,
    age_head: u32,
    age_tail: u32,
    by_order: [u32; MAX_ORDER + 1],
    by_exact: FxHashMap<(u8, u32), u32>,
    bytes: u64,
    len: usize,
}

impl WarmPool {
    fn new() -> Self {
        Self {
            nodes: Vec::new(),
            free_indices: Vec::new(),
            age_head: WARM_NONE,
            age_tail: WARM_NONE,
            by_order: [WARM_NONE; MAX_ORDER + 1],
            by_exact: FxHashMap::default(),
            bytes: 0,
            len: 0,
        }
    }

    fn bytes(&self) -> u64 {
        self.bytes
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn push(&mut self, page: u32, order: usize, committed: u32) -> bool {
        let Some(order_u8) = u8::try_from(order).ok().filter(|_| order <= MAX_ORDER) else {
            return false;
        };
        if committed == 0 || committed > (1u32 << order) {
            return false;
        }
        let reused = self.free_indices.pop();
        let idx = match reused {
            Some(idx) => idx,
            None => {
                let Some(idx) =
                    u32::try_from(self.nodes.len()).ok().filter(|&i| i != WARM_NONE)
                else {
                    return false;
                };
                idx
            }
        };

        let age_prev = self.age_tail;
        if age_prev != WARM_NONE {
            self.nodes[age_prev as usize].age_next = idx;
        } else {
            self.age_head = idx;
        }
        self.age_tail = idx;

        let ord_prev = self.by_order[order];
        if ord_prev != WARM_NONE {
            self.nodes[ord_prev as usize].ord_next = idx;
        }
        self.by_order[order] = idx;

        let exact_prev = if order > 0 {
            let prev = self.by_exact.insert((order_u8, committed), idx).unwrap_or(WARM_NONE);
            if prev != WARM_NONE {
                self.nodes[prev as usize].exact_next = idx;
            }
            prev
        } else {
            WARM_NONE
        };

        let node = WarmNode {
            page,
            order: order_u8,
            committed,
            age_prev,
            age_next: WARM_NONE,
            ord_prev,
            ord_next: WARM_NONE,
            exact_prev,
            exact_next: WARM_NONE,
        };
        if reused.is_some() {
            self.nodes[idx as usize] = node;
        } else {
            self.nodes.push(node);
        }

        let block_bytes = u64::from(committed).saturating_mul(PAGE as u64);
        self.bytes = self.bytes.saturating_add(block_bytes);
        self.len += 1;
        true
    }

    fn unlink(&mut self, idx: u32) -> (u32, usize, u32) {
        let node = self.nodes[idx as usize];
        let order = usize::from(node.order);

        if node.age_prev != WARM_NONE {
            self.nodes[node.age_prev as usize].age_next = node.age_next;
        } else {
            self.age_head = node.age_next;
        }
        if node.age_next != WARM_NONE {
            self.nodes[node.age_next as usize].age_prev = node.age_prev;
        } else {
            self.age_tail = node.age_prev;
        }

        if node.ord_prev != WARM_NONE {
            self.nodes[node.ord_prev as usize].ord_next = node.ord_next;
        }
        if node.ord_next != WARM_NONE {
            self.nodes[node.ord_next as usize].ord_prev = node.ord_prev;
        } else {
            self.by_order[order] = node.ord_prev;
        }

        if node.order > 0 {
            if node.exact_prev != WARM_NONE {
                self.nodes[node.exact_prev as usize].exact_next = node.exact_next;
            }
            if node.exact_next != WARM_NONE {
                self.nodes[node.exact_next as usize].exact_prev = node.exact_prev;
            } else if node.exact_prev != WARM_NONE {
                if let Some(tail) = self.by_exact.get_mut(&(node.order, node.committed)) {
                    *tail = node.exact_prev;
                }
            } else {
                self.by_exact.remove(&(node.order, node.committed));
            }
        }

        let slot = &mut self.nodes[idx as usize];
        slot.age_prev = WARM_NONE;
        slot.age_next = WARM_NONE;
        slot.ord_prev = WARM_NONE;
        slot.ord_next = WARM_NONE;
        slot.exact_prev = WARM_NONE;
        slot.exact_next = WARM_NONE;
        self.free_indices.push(idx);
        self.len -= 1;
        let bytes = u64::from(node.committed).saturating_mul(PAGE as u64);
        self.bytes = self.bytes.saturating_sub(bytes);
        (node.page, order, node.committed)
    }

    /// Pops the newest exact `(order, needed_committed)` warm block in O(1), or falls back to
    /// the newest warm block in `order` when no exact match is present.
    fn pop_for(&mut self, order: usize, needed_committed: u32) -> Option<(u32, u32)> {
        let top = *self.by_order.get(order)?;
        if top == WARM_NONE {
            return None;
        }
        let chosen = if self.nodes[top as usize].committed == needed_committed {
            top
        } else if order > 0 {
            self.by_exact
                .get(&(order as u8, needed_committed))
                .copied()
                .unwrap_or(top)
        } else {
            top
        };
        let (page, _, committed) = self.unlink(chosen);
        Some((page, committed))
    }

    fn evict_oldest(&mut self, pending: &mut Vec<PendingDecommit>) -> bool {
        if self.age_head == WARM_NONE {
            return false;
        }
        let (page, order, committed) = self.unlink(self.age_head);
        pending.push(PendingDecommit {
            page,
            order: Some(order),
            committed,
        });
        add(WARM_EVICTED, 1);
        true
    }

    fn evict_over(&mut self, cap: u64, pending: &mut Vec<PendingDecommit>) {
        while self.bytes > cap {
            if !self.evict_oldest(pending) {
                break;
            }
        }
    }

    fn drain_all(&mut self, pending: &mut Vec<PendingDecommit>) -> u64 {
        let mut drained = 0u64;
        let mut cur = self.age_head;
        while cur != WARM_NONE {
            let node = self.nodes[cur as usize];
            pending.push(PendingDecommit {
                page: node.page,
                order: Some(usize::from(node.order)),
                committed: node.committed,
            });
            drained += 1;
            cur = node.age_next;
        }
        self.nodes.clear();
        self.free_indices.clear();
        self.age_head = WARM_NONE;
        self.age_tail = WARM_NONE;
        self.by_order.fill(WARM_NONE);
        self.by_exact.clear();
        self.bytes = 0;
        self.len = 0;
        drained
    }
}

fn retire_pages(base: usize, page: u32, committed: u32) {
    let start = base + page as usize * PAGE;
    let mut retired = RETIRED_PAGES.lock().unwrap_or_else(|e| e.into_inner());
    retired.extend((0..committed).map(|i| start + i as usize * PAGE));
}

/// Decommits pending blocks outside both `STATE` and `Locked`, then briefly locks `STATE` to
/// return buddy-owned blocks if the same arena generation is still open. Keeping `_guard` alive
/// until all `VirtualFree` calls finish blocks `clear_arena`/`open` from reusing the range.
fn finish_decommits(batch: Option<PendingBatch>) {
    let Some(mut batch) = batch else {
        return;
    };
    if batch.items.is_empty() {
        return;
    }
    // Record the remaining committed prefix in place. Only a successful
    // whole-block decommit can transfer ownership back to the buddy.
    for item in &mut batch.items {
        if State::decommit_at(batch.base, item.page, item.committed) {
            item.committed = 0;
        }
    }
    let mut g = state();
    let Some(st) = g
        .as_mut()
        .filter(|s| s.arena_gen == batch.arena_gen && s.base == batch.base)
    else {
        drop(g);
        for item in batch.items {
            if item.committed != 0 {
                retire_pages(batch.base, item.page, item.committed);
            }
        }
        return;
    };
    for item in batch.items {
        if let Some(order) = item.order {
            if item.committed == 0 {
                st.buddy.give(item.page, order);
                continue;
            }
        } else if let Some((page, order, prefix)) = st.trimming.remove(&item.page).flatten() {
            // The prefix was freed during an off-lock retry. Reunite it
            // with any tail still committed before making it reusable.
            let warm_cap = st.warm_cap;
            st.give_with_cap(page, order, prefix + item.committed, warm_cap);
            st.warm.evict_over(warm_cap, &mut st.pending_decommits);
            continue;
        }
        if item.committed != 0 {
            st.pending_decommits.push(item);
        }
    }
}

/// Where the title keeps what the allocator works with: offsets resolved to
/// addresses in its image.
#[derive(Clone, Copy, Debug)]
pub struct Title {
    /// `g_xmem_pager_lock` and the title's functions that take and give
    /// it (`fn(&lock)`).
    pub lock: usize,
    pub lock_fn: usize,
    pub unlock_fn: usize,
    /// `g_mem_stream_pool_used`, `g_mem_stream_pool_budget` (eight bytes
    /// each), `g_mem_stream_starved` (a byte) and the peak of the used
    /// count (eight bytes).
    pub used: usize,
    pub budget: usize,
    pub starved: usize,
    pub peak: usize,
    /// `g_mem_stream_category_budgets`: [`CATEGORIES`] budgets of eight
    /// bytes each.
    pub categories: usize,
}

/// The title's streaming categories, each with a budget of its own.
const CATEGORIES: usize = 10;

/// Where the title keeps the allocator's lock and counters ([`install`]).
static TITLE: OnceLock<Title> = OnceLock::new();
/// The pool budget the launch asked for, in bytes; 0 for the title's own
/// ([`install`], [`lower_budget`]).
static ASKED: AtomicU64 = AtomicU64::new(0);
/// Whether a storage read the layer serves, not finished, writes `[at, at +
/// len)` (`vx_hle` dstorage `destination_in_flight`).
static IN_FLIGHT: OnceLock<fn(usize, usize) -> bool> = OnceLock::new();
/// Writers hold `ARENA_LIFECYCLE`. Keep the odd interval to two stores so
/// readers never spin on a lock, storage request or host memory operation
/// (`skuza-oss/vodka` `24c529a`, GPL-3.0-or-later).
struct ArenaPublication {
    sequence: AtomicU64,
    base: AtomicUsize,
    reserved: AtomicUsize,
}

impl ArenaPublication {
    const fn new() -> Self {
        Self {
            sequence: AtomicU64::new(0),
            base: AtomicUsize::new(0),
            reserved: AtomicUsize::new(0),
        }
    }

    fn publish(&self, base: usize, reserved: usize) {
        self.sequence.fetch_add(1, Ordering::SeqCst);
        self.base.store(base, Ordering::SeqCst);
        self.reserved.store(reserved, Ordering::SeqCst);
        self.sequence.fetch_add(1, Ordering::SeqCst);
    }

    fn window(&self) -> (usize, usize) {
        loop {
            let before = self.sequence.load(Ordering::SeqCst);
            if before & 1 == 0 {
                let base = self.base.load(Ordering::SeqCst);
                let reserved = self.reserved.load(Ordering::SeqCst);
                if before == self.sequence.load(Ordering::SeqCst) {
                    return (base, reserved);
                }
            }
            std::hint::spin_loop();
        }
    }

    fn arena(&self) -> (usize, usize) {
        let (base, reserved) = self.window();
        (base, reserved / PAGE * PAGE)
    }
}

static ARENA: ArenaPublication = ArenaPublication::new();

/// Whether any of `[at, at + len)` lies in the address range of streamed memory: the
/// reservation published as the pager's windows, `[base, base + its size)` as the title tests
/// an address against them (false before [`open`]). No buffer of `crate::rt` that holds
/// ray-tracing structures has a card range that meets it, so a structure's card address is
/// never a prebuilt structure's title address, nor an address the title would rebase as one
/// of its windows'.
pub(crate) fn meets_window(at: u64, len: u64) -> bool {
    let (base, size) = ARENA.window();
    let (base, size) = (base as u64, size as u64);
    size != 0 && at < base + size && base < at.saturating_add(len.max(1))
}

/// Whether `[at, at + len)` lies in the arena (none before [`open`]).
pub(crate) fn in_arena(at: usize, len: usize) -> bool {
    let (base, size) = ARENA.arena();
    size != 0 && at >= base && at.checked_add(len).is_some_and(|end| end <= base + size)
}

/// The front end replaced the pager's entry points; `title` is where the
/// title keeps its lock and counters, `in_flight` whether a storage read
/// still writes a range, `budget` the pool budget the launch asked for in
/// place of the title's ([`lower_budget`]). Call before the title runs.
pub fn install(title: Title, in_flight: fn(usize, usize) -> bool, budget: Option<u64>) {
    let _ = TITLE.set(title);
    let _ = IN_FLIGHT.set(in_flight);
    ASKED.store(budget.unwrap_or(0), Relaxed);
}

/// The pool budget to lower the title's to: the launch's own where it asked
/// for one, else — on a card whose dedicated memory is under 10 GiB — a
/// third of the smaller of that and the process's current card budget,
/// else none (the title's stands).
///
/// `nvidia_wine` (a discrete NVIDIA card under Wine/Proton): the same third
/// on a card of any size, capped at [`NVIDIA_WINE_MOST`] (adapted from
/// `skuza-oss/vodka` `60e4ffd`, GPL-3.0-or-later) to avoid NVIDIA kernel
/// driver DMA-mapping exhaustion under Proton/Wine.
/// [`lower_budget`] still only ever lowers.
fn auto_stream_budget(asked: u64, process_budget: u64, physical: u64, nvidia_wine: bool) -> u64 {
    if asked != 0 {
        return asked;
    }
    if physical == 0 {
        return 0;
    }
    let third = (process_budget.min(physical) / 3) & !0xFFFF;
    if nvidia_wine {
        return third.min(NVIDIA_WINE_MOST);
    }
    if physical >= (10 << 30) {
        return 0;
    }
    third
}

/// [`auto_stream_budget`]'s cap on a discrete NVIDIA card under Wine/Proton.
const NVIDIA_WINE_MOST: u64 = 3000 << 20;

/// Where the title's pool budget came from: [`BUDGET_TITLES`] until
/// [`lower_budget`] lowers it.
static BUDGET_FROM: AtomicU8 = AtomicU8::new(BUDGET_TITLES);
const BUDGET_TITLES: u8 = 0;
const BUDGET_ASKED: u8 = 1;
const BUDGET_AUTO: u8 = 2;

/// [`BUDGET_FROM`] in words, for the refusal line.
fn budget_from(from: u8) -> &'static str {
    match from {
        BUDGET_ASKED => "asked for at launch",
        BUDGET_AUTO => "automatic for this card's memory",
        _ => "the title's own",
    }
}

/// The budget the launch asked for (`revive-runtime run --stream-budget`) takes
/// the place of the title's, with the category budgets lowered in its
/// ratio. Where the launch asked for none and the adapter's dedicated
/// memory is under 10 GiB, a third of the smaller of that and the
/// process's card budget is asked for instead ([`auto_stream_budget`]).
///
/// The title's budgets are constants its graphics init sets by the console
/// it sees (`xmem_set_stream_budgets`: the pool's and one for each
/// category), sized for a console's memory; it asks the system nothing.
/// The card's memory the layer takes for streamed textures and buffers
/// follows what the title streams, so a card with less memory than the
/// console needs the title to stream less, and the budgets are the title's
/// own means for that: its fit lowers the level caps of the lowest
/// priority owners of a category that is over its budget, and a hand-out
/// past the pool's is refused. Lowering the pool's alone would refuse
/// loads without telling the fit what to thin, hence the categories.
///
/// Called from [`open`]: the title's init calls the pager's init right
/// after it has set the budgets and has read the pool's for nothing but
/// that call's arguments, and no hand-out comes before it. A budget is a
/// multiple of 64 KiB, as the title counts its use (a small page is
/// refused where the use equals the budget). Only lower: one at or above
/// the title's leaves the title's.
fn lower_budget() {
    let asked = ASKED.load(Relaxed) & !0xFFFF;
    let from = if asked != 0 { BUDGET_ASKED } else { BUDGET_AUTO };
    let source = if asked != 0 { "--stream-budget" } else { "auto for this card's memory" };
    let physical = crate::host::host().map_or(0, |h| h.adapter_memory());
    let process = crate::cardmem::figures().map_or(0, |f| f.budget);
    let nvidia_wine = physical != 0
        && crate::host::on_wine()
        && crate::host::host().is_some_and(|h| h.is_discrete_nvidia());
    let asked = auto_stream_budget(asked, process, physical, nvidia_wine);
    if asked == 0 {
        return;
    }
    let t = title();
    // SAFETY: the title's pool budget, eight bytes in its mapped image.
    let own = unsafe { (t.budget as *const u64).read_volatile() };
    if own == 0 || asked >= own {
        tracing::warn!(
            asked_mb = asked >> 20,
            title_mb = own >> 20,
            "streamed memory: the budget asked for ({}) is not below the title's, which stays",
            source
        );
        return;
    }
    // Categories of 32 MiB or less keep the title's budget: lowering them in the pool's ratio (16, 8, 16 and 1 MB
    // to about half) gained some 20 MB and starved what the map and the interface stream (a map that never
    // finished loading, vx-amd issue 376; oloStar1337's analysis there; from vx-amd 730235c).
    const SMALL_CATEGORY: u64 = 32 << 20;
    let mut protected = 0;
    let mut categories = [[0u64; 2]; CATEGORIES];
    for (i, c) in categories.iter_mut().enumerate() {
        let at = (t.categories + i * 8) as *mut u64;
        // SAFETY: the title's ten budgets, eight bytes each, in its mapped
        // image; its init thread is in the pager's init and nothing reads
        // them before a hand-out.
        unsafe {
            c[0] = at.read_volatile();
            c[1] = if c[0] <= SMALL_CATEGORY {
                protected += usize::from(c[0] != 0);
                c[0]
            } else {
                ((u128::from(c[0]) * u128::from(asked) / u128::from(own)) as u64) & !0xFFFF
            };
            at.write_volatile(c[1]);
        }
    }
    // SAFETY: the title's pool budget, as above.
    unsafe { (t.budget as *mut u64).write_volatile(asked) };
    BUDGET_FROM.store(from, Relaxed);
    let mb = |i: usize| categories.iter().map(|c| format!("{:.1}", c[i] as f64 / 1048576.0)).collect::<Vec<_>>().join(", ");
    tracing::info!(
        "streamed memory: the title's pool budget lowered from {} MB to {} MB ({}), its category budgets from {} MB to {} MB ({protected} of 32 MiB or less kept)",
        own >> 20,
        asked >> 20,
        source,
        mb(0),
        mb(1)
    );
}

/// Whole 64 KiB pages for a non-empty arena reservation that fits `u32` page indices.
fn arena_pages(len: usize) -> Option<u32> {
    let pages = u32::try_from(len / PAGE).ok()?;
    (pages > 0).then_some(pages)
}

fn close_current_arena_locked(_lifecycle: &std::sync::MutexGuard<'_, ()>) {
    let prev = {
        let mut g = state();
        ARENA.publish(0, 0);
        ARENA_GEN.fetch_add(1, Ordering::AcqRel);
        g.take()
    };
    drop(prev);
    wait_pending_decommits();
}

fn clear_arena() {
    let lifecycle = ARENA_LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
    close_current_arena_locked(&lifecycle);
}

/// The arena `[base, base + len)` was reserved (in place of
/// `xmem_pager_init`): hand-outs come from it from now on.
pub fn open(base: usize, len: usize) {
    let Some(pages) = base.checked_add(len).and_then(|_| arena_pages(len)) else {
        tracing::error!(
            base = format_args!("{base:#x}"),
            len = format_args!("{len:#x}"),
            "streamed memory: the pager arena is empty, exceeds the address space, or exceeds the page limit; it stays closed"
        );
        clear_arena();
        return;
    };
    let arena_len = (pages as usize).saturating_mul(PAGE);
    let lifecycle = ARENA_LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
    close_current_arena_locked(&lifecycle);
    {
        let mut g = state();
        *g = Some(State::new(base, pages));
        ARENA.publish(base, len);
    }
    drop(lifecycle);
    lower_budget();
    tracing::debug!(
        base = format_args!("{base:#x}"),
        len = format_args!("{:#x}", arena_len),
        "streamed memory: the layer's allocator serves the pager's hand-outs from this arena (both of the pager's \
         windows)"
    );
    // A structure buffer made before the range was known may meet it (counted).
    crate::rt::window_opened(base as u64, len as u64);
}

/// The arena of `len` bytes could not be reserved: the pager's windows
/// stay unset (said).
pub fn not_reserved(len: usize) {
    clear_arena();
    tracing::error!(
        len = format_args!("{len:#x}"),
        "streamed memory: the arena could not be reserved; the pager's windows stay unset"
    );
}

fn title() -> &'static Title {
    TITLE.get().expect("the allocator is installed before the title runs")
}

/// The title's lock, held while this lives.
struct Locked(&'static Title);

impl Locked {
    fn take() -> Locked {
        let t = title();
        // SAFETY: the title's lock function on its lock, as its pager calls it.
        let lock: extern "system" fn(usize) = unsafe { std::mem::transmute(t.lock_fn) };
        lock(t.lock);
        Locked(t)
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        // SAFETY: as above.
        let unlock: extern "system" fn(usize) = unsafe { std::mem::transmute(self.0.unlock_fn) };
        unlock(self.0.lock);
    }
}

impl Locked {
    fn used(&self) -> u64 {
        // SAFETY: the title's counter, eight bytes in its image; written
        // under the lock this holds.
        unsafe { (self.0.used as *const u64).read_volatile() }
    }
    fn set_used(&self, v: u64) {
        // SAFETY: as above.
        unsafe { (self.0.used as *mut u64).write_volatile(v) }
    }
    // Adapted from borxR's #1689 (VODKA 60e4ffd): a bad counter must never
    // wrap a release into a near-u64::MAX charge.
    fn release_used(&self, bytes: u64) {
        let used = self.used();
        if bytes > used {
            breach(format_args!("release of {bytes} bytes exceeds the {used} bytes charged"));
        }
        self.set_used(used.saturating_sub(bytes));
    }
    fn budget(&self) -> u64 {
        // SAFETY: as above.
        unsafe { (self.0.budget as *const u64).read_volatile() }
    }
    fn starve(&self) {
        // SAFETY: the title's flag, a byte in its image.
        unsafe { (self.0.starved as *mut u8).write_volatile(1) }
    }
    fn peak(&self) {
        let used = self.used();
        // SAFETY: the title's peak, eight bytes in its image.
        unsafe {
            let peak = self.0.peak as *mut u64;
            if peak.read_volatile() < used {
                peak.write_volatile(used);
            }
        }
    }
}

/// What a block was handed out for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// A resource map's virtual chunk: the CPU's.
    Cpu,
    /// A physical chunk: the GPU's.
    Gpu,
}

#[derive(Clone, Copy, Debug)]
struct Block {
    order: u8,
    kind: Kind,
    /// Its first pages that are committed: its chunk's.
    committed: u32,
}

/// A small page: whether it holds GPU chunks, and which of its 16 slots are
/// handed out.
#[derive(Clone, Copy, Debug)]
struct Small {
    gpu: bool,
    used: u16,
    /// Slots given back that a storage read still writes: neither handed
    /// out (`used`) nor free. Before, a slot freed beside live neighbours
    /// was free at once, so a cancelled stream's read could still land in
    /// the next owner's memory, silently. A slot leaves this once no read
    /// writes it ([`State::settle_slots`]).
    ///
    /// Ported from `skuza-oss/vodka` `c21b51c` (GPL-3.0-or-later).
    resting: u16,
}

impl Small {
    /// The slots no hand-out may take: handed out or resting.
    fn occupied(self) -> u16 {
        self.used | self.resting
    }
}

/// Whether slots given back from a shared small page rest while a storage
/// read writes them ([`Small::resting`]): on unless `VICTORYX_PAGER_SLOT_REST`
/// is an off word, which frees them at once as before.
fn slot_rest() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let off = vx_core::switch::word(
            "VICTORYX_PAGER_SLOT_REST",
            &["0", "off", "false", "no", "1", "on", "true", "yes"],
        )
        .is_some_and(|w| matches!(w, "0" | "off" | "false" | "no"));
        if off {
            tracing::info!("streamed memory: slots of shared small pages are free at their release (VICTORYX_PAGER_SLOT_REST=0)");
        }
        !off
    })
}

/// The longest run of free slots in a small page's bitmap: its start and
/// length.
fn longest_free(used: u16) -> (u32, u32) {
    let (mut best, mut at, mut run) = ((0, 0), 0, 0);
    for slot in 0..16 {
        if used >> slot & 1 == 0 {
            if run == 0 {
                at = slot;
            }
            run += 1;
            if run > best.1 {
                best = (at, run);
            }
        } else {
            run = 0;
        }
    }
    best
}

/// The first run of `n` free slots in a small page's bitmap.
fn first_fit(used: u16, n: u32) -> Option<u32> {
    let mask = ((1u32 << n) - 1) as u16;
    (0..=16 - n).find(|&slot| used & (mask << slot) == 0)
}

/// The buddy allocator over the arena's pages: free blocks by order, each
/// at a page aligned to its size.
struct Buddy {
    free: Vec<BTreeSet<u32>>,
}

impl Buddy {
    fn new(pages: u32, reserved: impl Iterator<Item = u32>) -> Buddy {
        let mut free = vec![BTreeSet::new(); MAX_ORDER + 1];
        let mut at = 0u32;
        // Cover each free interval between the sorted, already-committed pages.
        for end in reserved.chain(std::iter::once(pages)) {
            while at < end {
                let order = at.trailing_zeros().min((end - at).ilog2()).min(MAX_ORDER as u32);
                free[order as usize].insert(at);
                at += 1 << order;
            }
            at = end.saturating_add(1);
        }
        Buddy { free }
    }

    /// A block of 2^`order` pages: the lowest free one that fits.
    fn take(&mut self, order: usize) -> Option<u32> {
        let (mut k, at) =
            (order..=MAX_ORDER).filter_map(|k| Some((k, *self.free[k].first()?))).min_by_key(|&(_, at)| at)?;
        self.free[k].remove(&at);
        while k > order {
            k -= 1;
            self.free[k].insert(at + (1 << k));
        }
        Some(at)
    }

    fn give(&mut self, mut at: u32, mut order: usize) {
        while order < MAX_ORDER {
            let buddy = at ^ (1 << order);
            if !self.free[order].remove(&buddy) {
                break;
            }
            at = at.min(buddy);
            order += 1;
        }
        self.free[order].insert(at);
    }
}

/// The order of the block for `bytes`: the power of two of pages that holds
/// them.
fn order_for(bytes: u64) -> usize {
    let pages = bytes.div_ceil(PAGE as u64).max(1);
    pages.next_power_of_two().trailing_zeros() as usize
}

fn round64k(bytes: u64) -> u64 {
    bytes.wrapping_add(0xFFFF) & !0xFFFF
}

fn round64k_checked(bytes: u64) -> Option<u64> {
    bytes.checked_add(0xFFFF).map(|n| n & !0xFFFF)
}

struct State {
    arena_gen: u64,
    base: usize,
    pages: u32,
    buddy: Buddy,
    /// Live blocks by first page.
    blocks: BTreeMap<u32, Block>,
    /// Small pages by page, and per class (CPU 0, GPU 1) and longest free
    /// run (1 to 16) the pages that have it.
    small: BTreeMap<u32, Small>,
    runs: [[BTreeSet<u32>; 17]; 2],
    /// Small pages with resting slots ([`Small::resting`]), each once.
    resting_small: Vec<u32>,
    /// Per class (CPU 0, GPU 1): whether this map's hand-out already asked
    /// about the class's resting slots ([`State::slots_with_cap`]). Each
    /// ask takes the storage queue's lock under ours, so once a map is
    /// enough; cleared at each map's start.
    slots_asked: [bool; 2],
    /// Blocks given back while a storage read still wrote them (first
    /// page, order and committed pages): free again once it does not
    /// ([`State::settle_for_take`]).
    resting: Vec<(u32, usize, u32)>,
    /// Pages inherited from earlier reservations. Drain through decommit
    /// before reuse, since a fresh reservation can have the same address.
    inherited: Vec<u32>,
    /// Per-order LIFO cache of committed-but-unused blocks kept warm against
    /// VirtualAlloc/VirtualFree churn under [`cached_warm_cap`].
    warm: WarmPool,
    /// Last sampled warm cap (for off-lock tail-retry returns).
    warm_cap: u64,
    /// Blocks evicted from warm/resting waiting for [`finish_decommits`] outside locks.
    pending_decommits: Vec<PendingDecommit>,
    /// Tail start -> prefix returned while its trim was outside `STATE`.
    trimming: BTreeMap<u32, Option<(u32, usize, u32)>>,
    /// What is handed out, by the allocator's own count: blocks of chunks
    /// (their chunks' bytes rounded to 64 KiB), small pages (64 KiB each).
    counted: u64,
}

/// Settles resting blocks in place, keeping the vector's allocation for later waits.
fn settle_resting(
    resting: &mut Vec<(u32, usize, u32)>,
    mut written: impl FnMut(u32, usize) -> bool,
    mut release: impl FnMut(u32, usize, u32),
) {
    let mut i = 0;
    while i < resting.len() {
        let (page, order, committed) = resting[i];
        if written(page, order) {
            i += 1;
        } else {
            // Resting ranges are independent; their order does not affect release.
            resting.swap_remove(i);
            release(page, order, committed);
        }
    }
}

static STATE: parking_lot::Mutex<Option<State>> = parking_lot::Mutex::new(None);

fn state() -> parking_lot::MutexGuard<'static, Option<State>> {
    STATE.lock()
}

/// Skip a busy pager on a low-RAM sweep and stage at most 16 off-lock decommits.
#[allow(dead_code)]
pub(crate) fn reclaim_kept() {
    let pending = {
        let Some(mut guard) = STATE.try_lock() else { return };
        let Some(st) = guard.as_mut() else { return };
        st.settle_inherited(16);
        for _ in st.pending_decommits.len()..16 {
            if !st.warm.evict_oldest(&mut st.pending_decommits) {
                break;
            }
        }
        st.take_pending_up_to(16)
    };
    finish_decommits(pending);
}

impl Drop for State {
    fn drop(&mut self) {
        self.resting.extend(self.trimming.values().flatten().copied());
        self.resting.extend(self.inherited.drain(..).map(|page| (page, 0, 1)));
        for (page, order, committed) in self.resting.drain(..) {
            if Self::written_at(self.base, page, order) {
                retire_pages(self.base, page, committed);
            } else {
                self.pending_decommits.push(PendingDecommit { page, order: Some(order), committed });
            }
        }
        // Pages with resting slots still have owners, and stay committed as
        // theirs do. One a read still writes is kept out of an arena opened
        // over it.
        for page in std::mem::take(&mut self.resting_small) {
            if Self::written_at(self.base, page, 0) {
                retire_pages(self.base, page, 1);
            }
        }
        self.warm.drain_all(&mut self.pending_decommits);
        for item in self.pending_decommits.drain(..) {
            if !Self::decommit_at(self.base, item.page, item.committed) {
                retire_pages(self.base, item.page, item.committed);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TakePage {
    Page { page: u32, from_warm: bool },
    NeedReclaim,
    NoRoom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AllocOutcome {
    Addr { addr: usize, from_warm: bool },
    NeedReclaim,
    Refused(RefusalKind),
}

impl State {
    fn new(base: usize, pages: u32) -> State {
        // Reservations are PAGE-aligned. Split at page granularity so even
        // a shifted or smaller window inherits exactly its overlapping pages.
        let mut retired = RETIRED_PAGES.lock().unwrap_or_else(|e| e.into_inner());
        let inherited: Vec<_> = retired
            .range(base..base + pages as usize * PAGE)
            .map(|&at| ((at - base) / PAGE) as u32)
            .collect();
        for &page in &inherited {
            retired.remove(&(base + page as usize * PAGE));
        }
        drop(retired);
        let arena_gen = ARENA_GEN.fetch_add(1, Ordering::AcqRel).saturating_add(1);
        State {
            arena_gen,
            base,
            pages,
            buddy: Buddy::new(pages, inherited.iter().copied()),
            blocks: BTreeMap::new(),
            small: BTreeMap::new(),
            runs: std::array::from_fn(|_| std::array::from_fn(|_| BTreeSet::new())),
            resting_small: Vec::new(),
            slots_asked: [false; 2],
            resting: Vec::new(),
            inherited,
            warm: WarmPool::new(),
            warm_cap: WARM_CAP_NORMAL,
            pending_decommits: Vec::new(),
            trimming: BTreeMap::new(),
            counted: 0,
        }
    }

    fn take_pending(&mut self) -> Option<PendingBatch> {
        self.take_pending_up_to(usize::MAX)
    }

    fn take_pending_up_to(&mut self, limit: usize) -> Option<PendingBatch> {
        if self.pending_decommits.is_empty() {
            return None;
        }
        let items = if self.pending_decommits.len() <= limit {
            std::mem::take(&mut self.pending_decommits)
        } else {
            self.pending_decommits.drain(..limit).collect()
        };
        for item in &items {
            if item.order.is_none() {
                self.trimming.insert(item.page, None);
            }
        }
        Some(PendingBatch {
            base: self.base,
            arena_gen: self.arena_gen,
            items,
            _guard: DecommitGuard::acquire(),
        })
    }

    fn settle_inherited(&mut self, limit: usize) {
        self.inherited.retain(|&page| {
            if self.pending_decommits.len() >= limit || Self::written_at(self.base, page, 0) {
                return true;
            }
            self.pending_decommits.push(PendingDecommit { page, order: Some(0), committed: 1 });
            false
        });
    }

    fn drain_warm_to_pending(&mut self) {
        let drained = self.warm.drain_all(&mut self.pending_decommits);
        if drained > 0 {
            add(WARM_EVICTED, drained);
        }
    }

    /// Re-absorbs a queued out-of-lock shrinking tail trim belonging to
    /// `(page, order, committed)` when a failing map rolls back within the
    /// same `STATE` lock acquisition.
    fn absorb_pending_tail(&mut self, page: u32, order: usize, committed: u32) -> u32 {
        let Some(tail_start) = page.checked_add(committed) else {
            return committed;
        };
        let block_end = page.saturating_add(1u32 << order);
        let Some(idx) = self.pending_decommits.iter().position(|item| {
            item.order.is_none()
                && item.page == tail_start
                && item.page.checked_add(item.committed).is_some_and(|end| end <= block_end)
        }) else {
            return committed;
        };
        let tail = self.pending_decommits.swap_remove(idx);
        committed.saturating_add(tail.committed)
    }

    fn release_or_stage(&mut self, page: u32, order: usize, committed: u32, warm_cap: u64) {
        if committed == 0 {
            self.buddy.give(page, order);
            return;
        }
        self.warm.evict_over(warm_cap, &mut self.pending_decommits);
        let block_bytes = u64::from(committed).saturating_mul(PAGE as u64);
        if warm_cap == 0 || block_bytes > warm_cap {
            self.pending_decommits.push(PendingDecommit {
                page,
                order: Some(order),
                committed,
            });
            return;
        }
        while self.warm.bytes().saturating_add(block_bytes) > warm_cap {
            if !self.warm.evict_oldest(&mut self.pending_decommits) {
                break;
            }
        }
        if !self.warm.push(page, order, committed) {
            self.pending_decommits.push(PendingDecommit {
                page,
                order: Some(order),
                committed,
            });
        }
    }

    fn address(&self, page: u32) -> usize {
        self.base + page as usize * PAGE
    }

    /// The arena page of `address`, if it lies in the arena.
    fn page_of(&self, address: usize) -> Option<u32> {
        let off = address.checked_sub(self.base)?;
        let page = u32::try_from(off / PAGE).ok()?;
        (page < self.pages).then_some(page)
    }

    /// Whether a storage read still writes the block of 2^`order` pages at
    /// `page`. Asks the scheduler's destination index with the allocator's
    /// lock held: counted, with its time.
    fn written(&self, page: u32, order: usize) -> bool {
        Self::written_at(self.base, page, order)
    }

    fn written_at(base: usize, page: u32, order: usize) -> bool {
        Self::written_range(base + page as usize * PAGE, PAGE << order)
    }

    /// Whether a storage read still writes `[at, at + len)`, counted as
    /// [`State::written`].
    fn written_range(at: usize, len: usize) -> bool {
        let Some(f) = IN_FLIGHT.get() else { return false };
        let started = std::time::Instant::now();
        let written = f(at, len);
        add(IN_FLIGHT_ASKS, 1);
        add(IN_FLIGHT_NS, started.elapsed().as_nanos() as u64);
        written
    }

    /// A block nothing holds any more, its first `committed` pages
    /// committed, enters the bounded warm pool (or deferred decommit list if
    /// over cap) unless a storage read still writes it: then it rests as it is.
    fn give_with_cap(&mut self, page: u32, order: usize, committed: u32, warm_cap: u64) {
        // A failed trim can be retried while the map's owner is freeing it.
        // Never let a growing reuse race VirtualFree on that same tail.
        if committed < 1 << order
            && let Some(prefix) = self.trimming.get_mut(&(page + committed))
        {
            *prefix = Some((page, order, committed));
            return;
        }
        let committed = self.absorb_pending_tail(page, order, committed);
        if self.written(page, order) {
            self.resting.push((page, order, committed));
            add(RESTED, 1);
        } else {
            self.release_or_stage(page, order, committed, warm_cap);
        }
    }

    /// Settles completed resting blocks without evicting existing warm entries
    /// before [`take_pages`] checks `warm.pop_for(needed_order, ...)`.
    fn settle_for_take(&mut self, needed_order: usize, warm_cap: u64) {
        self.settle_inherited(usize::MAX);
        let base = self.base;
        let mut ready = Vec::new();
        settle_resting(
            &mut self.resting,
            |page, order| Self::written_at(base, page, order),
            |page, order, committed| ready.push((page, order, committed)),
        );
        for (page, r_order, committed) in ready {
            if committed == 0 {
                self.buddy.give(page, r_order);
            } else if (warm_cap == 0 && r_order != needed_order) || !self.warm.push(page, r_order, committed) {
                self.pending_decommits.push(PendingDecommit {
                    page,
                    order: Some(r_order),
                    committed,
                });
            }
        }
    }

    fn take_pages(
        &mut self,
        order: usize,
        needed_committed: u32,
        warm_cap: u64,
        allow_reclaim: bool,
        prior_warm_used: bool,
    ) -> TakePage {
        self.settle_for_take(order, warm_cap);
        let popped = self.warm.pop_for(order, needed_committed);
        self.warm.evict_over(warm_cap, &mut self.pending_decommits);
        if let Some((page, had_committed)) = popped {
            add(WARM_HITS, 1);
            if had_committed < needed_committed {
                if !self.commit(page + had_committed, needed_committed - had_committed) {
                    self.pending_decommits.push(PendingDecommit {
                        page,
                        order: Some(order),
                        committed: had_committed,
                    });
                    return TakePage::NoRoom;
                }
            } else if had_committed > needed_committed {
                self.pending_decommits.push(PendingDecommit {
                    page: page + needed_committed,
                    order: None,
                    committed: had_committed - needed_committed,
                });
            }
            return TakePage::Page { page, from_warm: true };
        }
        add(WARM_MISSES, 1);
        let Some(page) = self.buddy.take(order) else {
            let fits_arena = u32::try_from(order)
                .ok()
                .and_then(|o| 1u32.checked_shl(o))
                .is_some_and(|pages| pages <= self.pages);
            let has_reclaimable = prior_warm_used
                || !self.warm.is_empty()
                || self.pending_decommits.iter().any(|p| p.order.is_some());
            if allow_reclaim && fits_arena && has_reclaimable {
                return TakePage::NeedReclaim;
            }
            return TakePage::NoRoom;
        };
        if !self.commit(page, needed_committed) {
            self.buddy.give(page, order);
            return TakePage::NoRoom;
        }
        TakePage::Page { page, from_warm: false }
    }

    /// Commits `pages` pages from `page`, which a hand-out takes from the
    /// free ones (none of them committed); false if the host refused.
    fn commit(&self, page: u32, pages: u32) -> bool {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, PAGE_READWRITE, VirtualAlloc};
        let _zone = vx_tracy::zone_fine!("streamed: arena pages committed");
        let started = std::time::Instant::now();
        let (at, len) = (self.address(page), pages as usize * PAGE);
        // SAFETY: inside the arena's reservation, which is ours.
        let done = unsafe { VirtualAlloc(at as *const _, len, MEM_COMMIT, PAGE_READWRITE) };
        add(SYSTEM_NS, started.elapsed().as_nanos() as u64);
        if done.is_null() {
            tracing::error!(
                at = format_args!("{at:#x}"),
                len = format_args!("{len:#x}"),
                error = std::io::Error::last_os_error().to_string(),
                "streamed memory: the host refused to commit pages of the arena; the hand-out is refused"
            );
            return false;
        }
        add(COMMITS, 1);
        COMMITTED.fetch_add(len as u64, Relaxed);
        true
    }

    /// The `pages` committed pages from `page`, of a block that goes back
    /// to the free ones, go back to the system. Returns whether decommit succeeded.
    fn decommit_at(base: usize, page: u32, pages: u32) -> bool {
        use windows_sys::Win32::System::Memory::{MEM_DECOMMIT, VirtualFree};
        let _zone = vx_tracy::zone_fine!("streamed: arena pages decommitted");
        let started = std::time::Instant::now();
        let (at, len) = (base + page as usize * PAGE, pages as usize * PAGE);
        // SAFETY: pages of the arena's reservation that nothing is handed
        // out in and no storage read writes (`give_with_cap`, `settle_for_take`).
        let done = unsafe { VirtualFree(at as *mut _, len, MEM_DECOMMIT) } != 0;
        add(SYSTEM_NS, started.elapsed().as_nanos() as u64);
        if !done {
            tracing::error!(
                at = format_args!("{at:#x}"),
                len = format_args!("{len:#x}"),
                error = std::io::Error::last_os_error().to_string(),
                "streamed memory: the host refused to decommit pages of the arena; they stay committed"
            );
            return false;
        }
        add(DECOMMITS, 1);
        COMMITTED.fetch_sub(len as u64, Relaxed);
        true
    }

    /// A block that holds `bytes`, handed out as `kind`: it counts `bytes`
    /// (a multiple of 64 KiB).
    fn block_with_cap(
        &mut self,
        bytes: u64,
        kind: Kind,
        warm_cap: u64,
        allow_reclaim: bool,
        prior_warm_used: bool,
    ) -> AllocOutcome {
        if bytes == 0 {
            refuse(REFUSED_ROOM, 0);
            return AllocOutcome::Refused(RefusalKind::Room);
        }
        let order = order_for(bytes);
        if order > MAX_ORDER {
            refuse(REFUSED_ROOM, round64k(bytes));
            return AllocOutcome::Refused(RefusalKind::Room);
        }
        let Some(rounded) = round64k_checked(bytes) else {
            refuse(REFUSED_ROOM, round64k(bytes));
            return AllocOutcome::Refused(RefusalKind::Room);
        };
        let Some(committed) = u32::try_from(rounded / PAGE as u64).ok() else {
            refuse(REFUSED_ROOM, rounded);
            return AllocOutcome::Refused(RefusalKind::Room);
        };
        let (page, from_warm) =
            match self.take_pages(order, committed, warm_cap, allow_reclaim, prior_warm_used) {
                TakePage::Page { page, from_warm } => (page, from_warm),
                TakePage::NeedReclaim => return AllocOutcome::NeedReclaim,
                TakePage::NoRoom => {
                    refuse(REFUSED_ROOM, rounded);
                    return AllocOutcome::Refused(RefusalKind::Room);
                }
            };
        self.blocks.insert(page, Block { order: order as u8, kind, committed });
        self.counted = self.counted.saturating_add(rounded);
        AllocOutcome::Addr { addr: self.address(page), from_warm }
    }

    /// Gives back the block at `address` that was handed out as `kind` for
    /// `bytes`: its bytes counted, or None (said) if no such block is live.
    fn unblock_with_cap(
        &mut self,
        address: usize,
        bytes: u64,
        kind: Kind,
        what: &str,
        warm_cap: u64,
    ) -> Option<Block> {
        let page = self.page_of(address).filter(|&p| self.address(p) == address);
        let Some((page, b)) = page.and_then(|p| Some((p, *self.blocks.get(&p)?))) else {
            breach(format_args!("{what}: {address:#x}+{bytes:#x} is no block handed out; nothing is given back"));
            return None;
        };
        let charged = u64::from(b.committed) * PAGE as u64;
        if b.kind != kind || bytes.div_ceil(PAGE as u64) != u64::from(b.committed) {
            breach(format_args!(
                "{what}: {address:#x}+{bytes:#x} does not match the block handed out there ({:?}, {:#x} bytes); \
                 nothing is given back",
                b.kind,
                charged
            ));
            return None;
        }
        // Invalidate pieces before releasing/reusing the range.
        crate::pieces::released(address, PAGE << b.order);
        self.blocks.remove(&page);
        let full_committed = self.absorb_pending_tail(page, b.order as usize, b.committed);
        self.give_with_cap(page, b.order as usize, full_committed, warm_cap);
        self.counted = self.counted.saturating_sub(charged);
        crate::rt::released(address, PAGE << b.order);
        Some(b)
    }

    fn index(&mut self, page: u32, s: Small, on: bool) {
        let occupied = s.occupied();
        let run = if occupied == u16::MAX { 0 } else { longest_free(occupied).1 } as usize;
        if run == 0 {
            return;
        }
        let set = &mut self.runs[usize::from(s.gpu)][run];
        if on {
            set.insert(page);
        } else {
            set.remove(&page);
        }
    }

    fn set_small(&mut self, page: u32, s: Small) {
        if let Some(old) = self.small.insert(page, s) {
            self.index(page, old, false);
        }
        self.index(page, s, true);
    }

    /// The slots of `mask` (not empty) on `page` that a storage read still
    /// writes. The reads themselves answer, so reads that overlap, fail or
    /// are cancelled need no count here. One ask covers the span from the
    /// first slot to the last; only if a read meets it is each slot asked.
    fn written_slots(&self, page: u32, mask: u16) -> u16 {
        debug_assert_ne!(mask, 0);
        let at = self.address(page);
        let first = mask.trailing_zeros() as usize;
        let end = 16 - mask.leading_zeros() as usize;
        if !Self::written_range(at + first * SLOT, (end - first) * SLOT) {
            return 0;
        }
        if end == first + 1 {
            return mask;
        }
        (first..end)
            .filter(|&i| mask >> i & 1 != 0 && Self::written_range(at + i * SLOT, SLOT))
            .fold(0, |written, i| written | 1 << i)
    }

    /// Frees the resting slots of the class (`gpu`) that no read writes any
    /// more.
    fn settle_slots(&mut self, gpu: bool) {
        let mut pages = std::mem::take(&mut self.resting_small);
        pages.retain(|&page| {
            let mut s = self.small[&page];
            if s.gpu == gpu {
                let still = self.written_slots(page, s.resting);
                if still != s.resting {
                    s.resting = still;
                    self.set_small(page, s);
                }
            }
            s.resting != 0
        });
        self.resting_small = pages;
    }

    /// The lowest small page of the class with `n` free slots in a row.
    fn page_with_run(&self, n: u32, gpu: bool) -> Option<u32> {
        (n as usize..=16).filter_map(|run| self.runs[usize::from(gpu)][run].first().copied()).min()
    }

    /// `n` slots (1 to 16) in a small page of the class, from an existing
    /// page if one has them; a new page adds 64 KiB to the title's count,
    /// unless it stands at the budget.
    fn slots_with_cap(
        &mut self,
        t: &Locked,
        n: u32,
        gpu: bool,
        warm_cap: u64,
        allow_reclaim: bool,
        prior_warm_used: bool,
    ) -> AllocOutcome {
        if n <= 15 {
            let class = usize::from(gpu);
            let mut found = self.page_with_run(n, gpu);
            // Resting slots are asked about only when the class would
            // otherwise take another page, and once a map. A whole page is
            // never one with resting slots: such a page has an owner.
            if found.is_none() && !self.resting_small.is_empty() && !self.slots_asked[class] {
                self.slots_asked[class] = true;
                self.settle_slots(gpu);
                found = self.page_with_run(n, gpu);
            }
            if let Some(page) = found {
                let mut s = self.small[&page];
                let slot = first_fit(s.occupied(), n).expect("a page indexed by its longest free run has it");
                s.used |= (((1u32 << n) - 1) as u16) << slot;
                self.set_small(page, s);
                return AllocOutcome::Addr {
                    addr: self.address(page) + slot as usize * SLOT,
                    from_warm: false,
                };
            }
        }
        let asked = u64::from(n) * SLOT as u64;
        let slot_refusal = if gpu { RefusalKind::GpuSlots(n) } else { RefusalKind::CpuSlots(n) };
        if t.used() == t.budget() {
            refuse(REFUSED_BUDGET, asked);
            return AllocOutcome::Refused(slot_refusal);
        }
        let (page, from_warm) =
            match self.take_pages(0, 1, warm_cap, allow_reclaim, prior_warm_used) {
                TakePage::Page { page, from_warm } => (page, from_warm),
                TakePage::NeedReclaim => return AllocOutcome::NeedReclaim,
                TakePage::NoRoom => {
                    refuse(REFUSED_ROOM, asked);
                    return AllocOutcome::Refused(slot_refusal);
                }
            };
        t.set_used(t.used().saturating_add(PAGE as u64));
        self.counted = self.counted.saturating_add(PAGE as u64);
        self.set_small(page, Small { gpu, used: ((1u32 << n) - 1) as u16, resting: 0 });
        add(SMALL_PAGES, 1);
        AllocOutcome::Addr { addr: self.address(page), from_warm }
    }

    /// Gives back `n` slots from `address` (the title's
    /// `xmem_pager_free_small`): a page handed out as a one-page block
    /// becomes a small page first, all of its slots handed out; a small page
    /// emptied goes back, and takes 64 KiB from the title's count.
    /// `published`: the title had the slots (a release or a trim), so a
    /// storage read may be aimed at them; the slots a refused map hands back
    /// were never the title's, came from free space no read writes, and
    /// are not asked about.
    #[allow(clippy::too_many_arguments)]
    fn unslot_with_cap(
        &mut self,
        t: &Locked,
        address: usize,
        n: u32,
        what: &str,
        warm_cap: u64,
        published: bool,
        ranges: Option<&mut Vec<(u64, u64)>>,
    ) -> Option<(bool, u32)> {
        let Some(page) = self.page_of(address) else {
            breach(format_args!("{what}: {address:#x} is outside the arena; nothing is given back"));
            return None;
        };
        let slot = ((address - self.address(page)) / SLOT) as u32;
        if n == 0 || slot + n > 16 || address % SLOT != 0 {
            breach(format_args!(
                "{what}: {n} slots from {address:#x} do not lie in one small page; nothing is given back"
            ));
            return None;
        }
        if !self.small.contains_key(&page) {
            match self.blocks.get(&page) {
                Some(b) if b.order == 0 => {
                    let gpu = b.kind == Kind::Gpu;
                    self.blocks.remove(&page);
                    // Its 64 KiB stay counted, as the small page's.
                    self.set_small(page, Small { gpu, used: u16::MAX, resting: 0 });
                    add(MADE_SMALL, 1);
                }
                _ => {
                    breach(format_args!(
                        "{what}: {n} slots from {address:#x}, a page that is no small page; nothing is given back"
                    ));
                    return None;
                }
            }
        }
        let mut s = self.small[&page];
        let mask = (((1u32 << n) - 1) as u16) << slot;
        if s.used & mask != mask {
            breach(format_args!(
                "{what}: {n} slots from {address:#x}, of which some were not handed out (page {:#06x}); nothing is \
                 given back",
                s.used
            ));
            return None;
        }
        s.used &= !mask;
        // A valid release can reuse these slots before the whole page goes
        // back: the placed textures there are evicted (`free_map`). Refused
        // allocations were never published to the title.
        if published
            && s.gpu
            && let Some(ranges) = ranges
        {
            ranges.push((address as u64, u64::from(n) * SLOT as u64));
        }
        // The buffers whose memory lies in the slots have their pieces
        // released, and the ray-tracing structures named in them end.
        crate::pieces::released(address, (n as usize) << 12);
        crate::rt::released(address, (n as usize) << 12);
        if s.used != 0 {
            let written = if published && slot_rest() { self.written_slots(page, mask) } else { 0 };
            if written != 0 {
                if s.resting == 0 {
                    self.resting_small.push(page);
                }
                s.resting |= written;
                add(RESTED_SLOTS, u64::from(written.count_ones()));
            }
            let run = longest_free(s.occupied()).1;
            self.set_small(page, s);
            return Some((s.gpu, run));
        }
        // The last owner left: the whole page goes back through
        // `give_with_cap`, whose own ask keeps it resting while a read
        // writes any of it.
        if s.resting != 0 {
            self.resting_small.retain(|&p| p != page);
        }
        self.index(page, self.small[&page], false);
        self.small.remove(&page);
        self.give_with_cap(page, 0, 1, warm_cap);
        t.release_used(PAGE as u64);
        self.counted = self.counted.saturating_sub(PAGE as u64);
        add(SMALL_EMPTIED, 1);
        // The title's pager unmaps it for both processors.
        let at = self.address(page);
        crate::texevents::unmapped(at, PAGE);
        Some((s.gpu, 16))
    }
}

/// Small-page free runs opened by a release (`free_map`), tracked per class
/// (`CPU` / `GPU`) so refusal-yield epochs bump accurately.
#[derive(Clone, Copy, Default)]
struct FreedSlots {
    max_run: [u32; 2],
}

impl FreedSlots {
    fn note(&mut self, freed: Option<(bool, u32)>) {
        if let Some((gpu, run)) = freed {
            let slot = &mut self.max_run[usize::from(gpu)];
            *slot = (*slot).max(run.min(16));
        }
    }
}

/// Lock-free per-kind generation counters for refusal spin detection
/// (`larpcity/larp#3746` + `#6659`, GPL-3.0-or-later).
struct FreeSignal<const N: usize> {
    generations: [AtomicU64; N],
}

impl<const N: usize> FreeSignal<N> {
    const fn new() -> Self {
        Self {
            generations: [const { AtomicU64::new(0) }; N],
        }
    }

    fn epoch(&self, idx: usize) -> u64 {
        self.generations[idx].load(Ordering::SeqCst)
    }

    fn notify_up_to(&self, count: usize) {
        let limit = count.min(N);
        for g in &self.generations[..limit] {
            g.fetch_add(1, Ordering::SeqCst);
        }
    }
}

static BUDGET_FREE: FreeSignal<1> = FreeSignal::new();
static ROOM_FREE: FreeSignal<1> = FreeSignal::new();
static CPU_SLOTS_FREE: FreeSignal<16> = FreeSignal::new();
static GPU_SLOTS_FREE: FreeSignal<16> = FreeSignal::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RefusalKind {
    Budget,
    Room,
    CpuSlots(u32),
    GpuSlots(u32),
}

impl RefusalKind {
    fn epoch(self) -> u64 {
        match self {
            Self::Budget => BUDGET_FREE.epoch(0),
            Self::Room => ROOM_FREE.epoch(0),
            Self::CpuSlots(n) => CPU_SLOTS_FREE.epoch(n.clamp(1, 16) as usize - 1),
            Self::GpuSlots(n) => GPU_SLOTS_FREE.epoch(n.clamp(1, 16) as usize - 1),
        }
    }

    fn spin_index(self) -> usize {
        match self {
            Self::Budget => 0,
            Self::Room => 1,
            Self::CpuSlots(n) => 2 + n.clamp(1, 16) as usize - 1,
            Self::GpuSlots(n) => 18 + n.clamp(1, 16) as usize - 1,
        }
    }
}

const REFUSAL_SPIN_THRESHOLD: u32 = 16;

#[derive(Clone, Copy, Default)]
struct RefusalSpin {
    epoch: u64,
    streak: u32,
}

thread_local! {
    static REFUSAL_SPIN: std::cell::RefCell<[RefusalSpin; 34]> = const {
        std::cell::RefCell::new([RefusalSpin { epoch: 0, streak: 0 }; 34])
    };
    static REFUSAL_SPIN_ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn notify_freed(freed_budget: bool, freed_slots: FreedSlots) {
    if freed_budget {
        BUDGET_FREE.notify_up_to(1);
        ROOM_FREE.notify_up_to(1);
        CPU_SLOTS_FREE.notify_up_to(16);
        GPU_SLOTS_FREE.notify_up_to(16);
    } else {
        if freed_slots.max_run[0] > 0 {
            CPU_SLOTS_FREE.notify_up_to(freed_slots.max_run[0] as usize);
        }
        if freed_slots.max_run[1] > 0 {
            GPU_SLOTS_FREE.notify_up_to(freed_slots.max_run[1] as usize);
        }
    }
}

fn reset_refusal_spin() {
    if REFUSAL_SPIN_ACTIVE.replace(false) {
        REFUSAL_SPIN.with(|cell| cell.borrow_mut().fill(RefusalSpin::default()));
    }
}

/// Counts one refusal of `kind` against this thread's streak at `epoch`,
/// returning `true` once the streak exceeds [`REFUSAL_SPIN_THRESHOLD`].
fn note_refusal(kind: RefusalKind, epoch: u64) -> bool {
    let idx = kind.spin_index();
    let past_threshold = REFUSAL_SPIN.with(|cell| {
        let mut spins = cell.borrow_mut();
        let spin = &mut spins[idx];
        if spin.streak == 0 || spin.epoch != epoch {
            spin.epoch = epoch;
            spin.streak = 1;
            false
        } else {
            spin.streak = spin.streak.saturating_add(1);
            spin.streak > REFUSAL_SPIN_THRESHOLD
        }
    });
    REFUSAL_SPIN_ACTIVE.set(true);
    past_threshold
}

/// `@RussianSanta12`'s `larpcity/larp#6659` (`skuza-oss/vodka` `24c529a`):
/// yield after a burst of consecutive refusals at the same free epoch without
/// parking the title thread for a full OS timer tick. Both locks are released.
fn backoff_refusal(kind: RefusalKind) {
    if note_refusal(kind, kind.epoch()) {
        std::thread::yield_now();
    }
}

/// A chunk of a resource map, 24 bytes from +16: `{source, destination,
/// size}`; the virtual chunks first.
///
/// # Safety
/// `map` is a live resource map with at least `i + 1` chunks.
unsafe fn chunk(map: *mut u8, i: usize) -> *mut u64 {
    // SAFETY: by the contract.
    unsafe { map.add(16 + 24 * i).cast::<u64>() }
}

enum Handed {
    Done,
    ReclaimAndRetry,
    Refused(RefusalKind),
}

/// In place of `xmem_pager_alloc_resource_map(cmds, map)`: every chunk of
/// the map gets its memory (the destination of each written in the map,
/// the map's base the first chunk's), or none does. True if they did.
///
/// # Safety
/// `map` is the title's resource map (`virtual_count` at +0,
/// `physical_count` at +1, the base at +8, the chunks from +16), alive and
/// the caller's for the call.
pub unsafe fn alloc_map(map: *mut u8) -> bool {
    for attempt in 0..=MAX_RECLAIM_RETRIES {
        let warm_cap = cached_warm_cap();
        let allow_reclaim = attempt < MAX_RECLAIM_RETRIES;
        let t = Locked::take();
        // SAFETY: by the contract.
        let (handed, pending) = unsafe { alloc_map_locked(&t, map, warm_cap, allow_reclaim) };
        drop(t);
        finish_decommits(pending);
        match handed {
            Handed::Done => {
                reset_refusal_spin();
                return true;
            }
            Handed::ReclaimAndRetry => continue,
            Handed::Refused(kind) => {
                backoff_refusal(kind);
                return false;
            }
        }
    }
    false
}

// SAFETY: as [`alloc_map`].
unsafe fn alloc_map_locked(
    t: &Locked,
    map: *mut u8,
    warm_cap: u64,
    allow_reclaim: bool,
) -> (Handed, Option<PendingBatch>) {
    // SAFETY: the map's header and chunks, by the contract.
    let (virtuals, physicals) = unsafe { (usize::from(map.read()), usize::from(map.add(1).read())) };
    let count = virtuals + physicals;
    // SAFETY: as above.
    let size = |i: usize| unsafe { chunk(map, i).add(2).read_unaligned() };
    // The title's estimate before any hand-out: blocks by their 64 KiB, the
    // slots of the small chunks (4 KiB each, summed in 32 bits) by the 64
    // KiB pages they would fill together.
    let (mut slots, mut blocks) = (0u32, 0u64);
    for i in 0..count {
        let s = size(i);
        if s.wrapping_add(4095) < 0x10000 {
            slots = slots.wrapping_add((s.wrapping_add(4095) & 0xF000) as u32);
        } else {
            let Some(rounded) = round64k_checked(s) else {
                breach(format_args!("a resource map chunk size overflows; it is refused"));
                return (Handed::Refused(RefusalKind::Budget), None);
            };
            blocks = blocks.saturating_add(rounded);
        }
    }
    let total = blocks.saturating_add(u64::from(slots.wrapping_add(0xFFFF) & 0xFFFF_0000));
    if t.used().checked_add(total).is_none_or(|need| need > t.budget()) {
        t.starve();
        refuse(REFUSED_BUDGET, total);
        return (Handed::Refused(RefusalKind::Budget), None);
    }
    let mut g = state();
    let Some(st) = g.as_mut() else {
        breach(format_args!("a resource map's hand-out before the arena was opened; it is refused"));
        return (Handed::Refused(RefusalKind::Room), None);
    };
    st.warm_cap = warm_cap;
    st.slots_asked = [false; 2];
    let mut done = 0;
    let mut need_reclaim = false;
    let mut used_warm = false;
    let mut refusal_kind = RefusalKind::Room;
    for i in 0..count {
        let s = size(i);
        let gpu = i >= virtuals;
        let outcome = if s < BIG {
            st.slots_with_cap(t, slots_for(s), gpu, warm_cap, allow_reclaim, used_warm)
        } else {
            let kind = if gpu { Kind::Gpu } else { Kind::Cpu };
            st.block_with_cap(s, kind, warm_cap, allow_reclaim, used_warm)
        };
        let at = match outcome {
            AllocOutcome::Addr { addr, from_warm } => {
                used_warm |= from_warm;
                addr
            }
            AllocOutcome::NeedReclaim => {
                need_reclaim = true;
                break;
            }
            AllocOutcome::Refused(kind) => {
                refusal_kind = kind;
                break;
            }
        };
        // SAFETY: as above.
        unsafe { chunk(map, i).add(1).write_unaligned(at as u64) };
        done += 1;
    }
    if need_reclaim {
        for i in (0..done).rev() {
            let s = size(i);
            // SAFETY: as above.
            let at = unsafe { chunk(map, i).add(1).read_unaligned() } as usize;
            if s < BIG {
                let _ = st.unslot_with_cap(t, at, slots_for(s), "a reclaim rollback's hand-out back", warm_cap, false, None);
            } else {
                let kind = if i >= virtuals { Kind::Gpu } else { Kind::Cpu };
                let _ = st.unblock_with_cap(at, s, kind, "a reclaim rollback's hand-out back", warm_cap);
            }
        }
        st.drain_warm_to_pending();
        let pending = st.take_pending();
        drop(g);
        return (Handed::ReclaimAndRetry, pending);
    }
    if done < count {
        // What was handed out goes back, the last first; the title's count
        // keeps only what its small pages did.
        for i in (0..done).rev() {
            let s = size(i);
            // SAFETY: as above.
            let at = unsafe { chunk(map, i).add(1).read_unaligned() } as usize;
            if s < BIG {
                let _ = st.unslot_with_cap(t, at, slots_for(s), "a refused map's hand-out back", warm_cap, false, None);
            } else {
                let kind = if i >= virtuals { Kind::Gpu } else { Kind::Cpu };
                let _ = st.unblock_with_cap(at, s, kind, "a refused map's hand-out back", warm_cap);
            }
        }
        let pending = st.take_pending();
        drop(g);
        add(REFUSED_MAPS, 1);
        return (Handed::Refused(refusal_kind), pending);
    }
    let pending = st.take_pending();
    drop(g);
    for i in 0..count {
        let s = size(i);
        let gpu = i >= virtuals;
        if s >= BIG {
            t.set_used(t.used().saturating_add(round64k(s)));
            add(if gpu { BLOCKS_GPU } else { BLOCKS_CPU }, 1);
        } else {
            add(if gpu { SLOTS_GPU } else { SLOTS_CPU }, 1);
        }
    }
    t.peak();
    // SAFETY: as above; the title's map takes its first chunk's address as
    // its base (whatever +24 holds when the map is empty).
    unsafe { map.add(8).cast::<u64>().write_unaligned(map.add(24).cast::<u64>().read_unaligned()) };
    (Handed::Done, pending)
}

/// The slots of a small chunk of `size` bytes; a chunk of no bytes takes
/// one, so that its address is its own.
fn slots_for(size: u64) -> u32 {
    size.div_ceil(SLOT as u64).clamp(1, 16) as u32
}

/// In place of `xmem_pager_free_resource_map(cmds, map)`: the map's chunks
/// go back, but with a page count at +2 (`small_pages`) the last virtual
/// chunk keeps its first `small_pages` slots (as a small page), and the
/// title's loop then walks one chunk fewer from the first.
///
/// # Safety
/// As [`alloc_map`].
pub unsafe fn free_map(map: *mut u8) {
    // Placed textures in the freed GPU memory (`crate::resource`): detached
    // under the locks, told and retired only after both are let go
    // (declared first, so it drops last even on an early return).
    let mut placed = crate::resource::PlacedEvicted::new();
    let warm_cap = cached_warm_cap();
    let t = Locked::take();
    // SAFETY: the map's header, by the contract.
    let (mut virtuals, physicals, kept) =
        unsafe { (usize::from(map.read()), usize::from(map.add(1).read()), map.add(2).cast::<u16>().read_unaligned()) };
    let mut ranges = Vec::with_capacity(physicals);
    // SAFETY: the map's chunks.
    let field = |i: usize, f: usize| unsafe { chunk(map, i).add(f).read_unaligned() };
    let mut g = state();
    let Some(st) = g.as_mut() else {
        breach(format_args!("a resource map's release before the arena was opened; nothing is given back"));
        return;
    };
    st.warm_cap = warm_cap;
    let used_before = t.used();
    let mut freed_slots = FreedSlots::default();
    // The first physical chunk, as the header says.
    let first_physical = virtuals;
    if kept != 0 && virtuals != 0 {
        let i = virtuals - 1;
        let (at, size) = (field(i, 1) as usize, field(i, 2));
        freed_slots.note(trim_with_cap(st, &t, at, size, kept, warm_cap));
        virtuals -= 1;
    } else if kept != 0 {
        breach(format_args!("a map with a page count and no virtual chunk; the count is not read"));
    }
    if kept != 0 && physicals != 0 {
        breach(format_args!(
            "a map with a page count and {physicals} physical chunks: the title's release walks its chunks from the \
             first to one before the last, as here"
        ));
    }
    for i in 0..virtuals + physicals {
        let (at, size) = (field(i, 1) as usize, field(i, 2));
        let gpu = i >= first_physical;
        if size < BIG {
            freed_slots.note(st.unslot_with_cap(&t, at, slots_for(size), "a map's small chunk", warm_cap, true, Some(&mut ranges)));
            add(if gpu { FREED_SLOTS_GPU } else { FREED_SLOTS_CPU }, 1);
            continue;
        }
        let kind = if gpu { Kind::Gpu } else { Kind::Cpu };
        let Some(block) = st.unblock_with_cap(at, size, kind, "a map's chunk", warm_cap) else {
            continue;
        };
        let bytes = u64::from(block.committed) * PAGE as u64;
        t.release_used(bytes);
        add(if gpu { FREED_GPU } else { FREED_CPU }, 1);
        if gpu {
            crate::texevents::unmapped(at, bytes as usize);
            ranges.push((at as u64, bytes));
        }
    }
    // Both guards still exclude reuse of the memory. Detach all GPU ranges
    // under one table lock, then tell and retire after dropping both.
    placed.take_batch(&ranges);
    let freed_budget = t.used() < used_before;
    st.warm.evict_over(warm_cap, &mut st.pending_decommits);
    let pending = st.take_pending();
    drop(g);
    drop(t);
    drop(placed);
    finish_decommits(pending);
    notify_freed(freed_budget, freed_slots);
}

/// The trim of the chunk at `at`, `size` bytes, to its first `kept` slots
/// (the title's release of a map with a page count): the 64 KiB pages past
/// the kept slots' go back (and leave the title's count), and the kept
/// slots' last page becomes a small page whose slots past them go back.
fn trim_with_cap(st: &mut State, t: &Locked, at: usize, size: u64, kept: u16, warm_cap: u64) -> Option<(bool, u32)> {
    add(TRIMS, 1);
    if size >= BIG {
        let Some(page) = st.page_of(at).filter(|&p| st.address(p) == at) else {
            breach(format_args!("a trim of {at:#x}+{size:#x}, which is no block; nothing is given back"));
            return None;
        };
        let Some(b) = st.blocks.get(&page).copied() else {
            breach(format_args!("a trim of {at:#x}+{size:#x}, which is no block; nothing is given back"));
            return None;
        };
        if b.kind != Kind::Cpu || b.order != 0 || size > PAGE as u64 || kept > 16 {
            breach(format_args!(
                "a trim of {at:#x}+{size:#x} to {kept} slots, a block of {} pages: not a shape the title makes; the \
                 chunk is kept whole",
                1u32 << b.order
            ));
            return None;
        }
        if kept & 0xF != 0 {
            return st.unslot_with_cap(t, at + (usize::from(kept) << 12), 16 - u32::from(kept & 0xF), "a trim", warm_cap, true, None);
        }
        return None;
    }
    if size <= 15 * SLOT as u64 || kept > 16 {
        breach(format_args!(
            "a trim of the small chunk {at:#x}+{size:#x} to {kept} slots, which the title's release would mishandle; \
             its slots past those go back"
        ));
    }
    let n = slots_for(size);
    if u32::from(kept) < n {
        return st.unslot_with_cap(
            t,
            at + (usize::from(kept) << 12),
            n - u32::from(kept),
            "a trim of a small chunk",
            warm_cap,
            true,
            None,
        );
    }
    None
}

/// Something the allocator was asked that does not match what it holds:
/// said loudly (the first [`SAID`] of them), counted for the report.
fn breach(what: std::fmt::Arguments) {
    const SAID: u64 = 64;
    let n = BREACHES.fetch_add(1, Relaxed);
    if n < SAID {
        tracing::error!("streamed memory: {what} (an invariant of the allocator broken; {} so far)", n + 1);
    } else if n == SAID {
        tracing::error!("streamed memory: further broken invariants are counted in the report only");
    }
}

// Per-frame counts.
const BLOCKS_CPU: usize = 0;
const BLOCKS_GPU: usize = 1;
const SLOTS_CPU: usize = 2;
const SLOTS_GPU: usize = 3;
const FREED_CPU: usize = 5;
const FREED_GPU: usize = 6;
const FREED_SLOTS_CPU: usize = 7;
const FREED_SLOTS_GPU: usize = 8;
const SMALL_PAGES: usize = 10;
const SMALL_EMPTIED: usize = 11;
const MADE_SMALL: usize = 12;
const TRIMS: usize = 13;
const REFUSED_BUDGET: usize = 14;
const REFUSED_MAPS: usize = 15;
const REFUSED_ROOM: usize = 16;
const WARM_HITS: usize = 17;
const WARM_MISSES: usize = 18;
const WARM_EVICTED: usize = 19;
/// Slots given back from a small page other chunks still hold while a
/// storage read wrote them ([`Small::resting`]).
const RESTED_SLOTS: usize = 20;
const RESTED: usize = 21;
const COMMITS: usize = 22;
const DECOMMITS: usize = 23;
/// Nanoseconds in the system's commits and decommits.
const SYSTEM_NS: usize = 24;
/// Asks whether a storage read writes a block ([`State::written`]), and
/// the nanoseconds in them.
const IN_FLIGHT_ASKS: usize = 25;
const IN_FLIGHT_NS: usize = 26;
/// The bytes asked for by the hand-outs refused for the budget and for room
/// (a refused map's estimate; a refused chunk's blocks or slots).
const REFUSED_BUDGET_BYTES: usize = 27;
const REFUSED_ROOM_BYTES: usize = 28;
const COUNTS: usize = 29;

static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
static BREACHES: AtomicU64 = AtomicU64::new(0);
/// Bytes of the arena committed now.
static COMMITTED: AtomicU64 = AtomicU64::new(0);

fn add(i: usize, n: u64) {
    FRAME[i].fetch_add(n, Relaxed);
}

/// A hand-out of `bytes` refused for the reason `i` ([`REFUSED_BUDGET`] or
/// [`REFUSED_ROOM`]): counted, and its bytes summed.
fn refuse(i: usize, bytes: u64) {
    crate::finer_textures::refused();
    add(i, 1);
    add(if i == REFUSED_BUDGET { REFUSED_BUDGET_BYTES } else { REFUSED_ROOM_BYTES }, bytes);
}

/// The shortest time between two INFO lines of refused hand-outs.
const REFUSALS_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// Hand-outs refused for the title's budget and for room in the arena: how
/// many, and the bytes they asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Refused {
    budget: u64,
    budget_bytes: u64,
    room: u64,
    room_bytes: u64,
}

/// Hand-outs refused since the last INFO line about them, so a pool held at
/// its budget shows in the log of every build (the frame line below is DEBUG
/// only) without a line each frame (#375).
struct Refusals {
    /// When the last line was said; `None` before the first.
    said: Option<std::time::Instant>,
    sum: Refused,
}

impl Refusals {
    const fn new() -> Self {
        Self {
            said: None,
            sum: Refused { budget: 0, budget_bytes: 0, room: 0, room_bytes: 0 },
        }
    }

    /// Adds the refusals of one report. Returns the refusals to say now and
    /// the time since the last line (`None` for the first), at most once a
    /// [`REFUSALS_EVERY`]; the sums start again from zero once said.
    fn note(
        &mut self,
        now: std::time::Instant,
        r: Refused,
    ) -> Option<(Refused, Option<std::time::Duration>)> {
        let sum = &mut self.sum;
        // Saturating: a garbage estimate must not panic a debug build.
        sum.budget = sum.budget.saturating_add(r.budget);
        sum.budget_bytes = sum.budget_bytes.saturating_add(r.budget_bytes);
        sum.room = sum.room.saturating_add(r.room);
        sum.room_bytes = sum.room_bytes.saturating_add(r.room_bytes);
        if sum.budget == 0 && sum.room == 0 {
            return None;
        }
        let since = self.said.map(|s| now.saturating_duration_since(s));
        if since.is_some_and(|d| d < REFUSALS_EVERY) {
            return None;
        }
        self.said = Some(now);
        Some((std::mem::take(&mut self.sum), since))
    }

    /// Whether refusals are summed but not said yet.
    fn held(&self) -> bool {
        self.sum != Refused::default()
    }
}

/// Whether a report must take [`REFUSALS`]' lock: it has refusals (or their
/// bytes) to add, or some are held for a later line.
fn must_note(r: Refused, held: bool) -> bool {
    held || r != Refused::default()
}

/// The INFO line of the refusals `r` said `since` the last (`None`: since
/// the start), with the title's pool's use and budget in bytes and where
/// the budget came from ([`budget_from`]).
fn refusals_line(
    r: Refused,
    since: Option<std::time::Duration>,
    used: u64,
    budget: u64,
    from: &str,
) -> String {
    let mb = |b: u64| b as f64 / (1 << 20) as f64;
    let since = since.map_or_else(
        || "since the start".to_owned(),
        |d| format!("in the last {} s", d.as_secs()),
    );
    let refusals = if r.budget == 1 { "refusal" } else { "refusals" };
    format!(
        "streamed memory: {} {refusals} of {:.1} MB in all for the title's budget and {} of {:.1} MB \
         for room in the arena {since} (in use {:.1} MB of a {:.1} MB budget, {from}); while \
         refused, the title may show lower-detail or missing streamed models and textures",
        r.budget,
        mb(r.budget_bytes),
        r.room,
        mb(r.room_bytes),
        mb(used),
        mb(budget),
    )
}

static REFUSALS: Mutex<Refusals> = Mutex::new(Refusals::new());
/// [`Refusals::held`] as of the last report, so a report with nothing
/// refused and nothing held skips the lock.
static REFUSALS_HELD: AtomicBool = AtomicBool::new(false);

/// The title's streamed pool's use and budget, in bytes.
fn title_use() -> (u64, u64) {
    let t = title();
    // SAFETY: the title's counters, eight bytes each in its image; read
    // without its lock, for the log.
    unsafe {
        (
            (t.used as *const u64).read_volatile(),
            (t.budget as *const u64).read_volatile(),
        )
    }
}

/// The allocator's frame line, in every build, beside the line of changes
/// of title memory's mapping (`crate::host`).
pub(crate) fn line(frames: f64) {
    let (base, size) = ARENA.arena();
    if size == 0 {
        return;
    }
    let n: [u64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed));
    let c: [f64; COUNTS] = n.map(|n| n as f64 / frames);
    let mb = |b: u64| b as f64 / (1 << 20) as f64;
    let refused = Refused {
        budget: n[REFUSED_BUDGET],
        budget_bytes: n[REFUSED_BUDGET_BYTES],
        room: n[REFUSED_ROOM],
        room_bytes: n[REFUSED_ROOM_BYTES],
    };
    let said = if must_note(refused, REFUSALS_HELD.load(Relaxed)) {
        let mut r = REFUSALS.lock().unwrap_or_else(|e| e.into_inner());
        let said = r.note(std::time::Instant::now(), refused);
        REFUSALS_HELD.store(r.held(), Relaxed);
        said
    } else {
        None
    };
    if let Some((r, since)) = said {
        let (used, budget) = title_use();
        let from = budget_from(BUDGET_FROM.load(Relaxed));
        tracing::info!("{}", refusals_line(r, since, used, budget, from));
    }
    // The registry walk and allocator lock below are only for the debug
    // line. Do not stop a title present or streaming worker for a hidden line.
    if !tracing::enabled!(tracing::Level::DEBUG) { return; }
    let (counted, resting, resting_small, warm_bytes) = state().as_ref().map_or((0, 0, 0, 0), |s| {
        (s.counted, s.resting.len() + s.inherited.len(), s.resting_small.len(), s.warm.bytes())
    });
    let (used, budget) = title_use();
    let (textures, texture_bytes, texture_pages) =
        crate::texevents::placed_in(base as u64, size as u64);
    tracing::debug!(
        "streamed memory per frame (the layer's allocator): handed out {:.1} CPU blocks, {:.1} GPU blocks, {:.1} CPU \
         slot runs, {:.1} GPU slot runs ({:.1} new small pages); given back {:.1} CPU blocks, {:.1} GPU blocks, \
         {:.1} CPU slot runs, {:.1} GPU slot runs ({:.1} small pages emptied, {:.2} trims, {:.2} blocks made small \
         pages); refused {:.2} for the budget, {:.2} maps undone, {:.2} for room in the arena; blocks given back \
         under a read {:.2} (resting now {}), slots of shared pages {:.2} (pages with some now {}); \
         now in use {:.1} MB by its count, {:.1} MB by the title's \
         (g_mem_stream_pool_used, budget {:.1} MB), arena committed {:.1} MB ({:.1} commits and {:.1} decommits a \
         frame, {:.3} ms in them), warm pool {:.1} MB ({:.1} hits, {:.1} misses, {:.1} evicted); {:.1} asks whether a \
         storage read writes a range, {:.3} ms in them; \
         textures placed in it now {} of \
         {:.1} MB, {:.1} MB of that on pages that hold nothing else; loaded textures' pages given up to the system \
         since the start {:.1} MB; broken invariants since the start {}",
        c[BLOCKS_CPU],
        c[BLOCKS_GPU],
        c[SLOTS_CPU],
        c[SLOTS_GPU],
        c[SMALL_PAGES],
        c[FREED_CPU],
        c[FREED_GPU],
        c[FREED_SLOTS_CPU],
        c[FREED_SLOTS_GPU],
        c[SMALL_EMPTIED],
        c[TRIMS],
        c[MADE_SMALL],
        c[REFUSED_BUDGET],
        c[REFUSED_MAPS],
        c[REFUSED_ROOM],
        c[RESTED],
        resting,
        c[RESTED_SLOTS],
        resting_small,
        mb(counted),
        mb(used),
        mb(budget),
        mb(COMMITTED.load(Relaxed)),
        c[COMMITS],
        c[DECOMMITS],
        c[SYSTEM_NS] / 1e6,
        mb(warm_bytes),
        c[WARM_HITS],
        c[WARM_MISSES],
        c[WARM_EVICTED],
        c[IN_FLIGHT_ASKS],
        c[IN_FLIGHT_NS] / 1e6,
        textures,
        mb(texture_bytes),
        mb(texture_pages),
        mb(crate::mips::given_up_bytes()),
        BREACHES.load(Relaxed),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn auto_stream_budget_only_lowers_small_cards_without_an_asked_budget() {
        const MIB: u64 = 1 << 20;
        // An asked-for budget always stands, whatever the card.
        assert_eq!(auto_stream_budget(2000 * MIB, 8 << 30, 8 << 30, false), 2000 * MIB);
        assert_eq!(auto_stream_budget(2000 * MIB, 16 << 30, 16 << 30, true), 2000 * MIB);
        // No ask: a third of the smaller of process budget and the adapter's
        // physical memory, gated on the physical size being under 10 GiB.
        assert_eq!(auto_stream_budget(0, 8 << 30, 8 << 30, false), ((8 << 30) / 3) & !0xFFFF);
        assert_eq!(auto_stream_budget(0, 6 << 30, 8 << 30, false), 2 << 30);
        // A larger adapter whose process budget currently sits below the
        // gate (pressure, or a low --card-budget) is not a small card.
        assert_eq!(auto_stream_budget(0, 8 << 30, 16 << 30, false), 0);
        assert_eq!(auto_stream_budget(0, 4 << 30, 16 << 30, false), 0);
        // At and above the physical gate, and with either figure unknown,
        // nothing is asked for on native Windows.
        assert_eq!(auto_stream_budget(0, 10 << 30, 10 << 30, false), 0);
        assert_eq!(auto_stream_budget(0, 16 << 30, 16 << 30, false), 0);
        assert_eq!(auto_stream_budget(0, 0, 0, false), 0);
        assert_eq!(auto_stream_budget(0, 8 << 30, 0, false), 0);
        // Discrete NVIDIA under Wine/Proton caps at NVIDIA_WINE_MOST (3000 MiB).
        assert_eq!(auto_stream_budget(0, 12 << 30, 12 << 30, true), NVIDIA_WINE_MOST);
        assert_eq!(auto_stream_budget(0, 24 << 30, 24 << 30, true), NVIDIA_WINE_MOST);
        assert_eq!(auto_stream_budget(0, 6 << 30, 8 << 30, true), 2 << 30);
    }

    #[test]
    fn page_of_rejects_u32_wrapped_addresses() {
        let base = 0x1000_0000usize;
        let st = State::new(base, 64);
        assert_eq!(st.page_of(base), Some(0));
        assert_eq!(st.page_of(base + 63 * PAGE), Some(63));
        assert_eq!(st.page_of(base + 64 * PAGE), None);
        assert_eq!(st.page_of(base - 1), None);
        // An address offset of exactly 2^32 * PAGE wraps to 0 under `as u32`;
        // `page_of` must reject it via checked conversion.
        let wrapped = base + ((1usize << 32) * PAGE);
        assert_eq!(st.page_of(wrapped), None);
        assert_eq!(st.page_of(wrapped + 5 * PAGE), None);
    }

    fn refused(budget: u64, budget_bytes: u64, room: u64, room_bytes: u64) -> Refused {
        Refused { budget, budget_bytes, room, room_bytes }
    }

    #[test]
    fn settling_resting_entries_reuses_capacity_while_reads_remain_in_flight() {
        let mut resting = Vec::with_capacity(8);
        resting.extend([(1u32, 0usize, 1u32), (2, 0, 1), (3, 0, 1), (4, 0, 1)]);
        let capacity = resting.capacity();
        let mut released = [0u32; 2];
        let mut released_count = 0;

        settle_resting(
            &mut resting,
            |page, _| page % 2 == 0,
            |page, _, _| {
                released[released_count] = page;
                released_count += 1;
            },
        );

        released.sort_unstable();
        assert_eq!(released, [1, 3]);
        assert_eq!(resting.len(), 2);
        assert!(resting.iter().all(|(page, _, _)| page % 2 == 0));
        assert_eq!(resting.capacity(), capacity);

        for _ in 0..32 {
            settle_resting(
                &mut resting,
                |_, _| true,
                |_, _, _| panic!("in-flight entries must remain"),
            );
            assert_eq!(resting.capacity(), capacity);
        }
    }

    #[test]
    fn refusals_quiet_until_a_hand_out_is_refused() {
        let mut r = Refusals::new();
        let t0 = Instant::now();
        assert_eq!(r.note(t0, Refused::default()), None);
        assert_eq!(r.note(t0 + Duration::from_secs(600), Refused::default()), None);
    }

    #[test]
    fn first_refusal_said_at_once_then_at_most_once_a_period() {
        let mut r = Refusals::new();
        let t0 = Instant::now();
        assert_eq!(
            r.note(t0, refused(3, 3 << 20, 1, 64 << 10)),
            Some((refused(3, 3 << 20, 1, 64 << 10), None))
        );
        // Within the period: counted and summed, not said.
        assert_eq!(
            r.note(t0 + Duration::from_secs(1), refused(5, 5 << 20, 0, 0)),
            None
        );
        assert_eq!(
            r.note(
                t0 + REFUSALS_EVERY - Duration::from_millis(1),
                refused(2, 8 << 10, 4, 4 << 20)
            ),
            None
        );
        // At the period: the sums since the last line, per reason, and the time since it.
        assert_eq!(
            r.note(t0 + REFUSALS_EVERY, Refused::default()),
            Some((refused(7, (5 << 20) + (8 << 10), 4, 4 << 20), Some(REFUSALS_EVERY)))
        );
        // Counts and bytes start again from zero.
        assert_eq!(r.note(t0 + 3 * REFUSALS_EVERY, Refused::default()), None);
        assert_eq!(
            r.note(t0 + 3 * REFUSALS_EVERY, refused(0, 0, 2, 128 << 10)),
            Some((refused(0, 0, 2, 128 << 10), Some(2 * REFUSALS_EVERY)))
        );
    }

    #[test]
    fn refusals_line_says_the_bytes_refused_per_reason() {
        let line = refusals_line(
            refused(12, 48 << 20, 3, 1_258_291),
            Some(REFUSALS_EVERY),
            1998 << 20,
            2000 << 20,
            budget_from(BUDGET_AUTO),
        );
        assert_eq!(
            line,
            "streamed memory: 12 refusals of 48.0 MB in all for the title's budget and 3 of 1.2 MB \
             for room in the arena in the last 60 s (in use 1998.0 MB of a 2000.0 MB budget, \
             automatic for this card's memory); while refused, the title may show lower-detail or \
             missing streamed models and textures"
        );
        let first = refusals_line(
            refused(1, 64 << 10, 0, 0),
            None,
            0,
            0,
            budget_from(BUDGET_TITLES),
        );
        assert!(first.contains(
            "1 refusal of 0.1 MB in all for the title's budget and 0 of 0.0 MB for room in the \
             arena since the start (in use 0.0 MB of a 0.0 MB budget, the title's own)"
        ));
        assert_eq!(budget_from(BUDGET_ASKED), "asked for at launch");
    }

    #[test]
    fn the_lock_is_taken_only_with_refusals_new_or_held() {
        assert!(!must_note(Refused::default(), false));
        assert!(must_note(Refused::default(), true));
        assert!(must_note(refused(0, 0, 1, 0), false));
        // Bytes swapped in the report after their count still go in.
        assert!(must_note(refused(0, 64 << 10, 0, 0), false));
        let mut r = Refusals::new();
        let t0 = Instant::now();
        assert!(!r.held());
        assert!(r.note(t0, refused(1, 1, 0, 0)).is_some());
        assert!(!r.held());
        assert_eq!(r.note(t0, refused(0, 0, 1, 1)), None);
        assert!(r.held());
        assert!(r.note(t0 + REFUSALS_EVERY, Refused::default()).is_some());
        assert!(!r.held());
    }

    #[test]
    fn refusal_sums_saturate() {
        let mut r = Refusals::new();
        let t0 = Instant::now();
        assert!(r.note(t0, refused(1, 1, 0, 0)).is_some());
        assert_eq!(r.note(t0, refused(1, u64::MAX, 0, 0)), None);
        assert_eq!(
            r.note(t0 + REFUSALS_EVERY, Refused::default()),
            Some((refused(1, u64::MAX, 0, 0), Some(REFUSALS_EVERY)))
        );
    }

    #[test]
    fn warm_pool_lifo_exact_match_and_oldest_eviction() {
        let mut pool = WarmPool::new();
        // Push three blocks: order 2 (4 pages), order 2 (2 pages), order 2 (4 pages).
        assert!(pool.push(100, 2, 4));
        assert!(pool.push(200, 2, 2));
        assert!(pool.push(300, 2, 4));
        assert_eq!(pool.bytes(), 10 * PAGE as u64);

        // Exact (order, committed) takes the newest matching LIFO block (300).
        assert_eq!(pool.pop_for(2, 4), Some((300, 4)));
        assert_eq!(pool.bytes(), 6 * PAGE as u64);

        // Next pop_for(2, 3) falls back to newest remaining in order 2 (200, committed 2).
        assert_eq!(pool.pop_for(2, 3), Some((200, 2)));
        assert_eq!(pool.bytes(), 4 * PAGE as u64);

        // Push another and evict oldest -> evicts page 100 first.
        assert!(pool.push(400, 1, 2));
        assert_eq!(pool.bytes(), 6 * PAGE as u64);
        let mut pending = Vec::new();
        assert!(pool.evict_oldest(&mut pending));
        assert_eq!(pending.len(), 1);
        assert_eq!((pending[0].page, pending[0].order, pending[0].committed), (100, Some(2), 4));
        assert_eq!(pool.bytes(), 2 * PAGE as u64);

        pending.clear();
        let drained = pool.drain_all(&mut pending);
        assert_eq!(drained, 1);
        assert_eq!(pending.len(), 1);
        assert_eq!((pending[0].page, pending[0].order, pending[0].committed), (400, Some(1), 2));
        assert_eq!(pool.bytes(), 0);
        assert!(!pool.evict_oldest(&mut pending));
    }

    #[test]
    fn warm_cap_scales_with_ram_and_commit_headroom() {
        const GIB: u64 = 1 << 30;
        const MIB: u64 = 1 << 20;
        // >16 GiB RAM with ample headroom -> 512 MiB default cap.
        assert_eq!(warm_cap_for_memory(Some(20 * GIB), Some(32 * GIB), None), 512 * MIB);
        // <=16 GiB RAM with ample headroom -> 128 MiB cap.
        assert_eq!(warm_cap_for_memory(Some(10 * GIB), Some(16 * GIB), None), 128 * MIB);
        // Low commit headroom (<6 GiB) clamps to 128 MiB even on 32 GiB RAM.
        assert_eq!(warm_cap_for_memory(Some(5 * GIB), Some(32 * GIB), None), 128 * MIB);
        // Very low commit headroom (<3 GiB) disables warm retention.
        assert_eq!(warm_cap_for_memory(Some(2 * GIB), Some(32 * GIB), None), 0);
        // Explicit override still respects critical headroom, and 0 disables unconditionally.
        assert_eq!(warm_cap_for_memory(Some(20 * GIB), Some(16 * GIB), Some(256 * MIB)), 256 * MIB);
        assert_eq!(warm_cap_for_memory(Some(20 * GIB), Some(32 * GIB), Some(0)), 0);
        assert_eq!(warm_cap_for_memory(Some(2 * GIB), Some(32 * GIB), Some(256 * MIB)), 0);
    }

    #[test]
    fn round64k_checked_rejects_overflow_and_clear_arena_is_idempotent() {
        assert_eq!(round64k_checked(0), Some(0));
        assert_eq!(round64k_checked(1), Some(65536));
        assert_eq!(round64k_checked(u64::MAX), None);
        clear_arena();
    }

    #[test]
    fn refusal_streak_yields_only_after_threshold_and_resets_on_epoch_change() {
        reset_refusal_spin();
        let kind = RefusalKind::CpuSlots(2);
        for _ in 0..REFUSAL_SPIN_THRESHOLD {
            assert!(!note_refusal(kind, 4));
        }
        assert!(note_refusal(kind, 4));
        assert!(!note_refusal(kind, 5));
        reset_refusal_spin();
    }

    #[test]
    fn publication_keeps_window_and_whole_page_lengths_with_their_base() {
        let publication = ArenaPublication::new();
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                start.wait();
                for _ in 0..10_000 {
                    publication.publish(PAGE, PAGE + 1);
                    publication.publish(0, 0);
                    publication.publish(4 * PAGE, 2 * PAGE + 3);
                }
            });
            start.wait();
            for _ in 0..10_000 {
                assert!([(0, 0), (PAGE, PAGE + 1), (4 * PAGE, 2 * PAGE + 3)].contains(&publication.window()));
                assert!([(0, 0), (PAGE, PAGE), (4 * PAGE, 2 * PAGE)].contains(&publication.arena()));
            }
        });
        assert_eq!(publication.window(), (4 * PAGE, 2 * PAGE + 3));
        assert_eq!(publication.arena(), (4 * PAGE, 2 * PAGE));
    }

    #[test]
    fn buddy_skips_inherited_reserved_pages() {
        let mut buddy = Buddy::new(8, [2, 5].into_iter());
        let mut taken = Vec::new();
        while let Some(p) = buddy.take(0) {
            taken.push(p);
        }
        taken.sort_unstable();
        assert_eq!(taken, vec![0, 1, 3, 4, 6, 7]);
    }

    #[test]
    #[ignore = "benchmark: pager WarmPool + off-lock decommits vs unpooled sync VirtualAlloc/VirtualFree"]
    fn bench_pager_warm_pool_vs_unpooled() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_DECOMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE,
            VirtualAlloc, VirtualFree,
        };

        const ARENA_BYTES: usize = 512 << 20;
        const ARENA_PAGES: u32 = (ARENA_BYTES / PAGE) as u32;
        const FRAMES: usize = 600;
        const COMMITS_PER_FRAME: usize = 30;
        const DECOMMITS_PER_FRAME: usize = 12;

        // SAFETY: reserving a private 512 MiB virtual range for the benchmark.
        let base = unsafe { VirtualAlloc(std::ptr::null(), ARENA_BYTES, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert_ne!(base, 0, "VirtualAlloc MEM_RESERVE failed");

        // Deterministic realistic mix of 64 KiB .. 2 MiB streaming chunks (orders 0..=5).
        let orders = [0usize, 0, 1, 1, 2, 2, 3, 4, 1, 0, 2, 3, 0, 1, 2, 5];

        // 1. Baseline: synchronous VirtualAlloc(MEM_COMMIT) + VirtualFree(MEM_DECOMMIT) every frame.
        let mut buddy_base = Buddy::new(ARENA_PAGES, std::iter::empty());
        let mut live_base: Vec<(u32, usize, u32)> = Vec::with_capacity(2048);
        let t_base = Instant::now();
        let mut base_commits = 0usize;
        let mut base_decommits = 0usize;
        for f in 0..FRAMES {
            for i in 0..COMMITS_PER_FRAME {
                let order = orders[(f * COMMITS_PER_FRAME + i) & 15];
                let pages = 1u32 << order;
                if let Some(at) = buddy_base.take(order) {
                    let addr = base + (at as usize) * PAGE;
                    let len = (pages as usize) * PAGE;
                    // SAFETY: `[addr, addr + len)` is inside our reserved arena.
                    let ok = unsafe { !VirtualAlloc(addr as *const _, len, MEM_COMMIT, PAGE_READWRITE).is_null() };
                    assert!(ok);
                    base_commits += 1;
                    live_base.push((at, order, pages));
                }
            }
            for _ in 0..DECOMMITS_PER_FRAME {
                if let Some((at, order, pages)) = live_base.pop() {
                    let addr = base + (at as usize) * PAGE;
                    let len = (pages as usize) * PAGE;
                    // SAFETY: `[addr, addr + len)` is committed inside our reserved arena.
                    let _ = unsafe { VirtualFree(addr as *mut _, len, MEM_DECOMMIT) };
                    base_decommits += 1;
                    buddy_base.give(at, order);
                }
            }
            if live_base.len() > 240 {
                for _ in 0..18 {
                    let (at, order, pages) = live_base.remove(0);
                    let addr = base + (at as usize) * PAGE;
                    let len = (pages as usize) * PAGE;
                    // SAFETY: inside our reserved arena.
                    let _ = unsafe { VirtualFree(addr as *mut _, len, MEM_DECOMMIT) };
                    base_decommits += 1;
                    buddy_base.give(at, order);
                }
            }
        }
        let base_ms = t_base.elapsed().as_secs_f64() * 1e3;
        for (at, _, pages) in live_base.drain(..) {
            // SAFETY: cleanup committed pages.
            let _ = unsafe { VirtualFree((base + (at as usize) * PAGE) as *mut _, (pages as usize) * PAGE, MEM_DECOMMIT) };
        }

        // 2. Optimized: O(1) WarmPool LIFO reuse (128 MiB cap) + off-lock PendingBatch decommits.
        let warm_cap: u64 = 128 << 20;
        let mut buddy_opt = Buddy::new(ARENA_PAGES, std::iter::empty());
        let mut warm = WarmPool::new();
        let mut live_opt: Vec<(u32, usize, u32)> = Vec::with_capacity(2048);
        let mut lock_ns = 0u128;
        let mut opt_commits = 0usize;
        let mut opt_decommits = 0usize;
        let mut warm_hits = 0usize;
        let t_opt = Instant::now();
        for f in 0..FRAMES {
            for i in 0..COMMITS_PER_FRAME {
                let order = orders[(f * COMMITS_PER_FRAME + i) & 15];
                let pages = 1u32 << order;
                let tl = Instant::now();
                if let Some((at, have)) = warm.pop_for(order, pages) {
                    warm_hits += 1;
                    lock_ns += tl.elapsed().as_nanos();
                    if have < pages {
                        let addr = base + ((at + have) as usize) * PAGE;
                        let len = ((pages - have) as usize) * PAGE;
                        // SAFETY: inside reserved arena.
                        let ok = unsafe { !VirtualAlloc(addr as *const _, len, MEM_COMMIT, PAGE_READWRITE).is_null() };
                        assert!(ok);
                        opt_commits += 1;
                    }
                    live_opt.push((at, order, pages));
                } else if let Some(at) = buddy_opt.take(order) {
                    let addr = base + (at as usize) * PAGE;
                    let len = (pages as usize) * PAGE;
                    // SAFETY: inside reserved arena.
                    let ok = unsafe { !VirtualAlloc(addr as *const _, len, MEM_COMMIT, PAGE_READWRITE).is_null() };
                    assert!(ok);
                    opt_commits += 1;
                    live_opt.push((at, order, pages));
                    lock_ns += tl.elapsed().as_nanos();
                }
            }
            let mut off_lock_decommits: Vec<PendingDecommit> = Vec::new();
            let tl = Instant::now();
            let drain_n = if live_opt.len() > 240 { DECOMMITS_PER_FRAME + 18 } else { DECOMMITS_PER_FRAME };
            for _ in 0..drain_n {
                if let Some((at, order, pages)) = live_opt.pop() {
                    let bytes = (pages as u64) * PAGE as u64;
                    if bytes <= warm_cap {
                        warm.push(at, order, pages);
                        warm.evict_over(warm_cap, &mut off_lock_decommits);
                    } else {
                        off_lock_decommits.push(PendingDecommit {
                            page: at,
                            order: Some(order),
                            committed: pages,
                        });
                    }
                }
            }
            lock_ns += tl.elapsed().as_nanos();
            // Decommits run OUTSIDE the lock!
            for d in off_lock_decommits {
                let addr = base + (d.page as usize) * PAGE;
                let len = (d.committed as usize) * PAGE;
                // SAFETY: inside reserved arena.
                let _ = unsafe { VirtualFree(addr as *mut _, len, MEM_DECOMMIT) };
                opt_decommits += 1;
                if let Some(order) = d.order {
                    let tl2 = Instant::now();
                    buddy_opt.give(d.page, order);
                    lock_ns += tl2.elapsed().as_nanos();
                }
            }
        }
        let opt_ms = t_opt.elapsed().as_secs_f64() * 1e3;
        let opt_lock_us_frame = (lock_ns as f64 / 1e3) / FRAMES as f64;
        // Cleanup arena.
        // SAFETY: freeing our entire reserved arena.
        let _ = unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };

        let base_us_frame = (base_ms * 1e3) / FRAMES as f64;
        let opt_us_frame = (opt_ms * 1e3) / FRAMES as f64;
        eprintln!(
            "pager ({FRAMES} frames x {COMMITS_PER_FRAME}c/{DECOMMITS_PER_FRAME}d): unpooled={base_ms:.2} ms ({base_us_frame:.1} us/frame, {base_commits} commits, {base_decommits} decommits) | WarmPool+off-lock={opt_ms:.2} ms ({opt_us_frame:.1} us/frame, lock_hold={opt_lock_us_frame:.1} us/frame, {opt_commits} commits, {opt_decommits} decommits, warm_hits={warm_hits}/{}) -> {:.2}x total, {:.2}x lock-hold",
            FRAMES * COMMITS_PER_FRAME,
            base_ms / opt_ms,
            base_us_frame / opt_lock_us_frame.max(0.01),
        );
    }
}

/// Nanoseconds in the system's commits and decommits, and hand-outs refused
/// for the budget or for room, since the last pager line (`crate::framerec`).
pub(crate) fn rec_counters() -> [u64; 2] {
    use std::sync::atomic::Ordering::Relaxed;
    [FRAME[SYSTEM_NS].load(Relaxed), FRAME[REFUSED_BUDGET_BYTES].load(Relaxed) + FRAME[REFUSED_ROOM_BYTES].load(Relaxed)]
}

/// The slots of shared small pages that a storage read still writes
/// (`Small::resting`), driven on a `State` of its own over a reservation of
/// its own, with reads in flight the tests start and end.
#[cfg(test)]
mod slot_rest_tests {
    use super::*;

    /// Reads in flight: destination and length. Each test's reservation is
    /// its own, so the tests' reads never meet another's.
    static READS: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

    fn reads() -> std::sync::MutexGuard<'static, Vec<(usize, usize)>> {
        READS.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn in_flight(at: usize, len: usize) -> bool {
        reads().iter().any(|&(a, n)| a < at + len && at < a + n)
    }

    /// Ends one read, as the storage queue does whether it finished, failed
    /// or was dropped.
    fn end(read: (usize, usize)) {
        let mut r = reads();
        let i = r.iter().position(|&x| x == read).expect("a read in flight");
        r.remove(i);
    }

    extern "system" fn no_lock(_: usize) {}

    /// An arena of `pages` pages, its allocator state, and a stand-in for
    /// the title's lock and counters.
    struct Arena {
        base: usize,
        st: Option<State>,
        t: Locked,
    }

    impl Arena {
        fn new(pages: u32) -> Arena {
            use windows_sys::Win32::System::Memory::{MEM_RESERVE, PAGE_NOACCESS, VirtualAlloc};
            // Whoever comes first installs the question; the reads above answer it.
            let _ = IN_FLIGHT.get_or_init(|| in_flight);
            // SAFETY: a reservation of our own, released in `drop`.
            let base = unsafe { VirtualAlloc(std::ptr::null(), pages as usize * PAGE, MEM_RESERVE, PAGE_NOACCESS) } as usize;
            assert_ne!(base, 0);
            // used, budget, starved, peak.
            let counters: &'static mut [u64; 4] = Box::leak(Box::new([0, 1 << 40, 0, 0]));
            let at = |i: usize| &counters[i] as *const u64 as usize;
            let title = Box::leak(Box::new(Title {
                lock: 0,
                lock_fn: no_lock as extern "system" fn(usize) as usize,
                unlock_fn: no_lock as extern "system" fn(usize) as usize,
                used: at(0),
                budget: at(1),
                starved: at(2),
                peak: at(3),
                categories: 0,
            }));
            Arena { base, st: Some(State::new(base, pages)), t: Locked(title) }
        }

        fn st(&mut self) -> &mut State {
            self.st.as_mut().unwrap()
        }

        /// A new map's hand-out of `n` slots of the CPU's.
        fn slots(&mut self, n: u32) -> usize {
            let st = self.st.as_mut().unwrap();
            st.slots_asked = [false; 2];
            match st.slots_with_cap(&self.t, n, false, WARM_CAP_NORMAL, false, false) {
                AllocOutcome::Addr { addr, .. } => addr,
                other => panic!("{n} slots refused: {other:?}"),
            }
        }

        /// The title's release of `n` slots at `at`.
        fn unslot(&mut self, at: usize, n: u32) {
            let st = self.st.as_mut().unwrap();
            assert!(st.unslot_with_cap(&self.t, at, n, "a test's release", WARM_CAP_NORMAL, true, None).is_some());
        }

        fn resting(&mut self, page: u32) -> u16 {
            self.st().small.get(&page).map_or(0, |s| s.resting)
        }
    }

    impl Drop for Arena {
        fn drop(&mut self) {
            use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
            drop(self.st.take());
            // SAFETY: the reservation made in `new`, which nothing uses now.
            unsafe { VirtualFree(self.base as *mut _, 0, MEM_RELEASE) };
        }
    }

    #[test]
    fn a_slot_under_a_read_is_skipped_then_handed_out_again_once_the_read_ends() {
        let mut a = Arena::new(2);
        let first = a.slots(1);
        let neighbour = a.slots(1);
        assert_eq!((first, neighbour), (a.base, a.base + SLOT));
        let read = (first + 100, 200);
        reads().push(read);
        a.unslot(first, 1);
        assert_eq!(a.resting(0), 0b1);
        assert_eq!(a.st().resting_small, [0]);
        // The rest of the page is free; the resting slot is not.
        let rest = a.slots(14);
        assert_eq!(rest, a.base + 2 * SLOT);
        // Page 0 is full while the read lasts: the next slot takes page 1.
        let elsewhere = a.slots(1);
        assert_eq!(elsewhere, a.base + PAGE);
        a.unslot(elsewhere, 1);
        end(read);
        // Now the class asks again, and the slot is the first fit.
        assert_eq!(a.slots(1), first);
        assert_eq!(a.resting(0), 0);
        assert!(a.st().resting_small.is_empty());
        for (at, n) in [(first, 1), (neighbour, 1), (rest, 14)] {
            a.unslot(at, n);
        }
        assert!(a.st().small.is_empty());
        assert_eq!(a.t.used(), 0);
    }

    #[test]
    fn slots_a_refused_map_hands_back_never_rest() {
        let mut a = Arena::new(1);
        let first = a.slots(1);
        let _neighbour = a.slots(1);
        let read = (first, SLOT);
        reads().push(read);
        let st = a.st.as_mut().unwrap();
        assert!(st.unslot_with_cap(&a.t, first, 1, "a refused map's hand-out back", WARM_CAP_NORMAL, false, None).is_some());
        assert_eq!(a.resting(0), 0);
        assert_eq!(a.slots(1), first);
        end(read);
    }

    #[test]
    fn the_last_owner_hands_the_page_to_the_whole_page_rest_and_a_close_keeps_it_out() {
        for close in [false, true] {
            let mut a = Arena::new(2);
            let first = a.slots(1);
            let neighbour = a.slots(1);
            let read = (first, SLOT);
            reads().push(read);
            a.unslot(first, 1);
            assert_eq!(a.resting(0), 0b1);
            if close {
                // The arena closes with the neighbour alive and the read on:
                // the page is kept out of an arena opened over it.
                let base = a.base;
                drop(a.st.take());
                let retired = RETIRED_PAGES.lock().unwrap_or_else(|e| e.into_inner()).remove(&base);
                assert!(retired, "a page a read still writes is retired at the close");
                end(read);
                continue;
            }
            // The neighbour goes: no owner is left, so the page leaves the
            // small pages and rests whole while the read writes it.
            a.unslot(neighbour, 1);
            assert!(a.st().small.is_empty());
            assert!(a.st().resting_small.is_empty());
            assert!(a.st().resting.iter().any(|&(page, _, _)| page == 0));
            assert_eq!(a.slots(16), a.base + PAGE);
            end(read);
            a.unslot(a.base + PAGE, 16);
            // The read over, both pages are free again.
            let mut both = [a.slots(16), a.slots(16)];
            both.sort_unstable();
            assert_eq!(both, [a.base, a.base + PAGE]);
            assert!(a.st().resting.is_empty());
            a.unslot(both[0], 16);
            a.unslot(both[1], 16);
            assert_eq!(a.t.used(), 0);
        }
        // A close with the read already over retires nothing.
        let mut a = Arena::new(1);
        let first = a.slots(1);
        let _neighbour = a.slots(1);
        let read = (first, SLOT);
        reads().push(read);
        a.unslot(first, 1);
        end(read);
        let base = a.base;
        drop(a.st.take());
        assert!(!RETIRED_PAGES.lock().unwrap_or_else(|e| e.into_inner()).contains(&base));
    }

    #[test]
    fn reads_that_end_or_are_dropped_never_leak_a_slot() {
        let mut a = Arena::new(2);
        let keep = a.slots(1);
        assert_eq!(keep, a.base);
        let before = FRAME[RESTED_SLOTS].load(Relaxed);
        for i in 0..64 {
            let at = a.slots(15);
            assert_eq!(at, a.base + SLOT, "round {i}");
            let read = (at + (i % 15) * SLOT, SLOT);
            reads().push(read);
            a.unslot(at, 15);
            assert_eq!(a.resting(0), 2 << (i % 15));
            // While the read lasts, 15 slots in a row are only on another page.
            let other = a.slots(15);
            assert_eq!(other, a.base + PAGE);
            a.unslot(other, 15);
            end(read);
        }
        assert!(FRAME[RESTED_SLOTS].load(Relaxed) >= before + 64);
        let at = a.slots(15);
        assert_eq!(at, a.base + SLOT);
        assert!(a.st().resting_small.is_empty());
        a.unslot(at, 15);
        a.unslot(keep, 1);
        assert!(a.st().small.is_empty());
        assert_eq!(a.t.used(), 0);
    }

    #[test]
    fn written_slots_asks_one_slot_at_a_time_only_where_a_read_meets_the_span() {
        let a = Arena::new(1);
        let st = a.st.as_ref().unwrap();
        assert_eq!(st.written_slots(0, 0b1111), 0);
        let one = (a.base + 2 * SLOT + 5, 1);
        reads().push(one);
        assert_eq!(st.written_slots(0, 0b1111), 0b0100);
        // A gap slot under the read is not one of the mask's.
        assert_eq!(st.written_slots(0, 0b1011), 0);
        assert_eq!(st.written_slots(0, 0b0100), 0b0100);
        end(one);
    }
}
