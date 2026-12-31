//! Native AMD FSR Ray Regeneration indirect-specular reflections engine
//! (`DenoisePrepare` -> `ffx::denoiser::Context::dispatch_indirect_specular` ->
//! `DenoiseScatterOut`).
//!
//! Replaces the title's temporal reflection denoiser in place inside the
//! active render graph when FSR upscaling is active and FSR Ray Regeneration
//! is requested (`REVIVE_FSR_RR=1`, `REVIVE_NATIVE_DENOISER=ffx`, or F10 /
//! `settings.ini` `ray_regeneration`). Every precondition is validated before
//! mutating title output targets so any missing guide, frame-0 ordering gap, or
//! unsupported GPU (`NO_PROVIDER`) falls back cleanly to the title's own pass.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use smallvec::SmallVec;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Interface, s};

use super::{Fallback, SpatialStash, TemporalInputs, plan};
use crate::barriers::{Texture, record_textures7};
use crate::host::HostList;
use crate::object::This;
use crate::resource::HostTexture;

const GROUP: u32 = 8;
const PREPARE_SRVS: u32 = 8;
const PREPARE_UAVS: u32 = 5;
const PREPARE_VIEWS: u32 = PREPARE_SRVS + PREPARE_UAVS;
const SCATTER_SRVS: u32 = 2;
const SCATTER_UAVS: u32 = 4;
const SCATTER_VIEWS: u32 = SCATTER_SRVS + SCATTER_UAVS;
const VIEWS_PER_DISPATCH: u32 = PREPARE_VIEWS + SCATTER_VIEWS;

const SCATTER_FLAG_WRITE_WRITTEN: u32 = 1 << 0;
const SCATTER_FLAG_WRITE_HISTORY: u32 = 1 << 1;
const SCATTER_FLAG_GI_CHANNEL_Y: u32 = 1 << 2;
const SCATTER_FLAG_PACKED_FLOAT: u32 = 1 << 3;
const SCATTER_FLAG_PACKED_RGB9E5: u32 = 1 << 4;
const SCATTER_FLAG_PACKED_F16X4_U32X2: u32 = 1 << 5;
const SCATTER_FLAG_PACKED_F16X4_U16X4: u32 = 1 << 6;

const RING_INITIAL_SLOTS: usize = 8;
const RING_MAX_SLOTS: usize = 48;
const MAX_STASH_ENTRIES: usize = 32;

const SYNC_COMPUTE_SHADING: u32 = 0x80;
const LEGACY_NON_PIXEL_SRV: u32 = 0x40;
const LEGACY_UAV: u32 = 0x8;

static UNSUPPORTED: AtomicBool = AtomicBool::new(false);
static WARNED_UNSUPPORTED: AtomicBool = AtomicBool::new(false);
static DISPATCHED_FRAMES: AtomicU64 = AtomicU64::new(0);
static FALLBACK_FRAMES: AtomicU64 = AtomicU64::new(0);
static ACTIVE_VERSION: Mutex<String> = Mutex::new(String::new());

#[inline]
pub(super) fn is_unsupported() -> bool {
    UNSUPPORTED.load(Relaxed)
}

pub(super) fn status(requested: bool, env_override: Option<bool>) -> String {
    if is_unsupported() {
        return "Unavailable (requires RDNA 4 / RX 9000+ and amd_fidelityfx_denoiser_dx12.dll)."
            .to_owned();
    }
    if !requested {
        if env_override == Some(false) {
            return "Off (disabled by REVIVE_FSR_RR=0).".to_owned();
        }
        return "Off (title reflection denoiser active).".to_owned();
    }
    if crate::dlss::upscaler() != crate::dlss::FSR {
        return "Inactive (requires FSR upscaling).".to_owned();
    }
    if crate::rt::explicitly_off() {
        return "Ray tracing is off. Using title reflection denoiser.".to_owned();
    }
    let used = DISPATCHED_FRAMES.load(Relaxed);
    let fell = FALLBACK_FRAMES.load(Relaxed);
    if used > 0 {
        let ver = ACTIVE_VERSION
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if ver.is_empty() {
            format!("Active ({used} frames, {fell} fallbacks).")
        } else {
            format!("Active (FSR Ray Regeneration {ver}, {used} frames, {fell} fallbacks).")
        }
    } else {
        "On (waiting for reflection pass).".to_owned()
    }
}

// ---- Per-command-list SpatialStash table ----

#[derive(Clone, Copy, Debug)]
struct StashEntry {
    list_key: u64,
    presented_frame: u64,
    stash: SpatialStash,
}

#[derive(Default)]
struct StashTable {
    entries: Vec<StashEntry>,
}

impl StashTable {
    fn put_at(&mut self, list_key: u64, presented_frame: u64, stash: SpatialStash) {
        if list_key == 0 {
            return;
        }
        if let Some(existing) = self.entries.iter_mut().find(|e| e.list_key == list_key) {
            existing.presented_frame = presented_frame;
            existing.stash = stash;
            return;
        }
        if self.entries.len() >= MAX_STASH_ENTRIES {
            self.entries.remove(0);
        }
        self.entries.push(StashEntry {
            list_key,
            presented_frame,
            stash,
        });
    }

    fn take_at(&mut self, list_key: u64, now_presented: u64) -> Option<SpatialStash> {
        let idx = self.entries.iter().position(|e| e.list_key == list_key)?;
        let entry = self.entries.remove(idx);
        (now_presented.saturating_sub(entry.presented_frame) <= 1).then_some(entry.stash)
    }

    fn clear(&mut self) {
        self.entries.clear();
    }
}

static STASH: Mutex<StashTable> = Mutex::new(StashTable {
    entries: Vec::new(),
});

pub(super) fn stash_spatial_inputs(list_key: u64, stash: SpatialStash) {
    let frame = crate::queue::presented();
    STASH
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put_at(list_key, frame, stash);
}

fn take_spatial_inputs(list_key: u64) -> Option<SpatialStash> {
    let now = crate::queue::presented();
    STASH
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take_at(list_key, now)
}

// ---- HLSL Shaders (`DenoisePrepare` and `DenoiseScatterOut`) ----

const PREPARE_HLSL: &str = r#"
#define PREPARE_RS "RootConstants(num32BitConstants=20, b0), DescriptorTable(SRV(t0, numDescriptors=8), UAV(u0, numDescriptors=5))"
cbuffer PrepareConstants : register(b0) {
    uint width;
    uint height;
    float mv_to_uv_x;
    float mv_to_uv_y;
    float proj_a;
    float proj_b;
    float inv_sx;
    float inv_sy;
    float3 cam_right;
    uint flags;
    float3 cam_up;
    uint _pad0;
    float3 cam_back;
    uint _pad1;
};

Texture2D<float>  hw_depth_tex          : register(t0);
Texture2D<float4> motion_vectors_tex    : register(t1);
Texture2D<uint4>  gi_flags_tex          : register(t2);
Texture2D<float4> gbuf_normals_tex      : register(t3);
Texture2D<float4> gbuf_specular_tex     : register(t4);
Texture2D<float4> raw_radiance_tex      : register(t5);
Texture2D<float>  raw_hit_tex           : register(t6);
Texture2D<float>  prev_linear_depth_tex : register(t7);

RWTexture2D<float>        curr_linear_depth_out : register(u0);
RWTexture2D<float4>       motion_vectors_3d_out : register(u1);
RWTexture2D<unorm float4> normals_rough_out     : register(u2);
RWTexture2D<float4>       specular_albedo_out   : register(u3);
RWTexture2D<float4>       spec_signal_in_out    : register(u4);

static const float NO_HIT = 65504.0;

float3 decode_oct24(float3 gba) {
    uint3 b = (uint3)round(saturate(gba) * 255.0);
    uint p = b.x | (b.y << 8u) | (b.z << 16u);
    float2 e = float2((float)(p & 0xfffu), (float)((p >> 12u) & 0xfffu)) / 2047.5 - 1.0;
    float3 n = float3(e, 1.0 - abs(e.x) - abs(e.y));
    float t = saturate(-n.z);
    n.x -= n.x >= 0.0 ? t : -t;
    n.y -= n.y >= 0.0 ? t : -t;
    return n;
}

float2 encode_octahedron_unorm(float3 n) {
    float3 p = n / max(abs(n.x) + abs(n.y) + abs(n.z), 1e-6);
    float2 oct = (p.z >= 0.0)
        ? p.xy
        : ((1.0 - abs(p.yx)) * float2(p.x >= 0.0 ? 1.0 : -1.0, p.y >= 0.0 ? 1.0 : -1.0));
    return saturate(oct * 0.5 + 0.5);
}

float3 EnvBRDFApprox2(float3 SpecularColor, float alpha, float NoV) {
    NoV = saturate(abs(NoV));
    float4 X = float4(1.0, NoV, NoV * NoV, NoV * NoV * NoV);
    float4 Y = float4(1.0, alpha, alpha * alpha, alpha * alpha * alpha);
    float2x2 M1 = float2x2(0.99044, -1.28514, 1.29678, -0.755907);
    float3x3 M2 = float3x3(1.0, 2.92338, 59.4188, 20.3225, -27.0302, 222.592, 121.563, 626.13, 316.627);
    float2x2 M3 = float2x2(0.0365463, 3.32707, 9.0632, -9.04756);
    float3x3 M4 = float3x3(1.0, 3.59685, -1.36772, 9.04401, -16.3174, 9.22949, 5.56589, 19.7886, -20.2123);
    float bias = dot(mul(M1, X.xy), Y.xy) * rcp(dot(mul(M2, X.xyw), Y.xyw));
    float scale = dot(mul(M3, X.xy), Y.xy) * rcp(dot(mul(M4, X.xzw), Y.xyw));
    bias *= saturate(SpecularColor.g * 50.0);
    return mad(SpecularColor, max(0.0, scale), max(0.0, bias));
}

float3 EnvBRDFApprox(float3 F0, float linear_roughness, float NoV) {
    return EnvBRDFApprox2(F0, linear_roughness * linear_roughness, NoV);
}

float reconstruct_linear_depth(uint2 px) {
    float raw_d = hw_depth_tex[px];
    float far_d = (proj_a >= 0.0) ? 0.0 : 1.0;
    float hw_d = isfinite(raw_d) ? saturate(raw_d) : far_d;
    float denom = hw_d + proj_a;
    float safe_denom = abs(denom) > 1e-7 ? denom : (denom >= 0.0 ? 1e-7 : -1e-7);
    return -proj_b / safe_denom;
}

uint read_gi_flags(uint2 px) {
    uint4 v = gi_flags_tex[px];
    return ((flags & 4u) != 0u) ? v.y : v.x;
}

bool is_reflective_gi(uint gi) {
    return (gi != 0u) && ((gi & 4u) == 0u);
}

[RootSignature(PREPARE_RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) {
        return;
    }

    // 1. Signed view-space linear depth (`pView.z = -d < 0` in right-handed -Z view space).
    float curr_z = reconstruct_linear_depth(id.xy);
    curr_linear_depth_out[id.xy] = curr_z;

    // 2. 3D motion vectors (`RGBA16F`): `.rg` = UV delta (`PreviousUV - CurrentUV`),
    // `.b` = `prev_linear_depth(curr_uv + mv_uv) - curr_linear_depth` (0 on reset/OOB).
    uint2 mv_dim;
    motion_vectors_tex.GetDimensions(mv_dim.x, mv_dim.y);
    uint2 mv_px = (mv_dim.x == width && mv_dim.y == height)
        ? id.xy
        : min((id.xy * mv_dim) / uint2(width, height), mv_dim - 1u);
    float2 raw_mv = motion_vectors_tex[mv_px].xy;
    float2 mv_uv = all(isfinite(raw_mv)) ? (raw_mv * float2(mv_to_uv_x, mv_to_uv_y)) : float2(0.0, 0.0);
    float depth_delta = 0.0;
    if ((flags & 1u) == 0u) {
        float2 curr_uv = (float2(id.xy) + 0.5) / float2(width, height);
        float2 prev_uv = curr_uv + mv_uv;
        if (prev_uv.x >= 0.0 && prev_uv.x <= 1.0 && prev_uv.y >= 0.0 && prev_uv.y <= 1.0) {
            int2 prev_px = clamp(
                int2(prev_uv * float2(width, height)),
                int2(0, 0),
                int2((int)width - 1, (int)height - 1)
            );
            float prev_z = prev_linear_depth_tex[prev_px];
            if (isfinite(prev_z)) {
                depth_delta = prev_z - curr_z;
            }
        }
    }
    motion_vectors_3d_out[id.xy] = float4(mv_uv.x, mv_uv.y, depth_delta, 0.0);

    // 3. G-buffer normal + linear roughness (`R10G10B10A2_UNORM`: `.rg` = AMD octahedral UNorm,
    // `.b` = `1 - gloss`, `.a` = 0).
    float4 rt1 = gbuf_normals_tex[id.xy];
    float4 rt2 = gbuf_specular_tex[id.xy];
    bool unwritten = !any(rt1) && !any(rt2.rgb);
    float linear_roughness = unwritten ? 1.0 : saturate(1.0 - saturate(rt1.r));
    float3 world_normal = float3(0.0, 0.0, 1.0);
    if (!unwritten) {
        float3 decoded = decode_oct24(rt1.gba);
        float len_sq = dot(decoded, decoded);
        if (len_sq > 1e-12 && all(isfinite(decoded))) {
            world_normal = decoded * rsqrt(len_sq);
        }
    }
    float2 oct_unorm = encode_octahedron_unorm(world_normal);
    normals_rough_out[id.xy] = float4(oct_unorm.x, oct_unorm.y, linear_roughness, 0.0);

    // 4. Specular albedo (`RGBA16F`, `DISPATCH_NON_ENCODED_ALBEDO`):
    // decode `rt2` `F0 = specSq * (2 - specSq)` and evaluate `max(EnvBRDFApprox(F0, rough, NoV), 1e-3)`.
    float3 spec_raw = saturate(rt2.rgb);
    float3 spec_sq = spec_raw * spec_raw;
    float3 f0 = spec_sq * (2.0 - spec_sq);
    float2 ndc = float2(
        ((float)id.x + 0.5) / (float)width * 2.0 - 1.0,
        1.0 - ((float)id.y + 0.5) / (float)height * 2.0
    );
    float3 ray_dir = ndc.x * inv_sx * cam_right + ndc.y * inv_sy * cam_up - cam_back;
    float ray_len_sq = dot(ray_dir, ray_dir);
    float3 view_ray = (ray_len_sq > 1e-12 && all(isfinite(ray_dir)))
        ? (ray_dir * rsqrt(ray_len_sq))
        : float3(0.0, 0.0, -1.0);
    float n_dot_v = saturate(abs(dot(world_normal, -view_ray)));
    float3 spec_albedo = unwritten
        ? float3(1e-3, 1e-3, 1e-3)
        : max(EnvBRDFApprox(f0, linear_roughness, n_dot_v), float3(1e-3, 1e-3, 1e-3));
    specular_albedo_out[id.xy] = float4(spec_albedo, 1.0);

    // 5. Indirect specular signal (`RGBA16F`): `.rgb` = raw unmodulated radiance
    // (1:1 at full-res, or 2x2 nearest-depth valid texel at half-res; 0 where `gi == 0 || (gi & 4) != 0`),
    // `.a` = `clamp(hit_dist, 0.0, 65504.0)` (`65504.0` on miss `< 0` or unbound hit).
    uint gi = read_gi_flags(id.xy);
    float3 sig_rgb = float3(0.0, 0.0, 0.0);
    float sig_hit = NO_HIT;
    if (is_reflective_gi(gi)) {
        uint2 raw_dim;
        raw_radiance_tex.GetDimensions(raw_dim.x, raw_dim.y);
        uint2 hit_dim = uint2(0u, 0u);
        bool has_hit = (flags & 2u) != 0u;
        if (has_hit) {
            raw_hit_tex.GetDimensions(hit_dim.x, hit_dim.y);
            has_hit = (hit_dim.x > 0u && hit_dim.y > 0u);
        }

        if (raw_dim.x == width && raw_dim.y == height) {
            float3 r = raw_radiance_tex[id.xy].rgb;
            sig_rgb = all(isfinite(r)) ? max(r, 0.0) : float3(0.0, 0.0, 0.0);
            if (has_hit) {
                uint2 h_px = (hit_dim.x == width && hit_dim.y == height)
                    ? id.xy
                    : min((id.xy * hit_dim) / uint2(width, height), hit_dim - 1u);
                float h = raw_hit_tex[h_px];
                sig_hit = (isfinite(h) && h >= 0.0) ? min(h, NO_HIT) : NO_HIT;
            }
        } else if (raw_dim.x > 0u && raw_dim.y > 0u) {
            // This branch is uniform across the dispatch. For exact 2:1 input
            // floor((p + 0.5) / 2 - 0.5) is (p - 1) >> 1, including p=0.
            bool exact_half = all(raw_dim * 2u == uint2(width, height));
            int2 base;
            [branch] if (exact_half) {
                base = (int2(id.xy) - 1) >> 1;
            } else {
                float2 uv = (float2(id.xy) + 0.5) / float2(width, height);
                base = int2(floor(uv * float2(raw_dim) - 0.5));
            }
            int2 max_raw = int2((int)raw_dim.x - 1, (int)raw_dim.y - 1);

            bool found_valid = false;
            float best_valid_diff = 3.402823e38;
            int2 best_valid_hc = clamp(base, int2(0, 0), max_raw);

            bool found_any = false;
            float best_any_diff = 3.402823e38;
            int2 best_any_hc = best_valid_hc;

            [unroll]
            for (int dy = 0; dy <= 1; ++dy) {
                [unroll]
                for (int dx = 0; dx <= 1; ++dx) {
                    int2 hc = clamp(base + int2(dx, dy), int2(0, 0), max_raw);
                    float3 cand_r = raw_radiance_tex[hc].rgb;
                    if (!all(isfinite(cand_r))) {
                        continue;
                    }
                    // hc is already clamped. Avoid two variable divisions for
                    // each of the four taps when the dimensions match exactly.
                    uint2 anchor;
                    [branch] if (exact_half) {
                        anchor = uint2(hc) << 1u;
                    } else {
                        anchor = min((uint2(hc) * uint2(width, height)) / raw_dim,
                                     uint2(width - 1u, height - 1u));
                    }
                    float cand_z = reconstruct_linear_depth(anchor);
                    float diff = abs(cand_z - curr_z);
                    if (!found_any || diff < best_any_diff) {
                        found_any = true;
                        best_any_diff = diff;
                        best_any_hc = hc;
                    }
                    if (is_reflective_gi(read_gi_flags(anchor))) {
                        if (!found_valid || diff < best_valid_diff) {
                            found_valid = true;
                            best_valid_diff = diff;
                            best_valid_hc = hc;
                        }
                    }
                }
            }

            if (found_valid || found_any) {
                int2 chosen = found_valid ? best_valid_hc : best_any_hc;
                sig_rgb = max(raw_radiance_tex[chosen].rgb, 0.0);
                if (has_hit) {
                    uint2 h_px = (hit_dim.x == raw_dim.x && hit_dim.y == raw_dim.y)
                        ? uint2(chosen)
                        : min((id.xy * hit_dim) / uint2(width, height), hit_dim - 1u);
                    float h = raw_hit_tex[h_px];
                    sig_hit = (isfinite(h) && h >= 0.0) ? min(h, NO_HIT) : NO_HIT;
                }
            }
        }
    }
    spec_signal_in_out[id.xy] = float4(sig_rgb, sig_hit);
}
"#;

const SCATTER_HLSL: &str = r#"
#define SCATTER_RS "RootConstants(num32BitConstants=4, b0), DescriptorTable(SRV(t0, numDescriptors=2), UAV(u0, numDescriptors=4))"
cbuffer ScatterConstants : register(b0) {
    uint width;
    uint height;
    uint flags;
    uint _pad0;
};

Texture2D<float4> denoised_tex : register(t0);
Texture2D<uint4>  gi_flags_tex : register(t1);

RWTexture2D<float4> out_written_uav  : register(u0);
RWTexture2D<float4> out_history_uav  : register(u1);
RWTexture2D<float4> out_packed_f_uav : register(u2);
RWTexture2D<uint4>  out_packed_u_uav : register(u3);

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

[RootSignature(SCATTER_RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) {
        return;
    }
    uint4 gi_vec = gi_flags_tex[id.xy];
    uint gi = ((flags & 4u) != 0u) ? gi_vec.y : gi_vec.x;
    if (gi == 0u || (gi & 4u) != 0u) {
        return;
    }
    float3 rgb = denoised_tex[id.xy].rgb;
    float3 safe_rgb = all(isfinite(rgb)) ? max(rgb, 0.0) : float3(0.0, 0.0, 0.0);
    float4 out_val = float4(safe_rgb, 1.0);
    if ((flags & 1u) != 0u) {
        out_written_uav[id.xy] = out_val;
    }
    if ((flags & 2u) != 0u) {
        out_history_uav[id.xy] = out_val;
    }
    if ((flags & 8u) != 0u) {
        out_packed_f_uav[id.xy] = out_val;
    } else if ((flags & 16u) != 0u) {
        out_packed_u_uav[id.xy] = uint4(pack_rgb9e5(safe_rgb), 0u, 0u, 0u);
    } else if ((flags & 32u) != 0u) {
        uint lo = f32tof16(out_val.x) | (f32tof16(out_val.y) << 16u);
        uint hi = f32tof16(out_val.z) | (f32tof16(out_val.w) << 16u);
        out_packed_u_uav[id.xy] = uint4(lo, hi, 0u, 0u);
    } else if ((flags & 64u) != 0u) {
        out_packed_u_uav[id.xy] = uint4(
            f32tof16(out_val.x),
            f32tof16(out_val.y),
            f32tof16(out_val.z),
            f32tof16(out_val.w)
        );
    }
}
"#;

struct ComputePass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

struct Pipelines {
    device_key: usize,
    prepare: ComputePass,
    scatter: ComputePass,
}

// SAFETY: D3D12 root signatures and compute PSOs are free-threaded immutable COM objects.
unsafe impl Send for Pipelines {}
// SAFETY: as above.
unsafe impl Sync for Pipelines {}

impl ComputePass {
    fn compile_and_create(device: &ID3D12Device, hlsl: &str, label: &str) -> Result<Self, String> {
        let bytecode = crate::host::compile(hlsl, s!("main"), s!("cs_5_1"))
            .map_err(|e| format!("{label} HLSL compile failed: {e}"))?;
        // SAFETY: `bytecode` is a valid FXC DXBC blob carrying an embedded `[RootSignature]`.
        unsafe {
            let root: ID3D12RootSignature = device
                .CreateRootSignature(0, &bytecode)
                .map_err(|e| format!("{label} CreateRootSignature failed: {e}"))?;
            let pso: ID3D12PipelineState = device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: bytecode.as_ptr().cast(),
                        BytecodeLength: bytecode.len(),
                    },
                    ..Default::default()
                })
                .map_err(|e| format!("{label} CreateComputePipelineState failed: {e}"))?;
            Ok(Self { root, pso })
        }
    }
}

impl Pipelines {
    fn new(device: &ID3D12Device) -> Result<Self, String> {
        let prepare = ComputePass::compile_and_create(device, PREPARE_HLSL, "DenoisePrepare")?;
        let scatter = ComputePass::compile_and_create(device, SCATTER_HLSL, "DenoiseScatterOut")?;
        Ok(Self {
            device_key: device.as_raw() as usize,
            prepare,
            scatter,
        })
    }
}

static PIPELINES: Mutex<Option<Arc<Pipelines>>> = Mutex::new(None);

fn pipelines_for(device: &ID3D12Device) -> Result<Arc<Pipelines>, &'static str> {
    let key = device.as_raw() as usize;
    let mut slot = PIPELINES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = slot.as_ref().filter(|p| p.device_key == key) {
        return Ok(existing.clone());
    }
    match Pipelines::new(device) {
        Ok(made) => {
            let arc = Arc::new(made);
            *slot = Some(arc.clone());
            Ok(arc)
        }
        Err(why) => {
            static LOGGED: AtomicBool = AtomicBool::new(false);
            if !LOGGED.swap(true, Relaxed) {
                tracing::warn!("FSR Ray Regeneration: shader pipeline creation failed: {why}");
            }
            Err("FSR Ray Regeneration compute pipeline creation failed")
        }
    }
}

// ---- Shader-Visible Descriptor Ring ----

struct Ring<H> {
    device_key: usize,
    heap: H,
    tokens: Vec<Arc<()>>,
    next: usize,
}

impl<H> Ring<H> {
    fn new(device_key: usize, heap: H, slots: usize) -> Self {
        Self {
            device_key,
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
// SAFETY: `ID3D12DescriptorHeap` is free-threaded and guarded by `RING`.
unsafe impl Send for HeldRing {}

static RING: Mutex<HeldRing> = Mutex::new(HeldRing(None));

fn create_shader_visible_heap(
    device: &ID3D12Device,
    num_descriptors: u32,
) -> windows::core::Result<ID3D12DescriptorHeap> {
    // SAFETY: standard creation of a shader-visible CBV/SRV/UAV descriptor heap.
    unsafe {
        device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: num_descriptors,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            ..Default::default()
        })
    }
}

fn acquire_descriptor_slot(
    list: &HostList,
    device: &ID3D12Device,
) -> Result<(ID3D12DescriptorHeap, usize), &'static str> {
    let key = device.as_raw() as usize;
    let mut guard = RING.lock().unwrap_or_else(|e| e.into_inner());
    if guard.0.as_ref().is_some_and(|r| r.device_key != key) {
        guard.0 = None;
    }
    if let Some(ring) = guard.0.as_mut()
        && let Some((slot, token)) = ring.take()
    {
        let heap = ring.heap.clone();
        drop(guard);
        list.hold(Box::new(token));
        return Ok((heap, slot));
    }
    let next_slots = guard
        .0
        .as_ref()
        .map_or(RING_INITIAL_SLOTS, |r| r.tokens.len() * 2);
    if next_slots <= RING_MAX_SLOTS {
        let heap = create_shader_visible_heap(device, VIEWS_PER_DISPATCH * next_slots as u32)
            .map_err(|_| "failed creating FSR Ray Regeneration descriptor ring")?;
        let ring = guard.0.insert(Ring::new(key, heap, next_slots));
        if let Some((slot, token)) = ring.take() {
            let heap = ring.heap.clone();
            drop(guard);
            list.hold(Box::new(token));
            return Ok((heap, slot));
        }
    }
    drop(guard);
    let dedicated = create_shader_visible_heap(device, VIEWS_PER_DISPATCH)
        .map_err(|_| "failed creating overflow FSR Ray Regeneration descriptor heap")?;
    Ok((dedicated, 0))
}

// ---- Committed GuidePool & DenoiserState ----

const DEFAULT_HEAP: D3D12_HEAP_PROPERTIES = D3D12_HEAP_PROPERTIES {
    Type: D3D12_HEAP_TYPE_DEFAULT,
    CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
    MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
    CreationNodeMask: 0,
    VisibleNodeMask: 0,
};

struct GuidePool {
    size: [u32; 2],
    linear_depth: [ID3D12Resource; 2],
    motion_vectors_3d: ID3D12Resource,
    normals_rough: ID3D12Resource,
    specular_albedo: ID3D12Resource,
    spec_signal_in: ID3D12Resource,
    spec_signal_out: ID3D12Resource,
}

fn create_guide_texture(
    device: &ID3D12Device,
    size: [u32; 2],
    format: DXGI_FORMAT,
    label: &str,
    track_hostmem: bool,
) -> Result<ID3D12Resource, String> {
    let mut resource: Option<ID3D12Resource> = None;
    // Created in `NON_PIXEL_SHADER_RESOURCE` (`LAYOUT_SHADER_RESOURCE`), valid
    // on both DIRECT and COMPUTE command lists.
    // SAFETY: valid heap & 2D UAV+SRV texture descriptor on `device`.
    unsafe {
        device
            .CreateCommittedResource(
                &DEFAULT_HEAP,
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: u64::from(size[0]),
                    Height: size[1],
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                None,
                &mut resource,
            )
            .map_err(|e| format!("{label} ({}x{} fmt {}): {e}", size[0], size[1], format.0))?;
    }
    let tex = resource.ok_or_else(|| format!("{label}: null resource returned"))?;
    if track_hostmem {
        crate::hostmem::committed(crate::hostmem::Pool::RayTracing, &DEFAULT_HEAP, &tex);
        crate::host::name(&tex, || format!("ffx_rr {label} {}x{}", size[0], size[1]));
    }
    Ok(tex)
}

impl GuidePool {
    fn new(device: &ID3D12Device, size: [u32; 2], track_hostmem: bool) -> Result<Self, String> {
        let d0 = create_guide_texture(
            device,
            size,
            DXGI_FORMAT_R32_FLOAT,
            "linear_depth[0]",
            track_hostmem,
        )?;
        let d1 = create_guide_texture(
            device,
            size,
            DXGI_FORMAT_R32_FLOAT,
            "linear_depth[1]",
            track_hostmem,
        )?;
        let mv = create_guide_texture(
            device,
            size,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            "motion_vectors_3d",
            track_hostmem,
        )?;
        let nr = create_guide_texture(
            device,
            size,
            DXGI_FORMAT_R10G10B10A2_UNORM,
            "normals_rough",
            track_hostmem,
        )?;
        let sa = create_guide_texture(
            device,
            size,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            "specular_albedo",
            track_hostmem,
        )?;
        let si = create_guide_texture(
            device,
            size,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            "spec_signal_in",
            track_hostmem,
        )?;
        let so = create_guide_texture(
            device,
            size,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            "spec_signal_out",
            track_hostmem,
        )?;
        Ok(Self {
            size,
            linear_depth: [d0, d1],
            motion_vectors_3d: mv,
            normals_rough: nr,
            specular_albedo: sa,
            spec_signal_in: si,
            spec_signal_out: so,
        })
    }

    fn keep_all(&self, list: &HostList) {
        list.keep(&self.linear_depth[0]);
        list.keep(&self.linear_depth[1]);
        list.keep(&self.motion_vectors_3d);
        list.keep(&self.normals_rough);
        list.keep(&self.specular_albedo);
        list.keep(&self.spec_signal_in);
        list.keep(&self.spec_signal_out);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct TemporalStep {
    frame_index: u32,
    curr_depth_idx: usize,
    is_reset: bool,
    camera_position_delta: [f32; 3],
}

#[derive(Default)]
struct TemporalTracker {
    frame_index: u32,
    depth_idx: usize,
    prev_cam_pos: Option<[f32; 3]>,
    last_reset_epoch: Option<u64>,
    last_render: Option<[u32; 2]>,
    force_reset: bool,
}

impl TemporalTracker {
    fn note_gap(&mut self) {
        self.force_reset = true;
    }

    fn reset_all(&mut self) {
        self.prev_cam_pos = None;
        self.last_reset_epoch = None;
        self.last_render = None;
        self.force_reset = true;
    }

    fn prepare(&self, render: [u32; 2], reset_epoch: u64, cam_pos: [f32; 3]) -> TemporalStep {
        let epoch_changed = self.last_reset_epoch != Some(reset_epoch);
        let size_changed = self.last_render != Some(render);
        let is_reset =
            self.force_reset || epoch_changed || size_changed || self.prev_cam_pos.is_none();
        let camera_position_delta = if is_reset {
            [0.0, 0.0, 0.0]
        } else if let Some(prev) = self.prev_cam_pos {
            let dx = prev[0] - cam_pos[0];
            let dy = prev[1] - cam_pos[1];
            let dz = prev[2] - cam_pos[2];
            if dx.is_finite() && dy.is_finite() && dz.is_finite() {
                [dx, dy, dz]
            } else {
                [0.0, 0.0, 0.0]
            }
        } else {
            [0.0, 0.0, 0.0]
        };
        TemporalStep {
            frame_index: self.frame_index,
            curr_depth_idx: self.depth_idx,
            is_reset,
            camera_position_delta,
        }
    }

    fn commit(&mut self, render: [u32; 2], reset_epoch: u64, cam_pos: [f32; 3]) {
        self.frame_index = self.frame_index.wrapping_add(1);
        self.depth_idx ^= 1;
        self.prev_cam_pos = Some(cam_pos);
        self.last_reset_epoch = Some(reset_epoch);
        self.last_render = Some(render);
        self.force_reset = false;
    }
}

#[derive(Default)]
struct DenoiserRuntime {
    device_key: usize,
    context: Option<Arc<crate::ffx::denoiser::Context>>,
    guides: Option<GuidePool>,
    temporal: TemporalTracker,
}

// SAFETY: `ID3D12Resource` and `ffx::denoiser::Context` are guarded by `RUNTIME`'s mutex.
unsafe impl Send for DenoiserRuntime {}

static RUNTIME: Mutex<DenoiserRuntime> = Mutex::new(DenoiserRuntime {
    device_key: 0,
    context: None,
    guides: None,
    temporal: TemporalTracker {
        frame_index: 0,
        depth_idx: 0,
        prev_cam_pos: None,
        last_reset_epoch: None,
        last_render: None,
        force_reset: false,
    },
});

pub(super) fn release_resources() {
    STASH.lock().unwrap_or_else(|e| e.into_inner()).clear();
    let (old_ctx, old_guides) = {
        let mut rt = RUNTIME.lock().unwrap_or_else(|e| e.into_inner());
        rt.temporal.reset_all();
        (rt.context.take(), rt.guides.take())
    };
    drop(old_guides);
    drop(old_ctx);
    let old_ring = RING.lock().unwrap_or_else(|e| e.into_inner()).0.take();
    drop(old_ring);
}

#[inline]
fn context_needs_recreate(current_max: Option<[u32; 2]>, render: [u32; 2]) -> bool {
    match current_max {
        None => true,
        Some(max) => render[0] > max[0] || render[1] > max[1],
    }
}

#[inline]
fn next_context_max_size(current_max: Option<[u32; 2]>, render: [u32; 2]) -> [u32; 2] {
    match current_max {
        None => render,
        Some(max) => [max[0].max(render[0]), max[1].max(render[1])],
    }
}

fn is_permanent_unsupported_error(why: &str) -> bool {
    let lower = why.to_ascii_lowercase();
    let is_oom = (lower.contains("memory") || lower.contains("0x8007000e"))
        && !lower.contains("no_provider")
        && !lower.contains("no provider");
    !is_oom
}

fn mark_permanently_unsupported(why: &str) {
    UNSUPPORTED.store(true, Relaxed);
    if !WARNED_UNSUPPORTED.swap(true, Relaxed) {
        tracing::warn!(
            reason = %why,
            effect = format_args!("{:#x}", crate::ffx::denoiser::EFFECT_ID_DENOISER),
            "FSR Ray Regeneration unavailable ({why}): requires an AMD RDNA 4 (RX 9000+) GPU and \
             amd_fidelityfx_denoiser_dx12.dll; keeping the title's reflection denoiser at zero overhead"
        );
    }
}

static LAST_FALLBACK: Mutex<&'static str> = Mutex::new("");

#[inline]
fn should_log_fallback(last: &mut &'static str, why: &'static str) -> bool {
    if *last != why {
        *last = why;
        true
    } else {
        false
    }
}

fn note_fallback(why: &'static str) -> &'static str {
    let fallbacks = FALLBACK_FRAMES.fetch_add(1, Relaxed) + 1;
    RUNTIME
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .temporal
        .note_gap();
    let mut last = LAST_FALLBACK.lock().unwrap_or_else(|e| e.into_inner());
    if should_log_fallback(&mut last, why) {
        #[cfg(not(test))]
        tracing::info!(
            dispatched = DISPATCHED_FRAMES.load(Relaxed),
            fallbacks,
            "FSR Ray Regeneration: frame fell back to title reflection denoiser ({why})"
        );
        #[cfg(test)]
        let _ = fallbacks;
    }
    why
}

// ---- DXGI Format Resolution Helpers ----

fn is_typeless_format(fmt: DXGI_FORMAT) -> bool {
    crate::rr::typeless(fmt.0 as u32)
}

fn resolve_depth_srv_format(this: This, fmt: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match fmt {
        DXGI_FORMAT_R32_FLOAT
        | DXGI_FORMAT_R16_FLOAT
        | DXGI_FORMAT_R16_UNORM
        | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS
        | DXGI_FORMAT_R24_UNORM_X8_TYPELESS => Some(fmt),
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_D32_FLOAT => Some(DXGI_FORMAT_R32_FLOAT),
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => {
            Some(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS)
        }
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_D24_UNORM_S8_UINT => {
            Some(DXGI_FORMAT_R24_UNORM_X8_TYPELESS)
        }
        DXGI_FORMAT_D16_UNORM => Some(DXGI_FORMAT_R16_UNORM),
        DXGI_FORMAT_R16_TYPELESS => {
            if !this.is_null()
                && crate::resource::view_format(this) == Some(DXGI_FORMAT_R16_FLOAT.0 as u32)
            {
                Some(DXGI_FORMAT_R16_FLOAT)
            } else {
                Some(DXGI_FORMAT_R16_UNORM)
            }
        }
        _ => None,
    }
}

fn resolve_float_srv_format(
    this: This,
    fmt: DXGI_FORMAT,
    force_linear_rgba8: bool,
) -> Option<DXGI_FORMAT> {
    match fmt {
        DXGI_FORMAT_R32G32B32A32_FLOAT
        | DXGI_FORMAT_R32G32B32_FLOAT
        | DXGI_FORMAT_R16G16B16A16_FLOAT
        | DXGI_FORMAT_R16G16B16A16_UNORM
        | DXGI_FORMAT_R16G16B16A16_SNORM
        | DXGI_FORMAT_R32G32_FLOAT
        | DXGI_FORMAT_R10G10B10A2_UNORM
        | DXGI_FORMAT_R11G11B10_FLOAT
        | DXGI_FORMAT_R8G8B8A8_UNORM
        | DXGI_FORMAT_R8G8B8A8_SNORM
        | DXGI_FORMAT_B8G8R8A8_UNORM
        | DXGI_FORMAT_B8G8R8X8_UNORM
        | DXGI_FORMAT_R16G16_FLOAT
        | DXGI_FORMAT_R16G16_UNORM
        | DXGI_FORMAT_R16G16_SNORM
        | DXGI_FORMAT_R32_FLOAT
        | DXGI_FORMAT_R16_FLOAT
        | DXGI_FORMAT_R16_UNORM
        | DXGI_FORMAT_R16_SNORM
        | DXGI_FORMAT_R8G8_UNORM
        | DXGI_FORMAT_R8G8_SNORM
        | DXGI_FORMAT_R8_UNORM
        | DXGI_FORMAT_R8_SNORM
        | DXGI_FORMAT_R9G9B9E5_SHAREDEXP => Some(fmt),
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => Some(if force_linear_rgba8 {
            DXGI_FORMAT_R8G8B8A8_UNORM
        } else {
            DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
        }),
        DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => Some(if force_linear_rgba8 {
            DXGI_FORMAT_B8G8R8A8_UNORM
        } else {
            DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
        }),
        DXGI_FORMAT_R32G32B32A32_TYPELESS => Some(DXGI_FORMAT_R32G32B32A32_FLOAT),
        DXGI_FORMAT_R32G32B32_TYPELESS => Some(DXGI_FORMAT_R32G32B32_FLOAT),
        DXGI_FORMAT_R16G16B16A16_TYPELESS => match (!this.is_null())
            .then(|| crate::resource::view_format(this))
            .flatten()
        {
            Some(11) => Some(DXGI_FORMAT_R16G16B16A16_UNORM),
            Some(13) => Some(DXGI_FORMAT_R16G16B16A16_SNORM),
            _ => Some(DXGI_FORMAT_R16G16B16A16_FLOAT),
        },
        DXGI_FORMAT_R32G32_TYPELESS => Some(DXGI_FORMAT_R32G32_FLOAT),
        DXGI_FORMAT_R10G10B10A2_TYPELESS => Some(DXGI_FORMAT_R10G10B10A2_UNORM),
        DXGI_FORMAT_R8G8B8A8_TYPELESS => {
            if force_linear_rgba8 {
                Some(DXGI_FORMAT_R8G8B8A8_UNORM)
            } else {
                match (!this.is_null())
                    .then(|| crate::resource::view_format(this))
                    .flatten()
                {
                    Some(29) => Some(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB),
                    Some(31) => Some(DXGI_FORMAT_R8G8B8A8_SNORM),
                    _ => Some(DXGI_FORMAT_R8G8B8A8_UNORM),
                }
            }
        }
        DXGI_FORMAT_B8G8R8A8_TYPELESS => Some(DXGI_FORMAT_B8G8R8A8_UNORM),
        DXGI_FORMAT_B8G8R8X8_TYPELESS => Some(DXGI_FORMAT_B8G8R8X8_UNORM),
        DXGI_FORMAT_R16G16_TYPELESS => match (!this.is_null())
            .then(|| crate::resource::view_format(this))
            .flatten()
        {
            Some(35) => Some(DXGI_FORMAT_R16G16_UNORM),
            Some(37) => Some(DXGI_FORMAT_R16G16_SNORM),
            _ => Some(DXGI_FORMAT_R16G16_FLOAT),
        },
        DXGI_FORMAT_R32_TYPELESS => Some(DXGI_FORMAT_R32_FLOAT),
        DXGI_FORMAT_R16_TYPELESS => match (!this.is_null())
            .then(|| crate::resource::view_format(this))
            .flatten()
        {
            Some(56) => Some(DXGI_FORMAT_R16_UNORM),
            Some(58) => Some(DXGI_FORMAT_R16_SNORM),
            _ => Some(DXGI_FORMAT_R16_FLOAT),
        },
        DXGI_FORMAT_R8G8_TYPELESS => Some(DXGI_FORMAT_R8G8_UNORM),
        DXGI_FORMAT_R8_TYPELESS => Some(DXGI_FORMAT_R8_UNORM),
        _ if fmt == DXGI_FORMAT_UNKNOWN || is_typeless_format(fmt) => None,
        _ => None,
    }
}

/// Returns `(srv_format, plane_slice, read_channel_y)` for `Texture2D<uint4> gi_flags`.
fn resolve_uint_srv_format(fmt: DXGI_FORMAT) -> Option<(DXGI_FORMAT, u32, bool)> {
    match fmt {
        DXGI_FORMAT_R8_UINT
        | DXGI_FORMAT_R16_UINT
        | DXGI_FORMAT_R32_UINT
        | DXGI_FORMAT_R8G8_UINT
        | DXGI_FORMAT_R16G16_UINT
        | DXGI_FORMAT_R32G32_UINT
        | DXGI_FORMAT_R8G8B8A8_UINT
        | DXGI_FORMAT_R10G10B10A2_UINT
        | DXGI_FORMAT_R16G16B16A16_UINT
        | DXGI_FORMAT_R32G32B32A32_UINT => Some((fmt, 0, false)),
        DXGI_FORMAT_X32_TYPELESS_G8X24_UINT | DXGI_FORMAT_X24_TYPELESS_G8_UINT => {
            Some((fmt, 1, true))
        }
        DXGI_FORMAT_R8_TYPELESS => Some((DXGI_FORMAT_R8_UINT, 0, false)),
        DXGI_FORMAT_R16_TYPELESS => Some((DXGI_FORMAT_R16_UINT, 0, false)),
        DXGI_FORMAT_R32_TYPELESS => Some((DXGI_FORMAT_R32_UINT, 0, false)),
        DXGI_FORMAT_R8G8_TYPELESS => Some((DXGI_FORMAT_R8G8_UINT, 0, false)),
        DXGI_FORMAT_R16G16_TYPELESS => Some((DXGI_FORMAT_R16G16_UINT, 0, false)),
        DXGI_FORMAT_R32G32_TYPELESS => Some((DXGI_FORMAT_R32G32_UINT, 0, false)),
        DXGI_FORMAT_R8G8B8A8_TYPELESS => Some((DXGI_FORMAT_R8G8B8A8_UINT, 0, false)),
        DXGI_FORMAT_R10G10B10A2_TYPELESS => Some((DXGI_FORMAT_R10G10B10A2_UINT, 0, false)),
        DXGI_FORMAT_R16G16B16A16_TYPELESS => Some((DXGI_FORMAT_R16G16B16A16_UINT, 0, false)),
        DXGI_FORMAT_R32G32B32A32_TYPELESS => Some((DXGI_FORMAT_R32G32B32A32_UINT, 0, false)),
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => {
            Some((DXGI_FORMAT_X32_TYPELESS_G8X24_UINT, 1, true))
        }
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_D24_UNORM_S8_UINT => {
            Some((DXGI_FORMAT_X24_TYPELESS_G8_UINT, 1, true))
        }
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PackedUav {
    Float(DXGI_FORMAT),
    Rgb9e5,
    F16x4U32x2,
    F16x4U16x4,
}

impl PackedUav {
    #[inline]
    const fn flag_bit(self) -> u32 {
        match self {
            Self::Float(_) => SCATTER_FLAG_PACKED_FLOAT,
            Self::Rgb9e5 => SCATTER_FLAG_PACKED_RGB9E5,
            Self::F16x4U32x2 => SCATTER_FLAG_PACKED_F16X4_U32X2,
            Self::F16x4U16x4 => SCATTER_FLAG_PACKED_F16X4_U16X4,
        }
    }
}

fn resolve_float_uav_format(fmt: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match fmt {
        DXGI_FORMAT_R32G32B32A32_FLOAT
        | DXGI_FORMAT_R16G16B16A16_FLOAT
        | DXGI_FORMAT_R16G16B16A16_UNORM
        | DXGI_FORMAT_R32G32_FLOAT
        | DXGI_FORMAT_R10G10B10A2_UNORM
        | DXGI_FORMAT_R11G11B10_FLOAT
        | DXGI_FORMAT_R8G8B8A8_UNORM
        | DXGI_FORMAT_B8G8R8A8_UNORM
        | DXGI_FORMAT_R16G16_FLOAT
        | DXGI_FORMAT_R32_FLOAT
        | DXGI_FORMAT_R16_FLOAT => Some(fmt),
        DXGI_FORMAT_R32G32B32A32_TYPELESS => Some(DXGI_FORMAT_R32G32B32A32_FLOAT),
        DXGI_FORMAT_R16G16B16A16_TYPELESS => Some(DXGI_FORMAT_R16G16B16A16_FLOAT),
        DXGI_FORMAT_R32G32_TYPELESS => Some(DXGI_FORMAT_R32G32_FLOAT),
        DXGI_FORMAT_R10G10B10A2_TYPELESS => Some(DXGI_FORMAT_R10G10B10A2_UNORM),
        DXGI_FORMAT_R8G8B8A8_TYPELESS | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => {
            Some(DXGI_FORMAT_R8G8B8A8_UNORM)
        }
        DXGI_FORMAT_B8G8R8A8_TYPELESS | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => {
            Some(DXGI_FORMAT_B8G8R8A8_UNORM)
        }
        DXGI_FORMAT_R16G16_TYPELESS => Some(DXGI_FORMAT_R16G16_FLOAT),
        DXGI_FORMAT_R32_TYPELESS => Some(DXGI_FORMAT_R32_FLOAT),
        DXGI_FORMAT_R16_TYPELESS => Some(DXGI_FORMAT_R16_FLOAT),
        _ => None,
    }
}

fn resolve_packed_uav_format(
    this: This,
    res_fmt: DXGI_FORMAT,
    asked_raw: i32,
) -> Option<PackedUav> {
    let classify = |fmt: DXGI_FORMAT| -> Option<PackedUav> {
        match fmt {
            DXGI_FORMAT_R32_UINT => Some(PackedUav::Rgb9e5),
            DXGI_FORMAT_R32G32_UINT => Some(PackedUav::F16x4U32x2),
            DXGI_FORMAT_R16G16B16A16_UINT => Some(PackedUav::F16x4U16x4),
            other => resolve_float_uav_format(other).map(PackedUav::Float),
        }
    };
    if asked_raw > 0 {
        let asked = DXGI_FORMAT(asked_raw);
        let compatible = asked == res_fmt
            || crate::resource::family(asked.0 as u32) == crate::resource::family(res_fmt.0 as u32)
            || crate::resource::target_format(asked.0 as u32) == res_fmt.0 as u32;
        if compatible && let Some(p) = classify(asked) {
            return Some(p);
        }
    }
    if is_typeless_format(res_fmt)
        && !this.is_null()
        && let Some(vf) = crate::resource::view_format(this)
        && let Some(p) = classify(DXGI_FORMAT(vf as i32))
    {
        return Some(p);
    }
    classify(res_fmt)
}

// ---- Enhanced Barrier Helpers ----

/// Builds `[SRV -> UAV, UAV -> SRV]` enhanced texture barriers for a layer-owned
/// `GuidePool` texture resting in `LAYOUT_SHADER_RESOURCE`.
fn guide_srv_to_uav_pair(texture: &ID3D12Resource) -> [Texture; 2] {
    let [mut to_srv, mut to_uav] = crate::barriers::around(
        texture,
        crate::barriers::WHOLE,
        crate::barriers::LAYOUT_UNORDERED_ACCESS,
        crate::barriers::ACCESS_SHADER_RESOURCE,
    );
    to_uav.sync = [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING];
    to_srv.sync = [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING];
    [to_uav, to_srv]
}

fn push_unique_barrier_pair(
    seen: &mut SmallVec<[(usize, u32); 10]>,
    before: &mut SmallVec<[Texture; 10]>,
    after: &mut SmallVec<[Texture; 10]>,
    raw_ptr: usize,
    sub_key: u32,
    pair: [Texture; 2],
) {
    if raw_ptr != 0 && !seen.contains(&(raw_ptr, sub_key)) {
        seen.push((raw_ptr, sub_key));
        before.push(pair[0]);
        after.push(pair[1]);
    }
}

fn maybe_bracket_title_srv(
    list: &HostList,
    tex: &HostTexture,
    plane: u32,
    seen: &mut SmallVec<[(usize, u32); 10]>,
    before: &mut SmallVec<[Texture; 10]>,
    after: &mut SmallVec<[Texture; 10]>,
) -> Result<(), &'static str> {
    if tex.rest().is_some() {
        return Ok(());
    }
    let [mips, slices, _] = tex.shape();
    let sub_idx = plane.saturating_mul(mips.saturating_mul(slices));
    let Some((layout, _)) = list.layout_of_now_sourced(tex, sub_idx) else {
        return Ok(());
    };
    if layout == crate::barriers::LAYOUT_UNDEFINED {
        return Ok(());
    }
    // `LAYOUT_DEPTH_STENCIL_READ` (5) already permits SRV reads on DIRECT lists.
    if crate::barriers::holds(layout, crate::barriers::ACCESS_SHADER_RESOURCE)
        || (layout == 5 && !list.is_compute())
    {
        return Ok(());
    }
    if list.is_compute() && crate::barriers::sanitize_compute_layout(layout) != layout {
        return Err("title input texture is in a graphics-only layout on a compute list");
    }
    let (sub, sub_key) = if tex.shape()[2] > 1 {
        ([0, mips, 0, slices, plane, 1], plane)
    } else {
        (crate::barriers::WHOLE, u32::MAX)
    };
    let mut pair = crate::barriers::around(
        &tex.texture,
        sub,
        layout,
        crate::barriers::ACCESS_SHADER_RESOURCE,
    );
    if list.is_compute() {
        crate::barriers::sanitize_compute_textures(&mut pair);
    }
    push_unique_barrier_pair(
        seen,
        before,
        after,
        tex.texture.as_raw() as usize,
        sub_key,
        pair,
    );
    Ok(())
}

fn maybe_bracket_title_uav(
    list: &HostList,
    tex: &HostTexture,
    seen: &mut SmallVec<[(usize, u32); 10]>,
    before: &mut SmallVec<[Texture; 10]>,
    after: &mut SmallVec<[Texture; 10]>,
) -> Result<(), &'static str> {
    if tex.rest().is_some() {
        return Ok(());
    }
    let Some((layout, _)) = list.layout_of_now_sourced(tex, 0) else {
        return Ok(());
    };
    if layout == crate::barriers::LAYOUT_UNDEFINED
        || crate::barriers::holds(layout, crate::barriers::ACCESS_UNORDERED_ACCESS)
    {
        return Ok(());
    }
    if list.is_compute() && crate::barriers::sanitize_compute_layout(layout) != layout {
        return Err("title output texture is in a graphics-only layout on a compute list");
    }
    // Build `[layout -> UAV, UAV -> layout]` using `around` when `layout` is
    // `SHADER_RESOURCE`, else construct symmetric transitions via `around` + swap.
    let mut pair = if layout == crate::barriers::LAYOUT_SHADER_RESOURCE {
        let [to_srv, to_uav] = crate::barriers::around(
            &tex.texture,
            crate::barriers::WHOLE,
            crate::barriers::LAYOUT_UNORDERED_ACCESS,
            crate::barriers::ACCESS_SHADER_RESOURCE,
        );
        [to_uav, to_srv]
    } else {
        let [mut a, mut b] = crate::barriers::around(
            &tex.texture,
            crate::barriers::WHOLE,
            layout,
            crate::barriers::ACCESS_SHADER_RESOURCE,
        );
        a.layout[1] = crate::barriers::LAYOUT_UNORDERED_ACCESS;
        a.access[1] = crate::barriers::ACCESS_UNORDERED_ACCESS;
        a.sync[1] = SYNC_COMPUTE_SHADING;
        b.layout[0] = crate::barriers::LAYOUT_UNORDERED_ACCESS;
        b.access[0] = crate::barriers::ACCESS_UNORDERED_ACCESS;
        b.sync[0] = SYNC_COMPUTE_SHADING;
        [a, b]
    };
    if list.is_compute() {
        crate::barriers::sanitize_compute_textures(&mut pair);
    }
    push_unique_barrier_pair(
        seen,
        before,
        after,
        tex.texture.as_raw() as usize,
        u32::MAX,
        pair,
    );
    Ok(())
}

// ---- Low-Level Descriptor Writing & Shader Dispatch Helpers ----

struct PrepareResources<'a> {
    hw_depth: (&'a ID3D12Resource, DXGI_FORMAT),
    motion_vectors: (&'a ID3D12Resource, DXGI_FORMAT),
    gi_flags: (&'a ID3D12Resource, DXGI_FORMAT, u32),
    gbuf_normals: (&'a ID3D12Resource, DXGI_FORMAT),
    gbuf_specular: (&'a ID3D12Resource, DXGI_FORMAT),
    raw_radiance: (&'a ID3D12Resource, DXGI_FORMAT),
    raw_hit: Option<(&'a ID3D12Resource, DXGI_FORMAT)>,
    prev_linear_depth: &'a ID3D12Resource,
    curr_linear_depth: &'a ID3D12Resource,
    motion_vectors_3d: &'a ID3D12Resource,
    normals_rough: &'a ID3D12Resource,
    specular_albedo: &'a ID3D12Resource,
    spec_signal_in: &'a ID3D12Resource,
}

#[derive(Clone, Copy)]
struct PrepareParams {
    render: [u32; 2],
    mv_to_uv: [f32; 2],
    proj: [[f32; 4]; 4],
    world_to_view: [[f32; 4]; 4],
    is_reset: bool,
    has_raw_hit: bool,
    gi_channel_y: bool,
}

impl PrepareParams {
    fn to_root_words(self) -> [u32; 20] {
        let sx = self.proj[0][0];
        let sy = self.proj[1][1];
        let inv_sx = if sx.is_finite() && sx.abs() > 1e-7 {
            1.0 / sx
        } else {
            1.0
        };
        let inv_sy = if sy.is_finite() && sy.abs() > 1e-7 {
            1.0 / sy
        } else {
            1.0
        };
        let proj_a = self.proj[2][2];
        let proj_b = self.proj[3][2];
        let wtv = self.world_to_view;
        let cam_right = [wtv[0][0], wtv[1][0], wtv[2][0]];
        let cam_up = [wtv[0][1], wtv[1][1], wtv[2][1]];
        let cam_back = [wtv[0][2], wtv[1][2], wtv[2][2]];
        let flags = u32::from(self.is_reset)
            | (u32::from(self.has_raw_hit) << 1)
            | (u32::from(self.gi_channel_y) << 2);
        [
            self.render[0],
            self.render[1],
            self.mv_to_uv[0].to_bits(),
            self.mv_to_uv[1].to_bits(),
            proj_a.to_bits(),
            proj_b.to_bits(),
            inv_sx.to_bits(),
            inv_sy.to_bits(),
            cam_right[0].to_bits(),
            cam_right[1].to_bits(),
            cam_right[2].to_bits(),
            flags,
            cam_up[0].to_bits(),
            cam_up[1].to_bits(),
            cam_up[2].to_bits(),
            0,
            cam_back[0].to_bits(),
            cam_back[1].to_bits(),
            cam_back[2].to_bits(),
            0,
        ]
    }
}

struct ScatterResources<'a> {
    spec_signal_out: &'a ID3D12Resource,
    gi_flags: (&'a ID3D12Resource, DXGI_FORMAT, u32),
    out_written: Option<(&'a ID3D12Resource, DXGI_FORMAT)>,
    out_history: Option<(&'a ID3D12Resource, DXGI_FORMAT)>,
    out_packed: Option<(&'a ID3D12Resource, PackedUav)>,
}

fn srv_2d_desc(format: DXGI_FORMAT, plane_slice: u32) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
                PlaneSlice: plane_slice,
                ResourceMinLODClamp: 0.0,
            },
        },
    }
}

fn uav_2d_desc(format: DXGI_FORMAT) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV::default(),
        },
    }
}

fn write_prepare_descriptors(
    device: &ID3D12Device,
    heap: &ID3D12DescriptorHeap,
    base_descriptor_index: usize,
    res: &PrepareResources<'_>,
) -> D3D12_GPU_DESCRIPTOR_HANDLE {
    // SAFETY: writing 13 contiguous CBV/SRV/UAV descriptors into an idle slot of `heap`.
    unsafe {
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
            as usize;
        let cpu_base = heap.GetCPUDescriptorHandleForHeapStart().ptr + base_descriptor_index * step;
        let gpu_base =
            heap.GetGPUDescriptorHandleForHeapStart().ptr + (base_descriptor_index * step) as u64;
        let at = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: cpu_base + i * step,
        };

        device.CreateShaderResourceView(
            res.hw_depth.0,
            Some(&srv_2d_desc(res.hw_depth.1, 0)),
            at(0),
        );
        device.CreateShaderResourceView(
            res.motion_vectors.0,
            Some(&srv_2d_desc(res.motion_vectors.1, 0)),
            at(1),
        );
        device.CreateShaderResourceView(
            res.gi_flags.0,
            Some(&srv_2d_desc(res.gi_flags.1, res.gi_flags.2)),
            at(2),
        );
        device.CreateShaderResourceView(
            res.gbuf_normals.0,
            Some(&srv_2d_desc(res.gbuf_normals.1, 0)),
            at(3),
        );
        device.CreateShaderResourceView(
            res.gbuf_specular.0,
            Some(&srv_2d_desc(res.gbuf_specular.1, 0)),
            at(4),
        );
        device.CreateShaderResourceView(
            res.raw_radiance.0,
            Some(&srv_2d_desc(res.raw_radiance.1, 0)),
            at(5),
        );
        match res.raw_hit {
            Some((tex, fmt)) => {
                device.CreateShaderResourceView(tex, Some(&srv_2d_desc(fmt, 0)), at(6))
            }
            None => device.CreateShaderResourceView(
                None::<&ID3D12Resource>,
                Some(&srv_2d_desc(DXGI_FORMAT_R32_FLOAT, 0)),
                at(6),
            ),
        }
        device.CreateShaderResourceView(
            res.prev_linear_depth,
            Some(&srv_2d_desc(DXGI_FORMAT_R32_FLOAT, 0)),
            at(7),
        );

        device.CreateUnorderedAccessView(
            res.curr_linear_depth,
            None,
            Some(&uav_2d_desc(DXGI_FORMAT_R32_FLOAT)),
            at(8),
        );
        device.CreateUnorderedAccessView(
            res.motion_vectors_3d,
            None,
            Some(&uav_2d_desc(DXGI_FORMAT_R16G16B16A16_FLOAT)),
            at(9),
        );
        device.CreateUnorderedAccessView(
            res.normals_rough,
            None,
            Some(&uav_2d_desc(DXGI_FORMAT_R10G10B10A2_UNORM)),
            at(10),
        );
        device.CreateUnorderedAccessView(
            res.specular_albedo,
            None,
            Some(&uav_2d_desc(DXGI_FORMAT_R16G16B16A16_FLOAT)),
            at(11),
        );
        device.CreateUnorderedAccessView(
            res.spec_signal_in,
            None,
            Some(&uav_2d_desc(DXGI_FORMAT_R16G16B16A16_FLOAT)),
            at(12),
        );

        D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu_base }
    }
}

fn write_scatter_descriptors(
    device: &ID3D12Device,
    heap: &ID3D12DescriptorHeap,
    base_descriptor_index: usize,
    res: &ScatterResources<'_>,
) -> D3D12_GPU_DESCRIPTOR_HANDLE {
    // SAFETY: writing 6 contiguous CBV/SRV/UAV descriptors into an idle slot of `heap`.
    unsafe {
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
            as usize;
        let cpu_base = heap.GetCPUDescriptorHandleForHeapStart().ptr + base_descriptor_index * step;
        let gpu_base =
            heap.GetGPUDescriptorHandleForHeapStart().ptr + (base_descriptor_index * step) as u64;
        let at = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: cpu_base + i * step,
        };

        device.CreateShaderResourceView(
            res.spec_signal_out,
            Some(&srv_2d_desc(DXGI_FORMAT_R16G16B16A16_FLOAT, 0)),
            at(0),
        );
        device.CreateShaderResourceView(
            res.gi_flags.0,
            Some(&srv_2d_desc(res.gi_flags.1, res.gi_flags.2)),
            at(1),
        );

        match res.out_written {
            Some((tex, fmt)) => {
                device.CreateUnorderedAccessView(tex, None, Some(&uav_2d_desc(fmt)), at(2));
            }
            None => device.CreateUnorderedAccessView(
                None::<&ID3D12Resource>,
                None,
                Some(&uav_2d_desc(DXGI_FORMAT_R32_FLOAT)),
                at(2),
            ),
        }
        match res.out_history {
            Some((tex, fmt)) => {
                device.CreateUnorderedAccessView(tex, None, Some(&uav_2d_desc(fmt)), at(3))
            }
            None => device.CreateUnorderedAccessView(
                None::<&ID3D12Resource>,
                None,
                Some(&uav_2d_desc(DXGI_FORMAT_R32_FLOAT)),
                at(3),
            ),
        }
        match res.out_packed {
            Some((tex, PackedUav::Float(fmt))) => {
                device.CreateUnorderedAccessView(tex, None, Some(&uav_2d_desc(fmt)), at(4));
                device.CreateUnorderedAccessView(
                    None::<&ID3D12Resource>,
                    None,
                    Some(&uav_2d_desc(DXGI_FORMAT_R32_UINT)),
                    at(5),
                );
            }
            Some((tex, PackedUav::Rgb9e5)) => {
                device.CreateUnorderedAccessView(
                    None::<&ID3D12Resource>,
                    None,
                    Some(&uav_2d_desc(DXGI_FORMAT_R32_FLOAT)),
                    at(4),
                );
                device.CreateUnorderedAccessView(
                    tex,
                    None,
                    Some(&uav_2d_desc(DXGI_FORMAT_R32_UINT)),
                    at(5),
                );
            }
            Some((tex, PackedUav::F16x4U32x2)) => {
                device.CreateUnorderedAccessView(
                    None::<&ID3D12Resource>,
                    None,
                    Some(&uav_2d_desc(DXGI_FORMAT_R32_FLOAT)),
                    at(4),
                );
                device.CreateUnorderedAccessView(
                    tex,
                    None,
                    Some(&uav_2d_desc(DXGI_FORMAT_R32G32_UINT)),
                    at(5),
                );
            }
            Some((tex, PackedUav::F16x4U16x4)) => {
                device.CreateUnorderedAccessView(
                    None::<&ID3D12Resource>,
                    None,
                    Some(&uav_2d_desc(DXGI_FORMAT_R32_FLOAT)),
                    at(4),
                );
                device.CreateUnorderedAccessView(
                    tex,
                    None,
                    Some(&uav_2d_desc(DXGI_FORMAT_R16G16B16A16_UINT)),
                    at(5),
                );
            }
            None => {
                device.CreateUnorderedAccessView(
                    None::<&ID3D12Resource>,
                    None,
                    Some(&uav_2d_desc(DXGI_FORMAT_R32_FLOAT)),
                    at(4),
                );
                device.CreateUnorderedAccessView(
                    None::<&ID3D12Resource>,
                    None,
                    Some(&uav_2d_desc(DXGI_FORMAT_R32_UINT)),
                    at(5),
                );
            }
        }

        D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu_base }
    }
}

fn dispatch_prepare(
    cmd_list: &ID3D12GraphicsCommandList,
    heap: &ID3D12DescriptorHeap,
    table: D3D12_GPU_DESCRIPTOR_HANDLE,
    pass: &ComputePass,
    params: PrepareParams,
) {
    let words = params.to_root_words();
    // SAFETY: open command list, live shader-visible descriptor heap, root signature, and PSO.
    unsafe {
        cmd_list.SetDescriptorHeaps(&[Some(heap.clone())]);
        cmd_list.SetComputeRootSignature(&pass.root);
        cmd_list.SetPipelineState(&pass.pso);
        cmd_list.SetComputeRoot32BitConstants(0, 20, words.as_ptr().cast(), 0);
        cmd_list.SetComputeRootDescriptorTable(1, table);
        cmd_list.Dispatch(
            params.render[0].div_ceil(GROUP),
            params.render[1].div_ceil(GROUP),
            1,
        );
    }
}

#[inline]
fn build_scatter_flags(
    write_written: bool,
    write_history: bool,
    packed: Option<PackedUav>,
    gi_channel_y: bool,
) -> u32 {
    let mut flags = 0u32;
    if write_written {
        flags |= SCATTER_FLAG_WRITE_WRITTEN;
    }
    if write_history {
        flags |= SCATTER_FLAG_WRITE_HISTORY;
    }
    if gi_channel_y {
        flags |= SCATTER_FLAG_GI_CHANNEL_Y;
    }
    if let Some(p) = packed {
        flags |= p.flag_bit();
    }
    flags
}

fn dispatch_scatter(
    cmd_list: &ID3D12GraphicsCommandList,
    heap: &ID3D12DescriptorHeap,
    table: D3D12_GPU_DESCRIPTOR_HANDLE,
    pass: &ComputePass,
    render: [u32; 2],
    flags: u32,
) {
    let words = [render[0], render[1], flags, 0];
    // SAFETY: open command list, live shader-visible descriptor heap (rebound after FFX dispatch),
    // root signature, and PSO.
    unsafe {
        cmd_list.SetDescriptorHeaps(&[Some(heap.clone())]);
        cmd_list.SetComputeRootSignature(&pass.root);
        cmd_list.SetPipelineState(&pass.pso);
        cmd_list.SetComputeRoot32BitConstants(0, 4, words.as_ptr().cast(), 0);
        cmd_list.SetComputeRootDescriptorTable(1, table);
        cmd_list.Dispatch(render[0].div_ceil(GROUP), render[1].div_ceil(GROUP), 1);
    }
}

// ---- Title Texture Resolution ----

struct ResolvedTitleTex {
    this: This,
    host: Arc<HostTexture>,
    desc: D3D12_RESOURCE_DESC,
}

fn resolve_title_tex(key: usize) -> Option<ResolvedTitleTex> {
    if key == 0 {
        return None;
    }
    let this = key as This;
    if !crate::resource::is_resource(this) {
        return None;
    }
    let host = crate::resource::host_copy(this)?;
    // SAFETY: `host.texture` is a live COM object owned by `HostTexture`.
    let desc = unsafe { host.texture.GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.SampleDesc.Count != 1 {
        return None;
    }
    Some(ResolvedTitleTex { this, host, desc })
}

#[inline]
fn compute_mv_to_uv(mv_scale: [f32; 2], motion_size: [u32; 2], render: [u32; 2]) -> [f32; 2] {
    let denom_x = if motion_size[0] > 0 {
        motion_size[0]
    } else {
        render[0].max(1)
    } as f32;
    let denom_y = if motion_size[1] > 0 {
        motion_size[1]
    } else {
        render[1].max(1)
    } as f32;
    let sx = if mv_scale[0].is_finite() && mv_scale[0] != 0.0 {
        mv_scale[0]
    } else {
        1.0
    };
    let sy = if mv_scale[1].is_finite() && mv_scale[1] != 0.0 {
        mv_scale[1]
    } else {
        1.0
    };
    [sx / denom_x, sy / denom_y]
}

#[inline]
fn sanitize_jitter(jitter: [f32; 2]) -> [f32; 2] {
    [
        if jitter[0].is_finite() {
            jitter[0]
        } else {
            0.0
        },
        if jitter[1].is_finite() {
            jitter[1]
        } else {
            0.0
        },
    ]
}

// ---- Main Entry Point (`record_ffx_reflections`) ----

pub(crate) fn record_ffx_reflections(
    list: &HostList,
    inputs: &TemporalInputs,
    direct: Option<crate::rr::gbuffer::DenoiseInputs>,
) -> Result<(), Fallback> {
    let mut fallback = Fallback::StillBound;
    let result = record_pass(list, inputs, direct, &mut fallback);
    // Close the last RR zone even if recovery has to rebind the title and
    // the next dispatch is dropped before it can open its own zone.
    if fallback == Fallback::Rebind {
        crate::cardzones::own(list, "the title's work after FSR Ray Regeneration");
    }
    result.map_err(|_| fallback)
}

fn record_pass(
    list: &HostList,
    inputs: &TemporalInputs,
    direct: Option<crate::rr::gbuffer::DenoiseInputs>,
    fallback: &mut Fallback,
) -> Result<(), &'static str> {
    // Consume this recording's inputs even on early fallback.
    let stashed = take_spatial_inputs(list.id());

    if is_unsupported() {
        return Err("unsupported");
    }
    if crate::ffx::device_removed() {
        return Err(note_fallback("D3D12 device removed"));
    }
    let Some(params) = crate::fsr::latest_frame_params() else {
        return Err(note_fallback("FSR frame parameters not yet recorded"));
    };
    let render = params.render;
    if render[0] == 0 || render[1] == 0 {
        return Err(note_fallback("FSR render size is zero"));
    }

    let Some(host) = crate::host::host() else {
        return Err(note_fallback("host D3D12 device unavailable"));
    };

    // Resolve and validate outputs BEFORE mutating `list` or any texture.
    // Retail temporal resolves select between unpacked float `out_written` (`cbuffer[42].x == 0`)
    // and packed `RGB9E5` `R32_UINT` / `F16x4` / float `out_packed` (`cbuffer[42].x != 0`, leaving
    // `out_written` unbound); meanwhile `out_history` is an internal `R16_UINT` sample-count UAV
    // when non-float and must never block interception.
    let out_written = (inputs.out_written != 0)
        .then(|| resolve_title_tex(inputs.out_written))
        .flatten()
        .and_then(|tex| {
            let valid = tex
                .desc
                .Flags
                .contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
                && [tex.desc.Width as u32, tex.desc.Height] == render;
            if !valid {
                return None;
            }
            let fmt = resolve_float_uav_format(tex.desc.Format)?;
            Some((tex, fmt))
        });

    let out_history = (inputs.out_history != 0)
        .then(|| resolve_title_tex(inputs.out_history))
        .flatten()
        .and_then(|tex| {
            let valid = tex
                .desc
                .Flags
                .contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
                && [tex.desc.Width as u32, tex.desc.Height] == render;
            if !valid {
                return None;
            }
            let fmt = resolve_float_uav_format(tex.desc.Format)?;
            Some((tex, fmt))
        });

    let out_packed = (inputs.out_packed != 0)
        .then(|| resolve_title_tex(inputs.out_packed))
        .flatten()
        .and_then(|tex| {
            let valid = tex
                .desc
                .Flags
                .contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
                && [tex.desc.Width as u32, tex.desc.Height] == render;
            if !valid {
                return None;
            }
            let packed =
                resolve_packed_uav_format(tex.this, tex.desc.Format, inputs.out_packed_uav_fmt)?;
            Some((tex, packed))
        });

    if out_written.is_none() && out_packed.is_none() {
        return Err(note_fallback(
            "temporal reflection output UAV missing or unsupported format",
        ));
    }

    // Resolve required title SRV inputs.
    let Some(hw_depth) = resolve_title_tex(inputs.hw_depth) else {
        return Err(note_fallback("hw_depth texture missing"));
    };
    if hw_depth.desc.Width < u64::from(render[0]) || hw_depth.desc.Height < render[1] {
        return Err(note_fallback("hw_depth smaller than render size"));
    }
    let Some(hw_depth_fmt) = resolve_depth_srv_format(hw_depth.this, hw_depth.desc.Format) else {
        return Err(note_fallback("hw_depth format unsupported for SRV"));
    };

    let Some(motion_vectors) = resolve_title_tex(inputs.motion_vectors) else {
        return Err(note_fallback("motion_vectors texture missing"));
    };
    let Some(mv_fmt) =
        resolve_float_srv_format(motion_vectors.this, motion_vectors.desc.Format, false)
    else {
        return Err(note_fallback("motion_vectors format unsupported for SRV"));
    };

    let Some(gi_flags) = resolve_title_tex(inputs.gi_flags) else {
        return Err(note_fallback("gi_flags texture missing"));
    };
    if gi_flags.desc.Width < u64::from(render[0]) || gi_flags.desc.Height < render[1] {
        return Err(note_fallback("gi_flags smaller than render size"));
    }
    let Some((gi_fmt, gi_plane, gi_channel_y)) = resolve_uint_srv_format(gi_flags.desc.Format)
    else {
        return Err(note_fallback("gi_flags format unsupported for UINT SRV"));
    };

    let optional_ray_ids = resolve_title_tex(inputs.ray_ids);

    // Resolve spatial radiance + optional hit distance (falling back to `(inputs.fallback_traced, 0)`).
    let (raw_radiance, raw_hit) = match stashed.and_then(|s| {
        let rad = resolve_title_tex(s.raw_radiance)?;
        let fmt = resolve_float_srv_format(rad.this, rad.desc.Format, false)?;
        let hit = resolve_title_tex(s.raw_hit).and_then(|h| {
            let h_fmt = resolve_float_srv_format(h.this, h.desc.Format, false)?;
            Some((h, h_fmt))
        });
        Some(((rad, fmt), hit))
    }) {
        Some(pair) => pair,
        None => {
            let Some(rad) = resolve_title_tex(inputs.fallback_traced) else {
                return Err(note_fallback("reflection radiance input missing"));
            };
            let Some(fmt) = resolve_float_srv_format(rad.this, rad.desc.Format, false) else {
                return Err(note_fallback("fallback_traced format unsupported for SRV"));
            };
            ((rad, fmt), None)
        }
    };

    // Look up G-buffer guides (`rt1`: normals + gloss, `rt2`: specular F0) and camera matrices.
    let guides =
        crate::rr::gbuffer::DenoiseInputs::for_render(direct, render).map_err(note_fallback)?;
    let (n, gbuf_normals_tex) = guides.normals;
    let (s, gbuf_specular_tex) = guides.specular;
    let (gbuf_n_this, gbuf_s_this) = (n as This, s as This);
    // SAFETY: live `HostTexture` resources captured by `rr::gbuffer`.
    let (gbuf_n_desc, gbuf_s_desc) = unsafe {
        (
            gbuf_normals_tex.texture.GetDesc(),
            gbuf_specular_tex.texture.GetDesc(),
        )
    };
    if gbuf_n_desc.Width < u64::from(render[0])
        || gbuf_n_desc.Height < render[1]
        || gbuf_s_desc.Width < u64::from(render[0])
        || gbuf_s_desc.Height < render[1]
    {
        return Err(note_fallback(
            "G-buffer guide dimensions smaller than render size",
        ));
    }
    let (Some(gbuf_n_fmt), Some(gbuf_s_fmt)) = (
        resolve_float_srv_format(std::ptr::null_mut(), gbuf_n_desc.Format, true),
        resolve_float_srv_format(std::ptr::null_mut(), gbuf_s_desc.Format, true),
    ) else {
        return Err(note_fallback("G-buffer guide format unsupported for SRV"));
    };

    let Some(cam) = crate::rr::latest_camera_view(render) else {
        return Err(note_fallback("camera view not yet captured"));
    };
    let (Some(planes), Some(fov)) = (cam.planes, cam.fov) else {
        return Err(note_fallback("camera frustum planes or FOV missing"));
    };
    let aspect = crate::dlss::effective_frustum_aspect(cam.aspect, render);
    let Some(projection) = crate::dlss::view_to_clip(planes, fov, aspect, params.depth_inverted)
    else {
        return Err(note_fallback("camera projection parameters invalid"));
    };

    let pipelines = pipelines_for(&host.device).map_err(note_fallback)?;

    // Lock runtime state, lazily creating/growing `ffx::denoiser::Context` and `GuidePool`.
    let mut rt = RUNTIME.lock().unwrap_or_else(|e| e.into_inner());
    let device_key = host.device.as_raw() as usize;
    if rt.device_key != device_key {
        rt.context = None;
        rt.guides = None;
        rt.temporal.reset_all();
        rt.device_key = device_key;
    }

    let current_max = rt.context.as_ref().map(|c| c.max_render_size());
    if context_needs_recreate(current_max, render) {
        let target_max = next_context_max_size(current_max, render);
        match crate::ffx::denoiser::Context::create(
            &host.device,
            target_max,
            crate::ffx::denoiser::SIGNAL_INDIRECT_SPECULAR,
        ) {
            Ok(created) => {
                let ver = created.version_name().to_owned();
                tracing::info!(
                    version = %ver,
                    max_render = format_args!("{}x{}", target_max[0], target_max[1]),
                    "FSR Ray Regeneration: FidelityFX denoiser context created"
                );
                *ACTIVE_VERSION.lock().unwrap_or_else(|e| e.into_inner()) = ver;
                rt.context = Some(Arc::new(created));
                rt.temporal.reset_all();
            }
            Err(why) => {
                if is_permanent_unsupported_error(&why) {
                    rt.context = None;
                    rt.guides = None;
                    drop(rt);
                    mark_permanently_unsupported(&why);
                    return Err("unsupported");
                }
                drop(rt);
                return Err(note_fallback("failed creating FidelityFX denoiser context"));
            }
        }
    }

    if rt.guides.as_ref().is_none_or(|g| g.size != render) {
        match GuidePool::new(&host.device, render, true) {
            Ok(pool) => {
                rt.guides = Some(pool);
                rt.temporal.note_gap();
            }
            Err(why) => {
                static LOGGED: AtomicBool = AtomicBool::new(false);
                if !LOGGED.swap(true, Relaxed) {
                    tracing::warn!("FSR Ray Regeneration: GuidePool allocation failed: {why}");
                }
                drop(rt);
                return Err(note_fallback(
                    "failed creating FSR Ray Regeneration guide pool",
                ));
            }
        }
    }

    // Acquire descriptor heap slot before mutating command list state.
    let (heap, ring_slot) = match acquire_descriptor_slot(list, &host.device) {
        Ok(pair) => pair,
        Err(why) => {
            drop(rt);
            return Err(note_fallback(why));
        }
    };

    // From here even a failed layout check can follow foreign list work.
    *fallback = Fallback::Rebind;
    // Attribute the input work to preparation. A pending twin can open its
    // own zone, so resume preparation before refreshing the aliases.
    crate::cardzones::own(list, plan::FSR_PREPARE);
    list.flush_pending_twin_ins();
    crate::cardzones::own(list, plan::FSR_PREPARE);
    list.flush_pending_barriers();

    // Refresh any placed-view format aliases on title SRV inputs first.
    let srv_title_pairs: &[(This, &Arc<HostTexture>)] = &[
        (hw_depth.this, &hw_depth.host),
        (motion_vectors.this, &motion_vectors.host),
        (gi_flags.this, &gi_flags.host),
        (raw_radiance.0.this, &raw_radiance.0.host),
    ];
    for &(this, _) in srv_title_pairs {
        if let Some(source) = crate::resource::alias_of(this) {
            let _ = crate::texture::alias(list, this, source);
        }
    }
    if let Some((ref h, _)) = raw_hit
        && let Some(source) = crate::resource::alias_of(h.this)
    {
        let _ = crate::texture::alias(list, h.this, source);
    }

    let mut prep_seen = SmallVec::<[(usize, u32); 10]>::new();
    let mut prep_title_before = SmallVec::<[Texture; 10]>::new();
    let mut prep_title_after = SmallVec::<[Texture; 10]>::new();
    for (tex, plane) in [
        (&*hw_depth.host, 0u32),
        (&*motion_vectors.host, 0u32),
        (&*gi_flags.host, gi_plane),
        (&*raw_radiance.0.host, 0u32),
        (&*gbuf_normals_tex, 0u32),
        (&*gbuf_specular_tex, 0u32),
    ] {
        if let Err(why) = maybe_bracket_title_srv(
            list,
            tex,
            plane,
            &mut prep_seen,
            &mut prep_title_before,
            &mut prep_title_after,
        ) {
            drop(rt);
            return Err(note_fallback(why));
        }
    }
    if let Some((ref h, _)) = raw_hit
        && let Err(why) = maybe_bracket_title_srv(
            list,
            &h.host,
            0,
            &mut prep_seen,
            &mut prep_title_before,
            &mut prep_title_after,
        )
    {
        drop(rt);
        return Err(note_fallback(why));
    }

    let written_raw = out_written
        .as_ref()
        .map_or(0, |(t, _)| t.host.texture.as_raw() as usize);
    let history_distinct = out_history
        .as_ref()
        .filter(|(t, _)| t.host.texture.as_raw() as usize != written_raw);
    let history_raw = history_distinct.map_or(0, |(t, _)| t.host.texture.as_raw() as usize);
    let packed_distinct = out_packed.as_ref().filter(|(t, _)| {
        let raw = t.host.texture.as_raw() as usize;
        raw != written_raw && raw != history_raw
    });
    if out_written.is_none() && packed_distinct.is_none() {
        drop(rt);
        return Err(note_fallback("no distinct reflection output UAV bound"));
    }

    let mut scatter_seen = SmallVec::<[(usize, u32); 10]>::new();
    let mut scatter_title_before = SmallVec::<[Texture; 10]>::new();
    let mut scatter_title_after = SmallVec::<[Texture; 10]>::new();
    if let Err(why) = maybe_bracket_title_srv(
        list,
        &gi_flags.host,
        gi_plane,
        &mut scatter_seen,
        &mut scatter_title_before,
        &mut scatter_title_after,
    ) {
        drop(rt);
        return Err(note_fallback(why));
    }
    if let Some((t, _)) = &out_written
        && let Err(why) = maybe_bracket_title_uav(
            list,
            &t.host,
            &mut scatter_seen,
            &mut scatter_title_before,
            &mut scatter_title_after,
        )
    {
        drop(rt);
        return Err(note_fallback(why));
    }
    if let Some((t, _)) = history_distinct
        && let Err(why) = maybe_bracket_title_uav(
            list,
            &t.host,
            &mut scatter_seen,
            &mut scatter_title_before,
            &mut scatter_title_after,
        )
    {
        drop(rt);
        return Err(note_fallback(why));
    }
    if let Some((t, _)) = packed_distinct
        && let Err(why) = maybe_bracket_title_uav(
            list,
            &t.host,
            &mut scatter_seen,
            &mut scatter_title_before,
            &mut scatter_title_after,
        )
    {
        drop(rt);
        return Err(note_fallback(why));
    }

    let ctx = rt
        .context
        .as_ref()
        .expect("context initialized above")
        .clone();
    let step = rt.temporal.prepare(render, params.reset_epoch, cam.cam_pos);
    let curr_idx = step.curr_depth_idx;
    let prev_idx = curr_idx ^ 1;

    let base_desc_idx = ring_slot * VIEWS_PER_DISPATCH as usize;
    let (prepare_table, scatter_table, guide_pairs, signal_out_pair) = {
        let pool = rt.guides.as_ref().expect("guide pool initialized above");
        pool.keep_all(list);

        let prep_res = PrepareResources {
            hw_depth: (&hw_depth.host.texture, hw_depth_fmt),
            motion_vectors: (&motion_vectors.host.texture, mv_fmt),
            gi_flags: (&gi_flags.host.texture, gi_fmt, gi_plane),
            gbuf_normals: (&gbuf_normals_tex.texture, gbuf_n_fmt),
            gbuf_specular: (&gbuf_specular_tex.texture, gbuf_s_fmt),
            raw_radiance: (&raw_radiance.0.host.texture, raw_radiance.1),
            raw_hit: raw_hit.as_ref().map(|(h, f)| (&h.host.texture, *f)),
            prev_linear_depth: &pool.linear_depth[prev_idx],
            curr_linear_depth: &pool.linear_depth[curr_idx],
            motion_vectors_3d: &pool.motion_vectors_3d,
            normals_rough: &pool.normals_rough,
            specular_albedo: &pool.specular_albedo,
            spec_signal_in: &pool.spec_signal_in,
        };
        let p_table = write_prepare_descriptors(&host.device, &heap, base_desc_idx, &prep_res);

        let scat_res = ScatterResources {
            spec_signal_out: &pool.spec_signal_out,
            gi_flags: (&gi_flags.host.texture, gi_fmt, gi_plane),
            out_written: out_written.as_ref().map(|(t, f)| (&t.host.texture, *f)),
            out_history: history_distinct.map(|(t, f)| (&t.host.texture, *f)),
            out_packed: packed_distinct.map(|(t, p)| (&t.host.texture, *p)),
        };
        let s_table = write_scatter_descriptors(
            &host.device,
            &heap,
            base_desc_idx + PREPARE_VIEWS as usize,
            &scat_res,
        );

        let g_pairs = [
            guide_srv_to_uav_pair(&pool.linear_depth[curr_idx]),
            guide_srv_to_uav_pair(&pool.motion_vectors_3d),
            guide_srv_to_uav_pair(&pool.normals_rough),
            guide_srv_to_uav_pair(&pool.specular_albedo),
            guide_srv_to_uav_pair(&pool.spec_signal_in),
        ];
        let out_pair = guide_srv_to_uav_pair(&pool.spec_signal_out);
        (p_table, s_table, g_pairs, out_pair)
    };

    // Register uses on `list` for cross-queue ordering & owned-texture transitions.
    for &(this, host_tex) in srv_title_pairs {
        list.uses(this, host_tex, LEGACY_NON_PIXEL_SRV);
    }
    if let Some((ref h, _)) = raw_hit {
        list.uses(h.this, &h.host, LEGACY_NON_PIXEL_SRV);
    }
    if let Some(ref r) = optional_ray_ids {
        list.uses(r.this, &r.host, LEGACY_NON_PIXEL_SRV);
    }
    if !gbuf_n_this.is_null() && crate::resource::is_resource(gbuf_n_this) {
        list.uses(gbuf_n_this, &gbuf_normals_tex, LEGACY_NON_PIXEL_SRV);
    } else {
        list.keep(&gbuf_normals_tex.texture);
    }
    if !gbuf_s_this.is_null() && crate::resource::is_resource(gbuf_s_this) {
        list.uses(gbuf_s_this, &gbuf_specular_tex, LEGACY_NON_PIXEL_SRV);
    } else {
        list.keep(&gbuf_specular_tex.texture);
    }

    // Keep guide preparation and its transitions separate from the SDK call.
    // Close the final zone before recording the title's next work.
    crate::cardzones::own(list, plan::FSR_PREPARE);
    list.mark_work();

    // ---- Step A: `DenoisePrepare` ----
    let mut step_a_before = SmallVec::<[Texture; 16]>::new();
    for pair in &guide_pairs {
        step_a_before.push(pair[0]);
    }
    step_a_before.extend_from_slice(&prep_title_before);
    if list.is_compute() {
        crate::barriers::sanitize_compute_textures(&mut step_a_before);
    }
    record_textures7(&list.list7, &step_a_before);

    let prep_params = PrepareParams {
        render,
        mv_to_uv: compute_mv_to_uv(params.mv_scale, params.motion_size, render),
        proj: projection,
        world_to_view: cam.world_to_view,
        is_reset: step.is_reset,
        has_raw_hit: raw_hit.is_some(),
        gi_channel_y,
    };
    dispatch_prepare(
        &list.list,
        &heap,
        prepare_table,
        &pipelines.prepare,
        prep_params,
    );

    // Restore any bracketed title SRV inputs immediately after `DenoisePrepare`,
    // and transition guides + `spec_signal_in` to `NON_PIXEL_SHADER_RESOURCE` (`LAYOUT_SHADER_RESOURCE`)
    // and `spec_signal_out` to `UNORDERED_ACCESS` (`LAYOUT_UNORDERED_ACCESS`) for Step B.
    let mut step_b_before = SmallVec::<[Texture; 16]>::new();
    step_b_before.extend_from_slice(&prep_title_after);
    for pair in &guide_pairs {
        step_b_before.push(pair[1]);
    }
    step_b_before.push(signal_out_pair[0]);
    if list.is_compute() {
        crate::barriers::sanitize_compute_textures(&mut step_b_before);
    }
    record_textures7(&list.list7, &step_b_before);

    // ---- Step B: `ffx::denoiser::Context::dispatch_indirect_specular` ----
    crate::cardzones::own(list, plan::FSR_DISPATCH);
    let dispatch_result = {
        let pool = rt.guides.as_ref().expect("guide pool alive");
        let mut ffx_flags = crate::ffx::denoiser::DISPATCH_NON_ENCODED_ALBEDO;
        if step.is_reset {
            ffx_flags |= crate::ffx::denoiser::DISPATCH_RESET;
        }
        let spec_args = crate::ffx::denoiser::SpecularDispatch {
            linear_depth: &pool.linear_depth[curr_idx],
            motion_vectors: &pool.motion_vectors_3d,
            normals: &pool.normals_rough,
            specular_albedo: &pool.specular_albedo,
            signal_in: &pool.spec_signal_in,
            signal_out: &pool.spec_signal_out,
            motion_vector_scale: [1.0, 1.0, 1.0],
            jitter_offsets: sanitize_jitter(params.jitter),
            camera_position_delta: step.camera_position_delta,
            view: cam.world_to_view,
            projection,
            linear_depth_bounds: [0.0, f32::MAX],
            render_size: render,
            frame_index: step.frame_index,
            flags: ffx_flags,
        };
        ctx.dispatch_indirect_specular(&list.list, &spec_args)
    };

    if let Err(code) = dispatch_result {
        crate::cardzones::own(list, "layer: FSR Ray Regeneration recovery");
        // Restore `spec_signal_out` back to resting `LAYOUT_SHADER_RESOURCE`;
        // note title outputs were NOT touched yet so fallback can run safely!
        let mut restore_out = [signal_out_pair[1]];
        if list.is_compute() {
            crate::barriers::sanitize_compute_textures(&mut restore_out);
        }
        record_textures7(&list.list7, &restore_out);
        drop(rt);
        list.keep(&heap);
        list.keep(&pipelines.prepare.root);
        list.keep(&pipelines.prepare.pso);
        list.hold(Box::new(ctx));
        static WARNED_DISPATCH: AtomicBool = AtomicBool::new(false);
        if !WARNED_DISPATCH.swap(true, Relaxed) {
            tracing::warn!(
                code,
                "FSR Ray Regeneration: ffxDispatch failed; falling back to title denoiser (said once)"
            );
        }
        return Err(note_fallback("FidelityFX denoiser dispatch failed"));
    }

    rt.temporal.commit(render, params.reset_epoch, cam.cam_pos);
    drop(rt);

    // ---- Step C: `DenoiseScatterOut` ----
    crate::cardzones::own(list, plan::FSR_SCATTER);
    if let Some((t, _)) = &out_written {
        list.uses(t.this, &t.host, LEGACY_UAV);
    }
    if let Some((t, _)) = history_distinct {
        list.uses(t.this, &t.host, LEGACY_UAV);
    }
    if let Some((t, _)) = packed_distinct {
        list.uses(t.this, &t.host, LEGACY_UAV);
    }

    let mut step_c_before = SmallVec::<[Texture; 8]>::new();
    step_c_before.push(signal_out_pair[1]);
    step_c_before.extend_from_slice(&scatter_title_before);
    if list.is_compute() {
        crate::barriers::sanitize_compute_textures(&mut step_c_before);
    }
    record_textures7(&list.list7, &step_c_before);

    let scatter_flags = build_scatter_flags(
        out_written.is_some(),
        history_distinct.is_some(),
        packed_distinct.map(|(_, p)| *p),
        gi_channel_y,
    );
    dispatch_scatter(
        &list.list,
        &heap,
        scatter_table,
        &pipelines.scatter,
        render,
        scatter_flags,
    );

    if !scatter_title_after.is_empty() {
        if list.is_compute() {
            crate::barriers::sanitize_compute_textures(&mut scatter_title_after);
        }
        record_textures7(&list.list7, &scatter_title_after);
    }
    // Hold COM & `Arc` lifetimes on `list` until GPU execution completes.
    list.keep(&heap);
    list.keep(&pipelines.prepare.root);
    list.keep(&pipelines.prepare.pso);
    list.keep(&pipelines.scatter.root);
    list.keep(&pipelines.scatter.pso);

    let mut held_textures: SmallVec<[Arc<HostTexture>; 10]> = SmallVec::new();
    held_textures.push(hw_depth.host);
    held_textures.push(motion_vectors.host);
    held_textures.push(gi_flags.host);
    held_textures.push(raw_radiance.0.host);
    if let Some((h, _)) = raw_hit {
        held_textures.push(h.host);
    }
    if let Some(r) = optional_ray_ids {
        held_textures.push(r.host);
    }
    held_textures.push(gbuf_normals_tex);
    held_textures.push(gbuf_specular_tex);
    if let Some((w, _)) = out_written {
        held_textures.push(w.host);
    }
    if let Some((h, _)) = out_history {
        held_textures.push(h.host);
    }
    if let Some((p, _)) = out_packed {
        held_textures.push(p.host);
    }
    let first_dispatch = DISPATCHED_FRAMES.fetch_add(1, Relaxed) == 0;
    if first_dispatch {
        tracing::info!(
            version = ctx.version_name(),
            render = format_args!("{}x{}", render[0], render[1]),
            radiance = format_args!("{}x{}", raw_radiance.0.desc.Width, raw_radiance.0.desc.Height),
            "FSR Ray Regeneration: active, denoising indirect specular reflections"
        );
    }
    list.hold(Box::new((ctx, pipelines, held_textures)));

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory2, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1,
        IDXGIFactory4,
    };
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

    fn f16_to_f32(bits: u16) -> f32 {
        let sign = ((bits >> 15) & 1) as u32;
        let exp = ((bits >> 10) & 0x1f) as i32;
        let mant = (bits & 0x03ff) as u32;
        if exp == 0 {
            if mant == 0 {
                return f32::from_bits(sign << 31);
            }
            let val = (mant as f32) * (1.0 / (1u32 << 24) as f32);
            return if sign != 0 { -val } else { val };
        }
        if exp == 31 {
            let f_bits = (sign << 31) | 0x7f80_0000 | (mant << 13);
            return f32::from_bits(f_bits);
        }
        let f_exp = (exp - 15 + 127) as u32;
        let f_bits = (sign << 31) | (f_exp << 23) | (mant << 13);
        f32::from_bits(f_bits)
    }

    fn f32_to_f16(val: f32) -> u16 {
        let bits = val.to_bits();
        let sign = ((bits >> 16) & 0x8000) as u16;
        let exp = ((bits >> 23) & 0xff) as i32;
        let mant = bits & 0x007f_ffff;
        if exp == 255 {
            return if mant != 0 {
                sign | 0x7e00
            } else {
                sign | 0x7c00
            };
        }
        let new_exp = exp - 127 + 15;
        if new_exp >= 31 {
            return sign | 0x7c00;
        }
        if new_exp <= 0 {
            return sign;
        }
        let round = (mant + 0x1000) >> 13;
        if round >= 0x0400 {
            let bumped = new_exp + 1;
            if bumped >= 31 {
                sign | 0x7c00
            } else {
                sign | ((bumped as u16) << 10)
            }
        } else {
            sign | ((new_exp as u16) << 10) | (round as u16)
        }
    }

    fn encode_oct24_bytes(n: [f32; 3]) -> [u8; 3] {
        let l1 = n[0].abs() + n[1].abs() + n[2].abs();
        let mut ox = n[0] / l1;
        let mut oy = n[1] / l1;
        if n[2] < 0.0 {
            let (tx, ty) = (ox, oy);
            ox = (1.0 - ty.abs()) * if tx >= 0.0 { 1.0 } else { -1.0 };
            oy = (1.0 - tx.abs()) * if ty >= 0.0 { 1.0 } else { -1.0 };
        }
        let qx = ((ox + 1.0) * 2047.5).round().clamp(0.0, 4095.0) as u32;
        let qy = ((oy + 1.0) * 2047.5).round().clamp(0.0, 4095.0) as u32;
        let packed = qx | (qy << 12);
        [
            (packed & 0xff) as u8,
            ((packed >> 8) & 0xff) as u8,
            ((packed >> 16) & 0xff) as u8,
        ]
    }

    fn cpu_encode_octahedron_unorm(n: [f32; 3]) -> [f32; 2] {
        let denom = (n[0].abs() + n[1].abs() + n[2].abs()).max(1e-6);
        let p = [n[0] / denom, n[1] / denom, n[2] / denom];
        let oct = if p[2] >= 0.0 {
            [p[0], p[1]]
        } else {
            [
                (1.0 - p[1].abs()) * if p[0] >= 0.0 { 1.0 } else { -1.0 },
                (1.0 - p[0].abs()) * if p[1] >= 0.0 { 1.0 } else { -1.0 },
            ]
        };
        [
            (oct[0] * 0.5 + 0.5).clamp(0.0, 1.0),
            (oct[1] * 0.5 + 0.5).clamp(0.0, 1.0),
        ]
    }

    fn unpack_r10g10b10a2_unorm(word: u32) -> [f32; 4] {
        let r = (word & 0x3ff) as f32 / 1023.0;
        let g = ((word >> 10) & 0x3ff) as f32 / 1023.0;
        let b = ((word >> 20) & 0x3ff) as f32 / 1023.0;
        let a = ((word >> 30) & 0x3) as f32 / 3.0;
        [r, g, b, a]
    }

    #[test]
    fn both_prepare_and_scatter_hlsl_compile_under_cs_5_1() {
        let prep = crate::host::compile(PREPARE_HLSL, s!("main"), s!("cs_5_1"))
            .expect("DenoisePrepare must compile with D3DCompile cs_5_1");
        let scat = crate::host::compile(SCATTER_HLSL, s!("main"), s!("cs_5_1"))
            .expect("DenoiseScatterOut must compile with D3DCompile cs_5_1");
        assert!(!prep.is_empty() && !scat.is_empty());
    }

    #[test]
    fn reused_list_cannot_consume_a_previous_recordings_reflections() {
        let mut table = StashTable::default();
        let first = crate::host::fresh_id();
        let next = crate::host::fresh_id();
        table.put_at(first, 9, SpatialStash { raw_radiance: 10, raw_hit: 20 });
        assert!(table.take_at(next, 9).is_none());
        assert_eq!(table.take_at(first, 9).unwrap().raw_radiance, 10);
    }

    #[test]
    fn stash_consumes_once_overwrites_same_list_evicts_stale_and_bounds_capacity() {
        let mut table = StashTable::default();
        table.put_at(
            0x1000,
            5,
            SpatialStash {
                raw_radiance: 11,
                raw_hit: 22,
            },
        );
        table.put_at(
            0x1000,
            5,
            SpatialStash {
                raw_radiance: 33,
                raw_hit: 44,
            },
        );
        let taken = table
            .take_at(0x1000, 6)
            .expect("stashed entry within 1 frame");
        assert_eq!((taken.raw_radiance, taken.raw_hit), (33, 44));
        assert!(
            table.take_at(0x1000, 6).is_none(),
            "second take must not leak stale stash"
        );

        // Orphaned stash >= 2 frames old is discarded and removed on take.
        table.put_at(
            0x2000,
            10,
            SpatialStash {
                raw_radiance: 77,
                raw_hit: 88,
            },
        );
        assert!(
            table.take_at(0x2000, 12).is_none(),
            "stale stash across frames must be dropped"
        );
        assert!(table.entries.is_empty());

        for i in 1..=(MAX_STASH_ENTRIES + 6) {
            table.put_at(
                i as u64,
                20,
                SpatialStash {
                    raw_radiance: i * 10,
                    raw_hit: i * 20,
                },
            );
        }
        assert_eq!(table.entries.len(), MAX_STASH_ENTRIES);
        assert!(
            table.take_at(1, 20).is_none(),
            "oldest stash evicted at capacity"
        );
        let newest = table
            .take_at((MAX_STASH_ENTRIES + 6) as u64, 20)
            .expect("newest stash retained");
        assert_eq!(newest.raw_radiance, (MAX_STASH_ENTRIES + 6) * 10);
    }

    #[test]
    fn descriptor_ring_recycles_idle_slots_and_sanitizes_jitter() {
        let mut ring = Ring::new(0xABCD, 99u32, 3);
        let (s0, t0) = ring.take().unwrap();
        let (s1, t1) = ring.take().unwrap();
        let (s2, t2) = ring.take().unwrap();
        assert_eq!([s0, s1, s2], [0, 1, 2]);
        assert!(ring.take().is_none(), "all 3 tokens held in flight");
        drop(t1);
        let (reused, _t1b) = ring.take().expect("released token slot is recycled");
        assert_eq!(reused, 1);
        drop((t0, t2));

        assert_eq!(sanitize_jitter([0.25, -0.375]), [0.25, -0.375]);
        assert_eq!(sanitize_jitter([f32::NAN, f32::INFINITY]), [0.0, 0.0]);
    }

    #[test]
    fn gpu_planar_depth_stencil_gi_flags_and_r11g11b10f_scatter_on_d3d12_hardware() {
        let Some(mut gpu) = GpuHarness::new() else {
            return;
        };
        let pipelines = Pipelines::new(&gpu.device).expect("compile PSOs");
        let render = [4u32, 4u32];
        let count = 16usize;

        // Create a real planar `DXGI_FORMAT_D32_FLOAT_S8X24_UINT` resource viewed as
        // `DXGI_FORMAT_R32G8X24_TYPELESS` with depth in plane 0 (`R32_FLOAT_X8X24_TYPELESS`)
        // and `gi_flags` in stencil plane 1 (`X32_TYPELESS_G8X24_UINT`, `gi_channel_y = true`).
        let ds_desc = D3D12_RESOURCE_DESC {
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
        };
        let dsv_heap: ID3D12DescriptorHeap = unsafe {
            gpu.device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
                    NumDescriptors: 1,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                    ..Default::default()
                })
                .expect("DSV heap")
        };
        let ds_tex: ID3D12Resource = unsafe {
            let mut tex: Option<ID3D12Resource> = None;
            gpu.device
                .CreateCommittedResource(
                    &DEFAULT_HEAP,
                    D3D12_HEAP_FLAG_NONE,
                    &ds_desc,
                    D3D12_RESOURCE_STATE_DEPTH_WRITE,
                    None,
                    &mut tex,
                )
                .expect("planar depth-stencil");
            let tex = tex.unwrap();
            let dsv_desc = D3D12_DEPTH_STENCIL_VIEW_DESC {
                Format: DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
                ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D,
                Flags: D3D12_DSV_FLAG_NONE,
                Anonymous: D3D12_DEPTH_STENCIL_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_DSV { MipSlice: 0 },
                },
            };
            gpu.device.CreateDepthStencilView(
                &tex,
                Some(&dsv_desc),
                dsv_heap.GetCPUDescriptorHandleForHeapStart(),
            );
            tex
        };

        let proj = crate::dlss::view_to_clip([0.1, 100.0], std::f32::consts::FRAC_PI_2, 1.0, false)
            .unwrap();
        // Standard-Z (`depth_inverted = false`): `hw_d = -proj_a + proj_b / d`.
        let want_d = 5.0f32;
        let std_hw_d = -proj[2][2] + proj[3][2] / want_d;

        // Clear left half stencil = 2 (RT active: `!= 0 && (& 4) == 0`),
        // top-right stencil = 0 (sky), bottom-right stencil = 4 (bit 2 excluded).
        let dsv_handle = unsafe { dsv_heap.GetCPUDescriptorHandleForHeapStart() };
        let ds_clone = ds_tex.clone();
        gpu.run(|_, list, _| unsafe {
            let left_rect = windows::Win32::Foundation::RECT {
                left: 0,
                top: 0,
                right: 2,
                bottom: 4,
            };
            let tr_rect = windows::Win32::Foundation::RECT {
                left: 2,
                top: 0,
                right: 4,
                bottom: 2,
            };
            let br_rect = windows::Win32::Foundation::RECT {
                left: 2,
                top: 2,
                right: 4,
                bottom: 4,
            };
            list.ClearDepthStencilView(
                dsv_handle,
                D3D12_CLEAR_FLAG_DEPTH | D3D12_CLEAR_FLAG_STENCIL,
                std_hw_d,
                2,
                Some(&[left_rect]),
            );
            list.ClearDepthStencilView(
                dsv_handle,
                D3D12_CLEAR_FLAG_DEPTH | D3D12_CLEAR_FLAG_STENCIL,
                std_hw_d,
                0,
                Some(&[tr_rect]),
            );
            list.ClearDepthStencilView(
                dsv_handle,
                D3D12_CLEAR_FLAG_DEPTH | D3D12_CLEAR_FLAG_STENCIL,
                std_hw_d,
                4,
                Some(&[br_rect]),
            );
            list.ResourceBarrier(&[crate::host::transition(
                &ds_clone,
                D3D12_RESOURCE_STATE_DEPTH_WRITE,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )]);
        });

        let srv_state = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let mv_tex = gpu.upload_tex2d(
            render,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            8,
            false,
            srv_state,
            &pack_rgba16f(&vec![[0.0; 4]; count]),
        );
        let oct = encode_oct24_bytes([0.0, 0.0, 1.0]);
        let rt1_bytes: Vec<u8> = (0..count)
            .flat_map(|_| [200u8, oct[0], oct[1], oct[2]])
            .collect();
        let rt2_bytes: Vec<u8> = (0..count).flat_map(|_| [180u8, 180, 180, 255]).collect();
        // Upload G-buffer as `DXGI_FORMAT_R8G8B8A8_TYPELESS` to test typeless -> UNORM SRV resolution!
        let gbuf_n = gpu.upload_tex2d(
            render,
            DXGI_FORMAT_R8G8B8A8_TYPELESS,
            4,
            false,
            srv_state,
            &rt1_bytes,
        );
        let gbuf_s = gpu.upload_tex2d(
            render,
            DXGI_FORMAT_R8G8B8A8_TYPELESS,
            4,
            false,
            srv_state,
            &rt2_bytes,
        );
        #[cfg(not(feature = "diagnostics"))]
        {
            // This dispatch has no preceding OM binding. A direct pair must
            // survive independently of the global cache and the Present clock.
            use crate::rr::gbuffer::DenoiseInputs;
            let direct = DenoiseInputs {
                size: render,
                normals: (1, Arc::new(HostTexture::for_test(gbuf_n.clone()))),
                specular: (2, Arc::new(HostTexture::for_test(gbuf_s.clone()))),
            };
            let pair = DenoiseInputs::for_render(Some(direct), render).unwrap();
            assert_eq!(pair.normals.1.texture, gbuf_n);
            assert_eq!(pair.specular.1.texture, gbuf_s);
        }
        let raw_rad = gpu.upload_tex2d(
            render,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            8,
            false,
            srv_state,
            &pack_rgba16f(&vec![[2.0, 4.0, 8.0, 1.0]; count]),
        );

        let mut pool = GuidePool::new(&gpu.device, render, false).expect("GuidePool");
        pool.spec_signal_out = gpu.upload_tex2d(
            render,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            8,
            true,
            srv_state,
            &pack_rgba16f(&vec![[2.0, 4.0, 8.0, 1.0]; count]),
        );

        let out_r11g11b10 = gpu.upload_tex2d(
            render,
            DXGI_FORMAT_R11G11B10_FLOAT,
            4,
            true,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            &vec![0u8; count * 4],
        );

        let out_rgb9e5 = gpu.upload_tex2d(
            render,
            DXGI_FORMAT_R32_UINT,
            4,
            true,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            &vec![0u8; count * 4],
        );

        let depth_fmt =
            resolve_depth_srv_format(std::ptr::null_mut(), DXGI_FORMAT_R32G8X24_TYPELESS).unwrap();
        let (gi_fmt, gi_plane, gi_channel_y) =
            resolve_uint_srv_format(DXGI_FORMAT_R32G8X24_TYPELESS).unwrap();
        assert_eq!((gi_plane, gi_channel_y), (1, true));
        let gbuf_n_fmt =
            resolve_float_srv_format(std::ptr::null_mut(), DXGI_FORMAT_R8G8B8A8_TYPELESS, true)
                .unwrap();
        let gbuf_s_fmt =
            resolve_float_srv_format(std::ptr::null_mut(), DXGI_FORMAT_R8G8B8A8_TYPELESS, true)
                .unwrap();

        let heap = create_shader_visible_heap(&gpu.device, VIEWS_PER_DISPATCH + SCATTER_VIEWS)
            .expect("heap");
        let prep_table = write_prepare_descriptors(
            &gpu.device,
            &heap,
            0,
            &PrepareResources {
                hw_depth: (&ds_tex, depth_fmt),
                motion_vectors: (&mv_tex, DXGI_FORMAT_R16G16B16A16_FLOAT),
                gi_flags: (&ds_tex, gi_fmt, gi_plane),
                gbuf_normals: (&gbuf_n, gbuf_n_fmt),
                gbuf_specular: (&gbuf_s, gbuf_s_fmt),
                raw_radiance: (&raw_rad, DXGI_FORMAT_R16G16B16A16_FLOAT),
                raw_hit: None,
                prev_linear_depth: &pool.linear_depth[0],
                curr_linear_depth: &pool.linear_depth[1],
                motion_vectors_3d: &pool.motion_vectors_3d,
                normals_rough: &pool.normals_rough,
                specular_albedo: &pool.specular_albedo,
                spec_signal_in: &pool.spec_signal_in,
            },
        );
        let scat_table = write_scatter_descriptors(
            &gpu.device,
            &heap,
            PREPARE_VIEWS as usize,
            &ScatterResources {
                spec_signal_out: &pool.spec_signal_out,
                gi_flags: (&ds_tex, gi_fmt, gi_plane),
                out_written: Some((&out_r11g11b10, DXGI_FORMAT_R11G11B10_FLOAT)),
                out_history: None,
                out_packed: None,
            },
        );
        // Packed-only (`out_written == None`, `out_packed == Some(Rgb9e5)`) matching `cbuffer[42].x != 0`:
        let packed_only_table = write_scatter_descriptors(
            &gpu.device,
            &heap,
            VIEWS_PER_DISPATCH as usize,
            &ScatterResources {
                spec_signal_out: &pool.spec_signal_out,
                gi_flags: (&ds_tex, gi_fmt, gi_plane),
                out_written: None,
                out_history: None,
                out_packed: Some((&out_rgb9e5, PackedUav::Rgb9e5)),
            },
        );

        let guide_pairs = [
            guide_srv_to_uav_pair(&pool.linear_depth[1]),
            guide_srv_to_uav_pair(&pool.motion_vectors_3d),
            guide_srv_to_uav_pair(&pool.normals_rough),
            guide_srv_to_uav_pair(&pool.specular_albedo),
            guide_srv_to_uav_pair(&pool.spec_signal_in),
        ];
        let to_uav: Vec<Texture> = guide_pairs.iter().map(|p| p[0]).collect();
        let to_srv: Vec<Texture> = guide_pairs.iter().map(|p| p[1]).collect();
        let identity = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let prep_params = PrepareParams {
            render,
            mv_to_uv: [0.25, 0.25],
            proj,
            world_to_view: identity,
            is_reset: true,
            has_raw_hit: false,
            gi_channel_y,
        };

        gpu.run(|_, list, list7| {
            record_textures7(list7, &to_uav);
            dispatch_prepare(list, &heap, prep_table, &pipelines.prepare, prep_params);
            record_textures7(list7, &to_srv);
            dispatch_scatter(
                list,
                &heap,
                scat_table,
                &pipelines.scatter,
                render,
                build_scatter_flags(true, false, None, gi_channel_y),
            );
            dispatch_scatter(
                list,
                &heap,
                packed_only_table,
                &pipelines.scatter,
                render,
                build_scatter_flags(false, false, Some(PackedUav::Rgb9e5), gi_channel_y),
            );
        });

        let depth_out_bytes = gpu.readback_tex2d(&pool.linear_depth[1], srv_state, 4);
        let z0 = f32::from_le_bytes(depth_out_bytes[0..4].try_into().unwrap());
        assert!(
            (z0 - (-want_d)).abs() < 1e-2,
            "standard-Z linear depth: got {z0}"
        );

        let sig_out = unpack_rgba16f(&gpu.readback_tex2d(&pool.spec_signal_in, srv_state, 8));
        assert_eq!(
            sig_out[0],
            [2.0, 4.0, 8.0, 65504.0],
            "left half stencil=2 active"
        );
        assert_eq!(
            sig_out[3],
            [0.0, 0.0, 0.0, 65504.0],
            "top-right stencil=0 masked"
        );
        assert_eq!(
            sig_out[11],
            [0.0, 0.0, 0.0, 65504.0],
            "bottom-right stencil=4 masked"
        );

        let r11_bytes =
            gpu.readback_tex2d(&out_r11g11b10, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, 4);
        let left_word = u32::from_le_bytes(r11_bytes[0..4].try_into().unwrap());
        let right_word = u32::from_le_bytes(r11_bytes[12..16].try_into().unwrap());
        let br_word = u32::from_le_bytes(r11_bytes[44..48].try_into().unwrap());
        assert_ne!(left_word, 0, "left RT pixel written to R11G11B10F UAV");
        assert_eq!(
            right_word, 0,
            "top-right stencil=0 pixel untouched in R11G11B10F UAV"
        );
        assert_eq!(
            br_word, 0,
            "bottom-right stencil=4 pixel untouched in R11G11B10F UAV"
        );

        let e5_bytes = gpu.readback_tex2d(&out_rgb9e5, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, 4);
        let e5_left = u32::from_le_bytes(e5_bytes[0..4].try_into().unwrap());
        let e5_right = u32::from_le_bytes(e5_bytes[12..16].try_into().unwrap());
        let e5_br = u32::from_le_bytes(e5_bytes[44..48].try_into().unwrap());
        assert_eq!(
            e5_right, 0,
            "top-right stencil=0 pixel untouched in packed R32_UINT RGB9E5 UAV"
        );
        assert_eq!(
            e5_br, 0,
            "bottom-right stencil=4 pixel untouched in packed R32_UINT RGB9E5 UAV"
        );
        let e5_exp = ((e5_left >> 27) & 0x1f) as i32;
        let e5_scale = 2.0f32.powi(e5_exp - 15 - 9);
        let e5_rgb = [
            (e5_left & 0x1ff) as f32 * e5_scale,
            ((e5_left >> 9) & 0x1ff) as f32 * e5_scale,
            ((e5_left >> 18) & 0x1ff) as f32 * e5_scale,
        ];
        assert_eq!(
            e5_rgb,
            [2.0, 4.0, 8.0],
            "packed-only R32_UINT RGB9E5 output exact"
        );
    }

    #[test]
    fn temporal_tracker_enforces_monotonic_frame_index_reset_epoch_and_camera_delta() {
        let mut t = TemporalTracker::default();
        let render = [1920, 1080];

        // Frame 0: initial dispatch forces reset and zero camera delta.
        let s0 = t.prepare(render, 7, [10.0, 20.0, 30.0]);
        assert_eq!(s0.frame_index, 0);
        assert_eq!(s0.curr_depth_idx, 0);
        assert!(s0.is_reset);
        assert_eq!(s0.camera_position_delta, [0.0, 0.0, 0.0]);
        t.commit(render, 7, [10.0, 20.0, 30.0]);

        // Frame 1: same epoch & size -> no reset, ping-pong flips, delta = prev - curr.
        let s1 = t.prepare(render, 7, [12.5, 19.0, 34.0]);
        assert_eq!(s1.frame_index, 1);
        assert_eq!(s1.curr_depth_idx, 1);
        assert!(!s1.is_reset);
        assert_eq!(s1.camera_position_delta, [-2.5, 1.0, -4.0]);
        t.commit(render, 7, [12.5, 19.0, 34.0]);

        // Frame 2: reset_epoch increments -> DISPATCH_RESET and zero camera delta.
        let s2 = t.prepare(render, 8, [100.0, 200.0, 300.0]);
        assert_eq!(s2.frame_index, 2);
        assert_eq!(s2.curr_depth_idx, 0);
        assert!(s2.is_reset);
        assert_eq!(s2.camera_position_delta, [0.0, 0.0, 0.0]);
        t.commit(render, 8, [100.0, 200.0, 300.0]);

        // Simulated fallback frame -> note_gap() forces reset on next valid frame.
        t.note_gap();
        let s3 = t.prepare(render, 8, [101.0, 200.0, 300.0]);
        assert_eq!(s3.frame_index, 3);
        assert!(s3.is_reset);
        assert_eq!(s3.camera_position_delta, [0.0, 0.0, 0.0]);
    }

    #[test]
    fn context_growth_and_error_classification_rules() {
        assert!(context_needs_recreate(None, [1280, 720]));
        assert!(!context_needs_recreate(Some([1920, 1080]), [1280, 720]));
        assert!(!context_needs_recreate(Some([1920, 1080]), [1920, 1080]));
        assert!(context_needs_recreate(Some([1920, 1080]), [2560, 1080]));
        assert!(context_needs_recreate(Some([1920, 1080]), [1920, 1440]));
        assert_eq!(
            next_context_max_size(Some([1920, 1440]), [2560, 1080]),
            [2560, 1440]
        );

        assert!(is_permanent_unsupported_error("NO_PROVIDER"));
        assert!(is_permanent_unsupported_error(
            "ffxCreateContext failed: no provider (4)"
        ));
        assert!(is_permanent_unsupported_error(
            "amd_fidelityfx_denoiser_dx12.dll missing"
        ));
        assert!(!is_permanent_unsupported_error(
            "out of GPU memory (0x8007000e)"
        ));

        let mut last = "";
        assert!(should_log_fallback(
            &mut last,
            "camera view not yet captured"
        ));
        assert!(!should_log_fallback(
            &mut last,
            "camera view not yet captured"
        ));
        assert!(should_log_fallback(
            &mut last,
            "G-buffer guides not yet captured for render size"
        ));
        assert!(should_log_fallback(
            &mut last,
            "camera view not yet captured"
        ));
    }

    #[test]
    fn dxgi_format_resolvers_cover_depth_typeless_stencil_and_uav_targets() {
        assert_eq!(
            resolve_depth_srv_format(std::ptr::null_mut(), DXGI_FORMAT_R32G8X24_TYPELESS),
            Some(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS)
        );
        assert_eq!(
            resolve_depth_srv_format(std::ptr::null_mut(), DXGI_FORMAT_R32_TYPELESS),
            Some(DXGI_FORMAT_R32_FLOAT)
        );
        assert_eq!(
            resolve_float_srv_format(std::ptr::null_mut(), DXGI_FORMAT_R8G8B8A8_TYPELESS, true),
            Some(DXGI_FORMAT_R8G8B8A8_UNORM)
        );
        assert_eq!(
            resolve_uint_srv_format(DXGI_FORMAT_R8_UINT),
            Some((DXGI_FORMAT_R8_UINT, 0, false))
        );
        assert_eq!(
            resolve_uint_srv_format(DXGI_FORMAT_R32G8X24_TYPELESS),
            Some((DXGI_FORMAT_X32_TYPELESS_G8X24_UINT, 1, true))
        );
        assert_eq!(
            resolve_float_uav_format(DXGI_FORMAT_R16G16B16A16_TYPELESS),
            Some(DXGI_FORMAT_R16G16B16A16_FLOAT)
        );
        assert_eq!(
            resolve_float_uav_format(DXGI_FORMAT_R11G11B10_FLOAT),
            Some(DXGI_FORMAT_R11G11B10_FLOAT)
        );
        assert_eq!(resolve_float_uav_format(DXGI_FORMAT_R32_UINT), None);
        assert_eq!(
            resolve_packed_uav_format(std::ptr::null_mut(), DXGI_FORMAT_R32_UINT, 0),
            Some(PackedUav::Rgb9e5)
        );
        assert_eq!(
            resolve_packed_uav_format(
                std::ptr::null_mut(),
                DXGI_FORMAT_R32_TYPELESS,
                DXGI_FORMAT_R32_UINT.0,
            ),
            Some(PackedUav::Rgb9e5)
        );
        assert_eq!(
            resolve_packed_uav_format(std::ptr::null_mut(), DXGI_FORMAT_R32G32_UINT, 0),
            Some(PackedUav::F16x4U32x2)
        );
        assert_eq!(
            resolve_packed_uav_format(std::ptr::null_mut(), DXGI_FORMAT_R16G16B16A16_UINT, 0),
            Some(PackedUav::F16x4U16x4)
        );
        assert_eq!(
            resolve_packed_uav_format(std::ptr::null_mut(), DXGI_FORMAT_R11G11B10_FLOAT, 0),
            Some(PackedUav::Float(DXGI_FORMAT_R11G11B10_FLOAT))
        );
    }

    // ---- Real D3D12 Hardware Compute Shader Harness (RX 9070 XT) ----

    struct GpuHarness {
        device: ID3D12Device,
        queue: ID3D12CommandQueue,
        fence: ID3D12Fence,
        fence_value: u64,
    }

    impl GpuHarness {
        fn new() -> Option<Self> {
            // SAFETY: enumerates hardware DXGI adapter and creates a D3D12 device + direct queue.
            unsafe {
                let factory: IDXGIFactory4 =
                    CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
                let mut selected: Option<IDXGIAdapter1> = None;
                let mut i = 0;
                while let Ok(adapter) = factory.EnumAdapters1(i) {
                    i += 1;
                    if let Ok(desc) = adapter.GetDesc1()
                        && (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) == 0
                    {
                        let name = String::from_utf16_lossy(&desc.Description);
                        eprintln!(
                            "[ffx_pass gpu test] adapter: {}",
                            name.trim_end_matches('\0')
                        );
                        selected = Some(adapter);
                        break;
                    }
                }
                let adapter = selected?;
                let mut device: Option<ID3D12Device> = None;
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).ok()?;
                let device = device?;
                let queue: ID3D12CommandQueue = device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                        Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                        ..Default::default()
                    })
                    .ok()?;
                let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
                Some(Self {
                    device,
                    queue,
                    fence,
                    fence_value: 0,
                })
            }
        }

        fn run(
            &mut self,
            record: impl FnOnce(&ID3D12Device, &ID3D12GraphicsCommandList, &ID3D12GraphicsCommandList7),
        ) {
            // SAFETY: creates transient allocator & command list, executes synchronously, and waits on fence.
            unsafe {
                let alloc: ID3D12CommandAllocator = self
                    .device
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                    .expect("CreateCommandAllocator");
                let list: ID3D12GraphicsCommandList = self
                    .device
                    .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                    .expect("CreateCommandList");
                let list7: ID3D12GraphicsCommandList7 =
                    list.cast().expect("ID3D12GraphicsCommandList7");
                record(&self.device, &list, &list7);
                list.Close().expect("command list close");
                self.queue
                    .ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                self.fence_value += 1;
                let target = self.fence_value;
                self.queue
                    .Signal(&self.fence, target)
                    .expect("queue signal");
                let event = CreateEventW(None, false, false, None).expect("CreateEventW");
                self.fence
                    .SetEventOnCompletion(target, event)
                    .expect("SetEventOnCompletion");
                let waited = WaitForSingleObject(event, 10_000);
                CloseHandle(event).expect("CloseHandle");
                assert_eq!(waited, WAIT_OBJECT_0, "GPU fence timed out");
                self.device
                    .GetDeviceRemovedReason()
                    .expect("device healthy");
            }
        }

        fn upload_tex2d(
            &mut self,
            size: [u32; 2],
            format: DXGI_FORMAT,
            bpp: usize,
            allow_uav: bool,
            final_state: D3D12_RESOURCE_STATES,
            raw_bytes: &[u8],
        ) -> ID3D12Resource {
            assert_eq!(
                raw_bytes.len(),
                (size[0] as usize) * (size[1] as usize) * bpp
            );
            let tex_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(size[0]),
                Height: size[1],
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Flags: if allow_uav {
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
                } else {
                    D3D12_RESOURCE_FLAG_NONE
                },
                ..Default::default()
            };
            // SAFETY: allocates default texture + pitched upload buffer and copies subresource 0 on GPU.
            unsafe {
                let mut tex: Option<ID3D12Resource> = None;
                self.device
                    .CreateCommittedResource(
                        &DEFAULT_HEAP,
                        D3D12_HEAP_FLAG_NONE,
                        &tex_desc,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        None,
                        &mut tex,
                    )
                    .expect("create test tex2d");
                let tex = tex.unwrap();

                let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
                let mut total_bytes = 0u64;
                self.device.GetCopyableFootprints(
                    &tex_desc,
                    0,
                    1,
                    0,
                    Some(&mut footprint),
                    None,
                    None,
                    Some(&mut total_bytes),
                );
                let upload_heap = D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_UPLOAD,
                    ..Default::default()
                };
                let buf_desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: total_bytes,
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
                let mut upload: Option<ID3D12Resource> = None;
                self.device
                    .CreateCommittedResource(
                        &upload_heap,
                        D3D12_HEAP_FLAG_NONE,
                        &buf_desc,
                        D3D12_RESOURCE_STATE_GENERIC_READ,
                        None,
                        &mut upload,
                    )
                    .expect("create upload buffer");
                let upload = upload.unwrap();

                let mut mapped: *mut std::ffi::c_void = std::ptr::null_mut();
                upload.Map(0, None, Some(&mut mapped)).expect("map upload");
                let dst_base = mapped.cast::<u8>();
                let row_bytes = (size[0] as usize) * bpp;
                let pitch = footprint.Footprint.RowPitch as usize;
                for y in 0..(size[1] as usize) {
                    std::ptr::copy_nonoverlapping(
                        raw_bytes.as_ptr().add(y * row_bytes),
                        dst_base.add(footprint.Offset as usize + y * pitch),
                        row_bytes,
                    );
                }
                upload.Unmap(0, None);

                let tex_clone = tex.clone();
                self.run(|_, list, _| {
                    let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::ManuallyDrop::new(Some(tex_clone.clone())),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            SubresourceIndex: 0,
                        },
                    };
                    let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::ManuallyDrop::new(Some(upload.clone())),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            PlacedFootprint: footprint,
                        },
                    };
                    list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
                    std::mem::ManuallyDrop::into_inner(dst_loc.pResource);
                    std::mem::ManuallyDrop::into_inner(src_loc.pResource);
                    if final_state != D3D12_RESOURCE_STATE_COPY_DEST {
                        list.ResourceBarrier(&[crate::host::transition(
                            &tex_clone,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            final_state,
                        )]);
                    }
                });
                tex
            }
        }

        fn readback_tex2d(
            &mut self,
            tex: &ID3D12Resource,
            current_state: D3D12_RESOURCE_STATES,
            bpp: usize,
        ) -> Vec<u8> {
            // SAFETY: transitions `tex` to COPY_SOURCE, copies to readback heap, restores state, and maps rows.
            unsafe {
                let desc = tex.GetDesc();
                let w = desc.Width as usize;
                let h = desc.Height as usize;
                let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
                let mut total_bytes = 0u64;
                self.device.GetCopyableFootprints(
                    &desc,
                    0,
                    1,
                    0,
                    Some(&mut footprint),
                    None,
                    None,
                    Some(&mut total_bytes),
                );
                let rb_heap = D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_READBACK,
                    ..Default::default()
                };
                let buf_desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: total_bytes,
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
                let mut rb: Option<ID3D12Resource> = None;
                self.device
                    .CreateCommittedResource(
                        &rb_heap,
                        D3D12_HEAP_FLAG_NONE,
                        &buf_desc,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        None,
                        &mut rb,
                    )
                    .expect("create readback buffer");
                let rb = rb.unwrap();

                let tex_clone = tex.clone();
                let rb_clone = rb.clone();
                self.run(|_, list, _| {
                    if current_state != D3D12_RESOURCE_STATE_COPY_SOURCE {
                        list.ResourceBarrier(&[crate::host::transition(
                            &tex_clone,
                            current_state,
                            D3D12_RESOURCE_STATE_COPY_SOURCE,
                        )]);
                    }
                    let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::ManuallyDrop::new(Some(rb_clone)),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            PlacedFootprint: footprint,
                        },
                    };
                    let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::ManuallyDrop::new(Some(tex_clone.clone())),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            SubresourceIndex: 0,
                        },
                    };
                    list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
                    std::mem::ManuallyDrop::into_inner(dst_loc.pResource);
                    std::mem::ManuallyDrop::into_inner(src_loc.pResource);
                    if current_state != D3D12_RESOURCE_STATE_COPY_SOURCE {
                        list.ResourceBarrier(&[crate::host::transition(
                            &tex_clone,
                            D3D12_RESOURCE_STATE_COPY_SOURCE,
                            current_state,
                        )]);
                    }
                });

                let mut mapped: *mut std::ffi::c_void = std::ptr::null_mut();
                rb.Map(0, None, Some(&mut mapped)).expect("map readback");
                let src_base = mapped.cast::<u8>();
                let row_bytes = w * bpp;
                let pitch = footprint.Footprint.RowPitch as usize;
                let mut out = vec![0u8; row_bytes * h];
                for y in 0..h {
                    std::ptr::copy_nonoverlapping(
                        src_base.add(footprint.Offset as usize + y * pitch),
                        out.as_mut_ptr().add(y * row_bytes),
                        row_bytes,
                    );
                }
                rb.Unmap(0, None);
                out
            }
        }
    }

    fn pack_rgba16f(pixels: &[[f32; 4]]) -> Vec<u8> {
        let mut out = Vec::with_capacity(pixels.len() * 8);
        for px in pixels {
            for &c in px {
                out.extend_from_slice(&f32_to_f16(c).to_le_bytes());
            }
        }
        out
    }

    fn unpack_rgba16f(bytes: &[u8]) -> Vec<[f32; 4]> {
        bytes
            .chunks_exact(8)
            .map(|c| {
                [
                    f16_to_f32(u16::from_le_bytes([c[0], c[1]])),
                    f16_to_f32(u16::from_le_bytes([c[2], c[3]])),
                    f16_to_f32(u16::from_le_bytes([c[4], c[5]])),
                    f16_to_f32(u16::from_le_bytes([c[6], c[7]])),
                ]
            })
            .collect()
    }

    #[test]
    fn gpu_denoise_prepare_full_res_and_scatter_out_on_d3d12_hardware() {
        let Some(mut gpu) = GpuHarness::new() else {
            eprintln!("skipping D3D12 hardware test: no hardware adapter");
            return;
        };
        let pipelines = Pipelines::new(&gpu.device).expect("compile prepare & scatter PSOs");
        let render = [4u32, 4u32];
        let count = (render[0] * render[1]) as usize;

        let near = 0.1f32;
        let far = 100.0f32;
        let fov = std::f32::consts::FRAC_PI_2;
        let proj = crate::dlss::view_to_clip([near, far], fov, 1.0, true).expect("projection");
        let proj_a = proj[2][2];
        let proj_b = proj[3][2];
        // Inverted-Z hw_depth for desired view-space distance `d > 0` (`pView.z = -d`):
        // `hw_d = proj_b / d - proj_a`.
        let hw_depth_for = |d: f32| -> f32 { proj_b / d - proj_a };

        let world_to_view = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];

        // Pixel (0, 0): d = 4.0, normal (+Z), gloss = 0.75 (rough = 0.25), hit = 12.5, gi_flags = 4.
        // Pixel (1, 0): d = 10.0, normal (-0.6, 0.0, -0.8) (-Z hemisphere!), gloss = 0.2 (rough = 0.8),
        //               miss hit = -1.0 -> 65504.0, motion = (+1, 0) px -> prev_px = (2, 0) where prev_z = -25.0.
        // Pixel (2, 0): d = 20.0, gi_flags = 0 (non-RT! radiance -> 0, hit -> 65504, scatter leaves untouched).
        // Pixel (3, 0): d = 8.0, motion = (+10, 0) px -> OOB -> depth_delta = 0.0, hit = 90000 -> clamped 65504.
        let mut depth_vals = vec![hw_depth_for(5.0); count];
        depth_vals[0] = hw_depth_for(4.0);
        depth_vals[1] = hw_depth_for(10.0);
        depth_vals[2] = hw_depth_for(20.0);
        depth_vals[3] = hw_depth_for(8.0);
        let depth_bytes: Vec<u8> = depth_vals.iter().flat_map(|v| v.to_le_bytes()).collect();

        let mut prev_depth_vals = vec![-5.0f32; count];
        prev_depth_vals[2] = -25.0; // pixel (2, 0) in previous frame
        let prev_depth_bytes: Vec<u8> = prev_depth_vals
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();

        let mut mv_pixels = vec![[0.0f32; 4]; count];
        mv_pixels[1] = [1.0, 0.0, 0.0, 0.0]; // +1 pixel in X (mv_scale = [1, 1], motion_size = [4, 4] -> +0.25 UV)
        mv_pixels[3] = [10.0, 0.0, 0.0, 0.0]; // OOB UV (+2.5)

        let mut gi_bytes = vec![2u8; count]; // active reflective opaque (`!= 0 && (& 4) == 0`)
        gi_bytes[2] = 0; // sky pixel at (2, 0)
        gi_bytes[6] = 6; // bit 2 excluded pixel at (2, 1)

        let n0 = [0.0f32, 0.0, 1.0];
        let n1 = [-0.6f32, 0.0, -0.8];
        let mut rt1_bytes = Vec::with_capacity(count * 4);
        for i in 0..count {
            let (gloss, n) = match i {
                0 => (0.75f32, n0),
                1 => (0.20f32, n1),
                _ => (0.50f32, n0),
            };
            let oct = encode_oct24_bytes(n);
            rt1_bytes.extend_from_slice(&[(gloss * 255.0).round() as u8, oct[0], oct[1], oct[2]]);
        }

        let mut rt2_bytes = Vec::with_capacity(count * 4);
        for i in 0..count {
            // i == 2: zero F0 to verify `1e-3` floor on `specular_albedo`.
            let v = if i == 2 { 0u8 } else { 128u8 };
            rt2_bytes.extend_from_slice(&[v, v, v, 255]);
        }

        let mut rad_pixels = vec![[1.5f32, 2.5, 3.5, 1.0]; count];
        rad_pixels[1] = [4.0, 5.0, 6.0, 1.0];
        rad_pixels[2] = [99.0, 99.0, 99.0, 1.0]; // must be masked to 0 because gi_flags[2] == 0

        let mut hit_vals = vec![5.0f32; count];
        hit_vals[0] = 12.5;
        hit_vals[1] = -1.0; // ray miss -> 65504.0
        hit_vals[3] = 90_000.0; // clamped -> 65504.0
        let hit_bytes: Vec<u8> = hit_vals.iter().flat_map(|v| v.to_le_bytes()).collect();

        let srv_state = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let hw_depth = gpu.upload_tex2d(
            render,
            DXGI_FORMAT_R32_FLOAT,
            4,
            false,
            srv_state,
            &depth_bytes,
        );
        let mv_tex = gpu.upload_tex2d(
            render,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            8,
            false,
            srv_state,
            &pack_rgba16f(&mv_pixels),
        );
        let gi_tex = gpu.upload_tex2d(render, DXGI_FORMAT_R8_UINT, 1, false, srv_state, &gi_bytes);
        let gbuf_n = gpu.upload_tex2d(
            render,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            4,
            false,
            srv_state,
            &rt1_bytes,
        );
        let gbuf_s = gpu.upload_tex2d(
            render,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            4,
            false,
            srv_state,
            &rt2_bytes,
        );
        let raw_rad = gpu.upload_tex2d(
            render,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            8,
            false,
            srv_state,
            &pack_rgba16f(&rad_pixels),
        );
        let raw_hit = gpu.upload_tex2d(
            render,
            DXGI_FORMAT_R32_FLOAT,
            4,
            false,
            srv_state,
            &hit_bytes,
        );

        let mut pool = GuidePool::new(&gpu.device, render, false).expect("create GuidePool");
        pool.linear_depth[0] = gpu.upload_tex2d(
            render,
            DXGI_FORMAT_R32_FLOAT,
            4,
            true,
            srv_state,
            &prev_depth_bytes,
        );

        let sentinel_pixels = vec![[7.0f32, 8.0, 9.0, 0.5]; count];
        let out_written = gpu.upload_tex2d(
            render,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            8,
            true,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            &pack_rgba16f(&sentinel_pixels),
        );
        let out_history = gpu.upload_tex2d(
            render,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            8,
            true,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            &pack_rgba16f(&sentinel_pixels),
        );
        let out_packed = gpu.upload_tex2d(
            render,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            8,
            true,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            &pack_rgba16f(&sentinel_pixels),
        );

        let denoised_pixels: Vec<[f32; 4]> = (0..count)
            .map(|i| [10.0 + i as f32, 20.0 + i as f32, 30.0 + i as f32, 0.25])
            .collect();
        pool.spec_signal_out = gpu.upload_tex2d(
            render,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            8,
            true,
            srv_state,
            &pack_rgba16f(&denoised_pixels),
        );

        let heap =
            create_shader_visible_heap(&gpu.device, VIEWS_PER_DISPATCH).expect("descriptor heap");
        let prep_table = write_prepare_descriptors(
            &gpu.device,
            &heap,
            0,
            &PrepareResources {
                hw_depth: (&hw_depth, DXGI_FORMAT_R32_FLOAT),
                motion_vectors: (&mv_tex, DXGI_FORMAT_R16G16B16A16_FLOAT),
                gi_flags: (&gi_tex, DXGI_FORMAT_R8_UINT, 0),
                gbuf_normals: (&gbuf_n, DXGI_FORMAT_R8G8B8A8_UNORM),
                gbuf_specular: (&gbuf_s, DXGI_FORMAT_R8G8B8A8_UNORM),
                raw_radiance: (&raw_rad, DXGI_FORMAT_R16G16B16A16_FLOAT),
                raw_hit: Some((&raw_hit, DXGI_FORMAT_R32_FLOAT)),
                prev_linear_depth: &pool.linear_depth[0],
                curr_linear_depth: &pool.linear_depth[1],
                motion_vectors_3d: &pool.motion_vectors_3d,
                normals_rough: &pool.normals_rough,
                specular_albedo: &pool.specular_albedo,
                spec_signal_in: &pool.spec_signal_in,
            },
        );
        let scat_table = write_scatter_descriptors(
            &gpu.device,
            &heap,
            PREPARE_VIEWS as usize,
            &ScatterResources {
                spec_signal_out: &pool.spec_signal_out,
                gi_flags: (&gi_tex, DXGI_FORMAT_R8_UINT, 0),
                out_written: Some((&out_written, DXGI_FORMAT_R16G16B16A16_FLOAT)),
                out_history: Some((&out_history, DXGI_FORMAT_R16G16B16A16_FLOAT)),
                out_packed: Some((
                    &out_packed,
                    PackedUav::Float(DXGI_FORMAT_R16G16B16A16_FLOAT),
                )),
            },
        );

        let guide_pairs = [
            guide_srv_to_uav_pair(&pool.linear_depth[1]),
            guide_srv_to_uav_pair(&pool.motion_vectors_3d),
            guide_srv_to_uav_pair(&pool.normals_rough),
            guide_srv_to_uav_pair(&pool.specular_albedo),
            guide_srv_to_uav_pair(&pool.spec_signal_in),
        ];
        let to_uav: Vec<Texture> = guide_pairs.iter().map(|p| p[0]).collect();
        let to_srv: Vec<Texture> = guide_pairs.iter().map(|p| p[1]).collect();

        let prep_params = PrepareParams {
            render,
            mv_to_uv: compute_mv_to_uv([1.0, 1.0], render, render),
            proj,
            world_to_view,
            is_reset: false,
            has_raw_hit: true,
            gi_channel_y: false,
        };

        gpu.run(|_, list, list7| {
            record_textures7(list7, &to_uav);
            dispatch_prepare(list, &heap, prep_table, &pipelines.prepare, prep_params);
            record_textures7(list7, &to_srv);
            dispatch_scatter(
                list,
                &heap,
                scat_table,
                &pipelines.scatter,
                render,
                build_scatter_flags(
                    true,
                    true,
                    Some(PackedUav::Float(DXGI_FORMAT_R16G16B16A16_FLOAT)),
                    false,
                ),
            );
        });

        // 1. Verify signed view-space `linear_depth` (`pView.z = -d`).
        let depth_out_bytes = gpu.readback_tex2d(&pool.linear_depth[1], srv_state, 4);
        let depth_out: Vec<f32> = depth_out_bytes
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        assert!((depth_out[0] - (-4.0)).abs() < 1e-3, "got {}", depth_out[0]);
        assert!(
            (depth_out[1] - (-10.0)).abs() < 1e-3,
            "got {}",
            depth_out[1]
        );
        assert!(
            (depth_out[2] - (-20.0)).abs() < 1e-2,
            "got {}",
            depth_out[2]
        );
        assert!((depth_out[3] - (-8.0)).abs() < 1e-3, "got {}", depth_out[3]);

        // 2. Verify 3D `motion_vectors` (`.rg` = UV delta, `.b` = `prev_z - curr_z`, `.a` = 0).
        let mv_out = unpack_rgba16f(&gpu.readback_tex2d(&pool.motion_vectors_3d, srv_state, 8));
        // Pixel 1: mv = +1 px / 4 = +0.25 UV -> samples prev pixel (2, 0) where prev_z = -25.0; curr_z = -10.0 -> delta = -15.0.
        assert!(
            (mv_out[1][0] - 0.25).abs() < 1e-3 && mv_out[1][1].abs() < 1e-3,
            "{:?}",
            mv_out[1]
        );
        assert!(
            (mv_out[1][2] - (-15.0)).abs() < 2e-2,
            "depth delta {:?}",
            mv_out[1]
        );
        assert_eq!(mv_out[1][3], 0.0);
        // Pixel 3: OOB motion vector (+2.5 UV) -> depth delta = 0.0.
        assert!(
            (mv_out[3][0] - 2.5).abs() < 1e-2 && mv_out[3][2].abs() < 1e-4,
            "{:?}",
            mv_out[3]
        );

        // 3. Verify `EncodeOctahedronUNorm` + linear roughness in `R10G10B10A2_UNORM`.
        let nr_bytes = gpu.readback_tex2d(&pool.normals_rough, srv_state, 4);
        let nr_words: Vec<u32> = nr_bytes
            .chunks_exact(4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        let nr0 = unpack_r10g10b10a2_unorm(nr_words[0]);
        let exp_oct0 = cpu_encode_octahedron_unorm(n0);
        assert!(
            (nr0[0] - exp_oct0[0]).abs() < 3e-3 && (nr0[1] - exp_oct0[1]).abs() < 3e-3,
            "{nr0:?}"
        );
        assert!((nr0[2] - 0.25).abs() < 5e-3 && nr0[3] == 0.0, "{nr0:?}");

        let nr1 = unpack_r10g10b10a2_unorm(nr_words[1]);
        let exp_oct1 = cpu_encode_octahedron_unorm(n1);
        assert!(
            (nr1[0] - exp_oct1[0]).abs() < 4e-3 && (nr1[1] - exp_oct1[1]).abs() < 4e-3,
            "neg-Z octahedral mismatch: got {nr1:?}, expected {exp_oct1:?}"
        );
        assert!((nr1[2] - 0.80).abs() < 5e-3 && nr1[3] == 0.0, "{nr1:?}");

        // 4. Verify `specular_albedo` (`EnvBRDFApprox` > 1e-3 for glossy F0, clamped to 1e-3 for zero F0).
        let sa_out = unpack_rgba16f(&gpu.readback_tex2d(&pool.specular_albedo, srv_state, 8));
        assert!(
            sa_out[0][0] > 0.04 && sa_out[0][3] == 1.0,
            "{:?}",
            sa_out[0]
        );
        assert!(
            (sa_out[2][0] - 1e-3).abs() < 1e-4,
            "1e-3 floor: {:?}",
            sa_out[2]
        );

        // 5. Verify `spec_signal_in` (radiance, `gi_flags & 4 == 0` mask, `65504.0` miss & clamp).
        let sig_out = unpack_rgba16f(&gpu.readback_tex2d(&pool.spec_signal_in, srv_state, 8));
        assert_eq!(sig_out[0], [1.5, 2.5, 3.5, 12.5]);
        assert_eq!(sig_out[1], [4.0, 5.0, 6.0, 65504.0]); // -1 miss -> 65504
        assert_eq!(sig_out[2], [0.0, 0.0, 0.0, 65504.0]); // gi_flags == 0 -> 0 rgb + 65504
        assert_eq!(sig_out[6], [0.0, 0.0, 0.0, 65504.0]); // (gi_flags & 4) != 0 -> 0 rgb + 65504
        assert_eq!(sig_out[3][3], 65504.0); // 90000 -> clamped 65504

        // 6. Verify `DenoiseScatterOut` writes `float4(denoised.rgb, 1.0)` to all 3 UAVs where
        // `gi != 0 && (gi & 4) == 0` and leaves pixels (2, 0) and (2, 1) untouched!
        for out_tex in [&out_written, &out_history, &out_packed] {
            let scattered = unpack_rgba16f(&gpu.readback_tex2d(
                out_tex,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                8,
            ));
            assert_eq!(scattered[0], [10.0, 20.0, 30.0, 1.0]);
            assert_eq!(scattered[1], [11.0, 21.0, 31.0, 1.0]);
            assert_eq!(
                scattered[2],
                [7.0, 8.0, 9.0, 0.5],
                "sky pixel must stay untouched"
            );
            assert_eq!(
                scattered[6],
                [7.0, 8.0, 9.0, 0.5],
                "bit-2 excluded pixel must stay untouched"
            );
            assert_eq!(scattered[3], [13.0, 23.0, 33.0, 1.0]);
        }
    }

    #[test]
    fn gpu_denoise_prepare_half_res_2x2_nearest_depth_and_unbound_hit_sentinel() {
        let Some(mut gpu) = GpuHarness::new() else {
            eprintln!("skipping D3D12 hardware test: no hardware adapter");
            return;
        };
        let pipelines = Pipelines::new(&gpu.device).expect("compile PSOs");
        // Check the exact-half fast path and an odd width that must keep
        // the general sampling path. Both map the second column to x=2.
        for width in [4u32, 5] {
            check_prepare_footprint(&mut gpu, &pipelines, width);
        }
    }

    fn check_prepare_footprint(gpu: &mut GpuHarness, pipelines: &Pipelines, width: u32) {
        let render = [width, 4u32];
        let half = [2u32, 2u32];
        let count = width as usize * 4;

        let proj = crate::dlss::view_to_clip([0.1, 100.0], std::f32::consts::FRAC_PI_2, 1.0, true)
            .unwrap();
        let hw_depth_for = |d: f32| -> f32 { proj[3][2] / d - proj[2][2] };
        let identity = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];

        // Construct a depth discontinuity inside half-res quad (0, 0) [full-res (0..=1, 0..=1)]:
        // - Anchor (0, 0) for half-res texel (0, 0) is foreground at d = 2.0 (radiance RED = [10, 0, 0]).
        // - Anchor (2, 0) for half-res texel (1, 0) is background at d = 40.0 (radiance BLUE = [0, 0, 20]).
        // - Anchor (0, 2) for half-res texel (0, 1) is foreground at d = 2.0.
        // - Anchor (2, 2) for half-res texel (1, 1) is foreground at d = 2.0.
        // Now place full-res pixel (1, 1) on the BACKGROUND (`d = 39.5`)!
        // Its 2x2 half-res footprint around `uv = (1.5/4, 1.5/4) -> hpos = (0.25, 0.25)` is `{(0,0),(1,0),(0,1),(1,1)}`.
        // Nearest-depth pick at full-res pixel (1, 1) MUST reject foreground `(0, 0)` (`d = 2.0`)
        // and select background `(1, 0)` (`d = 40.0`, BLUE = `[0, 0, 20]`)!
        let mut depth_vals = vec![hw_depth_for(2.0); count];
        depth_vals[2] = hw_depth_for(40.0); // anchor (2, 0) -> half-res (1, 0)
        let background = width as usize + 1;
        depth_vals[background] = hw_depth_for(39.5); // pixel (1, 1) on background!
        let depth_bytes: Vec<u8> = depth_vals.iter().flat_map(|v| v.to_le_bytes()).collect();

        let half_rad = [
            [10.0f32, 0.0, 0.0, 1.0], // (0, 0): foreground RED
            [0.0f32, 0.0, 20.0, 1.0], // (1, 0): background BLUE
            [10.0f32, 0.0, 0.0, 1.0], // (0, 1): foreground RED
            [0.0f32, 8.0, 0.0, 1.0], // (1, 1): bottom-right GREEN
        ];

        let srv_state = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let hw_depth = gpu.upload_tex2d(
            render,
            DXGI_FORMAT_R32_FLOAT,
            4,
            false,
            srv_state,
            &depth_bytes,
        );
        let mv_tex = gpu.upload_tex2d(
            render,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            8,
            false,
            srv_state,
            &pack_rgba16f(&vec![[0.5, -0.5, 0.0, 0.0]; count]),
        );
        let gi_tex = gpu.upload_tex2d(render, DXGI_FORMAT_R8_UINT, 1, false, srv_state, &vec![1u8; count]);
        let oct = encode_oct24_bytes([0.0, 0.0, 1.0]);
        let rt1_bytes: Vec<u8> = (0..count)
            .flat_map(|_| [128u8, oct[0], oct[1], oct[2]])
            .collect();
        let rt2_bytes: Vec<u8> = (0..count).flat_map(|_| [128u8, 128, 128, 255]).collect();
        let gbuf_n = gpu.upload_tex2d(
            render,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            4,
            false,
            srv_state,
            &rt1_bytes,
        );
        let gbuf_s = gpu.upload_tex2d(
            render,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            4,
            false,
            srv_state,
            &rt2_bytes,
        );
        let raw_rad_half = gpu.upload_tex2d(
            half,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            8,
            false,
            srv_state,
            &pack_rgba16f(&half_rad),
        );

        let pool = GuidePool::new(&gpu.device, render, false).expect("GuidePool");
        let heap = create_shader_visible_heap(&gpu.device, PREPARE_VIEWS).expect("heap");
        let prep_table = write_prepare_descriptors(
            &gpu.device,
            &heap,
            0,
            &PrepareResources {
                hw_depth: (&hw_depth, DXGI_FORMAT_R32_FLOAT),
                motion_vectors: (&mv_tex, DXGI_FORMAT_R16G16B16A16_FLOAT),
                gi_flags: (&gi_tex, DXGI_FORMAT_R8_UINT, 0),
                gbuf_normals: (&gbuf_n, DXGI_FORMAT_R8G8B8A8_UNORM),
                gbuf_specular: (&gbuf_s, DXGI_FORMAT_R8G8B8A8_UNORM),
                raw_radiance: (&raw_rad_half, DXGI_FORMAT_R16G16B16A16_FLOAT),
                raw_hit: None, // unbound hit -> must produce 65504.0!
                prev_linear_depth: &pool.linear_depth[0],
                curr_linear_depth: &pool.linear_depth[1],
                motion_vectors_3d: &pool.motion_vectors_3d,
                normals_rough: &pool.normals_rough,
                specular_albedo: &pool.specular_albedo,
                spec_signal_in: &pool.spec_signal_in,
            },
        );

        let guide_pairs = [
            guide_srv_to_uav_pair(&pool.linear_depth[1]),
            guide_srv_to_uav_pair(&pool.motion_vectors_3d),
            guide_srv_to_uav_pair(&pool.normals_rough),
            guide_srv_to_uav_pair(&pool.specular_albedo),
            guide_srv_to_uav_pair(&pool.spec_signal_in),
        ];
        let to_uav: Vec<Texture> = guide_pairs.iter().map(|p| p[0]).collect();
        let to_srv: Vec<Texture> = guide_pairs.iter().map(|p| p[1]).collect();

        // Also set `is_reset = true` -> verify `.b` depth delta is forced to 0.0 on reset!
        let prep_params = PrepareParams {
            render,
            mv_to_uv: [0.25, 0.25],
            proj,
            world_to_view: identity,
            is_reset: true,
            has_raw_hit: false,
            gi_channel_y: false,
        };

        gpu.run(|_, list, list7| {
            record_textures7(list7, &to_uav);
            dispatch_prepare(list, &heap, prep_table, &pipelines.prepare, prep_params);
            record_textures7(list7, &to_srv);
        });

        let sig_out = unpack_rgba16f(&gpu.readback_tex2d(&pool.spec_signal_in, srv_state, 8));
        // Foreground pixel (0, 0) (`d = 2.0`) picks RED `[10, 0, 0]` + unbound sentinel `65504.0`.
        assert_eq!(sig_out[0], [10.0, 0.0, 0.0, 65504.0]);
        // Background pixel (1, 1) (`d = 39.5`) picks nearest-depth background neighbor `(1, 0)` BLUE `[0, 0, 20]` + `65504.0`!
        assert_eq!(sig_out[background], [0.0, 0.0, 20.0, 65504.0]);
        assert_eq!(sig_out[count - 1], [0.0, 8.0, 0.0, 65504.0]);

        let mv_out = unpack_rgba16f(&gpu.readback_tex2d(&pool.motion_vectors_3d, srv_state, 8));
        assert_eq!(
            mv_out[background][2],
            0.0,
            "reset frame must zero .b depth delta"
        );
    }
}
