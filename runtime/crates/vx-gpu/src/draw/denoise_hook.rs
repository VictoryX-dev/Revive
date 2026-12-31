//! Render-graph reflection denoiser intercept and raw 1-spp passthrough for
//! opaque stochastic ray-traced reflections (`CS_SpatialFilter*` and
//! `CS_TemporalResolve*_Opaque*`).
//!
//! Translucent alpha and multi-layer water reflection resolves are intentionally
//! excluded so they keep the title's own shaders untouched.

use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Dxgi::Common::*;

use super::*;

pub(super) const SPATIAL_FILTER_STD: &str = "63381c3250b287fa";
pub(super) const SPATIAL_FILTER_WIDE: &str = "ff6fdf23ce0b9048";
pub(super) const TEMPORAL_RESOLVE2_OPAQUE: &str = "71883e40620a567a";
pub(super) const TEMPORAL_RESOLVE1_OPAQUE_A: &str = "0ffd3b911e35e7d0";
pub(super) const TEMPORAL_RESOLVE1_OPAQUE_B: &str = "6547aeeef562cc81";

/// Console GFX10 user-data SGPR indices (`s4` -> `slot = 0`, `s5` -> `slot = 1`)
/// across the title's unified compute root layout (`s[0..3]` hold SM 6.6
/// `ResourceHeap` / `SamplerHeap` base pointers).
pub(super) const GLOBAL_TABLE_UD: u32 = 4;
pub(super) const GLOBAL_TABLE_SLOT: u8 = 0;
pub(super) const PASS_TABLE_UD: u32 = 5;
pub(super) const PASS_TABLE_SLOT: u8 = 1;

// Global descriptor table (`slot = 0`) dword offsets (`byte_offset = dw * 4`,
// `dw = t252_byte_offset * 2`).
// (`688` / `0xAC0` is the `1x1` exposure SRV, NOT hardware depth.)
pub(super) const GLOBAL_GI_FLAGS_DW: u32 = 448; // 0x700 (`t209` stencil plane `.y`)
pub(super) const GLOBAL_MOTION_VECTORS_DW: u32 = 528; // 0x840 (`t210` 2D motion vectors)
pub(super) const GLOBAL_HW_DEPTH_DW: u32 = 752; // 0xBC0 (`t59` full-res hardware depth)

// Wide spatial FSSM USED and s[4:5] loads. Temporal variants share this
// global table but read t410 from s5 themselves (DW 88 R2 / 96 R1, DW 48
// in standard spatial). That processed texture is oct24 RGB + roughness A,
// not the raw gloss R + oct24 GBA consumed by the RR preparation passes.
const GLOBAL_ALBEDO_DW: u32 = 568; // t204
const GLOBAL_NORMAL_GLOSS_DW: u32 = 920; // t205
const GLOBAL_SPECULAR_DW: u32 = 664; // t206

// Spatial bilateral filter (`CS_SpatialFilter*`) pass table (`slot = 1`) dword offsets
// (`FSSM` `USED` + unpromoted `t252` loads in `63381c3250b287fa` & `ff6fdf23ce0b9048`):
// `16` (`t388`) = raw 1-spp hit distance (`float`), `32` (`t330`) = `ray_info` (`uint`),
// `40` (`t242`) = stencil / `gi_flags` (`uint` `.y`), `64` (`t387`) = raw 1-spp radiance (`float4`),
// `72` (`u31`) = spatial radiance out, `80` (`u32`) = spatial hit out.
pub(super) const SPATIAL_RAW_HIT_DW: u32 = 16; // 0x40
pub(super) const SPATIAL_RAY_INFO_DW: u32 = 32; // 0x80
pub(super) const SPATIAL_GI_FLAGS_DW: u32 = 40; // 0xA0
pub(super) const SPATIAL_RAW_RADIANCE_DW: u32 = 64; // 0x100
pub(super) const SPATIAL_OUT_RADIANCE_DW: u32 = 72; // 0x120
pub(super) const SPATIAL_OUT_HIT_DW: u32 = 80; // 0x140

const GROUP: u32 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TemporalLayout {
    /// `CS_TemporalResolve2_Opaque_FrameStatistics` (`71883e40620a567a`).
    R2,
    /// `CS_TemporalResolve1_Opaque*` (`0ffd3b911e35e7d0`, `6547aeeef562cc81`).
    R1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TemporalOffsets {
    pub ray_ids: u32,
    pub gi_flags: u32,
    pub traced: u32,
    pub written: u32,
    pub history: u32,
    pub packed_output: u32,
}

impl TemporalLayout {
    #[inline]
    pub(super) const fn offsets(self) -> TemporalOffsets {
        match self {
            TemporalLayout::R2 => TemporalOffsets {
                ray_ids: 48,        // 0xC0
                gi_flags: 56,       // 0xE0 (`t242` stencil plane `.y`)
                traced: 104,        // 0x1A0
                written: 128,       // 0x200
                history: 136,       // 0x220
                packed_output: 144, // 0x240
            },
            TemporalLayout::R1 => TemporalOffsets {
                ray_ids: 48,        // 0xC0
                gi_flags: 64,       // 0x100 (`t242` stencil plane `.y`)
                traced: 112,        // 0x1C0
                written: 136,       // 0x220
                history: 144,       // 0x240
                packed_output: 152, // 0x260
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DenoisePass {
    SpatialFilter,
    TemporalResolve(TemporalLayout),
}

/// Zero-allocation, lock-free hash classifier on the dispatch hot path.
#[inline]
pub(super) fn classify(hash: &str) -> Option<DenoisePass> {
    if hash.len() != 16 {
        return None;
    }
    match hash {
        SPATIAL_FILTER_STD | SPATIAL_FILTER_WIDE => Some(DenoisePass::SpatialFilter),
        TEMPORAL_RESOLVE2_OPAQUE => Some(DenoisePass::TemporalResolve(TemporalLayout::R2)),
        TEMPORAL_RESOLVE1_OPAQUE_A | TEMPORAL_RESOLVE1_OPAQUE_B => {
            Some(DenoisePass::TemporalResolve(TemporalLayout::R1))
        }
        _ if hash.bytes().any(|b| b.is_ascii_uppercase()) => classify_case_insensitive(hash),
        _ => None,
    }
}

#[cold]
fn classify_case_insensitive(hash: &str) -> Option<DenoisePass> {
    if hash.eq_ignore_ascii_case(SPATIAL_FILTER_STD)
        || hash.eq_ignore_ascii_case(SPATIAL_FILTER_WIDE)
    {
        Some(DenoisePass::SpatialFilter)
    } else if hash.eq_ignore_ascii_case(TEMPORAL_RESOLVE2_OPAQUE) {
        Some(DenoisePass::TemporalResolve(TemporalLayout::R2))
    } else if hash.eq_ignore_ascii_case(TEMPORAL_RESOLVE1_OPAQUE_A)
        || hash.eq_ignore_ascii_case(TEMPORAL_RESOLVE1_OPAQUE_B)
    {
        Some(DenoisePass::TemporalResolve(TemporalLayout::R1))
    } else {
        None
    }
}

/// Stamp preventing redundant back-to-back full-screen raw scatters (and WAW UAV
/// hazards) when `CS_SpatialFilter_Std` and `CS_SpatialFilter` run consecutively
/// over disjoint tile buckets of the same reflection textures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SpatialScatterKey {
    list_id: u64,
    indirect_epoch: u64,
    texture_writes: u64,
    hw_depth: usize,
    gi_flags: usize,
    ray_info: usize,
    raw_hit: usize,
    raw_radiance: usize,
    out_radiance: usize,
    out_hit: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChannelClass {
    Float,
    Uint,
}

fn resolve_table_slot_from(
    user_data: &[vx_shader::emit::UserData],
    used: &[UsedResource],
    expected_ud: u32,
    default_slot: u8,
) -> u8 {
    if let Some(u) = user_data
        .iter()
        .find(|u| u.index == expected_ud && u.root == RootType::Table)
    {
        return u.slot;
    }
    if let Some(u) = used
        .iter()
        .find(|u| u32::from(u.user_data) == expected_ud && u.root == RootType::Table)
    {
        return u.slot;
    }
    default_slot
}

fn view_handle(heap: &crate::descriptor::Heap, table: u64, offset_dwords: u32) -> Option<u64> {
    let handle = table.checked_add(u64::from(offset_dwords) * 4)?;
    (heap.handle(heap.index(handle)?)? == handle).then_some(handle)
}

#[inline]
fn is_typeless_format(fmt: u32) -> bool {
    let fam = crate::resource::family(fmt);
    fam != 0 && fam == fmt && crate::resource::family(fmt + 1) == fam
}

#[inline]
fn is_depth_only_format(fmt: u32) -> bool {
    crate::resource::DEPTH_FORMATS
        .iter()
        .any(|&(typed, _)| typed == fmt)
}

#[inline]
fn is_stencil_srv_format(fmt: DXGI_FORMAT) -> bool {
    matches!(
        fmt,
        DXGI_FORMAT_X32_TYPELESS_G8X24_UINT | DXGI_FORMAT_X24_TYPELESS_G8_UINT
    )
}

fn channel_class(fmt: DXGI_FORMAT) -> Option<ChannelClass> {
    let code = crate::resource::pc_format(fmt.0 as u32);
    if is_typeless_format(code) || is_depth_only_format(code) {
        return None;
    }
    if is_stencil_srv_format(DXGI_FORMAT(code as i32)) {
        return Some(ChannelClass::Uint);
    }
    match code {
        // Unsigned integer formats.
        3 | 7 | 12 | 17 | 25 | 30 | 36 | 42 | 50 | 57 | 62 => Some(ChannelClass::Uint),
        // Signed integer formats (not compatible with float or uint handles).
        4 | 8 | 14 | 18 | 32 | 38 | 43 | 52 | 59 | 64 => None,
        // Typed float / unorm / snorm / sRGB / depth-color-plane / shared-exponent formats.
        2
        | 6
        | 10
        | 11
        | 13
        | 16
        | 21
        | 24
        | 26
        | 28
        | 29
        | 31
        | 34
        | 35
        | 37
        | 41
        | 46
        | 49
        | 51
        | 54
        | 56
        | 58
        | 61
        | 63
        | 65
        | 67
        | 85..=88
        | 91
        | 93 => Some(ChannelClass::Float),
        _ => None,
    }
}

fn default_srv_format_for_typeless(
    typeless: DXGI_FORMAT,
    class: ChannelClass,
    is_depth_tex: bool,
) -> Option<DXGI_FORMAT> {
    match (typeless, class) {
        (DXGI_FORMAT_R32G8X24_TYPELESS, ChannelClass::Float) => {
            Some(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS)
        }
        (DXGI_FORMAT_R32G8X24_TYPELESS, ChannelClass::Uint) => {
            Some(DXGI_FORMAT_X32_TYPELESS_G8X24_UINT)
        }
        (DXGI_FORMAT_R24G8_TYPELESS, ChannelClass::Float) => {
            Some(DXGI_FORMAT_R24_UNORM_X8_TYPELESS)
        }
        (DXGI_FORMAT_R24G8_TYPELESS, ChannelClass::Uint) => Some(DXGI_FORMAT_X24_TYPELESS_G8_UINT),
        (DXGI_FORMAT_R32_TYPELESS, ChannelClass::Float) => Some(DXGI_FORMAT_R32_FLOAT),
        (DXGI_FORMAT_R16_TYPELESS, ChannelClass::Float) => Some(if is_depth_tex {
            DXGI_FORMAT_R16_UNORM
        } else {
            DXGI_FORMAT_R16_FLOAT
        }),
        (DXGI_FORMAT_R16G16_TYPELESS, ChannelClass::Float) => Some(DXGI_FORMAT_R16G16_FLOAT),
        (DXGI_FORMAT_R32G32_TYPELESS, ChannelClass::Float) => Some(DXGI_FORMAT_R32G32_FLOAT),
        (DXGI_FORMAT_R16G16B16A16_TYPELESS, ChannelClass::Float) => {
            Some(DXGI_FORMAT_R16G16B16A16_FLOAT)
        }
        (DXGI_FORMAT_R32G32B32A32_TYPELESS, ChannelClass::Float) => {
            Some(DXGI_FORMAT_R32G32B32A32_FLOAT)
        }
        (DXGI_FORMAT_R10G10B10A2_TYPELESS, ChannelClass::Float) => {
            Some(DXGI_FORMAT_R10G10B10A2_UNORM)
        }
        (DXGI_FORMAT_R8G8B8A8_TYPELESS, ChannelClass::Float) => Some(DXGI_FORMAT_R8G8B8A8_UNORM),
        (DXGI_FORMAT_B8G8R8A8_TYPELESS, ChannelClass::Float) => Some(DXGI_FORMAT_B8G8R8A8_UNORM),
        (DXGI_FORMAT_R8G8_TYPELESS, ChannelClass::Float) => Some(DXGI_FORMAT_R8G8_UNORM),
        (DXGI_FORMAT_R8_TYPELESS, ChannelClass::Float) => Some(DXGI_FORMAT_R8_UNORM),
        (DXGI_FORMAT_R32_TYPELESS, ChannelClass::Uint) => Some(DXGI_FORMAT_R32_UINT),
        (DXGI_FORMAT_R16_TYPELESS, ChannelClass::Uint) => Some(DXGI_FORMAT_R16_UINT),
        (DXGI_FORMAT_R8_TYPELESS, ChannelClass::Uint) => Some(DXGI_FORMAT_R8_UINT),
        (DXGI_FORMAT_R16G16_TYPELESS, ChannelClass::Uint) => Some(DXGI_FORMAT_R16G16_UINT),
        (DXGI_FORMAT_R32G32_TYPELESS, ChannelClass::Uint) => Some(DXGI_FORMAT_R32G32_UINT),
        (DXGI_FORMAT_R8G8_TYPELESS, ChannelClass::Uint) => Some(DXGI_FORMAT_R8G8_UINT),
        (DXGI_FORMAT_R8G8B8A8_TYPELESS, ChannelClass::Uint) => Some(DXGI_FORMAT_R8G8B8A8_UINT),
        (DXGI_FORMAT_R16G16B16A16_TYPELESS, ChannelClass::Uint) => {
            Some(DXGI_FORMAT_R16G16B16A16_UINT)
        }
        (DXGI_FORMAT_R32G32B32A32_TYPELESS, ChannelClass::Uint) => {
            Some(DXGI_FORMAT_R32G32B32A32_UINT)
        }
        (DXGI_FORMAT_R10G10B10A2_TYPELESS, ChannelClass::Uint) => {
            Some(DXGI_FORMAT_R10G10B10A2_UINT)
        }
        _ => None,
    }
}

fn depth_to_color_srv_format(fmt: DXGI_FORMAT, class: ChannelClass) -> DXGI_FORMAT {
    match (fmt, class) {
        (DXGI_FORMAT_D32_FLOAT_S8X24_UINT, ChannelClass::Float) => {
            DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS
        }
        (DXGI_FORMAT_D32_FLOAT_S8X24_UINT, ChannelClass::Uint) => {
            DXGI_FORMAT_X32_TYPELESS_G8X24_UINT
        }
        (DXGI_FORMAT_D32_FLOAT, ChannelClass::Float) => DXGI_FORMAT_R32_FLOAT,
        (DXGI_FORMAT_D24_UNORM_S8_UINT, ChannelClass::Float) => DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
        (DXGI_FORMAT_D24_UNORM_S8_UINT, ChannelClass::Uint) => DXGI_FORMAT_X24_TYPELESS_G8_UINT,
        (DXGI_FORMAT_D16_UNORM, ChannelClass::Float) => DXGI_FORMAT_R16_UNORM,
        (other, _) => other,
    }
}

fn strip_srgb(fmt: DXGI_FORMAT) -> DXGI_FORMAT {
    let code = fmt.0 as u32;
    if let Some(&(_, linear)) = crate::resource::SRGB.iter().find(|&&(s, _)| s == code) {
        DXGI_FORMAT(linear as i32)
    } else {
        fmt
    }
}

#[inline]
pub(super) fn is_half_res_pair(raw: (u32, u32), out: (u32, u32)) -> bool {
    raw.0 > 0
        && raw.1 > 0
        && out.0 >= 2
        && out.1 >= 2
        && raw != out
        && out.0.abs_diff(raw.0.saturating_mul(2)) <= 2
        && out.1.abs_diff(raw.1.saturating_mul(2)) <= 2
}

fn resolve_srv_format(
    own_fmt: DXGI_FORMAT,
    own_flags: D3D12_RESOURCE_FLAGS,
    asked_raw: u32,
    casts: &[u32],
    expected_class: ChannelClass,
) -> Option<DXGI_FORMAT> {
    if (own_flags.0 & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE.0) != 0 {
        return None;
    }
    let own = own_fmt.0 as u32;
    let is_depth_tex = (own_flags.0 & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0) != 0;
    let asked = depth_to_color_srv_format(
        DXGI_FORMAT(crate::resource::pc_format(asked_raw) as i32),
        expected_class,
    );
    let fmt = if is_typeless_format(own) {
        if asked.0 != 0 {
            if crate::resource::family(asked.0 as u32) != crate::resource::family(own) {
                return None;
            }
            asked
        } else {
            default_srv_format_for_typeless(own_fmt, expected_class, is_depth_tex)?
        }
    } else if is_depth_only_format(own) {
        let target = if asked.0 != 0 {
            asked
        } else {
            depth_to_color_srv_format(own_fmt, expected_class)
        };
        if target == own_fmt
            || (crate::resource::family(target.0 as u32) != crate::resource::family(own)
                && !casts.contains(&(target.0 as u32)))
        {
            return None;
        }
        target
    } else if asked.0 != 0 && (asked.0 as u32) != own && casts.contains(&(asked.0 as u32)) {
        asked
    } else if asked.0 != 0
        && (asked.0 as u32) != own
        && crate::resource::target_format(asked.0 as u32) != own
        && crate::resource::family(asked.0 as u32) != crate::resource::family(own)
    {
        return None;
    } else {
        own_fmt
    };
    (channel_class(fmt) == Some(expected_class)).then_some(fmt)
}

fn typed_uav_store_supported(device: &ID3D12Device, format: DXGI_FORMAT) -> bool {
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT {
        Format: format,
        ..Default::default()
    };
    // SAFETY: plain feature support query into stack struct.
    unsafe {
        device
            .CheckFeatureSupport(
                D3D12_FEATURE_FORMAT_SUPPORT,
                (&raw mut support).cast(),
                std::mem::size_of::<D3D12_FEATURE_DATA_FORMAT_SUPPORT>() as u32,
            )
            .is_ok()
            && (support.Support1.0 & D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0) != 0
    }
}

fn resolve_uav_format(
    device: &ID3D12Device,
    own_fmt: DXGI_FORMAT,
    own_flags: D3D12_RESOURCE_FLAGS,
    asked_raw: u32,
    casts: &[u32],
) -> Option<(DXGI_FORMAT, ChannelClass)> {
    if (own_flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0) == 0 {
        return None;
    }
    let own = own_fmt.0 as u32;
    if is_depth_only_format(own) {
        return None;
    }
    let asked = strip_srgb(DXGI_FORMAT(crate::resource::pc_format(asked_raw) as i32));
    let fmt = if is_typeless_format(own) {
        if asked.0 != 0 {
            if crate::resource::family(asked.0 as u32) != crate::resource::family(own) {
                return None;
            }
            asked
        } else {
            default_srv_format_for_typeless(own_fmt, ChannelClass::Float, false)?
        }
    } else if asked.0 != 0 && (asked.0 as u32) != own && casts.contains(&(asked.0 as u32)) {
        asked
    } else if asked.0 != 0
        && (asked.0 as u32) != own
        && crate::resource::target_format(asked.0 as u32) != own
        && crate::resource::family(asked.0 as u32) != crate::resource::family(own)
    {
        return None;
    } else {
        strip_srgb(own_fmt)
    };
    if is_stencil_srv_format(fmt) {
        return None;
    }
    let class = channel_class(fmt)?;
    typed_uav_store_supported(device, fmt).then_some((fmt, class))
}

struct ResolvedSrv {
    resource: usize,
    copy: Arc<crate::resource::HostTexture>,
    extent: (u32, u32),
    read_channel_y: bool,
    desc: D3D12_SHADER_RESOURCE_VIEW_DESC,
}

struct ResolvedUav {
    resource: usize,
    copy: Arc<crate::resource::HostTexture>,
    extent: (u32, u32),
    mip: u32,
    class: ChannelClass,
    format: DXGI_FORMAT,
    desc: D3D12_UNORDERED_ACCESS_VIEW_DESC,
}

fn decode_srv_words(words: &[u32; 10]) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    let mut pc = *words;
    pc[0] = crate::resource::pc_format(pc[0]);
    // SAFETY: 40 bytes matching D3D12_SHADER_RESOURCE_VIEW_DESC layout.
    unsafe {
        std::ptr::from_ref(&pc)
            .cast::<D3D12_SHADER_RESOURCE_VIEW_DESC>()
            .read_unaligned()
    }
}

fn decode_uav_words(words: &[u32; 10]) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    let mut pc = *words;
    pc[0] = crate::resource::pc_format(pc[0]);
    // SAFETY: 40 bytes matching D3D12_UNORDERED_ACCESS_VIEW_DESC layout.
    unsafe {
        std::ptr::from_ref(&pc)
            .cast::<D3D12_UNORDERED_ACCESS_VIEW_DESC>()
            .read_unaligned()
    }
}

fn safe_descriptor_view(
    heap: &crate::descriptor::Heap,
    table: u64,
    offset_dwords: u32,
) -> Option<View> {
    if heap.start == 0 {
        return None;
    }
    let handle = view_handle(heap, table, offset_dwords)?;
    if handle < 0x10000 {
        return None;
    }
    crate::descriptor::view(handle)
}

fn resolve_srv_at(
    heap: &crate::descriptor::Heap,
    table: u64,
    offset_dwords: u32,
    expected_class: ChannelClass,
) -> Option<ResolvedSrv> {
    let view = safe_descriptor_view(heap, table, offset_dwords)?;
    let view = crate::descriptor::host::placed_texture(&view).unwrap_or(view);
    let View::Shader(resource, opt_words) = view else {
        return None;
    };
    if resource == 0 {
        return None;
    }
    let copy = crate::resource::host_copy(resource as This)?;
    // SAFETY: live D3D12 texture owned by `HostTexture`.
    let tex_desc = unsafe { copy.texture.GetDesc() };
    if tex_desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || tex_desc.SampleDesc.Count != 1 {
        return None;
    }
    let (asked_raw, mip, plane, mapping) = match opt_words {
        None => (
            crate::resource::view_format(resource as This).unwrap_or(0),
            0u32,
            0u32,
            D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        ),
        Some(words) => {
            let raw = decode_srv_words(&words);
            match raw.ViewDimension {
                D3D12_SRV_DIMENSION_TEXTURE2D => {
                    // SAFETY: union variant matches ViewDimension == TEXTURE2D.
                    let t2d = unsafe { raw.Anonymous.Texture2D };
                    (
                        words[0],
                        t2d.MostDetailedMip,
                        t2d.PlaneSlice,
                        raw.Shader4ComponentMapping,
                    )
                }
                D3D12_SRV_DIMENSION_TEXTURE2DARRAY if tex_desc.DepthOrArraySize == 1 => {
                    // SAFETY: union variant matches ViewDimension == TEXTURE2DARRAY.
                    let arr = unsafe { raw.Anonymous.Texture2DArray };
                    if arr.FirstArraySlice != 0 || arr.ArraySize == 0 {
                        return None;
                    }
                    (
                        words[0],
                        arr.MostDetailedMip,
                        arr.PlaneSlice,
                        raw.Shader4ComponentMapping,
                    )
                }
                _ => return None,
            }
        }
    };
    if mip >= u32::from(tex_desc.MipLevels) || plane > 1 {
        return None;
    }
    let w = u32::try_from(tex_desc.Width.checked_shr(mip)?.max(1)).ok()?;
    let h = tex_desc.Height.checked_shr(mip)?.max(1);
    let fmt = resolve_srv_format(
        tex_desc.Format,
        tex_desc.Flags,
        asked_raw,
        copy.casts(),
        expected_class,
    )?;
    let is_stencil = is_stencil_srv_format(fmt);
    if !is_stencil && plane != 0 {
        return None;
    }
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: fmt,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: if is_stencil || expected_class == ChannelClass::Uint {
            D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING
        } else {
            mapping
        },
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MostDetailedMip: mip,
                MipLevels: 1,
                PlaneSlice: u32::from(is_stencil),
                ResourceMinLODClamp: 0.0,
            },
        },
    };
    Some(ResolvedSrv {
        resource,
        copy,
        extent: (w, h),
        read_channel_y: is_stencil,
        desc,
    })
}

fn guide_srv(
    heap: &crate::descriptor::Heap,
    table: u64,
    dw: u32,
    format: DXGI_FORMAT,
) -> Option<ResolvedSrv> {
    let srv = resolve_srv_at(heap, table, dw, ChannelClass::Float)?;
    // SAFETY: resolve_srv_at normalises the descriptor to a Texture2D.
    let mip = unsafe { srv.desc.Anonymous.Texture2D }.MostDetailedMip;
    (srv.desc.Format == format
        && srv.desc.Shader4ComponentMapping == D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING
        && mip == 0
        && srv.copy.flags() & D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0 as u32 != 0
        && srv.copy.shape() == [1, 1, 1])
    .then_some(srv)
}

fn denoise_inputs(
    heap: &crate::descriptor::Heap,
    table: u64,
) -> Option<crate::rr::gbuffer::DenoiseInputs> {
    if !crate::rr::gbuffer::direct_enabled() {
        return None;
    }
    let n = guide_srv(
        heap,
        table,
        GLOBAL_NORMAL_GLOSS_DW,
        DXGI_FORMAT_R8G8B8A8_UNORM,
    )?;
    let s = guide_srv(heap, table, GLOBAL_SPECULAR_DW, DXGI_FORMAT_R8G8B8A8_UNORM)?;
    if n.extent != s.extent || n.resource == s.resource || Arc::ptr_eq(&n.copy, &s.copy) {
        return None;
    }
    Some(crate::rr::gbuffer::DenoiseInputs {
        size: [n.extent.0, n.extent.1],
        normals: (n.resource, n.copy),
        specular: (s.resource, s.copy),
    })
}

fn resolve_uav_at(
    device: &ID3D12Device,
    heap: &crate::descriptor::Heap,
    table: u64,
    offset_dwords: u32,
) -> Option<ResolvedUav> {
    let view = safe_descriptor_view(heap, table, offset_dwords)?;
    let View::Unordered(resource, _, opt_words) = view else {
        return None;
    };
    if resource == 0 || crate::resource::depth_and_unordered(resource as This) {
        return None;
    }
    let copy = crate::resource::host_copy(resource as This)?;
    // SAFETY: live D3D12 texture owned by `HostTexture`.
    let tex_desc = unsafe { copy.texture.GetDesc() };
    if tex_desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || tex_desc.SampleDesc.Count != 1 {
        return None;
    }
    let (asked_raw, mip, plane) = match opt_words {
        None => (
            crate::resource::view_format(resource as This).unwrap_or(0),
            0u32,
            0u32,
        ),
        Some(words) => {
            let raw = decode_uav_words(&words);
            match raw.ViewDimension {
                D3D12_UAV_DIMENSION_TEXTURE2D => {
                    // SAFETY: union variant matches ViewDimension == TEXTURE2D.
                    let t2d = unsafe { raw.Anonymous.Texture2D };
                    (words[0], t2d.MipSlice, t2d.PlaneSlice)
                }
                D3D12_UAV_DIMENSION_TEXTURE2DARRAY if tex_desc.DepthOrArraySize == 1 => {
                    // SAFETY: union variant matches ViewDimension == TEXTURE2DARRAY.
                    let arr = unsafe { raw.Anonymous.Texture2DArray };
                    if arr.FirstArraySlice != 0 || arr.ArraySize == 0 {
                        return None;
                    }
                    (words[0], arr.MipSlice, arr.PlaneSlice)
                }
                _ => return None,
            }
        }
    };
    if mip >= u32::from(tex_desc.MipLevels) || plane != 0 {
        return None;
    }
    let w = u32::try_from(tex_desc.Width.checked_shr(mip)?.max(1)).ok()?;
    let h = tex_desc.Height.checked_shr(mip)?.max(1);
    let (format, class) = resolve_uav_format(
        device,
        tex_desc.Format,
        tex_desc.Flags,
        asked_raw,
        copy.casts(),
    )?;
    let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV {
                MipSlice: mip,
                PlaneSlice: 0,
            },
        },
    };
    Some(ResolvedUav {
        resource,
        copy,
        extent: (w, h),
        mip,
        class,
        format,
        desc,
    })
}

/// Lightweight 2D texture resource + extent + raw UAV view format check for FFX handoff.
fn resolve_tex2d_uav_handle(
    heap: &crate::descriptor::Heap,
    table: u64,
    offset_dwords: u32,
) -> Option<(usize, (u32, u32), i32)> {
    let view = safe_descriptor_view(heap, table, offset_dwords)?;
    let (resource, mip, view_fmt) = match view {
        View::Unordered(r, _, None) => (
            r,
            0u32,
            crate::resource::view_format(r as This).unwrap_or(0) as i32,
        ),
        View::Unordered(r, _, Some(words)) => {
            let raw = decode_uav_words(&words);
            let fmt = crate::resource::pc_format(words[0]) as i32;
            match raw.ViewDimension {
                D3D12_UAV_DIMENSION_TEXTURE2D => {
                    // SAFETY: union variant matches TEXTURE2D.
                    (r, unsafe { raw.Anonymous.Texture2D }.MipSlice, fmt)
                }
                D3D12_UAV_DIMENSION_TEXTURE2DARRAY => {
                    // SAFETY: union variant matches TEXTURE2DARRAY.
                    (r, unsafe { raw.Anonymous.Texture2DArray }.MipSlice, fmt)
                }
                _ => return None,
            }
        }
        _ => return None,
    };
    if resource == 0 {
        return None;
    }
    let copy = crate::resource::host_copy(resource as This)?;
    // SAFETY: live D3D12 texture owned by `HostTexture`.
    let desc = unsafe { copy.texture.GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.SampleDesc.Count != 1
        || mip >= u32::from(desc.MipLevels)
        || (desc.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0) == 0
    {
        return None;
    }
    let w = u32::try_from(desc.Width.checked_shr(mip)?.max(1)).ok()?;
    let h = desc.Height.checked_shr(mip)?.max(1);
    Some((resource, (w, h), view_fmt))
}

fn note_intercept_decline_once(hash: &str, why: &'static str) {
    static SEEN: Mutex<Vec<(&'static str, String)>> = Mutex::new(Vec::new());
    let mut guard = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= 16 || guard.iter().any(|(w, h)| *w == why && h == hash) {
        return;
    }
    guard.push((why, hash.to_owned()));
    #[cfg(not(test))]
    tracing::info!(
        shader = hash,
        reason = why,
        "reflection denoiser hook: pass not intercepted, keeping title shader (said once per reason)"
    );
}

/// Lightweight 2D texture resource + extent check for FFX native denoiser handoff.
fn resolve_tex2d_handle(
    heap: &crate::descriptor::Heap,
    table: u64,
    offset_dwords: u32,
    want_uav: bool,
) -> Option<(usize, (u32, u32))> {
    let view = safe_descriptor_view(heap, table, offset_dwords)?;
    let view = if want_uav {
        view
    } else {
        crate::descriptor::host::placed_texture(&view).unwrap_or(view)
    };
    let (resource, mip) = match (want_uav, view) {
        (false, View::Shader(r, None)) | (true, View::Unordered(r, _, None)) => (r, 0u32),
        (false, View::Shader(r, Some(words))) => {
            let raw = decode_srv_words(&words);
            match raw.ViewDimension {
                D3D12_SRV_DIMENSION_TEXTURE2D => {
                    // SAFETY: union variant matches TEXTURE2D.
                    (r, unsafe { raw.Anonymous.Texture2D }.MostDetailedMip)
                }
                D3D12_SRV_DIMENSION_TEXTURE2DARRAY => {
                    // SAFETY: union variant matches TEXTURE2DARRAY.
                    (r, unsafe { raw.Anonymous.Texture2DArray }.MostDetailedMip)
                }
                _ => return None,
            }
        }
        (true, View::Unordered(r, _, Some(words))) => {
            let raw = decode_uav_words(&words);
            match raw.ViewDimension {
                D3D12_UAV_DIMENSION_TEXTURE2D => {
                    // SAFETY: union variant matches TEXTURE2D.
                    (r, unsafe { raw.Anonymous.Texture2D }.MipSlice)
                }
                D3D12_UAV_DIMENSION_TEXTURE2DARRAY => {
                    // SAFETY: union variant matches TEXTURE2DARRAY.
                    (r, unsafe { raw.Anonymous.Texture2DArray }.MipSlice)
                }
                _ => return None,
            }
        }
        _ => return None,
    };
    if resource == 0 {
        return None;
    }
    let copy = crate::resource::host_copy(resource as This)?;
    // SAFETY: live D3D12 texture owned by `HostTexture`.
    let desc = unsafe { copy.texture.GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.SampleDesc.Count != 1
        || mip >= u32::from(desc.MipLevels)
    {
        return None;
    }
    if want_uav && (desc.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0) == 0 {
        return None;
    }
    let w = u32::try_from(desc.Width.checked_shr(mip)?.max(1)).ok()?;
    let h = desc.Height.checked_shr(mip)?.max(1);
    Some((resource, (w, h)))
}

const RAW_SCATTER_HLSL: &str = r#"
#define RS "RootConstants(num32BitConstants=8, b0), DescriptorTable(SRV(t0, numDescriptors=5), UAV(u0, numDescriptors=2))"
cbuffer Constants : register(b0) {
    uint out_w;
    uint out_h;
    uint raw_w;
    uint raw_h;
    uint ray_w;
    uint ray_h;
    uint hit_mode;
    uint flags;
};
Texture2D<float>  hw_depth     : register(t0);
Texture2D<uint4>  gi_flags     : register(t1);
Texture2D<uint>   ray_info     : register(t2);
Texture2D<float>  raw_hit      : register(t3);
Texture2D<float4> raw_radiance : register(t4);
RWTexture2D<float4> out_radiance : register(u0);
RWTexture2D<float4> out_hit      : register(u1);

float sanitize_f32(float x) {
    return ((asuint(x) & 0x7F800000u) != 0x7F800000u) ? x : 0.0f;
}

float4 sanitize_f32x4(float4 v) {
    return float4(
        sanitize_f32(v.x),
        sanitize_f32(v.y),
        sanitize_f32(v.z),
        sanitize_f32(v.w)
    );
}

bool ray_valid(uint rinfo) {
    return (rinfo != 0xFFFFFFFFu) && ((rinfo & (1u << 29u)) == 0u);
}

bool is_reflective_gi(uint gi) {
    return (gi != 0u) && ((gi & 4u) == 0u);
}

uint read_gi_flags(uint2 px) {
    uint4 v = gi_flags[px];
    return ((flags & 2u) != 0u) ? v.y : v.x;
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint2 px = id.xy;
    if (px.x >= out_w || px.y >= out_h) {
        return;
    }

    if (hit_mode == 1u && px.x < raw_w && px.y < raw_h) {
        uint2 rcoord = (ray_w == raw_w && ray_h == raw_h)
            ? px
            : min(px * 2u, uint2(ray_w - 1u, ray_h - 1u));
        uint rinfo = ray_info[rcoord];
        float h = ray_valid(rinfo) ? sanitize_f32(raw_hit[px]) : -1.0f;
        out_hit[px] = float4(h, 0.0f, 0.0f, 0.0f);
    }

    if (!is_reflective_gi(read_gi_flags(px))) {
        out_radiance[px] = float4(0.0f, 0.0f, 0.0f, 0.0f);
        if (hit_mode == 2u) {
            out_hit[px] = float4(-1.0f, 0.0f, 0.0f, 0.0f);
        }
        return;
    }

    if ((flags & 1u) == 0u) {
        uint2 rcoord = min(px, uint2(ray_w - 1u, ray_h - 1u));
        uint rinfo = ray_info[rcoord];
        if (!ray_valid(rinfo)) {
            out_radiance[px] = float4(0.0f, 0.0f, 0.0f, 0.0f);
            if (hit_mode == 2u) {
                out_hit[px] = float4(-1.0f, 0.0f, 0.0f, 0.0f);
            }
        } else {
            out_radiance[px] = sanitize_f32x4(raw_radiance[px]);
            if (hit_mode == 2u) {
                out_hit[px] = float4(sanitize_f32(raw_hit[px]), 0.0f, 0.0f, 0.0f);
            }
        }
        return;
    }

    float ref_depth = sanitize_f32(hw_depth[px]);
    int2 raw_max = int2(int(raw_w) - 1, int(raw_h) - 1);
    int2 base = clamp(int2(px >> 1u), int2(0, 0), raw_max);

    int sx = ((px.x & 1u) != 0u) ? 1 : -1;
    int sy = ((px.y & 1u) != 0u) ? 1 : -1;
    if (base.x + sx < 0) {
        sx = 1;
    } else if (base.x + sx > raw_max.x) {
        sx = -1;
    }
    if (base.y + sy < 0) {
        sy = 1;
    } else if (base.y + sy > raw_max.y) {
        sy = -1;
    }

    int2 offsets[4];
    offsets[0] = int2(0, 0);
    offsets[1] = int2(sx, 0);
    offsets[2] = int2(0, sy);
    offsets[3] = int2(sx, sy);

    bool found = false;
    float best_diff = 3.402823466e+38f;
    uint2 best_q = uint2(base);

    [unroll]
    for (uint i = 0u; i < 4u; ++i) {
        uint2 q = uint2(clamp(base + offsets[i], int2(0, 0), raw_max));
        uint2 rcoord = (ray_w == raw_w && ray_h == raw_h)
            ? q
            : min(q * 2u, uint2(ray_w - 1u, ray_h - 1u));
        uint rinfo = ray_info[rcoord];
        if (!ray_valid(rinfo)) {
            continue;
        }
        uint2 dcoord = min(q * 2u, uint2(out_w - 1u, out_h - 1u));
        float q_depth = sanitize_f32(hw_depth[dcoord]);
        float diff = abs(q_depth - ref_depth);
        if (!found || diff < best_diff) {
            found = true;
            best_diff = diff;
            best_q = q;
        }
    }

    if (found) {
        out_radiance[px] = sanitize_f32x4(raw_radiance[best_q]);
        if (hit_mode == 2u) {
            out_hit[px] = float4(sanitize_f32(raw_hit[best_q]), 0.0f, 0.0f, 0.0f);
        }
    } else {
        out_radiance[px] = float4(0.0f, 0.0f, 0.0f, 0.0f);
        if (hit_mode == 2u) {
            out_hit[px] = float4(-1.0f, 0.0f, 0.0f, 0.0f);
        }
    }
}
"#;

const FLAG_WRITE_HISTORY: u32 = 1 << 0;
const FLAG_PACKED_FLOAT: u32 = 1 << 1;
const FLAG_PACKED_RGB9E5: u32 = 1 << 2;
const FLAG_PACKED_F16X4_U32X2: u32 = 1 << 3;
const FLAG_PACKED_F16X4_U16X4: u32 = 1 << 4;
const FLAG_GI_CHANNEL_Y: u32 = 1 << 5;
const FLAG_SKIP_WRITTEN: u32 = 1 << 6;

const TEMPORAL_PASSTHROUGH_HLSL: &str = r#"
#define RS "RootConstants(num32BitConstants=8, b0), DescriptorTable(SRV(t0, numDescriptors=2), UAV(u0, numDescriptors=4))"
cbuffer Constants : register(b0) {
    uint out_w;
    uint out_h;
    uint traced_w;
    uint traced_h;
    uint flags;
    uint pad0;
    uint pad1;
    uint pad2;
};
Texture2D<uint4>  gi_flags : register(t0);
Texture2D<float4> traced   : register(t1);
RWTexture2D<float4> out_written  : register(u0);
RWTexture2D<float4> out_history  : register(u1);
RWTexture2D<float4> out_packed_f : register(u2);
RWTexture2D<uint4>  out_packed_u : register(u3);

float sanitize_f32(float x) {
    return ((asuint(x) & 0x7F800000u) != 0x7F800000u) ? x : 0.0f;
}

float4 sanitize_f32x4(float4 v) {
    return float4(
        sanitize_f32(v.x),
        sanitize_f32(v.y),
        sanitize_f32(v.z),
        sanitize_f32(v.w)
    );
}

uint pack_rgb9e5(float3 rgb_in) {
    float3 rgb = clamp(rgb_in, 0.0f, 65408.0f);
    float max_c = max(rgb.x, max(rgb.y, rgb.z));
    if (max_c < 2.98023224e-8f) {
        return 0u;
    }
    int exp_shared = max(-16, int(floor(log2(max_c)))) + 1 + 15;
    float denom = exp2(float(exp_shared - 15 - 9));
    int max_m = int(floor(max_c / denom + 0.5f));
    if (max_m == 512) {
        denom *= 2.0f;
        exp_shared += 1;
    }
    uint3 m = uint3(clamp(floor(rgb / denom + 0.5f), 0.0f, 511.0f));
    return (uint(exp_shared & 31) << 27u) | (m.z << 18u) | (m.y << 9u) | m.x;
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint2 px = id.xy;
    if (px.x >= out_w || px.y >= out_h) {
        return;
    }

    uint4 gi_vec = gi_flags[px];
    uint gi = ((flags & 32u) != 0u) ? gi_vec.y : gi_vec.x;
    if (gi == 0u || (gi & 4u) != 0u) {
        return;
    }
    uint2 tcoord = (traced_w == out_w && traced_h == out_h)
        ? px
        : min((px * uint2(traced_w, traced_h)) / uint2(out_w, out_h), uint2(traced_w - 1u, traced_h - 1u));
    float4 rad = sanitize_f32x4(traced[tcoord]);

    if ((flags & 64u) == 0u) {
        out_written[px] = rad;
    }

    if ((flags & 1u) != 0u) {
        out_history[px] = rad;
    }
    if ((flags & 2u) != 0u) {
        out_packed_f[px] = rad;
    } else if ((flags & 4u) != 0u) {
        out_packed_u[px] = uint4(pack_rgb9e5(rad.rgb), 0u, 0u, 0u);
    } else if ((flags & 8u) != 0u) {
        uint lo = f32tof16(rad.x) | (f32tof16(rad.y) << 16u);
        uint hi = f32tof16(rad.z) | (f32tof16(rad.w) << 16u);
        out_packed_u[px] = uint4(lo, hi, 0u, 0u);
    } else if ((flags & 16u) != 0u) {
        out_packed_u[px] = uint4(
            f32tof16(rad.x),
            f32tof16(rad.y),
            f32tof16(rad.z),
            f32tof16(rad.w)
        );
    }
}
"#;

struct ComputePass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

// SAFETY: D3D12 root signatures and compute PSOs are free-threaded immutable COM objects.
unsafe impl Send for ComputePass {}
// SAFETY: as above.
unsafe impl Sync for ComputePass {}

impl ComputePass {
    fn compile(device: &ID3D12Device, source: &str, label: &str) -> Result<ComputePass, String> {
        let code = crate::host::compile(
            source,
            windows::core::s!("main"),
            windows::core::s!("cs_5_1"),
        )
        .map_err(|e| format!("{label} HLSL compile: {e}"))?;
        // SAFETY: valid DXBC blob with embedded `[RootSignature(RS)]`.
        unsafe {
            let root: ID3D12RootSignature = device
                .CreateRootSignature(0, &code)
                .map_err(|e| format!("{label} CreateRootSignature: {e}"))?;
            let pso: ID3D12PipelineState = device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                })
                .map_err(|e| format!("{label} CreateComputePipelineState: {e}"))?;
            Ok(ComputePass { root, pso })
        }
    }
}

struct Passes {
    raw_scatter: ComputePass,
    temporal_passthrough: ComputePass,
}

impl Passes {
    fn new(device: &ID3D12Device) -> Result<Passes, String> {
        Ok(Passes {
            raw_scatter: ComputePass::compile(device, RAW_SCATTER_HLSL, "denoise raw scatter")?,
            temporal_passthrough: ComputePass::compile(
                device,
                TEMPORAL_PASSTHROUGH_HLSL,
                "denoise temporal passthrough",
            )?,
        })
    }
}

fn host_passes(device: &ID3D12Device) -> Option<&'static Passes> {
    static PASSES: OnceLock<Result<Passes, String>> = OnceLock::new();
    let res = PASSES.get_or_init(|| {
        let built = Passes::new(device);
        match &built {
            Ok(_) => tracing::info!(
                "reflection denoiser hook: 1-tap raw scatter & temporal passthrough ready"
            ),
            Err(why) => tracing::warn!("reflection denoiser hook: shader setup failed: {why}"),
        }
        built
    });
    res.as_ref().ok()
}

/// Maximum descriptors per dispatch (`5 SRVs + 2 UAVs = 7` on raw scatter;
/// `2 SRVs + 4 UAVs = 6` on temporal passthrough).
const VIEWS_PER_SLOT: u32 = 7;
const RING_INITIAL_SLOTS: usize = 12;
const RING_MAX_SLOTS: usize = 96;

struct Ring<H> {
    heap: H,
    tokens: Vec<Arc<()>>,
    next: usize,
}

impl<H> Ring<H> {
    fn new(heap: H, slots: usize) -> Ring<H> {
        Ring {
            heap,
            tokens: (0..slots).map(|_| Arc::new(())).collect(),
            next: 0,
        }
    }

    fn take(&mut self) -> Option<(usize, Arc<()>)> {
        let len = self.tokens.len();
        let slot = (0..len)
            .map(|i| (self.next + i) % len)
            .find(|&s| Arc::strong_count(&self.tokens[s]) == 1)?;
        std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
        self.next = (slot + 1) % len;
        Some((slot, self.tokens[slot].clone()))
    }
}

struct HeldRing(Option<Ring<ID3D12DescriptorHeap>>);
// SAFETY: D3D12 descriptor heaps are free-threaded; protected by `RING` mutex.
unsafe impl Send for HeldRing {}
static RING: Mutex<HeldRing> = Mutex::new(HeldRing(None));

fn create_view_heap(
    device: &ID3D12Device,
    descriptors: u32,
) -> windows::core::Result<ID3D12DescriptorHeap> {
    // SAFETY: plain shader-visible CBV/SRV/UAV heap creation.
    unsafe {
        device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: descriptors,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            ..Default::default()
        })
    }
}

fn acquire_views_slot(
    list: &HostList,
    device: &ID3D12Device,
) -> Option<(ID3D12DescriptorHeap, usize)> {
    let mut guard = RING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(r) = guard.0.as_mut()
        && let Some((slot, token)) = r.take()
    {
        list.hold(Box::new(token));
        return Some((r.heap.clone(), slot));
    }
    let next_slots = guard
        .0
        .as_ref()
        .map_or(RING_INITIAL_SLOTS, |r| r.tokens.len() * 2);
    if next_slots <= RING_MAX_SLOTS {
        let heap = create_view_heap(device, VIEWS_PER_SLOT * next_slots as u32).ok()?;
        let r = guard.0.insert(Ring::new(heap, next_slots));
        if let Some((slot, token)) = r.take() {
            list.hold(Box::new(token));
            return Some((r.heap.clone(), slot));
        }
    }
    create_view_heap(device, VIEWS_PER_SLOT)
        .ok()
        .map(|heap| (heap, 0))
}

fn write_null_tex2d_uav(
    device: &ID3D12Device,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    format: DXGI_FORMAT,
) {
    let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV::default(),
        },
    };
    // SAFETY: valid CPU handle in our descriptor heap and typed null 2D UAV description.
    unsafe {
        device.CreateUnorderedAccessView(
            None::<&ID3D12Resource>,
            None::<&ID3D12Resource>,
            Some(&desc),
            at,
        );
    }
}

struct RawScatterBind<'a> {
    hw_depth: (&'a ID3D12Resource, &'a D3D12_SHADER_RESOURCE_VIEW_DESC),
    gi_flags: (&'a ID3D12Resource, &'a D3D12_SHADER_RESOURCE_VIEW_DESC),
    ray_info: (&'a ID3D12Resource, &'a D3D12_SHADER_RESOURCE_VIEW_DESC),
    raw_hit: (&'a ID3D12Resource, &'a D3D12_SHADER_RESOURCE_VIEW_DESC),
    raw_radiance: (&'a ID3D12Resource, &'a D3D12_SHADER_RESOURCE_VIEW_DESC),
    out_radiance: (&'a ID3D12Resource, &'a D3D12_UNORDERED_ACCESS_VIEW_DESC),
    out_hit: Option<(&'a ID3D12Resource, &'a D3D12_UNORDERED_ACCESS_VIEW_DESC)>,
    out_extent: (u32, u32),
    raw_extent: (u32, u32),
    ray_extent: (u32, u32),
    hit_mode: u32,
    is_half_res: bool,
    gi_channel_y: bool,
}

fn record_raw_scatter_cmd(
    device: &ID3D12Device,
    cmd: &ID3D12GraphicsCommandList,
    pass: &ComputePass,
    heap: &ID3D12DescriptorHeap,
    slot: usize,
    b: &RawScatterBind<'_>,
) {
    // SAFETY: `heap` has at least `(slot + 1) * VIEWS_PER_SLOT` descriptors and `cmd` is open.
    unsafe {
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
            as usize;
        let base_off = slot * VIEWS_PER_SLOT as usize * step;
        let cpu_start = heap.GetCPUDescriptorHandleForHeapStart().ptr + base_off;
        let at = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: cpu_start + i * step,
        };
        device.CreateShaderResourceView(b.hw_depth.0, Some(b.hw_depth.1), at(0));
        device.CreateShaderResourceView(b.gi_flags.0, Some(b.gi_flags.1), at(1));
        device.CreateShaderResourceView(b.ray_info.0, Some(b.ray_info.1), at(2));
        device.CreateShaderResourceView(b.raw_hit.0, Some(b.raw_hit.1), at(3));
        device.CreateShaderResourceView(b.raw_radiance.0, Some(b.raw_radiance.1), at(4));
        device.CreateUnorderedAccessView(
            b.out_radiance.0,
            None::<&ID3D12Resource>,
            Some(b.out_radiance.1),
            at(5),
        );
        match b.out_hit {
            Some((res, desc)) => {
                device.CreateUnorderedAccessView(res, None::<&ID3D12Resource>, Some(desc), at(6));
            }
            None => write_null_tex2d_uav(device, at(6), DXGI_FORMAT_R32_FLOAT),
        }
        let gpu_table = D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: heap.GetGPUDescriptorHandleForHeapStart().ptr + base_off as u64,
        };
        let words: [u32; 8] = [
            b.out_extent.0,
            b.out_extent.1,
            b.raw_extent.0,
            b.raw_extent.1,
            b.ray_extent.0,
            b.ray_extent.1,
            b.hit_mode,
            u32::from(b.is_half_res) | (u32::from(b.gi_channel_y) << 1),
        ];
        cmd.SetDescriptorHeaps(&[Some(heap.clone())]);
        cmd.SetComputeRootSignature(&pass.root);
        cmd.SetPipelineState(&pass.pso);
        cmd.SetComputeRoot32BitConstants(0, 8, words.as_ptr().cast(), 0);
        cmd.SetComputeRootDescriptorTable(1, gpu_table);
        cmd.Dispatch(
            b.out_extent.0.div_ceil(GROUP),
            b.out_extent.1.div_ceil(GROUP),
            1,
        );
    }
}

struct TemporalPassthroughBind<'a> {
    gi_flags: (&'a ID3D12Resource, &'a D3D12_SHADER_RESOURCE_VIEW_DESC),
    traced: (&'a ID3D12Resource, &'a D3D12_SHADER_RESOURCE_VIEW_DESC),
    out_written: Option<(&'a ID3D12Resource, &'a D3D12_UNORDERED_ACCESS_VIEW_DESC)>,
    out_history: Option<(&'a ID3D12Resource, &'a D3D12_UNORDERED_ACCESS_VIEW_DESC)>,
    out_packed_f: Option<(&'a ID3D12Resource, &'a D3D12_UNORDERED_ACCESS_VIEW_DESC)>,
    out_packed_u: Option<(&'a ID3D12Resource, &'a D3D12_UNORDERED_ACCESS_VIEW_DESC)>,
    out_extent: (u32, u32),
    traced_extent: (u32, u32),
    flags: u32,
}

fn record_temporal_passthrough_cmd(
    device: &ID3D12Device,
    cmd: &ID3D12GraphicsCommandList,
    pass: &ComputePass,
    heap: &ID3D12DescriptorHeap,
    slot: usize,
    b: &TemporalPassthroughBind<'_>,
) {
    // SAFETY: `heap` has at least `(slot + 1) * VIEWS_PER_SLOT` descriptors and `cmd` is open.
    unsafe {
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
            as usize;
        let base_off = slot * VIEWS_PER_SLOT as usize * step;
        let cpu_start = heap.GetCPUDescriptorHandleForHeapStart().ptr + base_off;
        let at = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: cpu_start + i * step,
        };
        device.CreateShaderResourceView(b.gi_flags.0, Some(b.gi_flags.1), at(0));
        device.CreateShaderResourceView(b.traced.0, Some(b.traced.1), at(1));
        match b.out_written {
            Some((res, desc)) => {
                device.CreateUnorderedAccessView(res, None::<&ID3D12Resource>, Some(desc), at(2));
            }
            None => write_null_tex2d_uav(device, at(2), DXGI_FORMAT_R32_FLOAT),
        }
        match b.out_history {
            Some((res, desc)) => {
                device.CreateUnorderedAccessView(res, None::<&ID3D12Resource>, Some(desc), at(3));
            }
            None => write_null_tex2d_uav(device, at(3), DXGI_FORMAT_R32_FLOAT),
        }
        match b.out_packed_f {
            Some((res, desc)) => {
                device.CreateUnorderedAccessView(res, None::<&ID3D12Resource>, Some(desc), at(4));
            }
            None => write_null_tex2d_uav(device, at(4), DXGI_FORMAT_R32_FLOAT),
        }
        match b.out_packed_u {
            Some((res, desc)) => {
                device.CreateUnorderedAccessView(res, None::<&ID3D12Resource>, Some(desc), at(5));
            }
            None => write_null_tex2d_uav(device, at(5), DXGI_FORMAT_R32_UINT),
        }
        let gpu_table = D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: heap.GetGPUDescriptorHandleForHeapStart().ptr + base_off as u64,
        };
        let words: [u32; 8] = [
            b.out_extent.0,
            b.out_extent.1,
            b.traced_extent.0,
            b.traced_extent.1,
            b.flags,
            0,
            0,
            0,
        ];
        cmd.SetDescriptorHeaps(&[Some(heap.clone())]);
        cmd.SetComputeRootSignature(&pass.root);
        cmd.SetPipelineState(&pass.pso);
        cmd.SetComputeRoot32BitConstants(0, 8, words.as_ptr().cast(), 0);
        cmd.SetComputeRootDescriptorTable(1, gpu_table);
        cmd.Dispatch(
            b.out_extent.0.div_ceil(GROUP),
            b.out_extent.1.div_ceil(GROUP),
            1,
        );
    }
}

impl State {
    #[inline]
    pub(super) fn try_denoise_intercept(&mut self, list: &HostList, p: &HostPipeline) -> bool {
        let Some(stage) = p.stages.first() else {
            return false;
        };
        let Some(pass) = classify(stage.shader.hash.as_str()) else {
            return false;
        };
        self.run_denoise_intercept(list, p, pass)
    }

    #[cold]
    fn run_denoise_intercept(
        &mut self,
        list: &HostList,
        p: &HostPipeline,
        pass: DenoisePass,
    ) -> bool {
        let ffx = crate::native_denoiser::ffx_active();
        let rr = !ffx && crate::rr::bypass_title_denoiser();
        let track_dlss = !ffx && crate::rr::ready() && crate::dlss::upscaler() == crate::dlss::DLSS;
        if !ffx && !rr && !track_dlss {
            return false;
        }
        let Some(stage) = p.stages.first() else {
            return false;
        };
        let t = stage.translated();
        let global_slot = resolve_table_slot_from(
            &t.host.user_data,
            &t.used,
            GLOBAL_TABLE_UD,
            GLOBAL_TABLE_SLOT,
        );
        let pass_slot =
            resolve_table_slot_from(&t.host.user_data, &t.used, PASS_TABLE_UD, PASS_TABLE_SLOT);
        let roots = self.roots_ref(true);
        let (Some(&Root::Table(global_table)), Some(&Root::Table(pass_table))) = (
            roots.get(usize::from(global_slot)),
            roots.get(usize::from(pass_slot)),
        ) else {
            return false;
        };
        let (Some(global_heap), Some(pass_heap)) =
            (self.heap_of(global_table), self.heap_of(pass_table))
        else {
            return false;
        };
        if global_heap.samplers() || pass_heap.samplers() {
            return false;
        }
        // The wide spatial variant actually reads the raw globals. Publish
        // its complete set too, in case the subsequent temporal table omits
        // unused globals. Never bypass a shader merely to track its guides.
        if (stage.shader.hash.eq_ignore_ascii_case(SPATIAL_FILTER_WIDE)
            || (track_dlss && matches!(pass, DenoisePass::TemporalResolve(_))))
            && let Some(pair) = denoise_inputs(global_heap, global_table)
            && let Some(a) = guide_srv(
                global_heap,
                global_table,
                GLOBAL_ALBEDO_DW,
                DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
            )
            && pair.size == [a.extent.0, a.extent.1]
            && !Arc::ptr_eq(&a.copy, &pair.normals.1)
            && !Arc::ptr_eq(&a.copy, &pair.specular.1)
        {
            pair.record_with_albedo((a.resource, a.copy));
        }
        if !ffx && !rr {
            return false;
        }
        match pass {
            DenoisePass::SpatialFilter => self.intercept_spatial_filter(
                list,
                p,
                ffx,
                (global_heap, global_table),
                (pass_heap, pass_table),
            ),
            DenoisePass::TemporalResolve(layout) => self.intercept_temporal_resolve(
                list,
                p,
                ffx,
                layout,
                (global_heap, global_table),
                (pass_heap, pass_table),
            ),
        }
    }

    fn finish_intercepted_dispatch(
        &mut self,
        list: &HostList,
        p: &HostPipeline,
        foreign_state_dirty: bool,
    ) {
        if foreign_state_dirty {
            list.bump_indirect_epoch();
            self.after_foreign(list);
        }
        #[cfg(feature = "diagnostics")]
        self.note_views(list, true, None);
        order_compute_output(list, p);
        self.local_dispatched += 1;
    }

    fn intercept_spatial_filter(
        &mut self,
        list: &HostList,
        p: &HostPipeline,
        ffx: bool,
        (global_heap, global_table): (&crate::descriptor::Heap, u64),
        (pass_heap, pass_table): (&crate::descriptor::Heap, u64),
    ) -> bool {
        let stage = p.stages.first().expect("checked by caller");
        if ffx
            && let Some((raw_radiance, _)) =
                resolve_tex2d_handle(pass_heap, pass_table, SPATIAL_RAW_RADIANCE_DW, false)
        {
            let raw_hit = resolve_tex2d_handle(pass_heap, pass_table, SPATIAL_RAW_HIT_DW, false)
                .map_or(0, |(r, _)| r);
            crate::native_denoiser::stash_spatial_inputs(
                list,
                crate::native_denoiser::SpatialStash {
                    raw_radiance,
                    raw_hit,
                },
            );
        }
        let hash = stage.shader.hash.as_str();
        let Some(host) = crate::host::host() else {
            return false;
        };
        let Some(hw_depth) = resolve_srv_at(
            global_heap,
            global_table,
            GLOBAL_HW_DEPTH_DW,
            ChannelClass::Float,
        ) else {
            note_intercept_decline_once(hash, "spatial hw_depth SRV missing");
            return false;
        };
        let Some(gi_flags) = resolve_srv_at(
            pass_heap,
            pass_table,
            SPATIAL_GI_FLAGS_DW,
            ChannelClass::Uint,
        )
        .or_else(|| {
            resolve_srv_at(
                global_heap,
                global_table,
                GLOBAL_GI_FLAGS_DW,
                ChannelClass::Uint,
            )
        }) else {
            note_intercept_decline_once(hash, "spatial gi_flags SRV missing");
            return false;
        };
        let Some(ray_info) = resolve_srv_at(
            pass_heap,
            pass_table,
            SPATIAL_RAY_INFO_DW,
            ChannelClass::Uint,
        ) else {
            note_intercept_decline_once(hash, "spatial ray_info SRV missing");
            return false;
        };
        let Some(raw_hit) = resolve_srv_at(
            pass_heap,
            pass_table,
            SPATIAL_RAW_HIT_DW,
            ChannelClass::Float,
        ) else {
            note_intercept_decline_once(hash, "spatial raw_hit SRV missing");
            return false;
        };
        let Some(raw_radiance) = resolve_srv_at(
            pass_heap,
            pass_table,
            SPATIAL_RAW_RADIANCE_DW,
            ChannelClass::Float,
        ) else {
            note_intercept_decline_once(hash, "spatial raw_radiance SRV missing");
            return false;
        };
        let Some(out_radiance) =
            resolve_uav_at(&host.device, pass_heap, pass_table, SPATIAL_OUT_RADIANCE_DW)
        else {
            note_intercept_decline_once(hash, "spatial out_radiance UAV missing");
            return false;
        };
        if out_radiance.class != ChannelClass::Float {
            note_intercept_decline_once(hash, "spatial out_radiance UAV non-float");
            return false;
        }

        let out_ext = out_radiance.extent;
        let raw_ext = raw_radiance.extent;
        if out_ext.0 == 0
            || out_ext.1 == 0
            || hw_depth.extent.0 < out_ext.0
            || hw_depth.extent.1 < out_ext.1
            || gi_flags.extent.0 < out_ext.0
            || gi_flags.extent.1 < out_ext.1
            || raw_hit.extent != raw_ext
        {
            note_intercept_decline_once(hash, "spatial guide/output extent mismatch");
            return false;
        }
        let is_half_res = if raw_ext == out_ext {
            false
        } else if is_half_res_pair(raw_ext, out_ext) {
            true
        } else {
            return false;
        };
        if ray_info.extent != raw_ext && ray_info.extent != out_ext {
            return false;
        }

        let opt_hit = resolve_uav_at(&host.device, pass_heap, pass_table, SPATIAL_OUT_HIT_DW)
            .filter(|u| {
                u.class == ChannelClass::Float
                    && (u.resource != out_radiance.resource || u.mip != out_radiance.mip)
                    && (u.extent == raw_ext || u.extent == out_ext)
            });
        let hit_mode = match &opt_hit {
            None => 0u32,
            Some(u) if u.extent == out_ext => 2u32,
            Some(_) => 1u32,
        };

        let current_key = SpatialScatterKey {
            list_id: list.id(),
            indirect_epoch: list.indirect_epoch(),
            texture_writes: list.texture_writes(),
            hw_depth: hw_depth.resource,
            gi_flags: gi_flags.resource,
            ray_info: ray_info.resource,
            raw_hit: raw_hit.resource,
            raw_radiance: raw_radiance.resource,
            out_radiance: out_radiance.resource,
            out_hit: opt_hit.as_ref().map_or(0, |u| u.resource),
        };
        if self.last_spatial_scatter == Some(current_key) {
            self.finish_intercepted_dispatch(list, p, false);
            return true;
        }

        let Some(passes) = host_passes(&host.device) else {
            return false;
        };
        let Some((heap, slot)) = acquire_views_slot(list, &host.device) else {
            return false;
        };

        for tex in [
            &hw_depth.copy.texture,
            &gi_flags.copy.texture,
            &ray_info.copy.texture,
            &raw_hit.copy.texture,
            &raw_radiance.copy.texture,
            &out_radiance.copy.texture,
        ] {
            list.keep(tex);
        }
        if let Some(h) = &opt_hit {
            list.keep(&h.copy.texture);
        }
        list.keep(&heap);

        list.mark_work();
        let bind = RawScatterBind {
            hw_depth: (&hw_depth.copy.texture, &hw_depth.desc),
            gi_flags: (&gi_flags.copy.texture, &gi_flags.desc),
            ray_info: (&ray_info.copy.texture, &ray_info.desc),
            raw_hit: (&raw_hit.copy.texture, &raw_hit.desc),
            raw_radiance: (&raw_radiance.copy.texture, &raw_radiance.desc),
            out_radiance: (&out_radiance.copy.texture, &out_radiance.desc),
            out_hit: opt_hit.as_ref().map(|u| (&u.copy.texture, &u.desc)),
            out_extent: out_ext,
            raw_extent: raw_ext,
            ray_extent: ray_info.extent,
            hit_mode,
            is_half_res,
            gi_channel_y: gi_flags.read_channel_y,
        };
        record_raw_scatter_cmd(
            &host.device,
            &list.list,
            &passes.raw_scatter,
            &heap,
            slot,
            &bind,
        );

        self.finish_intercepted_dispatch(list, p, true);
        self.last_spatial_scatter = Some(SpatialScatterKey {
            indirect_epoch: list.indirect_epoch(),
            texture_writes: list.texture_writes(),
            ..current_key
        });
        true
    }

    fn intercept_temporal_resolve(
        &mut self,
        list: &HostList,
        p: &HostPipeline,
        ffx: bool,
        layout: TemporalLayout,
        (global_heap, global_table): (&crate::descriptor::Heap, u64),
        (pass_heap, pass_table): (&crate::descriptor::Heap, u64),
    ) -> bool {
        let hash = p.stages.first().map_or("", |s| s.shader.hash.as_str());
        let off = layout.offsets();
        if ffx {
            let Some((hw_depth, depth_ext)) =
                resolve_tex2d_handle(global_heap, global_table, GLOBAL_HW_DEPTH_DW, false)
            else {
                note_intercept_decline_once(hash, "temporal hw_depth SRV missing");
                return false;
            };
            let Some((motion_vectors, mv_ext)) =
                resolve_tex2d_handle(global_heap, global_table, GLOBAL_MOTION_VECTORS_DW, false)
            else {
                note_intercept_decline_once(hash, "temporal motion_vectors SRV missing");
                return false;
            };
            let Some((gi_flags, flags_ext)) =
                resolve_tex2d_handle(pass_heap, pass_table, off.gi_flags, false).or_else(|| {
                    resolve_tex2d_handle(global_heap, global_table, GLOBAL_GI_FLAGS_DW, false)
                })
            else {
                note_intercept_decline_once(hash, "temporal gi_flags SRV missing");
                return false;
            };
            let Some((fallback_traced, traced_ext)) =
                resolve_tex2d_handle(pass_heap, pass_table, off.traced, false)
            else {
                note_intercept_decline_once(hash, "temporal traced SRV missing");
                return false;
            };
            let opt_written = resolve_tex2d_uav_handle(pass_heap, pass_table, off.written);
            let opt_packed = resolve_tex2d_uav_handle(pass_heap, pass_table, off.packed_output);
            let Some(out_ext) = opt_written
                .map(|(_, ext, _)| ext)
                .or_else(|| opt_packed.map(|(_, ext, _)| ext))
            else {
                note_intercept_decline_once(
                    hash,
                    "temporal output UAV missing at both written and packed_output",
                );
                return false;
            };
            if out_ext.0 == 0
                || out_ext.1 == 0
                || depth_ext.0 < out_ext.0
                || depth_ext.1 < out_ext.1
                || mv_ext.0 < out_ext.0
                || mv_ext.1 < out_ext.1
                || flags_ext.0 < out_ext.0
                || flags_ext.1 < out_ext.1
                || (traced_ext != out_ext && !is_half_res_pair(traced_ext, out_ext))
            {
                note_intercept_decline_once(hash, "temporal guide/output extent mismatch");
                return false;
            }
            let ray_ids = resolve_tex2d_handle(pass_heap, pass_table, off.ray_ids, false)
                .filter(|&(_, ray_ext)| ray_ext == out_ext || is_half_res_pair(ray_ext, out_ext))
                .map_or(0, |(r, _)| r);
            let out_written = opt_written
                .filter(|&(_, ext, _)| ext == out_ext)
                .map_or(0, |(r, _, _)| r);
            let out_history = resolve_tex2d_uav_handle(pass_heap, pass_table, off.history)
                .filter(|&(_, ext, _)| ext == out_ext)
                .map_or(0, |(r, _, _)| r);
            let (out_packed, out_packed_uav_fmt) = opt_packed
                .filter(|&(_, ext, _)| ext == out_ext)
                .map_or((0, 0), |(r, _, fmt)| (r, fmt));

            let inputs = crate::native_denoiser::TemporalInputs {
                hw_depth,
                motion_vectors,
                gi_flags,
                ray_ids,
                fallback_traced,
                out_written,
                out_history,
                out_packed,
                out_packed_uav_fmt,
            };
            let direct = denoise_inputs(global_heap, global_table).filter(|pair| {
                pair.size == [out_ext.0, out_ext.1]
                    && [out_written, out_history, out_packed]
                        .into_iter()
                        .all(|uav| uav != pair.normals.0 && uav != pair.specular.0)
            });
            use crate::native_denoiser::Fallback;
            match crate::native_denoiser::record_ffx_reflections(list, &inputs, direct) {
                Ok(()) => {
                    self.finish_intercepted_dispatch(list, p, true);
                    return true;
                }
                Err(Fallback::StillBound) => return false,
                Err(Fallback::Rebind) => {}
            }
            // The caller bound the title pipeline before interception. Even
            // with its outputs untouched, preparation or a failed SDK call
            // can leave foreign heaps, roots and a different PSO on this list.
            // Rebind here for both Dispatch and ExecuteIndirect. A failed
            // rebind must consume the call without dispatching with stale state.
            list.bump_indirect_epoch();
            self.after_foreign(list);
            if crate::ffx::device_removed() || !self.bind(list, p, true) {
                DROPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return true;
            }
            return false;
        }

        // `rr` active: 1-tap un-blurred temporal passthrough into `written` and/or `packed_output` (+ float `history`).
        let Some(host) = crate::host::host() else {
            return false;
        };
        let Some(gi_flags) =
            resolve_srv_at(pass_heap, pass_table, off.gi_flags, ChannelClass::Uint).or_else(|| {
                resolve_srv_at(
                    global_heap,
                    global_table,
                    GLOBAL_GI_FLAGS_DW,
                    ChannelClass::Uint,
                )
            })
        else {
            note_intercept_decline_once(hash, "rr temporal gi_flags SRV missing");
            return false;
        };
        let Some(traced) = resolve_srv_at(pass_heap, pass_table, off.traced, ChannelClass::Float)
        else {
            note_intercept_decline_once(hash, "rr temporal traced SRV missing");
            return false;
        };
        let opt_written = resolve_uav_at(&host.device, pass_heap, pass_table, off.written)
            .filter(|u| u.class == ChannelClass::Float);
        let opt_packed_raw = resolve_uav_at(&host.device, pass_heap, pass_table, off.packed_output);
        let Some(out_ext) = opt_written
            .as_ref()
            .map(|u| u.extent)
            .or_else(|| opt_packed_raw.as_ref().map(|u| u.extent))
        else {
            note_intercept_decline_once(hash, "rr temporal output UAV missing");
            return false;
        };
        if out_ext.0 == 0
            || out_ext.1 == 0
            || gi_flags.extent.0 < out_ext.0
            || gi_flags.extent.1 < out_ext.1
            || (traced.extent != out_ext && !is_half_res_pair(traced.extent, out_ext))
        {
            note_intercept_decline_once(hash, "rr temporal extent mismatch");
            return false;
        }

        let distinct_from =
            |a: &ResolvedUav, b: &ResolvedUav| a.resource != b.resource || a.mip != b.mip;
        let opt_history =
            resolve_uav_at(&host.device, pass_heap, pass_table, off.history).filter(|u| {
                u.class == ChannelClass::Float
                    && u.extent == out_ext
                    && opt_written.as_ref().is_none_or(|w| distinct_from(u, w))
            });
        let opt_packed = opt_packed_raw.filter(|u| {
            u.extent == out_ext
                && opt_written.as_ref().is_none_or(|w| distinct_from(u, w))
                && opt_history.as_ref().is_none_or(|h| distinct_from(u, h))
        });

        let mut flags = 0u32;
        if opt_written.is_none() {
            flags |= FLAG_SKIP_WRITTEN;
        }
        if gi_flags.read_channel_y {
            flags |= FLAG_GI_CHANNEL_Y;
        }
        if opt_history.is_some() {
            flags |= FLAG_WRITE_HISTORY;
        }
        let mut packed_float = None;
        let mut packed_uint = None;
        if let Some(p_uav) = &opt_packed {
            match (p_uav.class, p_uav.format) {
                (ChannelClass::Float, _) => {
                    flags |= FLAG_PACKED_FLOAT;
                    packed_float = Some((&p_uav.copy.texture, &p_uav.desc));
                }
                (ChannelClass::Uint, DXGI_FORMAT_R32_UINT) => {
                    flags |= FLAG_PACKED_RGB9E5;
                    packed_uint = Some((&p_uav.copy.texture, &p_uav.desc));
                }
                (ChannelClass::Uint, DXGI_FORMAT_R32G32_UINT) => {
                    flags |= FLAG_PACKED_F16X4_U32X2;
                    packed_uint = Some((&p_uav.copy.texture, &p_uav.desc));
                }
                (ChannelClass::Uint, DXGI_FORMAT_R16G16B16A16_UINT) => {
                    flags |= FLAG_PACKED_F16X4_U16X4;
                    packed_uint = Some((&p_uav.copy.texture, &p_uav.desc));
                }
                _ => {}
            }
        }
        if opt_written.is_none() && packed_float.is_none() && packed_uint.is_none() {
            note_intercept_decline_once(hash, "rr temporal packed UAV format unsupported");
            return false;
        }

        let Some(passes) = host_passes(&host.device) else {
            return false;
        };
        let Some((heap, slot)) = acquire_views_slot(list, &host.device) else {
            return false;
        };

        for (res_id, copy) in [
            (gi_flags.resource, &gi_flags.copy),
            (traced.resource, &traced.copy),
        ] {
            if crate::resource::is_resource(res_id as This) {
                list.uses(
                    res_id as This,
                    copy,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0 as u32,
                );
            }
            list.keep(&copy.texture);
        }
        if let Some(w) = &opt_written {
            if crate::resource::is_resource(w.resource as This) {
                list.uses(
                    w.resource as This,
                    &w.copy,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS.0 as u32,
                );
            }
            list.keep(&w.copy.texture);
        }
        if let Some(h) = &opt_history {
            if crate::resource::is_resource(h.resource as This) {
                list.uses(
                    h.resource as This,
                    &h.copy,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS.0 as u32,
                );
            }
            list.keep(&h.copy.texture);
        }
        if (packed_float.is_some() || packed_uint.is_some())
            && let Some(pu) = &opt_packed
        {
            if crate::resource::is_resource(pu.resource as This) {
                list.uses(
                    pu.resource as This,
                    &pu.copy,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS.0 as u32,
                );
            }
            list.keep(&pu.copy.texture);
        }
        list.keep(&heap);

        list.mark_work();
        let bind = TemporalPassthroughBind {
            gi_flags: (&gi_flags.copy.texture, &gi_flags.desc),
            traced: (&traced.copy.texture, &traced.desc),
            out_written: opt_written.as_ref().map(|u| (&u.copy.texture, &u.desc)),
            out_history: opt_history.as_ref().map(|u| (&u.copy.texture, &u.desc)),
            out_packed_f: packed_float,
            out_packed_u: packed_uint,
            out_extent: out_ext,
            traced_extent: traced.extent,
            flags,
        };
        record_temporal_passthrough_cmd(
            &host.device,
            &list.list,
            &passes.temporal_passthrough,
            &heap,
            slot,
            &bind,
        );

        self.finish_intercepted_dispatch(list, p, true);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_classification_covers_spatial_and_opaque_temporal_and_excludes_water_and_alpha() {
        assert_eq!(
            classify("63381c3250b287fa"),
            Some(DenoisePass::SpatialFilter)
        );
        assert_eq!(
            classify("ff6fdf23ce0b9048"),
            Some(DenoisePass::SpatialFilter)
        );
        assert_eq!(
            classify("63381C3250B287FA"),
            Some(DenoisePass::SpatialFilter)
        );
        assert_eq!(
            classify("71883e40620a567a"),
            Some(DenoisePass::TemporalResolve(TemporalLayout::R2))
        );
        assert_eq!(
            classify("71883E40620A567A"),
            Some(DenoisePass::TemporalResolve(TemporalLayout::R2))
        );
        assert_eq!(
            classify("0ffd3b911e35e7d0"),
            Some(DenoisePass::TemporalResolve(TemporalLayout::R1))
        );
        assert_eq!(
            classify("6547aeeef562cc81"),
            Some(DenoisePass::TemporalResolve(TemporalLayout::R1))
        );

        // Water reflection temporal resolves must remain on title shaders.
        for water in ["9a33a94e28209a2f", "cdaa46da629ca631", "441c0b3940ddfa2d"] {
            assert_eq!(
                classify(water),
                None,
                "water resolve {water} must not be hooked"
            );
        }
        // Translucent alpha reflection temporal resolves must remain on title shaders.
        for alpha in ["34992f2b65a789a5", "1069ceb574bc92ca"] {
            assert_eq!(
                classify(alpha),
                None,
                "alpha resolve {alpha} must not be hooked"
            );
        }
        // Raytrace VBuffer trace and unrelated hashes must not be hooked.
        for other in [
            "",
            "63381c3250b287f",
            "63381c3250b287faa",
            "41d9434155880e8a",
        ] {
            assert_eq!(classify(other), None, "{other:?}");
        }
    }

    #[test]
    fn temporal_r1_and_r2_and_spatial_offsets_match_verified_bytecode() {
        assert_eq!(GLOBAL_GI_FLAGS_DW * 4, 0x700);
        assert_eq!(GLOBAL_MOTION_VECTORS_DW * 4, 0x840);
        assert_eq!(GLOBAL_HW_DEPTH_DW * 4, 0xBC0);
        assert_eq!(GLOBAL_ALBEDO_DW * 4, 0x8E0);
        assert_eq!(GLOBAL_NORMAL_GLOSS_DW * 4, 0xE60);
        assert_eq!(GLOBAL_SPECULAR_DW * 4, 0xA60);

        assert_eq!(SPATIAL_RAW_HIT_DW * 4, 0x40);
        assert_eq!(SPATIAL_RAY_INFO_DW * 4, 0x80);
        assert_eq!(SPATIAL_GI_FLAGS_DW * 4, 0xA0);
        assert_eq!(SPATIAL_RAW_RADIANCE_DW * 4, 0x100);
        assert_eq!(SPATIAL_OUT_RADIANCE_DW * 4, 0x120);
        assert_eq!(SPATIAL_OUT_HIT_DW * 4, 0x140);

        let r2 = TemporalLayout::R2.offsets();
        assert_eq!(r2.ray_ids * 4, 0xC0);
        assert_eq!(r2.gi_flags * 4, 0xE0);
        assert_eq!(r2.traced * 4, 0x1A0);
        assert_eq!(r2.written * 4, 0x200);
        assert_eq!(r2.history * 4, 0x220);
        assert_eq!(r2.packed_output * 4, 0x240);

        let r1 = TemporalLayout::R1.offsets();
        assert_eq!(r1.ray_ids * 4, 0xC0);
        assert_eq!(r1.gi_flags * 4, 0x100);
        assert_eq!(r1.traced * 4, 0x1C0);
        assert_eq!(r1.written * 4, 0x220);
        assert_eq!(r1.history * 4, 0x240);
        assert_eq!(r1.packed_output * 4, 0x260);
    }

    #[test]
    fn table_slot_lookup_reconciles_user_data_and_fssm_used_resources() {
        use vx_shader::emit::UserData;

        // 1) Explicit UserData entries (`s4 -> slot 0`, `s5 -> slot 1`).
        let ud = [
            UserData {
                index: 4,
                slot: 0,
                root: RootType::Table,
                dword: 0,
            },
            UserData {
                index: 5,
                slot: 1,
                root: RootType::Table,
                dword: 0,
            },
        ];
        assert_eq!(
            resolve_table_slot_from(&ud, &[], GLOBAL_TABLE_UD, GLOBAL_TABLE_SLOT),
            0
        );
        assert_eq!(
            resolve_table_slot_from(&ud, &[], PASS_TABLE_UD, PASS_TABLE_SLOT),
            1
        );

        // 2) ABI-promoted shaders where `UserData` omitted promoted tables:
        //    `UsedResource` still carries `user_data = 4 / 5` and `slot`.
        let used = [
            UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: GLOBAL_HW_DEPTH_DW,
                lower_bound: 0,
                stride: 0,
                dwords: 8,
                user_data: 4,
                slot: 0,
            },
            UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: SPATIAL_OUT_RADIANCE_DW,
                lower_bound: 0,
                stride: 0,
                dwords: 8,
                user_data: 5,
                slot: 1,
            },
        ];
        assert_eq!(resolve_table_slot_from(&[], &used, GLOBAL_TABLE_UD, 9), 0);
        assert_eq!(resolve_table_slot_from(&[], &used, PASS_TABLE_UD, 9), 1);

        // 3) Synthetic empty stage falls back to default slot.
        assert_eq!(
            resolve_table_slot_from(&[], &[], GLOBAL_TABLE_UD, GLOBAL_TABLE_SLOT),
            0
        );
        assert_eq!(
            resolve_table_slot_from(&[], &[], PASS_TABLE_UD, PASS_TABLE_SLOT),
            1
        );
    }

    #[test]
    fn half_res_and_format_helpers_fail_closed_on_mismatches() {
        assert!(is_half_res_pair((960, 540), (1920, 1080)));
        assert!(is_half_res_pair((1280, 720), (2560, 1440)));
        assert!(is_half_res_pair((683, 384), (1366, 768)));
        assert!(!is_half_res_pair((1920, 1080), (1920, 1080)));
        assert!(!is_half_res_pair((0, 540), (1920, 1080)));
        assert!(!is_half_res_pair((480, 270), (1920, 1080)));

        // Typeless depth -> color/stencil SRV plane resolution.
        assert_eq!(
            resolve_srv_format(
                DXGI_FORMAT_R32G8X24_TYPELESS,
                D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
                DXGI_FORMAT_D32_FLOAT_S8X24_UINT.0 as u32,
                &[],
                ChannelClass::Float,
            ),
            Some(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS)
        );
        assert_eq!(
            resolve_srv_format(
                DXGI_FORMAT_R32G8X24_TYPELESS,
                D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
                0,
                &[],
                ChannelClass::Uint,
            ),
            Some(DXGI_FORMAT_X32_TYPELESS_G8X24_UINT)
        );
        assert_eq!(
            resolve_srv_format(
                DXGI_FORMAT_R32G8X24_TYPELESS,
                D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
                DXGI_FORMAT_D32_FLOAT_S8X24_UINT.0 as u32,
                &[],
                ChannelClass::Uint,
            ),
            Some(DXGI_FORMAT_X32_TYPELESS_G8X24_UINT)
        );
        assert_eq!(
            resolve_srv_format(
                DXGI_FORMAT_R32G8X24_TYPELESS,
                D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
                DXGI_FORMAT_X32_TYPELESS_G8X24_UINT.0 as u32,
                &[],
                ChannelClass::Uint,
            ),
            Some(DXGI_FORMAT_X32_TYPELESS_G8X24_UINT)
        );
        assert_eq!(
            resolve_srv_format(
                DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
                D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
                0,
                &[],
                ChannelClass::Uint,
            ),
            Some(DXGI_FORMAT_X32_TYPELESS_G8X24_UINT)
        );
        assert_eq!(
            resolve_srv_format(
                DXGI_FORMAT_R24G8_TYPELESS,
                D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
                0,
                &[],
                ChannelClass::Uint,
            ),
            Some(DXGI_FORMAT_X24_TYPELESS_G8_UINT)
        );
        assert_eq!(
            resolve_srv_format(
                DXGI_FORMAT_D24_UNORM_S8_UINT,
                D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
                0,
                &[],
                ChannelClass::Uint,
            ),
            Some(DXGI_FORMAT_X24_TYPELESS_G8_UINT)
        );
        assert_eq!(
            resolve_srv_format(
                DXGI_FORMAT_R32G8X24_TYPELESS,
                D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
                DXGI_FORMAT_X32_TYPELESS_G8X24_UINT.0 as u32,
                &[],
                ChannelClass::Float,
            ),
            None
        );
        assert_eq!(
            resolve_srv_format(
                DXGI_FORMAT_R16_TYPELESS,
                D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
                0,
                &[],
                ChannelClass::Float,
            ),
            Some(DXGI_FORMAT_R16_UNORM)
        );
        // Channel class mismatch (float texture bound where uint giFlags/rayInfo expected) fails closed.
        assert_eq!(
            resolve_srv_format(
                DXGI_FORMAT_R16G16B16A16_FLOAT,
                D3D12_RESOURCE_FLAG_NONE,
                0,
                &[],
                ChannelClass::Uint,
            ),
            None
        );
        assert_eq!(
            resolve_srv_format(
                DXGI_FORMAT_R8_UINT,
                D3D12_RESOURCE_FLAG_NONE,
                0,
                &[],
                ChannelClass::Uint,
            ),
            Some(DXGI_FORMAT_R8_UINT)
        );
        // DENY_SHADER_RESOURCE fails closed.
        assert_eq!(
            resolve_srv_format(
                DXGI_FORMAT_R32_FLOAT,
                D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE,
                0,
                &[],
                ChannelClass::Float,
            ),
            None
        );

        // View-handle bounds check rejects out-of-heap or unaligned handles.
        let heap = crate::descriptor::test_view_heap();
        let table = heap.end() - 32 - 144 * 4;
        for offset in [SPATIAL_RAY_INFO_DW, SPATIAL_OUT_HIT_DW, 144] {
            assert_eq!(
                view_handle(&heap, table, offset),
                Some(table + u64::from(offset) * 4)
            );
        }
        assert_eq!(view_handle(&heap, table + 28, 144), None);
        assert_eq!(view_handle(&heap, table + 32, 144), None);
        assert_eq!(view_handle(&heap, heap.start, GLOBAL_GI_FLAGS_DW), None);
        assert_eq!(view_handle(&heap, u64::MAX - 3, 16), None);
    }

    #[test]
    fn float_and_uint_packed_formats_classify_without_overlap() {
        assert_eq!(
            channel_class(DXGI_FORMAT_R16G16B16A16_FLOAT),
            Some(ChannelClass::Float)
        );
        assert_eq!(
            channel_class(DXGI_FORMAT_R11G11B10_FLOAT),
            Some(ChannelClass::Float)
        );
        assert_eq!(
            channel_class(DXGI_FORMAT_R32_UINT),
            Some(ChannelClass::Uint)
        );
        assert_eq!(
            channel_class(DXGI_FORMAT_R32G32_UINT),
            Some(ChannelClass::Uint)
        );
        assert_eq!(
            channel_class(DXGI_FORMAT_R16G16B16A16_UINT),
            Some(ChannelClass::Uint)
        );
        assert_eq!(
            channel_class(DXGI_FORMAT_X32_TYPELESS_G8X24_UINT),
            Some(ChannelClass::Uint)
        );
        assert_eq!(
            channel_class(DXGI_FORMAT_X24_TYPELESS_G8_UINT),
            Some(ChannelClass::Uint)
        );
        assert!(!is_depth_only_format(
            DXGI_FORMAT_X32_TYPELESS_G8X24_UINT.0 as u32
        ));
        assert!(!is_depth_only_format(
            DXGI_FORMAT_X24_TYPELESS_G8_UINT.0 as u32
        ));
        assert!(is_depth_only_format(
            DXGI_FORMAT_D32_FLOAT_S8X24_UINT.0 as u32
        ));
        assert!(is_depth_only_format(DXGI_FORMAT_D24_UNORM_S8_UINT.0 as u32));
        // Typeless, depth-only, and signed-int formats are never classified as float or uint UAVs.
        assert_eq!(channel_class(DXGI_FORMAT_R32_TYPELESS), None);
        assert_eq!(channel_class(DXGI_FORMAT_D32_FLOAT), None);
        assert_eq!(channel_class(DXGI_FORMAT_R32_SINT), None);
    }

    #[test]
    fn fallback_safety_rejects_unmapped_views_and_clears_scatter_dedup_on_state_clear() {
        let heap = crate::descriptor::test_view_heap();
        // Empty descriptor slot returns `None` without panicking or mutating state.
        assert!(
            resolve_srv_at(&heap, heap.start, SPATIAL_RAY_INFO_DW, ChannelClass::Uint).is_none()
        );
        assert!(resolve_tex2d_handle(&heap, heap.start, SPATIAL_RAW_RADIANCE_DW, false).is_none());
        assert!(resolve_tex2d_handle(&heap, heap.start, SPATIAL_OUT_RADIANCE_DW, true).is_none());

        // `State::clear()` resets `last_spatial_scatter` while keeping existing state intact.
        let mut state = Box::<State>::default();
        state.host_pipeline = 0x1234;
        state.host_roots = [0x11, 0x22];
        state.last_spatial_scatter = Some(SpatialScatterKey {
            list_id: 7,
            indirect_epoch: 3,
            texture_writes: 1,
            hw_depth: 10,
            gi_flags: 20,
            ray_info: 30,
            raw_hit: 40,
            raw_radiance: 50,
            out_radiance: 60,
            out_hit: 0,
        });
        state.clear();
        assert!(state.last_spatial_scatter.is_none());
    }

    #[test]
    fn gpu_raw_scatter_and_temporal_passthrough_run_on_d3d12() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
        use windows::core::Interface;

        // SAFETY: standalone D3D12 device, queue, fence, textures, and readback buffers
        // are waited on to full GPU completion before unmapping or dropping.
        // Note: never call `ID3D12Debug::EnableDebugLayer()` mid-process in `--lib` tests,
        // because DXGI removes any already-created `crate::host::host()` device on sibling threads.
        unsafe {
            let mut dev_opt: Option<ID3D12Device> = None;
            D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev_opt)
                .expect("D3D12 hardware device");
            let device = dev_opt.expect("D3D12 device");
            let info_queue: Option<ID3D12InfoQueue> = device.cast().ok();
            if let Some(iq) = &info_queue {
                let _ = iq.ClearStoredMessages();
            }

            let passes = Passes::new(&device).expect("compile raw scatter & temporal passthrough");
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .expect("direct queue");
            let allocator: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .expect("command allocator");
            let cmd: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
                .expect("command list");
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("fence");
            let event = CreateEventW(None, false, false, None).expect("fence event");
            let mut fence_val = 0u64;

            let view_heap = create_view_heap(&device, VIEWS_PER_SLOT * 6).expect("view heap");

            fn make_buffer(
                device: &ID3D12Device,
                heap_type: D3D12_HEAP_TYPE,
                bytes: u64,
                state: D3D12_RESOURCE_STATES,
            ) -> ID3D12Resource {
                let mut out: Option<ID3D12Resource> = None;
                unsafe {
                    device
                        .CreateCommittedResource(
                            &D3D12_HEAP_PROPERTIES {
                                Type: heap_type,
                                ..Default::default()
                            },
                            D3D12_HEAP_FLAG_NONE,
                            &D3D12_RESOURCE_DESC {
                                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                                Width: bytes,
                                Height: 1,
                                DepthOrArraySize: 1,
                                MipLevels: 1,
                                SampleDesc: DXGI_SAMPLE_DESC {
                                    Count: 1,
                                    Quality: 0,
                                },
                                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                                ..Default::default()
                            },
                            state,
                            None,
                            &mut out,
                        )
                        .expect("buffer");
                }
                out.unwrap()
            }

            fn make_tex2d(
                device: &ID3D12Device,
                w: u32,
                h: u32,
                format: DXGI_FORMAT,
                uav: bool,
                state: D3D12_RESOURCE_STATES,
            ) -> ID3D12Resource {
                let mut out: Option<ID3D12Resource> = None;
                unsafe {
                    device
                        .CreateCommittedResource(
                            &D3D12_HEAP_PROPERTIES {
                                Type: D3D12_HEAP_TYPE_DEFAULT,
                                ..Default::default()
                            },
                            D3D12_HEAP_FLAG_NONE,
                            &D3D12_RESOURCE_DESC {
                                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                                Width: u64::from(w),
                                Height: h,
                                DepthOrArraySize: 1,
                                MipLevels: 1,
                                Format: format,
                                SampleDesc: DXGI_SAMPLE_DESC {
                                    Count: 1,
                                    Quality: 0,
                                },
                                Flags: if uav {
                                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
                                } else {
                                    D3D12_RESOURCE_FLAG_NONE
                                },
                                ..Default::default()
                            },
                            state,
                            None,
                            &mut out,
                        )
                        .expect("tex2d");
                }
                out.unwrap()
            }

            fn transition(
                cmd: &ID3D12GraphicsCommandList,
                res: &ID3D12Resource,
                before: D3D12_RESOURCE_STATES,
                after: D3D12_RESOURCE_STATES,
            ) {
                let barrier = D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                    Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: D3D12_RESOURCE_BARRIER_0 {
                        Transition: std::mem::ManuallyDrop::new(
                            D3D12_RESOURCE_TRANSITION_BARRIER {
                                pResource: unsafe { std::mem::transmute_copy(res) },
                                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                                StateBefore: before,
                                StateAfter: after,
                            },
                        ),
                    },
                };
                unsafe { cmd.ResourceBarrier(&[barrier]) };
            }

            fn upload_tex2d(
                device: &ID3D12Device,
                cmd: &ID3D12GraphicsCommandList,
                w: u32,
                h: u32,
                format: DXGI_FORMAT,
                bpp: usize,
                rows: &[u8],
            ) -> (ID3D12Resource, ID3D12Resource) {
                let tex = make_tex2d(device, w, h, format, false, D3D12_RESOURCE_STATE_COPY_DEST);
                let pitch = (w as usize * bpp)
                    .next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT as usize);
                let total = pitch * h as usize;
                let upload = make_buffer(
                    device,
                    D3D12_HEAP_TYPE_UPLOAD,
                    total as u64,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                );
                unsafe {
                    let mut ptr = std::ptr::null_mut();
                    upload.Map(0, None, Some(&mut ptr)).expect("map upload");
                    let dst = std::slice::from_raw_parts_mut(ptr.cast::<u8>(), total);
                    dst.fill(0);
                    let row_bytes = w as usize * bpp;
                    for y in 0..h as usize {
                        dst[y * pitch..y * pitch + row_bytes]
                            .copy_from_slice(&rows[y * row_bytes..(y + 1) * row_bytes]);
                    }
                    upload.Unmap(0, None);

                    let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&tex),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            SubresourceIndex: 0,
                        },
                    };
                    let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&upload),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                Offset: 0,
                                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                    Format: format,
                                    Width: w,
                                    Height: h,
                                    Depth: 1,
                                    RowPitch: pitch as u32,
                                },
                            },
                        },
                    };
                    cmd.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
                }
                transition(
                    cmd,
                    &tex,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                );
                (tex, upload)
            }

            fn srv_2d_plane(
                format: DXGI_FORMAT,
                plane_slice: u32,
            ) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
                D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: format,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV {
                            MipLevels: 1,
                            PlaneSlice: plane_slice,
                            ..Default::default()
                        },
                    },
                }
            }

            fn srv_2d(format: DXGI_FORMAT) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
                srv_2d_plane(format, 0)
            }

            fn uav_2d(format: DXGI_FORMAT) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
                D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: format,
                    ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_UAV::default(),
                    },
                }
            }

            fn readback_tex2d(
                device: &ID3D12Device,
                cmd: &ID3D12GraphicsCommandList,
                tex: &ID3D12Resource,
                w: u32,
                h: u32,
                format: DXGI_FORMAT,
                bpp: usize,
            ) -> (ID3D12Resource, usize) {
                transition(
                    cmd,
                    tex,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                );
                let pitch = (w as usize * bpp)
                    .next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT as usize);
                let rb = make_buffer(
                    device,
                    D3D12_HEAP_TYPE_READBACK,
                    (pitch * h as usize) as u64,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                );
                unsafe {
                    let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&rb),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                Offset: 0,
                                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                    Format: format,
                                    Width: w,
                                    Height: h,
                                    Depth: 1,
                                    RowPitch: pitch as u32,
                                },
                            },
                        },
                    };
                    let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(tex),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            SubresourceIndex: 0,
                        },
                    };
                    cmd.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
                }
                (rb, pitch)
            }

            // =========================================================================
            // CASE 1: Full-Res (4x4) 1-Tap Raw Scatter CS:
            //   - (0,0): reflective stencil (`1 != 0 && (1 & 4) == 0`), valid ray, radiance (1.5, 2.5, 3.5, 1.0), hit 7.25 -> copied 1:1
            //   - (1,0): bit 2 set (`(6 & 4) != 0`) -> masked to (0, 0, 0, 0) & hit -1
            //   - (2,0): NOT_TRACED bit 29 set -> masked to (0, 0, 0, 0) & hit -1
            //   - (3,0): ray_info == 0xFFFF_FFFF -> masked to (0, 0, 0, 0) & hit -1
            //   - (0,1): valid ray with [NaN, +Inf, -Inf, 4.0] & NaN hit -> sanitized to [0, 0, 0, 4.0] & hit 0
            //   - (1,1): sky stencil (`0`) -> masked to (0, 0, 0, 0) & hit -1
            // =========================================================================
            let mut depth_1 = vec![0.5f32; 16];
            depth_1[0] = 0.8;
            let mut flags_1 = vec![2u32; 16]; // active reflective opaque stencil (`!= 0 && (& 4) == 0`)
            flags_1[1] = 6u32; // bit 2 set -> excluded!
            flags_1[5] = 0u32; // sky (`0`) -> excluded!
            let mut ray_1 = vec![0x8000_0123u32; 16];
            ray_1[2] = 1u32 << 29; // NOT_TRACED!
            ray_1[3] = 0xFFFF_FFFFu32; // no ray!
            let mut hit_1 = vec![5.0f32; 16];
            hit_1[0] = 7.25;
            hit_1[4] = f32::NAN;
            let mut rad_1 = vec![[1.0f32, 2.0, 3.0, 1.0]; 16];
            rad_1[0] = [1.5, 2.5, 3.5, 1.0];
            rad_1[1] = [99.0, 99.0, 99.0, 1.0];
            rad_1[2] = [88.0, 88.0, 88.0, 1.0];
            rad_1[3] = [77.0, 77.0, 77.0, 1.0];
            rad_1[4] = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 4.0];

            let as_bytes_f32 = |s: &[f32]| {
                std::slice::from_raw_parts(s.as_ptr().cast::<u8>(), std::mem::size_of_val(s))
            };
            let as_bytes_u32 = |s: &[u32]| {
                std::slice::from_raw_parts(s.as_ptr().cast::<u8>(), std::mem::size_of_val(s))
            };
            let as_bytes_f32x4 = |s: &[[f32; 4]]| {
                std::slice::from_raw_parts(s.as_ptr().cast::<u8>(), std::mem::size_of_val(s))
            };

            let (t_depth_1, _u0) = upload_tex2d(
                &device,
                &cmd,
                4,
                4,
                DXGI_FORMAT_R32_FLOAT,
                4,
                as_bytes_f32(&depth_1),
            );
            let (t_flags_1, _u1) = upload_tex2d(
                &device,
                &cmd,
                4,
                4,
                DXGI_FORMAT_R32_UINT,
                4,
                as_bytes_u32(&flags_1),
            );
            let (t_ray_1, _u2) = upload_tex2d(
                &device,
                &cmd,
                4,
                4,
                DXGI_FORMAT_R32_UINT,
                4,
                as_bytes_u32(&ray_1),
            );
            let (t_hit_1, _u3) = upload_tex2d(
                &device,
                &cmd,
                4,
                4,
                DXGI_FORMAT_R32_FLOAT,
                4,
                as_bytes_f32(&hit_1),
            );
            let (t_rad_1, _u4) = upload_tex2d(
                &device,
                &cmd,
                4,
                4,
                DXGI_FORMAT_R32G32B32A32_FLOAT,
                16,
                as_bytes_f32x4(&rad_1),
            );
            let t_out_rad_1 = make_tex2d(
                &device,
                4,
                4,
                DXGI_FORMAT_R32G32B32A32_FLOAT,
                true,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let t_out_hit_1 = make_tex2d(
                &device,
                4,
                4,
                DXGI_FORMAT_R32_FLOAT,
                true,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );

            record_raw_scatter_cmd(
                &device,
                &cmd,
                &passes.raw_scatter,
                &view_heap,
                0,
                &RawScatterBind {
                    hw_depth: (&t_depth_1, &srv_2d(DXGI_FORMAT_R32_FLOAT)),
                    gi_flags: (&t_flags_1, &srv_2d(DXGI_FORMAT_R32_UINT)),
                    ray_info: (&t_ray_1, &srv_2d(DXGI_FORMAT_R32_UINT)),
                    raw_hit: (&t_hit_1, &srv_2d(DXGI_FORMAT_R32_FLOAT)),
                    raw_radiance: (&t_rad_1, &srv_2d(DXGI_FORMAT_R32G32B32A32_FLOAT)),
                    out_radiance: (&t_out_rad_1, &uav_2d(DXGI_FORMAT_R32G32B32A32_FLOAT)),
                    out_hit: Some((&t_out_hit_1, &uav_2d(DXGI_FORMAT_R32_FLOAT))),
                    out_extent: (4, 4),
                    raw_extent: (4, 4),
                    ray_extent: (4, 4),
                    hit_mode: 2,
                    is_half_res: false,
                    gi_channel_y: false,
                },
            );
            let (rb_rad_1, pitch_rad_1) = readback_tex2d(
                &device,
                &cmd,
                &t_out_rad_1,
                4,
                4,
                DXGI_FORMAT_R32G32B32A32_FLOAT,
                16,
            );
            let (rb_hit_1, pitch_hit_1) =
                readback_tex2d(&device, &cmd, &t_out_hit_1, 4, 4, DXGI_FORMAT_R32_FLOAT, 4);

            // =========================================================================
            // CASE 2: Half-Res (4x4 raw -> 8x8 out) 2x2 Nearest-Depth Pick (ZERO BLUR):
            //   Half-res texel (0,0) = [10, 0, 0, 1] at depth 0.10 (background)
            //   Half-res texel (1,0) = [0, 20, 0, 1] at depth 0.90 (foreground)
            //   Full-res pixel (1,0) sits in quad (0,0) on the foreground edge (depth 0.88):
            //     -> nearest depth in 2x2 {(0,0)@0.10, (1,0)@0.90, ...} is (1,0)@0.90!
            //     -> must output EXACT [0, 20, 0, 1] with zero spatial averaging!
            //   Half-res texel (0,2) is NOT_TRACED (bit 29), neighbor (1,2) = [0, 0, 30, 1] @ depth 0.40:
            //     -> full-res pixel (1,4) @ depth 0.40 skips NOT_TRACED (0,2) and picks (1,2) = [0, 0, 30, 1]!
            // =========================================================================
            let mut depth_2 = vec![0.10f32; 64];
            // Foreground column x = 2..4 in top rows (`q = (1,0)` at `(2,0)` has depth `0.90`):
            for y in 0..2 {
                for x in 2..4 {
                    depth_2[y * 8 + x] = 0.90;
                }
            }
            // Edge pixel `(1, 0)` inside quad `(0, 0)` belongs to foreground (`0.88` -> closest to `0.90`!):
            depth_2[1] = 0.88;
            // Row y = 4..6 (`q.y = 2`) has depth `0.40`:
            for y in 4..6 {
                for x in 0..4 {
                    depth_2[y * 8 + x] = 0.40;
                }
            }

            let mut flags_2 = vec![1u32; 64];
            flags_2[7] = 0u32; // `(7, 0)` has `giFlags == 0` -> must output 0!
            flags_2[6] = 4u32; // `(6, 0)` has `(giFlags & 4) != 0` -> must output 0!

            let mut ray_2 = vec![0x8000_0001u32; 16];
            ray_2[2 * 4 + 0] = 1u32 << 29; // `q = (0, 2)` is NOT_TRACED!

            let hit_2 = vec![3.5f32; 16];
            let mut rad_2 = vec![[1.0f32, 1.0, 1.0, 1.0]; 16];
            rad_2[0] = [10.0, 0.0, 0.0, 1.0]; // q = (0, 0)
            rad_2[1] = [0.0, 20.0, 0.0, 1.0]; // q = (1, 0)
            rad_2[2 * 4 + 0] = [999.0, 999.0, 999.0, 1.0]; // q = (0, 2) NOT_TRACED
            rad_2[2 * 4 + 1] = [0.0, 0.0, 30.0, 1.0]; // q = (1, 2) valid neighbor

            let (t_depth_2, _u5) = upload_tex2d(
                &device,
                &cmd,
                8,
                8,
                DXGI_FORMAT_R32_FLOAT,
                4,
                as_bytes_f32(&depth_2),
            );
            let (t_flags_2, _u6) = upload_tex2d(
                &device,
                &cmd,
                8,
                8,
                DXGI_FORMAT_R32_UINT,
                4,
                as_bytes_u32(&flags_2),
            );
            let (t_ray_2, _u7) = upload_tex2d(
                &device,
                &cmd,
                4,
                4,
                DXGI_FORMAT_R32_UINT,
                4,
                as_bytes_u32(&ray_2),
            );
            let (t_hit_2, _u8) = upload_tex2d(
                &device,
                &cmd,
                4,
                4,
                DXGI_FORMAT_R32_FLOAT,
                4,
                as_bytes_f32(&hit_2),
            );
            let (t_rad_2, _u9) = upload_tex2d(
                &device,
                &cmd,
                4,
                4,
                DXGI_FORMAT_R32G32B32A32_FLOAT,
                16,
                as_bytes_f32x4(&rad_2),
            );
            let t_out_rad_2 = make_tex2d(
                &device,
                8,
                8,
                DXGI_FORMAT_R32G32B32A32_FLOAT,
                true,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            // Half-res texel-rate `dw=80` hit UAV (`4x4` float UAV while `out_radiance` is `8x8`!):
            let t_out_hit_2 = make_tex2d(
                &device,
                4,
                4,
                DXGI_FORMAT_R32_FLOAT,
                true,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );

            record_raw_scatter_cmd(
                &device,
                &cmd,
                &passes.raw_scatter,
                &view_heap,
                1,
                &RawScatterBind {
                    hw_depth: (&t_depth_2, &srv_2d(DXGI_FORMAT_R32_FLOAT)),
                    gi_flags: (&t_flags_2, &srv_2d(DXGI_FORMAT_R32_UINT)),
                    ray_info: (&t_ray_2, &srv_2d(DXGI_FORMAT_R32_UINT)),
                    raw_hit: (&t_hit_2, &srv_2d(DXGI_FORMAT_R32_FLOAT)),
                    raw_radiance: (&t_rad_2, &srv_2d(DXGI_FORMAT_R32G32B32A32_FLOAT)),
                    out_radiance: (&t_out_rad_2, &uav_2d(DXGI_FORMAT_R32G32B32A32_FLOAT)),
                    out_hit: Some((&t_out_hit_2, &uav_2d(DXGI_FORMAT_R32_FLOAT))),
                    out_extent: (8, 8),
                    raw_extent: (4, 4),
                    ray_extent: (4, 4),
                    hit_mode: 1,
                    is_half_res: true,
                    gi_channel_y: false,
                },
            );
            let (rb_rad_2, pitch_rad_2) = readback_tex2d(
                &device,
                &cmd,
                &t_out_rad_2,
                8,
                8,
                DXGI_FORMAT_R32G32B32A32_FLOAT,
                16,
            );
            let (rb_hit_2, pitch_hit_2) =
                readback_tex2d(&device, &cmd, &t_out_hit_2, 4, 4, DXGI_FORMAT_R32_FLOAT, 4);

            // =========================================================================
            // CASE 3: 1-Tap Temporal Passthrough CS (4x4):
            //   Writes un-blurred `traced` into `written` + `history` + uint RGB9E5 `packed_output`
            //   where `gi != 0 && (gi & 4) == 0`, leaving `gi == 0 || (gi & 4) != 0` untouched,
            //   and sanitizing NaN/Inf.
            // =========================================================================
            let mut flags_3 = vec![2u8; 16];
            flags_3[1] = 4u8; // bit 2 set -> excluded!
            flags_3[3] = 0u8; // sky (`0`) -> excluded!
            let mut traced_3 = vec![[0.5f32, 1.0, 2.0, 1.0]; 16];
            traced_3[0] = [4.0, 2.0, 1.0, 1.0];
            traced_3[1] = [50.0, 50.0, 50.0, 1.0];
            traced_3[2] = [f32::NAN, 3.0, f32::INFINITY, 1.0];

            let (t_flags_3, _u10) =
                upload_tex2d(&device, &cmd, 4, 4, DXGI_FORMAT_R8_UINT, 1, &flags_3);
            let (t_traced_3, _u11) = upload_tex2d(
                &device,
                &cmd,
                4,
                4,
                DXGI_FORMAT_R32G32B32A32_FLOAT,
                16,
                as_bytes_f32x4(&traced_3),
            );
            let t_written_3 = make_tex2d(
                &device,
                4,
                4,
                DXGI_FORMAT_R32G32B32A32_FLOAT,
                true,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let t_history_3 = make_tex2d(
                &device,
                4,
                4,
                DXGI_FORMAT_R32G32B32A32_FLOAT,
                true,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let t_packed_u_3 = make_tex2d(
                &device,
                4,
                4,
                DXGI_FORMAT_R32_UINT,
                true,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );

            record_temporal_passthrough_cmd(
                &device,
                &cmd,
                &passes.temporal_passthrough,
                &view_heap,
                2,
                &TemporalPassthroughBind {
                    gi_flags: (&t_flags_3, &srv_2d(DXGI_FORMAT_R8_UINT)),
                    traced: (&t_traced_3, &srv_2d(DXGI_FORMAT_R32G32B32A32_FLOAT)),
                    out_written: Some((&t_written_3, &uav_2d(DXGI_FORMAT_R32G32B32A32_FLOAT))),
                    out_history: Some((&t_history_3, &uav_2d(DXGI_FORMAT_R32G32B32A32_FLOAT))),
                    out_packed_f: None,
                    out_packed_u: Some((&t_packed_u_3, &uav_2d(DXGI_FORMAT_R32_UINT))),
                    out_extent: (4, 4),
                    traced_extent: (4, 4),
                    flags: FLAG_WRITE_HISTORY | FLAG_PACKED_RGB9E5,
                },
            );
            let (rb_written_3, pitch_written_3) = readback_tex2d(
                &device,
                &cmd,
                &t_written_3,
                4,
                4,
                DXGI_FORMAT_R32G32B32A32_FLOAT,
                16,
            );
            let (rb_history_3, pitch_history_3) = readback_tex2d(
                &device,
                &cmd,
                &t_history_3,
                4,
                4,
                DXGI_FORMAT_R32G32B32A32_FLOAT,
                16,
            );
            let (rb_packed_3, pitch_packed_3) =
                readback_tex2d(&device, &cmd, &t_packed_u_3, 4, 4, DXGI_FORMAT_R32_UINT, 4);

            // =========================================================================
            // CASE 4 & CASE 5: Planar `DXGI_FORMAT_R32G8X24_TYPELESS` Depth-Stencil
            // Stencil-Plane `gi_flags` (`DXGI_FORMAT_X32_TYPELESS_G8X24_UINT`,
            // `PlaneSlice = 1`, `.y` channel) on BOTH `RAW_SCATTER_HLSL` and
            // `TEMPORAL_PASSTHROUGH_HLSL`!
            //   - Stencil plane Formats MUST be rejected for UAVs by `resolve_uav_format`.
            //   - Left half (`x = 0..2`) cleared to `stencil = 2` (`!= 0 && (& 4) == 0` -> active).
            //   - Right half (`x = 2..4`) cleared to `stencil = 4` (bit 2 set -> masked).
            // =========================================================================
            assert_eq!(
                resolve_uav_format(
                    &device,
                    DXGI_FORMAT_R32G8X24_TYPELESS,
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                    DXGI_FORMAT_X32_TYPELESS_G8X24_UINT.0 as u32,
                    &[],
                ),
                None
            );
            assert_eq!(
                resolve_uav_format(
                    &device,
                    DXGI_FORMAT_X32_TYPELESS_G8X24_UINT,
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                    0,
                    &[],
                ),
                None
            );
            assert_eq!(
                resolve_uav_format(
                    &device,
                    DXGI_FORMAT_X24_TYPELESS_G8_UINT,
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                    0,
                    &[],
                ),
                None
            );

            let ds_depth_fmt = resolve_srv_format(
                DXGI_FORMAT_R32G8X24_TYPELESS,
                D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
                DXGI_FORMAT_D32_FLOAT_S8X24_UINT.0 as u32,
                &[],
                ChannelClass::Float,
            )
            .expect("depth plane 0 SRV format");
            let ds_stencil_fmt = resolve_srv_format(
                DXGI_FORMAT_R32G8X24_TYPELESS,
                D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
                DXGI_FORMAT_D32_FLOAT_S8X24_UINT.0 as u32,
                &[],
                ChannelClass::Uint,
            )
            .expect("stencil plane 1 SRV format");
            assert_eq!(ds_stencil_fmt, DXGI_FORMAT_X32_TYPELESS_G8X24_UINT);
            assert!(is_stencil_srv_format(ds_stencil_fmt));

            let dsv_heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
                    NumDescriptors: 1,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                    ..Default::default()
                })
                .expect("DSV heap");
            let clear_val = D3D12_CLEAR_VALUE {
                Format: DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
                Anonymous: D3D12_CLEAR_VALUE_0 {
                    DepthStencil: D3D12_DEPTH_STENCIL_VALUE {
                        Depth: 0.75,
                        Stencil: 4,
                    },
                },
            };
            let mut ds_tex_opt: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                        Width: 4,
                        Height: 4,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        Format: DXGI_FORMAT_R32G8X24_TYPELESS,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Flags: D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_DEPTH_WRITE,
                    Some(&clear_val),
                    &mut ds_tex_opt,
                )
                .expect("planar R32G8X24_TYPELESS depth-stencil");
            let ds_tex = ds_tex_opt.unwrap();
            let dsv_handle = dsv_heap.GetCPUDescriptorHandleForHeapStart();
            device.CreateDepthStencilView(
                &ds_tex,
                Some(&D3D12_DEPTH_STENCIL_VIEW_DESC {
                    Format: DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
                    ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D,
                    Flags: D3D12_DSV_FLAG_NONE,
                    Anonymous: D3D12_DEPTH_STENCIL_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_DSV { MipSlice: 0 },
                    },
                }),
                dsv_handle,
            );
            let left_rect = windows::Win32::Foundation::RECT {
                left: 0,
                top: 0,
                right: 2,
                bottom: 4,
            };
            let right_rect = windows::Win32::Foundation::RECT {
                left: 2,
                top: 0,
                right: 4,
                bottom: 4,
            };
            cmd.ClearDepthStencilView(
                dsv_handle,
                D3D12_CLEAR_FLAG_DEPTH | D3D12_CLEAR_FLAG_STENCIL,
                0.75,
                2,
                Some(&[left_rect]),
            );
            cmd.ClearDepthStencilView(
                dsv_handle,
                D3D12_CLEAR_FLAG_DEPTH | D3D12_CLEAR_FLAG_STENCIL,
                0.75,
                4,
                Some(&[right_rect]),
            );
            transition(
                &cmd,
                &ds_tex,
                D3D12_RESOURCE_STATE_DEPTH_WRITE,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            );

            let ray_all_valid = vec![0x8000_0001u32; 16];
            let hit_stencil = vec![9.5f32; 16];
            let rad_stencil = vec![[3.0f32, 6.0, 9.0, 1.0]; 16];
            let (t_ray_4, _u12) = upload_tex2d(
                &device,
                &cmd,
                4,
                4,
                DXGI_FORMAT_R32_UINT,
                4,
                as_bytes_u32(&ray_all_valid),
            );
            let (t_hit_4, _u13) = upload_tex2d(
                &device,
                &cmd,
                4,
                4,
                DXGI_FORMAT_R32_FLOAT,
                4,
                as_bytes_f32(&hit_stencil),
            );
            let (t_rad_4, _u14) = upload_tex2d(
                &device,
                &cmd,
                4,
                4,
                DXGI_FORMAT_R32G32B32A32_FLOAT,
                16,
                as_bytes_f32x4(&rad_stencil),
            );
            let t_out_rad_4 = make_tex2d(
                &device,
                4,
                4,
                DXGI_FORMAT_R32G32B32A32_FLOAT,
                true,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let t_out_hit_4 = make_tex2d(
                &device,
                4,
                4,
                DXGI_FORMAT_R32_FLOAT,
                true,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );

            record_raw_scatter_cmd(
                &device,
                &cmd,
                &passes.raw_scatter,
                &view_heap,
                3,
                &RawScatterBind {
                    hw_depth: (&ds_tex, &srv_2d_plane(ds_depth_fmt, 0)),
                    gi_flags: (&ds_tex, &srv_2d_plane(ds_stencil_fmt, 1)),
                    ray_info: (&t_ray_4, &srv_2d(DXGI_FORMAT_R32_UINT)),
                    raw_hit: (&t_hit_4, &srv_2d(DXGI_FORMAT_R32_FLOAT)),
                    raw_radiance: (&t_rad_4, &srv_2d(DXGI_FORMAT_R32G32B32A32_FLOAT)),
                    out_radiance: (&t_out_rad_4, &uav_2d(DXGI_FORMAT_R32G32B32A32_FLOAT)),
                    out_hit: Some((&t_out_hit_4, &uav_2d(DXGI_FORMAT_R32_FLOAT))),
                    out_extent: (4, 4),
                    raw_extent: (4, 4),
                    ray_extent: (4, 4),
                    hit_mode: 2,
                    is_half_res: false,
                    gi_channel_y: true,
                },
            );
            let (rb_rad_4, pitch_rad_4) = readback_tex2d(
                &device,
                &cmd,
                &t_out_rad_4,
                4,
                4,
                DXGI_FORMAT_R32G32B32A32_FLOAT,
                16,
            );
            let (rb_hit_4, pitch_hit_4) =
                readback_tex2d(&device, &cmd, &t_out_hit_4, 4, 4, DXGI_FORMAT_R32_FLOAT, 4);

            let t_written_5 = make_tex2d(
                &device,
                4,
                4,
                DXGI_FORMAT_R32G32B32A32_FLOAT,
                true,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let t_history_5 = make_tex2d(
                &device,
                4,
                4,
                DXGI_FORMAT_R32G32B32A32_FLOAT,
                true,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let t_packed_u_5 = make_tex2d(
                &device,
                4,
                4,
                DXGI_FORMAT_R32_UINT,
                true,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );

            let t_packed_only_6 = make_tex2d(
                &device,
                4,
                4,
                DXGI_FORMAT_R32_UINT,
                true,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );

            record_temporal_passthrough_cmd(
                &device,
                &cmd,
                &passes.temporal_passthrough,
                &view_heap,
                4,
                &TemporalPassthroughBind {
                    gi_flags: (&ds_tex, &srv_2d_plane(ds_stencil_fmt, 1)),
                    traced: (&t_rad_4, &srv_2d(DXGI_FORMAT_R32G32B32A32_FLOAT)),
                    out_written: Some((&t_written_5, &uav_2d(DXGI_FORMAT_R32G32B32A32_FLOAT))),
                    out_history: Some((&t_history_5, &uav_2d(DXGI_FORMAT_R32G32B32A32_FLOAT))),
                    out_packed_f: None,
                    out_packed_u: Some((&t_packed_u_5, &uav_2d(DXGI_FORMAT_R32_UINT))),
                    out_extent: (4, 4),
                    traced_extent: (4, 4),
                    flags: FLAG_WRITE_HISTORY | FLAG_PACKED_RGB9E5 | FLAG_GI_CHANNEL_Y,
                },
            );
            record_temporal_passthrough_cmd(
                &device,
                &cmd,
                &passes.temporal_passthrough,
                &view_heap,
                5,
                &TemporalPassthroughBind {
                    gi_flags: (&ds_tex, &srv_2d_plane(ds_stencil_fmt, 1)),
                    traced: (&t_rad_4, &srv_2d(DXGI_FORMAT_R32G32B32A32_FLOAT)),
                    out_written: None,
                    out_history: None,
                    out_packed_f: None,
                    out_packed_u: Some((&t_packed_only_6, &uav_2d(DXGI_FORMAT_R32_UINT))),
                    out_extent: (4, 4),
                    traced_extent: (4, 4),
                    flags: FLAG_SKIP_WRITTEN | FLAG_PACKED_RGB9E5 | FLAG_GI_CHANNEL_Y,
                },
            );
            let (rb_written_5, pitch_written_5) = readback_tex2d(
                &device,
                &cmd,
                &t_written_5,
                4,
                4,
                DXGI_FORMAT_R32G32B32A32_FLOAT,
                16,
            );
            let (rb_history_5, pitch_history_5) = readback_tex2d(
                &device,
                &cmd,
                &t_history_5,
                4,
                4,
                DXGI_FORMAT_R32G32B32A32_FLOAT,
                16,
            );
            let (rb_packed_5, pitch_packed_5) =
                readback_tex2d(&device, &cmd, &t_packed_u_5, 4, 4, DXGI_FORMAT_R32_UINT, 4);
            let (rb_packed_6, pitch_packed_6) = readback_tex2d(
                &device,
                &cmd,
                &t_packed_only_6,
                4,
                4,
                DXGI_FORMAT_R32_UINT,
                4,
            );

            cmd.Close().expect("close command list");
            let submitted: ID3D12CommandList = cmd.cast().unwrap();
            queue.ExecuteCommandLists(&[Some(submitted)]);
            fence_val += 1;
            queue.Signal(&fence, fence_val).expect("signal fence");
            if fence.GetCompletedValue() < fence_val {
                fence
                    .SetEventOnCompletion(fence_val, event)
                    .expect("fence wait setup");
                WaitForSingleObject(event, INFINITE);
            }

            let read_f32x4 = |rb: &ID3D12Resource, pitch: usize, x: usize, y: usize| -> [f32; 4] {
                let mut ptr = std::ptr::null_mut();
                rb.Map(0, None, Some(&mut ptr)).expect("map readback");
                let val = ptr
                    .cast::<u8>()
                    .add(y * pitch + x * 16)
                    .cast::<[f32; 4]>()
                    .read_unaligned();
                rb.Unmap(0, None);
                val
            };
            let read_f32 = |rb: &ID3D12Resource, pitch: usize, x: usize, y: usize| -> f32 {
                let mut ptr = std::ptr::null_mut();
                rb.Map(0, None, Some(&mut ptr)).expect("map readback");
                let val = ptr
                    .cast::<u8>()
                    .add(y * pitch + x * 4)
                    .cast::<f32>()
                    .read_unaligned();
                rb.Unmap(0, None);
                val
            };
            let read_u32 = |rb: &ID3D12Resource, pitch: usize, x: usize, y: usize| -> u32 {
                let mut ptr = std::ptr::null_mut();
                rb.Map(0, None, Some(&mut ptr)).expect("map readback");
                let val = ptr
                    .cast::<u8>()
                    .add(y * pitch + x * 4)
                    .cast::<u32>()
                    .read_unaligned();
                rb.Unmap(0, None);
                val
            };

            // Verify Case 1 (Full-Res 1:1 + masking + NaN/Inf sanitization).
            assert_eq!(
                read_f32x4(&rb_rad_1, pitch_rad_1, 0, 0),
                [1.5, 2.5, 3.5, 1.0]
            );
            assert_eq!(read_f32(&rb_hit_1, pitch_hit_1, 0, 0), 7.25);
            assert_eq!(
                read_f32x4(&rb_rad_1, pitch_rad_1, 1, 0),
                [0.0; 4],
                "giFlags bit 2 set excluded"
            );
            assert_eq!(read_f32(&rb_hit_1, pitch_hit_1, 1, 0), -1.0);
            assert_eq!(
                read_f32x4(&rb_rad_1, pitch_rad_1, 1, 1),
                [0.0; 4],
                "giFlags == 0 sky excluded"
            );
            assert_eq!(read_f32(&rb_hit_1, pitch_hit_1, 1, 1), -1.0);
            assert_eq!(
                read_f32x4(&rb_rad_1, pitch_rad_1, 2, 0),
                [0.0; 4],
                "NOT_TRACED bit 29"
            );
            assert_eq!(read_f32(&rb_hit_1, pitch_hit_1, 2, 0), -1.0);
            assert_eq!(
                read_f32x4(&rb_rad_1, pitch_rad_1, 3, 0),
                [0.0; 4],
                "0xFFFFFFFF no ray"
            );
            assert_eq!(read_f32(&rb_hit_1, pitch_hit_1, 3, 0), -1.0);
            assert_eq!(
                read_f32x4(&rb_rad_1, pitch_rad_1, 0, 1),
                [0.0, 0.0, 0.0, 4.0],
                "NaN/Inf sanitized"
            );
            assert_eq!(
                read_f32(&rb_hit_1, pitch_hit_1, 0, 1),
                0.0,
                "NaN hit sanitized"
            );

            // Verify Case 2 (Half-Res 2x2 nearest-depth pick with ZERO spatial blur).
            assert_eq!(
                read_f32x4(&rb_rad_2, pitch_rad_2, 0, 0),
                [10.0, 0.0, 0.0, 1.0],
                "background pixel keeps q=(0,0)"
            );
            assert_eq!(
                read_f32x4(&rb_rad_2, pitch_rad_2, 1, 0),
                [0.0, 20.0, 0.0, 1.0],
                "edge pixel picks foreground q=(1,0) with zero blur"
            );
            assert_eq!(
                read_f32x4(&rb_rad_2, pitch_rad_2, 2, 0),
                [0.0, 20.0, 0.0, 1.0],
                "foreground pixel keeps q=(1,0)"
            );
            assert_eq!(
                read_f32x4(&rb_rad_2, pitch_rad_2, 1, 4),
                [0.0, 0.0, 30.0, 1.0],
                "skips NOT_TRACED q=(0,2) and picks valid q=(1,2)"
            );
            assert_eq!(
                read_f32x4(&rb_rad_2, pitch_rad_2, 6, 0),
                [0.0; 4],
                "giFlags bit 2 set excluded at half-res"
            );
            assert_eq!(
                read_f32x4(&rb_rad_2, pitch_rad_2, 7, 0),
                [0.0; 4],
                "giFlags == 0 excluded at half-res"
            );
            assert_eq!(read_f32(&rb_hit_2, pitch_hit_2, 0, 0), 3.5);
            assert_eq!(
                read_f32(&rb_hit_2, pitch_hit_2, 0, 2),
                -1.0,
                "NOT_TRACED half-res hit output"
            );

            // Verify Case 3 (1-Tap Temporal Passthrough CS into written + history + RGB9E5 uint packed).
            assert_eq!(
                read_f32x4(&rb_written_3, pitch_written_3, 0, 0),
                [4.0, 2.0, 1.0, 1.0]
            );
            assert_eq!(
                read_f32x4(&rb_history_3, pitch_history_3, 0, 0),
                [4.0, 2.0, 1.0, 1.0]
            );
            assert_ne!(read_u32(&rb_packed_3, pitch_packed_3, 0, 0), 0);
            assert_eq!(read_f32x4(&rb_written_3, pitch_written_3, 1, 0), [0.0; 4]);
            assert_eq!(read_f32x4(&rb_history_3, pitch_history_3, 1, 0), [0.0; 4]);
            assert_eq!(read_u32(&rb_packed_3, pitch_packed_3, 1, 0), 0);
            assert_eq!(read_f32x4(&rb_written_3, pitch_written_3, 3, 0), [0.0; 4]);
            assert_eq!(read_u32(&rb_packed_3, pitch_packed_3, 3, 0), 0);
            assert_eq!(
                read_f32x4(&rb_written_3, pitch_written_3, 2, 0),
                [0.0, 3.0, 0.0, 1.0]
            );
            assert_eq!(
                read_f32x4(&rb_history_3, pitch_history_3, 2, 0),
                [0.0, 3.0, 0.0, 1.0]
            );

            // Verify Case 4 (`RAW_SCATTER_HLSL` reading `X32_TYPELESS_G8X24_UINT` PlaneSlice=1 `.y`).
            assert_eq!(
                read_f32x4(&rb_rad_4, pitch_rad_4, 0, 0),
                [3.0, 6.0, 9.0, 1.0]
            );
            assert_eq!(
                read_f32x4(&rb_rad_4, pitch_rad_4, 1, 3),
                [3.0, 6.0, 9.0, 1.0]
            );
            assert_eq!(read_f32(&rb_hit_4, pitch_hit_4, 0, 0), 9.5);
            assert_eq!(
                read_f32x4(&rb_rad_4, pitch_rad_4, 2, 0),
                [0.0; 4],
                "stencil=2 bit 2 clear"
            );
            assert_eq!(
                read_f32x4(&rb_rad_4, pitch_rad_4, 3, 2),
                [0.0; 4],
                "stencil=2 bit 2 clear"
            );
            assert_eq!(read_f32(&rb_hit_4, pitch_hit_4, 2, 0), -1.0);

            // Verify Case 5 (`TEMPORAL_PASSTHROUGH_HLSL` reading `X32_TYPELESS_G8X24_UINT` PlaneSlice=1 `.y`).
            assert_eq!(
                read_f32x4(&rb_written_5, pitch_written_5, 0, 0),
                [3.0, 6.0, 9.0, 1.0]
            );
            assert_eq!(
                read_f32x4(&rb_history_5, pitch_history_5, 1, 2),
                [3.0, 6.0, 9.0, 1.0]
            );
            assert_ne!(read_u32(&rb_packed_5, pitch_packed_5, 0, 0), 0);
            assert_eq!(read_f32x4(&rb_written_5, pitch_written_5, 2, 0), [0.0; 4]);
            assert_eq!(read_f32x4(&rb_history_5, pitch_history_5, 3, 1), [0.0; 4]);
            assert_eq!(read_u32(&rb_packed_5, pitch_packed_5, 2, 0), 0);

            // Verify Case 6 (Packed-only `out_written == None` `R32_UINT` RGB9E5 output).
            let e5_only_left = read_u32(&rb_packed_6, pitch_packed_6, 0, 0);
            let e5_only_right = read_u32(&rb_packed_6, pitch_packed_6, 2, 0);
            assert_eq!(e5_only_right, 0);
            let e5_exp = ((e5_only_left >> 27) & 0x1f) as i32;
            let e5_scale = 2.0f32.powi(e5_exp - 15 - 9);
            assert_eq!(
                [
                    (e5_only_left & 0x1ff) as f32 * e5_scale,
                    ((e5_only_left >> 9) & 0x1ff) as f32 * e5_scale,
                    ((e5_only_left >> 18) & 0x1ff) as f32 * e5_scale,
                ],
                [3.0, 6.0, 9.0]
            );

            // Assert zero D3D12 debug layer errors or warnings if Graphics Tools are installed.
            if let Some(iq) = &info_queue {
                let count = iq.GetNumStoredMessages();
                let mut bad = Vec::new();
                for i in 0..count {
                    let mut len = 0usize;
                    let _ = iq.GetMessage(i, None, &mut len);
                    if len > 0 {
                        let mut buf = vec![0u8; len];
                        let msg = buf.as_mut_ptr().cast::<D3D12_MESSAGE>();
                        if iq.GetMessage(i, Some(msg), &mut len).is_ok() {
                            let sev = (*msg).Severity;
                            if matches!(
                                sev,
                                D3D12_MESSAGE_SEVERITY_CORRUPTION
                                    | D3D12_MESSAGE_SEVERITY_ERROR
                                    | D3D12_MESSAGE_SEVERITY_WARNING
                            ) {
                                let text = std::ffi::CStr::from_ptr((*msg).pDescription.cast())
                                    .to_string_lossy()
                                    .into_owned();
                                bad.push(text);
                            }
                        }
                    }
                }
                assert!(bad.is_empty(), "D3D12 validation messages: {bad:?}");
            }

            let _ = windows::Win32::Foundation::CloseHandle(event);
        }
    }
}
