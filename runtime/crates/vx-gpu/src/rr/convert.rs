//! Compute pass that converts the title's G-buffer targets into the linear guides
//! expected by DLSS Ray Reconstruction (`NVSDK_NGX_Feature_SuperSamplingDenoising`):
//! - Diffuse albedo (`RGBA16F`, linearized via sRGB SRV when the backing is typeless)
//! - Specular albedo (`RGBA16F`, integrated with `EnvBRDFApprox2` from F0 and N·V)
//! - Normals + packed roughness (`RGBA16F`, `oct24` decoded + normalized, `1 - gloss`)
//! - Optional hit distance (`R16F`, resampled from half-res reflection hit distance,
//!   misses as 65504, the guide's "no hit")
//! - Optional luminance-derived reactive mask fallback (`R8_UNORM`)
//!
//! Ported from `skuza-oss/vodka` (GPL-3.0-or-later).

use std::sync::{Arc, Mutex, OnceLock};

use smallvec::SmallVec;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::{Map, Normals, Roughness, Specular};
use crate::barriers::{Texture, record_textures7};
use crate::host::HostList;

pub(super) const NOV: f32 = 0.5;
pub(super) const UNWRITTEN: f32 = 0.5;
const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;
const HIT_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R16_FLOAT;
const REACTIVE_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R8_UNORM;
const SPEC_MV_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R16G16_FLOAT;
const GROUP: u32 = 8;

/// Enhanced barriers bracketing a committed RR guide texture from
/// `LAYOUT_SHADER_RESOURCE` (`D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE`) to
/// `LAYOUT_UNORDERED_ACCESS` for compute writes and back to
/// `LAYOUT_SHADER_RESOURCE` for DLSS Ray Reconstruction reads.
fn srv_to_uav_around(texture: &ID3D12Resource) -> [Texture; 2] {
    const SYNC_COMPUTE_SHADING: u32 = 0x80;
    // `barriers::around(..., LAYOUT_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE)`
    // builds `[UAV -> SRV, SRV -> UAV]`; swap them and tighten UAV sync to
    // compute shading so graphics pipelines are not stalled unnecessarily.
    let [mut to_srv, mut to_uav] = crate::barriers::around(
        texture,
        crate::barriers::WHOLE,
        crate::barriers::LAYOUT_UNORDERED_ACCESS,
        crate::barriers::ACCESS_SHADER_RESOURCE,
    );
    to_uav.sync[1] = SYNC_COMPUTE_SHADING;
    to_srv.sync[0] = SYNC_COMPUTE_SHADING;
    [to_uav, to_srv]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Kinds {
    pub oct24: bool,
    pub rough_channel: u32,
    pub gloss: bool,
    pub specular: u32,
}

impl Kinds {
    pub(super) fn of(map: &Map) -> Kinds {
        Kinds {
            oct24: map.normals_kind == Normals::Oct24,
            rough_channel: if map.roughness == Roughness::Packed { 3 } else { 0 },
            gloss: matches!(map.roughness, Roughness::Gloss(_)),
            specular: match map.specular_kind {
                Specular::Albedo => 0,
                Specular::F0 => 1,
                Specular::F0Squared => 2,
            },
        }
    }

    fn defines(&self) -> String {
        format!(
            "#define OCT24 {}\n#define ROUGH_CHANNEL {}\n#define GLOSS {}\n#define SPECULAR {}\n#define UNWRITTEN {:?}\n",
            u32::from(self.oct24),
            self.rough_channel,
            u32::from(self.gloss),
            self.specular,
            UNWRITTEN
        )
    }
}

const SOURCE: &str = r#"
#pragma pack_matrix(row_major)
#define RS "RootConstants(num32BitConstants=16, b0), DescriptorTable(SRV(t0, numDescriptors=8), UAV(u0, numDescriptors=6)), RootConstants(num32BitConstants=40, b1)"
cbuffer Constants : register(b0) {
    uint width;
    uint height;
    float nov;
    uint camera;
    float3 right;
    float scale_x;
    float3 up;
    float scale_y;
    float3 back;
    uint flags;
};
cbuffer SpecMvConstants : register(b1) {
    float4x4 curr_clip_to_world;
    float4x4 prev_world_to_clip;
    float3 cam_pos;
    uint depth_inverted;
    float2 jitter_ndc;
    float2 mv_scale;
};
Texture2D<float4> albedo_in : register(t0);
Texture2D<float4> normals_in : register(t1);
Texture2D<float4> rough_in : register(t2);
Texture2D<float4> specular_in : register(t3);
Texture2D<float> hit_in : register(t4);
Texture2D<float4> color_in : register(t5);
Texture2D<float> depth_in : register(t6);
Texture2D<float2> mv_in : register(t7);
RWTexture2D<float4> albedo_out : register(u0);
RWTexture2D<float4> specular_out : register(u1);
RWTexture2D<float4> normals_out : register(u2);
RWTexture2D<float> hit_out : register(u3);
RWTexture2D<unorm float> reactive_out : register(u4);
RWTexture2D<float2> spec_mv_out : register(u5);
static const float NO_HIT = 65504.0;
static const float SKY_HIT_DISTANCE = 10000.0;

float3 oct24(float3 gba) {
    uint3 b = (uint3)round(saturate(gba) * 255.0);
    uint p = b.x | (b.y << 8) | (b.z << 16);
    float2 e = float2((float)(p & 0xfff), (float)((p >> 12) & 0xfff)) / 2047.5 - 1.0;
    float3 n = float3(e, 1.0 - abs(e.x) - abs(e.y));
    float t = saturate(-n.z);
    n.x -= n.x >= 0.0 ? t : -t;
    n.y -= n.y >= 0.0 ? t : -t;
    return n;
}

float3 EnvBRDFApprox2(float3 SpecularColor, float alpha, float NoV) {
    NoV = saturate(abs(NoV));
    float4 X;
    X.x = 1.f;
    X.y = NoV;
    X.z = NoV * NoV;
    X.w = NoV * X.z;
    float4 Y;
    Y.x = 1.f;
    Y.y = alpha;
    Y.z = alpha * alpha;
    Y.w = alpha * Y.z;
    float2x2 M1 = float2x2(0.99044f, -1.28514f, 1.29678f, -0.755907f);
    float3x3 M2 = float3x3(1.f, 2.92338f, 59.4188f, 20.3225f, -27.0302f, 222.592f, 121.563f, 626.13f, 316.627f);
    float2x2 M3 = float2x2(0.0365463f, 3.32707f, 9.0632f, -9.04756f);
    float3x3 M4 = float3x3(1.f, 3.59685f, -1.36772f, 9.04401f, -16.3174f, 9.22949f, 5.56589f, 19.7886f, -20.2123f);
    float bias = dot(mul(M1, X.xy), Y.xy) * rcp(dot(mul(M2, X.xyw), Y.xyw));
    float scale = dot(mul(M3, X.xy), Y.xy) * rcp(dot(mul(M4, X.xzw), Y.xyw));
    bias *= saturate(SpecularColor.g * 50);
    return mad(SpecularColor, max(0, scale), max(0, bias));
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) {
        return;
    }
    float raw_hit = -1.0;
    if ((flags & 1u) != 0u) {
        uint2 hit_size;
        hit_in.GetDimensions(hit_size.x, hit_size.y);
        float hit = hit_in[min(id.xy * hit_size / uint2(width, height), hit_size - 1)];
        raw_hit = hit;
        // The trace's misses (-1) and anything not a distance: "no hit", the
        // largest half (the DLSS-RR guide's sky and miss value).
        hit_out[id.xy] = (hit > 0.0 && hit < NO_HIT) ? hit : NO_HIT;
    }
    if ((flags & 2u) != 0u) {
        float3 c = color_in[id.xy].rgb;
        float3 safe = all(isfinite(c)) ? max(c, 0.0) : float3(0.0, 0.0, 0.0);
        float luma = dot(safe, float3(0.2126, 0.7152, 0.0722));
        reactive_out[id.xy] = saturate((luma - 4.0) / 12.0) * 0.85;
    }
    float4 normal_texel = normals_in[id.xy];
    float3 albedo = albedo_in[id.xy].rgb;
    float3 specular = specular_in[id.xy].rgb;
    bool unwritten = !any(normal_texel.rgb) && !any(albedo) && !any(specular);
    float roughness = 1.0;
    if (unwritten) {
        albedo_out[id.xy] = float4(UNWRITTEN, UNWRITTEN, UNWRITTEN, 1.0);
        specular_out[id.xy] = float4(0.0, 0.0, 0.0, 1.0);
        normals_out[id.xy] = float4(0.0, 0.0, 0.0, 0.0);
    } else {
#if OCT24
        float3 n = oct24(normal_texel.gba);
#else
        float3 n = normal_texel.rgb;
#endif
        float length_squared = dot(n, n);
        n = length_squared > 1e-12 ? n * rsqrt(length_squared) : float3(0.0, 0.0, 1.0);
        roughness = saturate(rough_in[id.xy][ROUGH_CHANNEL]);
#if GLOSS
        roughness = 1.0 - roughness;
#endif
#if SPECULAR == 2
        float3 x2 = specular * specular;
        specular = x2 * (2.0 - x2);
#endif
        float n_dot_v = nov;
        if (camera != 0) {
            float2 ndc = float2(((float)id.x + 0.5) / width * 2.0 - 1.0, 1.0 - ((float)id.y + 0.5) / height * 2.0);
            float3 ray = normalize(ndc.x / scale_x * right + ndc.y / scale_y * up - back);
            n_dot_v = dot(n, -ray);
        }
#if SPECULAR != 0
        specular = EnvBRDFApprox2(specular, roughness * roughness, n_dot_v);
#endif
        albedo_out[id.xy] = float4(albedo, 1.0);
        specular_out[id.xy] = float4(specular, 1.0);
        normals_out[id.xy] = float4(n, roughness);
    }
    if ((flags & 4u) != 0u) {
        uint2 mv_size;
        mv_in.GetDimensions(mv_size.x, mv_size.y);
        uint2 mv_coord = (mv_size.x == width && mv_size.y == height)
            ? id.xy
            : min(id.xy * mv_size / uint2(width, height), mv_size - 1u);
        float2 surf_mv = mv_in[mv_coord];
        float2 spec_mv = surf_mv;
        if (!unwritten && roughness <= 0.92) {
            uint2 depth_size;
            depth_in.GetDimensions(depth_size.x, depth_size.y);
            float z_hw = depth_in[min(id.xy, depth_size - 1u)];
            bool is_sky_depth = (depth_inverted != 0u) ? (z_hw <= 1e-7) : (z_hw >= 1.0 - 1e-7);
            if (!is_sky_depth) {
                float2 raw_uv = (float2(id.xy) + 0.5) / float2(width, height);
                float2 ndc_jittered = float2(raw_uv.x * 2.0 - 1.0, 1.0 - raw_uv.y * 2.0);
                float2 ndc = ndc_jittered - jitter_ndc;
                float2 uv = float2(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
                float4 world_h = mul(float4(ndc, z_hw, 1.0), curr_clip_to_world);
                if (abs(world_h.w) > 1e-7) {
                    float3 p_surf = world_h.xyz / world_h.w;
                    float3 view_vec = p_surf - cam_pos;
                    float view_len_sq = dot(view_vec, view_vec);
                    if (view_len_sq > 1e-12) {
                        float3 v_inc = view_vec * rsqrt(view_len_sq);
                        float d_hit = ((flags & 1u) != 0u && raw_hit > 0.0 && raw_hit < 65500.0)
                            ? raw_hit
                            : SKY_HIT_DISTANCE;
                        float3 p_virtual = p_surf + v_inc * d_hit;
                        float4 prev_clip = mul(float4(p_virtual, 1.0), prev_world_to_clip);
                        if (prev_clip.w > 1e-5) {
                            float2 prev_ndc = prev_clip.xy / prev_clip.w;
                            float2 prev_uv = float2(prev_ndc.x * 0.5 + 0.5, 0.5 - prev_ndc.y * 0.5);
                            float2 pixel_delta = (prev_uv - uv) * float2(width, height);
                            float2 safe_mv_scale = float2(
                                abs(mv_scale.x) > 1e-8 ? mv_scale.x : 1.0,
                                abs(mv_scale.y) > 1e-8 ? mv_scale.y : 1.0
                            );
                            float2 candidate = pixel_delta / safe_mv_scale;
                            if (all(isfinite(candidate))) {
                                spec_mv = clamp(candidate, -65000.0, 65000.0);
                            }
                        }
                    }
                }
            }
        }
        spec_mv_out[id.xy] = spec_mv;
    }
}
"#;

struct Made {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

// SAFETY: D3D12 root signatures and compute PSOs are free-threaded immutable objects.
unsafe impl Send for Made {}
// SAFETY: as above.
unsafe impl Sync for Made {}

impl Made {
    fn new(device: &ID3D12Device, kinds: Kinds) -> Result<Made, String> {
        let source = format!("{}{SOURCE}", kinds.defines());
        let code = crate::host::compile(&source, windows::core::s!("main"), windows::core::s!("cs_5_1"))
            .map_err(|e| format!("HLSL compile: {e}"))?;
        // SAFETY: valid compiled DXBC blob containing `[RootSignature(RS)]`.
        unsafe {
            let root: ID3D12RootSignature = device
                .CreateRootSignature(0, &code)
                .map_err(|e| format!("CreateRootSignature: {e}"))?;
            let pso: ID3D12PipelineState = device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })
                .map_err(|e| format!("CreateComputePipelineState: {e}"))?;
            Ok(Made { root, pso })
        }
    }
}

fn made(device: &ID3D12Device, kinds: Kinds) -> Result<&'static Made, String> {
    static MADE: OnceLock<Result<(Kinds, Made), String>> = OnceLock::new();
    let entry = MADE.get_or_init(|| {
        let res = Made::new(device, kinds).map(|m| (kinds, m));
        match &res {
            Ok(_) => tracing::info!(?kinds, "Ray Reconstruction: G-buffer conversion pass ready"),
            Err(why) => tracing::warn!("Ray Reconstruction: conversion pass failed: {why}"),
        }
        res
    });
    match entry {
        Ok((k, m)) if *k == kinds => Ok(m),
        Ok((k, _)) => Err(format!("compiled for {k:?}, asked for {kinds:?}")),
        Err(why) => Err(why.clone()),
    }
}

pub(super) struct Input<'a> {
    pub texture: &'a ID3D12Resource,
    pub view_format: u32,
}

/// The title's specular hit distance (`t4`) and the host layout it is in
/// where the pass is recorded (`HostList::layout_now`).
pub(super) struct Hit<'a> {
    pub texture: &'a ID3D12Resource,
    pub layout: u32,
}

/// Whether the hit distance, in host layout `layout`, needs taking to a
/// shader-resource layout for the pass and back after it: the trace leaves it
/// in unordered access, which a shader resource view may not read.
fn hit_needs_bracket(layout: u32) -> bool {
    !crate::barriers::holds(layout, crate::barriers::ACCESS_SHADER_RESOURCE)
}

/// Whether a list of this kind may read the hit distance from `layout`: a
/// compute list none the direct queue alone has (`DIRECT_QUEUE_*`), whose
/// barrier there would name another layout than the texture's.
fn hit_readable(layout: u32, is_compute: bool) -> bool {
    !is_compute || crate::barriers::sanitize_compute_layout(layout) == layout
}

pub(super) fn view_format(input: &Input<'_>) -> DXGI_FORMAT {
    // SAFETY: live D3D12 resource.
    let own = unsafe { input.texture.GetDesc() }.Format;
    if super::typeless(own.0 as u32) { DXGI_FORMAT(input.view_format as i32) } else { own }
}

/// Resolves a concrete SRV format for the optional title HDR color buffer (`t5`)
/// used to generate the fallback luminance reactive mask. Maps known typeless
/// color formats to standard HDR/LDR view formats and returns `None` for any
/// unsupported typeless format so `CreateShaderResourceView` never gets a
/// typeless format (`E_INVALIDARG`).
fn color_srv_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match format {
        DXGI_FORMAT_R16G16B16A16_TYPELESS => Some(DXGI_FORMAT_R16G16B16A16_FLOAT),
        DXGI_FORMAT_R32G32B32A32_TYPELESS => Some(DXGI_FORMAT_R32G32B32A32_FLOAT),
        DXGI_FORMAT_R10G10B10A2_TYPELESS => Some(DXGI_FORMAT_R10G10B10A2_UNORM),
        DXGI_FORMAT_R8G8B8A8_TYPELESS => Some(DXGI_FORMAT_R8G8B8A8_UNORM),
        DXGI_FORMAT_B8G8R8A8_TYPELESS => Some(DXGI_FORMAT_B8G8R8A8_UNORM),
        f if f == DXGI_FORMAT_UNKNOWN || super::typeless(f.0 as u32) => None,
        f => Some(f),
    }
}

/// Inputs and camera reprojection matrices for synthesizing `GBuffer.SpecularMvec` (`u5`).
#[derive(Clone, Copy)]
pub(super) struct SpecMv<'a> {
    pub depth: &'a ID3D12Resource,
    pub depth_layout: u32,
    pub mv: &'a ID3D12Resource,
    pub mv_layout: u32,
    pub curr_clip_to_world: [[f32; 4]; 4],
    pub prev_world_to_clip: [[f32; 4]; 4],
    pub cam_pos: [f32; 3],
    pub depth_inverted: bool,
    pub jitter_ndc: [f32; 2],
    pub mv_scale: [f32; 2],
}

/// Resolves a concrete SRV format for the optional hit-distance texture (`t4`),
/// mapping known typeless float formats and skipping unknown typeless ones.
fn hit_srv_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match format {
        DXGI_FORMAT_R16_TYPELESS => Some(DXGI_FORMAT_R16_FLOAT),
        DXGI_FORMAT_R32_TYPELESS => Some(DXGI_FORMAT_R32_FLOAT),
        f if f == DXGI_FORMAT_UNKNOWN || super::typeless(f.0 as u32) => None,
        f => Some(f),
    }
}

/// Resolves a concrete single-channel SRV format for primary depth (`t6`), mapping
/// depth and typeless depth/stencil formats to their plane-0 float/unorm SRV formats.
fn depth_srv_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match format {
        DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_FLOAT => Some(DXGI_FORMAT_R32_FLOAT),
        DXGI_FORMAT_D32_FLOAT_S8X24_UINT
        | DXGI_FORMAT_R32G8X24_TYPELESS
        | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS => Some(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS),
        DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_R24_UNORM_X8_TYPELESS => {
            Some(DXGI_FORMAT_R24_UNORM_X8_TYPELESS)
        }
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_R16_UNORM => Some(DXGI_FORMAT_R16_UNORM),
        _ => None,
    }
}

/// Resolves a concrete 2D vector SRV format for primary motion vectors (`t7`).
fn mv_srv_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match format {
        DXGI_FORMAT_R16G16_TYPELESS | DXGI_FORMAT_R16G16_FLOAT => Some(DXGI_FORMAT_R16G16_FLOAT),
        DXGI_FORMAT_R32G32_TYPELESS | DXGI_FORMAT_R32G32_FLOAT => Some(DXGI_FORMAT_R32G32_FLOAT),
        DXGI_FORMAT_R16G16B16A16_TYPELESS | DXGI_FORMAT_R16G16B16A16_FLOAT => Some(DXGI_FORMAT_R16G16B16A16_FLOAT),
        DXGI_FORMAT_R32G32B32A32_TYPELESS | DXGI_FORMAT_R32G32B32A32_FLOAT => Some(DXGI_FORMAT_R32G32B32A32_FLOAT),
        DXGI_FORMAT_R16G16_SNORM | DXGI_FORMAT_R16G16_UNORM | DXGI_FORMAT_R8G8_SNORM | DXGI_FORMAT_R8G8_UNORM => {
            Some(format)
        }
        _ => None,
    }
}

/// Appends SRV transition bracket barriers for `texture` (`sub`) when `layout` does not
/// already hold `ACCESS_SHADER_RESOURCE`, deduplicating aliased resources by raw pointer
/// so a single `Barrier` batch never emits duplicate transitions for the same resource.
fn push_srv_bracket(
    to_uav: &mut Barriers,
    to_srv: &mut Barriers,
    bracketed: &mut SmallVec<[*mut core::ffi::c_void; 3]>,
    texture: &ID3D12Resource,
    sub: [u32; 6],
    layout: u32,
    is_compute: bool,
) {
    use windows::core::Interface;
    if !hit_needs_bracket(layout) {
        return;
    }
    let raw = texture.as_raw();
    if bracketed.contains(&raw) {
        return;
    }
    bracketed.push(raw);
    let mut both = crate::barriers::around(texture, sub, layout, crate::barriers::ACCESS_SHADER_RESOURCE);
    if is_compute {
        crate::barriers::sanitize_compute_textures(&mut both);
    }
    to_uav.push(both[0]);
    to_srv.push(both[1]);
}

/// The views of one conversion: eight SRV inputs (`t0..t7`) and six UAV outputs (`u0..u5`).
const VIEWS: u32 = 14;
/// Initial descriptor ring capacity: one slot per in-flight frame with margin.
const RING_SLOTS: usize = 6;
/// Maximum descriptor ring capacity before falling back to a per-dispatch heap.
const RING_MOST: usize = 48;

/// Shader-visible descriptor ring kept for the run, in slots of [`VIEWS`]:
/// each slot's token is held by the command list naming its views
/// (`HostList::hold`) until the list finishes and resets.
struct Ring<H> {
    heap: H,
    tokens: Vec<Arc<()>>,
    next: usize,
}

impl<H> Ring<H> {
    fn new(heap: H, slots: usize) -> Ring<H> {
        Ring { heap, tokens: (0..slots).map(|_| Arc::new(())).collect(), next: 0 }
    }

    fn take(&mut self) -> Option<(usize, Arc<()>)> {
        let len = self.tokens.len();
        let slot = (0..len).map(|i| (self.next + i) % len).find(|&s| Arc::strong_count(&self.tokens[s]) == 1)?;
        std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
        self.next = (slot + 1) % len;
        Some((slot, self.tokens[slot].clone()))
    }
}

fn ring_descriptors(slots: usize) -> u32 {
    VIEWS * slots as u32
}

fn slot_offset(slot: usize, step: usize) -> usize {
    slot * VIEWS as usize * step
}

fn ring_slot<H: Clone, E>(
    ring: &mut Option<Ring<H>>,
    make: impl FnOnce(usize) -> Result<H, E>,
) -> Result<Option<(H, usize, Arc<()>)>, E> {
    if let Some(r) = ring.as_mut()
        && let Some((slot, token)) = r.take()
    {
        return Ok(Some((r.heap.clone(), slot, token)));
    }
    let slots = ring.as_ref().map_or(RING_SLOTS, |r| r.tokens.len() * 2);
    if slots > RING_MOST {
        return Ok(None);
    }
    let r = ring.insert(Ring::new(make(slots)?, slots));
    Ok(r.take().map(|(slot, token)| (r.heap.clone(), slot, token)))
}

struct HeldRing(Option<Ring<ID3D12DescriptorHeap>>);
// SAFETY: a D3D12 descriptor heap is free-threaded; accessed under `RING`'s lock.
unsafe impl Send for HeldRing {}
static RING: Mutex<HeldRing> = Mutex::new(HeldRing(None));

fn view_heap(device: &ID3D12Device, descriptors: u32) -> windows::core::Result<ID3D12DescriptorHeap> {
    // SAFETY: plain creation of a shader-visible CBV/SRV/UAV descriptor heap.
    unsafe {
        device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: descriptors,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            ..Default::default()
        })
    }
}

fn views_slot(list: &HostList, device: &ID3D12Device) -> windows::core::Result<(ID3D12DescriptorHeap, usize)> {
    let mut ring = RING.lock().unwrap_or_else(|e| e.into_inner());
    let mut grown = None;
    let taken = ring_slot(&mut ring.0, |slots| {
        grown = Some(slots);
        view_heap(device, ring_descriptors(slots))
    })?;
    if let Some(slots) = grown {
        tracing::info!(slots, "Ray Reconstruction: a ring of {} guide views made", ring_descriptors(slots));
    }
    if let Some((heap, slot, token)) = taken {
        list.hold(Box::new(token));
        return Ok((heap, slot));
    }
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
        tracing::warn!("Ray Reconstruction: all {RING_MOST} guide view slots are held by lists; allocating dedicated heap (said once)");
    }
    Ok((view_heap(device, VIEWS)?, 0))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Guide {
    Albedo,
    Specular,
    Normals,
    Hit,
    Reactive,
    SpecularMv,
}

impl Guide {
    fn format(self) -> DXGI_FORMAT {
        match self {
            Guide::Albedo | Guide::Specular | Guide::Normals => FORMAT,
            Guide::Hit => HIT_FORMAT,
            Guide::Reactive => REACTIVE_FORMAT,
            Guide::SpecularMv => SPEC_MV_FORMAT,
        }
    }
}

struct Targets<T> {
    size: [u32; 2],
    guides: [T; 3],
    hit: Option<T>,
    reactive: Option<T>,
    specular_mv: Option<T>,
}

pub(super) struct Outputs<T = ID3D12Resource> {
    pub albedo: T,
    pub specular: T,
    pub normals: T,
    pub hit: Option<T>,
    pub reactive: Option<T>,
    pub specular_mv: Option<T>,
}

fn fill<T: Clone, E>(
    held: &mut Option<Targets<T>>,
    size: [u32; 2],
    want: [bool; 3],
    mut make: impl FnMut(Guide) -> Result<T, E>,
) -> Result<Outputs<T>, E> {
    // Release old render-size textures before allocating the new size.
    let t = match held.take().filter(|t| t.size == size) {
        Some(t) => held.insert(t),
        None => {
            let guides = [make(Guide::Albedo)?, make(Guide::Specular)?, make(Guide::Normals)?];
            held.insert(Targets { size, guides, hit: None, reactive: None, specular_mv: None })
        }
    };
    if want[0] && t.hit.is_none() {
        t.hit = Some(make(Guide::Hit)?);
    }
    if want[1] && t.reactive.is_none() {
        t.reactive = Some(make(Guide::Reactive)?);
    }
    if want[2] && t.specular_mv.is_none() {
        t.specular_mv = Some(make(Guide::SpecularMv)?);
    }
    let [albedo, specular, normals] = t.guides.clone();
    Ok(Outputs {
        albedo,
        specular,
        normals,
        hit: t.hit.clone().filter(|_| want[0]),
        reactive: t.reactive.clone().filter(|_| want[1]),
        specular_mv: t.specular_mv.clone().filter(|_| want[2]),
    })
}

struct HeldTargets(Option<Targets<ID3D12Resource>>);
// SAFETY: D3D12 resources are free-threaded; accessed under `TARGETS`' lock.
unsafe impl Send for HeldTargets {}
static TARGETS: Mutex<HeldTargets> = Mutex::new(HeldTargets(None));

pub(super) fn release_targets() {
    let targets = TARGETS.lock().unwrap_or_else(|e| e.into_inner()).0.take();
    drop(targets);
    let ring = RING.lock().unwrap_or_else(|e| e.into_inner()).0.take();
    drop(ring);
}

const DEFAULT_HEAP: D3D12_HEAP_PROPERTIES = D3D12_HEAP_PROPERTIES {
    Type: D3D12_HEAP_TYPE_DEFAULT,
    CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
    MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
    CreationNodeMask: 0,
    VisibleNodeMask: 0,
};

fn create_texture(device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT) -> windows::core::Result<ID3D12Resource> {
    let mut texture: Option<ID3D12Resource> = None;
    // SAFETY: committed texture created in `D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE` (`LAYOUT_SHADER_RESOURCE`).
    unsafe {
        device.CreateCommittedResource(
            &DEFAULT_HEAP,
            D3D12_HEAP_FLAG_NONE,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(size[0]),
                Height: size[1],
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE,
            None,
            &mut texture,
        )?;
    }
    let texture = texture.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
    crate::hostmem::committed(crate::hostmem::Pool::RayTracing, &DEFAULT_HEAP, &texture);
    Ok(texture)
}

fn targets(device: &ID3D12Device, size: [u32; 2], want: [bool; 3]) -> Result<Outputs, String> {
    let mut held = TARGETS.lock().unwrap_or_else(|e| e.into_inner());
    fill(&mut held.0, size, want, |guide| {
        let made = create_texture(device, size, guide.format());
        if made.is_ok() {
            tracing::info!(?size, ?guide, "Ray Reconstruction: guide texture made");
        }
        made
    })
    .map_err(|e| format!("failed creating {}x{} RR guide textures: {e}", size[0], size[1]))
}

#[allow(clippy::too_many_arguments)]
fn make_views(
    device: &ID3D12Device,
    heap: &ID3D12DescriptorHeap,
    slot: usize,
    inputs: &[Input<'_>; 4],
    hit: Option<(&ID3D12Resource, DXGI_FORMAT)>,
    color: Option<(&ID3D12Resource, DXGI_FORMAT)>,
    depth: Option<(&ID3D12Resource, DXGI_FORMAT)>,
    mv: Option<(&ID3D12Resource, DXGI_FORMAT)>,
    outputs: &[Option<&ID3D12Resource>; 6],
) -> D3D12_GPU_DESCRIPTOR_HANDLE {
    let srv = |format: DXGI_FORMAT| D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
    };
    // SAFETY: views of live resources written into an idle slot of the ring.
    unsafe {
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        let offset = slot_offset(slot, step);
        let start = heap.GetCPUDescriptorHandleForHeapStart().ptr + offset;
        let at = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start + i * step };
        for (i, input) in inputs.iter().enumerate() {
            device.CreateShaderResourceView(input.texture, Some(&srv(view_format(input))), at(i));
        }
        let (hit_res, hit_format) = match hit {
            Some((h, f)) => (Some(h), f),
            None => (None, DXGI_FORMAT_R32_FLOAT),
        };
        device.CreateShaderResourceView(hit_res, Some(&srv(hit_format)), at(4));
        let (color_res, color_format) = match color {
            Some((c, f)) => (Some(c), f),
            None => (None, FORMAT),
        };
        device.CreateShaderResourceView(color_res, Some(&srv(color_format)), at(5));
        let (depth_res, depth_format) = match depth {
            Some((d, f)) => (Some(d), f),
            None => (None, DXGI_FORMAT_R32_FLOAT),
        };
        device.CreateShaderResourceView(depth_res, Some(&srv(depth_format)), at(6));
        let (mv_res, mv_format) = match mv {
            Some((m, f)) => (Some(m), f),
            None => (None, SPEC_MV_FORMAT),
        };
        device.CreateShaderResourceView(mv_res, Some(&srv(mv_format)), at(7));
        for (i, (output, guide)) in outputs.iter().zip(GUIDES).enumerate() {
            let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: guide.format(),
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
            };
            device.CreateUnorderedAccessView(*output, None, Some(&desc), at(8 + i));
        }
        D3D12_GPU_DESCRIPTOR_HANDLE { ptr: heap.GetGPUDescriptorHandleForHeapStart().ptr + offset as u64 }
    }
}

const GUIDES: [Guide; 6] = [Guide::Albedo, Guide::Specular, Guide::Normals, Guide::Hit, Guide::Reactive, Guide::SpecularMv];

fn constants(render: [u32; 2], view: Option<super::View>, hit: bool, reactive: bool, spec_mv: bool) -> [u32; 16] {
    let camera = view.filter(|v| v.scale[0] > 0.0 && v.scale[1] > 0.0);
    let flags = u32::from(hit) | (u32::from(reactive) << 1) | (u32::from(spec_mv) << 2);
    let mut words = [render[0], render[1], NOV.to_bits(), u32::from(camera.is_some()), 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, flags];
    if let Some(v) = camera {
        for (row, axis) in v.view_to_world.iter().take(3).enumerate() {
            words[4 + row * 4..7 + row * 4].copy_from_slice(&[axis[0], axis[1], axis[2]].map(f32::to_bits));
        }
        (words[7], words[11]) = (v.scale[0].to_bits(), v.scale[1].to_bits());
    }
    words
}

fn spec_mv_constants(spec: Option<&SpecMv<'_>>) -> [u32; 40] {
    let mut words = [0u32; 40];
    let Some(s) = spec else {
        return words;
    };
    for (r, row) in s.curr_clip_to_world.iter().enumerate() {
        for (c, &v) in row.iter().enumerate() {
            words[r * 4 + c] = v.to_bits();
        }
    }
    for (r, row) in s.prev_world_to_clip.iter().enumerate() {
        for (c, &v) in row.iter().enumerate() {
            words[16 + r * 4 + c] = v.to_bits();
        }
    }
    words[32] = s.cam_pos[0].to_bits();
    words[33] = s.cam_pos[1].to_bits();
    words[34] = s.cam_pos[2].to_bits();
    words[35] = u32::from(s.depth_inverted);
    words[36] = s.jitter_ndc[0].to_bits();
    words[37] = s.jitter_ndc[1].to_bits();
    words[38] = s.mv_scale[0].to_bits();
    words[39] = s.mv_scale[1].to_bits();
    words
}

/// Room for the six guides' barriers and up to three SRV input brackets (`hit`, `depth`, `mv`).
type Barriers = SmallVec<[Texture; 9]>;

fn barriers_for(outputs: &[Option<&ID3D12Resource>; 6], is_compute: bool) -> (Barriers, Barriers) {
    let (mut to_uav, mut to_srv): (Barriers, Barriers) =
        outputs.iter().flatten().map(|t| srv_to_uav_around(t)).map(|[to_uav, to_srv]| (to_uav, to_srv)).unzip();
    if is_compute {
        crate::barriers::sanitize_compute_textures(&mut to_uav);
        crate::barriers::sanitize_compute_textures(&mut to_srv);
    }
    (to_uav, to_srv)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn record(
    list: &HostList,
    render: [u32; 2],
    kinds: Kinds,
    inputs: &[Input<'_>; 4],
    hit: Option<Hit<'_>>,
    color: Option<&ID3D12Resource>,
    view: Option<super::View>,
    spec_mv: Option<SpecMv<'_>>,
) -> Result<Outputs, String> {
    use windows::core::Interface;
    let Some(host) = crate::host::host() else {
        return Err("host device unavailable".to_owned());
    };
    let made = made(&host.device, kinds)?;
    let is_compute = list.is_compute();
    let hit = hit.filter(|h| hit_readable(h.layout, is_compute)).and_then(|h| {
        // SAFETY: live D3D12 resource.
        let fmt = hit_srv_format(unsafe { h.texture.GetDesc() }.Format)?;
        Some((h, fmt))
    });
    let hit_in = hit.as_ref().map(|(h, fmt)| (h.texture, *fmt));
    let color_in = color.and_then(|c| {
        // SAFETY: live D3D12 resource.
        let fmt = color_srv_format(unsafe { c.GetDesc() }.Format)?;
        Some((c, fmt))
    });
    let spec_mv = spec_mv.and_then(|s| {
        if !hit_readable(s.depth_layout, is_compute) || !hit_readable(s.mv_layout, is_compute) {
            return None;
        }
        if s.depth.as_raw() == s.mv.as_raw() && s.depth_layout != s.mv_layout {
            return None;
        }
        // SAFETY: live D3D12 resources.
        let (depth_desc, mv_desc) = unsafe { (s.depth.GetDesc(), s.mv.GetDesc()) };
        if depth_desc.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
            || mv_desc.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
        {
            return None;
        }
        let depth_fmt = depth_srv_format(depth_desc.Format)?;
        let mv_fmt = mv_srv_format(mv_desc.Format)?;
        Some((s, depth_fmt, mv_fmt))
    });
    let depth_in = spec_mv.as_ref().map(|(s, fmt, _)| (s.depth, *fmt));
    let mv_in = spec_mv.as_ref().map(|(s, _, fmt)| (s.mv, *fmt));
    let spec_params = spec_mv.as_ref().map(|(s, _, _)| s);

    let outputs = targets(&host.device, render, [hit_in.is_some(), color_in.is_some(), spec_mv.is_some()])?;
    let present = [
        Some(&outputs.albedo),
        Some(&outputs.specular),
        Some(&outputs.normals),
        outputs.hit.as_ref(),
        outputs.reactive.as_ref(),
        outputs.specular_mv.as_ref(),
    ];
    let (heap, slot) =
        views_slot(list, &host.device).map_err(|e| format!("failed creating RR guide descriptor heap: {e}"))?;
    let table = make_views(&host.device, &heap, slot, inputs, hit_in, color_in, depth_in, mv_in, &present);
    let words = constants(render, view, hit_in.is_some(), color_in.is_some(), spec_mv.is_some());
    let spec_words = spec_mv_constants(spec_params);
    for tex in present.iter().flatten() {
        list.keep(*tex);
    }
    list.keep(&heap);

    let (mut to_uav, mut to_srv) = barriers_for(&present, is_compute);
    let mut bracketed: SmallVec<[*mut core::ffi::c_void; 3]> = SmallVec::new();
    if let Some((h, _)) = hit.as_ref() {
        push_srv_bracket(&mut to_uav, &mut to_srv, &mut bracketed, h.texture, crate::barriers::WHOLE, h.layout, is_compute);
    }
    if let Some((s, _, _)) = spec_mv.as_ref() {
        push_srv_bracket(&mut to_uav, &mut to_srv, &mut bracketed, s.depth, [0; 6], s.depth_layout, is_compute);
        push_srv_bracket(&mut to_uav, &mut to_srv, &mut bracketed, s.mv, [0; 6], s.mv_layout, is_compute);
    }
    list.mark_work();
    record_textures7(&list.list7, &to_uav);
    // SAFETY: open command list, shader-visible descriptor ring heap & compiled root signature/PSO.
    unsafe {
        list.list.SetDescriptorHeaps(&[Some(heap.clone())]);
        list.list.SetComputeRootSignature(&made.root);
        list.list.SetPipelineState(&made.pso);
        list.list.SetComputeRoot32BitConstants(0, 16, words.as_ptr().cast(), 0);
        list.list.SetComputeRootDescriptorTable(1, table);
        list.list.SetComputeRoot32BitConstants(2, 40, spec_words.as_ptr().cast(), 0);
        list.list.Dispatch(render[0].div_ceil(GROUP), render[1].div_ceil(GROUP), 1);
    }
    record_textures7(&list.list7, &to_srv);
    Ok(outputs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn convert_hlsl_compiles_for_default_kinds() {
        let map = Map::parse(super::super::BUILT_IN).unwrap();
        let source = format!("{}{SOURCE}", Kinds::of(&map).defines());
        let code = crate::host::compile(&source, windows::core::s!("main"), windows::core::s!("cs_5_1"))
            .expect("RR convert HLSL must compile under FXC cs_5_1");
        assert!(!code.is_empty());
    }

    fn block_after(header: &str) -> &'static str {
        let start = SOURCE.find(header).unwrap_or_else(|| panic!("no `{header}` in the shader")) + header.len();
        let mut depth = 1;
        for (i, c) in SOURCE[start..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' if depth == 1 => return &SOURCE[start..start + i],
                '}' => depth -= 1,
                _ => {}
            }
        }
        panic!("`{header}` block never closes")
    }

    #[test]
    fn optional_guides_are_written_only_when_their_input_is_there() {
        for (flag, write) in [
            ("if ((flags & 1u) != 0u) {", "hit_out[id.xy] ="),
            ("if ((flags & 2u) != 0u) {", "reactive_out[id.xy] ="),
            ("if ((flags & 4u) != 0u) {", "spec_mv_out[id.xy] ="),
        ] {
            assert_eq!(SOURCE.matches(write).count(), 1, "`{write}` once in the shader");
            assert!(block_after(flag).contains(write), "`{write}` sits under `{flag}`");
        }
    }

    #[test]
    fn the_traces_misses_reach_the_guide_as_no_hit() {
        let hit = block_after("if ((flags & 1u) != 0u) {");
        assert!(SOURCE.contains("static const float NO_HIT = 65504.0;"), "the largest half");
        assert!(hit.contains("hit_out[id.xy] = (hit > 0.0 && hit < NO_HIT) ? hit : NO_HIT;"));
        // As the shader picks, NaN included: -1 (a miss), 0 and the
        // infinities are no distance; a distance is kept.
        let guide = |hit: f32| if hit > 0.0 && hit < 65504.0 { hit } else { 65504.0 };
        for miss in [-1.0, 0.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 70000.0] {
            assert_eq!(guide(miss), 65504.0, "{miss}");
        }
        assert_eq!(guide(12.5), 12.5);
    }

    #[test]
    fn the_hit_distance_is_bracketed_only_out_of_a_layout_a_view_may_read() {
        use crate::barriers::{LAYOUT_COMMON, LAYOUT_SHADER_RESOURCE, LAYOUT_UNORDERED_ACCESS};
        // Where the trace leaves it: unordered access (and the direct queue's).
        assert!(hit_needs_bracket(LAYOUT_UNORDERED_ACCESS));
        assert!(hit_needs_bracket(20));
        // Where the title took it to be read, or the common layout.
        assert!(!hit_needs_bracket(LAYOUT_SHADER_RESOURCE));
        assert!(!hit_needs_bracket(21));
        assert!(!hit_needs_bracket(LAYOUT_COMMON));
        // A compute list reads none of the direct queue's own layouts.
        assert!(hit_readable(20, false) && hit_readable(21, false));
        assert!(!hit_readable(20, true) && !hit_readable(21, true));
        assert!(hit_readable(LAYOUT_UNORDERED_ACCESS, true) && hit_readable(LAYOUT_SHADER_RESOURCE, true));
    }

    #[test]
    fn oct24_extracts_x_from_low_12_bits_and_y_from_high_12_bits() {
        assert!(SOURCE.contains("float2((float)(p & 0xfff), (float)((p >> 12) & 0xfff))"));
        let decode = |gba: [u8; 3]| -> [f32; 3] {
            let p = u32::from(gba[0]) | (u32::from(gba[1]) << 8) | (u32::from(gba[2]) << 16);
            let ex = (p & 0xfff) as f32 / 2047.5 - 1.0;
            let ey = ((p >> 12) & 0xfff) as f32 / 2047.5 - 1.0;
            let mut n = [ex, ey, 1.0 - ex.abs() - ey.abs()];
            let t = (-n[2]).clamp(0.0, 1.0);
            n[0] -= if n[0] >= 0.0 { t } else { -t };
            n[1] -= if n[1] >= 0.0 { t } else { -t };
            let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            [n[0] / len, n[1] / len, n[2] / len]
        };
        let xq = 3071u32;
        let yq = 1024u32;
        let p = xq | (yq << 12);
        let gba = [(p & 0xff) as u8, ((p >> 8) & 0xff) as u8, ((p >> 16) & 0xff) as u8];
        let n = decode(gba);
        assert!(n[0] > 0.4 && n[1] < -0.4 && n[2] < 0.1);
    }

    fn slot(ring: &mut Option<Ring<(u32, usize)>>, made: &mut u32) -> Option<((u32, usize), usize, Arc<()>)> {
        ring_slot(ring, |slots| {
            *made += 1;
            Ok::<_, ()>((*made, slots))
        })
        .unwrap()
    }

    #[test]
    fn ring_holds_fourteen_views_a_slot() {
        assert_eq!(VIEWS, 14);
        assert_eq!(ring_descriptors(RING_SLOTS), 14 * RING_SLOTS as u32);
        assert_eq!(ring_descriptors(2 * RING_SLOTS), 28 * RING_SLOTS as u32);
    }

    #[test]
    fn a_slot_starts_a_whole_slot_of_views_after_the_one_before() {
        let step = 32;
        assert_eq!(slot_offset(0, step), 0);
        assert_eq!(slot_offset(1, step), 14 * 32);
        assert_eq!(slot_offset(RING_SLOTS - 1, step), (RING_SLOTS - 1) * 14 * 32);
    }

    #[test]
    fn one_heap_serves_every_frame_once_each_list_has_run() {
        let (mut ring, mut made) = (None, 0);
        let mut slots = Vec::new();
        for _ in 0..40 {
            let (heap, at, token) = slot(&mut ring, &mut made).expect("a slot");
            assert_eq!(heap, (1, RING_SLOTS));
            slots.push(at);
            drop(token);
        }
        assert_eq!(made, 1);
        let walk: Vec<usize> = (0..40).map(|i| i % RING_SLOTS).collect();
        assert_eq!(slots, walk);
    }

    #[test]
    fn a_slot_a_list_still_holds_is_never_handed_out() {
        let (mut ring, mut made) = (None, 0);
        let mut flying: Vec<(usize, Arc<()>)> = Vec::new();
        for _ in 0..RING_SLOTS * 4 {
            let (_, at, token) = slot(&mut ring, &mut made).expect("a slot");
            assert!(flying.iter().all(|(s, _)| *s != at), "slot {at} handed out while held");
            flying.push((at, token));
            if flying.len() > 3 {
                flying.remove(0);
            }
        }
        assert_eq!(made, 1);
    }

    #[test]
    fn every_slot_held_grows_the_ring_into_a_new_heap() {
        let (mut ring, mut made) = (None, 0);
        let held: Vec<_> = (0..RING_SLOTS).map(|_| slot(&mut ring, &mut made).expect("a slot")).collect();
        assert!(held.iter().all(|(heap, _, _)| *heap == (1, RING_SLOTS)));
        let (heap, at, _token) = slot(&mut ring, &mut made).expect("grown slot");
        assert_eq!(heap, (2, 2 * RING_SLOTS));
        assert_eq!(at, 0);
        assert!(held.iter().all(|(_, _, token)| Arc::strong_count(token) == 1));
    }

    #[test]
    fn the_ring_stops_growing_at_its_most() {
        let (mut ring, mut made) = (None, 0);
        let mut held = Vec::new();
        while let Some(taken) = slot(&mut ring, &mut made) {
            held.push(taken);
            assert!(held.len() <= 2 * RING_MOST);
        }
        let largest = held.iter().map(|((_, slots), _, _)| *slots).max();
        assert_eq!(largest, Some(RING_MOST));
    }

    fn fill_counted(
        held: &mut Option<Targets<(Guide, u32)>>,
        size: [u32; 2],
        want: [bool; 3],
        made: &mut Vec<Guide>,
    ) -> Outputs<(Guide, u32)> {
        fill(held, size, want, |g| {
            made.push(g);
            Ok::<_, ()>((g, made.len() as u32))
        })
        .unwrap()
    }

    #[test]
    fn no_hit_distance_or_colour_makes_only_the_three_guides() {
        let (mut held, mut made) = (None, Vec::new());
        let out = fill_counted(&mut held, [1920, 1080], [false, false, false], &mut made);
        assert_eq!(made, [Guide::Albedo, Guide::Specular, Guide::Normals]);
        assert!(out.hit.is_none() && out.reactive.is_none() && out.specular_mv.is_none());
    }

    #[test]
    fn an_optional_target_is_made_when_first_asked_and_kept_while_unasked() {
        let (mut held, mut made) = (None, Vec::new());
        fill_counted(&mut held, [1920, 1080], [false, false, false], &mut made);
        let asked = fill_counted(&mut held, [1920, 1080], [true, true, true], &mut made);
        assert_eq!(made[3..], [Guide::Hit, Guide::Reactive, Guide::SpecularMv]);
        let unasked = fill_counted(&mut held, [1920, 1080], [false, false, false], &mut made);
        assert!(unasked.hit.is_none() && unasked.reactive.is_none() && unasked.specular_mv.is_none());
        let again = fill_counted(&mut held, [1920, 1080], [true, false, true], &mut made);
        assert_eq!(made.len(), 6);
        assert_eq!(again.hit, asked.hit);
        assert_eq!(again.specular_mv, asked.specular_mv);
        assert!(again.reactive.is_none());
    }

    #[test]
    fn a_new_render_size_makes_the_targets_again() {
        let (mut held, mut made) = (None, Vec::new());
        let first = fill_counted(&mut held, [1920, 1080], [true, false, true], &mut made);
        let second = fill_counted(&mut held, [2560, 1440], [false, false, false], &mut made);
        assert_eq!(made[5..], [Guide::Albedo, Guide::Specular, Guide::Normals]);
        assert_ne!(first.albedo, second.albedo);
        let third = fill_counted(&mut held, [2560, 1440], [true, false, true], &mut made);
        assert_eq!(&made[8..], &[Guide::Hit, Guide::SpecularMv]);
        assert_ne!(third.hit, first.hit);
        assert_ne!(third.specular_mv, first.specular_mv);
    }

    #[test]
    fn typeless_color_hit_depth_and_mv_formats_map_safely_or_skip() {
        assert_eq!(color_srv_format(DXGI_FORMAT_R16G16B16A16_TYPELESS), Some(DXGI_FORMAT_R16G16B16A16_FLOAT));
        assert_eq!(color_srv_format(DXGI_FORMAT_R32G32B32A32_TYPELESS), Some(DXGI_FORMAT_R32G32B32A32_FLOAT));
        assert_eq!(color_srv_format(DXGI_FORMAT_R10G10B10A2_TYPELESS), Some(DXGI_FORMAT_R10G10B10A2_UNORM));
        assert_eq!(color_srv_format(DXGI_FORMAT_R8G8B8A8_TYPELESS), Some(DXGI_FORMAT_R8G8B8A8_UNORM));
        assert_eq!(color_srv_format(DXGI_FORMAT_B8G8R8A8_TYPELESS), Some(DXGI_FORMAT_B8G8R8A8_UNORM));
        assert_eq!(color_srv_format(DXGI_FORMAT_R16G16B16A16_FLOAT), Some(DXGI_FORMAT_R16G16B16A16_FLOAT));
        assert_eq!(color_srv_format(DXGI_FORMAT_BC7_TYPELESS), None);
        assert_eq!(color_srv_format(DXGI_FORMAT_UNKNOWN), None);
        assert_eq!(hit_srv_format(DXGI_FORMAT_R16_TYPELESS), Some(DXGI_FORMAT_R16_FLOAT));
        assert_eq!(hit_srv_format(DXGI_FORMAT_R32_TYPELESS), Some(DXGI_FORMAT_R32_FLOAT));
        assert_eq!(hit_srv_format(DXGI_FORMAT_R32_FLOAT), Some(DXGI_FORMAT_R32_FLOAT));
        assert_eq!(hit_srv_format(DXGI_FORMAT_BC7_TYPELESS), None);
        for d32 in [DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32_FLOAT] {
            assert_eq!(depth_srv_format(d32), Some(DXGI_FORMAT_R32_FLOAT));
        }
        for d32s8 in [
            DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
            DXGI_FORMAT_R32G8X24_TYPELESS,
            DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        ] {
            assert_eq!(depth_srv_format(d32s8), Some(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS));
        }
        for d24s8 in [
            DXGI_FORMAT_D24_UNORM_S8_UINT,
            DXGI_FORMAT_R24G8_TYPELESS,
            DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
        ] {
            assert_eq!(depth_srv_format(d24s8), Some(DXGI_FORMAT_R24_UNORM_X8_TYPELESS));
        }
        for d16 in [DXGI_FORMAT_D16_UNORM, DXGI_FORMAT_R16_TYPELESS, DXGI_FORMAT_R16_UNORM] {
            assert_eq!(depth_srv_format(d16), Some(DXGI_FORMAT_R16_UNORM));
        }
        assert_eq!(depth_srv_format(DXGI_FORMAT_R8G8B8A8_UNORM), None);
        assert_eq!(mv_srv_format(DXGI_FORMAT_R16G16_TYPELESS), Some(DXGI_FORMAT_R16G16_FLOAT));
        assert_eq!(mv_srv_format(DXGI_FORMAT_R16G16_FLOAT), Some(DXGI_FORMAT_R16G16_FLOAT));
        assert_eq!(mv_srv_format(DXGI_FORMAT_R32G32_TYPELESS), Some(DXGI_FORMAT_R32G32_FLOAT));
        assert_eq!(mv_srv_format(DXGI_FORMAT_R32G32_FLOAT), Some(DXGI_FORMAT_R32G32_FLOAT));
        assert_eq!(mv_srv_format(DXGI_FORMAT_D32_FLOAT), None);
    }

    #[test]
    fn compute_queue_barriers_strip_all_shading_sync_and_deduplicate_aliased_srv_brackets() {
        let Some(host) = crate::host::host() else {
            return;
        };
        let tex = create_texture(&host.device, [16, 16], FORMAT).unwrap();
        let present = [Some(&tex), None, None, None, None, None];
        let (direct_uav, direct_srv) = barriers_for(&present, false);
        assert_eq!(direct_uav[0].sync[0], crate::barriers::SYNC_ALL_SHADING);
        assert_eq!(direct_srv[0].sync[1], crate::barriers::SYNC_ALL_SHADING);

        let (mut compute_uav, mut compute_srv) = barriers_for(&present, true);
        assert_eq!(compute_uav[0].sync[0] & crate::barriers::SYNC_ALL_SHADING, 0);
        assert_eq!(compute_srv[0].sync[1] & crate::barriers::SYNC_ALL_SHADING, 0);
        assert_ne!(compute_uav[0].sync[0], 0);
        assert_ne!(compute_srv[0].sync[1], 0);

        // `depth_in == mv_in` alias safety: pushing brackets twice for the same resource emits only 1 pair.
        let mut bracketed = SmallVec::new();
        push_srv_bracket(&mut compute_uav, &mut compute_srv, &mut bracketed, &tex, [0; 6], crate::barriers::LAYOUT_UNORDERED_ACCESS, false);
        push_srv_bracket(&mut compute_uav, &mut compute_srv, &mut bracketed, &tex, [0; 6], crate::barriers::LAYOUT_UNORDERED_ACCESS, false);
        assert_eq!(compute_uav.len(), 2);
        assert_eq!(compute_srv.len(), 2);
    }

    static TEST_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn d3d12_rr_gbuffer_conversion_ring_heap_shares_slots_per_list() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = crate::host::host() else {
            return;
        };
        let kinds = Kinds::of(&Map::parse(super::super::BUILT_IN).unwrap());
        // Verify ring-heap sharing across two back-to-back conversions on one list.
        {
            let size = [64, 32];
            let textures: Vec<_> = (0..4).map(|_| create_texture(&host.device, size, FORMAT).unwrap()).collect();
            let inputs: [Input<'_>; 4] = std::array::from_fn(|i| Input { texture: &textures[i], view_format: 0 });
            let list = host.new_list().unwrap();
            let first = record(&list, size, kinds, &inputs, None, None, None, None).unwrap();
            let second = record(&list, size, kinds, &inputs, None, Some(&textures[0]), None, None).unwrap();
            assert!(first.hit.is_none() && first.reactive.is_none() && first.specular_mv.is_none());
            assert!(second.reactive.is_some() && second.specular_mv.is_none());
            assert_eq!(first.albedo, second.albedo);
            let held_slots = |ring: &Ring<ID3D12DescriptorHeap>| ring.tokens.iter().filter(|t| Arc::strong_count(t) > 1).count();
            {
                let ring = RING.lock().unwrap();
                let ring = ring.0.as_ref().expect("ring created");
                assert!(list.kept_for_test(&ring.heap));
                assert_eq!(held_slots(ring), 2);
            }
            list.close();
            list.release();
            {
                let ring = RING.lock().unwrap();
                assert_eq!(held_slots(ring.0.as_ref().unwrap()), 0);
            }
        }
        release_targets();
    }

    fn f32_to_f16_bits(val: f32) -> u16 {
        let bits = val.to_bits();
        let sign = ((bits >> 16) & 0x8000) as u16;
        let exp = ((bits >> 23) & 0xff) as i32;
        let mant = bits & 0x007f_ffff;
        if exp == 255 {
            return sign | 0x7c00 | u16::from(mant != 0);
        }
        let new_exp = exp - 127 + 15;
        if new_exp >= 31 {
            return sign | 0x7c00;
        }
        if new_exp <= 0 {
            return sign;
        }
        let round = (mant >> 12) & 1;
        let mut h = sign | ((new_exp as u16) << 10) | ((mant >> 13) as u16);
        if round != 0 && ((mant & 0x0fff) != 0 || (h & 1) != 0) {
            h += 1;
        }
        h
    }

    fn f16_bits_to_f32(h: u16) -> f32 {
        let sign = u32::from(h & 0x8000) << 16;
        let exp = u32::from((h >> 10) & 0x1f);
        let mant = u32::from(h & 0x03ff);
        let bits = match exp {
            0 if mant == 0 => sign,
            0 => {
                let mut m = mant;
                let mut e = -14i32;
                while (m & 0x0400) == 0 {
                    m <<= 1;
                    e -= 1;
                }
                sign | (((e + 127) as u32) << 23) | ((m & 0x03ff) << 13)
            }
            31 => sign | 0x7f80_0000 | (mant << 13),
            _ => sign | ((exp + 127 - 15) << 23) | (mant << 13),
        };
        f32::from_bits(bits)
    }

    #[test]
    fn d3d12_gpu_synthesizes_exact_virtual_reflected_point_specular_mvec() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = crate::host::host() else {
            return;
        };
        let kinds = Kinds::of(&Map::parse(super::super::BUILT_IN).unwrap());
        let size = [16u32, 16u32];
        let (w, h) = (size[0] as usize, size[1] as usize);
        let aspect = size[0] as f32 / size[1] as f32;
        let fov = std::f32::consts::FRAC_PI_3; // 60 deg
        let planes = [0.1_f32, 20000.0];

        let make_cam_matrices = |at: [f32; 3], yaw_deg: f32| -> (super::super::View, [[f32; 4]; 4], [[f32; 4]; 4]) {
            let (sy, cy) = yaw_deg.to_radians().sin_cos();
            let cam = crate::dlssfg::Camera {
                matrix: [
                    [cy, 0.0, -sy, 0.0],
                    [0.0, 1.0, 0.0, 0.0],
                    [sy, 0.0, cy, 0.0],
                    [at[0], at[1], at[2], 1.0],
                ],
                near: planes[0],
                far: planes[1],
                fov_degrees: fov.to_degrees(),
                aspect,
            };
            let view = super::super::View::of_camera(&cam, size).unwrap();
            let vtc = crate::dlss::view_to_clip(planes, fov, aspect, true).unwrap();
            let w2c_f64 = super::super::mat4_mul_f64(&view.world_to_view, &vtc);
            let w2c = super::super::mat4_to_f32(&w2c_f64).unwrap();
            let c2w = super::super::mat4_inv_f64(&w2c_f64).unwrap();
            (view, w2c, c2w)
        };
        let mul4 = |v: [f32; 4], m: &[[f32; 4]; 4]| -> [f32; 4] {
            std::array::from_fn(|j| (0..4).map(|i| v[i] * m[i][j]).sum())
        };

        // Helper uploading 2D row data to a default-heap texture and reading back `R16G16_FLOAT` output.
        // SAFETY: temporary D3D12 upload/readback buffers, barriers, and command execution on live host device.
        unsafe {
            let upload_heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
            let readback_heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
            let make_buffer = |heap: &D3D12_HEAP_PROPERTIES, bytes: u64, state: D3D12_RESOURCE_STATES| -> ID3D12Resource {
                let mut res: Option<ID3D12Resource> = None;
                host.device
                    .CreateCommittedResource(
                        heap,
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                            Width: bytes,
                            Height: 1,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            Format: DXGI_FORMAT_UNKNOWN,
                            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                            ..Default::default()
                        },
                        state,
                        None,
                        &mut res,
                    )
                    .unwrap();
                res.unwrap()
            };
            let upload_tex = |width: u32, height: u32, format: DXGI_FORMAT, bpp: usize, rows: &[u8]| -> ID3D12Resource {
                let tex = create_texture(&host.device, [width, height], format).unwrap();
                let pitch = (width as usize * bpp).div_ceil(256) * 256;
                let buf = make_buffer(&upload_heap, (pitch * height as usize) as u64, D3D12_RESOURCE_STATE_GENERIC_READ);
                let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
                buf.Map(0, None, Some(&mut ptr)).unwrap();
                let dst = std::slice::from_raw_parts_mut(ptr.cast::<u8>(), pitch * height as usize);
                dst.fill(0);
                for y in 0..height as usize {
                    let row_bytes = width as usize * bpp;
                    dst[y * pitch..y * pitch + row_bytes]
                        .copy_from_slice(&rows[y * row_bytes..(y + 1) * row_bytes]);
                }
                buf.Unmap(0, None);

                let list = host.new_list().unwrap();
                let [to_copy, to_srv] = crate::barriers::around(
                    &tex,
                    crate::barriers::WHOLE,
                    crate::barriers::LAYOUT_SHADER_RESOURCE,
                    crate::barriers::ACCESS_COPY_DEST,
                );
                record_textures7(&list.list7, &[to_copy]);
                let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&buf),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: format,
                                Width: width,
                                Height: height,
                                Depth: 1,
                                RowPitch: pitch as u32,
                            },
                        },
                    },
                };
                let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&tex),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                list.list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
                record_textures7(&list.list7, &[to_srv]);
                list.close();
                let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
                host.run_own(&list.list, &fence, 1).unwrap();
                while fence.GetCompletedValue() < 1 {
                    std::thread::yield_now();
                }
                list.release();
                tex
            };

            // Build 16x16 test G-buffer:
            // - (4, 4): glossy reflector (`gloss = 0.90 -> roughness = 0.10`), planar mirror at z = -10, hit = 15
            // - (8, 4): glossy sky reflector (`gloss = 0.95 -> roughness = 0.05`), mirror at z = -10, hit = -1 (miss -> 10 km)
            // - (12, 4): diffuse surface (`gloss = 0.02 -> roughness = 0.98 > 0.92`) -> falls back to `surf_mv`
            // - (4, 12): sky depth (`z_hw = 0.0` with `depth_inverted = true`) -> falls back to `surf_mv`
            // - (12, 12): unwritten G-buffer (`0, 0, 0, 0`) -> falls back to `surf_mv`
            let mut albedo_bytes = vec![0u8; w * h * 4];
            let mut normals_bytes = vec![0u8; w * h * 4];
            let mut specular_bytes = vec![0u8; w * h * 4];
            // Encode oct24 +Z normal (0, 0, +1): e = (0, 0) -> xq = 2048, yq = 2048.
            let p_oct = 2048u32 | (2048u32 << 12);
            let oct_gba = [(p_oct & 0xff) as u8, ((p_oct >> 8) & 0xff) as u8, ((p_oct >> 16) & 0xff) as u8];
            for y in 0..h {
                for x in 0..w {
                    if (x, y) == (12, 12) {
                        continue; // unwritten G-buffer pixel
                    }
                    let idx = (y * w + x) * 4;
                    albedo_bytes[idx..idx + 4].copy_from_slice(&[128, 128, 128, 255]);
                    specular_bytes[idx..idx + 4].copy_from_slice(&[180, 180, 180, 255]);
                    let gloss = if (x, y) == (12, 4) { 5u8 } else { 240u8 }; // 5/255 => rough ~0.98; 240/255 => rough ~0.06
                    normals_bytes[idx] = gloss;
                    normals_bytes[idx + 1..idx + 4].copy_from_slice(&oct_gba);
                }
            }

            let albedo_tex = upload_tex(size[0], size[1], DXGI_FORMAT_R8G8B8A8_UNORM, 4, &albedo_bytes);
            let normals_tex = upload_tex(size[0], size[1], DXGI_FORMAT_R8G8B8A8_UNORM, 4, &normals_bytes);
            let specular_tex = upload_tex(size[0], size[1], DXGI_FORMAT_R8G8B8A8_UNORM, 4, &specular_bytes);
            let inputs = [
                Input { texture: &albedo_tex, view_format: 28 },
                Input { texture: &normals_tex, view_format: 28 },
                Input { texture: &normals_tex, view_format: 28 },
                Input { texture: &specular_tex, view_format: 28 },
            ];

            // Hit distance texture (half-res 8x8 `R32_FLOAT`):
            // pixel (4, 4) samples half-res (2, 2) = 15.0 m; pixel (8, 4) samples (4, 2) = -1.0 (sky miss).
            let mut hit_vals = vec![15.0_f32; (w / 2) * (h / 2)];
            hit_vals[2 * (w / 2) + 4] = -1.0;
            let hit_bytes: Vec<u8> = hit_vals.iter().flat_map(|v| v.to_le_bytes()).collect();
            let hit_tex = upload_tex(size[0] / 2, size[1] / 2, DXGI_FORMAT_R32_FLOAT, 4, &hit_bytes);

            // Surface MV fallback sentinel `(7.5, -3.25)` in texture units with `mv_scale = [2.0, -2.0]`.
            let sentinel_mv = [7.5_f32, -3.25_f32];
            let mv_scale = [2.0_f32, -2.0_f32];
            let mv_bytes: Vec<u8> = (0..w * h)
                .flat_map(|_| [f32_to_f16_bits(sentinel_mv[0]), f32_to_f16_bits(sentinel_mv[1])])
                .flat_map(u16::to_le_bytes)
                .collect();
            let mv_tex = upload_tex(size[0], size[1], DXGI_FORMAT_R16G16_FLOAT, 4, &mv_bytes);

            let run_and_read = |curr_c2w: [[f32; 4]; 4],
                                prev_w2c: [[f32; 4]; 4],
                                cam_pos: [f32; 3],
                                view: super::super::View,
                                jitter_px: [f32; 2],
                                z_plane: f32|
             -> Vec<[f32; 2]> {
                let jitter_ndc = [2.0 * jitter_px[0] / size[0] as f32, -2.0 * jitter_px[1] / size[1] as f32];
                // Depth buffer for plane `z = z_plane` in world space (`z_hw = clip.z / clip.w`), with (4, 12) at 0.0 (sky).
                let (_, curr_w2c, _) = make_cam_matrices(cam_pos, 0.0);
                let _ = curr_w2c;
                // Compute exact hardware depth at each pixel's unjittered ray intersection with `z = z_plane`:
                // since `clip = [P, 1] * curr_w2c` is projective, evaluate `z_hw` directly on plane `z = z_plane`.
                let mut depth_vals = vec![0.0_f32; w * h];
                for py in 0..h {
                    for px in 0..w {
                        if (px, py) == (4, 12) {
                            depth_vals[py * w + px] = 0.0; // sky depth (`depth_inverted = true`)
                            continue;
                        }
                        let raw_uv = [(px as f32 + 0.5) / w as f32, (py as f32 + 0.5) / h as f32];
                        let ndc_j = [raw_uv[0] * 2.0 - 1.0, 1.0 - raw_uv[1] * 2.0];
                        let ndc = [ndc_j[0] - jitter_ndc[0], ndc_j[1] - jitter_ndc[1]];
                        let near_h = mul4([ndc[0], ndc[1], 1.0, 1.0], &curr_c2w);
                        let mid_h = mul4([ndc[0], ndc[1], 0.5, 1.0], &curr_c2w);
                        let p0 = [near_h[0] / near_h[3], near_h[1] / near_h[3], near_h[2] / near_h[3]];
                        let p1 = [mid_h[0] / mid_h[3], mid_h[1] / mid_h[3], mid_h[2] / mid_h[3]];
                        let dir = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
                        let t = (z_plane - p0[2]) / dir[2];
                        let p_surf = [p0[0] + dir[0] * t, p0[1] + dir[1] * t, z_plane];
                        // Recover exact `curr_w2c` by inverting `curr_c2w` so any yaw is supported.
                        let c2w_f64 = curr_c2w.map(|r| r.map(f64::from));
                        let curr_w2c_any = super::super::mat4_inv_f64(&c2w_f64).unwrap();
                        let clip = mul4([p_surf[0], p_surf[1], p_surf[2], 1.0], &curr_w2c_any);
                        depth_vals[py * w + px] = clip[2] / clip[3];
                    }
                }
                let depth_bytes: Vec<u8> = depth_vals.iter().flat_map(|v| v.to_le_bytes()).collect();
                let depth_tex = upload_tex(size[0], size[1], DXGI_FORMAT_R32_TYPELESS, 4, &depth_bytes);

                let list = host.new_list().unwrap();
                let hit = Hit { texture: &hit_tex, layout: crate::barriers::LAYOUT_SHADER_RESOURCE };
                let spec_in = SpecMv {
                    depth: &depth_tex,
                    depth_layout: crate::barriers::LAYOUT_SHADER_RESOURCE,
                    mv: &mv_tex,
                    mv_layout: crate::barriers::LAYOUT_SHADER_RESOURCE,
                    curr_clip_to_world: curr_c2w,
                    prev_world_to_clip: prev_w2c,
                    cam_pos,
                    depth_inverted: true,
                    jitter_ndc,
                    mv_scale,
                };
                let out = record(&list, size, kinds, &inputs, Some(hit), None, Some(view), Some(spec_in)).unwrap();
                let spec_tex = out.specular_mv.expect("SpecularMvec synthesized");

                let pitch = (w * 4).div_ceil(256) * 256;
                let rb = make_buffer(&readback_heap, (pitch * h) as u64, D3D12_RESOURCE_STATE_COPY_DEST);
                let [to_copy, back_srv] = crate::barriers::around(
                    &spec_tex,
                    crate::barriers::WHOLE,
                    crate::barriers::LAYOUT_SHADER_RESOURCE,
                    crate::barriers::ACCESS_COPY_SOURCE,
                );
                record_textures7(&list.list7, &[to_copy]);
                let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&spec_tex),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&rb),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: SPEC_MV_FORMAT,
                                Width: size[0],
                                Height: size[1],
                                Depth: 1,
                                RowPitch: pitch as u32,
                            },
                        },
                    },
                };
                list.list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
                record_textures7(&list.list7, &[back_srv]);
                list.close();
                let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
                host.run_own(&list.list, &fence, 1).unwrap();
                while fence.GetCompletedValue() < 1 {
                    std::thread::yield_now();
                }
                list.release();

                let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
                rb.Map(0, None, Some(&mut ptr)).unwrap();
                let raw = std::slice::from_raw_parts(ptr.cast::<u8>(), pitch * h);
                let mut decoded = Vec::with_capacity(w * h);
                for py in 0..h {
                    for px in 0..w {
                        let base = py * pitch + px * 4;
                        let hx = u16::from_le_bytes([raw[base], raw[base + 1]]);
                        let hy = u16::from_le_bytes([raw[base + 2], raw[base + 3]]);
                        decoded.push([f16_bits_to_f32(hx), f16_bits_to_f32(hy)]);
                    }
                }
                rb.Unmap(0, None);
                decoded
            };

            // 1) Stationary camera with non-zero subpixel jitter `(+0.37, -0.21)`:
            // unjittering must cancel subpixel jitter so glossy pixels produce ~0 motion vector!
            let (curr_view, curr_w2c, curr_c2w) = make_cam_matrices([0.0, 0.0, 0.0], 0.0);
            let stationary = run_and_read(curr_c2w, curr_w2c, [0.0, 0.0, 0.0], curr_view, [0.37, -0.21], -10.0);
            for &(px, py) in &[(4usize, 4usize), (8, 4)] {
                let mv = stationary[py * w + px];
                assert!(mv[0].abs() < 0.01 && mv[1].abs() < 0.01, "stationary ({px},{py}) expected ~0, got {mv:?}");
            }
            // Fallbacks still copy `sentinel_mv`: diffuse (12, 4), sky depth (4, 12), unwritten (12, 12).
            for &(px, py) in &[(12usize, 4usize), (4, 12), (12, 12)] {
                let mv = stationary[py * w + px];
                assert!((mv[0] - sentinel_mv[0]).abs() < 0.01 && (mv[1] - sentinel_mv[1]).abs() < 0.01, "fallback ({px},{py}) got {mv:?}");
            }

            // 2) Lateral camera translation (prev x = -2.0 -> curr x = 0.0) + yaw rotation (prev 4 deg -> curr 0 deg) + jitter:
            // verify GPU `RG16_FLOAT` output matches exact CPU virtual-point projection for both finite hit (15 m) and sky miss (10 km)!
            let (_, prev_w2c, _) = make_cam_matrices([-2.0, 0.5, 0.0], 4.0);
            let jitter_px = [-0.29_f32, 0.41];
            let moving = run_and_read(curr_c2w, prev_w2c, [0.0, 0.0, 0.0], curr_view, jitter_px, -10.0);

            let cpu_expected = |px: usize, py: usize, d_hit: f32| -> [f32; 2] {
                let jitter_ndc = [2.0 * jitter_px[0] / w as f32, -2.0 * jitter_px[1] / h as f32];
                let raw_uv = [(px as f32 + 0.5) / w as f32, (py as f32 + 0.5) / h as f32];
                let ndc_j = [raw_uv[0] * 2.0 - 1.0, 1.0 - raw_uv[1] * 2.0];
                let ndc = [ndc_j[0] - jitter_ndc[0], ndc_j[1] - jitter_ndc[1]];
                let uv = [ndc[0] * 0.5 + 0.5, 0.5 - ndc[1] * 0.5];
                // Intersect unjittered ray from `cam_pos = (0,0,0)` with plane `z = -10.0`.
                let near_h = mul4([ndc[0], ndc[1], 1.0, 1.0], &curr_c2w);
                let p_near = [near_h[0] / near_h[3], near_h[1] / near_h[3], near_h[2] / near_h[3]];
                let scale_t = -10.0 / p_near[2];
                let p_surf = [p_near[0] * scale_t, p_near[1] * scale_t, -10.0];
                let len = (p_surf[0] * p_surf[0] + p_surf[1] * p_surf[1] + p_surf[2] * p_surf[2]).sqrt();
                let v_inc = [p_surf[0] / len, p_surf[1] / len, p_surf[2] / len];
                let p_virt = [p_surf[0] + v_inc[0] * d_hit, p_surf[1] + v_inc[1] * d_hit, p_surf[2] + v_inc[2] * d_hit];
                let prev_clip = mul4([p_virt[0], p_virt[1], p_virt[2], 1.0], &prev_w2c);
                let prev_ndc = [prev_clip[0] / prev_clip[3], prev_clip[1] / prev_clip[3]];
                let prev_uv = [prev_ndc[0] * 0.5 + 0.5, 0.5 - prev_ndc[1] * 0.5];
                let delta = [(prev_uv[0] - uv[0]) * w as f32, (prev_uv[1] - uv[1]) * h as f32];
                [delta[0] / mv_scale[0], delta[1] / mv_scale[1]]
            };

            let got_hit = moving[4 * w + 4];
            let want_hit = cpu_expected(4, 4, 15.0);
            assert!(
                (got_hit[0] - want_hit[0]).abs() < 0.02 && (got_hit[1] - want_hit[1]).abs() < 0.02,
                "virtual hit (15m): GPU {got_hit:?} vs CPU {want_hit:?}"
            );

            let got_sky = moving[4 * w + 8];
            let want_sky = cpu_expected(8, 4, 10000.0);
            assert!(
                (got_sky[0] - want_sky[0]).abs() < 0.02 && (got_sky[1] - want_sky[1]).abs() < 0.02,
                "sky miss (10km): GPU {got_sky:?} vs CPU {want_sky:?}"
            );
            // Sky reflection (`d_hit = 10000m`) must differ substantially from foreground virtual reflection (`d_hit = 15m`) under translation!
            assert!((got_hit[0] - got_sky[0]).abs() > 0.25, "parallax difference: hit {got_hit:?} vs sky {got_sky:?}");

            // 3) Display-resolution (32x32) `mv_in` in `LAYOUT_UNORDERED_ACCESS` (tests both `mv_in.GetDimensions`
            // resampling and automatic UAV -> SRV -> UAV input barrier bracketing).
            let hi_mv_val = [-4.25_f32, 6.5_f32];
            let hi_mv_bytes: Vec<u8> = (0..(32 * 32))
                .flat_map(|_| [f32_to_f16_bits(hi_mv_val[0]), f32_to_f16_bits(hi_mv_val[1])])
                .flat_map(u16::to_le_bytes)
                .collect();
            let hi_mv_tex = upload_tex(32, 32, DXGI_FORMAT_R16G16_TYPELESS, 4, &hi_mv_bytes);
            let sky_depth_tex = upload_tex(size[0], size[1], DXGI_FORMAT_R32_TYPELESS, 4, &vec![0u8; w * h * 4]);
            let list = host.new_list().unwrap();
            let [mv_to_uav, mv_back_srv] = srv_to_uav_around(&hi_mv_tex);
            record_textures7(&list.list7, &[mv_to_uav]);
            let spec_in = SpecMv {
                depth: &sky_depth_tex,
                depth_layout: crate::barriers::LAYOUT_SHADER_RESOURCE,
                mv: &hi_mv_tex,
                mv_layout: crate::barriers::LAYOUT_UNORDERED_ACCESS,
                curr_clip_to_world: curr_c2w,
                prev_world_to_clip: curr_w2c,
                cam_pos: [0.0, 0.0, 0.0],
                depth_inverted: true,
                jitter_ndc: [0.0, 0.0],
                mv_scale,
            };
            let out = record(&list, size, kinds, &inputs, None, None, Some(curr_view), Some(spec_in)).unwrap();
            // `record` must have restored `hi_mv_tex` back to `LAYOUT_UNORDERED_ACCESS`, so `mv_back_srv` transitions cleanly from UAV -> SRV.
            record_textures7(&list.list7, &[mv_back_srv]);
            let spec_tex = out.specular_mv.unwrap();
            let pitch = (w * 4).div_ceil(256) * 256;
            let rb = make_buffer(&readback_heap, (pitch * h) as u64, D3D12_RESOURCE_STATE_COPY_DEST);
            let [to_copy, back_srv] = crate::barriers::around(
                &spec_tex,
                crate::barriers::WHOLE,
                crate::barriers::LAYOUT_SHADER_RESOURCE,
                crate::barriers::ACCESS_COPY_SOURCE,
            );
            record_textures7(&list.list7, &[to_copy]);
            let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&spec_tex),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&rb),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: SPEC_MV_FORMAT,
                            Width: size[0],
                            Height: size[1],
                            Depth: 1,
                            RowPitch: pitch as u32,
                        },
                    },
                },
            };
            list.list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
            record_textures7(&list.list7, &[back_srv]);
            list.close();
            let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            host.run_own(&list.list, &fence, 1).unwrap();
            while fence.GetCompletedValue() < 1 {
                std::thread::yield_now();
            }
            list.release();
            let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
            rb.Map(0, None, Some(&mut ptr)).unwrap();
            let raw = std::slice::from_raw_parts(ptr.cast::<u8>(), 4);
            let rx = f16_bits_to_f32(u16::from_le_bytes([raw[0], raw[1]]));
            let ry = f16_bits_to_f32(u16::from_le_bytes([raw[2], raw[3]]));
            rb.Unmap(0, None);
            assert!((rx - hi_mv_val[0]).abs() < 0.01 && (ry - hi_mv_val[1]).abs() < 0.01, "resampled typeless UAV mv got ({rx}, {ry})");
        }
        release_targets();
    }

    #[test]
    #[ignore = "hardware GPU timestamp benchmark; run with --ignored --nocapture"]
    fn d3d12_rr_gbuffer_conversion_executes_and_benchmarks_on_host_gpu() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = crate::host::host() else {
            return;
        };
        let kinds = Kinds::of(&Map::parse(super::super::BUILT_IN).unwrap());

        // GPU timestamp benchmark at 1440p and 4K render resolutions.
        // SAFETY: creating temporary D3D12 timestamp query heap, readback buffer, and fence on live host device.
        unsafe {
            let mut query_heap: Option<ID3D12QueryHeap> = None;
            host.device
                .CreateQueryHeap(
                    &D3D12_QUERY_HEAP_DESC {
                        Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                        Count: 2,
                        NodeMask: 0,
                    },
                    &mut query_heap,
                )
                .unwrap();
            let query_heap = query_heap.unwrap();
            let readback_heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
            let mut readback: Option<ID3D12Resource> = None;
            host.device
                .CreateCommittedResource(
                    &readback_heap,
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: 16,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        Format: DXGI_FORMAT_UNKNOWN,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut readback,
                )
                .unwrap();
            let readback = readback.unwrap();
            let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let (_, freq) = host.queue_clock(crate::queues::GRAPHICS).unwrap_or((0, 1));
            let mut fence_val = 0u64;

            for (label, size) in [("1440p", [2560, 1440]), ("4K", [3840, 2160])] {
                let inputs_res = [
                    create_texture(&host.device, size, DXGI_FORMAT_R8G8B8A8_UNORM).unwrap(),
                    create_texture(&host.device, size, DXGI_FORMAT_R8G8B8A8_UNORM).unwrap(),
                    create_texture(&host.device, size, DXGI_FORMAT_R8G8B8A8_UNORM).unwrap(),
                    create_texture(&host.device, size, DXGI_FORMAT_R8G8B8A8_UNORM).unwrap(),
                ];
                let color_res = create_texture(&host.device, size, FORMAT).unwrap();
                let hit_res = create_texture(&host.device, [size[0] / 2, size[1] / 2], DXGI_FORMAT_R32_FLOAT).unwrap();
                let inputs: [Input<'_>; 4] = std::array::from_fn(|i| Input { texture: &inputs_res[i], view_format: 28 });

                const RUNS: u32 = 8;
                let mut total_us = 0.0f64;
                for run in 0..=RUNS {
                    let list = host.new_list().unwrap();
                    list.list.EndQuery(&query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                    // Made in `ALL_SHADER_RESOURCE`: read with no bracket.
                    let hit = Hit { texture: &hit_res, layout: crate::barriers::LAYOUT_SHADER_RESOURCE };
                    let _out = record(&list, size, kinds, &inputs, Some(hit), Some(&color_res), None, None).unwrap();
                    list.list.EndQuery(&query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                    list.list.ResolveQueryData(&query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &readback, 0);
                    list.close();
                    fence_val += 1;
                    host.run_own(&list.list, &fence, fence_val).unwrap();
                    while fence.GetCompletedValue() < fence_val {
                        std::thread::yield_now();
                    }
                    list.release();
                    if run > 0 && freq > 0 {
                        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
                        readback.Map(0, None, Some(&mut ptr)).unwrap();
                        let ts = std::slice::from_raw_parts(ptr.cast::<u64>(), 2);
                        let dt = ts[1].saturating_sub(ts[0]);
                        total_us += (dt as f64) * 1e6 / (freq as f64);
                        readback.Unmap(0, None);
                    }
                }
                let avg_us = total_us / f64::from(RUNS);
                eprintln!(
                    "[bench] rr::convert GPU CS ({label} {}x{}, oct24+EnvBRDFApprox2+hit+reactive): {:.2} us ({:.3} ms)",
                    size[0],
                    size[1],
                    avg_us,
                    avg_us / 1000.0
                );
                assert!(avg_us > 0.0 && avg_us < 50_000.0);
            }
        }
        release_targets();
    }
}
