//! Host ray-tracing structures, the only ones the title's structures are made as.
//!
//! The title builds its structures through `XboxBvhBuilder.dll` ([`crate::bvh`] hooks the
//! calls). The DLL's prebuild, build, rehydrate and copy are not called: the prebuild is
//! answered with the host device's, and each other call is recorded on the host list of the
//! title's list as host D3D12 work in its place:
//!
//! - **prebuild** ([`prebuild`]): the host's sizes of the same inputs, translated as the build
//!   translates them ([`header`], [`describe`]: levels, counts, formats, flags, which buffers
//!   are present; no buffer is read, as D3D12's prebuild reads none). Every size the title has
//!   for a structure and its scratch comes from this call, so its arena, budget and caps count
//!   the host's bytes. Inputs the layer does not build by their description (procedural, a
//!   format or layout it does not take) are answered 0, the title's own word for no
//!   structure: it allocates and builds nothing for them;
//! - **build**: a bottom level from the call's geometry descriptions (vertex and index
//!   buffers from their host copies, each geometry's 3x4 transform as the title's bytes at the
//!   call ([`Job::transforms`]); the console's packed index format 53, as 16-bit indices, and
//!   its quantised vertex format 16 decoded by passes of ours first), a top level from its
//!   instance descriptions with every prebuilt bottom level's title address replaced by its
//!   host structure's (a pass of ours; an instance naming no host structure gets mask 0 and no
//!   structure, and is counted). An update needs the structure it updates; without one it is
//!   a full build, counted. Its scratch is the range of the title's scratch buffer the call
//!   names ([`title_scratch`]);
//! - **rehydrate**: a full build from the call's geometry descriptions (the build does not
//!   read the dehydrated bytes; diagnostics builds count their leaves' opaque bits), with
//!   scratch of the layer's own (the title gives a rehydrate none);
//! - **copy**: a clone of the source's host structure, or a compaction of it (below).
//!
//! **The title's structure memory is the layer's buffers.** Every block of it the title asks
//! for (`xmem_alloc_wc_256_or_break`: its arena's block, each top level's, the cube's and the
//! quad's) is a host buffer in the structures' state (reserved, below), and the title is
//! given its card address ([`block`]); the title's own allocator hands out ranges of the
//! arena's block as offsets from that address. So a structure the title allocates is named
//! by its card address: a build's or a copy's destination is used as it is, inside the block
//! it lies in, and an update is in place. A build or copy is refused, and counted, when the host's size is
//! larger than the range the title gave it (the arena's size entry for a range it handed out,
//! the block's size for a block) or when the address is in no such range ([`range_at`]). The
//! title's free (`xmem_free_bvh`, [`freed`]) of an arena range ends the layer's record of the
//! structure there and lets the arena have it back; of a block, releases the buffer once the
//! submissions in flight have run, and every record in it ends. The title's order (the fills
//! it waits before a free, its barriers) keeps a range from being written while a list that
//! reads what was there may run, as on the console.
//!
//! **Prebuilt structures** (a rehydrate's: the console builder's output inside a drawable's
//! streamed resource) are the one kind named by a title address, an address of streamed
//! memory. Each lies in a range on 256 bytes of a buffer of the layer's that several share
//! ([`Slab`], [`Lease`]); a rehydrate at a mapped address builds into the same range when it
//! is large enough, else into a new one. One ends when the streamed memory its address lies
//! in is taken back ([`released`]), as on the console, where it is bytes of that memory; its
//! range is free again once no top level built while it was alive can name it ([`Lease`]).
//! No buffer of the layer's that holds structures has a card range that meets streamed
//! memory's address range ([`structure_buffer`]), so a name is one kind or the other.
//!
//! The layer's record of a structure ([`Structure`], [`MAP`], by its name) says what it built
//! there: its level and flags (an update and a compaction need them), where the card writes
//! its compacted size, its copy of positions, and the buffer it lies in (held by the lists that
//! use it). Lifetime: a buffer is released only when the title frees it (a block) or its last
//! range goes (a slab), and no top level built from it and no list that used it (until that
//! list is reset) holds it. A top level holds the buffers its bottom levels lie in ([`Holds`]):
//! the arena's block and the slabs.
//!
//! Translated programs that query a structure view (`vx_shader::emit::sites`) are bound
//! the host top level of the view's address ([`structure`]), or an empty top level of ours
//! when none was built there.
//!
//! The title's compacted-size asks are answered from the host structure's own post-build
//! information (emitted into a layer buffer at the build, copied into the title's destination
//! on the same list, which the layer puts back into title memory after the submission), and a
//! compaction copy compacts the host structure to the size in that layer buffer. Without host
//! ray tracing ([`ready`]: no hooks, or a device below tier 1.1) the calls make nothing, the
//! prebuild is the console library's own and the title's memory functions run as they were
//! ([`crate::bvh`]).
//!
//! Each host bottom level also has a copy of its triangles' positions in one pool buffer
//! ([`Range`]), written by a pass of ours ([`TRIANGLES`]) from the inputs its build reads, and
//! each host top level an array of one dword an instance: the pool offset of the copy of the
//! bottom level the instance names, or [`NONE`]. A replacement shader that declares them
//! (`shader_replace`, `positions` in its `.views`) reads both through root UAVs
//! ([`SLOT_POOL`], [`SLOT_INSTANCES`]).
//!
//! **Memory where it is used.** The blocks of the title's structure memory and the positions'
//! pool are named by addresses that must not change, and are used in a small part of their
//! size: each is a reserved buffer whose memory is mapped chunk by chunk where it is used
//! (`crate::sparse`), made whole where that cannot be. What names bytes of one holds the span
//! of those bytes for as long as it does, so a chunk is not unmapped under it: a structure's
//! record ([`Structure`]), the top levels built over it ([`Holds`]), every list that builds into
//! it, copies from or into it, or binds a top level (the list's holds, until its reset), and a
//! view-heap slot that shows a top level ([`Shown`]); a range of the pool, which its holders
//! hold ([`Range`]). A list recorded before a fill's builds and run behind them traces
//! structures it holds no span of ([`structure`] binds the record of the build before): such a
//! list is of the frame of that fill, and the title gives a structure's memory back two fills
//! after its last request at the earliest,
//! so by then it has been submitted, and an unmapping goes behind everything
//! submitted. A chunk mapped again holds anything: every taker writes its bytes before anything
//! reads them (a build, a structure copy, the passes that write a copy of positions or an
//! instance array).

#[cfg(feature = "diagnostics")]
use std::collections::HashMap;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Interface, PCSTR, s};

use crate::askwhy::{Ask, Who};
use crate::host::{HostList, host, transition};
use crate::sparse::{Class, Span, Sparse};

/// The pool's size, `REVIVE_RT_POSITIONS_MB` (MiB, 1 to 4095: a pool offset is a dword),
/// default [`POOL_MB`]. The triangles alive are not known before a run counts them; the report
/// says the pool's most used.
fn pool_bytes() -> u64 {
    let mb = std::env::var("REVIVE_RT_POSITIONS_MB")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&mb| (1..4096).contains(&mb))
        .unwrap_or(POOL_MB);
    mb << 20
}

/// [`pool_bytes`] by default. Not measured: the triangles alive (a copy is 36 bytes a
/// triangle). Host structures were 144.1 MB in one run and 229.4 MB in another.
const POOL_MB: u64 = 512;

/// The pool's chunk where it is a reserved buffer ([`Sparse`]): its ranges are taken first fit
/// ([`Runs`]), so what is in use lies low, and a chunk of several tiles is mapped in one go.
const POOL_CHUNK: u64 = 1 << 20;

/// A chunk of a block of the title's structure memory where it is a reserved buffer: one tile
/// (where the title's allocators put a structure in a block was not read).
const BLOCK_CHUNK: u64 = 64 << 10;

/// The root UAV `u<SLOT_POOL> space1` of a replacement that declares positions: the pool
/// ([`Range`]), read only.
pub(crate) const SLOT_POOL: u8 = 254;
/// The root UAV `u<SLOT_INSTANCES + k> space1`: the instance array of the top level bound at
/// `t<SLOT_RTAS + k>` (in the pool, read only), beside the structure view `k`.
pub(crate) const SLOT_INSTANCES: u8 = vx_shader::emit::sites::SLOT_RTAS;

/// The structure view whose instance array root UAV `slot` is.
pub(crate) fn instances_view(slot: u8) -> Option<usize> {
    let k = slot.checked_sub(SLOT_INSTANCES)?;
    (k < vx_shader::emit::sites::RTAS_VIEWS).then_some(usize::from(k))
}

/// Whether root UAV `slot` is one of the positions' ([`SLOT_POOL`], [`SLOT_INSTANCES`]).
pub(crate) fn is_positions_slot(slot: u8) -> bool {
    slot == SLOT_POOL || instances_view(slot).is_some()
}

/// An instance array's dword for an instance whose bottom level has no copy.
const NONE: u32 = u32::MAX;

/// What the host side needs, made once: the device's ray-tracing interface, our passes,
/// the empty top level and the counters' buffer.
struct Ready {
    device: ID3D12Device5,
    decode: Pass,
    positions: Pass,
    /// The empty top level (built and run before anything could bind it),
    /// and its cached GPU virtual address.
    empty: ID3D12Resource,
    empty_gpu: u64,
    /// The sites' counters (`vx_shader::emit::sites::RT_COUNTS` dwords), then the
    /// instance misses: written by shaders, read here, plus its cached GPU address.
    #[allow(dead_code)]
    counts: ID3D12Resource,
    counts_gpu: u64,
    #[cfg(feature = "diagnostics")]
    counts_data: usize,
    copies: Copies,
}

/// The positions' pool and passes.
struct Copies {
    /// The pool, held for the process's life (the passes and binds use `gpu`): a reserved
    /// buffer mapped where its ranges lie ([`Range`]), or one made whole.
    _pool: ID3D12Resource,
    gpu: u64,
    /// Our pass that writes a bottom level's copy ([`TRIANGLES`]).
    triangles: Pass,
    /// Our pass that copies a range of the pool to another ([`COPY`]).
    copy: Pass,
    /// [`INSTANCES`], which also writes the instance array.
    instances: Pass,
}

// SAFETY: D3D12 objects are free-threaded; `counts_data` is a persistent mapping only read.
unsafe impl Send for Ready {}
// SAFETY: as above.
unsafe impl Sync for Ready {}

static READY: OnceLock<Option<Ready>> = OnceLock::new();

/// Only the launch override proves that rays are off. An idle frame, a missing
/// builder or a yet-to-be-created device says nothing about the next dispatch.
fn off_value(value: Option<&str>) -> bool {
    value.is_some_and(|s| s.trim() == "0" || s.trim().eq_ignore_ascii_case("off"))
}

pub(crate) fn explicitly_off() -> bool {
    static OFF: OnceLock<bool> = OnceLock::new();
    *OFF.get_or_init(|| off_value(std::env::var("REVIVE_RT").ok().as_deref()))
}

/// Checked after the builder imports are bound, before the title starts.
/// Both the GPU mode and the policy on console walks are fixed for the run.
pub fn ray_scene_unused() -> bool {
    explicitly_off() && crate::bvh::hooked() && drop_unbuilt()
}

#[test]
fn only_the_existing_rt_off_words_disable_rays() {
    for value in [
        None,
        Some(""),
        Some("1"),
        Some("on"),
        Some("auto"),
        Some("false"),
        Some("no"),
    ] {
        assert!(!off_value(value));
    }
    for value in ["0", " Off ", "OFF", " 0 "] {
        assert!(off_value(Some(value)));
    }
}

/// [`Ready`], made at the first ask (from a builder hook, the prebuild's or the structure
/// memory's detour: no lock of the layer is held there, and making it runs a list of ours);
/// `None` without the builder's hooks or below ray-tracing tier 1.1.
fn ready() -> Option<&'static Ready> {
    if !crate::bvh::hooked() {
        return None;
    }
    READY
        .get_or_init(|| {
            // `REVIVE_RT=0` (or `off`): host ray tracing off as on a device below tier 1.1, for
            // measurements with and without it. Unset, nothing changes.
            if explicitly_off() {
                tracing::warn!("host ray tracing: turned off by REVIVE_RT");
                tracing::warn!(
                    "host ray tracing: off, the title's build, rehydrate and copy calls make no structures, and the \
                     dispatches of the programs translated with host queries are dropped"
                );
                return None;
            }
            let r = make_ready();
            if r.is_none() {
                tracing::warn!(
                    "host ray tracing: off, the title's build, rehydrate and copy calls make no structures, and the \
                     dispatches of the programs translated with host queries are dropped"
                );
            }
            r
        })
        .as_ref()
}

/// [`Ready`] if it is made, without making it.
fn made() -> Option<&'static Ready> {
    READY.get().and_then(Option::as_ref)
}

fn make_ready() -> Option<Ready> {
    let _zone = vx_tracy::zone!("ray tracing: set-up");
    let host = host()?;
    let tier = crate::host::raytracing_tier(&host.device).unwrap_or(0);
    TIER.store(tier as u64, Ordering::Relaxed);
    tracing::info!(tier = %crate::host::tier_text(tier), "host ray tracing: the device's ray-tracing tier");
    if tier < D3D12_RAYTRACING_TIER_1_1.0 {
        tracing::warn!(
            "host ray tracing: needs tier 1.1 (inline ray queries, the tier-1.1 vertex formats)"
        );
        return None;
    }
    let device = host.device.cast::<ID3D12Device5>().ok()?;
    let decode = pass(&host.device, "packed indices", DECODE, &DECODE_ROOT)?;
    let positions = pass(
        &host.device,
        "quantised positions",
        POSITIONS,
        &POSITIONS_ROOT,
    )?;
    let size = pool_bytes();
    let Some(copies) = make_copies(&host.device, size) else {
        tracing::warn!(
            mb = size >> 20,
            "host ray tracing: the positions' pool or passes could not be made (its size: REVIVE_RT_POSITIONS_MB)"
        );
        return None;
    };
    tracing::info!(
        mb = size >> 20,
        "host ray tracing: on, the triangles' positions are copied into a pool"
    );
    let dwords = COUNTS_DWORDS;
    let (counts, data) =
        host.shared_buffer(crate::hostmem::Pool::RayTracing, u64::from(dwords) * 4)?;
    crate::host::name(&counts, || "host ray tracing counts".into());
    // SAFETY: the mapping of a buffer of that many bytes.
    unsafe { std::ptr::write_bytes(data, 0, dwords as usize * 4) };
    let empty = make_empty(host, &device)?;
    // SAFETY: live buffers owned by `Ready` for the process lifetime.
    let empty_gpu = unsafe { empty.GetGPUVirtualAddress() };
    let counts_gpu = unsafe { counts.GetGPUVirtualAddress() };
    Some(Ready {
        device,
        decode,
        positions,
        empty,
        empty_gpu,
        counts,
        counts_gpu,
        #[cfg(feature = "diagnostics")]
        counts_data: data as usize,
        copies,
    })
}

/// The pool (in unordered access for good: it is written on some lists and read on others,
/// on both queues, and no list knows at its recording what state another left it in; a buffer
/// is promoted to it from the common state at its first use in a list) and its passes. The
/// pool is a reserved buffer ([`Sparse`], chunks of [`POOL_CHUNK`]): a run uses what its
/// triangles need of it, and its offsets stay where they are. Where one cannot be made it is
/// made whole.
fn make_copies(device: &ID3D12Device, size: u64) -> Option<Copies> {
    let triangles = pass(device, "triangle positions", TRIANGLES, &TRIANGLES_ROOT)?;
    let copy = pass(device, "copies of positions", COPY, &COPY_ROOT)?;
    let instances = pass(
        device,
        "instances with their copies",
        INSTANCES,
        &INSTANCES_ROOT,
    )?;
    const WHAT: &str = "ray tracing positions' pool";
    let sparse = Sparse::new(
        size,
        POOL_CHUNK,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        Class::Positions,
    );
    let pool = match &sparse {
        Some(s) => {
            crate::host::note_buffer(WHAT, s.resource(), size);
            s.resource().clone()
        }
        None => {
            crate::sparse::whole(Class::Positions);
            buffer(size, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, WHAT)?
        }
    };
    crate::host::name(&pool, || "host ray tracing: the positions' pool".into());
    // SAFETY: a live buffer.
    let gpu = unsafe { pool.GetGPUVirtualAddress() };
    *ranges() = Some(Pool::new(size, sparse));
    Some(Copies {
        _pool: pool,
        gpu,
        triangles,
        copy,
        instances,
    })
}

/// The first dwords of the counts buffer: the sites' counters, the instance misses, then the
/// samples of the committed hits (`vx_shader::emit::sites::SAMPLES_AT`).
const COUNT_DWORDS: u32 = vx_shader::emit::sites::SAMPLES_AT + vx_shader::emit::sites::SAMPLES;

/// The counts buffer has [`POSITION_COUNTS`] dwords from here: what a
/// replacement that reads positions counts (`shaders/replace/README.md`, "Ray tracing"): per
/// block b (0 to 3) at 3b lanes at the block's position test, lanes with positions, normals of
/// length 0; at 12 lanes at the facing test, lanes passing it. The replacement writes them at
/// byte 4 x this (34000), which its sources state (`RT_COUNTS_AT`); the dwords between
/// [`COUNT_DWORDS`] and it are unused.
pub(crate) const POSITION_COUNTS_AT: u32 = 34000 / 4;
const POSITION_COUNTS: u32 = 16;
const _: () = assert!(COUNT_DWORDS <= POSITION_COUNTS_AT);

/// Dwords of the counts buffer.
const COUNTS_DWORDS: u32 = POSITION_COUNTS_AT + POSITION_COUNTS;

// ---- the pool ----

/// A range of the pool: a bottom level's copy of its triangles' positions, or a top level's
/// instance array. Its bytes go back to the pool when the last holder lets it go: the host
/// structure it belongs to, the top levels built while it was alive, and each list that wrote
/// or bound it (until that list is reset), as for a structure's buffer. Those are every list
/// that names its bytes (a pass that writes it, a copy from or into it, a bind of the top level
/// whose array it is or whose instances' copies it holds), so the range holds the span of its
/// bytes in a reserved pool ([`Span`]): they are mapped while it lives. A pass writes a copy or
/// an array before anything reads it, so a chunk mapped anew holds nothing that is read.
///
/// A copy: dword 0 the geometries G, dwords 1 to G the first triangle of each geometry, dword
/// G + 1 the triangles; from byte 4 (G + 2) 36 bytes a triangle, its three vertices' float3 in
/// the order of its indices, after the geometry's Transform3x4 (the bottom level's space). An
/// array: one dword an instance, in the top level's instance order: the pool offset of the
/// copy of the bottom level the instance names, or [`NONE`].
pub(crate) struct Range {
    at: u64,
    len: u64,
    /// A copy's triangles; 0 for an array.
    triangles: u64,
    array: bool,
    /// Its bytes' memory in a reserved pool ([`allocate`]); `None` in a whole one.
    span: Option<Span>,
    /// Set when another structure (e.g. a compacted copy in [`copied`]) shares
    /// this immutable positions range so future in-place rebuilds allocate a
    /// fresh range instead of overwriting shared positions.
    shared: AtomicBool,
}

impl Drop for Range {
    fn drop(&mut self) {
        if let Some(p) = ranges().as_mut() {
            p.give(self);
        }
    }
}

/// Free runs of a range of bytes, taken first fit: offset to length, none touching another. The
/// positions' pool ([`Pool`]) and each buffer of the prebuilt structures ([`Slab`]) are one.
struct Runs(BTreeMap<u64, u64>);

impl Runs {
    /// `len` bytes, all free.
    fn new(len: u64) -> Runs {
        Runs(BTreeMap::from([(0, len)]))
    }

    /// The first free run of `len` bytes.
    fn take(&mut self, len: u64) -> Option<u64> {
        let (&at, &free) = self.0.iter().find(|e| *e.1 >= len)?;
        self.0.remove(&at);
        if free > len {
            self.0.insert(at + len, free - len);
        }
        Some(at)
    }

    /// `len` bytes at `at` free again, joined with the free runs beside them.
    fn give(&mut self, at: u64, len: u64) {
        let (mut from, mut n) = (at, len);
        if let Some((&before, &l)) = self.0.range(..at).next_back()
            && before + l == at
        {
            self.0.remove(&before);
            from = before;
            n += l;
        }
        if let Some(l) = self.0.remove(&(at + len)) {
            n += l;
        }
        self.0.insert(from, n);
    }

    /// Largest contiguous free run in this map (0 if empty).
    #[inline]
    fn max_free(&self) -> u64 {
        self.0.values().copied().max().unwrap_or(0)
    }
}

/// The pool's ranges: free ones by offset, and what is in use (for the report).
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
struct Pool {
    size: u64,
    /// The pool's buffer where it is reserved.
    sparse: Option<Arc<Sparse>>,
    free: Runs,
    used: u64,
    most: u64,
    copies: u64,
    copy_bytes: u64,
    triangles: u64,
    arrays: u64,
    array_bytes: u64,
}

impl Pool {
    fn new(size: u64, sparse: Option<Arc<Sparse>>) -> Pool {
        Pool {
            size,
            sparse,
            free: Runs::new(size),
            used: 0,
            most: 0,
            copies: 0,
            copy_bytes: 0,
            triangles: 0,
            arrays: 0,
            array_bytes: 0,
        }
    }

    /// The first free range of `len` bytes (a multiple of 16).
    fn take(&mut self, len: u64, triangles: u64, array: bool) -> Option<Range> {
        let at = self.free.take(len)?;
        self.used += len;
        self.most = self.most.max(self.used);
        if array {
            self.arrays += 1;
            self.array_bytes += len;
        } else {
            self.copies += 1;
            self.copy_bytes += len;
            self.triangles += triangles;
        }
        Some(Range {
            at,
            len,
            triangles,
            array,
            span: None,
            shared: AtomicBool::new(false),
        })
    }

    /// `r`'s bytes free again, joined with the free ranges beside them.
    fn give(&mut self, r: &Range) {
        self.free.give(r.at, r.len);
        self.used -= r.len;
        if r.array {
            self.arrays -= 1;
            self.array_bytes -= r.len;
        } else {
            self.copies -= 1;
            self.copy_bytes -= r.len;
            self.triangles -= r.triangles;
        }
    }
}

static POOL: Mutex<Option<Pool>> = Mutex::new(None);

/// The pool's ranges (taken inside [`map`]'s lock where both are held, never the reverse; the
/// reserved pool's lock, `crate::sparse`, is taken after this one, never before).
fn ranges() -> std::sync::MutexGuard<'static, Option<Pool>> {
    POOL.lock().unwrap_or_else(|e| e.into_inner())
}

/// A range of `len` bytes (on 16), or `None` when the pool has no room. In a reserved pool the
/// range takes the span of its bytes now (memory for its chunks that have none): where no heap
/// memory can be had it is refused as with no room.
fn allocate(len: u64, triangles: u64, array: bool) -> Option<Arc<Range>> {
    let len = len.max(16).next_multiple_of(16);
    let (taken, sparse) = {
        let mut p = ranges();
        let p = p.as_mut()?;
        (p.take(len, triangles, array), p.sparse.clone())
    };
    // (a range refused here drops, outside the pool's lock, and gives its bytes back)
    let r = taken.and_then(|mut r| {
        if let Some(s) = &sparse {
            r.span = Some(s.span(r.at, r.len)?);
        }
        Some(Arc::new(r))
    });
    if r.is_none() {
        POS[if array { X_ARRAYS_REFUSED } else { X_REFUSED }].fetch_add(1, Ordering::Relaxed);
    }
    r
}

/// The triangles of a geometry as the host builds it (D3D12's primitive indices run below it).
fn triangles_of(d: &D3D12_RAYTRACING_GEOMETRY_DESC) -> u32 {
    // SAFETY: triangle descriptions (`geometry` makes only those).
    let t = unsafe { d.Anonymous.Triangles };
    if t.VertexCount == 0 || t.VertexBuffer.StartAddress == 0 {
        0
    } else if t.IndexFormat == DXGI_FORMAT_UNKNOWN {
        t.VertexCount / 3
    } else {
        t.IndexCount / 3
    }
}

/// The bytes of a copy of `geometries`, with their triangles.
fn copy_len(geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC]) -> (u64, u64) {
    let triangles: u64 = geometries.iter().map(|g| u64::from(triangles_of(g))).sum();
    (
        4 * (geometries.len() as u64 + 2) + 36 * triangles,
        triangles,
    )
}

/// Positions' counts ([`POS`]): copies written (and of them in their own range again), their
/// triangles, copies refused (no room), copies of a copy, instance arrays written, arrays
/// refused (no room: the top level gets no host structure), and (diagnostics builds, counted
/// on the CPU from the instance descriptions the call read) instances whose bottom level has a
/// copy and instances whose bottom level has a host structure without one.
const X_WRITTEN: usize = 0;
const X_IN_PLACE: usize = 1;
const X_TRIANGLES: usize = 2;
const X_REFUSED: usize = 3;
const X_COPIED: usize = 4;
const X_ARRAYS: usize = 5;
const X_ARRAYS_REFUSED: usize = 6;
#[cfg(feature = "diagnostics")]
const X_WITH: usize = 7;
#[cfg(feature = "diagnostics")]
const X_WITHOUT: usize = 8;
/// Instance arrays made anew at another place for a top level that had one ([`instance_array`]).
const X_ARRAYS_MOVED: usize = 9;
static POS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];

/// The empty top level, built on a list of ours and run now.
fn make_empty(host: &'static crate::host::Host, device: &ID3D12Device5) -> Option<ID3D12Resource> {
    let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        ..Default::default()
    };
    let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
    // SAFETY: plain inputs, no descriptions.
    unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut info) };
    let structure = buffer(
        info.ResultDataMaxSizeInBytes,
        D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
        "ray tracing structure",
    )?;
    let scratch = buffer(
        info.ScratchDataSizeInBytes.max(256),
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        "ray tracing scratch",
    )?;
    crate::host::name(&structure, || {
        "host ray tracing: the empty top level".into()
    });
    let list = host.new_list().ok()?;
    list.mark_work();
    let l4 = list.list.cast::<ID3D12GraphicsCommandList4>().ok()?;
    // SAFETY: an open list of ours and live buffers.
    unsafe {
        let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: structure.GetGPUVirtualAddress(),
            Inputs: inputs,
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress(),
        };
        l4.BuildRaytracingAccelerationStructure(&desc, None);
    }
    list.keep(&scratch);
    list.close();
    host.execute(&[&list]);
    Some(structure)
}

/// A device-local buffer that shaders may write, starting in `state`; `what` it is for, as
/// `crate::host::note_buffer` logs it. Counted as ray tracing's (`crate::hostmem`): every
/// caller is.
#[track_caller]
fn buffer(size: u64, state: D3D12_RESOURCE_STATES, what: &'static str) -> Option<ID3D12Resource> {
    buffer_in(crate::heaps::Kind::Card, size, state, what)
}

#[track_caller]
fn buffer_in(
    kind: crate::heaps::Kind,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    what: &'static str,
) -> Option<ID3D12Resource> {
    let host = host()?;
    // A piece of a heap of ours (`crate::heaps`): a build writes its
    // structure and uses its scratch as it likes, and the decoded inputs and
    // instance arrays are written before the build reads them.
    if let Some(made) = crate::heaps::buffer(
        &host.device,
        kind,
        crate::hostmem::Pool::RayTracing,
        size.max(256).next_multiple_of(256),
        state,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    ) {
        crate::host::note_buffer(what, &made, size);
        return Some(made);
    }
    crate::made::at(what, size);
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(256).next_multiple_of(256),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a buffer.
    let r = unsafe {
        host.device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            state,
            None,
            &mut made,
        )
    };
    match r {
        Ok(()) => made.inspect(|b| {
            crate::hostmem::committed(crate::hostmem::Pool::RayTracing, &heap, b);
            crate::host::note_buffer(what, b, size);
        }),
        Err(e) => {
            C[C_NO_MEMORY].fetch_add(1, Ordering::Relaxed);
            tracing::warn!(error = %e, size, "host ray tracing: no buffer");
            None
        }
    }
}

// ---- counts ----

static TIER: AtomicU64 = AtomicU64::new(0);

const C_BUILDS: usize = 0;
const C_UPDATES: usize = 1;
const C_REHYDRATES: usize = 2;
const C_COPIES: usize = 3;
const C_UPDATE_WITHOUT: usize = 4;
const C_TOPS: usize = 5;
const C_FREED: usize = 6;
const C_FREED_OTHER: usize = 7;
const C_COPY_WITHOUT: usize = 8;
const C_NO_MEMORY: usize = 9;
const C_NO_LIST: usize = 10;
const C_IN_PLACE: usize = 11;
const C_DECODED: usize = 12;
/// Geometries of vertex format 16 decoded, and their vertices.
const C_POSITIONS: usize = 13;
const C_POSITION_VERTICES: usize = 14;
/// The title's build, rehydrate and copy calls.
const C_CALL_BUILDS: usize = 15;
const C_CALL_REHYDRATES: usize = 16;
const C_CALL_COPIES: usize = 17;
/// Copies in the compacting mode made as host compactions, and their bytes before
/// and after; such copies made as clones because the source was built without
/// ALLOW_COMPACTION, or because its compacted size was not read back yet; copies of a mode
/// other than clone and compact (made as clones).
const C_COMPACTED: usize = 18;
const C_COMPACTED_FROM: usize = 19;
const C_COMPACTED_TO: usize = 20;
const C_COMPACT_UNFLAGGED: usize = 21;
const C_COMPACT_UNREAD: usize = 22;
const C_COPY_OTHER_MODE: usize = 23;
/// The title's post-build asks for a compacted size, the ones given (copied into
/// its destination), the ones of a structure built without ALLOW_COMPACTION, the ones whose
/// destination has no copy the title reads back (none, the GPU's own memory, a buffer
/// object's upload); asks of another info type.
const C_POST_ASKED: usize = 24;
const C_POST_GIVEN: usize = 25;
const C_POST_UNFLAGGED: usize = 26;
const C_POST_NO_COPY: usize = 27;
const C_POST_OTHER_TYPE: usize = 28;
/// Compacted-size asks of a structure built with ALLOW_COMPACTION whose call's
/// post-build buffer could not be made.
const C_POST_NO_BUFFER: usize = 29;
/// Geometry transforms put in lists' upload memory at the title's call ([`place_transforms`]).
const C_TRANSFORMS: usize = 30;
/// The title's prebuilds answered with the host's sizes, of a bottom level and of a top level;
/// answered by the console library (no host ray tracing); given a stream description.
const C_PREBUILD_BOTTOM: usize = 31;
const C_PREBUILD_TOP: usize = 32;
const C_PREBUILD_CONSOLE: usize = 33;
const C_PREBUILD_STREAM: usize = 34;
/// Structures ended with the streamed memory their title address lies in ([`released`]), and
/// of them those that lay in no [`Slab`] (made by no rehydrate: none is expected there);
/// rehydrates at an address where a structure stands ([`rehydrated`]); instances of a top-level
/// build naming a structure ended with its memory (diagnostics builds, [`count_instances`]);
/// [`Slab`]s made and released.
const C_ENDED_WITH_MEMORY: usize = 35;
const C_ENDED_UNLEASED: usize = 36;
const C_REHYDRATE_OVER: usize = 37;
#[cfg(feature = "diagnostics")]
const C_NAMED_ENDED: usize = 38;
const C_SLABS_MADE: usize = 39;
const C_SLABS_RELEASED: usize = 40;
/// The title's structure memory ([`block`], [`freed`]): blocks made as host buffers,
/// released at the title's free, made by the title's own function (no buffer could be made);
/// builds and copies refused because the host's size is larger than the range the title gave
/// them, and because their address is in no range the title handed out of a block of ours;
/// frees of an address that is neither a range the arena handed out nor a block; buffers kept
/// aside for meeting streamed memory's range.
const C_BLOCKS_MADE: usize = 41;
const C_BLOCKS_RELEASED: usize = 42;
const C_BLOCKS_TITLE: usize = 43;
const C_LARGER: usize = 44;
const C_UNPLACED: usize = 45;
const C_FREED_NEITHER: usize = 46;
const C_ASIDE: usize = 47;
/// Builds refused for their scratch ([`title_scratch`]): the description names none, the
/// address is in no memory the card owns, the range is smaller than the host's need, the host
/// address is not on 256 bytes.
const C_SCRATCH_NONE: usize = 48;
const C_SCRATCH_NOT_OWNED: usize = 49;
const C_SCRATCH_SHORT: usize = 50;
const C_SCRATCH_UNALIGNED: usize = 51;
/// Updates of a structure whose update before left another compacted size than its full
/// build's ([`Structure::resized`]).
const C_UPDATE_RESIZED: usize = 52;
/// Copies in the compacting mode made as clones because the source is kept whole
/// ([`kept_whole`]).
const C_COMPACT_WHOLE: usize = 53;
/// Packed index buffers an update took from its structure's full build ([`Kept`]), not decoded.
const C_DECODES_KEPT: usize = 54;
/// Static `rehydrated()` BLASes transparently compacted via post-build compaction, and their bytes
/// before/after; skipped (e.g. unreadable/shrunk below threshold); inter-build UAV barriers emitted
/// by [`BuildBatch`]; within-batch `DECODE` / `POSITIONS` dispatches deduplicated.
const C_REHYDRATE_COMPACTED: usize = 55;
const C_REHYDRATE_COMPACTED_FROM: usize = 56;
const C_REHYDRATE_COMPACTED_TO: usize = 57;
const C_REHYDRATE_COMPACT_SKIPPED: usize = 58;
const C_INTER_BUILD_BARRIER: usize = 59;
const C_DECODE_DEDUP: usize = 60;
const C_POSITIONS_DEDUP: usize = 61;
/// Non-updatable `PieceToken`-backed BLAS builds/rehydrates skipped in place because [`MAP`] at
/// `dest` already holds a submitted, unmutated structure with matching [`StaticPieceSig`].
const C_STATIC_SKIPPED: usize = 62;
/// Refusals of a build by [`Refusal`], from here; then prebuilds answered 0, by [`Refusal`],
/// from [`C_PREBUILD_ZERO`].
const C_REFUSED: usize = 63;
/// Structure buffers made before streamed memory's range was reserved that meet it
/// ([`window_opened`]; a total, not a count since the last report).
static MET_AT_OPEN: AtomicU64 = AtomicU64::new(0);
const C_PREBUILD_ZERO: usize = C_REFUSED + Refusal::ALL.len();
static C: [AtomicU64; C_PREBUILD_ZERO + Refusal::ALL.len()] =
    [const { AtomicU64::new(0) }; C_PREBUILD_ZERO + Refusal::ALL.len()];

/// Per program of the site table (`vx_shader::emit::sites::program`): its structure
/// views bound to a host top level, to the empty one, its dispatches dropped before the host
/// side was ready, and its dispatches bound with its walks.
const P_BOUND_HOST: usize = 0;
const P_BOUND_EMPTY: usize = 1;
const P_DROPPED: usize = 2;
const P_WALKS_BOUND: usize = 3;
static P: [[AtomicU64; 4]; vx_shader::emit::sites::PROGRAMS] =
    [const { [const { AtomicU64::new(0) }; 4] }; vx_shader::emit::sites::PROGRAMS];

/// The same counts (the first three) for each program outside the table whose structure
/// views its replacement declares (`shader_replace`, `<hash>.<stage>.views`), by hash, since
/// the last report.
#[cfg(feature = "diagnostics")]
static DECLARED: Mutex<Vec<(String, [u64; 3])>> = Mutex::new(Vec::new());

/// Counts `what` for the program with this hash (as logs name it): in [`P`] if it is in the
/// table, else (diagnostics builds) in [`DECLARED`]: a structure slot outside the table is
/// one a replacement declares.
fn count(hash: &str, what: usize) {
    if let Some(k) = u64::from_str_radix(hash, 16)
        .ok()
        .and_then(vx_shader::emit::sites::program)
    {
        P[k][what].fetch_add(1, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        return;
    }
    #[cfg(feature = "diagnostics")]
    if what < 3 {
        let mut d = DECLARED.lock().unwrap_or_else(|e| e.into_inner());
        match d.iter_mut().find(|e| e.0 == hash) {
            Some(e) => e.1[what] += 1,
            None => {
                let mut n = [0; 3];
                n[what] = 1;
                d.push((hash.to_owned(), n));
            }
        }
    }
}
/// Bytes of the layer's own scratch (a rehydrate call's builds) of one call, the most.
static SCRATCH_MOST: AtomicU64 = AtomicU64::new(0);

/// Why a structure gets no host structure. Those [`header`] and [`describe`] find (a format, a
/// stride, procedural, the layout, a description that cannot be read) are of the description
/// alone, and the prebuild answers 0 for them; the others only a build's buffers show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    VertexFormat,
    IndexFormat,
    /// A stride that is not a multiple of the vertex format's component (the description), or
    /// a buffer's host address that is not on its element's size (the build).
    Alignment,
    /// A vertex, index or instance buffer with no host copy.
    NoCopy,
    Procedural,
    /// Descriptions through an array of pointers.
    Layout,
    /// A description that cannot be read.
    Unreadable,
    /// Vertex format 16 whose header (the 32 bytes before the vertex buffer) is not readable
    /// title memory.
    Header,
}

impl Refusal {
    const ALL: [Refusal; 8] = [
        Refusal::VertexFormat,
        Refusal::IndexFormat,
        Refusal::Alignment,
        Refusal::NoCopy,
        Refusal::Procedural,
        Refusal::Layout,
        Refusal::Unreadable,
        Refusal::Header,
    ];

    #[cfg(feature = "diagnostics")]
    fn name(self) -> &'static str {
        match self {
            Refusal::VertexFormat => "vertex format",
            Refusal::IndexFormat => "index format",
            Refusal::Alignment => "alignment",
            Refusal::NoCopy => "no host copy",
            Refusal::Procedural => "procedural",
            Refusal::Layout => "array of pointers",
            Refusal::Unreadable => "unreadable",
            Refusal::Header => "format 16 header",
        }
    }

    fn index(self) -> usize {
        Refusal::ALL.iter().position(|r| *r == self).unwrap_or(0)
    }

    /// A build refused.
    fn count(self) {
        C[C_REFUSED + self.index()].fetch_add(1, Ordering::Relaxed);
    }

    /// A prebuild answered 0.
    fn zero(self) {
        C[C_PREBUILD_ZERO + self.index()].fetch_add(1, Ordering::Relaxed);
    }
}

// ---- the map ----

/// The layer's record of a host structure, by its name in [`MAP`].
struct Structure {
    /// The buffer it lies in: the [`Block`] of the title's structure memory its name lies in, or
    /// its [`Slab`]'s ([`lease`](Structure::lease)).
    resource: ID3D12Resource,
    /// Its card address: its name for one the title allocates, its range's for a prebuilt one.
    gpu: u64,
    /// The host's size of it.
    size: u64,
    /// Its range of a [`Slab`]: a prebuilt structure's (made by a rehydrate). `None`: one the
    /// title allocates.
    lease: Option<Arc<Lease>>,
    /// One the title allocates in a reserved [`Block`]: the span of its bytes ([`placed`]), held
    /// by the record, the top levels built over it ([`Holds`]) and every list and heap slot that
    /// names it. `None` in a slab or a block made whole.
    span: Option<Arc<Span>>,
    top: bool,
    /// Built with `ALLOW_UPDATE`.
    updatable: bool,
    /// A top level: the bottom levels alive when it was built (what its instances may name).
    holds: Option<Arc<Holds>>,
    /// A bottom level's copy of its positions, a top level's instance
    /// array (none for a bottom level whose copy was refused, or with no triangles).
    range: Option<Arc<Range>>,
    /// A top level: the copies of the bottom levels alive when it was built.
    ranges: Option<Arc<Vec<Arc<Range>>>>,
    /// Built with `ALLOW_COMPACTION` (a clone keeps the flag; a compacted structure is not
    /// compacted again).
    compactable: bool,
    /// Where the compacted size of the full build is written (a [`PostBuild`]
    /// and its qword). Retained for the title's readback and comparison with
    /// later updates. Only a non-refitted structure can compact from this size.
    compacted: Option<(Arc<PostBuild>, u32)>,
    /// An update without a fresh query (including the NVIDIA workaround)
    /// cannot use the full build's size. Clones inherit this distinction.
    refitted: bool,
    /// An updated structure: where its newest update's compacted size is written.
    updated: Option<(Arc<PostBuild>, u32)>,
    /// A bottom level built with `ALLOW_UPDATE`: its packed index buffers as its full build
    /// decoded them, which its updates take ([`Kept`]). A copy keeps its source's (ported from
    /// `larpcity/larp` #6364, GPL-3.0-or-later).
    indices: Option<Arc<Kept>>,
    /// The build flags used to build this structure (validated on `PERFORM_UPDATE`;
    /// ported from `larpcity/larp` #5464 / `skuza-oss/vodka` #1160, GPL-3.0-or-later).
    build_flags: u32,
    /// Stable geometry/instance signature validated on `PERFORM_UPDATE`.
    geom_sig: u64,
    /// A static prebuilt or `PieceToken`-backed non-updatable bottom level: what it was built
    /// from ([`Content`]), shared by every name that takes the same structure through the cache
    /// ([`BLAS_CACHE`]). `None` for a top level, a structure that takes updates or copies, a
    /// `built()` structure with `posts`, or one whose inputs the CPU cannot read.
    content: Option<Arc<Content>>,
    /// Immutable `PieceToken` + inline-transform signature for non-updatable static BLASes
    /// (`REVIVE_RT_STATIC_REUSE`), enabling O(1) standing in-place skip.
    static_sig: Option<Arc<StaticPieceSig>>,
    /// True when this bottom-level structure has `triangles > 0` and therefore requires a live
    /// positions [`Range`] to be eligible for standing skip or [`BLAS_CACHE`].
    needs_positions: bool,
}

/// A bottom level's packed index buffers decoded at its full build, kept for its updates: an
/// update's indices are its build's (D3D12 lets an update change positions, transforms and
/// instances only), so an update reads these instead of decoding the same indices again every time.
struct Kept {
    resource: ID3D12Resource,
    /// Each decoded geometry: (geometry, card address of its indices, triangles, corner swap).
    at: Vec<(usize, u64, u32, bool)>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Kept {}
// SAFETY: as above.
unsafe impl Sync for Kept {}

impl Kept {
    /// Whether these are the indices `decodes` would make: the same geometries, triangle
    /// counts and corner swaps (the indices themselves are the title's promise for an update).
    fn takes(&self, decodes: &[(usize, (u64, u64), u32, bool, u32)]) -> bool {
        same_decodes(&self.at, decodes)
    }
}

/// [`Kept::takes`] of kept indices `at`.
fn same_decodes(
    at: &[(usize, u64, u32, bool)],
    decodes: &[(usize, (u64, u64), u32, bool, u32)],
) -> bool {
    at.len() == decodes.len()
        && at
            .iter()
            .zip(decodes)
            .all(|(k, d)| k.0 == d.0 && k.2 == d.2 && k.3 == d.3)
}

impl Structure {
    #[inline]
    fn update_source(&self) -> (bool, bool, u32, u64) {
        (self.top, self.updatable, self.build_flags, self.geom_sig)
    }

    /// The size in `slot`, zero until the GPU or the recording CPU writes it.
    fn qword(slot: &(Arc<PostBuild>, u32)) -> u64 {
        // SAFETY: the mapping of a buffer of at least `slot + 1` qwords, alive while `post` is;
        // the GPU writes it whole or the CPU fills it before publishing the structure.
        unsafe { std::ptr::read_volatile(slot.0.data.cast::<u64>().add(slot.1 as usize)) }
    }

    /// Never fall back to an older, possibly smaller result while the latest
    /// update is pending. Without its own query the safe fallback is a clone.
    fn compacted_size(&self) -> Option<u64> {
        checked_compacted_size(
            self.size,
            self.refitted,
            self.compacted.as_ref(),
            self.updated.as_ref(),
            Self::qword,
        )
    }

    /// Its newest update's compacted size, written, is not its full build's.
    fn resized(&self) -> bool {
        let written = |slot: &Option<(Arc<PostBuild>, u32)>| {
            slot.as_ref().map(Self::qword).filter(|&n| n != 0)
        };
        matches!((written(&self.updated), written(&self.compacted)), (Some(update), Some(build)) if update != build)
    }
}

fn checked_compacted_size<T>(
    size: u64,
    refitted: bool,
    build: Option<&T>,
    update: Option<&T>,
    read: impl FnOnce(&T) -> u64,
) -> Option<u64> {
    let current = if refitted { update } else { build };
    current.map(read).filter(|&n| n != 0 && n <= size)
}

/// A layer buffer the host builds of one call write their compacted sizes into
/// (D3D12 post-build information), a qword a structure built with `ALLOW_COMPACTION`: mapped,
/// zero until the GPU writes it or the CPU supplies the full size. Held by the structures
/// whose sizes it has (read at a compaction copy) and by the list that writes it.
struct PostBuild {
    resource: ID3D12Resource,
    data: *mut u8,
}

// SAFETY: D3D12 objects are free-threaded. Each mapped qword has a single writer:
// the GPU query or the recording CPU before publication under the map lock.
unsafe impl Send for PostBuild {}
// SAFETY: as above.
unsafe impl Sync for PostBuild {}

// SAFETY: D3D12 objects are free-threaded; once wrapped in `Arc<Generation>`,
// `Structure` is strictly immutable.
unsafe impl Send for Structure {}
// SAFETY: as above.
unsafe impl Sync for Structure {}

/// One immutable recording, including all transitive ownership in [`Structure`].
/// An address can be freed and reused even with the very same resource and GPU VA.
/// The first build of each allocation therefore also gives it a unique epoch
/// (ported from `skuza-oss/vodka` `60e4ffd` / #1568, GPL-3.0-or-later).
struct Generation<T = Structure> {
    allocation: u64,
    build: u64,
    list: u64,
    data: T,
}

impl<T> std::ops::Deref for Generation<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.data
    }
}

static NEXT_BUILD: AtomicU64 = AtomicU64::new(1);

/// Native DXR copies are already encoded when `defer_host` runs. Reject an
/// unordered source *before* encoding and protect it until the list can no
/// longer replay. Include writes to the companion position/instance array,
/// which can start before the structure itself is recorded.
#[derive(Default)]
struct CopyAccess {
    writers: smallvec::SmallVec<[u64; 1]>,
    readers: usize,
}

#[derive(Debug, PartialEq, Eq)]
enum CopySource {
    SameList,
    Pinned,
}

impl CopyAccess {
    fn write(&mut self, list: u64) -> bool {
        if self.readers != 0 {
            return false;
        }
        self.writers.push(list);
        true
    }

    fn read<T>(&mut self, versions: &Versions<T>, list: u64) -> Option<CopySource> {
        let source = versions.latest()?;
        if source.list == list {
            // The same native list always executes this writer before the copy.
            return Some(CopySource::SameList);
        }
        // A replay can be between two writes from the very same list, with
        // neither writer pending anymore. The list ID alone cannot distinguish
        // the intermediate submission from the final contents of the buffer.
        if versions.submitted.as_ref()?.build != source.build
            || !versions.pending.is_empty()
            || self.writers.len() > 1
            || self
                .writers
                .first()
                .is_some_and(|&writer| writer != source.list)
        {
            return None;
        }
        self.readers += 1;
        Some(CopySource::Pinned)
    }
}

/// A submitted recording can still replay with different geometry. Its write
/// claim goes away only at `HostList` reset/release, after its last GPU use.
/// A clone must not inherit a query its producer could subsequently overwrite.
struct CopyPlan {
    compact: Option<u64>,
    size: u64,
    keep_query: bool,
}

/// Both kinds are copied to the title, but only a GPU slot gets a post-build query.
#[derive(Clone, Copy)]
struct SizeSlot {
    index: u32,
    query: bool,
}

impl SizeSlot {
    fn new(index: u32, keep_whole: bool, write_full_size: impl FnOnce()) -> Self {
        if keep_whole {
            write_full_size();
        }
        Self {
            index,
            query: !keep_whole,
        }
    }
}

fn copy_plan<T>(
    versions: &Versions<T>,
    access: Option<&CopyAccess>,
    size: u64,
    compact_requested: bool,
    keep_whole: bool,
    query: impl FnOnce(&T) -> Option<u64>,
) -> CopyPlan {
    let stable = versions
        .submitted
        .as_ref()
        .filter(|_| versions.pending.is_empty() && access.is_none_or(|a| a.writers.is_empty()));
    let compact = stable
        .filter(|_| compact_requested && !keep_whole)
        .and_then(|g| query(&g.data));
    CopyPlan {
        compact,
        size: compact.unwrap_or(size),
        keep_query: stable.is_some(),
    }
}

static COPY_ACCESS: Mutex<BTreeMap<u64, CopyAccess>> = Mutex::new(BTreeMap::new());

/// Scoped to a native recording, including cancellation and repeated submission.
/// Acquire after `MAP` when nested. Never hold this lock over a list or `MAP` call.
struct ListAccess {
    list: u64,
    writes: Vec<u64>,
    read: Option<u64>,
}

impl ListAccess {
    fn new(list: u64) -> Self {
        Self {
            list,
            writes: Vec::new(),
            read: None,
        }
    }

    fn write(&mut self, access: &mut BTreeMap<u64, CopyAccess>, at: u64) -> bool {
        if !access.entry(at).or_default().write(self.list) {
            return false;
        }
        self.writes.push(at);
        true
    }

    /// A rejected job in a mixed batch will never write, even on replay.
    /// Release just its claim, keeping any other writes to this address.
    fn recheck_scratch(&mut self, dest: u64, gpu: u64, range: u64, need: u64) -> Option<u64> {
        if checked_title_scratch(gpu, range, need).is_some() {
            return Some(gpu);
        }
        self.release(dest);
        None
    }

    /// Gives back one of this list's claims of `dest`: a job that will never
    /// write it, even on replay (its scratch failed, or [`publish_builds`] found
    /// another writer had overtaken it). Another claim of the same list on
    /// `dest` (another job of the batch) stays. Takes `COPY_ACCESS`: never under
    /// `MAP` or a list call.
    fn release(&mut self, dest: u64) {
        let i = self
            .writes
            .iter()
            .position(|&at| at == dest)
            .expect("claimed job");
        let mut cancelled = Self::new(self.list);
        cancelled.writes.push(self.writes.swap_remove(i));
    }

    fn copy<T>(&mut self, source: u64, versions: &Versions<T>, dest: u64) -> bool {
        let mut access = COPY_ACCESS.lock().unwrap_or_else(|e| e.into_inner());
        if !self.write(&mut access, dest) {
            return false;
        }
        let ok = match access.entry(source).or_default().read(versions, self.list) {
            Some(kind) => {
                self.read = (kind == CopySource::Pinned).then_some(source);
                true
            }
            None => false,
        };
        if self.read != Some(source)
            && access
                .get(&source)
                .is_some_and(|a| a.readers == 0 && a.writers.is_empty())
        {
            access.remove(&source);
        }
        ok
    }
}

impl Drop for ListAccess {
    fn drop(&mut self) {
        if self.writes.is_empty() && self.read.is_none() {
            return;
        }
        let mut access = COPY_ACCESS.lock().unwrap_or_else(|e| e.into_inner());
        for at in self.writes.iter().copied().chain(self.read) {
            let Some(a) = access.get_mut(&at) else {
                continue;
            };
            if self.read == Some(at) {
                a.readers -= 1;
            } else if let Some(i) = a.writers.iter().position(|&id| id == self.list) {
                a.writers.swap_remove(i);
            }
            if a.readers == 0 && a.writers.is_empty() {
                access.remove(&at);
            }
        }
    }
}

/// A list can be reset without running, submitted out of recording order,
/// or submitted more than once. Keep all outstanding recordings and the
/// actual last submitted writer. A replacement is speculative until submitted:
/// cancelling it must leave both the standing allocation and its slots intact.
struct Versions<T = Structure> {
    pending: smallvec::SmallVec<[Arc<Generation<T>>; 1]>,
    submitted: Option<Arc<Generation<T>>>,
    submission: u64,
    published: u64,
}

impl<T> Versions<T> {
    fn new() -> Self {
        Self {
            pending: smallvec::SmallVec::new(),
            submitted: None,
            submission: 0,
            published: 0,
        }
    }

    #[cfg(test)]
    fn record(&mut self, data: T) -> Arc<Generation<T>> {
        self.record_writer(data, false)
    }

    #[cfg(test)]
    fn record_writer(&mut self, data: T, replacement: bool) -> Arc<Generation<T>> {
        self.record_on(data, replacement, 0)
    }

    fn record_on(&mut self, data: T, replacement: bool, list: u64) -> Arc<Generation<T>> {
        let build = NEXT_BUILD.fetch_add(1, Ordering::Relaxed);
        let allocation = self
            .latest()
            .filter(|_| !replacement)
            .map_or(build, |g| g.allocation);
        let g = Arc::new(Generation {
            allocation,
            build,
            list,
            data,
        });
        self.pending.push(g.clone());
        g
    }

    fn latest(&self) -> Option<&Arc<Generation<T>>> {
        self.pending
            .last()
            .into_iter()
            .chain(self.submitted.as_ref())
            .max_by_key(|g| g.build)
    }

    /// Only earlier commands in this recording are ordered before its TLAS.
    /// A foreign recording can be cancelled even after we upload the table.
    fn for_list(&self, list: u64) -> Option<&Arc<Generation<T>>> {
        self.pending
            .iter()
            .rev()
            .find(|g| g.list == list)
            .or(self.submitted.as_ref())
    }

    fn readers(&self) -> impl Iterator<Item = &Arc<Generation<T>>> {
        self.pending.iter().chain(self.submitted.iter())
    }

    fn take_pending(&mut self, g: &Generation<T>) -> Option<Arc<Generation<T>>> {
        let i = self.pending.iter().position(|p| p.build == g.build)?;
        Some(self.pending.remove(i))
    }

    fn submit(
        &mut self,
        g: &Arc<Generation<T>>,
        replay: bool,
    ) -> Option<(u64, Option<Arc<Generation<T>>>)> {
        // Every pending writer is owned by its recording. A committed replacement
        // supersedes older leases, even if one of their lists is submitted late.
        if replay {
            if self.submitted.as_ref()?.allocation != g.allocation {
                return None;
            }
        } else if self.take_pending(g).is_none() {
            return None;
        }
        self.pending.retain(|p| p.allocation >= g.allocation);
        self.submission += 1;
        Some((self.submission, self.submitted.replace(g.clone())))
    }

    /// Claim the newest completion under `MAP`, atomically with the slot swap.
    /// Later submissions can still be in flight on every frame.
    fn publish(&mut self, g: &Generation<T>, submission: u64) -> bool {
        if submission <= self.published
            || submission > self.submission
            || self
                .submitted
                .as_ref()
                .is_none_or(|s| s.allocation != g.allocation)
        {
            return false;
        }
        self.published = submission;
        true
    }

    /// Publishes a fence-completed transparent compacted copy of the currently
    /// submitted static BLAS generation without mutating the standing staging
    /// generation in place. Returns the displaced staging generation to retire
    /// strictly outside `MAP`'s write lock.
    fn compact_in_place(&mut self, expected_build: u64, data: T) -> Option<Arc<Generation<T>>> {
        if !self.pending.is_empty() {
            return None;
        }
        let cur = self.submitted.as_ref()?;
        if cur.build != expected_build {
            return None;
        }
        let build = NEXT_BUILD.fetch_add(1, Ordering::Relaxed);
        let g = Arc::new(Generation {
            allocation: cur.allocation,
            build,
            list: 0,
            data,
        });
        self.submission += 1;
        self.submitted.replace(g)
    }
}

impl<T> std::ops::Deref for Versions<T> {
    type Target = Generation<T>;
    fn deref(&self) -> &Self::Target {
        self.latest().expect("empty allocation removed under MAP")
    }
}

type Structures = BTreeMap<u64, Versions>;

#[cfg(test)]
mod generation_tests {
    use super::{COPY_ACCESS, CopyAccess, CopySource, Generation, ListAccess, Versions, copy_plan};
    use std::sync::Arc;

    #[test]
    fn readers_keep_complete_a_b_c_owners_across_two_rebuilds() {
        // Stand-ins for a buffer, lease, span, BLAS set, positions and instance array.
        let owner = || std::array::from_fn::<_, 6, _>(|_| Arc::new(()));
        let mut v = Versions::<[Arc<()>; 6]>::new();
        let a = v.record(owner());
        let a_refs = a.data.each_ref().map(Arc::downgrade);
        let (first, _) = v.submit(&a, false).unwrap();
        let b = v.record(owner());
        let b_refs = b.data.each_ref().map(Arc::downgrade);
        let c = v.record(owner());
        assert_eq!(a.allocation, c.allocation);
        assert_ne!(b.build, c.build);
        assert!(v.publish(&a, first));
        let reader: Vec<_> = v.readers().cloned().collect();
        assert_eq!(reader.len(), 3);
        let (second, previous) = v.submit(&b, false).unwrap();
        assert!(Arc::ptr_eq(previous.as_ref().unwrap(), &a));
        assert!(v.publish(&b, second));
        assert!(!v.publish(&a, first));
        assert!(Arc::ptr_eq(v.latest().unwrap(), &c));
        let (third, prior) = v.submit(&c, false).unwrap();
        assert!(v.publish(&c, third));
        assert!(!v.publish(&b, second));
        drop((a, b, previous, prior));
        assert!(a_refs.iter().chain(&b_refs).all(|r| r.upgrade().is_some()));
        drop(reader);
        assert!(a_refs.iter().chain(&b_refs).all(|r| r.upgrade().is_none()));
        assert_eq!(v.readers().count(), 1);
    }

    #[test]
    fn delayed_submission_and_replay_publish_in_gpu_order() {
        let mut v = Versions::<&str>::new();
        let b = v.record("delayed");
        let c = v.record("first submitted");
        let (c1, _) = v.submit(&c, false).unwrap();
        assert_eq!(v.data, "first submitted");
        let (b1, old) = v.submit(&b, false).unwrap();
        assert!(Arc::ptr_eq(&old.unwrap(), &c));
        assert_eq!(v.data, "delayed");
        assert!(v.publish(&b, b1));
        assert!(!v.publish(&c, c1));
        let (c2, _) = v.submit(&c, true).unwrap();
        assert!(!v.publish(&c, c1));
        assert!(!v.publish(&b, b1));
        assert!(v.publish(&c, c2));
    }

    #[test]
    fn continuous_rebuilds_publish_with_two_submissions_in_flight() {
        let mut v = Versions::<usize>::new();
        let mut frames = Vec::new();
        for i in 0..12 {
            let g = v.record(i);
            let (submission, _) = v.submit(&g, false).unwrap();
            frames.push((g, submission));
            if i >= 2 {
                let (completed, fence) = &frames[i - 2];
                assert!(v.publish(completed, *fence));
                assert_eq!(v.published, submission - 2);
                assert!(!v.publish(completed, *fence));
            }
        }
    }

    #[test]
    fn foreign_tlas_uses_submitted_blas_while_replacement_can_be_cancelled() {
        let mut v = Versions::<u64>::new();
        let standing = v.record_on(0x1000, false, 1);
        assert!(v.for_list(2).is_none());
        v.submit(&standing, false).unwrap();
        let replacement = v.record_on(0x2000, true, 2);
        let other = v.record_on(0x3000, true, 3);
        assert!(Arc::ptr_eq(v.for_list(2).unwrap(), &replacement));
        let foreign = v.for_list(4).unwrap().clone();
        assert!(Arc::ptr_eq(&foreign, &standing));
        v.take_pending(&replacement).unwrap();
        assert!(Arc::ptr_eq(v.for_list(2).unwrap(), &standing));
        v.submit(&other, false).unwrap();
        assert!(Arc::ptr_eq(v.for_list(4).unwrap(), &other));
        assert_eq!(foreign.data, 0x1000);
    }

    #[test]
    fn rejected_title_scratch_preserves_submitted_and_unrelated_pending_builds() {
        let mut v = Versions::<u64>::new();
        let standing = v.record_on(4096, false, 1);
        let (submission, _) = v.submit(&standing, false).unwrap();
        let pending = v.record_on(2048, true, 2);
        let mut access = ListAccess::new(3);
        let (dest, other) = (0x7100, 0x7200);
        assert!(access.write(&mut COPY_ACCESS.lock().unwrap(), other));
        let mut prepare = |scratch: Option<(u64, u64)>| {
            let (gpu, range) = scratch?;
            assert!(access.write(&mut COPY_ACCESS.lock().unwrap(), dest));
            // The initial refit fits, but recording now requires a full build.
            access.recheck_scratch(dest, gpu, range, 1024)?;
            Some(v.record_on(1024, true, 3))
        };
        assert!(prepare(super::title_scratch(0, &[], 256)).is_none());
        assert!(prepare(super::checked_title_scratch(0x1001, 1024, 256)).is_none());
        assert!(prepare(super::checked_title_scratch(0x1000, 512, 256)).is_none());
        assert!(!COPY_ACCESS.lock().unwrap().contains_key(&dest));
        assert!(COPY_ACCESS.lock().unwrap().contains_key(&other));
        assert!(Arc::ptr_eq(v.for_list(3).unwrap(), &standing));
        assert!(Arc::ptr_eq(v.latest().unwrap(), &pending));
        assert_eq!(v.pending.len(), 1);
        assert!(v.publish(&standing, submission));
        assert_eq!(
            super::checked_title_scratch(0x1000, 1024, 1024),
            Some((0x1000, 1024))
        );
    }

    #[test]
    fn cancelled_larger_rehydrate_keeps_the_standing_lease() {
        let mut v = Versions::<(usize, Arc<()>)>::new();
        let a = v.record((256, Arc::new(())));
        let lease = Arc::downgrade(&a.data.1);
        v.submit(&a, false).unwrap();
        drop(a);
        // A scratch failure drops the unattached recording just like list reset.
        let b = v.record_writer((512, Arc::new(())), true);
        assert_ne!(v.submitted.as_ref().unwrap().allocation, b.allocation);
        let larger = Arc::downgrade(&b.data.1);
        v.take_pending(&b).unwrap();
        drop(b);
        assert_eq!(v.data.0, 256);
        assert!(Arc::ptr_eq(&v.data.1, &lease.upgrade().unwrap()));
        assert!(larger.upgrade().is_none());

        let delayed = v.record_writer((512, Arc::new(())), true);
        let committed = v.record_writer((1024, Arc::new(())), true);
        v.submit(&committed, false).unwrap();
        assert!(v.take_pending(&delayed).is_none());
        assert!(v.submit(&delayed, false).is_none());
        assert!(lease.upgrade().is_none());
        assert_eq!(v.data.0, 1024);
    }

    #[test]
    fn cancelling_a_smaller_source_cannot_leave_an_undersized_tlas_copy() {
        let mut v = Versions::<(usize, Arc<()>)>::new();
        let mut access = CopyAccess::default();
        let a = v.record_on((4096, Arc::new(())), false, 1);
        v.submit(&a, false).unwrap();
        let b = v.record_on((256, Arc::new(())), false, 2);
        assert_eq!(v.data.0, 256);
        assert!(!Arc::ptr_eq(&a.data.1, &b.data.1));
        // No native command or destination can be recorded from B on list 3.
        assert_eq!(access.read(&v, 3), None);
        v.take_pending(&b).unwrap();
        let withdrawn = Arc::downgrade(&b.data.1);
        drop(b);
        assert!(withdrawn.upgrade().is_none());
        assert_eq!(access.read(&v, 3), Some(CopySource::Pinned));
        assert_eq!(v.data.0, 4096);
        assert!(Arc::ptr_eq(&v.data.1, &a.data.1));
        // A later rebuild cannot change the encoded source, even on replay.
        assert!(!access.write(4));
    }

    #[test]
    fn reordered_copy_requires_a_guaranteed_writer_and_its_blas_owners() {
        let mut v = Versions::<(usize, Arc<()>)>::new();
        let mut access = CopyAccess::default();
        assert!(access.write(1));
        let a = v.record_on((4096, Arc::new(())), false, 1);
        v.submit(&a, false).unwrap();
        assert!(access.write(2));
        let b = v.record_on((256, Arc::new(())), false, 2);
        assert_eq!(access.read(&v, 3), None);
        // Only B's own list can guarantee the smaller build precedes its copy.
        assert_eq!(access.read(&v, 2), Some(CopySource::SameList));
        let copy = v.data.clone();
        assert_eq!(copy.0, 256);
        assert!(Arc::ptr_eq(&copy.1, &b.data.1));
        assert!(!Arc::ptr_eq(&copy.1, &a.data.1));
        v.submit(&b, false).unwrap();
        // The older list can still replay A between recording and submission.
        assert_eq!(access.read(&v, 3), None);
        v.submit(&a, true).unwrap();
        assert_eq!(v.data.0, 4096);
        assert!(Arc::ptr_eq(&v.data.1, &a.data.1));
        v.submit(&b, true).unwrap();
        assert!(Arc::ptr_eq(&v.data.1, &copy.1));
    }

    #[test]
    fn replayable_single_writer_compaction_uses_a_full_size_clone() {
        let mut v = Versions::<std::cell::Cell<u64>>::new();
        let mut access = CopyAccess::default();
        assert!(access.write(1));
        let source = v.record_on(std::cell::Cell::new(256), false, 1);
        v.submit(&source, false).unwrap();
        assert_eq!(access.read(&v, 2), Some(CopySource::Pinned));
        let plan = copy_plan(&v, Some(&access), 4096, true, false, |_| {
            panic!("query can still change")
        });
        assert_eq!(plan.compact, None);
        assert_eq!(plan.size, 4096);
        assert!(!plan.keep_query);
        v.submit(&source, true).unwrap();
        source.data.set(2048);
        assert!(plan.size >= source.data.get());

        // Once the producer is reset the final query is safe to consume.
        access.writers.clear();
        let plan = copy_plan(&v, Some(&access), 4096, true, false, |n| Some(n.get()));
        assert_eq!(plan.compact, Some(2048));
        assert_eq!(plan.size, 2048);
        let clone = copy_plan(&v, Some(&access), 4096, false, false, |_| panic!("clone"));
        assert!(clone.keep_query);
        assert_eq!(clone.size, 4096);
    }

    #[test]
    fn cross_list_copy_cannot_sample_an_intermediate_replay_writer() {
        let mut v = Versions::<usize>::new();
        let mut access = CopyAccess::default();
        assert!(access.write(1));
        assert!(access.write(1));
        let a = v.record_on(256, false, 1);
        let b = v.record_on(4096, false, 1);
        v.submit(&a, false).unwrap();
        v.submit(&b, false).unwrap();
        v.submit(&a, true).unwrap();
        assert!(v.pending.is_empty());
        assert_eq!(access.read(&v, 2), None);
        v.submit(&b, true).unwrap();
        assert_eq!(v.data, 4096);
    }

    #[test]
    fn cross_list_copy_pins_release_independently_on_reset() {
        let (src, dst) = (0x1000, 0x2000);
        let mut v = Versions::<usize>::new();
        let a = v.record_on(4096, false, 1);
        v.submit(&a, false).unwrap();
        let mut first = ListAccess::new(2);
        let mut second = ListAccess::new(3);
        assert!(first.copy(src, &v, dst));
        assert!(second.copy(src, &v, dst + 4096));
        drop(first);
        let mut next = ListAccess::new(4);
        assert!(!next.write(&mut COPY_ACCESS.lock().unwrap(), src));
        drop(second);
        assert!(next.write(&mut COPY_ACCESS.lock().unwrap(), src));
        drop(next);
        let active = COPY_ACCESS.lock().unwrap();
        for at in [src, dst, dst + 4096] {
            assert!(!active.contains_key(&at));
        }
    }

    #[test]
    fn failed_or_same_list_copy_does_not_leak_empty_copy_access_entry() {
        let (src_unsub, src_same, dst_a, dst_b) =
            (0x7B01_0000u64, 0x7B02_0000, 0x7B03_0000, 0x7B04_0000);
        // Unsubmitted source -> copy() returns false and must not leave an empty entry for src_unsub.
        let mut v_unsub = Versions::<usize>::new();
        let _pending = v_unsub.record_on(4096, false, 10);
        let mut c1 = ListAccess::new(11);
        assert!(!c1.copy(src_unsub, &v_unsub, dst_a));
        assert!(!COPY_ACCESS.lock().unwrap().contains_key(&src_unsub));
        drop(c1);
        // Same-list source -> copy() returns true with read=None and must not leave an empty entry for src_same.
        let mut v_same = Versions::<usize>::new();
        let _same = v_same.record_on(4096, false, 12);
        let mut c2 = ListAccess::new(12);
        assert!(c2.copy(src_same, &v_same, dst_b));
        assert_eq!(c2.read, None);
        assert!(!COPY_ACCESS.lock().unwrap().contains_key(&src_same));
        drop(c2);
        let active = COPY_ACCESS.lock().unwrap();
        for at in [src_unsub, src_same, dst_a, dst_b] {
            assert!(!active.contains_key(&at));
        }
    }

    #[test]
    fn pending_replacement_keeps_publication_until_commit() {
        let mut v = Versions::<usize>::new();
        let first = v.record(1);
        let (fence, _) = v.submit(&first, false).unwrap();
        let next = v.record(2);
        let (later, _) = v.submit(&next, false).unwrap();
        let replacement = v.record_writer(3, true);
        assert!(v.publish(&first, fence));
        let (new_fence, _) = v.submit(&replacement, false).unwrap();
        assert!(!v.publish(&next, later));
        assert!(v.publish(&replacement, new_fence));
    }

    #[test]
    fn resetting_unsubmitted_lists_does_not_resurrect_cancelled_writers() {
        let mut v = Versions::<char>::new();
        let a = v.record('A');
        let (fence, _) = v.submit(&a, false).unwrap();
        let b = v.record('B');
        let c = v.record('C');
        v.take_pending(&b).unwrap();
        assert_eq!(v.data, 'C');
        v.take_pending(&c).unwrap();
        assert_eq!(v.data, 'A');
        assert!(v.submit(&b, false).is_none());
        assert!(v.submit(&c, false).is_none());
        assert!(v.publish(&a, fence));
        assert!(v.take_pending(&a).is_none());
        let mut unbuilt = Versions::<char>::new();
        let first = unbuilt.record('X');
        unbuilt.take_pending(&first).unwrap();
        assert!(unbuilt.latest().is_none());
        assert!(unbuilt.submit(&first, false).is_none());
    }

    #[test]
    fn free_before_remake_and_same_address_reuse_invalidate_every_old_callback() {
        let mut map = std::collections::BTreeMap::<u64, Versions<u64>>::new();
        let dest = 0x1000_u64;
        let slot = map.entry(dest).or_insert_with(Versions::new);
        let first = slot.record(dest);
        let delayed = slot.record(dest);
        let (fence, _) = slot.submit(&first, false).unwrap();
        let can_publish = |m: &mut std::collections::BTreeMap<u64, Versions<u64>>,
                           g: &Generation<u64>| {
            m.get_mut(&dest).is_some_and(|s| s.publish(g, fence))
        };
        assert!(can_publish(&mut map, &first));
        map.remove(&dest);
        assert!(!can_publish(&mut map, &first));
        let replacement = map.entry(dest).or_insert_with(Versions::new);
        let copy = replacement.record(dest);
        assert_ne!(first.allocation, copy.allocation);
        assert_eq!(replacement.submit(&copy, false).unwrap().0, fence);
        assert!(replacement.submit(&delayed, false).is_none());
        assert!(replacement.submit(&first, true).is_none());
        assert!(!can_publish(&mut map, &first));
        assert!(can_publish(&mut map, &copy));
    }

    #[test]
    fn transparent_rehydrate_compaction_replaces_submitted_generation_safely() {
        let mut v = Versions::<(u64, Arc<()>)>::new();
        let staging_lease = Arc::new(());
        let staging_weak = Arc::downgrade(&staging_lease);
        let g1 = v.record_on((0x1000, staging_lease), false, 1);
        v.submit(&g1, false).unwrap();
        // Mismatched build is ignored.
        assert!(
            v.compact_in_place(g1.build + 999, (0x2000, Arc::new(())))
                .is_none()
        );
        // Pending writer blocks background compaction.
        let pending = v.record_on((0x3000, Arc::new(())), true, 2);
        assert!(
            v.compact_in_place(g1.build, (0x2000, Arc::new(())))
                .is_none()
        );
        v.take_pending(&pending).unwrap();
        // Matching submitted generation swaps cleanly and returns displaced staging generation.
        let persistent_lease = Arc::new(());
        let displaced = v
            .compact_in_place(g1.build, (0x2000, persistent_lease.clone()))
            .unwrap();
        assert!(Arc::ptr_eq(&displaced, &g1));
        assert_eq!(v.data.0, 0x2000);
        assert!(Arc::ptr_eq(&v.data.1, &persistent_lease));
        assert_eq!(v.allocation, g1.allocation);
        // Replay of the original recording keeps allocation compatibility and works safely.
        assert!(v.submit(&g1, true).is_some());
        assert_eq!(v.data.0, 0x1000);
        // Dropping original refs after compaction releases staging lease cleanly.
        let g2_displaced = v
            .compact_in_place(g1.build, (0x2000, persistent_lease))
            .unwrap();
        drop((g1, displaced, g2_displaced));
        assert!(staging_weak.upgrade().is_none());
    }
}

/// The host structures by name, in address order: a card address in a [`Block`] for one the
/// title allocates, a title address of streamed memory for a prebuilt one (the two never meet:
/// [`structure_buffer`]). A range of streamed memory taken back finds the prebuilt structures
/// named in it ([`released`]); a block released, the structures in it ([`freed`]).
static MAP: std::sync::RwLock<Option<Structures>> = std::sync::RwLock::new(None);

/// The last answer of each post-build slot of the title's staging buffer (its
/// address): the layer buffer holding the compacted size and where in its mapping. The title
/// numbers the slots from 0 in every build call, so at most its per-call limit of them exist.
static SLOTS: Mutex<BTreeMap<u64, (Arc<PostBuild>, usize)>> = Mutex::new(BTreeMap::new());

/// The title copies `len` bytes from `from` to `to` on `l` (its `CopyBufferRegion`). True if
/// `from` is a post-build slot the host answered ([`give_sizes`]): the title's copy of a
/// compacted size into the entry's readback buffer, which its CPU reads through `Map`
/// (`tex_readback_first_qword_q`). The host's size is stored at `to` when this list has run, in
/// place of the copy (the slot's bytes in title memory are not the answer when the copy is
/// recorded).
pub(crate) fn size_copied(l: &HostList, to: usize, from: usize, len: u64) -> bool {
    if len != 8 {
        return false;
    }
    let Some((post, at)) = SLOTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&(from as u64))
        .cloned()
    else {
        return false;
    };
    l.defer_write(to as *mut u8, crate::queue::Written::Mapped(at), 8);
    l.hold(Box::new(post));
    C[C_POST_GIVEN].fetch_add(1, Ordering::Relaxed);
    true
}

fn map() -> std::sync::RwLockWriteGuard<'static, Option<Structures>> {
    MAP.write().unwrap_or_else(|e| e.into_inner())
}

#[inline]
fn map_read() -> std::sync::RwLockReadGuard<'static, Option<Structures>> {
    MAP.read().unwrap_or_else(|e| e.into_inner())
}

/// Changes of what a top level's instance pass reads of the bottom levels in [`MAP`] (their
/// name, card address, buffer and copy), counted under the map's lock: [`live`] makes its
/// table again only after one.
static BOTTOMS: AtomicU64 = AtomicU64::new(1);

/// What the instance pass reads of a bottom level, with the chunks of its span (what a top
/// level built over it holds of its memory); `None` for a top level.
#[allow(clippy::type_complexity)]
fn bottom(s: &Structure) -> Option<(u64, usize, usize, Option<(u64, u32, u32)>)> {
    use windows::core::Interface;
    (!s.top).then(|| {
        (
            s.gpu,
            s.resource.as_raw() as usize,
            s.range.as_ref().map_or(0, |r| Arc::as_ptr(r) as usize),
            s.span.as_ref().map(|p| p.chunks()),
        )
    })
}

/// Verifies that a DXR copy's source and destination GPU VA ranges are strictly non-overlapping
/// and non-empty (DXR requires disjoint ranges for `CopyRaytracingAccelerationStructure`;
/// ported from `skuza-oss/vodka`, GPL-3.0-or-later).
#[inline]
fn disjoint_copy(source: u64, source_size: u64, dest: u64, dest_size: u64) -> bool {
    source_size != 0
        && dest_size != 0
        && source
            .checked_add(source_size)
            .zip(dest.checked_add(dest_size))
            .is_some_and(|(src_end, dst_end)| src_end <= dest || dst_end <= source)
}

/// `MAP` precedes `HEAP_SLOTS` and `COPY_ACCESS`. Never call a command list,
/// retire, release a lease or remake a descriptor under these locks.
struct Displaced {
    versions: Versions,
    _shown: Vec<Shown>,
}

// SAFETY: `Versions` (`Generation<Structure>`) and `Shown` hold only free-threaded D3D12
// objects and `Send + Sync` smart pointers.
unsafe impl Send for Displaced {}

/// Retires a displaced entry behind both the recording command list (`l.hold`)
/// and any already-submitted GPU work (`retire_release` when the list resets or
/// cancels without running).
struct RetireOnDrop(Option<Displaced>);

impl Drop for RetireOnDrop {
    fn drop(&mut self) {
        if let Some(old) = self.0.take() {
            crate::host::retire_release(0, old);
        }
    }
}

/// Takes the structure versions mapped at `at` out, capturing any shown heap-slot entries
/// for retirement strictly outside both `MAP` and `HEAP_SLOTS`.
fn gone(m: &mut Structures, at: u64) -> Option<Displaced> {
    let versions = m.remove(&at)?;
    if versions.readers().any(|g| !g.top) {
        BOTTOMS.fetch_add(1, Ordering::Release);
    }
    let mut shown = Vec::new();
    if versions.readers().any(|g| g.top) {
        unshow(at, &mut shown);
    }
    Some(Displaced {
        versions,
        _shown: shown,
    })
}

fn unshow(at: u64, shown: &mut Vec<Shown>) {
    if let Some(s) = heap_slots_mut().as_mut() {
        if let Some(old) = s.built.remove(&at) {
            shown.push(old);
        }
        for (title, now) in s.by_handle.values_mut() {
            if *title == at
                && let Some(old) = now.take()
            {
                shown.push(old);
            }
        }
    }
}

fn current(at: u64) -> Option<Arc<Generation>> {
    map_read().as_ref()?.get(&at)?.latest().cloned()
}

/// A placement or copy can fail after consulting the title or driver.
/// Only invalidate the allocation we sized against, never a concurrent replacement.
fn take_previous(at: u64, previous: Option<&Arc<Generation>>) -> Option<Displaced> {
    let previous = previous?;
    let mut guard = map();
    let m = guard.as_mut()?;
    if m.get(&at).is_none_or(|s| s.build != previous.build) {
        return None;
    }
    gone(m, at)
}

fn discard_previous(at: u64, previous: Option<&Arc<Generation>>) {
    let old = take_previous(at, previous);
    ended(at, old);
}

/// Like [`discard_previous`], additionally holding any displaced entry on `l` until list
/// reset so it cannot drop immediately when the GPU is momentarily idle during recording.
fn discard_previous_on(l: &HostList, at: u64, previous: Option<&Arc<Generation>>) {
    let old = take_previous(at, previous);
    ended_on(l, at, old);
}

fn discard(at: u64) {
    let old = map().as_mut().and_then(|m| gone(m, at));
    ended(at, old);
}

/// Like [`discard`], holding any displaced entry on `l` until list reset and retiring it
/// behind in-flight submissions on drop.
fn discard_on(l: &HostList, at: u64) {
    let old = map().as_mut().and_then(|m| gone(m, at));
    ended_on(l, at, old);
}

/// A batch is captured by a list's submission step, not by `MAP`. Clearing
/// an unsubmitted list drops the step and rolls back only its own builds.
/// The same batch keeps every writer and its input alive up to list reset.
#[derive(Default)]
struct Recordings {
    writes: Vec<(u64, Arc<Generation>)>,
    prior: Vec<Arc<Generation>>,
    submitted: AtomicBool,
}

impl Recordings {
    fn put(&mut self, m: &mut Structures, at: u64, list: u64, data: Structure) -> Arc<Generation> {
        let old = m.get(&at);
        let changed = old.and_then(|s| s.for_list(list)).and_then(|g| bottom(g)) != bottom(&data);
        let replacement = old.is_some_and(|s| {
            s.top != data.top
                || s.gpu != data.gpu
                || s.resource != data.resource
                || s.lease.as_ref().map(Arc::as_ptr) != data.lease.as_ref().map(Arc::as_ptr)
        });
        if let Some(s) = old {
            self.prior.extend(s.readers().cloned());
        }
        let g = m
            .entry(at)
            .or_insert_with(Versions::new)
            .record_on(data, replacement, list);
        self.writes.push((at, g.clone()));
        if changed {
            BOTTOMS.fetch_add(1, Ordering::Release);
        }
        #[cfg(feature = "diagnostics")]
        with(&ENDED, |e| e.remove(&at));
        g
    }

    fn attach(self, list: &HostList) {
        list.defer_host(move || self.submit());
    }

    fn submit(&self) {
        let replay = self.submitted.swap(true, Ordering::Relaxed);
        let mut old = Vec::new();
        let mut shown = Vec::new();
        let mut remakes = Vec::new();
        {
            let mut guard = map();
            let Some(m) = guard.as_mut() else { return };
            for (dest, g) in &self.writes {
                let Some(s) = m.get_mut(dest) else { continue };
                // Submission changes the default for foreign lists and may also
                // remove pending writers from superseded allocations.
                let changed = s.submitted.as_ref().and_then(|p| bottom(p)) != bottom(g)
                    || s.pending
                        .iter()
                        .any(|p| p.allocation < g.allocation && bottom(p) != bottom(g));
                let Some((submission, previous)) = s.submit(g, replay) else {
                    continue;
                };
                if previous
                    .as_ref()
                    .is_some_and(|p| p.top && p.allocation != g.allocation)
                {
                    unshow(*dest, &mut shown);
                }
                old.extend(previous);
                if changed {
                    BOTTOMS.fetch_add(1, Ordering::Release);
                }
                if g.top {
                    remakes.push(Remake {
                        dest: *dest,
                        generation: g.clone(),
                        submission,
                    });
                }
            }
        }
        // A static prebuilt structure written over at its name stays for a later
        // name of the same content.
        blas_cache_keep(old.iter().map(|g| &**g));
        // `STARTED` includes this submission. Retiring here covers readers
        // submitted after recording and before this writer actually ran.
        if !old.is_empty() || !shown.is_empty() {
            crate::host::retire_release(0, (old, shown));
        }
        if !remakes.is_empty() {
            H[H_RETIRED].fetch_add(remakes.len() as u64, Ordering::Relaxed);
            crate::host::retire(remakes);
        }
    }
}

impl Drop for Recordings {
    fn drop(&mut self) {
        if !self.submitted.load(Ordering::Relaxed) && !self.writes.is_empty() {
            let mut guard = map();
            let Some(m) = guard.as_mut() else { return };
            for (at, g) in self.writes.iter().rev() {
                let Some(s) = m.get_mut(at) else { continue };
                let before = s.for_list(g.list).and_then(|p| bottom(p));
                // `self.writes` still owns the removed generation.
                if s.take_pending(g).is_none() {
                    continue;
                }
                if s.latest().is_none() {
                    m.remove(at);
                }
                if before
                    != m.get(at)
                        .and_then(|v| v.for_list(g.list))
                        .and_then(|p| bottom(p))
                {
                    BOTTOMS.fetch_add(1, Ordering::Release);
                }
            }
        }
    }
}

/// Appends bottom-level entries and their optional holds. The table and offsets have one
/// item per bottom level; the hold lists and ranges contain only present values.
fn live_parts<'a, I, B, L, S, R>(
    items: I,
    count: usize,
    buffer_key: impl Fn(&B) -> usize,
) -> (Vec<u64>, Vec<u32>, Vec<B>, Vec<L>, Vec<S>, Vec<R>)
where
    I: IntoIterator<
        Item = (
            bool,
            u64,
            u64,
            u32,
            &'a B,
            Option<&'a L>,
            Option<&'a S>,
            Option<&'a R>,
        ),
    >,
    B: Clone + 'a,
    L: Clone + 'a,
    S: Clone + 'a,
    R: Clone + 'a,
{
    let mut table = Vec::with_capacity(count * 2);
    let mut offsets = Vec::with_capacity(count);
    let mut buffers = Vec::new();
    // Deduplicate shared BLAS slabs inline without per-BLAS AddRef/Release + sort/dedup
    // (ported from `larpcity/larp` #6124, GPL-3.0-or-later).
    let mut held_buffers =
        crate::host::FastSet::with_capacity_and_hasher(count.min(64), Default::default());
    let mut leases = Vec::with_capacity(count);
    let mut spans = Vec::with_capacity(count);
    let mut ranges = Vec::with_capacity(count);
    for (top, address, gpu, offset, buffer, lease, span, range) in items {
        if top {
            continue;
        }
        table.extend_from_slice(&[address, gpu]);
        offsets.push(offset);
        if held_buffers.insert(buffer_key(buffer)) {
            buffers.push(buffer.clone());
        }
        if let Some(lease) = lease {
            leases.push(lease.clone());
        }
        if let Some(span) = span {
            spans.push(span.clone());
        }
        if let Some(range) = range {
            ranges.push(range.clone());
        }
    }
    (table, offsets, buffers, leases, spans, ranges)
}

/// 32-bit hash mixer shared between CPU [`build_live_hash`] and HLSL [`INSTANCES`].
/// Bottom-level addresses are 256-byte aligned, so shift right by 8 before mixing.
#[inline]
fn live_hash(addr: u64) -> u32 {
    let lo = addr as u32;
    let hi = (addr >> 32) as u32;
    let mut h = ((lo >> 8) | (hi << 24)) ^ (hi >> 8);
    h ^= h >> 16;
    h = h.wrapping_mul(0x7FEB_352D);
    h ^= h >> 15;
    h = h.wrapping_mul(0x846C_A68B);
    h ^= h >> 16;
    h
}

/// Builds a power-of-two open-addressed linear-probing hash table (`load <= 50%`)
/// from the sorted `(title_addr, host_gpu)` pairs and `offsets`.
/// Returns `(hash_table, hash_offsets, hash_mask)` where `title_addr == 0` marks
/// an empty slot (`hash_mask == 0` when `offsets.is_empty()`).
fn build_live_hash(table: &[u64], offsets: &[u32]) -> (Vec<u64>, Vec<u32>, u32) {
    let n = offsets.len();
    if n == 0 {
        return (Vec::new(), Vec::new(), 0);
    }
    let cap = (n * 2).next_power_of_two().max(16);
    let mask = (cap - 1) as u32;
    let mut htable = vec![0u64; cap * 2];
    let mut hoffsets = vec![NONE; cap];
    for (i, &off) in offsets.iter().enumerate() {
        let title = table[2 * i];
        let host_gpu = table[2 * i + 1];
        if title == 0 {
            continue;
        }
        let mut slot = (live_hash(title) & mask) as usize;
        while htable[2 * slot] != 0 {
            slot = (slot + 1) & (mask as usize);
        }
        htable[2 * slot] = title;
        htable[2 * slot + 1] = host_gpu;
        hoffsets[slot] = off;
    }
    (htable, hoffsets, mask)
}

/// Size of each bump-suballocated VRAM (`GPU_UPLOAD` / `UPLOAD`) slab backing [`Live`]
/// hash tables (eliminates per-rebuild `CreateCommittedResource` churn while keeping
/// every in-flight [`Live`] table immutable in VRAM until its referencing lists reset).
const LIVE_SLAB_BYTES: u64 = 2 << 20;

/// Persistent CPU-mappable VRAM slab suballocated into 256-byte-aligned [`Live`] slices.
struct LiveSlab {
    resource: ID3D12Resource,
    data: *mut u8,
    gpu: u64,
    len: u64,
}
// SAFETY: D3D12 objects are free-threaded; each suballocated slice is written once before publication.
unsafe impl Send for LiveSlab {}
// SAFETY: as above.
unsafe impl Sync for LiveSlab {}

struct LivePool {
    slab: Option<Arc<LiveSlab>>,
    cursor: u64,
}

static LIVE_POOL: Mutex<LivePool> = Mutex::new(LivePool {
    slab: None,
    cursor: 0,
});

/// Allocates a 256-byte-aligned slice of `total_bytes` inside the current [`LiveSlab`]
/// (or a fresh slab on wrap/oversize), returning `(slab, mapped_ptr, gpu_va)`.
fn alloc_live_slice(total_bytes: u64) -> Option<(Arc<LiveSlab>, *mut u8, u64)> {
    let h = host()?;
    let aligned = total_bytes.max(16).next_multiple_of(256);
    let make_slab = |size: u64| -> Option<Arc<LiveSlab>> {
        let (resource, data) = h
            .card_mapped_buffer_as(crate::hostmem::Pool::RayTracing, size, false)
            .or_else(|| h.upload_buffer(crate::hostmem::Pool::RayTracing, size))?;
        crate::host::name(&resource, || "host ray tracing: live BLAS hash slab".into());
        // SAFETY: live mapped buffer.
        let gpu = unsafe { resource.GetGPUVirtualAddress() };
        Some(Arc::new(LiveSlab {
            resource,
            data,
            gpu,
            len: size,
        }))
    };
    if aligned > LIVE_SLAB_BYTES / 2 {
        let slab = make_slab(aligned)?;
        let (data, gpu) = (slab.data, slab.gpu);
        return Some((slab, data, gpu));
    }
    let mut pool = LIVE_POOL.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(slab) = pool.slab.as_ref().cloned()
        && pool.cursor.saturating_add(aligned) <= slab.len
    {
        let off = pool.cursor;
        pool.cursor = off + aligned;
        // SAFETY: `off + aligned <= slab.len` within persistent mapping.
        let ptr = unsafe { slab.data.add(off as usize) };
        let gpu = slab.gpu + off;
        return Some((slab, ptr, gpu));
    }
    let slab = make_slab(LIVE_SLAB_BYTES)?;
    let (data, gpu) = (slab.data, slab.gpu);
    let old_slab = pool.slab.replace(slab.clone());
    pool.cursor = aligned;
    drop(pool);
    drop(old_slab);
    Some((slab, data, gpu))
}

/// Computes `(offsets_off, total_bytes)` for a [`Live`] hash table layout
/// `[hash_table | pad16 | hash_offsets]`.
#[inline]
fn live_hash_layout(hash_table_len: usize, hash_offsets_len: usize) -> (u64, u64) {
    let table_bytes = (hash_table_len as u64 * 8).max(16);
    let offsets_off = table_bytes.next_multiple_of(16);
    let offsets_bytes = (hash_offsets_len as u64 * 4).max(16);
    (offsets_off, offsets_off + offsets_bytes)
}

/// The bottom levels alive, as a top level's instance pass reads them: an open-addressed
/// hash table of `(title_addr, host_gpu)` pairs with matching pool offsets in CPU-mappable
/// VRAM (`GPU_UPLOAD` when available, else `UPLOAD`) so TLAS instance passes resolve each
/// BLAS in ~1–2 VRAM loads instead of a binary search over PCIe system RAM.
struct Live {
    /// Shared across recordings only if pending writers cannot change any entry.
    list: Option<u64>,
    #[cfg(feature = "diagnostics")]
    table: Vec<u64>,
    #[cfg(feature = "diagnostics")]
    offsets: Vec<u32>,
    hash_table: Vec<u64>,
    hash_offsets: Vec<u32>,
    hash_mask: u32,
    /// Suballocated slice of a [`LiveSlab`] holding `[hash_table | pad16 | hash_offsets]`
    /// so TLAS instance passes bind it directly without per-rebuild resource creation.
    gpu_buf: Option<(Arc<LiveSlab>, u64, u64)>,
    holds: Arc<Holds>,
    ranges: Arc<Vec<Arc<Range>>>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Live {}
// SAFETY: as above.
unsafe impl Sync for Live {}

/// [`Live`]s made, for the report.
static TABLES: AtomicU64 = AtomicU64::new(0);

/// Scoped [`Live`]s kept at once: one per list recording top levels while
/// bottom-level builds are pending, so concurrent lists do not evict each other
/// (ported from `skuza-oss/vodka` `24c529a`, GPL-3.0-or-later).
const LIVE_SCOPED: usize = 4;

/// The [`Live`]s made at one count of [`BOTTOMS`]: the one every list may
/// use, and those scoped to one list ([`Live::list`]). Entries of an older
/// count are let go of when one of a newer count is kept.
struct LiveCache<T> {
    at: u64,
    shared: Option<Arc<T>>,
    scoped: [Option<(u64, Arc<T>)>; LIVE_SCOPED],
    /// The scoped entry to replace next when all are taken.
    next: usize,
}

impl<T> LiveCache<T> {
    const fn new() -> Self {
        Self {
            at: 0,
            shared: None,
            scoped: [const { None }; LIVE_SCOPED],
            next: 0,
        }
    }

    /// The entry made at `at` that `list` may use.
    fn get(&self, at: u64, list: u64) -> Option<Arc<T>> {
        if self.at != at {
            return None;
        }
        if let Some(shared) = &self.shared {
            return Some(shared.clone());
        }
        self.scoped
            .iter()
            .flatten()
            .find(|(id, _)| *id == list)
            .map(|(_, live)| live.clone())
    }

    /// Keeps `live`, made at `at` (scoped to `scope`, if any). What it lets go
    /// of is returned, to be dropped with no lock held.
    fn put(&mut self, at: u64, scope: Option<u64>, live: Arc<T>) -> Vec<Arc<T>> {
        let mut old = Vec::new();
        if self.at != at {
            if at < self.at {
                // Made from an older map than one kept: not kept.
                return old;
            }
            self.at = at;
            old.extend(self.shared.take());
            old.extend(
                self.scoped
                    .iter_mut()
                    .filter_map(|e| e.take().map(|(_, l)| l)),
            );
            self.next = 0;
        }
        match scope {
            None => old.extend(self.shared.replace(live)),
            Some(list) => {
                let i = self
                    .scoped
                    .iter()
                    .position(|e| e.as_ref().is_some_and(|(id, _)| *id == list))
                    .or_else(|| self.scoped.iter().position(Option::is_none))
                    .unwrap_or_else(|| {
                        let i = self.next;
                        self.next = (i + 1) % LIVE_SCOPED;
                        i
                    });
                old.extend(self.scoped[i].replace((list, live)).map(|(_, l)| l));
            }
        }
        old
    }
}

/// The [`Live`]s made last and the count of [`BOTTOMS`] they were made at.
static LIVE: std::sync::RwLock<LiveCache<Live>> = std::sync::RwLock::new(LiveCache::new());

/// The bottom levels alive now ([`Live`]): one made while no bottom level changed since that
/// `list` may use, else made here (the map is locked for the reading of its entries only).
fn live(list: u64) -> Arc<Live> {
    let fast_at = BOTTOMS.load(Ordering::Acquire);
    if let Some(live) = LIVE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(fast_at, list)
    {
        return live;
    }
    let mut kept = LIVE.write().unwrap_or_else(|e| e.into_inner());
    let (at, scoped, table, offsets, buffers, leases, spans, ranges) = {
        let m = map_read();
        let at = BOTTOMS.load(Ordering::Acquire);
        if let Some(live) = kept.get(at, list) {
            return live;
        }
        let mut scoped = false;
        let count = m.as_ref().map_or(0, BTreeMap::len);
        let mut selected: Vec<(u64, &Generation)> = Vec::with_capacity(count);
        if let Some(m) = m.as_ref() {
            for (&address, versions) in m {
                if !scoped && !versions.pending.is_empty() {
                    let submitted = versions.submitted.as_ref().and_then(|g| bottom(g));
                    scoped = versions.pending.iter().any(|g| bottom(g) != submitted);
                }
                let Some(s) = versions.for_list(list).filter(|g| !g.top) else {
                    continue;
                };
                selected.push((address, s));
            }
        }
        let items = selected.iter().map(|&(address, s)| {
            (
                false,
                address,
                s.gpu,
                s.range.as_ref().map_or(NONE, |r| r.at as u32),
                &s.resource,
                s.lease.as_ref(),
                s.span.as_ref(),
                s.range.as_ref(),
            )
        });
        let (table, offsets, buffers, leases, spans, ranges) =
            live_parts(items, selected.len(), |r| r.as_raw() as usize);
        (at, scoped, table, offsets, buffers, leases, spans, ranges)
    };
    let (hash_table, hash_offsets, hash_mask) = build_live_hash(&table, &offsets);
    let (offsets_off, total_bytes) = live_hash_layout(hash_table.len(), hash_offsets.len());
    let gpu_buf = alloc_live_slice(total_bytes).map(|(slab, ptr, base_gpu)| {
        // SAFETY: mapped slice covers `total_bytes` inside live `LiveSlab`.
        unsafe {
            if !hash_table.is_empty() {
                std::ptr::copy_nonoverlapping(
                    hash_table.as_ptr().cast::<u8>(),
                    ptr,
                    hash_table.len() * 8,
                );
            }
            if !hash_offsets.is_empty() {
                std::ptr::copy_nonoverlapping(
                    hash_offsets.as_ptr().cast::<u8>(),
                    ptr.add(offsets_off as usize),
                    hash_offsets.len() * 4,
                );
            }
        }
        (slab, base_gpu, base_gpu + offsets_off)
    });
    // Once copied into the immutable VRAM `LiveSlab`, the CPU fallback vectors are unneeded.
    let (hash_table, hash_offsets) = if gpu_buf.is_some() {
        (Vec::new(), Vec::new())
    } else {
        (hash_table, hash_offsets)
    };
    let live = Arc::new(Live {
        list: scoped.then_some(list),
        #[cfg(feature = "diagnostics")]
        table,
        #[cfg(feature = "diagnostics")]
        offsets,
        hash_table,
        hash_offsets,
        hash_mask,
        gpu_buf,
        ranges: Arc::new(ranges),
        holds: Arc::new(Holds {
            buffers,
            leases,
            spans,
        }),
    });
    TABLES.fetch_add(1, Ordering::Relaxed);
    let old = kept.put(at, live.list, live.clone());
    drop(kept);
    drop(old);
    live
}

/// What a top level holds of the bottom levels alive when it was built ([`Live`]): the buffers
/// they lie in, each once (the arena's [`Block`], the [`Slab`]s), the prebuilt ones'
/// ranges ([`Lease`]) and the spans of the others' bytes in a reserved block ([`Span`]), so
/// that no buffer a top level's instances may name is released, no slab range is another
/// structure's, and no chunk of a bottom level's memory is unmapped, while the top level stands
/// or a list that built or used it is not reset (a top-level build may read its bottom levels).
/// (A range of the arena is the title's to hand out again, by its own order.)
struct Holds {
    #[allow(dead_code)]
    buffers: Vec<ID3D12Resource>,
    #[allow(dead_code)]
    leases: Vec<Arc<Lease>>,
    #[allow(dead_code)]
    spans: Vec<Arc<Span>>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Holds {}
// SAFETY: as above.
unsafe impl Sync for Holds {}

/// Hold one complete generation per recording, including the instance array,
/// position ranges, leases and spans. Never deduplicate by a reusable GPU VA.
fn keep_generation(list: &HostList, g: Arc<Generation>) {
    if list.first(Arc::as_ptr(&g) as usize) {
        list.hold(Box::new(g));
    }
}

/// The recorded binding may run before, between, or after queued rebuilds.
/// Snapshot both the submitted owner and all still-recordable generations.
/// A later writer retires the previous submitted owner behind the GPU fence.
///
/// The first is the generation the binding names. With
/// [`visible_readers`] it is the one visible to `list` (its own newest
/// pending build, else the submitted one): a newer pending build recorded on
/// another list may run later or never, and with a replacement allocation
/// it names a buffer not built yet, which a trace there can hang the card
/// on (0x887A0006). None visible: nothing, so the dispatch takes the
/// unbuilt path. Otherwise the newest, as before.
fn readers(title: u64, list: u64) -> smallvec::SmallVec<[Arc<Generation>; 4]> {
    let guard = map_read();
    let visible = visible_readers();
    let Some(s) = guard
        .as_ref()
        .and_then(|m| m.get(&title))
        .filter(|s| visible || s.top)
    else {
        return smallvec::SmallVec::new();
    };
    let first = if visible {
        s.for_list(list)
    } else {
        s.latest()
    };
    let Some(first) = first.cloned() else {
        return smallvec::SmallVec::new();
    };
    let slots = heap_slots();
    let built = slots
        .as_ref()
        .and_then(|h| h.built.get(&title))
        .and_then(|shown| shown.generation.as_ref());
    let mut held = smallvec::SmallVec::new();
    readers_into_from(s, &first, built, &mut held);
    held
}

/// `REVIVE_RT_VISIBLE_READERS=1` (default off until a look at ray-traced
/// shadows on a fast drive): a ray-query binding names only a top-level
/// build its list can see ([`readers`]). Not strictly exact when the other
/// list happens to run first (then a frame drops a dispatch the newest
/// build would have served). Ported from skuza-oss/vodka 07bf934 (#3295,
/// GPL-3.0-or-later).
fn visible_readers() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = vx_core::switch::on("REVIVE_RT_VISIBLE_READERS");
        if on {
            tracing::info!("host ray tracing: bindings name only builds their list can see (REVIVE_RT_VISIBLE_READERS=1)");
        }
        on
    })
}

/// [`readers`] of the top level `s` with `built` (its last published generation in
/// [`HEAP_SLOTS`]), appended to `held`: the newest, every other outstanding one, and `built`
/// if neither is it. The caller holds `MAP` (read) and then `HEAP_SLOTS`, in that order.
fn readers_into<T, A: smallvec::Array<Item = Arc<Generation<T>>>>(
    s: &Versions<T>,
    built: Option<&Arc<Generation<T>>>,
    held: &mut smallvec::SmallVec<A>,
) {
    readers_into_from(s, s.latest().unwrap(), built, held);
}

/// [`readers_into`] with `first` (one of `s`'s generations) first, then every
/// other outstanding one and `built`, each once.
fn readers_into_from<T, A: smallvec::Array<Item = Arc<Generation<T>>>>(
    s: &Versions<T>,
    first: &Arc<Generation<T>>,
    built: Option<&Arc<Generation<T>>>,
    held: &mut smallvec::SmallVec<A>,
) {
    let start = held.len();
    held.push(first.clone());
    held.extend(s.readers().filter(|g| g.build != first.build).cloned());
    if let Some(g) = built
        && !held[start..].iter().any(|owner| Arc::ptr_eq(owner, g))
    {
        held.push(g.clone());
    }
}

/// The distinct title addresses of a dispatch's heap slots: the first 32
/// inline (a frame's views of top levels are few), the rest in a set.
#[derive(Default)]
struct Titles {
    inline: [u64; 32],
    len: usize,
    spill: crate::host::FastSet<u64>,
}

impl Titles {
    /// True the first time `title` is inserted.
    fn insert(&mut self, title: u64) -> bool {
        if self.inline[..self.len].contains(&title) {
            return false;
        }
        if self.len < self.inline.len() {
            self.inline[self.len] = title;
            self.len += 1;
            return true;
        }
        self.spill.insert(title)
    }

    fn iter(&self) -> impl Iterator<Item = u64> + '_ {
        self.inline[..self.len]
            .iter()
            .copied()
            .chain(self.spill.iter().copied())
    }
}

/// The record at `at` ends, as the title gives the memory there back (counted: a structure
/// was there, or none was).
fn end_at(at: u64) {
    let gone = map().as_mut().and_then(|m| gone(m, at));
    C[if gone.is_some() {
        C_FREED
    } else {
        C_FREED_OTHER
    }]
    .fetch_add(1, Ordering::Relaxed);
    ended(at, gone);
}

/// The structure at `at`, taken out of the map, ends: the heap slots that show it stop, and the
/// diagnostics' records of it. Retired here, with no lock of this module held: its buffer, and
/// its range of a [`Slab`], live on while a top level or a list holds them.
fn ended(_at: u64, gone: Option<Displaced>) {
    #[cfg(feature = "diagnostics")]
    {
        with(&MADE, |m| m.remove(&_at));
        with(&TOPS, |m| m.remove(&_at));
    }
    if let Some(old) = gone {
        // A static prebuilt structure stays for a later name of the same content.
        blas_cache_keep(old.versions.submitted.as_deref());
        crate::host::retire_release(0, old);
    }
}

fn ended_on(l: &HostList, _at: u64, gone: Option<Displaced>) {
    #[cfg(feature = "diagnostics")]
    {
        with(&MADE, |m| m.remove(&_at));
        with(&TOPS, |m| m.remove(&_at));
    }
    if let Some(old) = gone {
        blas_cache_keep(old.versions.submitted.as_deref());
        l.hold(Box::new(RetireOnDrop(Some(old))));
    }
}

/// The streaming allocator takes back `[at, at + len)` of its arena (`crate::pager`, a block or
/// a small page's slots, beside `crate::pieces::released`): the structures named in it end, as
/// [`freed`] ends one. On the console a prebuilt structure is bytes of its resource's memory
/// and goes with it; the title frees none. A structure the title
/// allocates is named by a card address, which never lies in streamed memory's range
/// ([`structure_buffer`]), so only prebuilt ones are found here (any other is counted).
///
/// Called under the title's pager lock and the allocator's, from a title thread: this module's
/// locks are taken in `MAP` -> `HEAP_SLOTS` order. Retirement and resource drops
/// happen outside both locks. Neither is held when acquiring the pager's locks.
pub(crate) fn released(at: usize, len: usize) {
    if made().is_none() || len == 0 {
        return;
    }
    let (from, to) = (at as u64, at as u64 + len as u64);
    // A keyed build not yet run that reads these bytes may read another resource's.
    packed_cache::released(from, to);
    content_released(from, to);
    let ended_here: Vec<(u64, Displaced)> = {
        let mut m = map();
        let Some(m) = m.as_mut() else { return };
        let names: Vec<u64> = m.range(from..to).map(|(&a, _)| a).collect();
        names
            .into_iter()
            .filter_map(|a| gone(m, a).map(|s| (a, s)))
            .collect()
    };
    for (name, s) in ended_here {
        C[C_ENDED_WITH_MEMORY].fetch_add(1, Ordering::Relaxed);
        if s.versions.lease.is_none() {
            C[C_ENDED_UNLEASED].fetch_add(1, Ordering::Relaxed);
        }
        #[cfg(feature = "diagnostics")]
        with(&ENDED, |e| e.insert(name, ()));
        ended(name, Some(s));
    }
}

/// The host GPU address of the top level a structure view names, for a translated query
/// (`draw.rs`): the host structure mapped at `title`, else our empty one; kept alive with
/// what it holds until `list` is reset. `None` before [`Ready`] is made: the dispatch is
/// dropped. Counted for the program `hash` (as logs name it), whose structure view `view`
/// (its slot: `sites::view_slot` for a program of the table, the `k` a replacement's
/// declaration gives otherwise) this is.
///
/// Beside it, from the same look-up, the address of that top level's instance array
/// ([`SLOT_INSTANCES`]): for the empty top level, or one with no instances, the pool's start
/// (a top level with no instances has no hit, so it is not read).
pub(crate) fn structure(
    list: &HostList,
    title: Option<u64>,
    hash: &str,
    view: u32,
) -> Option<(u64, u64)> {
    #[cfg(feature = "diagnostics")]
    if let (Some(t), Some(k)) = (
        title,
        u64::from_str_radix(hash, 16)
            .ok()
            .and_then(vx_shader::emit::sites::program),
    ) {
        with(&BOUND_TOPS, |m| m.insert((k, view), t));
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = view;
    let ready = made();
    let Some(ready) = ready else {
        count(hash, P_DROPPED);
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(
                "host ray tracing: a program translated with ray queries is dispatched before the host side is ready \
                 (no builder call yet, the builder not hooked, or the tier refused): its dispatches are dropped until it is"
            );
        });
        return None;
    };
    let pool = ready.copies.gpu;
    if let Some(title) = title {
        let held = readers(title, list.id());
        // (A level that is no top level binds nothing: the unbuilt path.)
        if let Some(s) = held.first().filter(|s| s.top) {
            let binding = (s.gpu, pool + s.range.as_ref().map_or(0, |r| r.at));
            for g in held {
                keep_generation(list, g);
            }
            list.note_rt_read();
            count(hash, P_BOUND_HOST);
            return Some(binding);
        }
    }
    // A top level inside the title's structure memory that the host has not built yet:
    // drop the dispatch instead of binding the empty TLAS, preventing AMD GPU hangs
    // (0x887A0006) on early world frames before the first build lands.
    // Adapted from `iceboerg00/larp-amd` (GPL-3.0-or-later); `REVIVE_DROP_UNBUILT_RT=0`
    // binds the empty TLAS as before.
    if drop_unbuilt()
        && let Some(t) = title.filter(|&t| t != 0 && in_structure_memory(t))
    {
        count(hash, P_DROPPED);
        dropped_unbuilt(
            hash,
            t,
            "a top level in the title's structure memory not built yet",
        );
        return None;
    }
    list.keep(&ready.empty);
    list.note_rt_read();
    count(hash, P_BOUND_EMPTY);
    Some((ready.empty_gpu, pool))
}

/// Whether `at` lies in a block of the title's structure memory ([`Block`], named by its card
/// address): a top level the title allocated, built or not.
fn in_structure_memory(at: u64) -> bool {
    let b = blocks();
    b.by_gpu
        .range(..=at)
        .next_back()
        .is_some_and(|(&gpu, block)| at < gpu + block.width)
}

/// Whether a dispatch that would run over structures nothing has built is dropped: a top level
/// of the title's structure memory not built yet ([`structure`]), or a program walking the
/// console's structures ([`walks_unbuilt`]). On unless `REVIVE_DROP_UNBUILT_RT` is `0`, `off`,
/// or `false` (adapted from `iceboerg00/larp-amd`, GPL-3.0-or-later).
fn drop_unbuilt() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("REVIVE_DROP_UNBUILT_RT").map_or(true, |v| {
            !matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "off" | "false"
            )
        })
    })
}

/// A dispatch of the program `hash` dropped by [`drop_unbuilt`]'s rule: said once per program.
fn dropped_unbuilt(hash: &str, title: u64, why: &str) {
    thread_local! {
        static LOCAL: std::cell::RefCell<crate::host::FastSet<u64>> =
            std::cell::RefCell::new(crate::host::FastSet::default());
    }
    if let Ok(key) = u64::from_str_radix(hash, 16)
        && LOCAL.with(|s| s.borrow().contains(&key))
    {
        return;
    }
    static SAID: std::sync::RwLock<Vec<String>> = std::sync::RwLock::new(Vec::new());
    let already = SAID
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|h| h == hash);
    if !already {
        let mut said = SAID.write().unwrap_or_else(|e| e.into_inner());
        if !said.iter().any(|h| h == hash) {
            said.push(hash.to_owned());
            tracing::warn!(
                hash,
                title = format_args!("{title:#x}"),
                why,
                "host ray tracing: a dispatch over structures nothing has built is dropped (REVIVE_DROP_UNBUILT_RT=0 runs it)"
            );
        }
    }
    if let Ok(key) = u64::from_str_radix(hash, 16) {
        LOCAL.with(|s| {
            s.borrow_mut().insert(key);
        });
    }
}

/// Whether the active D3D12 adapter is an AMD GPU (`VendorId == 0x1002`), detected once
/// via `GetAdapterLuid` + DXGI (avoids touching `host.rs` while letting `rt.rs` apply
/// AMD-specific update flag rules accurately).
fn host_is_amd() -> bool {
    static IS_AMD: OnceLock<bool> = OnceLock::new();
    *IS_AMD.get_or_init(|| {
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory4};
        let Some(h) = host() else {
            return false;
        };
        // SAFETY: queries LUID of live D3D12 device and resolves its DXGI adapter descriptor.
        unsafe {
            let luid = h.device.GetAdapterLuid();
            let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory4>() else {
                return false;
            };
            let Ok(adapter) = factory.EnumAdapterByLuid::<IDXGIAdapter1>(luid) else {
                return false;
            };
            let Ok(desc) = adapter.GetDesc1() else {
                return false;
            };
            desc.VendorId == 0x1002
        }
    })
}

/// Checks whether an existing structure `(top, updatable, build_flags, geom_sig)` can legally be
/// updated in place with `PERFORM_UPDATE` (`flags` and `geom_sig`; ported from
/// `larpcity/larp` #5464, GPL-3.0-or-later).
#[inline]
fn update_compatible(
    existing: (bool, bool, u32, u64),
    top: bool,
    flags: u32,
    geom_sig: u64,
) -> bool {
    let mask = !(PERFORM_UPDATE | ALLOW_COMPACTION);
    existing.0 == top
        && existing.1
        && (existing.2 & mask) == (flags & mask)
        && existing.3 == geom_sig
}

// Only count fallbacks when recording, never during the earlier size and
// scratch checks. The AMD-only bucket requires an otherwise legal refit.
#[cfg(any(feature = "diagnostics", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RebuildReason {
    Missing,
    Level,
    Static,
    Geometry,
    Flags,
    AmdCompaction,
}

#[cfg(feature = "diagnostics")]
static REBUILDS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

#[cfg(any(feature = "diagnostics", test))]
fn rebuild_reason(
    existing: Option<(bool, bool, u32, u64)>,
    top: bool,
    geom_sig: u64,
    flags: u32,
    amd: bool,
) -> RebuildReason {
    match existing {
        None => RebuildReason::Missing,
        Some(s) if s.0 != top => RebuildReason::Level,
        Some(s) if !s.1 => RebuildReason::Static,
        Some(s) if s.3 != geom_sig => RebuildReason::Geometry,
        Some(s)
            if amd
                && (s.2 ^ flags) & ALLOW_COMPACTION != 0
                && update_compatible(s, top, flags, geom_sig) =>
        {
            RebuildReason::AmdCompaction
        }
        Some(_) => RebuildReason::Flags,
    }
}

/// Stable signature of an RT structure's geometry/instance layout for validating in-place
/// `PERFORM_UPDATE` compatibility (ported from `larpcity/larp` #5464, GPL-3.0-or-later).
fn geom_signature(top: bool, count: u32, geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    top.hash(&mut h);
    count.hash(&mut h);
    if !top {
        geometries.len().hash(&mut h);
        for d in geometries {
            d.Type.0.hash(&mut h);
            d.Flags.0.hash(&mut h);
            if d.Type == D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES {
                // SAFETY: `d.Type` is `D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES`.
                let t = unsafe { d.Anonymous.Triangles };
                t.VertexFormat.0.hash(&mut h);
                t.VertexCount.hash(&mut h);
                t.IndexFormat.0.hash(&mut h);
                t.IndexCount.hash(&mut h);
                (t.Transform3x4 != 0).hash(&mut h);
            } else if d.Type == D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS {
                // SAFETY: `d.Type` is `D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS`.
                let a = unsafe { d.Anonymous.AABBs };
                a.AABBCount.hash(&mut h);
            }
        }
    }
    h.finish()
}

/// Resolves build flags for an in-place `PERFORM_UPDATE` request (adapted from
/// `iceboerg00/larp-amd` `5414ec2` / `VGLALALA/vodka-rdna` `6b35050` / `skuza-oss/vodka` #1160,
/// GPL-3.0-or-later): falls back to a full build if the existing structure is missing,
/// non-updatable, or mismatched in level/flags/geometry signature (or `ALLOW_COMPACTION` on AMD).
/// On non-AMD GPUs (NVIDIA), strips `ALLOW_COMPACTION` from in-place updates to avoid Xid 109 /
/// `CardWait` hangs while keeping the structure's prior compactability record intact.
#[inline]
fn resolved_build_flags(
    flags: u32,
    existing: Option<(bool, bool, u32, u64)>,
    top: bool,
    geom_sig: u64,
    amd: bool,
) -> u32 {
    if flags & PERFORM_UPDATE == 0 {
        return flags;
    }
    if !existing.is_some_and(|s| {
        update_compatible(s, top, flags, geom_sig)
            && (!amd || (s.2 ^ flags) & ALLOW_COMPACTION == 0)
    }) {
        return flags & !PERFORM_UPDATE;
    }
    if amd {
        flags
    } else {
        flags & !ALLOW_COMPACTION
    }
}

/// The flags of an update request with its source's `ALLOW_COMPACTION`, on AMD. D3D12 asks that
/// an update's flags match its source's (`ALLOW_UPDATE` and `PERFORM_UPDATE` aside), so a request
/// without the flag its source was built with can only refit with the flag put back; without it
/// [`resolved_build_flags`] makes a full build of it. A request that adds the flag stays as it is:
/// no update can add it, and the full build it becomes is what gives the title the compacted size
/// it asks for. Other vendors' updates never carry the flag.
#[inline]
fn inherited_update_flags(
    flags: u32,
    source: (bool, bool, u32, u64),
    top: bool,
    geom_sig: u64,
    amd: bool,
) -> u32 {
    let without = flags & (PERFORM_UPDATE | ALLOW_COMPACTION) == PERFORM_UPDATE;
    if amd
        && without
        && source.2 & ALLOW_COMPACTION != 0
        && update_compatible(source, top, flags, geom_sig)
    {
        flags | ALLOW_COMPACTION
    } else {
        flags
    }
}

/// Whether the scratch of an update with inherited flags is no more than the full build it
/// replaces needs: then every range of the title's that was enough for that build is enough for
/// the update, and no request built before is refused.
#[inline]
fn inherited_scratch_fits(update: u64, full: u64) -> bool {
    update <= full
}

/// Whether a structure stays eligible for `COMPACT` copies after a build or in-place update.
/// An NVIDIA in-place update's D3D12 call has `ALLOW_COMPACTION` stripped (no post-build query
/// on an update), but the structure keeps the compactability and compacted size record of the
/// full build it stands on so later compaction copies are not refused as unflagged.
fn compactable_after_build(flags: u32, updating: bool, prev_compactable: bool) -> bool {
    if updating {
        prev_compactable
    } else {
        flags & ALLOW_COMPACTION != 0
    }
}

// ---- the prebuilt structures' buffers ----

/// The size of a [`Slab`] on a card of 17 GiB or more. Structures are ranges of it on 256 bytes,
/// so a structure costs its own bytes and not the 64 KiB a buffer of its own is placed on; one
/// slab is one piece of a heap of `crate::heaps` (made and released without the kernel's
/// allocation). Not measured: the sizes of the prebuilt structures alive (the report gives their
/// bytes against the slabs').
const SLAB: u64 = 4 << 20;

/// The slab size on a card with under 17 GiB of dedicated VRAM: a half-empty slab holds 2 MiB
/// less and drains faster after streaming bursts.
const TIGHT_SLAB: u64 = 2 << 20;

/// Whether the card has under 17 GiB of its own memory (by its physical size, which does not
/// move with other processes), covering 8-16 GB discrete GPUs so half-empty RT slabs hold
/// 2 MiB instead of 4 MiB and release faster after streaming bursts.
fn tight_vram_for(dedicated: u64) -> bool {
    dedicated != 0 && dedicated < 17 << 30
}

fn tight_vram() -> bool {
    static TIGHT: OnceLock<bool> = OnceLock::new();
    *TIGHT.get_or_init(|| host().is_some_and(|h| tight_vram_for(h.adapter_memory())))
}

fn slab_size_for(tight: bool) -> u64 {
    if tight { TIGHT_SLAB } else { SLAB }
}

/// The size of a new shared slab: `REVIVE_RT_SLAB_MB` (1, 2 or 4) if set, else [`TIGHT_SLAB`]
/// on a tight card and [`SLAB`] otherwise.
fn slab_size() -> u64 {
    static SIZE: OnceLock<u64> = OnceLock::new();
    *SIZE.get_or_init(|| {
        let set = std::env::var("REVIVE_RT_SLAB_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok());
        match set {
            Some(mb @ (1 | 2 | 4)) => mb << 20,
            _ => slab_size_for(tight_vram()),
        }
    })
}

/// A structure over half a slab has a slab of its own, of its size: one over half a slab would
/// leave the rest of it to smaller ones only (as `crate::pieces` gives a piece over half a large
/// buffer a buffer of its own). Returns `(len, slab_bytes, own)`.
fn slab_layout(size: u64, regular: u64) -> (u64, u64, bool) {
    let len = size.max(1).next_multiple_of(256);
    let own = len > regular / 2;
    (len, if own { len } else { regular }, own)
}

fn rt_default_on(value: Option<&str>) -> bool {
    value.is_none_or(|v| {
        !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

/// Whether compacted structures (long-lived) and the rest (builds and clones, which the title
/// rebuilds and replaces) take ranges of separate slabs, each in the fullest slab of its kind
/// with room. `REVIVE_RT_COMPACT_SEGREGATE`: on unless `0`/`off`/`false`/`no`.
fn segregate_slabs() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| rt_default_on(std::env::var("REVIVE_RT_COMPACT_SEGREGATE").ok().as_deref()))
}

/// Minimum raw BLAS size eligible for transparent post-build compaction of `rehydrated()` BLASes.
/// Small 4–32 KiB static props skip double allocation + compaction readback/copy overhead.
const REHYDRATE_COMPACT_MIN_BYTES: u64 = 32_768;
/// Minimum VRAM savings required to compact a BLAS already residing in a persistent slab.
const REHYDRATE_COMPACT_MIN_SAVED: u64 = 2048;
/// Per-submission compaction copy budget: at most 32 BLASes or 32 MiB per submission
/// (expanding to 64 / 64 MiB during queue bursts or tight VRAM); any remaining queued
/// compactions drain on subsequent submissions so none are lost.
const COMPACT_BATCH_MAX_COUNT: usize = 32;
const COMPACT_BATCH_MAX_BYTES: u64 = 32 << 20;
const COMPACT_BURST_MAX_COUNT: usize = 64;
const COMPACT_BURST_MAX_BYTES: u64 = 64 << 20;
const COMPACT_BURST_QUEUE_LEN: usize = 64;
/// Ceiling on live transient `STAGING_SLABS` backing bytes before new rehydrates overflow
/// directly into persistent `SLABS` instead of growing staging unboundedly.
const STAGING_MAX_BYTES: u64 = 64 << 20;
const STAGING_TIGHT_MAX_BYTES: u64 = 32 << 20;

#[inline]
fn staging_has_headroom_with(staging_bytes: u64, tight: bool) -> bool {
    staging_bytes
        < if tight {
            STAGING_TIGHT_MAX_BYTES
        } else {
            STAGING_MAX_BYTES
        }
}

#[inline]
fn staging_has_headroom() -> bool {
    staging_has_headroom_with(
        STAGING_BYTES.load(Ordering::Relaxed),
        crate::cardmem::tight(),
    )
}

/// Whether static `rehydrated()` BLASes are transparently compacted after build using two-pool
/// staging/persistent slabs and fence-gated publication. Defaults to `true` (saves ~33-35% BLAS
/// VRAM + eliminates slab fragmentation); `REVIVE_RT_REHYDRATE_COMPACT=0` disables it.
fn rehydrate_compact() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("REVIVE_RT_REHYDRATE_COMPACT")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false"));
        tracing::info!(
            on,
            "ray tracing: transparent post-build compaction of static rehydrated BLASes (REVIVE_RT_REHYDRATE_COMPACT=0 disables)"
        );
        on
    })
}

/// Decides the 256-byte-aligned target size for compacting a `rehydrated()` BLAS from `raw_size`
/// using GPU-reported `compacted_size`. Any valid BLAS in a transient `staging` slab is always
/// migrated into persistent `SLABS` so staging slabs drain completely to 0 and release to D3D12.
#[inline]
fn rehydrate_compaction_plan(raw_size: u64, compacted_size: u64, staging: bool) -> Option<u64> {
    if compacted_size == 0 || compacted_size > raw_size {
        return None;
    }
    let aligned = compacted_size.max(256).next_multiple_of(256);
    if aligned > raw_size {
        return None;
    }
    if staging || raw_size.saturating_sub(aligned) >= REHYDRATE_COMPACT_MIN_SAVED {
        Some(aligned)
    } else {
        None
    }
}

/// Copy target size and mode (`true` = COMPACT, `false` = CLONE) for migrating a
/// `rehydrated()` BLAS. Staging BLASes with invalid/unshrinkable compacted sizes fall back
/// to a full-size CLONE into persistent `SLABS` so no live BLAS ever strands a staging slab.
#[inline]
fn rehydrate_migration_plan(
    raw_size: u64,
    compacted_size: u64,
    staging: bool,
) -> Option<(u64, bool)> {
    if let Some(target_len) = rehydrate_compaction_plan(raw_size, compacted_size, staging) {
        Some((target_len, true))
    } else if staging && raw_size > 0 {
        Some((raw_size.max(256).next_multiple_of(256), false))
    } else {
        None
    }
}

/// A buffer of the layer's in the structures' state that prebuilt structures lie in, several to
/// it, each in a range on 256 bytes (D3D12's alignment of a structure's address) ([`Lease`]).
struct Slab {
    resource: ID3D12Resource,
    gpu: u64,
    len: u64,
    free: Runs,
    /// Bytes leased.
    used: u64,
    /// Largest contiguous free run in `free` (enables O(1) skip of full/too-small slabs).
    max_free: u64,
    /// A slab of compacted structures ([`segregate_slabs`]).
    compacted: bool,
}

/// The slabs by the order they were made in, which is the order a range is looked for in: the
/// oldest fill first, and the newest are the first to empty and go.
struct Slabs {
    by_id: BTreeMap<u64, Slab>,
    next: u64,
    /// Leases alive and their bytes, for the report.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    leases: u64,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    leased: u64,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Slabs {}

/// Persistent slabs holding compacted (or non-compactable) static prebuilt BLASes.
static SLABS: Mutex<Slabs> = Mutex::new(Slabs {
    by_id: BTreeMap::new(),
    next: 0,
    leases: 0,
    leased: 0,
});
/// Transient staging slabs holding freshly built uncompacted `rehydrated()` BLASes awaiting
/// compaction copy into [`SLABS`]; separating the pools lets staging slabs empty to 0 and
/// release back to D3D12 instead of fragmenting persistent slabs.
static STAGING_SLABS: Mutex<Slabs> = Mutex::new(Slabs {
    by_id: BTreeMap::new(),
    next: 0,
    leases: 0,
    leased: 0,
});
/// Total backing bytes of currently live slabs in [`STAGING_SLABS`].
static STAGING_BYTES: AtomicU64 = AtomicU64::new(0);

fn slabs() -> std::sync::MutexGuard<'static, Slabs> {
    SLABS.lock().unwrap_or_else(|e| e.into_inner())
}

fn staging_slabs() -> std::sync::MutexGuard<'static, Slabs> {
    STAGING_SLABS.lock().unwrap_or_else(|e| e.into_inner())
}

/// A structure's range of a [`Slab`]: its bytes are free again when its last holder drops it.
/// The holders are the structure and every top level built while the structure was alive
/// ([`Holds`]), with the lists that built or bound such a top level until their reset. So a
/// range is another structure's only once no top level that could name the first stands or is
/// in a list not yet run: when the title takes a resource's memory back relative to the last
/// top level that named its structure was not read in the title, so the layer does not rest on
/// it (the positions' copies are held the same way, [`Range`]).
///
/// A slab whose last range is given back leaves [`SLABS`] / [`STAGING_SLABS`] and its buffer
/// is let go once the submissions in flight have run (`crate::host::retire_release`).
struct Lease {
    slab: u64,
    at: u64,
    len: u64,
    resource: ID3D12Resource,
    /// The range's card address.
    gpu: u64,
    /// True when allocated from [`STAGING_SLABS`] (uncompacted rehydrate build awaiting compaction).
    staging: bool,
    /// True when allocated from a segregated compacted persistent slab ([`segregate_slabs`]).
    compacted: bool,
    /// Set before a content-keyed structure ([`Content`]) in the range is published: from then
    /// on the range is written once and never built in place again ([`record_jobs`]), so every
    /// name that shares it through the cache ([`BLAS_CACHE`]) reads the same structure.
    shared: AtomicBool,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Lease {}
// SAFETY: D3D12 objects are free-threaded; fields are immutable after creation.
unsafe impl Sync for Lease {}

impl Lease {
    /// A range for a structure of `size` bytes from persistent [`SLABS`] (`staging == false`) or
    /// transient [`STAGING_SLABS`] (`staging == true`). Over half a slab gets a slab of its own.
    /// When `staging == false` and [`segregate_slabs`] is on, `compacted` keeps long-lived
    /// compacted structures apart from short-lived builds/clones and packs fullest-first so
    /// lightly-used slabs drain to 0 and release to D3D12. `None` when no buffer could be made.
    fn take_in(size: u64, staging: bool, compacted: bool) -> Option<Lease> {
        let (len, whole, own) = slab_layout(size, slab_size());
        let segregate = !staging && segregate_slabs();
        let kind_compacted = segregate && compacted;
        let mut s = if staging { staging_slabs() } else { slabs() };
        let found = if own {
            None
        } else if staging {
            // Allocate staging BLASes from the newest slab only so older slabs drain
            // monotonically to 0 and release back to D3D12 instead of staying pinned.
            s.by_id.iter_mut().next_back().and_then(|(&id, b)| {
                if b.max_free < len {
                    return None;
                }
                let at = b.free.take(len)?;
                b.max_free = b.free.max_free();
                Some((id, at))
            })
        } else if segregate {
            let best_id = s
                .by_id
                .iter()
                .filter(|(_, b)| b.compacted == kind_compacted && b.max_free >= len)
                .max_by_key(|(_, b)| b.used)
                .map(|(&id, _)| id);
            best_id.and_then(|id| {
                let b = s.by_id.get_mut(&id)?;
                let at = b.free.take(len)?;
                b.max_free = b.free.max_free();
                Some((id, at))
            })
        } else {
            s.by_id.iter_mut().find_map(|(&id, b)| {
                if b.max_free < len {
                    return None;
                }
                let at = b.free.take(len)?;
                b.max_free = b.free.max_free();
                Some((id, at))
            })
        };
        let (id, at) = match found {
            Some(f) => f,
            None => {
                let what = if staging {
                    "ray tracing prebuilt staging"
                } else if kind_compacted {
                    "ray tracing prebuilt compacted"
                } else {
                    "ray tracing prebuilt structures"
                };
                let (resource, _) = structure_buffer(whole, what, false)?;
                crate::host::name(&resource, || {
                    if staging {
                        "host ray tracing: prebuilt staging slab".into()
                    } else if kind_compacted {
                        "host ray tracing: prebuilt compacted slab".into()
                    } else {
                        "host ray tracing: prebuilt structures".into()
                    }
                });
                // SAFETY: a live buffer.
                let gpu = unsafe { resource.GetGPUVirtualAddress() };
                let mut free = Runs::new(whole);
                let at = free.take(len)?;
                let max_free = free.max_free();
                let id = s.next;
                s.next += 1;
                s.by_id.insert(
                    id,
                    Slab {
                        resource,
                        gpu,
                        len: whole,
                        free,
                        used: 0,
                        max_free,
                        compacted: kind_compacted,
                    },
                );
                if staging {
                    STAGING_BYTES.fetch_add(whole, Ordering::Relaxed);
                }
                C[C_SLABS_MADE].fetch_add(1, Ordering::Relaxed);
                (id, at)
            }
        };
        let b = s.by_id.get_mut(&id)?;
        b.used += len;
        let (resource, gpu) = (b.resource.clone(), b.gpu + at);
        s.leases += 1;
        s.leased += len;
        Some(Lease {
            slab: id,
            at,
            len,
            resource,
            gpu,
            staging,
            compacted: kind_compacted,
            shared: AtomicBool::new(false),
        })
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let emptied = {
            let mut s = if self.staging {
                staging_slabs()
            } else {
                slabs()
            };
            s.leases -= 1;
            s.leased -= self.len;
            match s.by_id.get_mut(&self.slab) {
                Some(b) => {
                    b.free.give(self.at, self.len);
                    b.used -= self.len;
                    if b.used == 0 {
                        s.by_id.remove(&self.slab)
                    } else {
                        b.max_free = b.free.max_free();
                        None
                    }
                }
                None => None,
            }
        };
        if let Some(b) = emptied {
            if self.staging {
                STAGING_BYTES.fetch_sub(b.len, Ordering::Relaxed);
            }
            C[C_SLABS_RELEASED].fetch_add(1, Ordering::Relaxed);
            crate::host::retire_release(0, b.resource);
        }
    }
}

// ---- the static prebuilt structures' content cache ----
//
// The title streams the same static meshes in and out as the camera moves: a mesh whose memory
// was taken back comes again at another title address, and its rehydrate was a full host build
// (decodes, the build, the positions' copy, the compaction) of a structure the layer had built
// before. A static prebuilt bottom level is therefore keyed by what it is built from
// ([`Content`]: the build's flags, the geometries' descriptions and transforms, and the bytes
// of the vertex and index buffers, BLAKE3 to 128 bits), and a structure whose name ends stays
// in [`BLAS_CACHE`], up to a cap of bytes, the least recently used let go first. A rehydrate
// of the same content takes that structure: its name is mapped to the same range of a slab
// ([`Lease`]) and the same positions' copy ([`Range`]), and nothing is decoded, built or copied.
//
// Why two names may share one structure: a top level's instances are translated through [`MAP`]
// to the host structure's card address, never the title's, and every holder (the record, the top
// levels built over it, the lists) holds the range and the copy by count. A name that ends lets
// go of its own count only. The key is content and never an address, so a title address freed
// and used again cannot be taken for what stood there before; and a keyed structure's range is
// written once ([`Lease::shared`], [`Range::shared`]): never built or copied over in place.
//
// What is never keyed: top levels, anything the title builds, updates or copies (their inputs
// may be the GPU's, and the title sizes and compacts them itself), and a prebuilt structure
// whose buffers the CPU cannot read as the card has them ([`content_source`]).
//
// Locks: [`BLAS_CACHE`] and [`CONTENT_WATCH`] are leaves (nothing is taken under them, and what
// they let go of is dropped after them); either may be taken under [`MAP`].

/// The bytes of structures and positions' copies the cache keeps past their names, in MiB,
/// unless `REVIVE_RT_BLAS_CACHE` says another.
const BLAS_CACHE_MB: u64 = 128;

/// `REVIVE_RT_BLAS_CACHE` as the cache's cap in bytes: `0`, `off`, `false` or `no` none (the
/// cache is off), a number of MiB from 16 to 4096 that many, anything else or unset
/// [`BLAS_CACHE_MB`].
fn parse_blas_cache(value: Option<&str>) -> u64 {
    let mb = match value.map(|v| v.trim().to_ascii_lowercase()) {
        Some(v) if matches!(v.as_str(), "0" | "off" | "false" | "no") => 0,
        Some(v) => v
            .parse::<u64>()
            .ok()
            .filter(|mb| (16..=4096).contains(mb))
            .unwrap_or(BLAS_CACHE_MB),
        None => BLAS_CACHE_MB,
    };
    mb << 20
}

/// A content whose build has not run on the card, or whose inputs were not read again since.
const CONTENT_PENDING: u8 = 0;
/// A content whose build ran on the card from inputs that were the key's before and after.
const CONTENT_SEALED: u8 = 1;
/// A content whose structure may not be the key's: never taken or kept by the cache.
const CONTENT_SPOILED: u8 = 2;

/// What a static prebuilt bottom level was built from: the key ([`ContentPlan::digest`] at the
/// title's call) and whether the structure is known to be that key's. It is only once the
/// build has run on the card and the inputs, read again then, still hash to the key, with no
/// range of streamed memory they lie in taken back in between ([`ContentSeal`]); it is not
/// when the builder's list runs again ([`seal_on_submission`]). Only a sealed content is kept
/// by the cache or taken from it.
struct Content {
    key: u128,
    state: std::sync::atomic::AtomicU8,
}

impl Content {
    fn new(key: u128) -> Content {
        Content {
            key,
            state: std::sync::atomic::AtomicU8::new(CONTENT_PENDING),
        }
    }

    fn sealed(&self) -> bool {
        self.state.load(Ordering::Acquire) == CONTENT_SEALED
    }

    /// Pending to sealed; false for a content spoiled meanwhile, which stays so.
    fn seal(&self) -> bool {
        self.state
            .compare_exchange(
                CONTENT_PENDING,
                CONTENT_SEALED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    /// For good: a sealed content is spoiled too.
    fn spoil(&self) {
        self.state.store(CONTENT_SPOILED, Ordering::Release);
    }
}

/// Values by key up to a cap of bytes, the least recently used let go first. Nothing is
/// dropped under the caller's lock: what is let go of is returned.
struct Quarantine<V> {
    /// By key: the value, its bytes, its last use.
    by_key: BTreeMap<u128, (V, u64, u64)>,
    /// The keys by their last use, the oldest first.
    by_use: BTreeMap<u64, u128>,
    bytes: u64,
    uses: u64,
}

impl<V> Quarantine<V> {
    const fn new() -> Self {
        Self {
            by_key: BTreeMap::new(),
            by_use: BTreeMap::new(),
            bytes: 0,
            uses: 0,
        }
    }

    /// Marks `key` used now; false when it is not kept.
    fn touch(&mut self, key: u128) -> bool {
        let Some(entry) = self.by_key.get_mut(&key) else {
            return false;
        };
        self.by_use.remove(&entry.2);
        self.uses += 1;
        entry.2 = self.uses;
        self.by_use.insert(self.uses, key);
        true
    }

    /// The value kept under `key`, used now.
    fn get(&mut self, key: u128) -> Option<&V> {
        if !self.touch(key) {
            return None;
        }
        self.by_key.get(&key).map(|entry| &entry.0)
    }

    fn remove(&mut self, key: u128) -> Option<V> {
        let (value, bytes, used) = self.by_key.remove(&key)?;
        self.by_use.remove(&used);
        self.bytes -= bytes;
        Some(value)
    }

    /// Keeps `value` of `bytes` under `key` and returns what is let go of: `value` itself when
    /// the key is kept already (the kept one is used now) or when it alone is over `cap`, else
    /// the least recently used values until the bytes kept are within `cap`.
    fn put(&mut self, key: u128, value: V, bytes: u64, cap: u64) -> Vec<V> {
        if bytes > cap || self.touch(key) {
            return vec![value];
        }
        self.uses += 1;
        self.by_key.insert(key, (value, bytes, self.uses));
        self.by_use.insert(self.uses, key);
        self.bytes += bytes;
        let mut let_go = Vec::new();
        while self.bytes > cap {
            let Some((_, oldest)) = self.by_use.pop_first() else {
                break;
            };
            if let Some((value, bytes, _)) = self.by_key.remove(&oldest) {
                self.bytes -= bytes;
                let_go.push(value);
            }
        }
        let_go
    }

    #[cfg_attr(not(any(test, feature = "diagnostics")), allow(dead_code))]
    fn len(&self) -> usize {
        self.by_key.len()
    }

    fn drain(&mut self) -> Vec<V> {
        self.by_use.clear();
        self.bytes = 0;
        std::mem::take(&mut self.by_key)
            .into_values()
            .map(|(v, _, _)| v)
            .collect()
    }
}

/// Whether any of `reads` (address, bytes) shares a byte with `[from, to)`.
fn reads_meet(reads: &[(u64, u64)], from: u64, to: u64) -> bool {
    reads
        .iter()
        .any(|&(at, len)| len != 0 && at < to && from < at.saturating_add(len))
}

// (the rest of the cache names the layer's own structures)

/// The cache's cap in bytes ([`parse_blas_cache`]), at most a quarter of the positions' pool
/// (a kept structure keeps its positions' copy); 0: the cache is off, nothing is keyed.
fn blas_cache_cap() -> u64 {
    static CAP: OnceLock<u64> = OnceLock::new();
    *CAP.get_or_init(|| {
        let cap = parse_blas_cache(std::env::var("REVIVE_RT_BLAS_CACHE").ok().as_deref()).min(pool_bytes() / 4);
        tracing::info!(
            mb = cap >> 20,
            "ray tracing: static prebuilt structures kept by content past their names (REVIVE_RT_BLAS_CACHE=0 \
             disables, a number of MiB sets the cap)"
        );
        cap
    })
}

/// A static prebuilt bottom level as the cache keeps it and a name takes it: its content, its
/// range of a persistent slab, its positions' copy, and what a record says of it.
#[derive(Clone)]
struct CachedBlas {
    content: Arc<Content>,
    lease: Arc<Lease>,
    range: Option<Arc<Range>>,
    size: u64,
    build_flags: u32,
    geom_sig: u64,
}

impl CachedBlas {
    /// `s` as the cache keeps it: a bottom level of sealed content in its final range (a
    /// structure still in a staging slab waits for its compaction, which would move it from
    /// under another name). Its range and copy are marked shared, were they not already.
    fn of(s: &Structure) -> Option<CachedBlas> {
        if s.top || s.updatable || (s.needs_positions && s.range.is_none()) {
            return None;
        }
        let content = s.content.as_ref().filter(|c| c.sealed())?;
        let lease = s.lease.as_ref().filter(|l| !l.staging)?;
        lease.shared.store(true, Ordering::Release);
        if let Some(r) = &s.range {
            r.shared.store(true, Ordering::Release);
        }
        Some(CachedBlas {
            content: content.clone(),
            lease: lease.clone(),
            range: s.range.clone(),
            size: s.size,
            build_flags: s.build_flags,
            geom_sig: s.geom_sig,
        })
    }

    /// The structure standing at a name, when it is of content `key` and nothing is recorded
    /// over it: a rehydrate of the same content at the same name takes it again.
    fn of_standing(versions: &Versions, key: u128) -> Option<CachedBlas> {
        if !versions.pending.is_empty() {
            return None;
        }
        let standing = versions.submitted.as_ref()?;
        if standing.content.as_ref().is_none_or(|c| c.key != key) {
            return None;
        }
        CachedBlas::of(standing)
    }

    /// The bytes it keeps: its range of a slab and its positions' copy.
    fn bytes(&self) -> u64 {
        self.lease.len + self.range.as_ref().map_or(0, |r| r.len)
    }

    /// The record of a name that takes it: as a compacted prebuilt structure's
    /// ([`CompactPublish`]), in the same range, with the same copy.
    fn structure(&self) -> Structure {
        Structure {
            resource: self.lease.resource.clone(),
            gpu: self.lease.gpu,
            size: self.size,
            lease: Some(self.lease.clone()),
            span: None,
            top: false,
            updatable: false,
            holds: None,
            range: self.range.clone(),
            ranges: None,
            compactable: false,
            compacted: None,
            refitted: false,
            updated: None,
            indices: None,
            build_flags: self.build_flags,
            geom_sig: self.geom_sig,
            content: Some(self.content.clone()),
            static_sig: None,
            needs_positions: self.range.is_some(),
        }
    }
}

/// The structures kept past their names, by content.
static BLAS_CACHE: Mutex<Quarantine<CachedBlas>> = Mutex::new(Quarantine::new());

fn blas_cache() -> std::sync::MutexGuard<'static, Quarantine<CachedBlas>> {
    BLAS_CACHE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Drops structures kept past their names when VRAM usage exceeds the residency
/// watermark (`REVIVE_VRAM_WATERMARK_PCT`), releasing leases outside `BLAS_CACHE`.
pub(crate) fn trim_blas_cache_under_pressure() {
    if !crate::cardmem::above_watermark() {
        return;
    }
    let let_go = blas_cache().drain();
    if !let_go.is_empty() {
        BLAS_CACHE_N[N_LET_GO].fetch_add(let_go.len() as u64, Ordering::Relaxed);
        crate::host::retire_release(0, let_go);
    }
}

/// Names that took a structure from the cache in place of a build.
const N_SERVED: usize = 0;
/// Of the rehydrates claimed from the cache, those that took the structure standing at their
/// own name.
const N_STANDING: usize = 1;
/// Keyed builds (the cache had nothing of their content).
const N_KEYED: usize = 2;
/// Static prebuilt builds not keyed: inputs the CPU cannot read as the card has them, or too large.
const N_UNKEYED: usize = 3;
const N_SEALED: usize = 4;
/// Contents spoiled: inputs changed or taken back before the build ran, or the list ran again.
const N_SPOILED: usize = 5;
/// Structures kept at their name's end.
const N_KEPT: usize = 6;
/// Structures let go of for the cap.
const N_LET_GO: usize = 7;
/// Of `N_SEALED`, those sealed in O(1) via live immutable [`crate::pieces::PieceToken`]s.
const N_FAST_SEALED: usize = 8;
static BLAS_CACHE_N: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];

/// A bottom level whose inputs are over this many bytes is not keyed: it is read twice, at the
/// call and when its build has run.
const CONTENT_MOST_BYTES: u64 = 16 << 20;

/// The bytes read and hashed at a time.
const CONTENT_CHUNK: usize = 64 << 10;

/// Domain tag for [`ContentPlan`] outer BLAKE3 key derivation over per-slice BLAKE3 digests.
const CONTENT_DOMAIN: &[u8] = b"victoryx ray tracing static prebuilt bottom level 2";

/// Whether static non-updatable BLASes backed 100% by immutable [`crate::pieces::PieceToken`]s
/// share fresh position copies, skip standing rebuilds and participate in [`BLAS_CACHE`] on
/// `posts.is_empty()` `built()` calls (`REVIVE_RT_STATIC_REUSE`, default ON).
fn static_reuse_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = vx_core::switch::on_unless_off("REVIVE_RT_STATIC_REUSE");
        tracing::info!(
            on,
            "ray tracing: immutable PieceToken standing skip and static drawable BLAS cache reuse (REVIVE_RT_STATIC_REUSE=0 disables)"
        );
        on
    })
}

/// Exact per-geometry signature for an immutable [`crate::pieces::PieceToken`]-backed
/// non-updatable BLAS geometry.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct StaticGeomSig {
    geom_flags: u32,
    vertex_format: u32,
    vertex_count: u32,
    vertex_stride: u64,
    vb_token: Option<crate::pieces::PieceToken>,
    index_format: u32,
    index_count: u32,
    swap: bool,
    ib_bytes: u32,
    ib_token: Option<crate::pieces::PieceToken>,
    transform: Option<[u32; 12]>,
}

/// Full structural and input-token signature of a non-updatable BLAS whose every VB and IB
/// byte range lies inside a live immutable [`crate::pieces::PieceToken`] and whose 3x4
/// transforms (48 bytes each) were captured inline by value.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct StaticPieceSig {
    build_flags: u32,
    geometries: Box<[StaticGeomSig]>,
    tokens: Box<[crate::pieces::PieceToken]>,
}

impl StaticPieceSig {
    fn new(build_flags: u32, geometries: Vec<StaticGeomSig>) -> Option<Self> {
        if geometries.is_empty() {
            return None;
        }
        let mut tokens = Vec::with_capacity(geometries.len() * 2);
        for g in &geometries {
            if let Some(vb) = g.vb_token {
                tokens.push(vb);
            }
            if let Some(ib) = g.ib_token {
                tokens.push(ib);
            }
        }
        if tokens.is_empty() {
            return None;
        }
        Some(Self {
            build_flags,
            geometries: geometries.into_boxed_slice(),
            tokens: tokens.into_boxed_slice(),
        })
    }

    #[inline]
    fn with_build_flags(&mut self, build_flags: u32) {
        self.build_flags = build_flags;
    }

    #[inline]
    fn tokens_still_valid(&self) -> bool {
        !self.tokens.is_empty() && crate::pieces::tokens_still_valid(&self.tokens)
    }
}

/// Only freshly allocated copies of still-unpublished builds can be shared here.
/// A standing range could have an earlier writer on a replayable list. Forget
/// the table on publication, before any destination can be rebuilt in place.
#[derive(Default)]
struct FreshCopies(crate::host::FastMap<Arc<StaticPieceSig>, Arc<Range>>);

impl FreshCopies {
    fn take(
        &mut self,
        sig: &Arc<StaticPieceSig>,
        allocate: impl FnOnce() -> Option<Arc<Range>>,
    ) -> Option<Arc<Range>> {
        use std::collections::hash_map::Entry;
        match self.0.entry(sig.clone()) {
            Entry::Occupied(entry) if sig.tokens_still_valid() => {
                let range = entry.get();
                range.shared.store(true, Ordering::Release);
                Some(range.clone())
            }
            Entry::Occupied(_) => allocate(),
            Entry::Vacant(entry) => Some(entry.insert(allocate()?).clone()),
        }
    }
}

/// Pure predicate checking whether `versions` at `dest` already holds a submitted, unmutated,
/// non-updatable bottom-level [`Structure`] matching `new_sig` whose [`crate::pieces::PieceToken`]s
/// are all still valid and whose backing GPU resource is still live.
fn can_skip_standing_static(
    dest: u64,
    versions: &Versions,
    new_sig: &StaticPieceSig,
    active_access: Option<&CopyAccess>,
    block_live: impl FnOnce(u64, usize) -> bool,
) -> bool {
    if !versions.pending.is_empty() {
        return false;
    }
    let Some(standing) = versions.submitted.as_ref() else {
        return false;
    };
    if active_access.is_some_and(|a| {
        a.writers.len() > 1 || a.writers.first().is_some_and(|&w| w != standing.list)
    }) {
        return false;
    }
    if standing.top
        || standing.updatable
        || standing.refitted
        || standing.size == 0
        || (standing.needs_positions && standing.range.is_none())
    {
        return false;
    }
    if standing.static_sig.as_deref() != Some(new_sig) {
        return false;
    }
    if !new_sig.tokens_still_valid() {
        return false;
    }
    match &standing.lease {
        Some(lease) => {
            lease.len >= standing.size && lease.resource.as_raw() == standing.resource.as_raw()
        }
        None => standing.gpu == dest && block_live(dest, standing.resource.as_raw() as usize),
    }
}

/// Checks whether [`MAP`] at `dest` currently holds a reusable standing static BLAS matching
/// `new_sig`, respecting `BLOCKS -> MAP -> COPY_ACCESS` lock ordering even when `lease` is `None`.
fn standing_static_is_reusable(dest: u64, new_sig: &StaticPieceSig) -> bool {
    let mut need_block_check: Option<(u64, usize)> = None;
    {
        let guard = map_read();
        let Some(versions) = guard.as_ref().and_then(|m| m.get(&dest)) else {
            return false;
        };
        let access = COPY_ACCESS.lock().unwrap_or_else(|e| e.into_inner());
        let ok = can_skip_standing_static(dest, versions, new_sig, access.get(&dest), |_, raw| {
            if let Some(s) = versions.submitted.as_ref() {
                need_block_check = Some((s.build, raw));
            }
            true
        });
        if !ok {
            return false;
        }
    }
    let Some((expected_build, res_raw)) = need_block_check else {
        return true;
    };
    let block_ok = blocks()
        .by_gpu
        .range(..=dest)
        .next_back()
        .is_some_and(|(&base, b)| dest < base + b.len && b.resource.as_raw() as usize == res_raw);
    if !block_ok {
        return false;
    }
    let guard = map_read();
    guard.as_ref().and_then(|m| m.get(&dest)).is_some_and(|v| {
        v.pending.is_empty()
            && v.submitted
                .as_ref()
                .is_some_and(|s| s.build == expected_build)
    })
}

/// What a static bottom level is built from, as [`ContentPlan::digest`] hashes it.
struct ContentPlan {
    /// The build's flags, each geometry's description, the decodes' parameters and the
    /// transforms' bytes as read at the call: all of the inputs but the buffers.
    meta: Vec<u8>,
    /// The buffers the build reads, in its order: (title address, bytes).
    reads: Vec<(u64, u64)>,
    /// Recorded during `initial_digest` when EVERY entry in `reads` is backed by an immutable
    /// [`crate::pieces::PieceToken`], enabling O(1) validation in [`ContentSeal::drop`].
    tokens: Option<Box<[crate::pieces::PieceToken]>>,
    /// Per-read live `piece_id` (if any) at `initial_digest` time so fallback `digest()`
    /// rejects any piece address that was released and reallocated mid-flight.
    recorded_piece_ids: Box<[Option<u64>]>,
}

/// A keyed job's content and how to read it again.
struct JobContent {
    content: Arc<Content>,
    plan: ContentPlan,
}

/// Where the CPU reads `[at, at + len)` of a build's input so that it reads what the build
/// does on the card: the system copy of a streamed buffer's piece no program was declared to
/// write, or title memory the host copy is brought up to date from at the submission. `None`
/// for anything else: a piece a program writes, an address of the pieces' range with no
/// piece, memory the GPU owns or took.
///
/// (counted with the vertex headers' reads of `crate::pieces`, having no reader of its own)
fn content_source(at: u64, len: u64) -> Option<u64> {
    let from = crate::pieces::readable_unwritten(at, len, crate::pieces::Reader::Header)?;
    if from == at
        && (crate::pieces::holds(at, len)
            || crate::regions::touches_owned(at as usize, len as usize)
            || crate::regions::touches_taken(at as usize, len as usize))
    {
        return None;
    }
    Some(from)
}

impl ContentPlan {
    /// Initial `key_content` digest pass: uses cached per-piece slice BLAKE3 digests via
    /// [`crate::pieces::immutable_slice_blake3_with_source`] where available and records
    /// `PieceToken`s for O(1) [`ContentSeal::drop`] validation.
    fn initial_digest(&mut self) -> Option<(u128, Vec<(u64, u64)>)> {
        let (key, read_at, tokens, ids) = self.compute_digest(false)?;
        self.tokens = tokens;
        self.recorded_piece_ids = ids;
        Some((key, read_at))
    }

    /// The key of the plan's description and its buffers' bytes as the CPU reads them now,
    /// with where each was read (for [`CONTENT_WATCH`]); `None` when a buffer is not the
    /// CPU's to read ([`content_source`]), a recorded `piece_id` changed, or a page of it is
    /// not readable.
    fn digest(&self) -> Option<(u128, Vec<(u64, u64)>)> {
        let (key, read_at, _, _) = self.compute_digest(true)?;
        Some((key, read_at))
    }

    /// O(1) seal check when every buffer range in `self.reads` recorded an immutable
    /// [`crate::pieces::PieceToken`] and all tokens remain valid when the GPU fence completes.
    #[inline]
    fn can_fast_seal(&self) -> bool {
        self.tokens
            .as_deref()
            .is_some_and(|toks| !toks.is_empty() && crate::pieces::tokens_still_valid(toks))
    }

    #[allow(clippy::type_complexity)]
    fn compute_digest(
        &self,
        check_recorded_ids: bool,
    ) -> Option<(
        u128,
        Vec<(u64, u64)>,
        Option<Box<[crate::pieces::PieceToken]>>,
        Box<[Option<u64>]>,
    )> {
        thread_local! {
            static BYTES: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        let mut hasher = blake3::Hasher::new();
        hasher.update(CONTENT_DOMAIN);
        hasher.update(&(self.meta.len() as u64).to_le_bytes());
        hasher.update(&self.meta);
        let mut read_at = Vec::with_capacity(self.reads.len());
        let mut collected_tokens = Vec::with_capacity(self.reads.len());
        let mut all_are_tokens = !self.reads.is_empty();
        let mut recorded_ids = Vec::with_capacity(self.reads.len());
        let read_all = BYTES.with(|bytes| {
            let mut bytes = bytes.borrow_mut();
            bytes.resize(CONTENT_CHUNK, 0);
            for (idx, &(at, len)) in self.reads.iter().enumerate() {
                if check_recorded_ids
                    && let Some(Some(expected_id)) = self.recorded_piece_ids.get(idx)
                    && crate::pieces::live_id_at(at) != Some(*expected_id)
                {
                    return false;
                }
                if !check_recorded_ids
                    && let Some((slice_digest, tok)) =
                        crate::pieces::immutable_slice_blake3(at, len)
                    && let Some(from) = crate::pieces::token_system(tok)
                {
                    hasher.update(&len.to_le_bytes());
                    hasher.update(&slice_digest);
                    read_at.push((from, len));
                    collected_tokens.push(tok);
                    recorded_ids.push(Some(tok.piece_id));
                    continue;
                }
                all_are_tokens = false;
                recorded_ids.push(crate::pieces::live_id_at(at));
                let Some(from) = content_source(at, len) else {
                    return false;
                };
                hasher.update(&len.to_le_bytes());
                let mut slice_hasher = blake3::Hasher::new();
                let mut done = 0u64;
                while done < len {
                    let n = (len - done).min(CONTENT_CHUNK as u64) as usize;
                    if !crate::host::read_title((from + done) as *const u8, &mut bytes[..n]) {
                        return false;
                    }
                    slice_hasher.update(&bytes[..n]);
                    done += n as u64;
                }
                hasher.update(slice_hasher.finalize().as_bytes());
                read_at.push((from, len));
            }
            true
        });
        if !read_all {
            return None;
        }
        let hash = hasher.finalize();
        let mut key = [0u8; 16];
        key.copy_from_slice(&hash.as_bytes()[..16]);
        let tokens = all_are_tokens.then(|| collected_tokens.into_boxed_slice());
        Some((
            u128::from_le_bytes(key),
            read_at,
            tokens,
            recorded_ids.into_boxed_slice(),
        ))
    }
}

/// Builds the [`ContentPlan`] for static bottom-level `job` from its input `copies` slice.
fn content_plan_from_inputs(
    job: &Job,
    inputs: &[(Arc<crate::shadow::Shadow>, u64, u64)],
) -> Option<ContentPlan> {
    if job.top || job.geometries.is_empty() || job.flags & (ALLOW_UPDATE | PERFORM_UPDATE) != 0 {
        return None;
    }
    let mut reads = Vec::with_capacity(inputs.len());
    let mut bytes = 0u64;
    for (copy, at, len) in inputs {
        if copy.only_held() && !crate::pieces::holds(*at, *len) {
            return None;
        }
        bytes = bytes.saturating_add(*len);
        reads.push((*at, *len));
    }
    if reads.is_empty() || bytes > CONTENT_MOST_BYTES {
        return None;
    }
    let mut meta: Vec<u8> =
        Vec::with_capacity(32 + job.geometries.len() * 24 + job.transforms.len() * 52);
    let mut put = |v: u32| meta.extend_from_slice(&v.to_le_bytes());
    put(job.flags);
    put(job.count);
    put(job.geometries.len() as u32);
    for g in &job.geometries {
        // SAFETY: triangle descriptions (`geometry` makes only those).
        let t = unsafe { g.Anonymous.Triangles };
        put(g.Flags.0 as u32);
        put(t.IndexFormat.0 as u32);
        put(t.VertexFormat.0 as u32);
        put(t.IndexCount);
        put(t.VertexCount);
        put(t.VertexBuffer.StrideInBytes as u32);
    }
    put(job.decodes.len() as u32);
    for &(g, _, triangles, swap, ib_bytes) in &job.decodes {
        put(g as u32);
        put(triangles);
        put(u32::from(swap));
        put(ib_bytes);
    }
    put(job.positions.len() as u32);
    for &(g, _, vertices, stride) in &job.positions {
        put(g as u32);
        put(vertices);
        put(stride);
    }
    put(job.transforms.len() as u32);
    for &(g, _, words) in &job.transforms {
        put(g as u32);
        for w in words {
            put(w);
        }
    }
    put(reads.len() as u32);
    Some(ContentPlan {
        meta,
        reads,
        tokens: None,
        recorded_piece_ids: Box::new([]),
    })
}

/// The plan of `job`, just made by [`job`] on this thread (its buffers' host copies are still
/// in [`COPIES`]): a static bottom level (no update taken or made) with triangles to read, all
/// of them in copies whose bytes the CPU has ([`content_source`] says where): a copy whose card
/// buffer is the layer's own holds its bytes itself unless it is a streamed buffer's piece.
fn content_plan(job: &Job) -> Option<ContentPlan> {
    COPIES.with(|c| {
        let c = c.borrow();
        let inputs = c.get(job.inputs.0..job.inputs.1)?;
        content_plan_from_inputs(job, inputs)
    })
}

/// Contents not sealed yet, with where their buffers were read: a range of streamed memory
/// taken back before a content is sealed spoils it ([`content_released`]), since the build may
/// then read bytes of whatever comes there next, even should the same bytes stand there again
/// when the content is checked.
static CONTENT_WATCH: Mutex<Vec<(std::sync::Weak<Content>, Vec<(u64, u64)>)>> =
    Mutex::new(Vec::new());
/// [`CONTENT_WATCH`]'s length, for [`content_released`] to return at once when it is empty.
static CONTENT_WATCHED: AtomicU64 = AtomicU64::new(0);
/// Ranges of streamed memory taken back so far ([`content_released`]).
static CONTENT_RELEASES: AtomicU64 = AtomicU64::new(0);

fn content_watch()
-> std::sync::MutexGuard<'static, Vec<(std::sync::Weak<Content>, Vec<(u64, u64)>)>> {
    CONTENT_WATCH.lock().unwrap_or_else(|e| e.into_inner())
}

fn finish_key_content(job: &mut Job, plan_opt: Option<ContentPlan>, releases: u64) {
    let keyed = plan_opt.and_then(|mut plan| {
        let (key, read_at) = plan.initial_digest()?;
        let content = Arc::new(Content::new(key));
        {
            let mut watch = content_watch();
            if watch.len() >= 64 {
                watch.retain(|(c, _)| c.strong_count() != 0);
            }
            watch.push((Arc::downgrade(&content), read_at));
            CONTENT_WATCHED.store(watch.len() as u64, Ordering::SeqCst);
        }
        (CONTENT_RELEASES.load(Ordering::SeqCst) == releases)
            .then_some(JobContent { content, plan })
    });
    if keyed.is_none() {
        BLAS_CACHE_N[N_UNKEYED].fetch_add(1, Ordering::Relaxed);
    }
    job.content = keyed;
}

/// Keys static `job` ([`Job::content`]): its inputs are read and hashed here, at the
/// title's call, and watched from before they are read until the content is sealed (a range
/// taken back while they were read leaves the job unkeyed: `CONTENT_RELEASES` and
/// `CONTENT_WATCHED` are read and written in one total order, so a release either sees the
/// watch or is seen here).
fn key_content(job: &mut Job) {
    if blas_cache_cap() == 0 || job.top || job.flags & (ALLOW_UPDATE | PERFORM_UPDATE) != 0 {
        return;
    }
    let releases = CONTENT_RELEASES.load(Ordering::SeqCst);
    finish_key_content(job, content_plan(job), releases);
}

/// Keys `job` inside [`record_jobs`] using `copies` when pre-keying was deferred for a standing
/// static skip candidate whose destination changed concurrently before recording.
fn key_content_with_copies(job: &mut Job, copies: &[(Arc<crate::shadow::Shadow>, u64, u64)]) {
    if blas_cache_cap() == 0 || job.top || job.flags & (ALLOW_UPDATE | PERFORM_UPDATE) != 0 {
        return;
    }
    let releases = CONTENT_RELEASES.load(Ordering::SeqCst);
    let plan = copies
        .get(job.inputs.0..job.inputs.1)
        .and_then(|inputs| content_plan_from_inputs(job, inputs));
    finish_key_content(job, plan, releases);
}

/// The streaming allocator takes `[from, to)` back ([`released`]): the contents not yet sealed
/// that read a byte of it are spoiled.
fn content_released(from: u64, to: u64) {
    CONTENT_RELEASES.fetch_add(1, Ordering::SeqCst);
    if CONTENT_WATCHED.load(Ordering::SeqCst) == 0 {
        return;
    }
    let mut watch = content_watch();
    watch.retain(|(content, reads)| {
        let Some(content) = content.upgrade() else {
            return false;
        };
        if !reads_meet(reads, from, to) {
            return true;
        }
        content.spoil();
        BLAS_CACHE_N[N_SPOILED].fetch_add(1, Ordering::Relaxed);
        false
    });
    CONTENT_WATCHED.store(watch.len() as u64, Ordering::SeqCst);
}

/// The contents of the keyed builds of one list's submission, dropped once that submission has
/// run on the card (`crate::host::retire`, as [`CompactReady`]): when every byte range in
/// `plan` recorded a [`crate::pieces::PieceToken`] and all tokens remain valid at fence
/// completion, verification finishes in O(1) without re-reading or re-hashing buffer memory;
/// otherwise falls back to a full `plan.digest() == content.key` check.
struct ContentSeal(Vec<JobContent>);

impl Drop for ContentSeal {
    fn drop(&mut self) {
        for JobContent { content, plan } in self.0.drain(..) {
            let fast = plan.can_fast_seal();
            let same = if fast {
                true
            } else {
                plan.digest().is_some_and(|(key, _)| key == content.key)
            };
            {
                let mut watch = content_watch();
                watch.retain(|(c, _)| {
                    c.strong_count() != 0 && !std::ptr::eq(c.as_ptr(), Arc::as_ptr(&content))
                });
                CONTENT_WATCHED.store(watch.len() as u64, Ordering::SeqCst);
            }
            if same && content.seal() {
                BLAS_CACHE_N[N_SEALED].fetch_add(1, Ordering::Relaxed);
                if fast {
                    BLAS_CACHE_N[N_FAST_SEALED].fetch_add(1, Ordering::Relaxed);
                }
            } else {
                content.spoil();
                BLAS_CACHE_N[N_SPOILED].fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

/// `built`, the contents of the keyed builds recorded on `l`, are sealed once the list's first
/// submission has run ([`ContentSeal`]). A list that is submitted again builds its structures
/// again, from inputs read then that nobody checks: its contents are spoiled for good.
fn seal_on_submission(l: &HostList, built: Vec<JobContent>) {
    BLAS_CACHE_N[N_KEYED].fetch_add(built.len() as u64, Ordering::Relaxed);
    let contents: Vec<Arc<Content>> = built.iter().map(|b| b.content.clone()).collect();
    let pending = Mutex::new(Some(built));
    l.defer_host(
        move || match pending.lock().unwrap_or_else(|e| e.into_inner()).take() {
            Some(built) => crate::host::retire(ContentSeal(built)),
            None => {
                for content in &contents {
                    content.spoil();
                }
                BLAS_CACHE_N[N_SPOILED].fetch_add(contents.len() as u64, Ordering::Relaxed);
            }
        },
    );
}

/// Gives each keyed job of a rehydrate call the structure of its content, where one is kept
/// ([`Job::alias`]): the one standing at the job's own name, else the cache's. Such a job
/// decodes and builds nothing: its name is recorded over that structure ([`record_jobs`]).
fn blas_cache_claim(jobs: &mut [Job]) {
    if !jobs.iter().any(|j| j.content.is_some()) {
        return;
    }
    {
        let guard = map_read();
        if let Some(m) = guard.as_ref() {
            for job in jobs.iter_mut() {
                let Some(keyed) = &job.content else { continue };
                job.alias = m
                    .get(&job.dest)
                    .and_then(|v| CachedBlas::of_standing(v, keyed.content.key));
                if job.alias.is_some() {
                    BLAS_CACHE_N[N_STANDING].fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }
    let mut spoiled: Vec<CachedBlas> = Vec::new();
    {
        let mut cache = blas_cache();
        for job in jobs.iter_mut() {
            let Some(keyed) = job.content.as_ref().filter(|_| job.alias.is_none()) else {
                continue;
            };
            let key = keyed.content.key;
            match cache
                .get(key)
                .map(|kept| (kept.content.sealed(), kept.clone()))
            {
                Some((true, kept)) => job.alias = Some(kept),
                // Its builder's list ran again since it was kept.
                Some((false, _)) => spoiled.extend(cache.remove(key)),
                None => {}
            }
        }
    }
    if !spoiled.is_empty() {
        crate::host::retire_release(0, spoiled);
    }
    for job in jobs.iter_mut().filter(|j| j.alias.is_some()) {
        job.content = None;
        job.decodes.clear();
        job.positions.clear();
        job.transforms.clear();
    }
}

/// The names of `ended` are gone from [`MAP`] or written over: a static prebuilt bottom level
/// of sealed content among them stays in the cache for a later name of the same content, and
/// what the cap lets go of for it is retired as an ended structure is. With no lock of this
/// module held, or [`MAP`] alone.
fn blas_cache_keep<'a>(ended: impl IntoIterator<Item = &'a Generation>) {
    let cap = blas_cache_cap();
    if cap == 0 {
        return;
    }
    let mut let_go: Vec<CachedBlas> = Vec::new();
    for g in ended {
        let Some(kept) = CachedBlas::of(g) else {
            continue;
        };
        let (key, bytes) = (kept.content.key, kept.bytes());
        let mut cache = blas_cache();
        // One kept under the key that was spoiled since gives way.
        if cache.get(key).is_some_and(|old| !old.content.sealed()) {
            let_go.extend(cache.remove(key));
        }
        // (for a key kept already, or a value over the cap alone, `put` returns the value
        // itself: nothing new is kept and nothing kept is let go of)
        let new = bytes <= cap && !cache.by_key.contains_key(&key);
        let before = let_go.len();
        let_go.extend(cache.put(key, kept, bytes, cap));
        if new {
            BLAS_CACHE_N[N_KEPT].fetch_add(1, Ordering::Relaxed);
            BLAS_CACHE_N[N_LET_GO].fetch_add((let_go.len() - before) as u64, Ordering::Relaxed);
        }
    }
    if !let_go.is_empty() {
        crate::host::retire_release(0, let_go);
    }
}

/// A static `rehydrated()` BLAS whose build has completed on the GPU and whose post-build
/// compacted size is ready to be read and compacted into persistent [`SLABS`].
struct PendingCompact {
    dest: u64,
    src_gpu: u64,
    src_len: u64,
    src_build: u64,
    post: Arc<PostBuild>,
    slot: u32,
    lease: Arc<Lease>,
}

/// Per-submission throttle state for [`drain_rehydrate_compactions`], keyed by
/// `crate::host::started()` so multiple `record_jobs` calls in the same submission share a
/// single [`COMPACT_BATCH_MAX_COUNT`] / [`COMPACT_BATCH_MAX_BYTES`] budget.
struct CompactSubmissionBudget {
    epoch: u64,
    count: usize,
    bytes: u64,
}

impl CompactSubmissionBudget {
    const fn new() -> Self {
        Self {
            epoch: u64::MAX,
            count: 0,
            bytes: 0,
        }
    }

    /// Resets consumed counters when `epoch` advances to a new submission, then pops up to the
    /// remaining per-submission budget from `queue`, leaving excess items for later submissions.
    /// Guarantees forward progress if the first item in a fresh submission exceeds the byte cap.
    fn take_batch_capped<T>(
        &mut self,
        epoch: u64,
        queue: &mut VecDeque<T>,
        max_count: usize,
        max_bytes: u64,
        size_of: impl Fn(&T) -> u64,
    ) -> Vec<T> {
        if self.epoch != epoch {
            self.epoch = epoch;
            self.count = 0;
            self.bytes = 0;
        }
        let mut out = Vec::new();
        while self.count < max_count {
            let Some(front) = queue.front() else { break };
            let sz = size_of(front);
            if self.count > 0 && self.bytes.saturating_add(sz) > max_bytes {
                break;
            }
            let Some(item) = queue.pop_front() else { break };
            self.count += 1;
            self.bytes = self.bytes.saturating_add(sz);
            out.push(item);
            if self.bytes >= max_bytes {
                break;
            }
        }
        out
    }

    #[cfg(test)]
    fn take_batch<T>(
        &mut self,
        epoch: u64,
        queue: &mut VecDeque<T>,
        size_of: impl Fn(&T) -> u64,
    ) -> Vec<T> {
        self.take_batch_capped(
            epoch,
            queue,
            COMPACT_BATCH_MAX_COUNT,
            COMPACT_BATCH_MAX_BYTES,
            size_of,
        )
    }

    /// Returns budget consumed by already-evicted entries in `epoch` so dead queue items
    /// never starve live staging-slab evacuations.
    fn refund(&mut self, epoch: u64, count: usize, bytes: u64) {
        if self.epoch == epoch {
            self.count = self.count.saturating_sub(count);
            self.bytes = self.bytes.saturating_sub(bytes);
        }
    }
}

/// Re-queues entries whose persistent target allocation temporarily failed so staging-slab
/// BLASes retry on a subsequent submission instead of stranding their staging slab.
#[inline]
fn requeue_failed_compactions<T>(ready: &mut VecDeque<T>, failed: Vec<T>) {
    for item in failed.into_iter().rev() {
        ready.push_front(item);
    }
}

struct CompactQueue {
    ready: VecDeque<PendingCompact>,
    budget: CompactSubmissionBudget,
}

/// Completed static rehydrate builds queued for per-submission throttled compaction copies.
static COMPACT_READY: Mutex<CompactQueue> = Mutex::new(CompactQueue {
    ready: VecDeque::new(),
    budget: CompactSubmissionBudget::new(),
});
/// Fast-path count mirroring `COMPACT_READY.ready.len()` so empty checks cost 1 atomic load.
static COMPACT_READY_COUNT: AtomicU64 = AtomicU64::new(0);

/// Fence-gated stage 1: dropped in `bury()` only AFTER the rehydrate build submission finishes
/// on the GPU, guaranteeing `post` compacted-size qwords and `src_gpu` BLASes are fully written.
struct CompactReady(Vec<PendingCompact>);

impl Drop for CompactReady {
    fn drop(&mut self) {
        if self.0.is_empty() {
            return;
        }
        let entries = std::mem::take(&mut self.0);
        let mut q = COMPACT_READY.lock().unwrap_or_else(|e| e.into_inner());
        q.ready.extend(entries);
        COMPACT_READY_COUNT.store(q.ready.len() as u64, Ordering::Release);
    }
}

/// Spec for stage 2 publication of a compacted static `rehydrated()` BLAS into [`MAP`].
struct PublishCompact {
    dest: u64,
    src_gpu: u64,
    src_len: u64,
    src_build: u64,
    new_lease: Arc<Lease>,
    new_size: u64,
}

/// Fence-gated stage 2: dropped in `bury()` only AFTER the `COMPACT` copy submission finishes on
/// the GPU, atomically publishing immutable compacted [`Generation`]s in [`MAP`] and retiring
/// old staging generations strictly outside `MAP`'s write lock.
struct CompactPublish(Vec<PublishCompact>);

impl Drop for CompactPublish {
    fn drop(&mut self) {
        if self.0.is_empty() {
            return;
        }
        let specs = std::mem::take(&mut self.0);
        let mut retired_old: Vec<Arc<Generation>> = Vec::new();
        let mut stale_new: Vec<Arc<Lease>> = Vec::new();
        let mut changed = false;
        {
            let mut m_guard = map();
            if let Some(m) = m_guard.as_mut() {
                for spec in specs {
                    if let Some(v) = m.get_mut(&spec.dest)
                        && v.pending.is_empty()
                        && let Some(cur) = v.submitted.as_ref()
                        && !cur.top
                        && cur.build == spec.src_build
                        && cur.gpu == spec.src_gpu
                    {
                        let compacted = Structure {
                            resource: spec.new_lease.resource.clone(),
                            gpu: spec.new_lease.gpu,
                            size: spec.new_size,
                            lease: Some(spec.new_lease),
                            span: None,
                            top: false,
                            updatable: false,
                            holds: None,
                            range: cur.range.clone(),
                            ranges: None,
                            compactable: false,
                            compacted: None,
                            refitted: false,
                            updated: None,
                            indices: cur.indices.clone(),
                            build_flags: cur.build_flags,
                            geom_sig: cur.geom_sig,
                            // The same structure, compacted: its content goes with it, in a
                            // range written this once (marked before the record is seen).
                            content: cur.content.clone(),
                            static_sig: cur.static_sig.clone(),
                            needs_positions: cur.needs_positions,
                        };
                        if compacted.content.is_some()
                            && let Some(lease) = &compacted.lease
                        {
                            lease.shared.store(true, Ordering::Release);
                        }
                        if let Some(old_gen) = v.compact_in_place(spec.src_build, compacted) {
                            retired_old.push(old_gen);
                        }
                        C[C_REHYDRATE_COMPACTED].fetch_add(1, Ordering::Relaxed);
                        C[C_REHYDRATE_COMPACTED_FROM].fetch_add(spec.src_len, Ordering::Relaxed);
                        C[C_REHYDRATE_COMPACTED_TO].fetch_add(spec.new_size, Ordering::Relaxed);
                        changed = true;
                    } else {
                        stale_new.push(spec.new_lease);
                    }
                }
                if changed {
                    BOTTOMS.fetch_add(1, Ordering::Release);
                }
            } else {
                stale_new.extend(specs.into_iter().map(|s| s.new_lease));
            }
        }
        // Drop/retire generations and leases strictly outside `MAP`'s write lock to avoid lock nesting with `SLABS`.
        drop(stale_new);
        if !retired_old.is_empty() {
            crate::host::retire_release(0, retired_old);
        }
    }
}

/// Drains a submission-throttled batch (at most [`COMPACT_BATCH_MAX_COUNT`] BLASes or
/// [`COMPACT_BATCH_MAX_BYTES`] per submission epoch) of fence-completed `rehydrated()` BLASes
/// from [`COMPACT_READY`], recording `CopyRaytracingAccelerationStructure(..., COMPACT)` into
/// tightly packed persistent [`SLABS`] and deferring [`MAP`] publication until `l`'s submission
/// fence finishes. Remaining queued BLASes drain on subsequent submissions so none are lost.
fn drain_rehydrate_compactions(l4: &ID3D12GraphicsCommandList4, l: &HostList) {
    if COMPACT_READY_COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
    let epoch = crate::host::started();
    let mut batch: Vec<PendingCompact> = Vec::new();
    // Prune already-evicted entries off-budget (never nesting `COMPACT_READY` and `MAP` locks)
    // so dead entries cannot starve live staging-slab evacuations during fast streaming.
    for _ in 0..8 {
        let chunk = {
            let mut guard = COMPACT_READY.lock().unwrap_or_else(|e| e.into_inner());
            let q = &mut *guard;
            let (max_count, max_bytes) =
                if q.ready.len() > COMPACT_BURST_QUEUE_LEN || crate::cardmem::tight() {
                    (COMPACT_BURST_MAX_COUNT, COMPACT_BURST_MAX_BYTES)
                } else {
                    (COMPACT_BATCH_MAX_COUNT, COMPACT_BATCH_MAX_BYTES)
                };
            let chunk =
                q.budget
                    .take_batch_capped(epoch, &mut q.ready, max_count, max_bytes, |item| {
                        item.src_len
                    });
            COMPACT_READY_COUNT.store(q.ready.len() as u64, Ordering::Release);
            chunk
        };
        if chunk.is_empty() {
            break;
        }
        let (live, dead): (Vec<PendingCompact>, Vec<PendingCompact>) = {
            let guard = map_read();
            chunk.into_iter().partition(|entry| {
                guard
                    .as_ref()
                    .and_then(|m| m.get(&entry.dest))
                    .is_some_and(|v| {
                        v.pending.is_empty()
                            && v.submitted.as_ref().is_some_and(|s| {
                                !s.top && s.build == entry.src_build && s.gpu == entry.src_gpu
                            })
                    })
            })
        };
        let dead_count = dead.len();
        let dead_bytes: u64 = dead.iter().map(|e| e.src_len).sum();
        drop(dead);
        batch.extend(live);
        if dead_count == 0 {
            break;
        }
        let more = {
            let mut guard = COMPACT_READY.lock().unwrap_or_else(|e| e.into_inner());
            let q = &mut *guard;
            q.budget.refund(epoch, dead_count, dead_bytes);
            !q.ready.is_empty()
        };
        if !more {
            break;
        }
    }
    if batch.is_empty() {
        return;
    }
    let mut publish: Vec<PublishCompact> = Vec::new();
    let mut requeue: Vec<PendingCompact> = Vec::new();
    let mut dst_resources: smallvec::SmallVec<[ID3D12Resource; 8]> = smallvec::SmallVec::new();
    let mut held_leases: Vec<Arc<Lease>> = Vec::new();
    for entry in batch {
        let compacted = Structure::qword(&(entry.post.clone(), entry.slot));
        let Some((target_len, use_compact)) =
            rehydrate_migration_plan(entry.src_len, compacted, entry.lease.staging)
        else {
            C[C_REHYDRATE_COMPACT_SKIPPED].fetch_add(1, Ordering::Relaxed);
            continue;
        };
        let Some(new_lease) = Lease::take_in(target_len, false, use_compact).map(Arc::new) else {
            requeue.push(entry);
            continue;
        };
        if publish.is_empty() {
            l.flush_pending_barriers();
            crate::cardzones::own(l, COMPACTION_ZONE);
        }
        let copy_mode = if use_compact {
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT
        } else {
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_CLONE
        };
        // SAFETY: `entry.src_gpu` finished building on an earlier GPU fence (guaranteed by
        // `CompactReady::drop`); `new_lease.gpu` is a brand-new disjoint range in persistent `SLABS`;
        // both resources and leases are held on `l` until list reset.
        unsafe {
            l4.CopyRaytracingAccelerationStructure(new_lease.gpu, entry.src_gpu, copy_mode);
        }
        l.keep(&entry.lease.resource);
        l.keep(&new_lease.resource);
        if !dst_resources
            .iter()
            .any(|r| r.as_raw() == new_lease.resource.as_raw())
        {
            dst_resources.push(new_lease.resource.clone());
        }
        held_leases.push(entry.lease);
        held_leases.push(new_lease.clone());
        publish.push(PublishCompact {
            dest: entry.dest,
            src_gpu: entry.src_gpu,
            src_len: entry.src_len,
            src_build: entry.src_build,
            new_lease,
            new_size: target_len,
        });
    }
    if !requeue.is_empty() {
        let mut guard = COMPACT_READY.lock().unwrap_or_else(|e| e.into_inner());
        requeue_failed_compactions(&mut guard.ready, requeue);
        COMPACT_READY_COUNT.store(guard.ready.len() as u64, Ordering::Release);
    }
    if publish.is_empty() {
        return;
    }
    // SAFETY: open command list; targeted UAV barrier on newly written compacted persistent slabs.
    unsafe { crate::host::uav_barriers_for(&l.list, dst_resources.iter()) };
    l.hold(Box::new(held_leases));
    l.note_rt_write();
    l.mark_work();
    let specs = Mutex::new(Some(publish));
    l.defer_host(move || {
        if let Some(specs) = specs.lock().unwrap_or_else(|e| e.into_inner()).take() {
            crate::host::retire(CompactPublish(specs));
        }
    });
}

/// The slabs now across persistent + staging pools: (leases, their bytes, slabs, their bytes, slabs of one structure each).
#[cfg(feature = "diagnostics")]
fn slab_counts() -> (u64, u64, usize, u64, usize) {
    let s = slabs();
    let st = staging_slabs();
    let regular = slab_size();
    let own = s.by_id.values().filter(|b| b.len != regular).count()
        + st.by_id.values().filter(|b| b.len != regular).count();
    let bytes: u64 = s.by_id.values().map(|b| b.len).sum::<u64>()
        + st.by_id.values().map(|b| b.len).sum::<u64>();
    (
        s.leases + st.leases,
        s.leased + st.leased,
        s.by_id.len() + st.by_id.len(),
        bytes,
        own,
    )
}

// ---- the title's structure memory ----
//
// Lock order: the title's arena lock (taken inside its size and owns entries, `crate::bvh`)
// is never taken while a lock of this module is held; [`BLOCKS`] is taken alone, or before
// [`MAP`]'s ([`range_at`] lets it go first; [`freed`] takes them one after the other); the
// slabs' lock ([`SLABS`]) is held while a structure buffer is made, which takes no other lock
// of this module. A structure dropped under [`MAP`]'s lock gives its range back ([`SLABS`], the
// positions' pool): those are taken after [`MAP`]'s there and never before it. The reserved
// buffers' lock (`crate::sparse`) comes after every lock of this module: a span is taken or
// dropped under any of them or none (a record, a range, what a top level holds or a heap slot
// shows dropped under its lock; [`placed`] takes one with [`BLOCKS`] let go), and that module
// takes none of this one's.

/// A block of structure memory the title asked for (`xmem_alloc_wc_256_or_break`): a host
/// buffer in the structures' state, named by its card address ([`BLOCKS`]). It is a reserved
/// buffer ([`Sparse`], chunks of [`BLOCK_CHUNK`]) mapped where structures lie ([`placed`]):
/// the title sizes the arena's block for all it may hold and a top level's for its capacity,
/// not its instance count, and a structure in it is named by its address there. Where a
/// reserved buffer cannot be made the block is made whole.
struct Block {
    resource: ID3D12Resource,
    /// The reserved buffer it is; `None` for a block made whole.
    sparse: Option<Arc<Sparse>>,
    /// The size the title asked for.
    len: u64,
    /// The buffer's bytes (the size on D3D12's or a heap piece's step, or on a reserved
    /// buffer's chunk).
    width: u64,
    /// The title's arena lies over it (seen when a build or copy was given a range of it).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    arena: bool,
}

/// The blocks alive by card address, and the addresses of blocks the title's own function made
/// where no buffer could be made (title memory: no structure is built there, and their free is
/// the title's).
struct Blocks {
    by_gpu: BTreeMap<u64, Block>,
    title: BTreeSet<u64>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Blocks {}

static BLOCKS: Mutex<Blocks> = Mutex::new(Blocks {
    by_gpu: BTreeMap::new(),
    title: BTreeSet::new(),
});

fn blocks() -> std::sync::MutexGuard<'static, Blocks> {
    BLOCKS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Buffers made one after another that met streamed memory's range, at most, before the
/// making is given up (a block or slab then has no buffer).
const ASIDE_MOST: usize = 16;

/// A device-local buffer of `size` bytes in the structures' state (`what` it is for, as
/// [`buffer`] logs it) whose card range does not meet the address range of streamed memory
/// (`crate::pager::meets_window`): one that does is kept aside until another is made, then
/// released (never named by anything, it goes at once), so that the next is not the same
/// range again. A structure in such a buffer is named by its card address, a prebuilt one by
/// its address in streamed memory: so no name is both, and the title's window test on a top
/// level's view address (`xmem_bvh_tlas_srv_init_q`, which rebases an address inside window
/// A) is never true. With `reserved`, a reserved buffer ([`Sparse`], chunks of
/// [`BLOCK_CHUNK`]; its card range is its whole size, and one set aside costs no memory) where
/// one can be made, else a whole one. `None` when no buffer could be made, or every one tried
/// met the range.
#[inline]
fn structure_heap_kind(size: u64, reserved: bool) -> crate::heaps::Kind {
    let aligned = size.max(256).next_multiple_of(256);
    if reserved || aligned > crate::heaps::RT_SLAB_HEAP {
        crate::heaps::Kind::Card
    } else {
        crate::heaps::Kind::CardRtSlabs
    }
}

fn structure_buffer(
    size: u64,
    what: &'static str,
    reserved: bool,
) -> Option<(ID3D12Resource, Option<Arc<Sparse>>)> {
    const STATE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE;
    let mut aside = Vec::new();
    loop {
        let sparse = if reserved {
            Sparse::new(size, BLOCK_CHUNK, STATE, Class::Structures)
        } else {
            None
        };
        let made = match sparse {
            Some(s) => {
                crate::host::note_buffer(what, s.resource(), size);
                (s.resource().clone(), Some(s))
            }
            None => {
                if reserved {
                    crate::sparse::whole(Class::Structures);
                }
                let heap_kind = structure_heap_kind(size, reserved);
                (buffer_in(heap_kind, size, STATE, what)?, None)
            }
        };
        // SAFETY: a live buffer.
        let (gpu, width) = unsafe { (made.0.GetGPUVirtualAddress(), made.0.GetDesc().Width) };
        if !crate::pager::meets_window(gpu, width) {
            return Some(made);
        }
        C[C_ASIDE].fetch_add(1, Ordering::Relaxed);
        if aside.len() >= ASIDE_MOST {
            tracing::warn!(
                tries = ASIDE_MOST + 1,
                size,
                "host ray tracing: every structure buffer made met streamed memory's address range; none is made"
            );
            return None;
        }
        aside.push(made);
    }
}

/// In place of `xmem_alloc_wc_256_or_break(size)`: a host buffer of `size` bytes in the
/// structures' state ([`structure_buffer`]), and its card address, the name the title uses for
/// the block from now on. The title's own function (`title`) makes it without host ray tracing
/// ([`ready`]), and where no buffer could be made: rather than a null the title breaks on,
/// title memory, in which every build is then refused as in no block of ours (counted, said
/// once), and whose free is the title's.
pub(crate) fn block(size: u64, title: impl FnOnce(u64) -> u64) -> u64 {
    if ready().is_none() {
        return title(size);
    }
    let Some((resource, sparse)) = structure_buffer(size, "ray tracing structure memory", true)
    else {
        C[C_BLOCKS_TITLE].fetch_add(1, Ordering::Relaxed);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                size,
                "host ray tracing: no buffer for a block of the title's structure memory; the title's function makes it \
                 in title memory, and no structure is built in it"
            );
        });
        let at = title(size);
        if at != 0 {
            blocks().title.insert(at);
        }
        return at;
    };
    crate::host::name(&resource, || {
        format!("host ray tracing: structure memory, {size} bytes")
    });
    // SAFETY: a live buffer.
    let (gpu, width) = unsafe { (resource.GetGPUVirtualAddress(), resource.GetDesc().Width) };
    blocks().by_gpu.insert(
        gpu,
        Block {
            resource,
            sparse,
            len: size,
            width,
            arena: false,
        },
    );
    C[C_BLOCKS_MADE].fetch_add(1, Ordering::Relaxed);
    tracing::trace!(
        at = format_args!("{gpu:#x}"),
        size,
        "host ray tracing: a block of the title's structure memory made"
    );
    gpu
}

/// In place of `xmem_free_bvh(at)`: what the title gives back. True: the title's own function
/// runs after (it gives the address to the arena or the write-combined heap).
///
/// - A range the title's arena handed out (its owns entry, then its size entry not 0): the
///   record there ends, and the arena has the range back by the title's own free.
/// - A block of ours: the records in it end and its buffer is released once the submissions in
///   flight have run (`crate::host::retire`; a list or top level holding it keeps it until
///   then). The arena's block has the address of the first range the arena can hand out: the
///   arena's size entry tells them apart, 0 for its base when nothing is handed out there,
///   which is so whenever the title frees the block (at a re-creation after everything was
///   evicted, while the old arena is current; at the device's end, with the arena gone).
/// - A block the title's function made (no buffer): the title's.
/// - Anything else (no caller was found to pass one: a prebuilt entry's +0x20 is freed only
///   when the write-combined heap owns it, `xmem_bvh_deferred_free_list_flush_q`): counted,
///   its record (if any) ends, and the title's function does what it does with it.
///
/// Without host ray tracing nothing here was made, and the title's function runs.
pub(crate) fn freed(at: u64) -> bool {
    if at == 0 || made().is_none() {
        return true;
    }
    // The title's arena first: its entries take a lock of the title's.
    if crate::bvh::arena_range(at).is_some_and(|n| n != 0) {
        end_at(at);
        arrays_end(at, 1);
        return true;
    }
    let (block, title) = {
        let mut b = blocks();
        match b.by_gpu.remove(&at) {
            Some(block) => (Some(block), false),
            None => (None, b.title.remove(&at)),
        }
    };
    if let Some(block) = block {
        let ended_here: Vec<(u64, Displaced)> = {
            let mut m = map();
            m.as_mut().map_or_else(Vec::new, |m| {
                let names: Vec<u64> = m.range(at..at + block.len).map(|(&a, _)| a).collect();
                names
                    .into_iter()
                    .filter_map(|a| gone(m, a).map(|s| (a, s)))
                    .collect()
            })
        };
        for (name, s) in ended_here {
            ended(name, Some(s));
        }
        arrays_end(at, block.len);
        C[C_BLOCKS_RELEASED].fetch_add(1, Ordering::Relaxed);
        // (a reserved block's memory goes once no span of it is left either)
        crate::host::retire_release(0, (block.resource, block.sparse));
        return false;
    }
    if !title {
        C[C_FREED_NEITHER].fetch_add(1, Ordering::Relaxed);
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::warn!(
                at = format_args!("{at:#x}"),
                "host ray tracing: the title frees structure memory at an address that is neither a range its arena \
                 handed out nor a block; the title's function frees it (the first 8 are said)"
            );
        }
        end_at(at);
        arrays_end(at, 1);
    }
    true
}

/// The block a structure the title allocated at `dest` lies in, and the size of the range the
/// title gave it: the arena's size entry for an address in the arena's block (0 for one it did
/// not hand out), the block's size for a block's own address, else 0; with the block's
/// reserved buffer and `dest`'s offset in it. `None`: in no block of ours. Calls the arena's
/// entries, which take a lock of the title's: with no lock of the layer held.
#[allow(clippy::type_complexity)]
fn range_at(dest: u64) -> Option<(ID3D12Resource, u64, Option<(Arc<Sparse>, u64)>)> {
    let arena = crate::bvh::arena_range(dest);
    let mut b = blocks();
    let (&base, block) = b.by_gpu.range_mut(..=dest).next_back()?;
    if dest >= base + block.len {
        return None;
    }
    let range = match arena {
        Some(handed) => {
            block.arena = true;
            handed
        }
        None if dest == base => block.len,
        None => 0,
    };
    Some((
        block.resource.clone(),
        range,
        block.sparse.clone().map(|s| (s, dest - base)),
    ))
}

/// Where a build or copy stores its host acceleration structure bytes.
enum Placement {
    Block {
        resource: ID3D12Resource,
        span: Option<Arc<Span>>,
        /// Capacity in bytes belonging to this destination (the title's arena
        /// range, or the reserved span size when smaller).
        capacity: u64,
    },
    Slab,
}

/// Whether an oversized BLAS in a valid title arena range can spill to a slab
/// (TLAS instance translation already remaps every BLAS name to its host GPU VA;
/// TLASes still must fit at their own address).
#[inline]
fn needs_blas_slab(top: bool, range: u64, need: u64) -> bool {
    !top && range != 0 && need > range
}

/// Recheck the actual write after resolving an update against the current
/// structure map. A source can disappear or change between placement and
/// recording, even when the destination is in a committed block.
#[inline]
fn build_write_size(flags: u32, full: u64, standing: Option<u64>, capacity: u64) -> Option<u64> {
    let size = if flags & PERFORM_UPDATE != 0 {
        standing?
    } else {
        full
    };
    (size <= capacity).then_some(size)
}

/// Select backing for a valid title allocation. Reserved blocks need their tiles mapped
/// before recording. A BLAS can use a slab because TLAS instance translation resolves its
/// title address. A TLAS still needs to fit at its title address.
fn placed(dest: u64, need: u64, top: bool, what: &'static str) -> Option<Placement> {
    let refuse = |why: Option<usize>| {
        if let Some(why) = why {
            C[why].fetch_add(1, Ordering::Relaxed);
        }
        discard(dest);
        None
    };
    match range_at(dest) {
        None | Some((_, 0, _)) => refuse(Some(C_UNPLACED)),
        // TLAS instance translation already maps every BLAS name to its host GPU address.
        // Keep the title's valid allocation as the name and store oversized BLAS bytes in a slab.
        Some((_, range, _)) if needs_blas_slab(top, range, need) => Some(Placement::Slab),
        Some((_, range, _)) if need > range => {
            static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::warn!(
                    at = format_args!("{dest:#x}"),
                    host = need,
                    range,
                    what,
                    "host ray tracing: a structure's host size is larger than the range the title gave it; refused \
                     (the first 8 are said)"
                );
            }
            refuse(Some(C_LARGER))
        }
        Some((resource, capacity, None)) => Some(Placement::Block {
            resource,
            span: None,
            capacity,
        }),
        Some((resource, _, Some((sparse, at)))) => match sparse.span(at, need) {
            Some(span) => Some(Placement::Block {
                resource,
                span: Some(Arc::new(span)),
                capacity: need,
            }),
            None => refuse(None),
        },
    }
}

/// Validates that `dest` lies in a live handed-out title arena/block range (`range_at`), then
/// places a static `PieceToken`-backed `built()` BLAS in [`Placement::Slab`] so its layer-owned
/// [`Lease`] can outlive `dest` in [`BLAS_CACHE`] without mapping unused sparse `Block` tiles.
fn placed_static_slab(dest: u64) -> Option<Placement> {
    match range_at(dest) {
        None | Some((_, 0, _)) => {
            C[C_UNPLACED].fetch_add(1, Ordering::Relaxed);
            discard(dest);
            None
        }
        Some(_) => Some(Placement::Slab),
    }
}

/// Streamed memory's range `[base, base + len)` was reserved (`crate::pager::open`): a
/// structure buffer made before it, whose card range meets it, is counted and said (none is
/// expected: the title makes its structure memory after its pager's).
pub(crate) fn window_opened(base: u64, len: u64) {
    let meets = |gpu: u64, width: u64| gpu < base + len && base < gpu + width;
    let blocks = blocks()
        .by_gpu
        .iter()
        .filter(|(g, b)| meets(**g, b.width))
        .count();
    let slabs = slabs()
        .by_id
        .values()
        .filter(|b| meets(b.gpu, b.len))
        .count()
        + staging_slabs()
            .by_id
            .values()
            .filter(|b| meets(b.gpu, b.len))
            .count();
    let n = (blocks + slabs) as u64;
    if n > 0 {
        MET_AT_OPEN.fetch_add(n, Ordering::Relaxed);
        tracing::warn!(
            n,
            "host ray tracing: structure buffers made before streamed memory's range was reserved meet it"
        );
    }
}

/// The blocks alive: (the arena's: blocks, bytes; the others': blocks, bytes).
#[cfg(feature = "diagnostics")]
fn block_counts() -> (u64, u64, u64, u64) {
    let b = blocks();
    let (arena, other): (Vec<&Block>, Vec<&Block>) = b.by_gpu.values().partition(|b| b.arena);
    let bytes = |v: &[&Block]| v.iter().map(|b| b.width).sum::<u64>();
    (
        arena.len() as u64,
        bytes(&arena),
        other.len() as u64,
        bytes(&other),
    )
}

// ---- heap slots ----
//
// A descriptor can keep the same GPU VA through many builds. Publish its
// complete owner only at retirement, for first builds, rebuilds and copies.
// Adapted from `VGLALALA/vodka-rdna` `9cd83d07` and `skuza-oss/vodka` #1568 / `24c529a`
// (GPL-3.0-or-later).

#[derive(Clone)]
struct Shown {
    resource: ID3D12Resource,
    gpu: u64,
    // `None` for the process-lifetime empty TLAS.
    generation: Option<Arc<Generation>>,
}

// SAFETY: `ID3D12Resource` is free-threaded and `Generation` is `Send + Sync`.
unsafe impl Send for Shown {}

/// The slots, by the title slot's handle: the title address of the top level its view names,
/// and what it shows (`None`: awaiting first initialization or a remake after eviction).
#[derive(Default)]
struct Slots {
    by_handle: crate::host::FastMap<u64, (u64, Option<Shown>)>,
    /// By title address, the last generation published by a completed submission.
    built: crate::host::FastMap<u64, Shown>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Slots {}

static HEAP_SLOTS: Mutex<Option<Slots>> = Mutex::new(None);

fn heap_slots() -> std::sync::MutexGuard<'static, Option<Slots>> {
    HEAP_SLOTS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Changes of [`HEAP_SLOTS`]: bumped under its lock by every taker that may
/// change a slot ([`heap_slots_mut`]), so a snapshot taken under the lock
/// with the count read beside it stands while the count is unchanged.
static SLOTS_EPOCH: AtomicU64 = AtomicU64::new(0);

/// [`heap_slots`] for a change: the lock, with [`SLOTS_EPOCH`] bumped.
fn heap_slots_mut() -> std::sync::MutexGuard<'static, Option<Slots>> {
    let guard = heap_slots();
    SLOTS_EPOCH.fetch_add(1, Ordering::Relaxed);
    guard
}

/// Counts: remakes retired (at a build's submission), remakes run (when it finished), slots made
/// while the host side was not ready, dispatches of programs that read heap structures, those
/// dispatched while no slot showed a structure.
const H_RETIRED: usize = 0;
const H_RUN: usize = 1;
const H_UNREADY: usize = 2;
const H_DISPATCHES: usize = 3;
const H_NONE_SHOWN: usize = 4;
static H: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// Makes the host slot at `at` for the title slot `handle`, which holds a structure view of the
/// top level at `title`: a structure view of the newest top level built there, else of our empty
/// one. What the slot keeps; `None` before [`Ready`] is made (the slot is made null, and made
/// again at the first bind of a program that reads it).
pub(crate) fn show(
    handle: u64,
    title: u64,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) -> Option<ID3D12Resource> {
    let mut guard = heap_slots_mut();
    let s = guard.get_or_insert_with(Slots::default);
    let shown = s.built.get(&title).cloned().or_else(|| {
        made().map(|r| Shown {
            resource: r.empty.clone(),
            gpu: r.empty_gpu,
            generation: None,
        })
    });
    let Some(shown) = shown else {
        H[H_UNREADY].fetch_add(1, Ordering::Relaxed);
        let old = s.by_handle.insert(handle, (title, None));
        drop(guard);
        if let Some((_, Some(old))) = old {
            crate::host::retire_release(0, old);
        }
        return None;
    };
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            RaytracingAccelerationStructure: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_SRV {
                Location: shown.gpu,
            },
        },
    };
    let host = host()?;
    // SAFETY: a slot of our heap; a structure view names no resource.
    unsafe {
        host.device
            .CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), at)
    };
    crate::shows::wrote(at, None, "as a structure's view");
    let resource = shown.resource.clone();
    // What it showed before goes once the submissions running now have finished.
    let old = s.by_handle.insert(handle, (title, Some(shown)));
    drop(guard);
    if let Some((_, Some(old))) = old {
        crate::host::retire_release(0, old);
    }
    Some(resource)
}

/// A single fenced publication path for a new descriptor and an in-place
/// ownership swap. Check both identities *before* touching any slot, with
/// `MAP` held until the entire swap has finished. Descriptor calls re-enter
/// `show()`, so they must happen after releasing both locks.
struct Remake {
    dest: u64,
    generation: Arc<Generation>,
    submission: u64,
}

impl Drop for Remake {
    fn drop(&mut self) {
        let mut old = Vec::new();
        let mut handles = Vec::new();
        {
            let mut map = map();
            let Some(v) = map.as_mut().and_then(|m| m.get_mut(&self.dest)) else {
                return;
            };
            let g = &self.generation;
            if !v.publish(g, self.submission) {
                return;
            }
            let mut guard = heap_slots_mut();
            let slots = guard.get_or_insert_with(Slots::default);
            let shown = Shown {
                resource: g.resource.clone(),
                gpu: g.gpu,
                generation: Some(g.clone()),
            };
            for (&h, (title, now)) in &mut slots.by_handle {
                if *title != self.dest {
                    continue;
                }
                if now.as_ref().is_some_and(|s| s.gpu == g.gpu) {
                    old.extend(now.replace(shown.clone()));
                } else {
                    handles.push((h, *title));
                }
            }
            old.extend(slots.built.insert(self.dest, shown));
        }
        H[H_RUN].fetch_add(1, Ordering::Relaxed);
        if !old.is_empty() {
            crate::host::retire_release(0, old);
        }
        refresh_handles(handles);
    }
}

/// Only touch handles that still name this title. A title rewrite can race
/// the descriptor lookup, so revalidate the registry before removing a slot.
fn refresh_handles(handles: Vec<(u64, u64)>) {
    let mut stale = Vec::new();
    for (h, title) in handles {
        if crate::descriptor::structure_view_at(h) == Some(title) {
            crate::descriptor::remake(h, crate::descriptor::host::By::Write);
        } else {
            stale.push((h, title));
        }
    }
    remove_stale(&stale);
}

fn remove_stale(stale: &[(u64, u64)]) {
    if stale.is_empty() {
        return;
    }
    let mut old = Vec::new();
    if let Some(s) = heap_slots_mut().as_mut() {
        for &(h, title) in stale {
            if s.by_handle.get(&h).is_some_and(|(t, _)| *t == title)
                && let Some((_, Some(shown))) = s.by_handle.remove(&h)
            {
                old.push(shown);
            }
        }
    }
    if !old.is_empty() {
        crate::host::retire_release(0, old);
    }
}

/// What a heap slot shows, as a dispatch keeps it: its generation (which owns the resource),
/// or the resource alone (the process-lifetime empty top level).
enum SlotNow {
    Generation(Arc<Generation>),
    Resource(ID3D12Resource),
}

/// A heap slot as [`heap_structures`] reads it once under [`HEAP_SLOTS`].
struct SlotSeen {
    handle: u64,
    title: u64,
    now: Option<SlotNow>,
}

/// A dispatch's read of [`HEAP_SLOTS`].
type SlotsSeen = smallvec::SmallVec<[SlotSeen; 16]>;

/// What every slot of `slots` shows now (the caller holds [`HEAP_SLOTS`]).
fn read_slots(slots: Option<&Slots>) -> SlotsSeen {
    slots
        .map(|s| {
            s.by_handle
                .iter()
                .map(|(&handle, (title, now))| SlotSeen {
                    handle,
                    title: *title,
                    now: now.as_ref().map(|n| match &n.generation {
                        Some(g) => SlotNow::Generation(g.clone()),
                        None => SlotNow::Resource(n.resource.clone()),
                    }),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The slots, read under one lock of [`HEAP_SLOTS`], with [`SLOTS_EPOCH`] then.
fn slots_snapshot() -> (SlotsSeen, u64) {
    let guard = heap_slots();
    let epoch = SLOTS_EPOCH.load(Ordering::Relaxed);
    (read_slots(guard.as_ref()), epoch)
}

/// The final pass of [`heap_structures`]: under `MAP` (read) and then [`HEAP_SLOTS`], each once,
/// `slots` (read at `epoch`) is read again if a slot changed since ([`SLOTS_EPOCH`] moved: a
/// concurrent [`show`] installed or retargeted one, a remake published), so what the dispatch
/// keeps and the titles whose readers it keeps are the registry's as this pass sees it; then
/// every distinct title's readers ([`readers_into`]) are appended to `held`. What the slots
/// showed before a read again is returned, to be dropped by the caller with no lock held.
fn slot_owners(
    slots: &mut SlotsSeen,
    epoch: u64,
    held: &mut smallvec::SmallVec<[Arc<Generation>; 16]>,
) -> SlotsSeen {
    let guard = map_read();
    let heap = heap_slots();
    let retired = if SLOTS_EPOCH.load(Ordering::Relaxed) == epoch {
        SlotsSeen::new()
    } else {
        std::mem::replace(slots, read_slots(heap.as_ref()))
    };
    if let Some(m) = guard.as_ref() {
        let mut titles = Titles::default();
        for slot in slots.iter() {
            titles.insert(slot.title);
        }
        let built = heap.as_ref().map(|h| &h.built);
        for title in titles.iter() {
            if let Some(s) = m.get(&title).filter(|s| s.top) {
                let g = built
                    .and_then(|b| b.get(&title))
                    .and_then(|shown| shown.generation.as_ref());
                readers_into(s, g, held);
            }
        }
    }
    retired
}

/// At a bind of a program that picks structures from the view heap (`shader_replace`, a
/// `.views` file's `heap` line) on `list`: the slots made before the host side was ready are
/// made, and the list keeps what every slot shows and the structure at its title address now
/// (an in-place rebuild changes what a top level holds). False before [`Ready`] is made: the
/// dispatch is dropped (counted for `hash`).
pub(crate) fn heap_structures(list: &HostList, hash: &str) -> bool {
    if made().is_none() {
        count(hash, P_DROPPED);
        return false;
    }
    list.note_rt_read();
    H[H_DISPATCHES].fetch_add(1, Ordering::Relaxed);
    // One lock for the slots: what each shows, and the epoch it was read at.
    let (mut slots, mut epoch) = slots_snapshot();
    // A slot the title wrote with another view since is let go of here. The title writes
    // its descriptor records in its own memory (and copies them whole), so this is asked of
    // the records on every dispatch: no write of theirs reaches this module.
    let mut stale: smallvec::SmallVec<[(u64, u64); 4]> = smallvec::SmallVec::new();
    let mut unmade: Vec<(u64, u64)> = Vec::new();
    for slot in &slots {
        if crate::descriptor::structure_view_at(slot.handle) != Some(slot.title) {
            stale.push((slot.handle, slot.title));
        } else if slot.now.is_none() {
            unmade.push((slot.handle, slot.title));
        }
    }
    if !stale.is_empty() || !unmade.is_empty() {
        // The cold path: slots let go of or made again, then read again if
        // anything changed them since the snapshot.
        remove_stale(&stale);
        if !unmade.is_empty() {
            refresh_handles(unmade);
        }
        if SLOTS_EPOCH.load(Ordering::Relaxed) != epoch {
            (slots, epoch) = slots_snapshot();
        }
    }
    // `MAP` once, then `HEAP_SLOTS` once: the slots checked against the epoch
    // again (on every path), and every distinct title's readers. What they
    // give is kept, and what a read again replaced dropped, after both are
    // let go of.
    let mut held: smallvec::SmallVec<[Arc<Generation>; 16]> = smallvec::SmallVec::new();
    let retired = slot_owners(&mut slots, epoch, &mut held);
    drop(retired);
    let shown = slots.iter().filter(|slot| slot.now.is_some()).count();
    for slot in slots {
        match slot.now {
            Some(SlotNow::Generation(g)) => keep_generation(list, g),
            Some(SlotNow::Resource(r)) => list.keep(&r),
            None => {}
        }
    }
    for g in held {
        keep_generation(list, g);
    }
    if shown == 0 {
        H[H_NONE_SHOWN].fetch_add(1, Ordering::Relaxed);
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(
                hash,
                "host ray tracing: a program that picks structures from the view heap is dispatched while no heap slot \
                 shows a structure: a slot its records name holds no structure view of the layer's"
            );
        });
    }
    true
}

/// The slots showing a host top level and the empty one, and the [`H`] counts.
#[cfg(feature = "diagnostics")]
fn heap_counts() -> [u64; 7] {
    let (mut host, mut empty) = (0u64, 0u64);
    let empty_gpu = made().map(|r| r.empty_gpu);
    if let Some(s) = heap_slots().as_ref() {
        for (_, now) in s.by_handle.values() {
            match now {
                Some(n) if Some(n.gpu) == empty_gpu => empty += 1,
                Some(_) => host += 1,
                None => {}
            }
        }
    }
    let h = |i: usize| H[i].load(Ordering::Relaxed);
    [
        host,
        empty,
        h(H_RETIRED),
        h(H_RUN),
        h(H_UNREADY),
        h(H_DISPATCHES),
        h(H_NONE_SHOWN),
    ]
}

/// The pool's address ([`SLOT_POOL`]); `None` before [`Ready`] is made.
pub(crate) fn pool() -> Option<u64> {
    Some(made()?.copies.gpu)
}

/// The host address of the sites' counters (`vx_shader::emit::sites::SLOT_RT_COUNTS`).
pub(crate) fn counters() -> Option<u64> {
    made().map(|r| r.counts_gpu)
}

/// A listed program bound with its walks (its translation without queries).
pub(crate) fn walks_bound(hash: &str) {
    count(hash, P_WALKS_BOUND);
    thread_local! {
        static LOCAL: std::cell::RefCell<crate::host::FastSet<u64>> =
            std::cell::RefCell::new(crate::host::FastSet::default());
    }
    if let Ok(key) = u64::from_str_radix(hash, 16)
        && LOCAL.with(|s| s.borrow().contains(&key))
    {
        return;
    }
    static SAID: std::sync::RwLock<Vec<String>> = std::sync::RwLock::new(Vec::new());
    let already = SAID
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|h| h == hash);
    if !already {
        let mut said = SAID.write().unwrap_or_else(|e| e.into_inner());
        if !said.iter().any(|h| h == hash) {
            said.push(hash.to_owned());
            tracing::warn!(
                hash,
                "host ray tracing: a program with query sites runs with its walks (its translation says why)"
            );
        }
    }
    if let Ok(key) = u64::from_str_radix(hash, 16) {
        LOCAL.with(|s| {
            s.borrow_mut().insert(key);
        });
    }
}

/// A program that reads title memory by address and traces no host structure is bound for a
/// dispatch: one of the title's programs with a node test that is neither in the site table
/// nor replaced, whose walks read title memory where nothing
/// builds a structure. The first of each program is said once; diagnostics builds count the
/// dispatches by program for the report.
///
/// Returns `false` when the dispatch is dropped ([`drop_unbuilt`]): walking unbuilt console
/// node memory can hang AMD GPUs (`0x887A0006`).
pub(crate) fn walks_unbuilt(hash: &str) -> bool {
    let run = !drop_unbuilt();
    if !run {
        dropped_unbuilt(
            hash,
            0,
            "its walks of the console's structures, which nothing builds",
        );
    } else {
        thread_local! {
            static LOCAL: std::cell::RefCell<crate::host::FastSet<u64>> =
                std::cell::RefCell::new(crate::host::FastSet::default());
        }
        let key = u64::from_str_radix(hash, 16).ok();
        let seen_local = key.is_some_and(|k| LOCAL.with(|s| s.borrow().contains(&k)));
        if !seen_local {
            static SAID: std::sync::RwLock<Vec<String>> = std::sync::RwLock::new(Vec::new());
            if !SAID
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|h| h == hash)
            {
                let mut said = SAID.write().unwrap_or_else(|e| e.into_inner());
                if !said.iter().any(|h| h == hash) {
                    said.push(hash.to_owned());
                    tracing::warn!(
                        hash,
                        "host ray tracing: a program runs with its walks of the console's structures, which nothing builds"
                    );
                }
            }
            if let Some(k) = key {
                LOCAL.with(|s| {
                    s.borrow_mut().insert(k);
                });
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        let mut u = UNBUILT.lock().unwrap_or_else(|e| e.into_inner());
        match u.iter_mut().find(|e| e.0 == hash) {
            Some(e) => e.1 += 1,
            None => u.push((hash.to_owned(), 1)),
        }
    }
    run
}

/// [`walks_unbuilt`]'s dispatches since the last report: program, count.
#[cfg(feature = "diagnostics")]
static UNBUILT: Mutex<Vec<(String, u64)>> = Mutex::new(Vec::new());

// ---- the hooks ----

/// Reads a `T` of title memory. Uses VEH-protected in-place copy (`safecopy::copy_known`)
/// first to avoid kernel transitions on hot RT descriptor reads, falling back to `host::read_into`.
#[inline]
fn read<T: Copy + Default>(at: u64) -> Option<T> {
    if at == 0 {
        return None;
    }
    let mut v = T::default();
    if crate::safecopy::copy_known(at as *const u8, (&raw mut v).cast::<u8>(), size_of::<T>()) {
        return Some(v);
    }
    // SAFETY: `v` is plain data of that many bytes.
    let bytes =
        unsafe { std::slice::from_raw_parts_mut((&raw mut v).cast::<u8>(), size_of::<T>()) };
    crate::host::read_into(at as *const u8, bytes).then_some(v)
}

/// One structure of a call, as the host builds it.
struct Job {
    dest: u64,
    /// An earlier accepted job in this batch writes the same destination.
    /// Recompute after filtering, before using the standing generation.
    repeated_dest: bool,
    top: bool,
    flags: u32,
    count: u32,
    /// Bottom level: the geometry descriptions (host addresses).
    geometries: Vec<D3D12_RAYTRACING_GEOMETRY_DESC>,
    /// Bottom level: packed index buffers to decode (geometry, source, triangles, corner swap, ib bytes).
    decodes: Vec<(usize, (u64, u64), u32, bool, u32)>,
    /// Repeated immutable packed inputs, in geometry order.
    packed: Vec<(usize, packed_cache::Span)>,
    /// Bottom level: its decoded indices kept for its updates ([`Kept`]): an update's taken from
    /// the structure it updates in place of [`decodes`](Job::decodes), a full build's made by it.
    kept: Option<Arc<Kept>>,
    /// Bottom level: quantised positions (vertex format 16) to decode (geometry, source of the
    /// header and vertices, vertices, stride).
    positions: Vec<(usize, (u64, u64), u32, u32)>,
    /// Bottom level: each geometry's 3x4 transform (geometry, title address, its 48 bytes as
    /// read at the call), put in the list's upload memory where the build reads it
    /// ([`place_transforms`]). The title writes a transform only where it makes the record
    /// that holds it (`rt_MakeBvhRecord_Prebuild`, `rt_make_blob_bvh_record`,
    /// `rt_bvh_record_copy`), before it hands the record to the call, in memory of the
    /// coherent heap no object holds; nothing on the GPU but the builder reads it.
    transforms: Vec<(usize, u64, [u32; 12])>,
    /// Top level: the title's instance array (host address, its bias from 16 bytes).
    instances: Option<(u64, u32)>,
    /// Top level: its instance array's range ([`instance_array`]).
    array: Option<Arc<Range>>,
    /// The host's sizes of the structure, built in full ([`size_job`]).
    info: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO,
    /// Where this build's output lives ([`Placement::Block`] for title-allocated builds that fit
    /// their arena range; [`Placement::Slab`] for rehydrates and oversized BLASes).
    placement: Placement,
    /// A build's: its range of the title's scratch buffer, the host address and the bytes
    /// ([`title_scratch`]). `None` for a rehydrate's: the title gives a rehydrate no scratch,
    /// and the layer's own is used.
    scratch: Option<(u64, u64)>,
    /// Where the title asks for the structure's compacted size (its post-build
    /// descriptions' destinations).
    posts: Vec<u64>,
    /// Stable geometry/instance layout signature computed once in [`size_job`] for validating
    /// in-place `PERFORM_UPDATE` compatibility.
    geom_sig: u64,
    /// Bottom level: where its buffers' host copies stand in this thread's [`COPIES`], from
    /// [`job`] until [`record`] takes them.
    inputs: (usize, usize),
    /// A static bottom level's content, keyed at the call ([`key_content`]); `None`
    /// for any other job, with the cache off, or with inputs the CPU cannot read.
    content: Option<JobContent>,
    /// True when pre-keying was deferred because [`MAP`] already held a matching standing
    /// [`StaticPieceSig`] at the call site.
    deferred_key: bool,
    /// Immutable `PieceToken` signature when all VB/IB inputs of this non-updatable BLAS are
    /// backed by live immutable [`crate::pieces::PieceToken`]s (`REVIVE_RT_STATIC_REUSE`).
    static_sig: Option<Arc<StaticPieceSig>>,
    /// The structure of the same content this job's name takes in place of a build
    /// ([`blas_cache_claim`]).
    alias: Option<CachedBlas>,
    /// Top level: the title's instance descriptions as read at the call, for the report.
    #[cfg(feature = "diagnostics")]
    described: Vec<[u32; 16]>,
    /// Bottom level: where each geometry's triangles are in title memory, for the report.
    #[cfg(feature = "diagnostics")]
    sources: Vec<Source>,
}

impl Job {
    #[inline]
    fn scratch_size(&self, updating: bool) -> u64 {
        if updating {
            self.info.UpdateScratchDataSizeInBytes
        } else {
            self.info.ScratchDataSizeInBytes
        }
    }
}

/// Finalizes [`Job::static_sig`] once build flags and post-build asks are resolved: clears it
/// whenever `enabled` is false, the structure is a TLAS, updatable/refit, empty, or requests
/// title post-build information (`!job.posts.is_empty()`).
fn finalize_static_sig(job: &mut Job, enabled: bool) {
    if !enabled
        || job.top
        || !job.posts.is_empty()
        || (job.flags & (ALLOW_UPDATE | PERFORM_UPDATE)) != 0
        || job.geometries.is_empty()
    {
        job.static_sig = None;
        return;
    }
    if let Some(sig) = job.static_sig.as_mut() {
        Arc::make_mut(sig).with_build_flags(job.flags & !PERFORM_UPDATE);
    }
}

/// Returns `addresses` in sorted order for O(log N) [`scratch_range`] lookups, borrowing
/// without allocation when already sorted (the common monotonic-cursor case; ported from
/// `skuza-oss/vodka` #1692, GPL-3.0-or-later).
fn ordered_scratch_addresses(addresses: &[u64]) -> std::borrow::Cow<'_, [u64]> {
    if addresses.is_sorted() {
        return std::borrow::Cow::Borrowed(addresses);
    }
    let mut sorted = addresses.to_vec();
    sorted.sort_unstable();
    std::borrow::Cow::Owned(sorted)
}

/// Bytes from `at` to the next build's scratch address in `sorted`, clamped to `left`.
#[inline]
fn scratch_range(sorted: &[u64], at: u64, left: u64) -> u64 {
    let after = sorted.partition_point(|&address| address <= at);
    sorted
        .get(after)
        .map_or(left, |&next| (next - at).min(left))
}

/// In place of the DLL's `BuildRaytracingAccelerationStructureBatched2X(list, count, descs)`:
/// the title's asks for compacted sizes (the descriptions' post-build information) are
/// answered from the host structures.
///
/// Each structure is built at its destination, in the block of the title's structure memory
/// it lies in, when its host size fits the range the title gave it ([`placed`], decided here,
/// where no lock of the layer is held: the arena's entries take a lock of the title's), with
/// the scratch the title gave it ([`title_scratch`]).
pub(crate) fn built(list: usize, count: u32, descs: *const u8) {
    let Some(ready) = ready() else { return };
    C[C_CALL_BUILDS].fetch_add(1, Ordering::Relaxed);
    let count = u64::from(count.min(4096));
    // Every description's scratch address (+0x28): inline up to 16 builds without heap alloc.
    let mut scratches: smallvec::SmallVec<[u64; 16]> =
        smallvec::SmallVec::with_capacity(count as usize);
    for i in 0..count {
        scratches.push(read::<u64>(descs as u64 + i * 80 + 0x28).unwrap_or(0));
    }
    let ordered_scratches = ordered_scratch_addresses(&scratches);
    let amd = host_is_amd();
    let reuse_static = static_reuse_enabled();
    let cache_static_builds = reuse_static && blas_cache_cap() > 0;
    let mut jobs = Vec::with_capacity(count as usize);
    let mut dests = DestBatch::new(count as usize);
    for i in 0..count {
        let d = descs as u64 + i * 80;
        let Some(dest) = read::<u64>(d).filter(|&a| a != 0) else {
            continue;
        };
        let posts = post_asks(d);
        if let Some(mut job) = job(dest, d + 8) {
            job.posts = posts;
            size_job(ready, &mut job);
            let source = (job.flags & PERFORM_UPDATE != 0)
                .then(|| {
                    map_read()
                        .as_ref()
                        .and_then(|m| m.get(&dest))
                        .map(|s| (s.update_source(), s.size))
                })
                .flatten();
            // The update's flags and sizes are those of the build it updates. Not for a destination
            // this call builds before: its source is that build, not the one standing now.
            if let Some((standing, _)) = source {
                let flags = inherited_update_flags(job.flags, standing, job.top, job.geom_sig, amd);
                if flags != job.flags && !dests.contains(dest) {
                    let asked = (job.flags, job.info);
                    job.flags = flags;
                    size_job(ready, &mut job);
                    if !inherited_scratch_fits(
                        job.info.UpdateScratchDataSizeInBytes,
                        asked.1.ScratchDataSizeInBytes,
                    ) {
                        (job.flags, job.info) = asked;
                    }
                }
            }
            // An update writes where its source stands and needs the source's bytes (D3D12: "the
            // memory requirement for the output acceleration structure is the same as in the
            // input"), not a full build's: the title updates a compacted structure in the range
            // it allocated at the compacted size. An incompatible update falls back to a full
            // build ([`resolved_build_flags`]) and needs a full build's bytes.
            let standing = source.and_then(|(standing, size)| {
                let resolved =
                    resolved_build_flags(job.flags, Some(standing), job.top, job.geom_sig, amd);
                (resolved & PERFORM_UPDATE != 0).then_some(size)
            });
            let (need, what) = match standing {
                Some(size) => (size, "an update"),
                None if job.flags & PERFORM_UPDATE != 0 => (
                    job.info.ResultDataMaxSizeInBytes,
                    "an update with no structure, a full build",
                ),
                None => (job.info.ResultDataMaxSizeInBytes, "a build"),
            };
            let scratch_need = job.scratch_size(standing.is_some());
            let Some(scratch) =
                title_scratch(scratches[i as usize], &ordered_scratches, scratch_need)
            else {
                continue;
            };
            finalize_static_sig(&mut job, reuse_static);
            let placement = if cache_static_builds && job.static_sig.is_some() {
                placed_static_slab(dest)
            } else {
                placed(dest, need, job.top, what)
            };
            let Some(placement) = placement else { continue };
            job.placement = placement;
            job.scratch = Some(scratch);
            // Only a job that passed scratch and placement can be a prior writer.
            job.repeated_dest = dests.repeat(dest);
            if cache_static_builds && let Some(sig) = job.static_sig.as_deref() {
                if !job.repeated_dest && standing_static_is_reusable(dest, sig) {
                    job.deferred_key = true;
                } else {
                    key_content(&mut job);
                }
            }
            jobs.push(job);
        }
    }
    record(list, jobs, false);
}

/// Reject only this build, before changing any standing structure or instance array.
/// A refit promoted to a full build must pass this check again with the full size.
fn checked_title_scratch(gpu: u64, range: u64, need: u64) -> Option<(u64, u64)> {
    let why = if gpu == 0 {
        C_SCRATCH_NONE
    } else if !gpu.is_multiple_of(256) {
        C_SCRATCH_UNALIGNED
    } else if range < need {
        C_SCRATCH_SHORT
    } else {
        return Some((gpu, range));
    };
    C[why].fetch_add(1, Ordering::Relaxed);
    None
}

/// The scratch the title gave the build: its address `at` in the
/// title's scratch buffer (`rt_BuildBvhBatch_dup` hands each build of a batch the next range
/// of it, on 256 bytes, of the size its prebuild returned, the host's), as the host address
/// of the buffer's copy and the bytes to the next build's range in the same call (`sorted`,
/// the call's sorted scratch addresses) or to the buffer's end.
/// Refused, counted, when missing, unowned, misaligned or too short.
fn title_scratch(at: u64, sorted: &[u64], need: u64) -> Option<(u64, u64)> {
    if at == 0 {
        C[C_SCRATCH_NONE].fetch_add(1, Ordering::Relaxed);
        return None;
    }
    let Some(copy) = crate::shadow::find(at, 1).filter(|c| c.owned()) else {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                at = format_args!("{at:#x}"),
                "host ray tracing: a build's scratch is not in memory the card owns; refused"
            );
        });
        C[C_SCRATCH_NOT_OWNED].fetch_add(1, Ordering::Relaxed);
        return None;
    };
    let left = copy.left(at);
    let range = scratch_range(sorted, at, left);
    let (gpu, range) = checked_title_scratch(copy.gpu(at), range, need)?;
    COPIES.with(|c| c.borrow_mut().push((copy, at, range)));
    Some((gpu, range))
}

/// Decodes a single 16-byte post-build info header `[count, pad, ptr_lo, ptr_hi]` into
/// `(count_clamped, ptr)`, returning `None` when no post-build info is requested.
#[inline]
fn decode_post_asks_header(words: [u32; 4]) -> Option<(u64, u64)> {
    let n = words[0];
    let at = u64::from(words[2]) | (u64::from(words[3]) << 32);
    if n == 0 || at == 0 {
        None
    } else {
        Some((u64::from(n.min(16)), at))
    }
}

/// The compacted-size asks of the 80-byte build description at `d`: its post-build
/// descriptions (count at +0x30, pointer at +0x38; each D3D12's 16 bytes, the destination
/// then the info type). Single 16-byte SEH read with early-exit when empty (ported from
/// `skuza-oss/vodka` #1693, GPL-3.0-or-later).
fn post_asks(d: u64) -> Vec<u64> {
    let Some(hdr) = read::<[u32; 4]>(d + 0x30) else {
        return Vec::new();
    };
    let Some((n, at)) = decode_post_asks_header(hdr) else {
        return Vec::new();
    };
    let mut asks = Vec::with_capacity(n as usize);
    for p in 0..n {
        let Some(entry) = read::<[u32; 4]>(at + p * 16) else {
            continue;
        };
        let dest = u64::from(entry[0]) | (u64::from(entry[1]) << 32);
        let kind = entry[2];
        if dest == 0 {
            continue;
        }
        if kind == D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE.0 as u32 {
            C[C_POST_ASKED].fetch_add(1, Ordering::Relaxed);
            asks.push(dest);
            continue;
        }
        C[C_POST_OTHER_TYPE].fetch_add(1, Ordering::Relaxed);
        static SAID: Mutex<Vec<u32>> = Mutex::new(Vec::new());
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if !said.contains(&kind) {
            said.push(kind);
            tracing::warn!(
                kind,
                dest = format_args!("{dest:#x}"),
                "host ray tracing: the title asks for post-build information of a type other \
                 than the compacted size; not answered"
            );
        }
    }
    asks
}

/// In place of the DLL's `RehydrateRaytracingAccelerationStructureBatched2X(list, count, descs,
/// cpu)`: full builds from the descriptions' inputs. Diagnostics builds also count the opaque
/// bits of the dehydrated leaves against the geometries' flags ([`leaf_flags`]).
pub(crate) fn rehydrated(list: usize, count: u32, descs: *const u8, cpu: *const u64) {
    let Some(ready) = ready() else { return };
    C[C_CALL_REHYDRATES].fetch_add(1, Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = cpu;
    let mut jobs = Vec::new();
    // (the description's index, its address, its destination)
    let dests: Vec<(u64, u64, u64)> = (0..u64::from(count.min(4096)))
        .filter_map(|i| {
            let d = descs as u64 + i * 48;
            read::<u64>(d).filter(|&a| a != 0).map(|dest| (i, d, dest))
        })
        .collect();
    // A rehydrate where a structure stands: the title rehydrates a blob again while its
    // resource is loaded (or names one where its memory was not seen taken back).
    let over = map_read()
        .as_ref()
        .map_or(0, |m| dests.iter().filter(|e| m.contains_key(&e.2)).count());
    C[C_REHYDRATE_OVER].fetch_add(over as u64, Ordering::Relaxed);
    let compact_rehydrates = rehydrate_compact();
    let fast_trace = static_blas_fast_trace();
    let reuse_static = static_reuse_enabled();
    let mut accepted_dests = DestBatch::new(dests.len());
    for (i, d, dest) in dests {
        #[cfg(not(feature = "diagnostics"))]
        let _ = i;
        if let Some(mut job) = job(dest, d + 8) {
            // A rehydrate is always a full build. Reapply the static policy after
            // dropping PERFORM_UPDATE and before sizing with the final compaction flag.
            // When transparent rehydrate compaction is enabled, request `ALLOW_COMPACTION` for
            // static non-updatable BLASes >= 32 KiB so post-build compaction shrinks VRAM by ~33-35%.
            let base = effective_blas_flags(
                job.top,
                job.flags & !(PERFORM_UPDATE | ALLOW_COMPACTION),
                fast_trace,
            );
            let can_compact = compact_rehydrates && !job.top && (base & ALLOW_UPDATE) == 0;
            job.flags = if can_compact {
                base | ALLOW_COMPACTION
            } else {
                base
            };
            size_job(ready, &mut job);
            if can_compact && job.info.ResultDataMaxSizeInBytes < REHYDRATE_COMPACT_MIN_BYTES {
                job.flags = base;
                size_job(ready, &mut job);
            }
            finalize_static_sig(&mut job, reuse_static);
            #[cfg(feature = "diagnostics")]
            leaf_flags(&job, d, cpu as u64, i);
            // Its flags are final: a static one is keyed by what it is built from, for the
            // structures kept by content ([`BLAS_CACHE`]), unless a matching standing structure
            // already allows skipping this job in place.
            job.repeated_dest = accepted_dests.repeat(dest);
            let skip_prekey = !job.repeated_dest
                && job
                    .static_sig
                    .as_deref()
                    .is_some_and(|sig| standing_static_is_reusable(dest, sig));
            if skip_prekey {
                job.deferred_key = true;
            } else {
                key_content(&mut job);
            }
            jobs.push(job);
        }
    }
    record(list, jobs, true);
}

/// In place of the DLL's `CopyRaytracingAccelerationStructure(list, dest, source, mode)`: a
/// copy in the compacting mode (D3D12's, 1) of a source built with `ALLOW_COMPACTION` whose
/// compacted size is final after the producer has retired compacts to that size unless
/// [`keeps_whole`] applies. Any other copy is a clone, counted by why.
/// The copy is made at its destination, in its block (or a slab for an oversized BLAS), when
/// its size fits the range the title gave it ([`placed`]).
pub(crate) fn copied(list: usize, dest: u64, source: u64, mode: u32) {
    let Some(ready) = ready() else { return };
    const COMPACT: u32 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT.0 as u32;
    const CLONE: u32 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_CLONE.0 as u32;
    C[C_CALL_COPIES].fetch_add(1, Ordering::Relaxed);
    // All DXR copies need disjoint ranges. Do not evict a self-copy source.
    if dest == source {
        return;
    }
    if mode != COMPACT && mode != CLONE {
        C[C_COPY_OTHER_MODE].fetch_add(1, Ordering::Relaxed);
        static SAID: Mutex<Vec<u32>> = Mutex::new(Vec::new());
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if !said.contains(&mode) {
            said.push(mode);
            tracing::warn!(
                mode,
                "host ray tracing: a structure copy of a mode other than clone and compact; made as a clone"
            );
        }
    }
    // Size against a retained generation, then guarantee its execution order
    // under `MAP` and `COPY_ACCESS` before encoding either native copy.
    // Never hold `MAP` over the title's arena entries ([`placed`]).
    let sized = map_read()
        .as_ref()
        .and_then(|m| m.get(&source))
        .map(|versions| {
            let from = versions.latest().unwrap().clone();
            let access = COPY_ACCESS.lock().unwrap_or_else(|e| e.into_inner());
            let keep_whole = keeps_whole(from.updatable);
            let plan = copy_plan(
                versions,
                access.get(&source),
                from.size,
                mode == COMPACT && from.compactable,
                keep_whole,
                Structure::compacted_size,
            );
            if mode == COMPACT && plan.compact.is_none() {
                let why = if !from.compactable {
                    C_COMPACT_UNFLAGGED
                } else if keep_whole {
                    C_COMPACT_WHOLE
                } else {
                    C_COMPACT_UNREAD
                };
                C[why].fetch_add(1, Ordering::Relaxed);
            }
            (plan, from)
        });
    let Some((
        CopyPlan {
            compact,
            size,
            keep_query,
        },
        from,
    )) = sized
    else {
        C[C_COPY_WITHOUT].fetch_add(1, Ordering::Relaxed);
        discard(dest);
        return;
    };
    // At the destination, in its block (or a slab for an oversized BLAS), when it fits the range.
    let Some(placement) = placed(
        dest,
        size,
        from.top,
        if compact.is_some() {
            "a compaction copy"
        } else {
            "a copy"
        },
    ) else {
        return;
    };
    let (resource, gpu, span, lease) = match placement {
        Placement::Block { resource, span, .. } => (resource, dest, span, None),
        Placement::Slab => {
            let Some(lease) = Lease::take_in(size, false, compact.is_some()).map(Arc::new) else {
                discard(dest);
                return;
            };
            (lease.resource.clone(), lease.gpu, None, Some(lease))
        }
    };
    if !disjoint_copy(from.gpu, from.size, gpu, size) {
        return;
    }
    let previous = current(dest);
    // A copied TLAS and its later in-place builds must use the same pool
    // address, including when the first consumer was recorded before a refit.
    // For a stable BLAS (`keep_query`: no pending or replayable writer on `source`),
    // mark `shared` and zero-copy reuse the immutable positions `Range`; otherwise
    // copy into a private range so replays of `source` cannot mutate `dest`.
    let (range, need_copy) = if !from.top && keep_query {
        if let Some(f) = &from.range {
            f.shared.store(true, Ordering::Release);
            (Some(f.clone()), false)
        } else {
            (None, false)
        }
    } else {
        let r = from.range.as_ref().and_then(|f| {
            if from.top {
                instance_array(dest, f.len)
            } else {
                previous
                    .as_ref()
                    .filter(|s| !s.top)
                    .and_then(|s| s.range.clone())
                    .filter(|r| r.len >= f.len && !r.shared.load(Ordering::Acquire))
                    .or_else(|| allocate(f.len, f.triangles, false))
            }
        });
        (r, true)
    };
    if from.top && from.range.is_some() && range.is_none() {
        discard_previous(dest, previous.as_ref());
        return;
    }
    let done = crate::list::with_recording(list as crate::object::This, |l, state| {
        let Ok(l4) = l.list.cast::<ID3D12GraphicsCommandList4>() else {
            discard_previous_on(l, dest, previous.as_ref());
            return;
        };
        let (from_gpu, top, holds) = (from.gpu, from.top, from.holds.clone());
        let (from_build_flags, from_geom_sig) = (from.build_flags, from.geom_sig);
        // A compacted structure takes updates as its source did (D3D12 keeps in it what an
        // update needs while ALLOW_UPDATE is set, and an update's output needs its input's
        // bytes: the title updates it in place, in the range of the compacted size) and is not
        // compacted again. A clone keeps the flags, but only stable size queries.
        let (updatable, compactable, compacted, updated) = match compact {
            Some(_) => (from.updatable, false, None, None),
            None if keep_query => (
                from.updatable,
                from.compactable,
                from.compacted.clone(),
                from.updated.clone(),
            ),
            None => (from.updatable, from.compactable, None, None),
        };
        let from_resource = from.resource.clone();
        let from_range = from.range.clone();
        let mut recording = Recordings::default();
        let mut access = ListAccess::new(l.id());
        {
            let mut guard = map();
            let Some(m) = guard.as_mut() else { return };
            // Same VA, flags and size are insufficient after free/reuse. Keep
            // the source generation used for sizing, including all BLAS holds.
            if m.get(&dest).map(|s| s.build) != previous.as_ref().map(|s| s.build) {
                return;
            }
            let Some(src) = m.get(&source).filter(|s| s.build == from.build) else {
                C[C_COPY_WITHOUT].fetch_add(1, Ordering::Relaxed);
                drop(guard);
                discard_previous_on(l, dest, previous.as_ref());
                return;
            };
            if compact.is_some() && src.compacted_size() != compact {
                drop(guard);
                discard_previous_on(l, dest, previous.as_ref());
                return;
            }
            if !access.copy(source, src, dest) {
                C[C_COPY_WITHOUT].fetch_add(1, Ordering::Relaxed);
                return;
            }
            recording.prior.push(from.clone());
            recording.put(
                m,
                dest,
                access.list,
                Structure {
                    resource: resource.clone(),
                    gpu,
                    size,
                    lease,
                    span,
                    top,
                    updatable,
                    holds,
                    range: range.clone(),
                    ranges: from.ranges.clone(),
                    compactable,
                    compacted,
                    refitted: from.refitted,
                    updated,
                    indices: from.indices.clone(),
                    build_flags: from_build_flags,
                    geom_sig: from_geom_sig,
                    // The title's own copy, in memory it gave: not the cache's to share.
                    content: None,
                    static_sig: None,
                    needs_positions: from.needs_positions,
                },
            );
        }
        l.hold(Box::new(access));
        let how = if compact.is_some() {
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT
        } else {
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_CLONE
        };
        let copy_positions = need_copy && from_range.is_some() && range.is_some();
        let (pre_targets, pre_len) = pre_copy_uav_targets(
            &from_resource,
            &resource,
            copy_positions.then_some(&ready.copies._pool),
        );
        l.note_rt_write();
        l.mark_work();
        // SAFETY: an open list; both structures (and the pool if copying positions) live while
        // `recording` and the list hold them.
        unsafe {
            crate::host::uav_barriers_for(&l.list, pre_targets[..pre_len].iter().copied());
            l4.CopyRaytracingAccelerationStructure(gpu, from_gpu, how);
        }
        if copy_positions && let (Some(f), Some(r)) = (&from_range, &range) {
            let copies = &ready.copies;
            copies.copy.bind(l);
            let quads = (f.len / 16) as u32;
            let groups = quads.div_ceil(64).clamp(1, MOST_GROUPS);
            // SAFETY: an open list; the pool lives as long as the process, both ranges while
            // the list holds them.
            unsafe {
                let constants = [f.at as u32, r.at as u32, quads, groups * 64];
                l.list
                    .SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
                l.list.SetComputeRootUnorderedAccessView(1, copies.gpu);
                l.list.Dispatch(groups, 1, 1);
            }
            l.hold(Box::new([f.clone(), r.clone()]));
            state.host_compute_lost();
            POS[X_COPIED].fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: an open list; targeted UAV barriers on the written AS (and positions pool if copied).
        unsafe {
            if copy_positions {
                l4.ResourceBarrier(&[
                    uav_barrier_for(&resource),
                    uav_barrier_for(&ready.copies._pool),
                ]);
            } else {
                l4.ResourceBarrier(&[uav_barrier_for(&resource)]);
            }
        }
        recording.attach(l);
        if let Some(n) = compact {
            C[C_COMPACTED].fetch_add(1, Ordering::Relaxed);
            C[C_COMPACTED_FROM].fetch_add(from.size, Ordering::Relaxed);
            C[C_COMPACTED_TO].fetch_add(n, Ordering::Relaxed);
        }
        C[C_COPIES].fetch_add(1, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        if top {
            with(&TOPS, |m| {
                if let Some(d) = m.get(&source).cloned() {
                    m.insert(dest, d);
                }
            });
        } else {
            with(&MADE, |m| {
                let geometries = m
                    .get(&source)
                    .map(|f| f.geometries.clone())
                    .unwrap_or_default();
                m.insert(
                    dest,
                    Made {
                        how: format!("copied from {source:#x}"),
                        geometries,
                    },
                );
            });
        }
    });
    if done.is_none() {
        C[C_NO_LIST].fetch_add(1, Ordering::Relaxed);
    }
}

/// The host form of the D3D12 inputs at `inputs` (type, flags, count, layout, pointer) for a
/// structure at `dest`; `None` (the structure loses any host structure it had) when refused.
fn job(dest: u64, inputs: u64) -> Option<Job> {
    let refuse = |r: Refusal| -> Option<Job> {
        r.count();
        discard(dest);
        None
    };
    let Header {
        top,
        flags,
        count,
        descs: at,
    } = match header(inputs) {
        Ok(h) => h,
        Err(r) => return refuse(r),
    };
    let mut job = Job {
        dest,
        repeated_dest: false,
        top,
        flags,
        count,
        geometries: Vec::new(),
        decodes: Vec::new(),
        packed: Vec::new(),
        kept: None,
        positions: Vec::new(),
        transforms: Vec::new(),
        instances: None,
        array: None,
        info: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default(),
        placement: Placement::Slab,
        scratch: None,
        posts: Vec::new(),
        geom_sig: 0,
        inputs: (0, 0),
        content: None,
        deferred_key: false,
        static_sig: None,
        alias: None,
        #[cfg(feature = "diagnostics")]
        described: Vec::new(),
        #[cfg(feature = "diagnostics")]
        sources: Vec::new(),
    };
    if count == 0 {
        return Some(job);
    }
    if top {
        // 64-byte instance descriptions in title memory.
        let len = u64::from(count) * 64;
        let Some(copy) = crate::shadow::find(at, len).filter(|c| c.left(at) >= len) else {
            return refuse(Refusal::NoCopy);
        };
        let gpu = copy.gpu(at);
        if gpu % 4 != 0 {
            return refuse(Refusal::Alignment);
        }
        job.instances = Some((gpu, (gpu & 15) as u32));
        #[cfg(feature = "diagnostics")]
        {
            let mut d = vec![[0u32; 16]; count.min(1 << 16) as usize];
            // SAFETY: plain data of that many bytes.
            let bytes = unsafe {
                std::slice::from_raw_parts_mut(d.as_mut_ptr().cast::<u8>(), d.len() * 64)
            };
            // Title memory holds the descriptions as the CPU wrote them, which is
            // what the build reads, also when the ring member is a buffer the GPU
            // owns (its shader writes come after the build): not a stale read.
            if crate::host::read_title(at as *const u8, bytes) {
                job.described = d;
            }
        }
        COPIES.with(|c| c.borrow_mut().push((copy, at, len)));
        return Some(job);
    }
    let mut copies = Vec::new();
    let geom_cap = count.min(MOST_GEOMETRIES) as usize;
    let mut static_geoms = (static_reuse_enabled() && (flags & ALLOW_UPDATE) == 0)
        .then(|| Vec::with_capacity(geom_cap));
    for i in 0..u64::from(count.min(MOST_GEOMETRIES)) {
        match geometry(at + i * 56, &mut copies, static_geoms.is_some()) {
            Ok((g, decode, positions, transform, static_geom, seen)) => {
                if let Some((source, triangles, swap, ib_bytes, packed)) = decode {
                    if let Some(span) = packed {
                        job.packed.push((job.geometries.len(), span));
                    }
                    job.decodes
                        .push((job.geometries.len(), source, triangles, swap, ib_bytes));
                }
                if let Some((source, stride)) = positions {
                    // SAFETY: triangle descriptions (`geometry` makes only those).
                    let vertices = unsafe { g.Anonymous.Triangles.VertexCount };
                    job.positions
                        .push((job.geometries.len(), source, vertices, stride));
                }
                if let Some((at, bytes)) = transform {
                    job.transforms.push((job.geometries.len(), at, bytes));
                }
                if let Some(vec) = &mut static_geoms {
                    match static_geom {
                        Some(gs) => vec.push(gs),
                        None => static_geoms = None,
                    }
                }
                job.geometries.push(g);
                #[cfg(feature = "diagnostics")]
                job.sources.push(seen);
                #[cfg(not(feature = "diagnostics"))]
                let () = seen;
            }
            Err(r) => return refuse(r),
        }
    }
    job.static_sig = static_geoms
        .and_then(|geoms| StaticPieceSig::new(flags & !PERFORM_UPDATE, geoms))
        .map(Arc::new);
    job.inputs = COPIES.with(|c| {
        let mut c = c.borrow_mut();
        let from = c.len();
        c.extend(copies);
        (from, c.len())
    });
    Some(job)
}

/// The host's sizes of `job` built in full (an update's scratch beside them), into
/// [`Job::info`]: the prebuild of the inputs the build will take, with the addresses the
/// build sets later (transforms, decoded indices and positions, the instances) present.
fn size_job(ready: &Ready, job: &mut Job) {
    let stand_in = ready.empty_gpu;
    let needs_patch =
        !job.transforms.is_empty() || !job.decodes.is_empty() || !job.positions.is_empty();
    let patched;
    let geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC] = if needs_patch {
        let mut g = job.geometries.clone();
        for idx in job.transforms.iter().map(|t| t.0) {
            g[idx].Anonymous.Triangles.Transform3x4 = stand_in;
        }
        for idx in job.decodes.iter().map(|d| d.0) {
            g[idx].Anonymous.Triangles.IndexBuffer = stand_in;
        }
        for idx in job.positions.iter().map(|p| p.0) {
            g[idx].Anonymous.Triangles.VertexBuffer.StartAddress = stand_in;
        }
        patched = g;
        &patched
    } else {
        &job.geometries
    };
    job.geom_sig = geom_signature(job.top, job.count, geometries);
    let instances = if job.top && job.count > 0 {
        stand_in
    } else {
        0
    };
    let inputs = host_inputs(
        job.top,
        job.flags & !PERFORM_UPDATE,
        job.count,
        geometries,
        instances,
    );
    // SAFETY: inputs whose descriptions live through the call; D3D12 reads no address.
    unsafe {
        ready
            .device
            .GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut job.info)
    };
}

thread_local! {
    /// Host copies the jobs being made read, with the title range: brought up to date on the
    /// list the jobs are recorded on.
    static COPIES: std::cell::RefCell<Vec<(Arc<crate::shadow::Shadow>, u64, u64)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The component bytes of a vertex format the host builds from (tier 1.1), `None` for
/// others.
fn component(format: u32) -> Option<u64> {
    match format {
        6 | 16 | 24 => Some(4),
        10 | 34 | 13 | 37 | 11 | 35 => Some(2),
        28 | 31 | 49 | 51 => Some(1),
        _ => None,
    }
}

/// The bytes of one vertex of a format [`component`] takes.
fn vertex_bytes(format: u32) -> u64 {
    match format {
        6 => 12,
        16 | 10 | 13 | 11 => 8,
        34 | 37 | 35 | 24 | 28 | 31 => 4,
        _ => 2,
    }
}

/// What [`geometry`] says of the title's side of a geometry: its [`Source`] in diagnostics
/// builds, nothing in others.
#[cfg(feature = "diagnostics")]
type Seen = Source;
#[cfg(not(feature = "diagnostics"))]
type Seen = ();

/// Geometries of one bottom level the host builds and sizes at most (the rest of a longer
/// list are not built).
const MOST_GEOMETRIES: u32 = 1 << 16;

/// The 24-byte D3D12 inputs at `at` (type, flags, count, layout, pointer) as the host takes
/// them: the level, the D3D12 build flags (the title's bits above them dropped), the count, the
/// title address of the instance or geometry descriptions. A layout other than an array is
/// refused (with descriptions to read).
struct Header {
    top: bool,
    flags: u32,
    count: u32,
    descs: u64,
}

/// What the top level's builds prefer, consistently in `header()` (prebuild, sizing, and
/// build).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TopLevel {
    /// The title's own flags.
    Title,
    /// `PREFER_FAST_BUILD`: it is built anew every frame.
    FastBuild,
    /// `PREFER_FAST_TRACE`, the default: every ray of the frame goes through it. After
    /// ByBogdy/victory-bogdy V2.4 and skuza-oss/vodka (GPL-3.0-or-later), where it is the default.
    FastTrace,
}

/// `REVIVE_RT_TLAS_FAST_BUILD`: unset or `trace` the fast trace (as VODKA and
/// ByBogdy/victory-bogdy V2.4 build it), `1` or `build` the fast build, `0` the title's
/// flags; another word is the default. Build preferences change how the structure is laid
/// out: a ray finds the same closest hit, but which of equally distant hits, or which hit a
/// search that stops at the first one, is taken can differ, as with any build preference
/// (the fast build before too; no D3D12 structure is walked as the console's is).
fn parse_top_level(value: Option<&str>) -> TopLevel {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false" | "no") => TopLevel::Title,
        Some("1" | "build" | "on" | "true" | "yes") => TopLevel::FastBuild,
        _ => TopLevel::FastTrace,
    }
}

fn top_level() -> TopLevel {
    static PREFERS: OnceLock<TopLevel> = OnceLock::new();
    *PREFERS.get_or_init(|| {
        let prefers = parse_top_level(std::env::var("REVIVE_RT_TLAS_FAST_BUILD").ok().as_deref());
        tracing::info!(
            ?prefers,
            "ray tracing: the top level's builds (REVIVE_RT_TLAS_FAST_BUILD=trace (default)|1|0)"
        );
        prefers
    })
}

/// Pure policy resolver for [`static_blas_fast_trace`]: defaults to `true` on NVIDIA GPUs
/// only and `false` on AMD/Intel, with explicit `0`/`1` (`true`/`false`/`on`/`off`) override.
#[inline]
fn resolve_static_blas_fast_trace(is_nvidia: bool, override_env: Option<&str>) -> bool {
    match override_env.map(str::trim) {
        Some(v)
            if v.eq_ignore_ascii_case("1")
                || v.eq_ignore_ascii_case("true")
                || v.eq_ignore_ascii_case("on")
                || v.eq_ignore_ascii_case("yes") =>
        {
            true
        }
        Some(v)
            if v.eq_ignore_ascii_case("0")
                || v.eq_ignore_ascii_case("false")
                || v.eq_ignore_ascii_case("off")
                || v.eq_ignore_ascii_case("no") =>
        {
            false
        }
        _ => is_nvidia,
    }
}

/// Static and rehydrated BLASes amortize the build over many traces (ported
/// from `larpcity/larp` #5498, GPL-3.0-or-later). Defaults to `true` on NVIDIA GPUs
/// only and `false` on AMD/Intel (including RDNA 4, where streaming builds stay
/// lighter without `PREFER_FAST_TRACE`). Keep prebuild and build in sync.
fn static_blas_fast_trace() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let env = std::env::var("REVIVE_RT_FAST_TRACE").ok();
        let on = resolve_static_blas_fast_trace(vx_shader::emit::host_nvidia(), env.as_deref());
        tracing::info!(
            on,
            nvidia = vx_shader::emit::host_nvidia(),
            "ray tracing: static BLAS PREFER_FAST_TRACE (auto on NVIDIA only; REVIVE_RT_FAST_TRACE=0|1 overrides)"
        );
        on
    })
}

/// Explicit fast-build requests take precedence over the static trace preference.
/// The opt-out retains the previous behavior of stripping static fast-trace hints.
fn effective_blas_flags(top: bool, flags: u32, fast_trace: bool) -> u32 {
    let mut f = flags & 0x3F;
    if !top && (f & (ALLOW_UPDATE | PERFORM_UPDATE)) == 0 {
        if fast_trace && f & PREFER_FAST_BUILD == 0 {
            f |= PREFER_FAST_TRACE;
        } else {
            f &= !PREFER_FAST_TRACE;
        }
    }
    f
}

/// Parses the 6 raw dwords (24 bytes) of a D3D12 acceleration structure inputs header.
#[inline]
fn parse_header_words(
    w: [u32; 6],
    fast_trace: bool,
    top_level: TopLevel,
) -> Result<Header, Refusal> {
    let (kind, raw_flags, count, layout) = (w[0], w[1], w[2], w[3]);
    let descs = u64::from(w[4]) | (u64::from(w[5]) << 32);
    if count > 0 && layout != 0 {
        return Err(Refusal::Layout);
    }
    let top = kind == 0;
    let mut flags = effective_blas_flags(top, raw_flags, fast_trace);
    if top && top_level != TopLevel::Title {
        // Per-frame TLAS is rebuilt from scratch every frame: `PREFER_FAST_TRACE` (the
        // default) spends build time for cheaper rays, `PREFER_FAST_BUILD` (0x08) the other
        // way; one choice for prebuild and build keeps their sizes matched.
        let prefer = if top_level == TopLevel::FastTrace {
            PREFER_FAST_TRACE
        } else {
            PREFER_FAST_BUILD
        };
        flags =
            (flags & !(PREFER_FAST_TRACE | PREFER_FAST_BUILD | ALLOW_COMPACTION | 0x10)) | prefer;
    }
    Ok(Header {
        top,
        flags,
        count,
        descs,
    })
}

fn header(at: u64) -> Result<Header, Refusal> {
    let words = read::<[u32; 6]>(at).ok_or(Refusal::Unreadable)?;
    parse_header_words(words, static_blas_fast_trace(), top_level())
}

/// A geometry description as the host builds it, from its 56 bytes alone ([`describe`]), and
/// the title's side of it that the build reads buffers by.
struct Described {
    desc: D3D12_RAYTRACING_GEOMETRY_DESC,
    /// The title's index and vertex formats, the description's transform field (an address, or
    /// at a prebuild a marker: 0 none, else one), index and vertex counts, index and vertex
    /// buffers (title addresses), stride (the low 15 bits), corner swap (stride bit 15).
    index_format: u32,
    vertex_format: u32,
    transform: u64,
    indices: u32,
    vertices: u32,
    ib: u64,
    vb: u64,
    stride: u64,
    swap: bool,
}

/// Parses the 14 raw dwords (56 bytes) of a geometry description into [`Described`].
#[inline]
fn parse_describe_words(w: [u32; 14], stand_in: u64) -> Result<Described, Refusal> {
    if w[0] != 0 {
        return Err(Refusal::Procedural);
    }
    let flags = w[1];
    let transform = u64::from(w[2]) | (u64::from(w[3]) << 32);
    let (index_format, vertex_format) = (w[4], w[5]);
    let (indices, vertices) = (w[6], w[7]);
    let ib = u64::from(w[8]) | (u64::from(w[9]) << 32);
    let vb = u64::from(w[10]) | (u64::from(w[11]) << 32);
    let stride_word = u64::from(w[12]) | (u64::from(w[13]) << 32);
    // The console's stride is the low 15 bits; bit 15 swaps corners 0 and 2 of a packed
    // index buffer's triangles.
    let stride = stride_word & 0x7FFF;
    let swap = stride_word & 0x8000 != 0;
    let comp = component(vertex_format).ok_or(Refusal::VertexFormat)?;
    if vertices > 0 && stride % comp != 0 {
        return Err(Refusal::Alignment);
    }
    // What the build reads: the decoded positions of format 16, else the title's vertices.
    let (vertex_host, stride_host) = if vertex_format == 16 {
        (DXGI_FORMAT_R32G32B32_FLOAT, 12)
    } else {
        (DXGI_FORMAT(vertex_format as i32), stride)
    };
    let (index_host, count_host) = match index_format {
        0 => (DXGI_FORMAT_UNKNOWN, indices),
        57 | 42 => (DXGI_FORMAT(index_format as i32), indices),
        53 => (DXGI_FORMAT_R16_UINT, indices / 3 * 3),
        _ => return Err(Refusal::IndexFormat),
    };
    let present = |yes: bool| if yes { stand_in } else { 0 };
    let desc = D3D12_RAYTRACING_GEOMETRY_DESC {
        Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
        Flags: D3D12_RAYTRACING_GEOMETRY_FLAGS(flags as i32 & 3),
        Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
            Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                Transform3x4: present(transform != 0),
                IndexFormat: index_host,
                VertexFormat: vertex_host,
                IndexCount: count_host,
                VertexCount: vertices,
                IndexBuffer: present(index_format != 0),
                VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                    StartAddress: present(vertices > 0),
                    StrideInBytes: stride_host,
                },
            },
        },
    };
    Ok(Described {
        desc,
        index_format,
        vertex_format,
        transform,
        indices,
        vertices,
        ib,
        vb,
        stride,
        swap,
    })
}

/// The geometry description (56 bytes: type, flags, transform, index format, vertex format,
/// index count, vertex count, index buffer, vertex buffer, stride) at `g` in host form, reading
/// no buffer: what the build takes ([`geometry`] sets its addresses) and the prebuild sizes
/// ([`prebuild`]), so that the title is told the sizes of what the host builds.
fn describe(g: u64, stand_in: u64) -> Result<Described, Refusal> {
    let words = read::<[u32; 14]>(g).ok_or(Refusal::Unreadable)?;
    parse_describe_words(words, stand_in)
}

/// D3D12 inputs of a structure: `count` instances at `instances` for a top level, `geometries`
/// for a bottom level. The prebuild and the build make theirs here.
fn host_inputs(
    top: bool,
    flags: u32,
    count: u32,
    geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC],
    instances: u64,
) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: if top {
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL
        } else {
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL
        },
        Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(flags as i32),
        NumDescs: if top { count } else { geometries.len() as u32 },
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: if top {
            D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                InstanceDescs: instances,
            }
        } else {
            D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                pGeometryDescs: geometries.as_ptr(),
            }
        },
    }
}

/// In place of the DLL's `GetRaytracingAccelerationStructurePrebuildInfo(inputs, stream,
/// info)`: the sizes (result, scratch, update scratch) the title is told for a structure of the
/// 24-byte D3D12 inputs at `inputs` (descriptions as the build's, [`header`] and [`describe`]),
/// the host device's prebuild of them; 0 for inputs the layer does not build by their
/// description (counted by why), which the title takes as no structure. `None` without host
/// ray tracing ([`ready`]): the console library answers ([`crate::bvh`]). The stream
/// description (the console's, of a dehydrated structure) is null at every call the title
/// makes; one that is not is said once, counted and not read.
pub(crate) fn prebuild(inputs: u64, stream: u64) -> Option<[u64; 3]> {
    let Some(ready) = ready() else {
        C[C_PREBUILD_CONSOLE].fetch_add(1, Ordering::Relaxed);
        return None;
    };
    if stream != 0 {
        C[C_PREBUILD_STREAM].fetch_add(1, Ordering::Relaxed);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                stream = format_args!("{stream:#x}"),
                "host ray tracing: a prebuild with a stream description; answered with the host's sizes of its \
                 inputs, the description not read"
            );
        });
    }
    let stand_in = ready.empty_gpu;
    let sized = header(inputs).and_then(|h| {
        let mut geometries = Vec::new();
        if !h.top {
            for i in 0..u64::from(h.count.min(MOST_GEOMETRIES)) {
                geometries.push(describe(h.descs + i * 56, stand_in)?.desc);
            }
        }
        let instances = if h.top && h.count > 0 { stand_in } else { 0 };
        let inputs = host_inputs(h.top, h.flags, h.count, &geometries, instances);
        let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        // SAFETY: inputs whose descriptions live through the call; D3D12 reads no address.
        unsafe {
            ready
                .device
                .GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut info)
        };
        Ok((h.top, h.top.then_some(h.count), info))
    });
    match sized {
        Ok((top, top_count, info)) => {
            C[if top {
                C_PREBUILD_TOP
            } else {
                C_PREBUILD_BOTTOM
            }]
            .fetch_add(1, Ordering::Relaxed);
            if let Some(count) = top_count.filter(|_| info.ResultDataMaxSizeInBytes > 0) {
                let mut asked = top_asks();
                let most = asked.entry(info.ResultDataMaxSizeInBytes).or_insert(0);
                *most = (*most).max(count);
            }
            // A scratch of 0 is the title's word for no structure as much as a result of 0;
            // D3D12 may need none for a structure it builds: the title is told 256 bytes (the
            // scratch's alignment) for it.
            let result = info.ResultDataMaxSizeInBytes;
            let scratch = if result > 0 {
                info.ScratchDataSizeInBytes.max(256)
            } else {
                info.ScratchDataSizeInBytes
            };
            Some([result, scratch, info.UpdateScratchDataSizeInBytes])
        }
        Err(r) => {
            r.zero();
            Some([0; 3])
        }
    }
}

/// A geometry description (56 bytes) at `g` in host form ([`describe`], with the build's
/// addresses), the packed index buffer to decode for it: (host address and bias, triangles,
/// corner swap), the quantised positions to decode for it: (host address and bias of the
/// header, stride), its transform (title address, the 48 bytes there now; the description's
/// `Transform3x4` is set by [`place_transforms`]), and its title side.
#[allow(clippy::type_complexity)]
fn geometry(
    g: u64,
    copies: &mut Vec<(Arc<crate::shadow::Shadow>, u64, u64)>,
    want_static_sig: bool,
) -> Result<
    (
        D3D12_RAYTRACING_GEOMETRY_DESC,
        Option<((u64, u64), u32, bool, u32, Option<packed_cache::Span>)>,
        Option<((u64, u64), u32)>,
        Option<(u64, [u32; 12])>,
        Option<StaticGeomSig>,
        Seen,
    ),
    Refusal,
> {
    let Described {
        mut desc,
        index_format,
        vertex_format,
        transform,
        indices,
        vertices,
        ib,
        vb,
        stride,
        swap,
    } = describe(g, 0)?;
    let comp = component(vertex_format).ok_or(Refusal::VertexFormat)?;
    let mut copy_of = |at: u64, len: u64| -> Result<u64, Refusal> {
        let c = crate::shadow::find(at, len).ok_or(Refusal::NoCopy)?;
        if c.left(at) < len {
            return Err(Refusal::NoCopy);
        }
        let gpu = c.gpu(at);
        copies.push((c, at, len));
        Ok(gpu)
    };
    // The title's bytes now: it wrote them before the call and does not again while the
    // record is in use ([`Job::transforms`]).
    let transform_bytes = if transform != 0 {
        Some((
            transform,
            read::<[u32; 12]>(transform).ok_or(Refusal::Unreadable)?,
        ))
    } else {
        None
    };
    // Vertex format 16, the console's quantised position ([`POSITIONS`]): its header, before
    // the vertex buffer, is read with the vertices from the same host copy.
    let quantised = vertex_format == 16;
    let mut positions = None;
    let mut vb_token = None;
    let mut sig_ok = want_static_sig;
    let vertex_gpu = if vertices > 0 {
        let len = u64::from(vertices - 1) * stride + vertex_bytes(vertex_format);
        let (gpu, read_at, read_len) = if quantised {
            let header = vb.checked_sub(HEADER).ok_or(Refusal::Header)?;
            // Readable title memory: a page that is not reads as zeros in a
            // copy. A piece's address is not memory: its system copy is
            // read (`crate::pieces`), and a header outside the vertex
            // buffer's piece is counted.
            crate::pieces::header(header, vb);
            read::<[u32; 8]>(crate::pieces::readable(
                header,
                HEADER,
                crate::pieces::Reader::Header,
            ))
            .ok_or(Refusal::Header)?;
            (
                copy_of(header, HEADER + len)? + HEADER,
                header,
                HEADER + len,
            )
        } else {
            (copy_of(vb, len)?, vb, len)
        };
        if gpu % comp != 0 {
            return Err(Refusal::Alignment);
        }
        if sig_ok {
            vb_token = crate::pieces::immutable_token(read_at, read_len);
            sig_ok = vb_token.is_some();
        }
        if quantised {
            let header = gpu - HEADER;
            // (the decoded buffer's address is set when it is made)
            positions = Some(((header & !15, header & 15), stride as u32));
            0
        } else {
            gpu
        }
    } else {
        0
    };
    let mut ib_token = None;
    let mut ib_bytes_sig = 0u32;
    let (index_gpu, decode) = match index_format {
        0 => (0, None),
        57 | 42 => {
            let size = if index_format == 57 { 2 } else { 4 };
            let ib_len = u64::from(indices) * size;
            let gpu = copy_of(ib, ib_len)?;
            if gpu % size != 0 {
                return Err(Refusal::Alignment);
            }
            if sig_ok {
                ib_token = crate::pieces::immutable_token(ib, ib_len);
                sig_ok = ib_token.is_some();
            }
            (gpu, None)
        }
        // 53 ([`describe`] takes no other)
        _ => {
            let (len, read_len, packed) = packed_cache::span(ib);
            if len == 0 {
                return Err(Refusal::Unreadable);
            }
            let ib_bytes = u32::try_from(len)
                .ok()
                .filter(|&n| n <= u32::MAX - 16)
                .ok_or(Refusal::Unreadable)?;
            let gpu = copy_of(ib, read_len)?;
            if gpu % 4 != 0 {
                return Err(Refusal::Alignment);
            }
            if sig_ok {
                ib_token = packed
                    .map(|p| p.token)
                    .or_else(|| crate::pieces::immutable_token(ib, read_len));
                sig_ok = ib_token.is_some();
                ib_bytes_sig = ib_bytes;
            }
            // (the decoded buffer's address is set when it is made)
            (
                0,
                Some(((gpu & !15, gpu & 15), indices / 3, swap, ib_bytes, packed)),
            )
        }
    };
    let static_geom = sig_ok.then(|| StaticGeomSig {
        geom_flags: desc.Flags.0 as u32,
        vertex_format,
        vertex_count: vertices,
        vertex_stride: stride,
        vb_token,
        index_format,
        index_count: indices,
        swap,
        ib_bytes: ib_bytes_sig,
        ib_token,
        transform: transform_bytes.map(|(_, words)| words),
    });
    // SAFETY: triangle descriptions (`describe` makes only those).
    unsafe {
        let t = &mut desc.Anonymous.Triangles;
        t.Transform3x4 = 0;
        t.IndexBuffer = index_gpu;
        t.VertexBuffer.StartAddress = vertex_gpu;
    }
    #[cfg(feature = "diagnostics")]
    let seen = Source {
        vertices_at: vb,
        indices_at: ib,
        transform_at: transform,
        stride,
        vertex_format,
        index_format,
        swap,
        vertices,
        indices,
    };
    #[cfg(not(feature = "diagnostics"))]
    let seen = ();
    Ok((desc, decode, positions, transform_bytes, static_geom, seen))
}

/// Puts the jobs' transforms ([`Job::transforms`]) in `l`'s upload memory, 48 bytes each (on
/// 16 bytes, as D3D12 asks), and points their geometries' `Transform3x4` there. Without
/// upload memory the jobs that have transforms are taken out (counted: no buffer) and their
/// structures lose any host structure. In diagnostics builds the title's bytes are read again when the list is submitted, where the mirror read
/// them before, and compared ([`transforms_checked`]).
fn place_transforms(l: &HostList, jobs: &mut Vec<Job>) {
    let n: usize = jobs.iter().map(|j| j.transforms.len()).sum();
    if n == 0 {
        return;
    }
    let Some((gpu, data)) = l.scratch(48 * n as u64) else {
        C[C_NO_MEMORY].fetch_add(1, Ordering::Relaxed);
        jobs.retain(|j| {
            if j.transforms.is_empty() {
                return true;
            }
            discard_on(l, j.dest);
            false
        });
        return;
    };
    let mut at = 0u64;
    for job in jobs.iter_mut() {
        for &(g, _, bytes) in &job.transforms {
            // SAFETY: `data` maps `48 * n` bytes of upload memory the list holds until it is
            // reset; `at` stays below that.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    bytes.as_ptr().cast::<u8>(),
                    data.add(at as usize),
                    48,
                )
            };
            job.geometries[g].Anonymous.Triangles.Transform3x4 = gpu + at;
            at += 48;
        }
    }
    C[C_TRANSFORMS].fetch_add(n as u64, Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    {
        let kept: Vec<(u64, [u32; 12])> = jobs
            .iter()
            .flat_map(|j| j.transforms.iter().map(|&(_, at, bytes)| (at, bytes)))
            .collect();
        l.defer_host(move || transforms_checked(&kept));
    }
}

/// The transforms' check (diagnostics builds), at the
/// submission of the list a call's builds were recorded on: the title's 48 bytes at each
/// transform's address against those read at the call ([`TRANSFORM_CHECK`]).
#[cfg(feature = "diagnostics")]
fn transforms_checked(kept: &[(u64, [u32; 12])]) {
    for &(at, bytes) in kept {
        let mut now = [0u32; 12];
        // SAFETY: plain data of 48 bytes.
        let to = unsafe { std::slice::from_raw_parts_mut(now.as_mut_ptr().cast::<u8>(), 48) };
        let i = if !crate::host::read_title(at as *const u8, to) {
            T_UNREADABLE
        } else if now != bytes {
            static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::warn!(
                    at = format_args!("{at:#x}"),
                    "host ray tracing: a geometry transform changed in title memory between the title's build call and \
                     the submission of its list, the build used the bytes at the call (the first 8 are said)"
                );
            }
            T_CHANGED
        } else {
            T_SAME
        };
        TRANSFORM_CHECK[i].fetch_add(1, Ordering::Relaxed);
    }
}

/// The transforms' check since the last report: the same at the submission, changed, not
/// readable.
#[cfg(feature = "diagnostics")]
static TRANSFORM_CHECK: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
#[cfg(feature = "diagnostics")]
const T_SAME: usize = 0;
#[cfg(feature = "diagnostics")]
const T_CHANGED: usize = 1;
#[cfg(feature = "diagnostics")]
const T_UNREADABLE: usize = 2;

/// Records `jobs` on the host list of the title's list `list`: the decodes and instance
/// passes, then the builds and the compacted sizes.
fn record(list: usize, jobs: Vec<Job>, rehydrate: bool) {
    let copies = COPIES.with(|c| std::mem::take(&mut *c.borrow_mut()));
    if jobs.is_empty() {
        return;
    }
    crate::cardzones::rt_batch(jobs.len());
    let Some(ready) = made() else { return };
    let done = crate::list::with_recording(list as crate::object::This, |l, state| {
        for (copy, at, len) in &copies {
            copy.refresh(l, *at, *len, Ask::sized(Who::RtRange, *len));
        }
        let passes = record_jobs(ready, l, jobs, rehydrate, &copies);
        if passes {
            // Our passes set the compute root signature and pipeline.
            state.host_compute_lost();
        }
    });
    if done.is_none() {
        C[C_NO_LIST].fetch_add(1, Ordering::Relaxed);
    }
}

/// Takes the next entry for a job index from an index-sorted table list.
#[inline]
fn next_indexed<'a, T>(items: &'a [(usize, T)], cursor: &mut usize, index: usize) -> Option<&'a T> {
    while items.get(*cursor).is_some_and(|(at, _)| *at < index) {
        *cursor += 1;
    }
    let (at, item) = items.get(*cursor)?;
    if *at != index {
        return None;
    }
    *cursor += 1;
    Some(item)
}

#[cfg(test)]
mod indexed_table_tests {
    use super::next_indexed;

    #[test]
    fn sorted_cursor_matches_linear_lookup_for_sparse_indices() {
        let tables = [(1usize, 10usize), (4, 40), (7, 70)];
        let mut cursor = 0;

        for index in 0..9 {
            let expected = tables
                .iter()
                .find(|(at, _)| *at == index)
                .map(|(_, value)| value);
            assert_eq!(next_indexed(&tables, &mut cursor, index), expected);
        }
        assert_eq!(cursor, tables.len());
    }

    #[test]
    #[ignore = "microbenchmark; run in release mode with --ignored --nocapture"]
    fn benchmark_sorted_table_cursor() {
        use std::{hint::black_box, time::Instant};

        for (jobs, rounds) in [(64usize, 1_000usize), (256, 250), (1_024, 50), (4_096, 5)] {
            // Half the jobs have a table, matching a sparse set of top-level builds.
            let tables: Vec<(usize, usize)> =
                (0..jobs).step_by(2).map(|index| (index, index)).collect();

            let begin = Instant::now();
            for _ in 0..rounds {
                for job in 0..jobs {
                    black_box(
                        tables
                            .iter()
                            .find(|(at, _)| *at == job)
                            .map(|(_, value)| value),
                    );
                }
            }
            let linear = begin.elapsed();

            let begin = Instant::now();
            for _ in 0..rounds {
                let mut cursor = 0;
                for job in 0..jobs {
                    black_box(next_indexed(&tables, &mut cursor, job));
                }
            }
            let sorted = begin.elapsed();

            println!(
                "rt_table_lookup jobs={jobs} tables={} rounds={rounds} linear_find={:.2} ms sorted_cursor={:.2} ms speedup={:.2}x",
                tables.len(),
                linear.as_secs_f64() * 1_000.0,
                sorted.as_secs_f64() * 1_000.0,
                linear.as_secs_f64() / sorted.as_secs_f64().max(1e-9),
            );
        }
    }
}

/// Tracks active build ranges in a single `BuildRaytracingAccelerationStructure` batch:
/// disjoint same-level builds execute in parallel with zero barriers, while level switches
/// (BLAS <-> TLAS) or overlapping result/scratch VA ranges require an inter-build UAV barrier
/// (ported from `skuza-oss/vodka`, GPL-3.0-or-later).
#[derive(Default)]
pub(crate) struct BuildBatch {
    top: Option<bool>,
    results: BTreeMap<u64, u64>,
    scratch: BTreeMap<u64, u64>,
}

impl BuildBatch {
    /// Adds a build and returns `true` when a UAV barrier must precede it.
    fn push(
        &mut self,
        top: bool,
        dest: u64,
        result_size: u64,
        scratch: u64,
        scratch_size: u64,
    ) -> bool {
        self.push_with(top, dest, result_size, scratch, scratch_size, || false)
    }

    /// [`BuildBatch::push`], but a build that meets the earlier ones in its scratch alone may
    /// be given other scratch: `redirect` says whether it was, and nothing precedes it then
    /// (`crate::rt_nvidia`).
    pub(crate) fn push_with(
        &mut self,
        top: bool,
        dest: u64,
        result_size: u64,
        scratch: u64,
        scratch_size: u64,
        redirect: impl FnOnce() -> bool,
    ) -> bool {
        let dest_end = dest.saturating_add(result_size.max(1));
        let scratch_end = scratch.saturating_add(scratch_size.max(1));
        let overlaps = |ranges: &BTreeMap<u64, u64>, at: u64, end: u64| {
            ranges
                .range(..end)
                .next_back()
                .is_some_and(|(_, &last_end)| at < last_end)
        };
        let dependency = self.top.is_some_and(|old| old != top)
            || overlaps(&self.results, dest, dest_end)
            || overlaps(&self.results, scratch, scratch_end)
            || overlaps(&self.scratch, dest, dest_end);
        let conflict = !dependency && overlaps(&self.scratch, scratch, scratch_end);
        if conflict && redirect() {
            self.results.insert(dest, dest_end);
            return false;
        }
        let barrier = dependency || conflict;
        if barrier {
            self.results.clear();
            self.scratch.clear();
        }
        self.top = Some(top);
        self.results.insert(dest, dest_end);
        self.scratch.insert(scratch, scratch_end);
        barrier
    }
}

/// Key for within-batch `DECODE` deduplication (ported from `skuza-oss/vodka`, GPL-3.0-or-later).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct DecodeKey {
    source: u64,
    bias: u64,
    triangles: u32,
    swap: bool,
    vertex_count: u32,
    ib_bytes: u32,
}

/// Key for within-batch `POSITIONS` deduplication.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct PositionsKey {
    source: u64,
    bias: u64,
    vertices: u32,
    stride: u32,
}

/// One output offset per input, in descriptor order. Only the first use dispatches.
/// All producers read the same snapshot between the prior-work barrier and the
/// consumer transitions. Never carry a GPU address key over to another call.
#[derive(Default)]
struct DecodeLayout {
    bytes: u64,
    slots: smallvec::SmallVec<[(u64, bool); 8]>,
}

fn decode_layout<K: Eq + std::hash::Hash>(inputs: impl Iterator<Item = (K, u64)>) -> DecodeLayout {
    let mut layout = DecodeLayout::default();
    // Avoid a hash table for single inputs and repeated uses of one VB.
    let mut first = None;
    let mut others = crate::host::FastMap::default();
    for (key, bytes) in inputs {
        let mut emit = false;
        let offset = match &first {
            None => {
                first = Some(key);
                emit = true;
                0
            }
            Some(k) if k == &key => 0,
            Some(_) => *others.entry(key).or_insert_with(|| {
                emit = true;
                layout.bytes
            }),
        };
        if emit {
            layout.bytes += bytes;
        }
        layout.slots.push((offset, emit));
    }
    layout
}

fn index_layout(jobs: &[Job], include: impl Fn(&Job) -> bool) -> DecodeLayout {
    decode_layout(jobs.iter().filter(|j| include(j)).flat_map(|job| {
        job.decodes
            .iter()
            .map(|&(g, (source, bias), triangles, swap, ib_bytes)| {
                // SAFETY: only triangle descriptors have packed index decodes.
                let vertex_count = unsafe { job.geometries[g].Anonymous.Triangles.VertexCount };
                let key = DecodeKey {
                    source,
                    bias,
                    triangles,
                    swap,
                    vertex_count,
                    ib_bytes,
                };
                (key, decoded_indices(triangles))
            })
    }))
}

fn position_layout(jobs: &[Job]) -> DecodeLayout {
    decode_layout(jobs.iter().flat_map(|job| {
        job.positions
            .iter()
            .map(|&(_, (source, bias), vertices, stride)| {
                let key = PositionsKey {
                    source,
                    bias,
                    vertices,
                    stride,
                };
                (key, (u64::from(vertices) * 12).next_multiple_of(256))
            })
    }))
}

/// Reuses the uploaded GPU addresses for a [`Live`] snapshot while the same `Arc` repeats.
fn instance_table<T>(
    cached: &mut Option<(Arc<T>, [u64; 2])>,
    snapshot: &Arc<T>,
    upload: impl FnOnce(&T) -> Option<[u64; 2]>,
) -> Option<[u64; 2]> {
    if let Some((old, addresses)) = cached
        && Arc::ptr_eq(old, snapshot)
    {
        return Some(*addresses);
    }
    let addresses = upload(snapshot)?;
    *cached = Some((snapshot.clone(), addresses));
    Some(addresses)
}

/// Resolves GPU virtual addresses `[table_gpu, offsets_gpu]` for `live`: zero-copy from its
/// 2 MiB VRAM [`LiveSlab`] when available, else packed into `list`'s upload scratch.
fn upload_instance_table(list: &HostList, live: &Live) -> Option<[u64; 2]> {
    if let Some((slab, tg, og)) = &live.gpu_buf {
        list.keep(&slab.resource);
        return Some([*tg, *og]);
    }
    let (offsets_at, total) = live_hash_layout(live.hash_table.len(), live.hash_offsets.len());
    let (gpu, data) = list.scratch(total)?;
    // SAFETY: the list holds `total` upload bytes and the two slices fit in disjoint regions.
    unsafe {
        if !live.hash_table.is_empty() {
            std::ptr::copy_nonoverlapping(
                live.hash_table.as_ptr().cast::<u8>(),
                data,
                live.hash_table.len() * 8,
            );
        }
        if !live.hash_offsets.is_empty() {
            std::ptr::copy_nonoverlapping(
                live.hash_offsets.as_ptr().cast::<u8>(),
                data.add(offsets_at as usize),
                live.hash_offsets.len() * 4,
            );
        }
    }
    Some([gpu, gpu + offsets_at])
}

/// Tracks instance array ranges written in one [`record_jobs`] call so disjoint arrays
/// execute without redundant pool UAV barriers while same-array repeats are ordered.
#[derive(Default)]
struct InstanceBatch {
    arrays: smallvec::SmallVec<[u64; 4]>,
}

#[derive(Debug, PartialEq, Eq)]
enum InstanceWait {
    None,
    PriorWork,
    SameArray,
}

impl InstanceBatch {
    /// Returns `(first_dispatch, wait)` for an `INSTANCES` dispatch writing pool offset `at`.
    /// When `already_ordered` is `false` (no global UAV barrier ran earlier in this call),
    /// the first dispatch requests [`InstanceWait::PriorWork`] to order prior title compute
    /// writes to the instance descriptor buffer and pool.
    fn push(&mut self, at: u64, already_ordered: bool) -> (bool, InstanceWait) {
        let first = self.arrays.is_empty();
        if first {
            self.arrays.push(at);
            return (
                true,
                if already_ordered {
                    InstanceWait::None
                } else {
                    InstanceWait::PriorWork
                },
            );
        }
        if self.arrays.contains(&at) {
            self.arrays.clear();
            self.arrays.push(at);
            return (false, InstanceWait::SameArray);
        }
        self.arrays.push(at);
        (false, InstanceWait::None)
    }
}

/// A build of [`record_jobs`] whose allocations are made, waiting to be published into
/// [`MAP`] with the others of its batch ([`publish_builds`]).
struct AcceptedBuild<'p> {
    k: usize,
    dest: u64,
    /// The build of the generation it was sized against (`None`: none stood).
    previous: Option<u64>,
    /// The title's scratch GPU VA; `None`: a range of the layer's, placed at publication.
    title_scratch: Option<u64>,
    need: u64,
    post: Option<&'p Arc<PostBuild>>,
    keep_whole: bool,
    updating: bool,
    do_rehydrate_compact: bool,
    counter: usize,
    desc: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC,
    /// No build: the name takes a kept structure of its content ([`BLAS_CACHE`]). Its record
    /// is published as it is, and nothing of it is written, sized or queried.
    alias: bool,
    /// Its record; `compactable`, `compacted` and `updated` are finalized at publication from
    /// the standing record then.
    structure: Structure,
}

/// Where [`publish_builds`] puts what [`record_jobs`] goes on with.
struct PublishedInto<'a> {
    list: u64,
    writes: &'a mut Vec<(usize, Arc<Range>)>,
    scratch_len: &'a mut u64,
    scratch_at: &'a mut Vec<Result<u64, u64>>,
    build_spans: &'a mut Vec<(u64, u64, ID3D12Resource)>,
    dest_resources: &'a mut smallvec::SmallVec<[ID3D12Resource; 8]>,
    rehydrate_compacts: &'a mut Vec<PendingCompact>,
    slots: &'a mut u32,
    recording: &'a mut Recordings,
    descs: &'a mut Vec<(
        D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC,
        usize,
        Option<SizeSlot>,
    )>,
    #[cfg(feature = "diagnostics")]
    published: &'a mut Vec<(usize, bool)>,
}

/// The destinations of one batch: a repeat must see the builds before it
/// published ([`record_jobs`] publishes the batch so far first).
enum DestBatch {
    Small(smallvec::SmallVec<[u64; 16]>),
    Large(crate::host::FastSet<u64>),
}

impl DestBatch {
    fn new(count: usize) -> Self {
        if count <= 16 {
            Self::Small(smallvec::SmallVec::new())
        } else {
            Self::Large(crate::host::FastSet::with_capacity_and_hasher(
                count,
                Default::default(),
            ))
        }
    }

    fn contains(&self, dest: u64) -> bool {
        match self {
            Self::Small(seen) => seen.contains(&dest),
            Self::Large(seen) => seen.contains(&dest),
        }
    }

    /// True if `dest` was in the batch before.
    fn repeat(&mut self, dest: u64) -> bool {
        match self {
            Self::Small(seen) => {
                if seen.contains(&dest) {
                    return true;
                }
                seen.push(dest);
                false
            }
            Self::Large(seen) => !seen.insert(dest),
        }
    }

    /// Retaining jobs preserves order but can remove the first writer.
    fn refresh(jobs: &mut [Job]) {
        let mut dests = Self::new(jobs.len());
        for job in jobs {
            job.repeated_dest = dests.repeat(job.dest);
        }
    }
}

/// Whether `standing`, the newest generation at a destination, is still build
/// `previous` (`None`: none). Never erase a newer writer.
fn still_previous<T>(standing: Option<&Generation<T>>, previous: Option<u64>) -> bool {
    standing.map(|s| s.build) == previous
}

/// Publishes `accepted` (emptied) into [`MAP`] under one write lock, in job order: each is
/// revalidated against the generation it was sized against, and a build another writer
/// overtook is dropped (after the lock is let go of: its lease and range go back) and its
/// claim of the destination given back to `access` ([`ListAccess::release`]), so a later
/// cross-list copy from the overtaking writer is not refused for a write that never happens.
fn publish_builds(
    accepted: &mut Vec<AcceptedBuild<'_>>,
    into: &mut PublishedInto<'_>,
    access: &mut ListAccess,
) {
    if accepted.is_empty() {
        return;
    }
    let mut rejected: smallvec::SmallVec<[AcceptedBuild<'_>; 2]> = smallvec::SmallVec::new();
    let mut shared_writes = crate::host::FastSet::default();
    {
        let mut guard = map();
        let m = guard.get_or_insert_with(BTreeMap::new);
        for mut b in accepted.drain(..) {
            // Looked up once: nothing changes the record before `Recordings::put` below.
            let standing: Option<&Generation> = m.get(&b.dest).map(|s| &**s);
            if !still_previous(standing, b.previous) {
                rejected.push(b);
                continue;
            }
            if b.alias {
                into.recording.put(m, b.dest, into.list, b.structure);
                BLAS_CACHE_N[N_SERVED].fetch_add(1, Ordering::Relaxed);
                #[cfg(feature = "diagnostics")]
                into.published.push((b.k, false));
                continue;
            }
            // Choose the producer after validation. If the first claimant was
            // rejected, the next accepted BLAS still writes the shared range.
            if !b.structure.top
                && let Some(r) = &b.structure.range
                && (!r.shared.load(Ordering::Acquire) || shared_writes.insert(r.at))
            {
                into.writes.push((b.k, r.clone()));
            }
            match b.title_scratch.take() {
                Some(at) => {
                    into.scratch_at.push(Ok(at));
                }
                None => {
                    let at = *into.scratch_len;
                    *into.scratch_len += b.need.max(1).next_multiple_of(256);
                    into.scratch_at.push(Err(at));
                }
            }
            into.build_spans
                .push((b.structure.size, b.need, b.structure.resource.clone()));
            if !into
                .dest_resources
                .iter()
                .any(|r| r.as_raw() == b.structure.resource.as_raw())
            {
                into.dest_resources.push(b.structure.resource.clone());
            }
            // Its compacted size's qword.
            let slot = b.post.map(|p| {
                *into.slots += 1;
                (p.clone(), *into.slots - 1)
            });
            let size = b.structure.size;
            let at = slot.as_ref().map(|(p, index)| {
                SizeSlot::new(*index, b.keep_whole, || {
                    // SAFETY: a unique qword in the mapped buffer, before publication
                    // under the map lock. SizeSlot excludes it from GPU queries.
                    unsafe {
                        std::ptr::write_volatile(p.data.cast::<u64>().add(*index as usize), size)
                    };
                })
            });
            // (an update keeps the full build's qword of the structure it updates, and its own
            // is its newest update's, [`Structure::compacted_size`])
            if b.updating && standing.is_some_and(|s| s.resized()) {
                C[C_UPDATE_RESIZED].fetch_add(1, Ordering::Relaxed);
            }
            let (compacted, updated, prev_compactable, stored_flags) = if b.updating {
                (
                    standing.and_then(|s| s.compacted.clone()),
                    slot.clone(),
                    standing.is_some_and(|s| s.compactable),
                    standing.map_or(b.structure.build_flags, |s| s.build_flags),
                )
            } else {
                (slot.clone(), None, false, b.structure.build_flags)
            };
            b.structure.compactable =
                compactable_after_build(b.structure.build_flags, b.updating, prev_compactable);
            b.structure.compacted = compacted;
            b.structure.updated = updated;
            b.structure.build_flags = stored_flags;
            let g = into.recording.put(m, b.dest, into.list, b.structure);
            if b.do_rehydrate_compact
                && let (Some((p, s_idx)), Some(lease_arc)) = (&slot, &g.lease)
            {
                into.rehydrate_compacts.push(PendingCompact {
                    dest: b.dest,
                    src_gpu: g.gpu,
                    src_len: lease_arc.len,
                    src_build: g.build,
                    post: p.clone(),
                    slot: *s_idx,
                    lease: lease_arc.clone(),
                });
            }
            into.descs.push((b.desc, b.k, at));
            C[b.counter].fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            into.published.push((b.k, b.updating));
        }
    }
    // `MAP` is let go of: the rejected builds' resources go back, then one
    // claim each (a repeat of the destination accepted keeps its own).
    for b in rejected {
        let dest = b.dest;
        drop(b);
        access.release(dest);
    }
}

/// [`record`] on the host list `l`; whether a pass of ours ran.
fn record_jobs(
    ready: &Ready,
    l: &HostList,
    mut jobs: Vec<Job>,
    rehydrate: bool,
    copies: &[(Arc<crate::shadow::Shadow>, u64, u64)],
) -> bool {
    let _zone = vx_tracy::zone!("ray tracing: host structure builds recorded");
    let Ok(l4) = l.list.cast::<ID3D12GraphicsCommandList4>() else {
        return false;
    };
    // Drain any amortized batch of fence-completed static `rehydrated()` BLAS compactions
    // into persistent `SLABS` (1 atomic load fast path when queue is empty).
    drain_rehydrate_compactions(&l4, l);
    let original_len = jobs.len();
    // Standing in-place skip (`REVIVE_RT_STATIC_REUSE`): when [`MAP`] at `job.dest` already
    // holds a submitted, unmutated non-updatable structure with an identical [`StaticPieceSig`],
    // valid `PieceToken`s, and a live backing resource, skip `DECODE` / `POSITIONS` / `TRIANGLES`
    // and `BuildRaytracingAccelerationStructure` completely.
    if static_reuse_enabled() && jobs.iter().any(|j| j.static_sig.is_some()) {
        let mut mutated_dests = crate::host::FastSet::default();
        let mut skipped = 0u64;
        jobs.retain(|j| {
            if !mutated_dests.contains(&j.dest)
                && let Some(sig) = j.static_sig.as_deref()
                && standing_static_is_reusable(j.dest, sig)
            {
                skipped += 1;
                return false;
            }
            mutated_dests.insert(j.dest);
            true
        });
        if skipped != 0 {
            C[C_STATIC_SKIPPED].fetch_add(skipped, Ordering::Relaxed);
        }
        if jobs.is_empty() {
            return false;
        }
        for j in &mut jobs {
            if j.deferred_key {
                j.deferred_key = false;
                key_content_with_copies(j, copies);
            }
        }
    }
    // A static structure (`rehydrated()` or `posts.is_empty()` `PieceToken`-backed `built()`)
    // whose content is kept takes the kept structure: its job decodes, places and builds
    // nothing ([`BLAS_CACHE`]).
    blas_cache_claim(&mut jobs);
    place_transforms(l, &mut jobs);
    if jobs.is_empty() {
        return false;
    }
    // Claim the writes before preparing instance arrays. An outstanding
    // cross-list copy must still see its exact source on every execution.
    let mut access = ListAccess::new(l.id());
    {
        let mut active = COPY_ACCESS.lock().unwrap_or_else(|e| e.into_inner());
        jobs.retain(|j| access.write(&mut active, j.dest));
    }
    if jobs.is_empty() {
        return false;
    }
    if jobs.len() != original_len {
        DestBatch::refresh(&mut jobs);
    }
    let amd = host_is_amd();
    // Every job's standing generation, snapshotted once under ONE `MAP` read lock for both
    // kept-index reuse and batched build sizing.
    let mut snapshot: Vec<Option<Arc<Generation>>> = {
        let guard = map_read();
        jobs.iter()
            .map(|j| {
                guard
                    .as_ref()
                    .and_then(|m| m.get(&j.dest))
                    .and_then(|v| v.latest().cloned())
            })
            .collect()
    };
    // An update in place of a bottom level whose full build kept its decoded indices takes them
    // ([`Kept`]) and decodes none (ported from `larpcity/larp` #6364, GPL-3.0-or-later).
    for i in 0..jobs.len() {
        let j = &jobs[i];
        let standing = if j.flags & PERFORM_UPDATE != 0 && !j.repeated_dest && !j.decodes.is_empty()
        {
            snapshot[i].as_ref().filter(|s| {
                resolved_build_flags(j.flags, Some(s.update_source()), j.top, j.geom_sig, amd)
                    & PERFORM_UPDATE
                    != 0
            })
        } else {
            None
        };
        let kept = standing
            .and_then(|s| s.indices.clone())
            .filter(|k| k.takes(&j.decodes));
        jobs[i].kept = kept;
    }
    for job in &mut jobs {
        let Some(kept) = job.kept.clone() else {
            continue;
        };
        for &(g, at, ..) in &kept.at {
            job.geometries[g].Anonymous.Triangles.IndexBuffer = at;
        }
        l.keep(&kept.resource);
        C[C_DECODES_KEPT].fetch_add(kept.at.len() as u64, Ordering::Relaxed);
    }
    // Content keys and geometry signatures above describe the original
    // packed inputs. Substitute only after all reuse decisions, before
    // sizing scratch or deciding whether a decode barrier is needed.
    for job in &mut jobs {
        packed_cache::place(l, job);
    }
    // A full build of a bottom level that takes updates decodes its indices into a buffer of
    // their own, kept with the structure for those updates; the rest of the call's decoded
    // indices ([`decoded_indices`]) and positions (12 bytes a vertex) go in one buffer for the
    // call, which only the list holds.
    let keeps = |j: &Job| {
        j.kept.is_none() && !j.top && j.flags & ALLOW_UPDATE != 0 && !j.decodes.is_empty()
    };
    // Separate lifetimes: a Kept record must never point into the list-only buffer.
    let mut kept_layout = index_layout(&jobs, keeps);
    let kept_out = (kept_layout.bytes > 0)
        .then(|| {
            buffer(
                kept_layout.bytes,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                "ray tracing kept indices",
            )
        })
        .flatten();
    let in_call = |j: &Job| j.kept.is_none() && !(kept_out.is_some() && keeps(j));
    let indices = index_layout(&jobs, in_call);
    let positions = position_layout(&jobs);
    let decoded = indices.bytes + positions.bytes;
    let out = (decoded > 0)
        .then(|| {
            buffer(
                decoded,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                "ray tracing decoded inputs",
            )
        })
        .flatten();
    let mut passes = false;
    let mut written: Vec<ID3D12Resource> = Vec::new();
    if decoded > 0 && out.is_none() {
        let mut keep_idx = 0usize;
        jobs.retain(|j| {
            let idx = keep_idx;
            keep_idx += 1;
            if (!in_call(j) || j.decodes.is_empty()) && j.positions.is_empty() {
                return true;
            }
            discard_previous_on(l, j.dest, snapshot[idx].as_ref());
            access.release(j.dest);
            snapshot[idx] = None;
            false
        });
        // Rebuild compact snapshot aligned with retained `jobs`.
        DestBatch::refresh(&mut jobs);
        snapshot = {
            let guard = map_read();
            jobs.iter()
                .map(|j| {
                    guard
                        .as_ref()
                        .and_then(|m| m.get(&j.dest))
                        .and_then(|v| v.latest().cloned())
                })
                .collect()
        };
        if jobs.is_empty() {
            return false;
        }
        // A dropped position job might have been the first writer of kept indices.
        kept_layout = index_layout(&jobs, keeps);
    }
    let will_decode = jobs
        .iter()
        .any(|j| j.kept.is_none() && !j.decodes.is_empty());
    let will_positions = out.is_some() && jobs.iter().any(|j| !j.positions.is_empty());
    let nvidia = vx_shader::emit::host_nvidia();
    // Global UAV barrier before `DECODE`/`POSITIONS`: the decoders read title vertex/index
    // buffers whose prior compute writes (skinning/deformation) may alias or bypass
    // per-resource UAV tracking on AMD hardware.
    let mut pre_pass_barriered = if will_decode || will_positions {
        crate::cardzones::own(l, BUILD_INPUTS_ZONE);
        l.mark_work();
        if nvidia {
            crate::rt_nvidia::before_builds(l);
        } else {
            // SAFETY: an open command list; global UAV barrier orders all prior title UAV writes.
            unsafe { l.list.ResourceBarrier(&[uav_barrier()]) };
        }
        true
    } else {
        false
    };
    // SAFETY: live buffers held through the last consumer on this list.
    let address = |o: &ID3D12Resource| unsafe { o.GetGPUVirtualAddress() };
    let call = out.as_ref().map(address);
    let own = kept_out.as_ref().map(address);
    let mut call_slots = indices.slots.into_iter();
    let mut kept_slots = kept_layout.slots.into_iter();
    if will_decode {
        ready.decode.bind(l);
        passes = true;
    }
    for job in &mut jobs {
        if job.kept.is_some() {
            continue;
        }
        let keep = kept_out.is_some() && keeps(job);
        let mut at_kept = if keep {
            Vec::with_capacity(job.decodes.len())
        } else {
            Vec::new()
        };
        let (base, slots) = if keep {
            (own, &mut kept_slots)
        } else {
            (call, &mut call_slots)
        };
        for &(g, (source, bias), triangles, swap, ib_bytes) in &job.decodes {
            let Some(base) = base else { break };
            let (at, emit) = slots.next().expect("one slot per packed input");
            let to = base + at;
            job.geometries[g].Anonymous.Triangles.IndexBuffer = to;
            if keep {
                at_kept.push((g, to, triangles, swap));
            }
            if !emit {
                C[C_DECODE_DEDUP].fetch_add(1, Ordering::Relaxed);
                continue;
            }
            // SAFETY: an open list, live buffers (the copy is held by the list).
            unsafe {
                let vertex_count = job.geometries[g].Anonymous.Triangles.VertexCount;
                let constants = [
                    triangles,
                    u32::from(swap),
                    bias as u32,
                    vertex_count,
                    ib_bytes,
                ];
                l.list
                    .SetComputeRoot32BitConstants(0, 5, constants.as_ptr().cast(), 0);
                l.list.SetComputeRootShaderResourceView(1, source);
                l.list.SetComputeRootUnorderedAccessView(2, to);
                l.list
                    .Dispatch(triangles.div_ceil(2).div_ceil(64).max(1), 1, 1);
            }
            C[C_DECODED].fetch_add(1, Ordering::Relaxed);
        }
        if keep && let Some(resource) = &kept_out {
            job.kept = Some(Arc::new(Kept {
                resource: resource.clone(),
                at: at_kept,
            }));
        }
    }
    if let Some(base) = call {
        if will_positions {
            ready.positions.bind(l);
            passes = true;
        }
        let mut slots = positions.slots.into_iter();
        for job in &mut jobs {
            for &(g, (source, bias), vertices, stride) in &job.positions {
                let (at, emit) = slots.next().expect("one slot per quantised input");
                let to = base + indices.bytes + at;
                job.geometries[g]
                    .Anonymous
                    .Triangles
                    .VertexBuffer
                    .StartAddress = to;
                if !emit {
                    C[C_POSITIONS_DEDUP].fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                // SAFETY: an open list, live buffers (the copy is held by the list).
                unsafe {
                    let constants = [vertices, stride, bias as u32, 0];
                    l.list
                        .SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
                    l.list.SetComputeRootShaderResourceView(1, source);
                    l.list.SetComputeRootUnorderedAccessView(2, to);
                    l.list.Dispatch(vertices.div_ceil(64).max(1), 1, 1);
                }
                C[C_POSITIONS].fetch_add(1, Ordering::Relaxed);
                C[C_POSITION_VERTICES].fetch_add(u64::from(vertices), Ordering::Relaxed);
            }
        }
    }
    written.extend(out.into_iter().chain(kept_out));
    // Snapshot only earlier BLAS commands. Defer writes to persistent instance
    // arrays until every accepted build has scratch and a destination.
    struct InstanceTable {
        out: ID3D12Resource,
        gpu: u64,
        addresses: [u64; 2],
        live: Arc<Live>,
    }
    let mut tables: Vec<(usize, InstanceTable)> = Vec::new();
    let mut table_upload: Option<(Arc<Live>, [u64; 2])> = None;
    for (k, job) in jobs.iter().enumerate() {
        if job.instances.is_none() {
            continue;
        }
        let Some(out) = buffer(
            u64::from(job.count) * 64,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            "ray tracing instances",
        ) else {
            continue;
        };
        let live = live(l.id());
        let Some(addresses) = instance_table(&mut table_upload, &live, |live| {
            upload_instance_table(l, live)
        }) else {
            continue;
        };
        // SAFETY: a live buffer.
        let gpu = unsafe { out.GetGPUVirtualAddress() };
        tables.push((
            k,
            InstanceTable {
                out,
                gpu,
                addresses,
                live,
            },
        ));
    }
    // The builds.
    let mut dest_resources: smallvec::SmallVec<[ID3D12Resource; 8]> = smallvec::SmallVec::new();
    let mut descs: Vec<(
        D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC,
        usize,
        Option<SizeSlot>,
    )> = Vec::new();
    // Per-build `(result_bytes, scratch_bytes, dest_res)` tracked alongside `descs` for `BuildBatch`.
    let mut build_spans: Vec<(u64, u64, ID3D12Resource)> = Vec::new();
    // Each build's scratch: the title's GPU VA (`Ok`) or an offset in the layer's buffer (`Err`).
    let mut scratch_at: Vec<Result<u64, u64>> = Vec::new();
    let mut scratch_len = 0u64;
    // The bottom levels' copies to write (job, range).
    let mut writes: Vec<(usize, Arc<Range>)> = Vec::new();
    // Static `rehydrated()` BLASes scheduled for fence-gated stage-1 compaction enqueue.
    let mut rehydrate_compacts: Vec<PendingCompact> = Vec::new();
    let compact_rehydrates = rehydrate && rehydrate_compact();
    let max_slots = jobs.len() as u64;
    let post = std::cell::OnceCell::new();
    let mut slots = 0u32;
    let mut recording = Recordings::default();
    #[cfg(feature = "diagnostics")]
    let mut published: Vec<(usize, bool)> = Vec::new();
    {
        // Accepted builds wait here and are published under one `MAP` write
        // lock per batch ([`publish_builds`]), not one per job.
        let mut accepted: Vec<AcceptedBuild<'_>> = Vec::with_capacity(jobs.len());
        let mut fresh = FreshCopies::default();
        let multiple = jobs.len() > 1;
        let mut published_into = PublishedInto {
            list: l.id(),
            writes: &mut writes,
            scratch_len: &mut scratch_len,
            scratch_at: &mut scratch_at,
            build_spans: &mut build_spans,
            dest_resources: &mut dest_resources,
            rehydrate_compacts: &mut rehydrate_compacts,
            slots: &mut slots,
            recording: &mut recording,
            descs: &mut descs,
            #[cfg(feature = "diagnostics")]
            published: &mut published,
        };
        let mut table_cursor = 0;
        for (k, job) in jobs.iter_mut().enumerate() {
            // Re-resolve after placement. Do not hold `MAP` across host calls.
            // A destination already in this batch is read again once the
            // builds before it are published.
            let previous = if job.repeated_dest {
                fresh.0.clear();
                publish_builds(&mut accepted, &mut published_into, &mut access);
                current(job.dest)
            } else {
                snapshot[k].clone()
            };
            // A kept structure of the job's content: the name is recorded over it, as over a
            // build, and published with the batch (in job order, against the same standing
            // generation); nothing is placed, sized, built or queried.
            if let Some(kept) = job.alias.take() {
                let mut structure = kept.structure();
                structure.static_sig = job.static_sig.take();
                accepted.push(AcceptedBuild {
                    k,
                    dest: job.dest,
                    previous: previous.as_ref().map(|s| s.build),
                    title_scratch: None,
                    need: 0,
                    post: None,
                    keep_whole: false,
                    updating: false,
                    do_rehydrate_compact: false,
                    counter: if rehydrate { C_REHYDRATES } else { C_BUILDS },
                    desc: Default::default(),
                    alias: true,
                    structure,
                });
                continue;
            }
            let (source, was_compactable, old_lease) =
                previous.as_ref().map_or((None, false, None), |s| {
                    (Some(s.update_source()), s.compactable, s.lease.clone())
                });
            let geom_sig = job.geom_sig;
            let flags = resolved_build_flags(job.flags, source, job.top, geom_sig, amd);
            let updating = flags & PERFORM_UPDATE != 0;
            if job.flags & PERFORM_UPDATE != 0 && !updating {
                C[C_UPDATE_WITHOUT].fetch_add(1, Ordering::Relaxed);
                #[cfg(feature = "diagnostics")]
                {
                    let why = rebuild_reason(source, job.top, geom_sig, job.flags, amd);
                    REBUILDS[why as usize].fetch_add(1, Ordering::Relaxed);
                }
            }
            let need = job.scratch_size(updating);
            let title_scratch = match job.scratch {
                Some((gpu, range)) => {
                    let Some(at) = access.recheck_scratch(job.dest, gpu, range, need) else {
                        continue;
                    };
                    Some(at)
                }
                None => None,
            };
            let instances = next_indexed(&tables, &mut table_cursor, k);
            if job.top {
                if job.count > 0 && instances.is_none() {
                    Refusal::NoCopy.count();
                    discard_previous_on(l, job.dest, previous.as_ref());
                    access.release(job.dest);
                    continue;
                }
                // Even an empty TLAS may be bound before a later nonempty build.
                job.array = instance_array(job.dest, u64::from(job.count) * 4);
                if job.array.is_none() {
                    discard_previous_on(l, job.dest, previous.as_ref());
                    access.release(job.dest);
                    continue;
                }
            }
            let (holds, ranges) = instances.map_or((None, None), |t| {
                (Some(t.live.holds.clone()), Some(t.live.ranges.clone()))
            });
            let instance_descs = instances.map_or(0, |t| t.gpu);
            let inputs = host_inputs(job.top, flags, job.count, &job.geometries, instance_descs);
            let info = job.info;
            let updatable = flags & ALLOW_UPDATE != 0;
            let keep_whole = keeps_whole(updatable);
            let do_rehydrate_compact = compact_rehydrates
                && !job.top
                && (flags & ALLOW_COMPACTION != 0)
                && !updatable
                && info.ResultDataMaxSizeInBytes >= REHYDRATE_COMPACT_MIN_BYTES
                && staging_has_headroom();
            // A refit can lose `ALLOW_COMPACTION` in `resolved_build_flags`. If
            // the title asks for its size, answer on the CPU without restoring
            // the flag on the GPU or allocating a query for every refit.
            let need_post = if rehydrate {
                do_rehydrate_compact
            } else {
                title_build_needs_post_slot(
                    updating,
                    was_compactable,
                    job.flags,
                    flags,
                    keep_whole,
                    !job.posts.is_empty(),
                )
            };
            let post_for_job = if need_post {
                post.get_or_init(|| post_build(max_slots)).as_ref()
            } else {
                None
            };
            let do_rehydrate_compact = do_rehydrate_compact && post_for_job.is_some();
            // Allocation policy:
            // - Title-allocated (`Placement::Block`): in its block at `job.dest`.
            // - Compactable `rehydrated()` BLAS: build into transient `STAGING_SLABS` so once
            //   compacted into persistent `SLABS`, staging slabs drain completely to 0 and release.
            // - Non-compactable `rehydrated()` or oversized title BLAS (`Placement::Slab`):
            //   reuse an in-place persistent slab lease if large enough, else allocate from `SLABS`.
            let placed = match &job.placement {
                Placement::Block {
                    resource,
                    span,
                    capacity,
                } => Some((resource.clone(), job.dest, None, span.clone(), *capacity)),
                Placement::Slab if do_rehydrate_compact => {
                    Lease::take_in(info.ResultDataMaxSizeInBytes, true, false).map(|l| {
                        let (resource, gpu, cap) = (l.resource.clone(), l.gpu, l.len);
                        (resource, gpu, Some(Arc::new(l)), None, cap)
                    })
                }
                Placement::Slab => {
                    // (never in a range a keyed structure lies in: other names may share it)
                    let reusable = old_lease.filter(|l| {
                        !l.staging
                            && !l.shared.load(Ordering::Acquire)
                            && (!l.compacted || updating)
                            && previous.as_ref().is_some_and(|s| {
                                s.top == job.top
                                    && (updating || s.size >= info.ResultDataMaxSizeInBytes)
                            })
                    });
                    match reusable {
                        Some(lease) => {
                            C[C_IN_PLACE].fetch_add(1, Ordering::Relaxed);
                            let cap = lease.len;
                            Some((lease.resource.clone(), lease.gpu, Some(lease), None, cap))
                        }
                        None => {
                            Lease::take_in(info.ResultDataMaxSizeInBytes, false, false).map(|l| {
                                let (resource, gpu, cap) = (l.resource.clone(), l.gpu, l.len);
                                (resource, gpu, Some(Arc::new(l)), None, cap)
                            })
                        }
                    }
                }
            };
            let Some((resource, gpu, lease, span, capacity)) = placed else {
                discard_previous_on(l, job.dest, previous.as_ref());
                access.release(job.dest);
                continue;
            };
            if updating && !previous.as_ref().is_some_and(|s| s.gpu == gpu) {
                discard_previous_on(l, job.dest, previous.as_ref());
                access.release(job.dest);
                continue;
            }
            let standing = previous.as_ref().map(|s| s.size);
            let Some(size) =
                build_write_size(flags, info.ResultDataMaxSizeInBytes, standing, capacity)
            else {
                C[C_LARGER].fetch_add(1, Ordering::Relaxed);
                discard_previous_on(l, job.dest, previous.as_ref());
                access.release(job.dest);
                continue;
            };
            // A bottom level's copy: in its own range again where its structure is built in
            // place (an update always is) and the range is large enough and unshared, else a new one.
            let (range, needs_positions) = if job.top {
                (job.array.clone(), false)
            } else {
                let (len, triangles) = copy_len(&job.geometries);
                let own = previous
                    .as_ref()
                    .filter(|s| !s.top && s.gpu == gpu)
                    .and_then(|s| s.range.clone())
                    .filter(|r| r.len >= len && !r.shared.load(Ordering::Acquire));
                let r = if triangles == 0 {
                    None
                } else if let Some(own) = own {
                    POS[X_IN_PLACE].fetch_add(1, Ordering::Relaxed);
                    Some(own)
                } else if multiple && let Some(sig) = &job.static_sig {
                    fresh.take(sig, || allocate(len, triangles, false))
                } else {
                    allocate(len, triangles, false)
                };
                (r, triangles > 0)
            };
            let counter = match (rehydrate, job.top, updating) {
                (true, ..) => C_REHYDRATES,
                (_, true, _) => C_TOPS,
                (_, _, true) => C_UPDATES,
                _ => C_BUILDS,
            };
            // A keyed build, made with the flags its key was taken with: its range and its
            // positions' copy are written this once, marked before the record is seen.
            let content = job
                .content
                .as_ref()
                .filter(|_| !updating && flags == job.flags && lease.is_some())
                .map(|keyed| keyed.content.clone());
            let static_sig = job
                .static_sig
                .take()
                .filter(|_| !updating && flags == job.flags);
            if content.is_some() {
                if let Some(lease) = &lease {
                    lease.shared.store(true, Ordering::Release);
                }
                if let Some(range) = &range {
                    range.shared.store(true, Ordering::Release);
                }
            } else {
                job.content = None;
            }
            accepted.push(AcceptedBuild {
                k,
                dest: job.dest,
                previous: previous.as_ref().map(|s| s.build),
                title_scratch,
                need,
                post: post_for_job,
                keep_whole,
                updating,
                do_rehydrate_compact,
                counter,
                desc: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: gpu,
                    Inputs: inputs,
                    SourceAccelerationStructureData: if updating { gpu } else { 0 },
                    ScratchAccelerationStructureData: 0,
                },
                alias: false,
                structure: Structure {
                    resource,
                    gpu,
                    size,
                    lease,
                    span,
                    top: job.top,
                    updatable,
                    holds,
                    range,
                    ranges,
                    compactable: compactable_after_build(flags, updating, false),
                    compacted: None,
                    refitted: updating,
                    updated: None,
                    indices: job.kept.clone(),
                    build_flags: flags & !PERFORM_UPDATE,
                    geom_sig,
                    content,
                    static_sig,
                    needs_positions,
                },
            });
        }
        publish_builds(&mut accepted, &mut published_into, &mut access);
    }
    #[cfg(feature = "diagnostics")]
    for (k, updating) in published {
        let job = &mut jobs[k];
        if job.top {
            if let Some((_, t)) = tables.iter().find(|(i, _)| *i == k) {
                count_instances(&job.described, &t.live.table, &t.live.offsets);
            }
            let described = Arc::new(std::mem::take(&mut job.described));
            with(&TOPS, |m| {
                let builds = m.entry(job.dest).or_default();
                builds.push_front(described);
                builds.truncate(KEPT_BUILDS);
            });
        } else {
            let how = match (rehydrate, updating, job.flags & PERFORM_UPDATE != 0) {
                (true, ..) => "rehydrated",
                (_, true, _) => "updated",
                (_, false, true) => "built (an update without a structure)",
                _ => "built",
            };
            let geometries = job
                .geometries
                .iter()
                .enumerate()
                .map(|(g, d)| {
                    // SAFETY: triangle descriptions (`geometry` makes only those).
                    let t = unsafe { d.Anonymous.Triangles };
                    Geometry {
                        vertex_format: t.VertexFormat.0 as u32,
                        stride: t.VertexBuffer.StrideInBytes,
                        vertices: t.VertexCount,
                        index_format: t.IndexFormat.0 as u32,
                        indices: t.IndexCount,
                        transform: t.Transform3x4 != 0,
                        packed: job.sources[g].index_format == 53,
                        quantised: job.positions.iter().any(|x| x.0 == g),
                        opaque: d.Flags.0 & 1 != 0,
                        source: job.sources[g],
                    }
                })
                .collect();
            with(&MADE, |m| {
                m.insert(
                    job.dest,
                    Made {
                        how: how.to_owned(),
                        geometries,
                    },
                )
            });
        }
    }
    let post = post.into_inner().flatten().filter(|_| slots != 0);
    // Failed batches can only have dispatched decoders into private buffers.
    let finish_preparation = || {
        for w in &written {
            l.keep(w);
        }
        if passes && !written.is_empty() {
            // SAFETY: an open list with decoder outputs in UAV state to order.
            unsafe { crate::host::uav_barriers_for(&l.list, written.iter()) };
        }
        passes
    };
    if descs.is_empty() {
        // Names that took kept structures are this list's writes all the same: they stand
        // from its submission, and are taken back should it be reset without one.
        if !recording.writes.is_empty() {
            l.hold(Box::new(access));
            l.note_rt_write();
            l.mark_work();
            recording.attach(l);
        }
        return finish_preparation();
    }
    // The layer's scratch, for a rehydrate call's builds.
    SCRATCH_MOST.fetch_max(scratch_len, Ordering::Relaxed);
    let scratch = if scratch_len == 0 {
        None
    } else {
        let Some(scratch) = buffer(
            scratch_len,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            "ray tracing scratch",
        ) else {
            // Dropping the unattached `recording` cancels exactly these builds.
            return finish_preparation();
        };
        Some(scratch)
    };
    // NVIDIA: builds that share the title's scratch run side by side on scratch of their own.
    let scratch = match scratch {
        None if nvidia => {
            let builds: Vec<crate::rt_nvidia::Build> = descs
                .iter()
                .zip(&build_spans)
                .map(
                    |((desc, k, _), (result, scratch, _))| crate::rt_nvidia::Build {
                        top: jobs[*k].top,
                        dest: desc.DestAccelerationStructureData,
                        result: *result,
                        scratch: *scratch,
                    },
                )
                .collect();
            let own = crate::rt_nvidia::redirect(&builds, &mut scratch_at, |bytes| {
                crate::rt_nvidia::recording_scratch(
                    &crate::rt_nvidia::POOL,
                    l.id(),
                    bytes,
                    |size| {
                        buffer(
                            size,
                            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                            "ray tracing scratch, side by side",
                        )
                    },
                )
            });
            own.map(|own| {
                let scratch = (*own).clone();
                // The recording owns the use through its last submission.
                l.hold(Box::new(own));
                scratch
            })
        }
        scratch => scratch,
    };
    l.hold(Box::new(access));
    l.note_rt_write();
    l.mark_work();
    // Now dispatch `INSTANCES` ONLY for accepted top-level builds in `descs`.
    let mut instances_prepared = InstanceBatch::default();
    let mut bound_table = None;
    let mut table_cursor = 0;
    for (_, k, _) in &descs {
        let Some(table) = next_indexed(&tables, &mut table_cursor, *k) else {
            continue;
        };
        let job = &jobs[*k];
        let (source, bias) = job.instances.unwrap();
        let array = job.array.as_ref().unwrap();
        let addresses = table.addresses;
        let (first, synchronize) = instances_prepared.push(array.at, pre_pass_barriered);
        if first {
            crate::cardzones::own(l, BUILD_INPUTS_ZONE);
            ready.copies.instances.bind(l);
            #[cfg(feature = "diagnostics")]
            l.keep(&ready.counts);
        }
        let array_gpu = ready.copies.gpu + array.at;
        let out_gpu = table.gpu;
        match synchronize {
            InstanceWait::None => {}
            InstanceWait::PriorWork => {
                // Global UAV barrier: the instance pass reads the title's instance
                // descriptor buffer (`source`), which prior compute shaders may have written.
                if nvidia {
                    crate::rt_nvidia::before_builds(l);
                } else {
                    // SAFETY: an open list; global UAV barrier orders prior title work and pool.
                    unsafe { l.list.ResourceBarrier(&[uav_barrier()]) };
                }
                pre_pass_barriered = true;
            }
            InstanceWait::SameArray => {
                // SAFETY: an open list, live pool buffer.
                unsafe {
                    l.list
                        .ResourceBarrier(&[uav_barrier_for(&ready.copies._pool)])
                };
            }
        }
        // SAFETY: an open list, live buffers.
        unsafe {
            let constants = [
                job.count,
                table.live.hash_mask,
                bias,
                u32::from(cfg!(feature = "diagnostics")),
            ];
            l.list
                .SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
            l.list
                .SetComputeRootShaderResourceView(1, source - u64::from(bias));
            if bound_table != Some(addresses) {
                l.list.SetComputeRootShaderResourceView(2, addresses[0]);
                l.list.SetComputeRootShaderResourceView(3, addresses[1]);
                bound_table = Some(addresses);
            }
            l.list.SetComputeRootUnorderedAccessView(4, out_gpu);
            if first {
                l.list.SetComputeRootUnorderedAccessView(
                    5,
                    ready.counts_gpu + u64::from(vx_shader::emit::sites::RT_COUNTS) * 4,
                );
            }
            l.list.SetComputeRootUnorderedAccessView(6, array_gpu);
            l.list.Dispatch(job.count.div_ceil(64), 1, 1);
        }
        POS[X_ARRAYS].fetch_add(1, Ordering::Relaxed);
        passes = true;
        written.push(table.out.clone());
    }
    for w in &written {
        l.keep(w);
    }
    // SAFETY: a live buffer.
    let base = scratch
        .as_ref()
        .map_or(0, |s| unsafe { s.GetGPUVirtualAddress() });
    // Deduplicated host buffer resources for title-scratch ranges (`title_scratch` pushed every
    // accepted scratch `Shadow` into `copies`); falls back to unscoped global barrier only if a
    // title scratch VA ever failed to match a buffer in `copies`.
    let (title_scratch_res, title_scratch_unscoped) =
        resolve_title_scratch_resources(&scratch_at, |title_va| {
            copies
                .iter()
                .find(|(c, a, _)| {
                    c.gpu(*a) == title_va || {
                        let (start, len) = c.span();
                        let base_va = c.gpu(start);
                        title_va >= base_va && title_va < base_va.saturating_add(len)
                    }
                })
                .map(|(c, _, _)| &c.buffer)
        });
    // Merge `written` (DECODE/POSITIONS/INSTANCES) transitions and pre-build UAV barriers
    // into ONE `ResourceBarrier` call.
    // If a preparation pass started this batch, it already ordered prior title work via a
    // global UAV barrier. Otherwise emit a global UAV barrier here because direct builds
    // read title geometry buffers (e.g. compute-skinned vertices) and may use title scratch.
    let mut before: smallvec::SmallVec<[D3D12_RESOURCE_BARRIER; 16]> = smallvec::SmallVec::new();
    if !pre_pass_barriered {
        if nvidia {
            crate::rt_nvidia::before_builds(l);
        } else {
            before.push(uav_barrier());
        }
    }
    // INSTANCES and TRIANGLES write disjoint live allocations from the same
    // pool. Neither reads the other's output. The final pool barrier covers both.
    if !written.is_empty() {
        before.extend(written.iter().map(|w| {
            transition(
                w,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )
        }));
    }
    if let Some(p) = &post {
        before.push(transition(
            &p.resource,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        ));
    }
    if !before.is_empty() {
        // SAFETY: an open list; the post-build buffer is new, in the common state.
        unsafe { l4.ResourceBarrier(&before) };
    }
    l.used_pipeline("[layer: host ray-tracing builds]");
    // The copies of the positions, from what the builds read.
    let copied = !writes.is_empty();
    if copied {
        write_copies(&ready.copies, l, &jobs, &writes);
        passes = true;
    }
    // A workaround for the driver, not a D3D12 hazard ([`barrier_after_copies`]).
    if barrier_here(copied) {
        // SAFETY: an open list.
        unsafe { l4.ResourceBarrier(&[uav_barrier()]) };
    }
    // SAFETY: an open list; the structures, scratch and inputs live while `recording` and the
    // list hold them; the geometry descriptions live through the calls.
    unsafe {
        // (the post-build buffer's GPU address: a live buffer)
        let post_gpu = post
            .as_ref()
            .map_or(0, |p| p.resource.GetGPUVirtualAddress());
        // NVIDIA: of several top levels built from nothing, the largest first, so that the
        // others run beside it. Only where none waits for another and none is asked its size.
        if nvidia && descs.len() > 1 && post.is_none() {
            let mut batch = BuildBatch::default();
            let apart = descs.iter().zip(&scratch_at).zip(&build_spans).all(
                |(((d, k, _), at), (result, need, _))| {
                    let flags = d.Inputs.Flags.0 as u32;
                    let scratch = at.unwrap_or_else(|offset| base + offset);
                    jobs[*k].top
                        && flags & (ALLOW_COMPACTION | PERFORM_UPDATE) == 0
                        && !batch.push(
                            true,
                            d.DestAccelerationStructureData,
                            *result,
                            scratch,
                            *need,
                        )
                },
            );
            if apart
                && let Some(first) =
                    crate::rt_nvidia::largest_first(descs.iter().map(|(_, k, _)| jobs[*k].count))
            {
                descs.swap(0, first);
                scratch_at.swap(0, first);
                build_spans.swap(0, first);
            }
        }
        let mut batch = BuildBatch::default();
        let mut batch_res: smallvec::SmallVec<[ID3D12Resource; 8]> = smallvec::SmallVec::new();
        let mut postbuild_queries = PostbuildQueryBatch::default();
        for (((desc, k, slot), &at), (res_bytes, scr_bytes, dest_res)) in
            descs.iter_mut().zip(&scratch_at).zip(&build_spans)
        {
            // Card times: a zone of its own for each kind of build (a mark only where the kind
            // changes); nothing without REVIVE_CARD_TIMES or a profiler.
            crate::cardzones::own(
                l,
                build_zone(jobs[*k].top, rehydrate, desc.Inputs.Flags.0 as u32),
            );
            let scratch_va = match at {
                Ok(title) => title,
                Err(offset) => base + offset,
            };
            desc.ScratchAccelerationStructureData = scratch_va;
            if batch.push(
                jobs[*k].top,
                desc.DestAccelerationStructureData,
                *res_bytes,
                scratch_va,
                *scr_bytes,
            ) {
                if nvidia {
                    crate::rt_nvidia::between_builds(l);
                } else {
                    let barriers = build_barriers(
                        &batch_res,
                        scratch.as_ref(),
                        title_scratch_unscoped,
                        title_scratch_res.iter().copied(),
                    );
                    l4.ResourceBarrier(&barriers);
                }
                postbuild_queries.emit(&l4, post_gpu);
                batch_res.clear();
                C[C_INTER_BUILD_BARRIER].fetch_add(1, Ordering::Relaxed);
            }
            if !title_scratch_unscoped && batch_res.iter().all(|r| r.as_raw() != dest_res.as_raw())
            {
                batch_res.push(dest_res.clone());
            }
            l4.BuildRaytracingAccelerationStructure(desc, None);
            if let Some(s) = slot.filter(|s| s.query) {
                postbuild_queries.push(desc.DestAccelerationStructureData, s.index);
            }
        }
        // Scoped to the built structures, layer or title scratch buffers, and auxiliary buffers
        // (falling back to global only if a title scratch buffer lacked a resolved `Shadow`, or
        // when the distinct resource count exceeds `MOST_SCOPED`).
        // (`post.resource` is transitioned lazily in `give_sizes` only if a GPU copy reads it.)
        if nvidia {
            crate::rt_nvidia::behind_builds(l);
        } else {
            let instances = !instances_prepared.arrays.is_empty();
            let extras = title_scratch_res
                .iter()
                .copied()
                .chain(copies.iter().filter_map(|(copy, _, _)| {
                    ((copy.host_shape().1 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
                        != D3D12_RESOURCE_FLAG_NONE)
                        .then_some(&copy.buffer)
                }))
                .chain((!writes.is_empty() || instances).then_some(&ready.copies._pool));
            #[cfg(feature = "diagnostics")]
            let extras = extras.chain(instances.then_some(&ready.counts));
            let after = build_barriers(
                &dest_resources,
                scratch.as_ref(),
                title_scratch_unscoped,
                extras,
            );
            l4.ResourceBarrier(&after);
        }
        postbuild_queries.emit(&l4, post_gpu);
    }
    recording.attach(l);
    give_sizes(l, post.as_ref(), &jobs, &descs);
    // The keyed builds' contents are sealed once this submission has run.
    let keyed: Vec<JobContent> = descs
        .iter()
        .filter_map(|(_, k, _)| jobs[*k].content.take())
        .collect();
    if !keyed.is_empty() {
        seal_on_submission(l, keyed);
    }
    if !rehydrate_compacts.is_empty() {
        let pending = Mutex::new(Some(rehydrate_compacts));
        l.defer_host(move || {
            if let Some(entries) = pending.lock().unwrap_or_else(|e| e.into_inner()).take() {
                crate::host::retire(CompactReady(entries));
            }
        });
    }
    if let Some(scratch) = &scratch {
        l.keep(scratch);
    }
    drop(jobs);
    passes
}

/// Whether a title-allocated build or refit allocates a post-build compacted-size slot:
/// - An update of a non-compactable structure never allocates a query.
/// - Otherwise allocated whenever `resolved_flags` retains `ALLOW_COMPACTION` (including
///   AMD refits with empty `posts`, so `checked_compacted_size` always has a fresh `updated`
///   query in non-diagnostics release builds), or when NVIDIA/Wine `keep_whole` answers an
///   explicit title `posts` ask on the CPU.
#[inline]
fn title_build_needs_post_slot(
    updating: bool,
    was_compactable: bool,
    job_flags: u32,
    resolved_flags: u32,
    keep_whole: bool,
    has_posts: bool,
) -> bool {
    if updating && !was_compactable {
        return false;
    }
    let post_flags = if keep_whole && has_posts {
        job_flags
    } else {
        resolved_flags
    };
    post_flags & ALLOW_COMPACTION != 0
}

/// D3D12's (and the title's build descriptions') AS build flags.
const ALLOW_UPDATE: u32 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE.0 as u32;
const ALLOW_COMPACTION: u32 =
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION.0 as u32;
const PREFER_FAST_TRACE: u32 =
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE.0 as u32;
const PREFER_FAST_BUILD: u32 =
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD.0 as u32;
const PERFORM_UPDATE: u32 =
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0 as u32;

#[cfg(test)]
#[inline]
fn build_writes(updating: bool, standing: Option<u64>, full: u64) -> u64 {
    if updating {
        standing.unwrap_or(full)
    } else {
        full
    }
}

#[cfg(test)]
#[inline]
fn build_room(span: Option<u64>, range: Option<u64>) -> u64 {
    span.unwrap_or(u64::MAX).min(range.unwrap_or(u64::MAX))
}

/// The card-time zone ([`crate::cardzones::own`]) of a host build: top levels, rebuilds of
/// rehydrated bottom levels ([`rehydrated`]), bottom-level updates in place (`PERFORM_UPDATE`
/// kept after the flags were resolved) and full bottom-level builds. One zone for all of them
/// hid which kind the card's build time goes to, and so whether a faster top-level build or
/// cheaper bottom-level updates would be worth having. All start with the one zone's name, so
/// a report's rows still add up to it (`tools/frame-report`).
fn build_zone(top: bool, rehydrate: bool, flags: u32) -> &'static str {
    if top {
        "layer: ray-tracing structure builds (top levels)"
    } else if rehydrate {
        "layer: ray-tracing structure builds (rehydrates)"
    } else if flags & PERFORM_UPDATE != 0 {
        "layer: ray-tracing structure builds (bottom-level updates)"
    } else {
        "layer: ray-tracing structure builds (bottom-level full builds)"
    }
}

/// The card-time zone of the layer's passes that make the builds' inputs (decoded indices,
/// positions, instance arrays), apart from the builds and from the compaction copies before
/// them.
const BUILD_INPUTS_ZONE: &str = "layer: inputs for the builds";

/// The card-time zone of the compaction copies of rehydrated bottom levels into their slabs
/// ([`drain_rehydrate_compactions`]).
const COMPACTION_ZONE: &str = "layer: ray-tracing structure builds (compaction copies)";

/// Whether a build call puts a UAV barrier between its copies of the positions
/// ([`write_copies`]) and its first build: on an NVIDIA card under Wine, when the call recorded
/// copies (ported from `larpcity/larp#6204`, GPL-3.0-or-later).
fn barrier_after_copies(copied: bool, wine: bool, nvidia: bool) -> bool {
    copied && wine && nvidia
}

/// [`barrier_after_copies`] on this host; said once.
fn barrier_here(copied: bool) -> bool {
    let HostFacts { wine, nvidia } = host_facts();
    let barrier = barrier_after_copies(copied, wine, nvidia);
    if barrier {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!(
                "host ray tracing: builds wait for the position copies (NVIDIA under Wine)"
            );
        });
    }
    barrier
}

/// What host workarounds ask of this host: Wine, and the card's vendor.
#[derive(Clone, Copy)]
struct HostFacts {
    wine: bool,
    nvidia: bool,
}

/// This host's [`HostFacts`]; asked once.
fn host_facts() -> HostFacts {
    static FACTS: OnceLock<HostFacts> = OnceLock::new();
    *FACTS.get_or_init(|| HostFacts {
        wine: crate::host::on_wine(),
        nvidia: host().is_some_and(|h| h.is_discrete_nvidia()),
    })
}

/// Whether a structure is kept whole: on an NVIDIA card under Wine, one built with
/// `ALLOW_UPDATE` (ported from `larpcity/larp#6204`, GPL-3.0-or-later). Its compacted size is
/// answered as its full size (written by the CPU, no post-build query) and a compaction copy is
/// a clone, so no compacted structure is ever updated in place under vkd3d-proton.
fn kept_whole(updatable: bool, wine: bool, nvidia: bool) -> bool {
    updatable && wine && nvidia
}

/// Whether a build with these flags has its compacted size written by the CPU, so no
/// post-build query is attached to it.
#[cfg(test)]
fn sized_here(slot: bool, flags: u32, whole: impl FnOnce(bool) -> bool) -> bool {
    slot && whole(flags & ALLOW_UPDATE != 0)
}

/// Why a compaction copy is made as a clone, each counted.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AsClone {
    Unflagged,
    Whole,
}

#[cfg(test)]
impl AsClone {
    fn of(compactable: bool, whole: impl FnOnce() -> bool) -> Option<Self> {
        if !compactable {
            Some(Self::Unflagged)
        } else if whole() {
            Some(Self::Whole)
        } else {
            None
        }
    }
}

/// [`kept_whole`] on this host; said once.
fn keeps_whole(updatable: bool) -> bool {
    let HostFacts { wine, nvidia } = host_facts();
    let whole = kept_whole(updatable, wine, nvidia);
    if whole {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!("host ray tracing: NVIDIA under Wine, structures that take updates are not compacted");
        });
    }
    whole
}

/// A [`PostBuild`] of `qwords` qwords, zeroed; `None` (counted: no buffer) when it cannot be
/// made, and then the call's structures have no compacted size.
fn post_build(qwords: u64) -> Option<Arc<PostBuild>> {
    let (resource, data) = host()?
        .shared_scratch(crate::hostmem::Pool::RayTracing, qwords * 8)
        .or_else(|| {
            C[C_NO_MEMORY].fetch_add(1, Ordering::Relaxed);
            None
        })?;
    crate::host::name(&resource, || "host ray tracing: compacted sizes".into());
    // SAFETY: the mapping of a buffer of that many bytes.
    unsafe { std::ptr::write_bytes(data, 0, qwords as usize * 8) };
    Some(Arc::new(PostBuild { resource, data }))
}

/// After the builds of [`record_jobs`] on `l` (their post-build information
/// written into `post`, in unordered access), each title ask for a compacted size of a
/// structure built here is answered: the qword copied from `post` into the host copy of the
/// title's destination, declared written, so that the layer puts it back into title memory
/// after the submission, where the title reads it (`gbuf_readback_size_qword_then_alloc_q`,
/// two BVH frames later). As a title copy into that memory is (`list.rs` `copy_owned`): a
/// buffer object there leaves its class first; a destination whose copy is the GPU's own
/// memory, or that has no copy, is not answered (counted).
fn give_sizes(
    l: &HostList,
    post: Option<&Arc<PostBuild>>,
    jobs: &[Job],
    descs: &[(
        D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC,
        usize,
        Option<SizeSlot>,
    )],
) {
    if let Some(post) = post {
        l.keep(&post.resource);
    }
    let mut transitioned = false;
    let mut copied = PostCopyBarriers::default();
    for (_, k, slot) in descs {
        let job = &jobs[*k];
        if job.posts.is_empty() {
            continue;
        }
        let (Some(post), Some(slot)) = (post, slot) else {
            // Built without ALLOW_COMPACTION, or the call's post-build buffer could not be
            // made.
            let why = if job.flags & ALLOW_COMPACTION == 0 {
                C_POST_UNFLAGGED
            } else {
                C_POST_NO_BUFFER
            };
            C[why].fetch_add(job.posts.len() as u64, Ordering::Relaxed);
            continue;
        };
        for &dest in &job.posts {
            // At a piece's address (`crate::pieces`): not memory; refused.
            if crate::pieces::holds(dest, 8) {
                crate::pieces::refused(crate::pieces::Refused::PostBuild, dest, 8);
                continue;
            }
            crate::bufobj::destination(dest as usize, 8);
            // The destination is a slot of the title's staging buffer, memory the GPU owns
            // (the write-combined heap): the size is stored there when the list has run, and
            // the slot remembers its answer for the title's own copy of it into the entry's
            // readback buffer ([`size_copied`]), which is what its CPU reads.
            if crate::regions::owned(dest as usize, 8) {
                let from = post.data as usize + 8 * slot.index as usize;
                l.defer_write(dest as *mut u8, crate::queue::Written::Mapped(from), 8);
                let old = SLOTS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(dest, (post.clone(), from));
                drop(old);
                continue;
            }
            let Some(copy) = crate::shadow::find(dest, 8)
                .filter(|c| c.left(dest) >= 8 && !c.owned() && !c.uploaded())
            else {
                C[C_POST_NO_COPY].fetch_add(1, Ordering::Relaxed);
                continue;
            };
            if !transitioned {
                // Lazily transition `post.resource` only when an actual GPU copy reads it
                // (avoids a wasted UAV -> COPY_SOURCE barrier on CPU-deferred or empty `posts`).
                // SAFETY: an open list; `post.resource` was written as UAV by this list's builds.
                unsafe {
                    l.list.ResourceBarrier(&[transition(
                        &post.resource,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    )]);
                }
                transitioned = true;
            }
            copy.refresh(l, dest, 8, Ask::sized(Who::RtRange, 8));
            copy.gpu_writes(l, dest, 8);
            let offset = 8 * u64::from(slot.index);
            // SAFETY: an open list; both buffers live while the list holds them (the copy is
            // kept by its refresh).
            unsafe {
                l.list
                    .CopyBufferRegion(&copy.buffer, copy.offset(dest), &post.resource, offset, 8)
            };
            copied.push(&copy.buffer);
            C[C_POST_GIVEN].fetch_add(1, Ordering::Relaxed);
        }
    }
    // Order the copies into title memory before later work on those
    // buffers: one scoped barrier per destination buffer, none without a copy
    // (ported from `larpcity/larp#6757` / `skuza-oss/vodka` `24c529a`, GPL-3.0-or-later).
    let barriers = copied.barriers();
    if !barriers.is_empty() {
        // SAFETY: an open list; the buffers live while the list holds them
        // (each copy is kept by its refresh) and `copied` holds a reference.
        unsafe { l.list.ResourceBarrier(&barriers) };
    }
}

/// The distinct destination buffers of [`give_sizes`]' copies, each held,
/// in first-copied order (a few: the inline eight cover a batch).
#[derive(Default)]
struct PostCopyBarriers {
    buffers: smallvec::SmallVec<[ID3D12Resource; 8]>,
}

impl PostCopyBarriers {
    fn push(&mut self, buffer: &ID3D12Resource) {
        if self.buffers.iter().all(|b| b.as_raw() != buffer.as_raw()) {
            self.buffers.push(buffer.clone());
        }
    }

    /// A scoped UAV barrier per buffer copied into; none if none was.
    fn barriers(&self) -> Vec<D3D12_RESOURCE_BARRIER> {
        scoped_uav_barriers(self.buffers.iter())
    }
}

/// Thread groups a pass of ours dispatches at most in x; its threads step by the threads
/// dispatched (D3D12's limit is 65535).
const MOST_GROUPS: u32 = 65535;

/// The instance counts the title asked top-level sizes for ([`prebuild`]): the host's size to
/// the largest count answered with it. The title sizes a top level's memory once, by a
/// prebuild of its capacity (`xmem_bvh_tlas_prebuild`), and builds any count up to that there.
static TOP_ASKS: Mutex<BTreeMap<u64, u32>> = Mutex::new(BTreeMap::new());

fn top_asks() -> std::sync::MutexGuard<'static, BTreeMap<u64, u32>> {
    TOP_ASKS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The top levels' instance arrays by the structure's name, from its first build until the
/// title gives the memory at that name back ([`arrays_end`]). Taken with no other lock of this
/// module held but the pool's inside it.
static ARRAYS: Mutex<BTreeMap<u64, Arc<Range>>> = Mutex::new(BTreeMap::new());

fn arrays() -> std::sync::MutexGuard<'static, BTreeMap<u64, Arc<Range>>> {
    ARRAYS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title gives `len` bytes of structure memory at `at` back: the instance arrays of the
/// top levels named there go (a list or record that holds one keeps it until it is reset or
/// replaced).
fn arrays_end(at: u64, len: u64) {
    let ended: Vec<Arc<Range>> = {
        let mut a = arrays();
        let names: Vec<u64> = a.range(at..at + len.max(1)).map(|(&n, _)| n).collect();
        names.into_iter().filter_map(|n| a.remove(&n)).collect()
    };
    drop(ended);
}

/// The range of top-level `dest`'s instance array: one for the structure's name, at one place
/// from its first build on. The structure is built in place at its name, so a list recorded
/// before a build and run after it traces the new structure: the array it bound when it was
/// recorded ([`structure`]) must be the one that build writes, in the same list order. So the
/// array is made for every count the title can build there: the largest count it asked a
/// top-level size for that fits the range it gave the structure ([`TOP_ASKS`]: its capacity),
/// and no less than this build's. A build of more instances than the array holds gets a new
/// one at another place (counted: must be 0; a list recorded before then reads the old one,
/// which is short of the new structure's instances). `None` when the pool has no room
/// (counted): the top level gets no host structure.
fn instance_array(dest: u64, len: u64) -> Option<Arc<Range>> {
    if let Some(r) = arrays().get(&dest).filter(|r| r.len >= len) {
        return Some(r.clone());
    }
    // The title's arena entries take a lock of its own: with none of ours held.
    let given = range_at(dest).map_or(0, |r| r.1);
    let most = top_asks()
        .range(..=given)
        .map(|(_, &count)| count)
        .max()
        .unwrap_or(0);
    let mut a = arrays();
    if let Some(r) = a.get(&dest).filter(|r| r.len >= len) {
        return Some(r.clone());
    }
    let made = allocate((u64::from(most) * 4).max(len), 0, true)?;
    let old = a.insert(dest, made.clone());
    drop(a);
    if old.is_some() {
        POS[X_ARRAYS_MOVED].fetch_add(1, Ordering::Relaxed);
    }
    Some(made)
}

/// Records [`TRIANGLES`] for each bottom level of `writes` (its job in `jobs`, its range):
/// one dispatch a geometry, from the geometry descriptions as the build takes them (the
/// decoded indices and positions in place of the console's formats).
fn write_copies(copies: &Copies, l: &HostList, jobs: &[Job], writes: &[(usize, Arc<Range>)]) {
    l.used_pipeline("[layer: position copies]");
    crate::cardzones::own(l, "layer: position copies for the builds");
    copies.triangles.bind(l);
    let align = |a: u64| (a & !15, (a & 15) as u32);
    let mut written = crate::host::FastSet::default();
    for (k, range) in writes {
        if !written.insert(range.at) {
            // Multiple builds can reuse a BLAS copy in one batch.
            // `BuildBatch` orders AS writes, not these earlier pool dispatches.
            // SAFETY: an open list and the process-lifetime positions pool.
            unsafe { l.list.ResourceBarrier(&[uav_barrier_for(&copies._pool)]) };
            written.clear();
            written.insert(range.at);
        }
        let job = &jobs[*k];
        let geometries = job.geometries.len() as u32;
        let mut first = 0u32;
        // SAFETY: every geometry writes a disjoint part of this held range.
        unsafe {
            l.list
                .SetComputeRootUnorderedAccessView(4, copies.gpu + range.at)
        };
        for (g, d) in job.geometries.iter().enumerate() {
            let triangles = triangles_of(d);
            // SAFETY: triangle descriptions (`geometry` makes only those).
            let t = unsafe { d.Anonymous.Triangles };
            let index_size = match t.IndexFormat {
                DXGI_FORMAT_R16_UINT => 2,
                DXGI_FORMAT_R32_UINT => 4,
                _ => 0,
            };
            // (a view nothing reads, where a geometry has no such buffer: the vertices', or the
            // pool's)
            let any = if t.VertexBuffer.StartAddress != 0 {
                t.VertexBuffer.StartAddress
            } else {
                copies.gpu
            };
            let (vb, vbias) = align(any);
            let (ib, ibias) = align(if index_size != 0 && t.IndexBuffer != 0 {
                t.IndexBuffer
            } else {
                any
            });
            let (tf, tbias) = align(if t.Transform3x4 != 0 {
                t.Transform3x4
            } else {
                any
            });
            let groups = triangles.div_ceil(64).clamp(1, MOST_GROUPS);
            let constants = [
                triangles,
                first,
                g as u32,
                geometries,
                t.VertexFormat.0 as u32,
                t.VertexBuffer.StrideInBytes as u32,
                t.VertexCount,
                vbias,
                index_size,
                ibias,
                u32::from(t.Transform3x4 != 0),
                tbias,
                groups * 64,
                0,
                0,
                0,
            ];
            // SAFETY: an open list; the inputs live while the list holds them (their copies, the
            // call's decode buffer), the pool as long as the process.
            unsafe {
                l.list.SetComputeRoot32BitConstants(
                    0,
                    constants.len() as u32,
                    constants.as_ptr().cast(),
                    0,
                );
                l.list.SetComputeRootShaderResourceView(1, vb);
                l.list.SetComputeRootShaderResourceView(2, ib);
                l.list.SetComputeRootShaderResourceView(3, tf);
                l.list.Dispatch(groups, 1, 1);
            }
            first += triangles;
        }
        l.hold(Box::new(range.clone()));
        POS[X_WRITTEN].fetch_add(1, Ordering::Relaxed);
        POS[X_TRIANGLES].fetch_add(u64::from(first), Ordering::Relaxed);
    }
}

/// Counts (diagnostics) the instances of a top-level build (`described`, as the call read them)
/// whose bottom level has a copy, and those whose bottom level has a host structure without
/// one, by the instance pass's table of (title, host) pairs and the copies' offsets beside it;
/// and those that name no host structure at an address whose structure ended with its memory
/// ([`ENDED`]).
#[cfg(feature = "diagnostics")]
fn count_instances(described: &[[u32; 16]], table: &[u64], offsets: &[u32]) {
    let (mut with, mut without) = (0u64, 0u64);
    let mut unnamed: Vec<u64> = Vec::new();
    for d in described {
        let bottom = u64::from(d[14]) | u64::from(d[15]) << 32;
        if bottom == 0 {
            continue;
        }
        // (the table's title addresses are sorted, as the pass searches them)
        let (mut lo, mut hi) = (0, offsets.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if table[2 * mid] < bottom {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo < offsets.len() && table[2 * lo] == bottom {
            if offsets[lo] != NONE {
                with += 1;
            } else {
                without += 1;
            }
        } else {
            unnamed.push(bottom);
        }
    }
    POS[X_WITH].fetch_add(with, Ordering::Relaxed);
    POS[X_WITHOUT].fetch_add(without, Ordering::Relaxed);
    if !unnamed.is_empty() {
        let n = self::with(&ENDED, |e| {
            unnamed.iter().filter(|a| e.contains_key(a)).count()
        });
        C[C_NAMED_ENDED].fetch_add(n as u64, Ordering::Relaxed);
    }
}

fn uav_barrier() -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                pResource: std::mem::ManuallyDrop::new(None),
            }),
        },
    }
}

fn uav_barrier_for(resource: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                // SAFETY: borrowed pointer; barrier does not release it (same as host::transition).
                pResource: unsafe { std::mem::transmute_copy(resource) },
            }),
        },
    }
}

/// One scoped UAV barrier per distinct resource in `resources`, in first-seen order; one
/// global UAV barrier instead once a 33rd distinct resource comes. The global one orders
/// everything the scoped ones would (a superset, no hazard), and it bounds both the barrier
/// list of a large rehydrate burst and the search of what was seen. Ported from
/// skuza-oss/vodka da49dd6 (GPL-3.0-or-later).
fn scoped_uav_barriers<'a>(
    resources: impl IntoIterator<Item = &'a ID3D12Resource>,
) -> Vec<D3D12_RESOURCE_BARRIER> {
    const MOST_SCOPED: usize = 32;
    let mut seen: smallvec::SmallVec<[*mut core::ffi::c_void; MOST_SCOPED]> =
        smallvec::SmallVec::new();
    let mut barriers = Vec::new();
    for resource in resources {
        let ptr = resource.as_raw();
        if !seen.contains(&ptr) {
            if barriers.len() == MOST_SCOPED {
                return vec![uav_barrier()];
            }
            seen.push(ptr);
            barriers.push(uav_barrier_for(resource));
        }
    }
    barriers
}

/// Scoped UAV barriers for every distinct resource in `resources`, falling back to a single
/// global UAV barrier when no specific resource is known.
fn uav_barriers_or_global<'a>(
    resources: impl IntoIterator<Item = &'a ID3D12Resource>,
) -> Vec<D3D12_RESOURCE_BARRIER> {
    let barriers = scoped_uav_barriers(resources);
    if barriers.is_empty() {
        vec![uav_barrier()]
    } else {
        barriers
    }
}

/// Deduplicated host buffer handles for every `Ok(title_va)` entry in `scratch_at`,
/// matched via `lookup`. Returns `(resources, unscoped)` where `unscoped` is `true`
/// only when a title-scratch VA had no resolved buffer resource.
fn resolve_title_scratch_resources<'a>(
    scratch_at: &[Result<u64, u64>],
    mut lookup: impl FnMut(u64) -> Option<&'a ID3D12Resource>,
) -> (smallvec::SmallVec<[&'a ID3D12Resource; 4]>, bool) {
    let mut resources: smallvec::SmallVec<[&'a ID3D12Resource; 4]> = smallvec::SmallVec::new();
    for &at in scratch_at {
        let Ok(title_va) = at else { continue };
        let Some(res) = lookup(title_va) else {
            return (smallvec::SmallVec::new(), true);
        };
        let ptr = res.as_raw();
        if !resources.iter().any(|r| r.as_raw() == ptr) {
            resources.push(res);
        }
    }
    (resources, false)
}

/// Batches `POSTBUILD_INFO_COMPACTED_SIZE` queries out of individual
/// `BuildRaytracingAccelerationStructure` calls so multi-BLAS builds run in parallel,
/// emitting one `EmitRaytracingAccelerationStructurePostbuildInfo` call per contiguous
/// `slot.index` run right after the build batch's UAV barrier.
#[derive(Default)]
struct PostbuildQueryBatch {
    vas: smallvec::SmallVec<[u64; 16]>,
    slots: smallvec::SmallVec<[u32; 16]>,
}

impl PostbuildQueryBatch {
    #[inline]
    fn push(&mut self, source_va: u64, slot_index: u32) {
        self.vas.push(source_va);
        self.slots.push(slot_index);
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.vas.is_empty()
    }

    fn drain_runs(&mut self, mut emit: impl FnMut(u32, &[u64])) {
        debug_assert_eq!(self.vas.len(), self.slots.len());
        let len = self.slots.len();
        let mut start = 0;
        while start < len {
            let base_slot = self.slots[start];
            let mut end = start + 1;
            while end < len && self.slots[end - 1].checked_add(1) == Some(self.slots[end]) {
                end += 1;
            }
            emit(base_slot, &self.vas[start..end]);
            start = end;
        }
        self.vas.clear();
        self.slots.clear();
    }

    /// Emits all queued compacted-size queries onto `l4` into `post_gpu`.
    ///
    /// # Safety
    /// `l4` must be open, a UAV barrier ordering the builds of all queued source ASes must
    /// have just been recorded, and `post_gpu` must hold `(slot + 1) * 8` bytes in UAV state.
    unsafe fn emit(&mut self, l4: &ID3D12GraphicsCommandList4, post_gpu: u64) {
        if self.is_empty() {
            return;
        }
        self.drain_runs(|base_slot, source_vas| {
            let desc = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
                DestBuffer: post_gpu + 8 * u64::from(base_slot),
                InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
            };
            // SAFETY: guaranteed by caller contract above.
            unsafe { l4.EmitRaytracingAccelerationStructurePostbuildInfo(&desc, source_vas) };
        });
    }
}

/// The UAV barriers that order AS builds against preceding or subsequent work:
/// scoped to destinations, layer or title scratch and any extra post-build inputs,
/// falling back to a global barrier only when `unscoped_title_scratch` is set, no
/// specific resource is known, or distinct resources exceed `MOST_SCOPED`.
fn build_barriers<'a>(
    resources: &'a [ID3D12Resource],
    scratch: Option<&'a ID3D12Resource>,
    unscoped_title_scratch: bool,
    extras: impl IntoIterator<Item = &'a ID3D12Resource>,
) -> Vec<D3D12_RESOURCE_BARRIER> {
    if unscoped_title_scratch {
        return vec![uav_barrier()];
    }
    // Count auxiliary and title-scratch buffers towards the same cap. Once the
    // global barrier is needed, the iterator stops asking for host shapes.
    uav_barriers_or_global(resources.iter().chain(scratch).chain(extras))
}

// ---- our passes ----

/// A compute pass of ours.
struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

impl Pass {
    fn bind(&self, l: &HostList) {
        // SAFETY: an open list; the objects live as long as the process.
        unsafe {
            l.list.SetComputeRootSignature(&self.root);
            l.list.SetPipelineState(&self.pso);
        }
    }
}

/// Root parameters: `constants` constants at b0, then root SRVs and UAVs from register 0 each.
struct RootShape {
    constants: u32,
    srvs: u32,
    uavs: u32,
}

/// Deduplicated resources needing a UAV barrier ahead of
/// `CopyRaytracingAccelerationStructure` and its optional positions-pool copy
/// (ported from LarpCity #5484 / VODKA Wave 8).
fn pre_copy_uav_targets<T: Copy + Eq>(from: T, dest: T, pool: Option<T>) -> ([T; 3], usize) {
    let mut out = [from; 3];
    let mut len = 1;
    if dest != from {
        out[len] = dest;
        len += 1;
    }
    if let Some(p) = pool
        && !out[..len].contains(&p)
    {
        out[len] = p;
        len += 1;
    }
    (out, len)
}

#[cfg(test)]
mod pre_copy_uav_targets_tests {
    #[test]
    fn pre_copy_uav_targets_deduplicates_shared_resources() {
        use super::pre_copy_uav_targets;
        let (t, n) = pre_copy_uav_targets(1u32, 2, Some(3));
        assert_eq!(&t[..n], &[1, 2, 3]);
        let (t, n) = pre_copy_uav_targets(1u32, 2, None);
        assert_eq!(&t[..n], &[1, 2]);
        let (t, n) = pre_copy_uav_targets(1u32, 1, Some(3));
        assert_eq!(&t[..n], &[1, 3]);
        let (t, n) = pre_copy_uav_targets(1u32, 1, None);
        assert_eq!(&t[..n], &[1]);
    }

    #[test]
    fn decode_and_positions_shaders_compile() {
        use super::{D3DCompile, DECODE, ID3DBlob, PCSTR, POSITIONS, s};
        for (name, src) in [("DECODE", DECODE), ("POSITIONS", POSITIONS)] {
            let mut code: Option<ID3DBlob> = None;
            let mut errors: Option<ID3DBlob> = None;
            // SAFETY: static source string and entry/target literals live for the call.
            let res = unsafe {
                D3DCompile(
                    src.as_ptr().cast(),
                    src.len(),
                    PCSTR::null(),
                    None,
                    None,
                    s!("main"),
                    s!("cs_5_1"),
                    0,
                    0,
                    &mut code,
                    Some(&mut errors),
                )
            };
            assert!(res.is_ok(), "{name} shader failed to compile: {res:?}");
            let blob = code.expect("compiled DXBC blob");
            // SAFETY: valid COM blob returned by D3DCompile.
            assert!(unsafe { blob.GetBufferSize() } > 0);
        }
    }
}

const DECODE_ROOT: RootShape = RootShape {
    constants: 5,
    srvs: 1,
    uavs: 1,
};
const POSITIONS_ROOT: RootShape = RootShape {
    constants: 4,
    srvs: 1,
    uavs: 1,
};
/// [`INSTANCES`]: the copies' offsets beside the table (t2), the instance array (u2).
const INSTANCES_ROOT: RootShape = RootShape {
    constants: 4,
    srvs: 3,
    uavs: 3,
};
const TRIANGLES_ROOT: RootShape = RootShape {
    constants: 16,
    srvs: 3,
    uavs: 1,
};
const COPY_ROOT: RootShape = RootShape {
    constants: 4,
    srvs: 0,
    uavs: 1,
};

/// One of our passes, `source` compiled for a root signature of `shape`.
fn pass(device: &ID3D12Device, what: &str, source: &str, shape: &RootShape) -> Option<Pass> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // D3DCOMPILE_OPTIMIZATION_LEVEL3 = 1 << 15 (0x8000).
    const OPT_LEVEL3: u32 = 1 << 15;
    // SAFETY: the source and names live through the call; out pointers ours.
    let compiled = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            PCSTR::null(),
            None,
            None,
            s!("main"),
            s!("cs_5_1"),
            OPT_LEVEL3,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if compiled.is_err() {
        let text = errors.map(|e| {
            // SAFETY: the blob's own bytes.
            let b = unsafe {
                std::slice::from_raw_parts(e.GetBufferPointer().cast::<u8>(), e.GetBufferSize())
            };
            String::from_utf8_lossy(b).into_owned()
        });
        tracing::warn!(
            what,
            errors = text.unwrap_or_default(),
            "host ray tracing: a pass of ours does not compile"
        );
        return None;
    }
    let code = code?;
    let mut params = vec![crate::host::root_param_constants(0, shape.constants)];
    params.extend(
        (0..shape.srvs)
            .map(|r| crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, r)),
    );
    params.extend(
        (0..shape.uavs)
            .map(|r| crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, r)),
    );
    let root = crate::host::root_signature_from_params(device, &params).ok()?;
    // SAFETY: the blob's own bytes; the root signature outlives the call.
    let pso = unsafe {
        let bytes =
            std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
        device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: bytes.as_ptr().cast(),
                BytecodeLength: bytes.len(),
            },
            ..Default::default()
        })
    };
    match pso {
        Ok(pso) => Some(Pass { root, pso }),
        Err(e) => {
            tracing::warn!(what, error = %e, "host ray tracing: a pass of ours has no pipeline");
            None
        }
    }
}

/// Immutable streamed format-53 inputs only. The system address indexes
/// pager releases, never identity. A fresh piece token is required on every
/// lookup, including after a refill or a GPU write at the same address.
mod packed_cache {
    use super::*;
    use crate::pieces::{self, PieceToken};
    use std::mem::size_of_val;

    const MAX_ENTRIES: usize = 8192;
    const MAX_BYTES: usize = 32 << 20;
    const MAX_SPAN: u64 = 2 << 20;
    const MAX_TRIANGLES: u32 = 65536;

    fn enabled() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| vx_core::switch::on_unless_off("REVIVE_RT_PACKED_INDEX_CACHE"))
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub(super) struct Span {
        system: u64,
        pub token: PieceToken,
        pub estimate: u64,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    struct Layout {
        triangles: u32,
        vertices: u32,
        swap: bool,
    }

    struct Entry {
        span: Span,
        serial: u64,
        flat: Option<(Layout, Arc<[u16]>)>,
    }

    #[derive(Default)]
    struct Cache {
        by_system: BTreeMap<u64, Entry>,
        fifo: BTreeSet<(u64, u64)>,
        serial: u64,
        bytes: usize,
    }

    impl Cache {
        fn remove(&mut self, system: u64) {
            if let Some(entry) = self.by_system.remove(&system) {
                self.fifo.remove(&(entry.serial, system));
                if let Some((_, data)) = entry.flat {
                    self.bytes -= size_of_val(&*data);
                }
            }
        }

        fn trim(&mut self) {
            while self.bytes > MAX_BYTES || self.by_system.len() > MAX_ENTRIES {
                let Some(&(_, system)) = self.fifo.first() else {
                    break;
                };
                self.remove(system);
            }
        }

        fn insert(&mut self, span: Span) {
            if self
                .by_system
                .get(&span.system)
                .is_some_and(|e| e.span == span)
            {
                return;
            }
            self.remove(span.system);
            self.serial = self.serial.wrapping_add(1);
            self.fifo.insert((self.serial, span.system));
            self.by_system.insert(
                span.system,
                Entry {
                    span,
                    serial: self.serial,
                    flat: None,
                },
            );
            self.trim();
        }

        fn release(&mut self, from: u64, to: u64) {
            // Include spans starting before the freed pages, even if several overlap.
            let remove: Vec<_> = self
                .by_system
                .range(from.saturating_sub(MAX_SPAN)..to)
                .filter(|(at, entry)| at.saturating_add(entry.span.token.len) > from)
                .map(|(&at, _)| at)
                .collect();
            for system in remove {
                self.remove(system);
            }
        }
    }

    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();

    fn cache() -> std::sync::MutexGuard<'static, Cache> {
        CACHE
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn released(from: u64, to: u64) {
        if let Some(cache) = CACHE.get() {
            cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .release(from, to);
        }
    }

    /// The span is useful even for jobs skipped by the standing BLAS cache.
    /// Only promote repeated spans to flat indices, after those skips.
    pub(super) fn span(ib: u64) -> (u64, u64, Option<Span>) {
        if enabled()
            && let Some(header) = pieces::immutable_token(ib, 12)
            && let Some(system) = pieces::token_system(header)
        {
            if let Some(entry) = cache().by_system.get(&system)
                && entry.span.token
                    == (PieceToken {
                        len: entry.span.token.len,
                        ..header
                    })
            {
                return (entry.span.estimate, entry.span.token.len, Some(entry.span));
            }
            let (estimate, complete) = crate::bvh::packed_span_at(system);
            let len = pieces::clamp_packed_len(ib, estimate);
            let token = PieceToken { len, ..header };
            if complete && len <= MAX_SPAN {
                let mut c = cache();
                if pieces::token_still_valid(token) {
                    c.insert(Span {
                        system,
                        token,
                        estimate,
                    });
                }
            }
            return (estimate, len, None);
        }
        let estimate = crate::bvh::packed_indices(ib);
        (estimate, pieces::clamp_packed_len(ib, estimate), None)
    }

    /// Same triangle order, winding and inactive triangles as DECODE. Never
    /// read the conservative tail beyond the piece. A missing referenced
    /// halfword leaves the entire geometry on the original GPU path.
    fn decode(bytes: &[u8], layout: Layout) -> Option<Arc<[u16]>> {
        let word = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
        let blocks = (word(0)? & 0x1ffff) as usize;
        let words = word(4)? as usize;
        let first = 12 + blocks * 16;
        let indices = first.checked_add(words.checked_mul(4)?)?;
        let stream = bytes.get(indices..)?;
        let mut flat = vec![0u16; layout.triangles.div_ceil(2) as usize * 6];
        for (i, dst) in flat
            .chunks_exact_mut(3)
            .take(words.min(layout.triangles as usize))
            .enumerate()
        {
            let tri = word(first + 4 * i)?;
            let id = (tri >> 21) as usize;
            if id >= blocks {
                continue;
            }
            let rec = 12 + id * 16;
            let base = ((word(rec)? << 2) & 0x10000) | (word(rec + 4)? & 0xffff);
            let index = |shift: u32| {
                let off = 2 * (base + ((tri >> shift) & 127)) as usize;
                Some(u16::from_le_bytes(
                    stream.get(off..off + 2)?.try_into().ok()?,
                ))
            };
            let mut corners = [index(0)?, index(7)?, index(14)?];
            if corners.iter().any(|&v| u32::from(v) >= layout.vertices) {
                continue;
            }
            if layout.swap {
                corners.swap(0, 2);
            }
            dst.copy_from_slice(&corners);
        }
        Some(flat.into())
    }

    fn flat(span: Span, layout: Layout) -> Option<Arc<[u16]>> {
        if !(1..=MAX_TRIANGLES).contains(&layout.triangles)
            || !pieces::token_still_valid(span.token)
        {
            return None;
        }
        {
            let c = cache();
            let entry = c.by_system.get(&span.system)?;
            if entry.span != span {
                return None;
            }
            if let Some((saved, data)) = &entry.flat {
                return (*saved == layout).then(|| data.clone());
            }
        }
        let mut bytes = vec![0; span.token.len as usize];
        if !crate::host::read_title(span.system as *const u8, &mut bytes) {
            return None;
        }
        let data = decode(&bytes, layout)?;
        let mut c = cache();
        let entry = c.by_system.get_mut(&span.system)?;
        if entry.span != span || !pieces::token_still_valid(span.token) {
            return None;
        }
        if entry.flat.is_none() {
            entry.flat = Some((layout, data.clone()));
            c.bytes += size_of_val(&*data);
            c.trim();
        }
        Some(data)
    }

    pub(super) fn place(list: &HostList, job: &mut Job) {
        if job.packed.is_empty()
            || job.decodes.is_empty()
            || job.flags & (ALLOW_UPDATE | PERFORM_UPDATE) != 0
        {
            return;
        }
        let mut cursor = 0;
        job.decodes.retain(|&(g, _, triangles, swap, _)| {
            let Some(&span) = next_indexed(&job.packed, &mut cursor, g) else {
                return true;
            };
            // SAFETY: only triangle geometry descriptions have decode entries.
            let vertices = unsafe { job.geometries[g].Anonymous.Triangles.VertexCount };
            let Some(data) = flat(
                span,
                Layout {
                    triangles,
                    vertices,
                    swap,
                },
            ) else {
                return true;
            };
            let len = size_of_val(&*data);
            let Some((gpu, dst)) = list.scratch(len as u64) else {
                return true;
            };
            // SAFETY: a private list-owned mapped upload slice of len bytes.
            unsafe { std::ptr::copy_nonoverlapping(data.as_ptr().cast::<u8>(), dst, len) };
            job.geometries[g].Anonymous.Triangles.IndexBuffer = gpu;
            false
        });
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use pieces::test_support::TestPiecesScope;

        fn fixture(blocks: usize, words: usize) -> Vec<u8> {
            let mut bytes = vec![0; 12 + blocks * 16];
            bytes[..4].copy_from_slice(&(blocks as u32).to_le_bytes());
            bytes[4..8].copy_from_slice(&(words as u32).to_le_bytes());
            for i in 0..words {
                let t = (((i % blocks) as u32) << 21) | 2 | (1 << 7);
                bytes.extend_from_slice(&t.to_le_bytes());
            }
            for i in 0..130u16 {
                bytes.extend_from_slice(&(i + 11).to_le_bytes());
            }
            bytes
        }

        #[test]
        fn decode_preserves_primitive_order_swap_and_degenerate_rules() {
            let mut bytes = fixture(2, 3);
            // Block one starts at index four. The last triangle references an invalid block.
            bytes[32] = 4;
            bytes[52..56].copy_from_slice(&(2u32 << 21).to_le_bytes());
            let layout = Layout {
                triangles: 3,
                vertices: 18,
                swap: false,
            };
            assert_eq!(
                &*decode(&bytes, layout).unwrap(),
                &[13, 12, 11, 17, 16, 15, 0, 0, 0, 0, 0, 0]
            );
            let narrow = Layout {
                triangles: 4,
                vertices: 17,
                swap: true,
            };
            assert_eq!(
                &*decode(&bytes, narrow).unwrap(),
                &[11, 12, 13, 0, 0, 0, 0, 0, 0, 0, 0, 0]
            );
            assert!(decode(&bytes[..60], layout).is_none());
            bytes[13] = 0x40;
            assert!(decode(&bytes, layout).is_none());
            bytes.resize(56 + 2 * 65536, 0);
            bytes.extend_from_slice(&[1, 0, 2, 0, 3, 0]);
            assert_eq!(&decode(&bytes, layout).unwrap()[..3], &[3, 2, 1]);
        }

        #[test]
        fn immutable_span_and_flat_indices_follow_fill_release_and_reuse() {
            let mut scope = TestPiecesScope::new();
            let mut bytes = fixture(2, 5);
            bytes.truncate(bytes.len() - 230);
            let sys = bytes.as_ptr() as usize;
            let ib = scope.add_placed(0x4104, sys, bytes.len());
            let layout = Layout {
                triangles: 5,
                vertices: 20,
                swap: false,
            };
            let (estimate, len, first) = span(ib);
            assert!(first.is_none());
            assert_eq!(estimate, crate::bvh::packed_indices(ib));
            assert_eq!(len, bytes.len() as u64);
            if !enabled() {
                assert!(span(ib).2.is_none());
                return;
            }
            let hit = span(ib).2.unwrap();
            let old = flat(hit, layout).unwrap();
            assert!(Arc::ptr_eq(&old, &flat(hit, layout).unwrap()));
            assert!(
                flat(
                    hit,
                    Layout {
                        swap: true,
                        ..layout
                    }
                )
                .is_none()
            );
            assert!(
                flat(
                    hit,
                    Layout {
                        vertices: 12,
                        ..layout
                    }
                )
                .is_none()
            );
            bytes[64] = 8;
            pieces::filled(sys, bytes.len());
            assert!(flat(hit, layout).is_none());
            assert!(span(ib).2.is_none());
            let next = span(ib).2.unwrap();
            assert_eq!(&flat(next, layout).unwrap()[..3], &[13, 12, 8]);
            released(sys as u64 + 1, sys as u64 + 2);
            assert!(!cache().by_system.contains_key(&(sys as u64)));
            assert!(span(ib).2.is_none());
            pieces::released(sys, bytes.len());
            assert!(flat(next, layout).is_none());
            let new_ib = scope.add_placed(0x4104, sys, bytes.len());
            assert!(span(new_ib).2.is_none());
            let new_hit = span(new_ib).2.unwrap();
            assert_ne!(new_hit.token.piece_id, next.token.piece_id);
            pieces::gpu_written(new_ib, 4);
            assert!(flat(new_hit, layout).is_none());
            released(sys as u64, (sys + bytes.len()) as u64);
        }

        #[test]
        fn eviction_limits_entries_and_decoded_bytes() {
            let mut c = Cache::default();
            let token = PieceToken {
                piece_id: 1,
                fill_gen: 1,
                sub_offset: 0,
                len: 256,
            };
            for system in 0..=MAX_ENTRIES as u64 {
                c.insert(Span {
                    system,
                    token,
                    estimate: 256,
                });
            }
            assert_eq!(c.fifo.len(), MAX_ENTRIES);
            assert!(!c.by_system.contains_key(&0));
            let layout = Layout {
                triangles: 1,
                vertices: 4,
                swap: false,
            };
            let data: Arc<[u16]> = vec![0; 1024 * 64].into();
            for entry in c.by_system.values_mut().take(257) {
                entry.flat = Some((layout, data.clone()));
                c.bytes += size_of_val(&*data);
            }
            c.trim();
            assert_eq!(c.bytes, MAX_BYTES);
            c.release(0, u64::MAX);
            assert!(c.fifo.is_empty() && c.by_system.is_empty() && c.bytes == 0);
        }

        #[test]
        #[ignore = "release microbenchmark of immutable packed piece lookups"]
        fn benchmark_packed_cache() {
            use std::{hint::black_box, time::Instant};
            let mut scope = TestPiecesScope::new();
            for (blocks, triangles) in [(8, 512), (128, 8192), (512, 32768)] {
                let bytes = fixture(blocks, triangles);
                let sys = bytes.as_ptr() as usize;
                let ib = scope.add_placed(0x4105, sys, bytes.len());
                let layout = Layout {
                    triangles: triangles as u32,
                    vertices: 512,
                    swap: false,
                };
                let timed = |count, run: &mut dyn FnMut()| {
                    let start = Instant::now();
                    for _ in 0..count {
                        run();
                    }
                    start.elapsed().as_secs_f64() * 1e9 / f64::from(count)
                };
                let _ = span(ib);
                let hit = span(ib).2.unwrap();
                let _ = flat(hit, layout).unwrap();
                let mut upload = vec![0u16; triangles * 3];
                let walk = timed(50000, &mut || {
                    let n = crate::bvh::packed_indices(black_box(ib));
                    let len = pieces::clamp_packed_len(ib, n);
                    black_box(pieces::immutable_token(ib, len));
                });
                let cached = timed(50000, &mut || {
                    black_box(span(black_box(ib)));
                });
                let unpack = timed(500, &mut || {
                    black_box(decode(black_box(&bytes), layout).unwrap());
                });
                let reuse = timed(5000, &mut || {
                    let data = flat(hit, layout).unwrap();
                    black_box(&mut upload).copy_from_slice(&data);
                });
                eprintln!(
                    "{blocks} blocks {triangles} triangles ns/op: walk {walk:.1} span {cached:.1} decode {unpack:.1} flat+copy {reuse:.1}"
                );
                released(sys as u64, (sys + bytes.len()) as u64);
            }
        }
    }
}

/// The bytes [`DECODE`] writes for `triangles` triangles, on 256 bytes: 12 a pair.
fn decoded_indices(triangles: u32) -> u64 {
    (u64::from(triangles.div_ceil(2)) * 12).next_multiple_of(256)
}

/// The console's packed index buffer (DXGI format 53) as 16-bit
/// indices (R16_UINT, what the title's prebuilds are told; an index is one of the buffer's
/// 16-bit values), in triangle order, one pair of triangles a thread: the pair's six indices are
/// three whole dwords at 12 bytes a pair, so no two threads write one dword (a store to a
/// `RWByteAddressBuffer` is of dwords). The last pair of an odd count has a second triangle of
/// 0 0 0, past the build's index count. At `bias` bytes into t0: a 12-byte header (dword 0 bits
/// 16:0 the block records, dword 1 the triangle dwords), the 16-byte block records, a dword per
/// triangle (corners in bits 6:0, 13:7, 20:14, block in 31:21), then the 16-bit indices; a
/// block's base in indices is its record's dword 0 bit 14 << 16 | dword 1 bits 15:0. A triangle
/// past the triangle dwords is 0 0 0. `swap`: corners 0 and 2 change places (the geometry's
/// stride bit 15).
// Bounds-checked meshlet index decode (ported from LarpCity #2004 / VODKA Wave 8).
const DECODE: &str = r"
cbuffer C : register(b0) { uint triangles; uint swap; uint bias; uint vertex_count; uint ib_bytes; };
ByteAddressBuffer ib : register(t0);
RWByteAddressBuffer outb : register(u0);
uint u16at(uint o) {
    uint a = bias + o;
    uint w = ib.Load(a & ~3u);
    return (w >> ((a & 2u) * 8u)) & 0xFFFFu;
}
uint3 corners(uint t, uint first, uint words, uint blocks, uint at) {
    if (t >= triangles || t >= words) return uint3(0u, 0u, 0u);
    uint tri = ib.Load(bias + first + 4u * t);
    uint id = tri >> 21;
    if (id >= blocks) return uint3(0u, 0u, 0u);
    uint2 rec = ib.Load2(bias + 12u + 16u * id);
    uint base = (((rec.x >> 14) & 1u) << 16) | (rec.y & 0xFFFFu);
    uint c0 = tri & 0x7Fu;
    uint c1 = (tri >> 7) & 0x7Fu;
    uint c2 = (tri >> 14) & 0x7Fu;
    if (swap != 0u) { uint c = c0; c0 = c2; c2 = c; }
    uint max_c = max(c0, max(c1, c2));
    uint max_off = 2u * (base + max_c);
    uint stream_bytes = ib_bytes - at;
    if (stream_bytes < 4u || (max_off & ~3u) > stream_bytes - 4u) return uint3(0u, 0u, 0u);
    uint3 v = uint3(u16at(at + 2u * (base + c0)), u16at(at + 2u * (base + c1)), u16at(at + 2u * (base + c2)));
    if (v.x >= vertex_count || v.y >= vertex_count || v.z >= vertex_count) {
        return uint3(0u, 0u, 0u);
    }
    return v;
}
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint p = id.x;
    if (2u * p >= triangles) return;
    uint2 hdr = ib.Load2(bias);
    uint blocks = hdr.x & 0x1FFFFu;
    uint words = hdr.y;
    uint first = 12u + 16u * blocks;
    if (vertex_count == 0u || first > ib_bytes || words > ((ib_bytes - first) >> 2)) {
        outb.Store3(12u * p, uint3(0u, 0u, 0u));
        return;
    }
    uint at = first + 4u * words;
    uint3 a = corners(2u * p, first, words, blocks, at);
    uint3 b = corners(2u * p + 1u, first, words, blocks, at);
    outb.Store3(12u * p, uint3(a.x | (a.y << 16), a.z | (b.x << 16), b.y | (b.z << 16)));
}
";

/// Bytes of vertex format 16's header before the vertex buffer ([`POSITIONS`]).
const HEADER: u64 = 32;

/// [`POSITIONS`] on the CPU, for the report: one vertex (dwords `d0`, `d1`) with its geometry's
/// header (8 dwords).
#[cfg(feature = "diagnostics")]
fn quantised(header: &[u32; 8], d0: u32, d1: u32) -> [f64; 3] {
    let q = [d0 >> 8, ((d1 & 0xFFFF) << 8) | (d0 & 0xFF), d1 >> 16];
    let p: [f32; 3] = std::array::from_fn(|i| {
        q[i] as f32 * f32::from_bits(header[4 + i]) + f32::from_bits(header[i])
    });
    let p = p.map(f64::from);
    match header[3] {
        0 => [p[2], p[1], p[0]],
        1 => [p[1], p[2], p[0]],
        _ => p,
    }
}

/// The console's vertex format 16, a quantised position of 8 bytes, as the console's builder
/// decodes it (`LeafRehydration` block 404), written as R32G32B32_FLOAT
/// for every vertex of a geometry, one vertex a thread. [`HEADER`] bytes before the vertex
/// buffer (at `bias` bytes into t0): the offset (3 floats) and a mode dword, then the scale (3
/// floats) at -16. A vertex is two dwords d0, d1 at the stride's step: a = d0 bits 31:8, b = d1
/// bits 15:0 << 8 | d0 bits 7:0, c = d1 bits 31:16, as unsigned integers;
/// p = (a, b, c) * scale + offset per component. The mode orders p's components as x, y, z:
/// 0 (p2, p1, p0), 1 (p1, p2, p0), any other (p0, p1, p2).
const POSITIONS: &str = r"
cbuffer C : register(b0) { uint vertices; uint stride; uint bias; uint unused; };
ByteAddressBuffer vb : register(t0);
RWByteAddressBuffer outb : register(u0);
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint v = id.x;
    if (v >= vertices) return;
    uint4 head = vb.Load4(bias);
    float3 offset = asfloat(head.xyz);
    float3 scale = asfloat(vb.Load3(bias + 16u));
    uint2 d = vb.Load2(bias + 32u + stride * v);
    float3 q = float3(float(d.x >> 8), float(((d.y & 0xFFFFu) << 8) | (d.x & 0xFFu)), float(d.y >> 16));
    float3 p = q * scale + offset;
    float3 o = head.w == 0u ? p.zyx : (head.w == 1u ? p.yzx : p);
    uint3 u = asuint(o);
    uint3 m = u & 0x7FFFFFFFu;
    // Map NaN, +/-Inf, or |coord| > 1e10 (0x501502F9) to quiet NaN (DXR inactive triangle,
    // ported from LarpCity #2004 / VODKA Wave 8).
    if (m.x > 0x501502F9u || m.y > 0x501502F9u || m.z > 0x501502F9u) {
        u = uint3(0x7FC00000u, 0x7FC00000u, 0x7FC00000u);
    }
    outb.Store3(12u * v, u);
}
";

/// The title's instance descriptions (64 bytes, the bottom level's title address at +56) with
/// that address replaced by its host structure's, found in the table of (title, host) pairs
/// sorted by title address, and with the flags byte (+55) cut to the four D3D12 instance flags
/// (the title's `rt_instance_flags_to_d3d12` can set 0xC0 there, which is no D3D12 flag). An instance whose structure is not there gets mask 0 and no
/// structure (it stays in its place, so instance indices do not move), and is counted.
///
/// Beside the table, a dword an entry (t2), the pool
/// offset of the entry's copy or [`NONE`]; instance i's goes to dword i of the instance array
/// (u2), [`NONE`] for an instance that names no bottom level or one with no host structure.
const INSTANCES: &str = r"
cbuffer C : register(b0) { uint count; uint hash_mask; uint bias; uint count_misses; };
ByteAddressBuffer src : register(t0);
ByteAddressBuffer table : register(t1);
RWByteAddressBuffer outb : register(u0);
RWByteAddressBuffer misses : register(u1);
ByteAddressBuffer copies : register(t2);
RWByteAddressBuffer arrayb : register(u2);
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint i = id.x;
    if (i >= count) return;
    uint at = bias + 64u * i;
    uint4 d0 = src.Load4(at);
    uint4 d1 = src.Load4(at + 16u);
    uint4 d2 = src.Load4(at + 32u);
    uint4 d3 = src.Load4(at + 48u);
    // Of the flags byte only the four D3D12 instance flags: the title's can hold 0xC0.
    d3.y &= 0x0FFFFFFFu;
    uint2 blas = d3.zw;
    uint copy = 4294967295u;
    if (blas.x != 0u || blas.y != 0u) {
        bool found = false;
        if (hash_mask != 0u) {
            uint h = ((blas.x >> 8u) | (blas.y << 24u)) ^ (blas.y >> 8u);
            h ^= h >> 16u;
            h *= 0x7FEB352Du;
            h ^= h >> 15u;
            h *= 0x846CA68Bu;
            h ^= h >> 16u;
            uint slot = h & hash_mask;
            [loop]
            while (true) {
                uint4 entry = table.Load4(16u * slot);
                if (entry.x == blas.x && entry.y == blas.y) {
                    d3.zw = entry.zw;
                    copy = copies.Load(4u * slot);
                    found = true;
                    break;
                }
                if (entry.x == 0u && entry.y == 0u) {
                    break;
                }
                slot = (slot + 1u) & hash_mask;
            }
        }
        if (!found) {
            d3.x &= 0x00FFFFFFu;
            d3.zw = uint2(0u, 0u);
            if (count_misses != 0u) {
                uint was;
                misses.InterlockedAdd(0, 1u, was);
            }
        }
    }
    outb.Store4(64u * i, d0);
    outb.Store4(64u * i + 16u, d1);
    outb.Store4(64u * i + 32u, d2);
    outb.Store4(64u * i + 48u, d3);
    arrayb.Store(4u * i, copy);
}
";

/// A bottom level's copy of its triangles' positions ([`Range`]), one geometry a dispatch,
/// from the inputs its build reads: vertices at `vbias` bytes into t0 (stride, count, the DXGI
/// format the build takes: the decoded format 16 is R32G32B32_FLOAT), indices at `ibias` into
/// t1 (2 or 4 bytes; 0: none, the vertices in threes), the Transform3x4 at `tbias` into t2
/// (when `transform`), into u0 from the range's start. A vertex is decoded as D3D12 reads it:
/// UNORM n / (2^b - 1), SNORM max(n / (2^(b-1) - 1), -1), a two-component format's z 0, a
/// fourth component not read. An index past the vertices reads the last vertex (a root view
/// has no bounds). Thread 0 writes the geometry's dword of the header (and the first
/// geometry's the count, the last's the total); the threads step by `threads`.
const TRIANGLES: &str = r"
cbuffer C : register(b0) {
    uint triangles; uint first; uint geometry; uint geometries;
    uint format; uint stride; uint vertices; uint vbias;
    uint index_size; uint ibias; uint transform; uint tbias;
    uint threads; uint unused0; uint unused1; uint unused2;
};
ByteAddressBuffer vb : register(t0);
ByteAddressBuffer ib : register(t1);
ByteAddressBuffer tf : register(t2);
RWByteAddressBuffer outb : register(u0);
uint3 half3_at(uint a) {
    uint2 w = vb.Load2(a & ~3u);
    if ((a & 2u) == 0u) return uint3(w.x & 0xFFFFu, w.x >> 16u, w.y & 0xFFFFu);
    return uint3(w.x >> 16u, w.y & 0xFFFFu, w.y >> 16u);
}
uint2 half2_at(uint a) {
    uint2 w = vb.Load2(a & ~3u);
    if ((a & 2u) == 0u) return uint2(w.x & 0xFFFFu, w.x >> 16u);
    return uint2(w.x >> 16u, w.y & 0xFFFFu);
}
uint3 byte3_at(uint a) {
    uint2 w = vb.Load2(a & ~3u);
    uint sh = (a & 3u) * 8u;
    uint lo = (sh == 0u) ? w.x : ((w.x >> sh) | (w.y << (32u - sh)));
    return uint3(lo & 0xFFu, (lo >> 8u) & 0xFFu, (lo >> 16u) & 0xFFu);
}
uint2 byte2_at(uint a) {
    uint2 w = vb.Load2(a & ~3u);
    uint sh = (a & 3u) * 8u;
    uint lo = (sh == 0u) ? w.x : ((w.x >> sh) | (w.y << (32u - sh)));
    return uint2(lo & 0xFFu, (lo >> 8u) & 0xFFu);
}
float3 unorm16_3(uint3 h) { return float3(h) * (1.0 / 65535.0); }
float2 unorm16_2(uint2 h) { return float2(h) * (1.0 / 65535.0); }
float3 snorm16_3(uint3 h) { return max(float3(asint(h << 16u) >> 16) * (1.0 / 32767.0), -1.0); }
float2 snorm16_2(uint2 h) { return max(float2(asint(h << 16u) >> 16) * (1.0 / 32767.0), -1.0); }
float3 unorm8_3(uint3 b) { return float3(b) * (1.0 / 255.0); }
float2 unorm8_2(uint2 b) { return float2(b) * (1.0 / 255.0); }
float3 snorm8_3(uint3 b) { return max(float3(asint(b << 24u) >> 24) * (1.0 / 127.0), -1.0); }
float2 snorm8_2(uint2 b) { return max(float2(asint(b << 24u) >> 24) * (1.0 / 127.0), -1.0); }
float3 vertex(uint v) {
    uint a = vbias + stride * min(v, vertices - 1u);
    if (format == 6u) return asfloat(vb.Load3(a));
    if (format == 10u) return f16tof32(half3_at(a));
    if (format == 34u) return float3(f16tof32(half2_at(a)), 0.0);
    if (format == 13u) return snorm16_3(half3_at(a));
    if (format == 37u) return float3(snorm16_2(half2_at(a)), 0.0);
    if (format == 11u) return unorm16_3(half3_at(a));
    if (format == 35u) return float3(unorm16_2(half2_at(a)), 0.0);
    if (format == 24u) {
        uint w = vb.Load(a);
        return float3(float(w & 0x3FFu), float((w >> 10) & 0x3FFu), float((w >> 20) & 0x3FFu)) * (1.0 / 1023.0);
    }
    if (format == 28u) return unorm8_3(byte3_at(a));
    if (format == 31u) return snorm8_3(byte3_at(a));
    if (format == 49u) return float3(unorm8_2(byte2_at(a)), 0.0);
    if (format == 51u) return float3(snorm8_2(byte2_at(a)), 0.0);
    return float3(0.0, 0.0, 0.0);
}
uint3 indices_of(uint t) {
    if (index_size == 0u) return uint3(3u * t, 3u * t + 1u, 3u * t + 2u);
    if (index_size == 2u) {
        uint a = ibias + 6u * t;
        uint2 w = ib.Load2(a & ~3u);
        if ((a & 2u) == 0u) return uint3(w.x & 0xFFFFu, w.x >> 16u, w.y & 0xFFFFu);
        return uint3(w.x >> 16u, w.y & 0xFFFFu, w.y >> 16u);
    }
    return ib.Load3(ibias + 12u * t);
}
float3 placed(float3 p, float4 r0, float4 r1, float4 r2) {
    if (transform == 0u) return p;
    return float3(dot(r0.xyz, p) + r0.w, dot(r1.xyz, p) + r1.w, dot(r2.xyz, p) + r2.w);
}
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x == 0u) {
        if (geometry == 0u) outb.Store(0u, geometries);
        outb.Store(4u + 4u * geometry, first);
        if (geometry + 1u == geometries) outb.Store(8u + 4u * geometry, first + triangles);
    }
    float4 r0 = float4(0.0, 0.0, 0.0, 0.0);
    float4 r1 = float4(0.0, 0.0, 0.0, 0.0);
    float4 r2 = float4(0.0, 0.0, 0.0, 0.0);
    if (transform != 0u && id.x < triangles) {
        r0 = asfloat(tf.Load4(tbias));
        r1 = asfloat(tf.Load4(tbias + 16u));
        r2 = asfloat(tf.Load4(tbias + 32u));
    }
    uint area = 4u * (geometries + 2u);
    for (uint t = id.x; t < triangles; t += threads) {
        uint3 idx = indices_of(t);
        float3 p0 = placed(vertex(idx.x), r0, r1, r2);
        float3 p1 = placed(vertex(idx.y), r0, r1, r2);
        float3 p2 = placed(vertex(idx.z), r0, r1, r2);
        uint at = area + 36u * (first + t);
        outb.Store3(at, asuint(p0));
        outb.Store3(at + 12u, asuint(p1));
        outb.Store3(at + 24u, asuint(p2));
    }
}
";

/// A range of the pool copied to another: `quads` 16-byte units from byte `source` to byte
/// `dest` of u0, the threads stepping by `threads`.
///
/// Uses `RWStructuredBuffer<uint>` (like `indirect.rs` and `host.rs`) instead of
/// `RWByteAddressBuffer::Load4`: Wine's builtin `d3dcompiler_47` (vkd3d-shader) does not
/// implement `Load4` on `RWByteAddressBuffer`, which otherwise fails compilation and disables
/// host ray tracing on Linux/Proton unless native Microsoft `d3dcompiler_47.dll` is installed.
const COPY: &str = r"
cbuffer C : register(b0) { uint source; uint dest; uint quads; uint threads; };
RWStructuredBuffer<uint> pool : register(u0);
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint s = source >> 2;
    uint d = dest >> 2;
    for (uint q = id.x; q < quads; q += threads) {
        uint off = 4u * q;
        pool[d + off]      = pool[s + off];
        pool[d + off + 1u] = pool[s + off + 1u];
        pool[d + off + 2u] = pool[s + off + 2u];
        pool[d + off + 3u] = pool[s + off + 3u];
    }
}
";

// ---- what the report says of the structures the committed hits' samples name ----

/// A bottom level's geometry as the host built it.
#[cfg(feature = "diagnostics")]
#[derive(Clone)]
struct Geometry {
    vertex_format: u32,
    stride: u64,
    vertices: u32,
    /// The host's (a packed buffer: R16 after the decode).
    index_format: u32,
    indices: u32,
    transform: bool,
    /// From the title's packed format 53, decoded.
    packed: bool,
    /// From the title's quantised vertex format 16, decoded.
    quantised: bool,
    opaque: bool,
    source: Source,
}

/// Where a geometry's triangles are in title memory, as its build named them: what the report
/// needs to read one triangle again.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
struct Source {
    vertices_at: u64,
    indices_at: u64,
    /// 0: none.
    transform_at: u64,
    /// The low 15 bits, as the build masks it (bit 15 is `swap`).
    stride: u64,
    vertex_format: u32,
    /// The title's: 0 none, 57 R16, 42 R32, 53 packed.
    index_format: u32,
    /// Packed indices: corners 0 and 2 change places.
    swap: bool,
    vertices: u32,
    indices: u32,
}

/// How a bottom level's host structure was last made, and its geometries.
#[cfg(feature = "diagnostics")]
struct Made {
    how: String,
    geometries: Vec<Geometry>,
}

#[cfg(feature = "diagnostics")]
static MADE: Mutex<Option<HashMap<u64, Made>>> = Mutex::new(None);
/// Title addresses whose structure ended with its memory ([`released`]) and where none was
/// made since ([`put`]): an instance that names one ([`count_instances`]) is the title naming a
/// prebuilt structure after its resource's memory was taken back.
#[cfg(feature = "diagnostics")]
static ENDED: Mutex<Option<HashMap<u64, ()>>> = Mutex::new(None);
/// Top levels by title address: the instance descriptions as each of their last
/// [`KEPT_BUILDS`] builds read them, the last first. A top level is built every frame from
/// another instance list, so a sample's instance is looked for by its ID among these. The
/// samples are the first lanes after the report before cleared them, so their build is a
/// whole report interval back: about 65 frames in one run (a report every 5 s at 13 frames a
/// second), one build of a top level a frame.
#[cfg(feature = "diagnostics")]
static TOPS: Mutex<Option<HashMap<u64, std::collections::VecDeque<Arc<Vec<[u32; 16]>>>>>> =
    Mutex::new(None);
#[cfg(feature = "diagnostics")]
const KEPT_BUILDS: usize = 192;
/// The top level last bound to each (program, structure view).
#[cfg(feature = "diagnostics")]
static BOUND_TOPS: Mutex<Option<HashMap<(usize, u32), u64>>> = Mutex::new(None);

/// Opaque bits of rehydrated leaves, by [`leaf_flags`]:
/// structures read, their leaves, leaves whose opaque bit is set, leaves opaque whose geometry
/// is not, leaves not opaque whose geometry is, leaves naming a geometry past the call's,
/// structures not readable, structures whose leaf arrays lie in a buffer the card owns.
#[cfg(feature = "diagnostics")]
const L_STRUCTURES: usize = 0;
#[cfg(feature = "diagnostics")]
const L_LEAVES: usize = 1;
#[cfg(feature = "diagnostics")]
const L_OPAQUE: usize = 2;
#[cfg(feature = "diagnostics")]
const L_LEAF_ONLY: usize = 3;
#[cfg(feature = "diagnostics")]
const L_GEOMETRY_ONLY: usize = 4;
#[cfg(feature = "diagnostics")]
const L_NO_GEOMETRY: usize = 5;
#[cfg(feature = "diagnostics")]
const L_UNREADABLE: usize = 6;
#[cfg(feature = "diagnostics")]
const L_TAKEN: usize = 7;
/// [`L_STRUCTURES`].. since the last report (the report takes them) and since the start.
#[cfg(feature = "diagnostics")]
static LEAVES: [[AtomicU64; 8]; 2] = [const { [const { AtomicU64::new(0) }; 8] }; 2];
/// One line for each of the first [`MISMATCHED_KEPT`] structures with a leaf whose opaque bit
/// differs from its geometry's flag, and how many of them the report has said.
#[cfg(feature = "diagnostics")]
static MISMATCHED: Mutex<(Vec<String>, usize)> = Mutex::new((Vec::new(), 0));
#[cfg(feature = "diagnostics")]
const MISMATCHED_KEPT: usize = 8;
/// A leaf count above this is taken as a header misread.
#[cfg(feature = "diagnostics")]
const MOST_LEAVES: u32 = 1 << 22;

/// Counts the opaque bits of the leaves of the dehydrated source of the rehydrate description
/// at `desc` (the `i`th of its call; `cpu` the call's array of header CPU addresses, or 0)
/// against `job`'s geometries' flags as the host build takes them (`D3D12_RAYTRACING_GEOMETRY_
/// FLAG_OPAQUE`, [`geometry`]). The console's `LeafRehydration` stores each leaf's flags byte
/// as its node's flags, and its bit 0 is the node's opaque bit.
/// Where the DLL's Rehydrate takes them: the header at
/// `cpu[i]`, else at the source (desc +0x20); its +0xC the leaf count, its +0x34 the offset of
/// the leaf arrays from the source. Leaves in groups of 2048: group g's arrays at source +
/// [+0x34] + g * 0x20000, for n leaves: the geometry index (24 bits) of leaf l at 3l, its
/// flags byte at 3n + l. Read with [`peek`]'s reader: the report's reads, not the layer's.
#[cfg(feature = "diagnostics")]
fn leaf_flags(job: &Job, desc: u64, cpu: u64, i: u64) {
    let add = |k: usize, v: u64| {
        for c in &LEAVES {
            c[k].fetch_add(v, Ordering::Relaxed);
        }
    };
    let taken = |at: u64, len: usize| crate::regions::touches_taken(at as usize, len);
    let geometry_opaque: Vec<bool> = job.geometries.iter().map(|g| g.Flags.0 & 1 != 0).collect();
    let source = peek::<u64>(desc + 0x20).unwrap_or(0);
    let header = if cpu != 0 {
        peek::<u64>(cpu + 8 * i).unwrap_or(0)
    } else {
        source
    };
    if header != 0 && taken(header, 0x38) {
        add(L_TAKEN, 1);
        return;
    }
    let Some(h) = peek::<[u32; 14]>(header) else {
        add(L_UNREADABLE, 1);
        return;
    };
    let (leaves, base) = (h[3], h[13]);
    if source == 0 || leaves > MOST_LEAVES {
        add(L_UNREADABLE, 1);
        return;
    }
    let mut bytes = Vec::new();
    let (mut opaque, mut leaf_only, mut geometry_only, mut none) = (0u64, 0u64, 0u64, 0u64);
    for g in 0..leaves.div_ceil(2048) {
        let n = (leaves - g * 2048).min(2048) as usize;
        let at = source + u64::from(base) + u64::from(g) * 0x20000;
        if taken(at, 4 * n) {
            add(L_TAKEN, 1);
            return;
        }
        bytes.resize(4 * n, 0);
        if !crate::host::read_title(at as *const u8, &mut bytes) {
            add(L_UNREADABLE, 1);
            return;
        }
        for l in 0..n {
            let geometry =
                u32::from_le_bytes([bytes[3 * l], bytes[3 * l + 1], bytes[3 * l + 2], 0]);
            let leaf = bytes[3 * n + l] & 1 != 0;
            opaque += u64::from(leaf);
            match geometry_opaque.get(geometry as usize) {
                None => none += 1,
                Some(&g) if g != leaf => {
                    if leaf {
                        leaf_only += 1;
                    } else {
                        geometry_only += 1;
                    }
                }
                Some(_) => {}
            }
        }
    }
    add(L_STRUCTURES, 1);
    add(L_LEAVES, u64::from(leaves));
    add(L_OPAQUE, opaque);
    add(L_LEAF_ONLY, leaf_only);
    add(L_GEOMETRY_ONLY, geometry_only);
    add(L_NO_GEOMETRY, none);
    if leaf_only + geometry_only > 0 {
        let mut m = MISMATCHED.lock().unwrap_or_else(|e| e.into_inner());
        if m.0.len() < MISMATCHED_KEPT {
            m.0.push(format!(
                "    structure {:#x}: {} geometries ({} opaque), {leaves} leaves ({opaque} opaque), {} differ from their \
                 geometry's flag: {leaf_only} leaf opaque and geometry not, {geometry_only} geometry opaque and leaf \
                 not; {none} name no geometry",
                job.dest,
                geometry_opaque.len(),
                geometry_opaque.iter().filter(|&&o| o).count(),
                leaf_only + geometry_only,
            ));
        }
    }
}

/// `f` on one of the maps above (taken after [`map`]'s lock where both are held).
#[cfg(feature = "diagnostics")]
fn with<K, V, R>(m: &Mutex<Option<HashMap<K, V>>>, f: impl FnOnce(&mut HashMap<K, V>) -> R) -> R {
    f(m.lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new))
}

/// The samples of the committed hits of site `n` (ordinal, a site with a candidate body; `k`
/// its view's place in program `program`, `label` its name in the report) as report lines,
/// from the counts buffer's mapping `counts` (whose sample count it clears). Under each hit:
/// the instance it names, found by its ID among the kept top-level builds ([`find`]), and its
/// triangle checked against title memory ([`check`]); then what the layer knows of each
/// instance found.
#[cfg(feature = "diagnostics")]
fn samples(
    counts: *mut u32,
    program: usize,
    hash: u64,
    n: usize,
    k: usize,
    label: &str,
) -> Vec<String> {
    use vx_shader::emit::sites::{
        SAMPLE_DWORDS, SAMPLE_SITES, SAMPLES_AT, SAMPLES_KEPT, SITE_SAMPLES,
    };
    if n as u32 >= SAMPLE_SITES {
        return Vec::new();
    }
    let area = (SAMPLES_AT + n as u32 * SITE_SAMPLES) as usize;
    // SAFETY: the mapping holds COUNT_DWORDS dwords, the site's area among them.
    let dword = |i: usize| unsafe { counts.add(i).read_volatile() };
    let f = |w: u32| f32::from_bits(w);
    let bound = with(&BOUND_TOPS, |m| m.get(&(program, k as u32)).copied());
    let mut lines = Vec::new();
    // The instances found, with the geometry the sample names.
    let mut named: Vec<(Found, u32)> = Vec::new();
    let first = area + 1;
    let seen = dword(area);
    let records = seen.min(SAMPLES_KEPT) as usize;
    if seen > 0 {
        lines.push(format!(
            "    {hash:016x} {label}, committed hit: {seen} lanes, the first {records}:"
        ));
    }
    for r in 0..records {
        let w: Vec<u32> = (0..SAMPLE_DWORDS as usize)
            .map(|i| dword(first + r * SAMPLE_DWORDS as usize + i))
            .collect();
        lines.push(format!(
            "      origin ({}, {}, {}) direction ({}, {}, {}) t min {} t max {}; query: t {} instance index {} ID {} \
             geometry {} primitive {} {} face",
            f(w[0]),
            f(w[1]),
            f(w[2]),
            f(w[3]),
            f(w[4]),
            f(w[5]),
            f(w[6]),
            f(w[7]),
            f(w[8]),
            w[9],
            w[10],
            w[11],
            w[12],
            if w[13] != 0 { "front" } else { "back" }
        ));
        let (index, id, geometry) = (w[9], w[10], w[11]);
        let Some(found) = find(bound, index, id) else {
            lines.push(format!("        instance index {index} ID {id}: no kept build of a top level has that ID at that index"));
            continue;
        };
        lines.push(format!(
            "        instance index {index} ID {id}: {}; {}",
            found.at(),
            check(&found, &w)
        ));
        if !named.iter().any(|(n, g)| {
            n.top == found.top && n.back == found.back && n.index == index && *g == geometry
        }) {
            named.push((found, geometry));
        }
    }
    // (a count of 0 again: the next lanes are kept)
    // SAFETY: as above.
    unsafe { counts.add(area).write_volatile(0) };
    if named.is_empty() {
        return lines;
    }
    lines.push(match bound {
        Some(top) => format!("      top level last bound to this view: {top:#x}"),
        None => "      (no top level bound to this site's view is known)".to_owned(),
    });
    for (found, geometry) in named {
        let d = found.d;
        let bottom = u64::from(d[14]) | u64::from(d[15]) << 32;
        let rows: Vec<String> = (0..3)
            .map(|r| {
                format!(
                    "({}, {}, {}, {})",
                    f(d[4 * r]),
                    f(d[4 * r + 1]),
                    f(d[4 * r + 2]),
                    f(d[4 * r + 3])
                )
            })
            .collect();
        lines.push(format!(
            "      instance {} ({}): transform {}; ID {} mask {:#x} contribution {} flags {:#x}; bottom level {bottom:#x}",
            found.index,
            found.at(),
            rows.join(" "),
            d[12] & 0xFF_FFFF,
            d[12] >> 24,
            d[13] & 0xFF_FFFF,
            d[13] >> 24,
        ));
        let Some(m) = with(&MADE, |m| {
            m.get(&bottom)
                .map(|m| (m.how.clone(), m.geometries.clone()))
        }) else {
            lines.push(
                "        bottom level: no host structure is known at that address".to_owned(),
            );
            continue;
        };
        let m = Made {
            how: m.0,
            geometries: m.1,
        };
        let g = match m.geometries.get(geometry as usize) {
            Some(g) => format!(
                "geometry {geometry}: vertex format {}{} stride {} vertices {}, index format {}{} indices {}, {}, {}; in \
                 title memory: vertices at {:#x}, indices at {:#x} (format {}{}), transform {}",
                g.vertex_format,
                if g.quantised {
                    " (decoded from the quantised format 16)"
                } else {
                    ""
                },
                g.stride,
                g.vertices,
                g.index_format,
                if g.packed {
                    " (decoded from the packed format)"
                } else {
                    ""
                },
                g.indices,
                if g.transform {
                    "a Transform3x4"
                } else {
                    "no transform"
                },
                if g.opaque { "opaque" } else { "not opaque" },
                g.source.vertices_at,
                g.source.indices_at,
                g.source.index_format,
                if g.source.swap {
                    ", corners 0 and 2 swapped"
                } else {
                    ""
                },
                if g.source.transform_at != 0 {
                    format!("at {:#x}", g.source.transform_at)
                } else {
                    "none".to_owned()
                },
            ),
            None => format!("geometry {geometry}: not among them"),
        };
        lines.push(format!(
            "        bottom level: {}, {} geometries; {g}",
            m.how,
            m.geometries.len()
        ));
    }
    lines
}

/// A sample's instance as a kept top-level build describes it.
#[cfg(feature = "diagnostics")]
struct Found {
    top: u64,
    /// Builds before the top level's last (0: the last).
    back: usize,
    /// Of the top level's kept builds, those with the sample's ID at that index.
    with_id: usize,
    /// Those all describe the instance alike, so which of them the sample saw does not matter.
    alike: bool,
    kept: usize,
    index: u32,
    /// The top level is the one last bound to the sample's view.
    bound: bool,
    /// The instance's description as that build read it.
    d: [u32; 16],
}

#[cfg(feature = "diagnostics")]
impl Found {
    /// Which build it is, for the report.
    fn at(&self) -> String {
        format!(
            "{} of top level {:#x}{} ({} of its {} kept builds have that ID there{})",
            if self.back == 0 {
                "the last build".to_owned()
            } else {
                format!("{} builds before the last", self.back)
            },
            self.top,
            if self.bound {
                ""
            } else {
                ", not the one last bound to this view"
            },
            self.with_id,
            self.kept,
            if self.with_id < 2 {
                ""
            } else if self.alike {
                ", all with the same description"
            } else {
                ", not all with the same description"
            },
        )
    }
}

/// The latest kept build with instance ID `id` at instance index `index`: among the builds of
/// the top level last bound to the view (`bound`) first, then among the other top levels'.
#[cfg(feature = "diagnostics")]
fn find(bound: Option<u64>, index: u32, id: u32) -> Option<Found> {
    with(&TOPS, |m| {
        let mut others: Vec<u64> = m.keys().copied().filter(|&t| Some(t) != bound).collect();
        others.sort_unstable();
        bound.into_iter().chain(others).find_map(|top| {
            let builds = m.get(&top)?;
            let at = |b: &Arc<Vec<[u32; 16]>>| {
                b.get(index as usize)
                    .filter(|d| d[12] & 0xFF_FFFF == id)
                    .copied()
            };
            let (back, d) = builds
                .iter()
                .enumerate()
                .find_map(|(i, b)| at(b).map(|d| (i, d)))?;
            Some(Found {
                top,
                back,
                with_id: builds.iter().filter(|b| at(*b).is_some()).count(),
                alike: builds.iter().filter_map(at).all(|other| other == d),
                kept: builds.len(),
                index,
                bound: Some(top) == bound,
                d,
            })
        })
    })
}

/// A query hit's triangle (sample record `w`) read from title memory, placed by its geometry's
/// Transform3x4 and by the found instance's transform, and the sample's ray intersected with
/// it on the CPU in double precision, beside the query's t and face. Title memory now is not
/// necessarily what the build read (a structure may have been rebuilt since, or its buffers
/// reused); the bottom level's geometries are those of its last build.
#[cfg(feature = "diagnostics")]
fn check(found: &Found, w: &[u32]) -> String {
    let f = |i: usize| f64::from(f32::from_bits(w[i]));
    let (geometry, primitive) = (w[11], w[12]);
    let bottom = u64::from(found.d[14]) | u64::from(found.d[15]) << 32;
    let source = with(&MADE, |m| {
        m.get(&bottom)
            .map(|m| m.geometries.get(geometry as usize).map(|g| g.source))
    });
    let source = match source {
        None => {
            return format!(
                "triangle: no host structure is known at the bottom level's address {bottom:#x}"
            );
        }
        Some(None) => {
            return format!("triangle: geometry {geometry} is not among the bottom level's");
        }
        Some(Some(s)) => s,
    };
    let (indices, v) = match triangle(&source, primitive) {
        Ok(t) => t,
        Err(e) => return format!("triangle (geometry {geometry} primitive {primitive}): {e}"),
    };
    let instance: [f64; 12] = std::array::from_fn(|i| f64::from(f32::from_bits(found.d[i])));
    let world = v.map(|p| apply(&instance, p));
    let (o, d, t_min, t_max) = ([f(0), f(1), f(2)], [f(3), f(4), f(5)], f(6), f(7));
    let cpu = match intersect(o, d, world) {
        None => "no intersection".to_owned(),
        Some((t, b1, b2, clockwise)) => {
            // D3D12 decides the face in object space: an instance transform that mirrors does
            // not turn it round; the instance flag TRIANGLE_FRONT_COUNTERCLOCKWISE (0x2) does.
            let front = clockwise ^ (det3(&instance) < 0.0) ^ (found.d[13] >> 24 & 2 != 0);
            format!(
                "t {t:.6}{} (barycentrics {b1:.4}, {b2:.4}) {} face",
                if t < t_min || t > t_max {
                    ", outside t min..t max"
                } else {
                    ""
                },
                if front { "front" } else { "back" }
            )
        }
    };
    let p = |p: [f64; 3]| format!("({:.4}, {:.4}, {:.4})", p[0], p[1], p[2]);
    format!(
        "triangle (geometry {geometry} primitive {primitive}, indices {} {} {}; world-space vertices from title memory \
         as it holds them now) {} {} {}; CPU: {cpu}; query: t {} {} face",
        indices[0],
        indices[1],
        indices[2],
        p(world[0]),
        p(world[1]),
        p(world[2]),
        f32::from_bits(w[8]),
        if w[13] != 0 { "front" } else { "back" },
    )
}

/// Reads a `T` of title memory for the report, with no count of a read inside a buffer the
/// card owns: the count is of the layer's reads, and this one is the report's.
#[cfg(feature = "diagnostics")]
fn peek<T: Copy + Default>(at: u64) -> Option<T> {
    if at == 0 {
        return None;
    }
    let mut v = T::default();
    // SAFETY: `v` is plain data of that many bytes.
    let bytes =
        unsafe { std::slice::from_raw_parts_mut((&raw mut v).cast::<u8>(), size_of::<T>()) };
    crate::host::read_title(at as *const u8, bytes).then_some(v)
}

/// Triangle `p` of a geometry from title memory: its three indices and its vertices in the
/// bottom level's space (the geometry's Transform3x4 applied), or what failed.
#[cfg(feature = "diagnostics")]
fn triangle(s: &Source, p: u32) -> Result<([u32; 3], [[f64; 3]; 3]), String> {
    let triangles = if s.index_format == 0 {
        s.vertices / 3
    } else {
        s.indices / 3
    };
    if p >= triangles {
        return Err(format!(
            "primitive {p} is past the geometry's {triangles} triangles"
        ));
    }
    let unreadable = |at: u64| format!("indices at {at:#x} not readable");
    let i: [u32; 3] = match s.index_format {
        0 => [3 * p, 3 * p + 1, 3 * p + 2],
        57 => {
            let at = s.indices_at + 6 * u64::from(p);
            peek::<[u16; 3]>(at)
                .ok_or_else(|| unreadable(at))?
                .map(u32::from)
        }
        42 => {
            let at = s.indices_at + 12 * u64::from(p);
            peek::<[u32; 3]>(at).ok_or_else(|| unreadable(at))?
        }
        53 => packed(s, p)?,
        other => return Err(format!("index format {other} not decoded")),
    };
    if component(s.vertex_format).is_none() {
        return Err(format!("vertex format {} not decoded", s.vertex_format));
    }
    // Format 16: its header, before the vertices ([`POSITIONS`]).
    let header = if s.vertex_format == 16 {
        let at = s.vertices_at.saturating_sub(HEADER);
        Some(
            peek::<[u32; 8]>(at)
                .ok_or_else(|| format!("the format 16 header at {at:#x} not readable"))?,
        )
    } else {
        None
    };
    let mut v = [[0.0; 3]; 3];
    for (c, &x) in i.iter().enumerate() {
        if x >= s.vertices {
            return Err(format!(
                "indices {i:?}: {x} is past the geometry's {} vertices",
                s.vertices
            ));
        }
        let at = s.vertices_at + s.stride * u64::from(x);
        let mut b = [0u8; 12];
        if at == 0
            || !crate::host::read_title(
                at as *const u8,
                &mut b[..vertex_bytes(s.vertex_format) as usize],
            )
        {
            return Err(format!("indices {i:?}: vertex {x} at {at:#x} not readable"));
        }
        v[c] = match &header {
            Some(h) => {
                let d = |k: usize| {
                    u32::from_le_bytes([b[4 * k], b[4 * k + 1], b[4 * k + 2], b[4 * k + 3]])
                };
                quantised(h, d(0), d(1))
            }
            None => position(s.vertex_format, &b)
                .ok_or_else(|| format!("vertex format {} not decoded", s.vertex_format))?,
        };
    }
    if s.transform_at != 0 {
        let t = peek::<[f32; 12]>(s.transform_at)
            .ok_or_else(|| format!("the Transform3x4 at {:#x} not readable", s.transform_at))?;
        let m = t.map(f64::from);
        v = v.map(|x| apply(&m, x));
    }
    Ok((i, v))
}

/// Triangle `p` of a packed index buffer (format 53) from title memory, decoded as [`DECODE`]
/// decodes it, with the corner swap.
#[cfg(feature = "diagnostics")]
fn packed(s: &Source, p: u32) -> Result<[u32; 3], String> {
    let ib = s.indices_at;
    let unreadable = |at: u64| format!("packed indices: {at:#x} not readable");
    let [head, words] = peek::<[u32; 2]>(ib).ok_or_else(|| unreadable(ib))?;
    if p >= words {
        return Err(format!(
            "primitive {p} is past the packed buffer's {words} triangle dwords (decoded as 0 0 0, an inactive triangle)"
        ));
    }
    let first = ib + 12 + 16 * u64::from(head & 0x1_FFFF);
    let tri_at = first + 4 * u64::from(p);
    let tri = peek::<u32>(tri_at).ok_or_else(|| unreadable(tri_at))?;
    let record_at = ib + 12 + 16 * u64::from(tri >> 21);
    let record = peek::<[u32; 2]>(record_at).ok_or_else(|| unreadable(record_at))?;
    let base = u64::from((((record[0] >> 14) & 1) << 16) | (record[1] & 0xFFFF));
    let at = first + 4 * u64::from(words);
    let mut c = [tri & 0x7F, (tri >> 7) & 0x7F, (tri >> 14) & 0x7F];
    if s.swap {
        c.swap(0, 2);
    }
    let mut i = [0u32; 3];
    for (k, corner) in c.into_iter().enumerate() {
        let a = at + 2 * (base + u64::from(corner));
        i[k] = u32::from(peek::<u16>(a).ok_or_else(|| unreadable(a))?);
    }
    Ok(i)
}

/// A vertex position of a format [`component`] takes but 16 ([`quantised`]), from its bytes: x,
/// y, z, with D3D12's third component 0 for a two-component format (a fourth is not read).
#[cfg(feature = "diagnostics")]
fn position(format: u32, b: &[u8; 12]) -> Option<[f64; 3]> {
    let u16at = |i: usize| u16::from_le_bytes([b[2 * i], b[2 * i + 1]]);
    let float = |i: usize| {
        f64::from(f32::from_le_bytes([
            b[4 * i],
            b[4 * i + 1],
            b[4 * i + 2],
            b[4 * i + 3],
        ]))
    };
    let float16 = |i: usize| half(u16at(i));
    let unorm16 = |i: usize| f64::from(u16at(i)) / 65535.0;
    let snorm16 = |i: usize| (f64::from(u16at(i) as i16) / 32767.0).max(-1.0);
    let unorm8 = |i: usize| f64::from(b[i]) / 255.0;
    let snorm8 = |i: usize| (f64::from(b[i] as i8) / 127.0).max(-1.0);
    let (n, c): (usize, &dyn Fn(usize) -> f64) = match format {
        6 => (3, &float),
        10 => (3, &float16),
        34 => (2, &float16),
        13 => (3, &snorm16),
        37 => (2, &snorm16),
        11 => (3, &unorm16),
        35 => (2, &unorm16),
        28 => (3, &unorm8),
        49 => (2, &unorm8),
        31 => (3, &snorm8),
        51 => (2, &snorm8),
        24 => {
            let w = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            return Some([0, 10, 20].map(|s| f64::from((w >> s) & 0x3FF) / 1023.0));
        }
        _ => return None,
    };
    Some(std::array::from_fn(|i| if i < n { c(i) } else { 0.0 }))
}

/// An IEEE half.
#[cfg(feature = "diagnostics")]
fn half(h: u16) -> f64 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exponent = i32::from((h >> 10) & 0x1F);
    let mantissa = f64::from(h & 0x3FF);
    sign * match exponent {
        0 => mantissa * 2f64.powi(-24),
        31 if mantissa == 0.0 => f64::INFINITY,
        31 => f64::NAN,
        e => (1.0 + mantissa / 1024.0) * 2f64.powi(e - 15),
    }
}

/// A 3x4 row-major affine transform applied to `p`.
#[cfg(feature = "diagnostics")]
fn apply(m: &[f64; 12], p: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|r| {
        m[4 * r] * p[0] + m[4 * r + 1] * p[1] + m[4 * r + 2] * p[2] + m[4 * r + 3]
    })
}

/// The determinant of a 3x4 transform's 3x3 part.
#[cfg(feature = "diagnostics")]
fn det3(m: &[f64; 12]) -> f64 {
    dot(
        [m[0], m[1], m[2]],
        cross([m[4], m[5], m[6]], [m[8], m[9], m[10]]),
    )
}

#[cfg(feature = "diagnostics")]
fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[cfg(feature = "diagnostics")]
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[cfg(feature = "diagnostics")]
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// The ray `o + t d` against triangle `v` (Moller-Trumbore): t, the barycentrics of vertices
/// 1 and 2, and whether the corners run clockwise seen along the ray (D3D12's front face, in
/// its left-handed space, before the instance's flags); `None` where the ray's line passes
/// outside the triangle or along its plane.
#[cfg(feature = "diagnostics")]
fn intersect(o: [f64; 3], d: [f64; 3], v: [[f64; 3]; 3]) -> Option<(f64, f64, f64, bool)> {
    let (e1, e2) = (sub(v[1], v[0]), sub(v[2], v[0]));
    let p = cross(d, e2);
    let det = dot(e1, p);
    if det == 0.0 {
        return None;
    }
    let s = sub(o, v[0]);
    let b1 = dot(s, p) / det;
    let q = cross(s, e1);
    let b2 = dot(d, q) / det;
    if !(0.0..=1.0).contains(&b1) || b2 < 0.0 || b1 + b2 > 1.0 {
        return None;
    }
    // det = -d . (e1 x e2): positive when the corners run clockwise seen along d.
    Some((dot(e2, q) / det, b1, b2, det > 0.0))
}

// ---- the report ----

/// The positions' line of the report: the pool, the copies and arrays in
/// it, what was written, and what a replacement that reads positions counted
/// ([`POSITION_COUNTS_AT`], `delta` the counts buffer's dwords since the last report).
#[cfg(feature = "diagnostics")]
fn positions_report(frames: f64, delta: &[u32]) {
    let x: Vec<u64> = POS.iter().map(|v| v.swap(0, Ordering::Relaxed)).collect();
    let per = |i: usize| x[i] as f64 / frames;
    let mb = |b: u64| b as f64 / (1 << 20) as f64;
    let Some((size, used, most, copies, copy_bytes, triangles, arrays, array_bytes)) =
        ranges().as_ref().map(|p| {
            (
                p.size,
                p.used,
                p.most,
                p.copies,
                p.copy_bytes,
                p.triangles,
                p.arrays,
                p.array_bytes,
            )
        })
    else {
        return;
    };
    let d = |i: u32| {
        delta
            .get((POSITION_COUNTS_AT + i) as usize)
            .copied()
            .unwrap_or(0)
    };
    let blocks: Vec<String> = ["site 1", "sites 2 and 5", "site 3", "sites 4 and 6"]
        .iter()
        .enumerate()
        .map(|(b, name)| {
            let b = 3 * b as u32;
            format!(
                "{name}: lanes {:.0}, with positions {:.0}, normals of length 0 {:.0}",
                f64::from(d(b)) / frames,
                f64::from(d(b + 1)) / frames,
                f64::from(d(b + 2)) / frames
            )
        })
        .collect();
    // A folder whose replacements were compiled without their counters counts nothing here:
    // say so rather than print zeros that read as no lane at all.
    let read_by = if crate::shader_replace::counters_compiled_out() {
        "not counted (the replacements were compiled without their counters: shader-replace\\rt-counts.txt \
         says release)"
            .to_owned()
    } else {
        format!(
            "lanes per frame: {}; at the facing test {:.0}, passing it {:.0}",
            blocks.join("; "),
            f64::from(d(12)) / frames,
            f64::from(d(13)) / frames,
        )
    };
    tracing::debug!(
        "  host ray tracing, vertex positions: pool {:.0} MB, {:.1} MB in use, at most {:.1} \
         MB; copies alive {copies} ({:.1} MB, {triangles} triangles), instance arrays alive {arrays} ({:.2} MB); per \
         frame: copies written {:.2} (in their own range again {:.2}) with {:.0} triangles, copies of a copy {:.2}, \
         copies refused (no room) {:.2}, instance arrays written {:.2}, arrays refused (no room: no host top level) \
         {:.2}, arrays made anew at another place for a top level that had one {:.2} (must be 0); instances whose bottom level has a copy {:.1}, whose bottom level has a host structure without one \
         {:.1}; read by replacements, {read_by}",
        mb(size),
        mb(used),
        mb(most),
        mb(copy_bytes),
        mb(array_bytes),
        per(X_WRITTEN),
        per(X_IN_PLACE),
        per(X_TRIANGLES),
        per(X_COPIED),
        per(X_REFUSED),
        per(X_ARRAYS),
        per(X_ARRAYS_REFUSED),
        per(X_ARRAYS_MOVED),
        per(X_WITH),
        per(X_WITHOUT),
    );
}

/// Counter values at the last report: the sites' cells, instance misses.
#[cfg(feature = "diagnostics")]
static LAST: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// The title's failed allocations of structure memory at the last report.
#[cfg(feature = "diagnostics")]
static FAILURES_SEEN: AtomicU64 = AtomicU64::new(0);

/// The report's lines (diagnostics): what the hooks built, refused and bound, and the counts
/// of the sites with a candidate body.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    let c: Vec<u64> = C.iter().map(|v| v.swap(0, Ordering::Relaxed)).collect();
    let pc: Vec<Vec<u64>> = P
        .iter()
        .map(|p| p.iter().map(|v| v.swap(0, Ordering::Relaxed)).collect())
        .collect();
    let declared = std::mem::take(&mut *DECLARED.lock().unwrap_or_else(|e| e.into_inner()));
    let per = |i: usize| c[i] as f64 / frames;
    let tier = TIER.load(Ordering::Relaxed);
    let rebuilds = REBUILDS.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
    if rebuilds.iter().any(|&count| count != 0) {
        let [
            missing,
            level,
            static_source,
            geometry,
            flags,
            amd_compaction_only,
        ] = rebuilds;
        tracing::debug!(
            missing,
            level,
            static_source,
            geometry,
            flags,
            amd_compaction_only,
            "ray tracing: refit requests requiring full builds this interval"
        );
    }
    let Some(ready) = made() else {
        tracing::debug!(
            "  host ray tracing: not running (builder hooked {}, tier {}.{}); prebuilds answered by the console \
             library per frame {:.2}",
            crate::bvh::hooked(),
            tier / 10,
            tier % 10,
            per(C_PREBUILD_CONSOLE),
        );
        return;
    };
    let (alive, bytes, tops) = map_read().as_ref().map_or((0, 0, 0), |m| {
        (
            m.len(),
            m.values().map(|s| s.size).sum::<u64>(),
            m.values().filter(|s| s.top).count(),
        )
    });
    let refused: Vec<String> = Refusal::ALL
        .iter()
        .enumerate()
        .filter(|(i, _)| c[C_REFUSED + i] > 0)
        .map(|(i, r)| format!("{} {:.2}", r.name(), per(C_REFUSED + i)))
        .collect();
    // SAFETY: the counts buffer's mapping, COUNTS_DWORDS dwords; shaders add to it while it
    // is read (a count may be one behind).
    let now: Vec<u32> = unsafe {
        std::slice::from_raw_parts(ready.counts_data as *const u32, COUNTS_DWORDS as usize).to_vec()
    };
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.len() != now.len() {
        *last = vec![0; now.len()];
    }
    let delta: Vec<u32> = now
        .iter()
        .zip(last.iter())
        .map(|(n, l)| n.wrapping_sub(*l))
        .collect();
    *last = now;
    let misses = delta[vx_shader::emit::sites::RT_COUNTS as usize];
    let leaves: Vec<u64> = LEAVES[0]
        .iter()
        .map(|v| v.swap(0, Ordering::Relaxed))
        .collect();
    let all: Vec<u64> = LEAVES[1]
        .iter()
        .map(|v| v.load(Ordering::Relaxed))
        .collect();
    let lp = |k: usize| format!("{:.1} ({})", leaves[k] as f64 / frames, all[k]);
    tracing::debug!(
        "  host ray tracing (tier {}.{}), per frame: builds {:.2}, updates {:.2}, top-level builds \
         {:.2} (the table of the bottom levels made again {:.2} times), rehydrates {:.2}, copies {:.2}, rehydrates in the range of the structure they replace {:.2}, packed index buffers decoded {:.2} (taken from their full build by updates {:.2}), quantised \
         (format 16) geometries decoded {:.2} with {:.0} vertices; updates requiring full builds {:.2}, \
         copies without a source {:.2}; refused: {}; instances naming no host structure {:.1}; structures alive \
         {alive} ({tops} top levels), {:.1} MB; the layer's scratch (rehydrates) at most {:.1} MB a call; frees {:.2} of a structure, {:.2} \
         of other memory; no buffer {:.2}, not one of our lists {:.2}; rehydrated leaves' opaque bit against \
         their geometry's flag, per frame (since the start): structures read {}, leaves {}, opaque {}, differing \
         {} of which leaf opaque and geometry not {} and geometry opaque and leaf not {}, naming no geometry {}; \
         structures not read: unreadable {}, in a buffer the card owns {}",
        tier / 10,
        tier % 10,
        per(C_BUILDS),
        per(C_UPDATES),
        per(C_TOPS),
        TABLES.swap(0, Ordering::Relaxed) as f64 / frames,
        per(C_REHYDRATES),
        per(C_COPIES),
        per(C_IN_PLACE),
        per(C_DECODED),
        per(C_DECODES_KEPT),
        per(C_POSITIONS),
        per(C_POSITION_VERTICES),
        per(C_UPDATE_WITHOUT),
        per(C_COPY_WITHOUT),
        if refused.is_empty() {
            "none".to_owned()
        } else {
            refused.join(", ")
        },
        f64::from(misses) / frames,
        bytes as f64 / (1 << 20) as f64,
        SCRATCH_MOST.load(Ordering::Relaxed) as f64 / (1 << 20) as f64,
        per(C_FREED),
        per(C_FREED_OTHER),
        per(C_NO_MEMORY),
        per(C_NO_LIST),
        lp(L_STRUCTURES),
        lp(L_LEAVES),
        lp(L_OPAQUE),
        format!(
            "{:.1} ({})",
            (leaves[L_LEAF_ONLY] + leaves[L_GEOMETRY_ONLY]) as f64 / frames,
            all[L_LEAF_ONLY] + all[L_GEOMETRY_ONLY]
        ),
        lp(L_LEAF_ONLY),
        lp(L_GEOMETRY_ONLY),
        lp(L_NO_GEOMETRY),
        lp(L_UNREADABLE),
        lp(L_TAKEN),
    );
    {
        let (leases, leased, slabs, slab_bytes, own) = slab_counts();
        let mb = |b: u64| b as f64 / (1 << 20) as f64;
        tracing::debug!(
            "  host ray tracing, prebuilt structures (rehydrated, ended with their memory): ranges held {leases} ({:.1} MB) \
             in {slabs} buffers of the layer's ({:.1} MB; of them {own} of one structure); per frame: buffers made \
             {:.2}, released {:.2}; transparent rehydrate compactions {:.2} ({:.2} MB -> {:.2} MB over these frames, \
             skipped {:.2}); inter-build UAV barriers {:.2}; deduped decodes {:.2} / positions {:.2}; \
             structures ended with their memory {:.2} (of them in no such buffer {:.2}); \
             rehydrates at an address where a structure stands {:.2}; instances of top-level builds naming a \
             structure ended with its memory {:.2} (must be 0)",
            mb(leased),
            mb(slab_bytes),
            per(C_SLABS_MADE),
            per(C_SLABS_RELEASED),
            per(C_REHYDRATE_COMPACTED),
            mb(c[C_REHYDRATE_COMPACTED_FROM]),
            mb(c[C_REHYDRATE_COMPACTED_TO]),
            per(C_REHYDRATE_COMPACT_SKIPPED),
            per(C_INTER_BUILD_BARRIER),
            per(C_DECODE_DEDUP),
            per(C_POSITIONS_DEDUP),
            per(C_ENDED_WITH_MEMORY),
            per(C_ENDED_UNLEASED),
            per(C_REHYDRATE_OVER),
            per(C_NAMED_ENDED),
        );
    }
    {
        let n: [u64; 9] = std::array::from_fn(|i| BLAS_CACHE_N[i].swap(0, Ordering::Relaxed));
        let (kept, kept_bytes) = {
            let cache = blas_cache();
            (cache.len(), cache.bytes)
        };
        let static_skipped = per(C_STATIC_SKIPPED);
        let per = |i: usize| n[i] as f64 / frames;
        tracing::debug!(
            "  host ray tracing, static structures kept by content and PieceToken standing skip (REVIVE_RT_BLAS_CACHE, \
             cap {} MB; REVIVE_RT_STATIC_REUSE): kept past their names {kept} ({:.1} MB); per frame: standing \
             PieceToken skips {static_skipped:.2}, jobs that took a kept structure with nothing built {:.2} \
             (claimed from the one standing at their own name {:.2}), keyed builds {:.2}, static jobs not keyed \
             (inputs not the CPU's to read, or over {} MB) {:.2}, contents sealed {:.2} (O(1) PieceToken-sealed \
             {:.2}), spoiled (inputs changed or taken back before the build ran, or its list ran again) {:.2}, \
             structures kept at their name's end {:.2}, let go of for the cap {:.2}",
            blas_cache_cap() >> 20,
            kept_bytes as f64 / (1 << 20) as f64,
            per(N_SERVED),
            per(N_STANDING),
            per(N_KEYED),
            CONTENT_MOST_BYTES >> 20,
            per(N_UNKEYED),
            per(N_SEALED),
            per(N_FAST_SEALED),
            per(N_SPOILED),
            per(N_KEPT),
            per(N_LET_GO),
        );
    }
    {
        let t: [u64; 3] = std::array::from_fn(|i| TRANSFORM_CHECK[i].swap(0, Ordering::Relaxed));
        let check = format!(
            "checked at the list's submission: the same as at the call {:.1}, changed since the call {:.1} (must be \
             0), not readable {:.1}",
            t[T_SAME] as f64 / frames,
            t[T_CHANGED] as f64 / frames,
            t[T_UNREADABLE] as f64 / frames
        );
        tracing::debug!(
            "  host ray tracing, geometry transforms per frame: {:.1} put in the lists' upload memory as the title's \
             bytes at its build and rehydrate calls ({:.1} KB); {check}",
            per(C_TRANSFORMS),
            per(C_TRANSFORMS) * 48.0 / 1024.0,
        );
    }
    let [
        host_slots,
        empty_slots,
        retired,
        run,
        unready,
        dispatches,
        none_shown,
    ] = heap_counts();
    tracing::debug!(
        "  host ray tracing: structures in view-heap slots (since the start): slots showing a host top level \
         {host_slots}, the empty one {empty_slots}; made while the host side was not ready {unready}; remakes after \
         a build retired {retired}, run {run}; dispatches of programs that pick structures from the heap \
         {dispatches}, with no slot showing one {none_shown}"
    );
    {
        let mut unbuilt = std::mem::take(&mut *UNBUILT.lock().unwrap_or_else(|e| e.into_inner()));
        unbuilt.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let walks = {
            let text: Vec<String> = unbuilt
                .iter()
                .map(|u| format!("{} {:.2}", u.0, u.1 as f64 / frames))
                .collect();
            if text.is_empty() {
                "none".to_owned()
            } else {
                text.join(", ")
            }
        };
        let mb = |i: usize| c[i] as f64 / (1 << 20) as f64;
        tracing::debug!(
            "  host ray tracing, the title's calls per frame: builds {:.2}, rehydrates {:.2}, copies {:.2}; \
             compaction copies {:.2} \
             ({:.2} MB compacted to {:.2} MB over these frames), compaction copies made as clones: source without \
             ALLOW_COMPACTION {:.2}, its compacted size not read back yet {:.2}, source kept whole (NVIDIA, Wine) \
             {:.2}; updates of a structure whose update before left another compacted size than its build's {:.2} \
             (taken to be 0); copies of another mode {:.2}; the \
             title's asks for a compacted size {:.2}, given (copied into its readback) {:.2}, not given: structure \
             without ALLOW_COMPACTION {:.2}, no post-build buffer {:.2}, destination with no copy the title reads \
             {:.2}, the rest (no host structure built) {:.2}; asks of another type {:.2}; dispatches of programs \
             that walk the console's structures, which nothing builds: {}",
            per(C_CALL_BUILDS),
            per(C_CALL_REHYDRATES),
            per(C_CALL_COPIES),
            per(C_COMPACTED),
            mb(C_COMPACTED_FROM),
            mb(C_COMPACTED_TO),
            per(C_COMPACT_UNFLAGGED),
            per(C_COMPACT_UNREAD),
            per(C_COMPACT_WHOLE),
            per(C_UPDATE_RESIZED),
            per(C_COPY_OTHER_MODE),
            per(C_POST_ASKED),
            per(C_POST_GIVEN),
            per(C_POST_UNFLAGGED),
            per(C_POST_NO_BUFFER),
            per(C_POST_NO_COPY),
            c[C_POST_ASKED].saturating_sub(
                c[C_POST_GIVEN] + c[C_POST_UNFLAGGED] + c[C_POST_NO_BUFFER] + c[C_POST_NO_COPY]
            ) as f64
                / frames,
            per(C_POST_OTHER_TYPE),
            walks,
        );
    }
    {
        let zero: Vec<String> = Refusal::ALL
            .iter()
            .enumerate()
            .filter(|(i, _)| c[C_PREBUILD_ZERO + i] > 0)
            .map(|(i, r)| format!("{} {:.2}", r.name(), per(C_PREBUILD_ZERO + i)))
            .collect();
        tracing::debug!(
            "  host ray tracing, the title's prebuilds per frame: answered with the host's sizes, bottom levels \
             {:.2}, top levels {:.2}; answered 0 (the title allocates and builds nothing): {}; by the console \
             library {:.2}; with a stream description {:.2}",
            per(C_PREBUILD_BOTTOM),
            per(C_PREBUILD_TOP),
            if zero.is_empty() {
                "none".to_owned()
            } else {
                zero.join(", ")
            },
            per(C_PREBUILD_CONSOLE),
            per(C_PREBUILD_STREAM),
        );
    }
    {
        let (arena, arena_bytes, other, other_bytes) = block_counts();
        let mb = |b: u64| b as f64 / (1 << 20) as f64;
        let failed = crate::bvh::alloc_failures();
        let failed_delta =
            failed.map(|n| n.saturating_sub(FAILURES_SEEN.swap(n, Ordering::Relaxed)));
        tracing::debug!(
            "  host ray tracing, the title's structure memory (host buffers named by their card address): blocks \
             alive, the arena's {arena} ({:.1} MB), the others' (top levels, cube, quad) {other} ({:.1} MB); per \
             frame: blocks made {:.2}, released {:.2}, made by the title's function for want of a buffer {:.2}; \
             builds and copies refused: the host's size larger than the range the title gave {:.2} (must be 0), at an \
             address in no range the title handed out {:.2}; frees of an address neither a range of the arena nor \
             a block {:.2}; structure buffers kept aside for meeting streamed memory's range {:.2}, met it when it \
             was reserved {} (must be 0); the title's failed allocations {}; builds refused for their scratch in \
             the title's buffer: none named {:.2}, not memory the card owns {:.2}, smaller than the host's need \
             {:.2}, a host address not on 256 bytes {:.2} (all must be 0)",
            mb(arena_bytes),
            mb(other_bytes),
            per(C_BLOCKS_MADE),
            per(C_BLOCKS_RELEASED),
            per(C_BLOCKS_TITLE),
            per(C_LARGER),
            per(C_UNPLACED),
            per(C_FREED_NEITHER),
            per(C_ASIDE),
            MET_AT_OPEN.load(Ordering::Relaxed),
            match (failed, failed_delta) {
                (Some(n), Some(d)) =>
                    format!("{:.2} per frame ({n} since the start)", d as f64 / frames),
                _ => "not known for this build".to_owned(),
            },
            per(C_SCRATCH_NONE),
            per(C_SCRATCH_NOT_OWNED),
            per(C_SCRATCH_SHORT),
            per(C_SCRATCH_UNALIGNED),
        );
    }
    for (class, what) in [
        (Class::Positions, "the positions' pool"),
        (Class::Structures, "blocks of the title's structure memory"),
    ] {
        let n = crate::sparse::counts(class);
        let mb = |b: u64| b as f64 / (1 << 20) as f64;
        tracing::debug!(
            "  host ray tracing, {what} as reserved buffers mapped where they are used (tiled resources tier {}): \
             reserved buffers alive {} ({:.1} MB reserved, {:.1} MB with memory, {} chunks mapped); per frame: \
             chunks mapped {:.2}, unmapped {:.2}; since the start: spans refused for want of heap memory {} (must \
             be 0), buffers made whole in place of reserved ones {}",
            n.tier,
            n.buffers,
            mb(n.reserved),
            mb(n.held),
            n.mapped,
            n.maps as f64 / frames,
            n.unmaps as f64 / frames,
            n.refused,
            n.whole,
        );
    }
    positions_report(frames, &delta);
    {
        let mut m = MISMATCHED.lock().unwrap_or_else(|e| e.into_inner());
        let said = m.1;
        if m.0.len() > said {
            tracing::debug!(
                "  host ray tracing, rehydrated structures whose leaves' opaque bit differs from their geometry's \
                 flag (the first {MISMATCHED_KEPT}):\n{}",
                m.0[said..].join("\n")
            );
            m.1 = m.0.len();
        }
    }
    // Per program: its bindings, then each site's agreement.
    let mut programs = Vec::new();
    let mut examples: Vec<String> = Vec::new();
    for (k, n) in pc.iter().enumerate() {
        let Some(hash) = vx_shader::emit::sites::program_hash(k) else {
            break;
        };
        let mut sites = Vec::new();
        for s in 0..vx_shader::emit::sites::sites_listed() {
            let Some((h, site, of, entry)) = vx_shader::emit::sites::counter_site(s) else {
                break;
            };
            if h != hash {
                continue;
            }
            // Numbered from 1, as the design numbers them, with the entry offset.
            let label = format!("site {} of {of} (E {entry:#x})", site + 1);
            let cell = |i: usize| delta.get(4 * s + i).copied().unwrap_or(0);
            // (a site without a candidate body counts nothing)
            if !vx_shader::emit::sites::has_body(s) {
                continue;
            }
            // The structure slot the site's view is bound at (`structure` keys by it).
            let view = vx_shader::emit::sites::view_slot(s as u32).unwrap_or(0) as usize;
            // (lanes traced, candidates, commits, committed hits)
            let lanes = cell(0);
            if lanes == 0 {
                continue;
            }
            let per = |i: usize| f64::from(cell(i)) / f64::from(lanes);
            sites.push(format!(
                "{label} (candidate body): {lanes} lanes traced, {} candidates ({:.2} per lane), {} commits ({:.2} per lane), committed hits {:.2}%",
                cell(1),
                per(1),
                cell(2),
                per(2),
                100.0 * per(3)
            ));
            examples.extend(samples(
                ready.counts_data as *mut u32,
                k,
                hash,
                s,
                view,
                &label,
            ));
        }
        if n.iter().all(|&v| v == 0) && sites.is_empty() {
            continue;
        }
        let per = |i: usize| n[i] as f64 / frames;
        programs.push(format!(
            "{hash:016x}: structure views bound to a host top level {:.2}, to the empty one {:.2}, dispatches \
             dropped before the host side was ready {:.2}, bound with its walks {:.2}; sites with a candidate \
             body (lanes over these frames): {}",
            per(P_BOUND_HOST),
            per(P_BOUND_EMPTY),
            per(P_DROPPED),
            per(P_WALKS_BOUND),
            if sites.is_empty() { "none".to_owned() } else { sites.join("; ") }
        ));
    }
    for (hash, n) in &declared {
        let per = |i: usize| n[i] as f64 / frames;
        programs.push(format!(
            "{hash}: (a replacement with declared structure views) structure views bound to a host top level \
             {:.2}, to the empty one {:.2}, dispatches dropped before the host side was ready {:.2}",
            per(P_BOUND_HOST),
            per(P_BOUND_EMPTY),
            per(P_DROPPED),
        ));
    }
    tracing::debug!(
        "  host ray tracing, query programs per frame: {}",
        if programs.is_empty() {
            "none".to_owned()
        } else {
            programs.join(" | ")
        }
    );
    if !examples.is_empty() {
        tracing::debug!(
            "  host ray tracing, committed hits' samples (lanes since the last report):\n{}",
            examples.join("\n")
        );
    }
}

#[cfg(test)]
mod live_parts_tests {
    use super::live_parts;

    #[test]
    fn live_parts_keeps_entry_arrays_aligned_and_filters_optional_holds() {
        let buffers = [1u8, 2, 3, 4];
        let leases = [10u8];
        let spans = [20u8];
        let ranges = [30u8, 40];
        let items = [
            (
                true,
                0x01,
                0x101,
                99,
                &buffers[0],
                Some(&leases[0]),
                Some(&spans[0]),
                Some(&ranges[0]),
            ),
            (false, 0x10, 0x110, 1, &buffers[1], None, None, None),
            (
                false,
                0x20,
                0x220,
                2,
                &buffers[2],
                Some(&leases[0]),
                None,
                Some(&ranges[0]),
            ),
            (
                false,
                0x30,
                0x330,
                3,
                &buffers[3],
                None,
                Some(&spans[0]),
                Some(&ranges[1]),
            ),
        ];
        let (table, offsets, buffers, leases, spans, ranges) =
            live_parts(items, 3, |r| usize::from(*r));
        assert_eq!(table, [0x10, 0x110, 0x20, 0x220, 0x30, 0x330]);
        assert_eq!(offsets, [1, 2, 3]);
        assert_eq!(buffers, [2, 3, 4]);
        assert_eq!(leases, [10]);
        assert_eq!(spans, [20]);
        assert_eq!(ranges, [30, 40]);
    }

    #[test]
    fn live_parts_holds_shared_slab_once_without_dropping_ranges() {
        let slab = 7u8;
        let ranges = [10u8, 20];
        let items = [
            (
                false,
                0x10,
                0x110,
                1,
                &slab,
                None::<&u8>,
                None::<&u8>,
                Some(&ranges[0]),
            ),
            (false, 0x20, 0x220, 2, &slab, None, None, Some(&ranges[1])),
        ];
        let (table, offsets, buffers, _, _, ranges) = live_parts(items, 2, |r| usize::from(*r));
        assert_eq!(table, [0x10, 0x110, 0x20, 0x220]);
        assert_eq!(offsets, [1, 2]);
        assert_eq!(buffers, [7]);
        assert_eq!(ranges, [10, 20]);
    }

    #[test]
    fn kept_indices_serve_only_the_same_decodes() {
        use super::same_decodes;
        let kept = [(0usize, 0x1000u64, 64u32, false), (2, 0x1100, 9, true)];
        let decodes = [
            (0usize, (0xa000u64, 12u64), 64u32, false, 384u32),
            (2, (0xb000, 12), 9, true, 384),
        ];
        let moved = [
            (0usize, (0xc000u64, 4u64), 64u32, false, 384u32),
            (2, (0xd000, 4), 9, true, 384),
        ];
        assert!(same_decodes(&kept, &decodes));
        assert!(same_decodes(&kept, &moved));
        assert!(!same_decodes(
            &kept,
            &[
                (1, (0xa000, 12), 64, false, 384),
                (2, (0xb000, 12), 9, true, 384)
            ]
        ));
        assert!(!same_decodes(
            &kept,
            &[
                (0, (0xa000, 12), 63, false, 384),
                (2, (0xb000, 12), 9, true, 384)
            ]
        ));
        assert!(!same_decodes(
            &kept,
            &[
                (0, (0xa000, 12), 64, true, 384),
                (2, (0xb000, 12), 9, true, 384)
            ]
        ));
        assert!(!same_decodes(&kept, &decodes[..1]));
    }

    #[test]
    #[ignore = "microbenchmark: live_parts inline FastSet dedup vs Arc clone + sort/dedup over 5000 BLASes"]
    fn bench_live_parts_dedup() {
        use std::sync::Arc;
        use std::time::Instant;

        let slabs: Vec<Arc<u64>> = (0..32u64).map(Arc::new).collect();
        let n = 5_000usize;
        let mut old_us = Vec::new();
        let mut new_us = Vec::new();
        for round in 0..80 {
            let inline = round % 2 == 1;
            let items = (0..n).map(|i| {
                let s = &slabs[i % slabs.len()];
                (
                    false,
                    (i as u64 + 1) * 256,
                    (i as u64 + 1) * 512,
                    i as u32,
                    s,
                    None::<&u8>,
                    None::<&u8>,
                    None::<&u8>,
                )
            });
            let t0 = Instant::now();
            if inline {
                let res = live_parts(items, n, |r| Arc::as_ptr(r) as usize);
                std::hint::black_box(res);
                new_us.push(t0.elapsed().as_secs_f64() * 1e6);
            } else {
                let mut table = Vec::with_capacity(n * 2);
                let mut offsets = Vec::with_capacity(n);
                let mut buffers = Vec::with_capacity(n);
                for (_, addr, gpu, off, buf, _, _, _) in items {
                    table.extend_from_slice(&[addr, gpu]);
                    offsets.push(off);
                    buffers.push(buf.clone());
                }
                buffers.sort_unstable_by_key(|r| Arc::as_ptr(r) as usize);
                buffers.dedup_by_key(|r| Arc::as_ptr(r) as usize);
                std::hint::black_box((table, offsets, buffers));
                old_us.push(t0.elapsed().as_secs_f64() * 1e6);
            }
        }
        old_us.sort_by(|a, b| a.total_cmp(b));
        new_us.sort_by(|a, b| a.total_cmp(b));
        let om = old_us[old_us.len() / 2];
        let nm = new_us[new_us.len() / 2];
        println!(
            "live_parts 5,000 BLASes / 32 slabs: clone+sort+dedup={om:.1} us | inline FastSet={nm:.1} us | speedup={:.2}x",
            om / nm
        );
    }

    #[test]
    fn triangles_shader_hoists_transform_loads_and_compiles() {
        use super::{D3DCompile, ID3DBlob, PCSTR, TRIANGLES, s};

        let loop_pos = TRIANGLES
            .find("for (uint t = id.x;")
            .expect("triangle loop present");
        let (before_loop, in_loop) = TRIANGLES.split_at(loop_pos);
        assert!(before_loop.contains("if (transform != 0u && id.x < triangles)"));
        assert_eq!(before_loop.matches("tf.Load4(").count(), 3);
        assert_eq!(in_loop.matches("tf.Load4(").count(), 0);

        // Compile the built-in cs_5_1 shader via D3DCompile to verify syntax and
        // register bindings without needing a GPU device.
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        // SAFETY: static source string and entry/target literals live for the call.
        let res = unsafe {
            D3DCompile(
                TRIANGLES.as_ptr().cast(),
                TRIANGLES.len(),
                PCSTR::null(),
                None,
                None,
                s!("main"),
                s!("cs_5_1"),
                0,
                0,
                &mut code,
                Some(&mut errors),
            )
        };
        assert!(res.is_ok(), "TRIANGLES shader failed to compile: {res:?}");
        let blob = code.expect("compiled DXBC blob");
        // SAFETY: valid COM blob returned by D3DCompile.
        assert!(unsafe { blob.GetBufferSize() } > 0);
    }

    #[test]
    fn copy_shader_uses_structured_uav_and_compiles() {
        use super::{COPY, D3DCompile, ID3DBlob, PCSTR, s};

        assert!(COPY.contains("RWStructuredBuffer<uint>"));
        assert!(!COPY.contains("RWByteAddressBuffer"));
        assert!(!COPY.contains(".Load4("));

        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        // SAFETY: static source string and entry/target literals live for the call.
        let res = unsafe {
            D3DCompile(
                COPY.as_ptr().cast(),
                COPY.len(),
                PCSTR::null(),
                None,
                None,
                s!("main"),
                s!("cs_5_1"),
                0,
                0,
                &mut code,
                Some(&mut errors),
            )
        };
        assert!(res.is_ok(), "COPY shader failed to compile: {res:?}");
        let blob = code.expect("compiled DXBC blob");
        // SAFETY: valid COM blob returned by D3DCompile.
        assert!(unsafe { blob.GetBufferSize() } > 0);
    }

    #[test]
    fn live_hash_resolves_all_entries_and_rejects_missing_keys() {
        use super::{NONE, build_live_hash, live_hash};

        let (empty_t, empty_o, empty_m) = build_live_hash(&[], &[]);
        assert!(empty_t.is_empty() && empty_o.is_empty() && empty_m == 0);

        let n = 4096usize;
        let mut table = Vec::with_capacity(n * 2);
        let mut offsets = Vec::with_capacity(n);
        for i in 0..n {
            let title = 0x1_0000_0000u64 + ((i as u64) * 0x1300) + 0x100;
            let host = 0x8_0000_0000u64 + ((i as u64) * 0x2100);
            table.push(title);
            table.push(host);
            offsets.push((i as u32) * 36);
        }
        let (htable, hoffsets, mask) = build_live_hash(&table, &offsets);
        assert!(mask.is_power_of_two() || (mask + 1).is_power_of_two());
        assert!(htable.len() >= n * 4);

        let lookup = |key: u64| -> Option<(u64, u32)> {
            let mut slot = (live_hash(key) & mask) as usize;
            loop {
                let k = htable[2 * slot];
                if k == key {
                    return Some((htable[2 * slot + 1], hoffsets[slot]));
                }
                if k == 0 {
                    return None;
                }
                slot = (slot + 1) & (mask as usize);
            }
        };

        for i in 0..n {
            let title = table[2 * i];
            let host = table[2 * i + 1];
            assert_eq!(lookup(title), Some((host, offsets[i])));
        }
        for miss in [0x100u64, 0x1_0000_0200, 0xFFFF_FF00_0000] {
            assert_eq!(lookup(miss), None);
        }
        assert!(hoffsets.contains(&NONE));
    }

    #[test]
    fn instances_and_decode_shaders_compile_at_opt_level3() {
        use super::{D3DCompile, DECODE, ID3DBlob, INSTANCES, PCSTR, TRIANGLES, s};

        const OPT_LEVEL3: u32 = 1 << 15;
        for (name, src) in [
            ("INSTANCES", INSTANCES),
            ("DECODE", DECODE),
            ("TRIANGLES", TRIANGLES),
        ] {
            let mut code: Option<ID3DBlob> = None;
            let mut errors: Option<ID3DBlob> = None;
            // SAFETY: static source string and entry/target literals live for the call.
            let res = unsafe {
                D3DCompile(
                    src.as_ptr().cast(),
                    src.len(),
                    PCSTR::null(),
                    None,
                    None,
                    s!("main"),
                    s!("cs_5_1"),
                    OPT_LEVEL3,
                    0,
                    &mut code,
                    Some(&mut errors),
                )
            };
            if res.is_err() {
                let msg = errors.map(|e| unsafe {
                    String::from_utf8_lossy(std::slice::from_raw_parts(
                        e.GetBufferPointer().cast::<u8>(),
                        e.GetBufferSize(),
                    ))
                    .into_owned()
                });
                panic!("{name} failed to compile at OPT_LEVEL3: {res:?} {msg:?}");
            }
            let blob = code.expect("compiled DXBC blob");
            assert!(unsafe { blob.GetBufferSize() } > 0);
        }
    }

    #[test]
    #[ignore = "RX 9070 XT D3D12 GPU timestamp A/B benchmark; run with --ignored --nocapture"]
    fn benchmark_instances_and_triangles_on_gpu() {
        use super::{
            D3D12_BUFFER_SRV, D3D12_BUFFER_UAV, D3D12_COMMAND_LIST_TYPE_DIRECT,
            D3D12_COMMAND_QUEUE_DESC, D3D12_COMPUTE_PIPELINE_STATE_DESC, D3D12_FENCE_FLAG_NONE,
            D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE, D3D12_HEAP_TYPE_DEFAULT,
            D3D12_HEAP_TYPE_GPU_UPLOAD, D3D12_HEAP_TYPE_READBACK, D3D12_HEAP_TYPE_UPLOAD,
            D3D12_QUERY_HEAP_DESC, D3D12_QUERY_HEAP_TYPE_TIMESTAMP, D3D12_QUERY_TYPE_TIMESTAMP,
            D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_FLAG_NONE,
            D3D12_RESOURCE_BARRIER_TYPE_UAV, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATES, D3D12_RESOURCE_UAV_BARRIER, D3D12_ROOT_PARAMETER_TYPE_SRV,
            D3D12_ROOT_PARAMETER_TYPE_UAV, D3D12_SHADER_BYTECODE, D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            D3D12CreateDevice, D3DCompile, DXGI_SAMPLE_DESC, ID3D12CommandAllocator,
            ID3D12CommandQueue, ID3D12Device, ID3D12Fence, ID3D12GraphicsCommandList,
            ID3D12PipelineState, ID3D12QueryHeap, ID3D12Resource, ID3D12RootSignature, ID3DBlob,
            INSTANCES, Interface, PCSTR, TRIANGLES, build_live_hash, s,
        };
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;

        let _ = (D3D12_BUFFER_SRV::default(), D3D12_BUFFER_UAV::default());
        const OLD_INSTANCES: &str = r"
cbuffer C : register(b0) { uint count; uint entries; uint bias; uint unused; };
ByteAddressBuffer src : register(t0);
ByteAddressBuffer table : register(t1);
RWByteAddressBuffer outb : register(u0);
RWByteAddressBuffer misses : register(u1);
ByteAddressBuffer copies : register(t2);
RWByteAddressBuffer arrayb : register(u2);
bool before(uint2 a, uint2 b) { return a.y < b.y || (a.y == b.y && a.x < b.x); }
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint i = id.x;
    if (i >= count) return;
    uint at = bias + 64u * i;
    uint4 d0 = src.Load4(at);
    uint4 d1 = src.Load4(at + 16u);
    uint4 d2 = src.Load4(at + 32u);
    uint4 d3 = src.Load4(at + 48u);
    d3.y &= 0x0FFFFFFFu;
    uint2 blas = d3.zw;
    uint copy = 4294967295u;
    if (blas.x != 0u || blas.y != 0u) {
        uint lo = 0u;
        uint hi = entries;
        while (lo < hi) {
            uint mid = (lo + hi) / 2u;
            if (before(table.Load2(16u * mid), blas)) lo = mid + 1u; else hi = mid;
        }
        bool found = false;
        if (lo < entries) {
            uint2 k = table.Load2(16u * lo);
            found = k.x == blas.x && k.y == blas.y;
        }
        if (found) {
            d3.zw = table.Load2(16u * lo + 8u);
            copy = copies.Load(4u * lo);
        } else {
            d3.x &= 0x00FFFFFFu;
            d3.zw = uint2(0u, 0u);
            uint was;
            misses.InterlockedAdd(0, 1u, was);
        }
    }
    outb.Store4(64u * i, d0);
    outb.Store4(64u * i + 16u, d1);
    outb.Store4(64u * i + 32u, d2);
    outb.Store4(64u * i + 48u, d3);
    arrayb.Store(4u * i, copy);
}
";
        const OLD_TRIANGLES: &str = r"
cbuffer C : register(b0) {
    uint triangles; uint first; uint geometry; uint geometries;
    uint format; uint stride; uint vertices; uint vbias;
    uint index_size; uint ibias; uint transform; uint tbias;
    uint threads; uint unused0; uint unused1; uint unused2;
};
ByteAddressBuffer vb : register(t0);
ByteAddressBuffer ib : register(t1);
ByteAddressBuffer tf : register(t2);
RWByteAddressBuffer outb : register(u0);
uint byte_at(uint a) { return (vb.Load(a & ~3u) >> ((a & 3u) * 8u)) & 0xFFu; }
uint half_at(uint a) { return (vb.Load(a & ~3u) >> ((a & 2u) * 8u)) & 0xFFFFu; }
float unorm16(uint h) { return float(h) / 65535.0; }
float snorm16(uint h) { return max(float(asint(h << 16u) >> 16) / 32767.0, -1.0); }
float unorm8(uint b) { return float(b) / 255.0; }
float snorm8(uint b) { return max(float(asint(b << 24u) >> 24) / 127.0, -1.0); }
float3 vertex(uint v) {
    uint a = vbias + stride * min(v, vertices - 1u);
    if (format == 6u) return asfloat(vb.Load3(a));
    if (format == 10u) return f16tof32(uint3(half_at(a), half_at(a + 2u), half_at(a + 4u)));
    if (format == 34u) return float3(f16tof32(uint2(half_at(a), half_at(a + 2u))), 0.0);
    if (format == 13u) return float3(snorm16(half_at(a)), snorm16(half_at(a + 2u)), snorm16(half_at(a + 4u)));
    if (format == 37u) return float3(snorm16(half_at(a)), snorm16(half_at(a + 2u)), 0.0);
    if (format == 11u) return float3(unorm16(half_at(a)), unorm16(half_at(a + 2u)), unorm16(half_at(a + 4u)));
    if (format == 35u) return float3(unorm16(half_at(a)), unorm16(half_at(a + 2u)), 0.0);
    if (format == 24u) {
        uint w = vb.Load(a);
        return float3(float(w & 0x3FFu), float((w >> 10) & 0x3FFu), float((w >> 20) & 0x3FFu)) / 1023.0;
    }
    if (format == 28u) return float3(unorm8(byte_at(a)), unorm8(byte_at(a + 1u)), unorm8(byte_at(a + 2u)));
    if (format == 31u) return float3(snorm8(byte_at(a)), snorm8(byte_at(a + 1u)), snorm8(byte_at(a + 2u)));
    if (format == 49u) return float3(unorm8(byte_at(a)), unorm8(byte_at(a + 1u)), 0.0);
    if (format == 51u) return float3(snorm8(byte_at(a)), snorm8(byte_at(a + 1u)), 0.0);
    return float3(0.0, 0.0, 0.0);
}
uint index_of(uint k) {
    if (index_size == 0u) return k;
    if (index_size == 2u) {
        uint a = ibias + 2u * k;
        return (ib.Load(a & ~3u) >> ((a & 2u) * 8u)) & 0xFFFFu;
    }
    return ib.Load(ibias + 4u * k);
}
float3 placed(float3 p, float4 r0, float4 r1, float4 r2) {
    if (transform == 0u) return p;
    return float3(dot(r0.xyz, p) + r0.w, dot(r1.xyz, p) + r1.w, dot(r2.xyz, p) + r2.w);
}
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x == 0u) {
        if (geometry == 0u) outb.Store(0u, geometries);
        outb.Store(4u + 4u * geometry, first);
        if (geometry + 1u == geometries) outb.Store(8u + 4u * geometry, first + triangles);
    }
    float4 r0 = float4(0.0, 0.0, 0.0, 0.0);
    float4 r1 = float4(0.0, 0.0, 0.0, 0.0);
    float4 r2 = float4(0.0, 0.0, 0.0, 0.0);
    if (transform != 0u && id.x < triangles) {
        r0 = asfloat(tf.Load4(tbias));
        r1 = asfloat(tf.Load4(tbias + 16u));
        r2 = asfloat(tf.Load4(tbias + 32u));
    }
    uint area = 4u * (geometries + 2u);
    for (uint t = id.x; t < triangles; t += threads) {
        float3 p0 = placed(vertex(index_of(3u * t)), r0, r1, r2);
        float3 p1 = placed(vertex(index_of(3u * t + 1u)), r0, r1, r2);
        float3 p2 = placed(vertex(index_of(3u * t + 2u)), r0, r1, r2);
        uint at = area + 36u * (first + t);
        outb.Store3(at, asuint(p0));
        outb.Store3(at + 12u, asuint(p1));
        outb.Store3(at + 24u, asuint(p2));
    }
}
";
        let mut dev_opt: Option<ID3D12Device> = None;
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev_opt) }
            .expect("D3D12 device");
        let dev = dev_opt.unwrap();

        let mk_buf =
            |bytes: u64, heap: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES| -> ID3D12Resource {
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: bytes.max(256),
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    Flags: if heap == D3D12_HEAP_TYPE_DEFAULT {
                        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
                    } else {
                        D3D12_RESOURCE_FLAG_NONE
                    },
                    ..Default::default()
                };
                let mut r: Option<ID3D12Resource> = None;
                unsafe {
                    dev.CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES {
                            Type: heap,
                            ..Default::default()
                        },
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        state,
                        None,
                        &mut r,
                    )
                }
                .unwrap();
                r.unwrap()
            };
        let mk_pso = |src: &str,
                      flags: u32,
                      consts: u32,
                      srvs: u32,
                      uavs: u32|
         -> (ID3D12RootSignature, ID3D12PipelineState) {
            let mut code: Option<ID3DBlob> = None;
            let mut err: Option<ID3DBlob> = None;
            unsafe {
                D3DCompile(
                    src.as_ptr().cast(),
                    src.len(),
                    PCSTR::null(),
                    None,
                    None,
                    s!("main"),
                    s!("cs_5_1"),
                    flags,
                    0,
                    &mut code,
                    Some(&mut err),
                )
            }
            .expect("D3DCompile");
            let code = code.unwrap();
            let mut params = vec![crate::host::root_param_constants(0, consts)];
            params.extend(
                (0..srvs)
                    .map(|r| crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, r)),
            );
            params.extend(
                (0..uavs)
                    .map(|r| crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, r)),
            );
            let root = crate::host::root_signature_from_params(&dev, &params).unwrap();
            let pso = unsafe {
                let bytes = std::slice::from_raw_parts(
                    code.GetBufferPointer().cast::<u8>(),
                    code.GetBufferSize(),
                );
                dev.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: bytes.as_ptr().cast(),
                        BytecodeLength: bytes.len(),
                    },
                    ..Default::default()
                })
            }
            .unwrap();
            (root, pso)
        };
        let uav_b = || D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                    pResource: std::mem::ManuallyDrop::new(None),
                }),
            },
        };

        unsafe {
            let queue: ID3D12CommandQueue = dev
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .unwrap();
            let freq = queue.GetTimestampFrequency().unwrap() as f64;
            let alloc: ID3D12CommandAllocator = dev
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .unwrap();
            let list: ID3D12GraphicsCommandList = dev
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .unwrap();
            list.Close().unwrap();
            let mut qheap: Option<ID3D12QueryHeap> = None;
            dev.CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                    Count: 256,
                    NodeMask: 0,
                },
                &mut qheap,
            )
            .unwrap();
            let qheap = qheap.unwrap();
            let qbuf = mk_buf(
                256 * 8,
                D3D12_HEAP_TYPE_READBACK,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let mut fval = 0u64;

            // --- 1. INSTANCES benchmark (16,384 live BLASes, 65,536 instances) ---
            const LIVE_N: usize = 16_384;
            const INST_N: usize = 65_536;
            let mut sorted_tbl = Vec::with_capacity(LIVE_N * 2);
            let mut sorted_off = Vec::with_capacity(LIVE_N);
            for i in 0..LIVE_N {
                sorted_tbl.push(0x1_0000_0000u64 + (i as u64) * 0x1000 + 0x100);
                sorted_tbl.push(0x8_0000_0000u64 + (i as u64) * 0x2000);
                sorted_off.push((i as u32) * 36);
            }
            let (htbl, hoff, hmask) = build_live_hash(&sorted_tbl, &sorted_off);

            let src_inst = mk_buf(
                (INST_N * 64) as u64,
                D3D12_HEAP_TYPE_UPLOAD,
                D3D12_RESOURCE_STATE_GENERIC_READ,
            );
            let mut p = std::ptr::null_mut();
            src_inst.Map(0, None, Some(&mut p)).unwrap();
            let inst_u32 = std::slice::from_raw_parts_mut(p.cast::<u32>(), INST_N * 16);
            for i in 0..INST_N {
                let idx = (i * 2654435761usize) % LIVE_N;
                let addr = if i % 64 == 0 {
                    0xDEAD_BEEF_0100u64
                } else {
                    sorted_tbl[idx * 2]
                };
                let base = i * 16;
                inst_u32[base..base + 12].fill(0x3F80_0000);
                inst_u32[base + 12] = 0xFF00_0000 | (i as u32 & 0x00FF_FFFF);
                inst_u32[base + 13] = 0xC100_0000;
                inst_u32[base + 14] = addr as u32;
                inst_u32[base + 15] = (addr >> 32) as u32;
            }
            src_inst.Unmap(0, None);

            // Old: UPLOAD (PCIe RAM) sorted table
            let old_tbl_bytes = (sorted_tbl.len() * 8) as u64;
            let old_off_at = old_tbl_bytes.next_multiple_of(16);
            let old_buf = mk_buf(
                old_off_at + (sorted_off.len() * 4) as u64,
                D3D12_HEAP_TYPE_UPLOAD,
                D3D12_RESOURCE_STATE_GENERIC_READ,
            );
            old_buf.Map(0, None, Some(&mut p)).unwrap();
            std::ptr::copy_nonoverlapping(
                sorted_tbl.as_ptr().cast::<u8>(),
                p.cast::<u8>(),
                sorted_tbl.len() * 8,
            );
            std::ptr::copy_nonoverlapping(
                sorted_off.as_ptr().cast::<u8>(),
                p.cast::<u8>().add(old_off_at as usize),
                sorted_off.len() * 4,
            );
            old_buf.Unmap(0, None);

            // New: GPU_UPLOAD (VRAM) hash table (fallback to UPLOAD if unsupported)
            let new_tbl_bytes = (htbl.len() * 8) as u64;
            let new_off_at = new_tbl_bytes.next_multiple_of(16);
            let new_total = new_off_at + (hoff.len() * 4) as u64;
            let new_buf = {
                let mut r: Option<ID3D12Resource> = None;
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: new_total,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    Flags: D3D12_RESOURCE_FLAG_NONE,
                    ..Default::default()
                };
                if dev
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES {
                            Type: D3D12_HEAP_TYPE_GPU_UPLOAD,
                            ..Default::default()
                        },
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut r,
                    )
                    .is_ok()
                {
                    r.unwrap()
                } else {
                    mk_buf(
                        new_total,
                        D3D12_HEAP_TYPE_UPLOAD,
                        D3D12_RESOURCE_STATE_GENERIC_READ,
                    )
                }
            };
            new_buf.Map(0, None, Some(&mut p)).unwrap();
            std::ptr::copy_nonoverlapping(
                htbl.as_ptr().cast::<u8>(),
                p.cast::<u8>(),
                htbl.len() * 8,
            );
            std::ptr::copy_nonoverlapping(
                hoff.as_ptr().cast::<u8>(),
                p.cast::<u8>().add(new_off_at as usize),
                hoff.len() * 4,
            );
            new_buf.Unmap(0, None);

            let out_b = mk_buf(
                (INST_N * 64) as u64,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let out_a = mk_buf(
                (INST_N * 64) as u64,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let arr_b = mk_buf(
                (INST_N * 4) as u64,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let arr_a = mk_buf(
                (INST_N * 4) as u64,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let misses = mk_buf(
                256,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );

            let (rt_old_i, pso_old_i) = mk_pso(OLD_INSTANCES, 0, 4, 3, 3);
            let (rt_new_i, pso_new_i) = mk_pso(INSTANCES, 1 << 15, 4, 3, 3);

            const PAIRS: usize = 30;
            alloc.Reset().unwrap();
            list.Reset(&alloc, None).unwrap();
            let dispatch_inst = |old: bool| {
                if old {
                    list.SetComputeRootSignature(&rt_old_i);
                    list.SetPipelineState(&pso_old_i);
                    let c = [INST_N as u32, LIVE_N as u32, 0u32, 0u32];
                    list.SetComputeRoot32BitConstants(0, 4, c.as_ptr().cast(), 0);
                    list.SetComputeRootShaderResourceView(1, src_inst.GetGPUVirtualAddress());
                    list.SetComputeRootShaderResourceView(2, old_buf.GetGPUVirtualAddress());
                    list.SetComputeRootShaderResourceView(
                        3,
                        old_buf.GetGPUVirtualAddress() + old_off_at,
                    );
                    list.SetComputeRootUnorderedAccessView(4, out_b.GetGPUVirtualAddress());
                    list.SetComputeRootUnorderedAccessView(5, misses.GetGPUVirtualAddress());
                    list.SetComputeRootUnorderedAccessView(6, arr_b.GetGPUVirtualAddress());
                } else {
                    list.SetComputeRootSignature(&rt_new_i);
                    list.SetPipelineState(&pso_new_i);
                    let c = [INST_N as u32, hmask, 0u32, 0u32];
                    list.SetComputeRoot32BitConstants(0, 4, c.as_ptr().cast(), 0);
                    list.SetComputeRootShaderResourceView(1, src_inst.GetGPUVirtualAddress());
                    list.SetComputeRootShaderResourceView(2, new_buf.GetGPUVirtualAddress());
                    list.SetComputeRootShaderResourceView(
                        3,
                        new_buf.GetGPUVirtualAddress() + new_off_at,
                    );
                    list.SetComputeRootUnorderedAccessView(4, out_a.GetGPUVirtualAddress());
                    list.SetComputeRootUnorderedAccessView(5, misses.GetGPUVirtualAddress());
                    list.SetComputeRootUnorderedAccessView(6, arr_a.GetGPUVirtualAddress());
                }
                list.Dispatch((INST_N as u32).div_ceil(64), 1, 1);
            };
            for _ in 0..8 {
                dispatch_inst(true);
                dispatch_inst(false);
            }
            list.ResourceBarrier(&[uav_b()]);
            for i in 0..PAIRS {
                let q = (i * 4) as u32;
                let order = if i % 2 == 0 {
                    [true, false]
                } else {
                    [false, true]
                };
                for (j, &is_old) in order.iter().enumerate() {
                    let q0 = q + (j * 2) as u32;
                    list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, q0);
                    dispatch_inst(is_old);
                    list.ResourceBarrier(&[uav_b()]);
                    list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, q0 + 1);
                }
            }
            list.ResolveQueryData(
                &qheap,
                D3D12_QUERY_TYPE_TIMESTAMP,
                0,
                (PAIRS * 4) as u32,
                &qbuf,
                0,
            );
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            fval += 1;
            queue.Signal(&fence, fval).unwrap();
            while fence.GetCompletedValue() < fval {
                std::thread::yield_now();
            }

            qbuf.Map(0, None, Some(&mut p)).unwrap();
            let ts = std::slice::from_raw_parts(p.cast::<u64>(), PAIRS * 4);
            let (mut b_us, mut a_us) = (Vec::new(), Vec::new());
            for i in 0..PAIRS {
                let d0 = (ts[i * 4 + 1].saturating_sub(ts[i * 4]) as f64) * 1e6 / freq;
                let d1 = (ts[i * 4 + 3].saturating_sub(ts[i * 4 + 2]) as f64) * 1e6 / freq;
                if i % 2 == 0 {
                    b_us.push(d0);
                    a_us.push(d1);
                } else {
                    a_us.push(d0);
                    b_us.push(d1);
                }
            }
            qbuf.Unmap(0, None);
            b_us.sort_by(|x, y| x.total_cmp(y));
            a_us.sort_by(|x, y| x.total_cmp(y));
            eprintln!(
                "\n=== RX 9070 XT Track 2 RT Helper Benchmarks (30 interleaved pairs) ===\n  INSTANCES (16K BLAS, 64K inst) | {:6.1} us -> {:6.1} us ({:+.1}%, {:.2}x)",
                b_us[PAIRS / 2],
                a_us[PAIRS / 2],
                (a_us[PAIRS / 2] - b_us[PAIRS / 2]) / b_us[PAIRS / 2] * 100.0,
                b_us[PAIRS / 2] / a_us[PAIRS / 2]
            );

            // --- 2. TRIANGLES benchmark (262,144 triangles, 16-bit indices, format 10 FP16x3) ---
            const TRIS: usize = 262_144;
            const VERTS: usize = 65_536;
            let vb = mk_buf(
                (VERTS * 8) as u64,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_STATE_COMMON,
            );
            let ib = mk_buf(
                (TRIS * 6) as u64,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_STATE_COMMON,
            );
            let tf = mk_buf(256, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
            let tri_out = mk_buf(
                (16 + TRIS * 36) as u64,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let (rt_old_t, pso_old_t) = mk_pso(OLD_TRIANGLES, 0, 16, 3, 1);
            let (rt_new_t, pso_new_t) = mk_pso(TRIANGLES, 1 << 15, 16, 3, 1);
            for (label, fmt, stride) in [
                ("TRIANGLES (262K, fp16x3+u16)", 10u32, 8u32),
                ("TRIANGLES (262K, fp32x3+u16)", 6u32, 12u32),
            ] {
                let groups = (TRIS as u32).div_ceil(64).min(65535);
                let consts = [
                    TRIS as u32,
                    0,
                    0,
                    1,
                    fmt,
                    stride,
                    VERTS as u32,
                    0,
                    2,
                    0,
                    0,
                    0,
                    groups * 64,
                    0,
                    0,
                    0,
                ];
                alloc.Reset().unwrap();
                list.Reset(&alloc, None).unwrap();
                let disp_t = |old: bool| {
                    if old {
                        list.SetComputeRootSignature(&rt_old_t);
                        list.SetPipelineState(&pso_old_t);
                    } else {
                        list.SetComputeRootSignature(&rt_new_t);
                        list.SetPipelineState(&pso_new_t);
                    }
                    list.SetComputeRoot32BitConstants(0, 16, consts.as_ptr().cast(), 0);
                    list.SetComputeRootShaderResourceView(1, vb.GetGPUVirtualAddress());
                    list.SetComputeRootShaderResourceView(2, ib.GetGPUVirtualAddress());
                    list.SetComputeRootShaderResourceView(3, tf.GetGPUVirtualAddress());
                    list.SetComputeRootUnorderedAccessView(4, tri_out.GetGPUVirtualAddress());
                    list.Dispatch(groups, 1, 1);
                };
                for _ in 0..6 {
                    disp_t(true);
                    disp_t(false);
                }
                list.ResourceBarrier(&[uav_b()]);
                for i in 0..PAIRS {
                    let q = (i * 4) as u32;
                    let order = if i % 2 == 0 {
                        [true, false]
                    } else {
                        [false, true]
                    };
                    for (j, &is_old) in order.iter().enumerate() {
                        let q0 = q + (j * 2) as u32;
                        list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, q0);
                        disp_t(is_old);
                        list.ResourceBarrier(&[uav_b()]);
                        list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, q0 + 1);
                    }
                }
                list.ResolveQueryData(
                    &qheap,
                    D3D12_QUERY_TYPE_TIMESTAMP,
                    0,
                    (PAIRS * 4) as u32,
                    &qbuf,
                    0,
                );
                list.Close().unwrap();
                queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                fval += 1;
                queue.Signal(&fence, fval).unwrap();
                while fence.GetCompletedValue() < fval {
                    std::thread::yield_now();
                }

                qbuf.Map(0, None, Some(&mut p)).unwrap();
                let ts = std::slice::from_raw_parts(p.cast::<u64>(), PAIRS * 4);
                let (mut b_us, mut a_us) = (Vec::new(), Vec::new());
                for i in 0..PAIRS {
                    let d0 = (ts[i * 4 + 1].saturating_sub(ts[i * 4]) as f64) * 1e6 / freq;
                    let d1 = (ts[i * 4 + 3].saturating_sub(ts[i * 4 + 2]) as f64) * 1e6 / freq;
                    if i % 2 == 0 {
                        b_us.push(d0);
                        a_us.push(d1);
                    } else {
                        a_us.push(d0);
                        b_us.push(d1);
                    }
                }
                qbuf.Unmap(0, None);
                b_us.sort_by(|x, y| x.total_cmp(y));
                a_us.sort_by(|x, y| x.total_cmp(y));
                eprintln!(
                    "  {label:30} | {:6.1} us -> {:6.1} us ({:+.1}%, {:.2}x)",
                    b_us[PAIRS / 2],
                    a_us[PAIRS / 2],
                    (a_us[PAIRS / 2] - b_us[PAIRS / 2]) / b_us[PAIRS / 2] * 100.0,
                    b_us[PAIRS / 2] / a_us[PAIRS / 2]
                );
            }
        }
    }

    #[test]
    fn static_blas_fast_trace_defaults_to_nvidia_only_with_env_override() {
        use super::resolve_static_blas_fast_trace;
        assert!(resolve_static_blas_fast_trace(true, None));
        assert!(!resolve_static_blas_fast_trace(false, None));
        assert!(resolve_static_blas_fast_trace(false, Some("1")));
        assert!(resolve_static_blas_fast_trace(false, Some("true")));
        assert!(resolve_static_blas_fast_trace(false, Some("on")));
        assert!(resolve_static_blas_fast_trace(false, Some("yes")));
        assert!(!resolve_static_blas_fast_trace(true, Some("0")));
        assert!(!resolve_static_blas_fast_trace(true, Some("false")));
        assert!(!resolve_static_blas_fast_trace(true, Some("off")));
        assert!(!resolve_static_blas_fast_trace(true, Some("no")));
        assert!(!resolve_static_blas_fast_trace(false, Some("invalid")));
        assert!(resolve_static_blas_fast_trace(true, Some("invalid")));
    }

    #[test]
    fn prefer_fast_trace_applies_only_to_static_blases_when_enabled() {
        use super::{
            ALLOW_COMPACTION, ALLOW_UPDATE, PERFORM_UPDATE, PREFER_FAST_BUILD, PREFER_FAST_TRACE,
            effective_blas_flags,
        };
        // When disabled, static BLASes strip title PREFER_FAST_TRACE while
        // dynamic (`ALLOW_UPDATE` / `PERFORM_UPDATE`) BLASes and TLASes pass through masked to 0x3F.
        for raw in 0u32..=0x3F {
            let expected_blas = if (raw & (ALLOW_UPDATE | PERFORM_UPDATE)) == 0 {
                raw & !PREFER_FAST_TRACE
            } else {
                raw
            };
            assert_eq!(
                effective_blas_flags(false, raw | 0xFF00, false),
                expected_blas
            );
            assert_eq!(effective_blas_flags(true, raw | 0xFF00, false), raw);
        }
        assert_eq!(
            effective_blas_flags(false, ALLOW_COMPACTION | PREFER_FAST_TRACE, false),
            ALLOW_COMPACTION
        );
        assert_eq!(
            effective_blas_flags(false, ALLOW_COMPACTION | PREFER_FAST_BUILD, false),
            ALLOW_COMPACTION | PREFER_FAST_BUILD
        );
        assert_eq!(
            effective_blas_flags(false, ALLOW_UPDATE | PREFER_FAST_TRACE, false),
            ALLOW_UPDATE | PREFER_FAST_TRACE
        );
        assert_eq!(
            effective_blas_flags(false, PERFORM_UPDATE | PREFER_FAST_TRACE, false),
            PERFORM_UPDATE | PREFER_FAST_TRACE
        );
        // Static BLASes default to fast trace unless the title asks for fast build.
        assert_eq!(effective_blas_flags(false, 0, true), PREFER_FAST_TRACE);
        assert_eq!(
            effective_blas_flags(false, PREFER_FAST_BUILD, true),
            PREFER_FAST_BUILD
        );
        assert_eq!(
            effective_blas_flags(false, ALLOW_COMPACTION | PREFER_FAST_BUILD, true),
            ALLOW_COMPACTION | PREFER_FAST_BUILD
        );
        // Dynamic BLASes and TLASes stay untouched.
        assert_eq!(
            effective_blas_flags(false, ALLOW_UPDATE | PREFER_FAST_BUILD, true),
            ALLOW_UPDATE | PREFER_FAST_BUILD
        );
        assert_eq!(
            effective_blas_flags(
                false,
                ALLOW_UPDATE | PERFORM_UPDATE | PREFER_FAST_BUILD,
                true
            ),
            ALLOW_UPDATE | PERFORM_UPDATE | PREFER_FAST_BUILD
        );
        assert_eq!(
            effective_blas_flags(true, PREFER_FAST_BUILD, true),
            PREFER_FAST_BUILD
        );
        assert_eq!(effective_blas_flags(true, 0, true), 0);
    }

    #[test]
    fn in_place_update_preserves_prior_compactability() {
        use super::{ALLOW_COMPACTION, compactable_after_build};

        // A full build with ALLOW_COMPACTION is compactable.
        assert!(compactable_after_build(ALLOW_COMPACTION, false, false));
        // An NVIDIA in-place update strips ALLOW_COMPACTION from D3D12 flags, but the
        // structure stays as compactable as the full build it stands on.
        assert!(compactable_after_build(0, true, true));
        // An update of a structure that was never compactable stays not compactable.
        assert!(!compactable_after_build(0, true, false));
        // A fresh full build without the flag is not compactable, whatever stood there before.
        assert!(!compactable_after_build(0, false, true));
    }

    #[test]
    fn a_build_never_writes_past_the_range_the_title_gave_it() {
        use super::{build_room, build_writes};

        const KIB4: u64 = 4096;
        const KIB8: u64 = 8192;
        assert!(build_writes(true, Some(KIB4), KIB8) <= build_room(None, Some(KIB4)));
        assert!(build_writes(false, Some(KIB4), KIB8) > build_room(None, Some(KIB4)));
        assert_eq!(build_room(Some(2048), Some(KIB4)), 2048);
        assert!(build_writes(true, Some(KIB4), KIB8) > build_room(Some(2048), Some(KIB4)));
        assert_eq!(build_room(None, None), u64::MAX);
        assert!(build_writes(false, Some(KIB4), KIB8) <= build_room(None, None));

        const COMPACTED: u64 = 42_112;
        const REBUILD: u64 = 64_896;
        assert!(build_writes(false, Some(COMPACTED), REBUILD) > build_room(None, Some(COMPACTED)));
        assert!(
            build_writes(false, Some(COMPACTED), REBUILD)
                > build_room(Some(65_536), Some(COMPACTED))
        );
        assert!(build_writes(true, Some(COMPACTED), REBUILD) <= build_room(None, Some(COMPACTED)));
        assert!(
            build_writes(true, Some(COMPACTED), REBUILD)
                <= build_room(Some(65_536), Some(COMPACTED))
        );
        assert_eq!(build_writes(true, None, REBUILD), REBUILD);
        assert!(build_writes(false, None, REBUILD) > build_room(None, Some(0)));
    }
}

#[cfg(test)]
mod kept_whole_tests {
    use std::cell::Cell;

    use super::{ALLOW_UPDATE, AsClone, kept_whole, sized_here};

    #[test]
    fn a_compaction_copy_of_a_source_kept_whole_is_a_clone_and_of_one_not_it_compacts() {
        assert_eq!(AsClone::of(true, || true), Some(AsClone::Whole));
        assert_eq!(AsClone::of(true, || false), None);
    }

    #[test]
    fn an_unflagged_source_is_counted_unflagged_kept_whole_or_not() {
        assert_eq!(AsClone::of(false, || false), Some(AsClone::Unflagged));
        assert_eq!(AsClone::of(false, || true), Some(AsClone::Unflagged));
    }

    #[test]
    fn a_compaction_copy_of_an_unflagged_source_never_asks_whether_it_is_kept_whole() {
        let asked = Cell::new(false);
        let whole = || {
            asked.set(true);
            true
        };
        assert_eq!(AsClone::of(false, whole), Some(AsClone::Unflagged));
        assert!(!asked.get());
    }

    #[test]
    fn a_build_with_no_compacted_size_qword_never_asks_whether_it_is_kept_whole() {
        let asked = Cell::new(false);
        let whole = |_| {
            asked.set(true);
            true
        };
        assert!(!sized_here(false, ALLOW_UPDATE, whole));
        assert!(!asked.get());
    }

    #[test]
    fn a_build_with_a_qword_is_sized_here_exactly_when_it_is_kept_whole() {
        assert!(sized_here(true, ALLOW_UPDATE, |updatable| updatable));
        assert!(!sized_here(true, 0, |updatable| updatable));
        assert!(!sized_here(true, ALLOW_UPDATE, |_| false));
    }

    #[test]
    fn on_nvidia_under_wine_a_structure_that_takes_updates_is_kept_whole() {
        assert!(kept_whole(true, true, true));
    }

    #[test]
    fn static_structures_native_windows_and_other_vendors_keep_compaction() {
        assert!(!kept_whole(false, true, true));
        assert!(!kept_whole(true, false, true));
        assert!(!kept_whole(true, true, false));
        assert!(!kept_whole(false, false, false));
    }
}

#[cfg(test)]
mod blas_cache_tests {
    use super::*;

    #[test]
    fn the_switch_gives_the_cap_in_bytes() {
        assert_eq!(parse_blas_cache(None), BLAS_CACHE_MB << 20);
        for off in ["0", "off", " OFF ", "false", "no"] {
            assert_eq!(parse_blas_cache(Some(off)), 0, "{off}");
        }
        assert_eq!(parse_blas_cache(Some("16")), 16 << 20);
        assert_eq!(parse_blas_cache(Some(" 64 ")), 64 << 20);
        assert_eq!(parse_blas_cache(Some("4096")), 4096 << 20);
        for other in ["1", "15", "4097", "on", "", "-1"] {
            assert_eq!(
                parse_blas_cache(Some(other)),
                BLAS_CACHE_MB << 20,
                "{other}"
            );
        }
    }

    #[test]
    fn a_content_is_sealed_from_pending_only_and_spoiled_for_good() {
        let c = Content::new(7);
        assert!(!c.sealed());
        assert!(c.seal());
        assert!(c.sealed());
        // (sealed already: not sealed a second time)
        assert!(!c.seal());
        assert!(c.sealed());
        c.spoil();
        assert!(!c.sealed());
        assert!(!c.seal());
        assert!(!c.sealed());
        // Spoiled while pending (its inputs were taken back): never sealed after.
        let c = Content::new(8);
        c.spoil();
        assert!(!c.seal());
        assert!(!c.sealed());
    }

    #[test]
    fn the_least_recently_used_is_let_go_first_and_the_cap_holds() {
        let mut q = Quarantine::<&str>::new();
        assert!(q.put(1, "a", 40, 100).is_empty());
        assert!(q.put(2, "b", 40, 100).is_empty());
        // `a` is used: `b` is now the least recently used.
        assert_eq!(q.get(1), Some(&"a"));
        assert_eq!(q.put(3, "c", 40, 100), vec!["b"]);
        assert_eq!((q.len(), q.bytes), (2, 80));
        assert!(q.get(2).is_none());
        // One that needs the room of both.
        assert_eq!(q.put(4, "d", 100, 100), vec!["a", "c"]);
        assert_eq!((q.len(), q.bytes), (1, 100));
        assert_eq!(q.remove(4), Some("d"));
        assert_eq!((q.len(), q.bytes), (0, 0));
        assert!(q.by_use.is_empty());
        assert!(q.remove(4).is_none());
    }

    #[test]
    fn a_key_kept_already_keeps_its_value_and_one_over_the_cap_alone_is_not_kept() {
        let mut q = Quarantine::<&str>::new();
        assert!(q.put(1, "first", 10, 100).is_empty());
        assert!(q.put(2, "other", 10, 100).is_empty());
        // The value given is returned, the kept one stays and is used now.
        assert_eq!(q.put(1, "second", 10, 100), vec!["second"]);
        assert_eq!((q.len(), q.bytes), (2, 20));
        assert_eq!(q.put(3, "large", 85, 100), vec!["other"]);
        assert_eq!(q.get(1), Some(&"first"));
        // Over the cap alone: returned, and nothing kept is let go of for it.
        assert_eq!(q.put(4, "huge", 101, 100), vec!["huge"]);
        assert_eq!((q.len(), q.bytes), (2, 95));
        // A cap of 0 keeps nothing.
        assert_eq!(Quarantine::<&str>::new().put(1, "any", 1, 0), vec!["any"]);
    }

    #[test]
    fn what_is_let_go_of_is_the_callers_to_drop_and_a_shared_value_lives_on() {
        let range = Arc::new(());
        let mut q = Quarantine::<Arc<()>>::new();
        // Kept at its first name's end.
        assert!(q.put(1, range.clone(), 60, 100).is_empty());
        // A second name takes it: one count more, the kept one stays.
        let second = q.get(1).cloned().unwrap();
        assert_eq!(Arc::strong_count(&range), 3);
        // The second name ends: its count comes back from `put` and is dropped by the caller.
        let back = q.put(1, second, 60, 100);
        assert_eq!((back.len(), q.len()), (1, 1));
        drop(back);
        assert_eq!(Arc::strong_count(&range), 2);
        // Let go of for the cap: the last count is the caller's.
        let let_go = q.put(2, Arc::new(()), 60, 100);
        assert_eq!(let_go.len(), 1);
        assert!(Arc::ptr_eq(&let_go[0], &range));
        drop(let_go);
        assert_eq!(Arc::strong_count(&range), 1);
    }

    #[test]
    fn a_range_taken_back_meets_only_the_reads_it_shares_a_byte_with() {
        let reads = [(0x1000, 0x100), (0x4000, 0x10), (0x9000, 0)];
        assert!(reads_meet(&reads, 0x1000, 0x1001));
        assert!(reads_meet(&reads, 0x10ff, 0x2000));
        assert!(reads_meet(&reads, 0x0, 0x1_0000));
        assert!(reads_meet(&reads, 0x400f, 0x4010));
        // Beside them, and at a read of no bytes.
        assert!(!reads_meet(&reads, 0x1100, 0x4000));
        assert!(!reads_meet(&reads, 0x0, 0x1000));
        assert!(!reads_meet(&reads, 0x4010, 0x5000));
        assert!(!reads_meet(&reads, 0x9000, 0x9001));
        assert!(!reads_meet(&[(u64::MAX - 1, 16)], 0, 16));
        assert!(reads_meet(&[(u64::MAX - 1, 16)], u64::MAX - 1, u64::MAX));
    }
}

#[cfg(test)]
mod rt_optimization_tests {
    use super::*;

    #[test]
    fn quantised_decode_shares_only_identical_inputs_within_one_batch() {
        let a = PositionsKey {
            source: 0x1000,
            bias: 4,
            vertices: 4096,
            stride: 8,
        };
        let b = PositionsKey {
            source: 0x2000,
            ..a
        };
        let plan = |inputs: &[PositionsKey]| {
            decode_layout(
                inputs
                    .iter()
                    .map(|k| (*k, (u64::from(k.vertices) * 12).next_multiple_of(256))),
            )
        };
        let layout = plan(&[a, b, a, b]);
        let n = 4096 * 12;
        assert_eq!(layout.bytes, 2 * n);
        assert_eq!(
            &layout.slots[..],
            &[(0, true), (n, true), (0, false), (n, false)]
        );
        let changed = plan(&[
            a,
            PositionsKey { bias: 0, ..a },
            PositionsKey { stride: 16, ..a },
            PositionsKey {
                vertices: 4095,
                ..a
            },
        ]);
        assert!(changed.slots.iter().all(|&(_, emit)| emit));
        // The next refit may have skinned new bytes at exactly the same address.
        assert_eq!(&plan(&[a]).slots[..], &[(0, true)]);
    }

    #[test]
    fn packed_decode_layout_preserves_bounds_winding_and_output_lifetime() {
        let a = DecodeKey {
            source: 0x1000,
            bias: 4,
            triangles: 73,
            swap: false,
            vertex_count: 128,
            ib_bytes: 4096,
        };
        let inputs = [
            a,
            DecodeKey { swap: true, ..a },
            DecodeKey {
                vertex_count: 127,
                ..a
            },
            DecodeKey {
                ib_bytes: 4092,
                ..a
            },
            DecodeKey { triangles: 74, ..a },
            a,
        ];
        let plan = || decode_layout(inputs.iter().map(|k| (*k, decoded_indices(k.triangles))));
        for layout in [plan(), plan()] {
            assert_eq!(layout.bytes, 5 * 512);
            assert_eq!(layout.slots[0], (0, true));
            assert_eq!(layout.slots[5], (0, false));
            assert!(layout.slots[..5].iter().all(|&(_, emit)| emit));
        }
    }

    #[test]
    fn static_prebuild_and_rehydrate_honor_fast_build_and_memory_hints() {
        for raw in 0..=0x3f {
            let h = parse_header_words([1, raw, 0, 0, 0, 0], true, TopLevel::Title).unwrap();
            let full = raw & !(PERFORM_UPDATE | ALLOW_COMPACTION);
            let base =
                effective_blas_flags(false, h.flags & !(PERFORM_UPDATE | ALLOW_COMPACTION), true);
            let expected = if full & ALLOW_UPDATE != 0 {
                full
            } else if full & PREFER_FAST_BUILD != 0 {
                full & !PREFER_FAST_TRACE
            } else {
                full | PREFER_FAST_TRACE
            };
            assert_eq!(base, expected);
            if raw & PERFORM_UPDATE == 0 {
                assert_eq!(h.flags, expected | (raw & ALLOW_COMPACTION));
            }
        }
    }

    #[test]
    fn compact_submission_budget_throttles_per_submission_without_dropping_items() {
        // 1. Count cap: 70 x 1 MiB items drain as 32 + 32 + 6 across submissions;
        //    repeated calls within the same submission take 0 additional items.
        let mut budget = CompactSubmissionBudget::new();
        let mut q: VecDeque<(usize, u64)> = (0..70).map(|i| (i, 1 << 20)).collect();
        let b1 = budget.take_batch(1, &mut q, |x| x.1);
        assert_eq!(b1.len(), 32);
        assert_eq!(q.len(), 38);
        assert!(budget.take_batch(1, &mut q, |x| x.1).is_empty());
        assert_eq!(q.len(), 38);
        let b2 = budget.take_batch(2, &mut q, |x| x.1);
        assert_eq!(b2.len(), 32);
        assert_eq!(q.len(), 6);
        let b3 = budget.take_batch(3, &mut q, |x| x.1);
        assert_eq!(b3.len(), 6);
        assert!(q.is_empty());
        let drained_ids: Vec<usize> = b1.into_iter().chain(b2).chain(b3).map(|x| x.0).collect();
        assert_eq!(drained_ids, (0..70).collect::<Vec<_>>());

        // 2. Byte cap: 3 x 12 MiB items take 2 (24 MiB <= 32 MiB) in submission 4 and
        //    defer the 3rd (would exceed 32 MiB) to submission 5.
        let mut q2: VecDeque<u64> = VecDeque::from([12 << 20, 12 << 20, 12 << 20]);
        assert_eq!(
            budget.take_batch(4, &mut q2, |&sz| sz),
            vec![12 << 20, 12 << 20]
        );
        assert!(budget.take_batch(4, &mut q2, |&sz| sz).is_empty());
        assert_eq!(budget.take_batch(5, &mut q2, |&sz| sz), vec![12 << 20]);
        assert!(q2.is_empty());

        // 3. Single oversized (> 32 MiB) item makes forward progress alone in a fresh submission,
        //    then defers subsequent items to the next submission.
        let mut q3: VecDeque<u64> = VecDeque::from([40 << 20, 1 << 20]);
        assert_eq!(budget.take_batch(6, &mut q3, |&sz| sz), vec![40 << 20]);
        assert!(budget.take_batch(6, &mut q3, |&sz| sz).is_empty());
        assert_eq!(budget.take_batch(7, &mut q3, |&sz| sz), vec![1 << 20]);
        assert!(q3.is_empty());

        // 4. Multiple calls in the same submission share the 32-BLAS budget when more arrive later.
        let mut q4: VecDeque<u64> = (0..16).map(|_| 1 << 20).collect();
        assert_eq!(budget.take_batch(8, &mut q4, |&sz| sz).len(), 16);
        q4.extend((0..20).map(|_| 1 << 20));
        assert_eq!(budget.take_batch(8, &mut q4, |&sz| sz).len(), 16);
        assert_eq!(q4.len(), 4);
        assert_eq!(budget.take_batch(9, &mut q4, |&sz| sz).len(), 4);
        assert!(q4.is_empty());
    }

    #[test]
    fn compact_submission_budget_refund_reclaims_dead_items_in_same_epoch() {
        let mut budget = CompactSubmissionBudget::new();
        let mut q: VecDeque<u64> = (0..40).map(|_| 1 << 20).collect();
        assert_eq!(budget.take_batch(10, &mut q, |&sz| sz).len(), 32);
        assert_eq!(q.len(), 8);
        // Stale epoch refund is ignored.
        budget.refund(9, 8, 8 << 20);
        assert!(budget.take_batch(10, &mut q, |&sz| sz).is_empty());
        // Same-epoch refund allows the remaining 8 live items to drain immediately.
        budget.refund(10, 8, 8 << 20);
        assert_eq!(budget.take_batch(10, &mut q, |&sz| sz).len(), 8);
        assert!(q.is_empty());
    }

    #[test]
    fn rehydrate_compaction_plan_handles_staging_alignment_and_bounds() {
        assert_eq!(rehydrate_compaction_plan(65_536, 0, true), None);
        assert_eq!(rehydrate_compaction_plan(65_536, 70_000, true), None);
        assert_eq!(
            rehydrate_compaction_plan(65_536, 43_001, true),
            Some(43_008)
        );
        assert_eq!(
            rehydrate_compaction_plan(65_536, 43_001, false),
            Some(43_008)
        );
        // Staging slab always drains into persistent slab even if savings < 2 KiB.
        assert_eq!(
            rehydrate_compaction_plan(65_536, 65_000, true),
            Some(65_024)
        );
        assert_eq!(
            rehydrate_compaction_plan(65_536, 65_536, true),
            Some(65_536)
        );
        // Persistent slab skips tiny savings (< 2 KiB).
        assert_eq!(rehydrate_compaction_plan(65_536, 64_512, false), None);
        assert_eq!(
            rehydrate_compaction_plan(65_536, 63_488, false),
            Some(63_488)
        );
        // Tiny compacted size floors to 256 bytes, and minimum raw threshold stays 32 KiB (#366).
        assert_eq!(rehydrate_compaction_plan(4096, 128, true), Some(256));
        assert_eq!(super::REHYDRATE_COMPACT_MIN_BYTES, 32_768);
    }

    #[test]
    fn rehydrate_migration_plan_clones_invalid_staging_entries() {
        // Staging BLAS with invalid/oversized compacted size falls back to full-size CLONE.
        assert_eq!(
            rehydrate_migration_plan(65_536, 0, true),
            Some((65_536, false))
        );
        assert_eq!(
            rehydrate_migration_plan(65_536, 70_000, true),
            Some((65_536, false))
        );
        assert_eq!(rehydrate_migration_plan(1000, 0, true), Some((1024, false)));
        assert_eq!(rehydrate_migration_plan(0, 0, true), None);
        // Valid staging BLAS still compacts.
        assert_eq!(
            rehydrate_migration_plan(65_536, 43_001, true),
            Some((43_008, true))
        );
        // Non-staging invalid or tiny savings returns None.
        assert_eq!(rehydrate_migration_plan(65_536, 0, false), None);
        assert_eq!(rehydrate_migration_plan(65_536, 70_000, false), None);
        assert_eq!(rehydrate_migration_plan(65_536, 64_512, false), None);
        assert_eq!(
            rehydrate_migration_plan(65_536, 63_488, false),
            Some((63_488, true))
        );
    }

    #[test]
    fn staging_has_headroom_respects_normal_and_tight_caps() {
        assert!(staging_has_headroom_with(0, false));
        assert!(staging_has_headroom_with(STAGING_MAX_BYTES - 1, false));
        assert!(!staging_has_headroom_with(STAGING_MAX_BYTES, false));
        assert!(staging_has_headroom_with(STAGING_TIGHT_MAX_BYTES - 1, true));
        assert!(!staging_has_headroom_with(STAGING_TIGHT_MAX_BYTES, true));
    }

    #[test]
    fn slab_layout_size_helpers_requeue_and_oversized_heap_routing() {
        assert!(!tight_vram_for(0));
        assert!(tight_vram_for(8 << 30));
        assert!(tight_vram_for(10 << 30));
        assert!(tight_vram_for(16 << 30));
        assert!(!tight_vram_for(17 << 30));
        assert!(!tight_vram_for(24 << 30));
        assert_eq!(slab_size_for(true), TIGHT_SLAB);
        assert_eq!(slab_size_for(false), SLAB);
        assert_eq!(slab_layout(0, SLAB), (256, SLAB, false));
        assert_eq!(slab_layout(2 << 20, SLAB), (2 << 20, SLAB, false));
        assert_eq!(
            slab_layout((2 << 20) + 1, SLAB),
            ((2 << 20) + 256, (2 << 20) + 256, true)
        );
        assert_eq!(
            slab_layout(1 << 20, TIGHT_SLAB),
            (1 << 20, TIGHT_SLAB, false)
        );
        assert_eq!(
            slab_layout((1 << 20) + 1, TIGHT_SLAB),
            ((1 << 20) + 256, (1 << 20) + 256, true)
        );
        assert!(rt_default_on(None));
        assert!(rt_default_on(Some("1")));
        assert!(!rt_default_on(Some("0")));
        assert!(!rt_default_on(Some("off")));
        assert!(!rt_default_on(Some("FALSE")));
        assert!(!rt_default_on(Some("no")));

        // Regular and <= 16 MiB own-slab buffers route to CardRtSlabs; > 16 MiB own-slabs and
        // reserved fallbacks route to Kind::Card (32 MiB) before committed fallback.
        assert_eq!(
            structure_heap_kind(2 << 20, false),
            crate::heaps::Kind::CardRtSlabs
        );
        assert_eq!(
            structure_heap_kind(4 << 20, false),
            crate::heaps::Kind::CardRtSlabs
        );
        assert_eq!(
            structure_heap_kind(crate::heaps::RT_SLAB_HEAP, false),
            crate::heaps::Kind::CardRtSlabs
        );
        assert_eq!(
            structure_heap_kind(crate::heaps::RT_SLAB_HEAP + 1, false),
            crate::heaps::Kind::Card
        );
        assert_eq!(
            structure_heap_kind(24 << 20, false),
            crate::heaps::Kind::Card
        );
        assert_eq!(structure_heap_kind(4 << 20, true), crate::heaps::Kind::Card);

        // [MED-B3] Failed target allocations re-queue onto COMPACT_READY in original order.
        let mut ready = VecDeque::from([3u32, 4]);
        requeue_failed_compactions(&mut ready, vec![1, 2]);
        assert_eq!(ready, VecDeque::from([1, 2, 3, 4]));
    }

    #[test]
    fn postbuild_query_batch_groups_contiguous_slot_runs() {
        let mut batch = super::PostbuildQueryBatch::default();
        assert!(batch.is_empty());
        let mut runs: Vec<(u32, Vec<u64>)> = Vec::new();
        batch.drain_runs(|base, vas| runs.push((base, vas.to_vec())));
        assert!(runs.is_empty());

        // Common monotonic case `0, 1, 2, 3` collapses to ONE single D3D12 call.
        for i in 0..4u32 {
            batch.push(0x10_0000 + u64::from(i) * 0x1000, i);
        }
        batch.drain_runs(|base, vas| runs.push((base, vas.to_vec())));
        assert_eq!(
            runs,
            vec![(0, vec![0x10_0000, 0x10_1000, 0x10_2000, 0x10_3000])]
        );
        assert!(batch.is_empty());

        // Non-consecutive `slot.index` gaps (e.g. `keep_whole` CPU-answered slots) split cleanly.
        runs.clear();
        for (va, slot) in [
            (0xA000, 0u32),
            (0xB000, 1),
            (0xC000, 4),
            (0xD000, 5),
            (0xE000, 6),
            (0xF000, 9),
            (0x1_0000, u32::MAX),
            (0x1_1000, 0),
        ] {
            batch.push(va, slot);
        }
        batch.drain_runs(|base, vas| runs.push((base, vas.to_vec())));
        assert_eq!(
            runs,
            vec![
                (0, vec![0xA000, 0xB000]),
                (4, vec![0xC000, 0xD000, 0xE000]),
                (9, vec![0xF000]),
                (u32::MAX, vec![0x1_0000]),
                (0, vec![0x1_1000]),
            ]
        );
        assert!(batch.is_empty());
    }

    #[test]
    fn build_batch_barriers_only_on_level_change_or_overlap() {
        let mut batch = BuildBatch::default();
        assert!(!batch.push(false, 0x1000, 0x1000, 0x10_0000, 0x2000));
        assert!(!batch.push(false, 0x2000, 0x1000, 0x10_2000, 0x2000));
        assert!(!batch.push(false, 0x3000, 0x1000, 0x10_4000, 0x2000));
        assert!(batch.push(false, 0x4000, 0x1000, 0x10_1000, 0x2000));
        assert!(!batch.push(false, 0x1000, 0x1000, 0x10_4000, 0x2000));
        assert!(batch.push(true, 0x8000, 0x1000, 0x20_0000, 0x1000));
        assert!(batch.push(true, 0x8800, 0x1000, 0x20_2000, 0x1000));
        assert!(batch.push(true, 0x20_2800, 0x1000, 0x30_0000, 0x1000));
    }

    #[test]
    fn only_otherwise_compatible_amd_updates_count_as_compaction_fallbacks() {
        let flags = ALLOW_UPDATE | PERFORM_UPDATE | ALLOW_COMPACTION;
        let reason = |src| {
            assert_eq!(
                resolved_build_flags(flags, src, false, 42, true) & PERFORM_UPDATE,
                0
            );
            rebuild_reason(src, false, 42, flags, true)
        };
        use RebuildReason::*;
        assert_eq!(reason(None), Missing);
        assert_eq!(reason(Some((true, true, ALLOW_UPDATE, 42))), Level);
        assert_eq!(reason(Some((false, false, ALLOW_UPDATE, 42))), Static);
        assert_eq!(reason(Some((false, true, ALLOW_UPDATE, 43))), Geometry);
        assert_eq!(
            reason(Some((false, true, ALLOW_UPDATE | PREFER_FAST_TRACE, 42))),
            Flags
        );
        let source = Some((false, true, ALLOW_UPDATE, 42));
        assert_eq!(reason(source), AmdCompaction);
        assert_ne!(
            resolved_build_flags(flags, source, false, 42, false) & PERFORM_UPDATE,
            0
        );
    }

    /// An update that leaves out its source's `ALLOW_COMPACTION` refits on AMD with the source's
    /// flags; nothing else about a request changes, and nothing changes on other vendors.
    #[test]
    fn amd_updates_inherit_only_their_sources_compaction_flag() {
        const SIG: u64 = 42;
        let source = (
            false,
            true,
            ALLOW_UPDATE | ALLOW_COMPACTION | PREFER_FAST_BUILD,
            SIG,
        );
        let asked = ALLOW_UPDATE | PREFER_FAST_BUILD | PERFORM_UPDATE;
        assert_eq!(
            resolved_build_flags(asked, Some(source), false, SIG, true) & PERFORM_UPDATE,
            0
        );
        let flags = inherited_update_flags(asked, source, false, SIG, true);
        assert_eq!(flags, source.2 | PERFORM_UPDATE);
        assert_eq!(
            resolved_build_flags(flags, Some(source), false, SIG, true),
            flags
        );
        // The full build's flags stay with the structure, so the next request is the same.
        assert_eq!(
            inherited_update_flags(asked, source, false, SIG, true),
            flags
        );

        let same = |flags, source, top, sig, amd| {
            assert_eq!(inherited_update_flags(flags, source, top, sig, amd), flags);
        };
        same(asked, source, false, SIG, false);
        same(asked & !PERFORM_UPDATE, source, false, SIG, true);
        same(asked, source, true, SIG, true);
        same(asked, source, false, SIG + 1, true);
        same(asked, (false, false, source.2, SIG), false, SIG, true);
        same(
            asked ^ (PREFER_FAST_BUILD | PREFER_FAST_TRACE),
            source,
            false,
            SIG,
            true,
        );
        same(asked | ALLOW_COMPACTION, source, false, SIG, true);
        // A request that adds the flag is still a full build, which answers the title's size.
        let plain = (false, true, ALLOW_UPDATE | PREFER_FAST_BUILD, SIG);
        same(asked | ALLOW_COMPACTION, plain, false, SIG, true);
        assert_eq!(
            resolved_build_flags(asked | ALLOW_COMPACTION, Some(plain), false, SIG, true),
            ALLOW_UPDATE | ALLOW_COMPACTION | PREFER_FAST_BUILD
        );
    }

    /// A compaction-flag mismatch costs one full build, not one a frame: that build leaves the
    /// request's own flags on the structure, and the same request refits from then on.
    #[test]
    fn a_compaction_mismatch_falls_back_to_one_full_build() {
        for (built, asked) in [
            (ALLOW_UPDATE, ALLOW_COMPACTION),
            (ALLOW_UPDATE | ALLOW_COMPACTION, 0),
        ] {
            let request = ALLOW_UPDATE | PERFORM_UPDATE | asked;
            let mut source = (false, true, built, 42);
            let mut full = 0;
            for _ in 0..8 {
                let flags = resolved_build_flags(request, Some(source), false, 42, true);
                if flags & PERFORM_UPDATE == 0 {
                    // As `record_jobs` and `publish_builds` record a full build.
                    source = (false, flags & ALLOW_UPDATE != 0, flags, 42);
                    full += 1;
                }
            }
            assert_eq!(full, 1);
        }
    }

    #[test]
    fn inherited_scratch_never_refuses_a_range_the_full_build_fitted() {
        for full in 0u64..32 {
            for update in 0u64..32 {
                for range in 0u64..32 {
                    // What the inherited update needs, or the full build where it is not taken.
                    let need = if inherited_scratch_fits(update, full) {
                        update
                    } else {
                        full
                    };
                    assert!(
                        range < full || range >= need,
                        "full {full} update {update} range {range}"
                    );
                }
            }
        }
    }

    #[test]
    fn update_compatibility_and_resolved_build_flags_enforce_dxr_rules() {
        let mk = |vc: u32,
                  ic: u32,
                  ifmt: DXGI_FORMAT,
                  xform: u64,
                  flags: D3D12_RAYTRACING_GEOMETRY_FLAGS| {
            D3D12_RAYTRACING_GEOMETRY_DESC {
                Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
                Flags: flags,
                Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                    Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                        Transform3x4: xform,
                        IndexFormat: ifmt,
                        VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                        IndexCount: ic,
                        VertexCount: vc,
                        IndexBuffer: 0,
                        VertexBuffer: Default::default(),
                    },
                },
            }
        };
        let base = [mk(
            100,
            300,
            DXGI_FORMAT_R16_UINT,
            0,
            D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
        )];
        let sig_base = geom_signature(false, 1, &base);
        let existing = (false, true, ALLOW_UPDATE | PREFER_FAST_TRACE, sig_base);

        assert!(update_compatible(
            existing,
            false,
            ALLOW_UPDATE | PREFER_FAST_TRACE | PERFORM_UPDATE,
            sig_base
        ));
        assert_eq!(
            resolved_build_flags(
                ALLOW_UPDATE | ALLOW_COMPACTION | PREFER_FAST_TRACE | PERFORM_UPDATE,
                Some((
                    false,
                    true,
                    ALLOW_UPDATE | ALLOW_COMPACTION | PREFER_FAST_TRACE,
                    sig_base
                )),
                false,
                sig_base,
                true,
            ),
            ALLOW_UPDATE | ALLOW_COMPACTION | PREFER_FAST_TRACE | PERFORM_UPDATE
        );
        assert_eq!(
            resolved_build_flags(
                ALLOW_UPDATE | ALLOW_COMPACTION | PREFER_FAST_TRACE | PERFORM_UPDATE,
                Some((
                    false,
                    true,
                    ALLOW_UPDATE | ALLOW_COMPACTION | PREFER_FAST_TRACE,
                    sig_base
                )),
                false,
                sig_base,
                false,
            ),
            ALLOW_UPDATE | PREFER_FAST_TRACE | PERFORM_UPDATE
        );
        assert_eq!(
            resolved_build_flags(
                ALLOW_UPDATE | ALLOW_COMPACTION | PREFER_FAST_TRACE | PERFORM_UPDATE,
                Some(existing),
                false,
                sig_base,
                true,
            ),
            ALLOW_UPDATE | ALLOW_COMPACTION | PREFER_FAST_TRACE
        );
        let diff_vc = [mk(
            101,
            300,
            DXGI_FORMAT_R16_UINT,
            0,
            D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
        )];
        let diff_ifmt = [mk(
            100,
            300,
            DXGI_FORMAT_R32_UINT,
            0,
            D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
        )];
        let diff_xform = [mk(
            100,
            300,
            DXGI_FORMAT_R16_UINT,
            0x1000,
            D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
        )];
        let diff_flag = [mk(
            100,
            300,
            DXGI_FORMAT_R16_UINT,
            0,
            D3D12_RAYTRACING_GEOMETRY_FLAG_NONE,
        )];
        for g in [diff_vc, diff_ifmt, diff_xform, diff_flag] {
            let sig = geom_signature(false, 1, &g);
            assert!(!update_compatible(
                existing,
                false,
                ALLOW_UPDATE | PREFER_FAST_TRACE | PERFORM_UPDATE,
                sig
            ));
            assert_eq!(
                resolved_build_flags(
                    ALLOW_UPDATE | PREFER_FAST_TRACE | PERFORM_UPDATE,
                    Some(existing),
                    false,
                    sig,
                    true,
                ),
                ALLOW_UPDATE | PREFER_FAST_TRACE
            );
        }
    }

    #[test]
    fn disjoint_copy_rejects_overlap_and_zero_sizes() {
        assert!(disjoint_copy(0x1000, 0x1000, 0x2000, 0x1000));
        assert!(disjoint_copy(0x2000, 0x1000, 0x1000, 0x1000));
        assert!(!disjoint_copy(0x1000, 0x1001, 0x2000, 0x1000));
        assert!(!disjoint_copy(0x1000, 0x1000, 0x1000, 0x1000));
        assert!(!disjoint_copy(0x1000, 0, 0x2000, 0x1000));
        assert!(!disjoint_copy(0x1000, 0x1000, 0x2000, 0));
        assert!(!disjoint_copy(u64::MAX - 10, 20, 0x1000, 0x1000));
    }

    #[test]
    fn scratch_range_and_post_asks_header_decoding() {
        let sorted_in = [0x1000u64, 0x2000, 0x5000, 0x9000];
        let ordered = ordered_scratch_addresses(&sorted_in);
        assert!(matches!(ordered, std::borrow::Cow::Borrowed(_)));
        assert_eq!(scratch_range(&ordered, 0x1000, 0x10000), 0x1000);
        assert_eq!(scratch_range(&ordered, 0x2000, 0x10000), 0x3000);
        assert_eq!(scratch_range(&ordered, 0x2000, 0x800), 0x800);
        assert_eq!(scratch_range(&ordered, 0x9000, 0x1200), 0x1200);

        let unsorted = [0x5000u64, 0x1000, 0x9000, 0x2000];
        let ordered2 = ordered_scratch_addresses(&unsorted);
        assert!(matches!(ordered2, std::borrow::Cow::Owned(_)));
        assert_eq!(scratch_range(&ordered2, 0x2000, 0x10000), 0x3000);

        assert_eq!(decode_post_asks_header([0, 0, 0x1000, 0]), None);
        assert_eq!(decode_post_asks_header([4, 0, 0, 0]), None);
        assert_eq!(
            decode_post_asks_header([3, 0, 0xDEAD_0000, 0x1]),
            Some((3, 0x1_DEAD_0000))
        );
        assert_eq!(
            decode_post_asks_header([99, 0, 0x4000, 0]),
            Some((16, 0x4000))
        );
    }

    #[test]
    fn parse_header_and_describe_words_match_expected_layout() {
        let h = parse_header_words(
            [1, PREFER_FAST_BUILD | ALLOW_COMPACTION, 4, 0, 0x1234, 0x1],
            true,
            TopLevel::FastBuild,
        )
        .unwrap();
        assert!(!h.top);
        assert_eq!(h.flags, PREFER_FAST_BUILD | ALLOW_COMPACTION);
        assert_eq!(h.count, 4);
        assert_eq!(h.descs, 0x1_0000_1234);

        let h_amd = parse_header_words(
            [1, PREFER_FAST_TRACE | ALLOW_COMPACTION, 4, 0, 0x1234, 0x1],
            false,
            TopLevel::FastTrace,
        )
        .unwrap();
        assert!(!h_amd.top);
        assert_eq!(h_amd.flags, ALLOW_COMPACTION);

        let ht = parse_header_words(
            [0, PREFER_FAST_TRACE | ALLOW_COMPACTION, 128, 0, 0x2000, 0],
            true,
            TopLevel::FastBuild,
        )
        .unwrap();
        assert!(ht.top);
        assert_eq!(ht.flags, PREFER_FAST_BUILD);
        let words = [0, PREFER_FAST_BUILD | ALLOW_COMPACTION, 128, 0, 0x2000, 0];
        assert_eq!(
            parse_header_words(words, false, TopLevel::FastTrace)
                .unwrap()
                .flags,
            PREFER_FAST_TRACE
        );
        assert_eq!(
            parse_header_words(words, false, TopLevel::Title)
                .unwrap()
                .flags,
            PREFER_FAST_BUILD | ALLOW_COMPACTION
        );
        for (value, prefers) in [
            // The default is the fast trace (VODKA's), the fast build when asked.
            (None, TopLevel::FastTrace),
            (Some(""), TopLevel::FastTrace),
            (Some("Trace"), TopLevel::FastTrace),
            (Some("1"), TopLevel::FastBuild),
            (Some(" BUILD "), TopLevel::FastBuild),
            (Some(" off "), TopLevel::Title),
            (Some("0"), TopLevel::Title),
            (Some("No"), TopLevel::Title),
            (Some("yes"), TopLevel::FastBuild),
        ] {
            assert_eq!(parse_top_level(value), prefers, "{value:?}");
        }

        assert_eq!(
            parse_header_words([1, 0, 2, 1, 0x1000, 0], false, TopLevel::Title).err(),
            Some(Refusal::Layout)
        );

        let w = [
            0, 1, 0x4000, 0, 53, 16, 302, 150, 0x8000, 0, 0xA000, 0, 0x8008, 0,
        ];
        let d = parse_describe_words(w, 0xBEEF).unwrap();
        assert_eq!(d.stride, 8);
        assert!(d.swap);
        assert_eq!(d.desc.Flags, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE);
        // SAFETY: triangle geometry description constructed by `parse_describe_words`.
        unsafe {
            let t = d.desc.Anonymous.Triangles;
            assert_eq!(t.VertexFormat, DXGI_FORMAT_R32G32B32_FLOAT);
            assert_eq!(t.VertexBuffer.StrideInBytes, 12);
            assert_eq!(t.IndexFormat, DXGI_FORMAT_R16_UINT);
            assert_eq!(t.IndexCount, 300);
            assert_eq!(t.Transform3x4, 0xBEEF);
            assert_eq!(t.IndexBuffer, 0xBEEF);
            assert_eq!(t.VertexBuffer.StartAddress, 0xBEEF);
        }
        let mut proc_w = w;
        proc_w[0] = 1;
        assert_eq!(
            parse_describe_words(proc_w, 0xBEEF).err(),
            Some(Refusal::Procedural)
        );
    }

    #[test]
    fn runs_max_free_and_live_layout_and_compaction_rules() {
        let mut runs = Runs::new(4096);
        assert_eq!(runs.max_free(), 4096);
        let a = runs.take(1024).unwrap();
        let b = runs.take(1024).unwrap();
        assert_eq!(runs.max_free(), 2048);
        runs.give(a, 1024);
        assert_eq!(runs.max_free(), 2048);
        runs.give(b, 1024);
        assert_eq!(runs.max_free(), 4096);

        let (off, total) = live_hash_layout(8192, 4096);
        assert_eq!(off, 65_536);
        assert_eq!(total, 65_536 + 16_384);

        // Oversized BLAS spills to slab only for a valid non-zero short title range; TLAS never spills.
        assert!(needs_blas_slab(false, 39_168, 62_848));
        assert!(!needs_blas_slab(false, 62_848, 62_848));
        assert!(!needs_blas_slab(false, 0, 62_848));
        assert!(!needs_blas_slab(true, 39_168, 62_848));

        // build_write_size enforces capacity on both full builds and in-place updates.
        assert_eq!(build_write_size(0, 62_848, Some(39_168), 39_168), None);
        assert_eq!(
            build_write_size(PERFORM_UPDATE, 62_848, Some(39_168), 39_168),
            Some(39_168)
        );
        assert_eq!(build_write_size(PERFORM_UPDATE, 62_848, None, 65_536), None);

        // checked_compacted_size requires the update's own query once refitted.
        let size = |refit, update: Option<u64>| {
            checked_compacted_size(1024, refit, Some(&256), update.as_ref(), |n| *n)
        };
        assert_eq!(size(false, None), Some(256));
        assert_eq!(size(true, None), None);
        assert_eq!(size(true, Some(0)), None);
        assert_eq!(size(true, Some(1025)), None);
        assert_eq!(size(true, Some(768)), Some(768));
        assert_eq!(size(true, Some(1024)), Some(1024));

        // SizeSlot + copy_plan agree with kept_whole across host vendor/Wine combinations.
        let mut versions = Versions::<u64>::new();
        let source = versions.record(256);
        versions.submit(&source, false).unwrap();
        for (wine, nvidia, updatable, whole) in [
            (true, true, true, true),
            (true, true, false, false),
            (false, true, true, false),
            (true, false, true, false),
            (false, false, true, false),
        ] {
            let keep_whole = kept_whole(updatable, wine, nvidia);
            let mut reported = 0u64;
            let slot = SizeSlot::new(3, keep_whole, || reported = 4096);
            assert_eq!(slot.index, 3);
            assert_eq!(slot.query, !whole);
            assert_eq!(reported, if whole { 4096 } else { 0 });
            let plan = copy_plan(&versions, None, 4096, true, keep_whole, |n| {
                assert!(!whole, "a full-size clone must not sample a compacted size");
                Some(*n)
            });
            assert_eq!(plan.compact, if whole { None } else { Some(256) });
            assert_eq!(plan.size, if whole { 4096 } else { 256 });
        }

        // AMD compactable refit with empty posts MUST allocate a fresh updated post-build slot
        // so checked_compacted_size works in non-diagnostics release builds; NVIDIA stripped
        // refits with empty posts allocate none (and NVIDIA/Wine keep_whole allocates only when
        // the title explicitly asks via posts).
        let sig = 0x1234u64;
        let existing = Some((false, true, ALLOW_UPDATE | ALLOW_COMPACTION, sig));
        let job_flags = ALLOW_UPDATE | ALLOW_COMPACTION | PERFORM_UPDATE;
        let amd_flags = resolved_build_flags(job_flags, existing, false, sig, true);
        let nv_flags = resolved_build_flags(job_flags, existing, false, sig, false);
        assert!(title_build_needs_post_slot(
            true, true, job_flags, amd_flags, false, false
        ));
        assert!(!title_build_needs_post_slot(
            true, true, job_flags, nv_flags, false, false
        ));
        assert!(title_build_needs_post_slot(
            true, true, job_flags, nv_flags, true, true
        ));
        assert!(!title_build_needs_post_slot(
            true, true, job_flags, nv_flags, true, false
        ));
        assert!(!title_build_needs_post_slot(
            true, false, job_flags, amd_flags, false, true
        ));
        assert!(title_build_needs_post_slot(
            false,
            false,
            ALLOW_COMPACTION,
            ALLOW_COMPACTION,
            false,
            false
        ));
        assert!(!title_build_needs_post_slot(
            false, false, 0, 0, false, false
        ));
    }

    #[test]
    #[ignore = "CPU hot-path microbenchmark; run in --release with --ignored --nocapture"]
    fn benchmark_rt_cpu_hotpaths() {
        use std::hint::black_box;
        use std::time::Instant;

        let n = 64usize;
        let scratches: Vec<u64> = (0..n)
            .map(|i| 0x1_0000_0000u64 + (i as u64) * 0x10000)
            .collect();
        const ROUNDS: usize = 20_000;
        let t0 = Instant::now();
        let mut acc_old = 0u64;
        for _ in 0..ROUNDS {
            for &at in &scratches {
                let left = 0x1000_0000u64;
                let r = scratches
                    .iter()
                    .filter(|&&s| s > at)
                    .min()
                    .map_or(left, |&next| (next - at).min(left));
                acc_old = acc_old.wrapping_add(r);
            }
        }
        let old_scratch_us = t0.elapsed().as_secs_f64() * 1e6;

        let t1 = Instant::now();
        let mut acc_new = 0u64;
        for _ in 0..ROUNDS {
            let ordered = ordered_scratch_addresses(&scratches);
            for &at in &scratches {
                let left = 0x1000_0000u64;
                let r = scratch_range(&ordered, at, left);
                acc_new = acc_new.wrapping_add(r);
            }
        }
        let new_scratch_us = t1.elapsed().as_secs_f64() * 1e6;
        assert_eq!(black_box(acc_old), black_box(acc_new));

        let mut full_slabs: Vec<(Runs, u64)> = (0..32)
            .map(|_| {
                let mut r = Runs::new(SLAB);
                for _ in 0..16 {
                    let _ = r.take(256 * 1024 - 1024);
                }
                let mf = r.max_free();
                (r, mf)
            })
            .collect();
        const SLAB_ROUNDS: usize = 50_000;
        let t2 = Instant::now();
        let mut miss_old = 0u64;
        for _ in 0..SLAB_ROUNDS {
            if full_slabs
                .iter_mut()
                .find_map(|(r, _)| r.take(65_536))
                .is_none()
            {
                miss_old += 1;
            }
        }
        let old_slab_us = t2.elapsed().as_secs_f64() * 1e6;

        let t3 = Instant::now();
        let mut miss_new = 0u64;
        for _ in 0..SLAB_ROUNDS {
            if full_slabs
                .iter_mut()
                .find_map(|(r, mf)| if *mf < 65_536 { None } else { r.take(65_536) })
                .is_none()
            {
                miss_new += 1;
            }
        }
        let new_slab_us = t3.elapsed().as_secs_f64() * 1e6;
        assert_eq!(black_box(miss_old), black_box(miss_new));

        let sample_titles = [
            0x1000u64, 0x2000, 0x1000, 0x3000, 0x2000, 0x4000, 0x1000, 0x3000,
        ];
        const TITLE_ROUNDS: usize = 200_000;
        let t4 = Instant::now();
        let mut h_old = 0usize;
        for _ in 0..TITLE_ROUNDS {
            let mut set = BTreeSet::new();
            for &t in &sample_titles {
                if set.insert(t) {
                    h_old += 1;
                }
            }
        }
        let old_heap_us = t4.elapsed().as_secs_f64() * 1e6;

        let t5 = Instant::now();
        let mut h_new = 0usize;
        for _ in 0..TITLE_ROUNDS {
            let mut titles = Titles::default();
            for &t in &sample_titles {
                if titles.insert(t) {
                    h_new += 1;
                }
            }
        }
        let new_heap_us = t5.elapsed().as_secs_f64() * 1e6;
        assert_eq!(black_box(h_old), black_box(h_new));

        eprintln!("\n=== RT CPU Hot-Path Microbenchmarks (--release) ===");
        eprintln!(
            "  scratch_range (64 builds x {ROUNDS}): linear={:.1} us | partition_point={:.1} us | speedup={:.2}x",
            old_scratch_us,
            new_scratch_us,
            old_scratch_us / new_scratch_us.max(1e-6)
        );
        eprintln!(
            "  slab_skip (32 full slabs x {SLAB_ROUNDS}): btree_scan={:.1} us | max_free_skip={:.1} us | speedup={:.2}x",
            old_slab_us,
            new_slab_us,
            old_slab_us / new_slab_us.max(1e-6)
        );
        eprintln!(
            "  heap_titles (8 slots x {TITLE_ROUNDS}): btreeset={:.1} us | inline_titles={:.1} us | speedup={:.2}x",
            old_heap_us,
            new_heap_us,
            old_heap_us / new_heap_us.max(1e-6)
        );
    }
}

#[cfg(test)]
mod cpu_overhaul_tests {
    use super::{
        AcceptedBuild, COPY_ACCESS, DestBatch, HEAP_SLOTS, ListAccess, LiveCache, PostCopyBarriers,
        PublishedInto, Recordings, SLOTS_EPOCH, Shown, SlotNow, Structure, Titles, Versions,
        heap_slots_mut, map, map_read, publish_builds, readers_into, slot_owners, slots_snapshot,
        still_previous,
    };
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::core::Interface;

    /// Every change of the heap slots moves the epoch a snapshot is read at,
    /// so `heap_structures` reads the slots again after its cold path only
    /// when something changed them.
    #[test]
    fn slot_changes_invalidate_the_snapshot_epoch() {
        let (_, before) = slots_snapshot();
        drop(heap_slots_mut());
        let (_, after) = slots_snapshot();
        assert!(after > before, "a change bumps the epoch");
        let _held = HEAP_SLOTS.lock().unwrap_or_else(|e| e.into_inner());
        assert!(SLOTS_EPOCH.load(Ordering::Relaxed) >= after);
    }

    #[test]
    fn titles_deduplicate_inline_and_past_the_inline_window() {
        let mut t = Titles::default();
        for i in 0..40u64 {
            assert!(t.insert(i * 0x100));
        }
        for i in 0..40u64 {
            assert!(!t.insert(i * 0x100), "a repeat of {i}");
        }
        let mut all: Vec<_> = t.iter().collect();
        all.sort_unstable();
        assert_eq!(all, (0..40u64).map(|i| i * 0x100).collect::<Vec<_>>());
    }

    /// `REVIVE_RT_VISIBLE_READERS`: the binding's first generation is the
    /// one its list can see (its own pending build, else the submitted one),
    /// never another list's pending build; with none visible, nothing. The
    /// others are still held, each once. After skuza-oss/vodka 07bf934
    /// (GPL-3.0-or-later).
    #[test]
    fn visible_readers_bind_the_lists_own_or_the_submitted_build() {
        let mut v: Versions<u32> = Versions::new();
        // Only another list's pending build: nothing visible to list 3.
        let a = v.record_on(1u32, true, 1);
        assert!(v.for_list(3).is_none());
        assert!(Arc::ptr_eq(v.for_list(1).unwrap(), &a));
        assert!(v.submit(&a, false).is_some());
        // A replacement pending on list 2: list 3 still binds the submitted one.
        let b = v.record_on(2u32, true, 2);
        assert!(Arc::ptr_eq(v.latest().unwrap(), &b));
        let mut held: smallvec::SmallVec<[Arc<super::Generation<u32>>; 4]> =
            smallvec::SmallVec::new();
        super::readers_into_from(&v, v.for_list(3).unwrap(), None, &mut held);
        assert_eq!(held.len(), 2);
        assert!(Arc::ptr_eq(&held[0], &a));
        assert!(Arc::ptr_eq(&held[1], &b));
        // List 2 binds its own.
        held.clear();
        super::readers_into_from(&v, v.for_list(2).unwrap(), Some(&a), &mut held);
        assert_eq!(held.len(), 2);
        assert!(Arc::ptr_eq(&held[0], &b));
        assert!(Arc::ptr_eq(&held[1], &a));
    }

    /// The batched readers keep the newest, every other outstanding
    /// generation and the published one, each once.
    #[test]
    fn readers_into_appends_outstanding_and_published_once() {
        let mut v: Versions<u32> = Versions::new();
        let a = v.record_on(1u32, false, 1);
        assert!(v.submit(&a, false).is_some());
        let b = v.record_on(2u32, false, 2);
        let mut held: smallvec::SmallVec<[Arc<super::Generation<u32>>; 8]> =
            smallvec::SmallVec::new();
        readers_into(&v, Some(&a), &mut held);
        assert_eq!(held.len(), 2);
        assert!(Arc::ptr_eq(&held[0], &b));
        assert!(Arc::ptr_eq(&held[1], &a));
        // A second title appends without deduplicating against the first.
        let mut w: Versions<u32> = Versions::new();
        let c = w.record_on(3u32, false, 1);
        let published = Arc::new(super::Generation {
            allocation: 0,
            build: 0,
            list: 0,
            data: 9u32,
        });
        readers_into(&w, Some(&published), &mut held);
        assert_eq!(held.len(), 4);
        assert!(Arc::ptr_eq(&held[2], &c));
        assert!(Arc::ptr_eq(&held[3], &published));
    }

    /// Two lists recording top levels at one map state keep their own
    /// scoped tables; a shared one serves every list; a newer state lets
    /// go of all older ones.
    #[test]
    fn live_cache_keeps_scoped_tables_per_list() {
        let mut c = LiveCache::<u32>::new();
        assert!(c.put(5, Some(1), Arc::new(10)).is_empty());
        assert!(c.put(5, Some(2), Arc::new(20)).is_empty());
        assert_eq!(c.get(5, 1).as_deref(), Some(&10));
        assert_eq!(c.get(5, 2).as_deref(), Some(&20));
        assert!(c.get(5, 3).is_none());
        assert!(c.get(6, 1).is_none(), "a newer map state misses");
        // The same list again replaces only its own entry.
        assert_eq!(c.put(5, Some(1), Arc::new(11)).len(), 1);
        assert_eq!(c.get(5, 2).as_deref(), Some(&20));
        // More lists than entries: the oldest go round-robin, others stay.
        for list in 3..=5 {
            c.put(5, Some(list), Arc::new(list as u32 * 10));
        }
        assert_eq!(c.scoped.iter().flatten().count(), super::LIVE_SCOPED);
        // A newer state: everything older is let go of.
        let old = c.put(6, None, Arc::new(60));
        assert_eq!(old.len(), super::LIVE_SCOPED);
        assert_eq!(c.get(6, 42).as_deref(), Some(&60));
        // A table made from an older map than one kept is not kept.
        let stale = Arc::new(1);
        assert!(c.put(5, Some(1), stale).is_empty());
        assert!(c.get(5, 1).is_none());
        assert_eq!(c.get(6, 1).as_deref(), Some(&60));
    }

    /// A record of a structure in `resource` at `gpu`, for [`MAP`](super::MAP).
    fn structure(resource: &ID3D12Resource, gpu: u64, top: bool) -> Structure {
        Structure {
            resource: resource.clone(),
            gpu,
            size: 256,
            lease: None,
            span: None,
            top,
            updatable: false,
            build_flags: 0,
            geom_sig: 0,
            holds: None,
            range: None,
            ranges: None,
            compactable: false,
            compacted: None,
            refitted: false,
            updated: None,
            indices: None,
            content: None,
            static_sig: None,
            needs_positions: false,
        }
    }

    /// A full bottom-level build of job `k` into `dest`, sized against build `previous`.
    fn accepted(
        k: usize,
        dest: u64,
        previous: Option<u64>,
        resource: &ID3D12Resource,
    ) -> AcceptedBuild<'static> {
        AcceptedBuild {
            k,
            dest,
            previous,
            title_scratch: None,
            need: 256,
            post: None,
            keep_whole: false,
            updating: false,
            do_rehydrate_compact: false,
            counter: super::C_BUILDS,
            desc: Default::default(),
            alias: false,
            structure: structure(resource, dest, false),
        }
    }

    /// A mixed batch through the real `publish_builds`: a destination another
    /// list replaced (and submitted) after the batch was sized is rejected and
    /// gives back exactly its one claim, so a later cross-list copy from the
    /// replacement is pinned; a destination claimed twice, its first build
    /// overtaken and its repeat accepted, keeps the repeat's claim; and an
    /// untouched destination is published with its claim.
    #[test]
    fn rejected_build_gives_back_its_claim_for_a_later_cross_list_copy() {
        let Some(device) = warp_device() else {
            eprintln!("no WARP device: publication claim check skipped");
            return;
        };
        let resource = warp_buffer(&device).expect("a WARP buffer");
        // Unique addresses and lists: MAP and COPY_ACCESS are process-wide.
        let (overtaken, twice, fresh) = (0x7A5E_0000_1000u64, 0x7A5E_0000_2000, 0x7A5E_0000_3000);
        let (ours, other, copier) = (0x7A5E_0001u64, 0x7A5E_0002, 0x7A5E_0003);
        let submit_on = |at: u64, gpu: u64, replacement: bool| {
            let mut guard = map();
            let v = guard
                .get_or_insert_with(BTreeMap::new)
                .entry(at)
                .or_insert_with(Versions::new);
            let g = v.record_on(structure(&resource, gpu, false), replacement, other);
            v.submit(&g, false).unwrap();
            g.build
        };
        // The builds standing when the batch is sized, by another list.
        let standing = [overtaken, twice].map(|at| submit_on(at, at, false));
        // The batch claims every destination before its preparation.
        let mut access = ListAccess::new(ours);
        {
            let mut active = COPY_ACCESS.lock().unwrap_or_else(|e| e.into_inner());
            for at in [overtaken, twice, twice, fresh] {
                assert!(access.write(&mut active, at));
            }
        }
        // The other list replaces both (submitted) before the batch publishes.
        let replaced = [overtaken, twice].map(|at| submit_on(at, at + 0x100, true));
        let mut batch = vec![
            accepted(0, overtaken, Some(standing[0]), &resource),
            accepted(1, twice, Some(standing[1]), &resource),
            // The repeat is read again (`DestBatch`): sized against the replacement.
            accepted(2, twice, Some(replaced[1]), &resource),
            accepted(3, fresh, None, &resource),
        ];
        // All four jobs requested the same fresh immutable position copy.
        // The rejected jobs must not claim its one dispatch.
        let range = Arc::new(super::Range {
            at: 256,
            len: 48,
            triangles: 1,
            array: false,
            span: None,
            shared: true.into(),
        });
        for build in &mut batch {
            build.structure.range = Some(range.clone());
            build.structure.needs_positions = true;
        }
        let (mut writes, mut scratch_len, mut scratch_at, mut build_spans) =
            (Vec::new(), 0u64, Vec::new(), Vec::new());
        let (mut dest_resources, mut rehydrate_compacts) = (smallvec::SmallVec::new(), Vec::new());
        let (mut slots, mut recording, mut descs) = (0u32, Recordings::default(), Vec::new());
        #[cfg(feature = "diagnostics")]
        let mut published = Vec::new();
        let mut into = PublishedInto {
            list: ours,
            writes: &mut writes,
            scratch_len: &mut scratch_len,
            scratch_at: &mut scratch_at,
            build_spans: &mut build_spans,
            dest_resources: &mut dest_resources,
            rehydrate_compacts: &mut rehydrate_compacts,
            slots: &mut slots,
            recording: &mut recording,
            descs: &mut descs,
            #[cfg(feature = "diagnostics")]
            published: &mut published,
        };
        publish_builds(&mut batch, &mut into, &mut access);
        assert!(batch.is_empty());
        assert_eq!(
            descs.iter().map(|d| d.1).collect::<Vec<_>>(),
            [2, 3],
            "only the current builds publish"
        );
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0].0, 2);
        assert!(Arc::ptr_eq(&writes[0].1, &range));
        assert_eq!(build_spans.len(), 2);
        {
            let active = COPY_ACCESS.lock().unwrap_or_else(|e| e.into_inner());
            assert!(
                !active.contains_key(&overtaken),
                "the overtaken build's claim went back"
            );
            assert_eq!(
                active[&twice].writers.as_slice(),
                [ours],
                "the accepted repeat keeps its one claim"
            );
            assert_eq!(active[&fresh].writers.as_slice(), [ours]);
        }
        let mut claimed = access.writes.clone();
        claimed.sort_unstable();
        assert_eq!(claimed, [twice, fresh]);
        {
            // MAP, then COPY_ACCESS (each copy's claims go back as it drops).
            let guard = map_read();
            let m = guard.as_ref().unwrap();
            assert_eq!(m[&overtaken].build, replaced[0], "the newer writer stands");
            // The replacement's copy is pinned: no claim of ours is left on it.
            let mut copy = ListAccess::new(copier);
            assert!(copy.copy(overtaken, &m[&overtaken], 0x7A5E_0000_9000));
            assert_eq!(copy.read, Some(overtaken));
            // Ours stays the newest writer of `twice`: a foreign copy is refused.
            let mut refused = ListAccess::new(copier);
            assert!(!refused.copy(twice, &m[&twice], 0x7A5E_0000_A000));
        }
        // The unsubmitted recording rolls back our builds; then the rest goes.
        drop(recording);
        drop(access);
        let gone: Vec<_> = {
            let mut guard = map();
            let m = guard.as_mut().unwrap();
            assert!(!m.contains_key(&fresh));
            [overtaken, twice]
                .map(|at| m.remove(&at))
                .into_iter()
                .collect()
        };
        drop(gone);
        let active = COPY_ACCESS.lock().unwrap_or_else(|e| e.into_inner());
        for at in [overtaken, twice, fresh, 0x7A5E_0000_9000, 0x7A5E_0000_A000] {
            assert!(!active.contains_key(&at), "claims of {at:#x} left");
        }
    }

    /// An update inherits its full build's flags, compactability and compacted
    /// size from the generation standing as it publishes, and takes only its own
    /// newest size; one sized against an overtaken generation changes nothing.
    #[test]
    fn published_updates_inherit_the_standing_full_build() {
        let Some(device) = warp_device() else {
            eprintln!("no WARP device: update publication check skipped");
            return;
        };
        let resource = warp_buffer(&device).expect("a WARP buffer");
        // Unique address and list: MAP and COPY_ACCESS are process-wide.
        let (dest, ours) = (0x7A5E_0000_D000u64, 0x7A5E_0005u64);
        let mut full_sizes = [128u64, 64];
        let mut update_sizes = [0u64; 1];
        let sizes = |data: &mut [u64]| {
            Arc::new(super::PostBuild {
                resource: resource.clone(),
                data: data.as_mut_ptr().cast(),
            })
        };
        let (full, fresh) = (sizes(&mut full_sizes), sizes(&mut update_sizes));
        let flags = super::ALLOW_UPDATE | super::ALLOW_COMPACTION;
        let standing = {
            let mut guard = map();
            let v = guard
                .get_or_insert_with(BTreeMap::new)
                .entry(dest)
                .or_insert_with(Versions::new);
            let data = Structure {
                updatable: true,
                build_flags: flags,
                compactable: true,
                compacted: Some((full.clone(), 0)),
                updated: Some((full.clone(), 1)),
                ..structure(&resource, dest, false)
            };
            let g = v.record_on(data, false, ours);
            v.submit(&g, false).unwrap();
            g.build
        };
        let mut access = ListAccess::new(ours);
        {
            let mut active = COPY_ACCESS.lock().unwrap_or_else(|e| e.into_inner());
            for _ in 0..3 {
                assert!(access.write(&mut active, dest));
            }
        }
        let update = |k, previous, post| {
            let mut b = AcceptedBuild {
                updating: true,
                post,
                ..accepted(k, dest, Some(previous), &resource)
            };
            // As resolved on NVIDIA: the update itself is built without `ALLOW_COMPACTION`.
            b.structure.build_flags = super::ALLOW_UPDATE;
            b
        };
        let (mut writes, mut scratch_len, mut scratch_at, mut build_spans) =
            (Vec::new(), 0u64, Vec::new(), Vec::new());
        let (mut dest_resources, mut rehydrate_compacts) = (smallvec::SmallVec::new(), Vec::new());
        let (mut slots, mut recording, mut descs) = (0u32, Recordings::default(), Vec::new());
        #[cfg(feature = "diagnostics")]
        let mut published = Vec::new();
        let mut into = PublishedInto {
            list: ours,
            writes: &mut writes,
            scratch_len: &mut scratch_len,
            scratch_at: &mut scratch_at,
            build_spans: &mut build_spans,
            dest_resources: &mut dest_resources,
            rehydrate_compacts: &mut rehydrate_compacts,
            slots: &mut slots,
            recording: &mut recording,
            descs: &mut descs,
            #[cfg(feature = "diagnostics")]
            published: &mut published,
        };
        // The newest generation's build, after checking what every update inherits.
        let inherited = |own: Option<&Arc<super::PostBuild>>| {
            let guard = map_read();
            let s = &guard.as_ref().unwrap()[&dest];
            assert_eq!(s.build_flags, flags, "the full build's flags stay");
            assert!(s.compactable);
            let (post, slot) = s.compacted.as_ref().expect("the full build's size");
            assert!(Arc::ptr_eq(post, &full) && *slot == 0);
            match (&s.updated, own) {
                (Some((post, slot)), Some(own)) => assert!(Arc::ptr_eq(post, own) && *slot == 0),
                (None, None) => {}
                _ => panic!("an update keeps only its own newest size"),
            }
            s.build
        };
        let resized = super::C[super::C_UPDATE_RESIZED].load(Ordering::Relaxed);
        publish_builds(
            &mut vec![update(0, standing, Some(&fresh))],
            &mut into,
            &mut access,
        );
        assert!(super::C[super::C_UPDATE_RESIZED].load(Ordering::Relaxed) > resized);
        let first = inherited(Some(&fresh));
        assert_ne!(first, standing);
        // One sized against the overtaken build, then one against the first update.
        publish_builds(
            &mut vec![update(1, standing, None), update(2, first, None)],
            &mut into,
            &mut access,
        );
        assert_ne!(inherited(None), first);
        assert_eq!(descs.iter().map(|d| d.1).collect::<Vec<_>>(), [0, 2]);
        assert_eq!(
            access.writes,
            [dest, dest],
            "only the rejected update's claim went back"
        );
        // The unsubmitted recording rolls back; then the standing build goes.
        drop(recording);
        drop(access);
        let gone = map().as_mut().unwrap().remove(&dest);
        assert_eq!(gone.as_ref().map(|s| s.build), Some(standing));
        drop(gone);
    }

    /// The final locked pass checks the epoch on every path: a concurrent
    /// `show()` that retargets a slot after the dispatch's snapshot (on the
    /// fast path, no slot stale or unmade) is read again under the lock, so
    /// the dispatch keeps the new title's structure and its readers, and the
    /// earlier read is handed back to be dropped with no lock held.
    #[test]
    fn final_pass_reads_slots_again_after_a_concurrent_show() {
        let Some(device) = warp_device() else {
            eprintln!("no WARP device: slot epoch check skipped");
            return;
        };
        let resource = warp_buffer(&device).expect("a WARP buffer");
        let handle = 0x7A5E_5107_0000u64;
        let (old_title, new_title) = (0x7A5E_0000_B000u64, 0x7A5E_0000_C000);
        let make = |title: u64| {
            let mut guard = map();
            let v = guard
                .get_or_insert_with(BTreeMap::new)
                .entry(title)
                .or_insert_with(Versions::new);
            let g = v.record_on(structure(&resource, title, true), false, 0x7A5E_0004);
            v.submit(&g, false).unwrap();
            g
        };
        let (old, new) = (make(old_title), make(new_title));
        let shown = |g: &Arc<super::Generation>| Shown {
            resource: resource.clone(),
            gpu: g.gpu,
            generation: Some(g.clone()),
        };
        heap_slots_mut()
            .get_or_insert_with(Default::default)
            .by_handle
            .insert(handle, (old_title, Some(shown(&old))));
        // The dispatch's snapshot: the slot shows the old title.
        let (mut slots, epoch) = slots_snapshot();
        assert!(
            slots
                .iter()
                .any(|s| s.handle == handle && s.title == old_title)
        );
        // A concurrent show() retargets the slot before the final pass.
        heap_slots_mut()
            .get_or_insert_with(Default::default)
            .by_handle
            .insert(handle, (new_title, Some(shown(&new))));
        let mut held = smallvec::SmallVec::new();
        let retired = slot_owners(&mut slots, epoch, &mut held);
        assert!(
            retired
                .iter()
                .any(|s| s.handle == handle && s.title == old_title),
            "the earlier read is handed back"
        );
        let slot = slots.iter().find(|s| s.handle == handle).unwrap();
        assert_eq!(slot.title, new_title);
        assert!(matches!(&slot.now, Some(SlotNow::Generation(g)) if Arc::ptr_eq(g, &new)));
        assert!(
            held.iter().any(|g| Arc::ptr_eq(g, &new)),
            "the new title's readers are kept"
        );
        assert!(
            !held.iter().any(|g| Arc::ptr_eq(g, &old)),
            "the old title's are not"
        );
        drop(retired);
        // Read at the current epoch, the pass keeps what it was given (other
        // tests may move the epoch meanwhile: the outcome is checked, not the path).
        let (mut again, at) = slots_snapshot();
        held.clear();
        drop(slot_owners(&mut again, at, &mut held));
        assert!(
            again
                .iter()
                .any(|s| s.handle == handle && s.title == new_title)
        );
        assert!(held.iter().any(|g| Arc::ptr_eq(g, &new)));
        drop((slots, again, held));
        let slot = heap_slots_mut()
            .as_mut()
            .and_then(|s| s.by_handle.remove(&handle));
        drop(slot);
        let gone: Vec<_> = {
            let mut guard = map();
            let m = guard.as_mut().unwrap();
            [old_title, new_title]
                .map(|t| m.remove(&t))
                .into_iter()
                .collect()
        };
        drop(gone);
    }

    #[test]
    fn destination_repeats_are_flagged() {
        let mut m: BTreeMap<u64, Versions<u32>> = BTreeMap::new();
        let a = m
            .entry(0x100)
            .or_insert_with(Versions::new)
            .record_on(1, false, 1);
        assert!(still_previous(m.get(&0x100).map(|s| &**s), Some(a.build)));
        assert!(still_previous(m.get(&0x200).map(|s| &**s), None));
        m.entry(0x200)
            .or_insert_with(Versions::new)
            .record_on(2, false, 2);
        assert!(
            !still_previous(m.get(&0x200).map(|s| &**s), None),
            "a newer writer stands"
        );
        let mut dests = DestBatch::new(3);
        assert!(!dests.repeat(0x100));
        assert!(!dests.repeat(0x200));
        assert!(dests.repeat(0x100));
    }

    /// Asserts `barriers` are scoped UAV barriers on `expected`, in order.
    fn assert_scoped(barriers: &[D3D12_RESOURCE_BARRIER], expected: &[&ID3D12Resource]) {
        assert_eq!(barriers.len(), expected.len());
        for (b, r) in barriers.iter().zip(expected) {
            assert_eq!(b.Type, D3D12_RESOURCE_BARRIER_TYPE_UAV);
            // SAFETY: UAV barriers just built.
            let on = unsafe { b.Anonymous.UAV.pResource.as_ref().map(Interface::as_raw) };
            assert_eq!(
                on,
                Some(r.as_raw()),
                "a barrier on each buffer copied into, never a global one"
            );
        }
    }

    /// No copy: no barrier (never a global one). Two buffers, one copied
    /// into twice: one scoped barrier each. Ten buffers (past the eight
    /// inline, so the set spills to the heap), each copied into twice: ten
    /// barriers, in first-copied order.
    #[test]
    fn post_copy_barriers_are_scoped_and_deduplicated() {
        assert!(PostCopyBarriers::default().barriers().is_empty());
        let Some(device) = warp_device() else {
            eprintln!("no WARP device: scoped barrier check skipped");
            return;
        };
        let buffers: Vec<ID3D12Resource> = (0..10)
            .map(|_| warp_buffer(&device).expect("a WARP buffer"))
            .collect();
        let mut two = PostCopyBarriers::default();
        two.push(&buffers[0]);
        two.push(&buffers[1]);
        two.push(&buffers[0]);
        assert!(!two.buffers.spilled());
        assert_scoped(&two.barriers(), &[&buffers[0], &buffers[1]]);
        let mut many = PostCopyBarriers::default();
        for b in buffers.iter().chain(buffers.iter().rev()) {
            many.push(b);
        }
        assert!(many.buffers.spilled(), "more than the inline eight");
        assert_eq!(many.buffers.len(), buffers.len());
        assert_scoped(&many.barriers(), &buffers.iter().collect::<Vec<_>>());
    }

    /// Up to 32 distinct resources: one scoped barrier each, however often
    /// each repeats; a 33rd: one global barrier. After skuza-oss/vodka
    /// da49dd6 (GPL-3.0-or-later). On WARP, not the card.
    #[test]
    fn scoped_uav_barriers_turn_global_past_32_resources() {
        let Some(device) = warp_device() else {
            eprintln!("no WARP device: scoped barrier cap check skipped");
            return;
        };
        let buffers: Vec<ID3D12Resource> = (0..33).filter_map(|_| warp_buffer(&device)).collect();
        assert_eq!(buffers.len(), 33);
        for n in [1, 16, 32] {
            let scoped = super::scoped_uav_barriers(buffers[..n].iter().cycle().take(4096));
            assert_scoped(&scoped, &buffers[..n].iter().collect::<Vec<_>>());
        }
        let global = super::scoped_uav_barriers(buffers.iter().cycle().take(4096));
        assert_eq!(global.len(), 1);
        assert_eq!(global[0].Type, D3D12_RESOURCE_BARRIER_TYPE_UAV);
        // SAFETY: a UAV barrier just built.
        assert!(
            unsafe { global[0].Anonymous.UAV.pResource.as_ref() }.is_none(),
            "one global barrier"
        );
    }

    /// A standalone WARP device (none: no WARP here).
    fn warp_device() -> Option<ID3D12Device> {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Dxgi::*;
        // SAFETY: a standalone WARP device.
        unsafe {
            let factory = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
            let adapter: IDXGIAdapter = factory.EnumWarpAdapter().ok()?;
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device).ok()?;
            device
        }
    }

    /// A small committed UAV buffer on `device`.
    fn warp_buffer(device: &ID3D12Device) -> Option<ID3D12Resource> {
        use windows::Win32::Graphics::Dxgi::Common::*;
        let mut r: Option<ID3D12Resource> = None;
        // SAFETY: a committed buffer on a live device.
        unsafe {
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: 256,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        Format: DXGI_FORMAT_UNKNOWN,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut r,
                )
                .ok()?;
        }
        r
    }

    #[test]
    fn title_scratch_never_inspects_post_build_inputs() {
        let inputs = std::iter::from_fn(|| -> Option<&'static ID3D12Resource> {
            panic!("a global barrier covers every input")
        });
        let barriers = super::build_barriers(&[], None, true, inputs);
        assert_eq!(barriers.len(), 1);
        assert_eq!(barriers[0].Type, D3D12_RESOURCE_BARRIER_TYPE_UAV);
    }

    #[test]
    fn build_barriers_selects_global_for_title_scratch_and_scoped_for_layer_scratch() {
        let Some(device) = warp_device() else {
            eprintln!("no WARP device: build_barriers check skipped");
            return;
        };
        let res_a = warp_buffer(&device).expect("buffer a");
        let res_b = warp_buffer(&device).expect("buffer b");
        let scratch = warp_buffer(&device).expect("scratch buffer");

        // Title scratch always collapses to one global UAV barrier (`pResource == None`).
        let global =
            super::build_barriers(&[res_a.clone(), res_b.clone()], Some(&scratch), true, []);
        assert_eq!(global.len(), 1);
        assert_eq!(global[0].Type, D3D12_RESOURCE_BARRIER_TYPE_UAV);
        // SAFETY: `Type == D3D12_RESOURCE_BARRIER_TYPE_UAV`.
        assert!(unsafe { (*global[0].Anonymous.UAV).pResource.is_none() });

        // Layer scratch emits deduplicated per-resource UAV barriers for destinations + scratch.
        let scoped = super::build_barriers(
            &[res_a.clone(), res_a.clone(), res_b.clone()],
            Some(&scratch),
            false,
            [],
        );
        assert_eq!(scoped.len(), 3);
        let ptrs: Vec<*mut core::ffi::c_void> = scoped
            .iter()
            .map(|b| {
                assert_eq!(b.Type, D3D12_RESOURCE_BARRIER_TYPE_UAV);
                // SAFETY: `Type == D3D12_RESOURCE_BARRIER_TYPE_UAV` with borrowed live resource.
                unsafe {
                    (*b.Anonymous.UAV)
                        .pResource
                        .as_ref()
                        .expect("scoped resource")
                        .as_raw()
                }
            })
            .collect();
        assert_eq!(ptrs, vec![res_a.as_raw(), res_b.as_raw(), scratch.as_raw()]);

        // Post-build inputs can alias a destination, scratch or an earlier input.
        let input = warp_buffer(&device).expect("input buffer");
        let extras = [&res_a, &input, &scratch, &res_b, &input];
        let after =
            super::build_barriers(std::slice::from_ref(&res_a), Some(&scratch), false, extras);
        assert_scoped(&after, &[&res_a, &scratch, &input, &res_b]);

        // Extras count towards the same cap as destinations and scratch.
        let many: Vec<_> = (0..33)
            .map(|_| warp_buffer(&device).expect("buffer"))
            .collect();
        let limit = super::build_barriers(&many[..1], None, false, &many[1..32]);
        assert_eq!(limit.len(), 32);
        let mut touched = 0;
        let extras = many[1..].iter().chain([&input]).inspect(|_| touched += 1);
        let capped = super::build_barriers(&many[..1], None, false, extras);
        assert_eq!(touched, 32);
        assert_eq!(capped.len(), 1);
        assert_eq!(capped[0].Type, D3D12_RESOURCE_BARRIER_TYPE_UAV);
        // SAFETY: the barrier's type was checked above.
        assert!(unsafe { (*capped[0].Anonymous.UAV).pResource.is_none() });

        // Empty resource list with no layer scratch safely falls back to a global UAV barrier.
        let fallback = super::build_barriers(&[], None, false, []);
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0].Type, D3D12_RESOURCE_BARRIER_TYPE_UAV);
        // SAFETY: `Type == D3D12_RESOURCE_BARRIER_TYPE_UAV`.
        assert!(unsafe { (*fallback[0].Anonymous.UAV).pResource.is_none() });

        // Resolved title-scratch buffers stay resource-scoped (deduplicated alongside destinations).
        let title_scr = warp_buffer(&device).expect("title scratch buffer");
        let scratch_at = [Ok(0x5000_0000), Ok(0x5000_1000), Err(0), Ok(0x6000_0000)];
        let (resolved, unscoped) =
            super::resolve_title_scratch_resources(&scratch_at, |va| match va {
                0x5000_0000 | 0x5000_1000 => Some(&title_scr),
                0x6000_0000 => Some(&input),
                _ => None,
            });
        assert!(!unscoped);
        assert_eq!(resolved.len(), 2);
        let title_scoped = super::build_barriers(
            &[res_a.clone(), res_b.clone()],
            None,
            unscoped,
            resolved.iter().copied(),
        );
        assert_scoped(&title_scoped, &[&res_a, &res_b, &title_scr, &input]);

        // Any unresolved title-scratch VA safely falls back to unscoped global barrier.
        let (unresolved, fallback_unscoped) =
            super::resolve_title_scratch_resources(&scratch_at, |va| {
                (va < 0x6000_0000).then_some(&title_scr)
            });
        assert!(fallback_unscoped);
        assert!(unresolved.is_empty());
        let title_fallback =
            super::build_barriers(std::slice::from_ref(&res_a), None, fallback_unscoped, []);
        assert_eq!(title_fallback.len(), 1);
        // SAFETY: `Type == D3D12_RESOURCE_BARRIER_TYPE_UAV`.
        assert!(unsafe { (*title_fallback[0].Anonymous.UAV).pResource.is_none() });
    }

    #[test]
    fn instance_batch_orders_prior_work_once_and_same_array_repeats() {
        let mut batch = super::InstanceBatch::default();
        assert_eq!(
            batch.push(0x100, false),
            (true, super::InstanceWait::PriorWork)
        );
        assert_eq!(batch.push(0x200, true), (false, super::InstanceWait::None));
        assert_eq!(
            batch.push(0x100, true),
            (false, super::InstanceWait::SameArray)
        );
        // After a `SameArray` barrier clears the interval, `0x200` no longer aliases it.
        assert_eq!(batch.push(0x200, true), (false, super::InstanceWait::None));

        // When an earlier decode/positions pass already emitted a global UAV barrier,
        // the first instance dispatch skips a redundant global barrier.
        let mut pre_ordered = super::InstanceBatch::default();
        assert_eq!(
            pre_ordered.push(0x100, true),
            (true, super::InstanceWait::None)
        );
        assert_eq!(
            pre_ordered.push(0x100, true),
            (false, super::InstanceWait::SameArray)
        );
    }

    #[test]
    fn in_place_tlas_rebuild_matches_generation_and_preserves_old_holds_until_publish() {
        let mut v = Versions::<Arc<()>>::new();
        let holds_1 = Arc::new(());
        let holds_1_weak = Arc::downgrade(&holds_1);
        let g1 = v.record_on(holds_1, false, 1);
        let (sub1, _) = v.submit(&g1, false).unwrap();
        assert!(v.publish(&g1, sub1));

        // In-place rebuild (`replacement = false`): same allocation, newer build & submission.
        let holds_2 = Arc::new(());
        let holds_2_weak = Arc::downgrade(&holds_2);
        let g2 = v.record_on(holds_2, false, 2);
        assert_eq!(g1.allocation, g2.allocation);
        assert_ne!(g1.build, g2.build);

        // Concurrent reader recorded while `g2` is pending sees both `g1` (built/submitted)
        // and `g2` (pending), keeping both sets of BLAS holds alive.
        let mut held = smallvec::SmallVec::<[Arc<super::Generation<Arc<()>>>; 4]>::new();
        super::readers_into(&v, Some(&g1), &mut held);
        assert_eq!(held.len(), 2);

        let (sub2, displaced_1) = v.submit(&g2, false).unwrap();
        assert!(Arc::ptr_eq(displaced_1.as_ref().unwrap(), &g1));

        // Second in-place rebuild submitted before `sub2` completes.
        let g3 = v.record_on(Arc::new(()), false, 3);
        let (sub3, displaced_2) = v.submit(&g3, false).unwrap();
        assert!(Arc::ptr_eq(displaced_2.as_ref().unwrap(), &g2));

        // Out-of-order completion: once `sub3` publishes, stale `sub2` and duplicate `sub3`
        // cannot clobber `published`.
        assert!(v.publish(&g3, sub3));
        assert!(!v.publish(&g2, sub2));
        assert!(!v.publish(&g3, sub3));

        // A reallocation (`replacement = true`) advances `allocation`; stale completions
        // from the old allocation are rejected even if their submission number is fresh.
        let g4 = v.record_on(Arc::new(()), true, 4);
        assert_ne!(g4.allocation, g1.allocation);
        let (sub4, _) = v.submit(&g4, false).unwrap();
        assert!(!v.publish(&g3, sub4));
        assert!(v.publish(&g4, sub4));

        // Drop everything except the reader snapshot: old BLAS holds remain alive until the
        // reader command list itself resets.
        drop((g1, g2, g3, g4, displaced_1, displaced_2, v));
        assert!(holds_1_weak.upgrade().is_some());
        assert!(holds_2_weak.upgrade().is_some());
        drop(held);
        assert!(holds_1_weak.upgrade().is_none());
        assert!(holds_2_weak.upgrade().is_none());
    }

    #[test]
    fn retire_on_drop_keeps_displaced_generation_alive_until_list_reset() {
        let Some(device) = warp_device() else {
            eprintln!("no WARP device: RetireOnDrop check skipped");
            return;
        };
        let resource = warp_buffer(&device).expect("buffer");
        let mut versions = Versions::<Structure>::new();
        let g = versions.record_on(
            structure(&resource, 0x7A5E_0000_D000, false),
            false,
            0x7A5E_0009,
        );
        let weak = Arc::downgrade(&g);
        drop(g);
        let displaced = super::Displaced {
            versions,
            _shown: Vec::new(),
        };
        let list_hold = super::RetireOnDrop(Some(displaced));
        // Even when the GPU is idle (`STARTED <= FINISHED`), holding `RetireOnDrop` on the
        // recording list keeps the displaced structure alive until list reset.
        assert!(weak.upgrade().is_some());
        drop(list_hold);
        assert!(weak.upgrade().is_none());
    }
}

#[cfg(test)]
mod build_zone_tests {
    use super::{ALLOW_UPDATE, COMPACTION_ZONE, PERFORM_UPDATE, build_zone};

    #[test]
    fn each_kind_of_build_has_its_zone_under_the_builds_name() {
        let zones = [
            build_zone(true, false, PERFORM_UPDATE),
            build_zone(true, true, 0),
            build_zone(false, true, PERFORM_UPDATE),
            build_zone(false, false, PERFORM_UPDATE | ALLOW_UPDATE),
            build_zone(false, false, ALLOW_UPDATE),
        ];
        assert_eq!(
            zones[0], zones[1],
            "a top level is a top level, updated or rehydrated"
        );
        assert!(zones[2].ends_with("(rehydrates)"));
        assert!(zones[3].ends_with("(bottom-level updates)"));
        assert!(zones[4].ends_with("(bottom-level full builds)"));
        for zone in zones.iter().chain([&COMPACTION_ZONE]) {
            assert!(
                zone.starts_with("layer: ray-tracing structure builds ("),
                "{zone}"
            );
        }
    }
}

#[cfg(test)]
mod barrier_after_copies_tests {
    use super::barrier_after_copies;

    #[test]
    fn on_nvidia_under_wine_a_call_with_copies_asks_for_a_barrier() {
        assert!(barrier_after_copies(true, true, true));
    }

    #[test]
    fn calls_without_copies_put_none() {
        assert!(!barrier_after_copies(false, true, true));
        assert!(!barrier_after_copies(false, false, false));
    }

    #[test]
    fn native_windows_puts_none() {
        assert!(!barrier_after_copies(true, false, true));
        assert!(!barrier_after_copies(true, false, false));
    }

    #[test]
    fn other_vendors_under_wine_put_none() {
        assert!(!barrier_after_copies(true, true, false));
    }
}

#[cfg(test)]
mod dxr_hw_bench {
    use std::path::PathBuf;
    use std::process::Command;

    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;
    use windows::core::Interface;

    fn find_dxc() -> PathBuf {
        if let Some(p) = std::env::var_os("DXC").filter(|s| !s.is_empty()) {
            return PathBuf::from(p);
        }
        let kits = PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10\bin");
        if let Ok(entries) = std::fs::read_dir(&kits) {
            let mut versions: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                .map(|e| e.path().join("x64").join("dxc.exe"))
                .filter(|p| p.is_file())
                .collect();
            versions.sort();
            if let Some(newest) = versions.pop() {
                return newest;
            }
        }
        PathBuf::from("dxc.exe")
    }

    fn compile_cs_6_6(name: &str, hlsl: &str) -> Vec<u8> {
        let dxc = find_dxc();
        let tmp =
            std::env::temp_dir().join(format!("vx_rt_bench_{name}_{}.hlsl", std::process::id()));
        let out =
            std::env::temp_dir().join(format!("vx_rt_bench_{name}_{}.dxil", std::process::id()));
        std::fs::write(&tmp, hlsl).expect("write temp hlsl");
        let status = Command::new(&dxc)
            .args(["-T", "cs_6_6", "-E", "main", "-O3", "-Fo"])
            .arg(&out)
            .arg(&tmp)
            .output()
            .expect("invoke dxc.exe");
        let _ = std::fs::remove_file(&tmp);
        if !status.status.success() {
            let _ = std::fs::remove_file(&out);
            panic!(
                "dxc failed for {name}: {}",
                String::from_utf8_lossy(&status.stderr)
            );
        }
        let bytes = std::fs::read(&out).expect("read compiled dxil");
        let _ = std::fs::remove_file(&out);
        bytes
    }

    fn pick_best_hw_adapter() -> (IDXGIAdapter1, DXGI_ADAPTER_DESC1) {
        // SAFETY: standard DXGI factory creation and adapter enumeration.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory1().expect("CreateDXGIFactory1");
            let mut best: Option<(IDXGIAdapter1, DXGI_ADAPTER_DESC1)> = None;
            let mut idx = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(idx) {
                idx += 1;
                let Ok(desc) = adapter.GetDesc1() else {
                    continue;
                };
                if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
                    continue;
                }
                let better = best
                    .as_ref()
                    .is_none_or(|(_, b)| desc.DedicatedVideoMemory > b.DedicatedVideoMemory);
                if better {
                    best = Some((adapter, desc));
                }
            }
            best.expect("hardware DXGI adapter")
        }
    }

    #[test]
    #[ignore = "RX 9070 XT D3D12 DXR 1.1 hardware benchmark (BLAS flags, compaction, TLAS flags, OPAQUE, RayQuery); run with --ignored --nocapture"]
    fn benchmark_dxr_rdna4_compaction_and_flags() {
        run_dxr_scene(false);
    }

    #[test]
    #[ignore = "requires DXR 1.1 hardware and DXC"]
    fn static_fast_trace_preserves_exact_ray_hits() {
        run_dxr_scene(true);
    }

    fn run_dxr_scene(check_hits: bool) {
        let (adapter, desc) = pick_best_hw_adapter();
        let name_len = desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.Description.len());
        let adapter_name = String::from_utf16_lossy(&desc.Description[..name_len]);

        let mut dev_opt: Option<ID3D12Device> = None;
        // SAFETY: create device on selected discrete hardware adapter.
        unsafe { D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut dev_opt) }
            .expect("D3D12CreateDevice");
        let dev = dev_opt.unwrap();
        let dev5: ID3D12Device5 = dev.cast().expect("ID3D12Device5");
        let mut opts5 = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
        // SAFETY: feature check.
        unsafe {
            dev.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS5,
                (&raw mut opts5).cast(),
                size_of_val(&opts5) as u32,
            )
        }
        .expect("CheckFeatureSupport OPTIONS5");
        assert!(
            opts5.RaytracingTier.0 >= D3D12_RAYTRACING_TIER_1_1.0,
            "requires DXR Tier 1.1+, got {:?}",
            opts5.RaytracingTier
        );
        eprintln!(
            "\n=== DXR 1.1 Hardware Benchmark ===\n  GPU: {} (VID={:#06x} DID={:#06x}, VRAM={} MiB, RT Tier={:?})",
            adapter_name,
            desc.VendorId,
            desc.DeviceId,
            desc.DedicatedVideoMemory >> 20,
            opts5.RaytracingTier,
        );

        let mk_buf = |bytes: u64,
                      heap: D3D12_HEAP_TYPE,
                      state: D3D12_RESOURCE_STATES,
                      flags: D3D12_RESOURCE_FLAGS|
         -> ID3D12Resource {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes.max(256).next_multiple_of(256),
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: flags,
                ..Default::default()
            };
            let mut r: Option<ID3D12Resource> = None;
            // SAFETY: standard buffer creation.
            unsafe {
                dev.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: heap,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    state,
                    None,
                    &mut r,
                )
            }
            .expect("CreateCommittedResource");
            r.unwrap()
        };

        // Compile 5 SM 6.6 RayQuery compute shaders at 1440p (2560x1440 = 3,686,400 rays).
        const HLSL_TEMPLATE: &str = r"
cbuffer Params : register(b0) {
    uint width;
    uint height;
    uint mode; // 0 = coherent primary/mirror, 1 = divergent glossy/GI bounce, 2 = shadow
    uint frame_seed;
};
RaytracingAccelerationStructure scene : register(t0);
RWByteAddressBuffer stats : register(u0); // [0]=hits, [1]=candidates, [2]=t_quant_sum

uint hash_u32(uint x) {
    x ^= x >> 16;
    x *= 0x7feb352du;
    x ^= x >> 15;
    x *= 0x846ca68bu;
    x ^= x >> 16;
    return x;
}

float u01(uint h) { return float(h & 0x00FFFFFFu) * (1.0 / 16777216.0); }

[numthreads(8, 8, 1)]
void main(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= width || tid.y >= height) return;
    float2 uv = (float2(tid.xy) + 0.5) / float2(width, height);
    float2 ndc = uv * 2.0 - 1.0;

    float3 origin;
    float3 dir;
    if (mode == 0u) {
        // Coherent camera / planar reflection rays sweeping across the city grid
        origin = float3(0.0, 28.0, -78.0);
        dir = normalize(float3(ndc.x * 1.15, ndc.y * 0.65 - 0.18, 1.0));
    } else if (mode == 1u) {
        // Divergent rough glossy / screen-probe GI bounce rays scattered across city geometry
        uint h0 = hash_u32(tid.x * 1973u + tid.y * 9277u + frame_seed * 26699u);
        uint h1 = hash_u32(h0 ^ 0x9E3779B9u);
        uint h2 = hash_u32(h1 ^ 0x85EBCA6Bu);
        float px = (uv.x - 0.5) * 110.0;
        float pz = (uv.y - 0.5) * 110.0;
        origin = float3(px, 4.0 + u01(h0) * 18.0, pz);
        float phi = u01(h1) * 6.2831853;
        float cos_theta = u01(h2) * 1.4 - 0.35;
        float sin_theta = sqrt(saturate(1.0 - cos_theta * cos_theta));
        dir = normalize(float3(cos(phi) * sin_theta, cos_theta, sin(phi) * sin_theta));
    } else {
        // Shadow rays toward angled sun from world surface positions
        uint h0 = hash_u32(tid.x * 1973u + tid.y * 9277u);
        float px = (uv.x - 0.5) * 120.0;
        float pz = (uv.y - 0.5) * 120.0;
        origin = float3(px, 1.5 + u01(h0) * 14.0, pz);
        dir = normalize(float3(0.42 + (u01(h0 ^ 0x12345u) - 0.5) * 0.04, 0.72, 0.55));
    }

    RayDesc ray;
    ray.Origin = origin;
    ray.TMin = 0.01;
    ray.Direction = dir;
    ray.TMax = 240.0;

    RayQuery<STATIC_FLAGS> q;
    q.TraceRayInline(scene, DYN_FLAGS, 0xFFu, ray);
    uint cands = 0u;
    while (q.Proceed()) {
        cands++;
        if (q.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE) {
            float2 b = q.CandidateTriangleBarycentrics();
            uint pid = q.CandidatePrimitiveIndex();
            uint h = hash_u32(pid ^ uint(b.x * 255.0) ^ (uint(b.y * 255.0) << 8));
            if ((h & 1u) != 0u) {
                q.CommitNonOpaqueTriangleHit();
            }
        }
    }
    bool hit = q.CommittedStatus() == COMMITTED_TRIANGLE_HIT;
#ifdef CHECK_HITS
    uint at = 24u * (tid.y * width + tid.x);
    if (hit) {
        stats.Store4(at, uint4(q.CommittedInstanceIndex(), q.CommittedGeometryIndex(),
                              q.CommittedPrimitiveIndex(), asuint(q.CommittedRayT())));
        stats.Store2(at + 16u, asuint(q.CommittedTriangleBarycentrics()));
    } else {
        stats.Store4(at, uint4(0xffffffffu, 0u, 0u, 0u));
        stats.Store2(at + 16u, uint2(0u, 0u));
    }
#else
    uint t_q = hit ? uint(clamp(q.CommittedRayT(), 0.0, 240.0) * 16.0) : 0u;

    uint wave_hits = WaveActiveCountBits(hit);
    uint wave_cands = WaveActiveSum(cands);
    uint wave_t = WaveActiveSum(t_q);
    if (WaveIsFirstLane()) {
        uint prev;
        if (wave_hits != 0u) stats.InterlockedAdd(0u, wave_hits, prev);
        if (wave_cands != 0u) stats.InterlockedAdd(4u, wave_cands, prev);
        if (wave_t != 0u) stats.InterlockedAdd(8u, wave_t, prev);
    }
#endif
}
";
        let mk_rq_pso = |label: &str,
                         static_flags: &str,
                         dyn_flags: &str|
         -> (ID3D12RootSignature, ID3D12PipelineState) {
            let src = HLSL_TEMPLATE
                .replace("STATIC_FLAGS", static_flags)
                .replace("DYN_FLAGS", dyn_flags);
            let dxil = if check_hits {
                compile_cs_6_6(
                    &format!("hits_{label}"),
                    &format!("#define CHECK_HITS\n{src}"),
                )
            } else {
                compile_cs_6_6(label, &src)
            };
            let params = [
                crate::host::root_param_constants(0, 4),
                crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
                crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
            ];
            let root = crate::host::root_signature_from_params(&dev, &params).expect("root sig");
            // SAFETY: compiled DXIL and live root signature.
            let pso = unsafe {
                dev.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: dxil.as_ptr().cast(),
                        BytecodeLength: dxil.len(),
                    },
                    ..Default::default()
                })
            }
            .expect("CreateComputePipelineState");
            (root, pso)
        };

        let (rt_std, pso_std) = mk_rq_pso(
            "std_skip_proc",
            "RAY_FLAG_CULL_BACK_FACING_TRIANGLES | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES",
            "RAY_FLAG_CULL_BACK_FACING_TRIANGLES",
        );
        let (rt_shd, pso_shd) = mk_rq_pso(
            "shadow_skip_proc",
            "RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH | RAY_FLAG_CULL_BACK_FACING_TRIANGLES | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES",
            "RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH | RAY_FLAG_CULL_BACK_FACING_TRIANGLES",
        );
        let (rt_noskip, pso_noskip) = mk_rq_pso(
            "no_skip_proc",
            "RAY_FLAG_CULL_BACK_FACING_TRIANGLES",
            "RAY_FLAG_CULL_BACK_FACING_TRIANGLES",
        );

        // Generate realistic urban meshes: 128 distinct BLASes, each with 8,000 triangles
        // (6,960 opaque + 1,040 non-opaque = 87% / 13%, matching live diagnostics).
        // Geometry uses diagonal/rotated/slanted structural beams & angled facades so
        // RDNA 4 OBBs and BVH8 compaction are authentically stressed.
        const NUM_BLASES: usize = 128;
        const OPAQUE_TRIS: usize = 6_960;
        const NON_OPAQUE_TRIS: usize = 1_040;
        const TOTAL_TRIS_PER_BLAS: usize = OPAQUE_TRIS + NON_OPAQUE_TRIS;
        const NUM_INSTANCES: usize = 2_048;
        const W: u32 = 2560;
        const H: u32 = 1440;

        let mut verts: Vec<[f32; 3]> = Vec::with_capacity(NUM_BLASES * TOTAL_TRIS_PER_BLAS * 3);
        let mut seed = 0x1234_5678u32;
        let mut next_f = || -> f32 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            ((seed >> 8) as f32) * (1.0 / 16_777_216.0)
        };
        for b in 0..NUM_BLASES {
            // Distinct orientation per mesh so AABBs have wasted diagonal volume (OBB target)
            let ang = (b as f32) * 0.37 + 0.45;
            let (sa, ca) = ang.sin_cos();
            let tilt = ((b % 7) as f32 - 3.0) * 0.22;
            let (st, ct) = tilt.sin_cos();
            let rot = |p: [f32; 3]| -> [f32; 3] {
                let x1 = p[0] * ca - p[2] * sa;
                let z1 = p[0] * sa + p[2] * ca;
                let y2 = p[1] * ct - z1 * st;
                let z2 = p[1] * st + z1 * ct;
                [x1, y2, z2]
            };
            for t in 0..TOTAL_TRIS_PER_BLAS {
                let cluster = (t / 40) as f32;
                let cx = ((cluster * 1.73).sin()) * 4.5 + (next_f() - 0.5) * 1.2;
                let cy = (cluster / 10.0) * 0.9 + (next_f() - 0.5) * 0.8;
                let cz = ((cluster * 2.31).cos()) * 4.5 + (next_f() - 0.5) * 1.2;
                // Realistic mixed-scale open-world geometry: 12% long diagonal beams/walls
                // (spanning 3-5m across clusters) + 88% fine detail triangles.
                let s = if t % 8 == 0 {
                    2.8 + next_f() * 2.4
                } else {
                    0.14 + next_f() * 0.28
                };
                let a = rot([cx, cy, cz]);
                let b0 = rot([
                    cx + s * (0.4 + next_f()),
                    cy + s * (next_f() - 0.3),
                    cz + s * (0.3 + next_f()),
                ]);
                let c0 = rot([
                    cx + s * (next_f() - 0.4),
                    cy + s * (0.5 + next_f()),
                    cz + s * (0.4 + next_f()),
                ]);
                verts.push(a);
                verts.push(b0);
                verts.push(c0);
            }
        }
        let vb_bytes = (verts.len() * 12) as u64;
        let vb_upload = mk_buf(
            vb_bytes,
            D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ,
            D3D12_RESOURCE_FLAG_NONE,
        );
        let vb_gpu = mk_buf(
            vb_bytes,
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_FLAG_NONE,
        );
        // SAFETY: upload vertex data.
        unsafe {
            let mut ptr = std::ptr::null_mut();
            vb_upload.Map(0, None, Some(&mut ptr)).unwrap();
            std::ptr::copy_nonoverlapping(
                verts.as_ptr().cast::<u8>(),
                ptr.cast::<u8>(),
                vb_bytes as usize,
            );
            vb_upload.Unmap(0, None);
        }

        // SAFETY: D3D12 command queue, allocator, list, timestamps, fence.
        unsafe {
            let queue: ID3D12CommandQueue = dev
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .unwrap();
            let freq = queue.GetTimestampFrequency().unwrap() as f64;
            let alloc: ID3D12CommandAllocator = dev
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .unwrap();
            let list: ID3D12GraphicsCommandList = dev
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .unwrap();
            let l4: ID3D12GraphicsCommandList4 = list.cast().unwrap();
            let mut qheap: Option<ID3D12QueryHeap> = None;
            dev.CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                    Count: 512,
                    NodeMask: 0,
                },
                &mut qheap,
            )
            .unwrap();
            let qheap = qheap.unwrap();
            let qbuf = mk_buf(
                512 * 8,
                D3D12_HEAP_TYPE_READBACK,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_FLAG_NONE,
            );
            let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let fval = std::cell::Cell::new(0u64);

            let flush = |list: &ID3D12GraphicsCommandList| {
                list.Close().unwrap();
                queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                let next = fval.get() + 1;
                fval.set(next);
                queue.Signal(&fence, next).unwrap();
                while fence.GetCompletedValue() < next {
                    std::thread::yield_now();
                }
            };

            // Upload VB to VRAM once.
            list.CopyBufferRegion(&vb_gpu, 0, &vb_upload, 0, vb_bytes);
            list.ResourceBarrier(&[super::transition(
                &vb_gpu,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )]);
            flush(&list);
            let vb_addr = vb_gpu.GetGPUVirtualAddress();

            let stats_buf = mk_buf(
                256,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            );
            let stats_zero = mk_buf(
                256,
                D3D12_HEAP_TYPE_UPLOAD,
                D3D12_RESOURCE_STATE_GENERIC_READ,
                D3D12_RESOURCE_FLAG_NONE,
            );
            let stats_rb = mk_buf(
                256,
                D3D12_HEAP_TYPE_READBACK,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_FLAG_NONE,
            );
            {
                let mut p = std::ptr::null_mut();
                stats_zero.Map(0, None, Some(&mut p)).unwrap();
                std::ptr::write_bytes(p.cast::<u8>(), 0, 256);
                stats_zero.Unmap(0, None);
            }

            let make_geoms = |b: usize,
                              g0_flags: D3D12_RAYTRACING_GEOMETRY_FLAGS,
                              g1_flags: D3D12_RAYTRACING_GEOMETRY_FLAGS|
             -> [D3D12_RAYTRACING_GEOMETRY_DESC; 2] {
                let base_v = (b * TOTAL_TRIS_PER_BLAS * 3) as u64;
                [
                    D3D12_RAYTRACING_GEOMETRY_DESC {
                        Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
                        Flags: g0_flags,
                        Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                            Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                                Transform3x4: 0,
                                IndexFormat: DXGI_FORMAT_UNKNOWN,
                                VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                                IndexCount: 0,
                                VertexCount: (OPAQUE_TRIS * 3) as u32,
                                IndexBuffer: 0,
                                VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                                    StartAddress: vb_addr + base_v * 12,
                                    StrideInBytes: 12,
                                },
                            },
                        },
                    },
                    D3D12_RAYTRACING_GEOMETRY_DESC {
                        Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
                        Flags: g1_flags,
                        Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                            Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                                Transform3x4: 0,
                                IndexFormat: DXGI_FORMAT_UNKNOWN,
                                VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                                IndexCount: 0,
                                VertexCount: (NON_OPAQUE_TRIS * 3) as u32,
                                IndexBuffer: 0,
                                VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                                    StartAddress: vb_addr
                                        + (base_v + (OPAQUE_TRIS * 3) as u64) * 12,
                                    StrideInBytes: 12,
                                },
                            },
                        },
                    },
                ]
            };

            let make_instances = |blas_addrs: &[u64]| -> ID3D12Resource {
                let bytes = (NUM_INSTANCES * size_of::<D3D12_RAYTRACING_INSTANCE_DESC>()) as u64;
                let up = mk_buf(
                    bytes,
                    D3D12_HEAP_TYPE_UPLOAD,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    D3D12_RESOURCE_FLAG_NONE,
                );
                let mut p = std::ptr::null_mut();
                up.Map(0, None, Some(&mut p)).unwrap();
                let slice = std::slice::from_raw_parts_mut(
                    p.cast::<D3D12_RAYTRACING_INSTANCE_DESC>(),
                    NUM_INSTANCES,
                );
                for (i, inst) in slice.iter_mut().enumerate() {
                    let gx = (i % 32) as f32 - 15.5;
                    let gz = ((i / 32) % 32) as f32 - 15.5;
                    let gy = (i / 1024) as f32;
                    let ang = (i as f32) * 0.618_034;
                    let (s, c) = ang.sin_cos();
                    let sc = 0.85 + ((i % 5) as f32) * 0.12;
                    *inst = D3D12_RAYTRACING_INSTANCE_DESC {
                        Transform: [
                            c * sc,
                            0.0,
                            s * sc,
                            gx * 4.2,
                            0.0,
                            sc,
                            0.0,
                            gy * 12.0 + ((i % 3) as f32) * 1.5,
                            -s * sc,
                            0.0,
                            c * sc,
                            gz * 4.2,
                        ],
                        _bitfield1: (0xFFu32 << 24) | (i as u32 & 0x00FF_FFFF),
                        _bitfield2: 0,
                        AccelerationStructure: blas_addrs[i % blas_addrs.len()],
                    };
                }
                up.Unmap(0, None);
                let def = mk_buf(
                    bytes,
                    D3D12_HEAP_TYPE_DEFAULT,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_FLAG_NONE,
                );
                alloc.Reset().unwrap();
                list.Reset(&alloc, None).unwrap();
                list.CopyBufferRegion(&def, 0, &up, 0, bytes);
                list.ResourceBarrier(&[super::transition(
                    &def,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                )]);
                flush(&list);
                def
            };

            let build_tlas = |inst_buf: &ID3D12Resource,
                              tlas_flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS|
             -> (ID3D12Resource, f64, u64) {
                let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
                    Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
                    Flags: tlas_flags,
                    NumDescs: NUM_INSTANCES as u32,
                    DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
                    Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                        InstanceDescs: inst_buf.GetGPUVirtualAddress(),
                    },
                };
                let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
                dev5.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut info);
                let tlas = mk_buf(
                    info.ResultDataMaxSizeInBytes,
                    D3D12_HEAP_TYPE_DEFAULT,
                    D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                );
                let scratch = mk_buf(
                    info.ScratchDataSizeInBytes.max(256),
                    D3D12_HEAP_TYPE_DEFAULT,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                );
                let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: tlas.GetGPUVirtualAddress(),
                    Inputs: inputs,
                    SourceAccelerationStructureData: 0,
                    ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress(),
                };
                const RUNS: usize = 20;
                alloc.Reset().unwrap();
                list.Reset(&alloc, None).unwrap();
                for _ in 0..4 {
                    l4.BuildRaytracingAccelerationStructure(&desc, None);
                    l4.ResourceBarrier(&[
                        super::uav_barrier_for(&tlas),
                        super::uav_barrier_for(&scratch),
                    ]);
                }
                for i in 0..RUNS {
                    let q = (i * 2) as u32;
                    list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, q);
                    l4.BuildRaytracingAccelerationStructure(&desc, None);
                    l4.ResourceBarrier(&[
                        super::uav_barrier_for(&tlas),
                        super::uav_barrier_for(&scratch),
                    ]);
                    list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, q + 1);
                }
                list.ResolveQueryData(
                    &qheap,
                    D3D12_QUERY_TYPE_TIMESTAMP,
                    0,
                    (RUNS * 2) as u32,
                    &qbuf,
                    0,
                );
                flush(&list);
                let mut p = std::ptr::null_mut();
                qbuf.Map(0, None, Some(&mut p)).unwrap();
                let ts = std::slice::from_raw_parts(p.cast::<u64>(), RUNS * 2);
                let mut us: Vec<f64> = (0..RUNS)
                    .map(|i| (ts[i * 2 + 1].saturating_sub(ts[i * 2]) as f64) * 1e6 / freq)
                    .collect();
                qbuf.Unmap(0, None);
                us.sort_by(|a, b| a.total_cmp(b));
                (tlas, us[RUNS / 2], info.ResultDataMaxSizeInBytes)
            };

            let trace_1440p = |tlas: &ID3D12Resource,
                               root: &ID3D12RootSignature,
                               pso: &ID3D12PipelineState,
                               mode: u32|
             -> (f64, [u32; 3]) {
                const RUNS: usize = 15;
                alloc.Reset().unwrap();
                list.Reset(&alloc, None).unwrap();
                let dispatch = |seed: u32| {
                    list.SetComputeRootSignature(root);
                    list.SetPipelineState(pso);
                    let c = [W, H, mode, seed];
                    list.SetComputeRoot32BitConstants(0, 4, c.as_ptr().cast(), 0);
                    list.SetComputeRootShaderResourceView(1, tlas.GetGPUVirtualAddress());
                    list.SetComputeRootUnorderedAccessView(2, stats_buf.GetGPUVirtualAddress());
                    list.Dispatch(W.div_ceil(8), H.div_ceil(8), 1);
                };
                for _ in 0..3 {
                    dispatch(0);
                    list.ResourceBarrier(&[super::uav_barrier_for(&stats_buf)]);
                }
                // Clear stats right before timed run 0 so checksum matches 1 frame exactly.
                list.ResourceBarrier(&[super::transition(
                    &stats_buf,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )]);
                list.CopyBufferRegion(&stats_buf, 0, &stats_zero, 0, 16);
                list.ResourceBarrier(&[super::transition(
                    &stats_buf,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
                for i in 0..RUNS {
                    let q = (i * 2) as u32;
                    list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, q);
                    dispatch(0);
                    list.ResourceBarrier(&[super::uav_barrier_for(&stats_buf)]);
                    list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, q + 1);
                }
                list.ResourceBarrier(&[super::transition(
                    &stats_buf,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                list.CopyBufferRegion(&stats_rb, 0, &stats_buf, 0, 16);
                list.ResourceBarrier(&[super::transition(
                    &stats_buf,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
                list.ResolveQueryData(
                    &qheap,
                    D3D12_QUERY_TYPE_TIMESTAMP,
                    0,
                    (RUNS * 2) as u32,
                    &qbuf,
                    0,
                );
                flush(&list);

                let mut p = std::ptr::null_mut();
                qbuf.Map(0, None, Some(&mut p)).unwrap();
                let ts = std::slice::from_raw_parts(p.cast::<u64>(), RUNS * 2);
                let mut ms: Vec<f64> = (0..RUNS)
                    .map(|i| (ts[i * 2 + 1].saturating_sub(ts[i * 2]) as f64) * 1e3 / freq)
                    .collect();
                qbuf.Unmap(0, None);
                ms.sort_by(|a, b| a.total_cmp(b));

                stats_rb.Map(0, None, Some(&mut p)).unwrap();
                let raw = std::slice::from_raw_parts(p.cast::<u32>(), 3);
                let out = [
                    raw[0] / RUNS as u32,
                    raw[1] / RUNS as u32,
                    raw[2] / RUNS as u32,
                ];
                stats_rb.Unmap(0, None);
                (ms[RUNS / 2], out)
            };

            // --- Interleaved DVFS-immune multi-config A/B harness ---
            // Build ALL BLAS & TLAS configs up front, then interleave ALL RayQuery
            // dispatches in alternating order inside ONE command list after a heavy
            // warmup so RX 9070 XT stays locked at steady boost clock across every arm.
            struct BuiltConfig {
                label: &'static str,
                raw_bytes: u64,
                final_bytes: u64,
                build_ms: f64,
                compact_ms: f64,
                _blas_slab: ID3D12Resource,
                _inst_buf: ID3D12Resource,
                tlas: ID3D12Resource,
                tlas_us: f64,
            }

            let build_blas_set = |bflags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS,
                                  do_compact: bool,
                                  g0_f: D3D12_RAYTRACING_GEOMETRY_FLAGS,
                                  g1_f: D3D12_RAYTRACING_GEOMETRY_FLAGS|
             -> (ID3D12Resource, Vec<u64>, u64, u64, f64, f64) {
                let mut total_raw = 0u64;
                let mut total_scratch = 0u64;
                let mut offsets = Vec::with_capacity(NUM_BLASES);
                let mut scratch_offs = Vec::with_capacity(NUM_BLASES);
                let mut all_geoms = Vec::with_capacity(NUM_BLASES);
                for b in 0..NUM_BLASES {
                    let g = make_geoms(b, g0_f, g1_f);
                    let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
                        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
                        Flags: bflags,
                        NumDescs: 2,
                        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
                        Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                            pGeometryDescs: g.as_ptr(),
                        },
                    };
                    let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
                    dev5.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut info);
                    offsets.push(total_raw);
                    total_raw += info.ResultDataMaxSizeInBytes.max(256).next_multiple_of(256);
                    scratch_offs.push(total_scratch);
                    total_scratch += info.ScratchDataSizeInBytes.max(256).next_multiple_of(256);
                    all_geoms.push(g);
                }
                let raw_slab = mk_buf(
                    total_raw,
                    D3D12_HEAP_TYPE_DEFAULT,
                    D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                );
                let scratch_slab = mk_buf(
                    total_scratch,
                    D3D12_HEAP_TYPE_DEFAULT,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                );
                let post_gpu_buf = mk_buf(
                    (NUM_BLASES * 8) as u64,
                    D3D12_HEAP_TYPE_DEFAULT,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                );
                let post_rb = mk_buf(
                    (NUM_BLASES * 8) as u64,
                    D3D12_HEAP_TYPE_READBACK,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_FLAG_NONE,
                );
                let raw_base = raw_slab.GetGPUVirtualAddress();
                let scratch_base = scratch_slab.GetGPUVirtualAddress();
                let post_base = post_gpu_buf.GetGPUVirtualAddress();

                // Warm up GPU boost clock with heavy sustained builds before timing so
                // every config's build time is measured at locked boost clock, not idle P-state.
                const BUILD_RUNS: usize = 8;
                const BUILD_WARMUP: usize = 20;
                alloc.Reset().unwrap();
                list.Reset(&alloc, None).unwrap();
                for pass_i in 0..(BUILD_WARMUP + BUILD_RUNS) {
                    let timed = pass_i >= BUILD_WARMUP;
                    let q = ((pass_i.saturating_sub(BUILD_WARMUP)) * 2) as u32;
                    if timed {
                        list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, q);
                    }
                    for b in 0..NUM_BLASES {
                        let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
                            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
                            Flags: bflags,
                            NumDescs: 2,
                            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
                            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                                pGeometryDescs: all_geoms[b].as_ptr(),
                            },
                        };
                        let bdesc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                            DestAccelerationStructureData: raw_base + offsets[b],
                            Inputs: inputs,
                            SourceAccelerationStructureData: 0,
                            ScratchAccelerationStructureData: scratch_base + scratch_offs[b],
                        };
                        let pb = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
                            DestBuffer: post_base + (b * 8) as u64,
                            InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
                        };
                        l4.BuildRaytracingAccelerationStructure(
                            &bdesc,
                            do_compact.then_some(std::slice::from_ref(&pb)),
                        );
                    }
                    l4.ResourceBarrier(&[
                        super::uav_barrier_for(&raw_slab),
                        super::uav_barrier_for(&scratch_slab),
                    ]);
                    if timed {
                        list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, q + 1);
                    }
                }
                if do_compact {
                    list.ResourceBarrier(&[super::transition(
                        &post_gpu_buf,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    )]);
                    list.CopyBufferRegion(&post_rb, 0, &post_gpu_buf, 0, (NUM_BLASES * 8) as u64);
                }
                list.ResolveQueryData(
                    &qheap,
                    D3D12_QUERY_TYPE_TIMESTAMP,
                    0,
                    (BUILD_RUNS * 2) as u32,
                    &qbuf,
                    0,
                );
                flush(&list);

                let mut p = std::ptr::null_mut();
                qbuf.Map(0, None, Some(&mut p)).unwrap();
                let ts = std::slice::from_raw_parts(p.cast::<u64>(), BUILD_RUNS * 2);
                let mut b_ms: Vec<f64> = (0..BUILD_RUNS)
                    .map(|i| (ts[i * 2 + 1].saturating_sub(ts[i * 2]) as f64) * 1e3 / freq)
                    .collect();
                qbuf.Unmap(0, None);
                b_ms.sort_by(|a, b| a.total_cmp(b));
                let build_ms = b_ms[BUILD_RUNS / 2];

                if do_compact {
                    post_rb.Map(0, None, Some(&mut p)).unwrap();
                    let sizes = std::slice::from_raw_parts(p.cast::<u64>(), NUM_BLASES).to_vec();
                    post_rb.Unmap(0, None);
                    let mut cmp_total = 0u64;
                    let mut cmp_offs = Vec::with_capacity(NUM_BLASES);
                    for &sz in &sizes {
                        assert!(sz > 0, "compacted size must be > 0");
                        cmp_offs.push(cmp_total);
                        cmp_total += sz.max(256).next_multiple_of(256);
                    }
                    let cmp_slab = mk_buf(
                        cmp_total,
                        D3D12_HEAP_TYPE_DEFAULT,
                        D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
                        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                    );
                    let cmp_base = cmp_slab.GetGPUVirtualAddress();
                    alloc.Reset().unwrap();
                    list.Reset(&alloc, None).unwrap();
                    for pass_i in 0..(4 + BUILD_RUNS) {
                        let timed = pass_i >= 4;
                        let q = ((pass_i.saturating_sub(4)) * 2) as u32;
                        if timed {
                            list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, q);
                        }
                        for b in 0..NUM_BLASES {
                            l4.CopyRaytracingAccelerationStructure(
                                cmp_base + cmp_offs[b],
                                raw_base + offsets[b],
                                D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT,
                            );
                        }
                        l4.ResourceBarrier(&[super::uav_barrier_for(&cmp_slab)]);
                        if timed {
                            list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, q + 1);
                        }
                    }
                    list.ResolveQueryData(
                        &qheap,
                        D3D12_QUERY_TYPE_TIMESTAMP,
                        0,
                        (BUILD_RUNS * 2) as u32,
                        &qbuf,
                        0,
                    );
                    flush(&list);
                    qbuf.Map(0, None, Some(&mut p)).unwrap();
                    let ts = std::slice::from_raw_parts(p.cast::<u64>(), BUILD_RUNS * 2);
                    let mut c_ms: Vec<f64> = (0..BUILD_RUNS)
                        .map(|i| (ts[i * 2 + 1].saturating_sub(ts[i * 2]) as f64) * 1e3 / freq)
                        .collect();
                    qbuf.Unmap(0, None);
                    c_ms.sort_by(|a, b| a.total_cmp(b));
                    let addrs: Vec<u64> = cmp_offs.iter().map(|&o| cmp_base + o).collect();
                    (
                        cmp_slab,
                        addrs,
                        total_raw,
                        cmp_total,
                        build_ms,
                        c_ms[BUILD_RUNS / 2],
                    )
                } else {
                    let addrs: Vec<u64> = offsets.iter().map(|&o| raw_base + o).collect();
                    (raw_slab, addrs, total_raw, total_raw, build_ms, 0.0)
                }
            };

            let interleave_trace = |configs: &[BuiltConfig],
                                    root: &ID3D12RootSignature,
                                    pso: &ID3D12PipelineState,
                                    mode: u32|
             -> Vec<f64> {
                const ROUNDS: usize = 12;
                let n = configs.len();
                assert!(ROUNDS * n * 2 <= 512);
                alloc.Reset().unwrap();
                list.Reset(&alloc, None).unwrap();
                let dispatch = |tlas: &ID3D12Resource| {
                    list.SetComputeRootSignature(root);
                    list.SetPipelineState(pso);
                    let c = [W, H, mode, 0u32];
                    list.SetComputeRoot32BitConstants(0, 4, c.as_ptr().cast(), 0);
                    list.SetComputeRootShaderResourceView(1, tlas.GetGPUVirtualAddress());
                    list.SetComputeRootUnorderedAccessView(2, stats_buf.GetGPUVirtualAddress());
                    list.Dispatch(W.div_ceil(8), H.div_ceil(8), 1);
                };
                // Heavy GPU boost clock lock (~150-200 ms of continuous RT work before query 0).
                for _ in 0..8 {
                    for cfg in configs {
                        dispatch(&cfg.tlas);
                        list.ResourceBarrier(&[super::uav_barrier_for(&stats_buf)]);
                    }
                }
                for r in 0..ROUNDS {
                    for j in 0..n {
                        let idx = if r % 2 == 0 { j } else { n - 1 - j };
                        let q = ((r * n + j) * 2) as u32;
                        list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, q);
                        dispatch(&configs[idx].tlas);
                        list.ResourceBarrier(&[super::uav_barrier_for(&stats_buf)]);
                        list.EndQuery(&qheap, D3D12_QUERY_TYPE_TIMESTAMP, q + 1);
                    }
                }
                list.ResolveQueryData(
                    &qheap,
                    D3D12_QUERY_TYPE_TIMESTAMP,
                    0,
                    (ROUNDS * n * 2) as u32,
                    &qbuf,
                    0,
                );
                flush(&list);

                let mut p = std::ptr::null_mut();
                qbuf.Map(0, None, Some(&mut p)).unwrap();
                let ts = std::slice::from_raw_parts(p.cast::<u64>(), ROUNDS * n * 2);
                let mut samples: Vec<Vec<f64>> = vec![Vec::with_capacity(ROUNDS); n];
                for r in 0..ROUNDS {
                    for j in 0..n {
                        let idx = if r % 2 == 0 { j } else { n - 1 - j };
                        let q = (r * n + j) * 2;
                        let ms = (ts[q + 1].saturating_sub(ts[q]) as f64) * 1e3 / freq;
                        samples[idx].push(ms);
                    }
                }
                qbuf.Unmap(0, None);
                samples
                    .into_iter()
                    .map(|mut s| {
                        s.sort_by(|a, b| a.total_cmp(b));
                        s[s.len() / 2]
                    })
                    .collect()
            };

            if check_hits {
                // Compare every closest hit, including both barycentric bit patterns.
                // Early-exit shadows can legally return a different occluder.
                const WIDTH: u32 = 512;
                const HEIGHT: u32 = 288;
                const RAYS: usize = (WIDTH * HEIGHT) as usize;
                const BYTES: u64 = (RAYS * size_of::<[u32; 6]>()) as u64;
                for compact in [false, true] {
                    let mut reference = Vec::new();
                    for fast in [false, true] {
                        let raw = if compact { super::ALLOW_COMPACTION } else { 0 };
                        let flags = super::effective_blas_flags(false, raw, fast);
                        let (_blas, addrs, ..) = build_blas_set(
                            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(flags as i32),
                            compact,
                            D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
                            D3D12_RAYTRACING_GEOMETRY_FLAG_NONE,
                        );
                        let instances = make_instances(&addrs);
                        let (tlas, ..) = build_tlas(
                            &instances,
                            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
                        );
                        for mode in [0, 1] {
                            let output = mk_buf(
                                BYTES,
                                D3D12_HEAP_TYPE_DEFAULT,
                                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                            );
                            let readback = mk_buf(
                                BYTES,
                                D3D12_HEAP_TYPE_READBACK,
                                D3D12_RESOURCE_STATE_COPY_DEST,
                                D3D12_RESOURCE_FLAG_NONE,
                            );
                            alloc.Reset().unwrap();
                            list.Reset(&alloc, None).unwrap();
                            list.SetComputeRootSignature(&rt_std);
                            list.SetPipelineState(&pso_std);
                            let c = [WIDTH, HEIGHT, mode, 0];
                            list.SetComputeRoot32BitConstants(0, 4, c.as_ptr().cast(), 0);
                            list.SetComputeRootShaderResourceView(1, tlas.GetGPUVirtualAddress());
                            list.SetComputeRootUnorderedAccessView(
                                2,
                                output.GetGPUVirtualAddress(),
                            );
                            list.Dispatch(WIDTH / 8, HEIGHT / 8, 1);
                            list.ResourceBarrier(&[super::transition(
                                &output,
                                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                                D3D12_RESOURCE_STATE_COPY_SOURCE,
                            )]);
                            list.CopyBufferRegion(&readback, 0, &output, 0, BYTES);
                            flush(&list);
                            let mut p = std::ptr::null_mut();
                            readback.Map(0, None, Some(&mut p)).unwrap();
                            let hits = std::slice::from_raw_parts(p.cast::<[u32; 6]>(), RAYS);
                            assert!(hits.iter().any(|h| h[0] != u32::MAX));
                            if fast {
                                for (i, hit) in hits.iter().enumerate() {
                                    assert_eq!(
                                        *hit,
                                        reference[mode as usize * RAYS + i],
                                        "compact={compact} mode={mode} ray={i}"
                                    );
                                }
                            } else {
                                reference.extend_from_slice(hits);
                            }
                            readback.Unmap(0, None);
                        }
                    }
                }
                return;
            }

            // --- Part 1: Static BLAS flags + post-build compaction (DVFS-locked interleaved) ---
            let blas_specs: [(
                &str,
                D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS,
                bool,
            ); 6] = [
                (
                    "NONE (AMD baseline)",
                    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_NONE,
                    false,
                ),
                (
                    "PREFER_FAST_BUILD",
                    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD,
                    false,
                ),
                (
                    "PREFER_FAST_TRACE",
                    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
                    false,
                ),
                (
                    "ALLOW_COMPACTION + COMPACT",
                    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION,
                    true,
                ),
                (
                    "FAST_BUILD | COMPACT",
                    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD
                        | D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION,
                    true,
                ),
                (
                    "FAST_TRACE | COMPACT",
                    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE
                        | D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION,
                    true,
                ),
            ];
            let mut part1_configs = Vec::new();
            let mut baseline_div_hits: Option<u32> = None;
            let mut compacted_addrs_for_tlas: Option<(ID3D12Resource, Vec<u64>)> = None;
            for (label, bflags, do_compact) in blas_specs {
                let (blas_slab, addrs, raw_bytes, final_bytes, build_ms, compact_ms) =
                    build_blas_set(
                        bflags,
                        do_compact,
                        D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
                        D3D12_RAYTRACING_GEOMETRY_FLAG_NONE,
                    );
                let inst_buf = make_instances(&addrs);
                let (tlas, tlas_us, _) = build_tlas(
                    &inst_buf,
                    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
                );
                // Verify exact hit-count parity against baseline.
                let (_, div_st) = trace_1440p(&tlas, &rt_std, &pso_std, 1);
                if let Some(base_hits) = baseline_div_hits {
                    let diff = (div_st[0] as i64 - base_hits as i64).abs();
                    assert!(
                        diff <= (base_hits as i64 / 200).max(16),
                        "hit parity mismatch for {label}: got {} vs baseline {}",
                        div_st[0],
                        base_hits
                    );
                } else {
                    baseline_div_hits = Some(div_st[0]);
                }
                if label == "FAST_TRACE | COMPACT" {
                    compacted_addrs_for_tlas = Some((blas_slab.clone(), addrs));
                }
                part1_configs.push(BuiltConfig {
                    label,
                    raw_bytes,
                    final_bytes,
                    build_ms,
                    compact_ms,
                    _blas_slab: blas_slab,
                    _inst_buf: inst_buf,
                    tlas,
                    tlas_us,
                });
            }
            let p1_coh = interleave_trace(&part1_configs, &rt_std, &pso_std, 0);
            let p1_div = interleave_trace(&part1_configs, &rt_std, &pso_std, 1);
            let p1_shd = interleave_trace(&part1_configs, &rt_shd, &pso_shd, 2);
            eprintln!(
                "\n--- PART 1 (DVFS-LOCKED INTERLEAVED): Static BLAS Flags & Compaction (128 BLASes x 8K tris = 1.024M tris, 2048 inst, 1440p) ---"
            );
            eprintln!(
                "{:<28} | {:>10} | {:>10} | {:>6} | {:>7} | {:>6} | {:>7} | {:>7} | {:>7}",
                "BLAS Config",
                "Raw Bytes",
                "Cmp Bytes",
                "Save%",
                "Bld ms",
                "Cmp ms",
                "Coh ms",
                "Div ms",
                "Shd ms"
            );
            for (i, cfg) in part1_configs.iter().enumerate() {
                let save_pct = (1.0 - (cfg.final_bytes as f64 / cfg.raw_bytes as f64)) * 100.0;
                eprintln!(
                    "{:<28} | {:>10} | {:>10} | {:>5.1}% | {:>7.2} | {:>6.2} | {:>7.3} | {:>7.3} | {:>7.3}",
                    cfg.label,
                    cfg.raw_bytes,
                    cfg.final_bytes,
                    save_pct,
                    cfg.build_ms,
                    cfg.compact_ms,
                    p1_coh[i],
                    p1_div[i],
                    p1_shd[i]
                );
            }
            drop(part1_configs);

            // --- Part 2: Per-Frame TLAS Flags (DVFS-locked interleaved) + SKIP_PROCEDURAL ---
            if let Some((blas_slab, blas_addrs)) = compacted_addrs_for_tlas {
                let inst_buf = make_instances(&blas_addrs);
                let mut tlas_configs = Vec::new();
                for (label, tflags) in [
                    (
                        "PREFER_FAST_BUILD (curr)",
                        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD,
                    ),
                    (
                        "NONE",
                        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_NONE,
                    ),
                    (
                        "PREFER_FAST_TRACE",
                        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
                    ),
                ] {
                    let (tlas, tlas_us, tlas_bytes) = build_tlas(&inst_buf, tflags);
                    tlas_configs.push(BuiltConfig {
                        label,
                        raw_bytes: tlas_bytes,
                        final_bytes: tlas_bytes,
                        build_ms: 0.0,
                        compact_ms: 0.0,
                        _blas_slab: blas_slab.clone(),
                        _inst_buf: inst_buf.clone(),
                        tlas,
                        tlas_us,
                    });
                }
                let t_coh = interleave_trace(&tlas_configs, &rt_std, &pso_std, 0);
                let t_div = interleave_trace(&tlas_configs, &rt_std, &pso_std, 1);
                let t_shd = interleave_trace(&tlas_configs, &rt_shd, &pso_shd, 2);
                let t_noskip = interleave_trace(&tlas_configs, &rt_noskip, &pso_noskip, 1);
                eprintln!(
                    "\n--- PART 2 (DVFS-LOCKED INTERLEAVED): Per-Frame TLAS Flags (2048 inst, 1440p) ---"
                );
                eprintln!(
                    "{:<26} | {:>8} | {:>7} | {:>7} | {:>7} | {:>7} | {:>10}",
                    "TLAS Config", "Build us", "Size KB", "Coh ms", "Div ms", "Shd ms", "NoSkip ms"
                );
                for (i, cfg) in tlas_configs.iter().enumerate() {
                    eprintln!(
                        "{:<26} | {:>8.1} | {:>7.1} | {:>7.3} | {:>7.3} | {:>7.3} | {:>10.3}",
                        cfg.label,
                        cfg.tlas_us,
                        cfg.raw_bytes as f64 / 1024.0,
                        t_coh[i],
                        t_div[i],
                        t_shd[i],
                        t_noskip[i],
                    );
                }
                drop(tlas_configs);
            }

            // --- Part 3: Geometry OPAQUE vs NO_DUPLICATE_ANYHIT vs Missing OPAQUE (DVFS-locked interleaved) ---
            let mut p3_configs = Vec::new();
            let mut p3_cands = Vec::new();
            for (label, g0_f, g1_f) in [
                (
                    "87% OPAQUE / 13% NON_OPAQUE",
                    D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
                    D3D12_RAYTRACING_GEOMETRY_FLAG_NONE,
                ),
                (
                    "87% OPAQUE|NO_DUP / 13% NON_OPAQUE",
                    D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE
                        | D3D12_RAYTRACING_GEOMETRY_FLAG_NO_DUPLICATE_ANYHIT_INVOCATION,
                    D3D12_RAYTRACING_GEOMETRY_FLAG_NONE,
                ),
                (
                    "0% OPAQUE (missing OPAQUE penalty)",
                    D3D12_RAYTRACING_GEOMETRY_FLAG_NONE,
                    D3D12_RAYTRACING_GEOMETRY_FLAG_NONE,
                ),
            ] {
                let (blas_slab, addrs, raw_bytes, final_bytes, build_ms, compact_ms) =
                    build_blas_set(
                        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
                        false,
                        g0_f,
                        g1_f,
                    );
                let inst_buf = make_instances(&addrs);
                let (tlas, tlas_us, _) = build_tlas(
                    &inst_buf,
                    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
                );
                let (_, div_st) = trace_1440p(&tlas, &rt_std, &pso_std, 1);
                let (_, shd_st) = trace_1440p(&tlas, &rt_shd, &pso_shd, 2);
                p3_cands.push((div_st[1], shd_st[1]));
                p3_configs.push(BuiltConfig {
                    label,
                    raw_bytes,
                    final_bytes,
                    build_ms,
                    compact_ms,
                    _blas_slab: blas_slab,
                    _inst_buf: inst_buf,
                    tlas,
                    tlas_us,
                });
            }
            let p3_div = interleave_trace(&p3_configs, &rt_std, &pso_std, 1);
            let p3_shd = interleave_trace(&p3_configs, &rt_shd, &pso_shd, 2);
            eprintln!(
                "\n--- PART 3 (DVFS-LOCKED INTERLEAVED): Geometry OPAQUE Flag Impact (1440p) ---"
            );
            for (i, cfg) in p3_configs.iter().enumerate() {
                eprintln!(
                    "  {:<36} | Div={:>7.3} ms (cands={:>9}) | Shd={:>7.3} ms (cands={:>9})",
                    cfg.label, p3_div[i], p3_cands[i].0, p3_shd[i], p3_cands[i].1
                );
            }
            drop(p3_configs);

            // --- Part 4: LiveSlab (2 MiB bump-suballocated VRAM slab) vs per-rebuild CreateCommittedResource ---
            // Simulates 300 frames of Live BLAS hash-table rebuilds (4096-slot table = 80 KiB/frame).
            const LIVE_FRAMES: usize = 300;
            const LIVE_SLICE: u64 = 80 * 1024;
            let payload = vec![0x5Au8; LIVE_SLICE as usize];
            let try_gpu_upload = |bytes: u64| -> ID3D12Resource {
                let d = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: bytes.max(256).next_multiple_of(256),
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    Flags: D3D12_RESOURCE_FLAG_NONE,
                    ..Default::default()
                };
                let mut r: Option<ID3D12Resource> = None;
                if dev
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES {
                            Type: D3D12_HEAP_TYPE_GPU_UPLOAD,
                            ..Default::default()
                        },
                        D3D12_HEAP_FLAG_NONE,
                        &d,
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut r,
                    )
                    .is_ok()
                {
                    r.unwrap()
                } else {
                    mk_buf(
                        bytes,
                        D3D12_HEAP_TYPE_UPLOAD,
                        D3D12_RESOURCE_STATE_GENERIC_READ,
                        D3D12_RESOURCE_FLAG_NONE,
                    )
                }
            };
            // Warm up allocator
            let _ = try_gpu_upload(super::LIVE_SLAB_BYTES);

            let t_old = std::time::Instant::now();
            for _ in 0..LIVE_FRAMES {
                let res = try_gpu_upload(LIVE_SLICE);
                let mut p = std::ptr::null_mut();
                res.Map(0, None, Some(&mut p)).unwrap();
                std::ptr::copy_nonoverlapping(
                    payload.as_ptr(),
                    p.cast::<u8>(),
                    LIVE_SLICE as usize,
                );
                res.Unmap(0, None);
                std::hint::black_box(res.GetGPUVirtualAddress());
            }
            let old_live_ms = t_old.elapsed().as_secs_f64() * 1e3;

            let t_new = std::time::Instant::now();
            let mut slab_allocs = 0usize;
            let mut cur_slab: Option<(ID3D12Resource, *mut u8, u64, u64)> = None;
            for _ in 0..LIVE_FRAMES {
                let aligned = LIVE_SLICE.next_multiple_of(256);
                let need_new = cur_slab
                    .as_ref()
                    .is_none_or(|(_, _, _, cursor)| *cursor + aligned > super::LIVE_SLAB_BYTES);
                if need_new {
                    let res = try_gpu_upload(super::LIVE_SLAB_BYTES);
                    let mut p = std::ptr::null_mut();
                    res.Map(0, None, Some(&mut p)).unwrap();
                    let gpu = res.GetGPUVirtualAddress();
                    cur_slab = Some((res, p.cast::<u8>(), gpu, 0));
                    slab_allocs += 1;
                }
                let (_, base_ptr, base_gpu, cursor) = cur_slab.as_mut().unwrap();
                let off = *cursor;
                *cursor += aligned;
                std::ptr::copy_nonoverlapping(
                    payload.as_ptr(),
                    base_ptr.add(off as usize),
                    LIVE_SLICE as usize,
                );
                std::hint::black_box(*base_gpu + off);
            }
            drop(cur_slab);
            let new_live_ms = t_new.elapsed().as_secs_f64() * 1e3;
            eprintln!(
                "\n--- PART 4: LiveSlab (2 MiB VRAM Suballocator) vs Per-Rebuild CreateCommittedResource ({LIVE_FRAMES} frames x 80 KiB) ---"
            );
            eprintln!(
                "  Per-rebuild CreateCommittedResource ({LIVE_FRAMES} WDDM allocs): {:>7.2} ms ({:.1} us/frame)",
                old_live_ms,
                old_live_ms * 1e3 / LIVE_FRAMES as f64
            );
            eprintln!(
                "  LiveSlab 2 MiB bump-suballocator ({slab_allocs:>3} WDDM allocs): {:>7.2} ms ({:.1} us/frame) | speedup={:.2}x",
                new_live_ms,
                new_live_ms * 1e3 / LIVE_FRAMES as f64,
                old_live_ms / new_live_ms.max(1e-6)
            );
        }
    }
}

#[cfg(test)]
mod static_piece_reuse_tests {
    use super::{
        ALLOW_COMPACTION, ALLOW_UPDATE, BLAS_CACHE_N, CachedBlas, Content, ContentPlan,
        ContentSeal, CopyAccess, Job, JobContent, Lease, N_FAST_SEALED, PERFORM_UPDATE,
        PREFER_FAST_TRACE, Range, StaticGeomSig, StaticPieceSig, Structure, Versions,
        can_skip_standing_static, finalize_static_sig,
    };
    use crate::pieces::{self, test_support::TestPiecesScope};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, IDXGIFactory4};

    fn test_job(dest: u64) -> Job {
        Job {
            dest,
            repeated_dest: false,
            top: false,
            flags: 0,
            count: 1,
            geometries: vec![D3D12_RAYTRACING_GEOMETRY_DESC::default()],
            decodes: Vec::new(),
            packed: Vec::new(),
            kept: None,
            positions: Vec::new(),
            transforms: Vec::new(),
            instances: None,
            array: None,
            info: Default::default(),
            placement: super::Placement::Slab,
            scratch: None,
            posts: Vec::new(),
            geom_sig: 0,
            inputs: (0, 0),
            content: None,
            deferred_key: false,
            static_sig: None,
            alias: None,
            #[cfg(feature = "diagnostics")]
            described: Vec::new(),
            #[cfg(feature = "diagnostics")]
            sources: Vec::new(),
        }
    }

    #[test]
    fn repeated_destinations_follow_only_surviving_jobs() {
        for count in [0, 1, 2, 15, 16, 17, 64, 4096] {
            let mut seen = super::DestBatch::new(count);
            let mut jobs: Vec<Job> = Vec::new();
            for i in 0..count {
                let period = if count <= 17 { 5 } else { 23 };
                let dest = 0x10000 + ((i * 13) % period) as u64 * 256;
                let prior = jobs.iter().any(|j| j.dest == dest);
                assert_eq!(seen.contains(dest), prior);
                // Reject a job after the read-only lookup, before accepting it.
                if i % 11 == 2 {
                    continue;
                }
                let mut j = test_job(dest);
                j.repeated_dest = seen.repeat(dest);
                assert_eq!(j.repeated_dest, prior);
                jobs.push(j);
            }
            // Drop early writers in two stages as the sizing and scratch
            // paths do, including a change from indexed to inline storage.
            for keep in [32, 12] {
                jobs.drain(..jobs.len().saturating_sub(keep));
                super::DestBatch::refresh(&mut jobs);
                for (i, j) in jobs.iter().enumerate() {
                    let prior = jobs[..i].iter().any(|prev| prev.dest == j.dest);
                    assert_eq!(j.repeated_dest, prior);
                }
            }
        }
    }

    // Only the duplicate lookups, with Job's real stride. Keep builds, sizing
    // and GPU work out of the timings. The update case assumes unchanged flags.
    #[test]
    #[ignore = "CPU microbenchmark, run in release with --nocapture"]
    fn benchmark_rt_batch_destinations() {
        use std::hint::black_box;

        fn old(jobs: &mut [Job]) -> [usize; 3] {
            let mut hits = [0; 3];
            for (i, j) in jobs.iter().enumerate() {
                hits[0] += jobs[..i].iter().any(|e| e.dest == j.dest) as usize;
            }
            for (i, j) in jobs.iter().enumerate() {
                if j.flags & PERFORM_UPDATE != 0 {
                    hits[1] += jobs[..i].iter().any(|e| e.dest == j.dest) as usize;
                }
            }
            let mut seen = crate::host::FastSet::default();
            for j in jobs {
                hits[2] += !seen.insert(j.dest) as usize;
            }
            hits
        }

        fn indexed(jobs: &mut [Job]) -> [usize; 3] {
            super::DestBatch::refresh(jobs);
            let mut hits = [0; 3];
            for j in jobs.iter() {
                hits[0] += j.repeated_dest as usize;
                if j.flags & PERFORM_UPDATE != 0 {
                    hits[1] += j.repeated_dest as usize;
                }
            }
            for j in jobs {
                hits[2] += j.repeated_dest as usize;
            }
            hits
        }

        for n in [1, 8, 16, 17, 64, 256, 1024, 4096] {
            for (flags, mixed) in [(0, false), (PERFORM_UPDATE, false), (PERFORM_UPDATE, true)] {
                let mut jobs: Vec<_> = (0..n)
                    .map(|i| {
                        let slot = if mixed && i % 4 == 3 { i - 1 } else { i };
                        let mut j = test_job(0x10000 + slot as u64 * 256);
                        j.flags = flags;
                        j
                    })
                    .collect();
                assert_eq!(old(&mut jobs), indexed(&mut jobs));
                let reps = (500_000usize / (n * n)).clamp(2, 10_000);
                let mut samples = [[0; 11]; 2];
                for round in 0..11 {
                    for k in [round % 2, 1 - round % 2] {
                        let run = if k == 0 { old } else { indexed };
                        let start = std::time::Instant::now();
                        for _ in 0..reps {
                            black_box(run(black_box(&mut jobs)));
                        }
                        samples[k][round] = start.elapsed().as_nanos() / reps as u128;
                    }
                }
                samples.iter_mut().for_each(|s| s.sort_unstable());
                eprintln!(
                    "destinations n={n} flags={flags} mixed={mixed} old_ns={} indexed_ns={}",
                    samples[0][5], samples[1][5]
                );
            }
        }
    }

    fn warp_device_and_buffer() -> Option<(ID3D12Device, ID3D12Resource)> {
        // SAFETY: enumerates WARP software adapter and creates a 4 KiB buffer for unit testing.
        unsafe {
            let factory: IDXGIFactory4 =
                CreateDXGIFactory2(windows::Win32::Graphics::Dxgi::DXGI_CREATE_FACTORY_FLAGS(0))
                    .ok()?;
            let warp = factory
                .EnumWarpAdapter::<windows::Win32::Graphics::Dxgi::IDXGIAdapter>()
                .ok()?;
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&warp, D3D_FEATURE_LEVEL_11_0, &mut device).ok()?;
            let device = device?;
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: 4096,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut buf: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut buf,
                )
                .ok()?;
            Some((device, buf?))
        }
    }

    fn sample_geom_sig(
        vb_tok: Option<pieces::PieceToken>,
        ib_tok: Option<pieces::PieceToken>,
        transform: Option<[u32; 12]>,
    ) -> StaticGeomSig {
        StaticGeomSig {
            geom_flags: 1,
            vertex_format: 6,
            vertex_count: 64,
            vertex_stride: 12,
            vb_token: vb_tok,
            index_format: 57,
            index_count: 192,
            swap: false,
            ib_bytes: 0,
            ib_token: ib_tok,
            transform,
        }
    }

    #[test]
    fn content_plan_digest_is_equivalent_across_placed_piece_vertex_copy_and_raw_memory() {
        let mut scope = TestPiecesScope::new();
        let vb_bytes: Vec<u8> = (0..768u32).map(|i| ((i * 37 + 5) & 0xFF) as u8).collect();
        let ib_bytes: Vec<u8> = (0..384u32).map(|i| ((i * 91 + 13) & 0xFF) as u8).collect();
        let meta = vec![1u8, 2, 3, 4, 5, 6, 7, 8];

        let vb_placed = scope.add_placed(0xE001, vb_bytes.as_ptr() as usize, vb_bytes.len());
        let ib_placed = scope.add_placed(0xE002, ib_bytes.as_ptr() as usize, ib_bytes.len());
        let vb_vcopy = scope.add_vertex_copy(0xE003, vb_bytes.as_ptr() as usize, vb_bytes.len());

        let mut plan_placed = ContentPlan {
            meta: meta.clone(),
            reads: vec![
                (vb_placed, vb_bytes.len() as u64),
                (ib_placed, ib_bytes.len() as u64),
            ],
            tokens: None,
            recorded_piece_ids: Box::new([]),
        };
        let (key_placed, watch_placed) = plan_placed.initial_digest().expect("placed digest");
        assert!(
            plan_placed.tokens.is_some(),
            "100% Placed plan must record PieceTokens"
        );
        assert!(plan_placed.can_fast_seal());
        assert_eq!(
            watch_placed,
            vec![
                (vb_bytes.as_ptr() as u64, vb_bytes.len() as u64),
                (ib_bytes.as_ptr() as u64, ib_bytes.len() as u64),
            ]
        );

        // Fallback `digest()` on the same plan yields the exact same 128-bit key.
        let (key_rehash, _) = plan_placed.digest().expect("fallback digest");
        assert_eq!(key_placed, key_rehash);

        // Hybrid `VertexCopy` + `Placed` yields the exact same key, with `tokens == None`.
        let mut plan_vcopy = ContentPlan {
            meta: meta.clone(),
            reads: vec![
                (vb_vcopy, vb_bytes.len() as u64),
                (ib_placed, ib_bytes.len() as u64),
            ],
            tokens: None,
            recorded_piece_ids: Box::new([]),
        };
        let (key_vcopy, _) = plan_vcopy.initial_digest().expect("vertex copy digest");
        assert_eq!(key_vcopy, key_placed);
        assert!(
            plan_vcopy.tokens.is_none(),
            "VertexCopy must never enable O(1) PieceToken seal"
        );
        assert!(!plan_vcopy.can_fast_seal());

        // Plain non-piece memory yields the exact same key, with `tokens == None`.
        let mut plan_raw = ContentPlan {
            meta,
            reads: vec![
                (vb_bytes.as_ptr() as u64, vb_bytes.len() as u64),
                (ib_bytes.as_ptr() as u64, ib_bytes.len() as u64),
            ],
            tokens: None,
            recorded_piece_ids: Box::new([]),
        };
        let (key_raw, _) = plan_raw.initial_digest().expect("raw memory digest");
        assert_eq!(key_raw, key_placed);
        assert!(plan_raw.tokens.is_none());
    }

    #[test]
    fn content_seal_o1_fast_path_and_mid_flight_release_or_mutation_fallbacks() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc,
            VirtualFree, VirtualProtect,
        };

        let mut scope = TestPiecesScope::new();
        let page_len = 8192usize;
        // SAFETY: test-owned VirtualAlloc region freed before return.
        let mem = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                page_len,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        }
        .cast::<u8>();
        assert!(!mem.is_null());
        // SAFETY: `mem` is valid and writable for `page_len` bytes.
        let bytes = unsafe { std::slice::from_raw_parts_mut(mem, page_len) };
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = ((i * 53 + 9) & 0xFF) as u8;
        }

        // 1. O(1) fast seal: even with backing memory protected `PAGE_NOACCESS` after `initial_digest`,
        //    `ContentSeal::drop` validates via `PieceToken`s without reading memory!
        let vb_piece = scope.add_placed(0xF001, mem as usize, 4096);
        let ib_piece = scope.add_placed(0xF002, mem as usize + 4096, 2048);
        let mut plan_fast = ContentPlan {
            meta: vec![0xAA, 0xBB, 0xCC, 0xDD],
            reads: vec![(vb_piece, 4096), (ib_piece, 2048)],
            tokens: None,
            recorded_piece_ids: Box::new([]),
        };
        let (key_fast, _) = plan_fast.initial_digest().unwrap();
        let content_fast = Arc::new(Content::new(key_fast));

        let mut old_prot = 0u32;
        // SAFETY: `mem` is our `VirtualAlloc` allocation of `page_len` bytes.
        assert_ne!(
            unsafe { VirtualProtect(mem.cast(), page_len, PAGE_NOACCESS, &mut old_prot) },
            0
        );
        let fast_before = BLAS_CACHE_N[N_FAST_SEALED].load(Ordering::Relaxed);
        drop(ContentSeal(vec![JobContent {
            content: content_fast.clone(),
            plan: plan_fast,
        }]));
        assert!(
            content_fast.sealed(),
            "O(1) PieceToken seal must succeed without re-reading memory"
        );
        assert!(BLAS_CACHE_N[N_FAST_SEALED].load(Ordering::Relaxed) > fast_before);

        // Restore `PAGE_READWRITE` for fallback tests.
        // SAFETY: `mem` is our `VirtualAlloc` allocation.
        assert_ne!(
            unsafe { VirtualProtect(mem.cast(), page_len, PAGE_READWRITE, &mut old_prot) },
            0
        );

        // 2. Mid-flight piece release invalidates `PieceToken`s; fallback `plan.digest()` rejects and spoils.
        let mut plan_released = ContentPlan {
            meta: vec![0xAA, 0xBB, 0xCC, 0xDD],
            reads: vec![(vb_piece, 4096), (ib_piece, 2048)],
            tokens: None,
            recorded_piece_ids: Box::new([]),
        };
        let (key_rel, _) = plan_released.initial_digest().unwrap();
        let content_rel = Arc::new(Content::new(key_rel));
        assert!(plan_released.can_fast_seal());
        pieces::ended(0xF002, mem as usize + 4096);
        assert!(!plan_released.can_fast_seal());
        drop(ContentSeal(vec![JobContent {
            content: content_rel.clone(),
            plan: plan_released,
        }]));
        assert!(
            !content_rel.sealed(),
            "mid-flight piece release must spoil ContentSeal"
        );

        // 3. Mid-flight same-slot ABA piece recreation with identical bytes MUST still spoil!
        let aba_addr = scope.add_placed(0xF003, mem as usize, 2048);
        let mut plan_aba = ContentPlan {
            meta: vec![1, 2, 3, 4],
            reads: vec![(aba_addr, 2048)],
            tokens: None,
            recorded_piece_ids: Box::new([]),
        };
        let (key_aba, _) = plan_aba.initial_digest().unwrap();
        let content_aba = Arc::new(Content::new(key_aba));
        let slot_off = aba_addr - (aba_addr & !(pieces::LARGE - 1));
        pieces::unmade(aba_addr);
        // Recreate a brand-new placed piece at the exact same slot & offset over the exact same bytes.
        let recreated = scope.add_placed_at_offset(0, slot_off, 0xF004, mem as usize, 2048);
        assert_eq!(recreated, aba_addr);
        assert!(!plan_aba.can_fast_seal());
        drop(ContentSeal(vec![JobContent {
            content: content_aba.clone(),
            plan: plan_aba,
        }]));
        assert!(
            !content_aba.sealed(),
            "same-slot ABA piece recreation mid-flight must spoil"
        );

        // 4. Non-PieceToken raw memory fallback seals when unchanged and spoils when mutated.
        let mut raw_buf = vec![0x5Au8; 1024];
        let mut plan_raw_ok = ContentPlan {
            meta: vec![9, 9, 9, 9],
            reads: vec![(raw_buf.as_ptr() as u64, raw_buf.len() as u64)],
            tokens: None,
            recorded_piece_ids: Box::new([]),
        };
        let (key_raw_ok, _) = plan_raw_ok.initial_digest().unwrap();
        let content_raw_ok = Arc::new(Content::new(key_raw_ok));
        drop(ContentSeal(vec![JobContent {
            content: content_raw_ok.clone(),
            plan: plan_raw_ok,
        }]));
        assert!(content_raw_ok.sealed());

        let mut plan_raw_mut = ContentPlan {
            meta: vec![9, 9, 9, 9],
            reads: vec![(raw_buf.as_ptr() as u64, raw_buf.len() as u64)],
            tokens: None,
            recorded_piece_ids: Box::new([]),
        };
        let (key_raw_mut, _) = plan_raw_mut.initial_digest().unwrap();
        let content_raw_mut = Arc::new(Content::new(key_raw_mut));
        raw_buf[511] ^= 0x01;
        drop(ContentSeal(vec![JobContent {
            content: content_raw_mut.clone(),
            plan: plan_raw_mut,
        }]));
        assert!(
            !content_raw_mut.sealed(),
            "1-bit mutation before fence must spoil fallback ContentSeal"
        );

        // SAFETY: frees the test's `VirtualAlloc` region.
        unsafe {
            VirtualFree(mem.cast(), 0, MEM_RELEASE);
        }
    }

    #[test]
    fn static_piece_sig_detects_every_field_change_and_finalize_gates_invariants() {
        let mut scope = TestPiecesScope::new();
        let vb = vec![1u8; 1024];
        let ib = vec![2u8; 512];
        let vb_addr = scope.add_placed(0x9101, vb.as_ptr() as usize, vb.len());
        let ib_addr = scope.add_placed(0x9102, ib.as_ptr() as usize, ib.len());

        let vb_tok = pieces::immutable_token(vb_addr, 768).unwrap();
        let ib_tok = pieces::immutable_token(ib_addr, 384).unwrap();
        let xform = [
            0x3F80_0000u32,
            0,
            0,
            0x4120_0000,
            0,
            0x3F80_0000,
            0,
            0x40A0_0000,
            0,
            0,
            0x3F80_0000,
            0,
        ];

        let base_geom = sample_geom_sig(Some(vb_tok), Some(ib_tok), Some(xform));
        let sig_a = StaticPieceSig::new(PREFER_FAST_TRACE, vec![base_geom.clone()]).unwrap();
        let sig_b = StaticPieceSig::new(PREFER_FAST_TRACE, vec![base_geom.clone()]).unwrap();
        assert_eq!(sig_a, sig_b);
        assert!(sig_a.tokens_still_valid());

        // Any build flag, geometry flag, format, count, stride, swap, ib_bytes, or 1-bit transform change mismatches.
        assert_ne!(
            sig_a,
            StaticPieceSig::new(
                PREFER_FAST_TRACE | ALLOW_COMPACTION,
                vec![base_geom.clone()]
            )
            .unwrap()
        );
        let mut g_flag = base_geom.clone();
        g_flag.geom_flags ^= 1;
        assert_ne!(
            sig_a,
            StaticPieceSig::new(PREFER_FAST_TRACE, vec![g_flag]).unwrap()
        );

        let mut g_stride = base_geom.clone();
        g_stride.vertex_stride = 16;
        assert_ne!(
            sig_a,
            StaticPieceSig::new(PREFER_FAST_TRACE, vec![g_stride]).unwrap()
        );

        let mut g_swap = base_geom.clone();
        g_swap.swap = true;
        assert_ne!(
            sig_a,
            StaticPieceSig::new(PREFER_FAST_TRACE, vec![g_swap]).unwrap()
        );

        let mut xform_mut = xform;
        xform_mut[11] ^= 1;
        let g_xform = sample_geom_sig(Some(vb_tok), Some(ib_tok), Some(xform_mut));
        assert_ne!(
            sig_a,
            StaticPieceSig::new(PREFER_FAST_TRACE, vec![g_xform]).unwrap()
        );
        let g_no_xform = sample_geom_sig(Some(vb_tok), Some(ib_tok), None);
        assert_ne!(
            sig_a,
            StaticPieceSig::new(PREFER_FAST_TRACE, vec![g_no_xform]).unwrap()
        );

        // `finalize_static_sig` rejects disabled switch, TLAS, non-empty `posts`, `ALLOW_UPDATE`, `PERFORM_UPDATE`.
        let mk_job = |top: bool, flags: u32, posts: Vec<u64>| Job {
            top,
            flags,
            posts,
            static_sig: Some(Arc::new(sig_a.clone())),
            ..test_job(0x5000)
        };

        let mut ok_job = mk_job(false, PREFER_FAST_TRACE | ALLOW_COMPACTION, Vec::new());
        finalize_static_sig(&mut ok_job, true);
        assert_eq!(
            ok_job.static_sig.as_ref().unwrap().build_flags,
            PREFER_FAST_TRACE | ALLOW_COMPACTION
        );

        let mut off_job = mk_job(false, PREFER_FAST_TRACE, Vec::new());
        finalize_static_sig(&mut off_job, false);
        assert!(off_job.static_sig.is_none());

        let mut posts_job = mk_job(false, PREFER_FAST_TRACE | ALLOW_COMPACTION, vec![0x9000]);
        finalize_static_sig(&mut posts_job, true);
        assert!(
            posts_job.static_sig.is_none(),
            "non-empty posts must never skip built()"
        );

        let mut upd_job = mk_job(false, ALLOW_UPDATE, Vec::new());
        finalize_static_sig(&mut upd_job, true);
        assert!(upd_job.static_sig.is_none());

        let mut refit_job = mk_job(false, PERFORM_UPDATE, Vec::new());
        finalize_static_sig(&mut refit_job, true);
        assert!(refit_job.static_sig.is_none());

        let mut top_job = mk_job(true, PREFER_FAST_TRACE, Vec::new());
        finalize_static_sig(&mut top_job, true);
        assert!(top_job.static_sig.is_none());

        // `gpu_written` immediately invalidates `sig_a.tokens_still_valid()`.
        pieces::gpu_written(ib_addr, 16);
        assert!(!sig_a.tokens_still_valid());
    }

    #[test]
    fn fresh_static_copies_share_only_live_matching_piece_generations() {
        let mut scope = TestPiecesScope::new();
        let vb = [0u8; 768];
        let ib = [0u8; 384];
        let v = scope.add_placed(0x9401, vb.as_ptr() as usize, vb.len());
        let i = scope.add_placed(0x9402, ib.as_ptr() as usize, ib.len());
        let geometry = sample_geom_sig(
            pieces::immutable_token(v, 768),
            pieces::immutable_token(i, 384),
            None,
        );
        let signature = |g| Arc::new(StaticPieceSig::new(PREFER_FAST_TRACE, vec![g]).unwrap());
        let sig = signature(geometry.clone());
        let mut fresh = super::FreshCopies::default();
        let first = fresh
            .take(&sig, || {
                Some(Arc::new(Range {
                    at: 256,
                    len: 2320,
                    triangles: 64,
                    array: false,
                    span: None,
                    shared: AtomicBool::new(false),
                }))
            })
            .unwrap();
        assert!(!first.shared.load(Ordering::Acquire));
        let duplicate = fresh.take(&signature(geometry.clone()), || None).unwrap();
        assert!(Arc::ptr_eq(&first, &duplicate));
        assert!(first.shared.load(Ordering::Acquire));
        let mut changed = geometry;
        changed.transform = Some([0; 12]);
        assert!(fresh.take(&signature(changed), || None).is_none());
        pieces::filled(vb.as_ptr() as usize, 32);
        assert!(fresh.take(&sig, || None).is_none());
    }

    #[test]
    fn standing_in_place_skip_and_cached_blas_positions_invariants() {
        let Some((_dev, res)) = warp_device_and_buffer() else {
            eprintln!("no WARP device: standing skip & CachedBlas check skipped");
            return;
        };
        let mut scope = TestPiecesScope::new();
        let vb = vec![0x12u8; 1024];
        let ib = vec![0x34u8; 512];
        let vb_addr = scope.add_placed(0x9201, vb.as_ptr() as usize, vb.len());
        let ib_addr = scope.add_placed(0x9202, ib.as_ptr() as usize, ib.len());
        let vb_tok = pieces::immutable_token(vb_addr, 1024).unwrap();
        let ib_tok = pieces::immutable_token(ib_addr, 512).unwrap();

        let sig = Arc::new(
            StaticPieceSig::new(
                PREFER_FAST_TRACE,
                vec![sample_geom_sig(Some(vb_tok), Some(ib_tok), None)],
            )
            .unwrap(),
        );
        // Synthetic non-pool `Range` (`POOL` is `None` in unit tests, so `Range::drop` is a safe no-op)
        // and non-slab `Lease`? Note: `Lease::drop` accesses `SLABS`, so for `CachedBlas` we insert a
        // matching dummy `Slab` entry or test `Placement::Block` (`lease: None`) for standing skip first!
        let pos_range = Arc::new(Range {
            at: 256,
            len: 1024,
            triangles: 24,
            array: false,
            span: None,
            shared: AtomicBool::new(false),
        });

        let dest = 0x7E00_1000u64;
        let mk_structure = |range: Option<Arc<Range>>, needs_positions: bool| Structure {
            resource: res.clone(),
            gpu: dest,
            size: 2048,
            lease: None,
            span: None,
            top: false,
            updatable: false,
            holds: None,
            range,
            ranges: None,
            compactable: false,
            compacted: None,
            refitted: false,
            updated: None,
            indices: None,
            build_flags: PREFER_FAST_TRACE,
            geom_sig: 0x1234,
            content: None,
            static_sig: Some(sig.clone()),
            needs_positions,
        };

        let mut versions: Versions = Versions::new();
        let g = versions.record_on(mk_structure(Some(pos_range.clone()), true), false, 77);
        // Unsubmitted (`pending` non-empty, `submitted` None) MUST NOT skip!
        assert!(!can_skip_standing_static(
            dest,
            &versions,
            &sig,
            None,
            |_, _| true
        ));

        versions.submit(&g, false).unwrap();
        // Submitted, matching `sig`, valid tokens, live block, and present `positions` range -> SKIPS!
        assert!(can_skip_standing_static(
            dest,
            &versions,
            &sig,
            None,
            |d, _| d == dest
        ));
        // Dead backing block -> MUST NOT skip!
        assert!(!can_skip_standing_static(
            dest,
            &versions,
            &sig,
            None,
            |_, _| false
        ));
        // Active foreign writer in `CopyAccess` -> MUST NOT skip!
        let mut foreign_access = CopyAccess::default();
        assert!(foreign_access.write(88));
        assert!(!can_skip_standing_static(
            dest,
            &versions,
            &sig,
            Some(&foreign_access),
            |_, _| true
        ));
        // Same-list writer in `CopyAccess` -> allowed!
        let mut own_access = CopyAccess::default();
        assert!(own_access.write(77));
        assert!(can_skip_standing_static(
            dest,
            &versions,
            &sig,
            Some(&own_access),
            |_, _| true
        ));

        // Pending replacement recorded on top of `submitted` -> MUST NOT skip!
        let p = versions.record_on(mk_structure(Some(pos_range.clone()), true), true, 78);
        assert!(!can_skip_standing_static(
            dest,
            &versions,
            &sig,
            None,
            |_, _| true
        ));
        versions.take_pending(&p).unwrap();
        assert!(can_skip_standing_static(
            dest,
            &versions,
            &sig,
            None,
            |_, _| true
        ));

        // Missing `positions` range when `needs_positions == true` -> MUST NOT skip and MUST NOT enter `CachedBlas`!
        let mut missing_pos_versions: Versions = Versions::new();
        let g_nopos = missing_pos_versions.record_on(mk_structure(None, true), false, 77);
        missing_pos_versions.submit(&g_nopos, false).unwrap();
        assert!(!can_skip_standing_static(
            dest,
            &missing_pos_versions,
            &sig,
            None,
            |_, _| true
        ));

        // Verify `CachedBlas` carries the decoded `positions` `Range` and marks both `lease` & `range` shared.
        let slab_id = {
            let mut s = super::slabs();
            let id = s.next;
            s.next += 1;
            let mut free = super::Runs::new(4096);
            let _ = free.take(2048);
            let max_free = free.max_free();
            s.leases += 1;
            s.leased += 2048;
            s.by_id.insert(
                id,
                super::Slab {
                    resource: res.clone(),
                    gpu: 0x9_0000_0000,
                    len: 4096,
                    free,
                    used: 2048,
                    max_free,
                    compacted: false,
                },
            );
            id
        };
        let lease = Arc::new(Lease {
            slab: slab_id,
            at: 0,
            len: 2048,
            resource: res.clone(),
            gpu: 0x9_0000_0000,
            staging: false,
            compacted: false,
            shared: AtomicBool::new(false),
        });
        let sealed_content = Arc::new(Content::new(0xCAFE_BABE_1234_5678));
        assert!(sealed_content.seal());

        let mut slab_struct = mk_structure(None, true);
        slab_struct.lease = Some(lease.clone());
        slab_struct.gpu = lease.gpu;
        slab_struct.content = Some(sealed_content.clone());
        assert!(
            CachedBlas::of(&slab_struct).is_none(),
            "triangle BLAS missing positions Range must never be cached in BLAS_CACHE"
        );

        slab_struct.range = Some(pos_range.clone());
        let cached = CachedBlas::of(&slab_struct).expect("complete slab BLAS with positions Range");
        assert!(lease.shared.load(Ordering::Acquire));
        assert!(pos_range.shared.load(Ordering::Acquire));
        assert_eq!(cached.bytes(), 2048 + 1024);
        let restored = cached.structure();
        assert!(Arc::ptr_eq(restored.range.as_ref().unwrap(), &pos_range));
        assert!(restored.needs_positions);

        // Invalidating `filled` on `vb` immediately disables standing skip!
        pieces::filled(vb.as_ptr() as usize, 64);
        assert!(!can_skip_standing_static(
            dest,
            &versions,
            &sig,
            None,
            |_, _| true
        ));
    }
}
