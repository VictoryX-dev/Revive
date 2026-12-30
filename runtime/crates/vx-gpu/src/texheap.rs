//! Host textures for the textures the title places, cut from heaps that
//! stay.
//!
//! A committed texture is an allocation of the graphics kernel's on
//! Microsoft's runtime, and the title places textures by the thousand a
//! second while it streams: a capture of a drive had 171,774 of them in
//! 150 s at 0.31 ms each on the title's render thread, 72% of the time of
//! its long frames. A texture placed in a heap that
//! is there already asks the kernel for nothing.
//!
//! The heaps and their pieces are D3D12 Memory Allocator's (`d3d12ma/`,
//! built by `build.rs`), behind the functions here: heaps of [`BLOCK`]
//! bytes in two pools of the layer's, by what they may hold
//! (`d3d12ma/shim.cpp` has why the pools are the layer's and their heaps of
//! one size), and a piece taken back when the host destroys the texture
//! placed in it (the piece is the texture's private data).
//!
//! Whether a heap may be made for a texture is the budget's word
//! (`crate::cardmem::may_grow`): while the card's use with one more heap is
//! at or under the target, it may; from there a texture takes free space of
//! the heaps there are, which `crate::mips` holds free by dropping kept
//! textures. A texture that finds no room there has a heap made all the
//! same, counted: it is one the title shows. A texture larger than a heap
//! has a heap of its own, counted.
//!
//! A texture that takes 128 KiB or less at the default 64 KiB is placed
//! on 4 KiB instead where the host allows it and it then takes less
//! (`d3d12ma/shim.cpp` `on_4k`): the title streams tens of thousands of
//! textures smaller than 64 KiB, and at the default each takes that. They
//! have heaps of their own, so that their coming and going leaves the
//! larger textures' heaps whole spaces.
//! Counted with the budget's line (`crate::cardmem`).
//!
//! The layer lets a texture go only once the submissions that name
//! it have finished, so a piece is not taken again while the card may use
//! it. A piece holds what the texture before it held: the levels a
//! placement shows are uploaded before they are read
//! (`crate::texevents`).

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use parking_lot::{Mutex, RwLock};
use rustc_hash::FxHashMap;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_BARRIER_LAYOUT, D3D12_FEATURE, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
    D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
    D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    D3D12_RESOURCE_FLAGS, D3D12_RESOURCE_STATES, D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT,
    D3D12_TEXTURE_LAYOUT_64KB_STANDARD_SWIZZLE, D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE,
    D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12_TEXTURE_LAYOUT_UNKNOWN, ID3D12Device, ID3D12Device10,
    ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4};
use windows::core::{HRESULT, Interface};

/// `D3D12_RESOURCE_FLAG_USE_TIGHT_ALIGNMENT` (Agility SDK 1.616+).
pub(crate) const D3D12_RESOURCE_FLAG_USE_TIGHT_ALIGNMENT: D3D12_RESOURCE_FLAGS =
    D3D12_RESOURCE_FLAGS(0x400);
/// `D3D12_FEATURE_D3D12_TIGHT_ALIGNMENT` (Agility SDK 1.616+).
const D3D12_FEATURE_D3D12_TIGHT_ALIGNMENT: D3D12_FEATURE = D3D12_FEATURE(54);

#[repr(C)]
#[derive(Default)]
struct TightAlignmentFeature {
    support_tier: u32,
}

/// Queries whether `device` supports D3D12 Tight Alignment (Tier 1+).
pub(crate) fn probe_tight_alignment(device: &ID3D12Device) -> bool {
    if let Ok(v) = std::env::var("REVIVE_TIGHT_ALIGNMENT") {
        if matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no") {
            return false;
        }
    }
    let mut feat = TightAlignmentFeature::default();
    // SAFETY: plain CheckFeatureSupport query for D3D12_FEATURE_D3D12_TIGHT_ALIGNMENT (54).
    let ok = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_TIGHT_ALIGNMENT,
            (&raw mut feat).cast(),
            size_of::<TightAlignmentFeature>() as u32,
        )
    }
    .is_ok();
    ok && feat.support_tier >= 1
}

/// Cached Tight Alignment availability for the active host device.
pub(crate) fn tight_alignment_supported(device: &ID3D12Device) -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        let on = probe_tight_alignment(device);
        tracing::info!(
            tight_alignment = on,
            "placed resources: D3D12 Tight Alignment support probed (REVIVE_TIGHT_ALIGNMENT=0 to disable)"
        );
        on
    })
}

/// Queries the placement alignment (at least 512 bytes for CBV and
/// `D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT` compatibility) of a tight-aligned
/// `UAV` buffer on `device`, or `None` if Tight Alignment is unavailable or
/// does not shrink buffer placement below 4 KiB.
pub(crate) fn probe_tight_buffer_align(device: &ID3D12Device) -> Option<u64> {
    if !probe_tight_alignment(device) {
        return None;
    }
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Alignment: 0,
        Width: 512,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS | D3D12_RESOURCE_FLAG_USE_TIGHT_ALIGNMENT,
    };
    // SAFETY: plain device query for a valid buffer description.
    let info = unsafe { device.GetResourceAllocationInfo(0, &[desc]) };
    if info.SizeInBytes == u64::MAX || info.Alignment == 0 || info.Alignment > 4096 || info.SizeInBytes > 4096 {
        return None;
    }
    // Never return a placement stride smaller than the driver's reported
    // allocation size (otherwise back-to-back placed buffers would overlap).
    let stride = info.Alignment.max(info.SizeInBytes).max(512);
    if stride > 4096 {
        return None;
    }
    Some(stride)
}

/// Cached tight-aligned buffer placement alignment for the host device.
pub(crate) fn tight_buffer_align(device: &ID3D12Device) -> Option<u64> {
    static ALIGN: OnceLock<Option<u64>> = OnceLock::new();
    *ALIGN.get_or_init(|| {
        let align = if tight_alignment_supported(device) {
            probe_tight_buffer_align(device)
        } else {
            None
        };
        if let Some(a) = align {
            tracing::info!(
                align_bytes = a,
                "placed buffers: using D3D12 Tight Alignment instead of 64 KiB placement"
            );
        }
        align
    })
}

unsafe extern "C" {
    fn vx_d3d12ma_create(
        device: *mut c_void,
        adapter: *mut c_void,
        block: u64,
        narrow: i32,
        heaps: *mut *mut c_void,
    ) -> HRESULT;
    #[cfg(test)]
    fn vx_d3d12ma_search_differs(seed: u64, steps: u32) -> i64;
    #[cfg(test)]
    fn vx_d3d12ma_destroy_for_test(heaps: *mut c_void);
    fn vx_d3d12ma_texture(
        heaps: *mut c_void,
        device: *mut c_void,
        device10: *mut c_void,
        desc: *const D3D12_RESOURCE_DESC,
        whole_size: u64,
        whole_align: u64,
        small_size: u64,
        small_align: u64,
        small_tight: i32,
        initial: i32,
        grow: i32,
        texture: *mut *mut c_void,
        bytes: *mut u64,
        how: *mut u32,
        saved: *mut u64,
    ) -> HRESULT;
    fn vx_d3d12ma_bytes(heaps: *mut c_void, all: *mut u64, taken: *mut u64);
    fn vx_d3d12ma_blocks(heaps: *mut c_void, count: *mut u64, bytes: *mut u64);
    fn vx_d3d12ma_trim(
        heaps: *mut c_void,
        frame_index: u32,
        trim_now: i32,
        freed_blocks: *mut u64,
        freed_bytes: *mut u64,
    );
}

/// The most a texture takes at the default alignment for 4 KiB placement to be
/// probed (`d3d12ma/shim.cpp` `on_4k`).
const SMALL_MOST: u64 = 128 << 10;
/// Upper bound on cached `(D3D12_RESOURCE_DESC -> allocation info)` shapes. At
/// it the cache starts over: kept as it is, every shape first seen later would
/// cost its device queries and the exclusive lock at each placement for the
/// rest of the run.
const ALLOC_CACHE_CAP: usize = 16_384;

/// Canonical value key of all fields in [`D3D12_RESOURCE_DESC`] that determine
/// `ID3D12Device::GetResourceAllocationInfo`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct DescKey {
    dimension: i32,
    alignment: u64,
    width: u64,
    height: u32,
    depth_or_array: u16,
    mip_levels: u16,
    format: i32,
    sample_count: u32,
    sample_quality: u32,
    layout: i32,
    flags: i32,
}

impl DescKey {
    #[inline]
    fn from_desc(d: &D3D12_RESOURCE_DESC) -> Self {
        Self {
            dimension: d.Dimension.0,
            alignment: d.Alignment,
            width: d.Width,
            height: d.Height,
            depth_or_array: d.DepthOrArraySize,
            mip_levels: d.MipLevels,
            format: d.Format.0,
            sample_count: d.SampleDesc.Count,
            sample_quality: d.SampleDesc.Quality,
            layout: d.Layout.0,
            flags: d.Flags.0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct CachedAlloc {
    whole_size: u64,
    whole_align: u64,
    /// Non-zero when 4 KiB or Tight Alignment placement is allowed and strictly smaller than `whole_size`.
    small_size: u64,
    small_align: u64,
    small_tight: bool,
}

/// Descriptor-keyed cache for `ID3D12Device::GetResourceAllocationInfo`
/// (default alignment + optional 4 KiB small-resource probe).
#[derive(Default)]
struct AllocCache {
    map: RwLock<FxHashMap<DescKey, CachedAlloc>>,
}

impl AllocCache {
    fn get_or_query(&self, device: &ID3D12Device, desc: &D3D12_RESOURCE_DESC) -> Option<CachedAlloc> {
        self.get_or(DescKey::from_desc(desc), || query_alloc_info(device, desc))
    }

    fn get_or(&self, key: DescKey, query: impl FnOnce() -> Option<CachedAlloc>) -> Option<CachedAlloc> {
        if let Some(&cached) = self.map.read().get(&key) {
            return Some(cached);
        }
        let queried = query()?;
        let mut map = self.map.write();
        if map.len() >= ALLOC_CACHE_CAP && !map.contains_key(&key) {
            map.clear();
        }
        map.insert(key, queried);
        Some(queried)
    }
}

fn query_alloc_info(device: &ID3D12Device, desc: &D3D12_RESOURCE_DESC) -> Option<CachedAlloc> {
    // SAFETY: plain device query with a valid single resource description.
    let whole = unsafe { device.GetResourceAllocationInfo(0, &[*desc]) };
    if whole.SizeInBytes == u64::MAX {
        return None;
    }
    let mut small_size = 0u64;
    let mut small_align = 0u64;
    let mut small_tight = false;
    let rt_or_ds = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
    let eligible_4k = whole.SizeInBytes <= SMALL_MOST
        && desc.Alignment == 0
        && desc.SampleDesc.Count == 1
        && desc.Layout == D3D12_TEXTURE_LAYOUT_UNKNOWN
        && desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER
        && (desc.Flags & rt_or_ds).0 == 0;
    if eligible_4k {
        let align_4k = u64::from(D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT);
        let mut desc_4k = *desc;
        desc_4k.Alignment = align_4k;
        // SAFETY: plain device query probing 4 KiB small-resource placement.
        let on = unsafe { device.GetResourceAllocationInfo(0, &[desc_4k]) };
        if on.SizeInBytes != u64::MAX && on.Alignment == align_4k && on.SizeInBytes < whole.SizeInBytes {
            small_size = on.SizeInBytes;
            small_align = align_4k;
        }
    }
    let eligible_tight = desc.Alignment == 0
        && desc.SampleDesc.Count == 1
        && desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER
        && (desc.Flags & rt_or_ds).0 == 0
        && (desc.Flags & D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER).0 == 0
        && desc.Layout != D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE
        && desc.Layout != D3D12_TEXTURE_LAYOUT_64KB_STANDARD_SWIZZLE
        && tight_alignment_supported(device);
    if eligible_tight {
        let mut desc_tight = *desc;
        desc_tight.Flags |= D3D12_RESOURCE_FLAG_USE_TIGHT_ALIGNMENT;
        // SAFETY: plain device query probing D3D12 Tight Alignment placement.
        let tight = unsafe { device.GetResourceAllocationInfo(0, &[desc_tight]) };
        let best_so_far = if small_size != 0 { small_size } else { whole.SizeInBytes };
        if tight.SizeInBytes != u64::MAX && tight.Alignment > 0 && tight.SizeInBytes < best_so_far {
            small_size = tight.SizeInBytes;
            small_align = tight.Alignment;
            small_tight = true;
        }
    }
    Some(CachedAlloc {
        whole_size: whole.SizeInBytes,
        whole_align: whole.Alignment,
        small_size,
        small_align,
        small_tight,
    })
}

/// Default heap block sizes for the D3D12MA texture pools (adaptive block
/// selection tuned on real RX 9070 XT D3D12MA fragmentation benchmarks):
/// - `BLOCK_STREAMING` (128 MiB) on 20+ GiB cards (`budget >= 18 GiB` and
///   `>= 8 GiB` headroom) where stranded fragmentation is harmless.
/// - `BLOCK` (64 MiB) on 16 GiB discrete cards (`budget >= 12 GiB` and
///   `>= 4 GiB` headroom, or when DXGI figures are unavailable): measured on
///   RX 9070 XT to cut stranded heap fragmentation by ~32% vs 128 MiB at
///   comparable placement latency (~23 us/texture).
/// - `BLOCK_COMPACT` (32 MiB, with 16 MiB small-texture heaps) on 8–12 GB
///   GPUs (`budget < 12 GiB`) and tighter VRAM headroom so transient streamed
///   mips empty and return heaps to WDDM twice as fast.
pub(crate) const BLOCK: u64 = 64 << 20;
const BLOCK_COMPACT: u64 = 32 << 20;
const BLOCK_STREAMING: u64 = 128 << 20;
/// The block on a UMA host, where the card's heaps are system memory the PC
/// also needs (ported from neon-agi/tequila `3b383a4`, GPL-3.0-or-later).
const BLOCK_UMA: u64 = 16 << 20;

fn select_block_size(
    override_mb: Option<&str>,
    figures: Option<crate::cardmem::Figures>,
    uma: bool,
) -> u64 {
    if let Some(raw) = override_mb
        && let Ok(mb) = raw.trim().parse::<u64>()
        && (8..=256).contains(&mb)
    {
        return mb << 20;
    }
    if uma {
        return BLOCK_UMA;
    }
    match figures {
        Some(f) if f.budget >= 18 << 30 && f.target().saturating_sub(f.used) >= 8 << 30 => {
            BLOCK_STREAMING
        }
        Some(f) if f.budget >= 12 << 30 && f.target().saturating_sub(f.used) >= 4 << 30 => BLOCK,
        Some(_) => BLOCK_COMPACT,
        None => BLOCK,
    }
}

/// The active heap block size of the texture pools (falls back to [`BLOCK`]
/// before the allocator is initialized).
pub(crate) fn block() -> u64 {
    ALLOCATOR.get().map_or(BLOCK, |a| a.block)
}

/// Whether the process-lifetime allocator has been published. False while a
/// make is in flight or the retry backoff is active (`larpcity/larp#4950`).
pub(crate) fn allocator_ready() -> bool {
    ALLOCATOR.get().is_some()
}

/// The allocator, its pools (the shim's `Heaps`), its chosen pool block size,
/// and its descriptor-keyed allocation-info cache, kept for the run.
struct Allocator {
    heaps: *mut c_void,
    block: u64,
    alloc_cache: AllocCache,
}
// SAFETY: D3D12 Memory Allocator's allocator is made for use from any
// thread (its own locks).
unsafe impl Send for Allocator {}
// SAFETY: as above.
unsafe impl Sync for Allocator {}

/// Retry backoff after a failed allocator creation (1 s -> 60 s exponential).
/// Ported from `larpcity/larp#4950` (`4720706`, GPL-3.0-or-later).
const RETRY_AFTER_MS: u64 = 1000;
const MAX_RETRY_AFTER_MS: u64 = 60_000;
static MAKE_FAILURE_LOGGED: AtomicBool = AtomicBool::new(false);

fn retry_delay_ms(failures: u32) -> u64 {
    let shift = failures.saturating_sub(1).min(6);
    RETRY_AFTER_MS
        .saturating_mul(1u64 << shift)
        .min(MAX_RETRY_AFTER_MS)
}

fn retry_due(last_fail_ms: u64, failures: u32, now_ms: u64) -> bool {
    last_fail_ms == 0 || now_ms.saturating_sub(last_fail_ms) >= retry_delay_ms(failures)
}

struct MakingGuard<'a>(&'a Mutex<bool>);

impl Drop for MakingGuard<'_> {
    fn drop(&mut self) {
        *self.0.lock() = false;
    }
}

struct AllocatorCell {
    allocator: OnceLock<Allocator>,
    making: Mutex<bool>,
    last_fail_ms: AtomicU64,
    failures: AtomicU32,
}

impl AllocatorCell {
    const fn new() -> Self {
        Self {
            allocator: OnceLock::new(),
            making: Mutex::new(false),
            last_fail_ms: AtomicU64::new(0),
            failures: AtomicU32::new(0),
        }
    }

    fn get(&self) -> Option<&Allocator> {
        self.allocator.get()
    }

    fn get_or_make(
        &self,
        now: impl Fn() -> u64,
        make: impl FnOnce() -> Option<Allocator>,
    ) -> Option<&Allocator> {
        if let Some(a) = self.get() {
            return Some(a);
        }
        let now_ms = now();
        if !retry_due(
            self.last_fail_ms.load(Ordering::Acquire),
            self.failures.load(Ordering::Relaxed),
            now_ms,
        ) {
            return None;
        }
        let mut making = self.making.try_lock()?;
        if *making {
            return None;
        }
        *making = true;
        drop(making);
        let _making = MakingGuard(&self.making);
        if let Some(a) = self.get() {
            return Some(a);
        }
        if !retry_due(
            self.last_fail_ms.load(Ordering::Acquire),
            self.failures.load(Ordering::Relaxed),
            now(),
        ) {
            return None;
        }
        match make() {
            Some(a) => {
                self.failures.store(0, Ordering::Relaxed);
                self.last_fail_ms.store(0, Ordering::Release);
                let _ = self.allocator.set(a);
                self.get()
            }
            None => {
                let _ = self
                    .failures
                    .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |f| Some(f.saturating_add(1)));
                self.last_fail_ms.store(now().max(1), Ordering::Release);
                None
            }
        }
    }
}

static ALLOCATOR: AllocatorCell = AllocatorCell::new();

/// Whether a heap's last search for a place leaves out the free lists that
/// cannot hold the texture (`REVIVE_TEXHEAP_FAST_SEARCH`): the place found
/// is the same.
fn fast_search() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool(&ON, "REVIVE_TEXHEAP_FAST_SEARCH", "placed textures: narrowed heap search")
}

fn allocator(host: &crate::host::Host) -> Option<&'static Allocator> {
    ALLOCATOR.get_or_make(crate::host::now_ms, || make_allocator(host))
}

fn make_allocator(host: &crate::host::Host) -> Option<Allocator> {
    let override_mb = std::env::var("REVIVE_TEX_BLOCK_MB").ok();
    let block = select_block_size(override_mb.as_deref(), crate::cardmem::figures(), crate::host::uma_opt());
    // SAFETY: plain queries and object creation; the allocator holds the device
    // and the adapter it is given.
    let made = unsafe {
        (|| -> windows::core::Result<Allocator> {
            let adapter: IDXGIAdapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))?
                .EnumAdapterByLuid(host.device.GetAdapterLuid())?;
            let mut heaps = std::ptr::null_mut();
            let flags = i32::from(fast_search()) | (i32::from(crate::residency::enabled()) << 1);
            vx_d3d12ma_create(host.device.as_raw(), adapter.as_raw(), block, flags, &mut heaps).ok()?;
            Ok(Allocator { heaps, block, alloc_cache: AllocCache::default() })
        })()
    };
    match made {
        Ok(allocator) => {
            MAKE_FAILURE_LOGGED.store(false, Ordering::Relaxed);
            tracing::info!(
                "placed textures: host textures cut from D3D12 Memory Allocator's heaps of {} MB in the \
                 layer's pools, a heap made while the card's budget allows",
                allocator.block >> 20
            );
            Some(allocator)
        }
        Err(e) => {
            if MAKE_FAILURE_LOGGED.swap(true, Ordering::Relaxed) {
                tracing::debug!(error = %e, "placed textures: no allocator for their host textures: none is made");
            } else {
                tracing::error!(error = %e, "placed textures: no allocator for their host textures: none is made");
            }
            None
        }
    }
}

/// A host texture of `desc` (the host's layout) in `state`, placed in a
/// piece of a heap of the allocator's (module comment: whether one may be
/// made for it), together with the placed piece's size in bytes. `None`, said
/// once, if the allocator or the host refuses it.
#[track_caller]
pub(crate) fn texture(
    host: &crate::host::Host,
    desc: *const D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Option<(ID3D12Resource, u64)> {
    // SAFETY: the existing callers supply a complete host descriptor.
    let desc = unsafe { desc.as_ref()? };
    allocate_texture(host, desc, state.0, None)
}

/// A title texture whose submitted layouts are tracked by HostTexture.
#[track_caller]
pub(crate) fn title_texture(
    host: &crate::host::Host,
    desc: &D3D12_RESOURCE_DESC,
    layout: D3D12_BARRIER_LAYOUT,
) -> Option<(ID3D12Resource, u64)> {
    let device10 = host.device10()?;
    allocate_texture(host, desc, layout.0, Some(device10))
}

#[track_caller]
fn allocate_texture(
    host: &crate::host::Host,
    desc: &D3D12_RESOURCE_DESC,
    initial: i32,
    device10: Option<&ID3D12Device10>,
) -> Option<(ID3D12Resource, u64)> {
    let allocator = allocator(host)?;
    let info = allocator.alloc_cache.get_or_query(&host.device, desc)?;

    // A dedicated heap cannot provide the intended reuse benefit.
    // Leave oversized title resources on their original path.
    if device10.is_some() && info.whole_size > allocator.block {
        return None;
    }

    let mut texture = std::ptr::null_mut();
    let (mut bytes, mut how, mut saved) = (0u64, 0u32, 0u64);
    let grow = if device10.is_some() {
        // Title textures have an exact-sized committed fallback: stop growing
        // 32-128 MiB pool blocks once VRAM crosses the proactive watermark
        // while still reusing existing free space via `NEVER_ALLOCATE`.
        crate::cardmem::may_grow(allocator.block) && !crate::cardmem::above_watermark()
    } else {
        crate::cardmem::may_grow(allocator.block)
    };

    // SAFETY: both device interfaces belong to the same live device.
    // The optional Device10 pointer selects enhanced-layout creation.
    let made = unsafe {
        vx_d3d12ma_texture(
            allocator.heaps,
            host.device.as_raw(),
            device10.map_or(std::ptr::null_mut(), |d| d.as_raw()),
            desc,
            info.whole_size,
            info.whole_align,
            info.small_size,
            info.small_align,
            info.small_tight.into(),
            initial,
            grow.into(),
            &mut texture,
            &mut bytes,
            &mut how,
            &mut saved,
        )
    };

    // A failed resource creation can still have grown a heap.
    crate::cardmem::invalidate_texture_heap_bytes();

    if made.is_err() || texture.is_null() {
        if device10.is_none() {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::error!(
                    error = %windows::core::Error::from(made),
                    bytes,
                    "placed textures: a host texture could not be placed in a heap: none is made (said once)"
                );
            });
        } else if !grow {
            crate::cardmem::add(crate::cardmem::TITLE_FALLBACK_BUDGET, 1);
        } else {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(
                    error = %windows::core::Error::from(made),
                    bytes,
                    initial,
                    "title texture placement refused, using committed fallback"
                );
            });
        }
        return None;
    }

    match how & 3 {
        1 => crate::cardmem::add(crate::cardmem::PAST_TARGET, 1),
        2 => crate::cardmem::add(crate::cardmem::OWN_HEAP, 1),
        _ => {}
    }
    crate::cardmem::add(crate::cardmem::PLACED, 1);
    if how & 4 != 0 {
        crate::cardmem::add(crate::cardmem::PLACED_SMALL, 1);
        crate::cardmem::add(crate::cardmem::PLACED_SMALL_SAVED, saved);
    }
    crate::made::at("texture placed in a heap", bytes);
    // SAFETY: a reference the call gave us.
    Some((unsafe { ID3D12Resource::from_raw(texture) }, bytes))
}

/// The bytes of the heaps on the card and, of them, those in pieces taken
/// (the allocator's own counts); `None` before the first texture. A piece
/// given back is free space of its heap, for the next texture: the heap
/// itself goes back to the system only when it is empty, so letting
/// textures go lowers the second figure and, as a rule, not the card's
/// memory in use.
pub(crate) fn bytes() -> Option<[u64; 2]> {
    let allocator = ALLOCATOR.get()?;
    let (mut heaps, mut taken) = (0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe { vx_d3d12ma_bytes(allocator.heaps, &mut heaps, &mut taken) };
    Some([heaps, taken])
}

/// Updates D3D12MA's frame/DXGI budget tracking and, when VRAM usage exceeds
/// the proactive residency watermark (`REVIVE_VRAM_WATERMARK_PCT`, default 88%),
/// immediately releases all empty D3D12MA pool blocks back to WDDM.
pub(crate) fn trim_empty_blocks() {
    let Some(allocator) = ALLOCATOR.get() else {
        return;
    };
    let trim = crate::cardmem::above_watermark();
    let frame = crate::frame::current() as u32;
    let (mut freed_blocks, mut freed_bytes) = (0u64, 0u64);
    // SAFETY: `allocator` lives for the run; out pointers are ours.
    unsafe {
        vx_d3d12ma_trim(allocator.heaps, frame, i32::from(trim), &mut freed_blocks, &mut freed_bytes);
    }
    if freed_bytes > 0 {
        crate::cardmem::invalidate_texture_heap_bytes();
        crate::cardmem::add(crate::cardmem::TEXHEAP_TRIMMED_BLOCKS, freed_blocks);
        crate::cardmem::add(crate::cardmem::TEXHEAP_TRIMMED_BYTES, freed_bytes);
        tracing::debug!(
            freed_blocks,
            freed_mb = freed_bytes >> 20,
            "placed textures: proactively trimmed empty D3D12MA blocks above VRAM watermark"
        );
    }
}

/// The pools' heaps, their count and bytes, and the bytes of all the
/// allocator's heaps (the rest are heaps of one texture); `None` before
/// the first texture. A pass over the heaps: for a line, not a frame.
pub(crate) fn blocks() -> Option<[u64; 3]> {
    let allocator = ALLOCATOR.get()?;
    let (mut count, mut pooled, mut all, mut taken) = (0u64, 0u64, 0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe {
        vx_d3d12ma_blocks(allocator.heaps, &mut count, &mut pooled);
        vx_d3d12ma_bytes(allocator.heaps, &mut all, &mut taken);
    }
    Some([count, pooled, all])
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12CreateDevice, D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_NONE,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_BC7_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC,
    };

    fn sample_tex_desc(width: u64, height: u32, mips: u16, format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: width,
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: mips,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_NONE,
        }
    }

    /// The narrowed search for a place (`REVIVE_TEXHEAP_FAST_SEARCH`) finds
    /// what the whole one does: sizes from 4 KiB to 4 MiB in a block that
    /// fills up and fragments.
    #[test]
    fn the_narrowed_search_finds_the_same_places() {
        for seed in [1, 0x9e37_79b9_7f4a_7c15, 0xdead_beef_cafe, 77] {
            // SAFETY: works on blocks of its own, with no device.
            let differs = unsafe { vx_d3d12ma_search_differs(seed, 60_000) };
            assert_eq!(differs, -1, "seed {seed:#x}: the first step that differs");
        }
    }

    #[test]
    fn alloc_cache_matches_direct_device_queries() {
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: standard D3D12 device creation (WARP or hardware).
        let Ok(()) = (unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }) else {
            return;
        };
        let device = device.unwrap();
        let cache = AllocCache::default();
        let descs = [
            sample_tex_desc(64, 64, 1, DXGI_FORMAT_BC7_UNORM),
            sample_tex_desc(128, 128, 8, DXGI_FORMAT_BC7_UNORM),
            sample_tex_desc(512, 512, 10, DXGI_FORMAT_BC7_UNORM),
            sample_tex_desc(1024, 1024, 11, DXGI_FORMAT_R8G8B8A8_UNORM),
        ];
        for d in &descs {
            let direct = query_alloc_info(&device, d).unwrap();
            let first = cache.get_or_query(&device, d).unwrap();
            let second = cache.get_or_query(&device, d).unwrap();
            assert_eq!(first, direct);
            assert_eq!(second, direct);
        }
        assert_eq!(cache.map.read().len(), descs.len());
    }

    #[test]
    fn a_full_alloc_cache_still_caches_new_shapes() {
        let cache = AllocCache::default();
        let key = |width: u64| DescKey::from_desc(&sample_tex_desc(width, 4, 1, DXGI_FORMAT_BC7_UNORM));
        let info = |width: u64| CachedAlloc {
            whole_size: width,
            whole_align: 65536,
            small_size: 0,
            small_align: 0,
            small_tight: false,
        };
        let shapes = ALLOC_CACHE_CAP as u64 + 1;
        for width in 1..=shapes {
            assert_eq!(cache.get_or(key(width), || Some(info(width))), Some(info(width)));
            assert!(cache.map.read().len() <= ALLOC_CACHE_CAP);
        }
        // The one past the bound is answered with no query.
        assert_eq!(cache.get_or(key(shapes), || panic!("queried again")), Some(info(shapes)));
        // One dropped is asked for again, and a refusal is not kept.
        assert_eq!(cache.get_or(key(1), || None), None);
        assert_eq!(cache.get_or(key(1), || Some(info(1))), Some(info(1)));
    }

    #[test]
    fn allocator_cell_retries_after_backoff_and_publishes_once() {
        use std::cell::Cell;
        use std::sync::atomic::AtomicUsize;

        assert!(retry_due(0, 0, 0));
        assert!(!retry_due(100, 1, 1099));
        assert!(retry_due(100, 1, 1100));
        assert_eq!(retry_delay_ms(1), 1000);
        assert_eq!(retry_delay_ms(2), 2000);
        assert_eq!(retry_delay_ms(7), MAX_RETRY_AFTER_MS);

        let cell = AllocatorCell::new();
        let tries = AtomicUsize::new(0);
        let now = Cell::new(10u64);
        assert!(cell
            .get_or_make(|| now.get(), || {
                tries.fetch_add(1, Ordering::Relaxed);
                None
            })
            .is_none());
        assert_eq!(tries.load(Ordering::Relaxed), 1);
        now.set(500);
        assert!(cell
            .get_or_make(|| now.get(), || {
                tries.fetch_add(1, Ordering::Relaxed);
                None
            })
            .is_none());
        assert_eq!(tries.load(Ordering::Relaxed), 1);
        now.set(1010);
        assert!(cell
            .get_or_make(|| now.get(), || {
                tries.fetch_add(1, Ordering::Relaxed);
                Some(Allocator {
                    heaps: std::ptr::null_mut(),
                    block: BLOCK,
                    alloc_cache: AllocCache::default(),
                })
            })
            .is_some());
        assert_eq!(tries.load(Ordering::Relaxed), 2);
        assert!(cell.get().is_some());
    }

    #[test]
    fn streaming_blocks_require_budget_and_headroom() {
        let card = |budget, used| Some(crate::cardmem::Figures { budget, used, system: 8 << 30 });
        let small = card(5 << 30, 0);
        let mid = card(12 << 30, 2 << 30);
        let roomy = card(20 << 30, 2 << 30);
        assert_eq!(select_block_size(None, None, false), BLOCK);
        assert_eq!(select_block_size(None, small, false), BLOCK_COMPACT);
        // 8-12 GB discrete cards (DXGI budget < 12 GiB) use 32 MiB compact blocks so
        // empty heaps return to WDDM sooner and stranded fragmentation is halved.
        assert_eq!(select_block_size(None, card(7 << 30, 1 << 30), false), BLOCK_COMPACT);
        assert_eq!(select_block_size(None, card(11 << 30, 2 << 30), false), BLOCK_COMPACT);
        assert_eq!(select_block_size(None, card(7 << 30, 3 << 30), false), BLOCK_COMPACT);
        assert_eq!(select_block_size(None, card(6 << 30, 8 << 30), false), BLOCK_COMPACT);
        // 16 GB discrete cards (`budget >= 12 GiB` and >= 4 GiB headroom) use 64 MiB blocks.
        assert_eq!(select_block_size(None, mid, false), BLOCK);
        assert_eq!(select_block_size(None, card(15 << 30, 2 << 30), false), BLOCK);
        // 20+ GiB cards with >= 8 GiB headroom use 128 MiB streaming blocks.
        assert_eq!(select_block_size(None, roomy, false), BLOCK_STREAMING);
        assert_eq!(select_block_size(None, card(20 << 30, 13 << 30), false), BLOCK);
        assert_eq!(select_block_size(Some(" 8 "), roomy, false), 8 << 20);
        assert_eq!(select_block_size(Some("256"), small, false), 256 << 20);
        assert_eq!(select_block_size(Some("7"), small, false), BLOCK_COMPACT);
        assert_eq!(select_block_size(Some("257"), roomy, false), BLOCK_STREAMING);
        // UMA: shared memory is the system's too, so blocks are small; an override still wins.
        let big = Some(crate::cardmem::Figures { budget: 16 << 30, system: 16 << 30, used: 2 << 30 });
        assert_eq!(select_block_size(None, big, true), 16 << 20);
        assert_eq!(select_block_size(Some("64"), big, true), 64 << 20);
        assert_eq!(select_block_size(None, big, false), BLOCK);
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_alloc_info_cache_vs_d3d12_queries() {
        use std::time::Instant;

        let mut device: Option<ID3D12Device> = None;
        // SAFETY: standard D3D12 device creation for benchmark.
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.unwrap();
        let device = device.unwrap();

        let descs = [
            sample_tex_desc(64, 64, 1, DXGI_FORMAT_BC7_UNORM),
            sample_tex_desc(128, 128, 4, DXGI_FORMAT_BC7_UNORM),
            sample_tex_desc(256, 256, 6, DXGI_FORMAT_BC7_UNORM),
            sample_tex_desc(512, 512, 10, DXGI_FORMAT_BC7_UNORM),
            sample_tex_desc(1024, 1024, 11, DXGI_FORMAT_BC7_UNORM),
            sample_tex_desc(2048, 2048, 12, DXGI_FORMAT_BC7_UNORM),
            sample_tex_desc(32, 32, 1, DXGI_FORMAT_R8G8B8A8_UNORM),
            sample_tex_desc(256, 256, 1, DXGI_FORMAT_R8G8B8A8_UNORM),
        ];
        const ITERS: usize = 200_000;

        // Baseline: direct D3D12 GetResourceAllocationInfo (2-3 calls per streamed texture).
        let t0 = Instant::now();
        let mut sum0 = 0u64;
        for i in 0..ITERS {
            let d = &descs[i & 7];
            let info = query_alloc_info(&device, d).unwrap();
            // Plus the redundant 3rd call that texevents.rs:596 previously made.
            let extra = unsafe { device.GetResourceAllocationInfo(0, &[*d]) }.SizeInBytes;
            sum0 = sum0.wrapping_add(info.whole_size ^ extra);
        }
        let direct_ms = t0.elapsed().as_secs_f64() * 1e3;

        // Cached: warm descriptor-keyed AllocCache + zero extra call in texevents.
        let cache = AllocCache::default();
        let t1 = Instant::now();
        let mut sum1 = 0u64;
        for i in 0..ITERS {
            let d = &descs[i & 7];
            let info = cache.get_or_query(&device, d).unwrap();
            sum1 = sum1.wrapping_add(info.whole_size);
        }
        let cached_ms = t1.elapsed().as_secs_f64() * 1e3;
        std::hint::black_box((sum0, sum1));

        eprintln!(
            "GetResourceAllocationInfo ({ITERS} streamed textures): direct(2-3 calls)={direct_ms:.1} ms | \
             cached={cached_ms:.1} ms ({:.2}x)",
            direct_ms / cached_ms
        );
    }

    #[test]
    #[ignore = "benchmark: 4-thread AllocCache contention + RX 9070 XT D3D12MA 32/64/128 MiB fragmentation"]
    fn bench_texheap_4thread_and_block_fragmentation() {
        use std::sync::{Arc, Barrier};
        use std::time::Instant;
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_STATE_COPY_DEST, ID3D12Resource,
        };
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1};
        use windows::core::Interface;

        // SAFETY: create default hardware DXGI adapter + D3D12 device.
        let (adapter, device) = unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().expect("DXGI factory");
            let adapter: IDXGIAdapter1 = factory.EnumAdapters1(0).expect("adapter 0");
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).expect("D3D12 device");
            (adapter, device.expect("device"))
        };

        let descs = [
            sample_tex_desc(64, 64, 1, DXGI_FORMAT_BC7_UNORM),
            sample_tex_desc(128, 128, 4, DXGI_FORMAT_BC7_UNORM),
            sample_tex_desc(256, 256, 6, DXGI_FORMAT_BC7_UNORM),
            sample_tex_desc(512, 512, 10, DXGI_FORMAT_BC7_UNORM),
            sample_tex_desc(1024, 1024, 11, DXGI_FORMAT_BC7_UNORM),
            sample_tex_desc(2048, 2048, 12, DXGI_FORMAT_BC7_UNORM),
            sample_tex_desc(32, 32, 1, DXGI_FORMAT_R8G8B8A8_UNORM),
            sample_tex_desc(256, 256, 1, DXGI_FORMAT_R8G8B8A8_UNORM),
        ];

        // Part A: 4-thread AllocCache lookup contention (std::sync::RwLock vs parking_lot::RwLock).
        const THREADS: usize = 4;
        const LOOKUPS_PER_THREAD: usize = 250_000;
        let std_map: Arc<std::sync::RwLock<rustc_hash::FxHashMap<DescKey, CachedAlloc>>> =
            Arc::new(std::sync::RwLock::new(rustc_hash::FxHashMap::default()));
        let pl_cache = Arc::new(AllocCache::default());
        for d in &descs {
            let info = pl_cache.get_or_query(&device, d).unwrap();
            std_map.write().unwrap().insert(DescKey::from_desc(d), info);
        }

        let b_std = Arc::new(Barrier::new(THREADS));
        let t_std = Instant::now();
        std::thread::scope(|s| {
            for t in 0..THREADS {
                let map = std_map.clone();
                let bar = b_std.clone();
                s.spawn(move || {
                    bar.wait();
                    let mut acc = 0u64;
                    for i in 0..LOOKUPS_PER_THREAD {
                        let k = DescKey::from_desc(&descs[(i + t) & 7]);
                        if let Some(v) = map.read().unwrap().get(&k) {
                            acc = acc.wrapping_add(v.whole_size);
                        }
                    }
                    std::hint::black_box(acc);
                });
            }
        });
        let std_ms = t_std.elapsed().as_secs_f64() * 1e3;

        let b_pl = Arc::new(Barrier::new(THREADS));
        let t_pl = Instant::now();
        std::thread::scope(|s| {
            for t in 0..THREADS {
                let cache = pl_cache.clone();
                let bar = b_pl.clone();
                s.spawn(move || {
                    bar.wait();
                    let mut acc = 0u64;
                    for i in 0..LOOKUPS_PER_THREAD {
                        let k = DescKey::from_desc(&descs[(i + t) & 7]);
                        if let Some(v) = cache.map.read().get(&k) {
                            acc = acc.wrapping_add(v.whole_size);
                        }
                    }
                    std::hint::black_box(acc);
                });
            }
        });
        let pl_ms = t_pl.elapsed().as_secs_f64() * 1e3;
        eprintln!(
            "texheap AllocCache ({THREADS}t x {LOOKUPS_PER_THREAD}): std::RwLock={std_ms:.2} ms | \
             parking_lot::RwLock={pl_ms:.2} ms ({:.2}x)",
            std_ms / pl_ms
        );

        // Part B: Real RX 9070 XT D3D12MA block-size fragmentation & placement speed (32 / 64 / 128 MiB).
        let infos: Vec<CachedAlloc> = descs.iter().map(|d| pl_cache.get_or_query(&device, d).unwrap()).collect();
        for block_mb in [32u64, 64, 128] {
            let block_bytes = block_mb << 20;
            let mut heaps: *mut std::ffi::c_void = std::ptr::null_mut();
            // SAFETY: valid device and adapter COM pointers; `heaps` receives the D3D12MA handle.
            let hr = unsafe {
                vx_d3d12ma_create(
                    device.as_raw(),
                    adapter.as_raw(),
                    block_bytes,
                    1,
                    &mut heaps,
                )
            };
            assert!(hr.is_ok() && !heaps.is_null(), "vx_d3d12ma_create failed for {block_mb} MiB");

            let mut live: Vec<ID3D12Resource> = Vec::with_capacity(600);
            let mut placed_count = 0usize;
            let mut place_ns = 0u128;
            let mut rng = 0x1234_5678u32;
            let mut next_u32 = || {
                rng ^= rng << 13;
                rng ^= rng >> 17;
                rng ^= rng << 5;
                rng
            };

            // 5 waves of allocate 250 mixed streamed textures -> evict ~55% pseudo-randomly.
            for wave in 0..5 {
                let count = if wave == 0 { 360 } else { 200 };
                for _ in 0..count {
                    let pick = (next_u32() as usize) % descs.len();
                    let d = &descs[pick];
                    let info = &infos[pick];
                    let mut tex = std::ptr::null_mut();
                    let (mut bytes, mut how, mut saved) = (0u64, 0u32, 0u64);
                    let t0 = Instant::now();
                    // SAFETY: valid D3D12MA allocator, device, and descriptor.
                    let hr = unsafe {
                        vx_d3d12ma_texture(
                            heaps,
                            device.as_raw(),
                            std::ptr::null_mut(),
                            d,
                            info.whole_size,
                            info.whole_align,
                            info.small_size,
                            info.small_align,
                            info.small_tight.into(),
                            D3D12_RESOURCE_STATE_COPY_DEST.0,
                            true.into(),
                            &mut tex,
                            &mut bytes,
                            &mut how,
                            &mut saved,
                        )
                    };
                    place_ns += t0.elapsed().as_nanos();
                    if hr.is_ok() && !tex.is_null() {
                        // SAFETY: owns the returned COM pointer.
                        live.push(unsafe { ID3D12Resource::from_raw(tex) });
                        placed_count += 1;
                    }
                }
                if wave < 4 {
                    // Evict ~55% simulating traversal mip-unload fragmentation.
                    live.retain(|_| (next_u32() % 100) >= 55);
                }
            }
            let (mut total_heaps, mut taken) = (0u64, 0u64);
            // SAFETY: valid allocator handle.
            unsafe { vx_d3d12ma_bytes(heaps, &mut total_heaps, &mut taken) };
            let free = total_heaps.saturating_sub(taken);
            let frag_pct = if total_heaps > 0 { free as f64 * 100.0 / total_heaps as f64 } else { 0.0 };
            let us_per_tex = (place_ns as f64 / 1e3) / placed_count.max(1) as f64;
            eprintln!(
                "D3D12MA block={block_mb:>3} MiB: heaps={:.1} MiB | taken={:.1} MiB | free/stranded={:.1} MiB ({frag_pct:.1}% frag) | place={us_per_tex:.1} us/tex ({placed_count} placed)",
                total_heaps as f64 / 1048576.0,
                taken as f64 / 1048576.0,
                free as f64 / 1048576.0,
            );
            drop(live);
        }
    }

    #[test]
    #[ignore = "requires a D3D12 enhanced-barrier device"]
    fn enhanced_placement_returns_piece_after_last_com_reference() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_BARRIER_LAYOUT_COPY_DEST, D3D12_FEATURE_D3D12_OPTIONS12,
            D3D12_FEATURE_DATA_D3D12_OPTIONS12, D3D12CreateDevice, ID3D12Device10,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;

        struct TestHeaps(*mut c_void);

        impl Drop for TestHeaps {
            fn drop(&mut self) {
                // SAFETY: this test owns the isolated allocator.
                unsafe {
                    vx_d3d12ma_destroy_for_test(self.0);
                }
            }
        }

        let mut device: Option<ID3D12Device> = None;

        // SAFETY: ordinary D3D12 device creation.
        unsafe {
            D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).unwrap();
        }

        let device = device.unwrap();
        let device10 = device.cast::<ID3D12Device10>().unwrap();

        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();

        // SAFETY: options has the required feature-data layout.
        unsafe {
            device
                .CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS12,
                    (&raw mut options).cast(),
                    size_of_val(&options) as u32,
                )
                .unwrap();
        }

        assert!(options.EnhancedBarriersSupported.as_bool());

        // SAFETY: obtain the adapter belonging to this device.
        let adapter: IDXGIAdapter = unsafe {
            CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
                .unwrap()
                .EnumAdapterByLuid(device.GetAdapterLuid())
                .unwrap()
        };

        let mut raw = std::ptr::null_mut();

        // SAFETY: live device and matching adapter.
        unsafe {
            vx_d3d12ma_create(device.as_raw(), adapter.as_raw(), 32 << 20, 1, &mut raw)
                .ok()
                .unwrap();
        }

        assert!(!raw.is_null());
        let heaps = TestHeaps(raw);

        let taken = || {
            let mut all = 0u64;
            let mut used = 0u64;

            // SAFETY: the isolated allocator remains live.
            unsafe {
                vx_d3d12ma_bytes(heaps.0, &mut all, &mut used);
            }

            used
        };

        let baseline = taken();

        for width in [32u64, 128, 512, 1024] {
            let d = sample_tex_desc(width, width as u32, 1, DXGI_FORMAT_R8G8B8A8_UNORM);
            let info = query_alloc_info(&device, &d).unwrap();

            for _ in 0..64 {
                let mut raw_texture = std::ptr::null_mut();
                let (mut bytes, mut how, mut saved) = (0u64, 0u32, 0u64);

                // SAFETY: valid descriptor and live COM interfaces.
                unsafe {
                    vx_d3d12ma_texture(
                        heaps.0,
                        device.as_raw(),
                        device10.as_raw(),
                        &d,
                        info.whole_size,
                        info.whole_align,
                        info.small_size,
                        info.small_align,
                        info.small_tight.into(),
                        D3D12_BARRIER_LAYOUT_COPY_DEST.0,
                        1,
                        &mut raw_texture,
                        &mut bytes,
                        &mut how,
                        &mut saved,
                    )
                    .ok()
                    .unwrap();
                }

                assert!(!raw_texture.is_null());

                // SAFETY: successful placement transferred one reference.
                let texture = unsafe { ID3D12Resource::from_raw(raw_texture) };
                let last = texture.clone();

                assert!(bytes > 0);
                assert_eq!(taken(), baseline + bytes);
                assert!(!crate::poolheap::pooled(&texture));

                drop(texture);
                assert_eq!(taken(), baseline + bytes);

                drop(last);
                assert_eq!(taken(), baseline, "allocation survived the final COM Release");
            }
        }
    }
}
