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
//! heap. Upload heaps have a separate bounded standby policy.
//! A heap's number stays its own while it lives (pieces name it); a released
//! one's number is taken by the next heap made. Releasing is safe once every
//! piece is free: a buffer's piece is given back when the host destroys the
//! buffer, and a [`Tiles`] only once no tile is mapped to it and no
//! submission may use it.
//!
//! **The lock.** `POOLS` protects the table of heaps and their free pieces.
//! The driver call that makes a heap is made with no lock held; the heap is
//! installed under the lock afterwards, its number looked for again there
//! ([`take`]). A heap is released after the lock is let go ([`put_back`]).
//!
//! **One maker a kind.** Takes short of room at once used to make a heap
//! each, every one a 128 MiB driver call on a translator or texture thread
//! in a streaming burst. Now the first miss makes it holding its kind's
//! [`GROWING`] lock, and a second waits for that (up to [`GROWTH_WAIT`]) and
//! looks for room again, which the first heap almost always has. A heap the
//! driver could not make for want of memory is tried again a second later
//! ([`Refusal`]) instead of never; until then the buffers are committed, as
//! before. With `VICTORYX_HEAP_GROW_ONE=1` a thread of its own
//! (`vx-upload-heaps`) makes the next upload heap while fewer than two free
//! pieces of [`MOST`] are left ([`needs_room`]), so the burst's next miss
//! finds it made. Ported from `skuza-oss/vodka` `da4549a` `heaps.rs` (growth
//! lock, retry after a refusal, the heap made ahead; GPL-3.0-or-later).
//! Upload waiters also wake when a released range fits their request, and
//! a bounded number of fully retired upload heaps stand ready until the
//! card reports watermark pressure. Adapted from Xiaohu (GPL-3.0-or-later),
//! with room wakes credited to Beddie and vodka / vodka-continued.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// A heap's size, and the largest buffer cut from one (larger ones are
/// committed, as before).
const HEAP: u64 = 128 << 20;
const MOST: u64 = 32 << 20;
/// A heap's size on a card with under [`SMALL_CARD`] of its own memory.
const SMALL_CARD_HEAP: u64 = 64 << 20;
const SMALL_CARD: u64 = 10 << 30;
/// Size of a card heap dedicated to fixed ray-tracing tiles (`BLOCK_CHUNK`
/// 64 KiB and `POOL_CHUNK` 1 MiB), keeping them out of the 128 MiB general
/// buffer heaps.
const FIXED_TILE_HEAP: u64 = 4 << 20;
/// Size of a card heap dedicated to ray-tracing BLAS slabs (`2 MiB` / `4 MiB`),
/// preventing streaming bursts from pinning 128 MiB general buffer heaps.
pub(crate) const RT_SLAB_HEAP: u64 = 16 << 20;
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
/// DXGI reports figures.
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
/// How long an extra empty upload spare stays (`VICTORYX_HEAP_HOLD_S`,
/// [`upload_hold`]) unless that says otherwise.
const UPLOAD_IDLE_RELEASE: Duration = Duration::from_secs(5);

/// The seconds of `VICTORYX_HEAP_HOLD_S`: whole seconds, 0 to a day; unset
/// or not a number is [`UPLOAD_IDLE_RELEASE`].
fn hold_from(value: Option<&str>) -> Option<Duration> {
    let secs = value?.trim().parse::<u64>().ok()?;
    Some(Duration::from_secs(secs.min(24 * 60 * 60)))
}

/// How long an empty upload heap beyond the permanent spare is kept
/// ([`choose_upload_spares_to_release`]). Five seconds lets a heap go
/// between two streaming waves that come further apart, to be made again
/// at the next on a recording thread; a longer hold keeps up to
/// [`UPLOAD_BURST_SPARES`] heaps (384 MiB of system memory) for longer
/// (`VICTORYX_HEAP_HOLD_S`, after VODKA's 10 s upload idle).
fn upload_hold() -> Duration {
    static HOLD: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *HOLD.get_or_init(|| {
        let asked = std::env::var("VICTORYX_HEAP_HOLD_S").ok();
        let hold = hold_from(asked.as_deref());
        match (&asked, hold) {
            (Some(v), None) if !v.trim().is_empty() => {
                tracing::warn!("VICTORYX_HEAP_HOLD_S: {v:?} is not a number of seconds; 5 s");
            }
            (_, Some(h)) => tracing::info!("heaps: empty upload spares held {} s (VICTORYX_HEAP_HOLD_S)", h.as_secs()),
            _ => {}
        }
        hold.unwrap_or(UPLOAD_IDLE_RELEASE)
    })
}

/// Where a buffer's memory is and how it is reached.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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
    /// heaps apart from general frame buffers.
    CardTilesFixed = 4,
    /// Card memory for [`Tiles`] of streamed geometry's chunks
    /// (`crate::pieces`), in heaps of a few chunks of their own.
    CardGeometryTiles = 5,
    /// Card memory for ray-tracing BLAS slab buffers (`crate::rt`), segregated
    /// in [`RT_SLAB_HEAP`] heaps so short-lived BLASes never pin 128 MiB
    /// general frame heaps.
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
    /// Total bytes of this heap (`HEAP`, `SMALL_CARD_HEAP`, `FIXED_TILE_HEAP`, `RT_SLAB_HEAP`, or geometry heap size).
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

    fn give_back(&mut self, mut at: u64, mut len: u64) -> (u64, u64) {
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
        (at, len)
    }

    fn empty(&self) -> bool {
        self.free_bytes == self.size
    }
}

struct Pool<H = ID3D12Heap> {
    /// By number; `None`: released, the number free for the next heap made.
    heaps: Vec<Option<Heap<H>>>,
    /// Whether a heap of this kind may be made now.
    refused: Refusal,
    // These are used only by the upload pool with room wakes enabled.
    upload_making: bool,
    upload_waiting: Vec<(u64, u64)>,
}

impl<H> Pool<H> {
    const fn new() -> Self {
        Self { heaps: Vec::new(), refused: Refusal::No, upload_making: false, upload_waiting: Vec::new() }
    }

    fn cut_existing(&mut self, len: u64, align: u64) -> Option<(H, usize, u64)>
    where
        H: Clone,
    {
        let (_, i, start, n) = self.heaps
            .iter()
            .enumerate()
            .filter_map(|(i, h)| {
                let h = h.as_ref()?;
                let (start, n) = h.first_fit_aligned(len, align)?;
                Some((h.free_bytes, i, start, n))
            })
            .min_by_key(|&(free, ..)| free)?;
        let h = self.heaps[i].as_mut()?;
        let at = h.cut_aligned(start, n, len, align);
        Some((h.heap.clone(), i, at))
    }

    fn give_upload(&mut self, changed: &Condvar, heap: usize, at: u64, len: u64, now: Instant) -> bool {
        let Some(Some(h)) = self.heaps.get_mut(heap) else { return false };
        let (start, span) = h.give_back(at, len);
        let empty = h.empty();
        if empty {
            h.idle_since = Some(now);
        }
        self.wake_upload_for(changed, start, span);
        empty
    }

    // Called under the same mutex used to check for room and park. There can
    // be several waiters for the same size, so they all recheck under it.
    fn wake_upload_for(&self, changed: &Condvar, start: u64, span: u64) {
        if self.upload_waiting.iter().any(|&(n, align)| start.next_multiple_of(align) + n <= start + span) {
            changed.notify_all();
        }
    }
}

/// Whether a kind's heaps can be made: the driver's last answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Refusal {
    /// Made, or not tried yet.
    #[default]
    No,
    /// Out of memory: tried again from then on. Memory comes back (a heap
    /// released, a burst over), and a kind refused for good would commit
    /// every buffer for the rest of the run.
    Until(Instant),
    /// Any other error: the device cannot make the kind, never tried again.
    Never,
}

/// How long a kind whose heap was refused for want of memory commits its
/// buffers before a heap is tried again.
const RETRY_AFTER: Duration = Duration::from_secs(1);

impl Refusal {
    fn allows(self, now: Instant) -> bool {
        match self {
            Refusal::No => true,
            Refusal::Until(then) => now >= then,
            Refusal::Never => false,
        }
    }

    /// After the driver refused a heap with `error` at `now`.
    fn after(self, error: HRESULT, now: Instant) -> Refusal {
        if self != Refusal::Never && error == windows::Win32::Foundation::E_OUTOFMEMORY {
            Refusal::Until(now + RETRY_AFTER)
        } else {
            Refusal::Never
        }
    }
}

/// Per-kind sharded heap pools (`skuza-oss/vodka` `24c529a`, GPL-3.0-or-later):
/// `Card`, `Upload`, `ReadBack`, and `Shared` lock independently so upload
/// buffer churn never blocks card-heap placement.
static POOLS: [Mutex<Pool>; KINDS] = [const { Mutex::new(Pool::new()) }; KINDS];

/// Held by the one thread making a heap of its kind (module comment, "One
/// maker a kind"); never taken under a [`POOLS`] lock.
static GROWING: [Mutex<()>; KINDS] = [const { Mutex::new(()) }; KINDS];
static UPLOAD_ROOM: Condvar = Condvar::new();
/// How long a miss waits for another thread's heap of its kind before it
/// makes one of its own, as before.
const GROWTH_WAIT: Duration = Duration::from_secs(2);

/// Since the start: misses that waited for another thread's heap, those
/// that waited [`GROWTH_WAIT`] in vain, upload heaps made ahead, made ahead
/// and released at once (a sweep ran meanwhile, or room came), heaps
/// refused for want of memory.
static GROWTH: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
const WAITED: usize = 0;
const WAITED_OUT: usize = 1;
const AHEAD: usize = 2;
const AHEAD_DROPPED: usize = 3;
const OUT_OF_MEMORY: usize = 4;
/// Upload spares the sweep released ([`collect_expired_upload_spares`]), so
/// that a heap made ahead meanwhile is not installed beside them.
static UPLOAD_SWEEPS: AtomicU64 = AtomicU64::new(0);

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

/// Keep two retired heaps warm on discrete cards and one on UMA. The
/// existing burst cap and idle timeout still apply to extras.
pub(crate) fn upload_heap_hold_enabled() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| vx_core::switch::on_unless_off("VICTORYX_UPLOAD_HEAP_HOLD"));
    *ON
}

fn upload_room_wakes() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| vx_core::switch::on_unless_off("VICTORYX_HEAP_ROOM_WAKES"));
    *ON
}

/// Oldest idle heaps go first. Above the watermark every empty slot goes.
fn choose_upload_spares_to_release(
    mut empty: Vec<(usize, Instant)>,
    now: Instant,
    spares: usize,
    hold: Duration,
    standing: usize,
) -> Vec<usize> {
    if empty.len() <= standing {
        return Vec::new();
    }
    empty.sort_by_key(|&(_, since)| since);
    let mut remaining = empty.len();
    empty.into_iter().filter_map(|(i, since)| {
        if remaining > standing && (remaining > spares || now.saturating_duration_since(since) >= hold) {
            remaining -= 1;
            Some(i)
        } else {
            None
        }
    }).collect()
}

fn collect_upload_spares<H>(
    pool: &mut Pool<H>,
    now: Instant,
    spares: usize,
    hold: Duration,
    standing: usize,
) -> Vec<Heap<H>> {
    let empty = pool.heaps.iter().enumerate().filter_map(|(i, h)| {
        let h = h.as_ref()?;
        h.empty().then(|| (i, h.idle_since.unwrap_or(now)))
    }).collect();
    choose_upload_spares_to_release(empty, now, spares, hold, standing)
        .into_iter()
        .filter_map(|i| pool.heaps[i].take())
        .collect()
}

fn prune_upload_pool(pool: &mut Pool, now: Instant, pressure: bool) -> Vec<Heap> {
    let (spares, hold, standing) = if pressure {
        (0, Duration::ZERO, 0)
    } else {
        let spares = upload_burst_spares(crate::host::uma_opt());
        let standing = if upload_heap_hold_enabled() { spares.min(2) } else { 1 };
        (spares, upload_hold(), standing)
    };
    let released = collect_upload_spares(pool, now, spares, hold, standing);
    if pressure || !released.is_empty() {
        UPLOAD_SWEEPS.fetch_add(1, Ordering::Relaxed);
    }
    released
}

pub(crate) fn trim_upload_spares(pressure: bool) {
    let kind = Kind::Upload as usize;
    let released = prune_upload_pool(&mut pool(kind), Instant::now(), pressure);
    release_heaps(kind, released, !pressure);
}

/// Whether `VICTORYX_HEAP_GROW_ONE` (default on; `=0` disables): the next
/// upload heap is made ahead ([`ask_ahead`]) when free RAM permits.
fn grow_one() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = vx_core::switch::on_unless_off("VICTORYX_HEAP_GROW_ONE");
        if on {
            tracing::info!("heaps: the next upload heap is made ahead (VICTORYX_HEAP_GROW_ONE=1)");
        }
        on
    })
}

/// Whether a kind's heaps leave fewer than two free pieces of [`MOST`] (the
/// largest buffer cut from them): the next large take would make a heap.
/// Ported from `skuza-oss/vodka` `da4549a` `needs_room` (GPL-3.0-or-later).
fn needs_room<H>(heaps: &[Option<Heap<H>>]) -> bool {
    let mut pieces = 0;
    for h in heaps.iter().flatten().filter(|h| h.free_bytes >= MOST) {
        pieces += h.free.values().map(|&n| n / MOST).sum::<u64>();
        if pieces >= 2 {
            return false;
        }
    }
    true
}

/// Whether there is memory to make a heap nobody asked for yet: at least
/// 2 GiB of commit and of free physical memory left (an upload heap is the
/// system's memory), and the layer's own RAM floor not reached
/// (`crate::host::host_ram_ok`). Unknown figures count as no room.
fn ahead_has_room(commit_left: Option<u64>, physical_free: Option<u64>) -> bool {
    const LEAST: u64 = 2 << 30;
    commit_left.zip(physical_free).is_some_and(|(c, p)| c.min(p) >= LEAST)
}

fn memory_left() -> (Option<u64>, Option<u64>) {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: `dwLength` is the size of the struct written.
    if unsafe { GlobalMemoryStatusEx(&mut status) } != 0 {
        (Some(status.ullAvailPageFile), Some(status.ullAvailPhys))
    } else {
        (None, None)
    }
}

/// Wakes `vx-upload-heaps`, which makes one upload heap if one is still
/// needed when it runs ([`needs_room`]) and there is memory for it
/// ([`ahead_has_room`]). It makes the heap holding the kind's [`GROWING`]
/// lock, so a take that misses meanwhile waits for it rather than make a
/// second. If the sweep released upload spares while the driver made it,
/// or room came meanwhile, the new heap goes at once: nothing is held that
/// the spare rules would not keep.
fn ask_ahead() {
    use std::sync::{OnceLock, mpsc};
    static WORKER: OnceLock<Option<mpsc::SyncSender<()>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<()>(1);
        std::thread::Builder::new()
            .name("vx-upload-heaps".into())
            .spawn(move || {
                while rx.recv().is_ok() {
                    make_ahead();
                }
            })
            .ok()
            .map(|_| tx)
    });
    if let Some(tx) = worker {
        // One wake waiting is enough: the worker looks again when it runs.
        let _ = tx.try_send(());
    }
}

/// `vx-upload-heaps`' work for one wake ([`ask_ahead`]).
fn make_ahead() {
    let kind = Kind::Upload;
    let Some(host) = crate::host::host() else { return };
    let (commit, physical) = memory_left();
    if !ahead_has_room(commit, physical) || !crate::host::host_ram_ok() {
        return;
    }
    let hold = upload_heap_hold_enabled();
    if hold && crate::cardmem::above_watermark() {
        return;
    }
    let index = kind as usize;
    let legacy_maker = (!upload_room_wakes()).then(|| GROWING[index].lock());
    let (room_maker, sweeps) = {
        let mut pool = pool(index);
        if !pool.refused.allows(Instant::now()) || !needs_room(&pool.heaps) {
            return;
        }
        let room_maker = if legacy_maker.is_none() {
            let Some(maker) = UploadMaker::begin(&POOLS[index], &UPLOAD_ROOM, &mut pool) else { return };
            Some(maker)
        } else {
            None
        };
        (room_maker, UPLOAD_SWEEPS.load(Ordering::Relaxed))
    };
    // A heap made ahead and refused says nothing new: the next take tries
    // and counts for itself.
    let Ok((heap, size)) = create(&host.device, kind) else { return };
    let pressure = hold && crate::cardmem::above_watermark();
    let mut pool = pool(index);
    if pressure || UPLOAD_SWEEPS.load(Ordering::Relaxed) != sweeps || !needs_room(&pool.heaps) {
        drop(pool);
        drop(room_maker);
        drop(legacy_maker);
        GROWTH[AHEAD_DROPPED].fetch_add(1, Ordering::Relaxed);
        release_one(kind as usize, Heap { heap, size, free: BTreeMap::new(), free_bytes: size, idle_since: None });
        return;
    }
    let made = Heap { heap, size, free: BTreeMap::from([(0, size)]), free_bytes: size, idle_since: Some(Instant::now()) };
    install(&mut pool, made);
    GROWTH[AHEAD].fetch_add(1, Ordering::Relaxed);
}

/// Puts `made` in a free number of `pool` (one may have been released
/// meanwhile) or a new one; its number.
fn install<H>(pool: &mut Pool<H>, made: Heap<H>) -> usize {
    match pool.heaps.iter().position(Option::is_none) {
        Some(i) => {
            pool.heaps[i] = Some(made);
            i
        }
        None => {
            pool.heaps.push(Some(made));
            pool.heaps.len() - 1
        }
    }
}

/// A heap of `kind` made by the driver, counted where `crate::made` and the
/// memory account count heaps; not yet in a pool.
#[track_caller]
fn create(device: &ID3D12Device, kind: Kind) -> Result<(ID3D12Heap, u64), HRESULT> {
    let size = heap_size_of(kind);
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
    let made = {
        let _zone = vx_tracy::zone!("heaps: CreateHeap");
        // SAFETY: plain creation.
        unsafe { device.CreateHeap(&desc, &mut heap) }
    };
    let heap = match (made, heap) {
        (Ok(()), Some(heap)) => heap,
        (Err(e), _) => return Err(e.code()),
        (Ok(()), None) => return Err(windows::Win32::Foundation::E_FAIL),
    };
    crate::made::at("heap of placed buffers", size);
    crate::hostmem::heap_of_pieces(kind.place(), size);
    // Keep sparse tile heaps at WDDM default NORMAL so hot render targets and
    // general card heaps are never paged out before cold tiles.
    match kind {
        Kind::Card => crate::residency::set_heap(device, &heap, crate::residency::Priority::Critical),
        Kind::CardRtSlabs => crate::residency::set_heap(device, &heap, crate::residency::Priority::Elevated),
        Kind::CardTilesFixed | Kind::CardGeometryTiles => {}
        Kind::Upload | Kind::ReadBack | Kind::Shared => {
            crate::residency::set_heap(device, &heap, crate::residency::Priority::Low);
        }
    }
    crate::host::name(&heap, || "a heap of placed buffers".into());
    Ok((heap, size))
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
/// releases it before. Two takes short of room at once do not make a heap
/// each: the second waits for the first's ([`GROWING`]) and looks again.
#[track_caller]
fn take(device: &ID3D12Device, kind: Kind, len: u64) -> Option<(ID3D12Heap, usize, u64)> {
    take_aligned(device, kind, len, STEP)
}

#[track_caller]
fn take_aligned(device: &ID3D12Device, kind: Kind, len: u64, align: u64) -> Option<(ID3D12Heap, usize, u64)> {
    let kind_size = heap_size_of(kind);
    if len > kind_size {
        return None;
    }
    if kind == Kind::Upload && upload_room_wakes() {
        let piece = match wait_for_upload(
            &POOLS[kind as usize],
            &UPLOAD_ROOM,
            (len, align),
            grow_one(),
            GROWTH_WAIT,
            [&GROWTH[WAITED], &GROWTH[WAITED_OUT]],
        ) {
            UploadTake::Existing(piece, ahead) => {
                if ahead {
                    ask_ahead();
                }
                return Some(piece);
            }
            UploadTake::Refused => return None,
            UploadTake::Make(_maker) => make_and_take(device, kind, len),
        };
        if piece.is_some() && kind_size - len < 2 * MOST && grow_one() {
            ask_ahead();
        }
        return piece;
    }
    let mut made_short = false;
    let piece = one_maker(
        &GROWING[kind as usize],
        GROWTH_WAIT,
        [&GROWTH[WAITED], &GROWTH[WAITED_OUT]],
        || take_found(kind, len, align),
        || {
            let piece = make_and_take(device, kind, len);
            made_short = piece.is_some() && kind_size.saturating_sub(len) < 2 * MOST;
            piece
        },
    );
    if made_short && kind == Kind::Upload && grow_one() {
        ask_ahead();
    }
    piece
}

struct UploadMaker<'a, H> {
    pool: &'a Mutex<Pool<H>>,
    changed: &'a Condvar,
}

impl<'a, H> UploadMaker<'a, H> {
    fn begin(pool: &'a Mutex<Pool<H>>, changed: &'a Condvar, state: &mut Pool<H>) -> Option<Self> {
        if state.upload_making {
            return None;
        }
        state.upload_making = true;
        Some(Self { pool, changed })
    }
}

impl<H> Drop for UploadMaker<'_, H> {
    fn drop(&mut self) {
        let mut pool = self.pool.lock();
        pool.upload_making = false;
        if !pool.upload_waiting.is_empty() {
            self.changed.notify_all();
        }
    }
}

enum UploadTake<'a, H> {
    Existing((H, usize, u64), bool),
    Refused,
    // The existing timeout fallback can make a heap beside a stalled maker.
    Make(Option<UploadMaker<'a, H>>),
}

fn wait_for_upload<'a, H: Clone>(
    pool: &'a Mutex<Pool<H>>,
    changed: &'a Condvar,
    (len, align): (u64, u64),
    can_grow_ahead: bool,
    wait: Duration,
    waits: [&AtomicU64; 2],
) -> UploadTake<'a, H> {
    let mut state = pool.lock();
    let mut deadline = None;
    loop {
        if let Some(piece) = state.cut_existing(len, align) {
            return UploadTake::Existing(piece, can_grow_ahead && needs_room(&state.heaps));
        }
        let now = Instant::now();
        if !state.refused.allows(now) {
            return UploadTake::Refused;
        }
        if let Some(maker) = UploadMaker::begin(pool, changed, &mut state) {
            return UploadTake::Make(Some(maker));
        }
        let deadline = *deadline.get_or_insert_with(|| {
            waits[0].fetch_add(1, Ordering::Relaxed);
            now + wait
        });
        if now >= deadline {
            waits[1].fetch_add(1, Ordering::Relaxed);
            return UploadTake::Make(None);
        }
        let _zone = vx_tracy::zone!("heaps: waiting for upload room");
        state.upload_waiting.push((len, align));
        changed.wait_until(&mut state, deadline);
        let entry = state.upload_waiting.iter().position(|&r| r == (len, align)).unwrap();
        state.upload_waiting.swap_remove(entry);
    }
}

/// The miss protocol of [`take_aligned`] (module comment, "One maker a
/// kind"), apart from heaps so that a test can run it with a pool of its
/// own: `look` for room; on a miss take `growing`, or wait for its holder
/// up to `wait` (counted in `waits`: waited, waited in vain), and `look`
/// again, since the holder's heap almost always has room; only then
/// `make`, still holding `growing`, so that the made heap is installed
/// before another miss of the kind looks. `look` gives `None` for "make
/// one".
fn one_maker<T>(
    growing: &Mutex<()>,
    wait: Duration,
    waits: [&AtomicU64; 2],
    mut look: impl FnMut() -> Option<T>,
    make: impl FnOnce() -> T,
) -> T {
    if let Some(found) = look() {
        return found;
    }
    let _growing = match growing.try_lock() {
        Some(g) => Some(g),
        None => {
            waits[0].fetch_add(1, Ordering::Relaxed);
            let _zone = vx_tracy::zone!("heaps: waiting for another thread's heap");
            let g = growing.try_lock_for(wait);
            if g.is_none() {
                waits[1].fetch_add(1, Ordering::Relaxed);
            }
            g
        }
    };
    if let Some(found) = look() {
        return found;
    }
    make()
}

/// A heap of `kind` made for a take of `len` that found no room, installed
/// with its first piece cut; `None` if the driver refused it ([`Refusal`]).
/// Called by the active maker or by a waiter whose growth timeout expired.
#[track_caller]
fn make_and_take(device: &ID3D12Device, kind: Kind, len: u64) -> Option<(ID3D12Heap, usize, u64)> {
    if len > heap_size_of(kind) {
        return None;
    }
    let (heap, size) = match create(device, kind) {
        Ok(made) => made,
        Err(error) => {
            let mut pool = pool(kind as usize);
            let was = pool.refused;
            pool.refused = was.after(error, Instant::now());
            let now = pool.refused;
            drop(pool);
            if now != Refusal::Never {
                GROWTH[OUT_OF_MEMORY].fetch_add(1, Ordering::Relaxed);
            }
            if was == Refusal::No || (now == Refusal::Never && was != Refusal::Never) {
                tracing::warn!(
                    kind = kind as usize,
                    ?error,
                    "no heap for placed buffers: buffers of this kind are committed {}",
                    if now == Refusal::Never { "from now on" } else { "for a second, then a heap is tried again" }
                );
            }
            return None;
        }
    };
    let mut free = BTreeMap::new();
    if size > len {
        free.insert(len, size - len);
    }
    let made = Heap { heap: heap.clone(), size, free, free_bytes: size - len, idle_since: None };
    let number = {
        let mut pool = pool(kind as usize);
        if matches!(pool.refused, Refusal::Until(_)) {
            pool.refused = Refusal::No;
        }
        let number = install(&mut pool, made);
        if kind == Kind::Upload {
            pool.wake_upload_for(&UPLOAD_ROOM, len, size - len);
        }
        number
    };
    Some((heap, number, 0))
}

/// [`take_aligned`]'s look for room: `Some(Some(piece))` cut from the
/// fullest heap that has room, `Some(None)` if none has and none may be
/// made now ([`Refusal`]), `None` if a heap is to be made.
fn take_found(kind: Kind, len: u64, align: u64) -> Option<Option<(ID3D12Heap, usize, u64)>> {
    let mut pool = pool(kind as usize);
    if let Some(piece) = pool.cut_existing(len, align) {
        let ahead = kind == Kind::Upload && grow_one() && needs_room(&pool.heaps);
        drop(pool);
        if ahead {
            ask_ahead();
        }
        Some(Some(piece))
    } else if !pool.refused.allows(Instant::now()) {
        Some(None)
    } else {
        None
    }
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
    if kind == Kind::Upload as usize {
        let (empty, excess) = {
            let now = Instant::now();
            let mut pool = pool(kind);
            let empty = pool.give_upload(&UPLOAD_ROOM, heap, at, len, now);
            let excess = if empty { prune_upload_pool(&mut pool, now, false) } else { Vec::new() };
            (empty, excess)
        };
        let pressure = empty && upload_heap_hold_enabled() && crate::cardmem::above_watermark();
        if pressure {
            trim_upload_spares(true);
        }
        release_heaps(kind, excess, !pressure);
        return;
    }
    let released = {
        let mut pool = pool(kind);
        let Some(Some(h)) = pool.heaps.get_mut(heap) else { return };
        h.give_back(at, len);
        if !h.empty() {
            return;
        }
        let keep_one = !is_card_kind(kind) || !crate::cardmem::tight();
        let other_empty = || pool.heaps.iter().enumerate().any(|(i, h)| i != heap && h.as_ref().is_some_and(Heap::empty));
        if !keep_one || other_empty() {
            pool.heaps[heap].take().into_iter().collect()
        } else {
            Vec::new()
        }
    };
    // Dropped outside the lock: defer large WDDM heap destruction onto
    // `vx-heap-release` when headroom allows (falls back synchronously under
    // VRAM pressure or when deferred backlog exceeds 256 MiB).
    release_heaps(kind, released, true);
}

/// Releases any idle empty card spare heaps (`Card`, `CardTilesFixed`,
/// `CardGeometryTiles`, `CardRtSlabs`) when VRAM usage is near or over the
/// system's budget target.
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
    if len > MOST || len > heap_size_of(kind) {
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

/// For the line of `crate::made`, since the start: misses that waited for
/// another thread's heap and those that waited in vain, upload heaps made
/// ahead and those released at once, heaps refused for want of memory
/// (module comment, "One maker a kind").
pub(crate) fn growth_counts() -> [u64; 5] {
    std::array::from_fn(|i| GROWTH[i].load(Ordering::Relaxed))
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
        assert!(choose_upload_spares_to_release(vec![(0, t0), (1, t1), (2, t2)], t2, UPLOAD_BURST_SPARES, UPLOAD_IDLE_RELEASE, 1).is_empty());

        // A 4th empty immediately trims the oldest idle spare (index 0).
        assert_eq!(choose_upload_spares_to_release(vec![(2, t2), (0, t0), (3, t3), (1, t1)], t3, UPLOAD_BURST_SPARES, UPLOAD_IDLE_RELEASE, 1), vec![0]);

        // After UPLOAD_IDLE_RELEASE, extra spares are released, keeping 1 permanent spare (the newest).
        let later = t2 + UPLOAD_IDLE_RELEASE;
        assert_eq!(choose_upload_spares_to_release(vec![(0, t0), (1, t1), (2, t2)], later, UPLOAD_BURST_SPARES, UPLOAD_IDLE_RELEASE, 1), vec![0, 1]);

        // A single empty spare is never released even after long idle.
        assert!(choose_upload_spares_to_release(vec![(2, t2)], later + Duration::from_secs(60), UPLOAD_BURST_SPARES, UPLOAD_IDLE_RELEASE, 1).is_empty());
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
mod growth_tests {
    use super::*;

    fn heap_with_free(free: &[(u64, u64)]) -> Heap<()> {
        Heap {
            heap: (),
            size: HEAP,
            free: free.iter().copied().collect(),
            free_bytes: free.iter().map(|&(_, n)| n).sum(),
            idle_since: None,
        }
    }

    #[test]
    fn room_is_needed_below_two_free_pieces_of_the_largest_buffer() {
        assert!(needs_room::<()>(&[]));
        // One whole free piece of MOST, and one short of it.
        assert!(needs_room(&[Some(heap_with_free(&[(0, MOST), (2 * MOST, MOST - STEP)]))]));
        // Two, in one free run or apart, in one heap or two.
        assert!(!needs_room(&[Some(heap_with_free(&[(0, 2 * MOST)]))]));
        assert!(!needs_room(&[Some(heap_with_free(&[(0, MOST)])), None, Some(heap_with_free(&[(MOST, MOST)]))]));
        // Many small free pieces are no room for a large buffer.
        let scattered: Vec<(u64, u64)> = (0..64).map(|i| (i * 2 * STEP, STEP)).collect();
        assert!(needs_room(&[Some(heap_with_free(&scattered))]));
    }

    #[test]
    fn a_heap_refused_for_memory_is_tried_again_after_a_second_and_others_never() {
        use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_OUTOFMEMORY};
        let t0 = Instant::now();
        assert!(Refusal::No.allows(t0));
        let oom = Refusal::No.after(E_OUTOFMEMORY, t0);
        assert_eq!(oom, Refusal::Until(t0 + RETRY_AFTER));
        assert!(!oom.allows(t0));
        assert!(!oom.allows(t0 + RETRY_AFTER - Duration::from_millis(1)));
        assert!(oom.allows(t0 + RETRY_AFTER));
        // Out of memory again pushes the retry on.
        let t1 = t0 + RETRY_AFTER;
        assert_eq!(oom.after(E_OUTOFMEMORY, t1), Refusal::Until(t1 + RETRY_AFTER));
        for error in [E_FAIL, E_INVALIDARG] {
            assert_eq!(Refusal::No.after(error, t0), Refusal::Never);
            assert_eq!(oom.after(error, t0), Refusal::Never);
        }
        // Never stays never.
        assert_eq!(Refusal::Never.after(E_OUTOFMEMORY, t0), Refusal::Never);
        assert!(!Refusal::Never.allows(t1 + Duration::from_secs(3600)));
    }

    #[test]
    fn a_heap_is_made_ahead_only_with_memory_to_spare() {
        const GIB: u64 = 1 << 30;
        assert!(ahead_has_room(Some(8 * GIB), Some(4 * GIB)));
        assert!(ahead_has_room(Some(2 * GIB), Some(2 * GIB)));
        assert!(!ahead_has_room(Some(2 * GIB - 1), Some(8 * GIB)));
        assert!(!ahead_has_room(Some(8 * GIB), Some(GIB)));
        assert!(!ahead_has_room(None, Some(8 * GIB)));
        assert!(!ahead_has_room(Some(8 * GIB), None));
    }

    #[test]
    fn the_hold_is_whole_seconds_and_junk_keeps_the_default() {
        assert_eq!(hold_from(None), None);
        assert_eq!(hold_from(Some("60")), Some(Duration::from_secs(60)));
        assert_eq!(hold_from(Some(" 0 ")), Some(Duration::ZERO));
        assert_eq!(hold_from(Some("soon")), None);
        assert_eq!(hold_from(Some("-1")), None);
        assert_eq!(hold_from(Some("99999999")), Some(Duration::from_secs(24 * 60 * 60)));
        // A longer hold keeps the extra spares a sweep at 5 s would release.
        let t0 = Instant::now();
        let later = t0 + Duration::from_secs(10);
        let spares = vec![(0, t0), (1, t0)];
        assert_eq!(choose_upload_spares_to_release(spares.clone(), later, UPLOAD_BURST_SPARES, UPLOAD_IDLE_RELEASE, 1), vec![0]);
        assert!(choose_upload_spares_to_release(spares, later, UPLOAD_BURST_SPARES, Duration::from_secs(60), 1).is_empty());
    }

    /// A pool of [`Heap<()>`] for [`one_maker`]: its `look` and `make` as
    /// `take_aligned` has them, pieces as (heap number, offset).
    struct TestPool {
        heaps: Mutex<Vec<Heap<()>>>,
        made: AtomicU64,
    }

    const PIECE: u64 = 4 * STEP;
    const TEST_HEAP: u64 = 4 * PIECE;

    impl TestPool {
        fn new() -> Self {
            TestPool { heaps: Mutex::new(Vec::new()), made: AtomicU64::new(0) }
        }

        fn look(&self) -> Option<(usize, u64)> {
            let mut heaps = self.heaps.lock();
            heaps.iter_mut().enumerate().find_map(|(i, h)| {
                let (start, n) = h.first_fit_aligned(PIECE, STEP)?;
                Some((i, h.cut_aligned(start, n, PIECE, STEP)))
            })
        }

        fn make(&self) -> (usize, u64) {
            self.made.fetch_add(1, Ordering::Relaxed);
            let mut heap = heap_with_free(&[(0, TEST_HEAP)]);
            let at = heap.cut_aligned(0, TEST_HEAP, PIECE, STEP);
            let mut heaps = self.heaps.lock();
            heaps.push(heap);
            (heaps.len() - 1, at)
        }
    }

    fn counts(waits: &[AtomicU64; 2]) -> [u64; 2] {
        waits.each_ref().map(|c| c.load(Ordering::Relaxed))
    }

    /// Two misses at once: the first makes the heap holding the growth lock,
    /// the second waits for it, looks again and is cut a piece of that heap,
    /// so the driver is asked once. The maker is held inside `make` until
    /// the second has counted its wait, so the order is certain.
    #[test]
    fn a_second_miss_waits_for_the_first_makers_heap() {
        let (pool, growing) = (&TestPool::new(), &Mutex::new(()));
        let waits = &[const { AtomicU64::new(0) }; 2];
        let (entered_tx, entered) = std::sync::mpsc::channel();
        let (go, go_rx) = std::sync::mpsc::channel::<()>();
        // Long enough that no loaded machine waits it out.
        let wait = Duration::from_secs(60);
        std::thread::scope(|s| {
            let maker = s.spawn(move || {
                one_maker(growing, wait, waits.each_ref(), || pool.look().map(Some), || {
                    entered_tx.send(()).unwrap();
                    go_rx.recv().unwrap();
                    Some(pool.make())
                })
            });
            entered.recv().unwrap();
            let waiter = s.spawn(move || {
                one_maker(growing, wait, waits.each_ref(), || pool.look().map(Some), || Some(pool.make()))
            });
            while waits[0].load(Ordering::Relaxed) == 0 {
                std::thread::yield_now();
            }
            go.send(()).unwrap();
            assert_eq!(maker.join().unwrap(), Some((0, 0)));
            assert_eq!(waiter.join().unwrap(), Some((0, PIECE)), "a piece of the maker's heap");
        });
        assert_eq!(pool.made.load(Ordering::Relaxed), 1, "one heap made for two misses");
        assert_eq!(pool.heaps.lock().len(), 1);
        assert_eq!(counts(waits), [1, 0]);
    }

    /// A miss that finds room makes nothing and waits for nobody; one that
    /// finds none and the growth lock free makes the heap without waiting.
    #[test]
    fn a_miss_alone_makes_at_once_and_a_hit_makes_nothing() {
        let pool = TestPool::new();
        let growing = Mutex::new(());
        let waits = [const { AtomicU64::new(0) }; 2];
        let take = || one_maker(&growing, GROWTH_WAIT, waits.each_ref(), || pool.look().map(Some), || Some(pool.make()));
        assert_eq!(take(), Some((0, 0)));
        assert_eq!(take(), Some((0, PIECE)));
        assert_eq!(pool.made.load(Ordering::Relaxed), 1);
        assert_eq!(counts(&waits), [0, 0]);
        // A look that says none may be made now gives that, not a heap.
        let refused = one_maker(&growing, GROWTH_WAIT, waits.each_ref(), || Some(None::<(usize, u64)>), || unreachable!());
        assert_eq!(refused, None);
    }

    /// A maker that never lets go is waited for `wait` at most; the waiter
    /// then makes a heap of its own, as before the growth lock, and the
    /// wait in vain is counted.
    #[test]
    fn a_miss_that_waits_in_vain_makes_its_own_heap() {
        let pool = TestPool::new();
        let growing = Mutex::new(());
        let waits = [const { AtomicU64::new(0) }; 2];
        let stuck = growing.lock();
        let wait = Duration::from_millis(30);
        let started = Instant::now();
        let piece = std::thread::scope(|s| {
            s.spawn(|| one_maker(&growing, wait, waits.each_ref(), || pool.look().map(Some), || Some(pool.make())))
                .join()
                .unwrap()
        });
        assert!(started.elapsed() >= wait);
        drop(stuck);
        assert_eq!(piece, Some((0, 0)));
        assert_eq!(pool.made.load(Ordering::Relaxed), 1);
        assert_eq!(counts(&waits), [1, 1]);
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
        assert_eq!(choose_upload_spares_to_release(vec![(0, t0), (1, t1)], t1, upload_burst_spares(true), UPLOAD_IDLE_RELEASE, 1), vec![0]);
        assert!(choose_upload_spares_to_release(vec![(0, t0), (1, t1)], t1, upload_burst_spares(false), UPLOAD_IDLE_RELEASE, 1).is_empty());
    }

    #[test]
    fn kinds_lock_independently_and_pieces_coalesce_on_return() {
        // Holding Kind::Card must not block locking any other kind's pool.
        let _card = pool(Kind::Card as usize);
        let _upload = POOLS[Kind::Upload as usize].try_lock().expect("Upload pool locks independently of Card");
        let _readback = POOLS[Kind::ReadBack as usize].try_lock().expect("ReadBack pool locks independently of Card");
        let _shared = POOLS[Kind::Shared as usize].try_lock().expect("Shared pool locks independently of Card");
        let _fixed = POOLS[Kind::CardTilesFixed as usize].try_lock().expect("CardTilesFixed pool locks independently");
        let _geom = POOLS[Kind::CardGeometryTiles as usize].try_lock().expect("CardGeometryTiles pool locks independently");
        let _rt = POOLS[Kind::CardRtSlabs as usize].try_lock().expect("CardRtSlabs pool locks independently");
        drop((_rt, _geom, _fixed, _shared, _readback, _upload, _card));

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

#[cfg(test)]
mod upload_room_tests {
    use super::*;
    use std::{sync::mpsc, thread};

    fn heap(id: u32, used: u64) -> Heap<u32> {
        Heap {
            heap: id,
            size: HEAP,
            free: if used == HEAP { BTreeMap::new() } else { BTreeMap::from([(used, HEAP - used)]) },
            free_bytes: HEAP - used,
            idle_since: None,
        }
    }

    fn wait_until_parked(pool: &Mutex<Pool<u32>>, n: usize) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while pool.lock().upload_waiting.len() != n {
            assert!(Instant::now() < deadline, "waiters did not park");
            thread::yield_now();
        }
    }

    #[test]
    fn retirement_wakes_only_when_the_coalesced_aligned_range_fits() {
        let pool = Mutex::new(Pool::new());
        pool.lock().heaps.push(Some(heap(17, HEAP)));
        let room = Condvar::new();
        let maker = UploadMaker::begin(&pool, &room, &mut pool.lock()).unwrap();
        let waits = [const { AtomicU64::new(0) }; 2];
        let (tx, rx) = mpsc::channel();
        thread::scope(|s| {
            s.spawn(|| {
                let piece = wait_for_upload(&pool, &room, (2 * STEP, 2 * STEP), false, Duration::from_secs(4), waits.each_ref());
                let UploadTake::Existing(piece, _) = piece else { panic!("no reclaimed range") };
                tx.send(piece).unwrap();
            });
            wait_until_parked(&pool, 1);
            // Simulate retirement of two adjacent ranges on successive
            // fences. The first is contiguous but starts out of alignment.
            let now = Instant::now();
            assert!(!pool.lock().give_upload(&room, 0, STEP, 2 * STEP, now));
            assert!(rx.try_recv().is_err());
            assert!(!pool.lock().give_upload(&room, 0, 3 * STEP, STEP, now));
            assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), (17, 0, 2 * STEP));
            assert!(pool.lock().upload_making);
        });
        drop(maker);
        assert!(pool.lock().upload_waiting.is_empty());
        assert_eq!(waits.map(|n| n.into_inner()), [1, 0]);
    }

    #[test]
    fn parked_threads_reserve_nonoverlapping_reclaimed_ranges() {
        const THREADS: usize = 12;
        let pool = Mutex::new(Pool::new());
        pool.lock().heaps.push(Some(heap(7, HEAP)));
        let room = Condvar::new();
        let _maker = UploadMaker::begin(&pool, &room, &mut pool.lock()).unwrap();
        let waits = [const { AtomicU64::new(0) }; 2];
        let (tx, rx) = mpsc::channel();
        thread::scope(|s| {
            for _ in 0..THREADS {
                s.spawn(|| {
                    let piece = wait_for_upload(&pool, &room, (STEP, STEP), false, Duration::from_secs(4), waits.each_ref());
                    let UploadTake::Existing((7, 0, at), _) = piece else { panic!("no reclaimed range") };
                    tx.send(at).unwrap();
                });
            }
            wait_until_parked(&pool, THREADS);
            pool.lock().give_upload(&room, 0, 0, THREADS as u64 * STEP, Instant::now());
            let mut cuts: Vec<_> = (0..THREADS).map(|_| rx.recv_timeout(Duration::from_secs(2)).unwrap()).collect();
            cuts.sort_unstable();
            assert_eq!(cuts, (0..THREADS as u64).map(|i| i * STEP).collect::<Vec<_>>());
        });
        assert!(pool.lock().upload_waiting.is_empty());
        assert_eq!(waits.map(|n| n.into_inner()), [THREADS as u64, 0]);
    }

    #[test]
    fn maker_exit_wakes_waiters_and_timeout_preserves_fallback() {
        let pool = Mutex::new(Pool::new());
        let room = Condvar::new();
        let waits = [const { AtomicU64::new(0) }; 2];
        let maker = UploadMaker::begin(&pool, &room, &mut pool.lock()).unwrap();
        let (tx, rx) = mpsc::channel();
        thread::scope(|s| {
            s.spawn(|| {
                let take = wait_for_upload(&pool, &room, (STEP, STEP), false, Duration::from_secs(4), waits.each_ref());
                assert!(matches!(take, UploadTake::Make(Some(_))));
                tx.send(()).unwrap();
            });
            wait_until_parked(&pool, 1);
            drop(maker);
            rx.recv_timeout(Duration::from_secs(2)).unwrap();
        });
        let _maker = UploadMaker::begin(&pool, &room, &mut pool.lock()).unwrap();
        let take = wait_for_upload(&pool, &room, (STEP, STEP), false, Duration::from_millis(10), waits.each_ref());
        assert!(matches!(take, UploadTake::Make(None)));
        assert!(pool.lock().upload_making);
        assert!(pool.lock().upload_waiting.is_empty());
        assert_eq!(waits.map(|n| n.into_inner()), [2, 1]);
    }

    #[test]
    fn pressure_trims_retired_upload_heaps_and_leaves_in_flight_heaps() {
        let start = Instant::now();
        let room = Condvar::new();
        let mut pool = Pool::new();
        pool.heaps = (0..5).map(|i| Some(heap(i, STEP))).collect();
        // One placed range remains in flight while other heaps empty.
        for i in 0..4 {
            let now = start + Duration::from_millis(i as u64);
            assert!(pool.give_upload(&room, i, 0, STEP, now));
        }
        let now = start + Duration::from_millis(4);
        let collect = |pool: &mut Pool<u32>, now, spares, hold, standing| {
            collect_upload_spares(pool, now, spares, hold, standing)
                .into_iter().map(|h| h.heap).collect::<Vec<_>>()
        };
        assert_eq!(collect(&mut pool, now, 3, UPLOAD_IDLE_RELEASE, 2), [0]);
        let now = now + UPLOAD_IDLE_RELEASE;
        assert_eq!(collect(&mut pool, now, 3, UPLOAD_IDLE_RELEASE, 2), [1]);
        // A request between bursts reuses a retired heap, making it active
        // again. The pressure sweep may only take the other retired heap.
        assert_eq!(pool.cut_existing(STEP, STEP), Some((4, 4, STEP)));
        assert_eq!(pool.cut_existing(HEAP, STEP), Some((2, 2, 0)));
        assert_eq!(collect(&mut pool, now, 0, Duration::ZERO, 0), [3]);
        assert!(!pool.give_upload(&room, 4, 0, STEP, now));
        assert!(collect(&mut pool, now, 0, Duration::ZERO, 0).is_empty());
        assert!(pool.give_upload(&room, 4, STEP, STEP, now));
        assert!(pool.give_upload(&room, 2, 0, HEAP, now));
        assert_eq!(collect(&mut pool, now, 0, Duration::ZERO, 0), [2, 4]);
    }

    #[test]
    fn randomized_fence_retirement_preserves_live_slots_and_ranges() {
        let room = Condvar::new();
        let start = Instant::now();
        for seed in 1..=32u32 {
            let mut rng = seed ^ 0x85eb_ca6b;
            let mut next = |limit: u64| {
                rng ^= rng << 13;
                rng ^= rng >> 17;
                rng ^= rng << 5;
                u64::from(rng) % limit
            };
            let mut pool = Pool::new();
            let mut in_flight = Vec::new();
            let mut next_heap = 0;
            let mut completed = 0;
            for submitted in 1..=512u64 {
                if next(3) == 0 {
                    completed = completed.max(submitted.saturating_sub(next(64)));
                }
                let now = start + Duration::from_secs(submitted / 8);
                in_flight.retain(|&(fence, _, slot, at, n)| {
                    if fence > completed {
                        return true;
                    }
                    pool.give_upload(&room, slot, at, n, now);
                    false
                });
                let pressured = next(6) == 0;
                let (spares, hold, standing) = if pressured {
                    (0, Duration::ZERO, 0)
                } else {
                    (3, UPLOAD_IDLE_RELEASE, 2)
                };
                let dropped = collect_upload_spares(&mut pool, now, spares, hold, standing);
                assert!(dropped.iter().all(Heap::empty));
                assert!(pool.heaps.iter().flatten().filter(|h| h.empty()).count() <= spares);

                let n = STEP * (1 + next(MOST / STEP));
                let (id, slot, at) = pool.cut_existing(n, STEP).unwrap_or_else(|| {
                    next_heap += 1;
                    (next_heap, install(&mut pool, heap(next_heap, n)), 0)
                });
                for &(_, live_id, live_slot, live_at, live_len) in &in_flight {
                    assert_eq!(pool.heaps[live_slot].as_ref().unwrap().heap, live_id);
                    if slot == live_slot {
                        assert!(at + n <= live_at || live_at + live_len <= at);
                    }
                }
                if completed == submitted {
                    pool.give_upload(&room, slot, at, n, now);
                } else {
                    in_flight.push((submitted, id, slot, at, n));
                }
            }
        }
    }

}
