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
use std::sync::{OnceLock, RwLock};

use rustc_hash::FxHashMap;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_FEATURE, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
    D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
    D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    D3D12_RESOURCE_FLAGS, D3D12_RESOURCE_STATES, D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT,
    D3D12_TEXTURE_LAYOUT_64KB_STANDARD_SWIZZLE, D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE,
    D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12_TEXTURE_LAYOUT_UNKNOWN, ID3D12Device, ID3D12Resource,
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
    if let Ok(v) = std::env::var("VICTORYX_TIGHT_ALIGNMENT") {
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
            "placed resources: D3D12 Tight Alignment support probed (VICTORYX_TIGHT_ALIGNMENT=0 to disable)"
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
    fn vx_d3d12ma_create(device: *mut c_void, adapter: *mut c_void, block: u64, heaps: *mut *mut c_void) -> HRESULT;
    fn vx_d3d12ma_texture(
        heaps: *mut c_void,
        device: *mut c_void,
        desc: *const D3D12_RESOURCE_DESC,
        whole_size: u64,
        whole_align: u64,
        small_size: u64,
        small_align: u64,
        small_tight: i32,
        state: i32,
        grow: i32,
        texture: *mut *mut c_void,
        bytes: *mut u64,
        how: *mut u32,
        saved: *mut u64,
    ) -> HRESULT;
    fn vx_d3d12ma_bytes(heaps: *mut c_void, all: *mut u64, taken: *mut u64);
    fn vx_d3d12ma_blocks(heaps: *mut c_void, count: *mut u64, bytes: *mut u64);
}

/// The most a texture takes at the default alignment for 4 KiB placement to be
/// probed (`d3d12ma/shim.cpp` `on_4k`).
const SMALL_MOST: u64 = 128 << 10;
/// Upper bound on cached `(D3D12_RESOURCE_DESC -> allocation info)` shapes.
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
        let key = DescKey::from_desc(desc);
        if let Some(&cached) = self.map.read().unwrap_or_else(|e| e.into_inner()).get(&key) {
            return Some(cached);
        }
        let queried = query_alloc_info(device, desc)?;
        let mut map = self.map.write().unwrap_or_else(|e| e.into_inner());
        if map.len() < ALLOC_CACHE_CAP {
            map.insert(key, queried);
        }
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
/// selection ported from VODKA `88d765f7`):
/// - `BLOCK_STREAMING` (128 MiB) on cards with >= 6 GiB budget and >= 4 GiB
///   headroom to amortize driver heap creation across streaming bursts.
/// - `BLOCK_COMPACT` (32 MiB) on tighter VRAM budgets so transient streamed
///   mips empty and return heaps to WDDM sooner.
/// - `BLOCK` (64 MiB) when DXGI budget figures are unavailable.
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
        Some(f) if f.budget >= 6 << 30 && f.target().saturating_sub(f.used) >= 4 << 30 => {
            BLOCK_STREAMING
        }
        Some(_) => BLOCK_COMPACT,
        None => BLOCK,
    }
}

/// The active heap block size of the texture pools (falls back to [`BLOCK`]
/// before the allocator is initialized).
pub(crate) fn block() -> u64 {
    ALLOCATOR
        .get()
        .and_then(Option::as_ref)
        .map_or(BLOCK, |a| a.block)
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

static ALLOCATOR: OnceLock<Option<Allocator>> = OnceLock::new();

fn allocator(host: &crate::host::Host) -> Option<&'static Allocator> {
    if let Some(cached) = ALLOCATOR.get() {
        return cached.as_ref();
    }
    // Query budget before entering `OnceLock::get_or_init` to avoid any
    // re-entrancy through `cardmem::look() -> texheap::bytes()`.
    let override_mb = std::env::var("VICTORYX_TEX_BLOCK_MB").ok();
    let block = select_block_size(override_mb.as_deref(), crate::cardmem::figures(), crate::host::uma_opt());
    ALLOCATOR
        .get_or_init(|| {
            // SAFETY: plain queries and object creation; the allocator
            // holds the device and the adapter it is given.
            let made = unsafe {
                (|| -> windows::core::Result<Allocator> {
                    let adapter: IDXGIAdapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))?
                        .EnumAdapterByLuid(host.device.GetAdapterLuid())?;
                    let mut heaps = std::ptr::null_mut();
                    vx_d3d12ma_create(host.device.as_raw(), adapter.as_raw(), block, &mut heaps).ok()?;
                    Ok(Allocator { heaps, block, alloc_cache: AllocCache::default() })
                })()
            };
            match made {
                Ok(allocator) => {
                    tracing::info!(
                        "placed textures: host textures cut from D3D12 Memory Allocator's heaps of {} MB in the \
                         layer's pools, a heap made while the card's budget allows",
                        allocator.block >> 20
                    );
                    Some(allocator)
                }
                Err(e) => {
                    tracing::error!(error = %e, "placed textures: no allocator for their host textures: none is made");
                    None
                }
            }
        })
        .as_ref()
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
    let allocator = allocator(host)?;
    // SAFETY: `desc` is a whole description the caller holds.
    let desc_ref = unsafe { &*desc };
    let Some(info) = allocator.alloc_cache.get_or_query(&host.device, desc_ref) else {
        return None;
    };
    let mut texture = std::ptr::null_mut();
    let (mut bytes, mut how, mut saved) = (0u64, 0u32, 0u64);
    let grow = crate::cardmem::may_grow(allocator.block);
    // SAFETY: the allocator and the device are live; `desc` is a whole
    // description the caller holds; the out pointers are ours.
    let made = unsafe {
        vx_d3d12ma_texture(
            allocator.heaps,
            host.device.as_raw(),
            desc,
            info.whole_size,
            info.whole_align,
            info.small_size,
            info.small_align,
            info.small_tight.into(),
            state.0,
            grow.into(),
            &mut texture,
            &mut bytes,
            &mut how,
            &mut saved,
        )
    };
    if made.is_err() || texture.is_null() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::error!(
                error = %windows::core::Error::from(made),
                bytes,
                "placed textures: a host texture could not be placed in a heap: none is made (said once)"
            );
        });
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
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let (mut heaps, mut taken) = (0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe { vx_d3d12ma_bytes(allocator.heaps, &mut heaps, &mut taken) };
    Some([heaps, taken])
}

/// The pools' heaps, their count and bytes, and the bytes of all the
/// allocator's heaps (the rest are heaps of one texture); `None` before
/// the first texture. A pass over the heaps: for a line, not a frame.
pub(crate) fn blocks() -> Option<[u64; 3]> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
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
        assert_eq!(cache.map.read().unwrap().len(), descs.len());
    }

    #[test]
    fn streaming_blocks_require_budget_and_headroom() {
        let card = |budget, used| Some(crate::cardmem::Figures { budget, used, system: 8 << 30 });
        let small = card(5 << 30, 0);
        let roomy = card(7 << 30, 1 << 30);
        assert_eq!(select_block_size(None, None, false), BLOCK);
        assert_eq!(select_block_size(None, small, false), BLOCK_COMPACT);
        assert_eq!(select_block_size(None, roomy, false), BLOCK_STREAMING);
        assert_eq!(select_block_size(None, card(7 << 30, 3 << 30), false), BLOCK_COMPACT);
        assert_eq!(select_block_size(None, card(6 << 30, 8 << 30), false), BLOCK_COMPACT);
        assert_eq!(select_block_size(Some(" 8 "), roomy, false), 8 << 20);
        assert_eq!(select_block_size(Some("256"), small, false), 256 << 20);
        assert_eq!(select_block_size(Some("7"), small, false), BLOCK_COMPACT);
        assert_eq!(select_block_size(Some("257"), roomy, false), BLOCK_STREAMING);
        // UMA: shared memory is the system's too, so blocks are small; an override still wins.
        let big = Some(crate::cardmem::Figures { budget: 16 << 30, system: 16 << 30, used: 2 << 30 });
        assert_eq!(select_block_size(None, big, true), 16 << 20);
        assert_eq!(select_block_size(Some("64"), big, true), 64 << 20);
        assert_eq!(select_block_size(None, big, false), BLOCK_STREAMING);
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
}
