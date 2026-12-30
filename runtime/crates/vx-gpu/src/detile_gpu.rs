//! GPU compute detiling of addressable, non-XOR streamed block-compressed mips.
//!
//! Ported from LarpCity (`larpcity/larp#5479`) with bounded 16 MiB card-heap
//! scratch-arena pooling, re-pinning livelock fix, VRAM-aware burst caps,
//! idle arena trimming, and wave-batched barrier coalescing from VODKA
//! (`skuza-oss/vodka` `682ed12c`, `88d765f7`, `8ae22b0` `#1310`, GPL-3.0-or-later).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use parking_lot::Mutex;
use vx_formats::texture::{Dimension, Layout, Swizzle};
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{Interface, s};

use crate::hostmem::Pool;

const SHADER: &str = r#"
cbuffer Params : register(b0) {
    uint width, height, row_pitch, bpe;
    uint block_w_log2, block_h_log2, blocks_per_row, block_bytes;
    uint x0, x1, x2, x3, x4, x5, x6, x7;
    uint y0, y1, y2, y3, y4, y5, y6, y7;
};
ByteAddressBuffer tiled : register(t0);
RWByteAddressBuffer out_bytes : register(u0);
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint x = id.x, y = id.y;
    if (x >= width || y >= height) return;
    uint src = (((y >> block_h_log2) * blocks_per_row) + (x >> block_w_log2)) * block_bytes;
    src |= ((x & 1) != 0 ? x0 : 0) | ((x & 2) != 0 ? x1 : 0);
    src |= ((x & 4) != 0 ? x2 : 0) | ((x & 8) != 0 ? x3 : 0);
    src |= ((x & 16) != 0 ? x4 : 0) | ((x & 32) != 0 ? x5 : 0);
    src |= ((x & 64) != 0 ? x6 : 0) | ((x & 128) != 0 ? x7 : 0);
    src |= ((y & 1) != 0 ? y0 : 0) | ((y & 2) != 0 ? y1 : 0);
    src |= ((y & 4) != 0 ? y2 : 0) | ((y & 8) != 0 ? y3 : 0);
    src |= ((y & 16) != 0 ? y4 : 0) | ((y & 32) != 0 ? y5 : 0);
    src |= ((y & 64) != 0 ? y6 : 0) | ((y & 128) != 0 ? y7 : 0);
    uint dst = y * row_pitch + x * bpe;
    if (bpe == 8) out_bytes.Store2(dst, tiled.Load2(src));
    else out_bytes.Store4(dst, tiled.Load4(src));
}
"#;

struct Pass {
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
}

static PASS: OnceLock<Option<Pass>> = OnceLock::new();

/// A scratch buffer is reused only after every command holding it finishes.
/// 16 MiB fits up to 4096x4096 BC7 mips without falling back to CPU detile.
const SCRATCH_BYTES: u64 = 16 * 1024 * 1024;

// A burst of high-detail textures used to allocate an unlimited number of
// default-heap buffers on storage workers, then release them on the next
// burst. Driver work there can block command recording for hundreds of ms.
// Keep a bounded, VRAM-aware reusable pool placed in `crate::heaps::Kind::Card`
// so burst capacity scales without WDDM creation/teardown stalls, and idle
// excess arenas return cleanly to the card buffer heap. Overflow is detiled on
// the requesting CPU worker, which already has the complete source data.
const SCRATCH_ARENAS_MAX: usize = 4;
const SCRATCH_ARENAS_TIGHT: usize = 3;
const SCRATCH_IDLE_MS: u64 = 10_000;

struct Scratch<T> {
    buffer: T,
    used: AtomicU64,
    frame: AtomicU64,
    idle_since: AtomicU64,
}

struct ScratchPool<T> {
    arenas: Vec<Arc<Scratch<T>>>,
    creating: bool,
}

impl<T> ScratchPool<T> {
    const fn new() -> Self {
        Self {
            arenas: Vec::new(),
            creating: false,
        }
    }
}

static SCRATCH: Mutex<ScratchPool<ID3D12Resource>> = Mutex::new(ScratchPool::new());

fn arena_limit_for(tight: bool, figures: Option<crate::cardmem::Figures>) -> usize {
    match figures {
        Some(f) if f.over_budget() => 1,
        Some(f) if f.budget != 0 && f.used > f.target() => {
            if tight { 1 } else { 2 }
        }
        Some(f) if tight && f.used.saturating_add(f.reserve()) >= f.target() => 2,
        _ => {
            if tight {
                SCRATCH_ARENAS_TIGHT
            } else {
                SCRATCH_ARENAS_MAX
            }
        }
    }
}

fn current_arena_limit() -> usize {
    let figures = crate::cardmem::figures();
    let tight = figures.is_some_and(|f| f.used.saturating_add(f.reserve()) >= f.target());
    arena_limit_for(tight, figures)
}

fn output_buffer(
    bytes: u64,
    make: impl FnOnce(u64) -> Option<ID3D12Resource>,
) -> Option<(ID3D12Resource, u64, Arc<Scratch<ID3D12Resource>>)> {
    output_buffer_in(
        &SCRATCH,
        bytes,
        crate::frame::current(),
        current_arena_limit(),
        make,
    )
}

/// Clears `ScratchPool::creating` even if arena creation panics/unwinds.
struct CreatingGuard<'a, T>(&'a Mutex<ScratchPool<T>>);

impl<T> Drop for CreatingGuard<'_, T> {
    fn drop(&mut self) {
        self.0.lock().creating = false;
    }
}

fn output_buffer_in<T: Clone>(
    scratch: &Mutex<ScratchPool<T>>,
    bytes: u64,
    frame: u64,
    limit: usize,
    make: impl FnOnce(u64) -> Option<T>,
) -> Option<(T, u64, Arc<Scratch<T>>)> {
    let len = bytes.checked_next_multiple_of(512)?;
    if len == 0 || len > SCRATCH_BYTES {
        return None;
    }
    let mut pool = scratch.lock();
    // 1. Pack into an already-active arena from the same frame so same-frame
    //    mips share one retire hold and minimize state transitions.
    //    Best fit: the fullest arena the mip fits in, not the first one. First
    //    fit cuts the free space into small tails, so a later large mip of the
    //    same burst finds no room and grows a new 16 MiB arena or falls back to
    //    the CPU detile. Best fit keeps the largest tail whole. Placement only;
    //    the bytes written are the same.
    //    Ported from `skuza-oss/vodka` `25f7ef9` (GPL-3.0-or-later).
    let mut best: Option<(&Arc<Scratch<T>>, u64)> = None;
    for arena in &pool.arenas {
        if Arc::strong_count(arena) > 1 && arena.frame.load(Ordering::Relaxed) == frame {
            let at = arena.used.load(Ordering::Relaxed);
            if at + len <= SCRATCH_BYTES && best.is_none_or(|(_, fullest)| at > fullest) {
                best = Some((arena, at));
                if at + len == SCRATCH_BYTES {
                    // Nothing fits tighter than an exact fill.
                    break;
                }
            }
        }
    }
    if let Some((arena, at)) = best {
        arena.used.store(at + len, Ordering::Relaxed);
        arena.idle_since.store(0, Ordering::Relaxed);
        return Some((arena.buffer.clone(), at, arena.clone()));
    }
    // 2. Prefer a retired idle arena over re-pinning an older in-flight arena.
    //    The pool is the only owner once all submitted work has retired; only
    //    this lock can hand out a new reservation on an idle arena.
    for arena in &pool.arenas {
        if Arc::strong_count(arena) == 1 {
            arena.used.store(len, Ordering::Relaxed);
            arena.frame.store(frame, Ordering::Relaxed);
            arena.idle_since.store(0, Ordering::Relaxed);
            return Some((arena.buffer.clone(), 0, arena.clone()));
        }
    }
    // 3. Grow up to the current VRAM-aware burst limit without holding the lock.
    if !pool.creating && pool.arenas.len() < limit {
        pool.creating = true;
        drop(pool);
        let guard = CreatingGuard(scratch);
        let buffer = make(SCRATCH_BYTES);
        let mut pool = scratch.lock();
        pool.creating = false;
        std::mem::forget(guard);
        let arena = Arc::new(Scratch {
            buffer: buffer?,
            used: AtomicU64::new(len),
            frame: AtomicU64::new(frame),
            idle_since: AtomicU64::new(0),
        });
        pool.arenas.push(arena.clone());
        return Some((arena.buffer.clone(), 0, arena));
    }
    // 4. Pool is at its limit (or another thread is growing it). Only share an
    //    older-frame in-flight arena while it is under half full so nearly-full
    //    arenas drain on the next GPU fence instead of being perpetually
    //    re-pinned by small mips.
    for arena in &pool.arenas {
        let at = if Arc::strong_count(arena) == 1 {
            0
        } else {
            arena.used.load(Ordering::Relaxed)
        };
        if at < SCRATCH_BYTES / 2 && at + len <= SCRATCH_BYTES {
            arena.used.store(at + len, Ordering::Relaxed);
            arena.frame.store(frame, Ordering::Relaxed);
            arena.idle_since.store(0, Ordering::Relaxed);
            return Some((arena.buffer.clone(), at, arena.clone()));
        }
    }
    None
}

/// Releases idle scratch arenas beyond the warm reserve (or all idle arenas
/// when VRAM is over budget). Called periodically off the hot streaming path.
pub(crate) fn trim_idle() {
    let figures = crate::cardmem::figures();
    let over_budget = figures.is_some_and(|f| f.over_budget());
    let limit = current_arena_limit();
    let keep = if over_budget { 0 } else { 1 };
    let dropped = trim_idle_in(&SCRATCH, crate::host::now_ms(), limit, keep, SCRATCH_IDLE_MS);
    drop(dropped);
}

fn trim_idle_in<T>(
    scratch: &Mutex<ScratchPool<T>>,
    now_ms: u64,
    limit: usize,
    keep: usize,
    idle_ms: u64,
) -> Vec<Arc<Scratch<T>>> {
    let mut dropped = Vec::new();
    let mut pool = scratch.lock();
    let mut kept_idle = 0usize;
    let mut total_remaining = pool.arenas.len();
    let stamp = now_ms.max(1);
    pool.arenas.retain(|arena| {
        if Arc::strong_count(arena) > 1 {
            arena.idle_since.store(0, Ordering::Relaxed);
            return true;
        }
        let since = arena.idle_since.load(Ordering::Relaxed);
        if since == 0 {
            arena.idle_since.store(stamp, Ordering::Relaxed);
        }
        let over_limit = total_remaining > limit;
        let expired = since != 0 && stamp.saturating_sub(since) >= idle_ms;
        if keep == 0 || over_limit || (kept_idle >= keep && expired) {
            total_remaining -= 1;
            dropped.push(arena.clone());
            return false;
        }
        kept_idle += 1;
        true
    });
    dropped
}

fn pass() -> Option<&'static Pass> {
    PASS.get_or_init(|| {
        let made = make_pass();
        if let Err(e) = &made {
            tracing::warn!(error = %e, "GPU mip detile unavailable; using CPU detile");
        }
        made.ok()
    })
    .as_ref()
}

fn make_pass() -> windows::core::Result<Pass> {
    let host = crate::host::host().ok_or_else(windows::core::Error::empty)?;
    make_pass_for(&host.device)
}

fn make_pass_for(device: &ID3D12Device) -> windows::core::Result<Pass> {
    let params = [
        crate::host::root_param_constants(0, 24),
        crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
        crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
    ];
    let root = crate::host::root_signature_from_params(device, &params)?;
    // SAFETY: the descriptions and compiled bytes live through their calls.
    unsafe {
        let code = crate::host::compile(SHADER, s!("main"), s!("cs_5_1"))?;
        let pipeline = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: code.as_ptr().cast(),
                BytecodeLength: code.len(),
            },
            ..Default::default()
        })?;
        Ok(Pass { root, pipeline })
    }
}

/// Whether GPU detiling is on: `REVIVE_GPU_DETILE=0` (or `off`) is the
/// kill-switch and keeps every mip on the CPU detile path. Read once; the
/// switch is runtime-only and never enters a shader-cache key (the shader
/// here is an internal FXC `cs_5_1` helper, not a title pipeline).
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool(&ON, "REVIVE_GPU_DETILE", "GPU compute BC texture detiling")
}

/// The source upload and scratch output must live until the mip send finishes.
#[derive(Clone)]
pub(crate) struct Prepared {
    pub raw: ID3D12Resource,
    pub raw_at: u64,
    pub output: ID3D12Resource,
    output_end: u64,
    _scratch: Arc<Scratch<ID3D12Resource>>,
    pub footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    params: [u32; 24],
}

impl Prepared {
    pub(crate) fn scratch_hold(&self) -> impl Send + 'static {
        self._scratch.clone()
    }
}

// SAFETY: D3D12 resources are free-threaded; the source mapping is copied before publication.
unsafe impl Send for Prepared {}

pub(crate) fn prepare(
    layout: &Layout,
    mip: u32,
    source: &[u8],
    mut footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    output_bytes: u64,
) -> Option<Prepared> {
    if !enabled() || !supports(layout, mip) || pass().is_none() || source.len() > u32::MAX as usize {
        return None;
    }
    let host = crate::host::host()?;
    let params = parameters(layout, mip, footprint.Footprint.RowPitch)?;
    // The last row may omit trailing pitch padding. Check the shader's
    // actual stores against the same footprint we reserve and later copy.
    let row = u64::from(params[0]) * u64::from(params[3]);
    let pitch = u64::from(params[2]);
    let last = u64::from(params[1].checked_sub(1)?) * pitch;
    if row > pitch || last.checked_add(row)? > output_bytes {
        return None;
    }
    let (output, output_at, scratch) = output_buffer(output_bytes, |size| {
        crate::heaps::buffer(
            &host.device,
            crate::heaps::Kind::Card,
            Pool::Streamed,
            size,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        )
        .or_else(|| host.uav_buffer(Pool::Streamed, size))
    })?;
    let (raw, raw_at, data) = crate::texevents::upload_memory(source.len() as u64)?;
    // SAFETY: upload_memory maps at least source.len() writable bytes at data.
    unsafe { std::ptr::copy_nonoverlapping(source.as_ptr(), data, source.len()) };
    footprint.Offset = output_at;
    Some(Prepared {
        raw,
        raw_at,
        output,
        output_end: output_at + output_bytes,
        _scratch: scratch,
        footprint,
        params,
    })
}

fn parameters(layout: &Layout, mip: u32, row_pitch: u32) -> Option<[u32; 24]> {
    if !supports(layout, mip) {
        return None;
    }
    let m = &layout.mips[mip as usize];
    let base = layout.offset(mip, 0, 0, 0).ok()?;
    let mut params = [0u32; 24];
    params[..8].copy_from_slice(&[
        m.width,
        m.height,
        row_pitch,
        layout.desc.element_bytes,
        layout.block[0].trailing_zeros(),
        layout.block[1].trailing_zeros(),
        m.pitch / layout.block[0],
        layout.alignment.try_into().ok()?,
    ]);
    for bit in 0..8 {
        let x = 1 << bit;
        if x < m.width.min(layout.block[0]) {
            params[8 + bit] = (layout.offset(mip, x, 0, 0).ok()? - base).try_into().ok()?;
        }
        if x < m.height.min(layout.block[1]) {
            params[16 + bit] = (layout.offset(mip, 0, x, 0).ok()? - base).try_into().ok()?;
        }
    }
    Some(params)
}

/// Records one dispatch and leaves its output ready for `CopyTextureRegion`.
/// `prepare()` established the pipeline and valid resource sizes first.
///
/// # Safety
///
/// The caller must provide an open graphics command list and keep `prepared`'s
/// resources alive until the GPU finishes executing the submission.
#[allow(dead_code)]
pub(crate) unsafe fn record(list: &ID3D12GraphicsCommandList, prepared: &Prepared) {
    let Some(pass) = pass() else { return };
    // SAFETY: the caller owns an open list and live resources.
    unsafe { record_with(pass, list, prepared) };
}

// SAFETY: caller supplies an open list and keeps prepared resources alive through execution.
#[allow(dead_code)]
unsafe fn record_with(pass: &Pass, list: &ID3D12GraphicsCommandList, prepared: &Prepared) {
    // SAFETY: the list is open, the resources live through the submission, and
    // prepare established row, source, and output bounds.
    unsafe {
        list.ResourceBarrier(&[crate::host::transition(
            &prepared.output,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )]);
        list.SetComputeRootSignature(&pass.root);
        list.SetPipelineState(&pass.pipeline);
        dispatch_bound(list, prepared);
        list.ResourceBarrier(&[crate::host::transition(
            &prepared.output,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
    }
}

#[allow(dead_code)]
enum Command<'a, O, D> {
    Transition(&'a [&'a D], D3D12_RESOURCE_STATES, D3D12_RESOURCE_STATES),
    Dispatch(&'a D),
    Copy(&'a O),
}

/// Only detile dispatches move. They read immutable upload bytes and write
/// private scratch. All texture operations stay in the original wave order.
#[allow(dead_code)]
fn schedule_wave<'a, O, D: 'a>(
    ops: &'a [O],
    batch: bool,
    detile: impl Fn(&'a O) -> Option<&'a D>,
    region: impl Fn(&D) -> (usize, u64, u64),
    mut emit: impl FnMut(Command<'_, O, D>),
) {
    use Command::*;
    let common = D3D12_RESOURCE_STATE_COMMON;
    let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    let source = D3D12_RESOURCE_STATE_COPY_SOURCE;
    if batch && ops.len() > 1 {
        let mut arenas = smallvec::SmallVec::<[&D; SCRATCH_ARENAS_MAX]>::new();
        let mut spans = smallvec::SmallVec::<[(usize, u64, u64); 16]>::new();
        for d in ops.iter().filter_map(&detile) {
            let span = region(d);
            // Packed mips can share one range for the alias check. Keep gaps
            // separate since a later, out-of-order upload may fill one.
            if let Some(last) = spans.last_mut()
                && last.0 == span.0
                && last.2 == span.1
            {
                last.2 = span.2;
                continue;
            }
            if !arenas.iter().any(|a| region(a).0 == span.0) {
                arenas.push(d);
            }
            spans.push(span);
        }
        if arenas.is_empty() {
            for op in ops {
                emit(Copy(op));
            }
            return;
        }
        spans.sort_unstable();
        if spans
            .windows(2)
            .all(|w| w[0].0 != w[1].0 || w[0].2 <= w[1].1)
        {
            emit(Transition(&arenas, common, uav));
            for d in ops.iter().filter_map(&detile) {
                emit(Dispatch(d));
            }
            emit(Transition(&arenas, uav, source));
            for op in ops {
                emit(Copy(op));
            }
            emit(Transition(&arenas, source, common));
            return;
        }
    }
    for op in ops {
        if let Some(d) = detile(op) {
            emit(Transition(&[d], common, uav));
            emit(Dispatch(d));
            emit(Transition(&[d], uav, source));
            emit(Copy(op));
            emit(Transition(&[d], source, common));
        } else {
            emit(Copy(op));
        }
    }
}

/// Record a destination-compatible wave, binding the compute root signature
/// and PSO once per wave and coalescing scratch-arena barriers.
///
/// # Safety
///
/// The caller provides an open graphics list, retains resources through
/// execution, and records only the corresponding texture copies in `copy`.
#[allow(dead_code)]
pub(crate) unsafe fn record_wave<'a, O>(
    list: &ID3D12GraphicsCommandList,
    ops: &'a [O],
    detile: impl Fn(&'a O) -> Option<&'a Prepared>,
    copy: impl FnMut(&O),
) {
    let pass = PASS.get().and_then(Option::as_ref);
    // SAFETY: forward the caller's open list, resource holds and copy contract.
    unsafe { record_wave_with(pass, list, ops, true, detile, copy) };
}

// SAFETY: same list and resource contract as record_wave.
#[allow(dead_code)]
unsafe fn record_wave_with<'a, O>(
    pass: Option<&Pass>,
    list: &ID3D12GraphicsCommandList,
    ops: &'a [O],
    batch: bool,
    detile: impl Fn(&'a O) -> Option<&'a Prepared>,
    mut copy: impl FnMut(&O),
) {
    let mut pipeline_bound = false;
    schedule_wave(
        ops,
        batch,
        detile,
        |d| (d.output.as_raw() as usize, d.footprint.Offset, d.output_end),
        |command| match command {
            Command::Transition(arenas, before, after) => {
                let barriers: smallvec::SmallVec<[_; SCRATCH_ARENAS_MAX]> = arenas
                    .iter()
                    .map(|d| crate::host::transition(&d.output, before, after))
                    .collect();
                // SAFETY: the caller holds each arena through submission.
                unsafe { list.ResourceBarrier(&barriers) };
            }
            Command::Dispatch(d) => {
                let p = pass.expect("prepared detile pass");
                // SAFETY: prepare initialized the pass and reserved this UAV range.
                unsafe {
                    if !pipeline_bound {
                        list.SetComputeRootSignature(&p.root);
                        list.SetPipelineState(&p.pipeline);
                        pipeline_bound = true;
                    }
                    dispatch_bound(list, d);
                }
            }
            Command::Copy(op) => {
                pipeline_bound = false;
                copy(op);
            }
        },
    );
}

// SAFETY: caller supplies an open list with `pass.root` and `pass.pipeline` already bound.
unsafe fn dispatch_bound(list: &ID3D12GraphicsCommandList, prepared: &Prepared) {
    // SAFETY: the list is open, the resources live through the submission, and
    // prepare established row, source, and output bounds.
    unsafe {
        list.SetComputeRoot32BitConstants(0, 24, prepared.params.as_ptr().cast(), 0);
        list.SetComputeRootShaderResourceView(
            1,
            prepared.raw.GetGPUVirtualAddress() + prepared.raw_at,
        );
        list.SetComputeRootUnorderedAccessView(
            2,
            prepared.output.GetGPUVirtualAddress() + prepared.footprint.Offset,
        );
        list.Dispatch(prepared.params[0].div_ceil(64), prepared.params[1], 1);
    }
}

/// Only layouts whose addresses the format library can calculate are eligible.
/// The caller retains the CPU detile path for every other layout.
pub(crate) fn supports(layout: &Layout, mip: u32) -> bool {
    let d = &layout.desc;
    let Some(m) = layout.mips.get(mip as usize) else {
        return false;
    };
    d.dimension == Dimension::Tex2d
        && d.depth == 1
        && !layout.thick
        && d.samples == 1
        && d.block == 4
        && matches!(d.element_bytes, 8 | 16)
        && d.swizzle != Swizzle::LINEAR
        && !d.swizzle.xor()
        && layout.addressable()
        && m.tail.is_none()
        && u64::from(m.width) * u64::from(m.height) * u64::from(d.element_bytes) >= 64 * 1024
        && u64::from(m.pitch) * u64::from(m.rows) * u64::from(d.element_bytes) >= 64 * 1024
}

#[cfg(test)]
mod tests {
    use super::*;
    use vx_formats::texture::Desc;

    #[test]
    fn scratch_pool_bounds_bursts_and_reuses_only_retired_space() {
        let pool = Mutex::new(ScratchPool::new());
        let make = |size| pool.try_lock().map(|_| size);
        let reserve = |size| output_buffer_in(&pool, size, 1, 2, make);
        let first = reserve(1).unwrap();
        let rest = reserve(SCRATCH_BYTES - 512).unwrap();
        assert_eq!(rest.1, 512);
        assert!(Arc::ptr_eq(&first.2, &rest.2));
        let second = reserve(SCRATCH_BYTES).unwrap();
        assert!(!Arc::ptr_eq(&first.2, &second.2));
        drop(first);
        assert!(reserve(512).is_none());
        drop(rest);
        let reused = output_buffer_in(&pool, 512, 1, 2, |_| panic!("should reuse")).unwrap();
        assert_eq!(reused.1, 0);
        assert!(!Arc::ptr_eq(&second.2, &reused.2));
        assert!(reserve(SCRATCH_BYTES + 1).is_none());
        assert!(reserve(u64::MAX).is_none());
    }

    #[test]
    fn scratch_best_fit_keeps_the_large_tail_for_a_later_mip() {
        for limit in [2, 3] {
            let pool = Mutex::new(ScratchPool::new());
            let take = |mib: u64| output_buffer_in(&pool, mib << 20, 1, limit, Some).unwrap();
            let nine = take(9);
            let twelve = take(12);
            // First fit would put 4 MiB after the 9 and leave 3 + 4 MiB tails,
            // so the 7 MiB mip would need a new arena or the CPU.
            let four = take(4);
            assert!(Arc::ptr_eq(&four.2, &twelve.2));
            assert_eq!(four.1, 12 << 20);
            let seven = take(7);
            assert!(Arc::ptr_eq(&seven.2, &nine.2));
            assert_eq!(seven.1, 9 << 20);
            assert_eq!(pool.lock().arenas.len(), 2);
        }
    }

    #[test]
    fn scratch_best_fit_ties_go_to_the_earlier_arena() {
        let pool = Mutex::new(ScratchPool::new());
        let first = output_buffer_in(&pool, 9 << 20, 1, 2, Some).unwrap();
        let second = output_buffer_in(&pool, 9 << 20, 1, 2, Some).unwrap();
        let small = output_buffer_in(&pool, 1, 1, 2, |_| panic!("no growth")).unwrap();
        assert!(Arc::ptr_eq(&small.2, &first.2));
        assert_eq!(small.1, 9 << 20);
        let large = output_buffer_in(&pool, 7 << 20, 1, 2, |_| panic!("no growth")).unwrap();
        assert!(Arc::ptr_eq(&large.2, &second.2));
        assert_eq!(large.1, 9 << 20);
    }

    #[test]
    fn scratch_best_fit_reservations_from_many_threads_do_not_overlap() {
        let pool = Mutex::new(ScratchPool::new());
        let nine = output_buffer_in(&pool, 9 << 20, 1, 2, Some).unwrap();
        let twelve = output_buffer_in(&pool, 12 << 20, 1, 2, Some).unwrap();
        let start = std::sync::Barrier::new(4);
        let mut offsets = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        output_buffer_in(&pool, 1 << 20, 1, 2, |_| panic!("no growth")).unwrap()
                    })
                })
                .collect();
            workers
                .into_iter()
                .map(|worker| {
                    let (_, at, held) = worker.join().unwrap();
                    assert!(Arc::ptr_eq(&held, &twelve.2));
                    at
                })
                .collect::<Vec<_>>()
        });
        offsets.sort_unstable();
        assert_eq!(offsets, [12 << 20, 13 << 20, 14 << 20, 15 << 20]);
        let large = output_buffer_in(&pool, 7 << 20, 1, 2, |_| panic!("no growth")).unwrap();
        assert!(Arc::ptr_eq(&large.2, &nine.2));
        assert_eq!(large.1, 9 << 20);
    }

    #[test]
    fn scratch_pool_avoids_repinning_nearly_full_older_frame_arenas() {
        let pool = Mutex::new(ScratchPool::new());
        let make = Some;
        let frame1 = output_buffer_in(&pool, 12 << 20, 1, 2, make).unwrap();
        assert_eq!(frame1.1, 0);
        let frame2 = output_buffer_in(&pool, 256 << 10, 2, 2, make).unwrap();
        assert!(!Arc::ptr_eq(&frame1.2, &frame2.2));
        assert_eq!(frame2.1, 0);
        let frame2_b = output_buffer_in(&pool, 256 << 10, 2, 2, |_| panic!("pack same frame")).unwrap();
        assert!(Arc::ptr_eq(&frame2.2, &frame2_b.2));
        assert_eq!(frame2_b.1, 256 << 10);
        let frame3 = output_buffer_in(&pool, 512 << 10, 3, 2, |_| panic!("at limit")).unwrap();
        assert!(Arc::ptr_eq(&frame2.2, &frame3.2));
        drop(frame1);
        let reused = output_buffer_in(&pool, 1 << 20, 4, 2, |_| panic!("reuse idle")).unwrap();
        assert_eq!(reused.1, 0);
        assert!(!Arc::ptr_eq(&frame2.2, &reused.2));
    }

    #[test]
    fn scratch_pool_trims_idle_arenas_and_respects_vram_pressure() {
        use crate::cardmem::Figures;
        let f = Figures { budget: 7 << 30, system: 8 << 30, used: 4 << 30 };
        assert_eq!(arena_limit_for(false, Some(f)), SCRATCH_ARENAS_MAX);
        assert_eq!(arena_limit_for(true, Some(f)), SCRATCH_ARENAS_TIGHT);
        assert_eq!(arena_limit_for(true, Some(Figures { used: f.target() + 1, ..f })), 1);
        assert_eq!(arena_limit_for(false, Some(Figures { used: f.target() + 1, ..f })), 2);
        assert_eq!(arena_limit_for(false, Some(Figures { used: f.budget + 1, ..f })), 1);

        let pool = Mutex::new(ScratchPool::new());
        let a = output_buffer_in(&pool, SCRATCH_BYTES, 1, 3, Some).unwrap();
        let b = output_buffer_in(&pool, SCRATCH_BYTES, 1, 3, Some).unwrap();
        let c = output_buffer_in(&pool, SCRATCH_BYTES, 1, 3, Some).unwrap();
        drop((a, b, c));
        assert!(trim_idle_in(&pool, 1_000, 3, 1, SCRATCH_IDLE_MS).is_empty());
        assert_eq!(pool.lock().arenas.len(), 3);
        let dropped = trim_idle_in(&pool, 1_000 + SCRATCH_IDLE_MS, 3, 1, SCRATCH_IDLE_MS);
        assert_eq!(dropped.len(), 2);
        assert_eq!(pool.lock().arenas.len(), 1);
        let dropped = trim_idle_in(&pool, 2_000 + SCRATCH_IDLE_MS, 1, 0, SCRATCH_IDLE_MS);
        assert_eq!(dropped.len(), 1);
        assert!(pool.lock().arenas.is_empty());
    }

    #[test]
    fn detile_wave_reduces_many_uploads_to_three_transitions_and_serializes_aliases() {
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Op {
            Gpu(usize, u64, u64),
            Upload,
        }
        #[derive(Debug, PartialEq)]
        enum Event {
            Barrier(Vec<usize>, D3D12_RESOURCE_STATES, D3D12_RESOURCE_STATES),
            Dispatch(Op),
            Copy(Op),
        }
        let trace = |ops: &[Op], batch: bool| {
            let mut events = Vec::new();
            let region = |op: &Op| match *op {
                Op::Gpu(arena, start, end) => (arena, start, end),
                _ => panic!("only GPU uploads can use scratch"),
            };
            schedule_wave(
                ops,
                batch,
                |op| matches!(op, Op::Gpu(..)).then_some(op),
                region,
                |cmd| {
                    events.push(match cmd {
                        Command::Transition(arenas, before, after) => {
                            Event::Barrier(arenas.iter().map(|d| region(d).0).collect(), before, after)
                        }
                        Command::Dispatch(d) => Event::Dispatch(*d),
                        Command::Copy(op) => Event::Copy(*op),
                    });
                },
            );
            events
        };
        let ops: Vec<_> = (0..32).map(|i| Op::Gpu(1, i * 512, (i + 1) * 512)).collect();
        for (batch, expected) in [(false, 3 * ops.len()), (true, 3)] {
            let events = trace(&ops, batch);
            let count: usize = events
                .iter()
                .map(|e| match e {
                    Event::Barrier(arenas, ..) => arenas.len(),
                    _ => 0,
                })
                .sum();
            assert_eq!(count, expected);
        }
        let a = Op::Gpu(1, 512, 2048);
        let alias = Op::Gpu(1, 1024, 1536);
        assert_eq!(trace(&[a, Op::Upload, alias], true), trace(&[a, Op::Upload, alias], false));

        // An alias at either end of a packed run still forces serial copies.
        for alias in [ops[0], ops[31]] {
            let mut overlapping = ops.clone();
            overlapping.push(alias);
            assert_eq!(trace(&overlapping, true), trace(&overlapping, false));
        }
        // Filling a gap out of order remains batchable, and adjacent offsets
        // on a different arena still require their own barrier.
        let mixed = [ops[0], ops[1], ops[3], ops[2], Op::Gpu(2, 1536, 2048)];
        let events = trace(&mixed, true);
        assert_eq!(
            events[0],
            Event::Barrier(
                vec![1, 2],
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )
        );
        assert_eq!(&events[1..6], mixed.map(Event::Dispatch).as_slice());
        assert_eq!(&events[7..12], mixed.map(Event::Copy).as_slice());
    }

    #[test]
    fn scratch_allocation_is_unlocked_and_failure_allows_retry() {
        let pool = Mutex::new(ScratchPool::<u64>::new());
        assert!(output_buffer_in(&pool, 512, 1, 2, |_| {
            assert!(output_buffer_in(&pool, 512, 1, 2, |_| panic!("concurrent allocation")).is_none());
            None
        })
        .is_none());
        assert!(output_buffer_in(&pool, 512, 1, 2, Some).is_some());
    }

    fn layout(
        swizzle: Swizzle,
        dimension: Dimension,
        width: u32,
        height: u32,
        depth: u32,
    ) -> Layout {
        layout_with(swizzle, dimension, width, height, depth, 16, 1)
    }

    fn layout_with(
        swizzle: Swizzle,
        dimension: Dimension,
        width: u32,
        height: u32,
        depth: u32,
        element_bytes: u32,
        mips: u32,
    ) -> Layout {
        Layout::new(&Desc {
            dimension,
            width,
            height,
            depth,
            mips,
            element_bytes,
            block: 4,
            samples: 1,
            swizzle,
        })
        .expect("valid test layout")
    }

    #[test]
    fn supports_only_addressable_large_2d_bc_mips() {
        use Dimension::{Tex2d, Tex3d};
        assert!(supports(&layout(Swizzle::SW_64KB_S, Tex2d, 512, 512, 1), 0));
        for (swizzle, dimension, width, depth, mip) in [
            (Swizzle::SW_64KB_S_X, Tex2d, 512, 1, 0),
            (Swizzle::LINEAR, Tex2d, 512, 1, 0),
            (Swizzle::SW_64KB_S, Tex3d, 512, 8, 0),
            (Swizzle::SW_64KB_S, Tex2d, 64, 1, 0),
            (Swizzle::SW_64KB_S, Tex2d, 512, 1, 1),
        ] {
            assert!(!supports(
                &layout(swizzle, dimension, width, width, depth),
                mip
            ));
        }
    }

    #[test]
    fn scratch_allocation_recovers_after_maker_panic() {
        let scratch = Mutex::new(ScratchPool::<u32>::new());
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = output_buffer_in(&scratch, 512, 1, 2, |_| -> Option<u32> {
                panic!("simulated arena creation panic");
            });
        }));
        assert!(panicked.is_err());
        assert!(!scratch.lock().creating, "CreatingGuard must reset creating flag on unwind");
        let (buf, at, _hold) = output_buffer_in(&scratch, 512, 1, 2, |_| Some(42)).expect("recovers after panic");
        assert_eq!((buf, at), (42, 0));
    }

    #[test]
    fn prepare_falls_back_without_touching_a_device_for_ineligible_mips() {
        // LINEAR and XOR-swizzled layouts are CPU-detiled: prepare must
        // decline before it needs a pass, a scratch buffer or an upload.
        for swizzle in [Swizzle::LINEAR, Swizzle::SW_64KB_S_X] {
            let layout = layout(swizzle, Dimension::Tex2d, 512, 512, 1);
            let source = vec![0u8; 1024];
            let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            assert!(prepare(&layout, 0, &source, footprint, 1024).is_none());
        }
        // A mip the layout does not have declines the same way.
        let layout = layout(Swizzle::SW_64KB_S, Dimension::Tex2d, 512, 512, 1);
        let source = vec![0u8; 1024];
        let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        assert!(prepare(&layout, 9, &source, footprint, 1024).is_none());
    }

    #[test]
    fn shader_addresses_match_layout_across_swizzles_and_mips() {
        for swizzle in [
            Swizzle::SW_256B_S,
            Swizzle::SW_256B_D,
            Swizzle::SW_4KB_S,
            Swizzle::SW_4KB_D,
            Swizzle::SW_64KB_S,
            Swizzle::SW_64KB_D,
        ] {
            for bpe in [8, 16] {
                let layout = layout_with(swizzle, Dimension::Tex2d, 2048, 1536, 1, bpe, 4);
                for mip in 0..layout.desc.mips {
                    if !supports(&layout, mip) {
                        continue;
                    }
                    let m = &layout.mips[mip as usize];
                    let p = parameters(&layout, mip, 0).expect("shader parameters");
                    let base = layout.offset(mip, 0, 0, 0).expect("base");
                    for y in 0..m.height {
                        for x in 0..m.width {
                            let mut offset = ((y >> p[5]) * p[6] + (x >> p[4])) * p[7];
                            for bit in 0..8 {
                                if x & (1 << bit) != 0 {
                                    offset |= p[8 + bit];
                                }
                                if y & (1 << bit) != 0 {
                                    offset |= p[16 + bit];
                                }
                            }
                            assert_eq!(
                                u64::from(offset),
                                layout.offset(mip, x, y, 0).unwrap() - base,
                                "swizzle {:?} {bpe}B mip {mip} ({x},{y})",
                                swizzle
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    #[ignore = "requires a D3D12 device"]
    fn gpu_matches_cpu_detile_byte_for_byte() {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_BC1_UNORM, DXGI_FORMAT_BC3_UNORM, DXGI_FORMAT_BC4_UNORM,
            DXGI_FORMAT_BC5_UNORM, DXGI_FORMAT_BC6H_UF16, DXGI_FORMAT_BC7_UNORM, DXGI_SAMPLE_DESC,
        };
        use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
        use windows::core::Interface;

        // SAFETY: the device, queue, buffers and list live until the fence completes.
        unsafe {
            let mut debug = None;
            D3D12GetDebugInterface(&mut debug).expect("D3D12 debug layer");
            let debug: ID3D12Debug = debug.expect("D3D12 debug layer");
            debug.EnableDebugLayer();
            let mut device = None;
            D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).expect("D3D12 device");
            let device: ID3D12Device = device.expect("D3D12 device");
            let messages: ID3D12InfoQueue = device.cast().expect("debug messages");
            messages.ClearStoredMessages();
            let pass = make_pass_for(&device).expect("detile shader");
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .expect("queue");

            fn resource(
                device: &ID3D12Device,
                heap_type: D3D12_HEAP_TYPE,
                desc: &D3D12_RESOURCE_DESC,
                state: D3D12_RESOURCE_STATES,
            ) -> ID3D12Resource {
                let heap = D3D12_HEAP_PROPERTIES {
                    Type: heap_type,
                    ..Default::default()
                };
                let mut out = None;
                // SAFETY: heap and resource descriptions are valid and out holds the returned COM pointer.
                unsafe {
                    device.CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        desc,
                        state,
                        None,
                        &mut out,
                    )
                }
                .expect("resource");
                out.expect("created resource")
            }

            fn buffer(
                device: &ID3D12Device,
                heap_type: D3D12_HEAP_TYPE,
                size: u64,
                flags: D3D12_RESOURCE_FLAGS,
                state: D3D12_RESOURCE_STATES,
            ) -> ID3D12Resource {
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: size,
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
                resource(device, heap_type, &desc, state)
            }

            fn copy_location(
                resource: &ID3D12Resource,
                footprint: Option<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>,
            ) -> D3D12_TEXTURE_COPY_LOCATION {
                let (kind, location) = match footprint {
                    Some(footprint) => (
                        D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        D3D12_TEXTURE_COPY_LOCATION_0 {
                            PlacedFootprint: footprint,
                        },
                    ),
                    None => (
                        D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        D3D12_TEXTURE_COPY_LOCATION_0 {
                            SubresourceIndex: 0,
                        },
                    ),
                };
                D3D12_TEXTURE_COPY_LOCATION {
                    // SAFETY: the union borrows this live COM resource through command recording.
                    pResource: unsafe { std::mem::transmute_copy(resource) },
                    Type: kind,
                    Anonymous: location,
                }
            }

            for (width, height, bpe, swizzle, format) in [
                (512, 512, 8, Swizzle::SW_256B_S, DXGI_FORMAT_BC1_UNORM),
                (512, 512, 16, Swizzle::SW_256B_D, DXGI_FORMAT_BC3_UNORM),
                (512, 512, 8, Swizzle::SW_64KB_S, DXGI_FORMAT_BC4_UNORM),
                (512, 512, 16, Swizzle::SW_64KB_S, DXGI_FORMAT_BC5_UNORM),
                (1024, 1024, 8, Swizzle::SW_64KB_D, DXGI_FORMAT_BC1_UNORM),
                (1024, 1024, 16, Swizzle::SW_64KB_S, DXGI_FORMAT_BC7_UNORM),
                (384, 256, 16, Swizzle::SW_4KB_S, DXGI_FORMAT_BC6H_UF16),
                (512, 512, 8, Swizzle::SW_4KB_D, DXGI_FORMAT_BC4_UNORM),
                (4096, 4096, 16, Swizzle::SW_64KB_S, DXGI_FORMAT_BC7_UNORM),
            ] {
                let layout = layout_with(swizzle, Dimension::Tex2d, width, height, 1, bpe, 1);
                assert!(supports(&layout, 0));
                let m = &layout.mips[0];
                let row_bytes = m.width as usize * bpe as usize;
                let row_pitch = row_bytes.next_multiple_of(256);
                let output_bytes = row_pitch * m.height as usize;
                let texture_desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: width as u64,
                    Height: height,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                    ..Default::default()
                };
                let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
                device.GetCopyableFootprints(
                    &texture_desc,
                    0,
                    1,
                    0,
                    Some(&mut footprint),
                    None,
                    None,
                    None,
                );
                assert_eq!(footprint.Footprint.RowPitch as usize, row_pitch);
                let texture = resource(
                    &device,
                    D3D12_HEAP_TYPE_DEFAULT,
                    &texture_desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                );
                let raw = buffer(
                    &device,
                    D3D12_HEAP_TYPE_UPLOAD,
                    layout.size,
                    D3D12_RESOURCE_FLAG_NONE,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                );
                let make_output = |size| {
                    Some(buffer(
                        &device,
                        D3D12_HEAP_TYPE_DEFAULT,
                        size,
                        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                        D3D12_RESOURCE_STATE_COMMON,
                    ))
                };
                let _dummy = if output_bytes as u64 + 512 <= SCRATCH_BYTES {
                    output_buffer(512, make_output)
                } else {
                    None
                };
                let (output, output_at, scratch) =
                    output_buffer(output_bytes as u64, make_output).expect("scratch output");
                if let Some(dummy) = &_dummy {
                    assert_ne!(output_at, 0, "test a nonzero scratch offset");
                    assert!(Arc::ptr_eq(&dummy.2, &scratch));
                }
                let readback = buffer(
                    &device,
                    D3D12_HEAP_TYPE_READBACK,
                    output_bytes as u64,
                    D3D12_RESOURCE_FLAG_NONE,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                );
                let mut tiled = vec![0u8; layout.size as usize];
                let mut seed = 0x9e37_79b9u32;
                for byte in &mut tiled {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    *byte = seed as u8;
                }
                let mut ptr = std::ptr::null_mut();
                raw.Map(0, None, Some(&mut ptr)).expect("map upload");
                std::ptr::copy_nonoverlapping(tiled.as_ptr(), ptr.cast::<u8>(), tiled.len());
                raw.Unmap(0, None);
                let prepared = Prepared {
                    raw,
                    raw_at: 0,
                    output,
                    output_end: output_at + output_bytes as u64,
                    _scratch: scratch,
                    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: output_at,
                        ..footprint
                    },
                    params: parameters(&layout, 0, row_pitch as u32).expect("parameters"),
                };
                let alloc: ID3D12CommandAllocator = device
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                    .expect("allocator");
                let list: ID3D12GraphicsCommandList = device
                    .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                    .expect("list");
                let texture_location = copy_location(&texture, None);
                let output_location = copy_location(&prepared.output, Some(prepared.footprint));
                let readback_location = copy_location(&readback, Some(footprint));
                record_with(&pass, &list, &prepared);
                list.CopyTextureRegion(&texture_location, 0, 0, 0, &output_location, None);
                list.ResourceBarrier(&[crate::host::transition(
                    &prepared.output,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_COMMON,
                )]);
                list.ResourceBarrier(&[crate::host::transition(
                    &texture,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                list.CopyTextureRegion(&readback_location, 0, 0, 0, &texture_location, None);
                list.Close().expect("close");
                queue.ExecuteCommandLists(&[Some(list.cast().expect("command list"))]);
                let fence: ID3D12Fence =
                    device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("fence");
                let event = CreateEventW(None, false, false, None).expect("event");
                queue.Signal(&fence, 1).expect("signal");
                fence.SetEventOnCompletion(1, event).expect("fence event");
                WaitForSingleObject(event, INFINITE);
                let _ = CloseHandle(event);

                let mut expected = vec![0u8; row_bytes * m.height as usize];
                layout
                    .detile(&tiled, 0, 0, &mut expected, row_bytes, 0)
                    .expect("CPU detile");
                let mut ptr = std::ptr::null_mut();
                readback.Map(0, None, Some(&mut ptr)).expect("map readback");
                let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), output_bytes);
                for y in 0..m.height as usize {
                    assert_eq!(
                        &bytes[y * row_pitch..y * row_pitch + row_bytes],
                        &expected[y * row_bytes..(y + 1) * row_bytes],
                        "{width}x{height} {bpe}B swizzle {:?}, row {y}",
                        swizzle
                    );
                }
                readback.Unmap(0, None);
                let mut errors = Vec::new();
                for i in 0..messages.GetNumStoredMessages() {
                    let mut size = 0;
                    if messages.GetMessage(i, None, &mut size).is_err() || size == 0 {
                        continue;
                    }
                    let mut storage = vec![0u64; size.div_ceil(8)];
                    let message = storage.as_mut_ptr().cast::<D3D12_MESSAGE>();
                    if messages.GetMessage(i, Some(message), &mut size).is_ok()
                        && (*message).Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0
                    {
                        let text = std::slice::from_raw_parts(
                            (*message).pDescription,
                            (*message).DescriptionByteLength,
                        );
                        errors.push(String::from_utf8_lossy(text).into_owned());
                    }
                }
                assert!(
                    errors.is_empty(),
                    "D3D12 debug errors for {width}x{height} {bpe}B {:?}: {errors:?}",
                    swizzle
                );
                messages.ClearStoredMessages();
            }
        }
    }

    #[test]
    #[ignore = "benchmark: RX 9070 XT D3D12 timestamp detile throughput, wave batching & threadgroup shape bake-off"]
    fn bench_detile_gpu_rx9070xt_timestamps() {
        use std::time::Instant;
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D::Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile};
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
        use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};

        fn compile_pass(device: &ID3D12Device, hlsl: &str) -> Pass {
            let mut blob = None;
            // SAFETY: valid HLSL source string; `blob` receives compiled bytecode.
            unsafe {
                D3DCompile(
                    hlsl.as_ptr().cast(),
                    hlsl.len(),
                    None,
                    None,
                    None,
                    s!("main"),
                    s!("cs_5_0"),
                    D3DCOMPILE_OPTIMIZATION_LEVEL3,
                    0,
                    &mut blob,
                    None,
                )
            }
            .expect("compile detile shader variant");
            let blob = blob.expect("bytecode");
            let params = [
                D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        Constants: D3D12_ROOT_CONSTANTS {
                            ShaderRegister: 0,
                            RegisterSpace: 0,
                            Num32BitValues: 24,
                        },
                    },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                },
                D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 0, RegisterSpace: 0 },
                    },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                },
                D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 0, RegisterSpace: 0 },
                    },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                },
            ];
            let desc = D3D12_ROOT_SIGNATURE_DESC {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                ..Default::default()
            };
            let mut root_blob = None;
            // SAFETY: `desc` borrows `params`.
            unsafe { D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut root_blob, None) }
                .expect("serialize root sig");
            let root_blob = root_blob.expect("root blob");
            // SAFETY: serialized blob pointer and length are valid.
            let root: ID3D12RootSignature = unsafe {
                device.CreateRootSignature(
                    0,
                    std::slice::from_raw_parts(root_blob.GetBufferPointer().cast::<u8>(), root_blob.GetBufferSize()),
                )
            }
            .expect("root sig");
            let pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
                CS: D3D12_SHADER_BYTECODE {
                    // SAFETY: bytecode blob stays alive through PSO creation.
                    pShaderBytecode: unsafe { blob.GetBufferPointer() },
                    // SAFETY: as above.
                    BytecodeLength: unsafe { blob.GetBufferSize() },
                },
                ..Default::default()
            };
            // SAFETY: valid compute PSO description.
            let pipeline: ID3D12PipelineState = unsafe { device.CreateComputePipelineState(&pso_desc) }.expect("pso");
            drop(std::mem::ManuallyDrop::into_inner(pso_desc.pRootSignature));
            Pass { root, pipeline }
        }

        // SAFETY: all D3D12 objects stay alive until fence completion.
        unsafe {
            let mut device = None;
            D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).expect("D3D12 device");
            let device: ID3D12Device = device.expect("device");
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .expect("queue");
            let freq = queue.GetTimestampFrequency().expect("timestamp frequency");

            let make_buf = |heap_type: D3D12_HEAP_TYPE, size: u64, flags: D3D12_RESOURCE_FLAGS, state: D3D12_RESOURCE_STATES| {
                let heap = D3D12_HEAP_PROPERTIES { Type: heap_type, ..Default::default() };
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: size,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    Flags: flags,
                    ..Default::default()
                };
                let mut out: Option<ID3D12Resource> = None;
                device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut out).expect("buf");
                out.expect("buf")
            };

            // 20-mip traversal burst (16x 512/1024/2048 BC1/BC7 + 1x 4096x4096 BC7 = ~31 MiB).
            let specs: &[(u32, u32, u32)] = &[
                (4096, 4096, 16), // 16 MiB — previously fell back to CPU detile under 8 MiB scratch!
                (2048, 2048, 16), (2048, 2048, 16), (2048, 2048, 8),
                (1024, 1024, 16), (1024, 1024, 16), (1024, 1024, 16), (1024, 1024, 8),
                (1024, 1024, 8), (1024, 1024, 16), (512, 512, 16), (512, 512, 16),
                (512, 512, 16), (512, 512, 16), (512, 512, 8), (512, 512, 8),
                (512, 512, 16), (512, 512, 16), (512, 512, 8), (512, 512, 8),
            ];
            let layouts: Vec<Layout> = specs
                .iter()
                .map(|&(w, h, bpe)| layout_with(Swizzle::SW_64KB_S, Dimension::Tex2d, w, h, 1, bpe, 1))
                .collect();
            let total_bytes: u64 = layouts.iter().map(|l| l.size).sum();

            // 1. Measure CPU detile baseline for 4096x4096 BC7 and full 20-mip burst.
            let tiled_bufs: Vec<Vec<u8>> = layouts
                .iter()
                .map(|l| vec![0xA5u8; l.size as usize])
                .collect();
            let mut cpu_out = vec![0u8; 16 * 1024 * 1024];
            let t_cpu_4k = Instant::now();
            const CPU_ITERS: usize = 5;
            for _ in 0..CPU_ITERS {
                let l = &layouts[0];
                let rb = l.mips[0].width as usize * l.desc.element_bytes as usize;
                l.detile(&tiled_bufs[0], 0, 0, &mut cpu_out[..rb * l.mips[0].height as usize], rb, 0).unwrap();
            }
            let cpu_4k_ms = t_cpu_4k.elapsed().as_secs_f64() * 1e3 / CPU_ITERS as f64;
            let t_cpu_burst = Instant::now();
            for _ in 0..CPU_ITERS {
                for (l, src) in layouts.iter().zip(&tiled_bufs) {
                    let rb = l.mips[0].width as usize * l.desc.element_bytes as usize;
                    l.detile(src, 0, 0, &mut cpu_out[..rb * l.mips[0].height as usize], rb, 0).unwrap();
                }
            }
            let cpu_burst_ms = t_cpu_burst.elapsed().as_secs_f64() * 1e3 / CPU_ITERS as f64;

            // Upload raw tiled data into a single GPU-readable upload buffer.
            let mut raw_offsets = Vec::with_capacity(layouts.len());
            let mut raw_total = 0u64;
            for l in &layouts {
                raw_total = raw_total.next_multiple_of(512);
                raw_offsets.push(raw_total);
                raw_total += l.size;
            }
            let raw_buf = make_buf(
                D3D12_HEAP_TYPE_UPLOAD,
                raw_total,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_GENERIC_READ,
            );
            let mut raw_ptr = std::ptr::null_mut();
            raw_buf.Map(0, None, Some(&mut raw_ptr)).expect("map raw");
            for (src, &off) in tiled_bufs.iter().zip(&raw_offsets) {
                std::ptr::copy_nonoverlapping(src.as_ptr(), raw_ptr.cast::<u8>().add(off as usize), src.len());
            }
            raw_buf.Unmap(0, None);

            // Pack into three 16 MiB default-heap scratch arenas (realistic card-heap arenas; 33 MiB burst fits cleanly).
            let arenas: Vec<Arc<Scratch<ID3D12Resource>>> = (0..3)
                .map(|_| {
                    Arc::new(Scratch {
                        buffer: make_buf(
                            D3D12_HEAP_TYPE_DEFAULT,
                            SCRATCH_BYTES,
                            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                            D3D12_RESOURCE_STATE_COMMON,
                        ),
                        used: AtomicU64::new(0),
                        frame: AtomicU64::new(0),
                        idle_since: AtomicU64::new(0),
                    })
                })
                .collect();
            let mut prepared = Vec::with_capacity(layouts.len());
            for (idx, l) in layouts.iter().enumerate() {
                let m = &l.mips[0];
                let row_pitch = (m.width * l.desc.element_bytes).next_multiple_of(256);
                let out_bytes = (u64::from(row_pitch) * u64::from(m.height)).next_multiple_of(512);
                let arena = arenas
                    .iter()
                    .find(|a| a.used.load(Ordering::Relaxed) + out_bytes <= SCRATCH_BYTES)
                    .expect("burst fits in 3 x 16 MiB scratch arenas");
                let at = arena.used.fetch_add(out_bytes, Ordering::Relaxed);
                assert!(at + out_bytes <= SCRATCH_BYTES);
                prepared.push(Prepared {
                    raw: raw_buf.clone(),
                    raw_at: raw_offsets[idx],
                    output: arena.buffer.clone(),
                    output_end: at + out_bytes,
                    _scratch: arena.clone(),
                    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: at,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Width: l.desc.width,
                            Height: l.desc.height,
                            Depth: 1,
                            RowPitch: row_pitch,
                            ..Default::default()
                        },
                    },
                    params: parameters(l, 0, row_pitch).expect("params"),
                });
            }

            let query_heap: ID3D12QueryHeap = {
                let mut qh = None;
                device.CreateQueryHeap(
                    &D3D12_QUERY_HEAP_DESC {
                        Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                        Count: 4,
                        NodeMask: 0,
                    },
                    &mut qh,
                ).expect("query heap");
                qh.expect("query heap")
            };
            let ts_readback = make_buf(D3D12_HEAP_TYPE_READBACK, 32, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
            let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("alloc");
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).expect("list");
            list.Close().expect("close");
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("fence");
            let event = CreateEventW(None, false, false, None).expect("event");
            let mut fence_val = 0u64;

            let pass_64x1 = compile_pass(&device, SHADER);
            let shader_16x4 = SHADER.replace("[numthreads(64, 1, 1)]", "[numthreads(16, 4, 1)]");
            let pass_16x4 = compile_pass(&device, &shader_16x4);
            let shader_8x8 = SHADER.replace("[numthreads(64, 1, 1)]", "[numthreads(8, 8, 1)]");
            let pass_8x8 = compile_pass(&device, &shader_8x8);

            let mut run_variant = |label: &str, pass: &Pass, wave: bool, use_prod_wave: bool, gx: u32, gy: u32| -> (f64, f64) {
                const WARMUP: usize = 5;
                const RUNS: usize = 30;
                let mut cpu_sum_us = 0.0;
                let mut gpu_sum_us = 0.0;
                for iter in 0..(WARMUP + RUNS) {
                    alloc.Reset().expect("reset alloc");
                    list.Reset(&alloc, None).expect("reset list");
                    let t_rec = Instant::now();
                    list.EndQuery(&query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                    if use_prod_wave {
                        // Exercise the real production `record_wave_with` helper on RX 9070 XT.
                        record_wave_with(Some(pass), &list, &prepared, true, Some, |_| {});
                    } else if wave {
                        list.SetComputeRootSignature(&pass.root);
                        list.SetPipelineState(&pass.pipeline);
                        let mut to_uav: Vec<D3D12_RESOURCE_BARRIER> = Vec::with_capacity(arenas.len());
                        let mut to_copy: Vec<D3D12_RESOURCE_BARRIER> = Vec::with_capacity(arenas.len());
                        let mut to_common: Vec<D3D12_RESOURCE_BARRIER> = Vec::with_capacity(arenas.len());
                        for arena in &arenas {
                            to_uav.push(crate::host::transition(&arena.buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS));
                            to_copy.push(crate::host::transition(&arena.buffer, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE));
                            to_common.push(crate::host::transition(&arena.buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON));
                        }
                        list.ResourceBarrier(&to_uav);
                        for item in &prepared {
                            list.SetComputeRoot32BitConstants(0, item.params.len() as u32, item.params.as_ptr().cast(), 0);
                            list.SetComputeRootShaderResourceView(1, item.raw.GetGPUVirtualAddress() + item.raw_at);
                            list.SetComputeRootUnorderedAccessView(2, item.output.GetGPUVirtualAddress() + item.footprint.Offset);
                            list.Dispatch(item.params[0].div_ceil(gx), item.params[1].div_ceil(gy), 1);
                        }
                        list.ResourceBarrier(&to_copy);
                        list.ResourceBarrier(&to_common);
                    } else {
                        for item in &prepared {
                            record_with(pass, &list, item);
                            list.ResourceBarrier(&[crate::host::transition(&item.output, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
                        }
                    }
                    list.EndQuery(&query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                    list.ResolveQueryData(&query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &ts_readback, 0);
                    list.Close().expect("close");
                    let rec_us = t_rec.elapsed().as_secs_f64() * 1e6;
                    queue.ExecuteCommandLists(&[Some(list.cast().expect("cl"))]);
                    fence_val += 1;
                    queue.Signal(&fence, fence_val).expect("signal");
                    fence.SetEventOnCompletion(fence_val, event).expect("event");
                    WaitForSingleObject(event, INFINITE);
                    let mut ptr = std::ptr::null_mut();
                    ts_readback.Map(0, None, Some(&mut ptr)).expect("map ts");
                    let ts = std::slice::from_raw_parts(ptr.cast::<u64>(), 2);
                    let gpu_us = (ts[1].saturating_sub(ts[0]) as f64) * 1e6 / (freq as f64);
                    ts_readback.Unmap(0, None);
                    if iter >= WARMUP {
                        cpu_sum_us += rec_us;
                        gpu_sum_us += gpu_us;
                    }
                }
                let cpu_avg = cpu_sum_us / RUNS as f64;
                let gpu_avg = gpu_sum_us / RUNS as f64;
                let gbps = (total_bytes as f64 * 2.0) / (gpu_avg * 1e-6) / 1e9;
                eprintln!(
                    "detile_gpu [{label}]: cpu_record={cpu_avg:.1} us | gpu_ts={gpu_avg:.1} us | effective_bw={gbps:.1} GB/s ({:.2} MiB burst)",
                    total_bytes as f64 / (1024.0 * 1024.0)
                );
                (cpu_avg, gpu_avg)
            };

            eprintln!(
                "detile CPU baseline: 4096x4096 BC7={cpu_4k_ms:.2} ms ({:.2} GB/s) | 20-mip burst ({:.2} MiB)={cpu_burst_ms:.2} ms ({:.2} GB/s)",
                (layouts[0].size as f64 * 2.0) / (cpu_4k_ms * 1e-3) / 1e9,
                total_bytes as f64 / (1024.0 * 1024.0),
                (total_bytes as f64 * 2.0) / (cpu_burst_ms * 1e-3) / 1e9,
            );
            let (rec_per_op, gpu_per_op) = run_variant("per-op 64x1", &pass_64x1, false, false, 64, 1);
            let (rec_wave_64x1, gpu_wave_64x1) = run_variant("wave   64x1", &pass_64x1, true, true, 64, 1);
            let (_, gpu_wave_16x4) = run_variant("wave   16x4", &pass_16x4, true, false, 16, 4);
            let (_, gpu_wave_8x8) = run_variant("wave    8x8", &pass_8x8, true, false, 8, 8);
            eprintln!(
                "detile_gpu summary: wave CPU record speedup={:.2}x | GPU wave 64x1 vs per-op={:.2}x | 16x4 vs 64x1={:.2}x | 8x8 vs 64x1={:.2}x | GPU vs CPU burst={:.1}x",
                rec_per_op / rec_wave_64x1,
                gpu_per_op / gpu_wave_64x1,
                gpu_wave_64x1 / gpu_wave_16x4,
                gpu_wave_64x1 / gpu_wave_8x8,
                (cpu_burst_ms * 1000.0) / gpu_wave_64x1.min(gpu_wave_16x4).min(gpu_wave_8x8),
            );
            let _ = CloseHandle(event);
        }
    }
}
