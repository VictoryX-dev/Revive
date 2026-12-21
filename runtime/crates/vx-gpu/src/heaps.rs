//! Host buffers cut from heaps of ours, for the buffers a frame makes and
//! lets go.
//!
//! A committed buffer is an allocation of the graphics kernel's on
//! Microsoft's runtime (`crate::made`): made and freed every frame by the
//! hundred, they keep the card at paging work. A placed buffer is a piece of
//! a heap that stays: making one maps nothing, and letting it go gives its
//! piece back for the next. vkd3d-proton cuts its buffers so by itself.
//!
//! A piece is whole multiples of 64 KiB, the alignment D3D12 places a
//! buffer on; it is given back when the host destroys the buffer, by a
//! private-data object of the buffer's that the host releases then (as
//! `crate::host`'s `Gone`). The layer lets a buffer go only once the
//! submissions that name it have finished (`crate::host::retire`, a list's
//! reset), so a piece is never taken again while the card may use it.
//!
//! What a piece holds when it is taken again is what the buffer before it
//! held: a committed buffer starts zeroed, a placed one does not. So only
//! buffers whose taker writes every byte it reads later are cut here: upload
//! memory the CPU fills, read-back buffers a copy fills, ray tracing's
//! structures, scratch, decoded inputs, instance arrays and compacted sizes
//! (zeroed by their maker), and a list's indirect arguments. Host copies of
//! title memory, which are read where nothing was written, stay committed
//! (the fed graphics heap's is placed over a heap of its own, new and
//! zeroed: `Host::uav_buffer_in_heap`).
//!
//! A piece may also be taken with no buffer in it ([`Tiles`]): the memory
//! that tiles of a reserved buffer are mapped to, ray tracing's structure
//! memory and positions' pool (`crate::sparse`), whose takers write every
//! byte before it is read too.
//!
//! **Heaps go back.** A piece is taken from the fullest heap that has room
//! for it, so that pieces gather in few heaps and the others empty. A heap
//! with every piece free is released, but for one spare of each kind kept
//! empty for the next buffers: made and let go every frame, they would
//! otherwise make and release a heap at the boundary, also while the card's
//! use is past the layer's target, where it stays on a small card. So
//! memory the reserved buffers give back is the card's again, but for one
//! heap. A heap's number stays its own while it lives (pieces name it); a released
//! one's number is taken by the next heap made. Releasing is safe once every
//! piece is free: a buffer's piece is given back when the host destroys the
//! buffer, and a [`Tiles`] only once no tile is mapped to it and no
//! submission may use it.
//!
//! **The lock.** `POOLS` protects the table of heaps and their free pieces.
//! The driver call that makes a heap is made with no lock held; the heap is
//! installed under the lock afterwards, its number looked for again there
//! ([`take`]). A heap is released after the lock is let go ([`put_back`]).

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// A heap's size, and the largest buffer cut from one (larger ones are
/// committed, as before).
const HEAP: u64 = 128 << 20;
const MOST: u64 = 32 << 20;
/// A heap's size on a card with under [`SMALL_CARD`] of its own memory.
/// (LarpCity PR #5691.)
const SMALL_CARD_HEAP: u64 = 64 << 20;
const SMALL_CARD: u64 = 10 << 30;
/// Size of a card heap dedicated to fixed ray-tracing tiles (`BLOCK_CHUNK`
/// 64 KiB and `POOL_CHUNK` 1 MiB), keeping them out of the 128 MiB general
/// buffer heaps (LarpCity PR #5692).
const FIXED_TILE_HEAP: u64 = 4 << 20;
/// Size of a card heap dedicated to ray-tracing BLAS slabs (`2 MiB` / `4 MiB`),
/// preventing car-spawning bursts from pinning 128 MiB general buffer heaps.
const RT_SLAB_HEAP: u64 = 16 << 20;
/// What a buffer is placed on (`D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT`).
const STEP: u64 = 64 << 10;

/// The heap size for a card of `dedicated` bytes of its own memory (0: unknown).
fn heap_size_for(dedicated: u64) -> u64 {
    if dedicated != 0 && dedicated < SMALL_CARD { SMALL_CARD_HEAP } else { HEAP }
}

/// The general card heap size for this run, latched once the host exists.
fn heap_size() -> u64 {
    static SIZE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    if let Some(&size) = SIZE.get() {
        return size;
    }
    let Some(host) = crate::host::host() else { return HEAP };
    *SIZE.get_or_init(|| heap_size_for(host.adapter_memory()))
}

/// Whether streamed geometry's tile heaps are sized for a tight card: by the
/// live budget (`crate::cardmem::tight_budget`), else by physical memory before
/// DXGI reports figures (`vodka-rdna 802c39c0`).
pub(crate) fn geometry_tight() -> bool {
    if crate::cardmem::figures().is_some() {
        crate::cardmem::tight_budget()
    } else {
        heap_size() <= SMALL_CARD_HEAP
    }
}

/// A geometry tile heap holds 4 chunks on a tight card (8 MiB of 2 MiB chunks),
/// else 8 (32 MiB of 4 MiB chunks).
fn geometry_heap_size(chunk: u64, tight: bool) -> u64 {
    chunk * if tight { 4 } else { 8 }
}

fn heap_size_of_with(kind: Kind, card_size: impl FnOnce() -> u64, geometry: impl FnOnce() -> (u64, bool)) -> u64 {
    match kind {
        Kind::CardTilesFixed => FIXED_TILE_HEAP,
        Kind::CardGeometryTiles => {
            let (chunk, tight) = geometry();
            geometry_heap_size(chunk, tight)
        }
        Kind::CardRtSlabs => RT_SLAB_HEAP,
        Kind::Card => card_size(),
        Kind::Upload | Kind::ReadBack | Kind::Shared => HEAP,
    }
}

/// The size of a new heap of `kind`.
fn heap_size_of(kind: Kind) -> u64 {
    heap_size_of_with(kind, heap_size, crate::pieces::geometry_sizing)
}
/// Empty `Kind::Upload` heaps (PC system RAM) kept warm across consecutive
/// texture-streaming bursts so 128 MiB `ID3D12Heap`s are not destroyed and
/// recreated between waves. Spares beyond the permanent 1 are released after
/// [`UPLOAD_IDLE_RELEASE`] of inactivity.
const UPLOAD_BURST_SPARES: usize = 3;
/// [`UPLOAD_BURST_SPARES`] on a UMA host, where a warm heap is system memory
/// (ported from neon-agi/tequila `3b383a4`, GPL-3.0-or-later).
const UPLOAD_BURST_SPARES_UMA: usize = 1;

/// The warm upload spares on a UMA host or not.
fn upload_burst_spares(uma: bool) -> usize {
    if uma { UPLOAD_BURST_SPARES_UMA } else { UPLOAD_BURST_SPARES }
}
const UPLOAD_IDLE_RELEASE: Duration = Duration::from_secs(5);

/// Where a buffer's memory is and how it is reached.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Kind {
    /// The card's memory; shaders may write it.
    Card = 0,
    /// Upload memory, mapped for writing.
    Upload = 1,
    /// Read-back memory.
    ReadBack = 2,
    /// System memory the CPU maps (write-back) and shaders read and write
    /// (`Host::shared_buffer`'s).
    Shared = 3,
    /// Card memory for [`Tiles`] of chunks that never move: ray tracing's
    /// structures and positions' pool (`crate::sparse`), in [`FIXED_TILE_HEAP`]
    /// heaps apart from general frame buffers (LarpCity #5692).
    CardTilesFixed = 4,
    /// Card memory for [`Tiles`] of streamed geometry's chunks
    /// (`crate::pieces`), in heaps of a few chunks of their own (`vodka-rdna 802c39c0`).
    CardGeometryTiles = 5,
    /// Card memory for ray-tracing BLAS slab buffers (`crate::rt`), segregated
    /// in [`RT_SLAB_HEAP`] heaps so short-lived vehicle/prop BLASes never pin
    /// 128 MiB general frame heaps.
    CardRtSlabs = 6,
}

/// How many [`Kind`]s there are.
const KINDS: usize = 7;
/// The kinds whose heaps live in the card's own memory.
const CARD_KINDS: [Kind; 4] = [Kind::Card, Kind::CardTilesFixed, Kind::CardGeometryTiles, Kind::CardRtSlabs];

fn is_card_kind(kind: usize) -> bool {
    kind == Kind::Card as usize
        || kind == Kind::CardTilesFixed as usize
        || kind == Kind::CardGeometryTiles as usize
        || kind == Kind::CardRtSlabs as usize
}

impl Kind {
    /// Where its heaps lie, for `crate::hostmem`.
    fn place(self) -> crate::hostmem::Place {
        if is_card_kind(self as usize) { crate::hostmem::Place::Card } else { crate::hostmem::Place::Pc }
    }
}

struct Heap<H = ID3D12Heap> {
    heap: H,
    /// Total bytes of this heap (`HEAP`, `SMALL_CARD_HEAP`, `FIXED_TILE_HEAP`, or geometry heap size).
    size: u64,
    /// Free pieces: offset to length, none touching another.
    free: BTreeMap<u64, u64>,
    /// Their bytes.
    free_bytes: u64,
    /// When this heap became completely empty (`Kind::Upload` burst retention).
    idle_since: Option<Instant>,
}

impl<H> Heap<H> {
    fn first_fit_aligned(&self, len: u64, align: u64) -> Option<(u64, u64)> {
        if self.free_bytes < len {
            return None;
        }
        self.free
            .iter()
            .find(|&(&start, &n)| {
                let aligned = start.next_multiple_of(align);
                aligned.checked_add(len).is_some_and(|end| end <= start + n)
            })
            .map(|(&start, &n)| (start, n))
    }

    fn cut_aligned(&mut self, start: u64, n: u64, len: u64, align: u64) -> u64 {
        let at = start.next_multiple_of(align);
        let end = start + n;
        self.free.remove(&start);
        if at > start {
            self.free.insert(start, at - start);
        }
        if at + len < end {
            self.free.insert(at + len, end - (at + len));
        }
        self.free_bytes -= len;
        self.idle_since = None;
        at
    }

    fn give_back(&mut self, mut at: u64, mut len: u64) {
        self.free_bytes += len;
        if let Some((&before, &n)) = self.free.range(..at).next_back()
            && before + n == at
        {
            self.free.remove(&before);
            at = before;
            len += n;
        }
        if let Some(&n) = self.free.get(&(at + len)) {
            self.free.remove(&(at + len));
            len += n;
        }
        self.free.insert(at, len);
    }

    fn empty(&self) -> bool {
        self.free_bytes == self.size
    }
}

#[derive(Default)]
struct Pool {
    /// By number; `None`: released, the number free for the next heap made.
    heaps: Vec<Option<Heap>>,
    /// Said once: no more heaps of this kind can be made.
    refused: bool,
}
// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Pool {}

/// Per-kind sharded heap pools (`skuza-oss/vodka` `24c529a`, GPL-3.0-or-later):
/// each pool locks independently so upload or tile churn never blocks general
/// card-heap placement.
static POOLS: [Mutex<Pool>; KINDS] = [
    Mutex::new(Pool { heaps: Vec::new(), refused: false }),
    Mutex::new(Pool { heaps: Vec::new(), refused: false }),
    Mutex::new(Pool { heaps: Vec::new(), refused: false }),
    Mutex::new(Pool { heaps: Vec::new(), refused: false }),
    Mutex::new(Pool { heaps: Vec::new(), refused: false }),
    Mutex::new(Pool { heaps: Vec::new(), refused: false }),
    Mutex::new(Pool { heaps: Vec::new(), refused: false }),
];

/// Buffers placed, buffers given back, pieces lost (a buffer that took no
/// private data), heaps released.
static COUNT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn pool(kind: usize) -> parking_lot::MutexGuard<'static, Pool> {
    POOLS[kind].lock()
}

// Charge the entire deferred batch (including any heap currently being
// destroyed in the WDDM driver) so async teardown never holds more than
// 256 MiB of idle heaps in flight.
const MAX_DEFERRED_BYTES: u64 = 256 << 20;

struct DeferredBytes<'a> {
    pending: &'a AtomicU64,
    bytes: u64,
}

fn reserve_release(pending: &AtomicU64, bytes: u64, tight: bool, card: Option<crate::cardmem::Figures>) -> Option<DeferredBytes<'_>> {
    if tight || card.is_some_and(|f| f.budget != 0 && f.used >= f.target()) {
        return None;
    }
    pending
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
            used.checked_add(bytes).filter(|&total| total <= MAX_DEFERRED_BYTES)
        })
        .ok()?;
    Some(DeferredBytes { pending, bytes })
}

impl Drop for DeferredBytes<'_> {
    fn drop(&mut self) {
        self.pending.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

struct ReleaseBatch {
    heaps: Vec<(usize, Heap)>,
    _reservation: Option<DeferredBytes<'static>>,
}

impl Drop for ReleaseBatch {
    fn drop(&mut self) {
        for (kind, heap) in self.heaps.drain(..) {
            release_one(kind, heap);
        }
        // `_reservation` drops after every driver heap release completes.
    }
}

fn release_one(kind: usize, heap: Heap) {
    let place = if is_card_kind(kind) {
        crate::hostmem::Place::Card
    } else {
        crate::hostmem::Place::Pc
    };
    crate::hostmem::heap_of_pieces_gone(place, heap.size);
    COUNT[3].fetch_add(1, Ordering::Relaxed);
    drop(heap);
}

/// WDDM destruction of a large `ID3D12Heap` can stall a translator or render
/// thread for milliseconds. Hand releases off to a dedicated below-normal
/// worker thread (`vx-heap-release`) while memory headroom allows, dropping
/// synchronously off-lock under VRAM pressure or when deferred backlog reaches
/// [`MAX_DEFERRED_BYTES`] (ported from `skuza-oss/vodka` v0.7.3, GPL-3.0-or-later).
fn retire_heaps(kind: usize, released: Vec<Heap>) {
    use std::sync::{OnceLock, mpsc};
    if released.is_empty() {
        return;
    }
    const REAPER_QUEUE: usize = 8;
    static REAPER: OnceLock<Option<mpsc::SyncSender<ReleaseBatch>>> = OnceLock::new();
    static PENDING: AtomicU64 = AtomicU64::new(0);
    let bytes: u64 = released.iter().map(|h| h.size).sum();
    let reservation = reserve_release(&PENDING, bytes, crate::cardmem::tight(), crate::cardmem::figures());
    let heaps = released.into_iter().map(|h| (kind, h)).collect();
    let batch = ReleaseBatch { heaps, _reservation: reservation };
    if batch._reservation.is_none() {
        return;
    }
    let worker = REAPER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(REAPER_QUEUE);
        std::thread::Builder::new()
            .name("vx-heap-release".into())
            .spawn(move || {
                // SAFETY: lowers only this background reaper thread's priority so
                // WDDM heap destruction never preempts title or translator threads.
                unsafe {
                    use windows::Win32::System::Threading::{
                        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
                    };
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                }
                rx.into_iter().for_each(drop);
            })
            .ok()
            .map(|_| tx)
    });
    if let Some(tx) = worker {
        let _ = tx.try_send(batch);
    }
}

fn release_heaps(kind: usize, released: Vec<Heap>, defer: bool) {
    if released.is_empty() {
        return;
    }
    if defer {
        retire_heaps(kind, released);
    } else {
        for h in released {
            release_one(kind, h);
        }
    }
}

/// Returns the heap indices of excess empty `Kind::Upload` spares to release:
/// keeps up to [`UPLOAD_BURST_SPARES`] while active, drops any excess beyond
/// that immediately (oldest idle first), and drops extra spares beyond the
/// permanent 1 once idle for at least [`UPLOAD_IDLE_RELEASE`].
fn choose_upload_spares_to_release(mut empty: Vec<(usize, Instant)>, now: Instant, spares: usize) -> Vec<usize> {
    if empty.len() <= 1 {
        return Vec::new();
    }
    // Oldest idle heaps first so we release the stalest spares and keep the
    // most recently active ones warm.
    empty.sort_by_key(|&(_, since)| since);
    let mut to_release = Vec::new();
    let mut remaining = empty.len();
    for (i, since) in empty {
        if remaining <= 1 {
            break;
        }
        if remaining > spares || now.saturating_duration_since(since) >= UPLOAD_IDLE_RELEASE {
            to_release.push(i);
            remaining -= 1;
        }
    }
    to_release
}

/// Collects excess empty `Kind::Upload` heaps beyond [`UPLOAD_BURST_SPARES`]
/// immediately, and any extra spares beyond 1 that have been idle for at least
/// [`UPLOAD_IDLE_RELEASE`].
fn collect_expired_upload_spares(pool: &mut Pool, now: Instant) -> Vec<Heap> {
    let empty: Vec<(usize, Instant)> = pool
        .heaps
        .iter()
        .enumerate()
        .filter_map(|(i, h)| {
            let h = h.as_ref()?;
            h.empty().then(|| (i, h.idle_since.unwrap_or(now)))
        })
        .collect();
    choose_upload_spares_to_release(empty, now, upload_burst_spares(crate::host::uma_opt()))
        .into_iter()
        .filter_map(|i| pool.heaps[i].take())
        .collect()
}

/// A piece of `len` bytes of a heap of `kind`: the heap, its number and the
/// offset. Taken from the fullest heap with a free piece that long (module
/// comment, "Heaps go back"), first fit within it; a heap is made when none
/// has room.
///
/// `POOLS` protects the table only: the heap is made with no lock held, so
/// that a creation (a driver call of 128 MiB) never holds up the buffers the
/// host gives back ([`put_back`]) or another take that finds room. The made
/// heap is then installed under the lock, in a free number looked for again
/// (one may have been released meanwhile), with its first piece cut from it.
/// A heap is in `POOLS` only once installed, so nothing cuts from it or
/// releases it before. Two takes short of room at once make a heap each; one
/// that empties goes by the rule for empty heaps, as any other.
#[track_caller]
fn take(device: &ID3D12Device, kind: Kind, len: u64) -> Option<(ID3D12Heap, usize, u64)> {
    take_aligned(device, kind, len, STEP)
}

#[track_caller]
fn take_aligned(device: &ID3D12Device, kind: Kind, len: u64, align: u64) -> Option<(ID3D12Heap, usize, u64)> {
    let mut expired = Vec::new();
    let hit = {
        let mut pool = pool(kind as usize);
        let fullest = pool
            .heaps
            .iter()
            .enumerate()
            .filter_map(|(i, h)| {
                let h = h.as_ref()?;
                let (start, n) = h.first_fit_aligned(len, align)?;
                Some((h.free_bytes, i, start, n))
            })
            .min_by_key(|&(free, ..)| free);
        if let Some((_, i, start, n)) = fullest
            && let Some(h) = pool.heaps[i].as_mut()
        {
            let at = h.cut_aligned(start, n, len, align);
            let result = (h.heap.clone(), i, at);
            if kind == Kind::Upload {
                expired = collect_expired_upload_spares(&mut pool, Instant::now());
            }
            Some(result)
        } else if pool.refused {
            return None;
        } else {
            None
        }
    };
    release_heaps(kind as usize, expired, true);
    if let Some(hit) = hit {
        return Some(hit);
    }
    let size = heap_size_of(kind);
    if len > size {
        return None;
    }
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: size,
        Properties: match kind {
            Kind::Card | Kind::CardTilesFixed | Kind::CardGeometryTiles | Kind::CardRtSlabs => {
                D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }
            }
            Kind::Upload => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() },
            Kind::ReadBack => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
            Kind::Shared => D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            },
        },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation.
    let made = unsafe { device.CreateHeap(&desc, &mut heap) };
    let Some(heap) = made.ok().and(heap) else {
        let mut pool = pool(kind as usize);
        if !pool.refused {
            pool.refused = true;
            tracing::warn!(kind = kind as usize, "no heap for placed buffers: buffers of this kind are committed from now on");
        }
        return None;
    };
    crate::made::at("heap of placed buffers", size);
    crate::hostmem::heap_of_pieces(kind.place(), size);
    // Keep sparse tile heaps at WDDM default NORMAL so hot render targets and
    // general card heaps are never paged out before cold tiles (VODKA #4997).
    match kind {
        Kind::Card => crate::residency::set_heap(device, &heap, crate::residency::Priority::Critical),
        Kind::CardRtSlabs => crate::residency::set_heap(device, &heap, crate::residency::Priority::Elevated),
        Kind::CardTilesFixed | Kind::CardGeometryTiles => {}
        Kind::Upload | Kind::ReadBack | Kind::Shared => {
            crate::residency::set_heap(device, &heap, crate::residency::Priority::Low);
        }
    }
    crate::host::name(&heap, || "a heap of placed buffers".into());
    let mut free = BTreeMap::new();
    if size > len {
        free.insert(len, size - len);
    }
    let made = Heap { heap: heap.clone(), size, free, free_bytes: size - len, idle_since: None };
    let mut pool = pool(kind as usize);
    let number = match pool.heaps.iter().position(Option::is_none) {
        Some(i) => {
            pool.heaps[i] = Some(made);
            i
        }
        None => {
            pool.heaps.push(Some(made));
            pool.heaps.len() - 1
        }
    };
    Some((heap, number, 0))
}

/// Gives a placed buffer's piece back ([`put_back`]), counted.
fn give(kind: usize, heap: usize, at: u64, len: u64) {
    put_back(kind, heap, at, len);
    COUNT[1].fetch_add(1, Ordering::Relaxed);
}

/// A piece free again: joined with the free pieces beside it. A heap it
/// leaves empty is released unless it is its kind's spare (module comment,
/// "Heaps go back").
fn put_back(kind: usize, heap: usize, at: u64, len: u64) {
    let released = {
        let mut pool = pool(kind);
        let Some(Some(h)) = pool.heaps.get_mut(heap) else { return };
        h.give_back(at, len);
        if kind == Kind::Upload as usize {
            let now = Instant::now();
            if h.empty() {
                h.idle_since = Some(now);
            }
            collect_expired_upload_spares(&mut pool, now)
        } else {
            let keep_one = !is_card_kind(kind) || !crate::cardmem::tight();
            let other_empty = || pool.heaps.iter().enumerate().any(|(i, h)| i != heap && h.as_ref().is_some_and(Heap::empty));
            if pool.heaps[heap].as_ref().is_some_and(Heap::empty) && (!keep_one || other_empty()) {
                pool.heaps[heap].take().into_iter().collect()
            } else {
                Vec::new()
            }
        }
    };
    // Dropped outside the lock: defer large WDDM heap destruction onto
    // `vx-heap-release` when headroom allows (falls back synchronously under
    // VRAM pressure or when deferred backlog exceeds 256 MiB).
    release_heaps(kind, released, true);
}

/// Releases any idle empty card spare heaps (`Card`, `CardTilesFixed`,
/// `CardGeometryTiles`) when VRAM usage is near or over the system's budget target.
pub(crate) fn trim_card_spares() {
    if !crate::cardmem::tight() {
        return;
    }
    for kind in CARD_KINDS {
        let released = {
            let mut pool = pool(kind as usize);
            let mut out = Vec::new();
            for slot in &mut pool.heaps {
                if slot.as_ref().is_some_and(Heap::empty)
                    && let Some(h) = slot.take()
                {
                    out.push(h);
                }
            }
            out
        };
        release_heaps(kind as usize, released, false);
    }
}

/// The piece a placed buffer lies in, given back when the host destroys the
/// buffer: private data of the buffer, a minimal COM object (its first
/// field the table of `IUnknown`'s three methods). Its bytes are counted in
/// `pool` (`crate::hostmem`) while it is taken.
#[repr(C)]
struct Piece {
    methods: &'static Methods,
    refs: AtomicU32,
    pool: crate::hostmem::Pool,
    kind: Kind,
    heap: usize,
    at: u64,
    len: u64,
}

#[repr(C)]
struct Methods {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

static METHODS: Methods = Methods { query: Piece::query, add_ref: Piece::add_ref, release: Piece::release };

/// The key of a [`Piece`] in a buffer's private data.
const KEY: GUID = GUID::from_u128(0x8f3a_2c51_6d0b_4e7a_9c14_5b2e_71d8_a6f3);

impl Piece {
    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        // SAFETY: the caller's pointers; `this` is a live `Piece`.
        unsafe {
            if !iid.is_null() && *iid == IUnknown::IID {
                Piece::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        unsafe { &*this.cast::<Piece>() }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        let left = unsafe { &*this.cast::<Piece>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            // SAFETY: the last reference: made by `Box::into_raw` in `buffer`.
            let piece = unsafe { Box::from_raw(this.cast::<Piece>()) };
            crate::hostmem::piece_back(piece.pool, piece.kind.place(), piece.len);
            give(piece.kind as usize, piece.heap, piece.at, piece.len);
        }
        left
    }
}

/// A buffer of `size` bytes of `kind` for `pool`, placed in a heap of ours,
/// starting in `state` with `flags`; `None` where it is too large for one
/// or no heap can be made (the caller makes a committed one, as before).
/// Its bytes are not zeroed.
#[track_caller]
pub(crate) fn buffer(
    device: &ID3D12Device,
    kind: Kind,
    pool: crate::hostmem::Pool,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
) -> Option<ID3D12Resource> {
    // Restrict D3D12 Tight Alignment to non-RTAS default-heap (`Kind::Card`)
    // buffers and query `GetResourceAllocationInfo` per resource so RTAS
    // alignment (256 B) and CPU-mapped upload/readback/write-back page
    // isolation are never violated across AMD or NVIDIA drivers.
    let allow_tight = matches!(kind, Kind::Card)
        && state != D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE;
    let tight = allow_tight.then(|| crate::texheap::tight_buffer_align(device)).flatten();
    let mut desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: if tight.is_some() {
            flags | crate::texheap::D3D12_RESOURCE_FLAG_USE_TIGHT_ALIGNMENT
        } else {
            flags
        },
        ..Default::default()
    };
    let (align, len) = if let Some(min_align) = tight {
        // SAFETY: plain device query for a valid buffer description.
        let info = unsafe { device.GetResourceAllocationInfo(0, &[desc]) };
        if info.SizeInBytes != u64::MAX && info.Alignment > 0 && info.Alignment <= STEP {
            let align = info.Alignment.max(min_align);
            let len = info.SizeInBytes.max(size.max(1)).next_multiple_of(align);
            (align, len)
        } else {
            desc.Flags = flags;
            (STEP, size.max(1).next_multiple_of(STEP))
        }
    } else {
        (STEP, size.max(1).next_multiple_of(STEP))
    };
    if len > MOST {
        return None;
    }
    let (heap, number, at) = take_aligned(device, kind, len, align)?;
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a heap of ours and a piece of it nothing else lies in.
    let placed = unsafe { device.CreatePlacedResource(&heap, at, &desc, state, None, &mut made) };
    let Some(buffer) = placed.as_ref().ok().and(made) else {
        give(kind as usize, number, at, len);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                error = ?placed.err(),
                size,
                kind = kind as usize,
                "a buffer could not be placed in a heap of ours: committed instead (said once)"
            );
        });
        return None;
    };
    let piece = Box::into_raw(Box::new(Piece {
        methods: &METHODS,
        refs: AtomicU32::new(1),
        pool,
        kind,
        heap: number,
        at,
        len,
    }));
    // SAFETY: a COM object of ours, its first field its method table; the
    // `IUnknown` made here owns the reference it was made with.
    let unknown = unsafe { IUnknown::from_raw(piece.cast()) };
    // SAFETY: a plain call on a live buffer; the host takes a reference of
    // its own, and releases it when it destroys the buffer.
    if unsafe { buffer.SetPrivateDataInterface(&KEY, &unknown) }.is_err() {
        // The piece is given back when `unknown` goes, right here: keep it
        // out of the heap instead, so that nothing else is placed in it
        // while this buffer lives.
        std::mem::forget(unknown);
        COUNT[2].fetch_add(1, Ordering::Relaxed);
    }
    // Counted while taken; a lost piece stays counted, as it stays taken.
    crate::hostmem::piece(pool, kind.place(), len);
    COUNT[0].fetch_add(1, Ordering::Relaxed);
    Some(buffer)
}

/// A piece of a heap of ours with no buffer placed in it: memory that tiles of a reserved
/// resource are mapped to (`crate::sparse`). Counted in its pool (`crate::hostmem`) while it is
/// held, and given back when it is dropped: its holder drops it only once no tile is mapped to
/// it and no submission that may use it is running, so a piece is never another buffer's while
/// the card may reach it through a mapping.
/// A piece that was one buffer's is another's only in a later submission: D3D12 needs no
/// aliasing barrier there ("the synchronization definition of ExecuteCommandLists is equivalent
/// to an aliasing barrier", `CreatePlacedResource`), and a buffer needs no initialization.
pub(crate) struct Tiles {
    heap: ID3D12Heap,
    number: usize,
    at: u64,
    len: u64,
    kind: Kind,
    pool: crate::hostmem::Pool,
}

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Tiles {}
// SAFETY: as above.
unsafe impl Sync for Tiles {}

impl Tiles {
    /// The heap it lies in.
    pub(crate) fn heap(&self) -> &ID3D12Heap {
        &self.heap
    }

    /// Its offset in the heap, in bytes (on 64 KiB, a tile's size).
    pub(crate) fn at(&self) -> u64 {
        self.at
    }
}

impl Drop for Tiles {
    fn drop(&mut self) {
        crate::hostmem::piece_back(self.pool, self.kind.place(), self.len);
        put_back(self.kind as usize, self.number, self.at, self.len);
    }
}

/// A piece of `len` bytes (whole 64 KiB tiles, at most the largest piece a buffer is cut from)
/// of a heap of `kind` for `pool`, with no buffer in it; `None` where it is larger or no heap
/// has room and none can be made.
pub(crate) fn tiles(device: &ID3D12Device, kind: Kind, pool: crate::hostmem::Pool, len: u64) -> Option<Tiles> {
    if len == 0 || !len.is_multiple_of(STEP) || len > MOST || len > heap_size_of(kind) {
        return None;
    }
    let (heap, number, at) = take(device, kind, len)?;
    crate::hostmem::piece(pool, kind.place(), len);
    Some(Tiles { heap, number, at, len, kind, pool })
}

/// For the line of `crate::made`: buffers placed and given back since the
/// start, pieces lost, heaps held, heaps released since the start.
pub(crate) fn counts() -> [u64; 5] {
    let heaps = POOLS.iter().map(|p| p.lock().heaps.iter().flatten().count() as u64).sum();
    [
        COUNT[0].load(Ordering::Relaxed),
        COUNT[1].load(Ordering::Relaxed),
        COUNT[2].load(Ordering::Relaxed),
        heaps,
        COUNT[3].load(Ordering::Relaxed),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upload_spares_retained_during_burst_and_trimmed_after_idle() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(1);
        let t2 = t0 + Duration::from_secs(2);
        let t3 = t0 + Duration::from_secs(3);

        // Up to UPLOAD_BURST_SPARES (3) recent empties stay warm.
        assert!(choose_upload_spares_to_release(vec![(0, t0), (1, t1), (2, t2)], t2, UPLOAD_BURST_SPARES).is_empty());

        // A 4th empty immediately trims the oldest idle spare (index 0).
        assert_eq!(choose_upload_spares_to_release(vec![(2, t2), (0, t0), (3, t3), (1, t1)], t3, UPLOAD_BURST_SPARES), vec![0]);

        // After UPLOAD_IDLE_RELEASE, extra spares are released, keeping 1 permanent spare (the newest).
        let later = t2 + UPLOAD_IDLE_RELEASE;
        assert_eq!(choose_upload_spares_to_release(vec![(0, t0), (1, t1), (2, t2)], later, UPLOAD_BURST_SPARES), vec![0, 1]);

        // A single empty spare is never released even after long idle.
        assert!(choose_upload_spares_to_release(vec![(2, t2)], later + Duration::from_secs(60), UPLOAD_BURST_SPARES).is_empty());
    }

    #[test]
    fn deferred_release_charges_batches_through_destruction_and_never_exceeds_256_mib() {
        let pending = AtomicU64::new(0);
        let first = reserve_release(&pending, HEAP, false, None).unwrap();
        let second = reserve_release(&pending, HEAP, false, None).unwrap();
        assert_eq!(pending.load(Ordering::Relaxed), 256 << 20);
        assert!(reserve_release(&pending, STEP, false, None).is_none());
        assert!(reserve_release(&pending, u64::MAX, false, None).is_none());
        drop(first);
        assert_eq!(pending.load(Ordering::Relaxed), HEAP);
        drop(second);
        assert!(reserve_release(&pending, 3 * HEAP, false, None).is_none());
        assert_eq!(pending.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn deferred_release_bypasses_card_memory_pressure() {
        use crate::cardmem::Figures;
        let pending = AtomicU64::new(0);
        let f = Figures { budget: 8 << 30, system: 12 << 30, used: 0 };
        assert!(reserve_release(&pending, HEAP, false, Some(Figures { used: f.target() - 1, ..f })).is_some());
        assert!(reserve_release(&pending, HEAP, true, Some(Figures { used: 0, ..f })).is_none());
        for used in [f.target(), f.budget, f.budget + 1] {
            assert!(reserve_release(&pending, HEAP, false, Some(Figures { used, ..f })).is_none());
        }
        assert_eq!(pending.load(Ordering::Relaxed), 0);
    }

    #[test]
    #[ignore = "D3D12 RX 9070 XT benchmark: 128 MiB ID3D12Heap sync drop vs async retire_heaps"]
    fn bench_heap_release_sync_vs_async() {
        let Some(host) = crate::host::host() else {
            eprintln!("heap release benchmark skipped (no D3D12 host)");
            return;
        };
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: HEAP,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let make_heap = || {
            let mut h: Option<ID3D12Heap> = None;
            // SAFETY: valid 128 MiB upload heap description on live host device.
            unsafe { host.device.CreateHeap(&desc, &mut h) }.unwrap();
            let heap = h.unwrap();
            crate::hostmem::heap_of_pieces(Kind::Upload.place(), HEAP);
            Heap { heap, size: HEAP, free: BTreeMap::new(), free_bytes: HEAP, idle_since: None }
        };

        const TRIALS: usize = 6;
        let mut sync_us = Vec::with_capacity(TRIALS);
        let mut async_us = Vec::with_capacity(TRIALS);
        for _ in 0..TRIALS {
            let h_sync = make_heap();
            let t0 = Instant::now();
            release_heaps(Kind::Upload as usize, vec![h_sync], false);
            sync_us.push(t0.elapsed().as_secs_f64() * 1e6);

            let h_async = make_heap();
            let t1 = Instant::now();
            release_heaps(Kind::Upload as usize, vec![h_async], true);
            async_us.push(t1.elapsed().as_secs_f64() * 1e6);
            // Allow background reaper to finish before next trial so PENDING stays under 256 MiB.
            std::thread::sleep(Duration::from_millis(25));
        }
        sync_us.sort_by(f64::total_cmp);
        async_us.sort_by(f64::total_cmp);
        let sync_med = sync_us[sync_us.len() / 2];
        let async_med = async_us[async_us.len() / 2];
        eprintln!(
            "heaps 128 MiB Upload ID3D12Heap release (caller stall, median of {TRIALS}): sync drop={sync_med:.1} us vs async retire_heaps={async_med:.1} us, speedup={:.1}x",
            sync_med / async_med.max(0.01),
        );
    }
}

#[cfg(test)]
mod uma_size_tests {
    use super::*;

    #[test]
    fn fewer_warm_upload_spares_on_uma_only() {
        assert_eq!(upload_burst_spares(true), 1);
        assert_eq!(upload_burst_spares(false), 3);
        // With one warm spare, a second empty is released at once.
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(1);
        assert_eq!(choose_upload_spares_to_release(vec![(0, t0), (1, t1)], t1, upload_burst_spares(true)), vec![0]);
        assert!(choose_upload_spares_to_release(vec![(0, t0), (1, t1)], t1, upload_burst_spares(false)).is_empty());
    }

    #[test]
    fn kinds_lock_independently_and_pieces_coalesce_on_return() {
        // Holding Kind::Card must not block locking Kind::Upload / ReadBack / Shared.
        let _card = pool(Kind::Card as usize);
        let _upload = POOLS[Kind::Upload as usize].try_lock().expect("Upload pool locks independently of Card");
        let _readback = POOLS[Kind::ReadBack as usize].try_lock().expect("ReadBack pool locks independently of Card");
        let _shared = POOLS[Kind::Shared as usize].try_lock().expect("Shared pool locks independently of Card");
        drop((_shared, _readback, _upload, _card));

        // Verify aligned first-fit allocation + 3-way coalescing on return.
        let mut h = Heap {
            heap: (),
            size: HEAP,
            free: BTreeMap::from([(0, HEAP)]),
            free_bytes: HEAP,
            idle_since: None,
        };
        let (s1, n1) = h.first_fit_aligned(STEP, STEP).unwrap();
        let a1 = h.cut_aligned(s1, n1, STEP, STEP);
        assert_eq!(a1, 0);

        // Request 256 KiB alignment inside the remaining space.
        let align = 4 * STEP;
        let (s2, n2) = h.first_fit_aligned(2 * STEP, align).unwrap();
        let a2 = h.cut_aligned(s2, n2, 2 * STEP, align);
        assert_eq!(a2 % align, 0);
        assert_eq!(a2, align);

        let (s3, n3) = h.first_fit_aligned(STEP, STEP).unwrap();
        let a3 = h.cut_aligned(s3, n3, STEP, STEP);
        assert_eq!(a3, STEP);

        // Returning all three pieces in any order must coalesce back to one full heap span.
        h.give_back(a2, 2 * STEP);
        h.give_back(a1, STEP);
        h.give_back(a3, STEP);
        assert!(h.empty());
        assert_eq!(h.free.len(), 1);
        assert_eq!(h.free.get(&0), Some(&HEAP));
    }

    #[test]
    fn segregated_tile_and_small_card_heap_sizes() {
        assert_eq!(heap_size_for(0), HEAP);
        assert_eq!(heap_size_for(8 << 30), SMALL_CARD_HEAP);
        assert_eq!(heap_size_for(10 << 30), HEAP);
        assert_eq!(heap_size_for(16 << 30), HEAP);
        assert_eq!(heap_size_of_with(Kind::CardTilesFixed, || HEAP, || (4 << 20, false)), FIXED_TILE_HEAP);
        assert_eq!(heap_size_of_with(Kind::CardGeometryTiles, || HEAP, || (2 << 20, true)), 8 << 20);
        assert_eq!(heap_size_of_with(Kind::CardGeometryTiles, || HEAP, || (4 << 20, false)), 32 << 20);
        assert_eq!(heap_size_of_with(Kind::CardRtSlabs, || HEAP, || (4 << 20, false)), RT_SLAB_HEAP);
        assert_eq!(heap_size_of_with(Kind::Card, || SMALL_CARD_HEAP, || (2 << 20, true)), SMALL_CARD_HEAP);
        assert_eq!(heap_size_of_with(Kind::Card, || HEAP, || (4 << 20, false)), HEAP);
        assert_eq!(Kind::CardTilesFixed.place(), crate::hostmem::Place::Card);
        assert_eq!(Kind::CardGeometryTiles.place(), crate::hostmem::Place::Card);
        assert_eq!(Kind::CardRtSlabs.place(), crate::hostmem::Place::Card);
    }
}
