//! A stand-in for the indirect light the title traces rays for.
//!
//! With the ray-tracing structure builder off (`crate::pipeline::builder_whole`)
//! the title's rays find nothing. Its program that resolves the diffuse light
//! of its screen probes (`CS_ScreenProbes_TemporalResolve_*`) then leaves the
//! sky's light outdoors, nothing indoors (walls are black where no lamp or
//! sun reaches) and, in blocks of the picture's tiles, what the probes'
//! memory held. Right after that program the light is raised to an estimate
//! and bounded by a multiple of it.
//!
//! That a stand-in can be put there, and in which of the program's images,
//! is beloooo's find (VIctory-Belobug-AMD, 06031237, 4f45ab88, cd9f78ce,
//! GPL-3.0-or-later), which puts a constant there, shaded in creases from the
//! scene's depth. The estimate here is worked out from the frame instead, so
//! it follows the hour, the room and its lamps by itself: the light the
//! visible surfaces send out (the title keeps it for its own screen traces:
//! `CS_CacheScreenSpaceRadiance`, the frame before) is averaged in 64x36
//! cells, and every point gets the mean of the cells weighted by the share of
//! its surroundings they cover, as a directional value (first-order harmonics
//! at 160x90 points, taken between them by depth).
//!
//! What it assumes: what is not on screen sends out what is (with a slow
//! mean of the last seconds, so that turning into a dark corner is not black
//! at once). No occlusion but the creases'.
//!
//! `VICTORY_AMBIENT`:
//! - unset or `0`/`off`: the title's own output.
//! - a number: that share of the estimate (1: all of it).
//! - `constant:<level>`: the constant, as beloooo's fork has it.
//!
//! `VICTORY_AMBIENT_SHADE=<strength>,<radius in metres>` sets the creases.
//!
//! The air of a room is lit by the same probes: without rays they hold the
//! sky's light indoors too, a brown veil at sunset. `VICTORY_AMBIENT_AIR`
//! bounds what the air scatters by a multiple of the light around.
//!
//! `VICTORY_AMBIENT_TILED=0`: the mean of the cells on one thread and every
//! point reading every cell, as before the passes shared what they read
//! (ported from crossducking/RAZDA4A-XEN 7c3d44e234, GPL-3.0).

use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

use crate::host::{HostList, host};

/// Programs of the title the stand-in follows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Role {
    /// Resolves the diffuse light.
    Resolve,
    /// Keeps the light visible surfaces send out.
    Radiance,
    /// Adds the lamps' light to what the air scatters (the last program
    /// that writes that volume before it is summed up along the view).
    Air,
}

/// The program's part in this, by its name in the container.
pub(crate) fn role(container: &[u8]) -> Option<Role> {
    let has = |name: &[u8]| container.windows(name.len()).any(|w| w == name);
    if has(b"CS_ScreenProbes_TemporalResolve") {
        Some(Role::Resolve)
    } else if has(b"CS_CacheScreenSpaceRadiance") {
        Some(Role::Radiance)
    } else if has(b"CS_AccumulateLocalLightInscatteringVolume") {
        Some(Role::Air)
    } else {
        None
    }
}

/// Where the resolve writes the diffuse light (R9G9B9E5 as 32-bit integers)
/// and reads the scene's depth, and where the other writes the light of
/// visible surfaces: root parameter and place in its table, in dwords.
pub(crate) const LIGHT: (u8, u32) = (1, 176);
pub(crate) const DEPTH: (u8, u32) = (0, 464);
/// The view at the resolve that shows the depth plane of the title's
/// depth-stencil texture (R32G8X24_TYPELESS): a view of format 21,
/// R32_FLOAT_X8X24_TYPELESS, plane 0. [`DEPTH`] views the same texture's
/// stencil plane (format 22, X32_TYPELESS_G8X24_UINT, plane 1): found by the
/// reference preview 092d4cd4's resource trace and seen in run
/// 2026-11-30 13:31 (`VICTORY_RR_TRACE`).
pub(crate) const DEPTH_PLANE: (u8, u32) = (0, 688);

/// Whether a shader-resource view of this DXGI format reads a depth plane
/// (as a float): R32_FLOAT_X8X24_TYPELESS, R32_FLOAT, R24_UNORM_X8_TYPELESS,
/// R16_UNORM.
pub(crate) fn reads_depth(format: u32) -> bool {
    matches!(format, 21 | 41 | 46 | 56)
}

/// Whether a resource of this DXGI format holds depth (a typeless family a
/// depth-stencil view and a depth-plane read share, or a depth format):
/// R32G8X24, R32, R24G8, R16 typeless; D32_FLOAT_S8X24_UINT, D32_FLOAT,
/// D24_UNORM_S8_UINT, D16_UNORM.
pub(crate) fn holds_depth(format: u32) -> bool {
    matches!(format, 19 | 39 | 44 | 53 | 20 | 40 | 45 | 55)
}

/// Whether a shader-resource view description (`View::Shader`'s words:
/// format, dimension, component mapping, padding, then the 2D texture's most
/// detailed mip, mip count, plane) reads the top mip of a 2D depth plane.
pub(crate) fn depth_plane_view(desc: &[u32; 10]) -> bool {
    const TEXTURE_2D: u32 = 4;
    reads_depth(desc[0]) && desc[1] == TEXTURE_2D && desc[4] == 0 && desc[5] >= 1
}

/// `VICTORY_AMBIENT_DEPTH_PLANE=1` (off by default; A/B-able in diagnostics
/// builds): the stand-in reads the title's depth through the view of its
/// depth plane ([`DEPTH_PLANE`]) instead of [`DEPTH`], which shows the
/// stencil plane. Off until a run has shown the light it gives: the
/// stand-in's settings were tuned with [`DEPTH`].
pub(crate) fn depth_plane() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_AMBIENT_DEPTH_PLANE") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_AMBIENT_DEPTH_PLANE").is_some_and(|v| v == "1"))
}
pub(crate) const RADIANCE: (u8, u32) = (1, 16);
/// Where the light the air scatters is.
pub(crate) const AIR: (u8, u32) = (1, 32);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Set {
    Off,
    Estimate(f32),
    Constant(f32),
}

fn parse(set: &str) -> Set {
    let set = set.trim();
    let number = |t: &str| t.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0);
    match set.strip_prefix("constant:") {
        Some(level) => number(level).map_or(Set::Off, Set::Constant),
        None => number(set).map_or(Set::Off, Set::Estimate),
    }
}

fn set() -> Set {
    static SET: OnceLock<Set> = OnceLock::new();
    *SET.get_or_init(|| parse(&std::env::var("VICTORY_AMBIENT").unwrap_or_default()))
}

/// After a dispatch of the program in `role`: whether the stand-in is on
/// (set, and the title's rays find nothing: the structure builder is not
/// whole). With the builder whole it steps aside and the title's own traced
/// light is kept (`VICTORY_AMBIENT_WITH_RAYS=1`: kept on, for comparison).
/// Logs when it turns on or steps aside, and how often the title resolved
/// its indirect light while the builder was eligible to record stages.
pub(crate) fn on(role: Role) -> bool {
    use std::sync::atomic::{AtomicU8, AtomicU32, Ordering::Relaxed};
    let rays = crate::pipeline::builder_whole();
    if role == Role::Resolve {
        traced(rays);
    }
    if set() == Set::Off {
        return false;
    }
    let on = !rays || with_rays();
    // 0: not said yet, 1: on, 2: aside.
    static WAS: AtomicU8 = AtomicU8::new(0);
    static SAID: AtomicU32 = AtomicU32::new(0);
    let now = if on { 1 } else { 2 };
    if WAS.swap(now, Relaxed) != now && SAID.fetch_add(1, Relaxed) < 20 {
        if !on {
            tracing::info!("the stand-in for indirect light steps aside while the translated builder is eligible");
        } else if rays {
            tracing::info!("the stand-in for the indirect light stays on with the title's rays (VICTORY_AMBIENT_WITH_RAYS=1)");
        } else {
            tracing::info!(
                asked = crate::pipeline::builder_asked(),
                "the stand-in for the indirect light is on: the title's rays have no structures (the ray-tracing structure builder is off, or waits for its programs)"
            );
        }
    }
    on
}

/// Whether the stand-in is on, as [`on`] says, without its log lines.
fn active() -> bool {
    set() != Set::Off && (!crate::pipeline::builder_whole() || with_rays())
}

/// `VICTORY_AMBIENT_WITH_RAYS=1`: the stand-in stays on while the builder
/// runs (an A/B of the title's traced light against the estimate).
fn with_rays() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_AMBIENT_WITH_RAYS").is_some_and(|v| v == "1"))
}

/// CPU recordings of the title resolve while builder dispatches were
/// eligible. This measures neither GPU completion nor the validity of the
/// structures the title dereferenced.
fn traced(rays: bool) {
    struct Count {
        with: u64,
        without: u64,
        since: u64,
        first: bool,
    }
    static COUNT: Mutex<Count> = Mutex::new(Count { with: 0, without: 0, since: 0, first: true });
    let mut c = COUNT.lock().unwrap_or_else(|e| e.into_inner());
    if rays {
        c.with += 1;
    } else {
        c.without += 1;
    }
    if rays && std::mem::take(&mut c.first) {
        tracing::info!("first title indirect-light resolve recorded while the translated builder was eligible");
    }
    let now = crate::host::now_ms();
    if c.since == 0 {
        c.since = now;
    } else if now.saturating_sub(c.since) >= 10_000 {
        let stand_in = active();
        tracing::info!(
            builder_eligible = c.with,
            builder_ineligible = c.without,
            stand_in,
            "title indirect-light resolves recorded in the last 10 s"
        );
        (c.with, c.without, c.since) = (0, 0, now);
    }
}

/// The most the air scatters, as a multiple of the light around
/// (`VICTORY_AMBIENT_AIR=<multiple>`; unset or 0: what the title has).
fn air() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("VICTORY_AMBIENT_AIR").unwrap_or_default();
        set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(0.0)
    })
}

/// How the slow mean of the light around follows the frames
/// (`VICTORY_AMBIENT_SETTLE=<time constant in ms>[,<jump factor>[,<fresh
/// seconds>]]`; unset: 250,3; 0: 0.04 of the way a frame, as before, which is 25
/// frames: 0.8 s at the console's 30 frames a second, 2-4 s at 7-13). Set,
/// it is the same share of the way a second whatever the frame rate, and a
/// change by more than the jump factor (default 3; 0: none) is taken at
/// once. Fresh seconds (default 0: none): for that long after such a jump
/// the light the title's own resolve left is bounded by the estimate, not
/// four times it, rising back to four times by the end.
#[derive(Clone, Copy)]
struct Settle {
    ms: f32,
    jump: f32,
    fresh: f32,
}

fn settle() -> Option<Settle> {
    static SET: OnceLock<Option<Settle>> = OnceLock::new();
    *SET.get_or_init(|| {
        // Default on (250 ms, jump factor 3: reports/LIGHT-POPIN.md); `0`
        // gives the old 0.04 of the way a frame.
        let set = std::env::var("VICTORY_AMBIENT_SETTLE").unwrap_or_else(|_| "250,3".to_owned());
        let mut parts = set.split(',').map(|p| p.trim().parse::<f32>().ok());
        let ms = parts.next().flatten().filter(|v| v.is_finite() && *v > 0.0)?;
        let jump = parts.next().flatten().filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(3.0);
        let fresh = parts.next().flatten().filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(0.0);
        tracing::info!(
            ms,
            jump,
            fresh,
            "the stand-in's mean of the light around settles by the clock (VICTORY_AMBIENT_SETTLE)"
        );
        Some(Settle { ms, jump, fresh })
    })
}

/// The share of the way the slow mean goes at this frame's keeping
/// ([`Role::Radiance`]; the other passes do not read it).
fn follow(role: Role) -> f32 {
    match settle() {
        Some(settle) if role == Role::Radiance => 1.0 - (-frame_ms(role) / settle.ms).exp(),
        _ => 0.04,
    }
}

/// Milliseconds since the last keeping ([`Role::Radiance`], once a frame);
/// the first, and after a pause of over a second, as a frame of 30. Other
/// roles: the last answer.
fn frame_ms(role: Role) -> f32 {
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
    static LAST: AtomicU64 = AtomicU64::new(0);
    static DT: AtomicU32 = AtomicU32::new(0x4204_0000); // 33.0
    if role != Role::Radiance {
        return f32::from_bits(DT.load(Relaxed));
    }
    // (Asked twice in a keeping: the words and the share.)
    static ASKED: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    if ASKED.swap(now, Relaxed) == now {
        return f32::from_bits(DT.load(Relaxed));
    }
    let last = LAST.swap(now, Relaxed);
    let dt = match now.saturating_sub(last) {
        0 => 1.0,
        dt if last == 0 || dt > 1000 => 33.0,
        dt => dt as f32,
    };
    DT.store(dt.to_bits(), Relaxed);
    dt
}

/// Strength and radius of the creases' shade.
fn shade() -> [f32; 2] {
    static SET: OnceLock<[f32; 2]> = OnceLock::new();
    *SET.get_or_init(|| {
        let mut shade = [1.0, 0.6];
        let set = std::env::var("VICTORY_AMBIENT_SHADE").unwrap_or_default();
        for (to, v) in shade.iter_mut().zip(set.split(',')) {
            if let Ok(v) = v.trim().parse() {
                *to = v;
            }
        }
        shade
    })
}

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=15, b0), DescriptorTable(SRV(t0)), DescriptorTable(UAV(u0)), UAV(u1), UAV(u2), UAV(u3)"
#define CX 64
#define CY 36
#define CELLS (CX * CY)
#define PX 160
#define PY 90
cbuffer Set : register(b0) {
    float level; float constant; float strength; float radius;
    float near; float tan_y; uint width; uint height;
    float follow; float most; float air; uint probe;
    float jump; float fresh; float dt;
};
Texture2D<float> depth : register(t0);
// Cells: the light they send out (then, at CELLS, the slow mean), from
// CELLS + 1 on where they are.
RWStructuredBuffer<float4> cells : register(u1);
// Three a point: red, green and blue, each a mean and a direction.
RWStructuredBuffer<float4> points : register(u2);
// For the light probe (`crate::lightprobe`): sampled pixels, and the sums of
// what the title's resolve left, what was found and what was written.
RWByteAddressBuffer stats : register(u3);
static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);

// The point seen at a texel, in metres from the eye (x right, y up, z away).
float3 seen(int2 p, float2 size) {
    float d = depth.Load(int3(clamp(p, int2(0, 0), int2(size) - 1), 0));
    float z = min(near / max(d, 1e-7), 1000.0);
    float2 ndc = (float2(p) + 0.5) / size * 2.0 - 1.0;
    return float3(ndc.x * tan_y * size.x / size.y * z, -ndc.y * tan_y * z, z);
}

#ifdef KEEP
RWTexture2D<float3> radiance : register(u0);
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void keep(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    radiance.GetDimensions(w, h);
    float3 sum = 0;
    for (uint y = 0; y < 5; y++) for (uint x = 0; x < 5; x++) {
        uint2 p = uint2((float2(at.xy) + (float2(x, y) + 0.5) / 5.0) * float2(w, h) / float2(CX, CY));
        float3 c = max(radiance[p], 0.0);
        c = any(isnan(c)) || any(isinf(c)) ? 0.0 : c;
        // Lamps and glints count, but not for everything.
        sum += c / max(1.0, dot(c, LUMA) / 20.0);
    }
    cells[at.y * CX + at.x] = float4(sum / 25.0, 1.0);
}
// The slow mean, given the sum of the cells' light.
void keep_mean(float3 sum) {
    float4 was = cells[CELLS];
    float3 now = sum / CELLS;
    // (`jump` > 0: a change of more than that factor either way is
    // followed at once, as a new room is.)
    float a = max(dot(now, LUMA), 1e-5), b = max(dot(was.rgb, LUMA), 1e-5);
    bool jumped = jump > 0.0 && max(a / b, b / a) > jump;
    // Its fourth part: seconds since the light around last jumped (from
    // 0.001; 0: nothing kept yet).
    float age = was.a > 0.0 && !jumped ? was.a + dt : 0.001;
    cells[CELLS] = float4(was.a > 0.0 ? lerp(was.rgb, now, jumped ? 1.0 : follow) : now, age);
}
// On one thread (`VICTORY_AMBIENT_TILED=0`).
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void mean() {
    float3 sum = 0;
    for (uint i = 0; i < CELLS; i++) sum += cells[i].rgb;
    keep_mean(sum);
}
// On the 64 threads of one group: each sums every 64th cell, then the sums
// are added in halves. Only the order of the additions differs.
groupshared float3 part_sums[64];
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void mean_tiled(uint gi : SV_GroupIndex) {
    float3 sum = 0;
    for (uint i = gi; i < CELLS; i += 64) sum += cells[i].rgb;
    part_sums[gi] = sum;
    GroupMemoryBarrierWithGroupSync();
    for (uint s = 32; s > 0; s >>= 1) {
        if (gi < s) part_sums[gi] += part_sums[gi + s];
        GroupMemoryBarrierWithGroupSync();
    }
    if (gi == 0) keep_mean(part_sums[0]);
}
#endif

#ifdef PLACE
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void place(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at.xy) + 0.5) * size / float2(CX, CY)), size);
    cells[CELLS + 1 + at.y * CX + at.x] = float4(p, p.z * p.z);
}
#endif

#ifdef GATHER
// What a point has gathered of the cells so far.
struct Gathered {
    float whole;
    float3 toward, light, red, green, blue;
};
// A cell's share: `c` where it is (and its weight), `L` its light.
void take(inout Gathered g, float3 p, float r2, float4 c, float3 L) {
    float3 d = c.xyz - p;
    float dd = dot(d, d);
    float w = c.w / (dd + r2);
    float3 dir = d / sqrt(dd + 0.25 * r2);
    g.whole += w;
    g.toward += w * dir;
    g.light += w * L;
    g.red += w * L.r * dir;
    g.green += w * L.g * dir;
    g.blue += w * L.b * dir;
}
void put(uint2 at, Gathered g) {
    float whole = max(g.whole, 1e-6);
    float3 light = g.light / whole;
    float3 toward = g.toward / whole;
    uint at0 = (at.y * PX + at.x) * 3;
    points[at0] = float4(g.red / whole - light.r * toward, light.r);
    points[at0 + 1] = float4(g.green / whole - light.g * toward, light.g);
    points[at0 + 2] = float4(g.blue / whole - light.b * toward, light.b);
}
float3 point_seen(uint2 at) {
    float2 size = float2(width, height);
    return seen(int2((float2(at) + 0.5) * size / float2(PX, PY)), size);
}
// Every point reads every cell (`VICTORY_AMBIENT_TILED=0`).
[RootSignature(RS)]
[numthreads(8, 2, 1)]
void gather(uint3 at : SV_DispatchThreadID) {
    float3 p = point_seen(at.xy);
    float r2 = 0.25 + 0.0025 * p.z * p.z;
    Gathered g = (Gathered)0;
    for (uint i = 0; i < CELLS; i++) take(g, p, r2, cells[CELLS + 1 + i], cells[i].rgb);
    put(at.xy, g);
}
// Groups of 16x8 points read the cells 128 at a time into the group's
// memory: each cell once a group instead of once a point. The cells are
// taken in the same order, each one's share as above, so the sums are the
// same. (CELLS is 18 tiles of 128. The last row of groups reaches 6 points
// past PY; those only help with the reading.)
#define TILE 128
groupshared float4 tile_at[TILE];
groupshared float3 tile_light[TILE];
[RootSignature(RS)]
[numthreads(16, 8, 1)]
void gather_tiled(uint3 at : SV_DispatchThreadID, uint gi : SV_GroupIndex) {
    bool inside = at.x < PX && at.y < PY;
    float3 p = inside ? point_seen(at.xy) : float3(0, 0, 1);
    float r2 = 0.25 + 0.0025 * p.z * p.z;
    Gathered g = (Gathered)0;
    for (uint base = 0; base < CELLS; base += TILE) {
        tile_at[gi] = cells[CELLS + 1 + base + gi];
        tile_light[gi] = cells[base + gi].rgb;
        GroupMemoryBarrierWithGroupSync();
        if (inside) {
            for (uint j = 0; j < TILE; j++) take(g, p, r2, tile_at[j], tile_light[j]);
        }
        GroupMemoryBarrierWithGroupSync();
    }
    if (inside) put(at.xy, g);
}
#endif

#ifdef AIR
RWTexture3D<float3> scattered : register(u0);
// No more than a multiple of the light around: of the room as the last
// seconds showed it, and of the surface seen in this direction (towards a
// window the air outside may be as bright as the sky is).
[RootSignature(RS)]
[numthreads(8, 8, 2)]
void clear_air(uint3 at : SV_DispatchThreadID) {
    uint w, h, d;
    scattered.GetDimensions(w, h, d);
    if (at.x >= w || at.y >= h || at.z >= d) return;
    uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
    uint at0 = (q.y * PX + q.x) * 3;
    float3 seen_there = float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
    float far = float(at.z) / float(d);
    float cap = air * lerp(dot(cells[CELLS].rgb, LUMA), dot(seen_there, LUMA), far);
    float3 c = scattered[at];
    float has = dot(c, LUMA);
    if (has > cap) scattered[at] = c * (cap / has);
}
#endif

#ifdef RAISE
RWTexture2D<uint> light : register(u0);
float3 unpack(uint v) {
    return float3(v & 511, (v >> 9) & 511, (v >> 18) & 511) * exp2(float(v >> 27) - 24.0);
}
uint pack(float3 c) {
    c = clamp(c, 0.0, 65408.0);
    float top = max(c.r, max(c.g, c.b));
    int e = clamp(int(floor(log2(max(top, 1e-9)))) + 16, 0, 31);
    float scale = exp2(float(24 - e));
    if (top * scale >= 511.5) { e = min(e + 1, 31); scale = exp2(float(24 - e)); }
    uint3 m = min(uint3(c * scale + 0.5), 511u);
    return m.r | (m.g << 9) | (m.b << 18) | (uint(e) << 27);
}
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void raise(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    if (at.x >= width || at.y >= height) return;
    int2 p = int2(at.xy);
    float3 c = seen(p, size);
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    // How open it is (as in beloooo's cd9f78ce).
    float open = 1.0;
    float px = min(radius * size.y / (2.0 * tan_y * c.z), 128.0);
    float noise = frac(52.9829189 * frac(dot(float2(p), float2(0.06711056, 0.00583715))));
    if (strength > 0.0 && px >= 1.5 && c.z < 400.0) {
        float sum = 0.0;
        const int N = 12;
        for (int i = 0; i < N; i++) {
            float a = i * 2.399963 + noise * 6.2831853;
            float2 o = float2(cos(a), sin(a)) * (sqrt((i + 0.5) / N) * px);
            float3 v = seen(p + int2(round(o)), size) - c;
            float vv = dot(v, v);
            float over = dot(v, n) - 0.004 * c.z - 0.005;
            sum += max(over, 0.0) / sqrt(vv + 1e-6) * saturate(1.0 - vv / (radius * radius));
        }
        open = saturate(1.0 - strength * 2.0 * sum / N);
    }
    float3 found;
    if (constant > 0.0) {
        found = float3(1.0, 0.98, 0.94) * constant * open;
        light[p] = pack(found);
        return;
    }
    // Between the four points around, those at its own depth first; which
    // four is dithered a little.
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5 + (noise - 0.5) * 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float w = (b.x * b.y + 1e-3) / (0.02 + abs(z - c.z) / c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += w * points[at0];
        sg += w * points[at0 + 1];
        sb += w * points[at0 + 2];
        sum += w;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
    found = all + 1.2 * float3(dot(sr.xyz, n), dot(sg.xyz, n), dot(sb.xyz, n)) / sum;
    found = clamp(found, 0.2 * all, 2.5 * all);
    found = lerp(found, cells[CELLS].rgb, 0.2) * level * open;
    float3 was = unpack(light[p]);
    // Filter magenta garbage probes left by uninitialized/corrupted memory on AMD.
    if (was.g < 0.5 * min(was.r, was.b) && max(was.r, was.b) > 0.02) was = 0.0;
    float left = dot(was, LUMA);
    // What the program left counts as far as it can be true: the sky's light
    // outdoors, not the blocks of other memory.
    // For `fresh` seconds after the light around jumped (a new room) the
    // title's leftover counts for no more than the estimate, then up to
    // `most` times it again: its history holds the place before.
    float bound = fresh > 0.0 ? lerp(1.0, most, saturate(cells[CELLS].a / fresh)) : most;
    float top = max(dot(found, LUMA) * bound, 1e-6);
    float has = dot(was, LUMA);
    was *= min(1.0, top / max(has, 1e-6));
    float3 written = max(was, found);
    light[p] = pack(written);
    if (probe != 0 && (at.x & 15) == 0 && (at.y & 15) == 0) {
        uint ignored;
        stats.InterlockedAdd(0, 1, ignored);
        stats.InterlockedAdd(4, uint(min(left, 1000.0) * 256.0), ignored);
        stats.InterlockedAdd(8, uint(min(dot(found, LUMA), 1000.0) * 256.0), ignored);
        stats.InterlockedAdd(12, uint(min(dot(written, LUMA), 1000.0) * 256.0), ignored);
    }
}
#endif
"#;

/// Bytes of the cells' buffer and of the points'.
const CELLS: u64 = 64 * 36;
const CELL_BYTES: u64 = (2 * CELLS + 1) * 16;
const POINT_BYTES: u64 = 160 * 90 * 48;
/// Where the slow mean is among the cells (float4s).
pub(crate) const CELLS_AT: u32 = CELLS as u32;

struct Pass {
    root: ID3D12RootSignature,
    keep: ID3D12PipelineState,
    mean: ID3D12PipelineState,
    mean_tiled: ID3D12PipelineState,
    place: ID3D12PipelineState,
    gather: ID3D12PipelineState,
    gather_tiled: ID3D12PipelineState,
    raise: ID3D12PipelineState,
    air: ID3D12PipelineState,
    cells: ID3D12Resource,
    points: ID3D12Resource,
    stats: ID3D12Resource,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

/// The passes of ours [`make`] compiles, as it compiles them (`crate::own`).
pub(crate) fn own_passes() -> Vec<crate::own::Pass> {
    [
        ("KEEP", "keep"),
        ("KEEP", "mean"),
        ("KEEP", "mean_tiled"),
        ("PLACE", "place"),
        ("GATHER", "gather"),
        ("GATHER", "gather_tiled"),
        ("RAISE", "raise"),
        ("AIR", "clear_air"),
    ]
        .into_iter()
        .map(|(part, entry)| (format!("#define {part}\n{SOURCE}"), entry, "cs_5_1"))
        .collect()
}

fn make(device: &ID3D12Device, buffer: impl Fn(u64) -> Option<ID3D12Resource>) -> windows::core::Result<Pass> {
    let mut root: Option<ID3D12RootSignature> = None;
    let mut pipeline = |part: &str, entry| -> windows::core::Result<ID3D12PipelineState> {
        let code = crate::host::compile(&format!("#define {part}\n{SOURCE}"), entry, s!("cs_5_1"))?;
        // SAFETY: the root signature is inside the shader; plain creations.
        unsafe {
            if root.is_none() {
                root = Some(device.CreateRootSignature(0, &code)?);
            }
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            device.CreateComputePipelineState(&desc)
        }
    };
    let keep = pipeline("KEEP", s!("keep"))?;
    let mean = pipeline("KEEP", s!("mean"))?;
    let mean_tiled = pipeline("KEEP", s!("mean_tiled"))?;
    let place = pipeline("PLACE", s!("place"))?;
    let gather = pipeline("GATHER", s!("gather"))?;
    let gather_tiled = pipeline("GATHER", s!("gather_tiled"))?;
    let raise = pipeline("RAISE", s!("raise"))?;
    let air = pipeline("AIR", s!("clear_air"))?;
    let made = |bytes| buffer(bytes).ok_or_else(windows::core::Error::empty);
    Ok(Pass {
        root: root.ok_or_else(windows::core::Error::empty)?,
        keep,
        mean,
        mean_tiled,
        place,
        gather,
        gather_tiled,
        raise,
        air,
        cells: made(CELL_BYTES)?,
        points: made(POINT_BYTES)?,
        stats: made(256)?,
    })
}

fn pass() -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let host = host()?;
        make(&host.device, |bytes| host.uav_buffer(bytes))
            .inspect_err(|e| tracing::warn!(error = %e, "no stand-in for the indirect light"))
            .ok()
    })
    .as_ref()
}

/// The probe's sums and the cells (with the slow mean), once the passes are
/// made and the stand-in is on.
pub(crate) fn probe_buffers() -> Option<(ID3D12Resource, ID3D12Resource)> {
    if !active() {
        return None;
    }
    pass().map(|p| (p.stats.clone(), p.cells.clone()))
}

/// Whether the mean and the gathering run on groups that share what they
/// read (on unless `VICTORY_AMBIENT_TILED=0`, or its phase of `VICTORY_AB`):
/// the mean on 64 threads instead of one, the gathering on groups of 16x8
/// points that read the cells 128 at a time into the group's memory. The
/// same results but for the order of the mean's additions.
fn tiled() -> bool {
    crate::toggled!("VICTORY_AMBIENT_TILED")
}

fn uav_barrier(list: &ID3D12GraphicsCommandList) {
    let barrier = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
    // SAFETY: an open list; the barrier names no resource.
    unsafe { list.ResourceBarrier(&[barrier]) };
}

/// Whether the light of a frame has been kept: the estimate has something
/// to begin with.
static KEPT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What the passes read and write, as views in the heap the list has set.
pub(crate) struct Views {
    /// The image the title's program just wrote.
    pub(crate) image: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// The scene's depth, for [`Role::Resolve`].
    pub(crate) depth: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// The size of the image, and how many slices it has.
    pub(crate) size: [u32; 2],
    pub(crate) slices: u32,
}

/// After the title's program of that role, in `list` with the program's view
/// heap set. Replaces the list's compute root signature and pipeline; false
/// if it recorded nothing.
pub(crate) fn after(list: &HostList, role: Role, views: &Views) -> bool {
    use std::sync::atomic::Ordering;
    let Some(pass) = pass() else {
        return false;
    };
    let (level, constant) = match set() {
        Set::Off => return false,
        Set::Estimate(level) => (level, 0.0f32),
        Set::Constant(level) => (0.0, level),
    };
    if role != Role::Radiance && constant == 0.0 && !KEPT.load(Ordering::Relaxed) {
        return false;
    }
    if role == Role::Air && (constant > 0.0 || air() == 0.0) {
        return false;
    }
    static SAID: Mutex<u32> = Mutex::new(0);
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if *said < 4 {
            *said += 1;
            tracing::info!(?role, size = ?views.size, level, constant, "a stand-in for the indirect light");
        }
    }
    list.keep(&pass.cells);
    list.keep(&pass.points);
    list.keep(&pass.stats);
    let [strength, radius] = shade();
    let floats = [level, constant, strength, radius, 0.1, 0.45];
    let mut words = [0u32; 15];
    for (to, v) in words.iter_mut().zip(floats) {
        *to = v.to_bits();
    }
    words[6] = views.size[0];
    words[7] = views.size[1];
    words[8] = follow(role).to_bits();
    words[9] = 4.0f32.to_bits();
    words[10] = air().to_bits();
    words[11] = u32::from(crate::lightprobe::on());
    words[12] = settle().map_or(0.0, |s| s.jump).to_bits();
    words[13] = settle().map_or(0.0, |s| s.fresh).to_bits();
    words[14] = (frame_ms(role) / 1000.0).to_bits();
    let tiled = tiled();
    let l = &list.list;
    // SAFETY: an open list with the heap of the views set; the title's
    // program has just used both views, so their textures are in the states
    // these views need; buffers the list keeps.
    unsafe {
        uav_barrier(l);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, 15, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, views.depth);
        l.SetComputeRootDescriptorTable(2, views.image);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(5, pass.stats.GetGPUVirtualAddress());
        let run = |pso: &ID3D12PipelineState, x, y, z| {
            l.SetPipelineState(pso);
            l.Dispatch(x, y, z);
            uav_barrier(l);
        };
        match role {
            Role::Radiance => {
                run(&pass.keep, 8, 9, 1);
                run(if tiled { &pass.mean_tiled } else { &pass.mean }, 1, 1, 1);
                KEPT.store(true, Ordering::Relaxed);
            }
            Role::Air => run(&pass.air, views.size[0].div_ceil(8), views.size[1].div_ceil(8), views.slices.div_ceil(2)),
            Role::Resolve => {
                if constant == 0.0 {
                    run(&pass.place, 8, 9, 1);
                    if tiled {
                        run(&pass.gather_tiled, 10, 12, 1);
                    } else {
                        run(&pass.gather, 20, 45, 1);
                    }
                }
                run(&pass.raise, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {

    #[test]
    fn the_resolve_depth_is_the_view_of_the_depth_plane() {
        // As run 2026-11-30 13:31 traced them (VICTORY_RR_TRACE) on the
        // title's R32G8X24_TYPELESS texture.
        let stencil = [22, 4, 5768, 0, 0, 1, 1, 0, 0, 0];
        let depth = [21, 4, 5768, 0, 0, 1, 0, 0, 0, 0];
        assert!(!depth_plane_view(&stencil));
        assert!(depth_plane_view(&depth));
        // Not the top mip, or not a 2D view.
        assert!(!depth_plane_view(&[21, 4, 5768, 0, 1, 1, 0, 0, 0, 0]));
        assert!(!depth_plane_view(&[21, 3, 5768, 0, 0, 1, 0, 0, 0, 0]));
        assert!(holds_depth(19) && holds_depth(40) && !holds_depth(28));
    }
    use super::*;

    #[test]
    fn settings() {
        assert_eq!(parse(""), Set::Off);
        assert_eq!(parse("off"), Set::Off);
        assert_eq!(parse("0"), Set::Off);
        assert_eq!(parse("0.8"), Set::Estimate(0.8));
        assert_eq!(parse("constant:0.3"), Set::Constant(0.3));
        assert_eq!(parse("constant:nan"), Set::Off);
    }

    #[test]
    fn roles_by_name() {
        assert_eq!(role(b"..CS_ScreenProbes_TemporalResolve_a911b49c_Wrapped.."), Some(Role::Resolve));
        assert_eq!(role(b"..CS_CacheScreenSpaceRadiance_eed2fc35.."), Some(Role::Radiance));
        assert_eq!(role(b"CS_AccumulateLocalLightInscatteringVolume_7e2f5eef"), Some(Role::Air));
        assert_eq!(role(b"CS_TemporalResolve"), None);
    }

    /// The passes compile with the system's compiler and the host takes them.
    #[test]
    fn the_passes_build() {
        let Some(host) = host() else {
            return;
        };
        make(&host.device, |bytes| host.uav_buffer(bytes)).expect("the passes");
    }

    /// A buffer the CPU and the passes share, on `device` (a UMA adapter).
    fn shared(device: &ID3D12Device, bytes: u64) -> Option<ID3D12Resource> {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: a plain buffer creation.
        unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made) }.ok()?;
        made
    }

    /// The CPU's view of a [`shared`] buffer, as float4s.
    fn floats(buffer: &ID3D12Resource, count: usize) -> &mut [[f32; 4]] {
        let mut data = std::ptr::null_mut();
        // SAFETY: a buffer of that many float4s on a write-back heap, mapped
        // for as long as it lives; the passes have run when it is read.
        unsafe {
            buffer.Map(0, None, Some(&mut data)).expect("mapped");
            std::slice::from_raw_parts_mut(data.cast(), count)
        }
    }

    /// The passes that share what they read, on the software adapter, give
    /// what the ones before them gave: the gathering the same light and
    /// directions at every point, the mean the same up to the order of its
    /// additions (and what the cells hold, worked out here).
    #[test]
    fn warp_tiled_passes_give_what_the_ones_before_gave() {
        use windows::Win32::Graphics::Dxgi::Common::*;
        use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
        use windows::core::Interface;
        let _turn = crate::indirect::tests::warp_turn();
        let Some(device) = crate::inplace::tests::warp() else { return };
        let pass = make(&device, |bytes| shared(&device, bytes)).expect("the passes on the software adapter");
        let cells = floats(&pass.cells, (2 * CELLS + 1) as usize);
        let points = floats(&pass.points, (POINT_BYTES / 16) as usize);
        // A made-up frame: light in the cells, a depth that varies across.
        let mut seed = 0x2545_f491_u32;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as f32 / u32::MAX as f32
        };
        for cell in cells.iter_mut().take(CELLS as usize) {
            *cell = [2.0 * random(), 1.5 * random(), random(), 1.0];
        }
        const W: u32 = 320;
        const H: u32 = 180;
        let depth: Vec<f32> = (0..W * H)
            .map(|i| {
                let (x, y) = ((i % W) as f32 / W as f32, (i / W) as f32 / H as f32);
                (0.002 + 0.04 * (1.0 - y) * (0.5 + 0.5 * (x * 9.0).sin()) + 0.004 * random()).min(1.0)
            })
            .collect();
        // SAFETY: plain object creation, a list recorded and run on the
        // software adapter, waited for before anything it wrote is read.
        unsafe {
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let event = CreateEventW(None, false, false, None).unwrap();
            let mut submitted = 0;
            let mut submit = |list: &ID3D12GraphicsCommandList| {
                submitted += 1;
                list.Close().unwrap();
                queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                queue.Signal(&fence, submitted).unwrap();
                fence.SetEventOnCompletion(submitted, event).unwrap();
                WaitForSingleObject(event, INFINITE);
                allocator.Reset().unwrap();
                list.Reset(&allocator, None).unwrap();
            };
            // The depth, through an upload buffer.
            let mut texture: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                        Width: u64::from(W),
                        Height: H,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        Format: DXGI_FORMAT_R32_FLOAT,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut texture,
                )
                .unwrap();
            let texture = texture.unwrap();
            let mut upload: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: u64::from(W * H * 4),
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut upload,
                )
                .unwrap();
            let upload = upload.unwrap();
            let mut data = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut data)).unwrap();
            // (W * 4 is a multiple of the 256 bytes rows are aligned to.)
            std::ptr::copy_nonoverlapping(depth.as_ptr(), data.cast::<f32>(), depth.len());
            list.CopyTextureRegion(
                &D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&texture),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                },
                0,
                0,
                0,
                &D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&upload),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R32_FLOAT, Width: W, Height: H, Depth: 1, RowPitch: W * 4 },
                        },
                    },
                },
                None,
            );
            list.ResourceBarrier(&[crate::host::transition(
                &texture,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )]);
            submit(&list);
            // Its view, and no image for the passes that take none.
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 2,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .unwrap();
            let step = u64::from(device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV));
            let cpu = heap.GetCPUDescriptorHandleForHeapStart();
            let gpu = heap.GetGPUDescriptorHandleForHeapStart();
            device.CreateShaderResourceView(
                &texture,
                Some(&D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_FLOAT,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
                }),
                cpu,
            );
            device.CreateUnorderedAccessView(
                None,
                None,
                Some(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R11G11B10_FLOAT,
                    ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                }),
                D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + step as usize },
            );
            let follow = 0.1f32;
            let jump = 3.0f32;
            let dt = 0.033f32;
            let mut words = [0u32; 15];
            for (to, v) in words.iter_mut().zip([0.8f32, 0.0, 0.5, 1.5, 0.1, 0.45]) {
                *to = v.to_bits();
            }
            words[6] = W;
            words[7] = H;
            words[8] = follow.to_bits();
            words[9] = 4.0f32.to_bits();
            words[12] = jump.to_bits();
            words[14] = dt.to_bits();
            let mut run = |pso: &ID3D12PipelineState, x, y| {
                list.SetDescriptorHeaps(&[Some(heap.clone())]);
                list.SetComputeRootSignature(&pass.root);
                list.SetComputeRoot32BitConstants(0, 15, words.as_ptr().cast(), 0);
                list.SetComputeRootDescriptorTable(1, gpu);
                list.SetComputeRootDescriptorTable(2, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu.ptr + step });
                list.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
                list.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
                list.SetComputeRootUnorderedAccessView(5, pass.stats.GetGPUVirtualAddress());
                list.SetPipelineState(pso);
                list.Dispatch(x, y, 1);
                submit(&list);
            };

            // Where the cells are, then each gathering into points that
            // hold NaNs before.
            run(&pass.place, 8, 9);
            let mut gathered = |pso: &ID3D12PipelineState, x, y| -> Vec<[f32; 4]> {
                points.fill([f32::NAN; 4]);
                run(pso, x, y);
                points.to_vec()
            };
            let before = gathered(&pass.gather, 20, 45);
            let now = gathered(&pass.gather_tiled, 10, 12);
            let mut most = 0.0f32;
            for (i, (b, n)) in before.iter().zip(&now).enumerate() {
                for k in 0..4 {
                    assert!(b[k].is_finite(), "point {} part {k}: {}", i / 3, b[k]);
                    let off = (b[k] - n[k]).abs() / (1.0 + b[k].abs());
                    most = most.max(off);
                    assert!(off <= 1e-5, "point {} colour {} part {k}: {} before, {} tiled", i / 3, i % 3, b[k], n[k]);
                }
            }
            eprintln!("gathering: the most a part differs is {most:e} of 1 + its size");
            assert!(before.iter().any(|p| p[3] > 0.1), "light was gathered");

            // The mean: from nothing kept, followed, and jumped to.
            let sum = cells.iter().take(CELLS as usize).fold([0f64; 3], |s, c| [s[0] + f64::from(c[0]), s[1] + f64::from(c[1]), s[2] + f64::from(c[2])]);
            let mean = sum.map(|s| (s / CELLS as f64) as f32);
            for was in [[0.0, 0.0, 0.0, 0.0], [0.5, 0.4, 0.3, 2.0], [8.0, 8.0, 8.0, 2.0]] {
                let mut kept = |pso: &ID3D12PipelineState| -> [f32; 4] {
                    cells[CELLS as usize] = was;
                    run(pso, 1, 1);
                    cells[CELLS as usize]
                };
                let before = kept(&pass.mean);
                let now = kept(&pass.mean_tiled);
                let jumped = was[0] > 4.0;
                let want: [f32; 3] = std::array::from_fn(|k| {
                    if was[3] > 0.0 && !jumped { was[k] + (mean[k] - was[k]) * follow } else { mean[k] }
                });
                for k in 0..3 {
                    for (what, got) in [("before", before[k]), ("tiled", now[k])] {
                        assert!((got - want[k]).abs() <= 1e-5 * want[k].abs(), "from {was:?}, part {k}: {got} ({what}), {} worked out", want[k]);
                    }
                }
                let age = if was[3] > 0.0 && !jumped { was[3] + dt } else { 0.001 };
                assert_eq!(before[3], now[3], "from {was:?}: the age");
                assert!((before[3] - age).abs() < 1e-6, "from {was:?}: age {} for {age}", before[3]);
            }
        }
    }
}
