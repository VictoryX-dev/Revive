//! Buffers whose card memory follows their use: ray tracing's structure memory and positions'
//! pool (`crate::rt`) and the buffers of streamed geometry's pieces (`crate::pieces`), named by
//! addresses that must not change but used in a part of their size.
//!
//! A [`Sparse`] is a D3D12 reserved buffer (`CreateReservedResource`): its address range is its
//! whole size, and card memory is mapped into it chunk by chunk, a chunk a whole number of
//! 64 KiB tiles (`ID3D12CommandQueue::UpdateTileMappings`, whose ranges count "in tiles (not
//! bytes)"; a reserved resource may "have tiles from multiple heaps"). The memory of a chunk is
//! a piece of a heap of `crate::heaps` (kind `Card`, [`crate::heaps::Tiles`]), counted in the
//! memory account (`crate::hostmem`, the pool of the buffer's [`Class`]) while the chunk holds
//! it and back in the heaps when it does not. A buffer's layout is row-major, reserved or not, so its bytes
//! are where a whole buffer's are.
//!
//! Reserved resources need tiled resources tier 1 (`D3D12_FEATURE_D3D12_OPTIONS`); below it
//! they "cannot be used, not even for buffers". There, or where the creation fails,
//! [`Sparse::new`] makes nothing and the caller makes the buffer whole.
//!
//! "Mappings start off all NULL when a resource is initially created", and on tier 1 "GPU
//! reads or writes to NULL mappings are undefined": nothing may touch a chunk that is not
//! mapped. So what uses bytes of a buffer holds a [`Span`] of them ([`Sparse::span`]): each
//! chunk it touches counts one more user, and a chunk with no memory takes its piece then, at
//! the call, so that a want of heap memory is known where the work can still be refused. The
//! span's drop counts the users down. A chunk is unmapped (no memory), taken (its piece, the
//! mapping not yet on a queue) or mapped. A taken chunk whose users go to none gives its piece
//! back at once: nothing on a queue maps it. A mapped chunk with no user for [`IDLE_US`] is
//! unmapped: a structure freed and another built in its place a frame later costs no queue
//! operation.
//!
//! Acceleration structures (the ray-tracing specification, "Acceleration structure memory
//! restrictions"): "if a tile is ever mapped into an ASB and a non-ASB simultaneously ... this
//! is an error", so a piece is in one buffer at a time: it goes back to the heaps only after
//! its mapping to NULL has run ([`send`]), and a buffer that ends maps its chunks to NULL
//! before its pieces go. "Mapping a tile into or out of an acceleration structure invalidates
//! that tile's contents": a chunk is mapped before the first build into it, and unmapped only
//! with no user, so with no structure that lies in it.
//!
//! The queue operations ([`send`], from `Host::submit` beside the layer's other sends, ahead of
//! the submission's lists and under the submission lock): every taken chunk is mapped, on the
//! graphics queue, the send marked so that every compute submission from here on goes behind
//! it; every chunk to be unmapped is mapped to NULL there, behind every compute flight in the
//! air, and its piece goes back once the submission has finished (`crate::host::retire`). All
//! of a buffer's mappings go to the one queue, so they run in the order they were decided. A
//! span taken while a list is recorded has its chunks mapped at the start of the next
//! submission, whichever it is, ahead of that submission's lists; the list is submitted then or
//! later, behind the mapping in the graphics queue's order or by the compute queue's wait for
//! the sends.
//!
//! The pieces' buffers ([`Class::Geometry`]) are written from the copy queue (a piece's bytes
//! going up, `Host::pieces_send` / `Host::small_and_heap_send`), which nothing above orders
//! against the graphics queue. All `UpdateTileMappings` calls stay on the graphics (`DIRECT`)
//! queue so tile updates remain legal across every D3D12 tier, driver, capture layer, and
//! `vkd3d-proton` transfer queue without stalling async copy uploads behind graphics/compute
//! work during unmaps. With `VICTORYX_SPARSE_GEOM_SYNC` (on by default), `UpdateTileMappings`
//! (both maps and unmaps) on a geometry reserved buffer waits on `copy_fence` only for in-flight
//! copy-queue writes targeting that same reserved buffer (preventing D3D12 debug error 1047 and
//! RDNA 3/4 concurrent page-table/SDMA hazards with zero bubbles on unrelated buffers), signals
//! `tiles_fence` after both geometry maps and geometry unmaps so subsequent copy-queue writes go
//! behind both (`Host::copies_behind_tiles`), joins active graphics and compute readers before
//! unmapping, publishes tile updates to both graphics and compute consumers, and holds retired
//! heap [`crate::heaps::Tiles`] and ended reserved buffers behind multi-queue fence completion.
//!
//! Lock order: [`SPARSE`] is taken under any of `crate::rt`'s locks (a span dropped with a
//! structure's record, a range of the positions' pool, what a top level holds or what a heap
//! slot shows, under the lock of what held it) and under `crate::pieces`' state (a piece's
//! span taken and dropped), never before one; under it only the heaps'
//! lock is taken (a chunk's piece taken or given back), and under that the list of what was
//! made (`crate::made`, a new heap). The submission lock is held around
//! [`send`] and never taken under [`SPARSE`]; nothing is retired under it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

/// D3D12's tile.
const TILE: u64 = D3D12_TILED_RESOURCE_TILE_SIZE_IN_BYTES as u64;

/// How long a mapped chunk stands with no user before it is unmapped, in microseconds.
const IDLE_US: u64 = 2_000_000;

/// What a buffer is for, for the counts.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Class {
    /// The positions' pool.
    Positions = 0,
    /// The title's structure memory.
    Structures = 1,
    /// The buffers of streamed geometry's pieces.
    Geometry = 2,
}

/// How many [`Class`]es there are.
const CLASSES: usize = 3;

impl Class {
    /// The pool of the memory account its chunks' memory is counted in.
    fn pool(self) -> crate::hostmem::Pool {
        match self {
            Class::Positions | Class::Structures => crate::hostmem::Pool::RayTracing,
            Class::Geometry => crate::hostmem::Pool::Geometry,
        }
    }

    /// The least tiled resources tier a buffer of it is reserved at: where nothing touches a
    /// chunk that is not mapped, the first; where a read or a late write may (module comment,
    /// the pieces' buffers), the second.
    fn tier(self) -> i32 {
        match self {
            Class::Positions | Class::Structures => D3D12_TILED_RESOURCES_TIER_1.0,
            Class::Geometry => D3D12_TILED_RESOURCES_TIER_2.0,
        }
    }

    /// Segregated card tile heap pool backing chunks of this class (`crate::heaps::Kind`):
    /// fixed-size RT chunks (`Positions` / `Structures`) live in segregated 4 MiB heaps that
    /// release immediately when empty, while `Geometry` chunks live in their own tile pool.
    fn tile_kind(self) -> crate::heaps::Kind {
        match self {
            Class::Positions | Class::Structures => crate::heaps::Kind::CardTilesFixed,
            Class::Geometry => crate::heaps::Kind::CardGeometryTiles,
        }
    }
}

/// A reserved buffer, mapped where it is used. Its memory is let go when the last holder drops
/// it: the owner and every [`Span`] of it.
pub(crate) struct Sparse {
    id: u64,
    resource: ID3D12Resource,
    width: u64,
    /// A chunk's bytes: whole tiles.
    chunk: u64,
    class: Class,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Sparse {}
// SAFETY: as above.
unsafe impl Sync for Sparse {}

/// Chunks `first` to `last` of a [`Sparse`] in use: mapped from the next submission on, and not
/// unmapped while the span is held.
pub(crate) struct Span {
    sparse: Arc<Sparse>,
    first: u32,
    last: u32,
}

/// A chunk with memory: its users, its piece, whether its mapping was sent, and since when it
/// has had no user (the time its last user went, in [`crate::host::now_us`]'s microseconds).
struct Chunk {
    users: u32,
    tiles: crate::heaps::Tiles,
    mapped: bool,
    idle_at: Option<u64>,
}

/// A buffer alive, by its id: its chunks with memory, by index. `dead`: its owner and spans are
/// gone; its mapped chunks are mapped to NULL at the next [`send`], then it goes.
struct Entry {
    resource: ID3D12Resource,
    chunk: u64,
    width: u64,
    class: Class,
    chunks: BTreeMap<u32, Chunk>,
    dead: bool,
}

/// The buffers alive and the work for the next [`send`]: chunks taken (to be mapped), chunks
/// whose last user went (by that time, oldest first; one used again since is passed over), and
/// buffers ended with chunks mapped.
struct Registry {
    buffers: BTreeMap<u64, Entry>,
    next: u64,
    to_map: BTreeSet<(u64, u32)>,
    idle: VecDeque<(u64, u64, u32)>,
    dead: Vec<u64>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Registry {}

static SPARSE: Mutex<Registry> =
    Mutex::new(Registry { buffers: BTreeMap::new(), next: 0, to_map: BTreeSet::new(), idle: VecDeque::new(), dead: Vec::new() });

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    SPARSE.lock().unwrap_or_else(|e| e.into_inner())
}

/// When [`send`] next has work, in [`crate::host::now_us`]'s microseconds: [`DUE_NOW`] with a
/// chunk to map or a buffer ended, else when the oldest idle entry has stood for [`IDLE_US`],
/// else [`DUE_NEVER`]. Written under [`SPARSE`]'s lock, read without it: a send before then
/// would find nothing to do, so it does not take the lock.
static DUE: AtomicU64 = AtomicU64::new(DUE_NEVER);
const DUE_NOW: u64 = 0;
const DUE_NEVER: u64 = u64::MAX;

/// What [`DUE`] is for a registry with work to send at once (`now`), or whose oldest idle
/// entry is of the time `oldest`.
fn due(now: bool, oldest: Option<u64>) -> u64 {
    if now { DUE_NOW } else { oldest.map_or(DUE_NEVER, |at| at.saturating_add(IDLE_US)) }
}

/// The device's tiled resources tier, asked once (-1: not yet).
static TIER: AtomicI32 = AtomicI32::new(-1);

/// Per [`Class`]: reserved buffers alive, their bytes, bytes of chunks with memory, chunks
/// mapped; buffers made whole in place of reserved ones and spans refused for want of heap
/// memory, since the start; chunks mapped and unmapped since the last report.
static BUFFERS: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static RESERVED: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static HELD: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static MAPPED: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static WHOLE: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static REFUSED: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static MAPS: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static UNMAPS: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];

/// Since the last copy/sparse report line (`crate::host::copy_line`): geometry
/// tile submissions by kind (map-only, unmap-only, combined), RT tile
/// submissions, per-buffer `copy_fence` -> `UpdateTileMappings` waits and
/// zero-bubble elisions, `UpdateTileMappings` -> `copy_queue` signals,
/// async-compute reader joins before unmaps, and multi-queue fence-gated
/// retirement batches (with any reaper fence waits).
static GEOM_MAP_ONLY: AtomicU64 = AtomicU64::new(0);
static GEOM_UNMAP_ONLY: AtomicU64 = AtomicU64::new(0);
static GEOM_COMBINED: AtomicU64 = AtomicU64::new(0);
static RT_SENDS: AtomicU64 = AtomicU64::new(0);
static COPY_TO_TILE_WAITS: AtomicU64 = AtomicU64::new(0);
static COPY_TO_TILE_ELIDED: AtomicU64 = AtomicU64::new(0);
static TILE_TO_COPY_SIGNALS: AtomicU64 = AtomicU64::new(0);
static COMPUTE_JOINS: AtomicU64 = AtomicU64::new(0);
static FENCE_RETIREMENTS: AtomicU64 = AtomicU64::new(0);
static FENCE_RETIRE_WAITS: AtomicU64 = AtomicU64::new(0);

const SPARSE_GEOM_SYNC_WORDS: [&str; 8] = ["0", "off", "false", "no", "1", "on", "true", "yes"];

/// [`geom_sync`] for a value read: on unless explicitly set to an off word.
pub(crate) fn parse_sparse_geom_sync(value: Option<&std::ffi::OsStr>) -> bool {
    !matches!(
        vx_core::switch::word_in("VICTORYX_SPARSE_GEOM_SYNC", value, &SPARSE_GEOM_SYNC_WORDS),
        Some("0" | "off" | "false" | "no")
    )
}

/// Whether per-buffer geometry copy/tile queue ordering and multi-queue
/// fence-gated tile retirement are active (`VICTORYX_SPARSE_GEOM_SYNC`, on by default).
pub(crate) fn geom_sync() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_sparse_geom_sync(std::env::var_os("VICTORYX_SPARSE_GEOM_SYNC").as_deref());
        tracing::info!(
            on,
            "sparse: per-buffer geometry copy/tile queue ordering and multi-queue fence retirement \
             (VICTORYX_SPARSE_GEOM_SYNC=0 disables)"
        );
        on
    })
}

pub(crate) fn note_copy_to_tile_wait() {
    COPY_TO_TILE_WAITS.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn note_copy_to_tile_elided() {
    COPY_TO_TILE_ELIDED.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn note_tile_to_copy_signal() {
    TILE_TO_COPY_SIGNALS.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn note_compute_join() {
    COMPUTE_JOINS.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn note_fence_retirement() {
    FENCE_RETIREMENTS.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn note_fence_retire_wait() {
    FENCE_RETIRE_WAITS.fetch_add(1, Ordering::Relaxed);
}

/// Sparse queue-ordering and retirement counters drained per report interval.
pub(crate) struct SyncCounts {
    pub(crate) geom_map_only: u64,
    pub(crate) geom_unmap_only: u64,
    pub(crate) geom_combined: u64,
    pub(crate) rt_sends: u64,
    pub(crate) copy_to_tile_waits: u64,
    pub(crate) copy_to_tile_elided: u64,
    pub(crate) tile_to_copy_signals: u64,
    pub(crate) compute_joins: u64,
    pub(crate) fence_retirements: u64,
    pub(crate) fence_retire_waits: u64,
}

impl SyncCounts {
    pub(crate) fn any(&self) -> bool {
        self.geom_map_only != 0
            || self.geom_unmap_only != 0
            || self.geom_combined != 0
            || self.rt_sends != 0
            || self.copy_to_tile_waits != 0
            || self.copy_to_tile_elided != 0
            || self.tile_to_copy_signals != 0
            || self.compute_joins != 0
            || self.fence_retirements != 0
            || self.fence_retire_waits != 0
    }
}

pub(crate) fn take_sync_counts() -> SyncCounts {
    SyncCounts {
        geom_map_only: GEOM_MAP_ONLY.swap(0, Ordering::Relaxed),
        geom_unmap_only: GEOM_UNMAP_ONLY.swap(0, Ordering::Relaxed),
        geom_combined: GEOM_COMBINED.swap(0, Ordering::Relaxed),
        rt_sends: RT_SENDS.swap(0, Ordering::Relaxed),
        copy_to_tile_waits: COPY_TO_TILE_WAITS.swap(0, Ordering::Relaxed),
        copy_to_tile_elided: COPY_TO_TILE_ELIDED.swap(0, Ordering::Relaxed),
        tile_to_copy_signals: TILE_TO_COPY_SIGNALS.swap(0, Ordering::Relaxed),
        compute_joins: COMPUTE_JOINS.swap(0, Ordering::Relaxed),
        fence_retirements: FENCE_RETIREMENTS.swap(0, Ordering::Relaxed),
        fence_retire_waits: FENCE_RETIRE_WAITS.swap(0, Ordering::Relaxed),
    }
}

/// The device's tiled resources tier (0 where it is not known).
fn tier(device: &ID3D12Device) -> i32 {
    let known = TIER.load(Ordering::Relaxed);
    if known >= 0 {
        return known;
    }
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    // SAFETY: a plain query into a struct of its size.
    let asked = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&raw mut options).cast(), size_of_val(&options) as u32)
    };
    let mut tier = if asked.is_ok() { options.TiledResourcesTier.0 } else { 0 };
    // `VICTORYX_RT_WHOLE`: the buffers are made whole whatever the device has, for a frame
    // capture: a replay builds the structures again in buffers it maps itself, and one of a
    // capture with reserved buffers stopped the card in a structure build (NVIDIA Nsight
    // Graphics 2026.4 under Proton; whether the mappings are why is not shown).
    // `VICTORYX_WINE_NO_SPARSE` (on by default under Wine; `=0` turns it off): no reserved
    // buffers. A session on an RTX 5070 Ti (driver 620.73, Proton + vkd3d) ended with the
    // whole PC down, the kernel saying `intermapRegisterDmaMapping: Failed to insert new
    // mapping node` and `gpu_vaspace.c:1846/4155` asserts: the GPU virtual address space
    // map/unmap paths that vkd3d's sparse binding (UpdateTileMappings -> vkQueueBindSparse)
    // drives at every chunk map/unmap. Whole buffers take no such path.
    let no_sparse = match std::env::var("VICTORYX_WINE_NO_SPARSE") {
        Ok(v) => v != "0",
        Err(_) => crate::host::on_wine(),
    };
    if tier >= D3D12_TILED_RESOURCES_TIER_1.0 && no_sparse {
        tracing::warn!(
            tier,
            "VICTORYX_WINE_NO_SPARSE: no reserved buffers (NVIDIA GPU VA mapping crash under Wine); ray tracing's \
             structure memory, positions' pool and streamed geometry's buffers are made whole (VICTORYX_WINE_NO_SPARSE=0 to undo)"
        );
        tier = 0;
        TIER.store(tier, Ordering::Relaxed);
        return tier;
    }
    if tier >= D3D12_TILED_RESOURCES_TIER_1.0 && vx_core::switch::on("VICTORYX_RT_WHOLE") {
        tracing::info!(
            tier,
            "VICTORYX_RT_WHOLE: ray tracing's structure memory and positions' pool are made whole although the host \
             device has tiled resources"
        );
        tier = 0;
        TIER.store(tier, Ordering::Relaxed);
        return tier;
    }
    TIER.store(tier, Ordering::Relaxed);
    if tier < D3D12_TILED_RESOURCES_TIER_1.0 {
        tracing::warn!(
            tier,
            "no tiled resources on the host device: ray tracing's structure memory and positions' pool and the buffers of \
             streamed geometry are made whole"
        );
    } else {
        tracing::info!(
            tier,
            "tiled resources on the host device: ray tracing's structure memory and positions' pool are reserved buffers, \
             mapped where they are used; the buffers of streamed geometry too from tier 2"
        );
    }
    tier
}

/// A buffer of `class` was made whole where a reserved one was asked for (counted).
pub(crate) fn whole(class: Class) {
    WHOLE[class as usize].fetch_add(1, Ordering::Relaxed);
}

/// Round a non-empty byte width up to whole chunks without overflowing.
fn round_up_to_chunk(size: u64, chunk: u64) -> Option<u64> {
    if chunk == 0 {
        return None;
    }
    let size = size.max(1);
    let remainder = size % chunk;
    if remainder == 0 {
        Some(size)
    } else {
        size.checked_add(chunk - remainder)
    }
}

/// The inclusive chunk range touched by a byte span, clamped to the buffer.
fn span_chunks(width: u64, chunk: u64, at: u64, len: u64) -> Option<(u32, u32)> {
    if chunk == 0 || at >= width {
        return None;
    }
    // A zero-length use still holds the byte at `at`. Saturation makes an
    // oversized range cover the remaining buffer instead of wrapping back
    // to an earlier chunk.
    let end = at.saturating_add(len.max(1)).min(width);
    Some(((at / chunk) as u32, ((end - 1) / chunk) as u32))
}

/// Dedicated VRAM threshold for committing streamed geometry buffers whole:
/// 14 GiB.
///
/// Using 14 GiB instead of an exact `16 << 30` includes 16 GB GPUs whose
/// driver/OS reserves a few dozen MiB (~16,064–16,338 MiB reported), while
/// keeping 8–12 GB GPUs on sparse tile-mapped buffers.
/// Ported from `Edynu/larp-amd-rdna` (`dfcea7b8`, `6875b5e3`, `eef0a170`; upstream #5499).
const GEOMETRY_WHOLE_VRAM: u64 = 14 << 30;
/// Minimum live WDDM process VRAM budget required to commit streamed geometry
/// buffers whole (12 GiB). When background apps shrink live WDDM budget on a
/// 16 GB GPU down to ~10.8–11.4 GiB, keeping geometry sparse prevents pushing
/// usage past `cardmem::may_place`'s 80% staging threshold (which would force
/// `staging` arenas from `GPU_UPLOAD` ReBAR VRAM into PCIe `UPLOAD`).
const GEOMETRY_WHOLE_MIN_BUDGET: u64 = 12 << 30;
/// Headroom cushion (512 MiB) preserved under the 80% `staging` placement limit
/// so committing a whole geometry buffer never starves `GPU_UPLOAD` arenas.
const GEOMETRY_WHOLE_STAGING_HEADROOM: u64 = 512 << 20;

fn parse_geometry_whole_override(value: Option<&std::ffi::OsStr>) -> Option<bool> {
    let text = value?.to_str()?.trim();
    if text.eq_ignore_ascii_case("1")
        || text.eq_ignore_ascii_case("true")
        || text.eq_ignore_ascii_case("on")
        || text.eq_ignore_ascii_case("yes")
    {
        Some(true)
    } else if text.eq_ignore_ascii_case("0")
        || text.eq_ignore_ascii_case("false")
        || text.eq_ignore_ascii_case("off")
        || text.eq_ignore_ascii_case("no")
    {
        Some(false)
    } else {
        None
    }
}

/// Explicit `VICTORYX_GEOMETRY_WHOLE=0|1` override (cached once).
/// - `Some(true)`: force whole committed geometry buffers regardless of WDDM budget.
/// - `Some(false)`: keep streamed geometry tile-mapped regardless of VRAM size.
/// - `None`: automatic (whole when dedicated VRAM >= 14 GiB and live WDDM budget
///   headroom permits without starving `staging`'s `GPU_UPLOAD` arenas).
fn geometry_whole_override() -> Option<bool> {
    static ASKED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| {
        let override_val = parse_geometry_whole_override(std::env::var_os("VICTORYX_GEOMETRY_WHOLE").as_deref());
        tracing::info!(
            override_val = ?override_val,
            "streamed geometry: large buffers whole when dedicated VRAM >= 14 GiB and live WDDM budget >= 12 GiB \
             with staging headroom (VICTORYX_GEOMETRY_WHOLE=0|1 overrides)"
        );
        override_val
    })
}

/// Whether streamed geometry of `size` bytes should be committed whole instead
/// of tile-mapped, given an optional `VICTORYX_GEOMETRY_WHOLE` override, static
/// `dedicated_vram`, and live WDDM `figures`.
#[inline]
fn geometry_whole_fits(
    override_val: Option<bool>,
    dedicated_vram: u64,
    figures: Option<crate::cardmem::Figures>,
    size: u64,
) -> bool {
    if let Some(forced) = override_val {
        return forced;
    }
    if dedicated_vram < GEOMETRY_WHOLE_VRAM {
        return false;
    }
    if let Some(f) = figures
        && f.budget > 0
    {
        if f.over_budget() || f.budget < GEOMETRY_WHOLE_MIN_BUDGET {
            return false;
        }
        // Match `cardmem::place_limit` (80% of live WDDM budget on discrete GPUs)
        // so committing this buffer whole leaves headroom for `staging` GPU_UPLOAD.
        let staging_limit = f.budget / 10 * 8;
        let projected = f.used.saturating_add(size).saturating_add(GEOMETRY_WHOLE_STAGING_HEADROOM);
        if projected > staging_limit {
            return false;
        }
    }
    true
}

impl Sparse {
    /// A reserved buffer of `size` bytes (on `chunk`, whole tiles) starting in `state`, with
    /// unordered access, nothing mapped. `None` below the tiled resources tier its class needs
    /// ([`Class::tier`]), for streamed geometry on GPUs with at least 14 GiB dedicated VRAM
    /// and sufficient live WDDM budget headroom (unless `VICTORYX_GEOMETRY_WHOLE=0|1` overrides),
    /// or where it cannot be made (said once): the caller makes the buffer whole.
    pub(crate) fn new(size: u64, chunk: u64, state: D3D12_RESOURCE_STATES, class: Class) -> Option<Arc<Sparse>> {
        let host = crate::host::host()?;
        if class == Class::Geometry {
            let override_val = geometry_whole_override();
            let vram = host.adapter_memory();
            let figures = crate::cardmem::figures();
            if geometry_whole_fits(override_val, vram, figures, size) {
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| {
                    tracing::info!(
                        vram_mb = vram >> 20,
                        budget_mb = figures.map_or(0, |f| f.budget >> 20),
                        used_mb = figures.map_or(0, |f| f.used >> 20),
                        "streamed geometry: buffers committed whole in VRAM, not tile-mapped \
                         (dedicated VRAM >= 14 GiB and WDDM headroom sufficient)"
                    );
                });
                return None;
            } else if override_val.is_none() && vram >= GEOMETRY_WHOLE_VRAM {
                static SAID_GUARD: std::sync::Once = std::sync::Once::new();
                SAID_GUARD.call_once(|| {
                    tracing::info!(
                        vram_mb = vram >> 20,
                        budget_mb = figures.map_or(0, |f| f.budget >> 20),
                        used_mb = figures.map_or(0, |f| f.used >> 20),
                        size_mb = size >> 20,
                        "streamed geometry: keeping buffer tile-mapped due to reduced live WDDM budget/headroom \
                         (preserving GPU_UPLOAD staging headroom; VICTORYX_GEOMETRY_WHOLE=1 forces whole)"
                    );
                });
            }
        }
        if tier(&host.device) < class.tier() || chunk == 0 || !chunk.is_multiple_of(TILE) {
            return None;
        }
        let width = round_up_to_chunk(size, chunk)?;
        if width / chunk > u64::from(u32::MAX) {
            return None;
        }
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: width,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a buffer.
        let r = unsafe { host.device.CreateReservedResource(&desc, state, None, &mut made) };
        let Some(resource) = r.as_ref().ok().and(made) else {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(error = ?r.err(), size, "a reserved buffer could not be made: made whole instead (said once)");
            });
            return None;
        };
        let id = {
            let mut r = registry();
            let id = r.next;
            r.next += 1;
            r.buffers.insert(
                id,
                Entry { resource: resource.clone(), chunk, width, class, chunks: BTreeMap::new(), dead: false },
            );
            id
        };
        BUFFERS[class as usize].fetch_add(1, Ordering::Relaxed);
        RESERVED[class as usize].fetch_add(width, Ordering::Relaxed);
        Some(Arc::new(Sparse { id, resource, width, chunk, class }))
    }

    /// The buffer (its width the size asked for, on its chunk).
    pub(crate) fn resource(&self) -> &ID3D12Resource {
        &self.resource
    }

    /// A span of the `len` bytes at `at` (from its start): every chunk they touch counts a user
    /// more, and one with no memory takes a piece of a heap now. `None` (counted, said once)
    /// where a piece cannot be had: nothing is taken. `None` too for bytes past its end (not
    /// reached: its users' ranges lie in it).
    pub(crate) fn span(self: &Arc<Self>, at: u64, len: u64) -> Option<Span> {
        let (first, last) = span_chunks(self.width, self.chunk, at, len)?;
        let host = crate::host::host()?;
        let mut r = registry();
        let Registry { buffers, to_map, .. } = &mut *r;
        let entry = buffers.get_mut(&self.id)?;
        for c in first..=last {
            if let Some(k) = entry.chunks.get_mut(&c) {
                k.users += 1;
                k.idle_at = None;
                continue;
            }
            match crate::heaps::tiles(&host.device, self.class.tile_kind(), self.class.pool(), self.chunk) {
                Some(tiles) => {
                    entry.chunks.insert(c, Chunk { users: 1, tiles, mapped: false, idle_at: None });
                    to_map.insert((self.id, c));
                    HELD[self.class as usize].fetch_add(self.chunk, Ordering::Relaxed);
                }
                None => {
                    if c > first {
                        release(&mut r, self.id, first, c - 1);
                    }
                    REFUSED[self.class as usize].fetch_add(1, Ordering::Relaxed);
                    static SAID: std::sync::Once = std::sync::Once::new();
                    SAID.call_once(|| {
                        tracing::warn!(
                            bytes = self.chunk,
                            "no heap memory for a chunk of a reserved buffer: what would use it is refused (said once, \
                             counted)"
                        );
                    });
                    return None;
                }
            }
        }
        if !r.to_map.is_empty() {
            DUE.store(DUE_NOW, Ordering::Release);
        }
        Some(Span { sparse: self.clone(), first, last })
    }
}

impl Drop for Sparse {
    /// Its chunks that are not mapped give their pieces back now; those mapped are mapped to
    /// NULL at the next [`send`], and the buffer goes then. (No span of it is left: each holds
    /// it.)
    fn drop(&mut self) {
        let ended = {
            let mut r = registry();
            let Some(entry) = r.buffers.get_mut(&self.id) else { return };
            let before = entry.chunks.len() as u64;
            entry.chunks.retain(|_, k| k.mapped);
            let freed = before - entry.chunks.len() as u64;
            HELD[self.class as usize].fetch_sub(freed * self.chunk, Ordering::Relaxed);
            if entry.chunks.is_empty() {
                RESERVED[self.class as usize].fetch_sub(self.width, Ordering::Relaxed);
                BUFFERS[self.class as usize].fetch_sub(1, Ordering::Relaxed);
                r.buffers.remove(&self.id).map(|e| e.resource)
            } else {
                entry.dead = true;
                r.dead.push(self.id);
                DUE.store(DUE_NOW, Ordering::Release);
                None
            }
        };
        // (a submission running now may have used it)
        if let Some(resource) = ended {
            if geom_sync()
                && let Some(host) = crate::host::host()
            {
                host.retire_dropped_sparse(resource);
            } else {
                crate::host::retire_release(0, resource);
            }
        }
    }
}

impl Span {
    /// Its chunks: the buffer's id, the first and the last.
    pub(crate) fn chunks(&self) -> (u64, u32, u32) {
        (self.sparse.id, self.first, self.last)
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        release(&mut registry(), self.sparse.id, self.first, self.last);
    }
}

/// Chunks `first` to `last` of buffer `id` count a user less (under [`SPARSE`]'s lock). One
/// left with none gives its piece back if it is not mapped (nothing on a queue maps it), else
/// stands idle from now.
fn release(r: &mut Registry, id: u64, first: u32, last: u32) {
    let Registry { buffers, to_map, idle, .. } = r;
    let Some(entry) = buffers.get_mut(&id) else { return };
    let now = crate::host::now_us();
    for c in first..=last {
        let Some(k) = entry.chunks.get_mut(&c) else { continue };
        k.users = k.users.saturating_sub(1);
        if k.users > 0 {
            continue;
        }
        if k.mapped {
            k.idle_at = Some(now);
            idle.push_back((now, id, c));
            // (sooner work already due stays so)
            DUE.fetch_min(due(false, Some(now)), Ordering::Release);
        } else {
            entry.chunks.remove(&c);
            to_map.remove(&(id, c));
            HELD[entry.class as usize].fetch_sub(entry.chunk, Ordering::Relaxed);
        }
    }
}

/// A mapping to send: tiles of `resource` from `tile`, `tiles` of them, to a heap's tiles from
/// the second of `heap`, or to NULL.
struct Op {
    resource: ID3D12Resource,
    tile: u32,
    tiles: u32,
    heap: Option<(ID3D12Heap, u32)>,
}

/// The buffers' queue operations, ahead of the lists of the submission being prepared
/// (`Host::submit`, under the submission lock): every taken chunk mapped; every chunk idle for
/// [`IDLE_US`], and every mapped chunk of a buffer that ended, mapped to NULL, its piece going
/// back once this submission has finished (and an ended buffer with it).
pub(crate) fn send(host: &crate::host::Host) {
    let next = DUE.load(Ordering::Acquire);
    if next == DUE_NEVER {
        return;
    }
    let now = crate::host::now_us();
    if now < next {
        return;
    }
    let (mut maps, mut unmaps) = (Vec::new(), Vec::new());
    let mut geom_map_targets: Vec<usize> = Vec::new();
    let mut geom_unmap_targets: Vec<usize> = Vec::new();
    let mut rt_touched = false;
    let push_unique = |targets: &mut Vec<usize>, raw: usize| {
        if !targets.contains(&raw) {
            targets.push(raw);
        }
    };
    let mut back: Vec<crate::heaps::Tiles> = Vec::new();
    let mut ended: Vec<ID3D12Resource> = Vec::new();
    {
        let mut r = registry();
        let Registry { buffers, to_map, idle, dead, .. } = &mut *r;
        for (id, c) in std::mem::take(to_map) {
            let Some(e) = buffers.get_mut(&id) else { continue };
            let Some(k) = e.chunks.get_mut(&c) else { continue };
            if k.mapped {
                continue;
            }
            k.mapped = true;
            if e.class == Class::Geometry {
                push_unique(&mut geom_map_targets, e.resource.as_raw() as usize);
            } else {
                rt_touched = true;
            }
            let tiles = (e.chunk / TILE) as u32;
            maps.push(Op {
                resource: e.resource.clone(),
                tile: c * tiles,
                tiles,
                heap: Some((k.tiles.heap().clone(), (k.tiles.at() / TILE) as u32)),
            });
            MAPPED[e.class as usize].fetch_add(1, Ordering::Relaxed);
            MAPS[e.class as usize].fetch_add(1, Ordering::Relaxed);
        }
        while let Some(&(at, id, c)) = idle.front() {
            if at + IDLE_US > now {
                break;
            }
            idle.pop_front();
            let Some(e) = buffers.get_mut(&id).filter(|e| !e.dead) else { continue };
            if !e.chunks.get(&c).is_some_and(|k| k.mapped && k.users == 0 && k.idle_at == Some(at)) {
                continue;
            }
            let Some(k) = e.chunks.remove(&c) else { continue };
            if e.class == Class::Geometry {
                push_unique(&mut geom_unmap_targets, e.resource.as_raw() as usize);
            } else {
                rt_touched = true;
            }
            let tiles = (e.chunk / TILE) as u32;
            unmaps.push(Op { resource: e.resource.clone(), tile: c * tiles, tiles, heap: None });
            back.push(k.tiles);
            let class = e.class as usize;
            MAPPED[class].fetch_sub(1, Ordering::Relaxed);
            UNMAPS[class].fetch_add(1, Ordering::Relaxed);
            HELD[class].fetch_sub(e.chunk, Ordering::Relaxed);
        }
        for id in std::mem::take(dead) {
            let Some(e) = buffers.remove(&id) else { continue };
            if e.class == Class::Geometry {
                push_unique(&mut geom_unmap_targets, e.resource.as_raw() as usize);
            } else {
                rt_touched = true;
            }
            let (tiles, class) = ((e.chunk / TILE) as u32, e.class as usize);
            for (c, k) in e.chunks {
                unmaps.push(Op { resource: e.resource.clone(), tile: c * tiles, tiles, heap: None });
                back.push(k.tiles);
                MAPPED[class].fetch_sub(1, Ordering::Relaxed);
                UNMAPS[class].fetch_add(1, Ordering::Relaxed);
                HELD[class].fetch_sub(e.chunk, Ordering::Relaxed);
            }
            RESERVED[class].fetch_sub(e.width, Ordering::Relaxed);
            BUFFERS[class].fetch_sub(1, Ordering::Relaxed);
            ended.push(e.resource);
        }
        let at_once = !to_map.is_empty() || !dead.is_empty();
        DUE.store(due(at_once, idle.front().map(|&(at, ..)| at)), Ordering::Release);
    }
    let geom_maps = !geom_map_targets.is_empty();
    let geom_unmaps = !geom_unmap_targets.is_empty();
    match (geom_maps, geom_unmaps) {
        (true, false) => {
            GEOM_MAP_ONLY.fetch_add(1, Ordering::Relaxed);
        }
        (false, true) => {
            GEOM_UNMAP_ONLY.fetch_add(1, Ordering::Relaxed);
        }
        (true, true) => {
            GEOM_COMBINED.fetch_add(1, Ordering::Relaxed);
        }
        (false, false) => {}
    }
    if rt_touched {
        RT_SENDS.fetch_add(1, Ordering::Relaxed);
    }
    if geom_sync() {
        let (mut compute_val, mut copy_val) = (0u64, 0u64);
        if !unmaps.is_empty() {
            (compute_val, copy_val) =
                host.sparse_unmaps_send(&geom_unmap_targets, |queue| update(queue, &mut unmaps));
        }
        if !maps.is_empty() {
            host.sparse_maps_send(&geom_map_targets, |queue| update(queue, &mut maps));
        }
        let need_retire = !back.is_empty() || !ended.is_empty();
        let geom_touched = geom_maps || geom_unmaps;
        let tiles_val = if geom_touched || need_retire {
            host.signal_tiles_fence(geom_touched)
        } else {
            0
        };
        // The buffers before their pieces: no buffer left maps a piece given back.
        if need_retire {
            host.retire_sparse(tiles_val, compute_val, copy_val, ended, back);
        }
    } else {
        if !unmaps.is_empty() {
            host.tiles_send(true, |queue| update(queue, &mut unmaps));
        }
        if !maps.is_empty() {
            host.tiles_send(false, |queue| update(queue, &mut maps));
        }
        if geom_maps {
            host.geometry_tiles_sent();
        }
        // The buffers before their pieces: no buffer left maps a piece given back.
        if !back.is_empty() || !ended.is_empty() {
            crate::host::retire_release(0, (ended, back));
        }
    }
}

/// One region of an `UpdateTileMappings` call: `tiles` tiles of the buffer from `tile`, mapped
/// to the heap's tiles from `at`, or to NULL (`at` is `None`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Run {
    tile: u32,
    tiles: u32,
    at: Option<u32>,
}

/// `runs`, sorted by `tile`, with each run that starts where the one before it ends, and whose
/// heap tiles follow on from that one's too (or both map to NULL), joined into it. One region
/// maps the same tiles to the same memory as the two did, and the driver walks one range in
/// place of two: a burst of streamed pieces maps many neighbouring chunks of one buffer in one
/// submission. Runs that overlap, or touch only in the buffer, stay apart.
///
/// Ported from `skuza-oss/vodka` `468eb24` (GPL-3.0-or-later).
fn merge_runs(runs: impl IntoIterator<Item = Run>) -> Vec<Run> {
    let mut out: Vec<Run> = Vec::new();
    for run in runs {
        if let Some(last) = out.last_mut()
            && last.tile.checked_add(last.tiles) == Some(run.tile)
            && let Some(tiles) = last.tiles.checked_add(run.tiles)
        {
            let follows = match (last.at, run.at) {
                (None, None) => true,
                (Some(a), Some(b)) => a.checked_add(last.tiles) == Some(b),
                _ => false,
            };
            if follows {
                last.tiles = tiles;
                continue;
            }
        }
        out.push(run);
    }
    out
}

/// Whether [`update`] joins neighbouring runs ([`merge_runs`]): on unless
/// `VICTORYX_SPARSE_COALESCE` is an off word, which keeps one region a chunk as before.
fn merging() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let off = vx_core::switch::word(
            "VICTORYX_SPARSE_COALESCE",
            &["0", "off", "false", "no", "1", "on", "true", "yes"],
        )
        .is_some_and(|w| matches!(w, "0" | "off" | "false" | "no"));
        if off {
            tracing::info!("sparse: one tile region a chunk (VICTORYX_SPARSE_COALESCE=0)");
        }
        !off
    })
}

/// `ops` on `queue`: one `UpdateTileMappings` a buffer and heap (to NULL: a buffer).
fn update(queue: &ID3D12CommandQueue, ops: &mut [Op]) {
    let key = |o: &Op| (o.resource.as_raw() as usize, o.heap.as_ref().map_or(0, |h| h.0.as_raw() as usize));
    let merge = merging();
    if merge {
        // Within a group the order of the runs does not matter: a send maps a chunk at most
        // once (`Chunk::mapped`) and unmaps it at most once, so no two runs of one group
        // overlap. Sorting by tile puts neighbours next to each other.
        ops.sort_by_key(|o| (key(o), o.tile));
    } else {
        ops.sort_by_key(key);
    }
    for group in ops.chunk_by(|a, b| key(a) == key(b)) {
        let runs = group.iter().map(|o| Run { tile: o.tile, tiles: o.tiles, at: o.heap.as_ref().map(|h| h.1) });
        let runs: Vec<Run> = if merge { merge_runs(runs) } else { runs.collect() };
        let coords: Vec<D3D12_TILED_RESOURCE_COORDINATE> =
            runs.iter().map(|r| D3D12_TILED_RESOURCE_COORDINATE { X: r.tile, Y: 0, Z: 0, Subresource: 0 }).collect();
        let sizes: Vec<D3D12_TILE_REGION_SIZE> =
            runs.iter().map(|r| D3D12_TILE_REGION_SIZE { NumTiles: r.tiles, UseBox: false.into(), ..Default::default() }).collect();
        let flags: Vec<D3D12_TILE_RANGE_FLAGS> = runs
            .iter()
            .map(|r| if r.at.is_some() { D3D12_TILE_RANGE_FLAG_NONE } else { D3D12_TILE_RANGE_FLAG_NULL })
            .collect();
        let offsets: Vec<u32> = runs.iter().map(|r| r.at.unwrap_or(0)).collect();
        let counts: Vec<u32> = runs.iter().map(|r| r.tiles).collect();
        let n = runs.len() as u32;
        // SAFETY: our queue, a live reserved buffer and heap; arrays of `n` each; the regions lie
        // in the buffer and the heap ranges in the heap (pieces of it).
        unsafe {
            queue.UpdateTileMappings(
                &group[0].resource,
                n,
                Some(coords.as_ptr()),
                Some(sizes.as_ptr()),
                group[0].heap.as_ref().map(|h| &h.0),
                n,
                Some(flags.as_ptr()),
                Some(offsets.as_ptr()),
                Some(counts.as_ptr()),
                D3D12_TILE_MAPPING_FLAG_NONE,
            );
        }
    }
}

/// A class's counts for the ray-tracing report.
#[cfg(feature = "diagnostics")]
pub(crate) struct Counts {
    /// The device's tiled resources tier (0: none, or not asked yet).
    pub(crate) tier: i32,
    /// Reserved buffers alive, their bytes, bytes with memory (chunks taken or mapped), chunks
    /// mapped.
    pub(crate) buffers: u64,
    pub(crate) reserved: u64,
    pub(crate) held: u64,
    pub(crate) mapped: u64,
    /// Since the start: buffers made whole in place of reserved ones, spans refused for want
    /// of heap memory.
    pub(crate) whole: u64,
    pub(crate) refused: u64,
    /// Since the last report: chunks mapped, unmapped.
    pub(crate) maps: u64,
    pub(crate) unmaps: u64,
}

/// [`Counts`] of `class` (the report takes those since the last).
#[cfg(feature = "diagnostics")]
pub(crate) fn counts(class: Class) -> Counts {
    let i = class as usize;
    let get = |a: &[AtomicU64; CLASSES]| a[i].load(Ordering::Relaxed);
    Counts {
        tier: TIER.load(Ordering::Relaxed).max(0),
        buffers: get(&BUFFERS),
        reserved: get(&RESERVED),
        held: get(&HELD),
        mapped: get(&MAPPED),
        whole: get(&WHOLE),
        refused: get(&REFUSED),
        maps: MAPS[i].swap(0, Ordering::Relaxed),
        unmaps: UNMAPS[i].swap(0, Ordering::Relaxed),
    }
}

#[cfg(test)]
mod span_tests {
    use std::ffi::OsStr;

    use crate::cardmem::Figures;

    use super::{geometry_whole_fits, parse_geometry_whole_override, round_up_to_chunk, span_chunks};

    const MIB: u64 = 1 << 20;
    const GIB: u64 = 1 << 30;

    #[test]
    fn geometry_whole_threshold_includes_16gb_cards_with_os_reserve_and_excludes_12gb() {
        // Without live WDDM figures, falls back to static 14 GiB dedicated VRAM threshold.
        assert!(!geometry_whole_fits(None, 0, None, 256 * MIB));
        assert!(!geometry_whole_fits(None, 8 * GIB, None, 256 * MIB));
        assert!(!geometry_whole_fits(None, 12 * GIB, None, 256 * MIB));
        assert!(!geometry_whole_fits(None, 14 * GIB - 1, None, 256 * MIB));
        assert!(geometry_whole_fits(None, 14 * GIB, None, 256 * MIB));
        assert!(geometry_whole_fits(None, 16_064 * MIB, None, 256 * MIB));
        assert!(geometry_whole_fits(None, 16_338 * MIB, None, 256 * MIB));
        assert!(geometry_whole_fits(None, 24 * GIB, None, 256 * MIB));
    }

    #[test]
    fn geometry_whole_guards_against_dynamic_wddm_budget_drops_and_respects_overrides() {
        let fig = |budget, used| Some(Figures { budget, system: budget, used });
        // 16 GB card with shrunk live WDDM budget (10.8-11.4 GiB from background apps) -> stays sparse!
        assert!(!geometry_whole_fits(None, 16 * GIB, fig(10_800 * MIB, 4 * GIB), 256 * MIB));
        assert!(!geometry_whole_fits(None, 16 * GIB, fig(11_400 * MIB, 4 * GIB), 256 * MIB));
        assert!(!geometry_whole_fits(None, 16 * GIB, fig(12 * GIB - 1, 4 * GIB), 256 * MIB));
        // Healthy 14.5 GiB WDDM budget with ample headroom under 80% staging limit (11.6 GiB) -> commits whole.
        assert!(geometry_whole_fits(None, 16 * GIB, fig(14_848 * MIB, 5 * GIB), 512 * MIB));
        // Healthy 13.5 GiB WDDM budget (80% limit = 10.8 GiB), but used=10.0 GiB + 512 MiB + 512 MiB headroom > 10.8 GiB -> stays sparse.
        assert!(!geometry_whole_fits(None, 16 * GIB, fig(13_824 * MIB, 10 * GIB), 512 * MIB));
        // Over-budget always stays sparse under auto mode.
        assert!(!geometry_whole_fits(None, 24 * GIB, fig(20 * GIB, 21 * GIB), 256 * MIB));
        // Explicit VICTORYX_GEOMETRY_WHOLE=0|1 overrides always win.
        assert!(geometry_whole_fits(Some(true), 8 * GIB, fig(6 * GIB, 5 * GIB), 512 * MIB));
        assert!(geometry_whole_fits(Some(true), 16 * GIB, fig(10_800 * MIB, 10 * GIB), 512 * MIB));
        assert!(!geometry_whole_fits(Some(false), 24 * GIB, fig(22 * GIB, 2 * GIB), 256 * MIB));
        // Override parser handles 0/1/off/on/false/true/no/yes cleanly.
        assert_eq!(parse_geometry_whole_override(None), None);
        assert_eq!(parse_geometry_whole_override(Some(OsStr::new("0"))), Some(false));
        assert_eq!(parse_geometry_whole_override(Some(OsStr::new(" off "))), Some(false));
        assert_eq!(parse_geometry_whole_override(Some(OsStr::new("1"))), Some(true));
        assert_eq!(parse_geometry_whole_override(Some(OsStr::new("TRUE"))), Some(true));
        assert_eq!(parse_geometry_whole_override(Some(OsStr::new("invalid"))), None);
    }

    #[test]
    fn rounds_nonempty_width_without_overflow() {
        assert_eq!(round_up_to_chunk(0, 4), Some(4));
        assert_eq!(round_up_to_chunk(4, 4), Some(4));
        assert_eq!(round_up_to_chunk(5, 4), Some(8));
        assert_eq!(round_up_to_chunk(u64::MAX, 4), None);
        assert_eq!(round_up_to_chunk(1, 0), None);
    }

    #[test]
    fn span_uses_one_byte_for_zero_length_and_clamps_to_width() {
        assert_eq!(span_chunks(16, 4, 3, 0), Some((0, 0)));
        assert_eq!(span_chunks(16, 4, 3, 2), Some((0, 1)));
        assert_eq!(span_chunks(16, 4, 12, 100), Some((3, 3)));
        assert_eq!(span_chunks(16, 4, 16, 1), None);
    }

    #[test]
    fn overflowing_span_end_saturates_at_buffer_end() {
        assert_eq!(span_chunks(16, 4, 15, u64::MAX), Some((3, 3)));
        assert_eq!(span_chunks(16, 4, 8, u64::MAX), Some((2, 3)));
    }
}

#[cfg(test)]
mod due_tests {
    use super::{DUE_NEVER, DUE_NOW, IDLE_US, due};

    #[test]
    fn work_to_send_at_once_is_due_whatever_stands_idle() {
        assert_eq!(due(true, None), DUE_NOW);
        assert_eq!(due(true, Some(5)), DUE_NOW);
        assert_eq!(due(false, None), DUE_NEVER);
    }

    #[test]
    fn an_idle_chunk_is_due_exactly_when_send_would_unmap_it() {
        for at in [0, 1, 7_000_000] {
            for now in [at, at + 1, at + IDLE_US - 1, at + IDLE_US, at + IDLE_US + 1] {
                // `send`'s walk of the idle entries stops at one with `at + IDLE_US > now`.
                let walk_stops = at + IDLE_US > now;
                assert_eq!(now < due(false, Some(at)), walk_stops, "at {at}, now {now}");
            }
        }
    }

    #[test]
    fn a_later_release_never_puts_off_sooner_work() {
        assert_eq!(DUE_NOW.min(due(false, Some(9))), DUE_NOW);
        assert_eq!(due(false, Some(3)).min(due(false, Some(9))), 3 + IDLE_US);
        assert_eq!(DUE_NEVER.min(due(false, Some(9))), 9 + IDLE_US);
    }
}

#[cfg(test)]
mod merge_tests {
    use super::{Run, merge_runs};

    fn run(tile: u32, tiles: u32, at: Option<u32>) -> Run {
        Run { tile, tiles, at }
    }

    #[test]
    fn neighbouring_null_runs_join_and_a_gap_splits_them() {
        let runs = merge_runs([run(0, 16, None), run(16, 16, None), run(48, 16, None), run(64, 16, None)]);
        assert_eq!(runs, [run(0, 32, None), run(48, 32, None)]);
    }

    #[test]
    fn mapped_runs_join_only_where_the_heap_tiles_follow_on() {
        let runs = merge_runs([
            run(0, 16, Some(100)),
            run(16, 16, Some(116)),
            // Next in the buffer, but elsewhere in the heap.
            run(32, 16, Some(200)),
            run(48, 16, Some(216)),
        ]);
        assert_eq!(runs, [run(0, 32, Some(100)), run(32, 32, Some(200))]);
    }

    #[test]
    fn overlapping_or_mixed_runs_never_join() {
        // Overlap: the second starts inside the first.
        let runs = merge_runs([run(0, 16, None), run(8, 16, None)]);
        assert_eq!(runs.len(), 2);
        // A mapped run next to a NULL one.
        let runs = merge_runs([run(0, 16, Some(0)), run(16, 16, None)]);
        assert_eq!(runs.len(), 2);
        // The same run twice.
        let runs = merge_runs([run(0, 16, Some(0)), run(0, 16, Some(0))]);
        assert_eq!(runs.len(), 2);
    }

    #[test]
    fn a_joined_run_that_would_overflow_stays_apart() {
        let runs = merge_runs([run(0, u32::MAX - 1, None), run(u32::MAX - 1, 4, None)]);
        assert_eq!(runs.len(), 2);
        assert!(merge_runs(std::iter::empty()).is_empty());
    }
}

#[cfg(test)]
mod geom_sync_tests {
    use std::ffi::OsStr;

    use super::parse_sparse_geom_sync;

    #[test]
    fn defaults_on_and_respects_explicit_off_and_on_words() {
        for on in [None, Some(""), Some("  "), Some("1"), Some("on"), Some("TRUE"), Some("yes"), Some("bogus")] {
            assert!(parse_sparse_geom_sync(on.map(OsStr::new)), "expected on for {on:?}");
        }
        for off in ["0", "off", "OFF", " false ", "no", "No"] {
            assert!(!parse_sparse_geom_sync(Some(OsStr::new(off))), "expected off for {off:?}");
        }
    }

    #[test]
    fn sparse_classes_route_to_segregated_tile_heap_kinds() {
        use super::Class;
        use crate::heaps::Kind;
        assert_eq!(Class::Positions.tile_kind(), Kind::CardTilesFixed);
        assert_eq!(Class::Structures.tile_kind(), Kind::CardTilesFixed);
        assert_eq!(Class::Geometry.tile_kind(), Kind::CardGeometryTiles);
    }
}
