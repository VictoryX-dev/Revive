//! Hardware fixtures for simultaneous depth-test + depth-SRV resource state on
//! `R32G8X24_TYPELESS` (`D32_FLOAT_S8X24_UINT`), driving the production
//! draw-translation path in [`crate::draw::State`].
//!
//! Two production defects at `d8d6f50` are tested:
//! - Mode 1A (`draw.rs:4758-4781, 1720-1731, 4925-4934`): for two-plane depth
//!   formats (`D32_FLOAT_S8X24_UINT`), `depth_state()` requires both
//!   `READ_ONLY_DEPTH` and `READ_ONLY_STENCIL` to return `DEPTH_READ`. When a
//!   pass binds `READ_ONLY_DEPTH` with writable stencil and samples plane 0
//!   through a table SRV, `readable()` moves the texture to `SHADER_RESOURCE`,
//!   then `prepare_draw()` moves it back to `DEPTH_WRITE` right before the draw.
//! - Mode 1B (`draw.rs:1720-1731, 1809-1814`): when a shader reads plane 0 via
//!   direct SM 6.6 heap indexing (`ResourceDescriptorHeap[idx]`) instead of a
//!   declared descriptor table, `readable()` never runs, `TESTED_DEPTH.1` stays
//!   `false`, and `prepare_draw()` strips `PIXEL_SHADER_RESOURCE` back to plain
//!   `DEPTH_READ` (or `DEPTH_WRITE` if stencil is writable) even after the
//!   title's own `ResourceBarrier` placed the resource in
//!   `DEPTH_READ | PIXEL_SHADER_RESOURCE`.
//!
//! Because translated shaders access both table SRVs and direct heap indices
//! through SM 6.6 `ResourceDescriptorHeap[...]`, plain CPU D3D12 validation
//! without GPU-Based Validation (GBV) cannot see which heap slot a shader loads.
//! `Host::new()` passes `D3D12_GPU_BASED_VALIDATION_FLAGS_DISABLE_STATE_TRACKING`
//! only when `VICTORY_D3D12_GBV` is set; therefore the `*_gbv` cases enable
//! `ID3D12Debug1::SetEnableGPUBasedValidation(true)` (with state tracking left
//! ON) before `host()` initializes, and run with `VICTORY_D3D12_DEBUG=1` and
//! `VICTORY_D3D12_GBV` unset. The `*_hw` cases run without GBV so raw RX 9070 XT
//! HTILE / sampling behavior is observed without GBV shader instrumentation.
//!
//! Run one process per case on AMD Radeon RX 9070 XT with other `VICTORY_*`
//! variables cleared and `VICTORY_D3D12_DEBUG=1`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicU8;

use anyhow::{Context, Result, bail, ensure};
use victory_shader::emit::{HostShader, UserData};
use victory_shader::{HwStage, ResourceType, RootType, UsedResource};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::{
    DEPTH_READ, DEPTH_WRITE, SHADER_RESOURCE, State, TablePlan, depth_plane_states_for, srv_plane,
};
use crate::host::{Host, HostList, host};
use crate::object::This;
use crate::pipeline::Translated;
use crate::pipeline::host::{HostPipeline, test_graphics_state};

const W: u32 = 128;
const H: u32 = 128;

const RENDER_TARGET: u32 = 0x4;
const PIXEL_SHADER_RESOURCE: u32 = 0x80;
const COPY_SOURCE: u32 = 0x800;

/// Heap slot inside our synthetic title CBV/SRV/UAV heap holding the
/// `R32_FLOAT_X8X24_TYPELESS` (plane 0) SRV of the depth target.
const SRV_SLOT: u32 = 4;

/// Heap slot holding a 1-plane `R32_FLOAT` colour texture SRV for the
/// zero-cost colour-texture path benchmark (Binding Item #3).
const COLOR_SRV_SLOT: u32 = 5;

/// Sample coordinates:
/// - `(16, 32)`: top half, left of shoreline (`z_sand ≈ 0.6855 > 0.50` -> dry sand, Pass 2 depth-rejected)
/// - `(96, 32)`: top half, right of shoreline (`z_sand ≈ 0.3730 < 0.50` -> submerged sand, Pass 2 samples sloped depth)
/// - `(96, 96)`: bottom half, untouched after `ClearDepthStencilView(0.0)` following a `0.875` prefill (HTILE fast-clear check)
const DRY_X: usize = 16;
const DRY_Y: usize = 32;
const SUB_X: usize = 96;
const SUB_Y: usize = 32;
const CLR_X: usize = 96;
const CLR_Y: usize = 96;

const PREFILL_Z: f32 = 0.875;
const WATER_Z: f32 = 0.50;

fn expected_sloped_z(x: usize) -> f32 {
    0.75 - 0.50 * ((x as f32 + 0.5) / W as f32)
}

/// Pass 0: fullscreen triangle writing constant `z = 0.875` to populate DRAM
/// before `ClearDepthStencilView(0.0)` so AMD RDNA 4 can engage HTILE fast-clear.
const VS_PREFILL: &str = r#"
float4 main(uint i : SV_VertexID) : SV_Position {
    float2 p = float2((i << 1) & 2, i & 2);
    return float4(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.875, 1.0);
}
"#;

const PS_PREFILL: &str = r#"
float4 main() : SV_Target {
    return float4(0.25, 0.25, 0.25, 1.0);
}
"#;

/// Pass 1 ("Sand"): quad covering the top half (`y in [0, 64)`) with reversed-Z
/// sloping linearly from `0.75` at `x = 0` to `0.25` at `x = 128`.
const VS_SAND: &str = r#"
float4 main(uint i : SV_VertexID) : SV_Position {
    static const float2 uv[6] = {
        float2(0.0, 0.0), float2(1.0, 0.0), float2(0.0, 1.0),
        float2(1.0, 0.0), float2(1.0, 1.0), float2(0.0, 1.0)
    };
    float2 p = uv[i];
    float x = p.x * 2.0 - 1.0;
    float y = 1.0 - p.y; // NDC y in [0, 1] -> screen y in [0, H/2)
    float z = 0.75 - 0.50 * p.x;
    return float4(x, y, z, 1.0);
}
"#;

const PS_SAND: &str = r#"
float4 main() : SV_Target {
    return float4(1.0, 0.25, 0.0, 1.0);
}
"#;

/// Pass 2 ("Water"): fullscreen triangle at constant reversed-Z `z = 0.50`.
const VS_WATER: &str = r#"
float4 main(uint i : SV_VertexID) : SV_Position {
    float2 p = float2((i << 1) & 2, i & 2);
    return float4(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.50, 1.0);
}
"#;

/// Pass 2 pixel shader (table SRV path): matches VictoryX's translated shader
/// ABI (`b0, space0` receives the table's byte offset in the descriptor heap,
/// shifted right by 5 to form the `ResourceDescriptorHeap` index).
const PS_WATER_TABLE: &str = r#"
cbuffer UserData : register(b0, space0) {
    uint table_byte_offset;
};
float4 main(float4 pos : SV_Position) : SV_Target {
    Texture2D<float> depthTex = ResourceDescriptorHeap[table_byte_offset >> 5];
    float z = depthTex.Load(int3(int2(pos.xy), 0));
    return float4(z, pos.z - z, 2.0, 1.0);
}
"#;

/// Pass 2 pixel shader (direct heap index path): receives the descriptor slot
/// index in a root constant (`b0, space0`) and indexes `ResourceDescriptorHeap`
/// directly without declaring any descriptor table in `UsedResource`.
const PS_WATER_DIRECT: &str = r#"
cbuffer UserData : register(b0, space0) {
    uint heap_index;
};
float4 main(float4 pos : SV_Position) : SV_Target {
    Texture2D<float> depthTex = ResourceDescriptorHeap[heap_index];
    float z = depthTex.Load(int3(int2(pos.xy), 0));
    return float4(z, pos.z - z, 3.0, 1.0);
}
"#;

/// Pass 2 vertex shader that also reads the depth through a view it picks
/// from the heap by the index in its root constant (a non-pixel stage read,
/// D1b cases 18 and 20-21). The read cannot be folded away: the depth is at
/// most 1.0, the branch never taken.
const VS_WATER_READ: &str = r#"
cbuffer UserData : register(b0, space0) {
    uint heap_index;
};
float4 main(uint i : SV_VertexID) : SV_Position {
    Texture2D<float> depthTex = ResourceDescriptorHeap[heap_index];
    float z = depthTex.Load(int3(0, 0, 0));
    float2 p = float2((i << 1) & 2, i & 2);
    float4 pos = float4(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.50, 1.0);
    if (z > 2.0) {
        pos.x = 100.0;
    }
    return pos;
}
"#;

/// Pass 2 pixel shader reading the stencil plane through a view it picks
/// from the heap (D1b case 22): the stencil in red, marker 5.0.
const PS_STENCIL_DIRECT: &str = r#"
cbuffer UserData : register(b0, space0) {
    uint heap_index;
};
float4 main(float4 pos : SV_Position) : SV_Target {
    Texture2D<uint2> stencilTex = ResourceDescriptorHeap[heap_index];
    uint s = stencilTex.Load(int3(int2(pos.xy), 0)).g;
    return float4(float(s), 0.0, 5.0, 1.0);
}
"#;

/// Heap slot holding the stencil plane's SRV (`X32_TYPELESS_G8X24_UINT`,
/// `PlaneSlice = 1`).
const STENCIL_SRV_SLOT: u32 = 6;

/// Releases a title-facing COM object (`Resource`, `Heap`, or `Pipeline`) on drop.
struct ComGuard(This);

impl Drop for ComGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: every title-facing COM object in `victory-gpu` has `IUnknown::Release`
            // at vtable slot 2.
            unsafe {
                let vtable = *(self.0 as *const *const *const ());
                let release: extern "system" fn(This) -> u32 =
                    std::mem::transmute(vtable.add(2).read());
                release(self.0);
            }
        }
    }
}

fn enable_gbv_state_tracking_before_host() -> Result<()> {
    ensure!(
        std::env::var_os("VICTORY_D3D12_GBV").is_none(),
        "leave VICTORY_D3D12_GBV unset so Host::new() does not disable GBV state tracking"
    );
    let mut layer: Option<ID3D12Debug> = None;
    // SAFETY: enabling the D3D12 debug layer and GPU-based validation before device creation.
    unsafe {
        D3D12GetDebugInterface(&mut layer).context("D3D12GetDebugInterface")?;
        let layer = layer.context("ID3D12Debug is null")?;
        layer.EnableDebugLayer();
        let d1: ID3D12Debug1 = layer.cast().context("ID3D12Debug1 for GBV")?;
        d1.SetEnableGPUBasedValidation(true);
    }
    Ok(())
}

fn expected_adapter(gpu: &Host) -> Result<String> {
    let want = std::env::var("VICTORY_FIXTURE_ADAPTER").unwrap_or_else(|_| "9070 XT".to_owned());
    let desc = gpu
        .test_adapter()
        // SAFETY: plain query of a live adapter.
        .and_then(|a| unsafe { a.GetDesc1() }.ok())
        .context("host adapter description")?;
    let end = desc
        .Description
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(desc.Description.len());
    let name = String::from_utf16_lossy(&desc.Description[..end]);
    let found = format!(
        "{name} (vendor {:#06x}, device {:#06x})",
        desc.VendorId, desc.DeviceId
    );
    ensure!(
        name.contains(&want),
        "measured on {found}, not an adapter named like {want:?} (VICTORY_FIXTURE_ADAPTER)"
    );
    Ok(found)
}

fn require_debug_layer(gpu: &Host) -> Result<&'static str> {
    let asked = std::env::var_os("VICTORY_D3D12_DEBUG").is_some_and(|v| v != "0");
    let on = gpu.test_has_debug_queue();
    ensure!(
        on || !asked,
        "VICTORY_D3D12_DEBUG is set but the debug layer is off (diagnostics build: {})",
        cfg!(feature = "diagnostics")
    );
    Ok(match (on, cfg!(feature = "diagnostics")) {
        (true, _) => "debug layer on",
        (false, true) => "debug layer off (diagnostics build without VICTORY_D3D12_DEBUG)",
        (false, false) => "debug layer off (not a diagnostics build)",
    })
}

fn drain_messages(gpu: &Host) -> Vec<(i32, String)> {
    let _ = gpu.log_messages();
    std::mem::take(
        &mut *crate::host::TEST_D3D12_MESSAGES
            .lock()
            .unwrap_or_else(|e| e.into_inner()),
    )
}

fn error_messages(msgs: &[(i32, String)]) -> Vec<&str> {
    msgs.iter()
        .filter(|(sev, _)| *sev <= D3D12_MESSAGE_SEVERITY_ERROR.0)
        .map(|(_, text)| text.as_str())
        .collect()
}

fn dxc() -> Result<PathBuf> {
    let path = match std::env::var_os("VICTORY_PC_DXC") {
        Some(p) => PathBuf::from(p),
        None => victory_shader::emit::validator::Validator::default_path()
            .context("default Windows SDK dxil/dxc path not found; set VICTORY_PC_DXC")?
            .with_file_name("dxc.exe"),
    };
    ensure!(path.exists(), "dxc.exe not found at {}", path.display());
    Ok(path)
}

fn compile(dxc: &Path, dir: &Path, name: &str, src: &str, profile: &str) -> Result<Vec<u8>> {
    let hlsl = dir.join(format!("{name}_{profile}.hlsl"));
    let out = dir.join(format!("{name}_{profile}.dxil"));
    std::fs::write(&hlsl, src)?;
    let output = std::process::Command::new(dxc)
        .args(["-nologo", "-T", profile, "-E", "main", "-Fo"])
        .arg(&out)
        .arg(&hlsl)
        .output()
        .context("spawn dxc.exe")?;
    if !output.status.success() {
        bail!(
            "dxc failed for {name} ({profile}): {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(std::fs::read(out)?)
}

fn make_shader(
    stage_name: &'static str,
    hw_stage: HwStage,
    hash: &str,
    dxil: Vec<u8>,
    user_data: Vec<UserData>,
    used: Vec<UsedResource>,
) -> Arc<crate::pipeline::Shader> {
    let tables = TablePlan::new(&used, &[]);
    let reads_views = !used.is_empty() || !user_data.is_empty();
    let translated = Translated {
        host: HostShader {
            stage: hw_stage,
            dxil,
            user_data,
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
        },
        threads: None,
        used,
        tables,
        stores: false,
        stores_by_address: false,
        picks: AtomicU8::new(0),
        // (The synthetic shaders that read a view take user data: a table
        // or the heap index in a root constant; the others read none.)
        reads_views,
    };
    crate::pipeline::test_shader_with_translated(stage_name, hash, translated)
}

fn make_pipeline(
    gpu: &Host,
    vs: Arc<crate::pipeline::Shader>,
    ps: Arc<crate::pipeline::Shader>,
    g: crate::pipeline::host::GraphicsState,
) -> Result<ComGuard> {
    let shaders = vec![vs, ps];
    let Some(hp) = HostPipeline::new(&shaders, Some(&g)) else {
        let msgs = drain_messages(gpu);
        bail!("HostPipeline::new refused synthetic graphics pipeline; d3d12={msgs:?}");
    };
    Ok(ComGuard(crate::pipeline::test_pipeline_with_host(
        shaders, hp,
    )))
}

fn as_words6<T>(value: &T) -> [u32; 6] {
    assert_eq!(size_of::<T>(), size_of::<[u32; 6]>());
    // SAFETY: T is a 24-byte D3D12 view desc.
    unsafe { std::ptr::from_ref(value).cast::<[u32; 6]>().read_unaligned() }
}

fn as_words10<T>(value: &T) -> [u32; 10] {
    assert_eq!(size_of::<T>(), size_of::<[u32; 10]>());
    // SAFETY: T is a 40-byte D3D12 SRV desc.
    unsafe {
        std::ptr::from_ref(value)
            .cast::<[u32; 10]>()
            .read_unaligned()
    }
}

fn subresource_transition(
    resource: &ID3D12Resource,
    subresource: u32,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: borrowed pointer; barrier never releases it.
                pResource: unsafe { std::mem::transmute_copy(resource) },
                Subresource: subresource,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

fn make_readback(gpu: &Host, bytes: u64) -> Result<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        ..Default::default()
    };
    let rd = D3D12_RESOURCE_DESC {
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
    };
    let mut out: Option<ID3D12Resource> = None;
    // SAFETY: plain readback buffer creation.
    unsafe {
        gpu.device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &rd,
            D3D12_RESOURCE_STATE_COPY_DEST,
            None,
            &mut out,
        )?;
    }
    out.context("readback buffer is null")
}

struct Samples {
    dry_rgba: [f32; 4],
    sub_rgba: [f32; 4],
    clr_rgba: [f32; 4],
    stencil_dry: Option<u8>,
    stencil_sub: Option<u8>,
    stencil_clr: Option<u8>,
    tracked_state_at_draw: Option<u32>,
    tracked_planes_at_draw: Option<[Option<u32>; 2]>,
    messages: Vec<(i32, String)>,
}

fn check_values(label: &str, s: &Samples, expected_marker: f32) -> Result<()> {
    let want_sub_z = expected_sloped_z(SUB_X);
    let eps = 1e-4;
    ensure!(
        (s.dry_rgba[0] - 1.0).abs() < eps && s.dry_rgba[2].abs() < eps,
        "{label}: dry sand pixel ({DRY_X},{DRY_Y}) was overwritten or wrong: {:?}",
        s.dry_rgba
    );
    ensure!(
        (s.sub_rgba[2] - expected_marker).abs() < eps,
        "{label}: submerged pixel ({SUB_X},{SUB_Y}) did not run expected Pass 2 shader (want marker {expected_marker}, got {:?})",
        s.sub_rgba
    );
    ensure!(
        (s.sub_rgba[0] - want_sub_z).abs() < eps,
        "{label}: submerged pixel ({SUB_X},{SUB_Y}) sampled z={} != expected {want_sub_z} (delta={})",
        s.sub_rgba[0],
        s.sub_rgba[0] - want_sub_z
    );
    ensure!(
        (s.clr_rgba[2] - expected_marker).abs() < eps,
        "{label}: fast-clear pixel ({CLR_X},{CLR_Y}) did not run expected Pass 2 shader (want marker {expected_marker}, got {:?})",
        s.clr_rgba
    );
    ensure!(
        s.clr_rgba[0].abs() < eps,
        "{label}: fast-clear pixel ({CLR_X},{CLR_Y}) sampled z={} != expected 0.0 (prefill was {PREFILL_Z})",
        s.clr_rgba[0]
    );
    Ok(())
}

fn check_conformance(label: &str, s: &Samples, expected_marker: f32) -> Result<()> {
    let errs = error_messages(&s.messages);
    ensure!(
        errs.is_empty(),
        "{label}: D3D12 debug layer reported {} error(s): {:?}",
        errs.len(),
        errs
    );
    check_values(label, s, expected_marker)
}

fn print_report(label: &str, adapter: &str, debug_status: &str, gbv: bool, s: &Samples) {
    let errs = error_messages(&s.messages);
    let want_sub_z = expected_sloped_z(SUB_X);
    println!("=== {label} ===");
    println!("adapter: {adapter}");
    println!(
        "debug: {debug_status}; gbv_state_tracking={gbv}; VICTORY_DEPTH_PLANES={}",
        crate::host::depth_planes()
    );
    println!(
        "tracked_state_at_draw: {:?} planes={:?}",
        s.tracked_state_at_draw.map(|v| format!("{v:#x}")),
        s.tracked_planes_at_draw.map(|p| [
            p[0].map(|v| format!("{v:#x}")),
            p[1].map(|v| format!("{v:#x}")),
        ])
    );
    println!(
        "dry ({DRY_X},{DRY_Y}) [want R=1.0 B=0.0]: rgba={:?}",
        s.dry_rgba
    );
    println!(
        "submerged ({SUB_X},{SUB_Y}) [want z={want_sub_z:.6}, water-z={:.6}]: rgba={:?}",
        WATER_Z - want_sub_z,
        s.sub_rgba
    );
    println!(
        "fast-clear ({CLR_X},{CLR_Y}) [want z=0.0, prefill={PREFILL_Z}]: rgba={:?}",
        s.clr_rgba
    );
    if s.stencil_dry.is_some() {
        println!(
            "stencil: dry={:?} (want 1) sub={:?} (want 2) clr={:?} (want 2)",
            s.stencil_dry, s.stencil_sub, s.stencil_clr
        );
    }
    println!(
        "d3d12_messages: total={} errors={}",
        s.messages.len(),
        errs.len()
    );
    for (i, (sev, text)) in s.messages.iter().enumerate() {
        println!("  msg[{i}] sev={sev}: {text}");
    }
}

struct Rig {
    gpu: &'static Host,
    _dir: tempfile::TempDir,
    _depth_guard: ComGuard,
    _color_guard: ComGuard,
    _color_srv_guard: ComGuard,
    depth_res: This,
    color_res: This,
    color_srv_res: This,
    _view_heap_guard: ComGuard,
    _samp_heap_guard: ComGuard,
    _rtv_heap_guard: ComGuard,
    _dsv_heap_guard: ComGuard,
    view_heap: This,
    samp_heap: This,
    view_heap_start: u64,
    rtv_handle: u64,
    dsv_write_handle: u64,
    dsv_ro_depth_rw_stencil_handle: u64,
    dsv_ro_both_handle: u64,
    dsv_ro_depth_rw_stencil_desc: D3D12_DEPTH_STENCIL_VIEW_DESC,
    pso_prefill: ComGuard,
    pso_sand: ComGuard,
    pso_stencil_only: ComGuard,
    pso_water_table_rw_stencil: ComGuard,
    pso_water_table_ro_both: ComGuard,
    pso_water_direct_rw_stencil: ComGuard,
    pso_water_direct_ro_both: ComGuard,
    pso_color_no_dsv: ComGuard,
    /// Vertex and pixel stages both read the depth through heap picks.
    pso_water_mixed_ro_both: ComGuard,
    /// The pixel stage reads the stencil plane through a heap pick.
    pso_stencil_direct_ro_both: ComGuard,
}

impl Rig {
    fn new(gpu: &'static Host) -> Result<Self> {
        let dxc_path = dxc()?;
        let dir = tempfile::tempdir()?;

        let vs_prefill = compile(&dxc_path, dir.path(), "vs_prefill", VS_PREFILL, "vs_6_6")?;
        let ps_prefill = compile(&dxc_path, dir.path(), "ps_prefill", PS_PREFILL, "ps_6_6")?;
        let vs_sand = compile(&dxc_path, dir.path(), "vs_sand", VS_SAND, "vs_6_6")?;
        let ps_sand = compile(&dxc_path, dir.path(), "ps_sand", PS_SAND, "ps_6_6")?;
        let vs_water = compile(&dxc_path, dir.path(), "vs_water", VS_WATER, "vs_6_6")?;
        let ps_water_table = compile(
            &dxc_path,
            dir.path(),
            "ps_water_table",
            PS_WATER_TABLE,
            "ps_6_6",
        )?;
        let ps_water_direct = compile(
            &dxc_path,
            dir.path(),
            "ps_water_direct",
            PS_WATER_DIRECT,
            "ps_6_6",
        )?;
        let vs_water_read = compile(&dxc_path, dir.path(), "vs_water_read", VS_WATER_READ, "vs_6_6")?;
        let ps_stencil_direct = compile(
            &dxc_path,
            dir.path(),
            "ps_stencil_direct",
            PS_STENCIL_DIRECT,
            "ps_6_6",
        )?;

        // Synthetic title resources created through production `resource::create_committed`.
        let depth_clear = D3D12_CLEAR_VALUE {
            Format: DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
            Anonymous: D3D12_CLEAR_VALUE_0 {
                DepthStencil: D3D12_DEPTH_STENCIL_VALUE {
                    Depth: 0.0,
                    Stencil: 0,
                },
            },
        };
        let depth_res = crate::resource::test_create_committed_tex2d(
            u64::from(W),
            H,
            DXGI_FORMAT_R32G8X24_TYPELESS.0 as u32, // 19
            D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0 as u32,
            DEPTH_WRITE,
            Some(&depth_clear),
        );
        let depth_guard = ComGuard(depth_res);

        let color_clear = D3D12_CLEAR_VALUE {
            Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
            Anonymous: D3D12_CLEAR_VALUE_0 { Color: [0.0; 4] },
        };
        let color_res = crate::resource::test_create_committed_tex2d(
            u64::from(W),
            H,
            DXGI_FORMAT_R32G32B32A32_FLOAT.0 as u32, // 2
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0 as u32,
            RENDER_TARGET,
            Some(&color_clear),
        );
        let color_guard = ComGuard(color_res);

        // 1-plane R32_FLOAT colour texture for the zero-cost colour-texture path benchmark.
        let color_srv_clear = D3D12_CLEAR_VALUE {
            Format: DXGI_FORMAT_R32_FLOAT,
            Anonymous: D3D12_CLEAR_VALUE_0 { Color: [0.0; 4] },
        };
        let color_srv_res = crate::resource::test_create_committed_tex2d(
            u64::from(W),
            H,
            DXGI_FORMAT_R32_FLOAT.0 as u32, // 41 (1-plane colour)
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0 as u32,
            PIXEL_SHADER_RESOURCE,
            Some(&color_srv_clear),
        );
        let color_srv_guard = ComGuard(color_srv_res);

        // Materialize host textures immediately so `create_srv` mirrors live descriptors.
        ensure!(
            crate::resource::host_resource(depth_res).is_some(),
            "depth host texture not created"
        );
        ensure!(
            crate::resource::host_resource(color_res).is_some(),
            "color host texture not created"
        );
        ensure!(
            crate::resource::host_resource(color_srv_res).is_some(),
            "color_srv host texture not created"
        );

        // Synthetic title descriptor heaps created through production `descriptor::create_heap`.
        let (view_heap, view_heap_start) = crate::descriptor::test_create_heap(0, 64, 1);
        let (samp_heap, _) = crate::descriptor::test_create_heap(1, 16, 1);
        let (rtv_heap, rtv_heap_start) = crate::descriptor::test_create_heap(2, 4, 0);
        let (dsv_heap, dsv_heap_start) = crate::descriptor::test_create_heap(3, 4, 0);

        let rtv_handle = rtv_heap_start;
        let rtv_desc = D3D12_RENDER_TARGET_VIEW_DESC {
            Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
            ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_RENDER_TARGET_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_RTV {
                    MipSlice: 0,
                    PlaneSlice: 0,
                },
            },
        };
        let rtv_words = as_words6(&rtv_desc);
        crate::descriptor::create_rtv(std::ptr::null(), color_res, &rtv_words, rtv_handle);

        let dsv_write_handle = dsv_heap_start;
        let dsv_ro_depth_rw_stencil_handle = dsv_heap_start + 128;
        let dsv_ro_both_handle = dsv_heap_start + 256;

        let mk_dsv = |flags: D3D12_DSV_FLAGS| D3D12_DEPTH_STENCIL_VIEW_DESC {
            Format: DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
            ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D,
            Flags: flags,
            Anonymous: D3D12_DEPTH_STENCIL_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_DSV { MipSlice: 0 },
            },
        };
        let dsv_write_desc = mk_dsv(D3D12_DSV_FLAG_NONE);
        let dsv_ro_depth_rw_stencil_desc = mk_dsv(D3D12_DSV_FLAG_READ_ONLY_DEPTH);
        let dsv_ro_both_desc =
            mk_dsv(D3D12_DSV_FLAG_READ_ONLY_DEPTH | D3D12_DSV_FLAG_READ_ONLY_STENCIL);

        let dsv_w_words = as_words6(&dsv_write_desc);
        let dsv_rw_words = as_words6(&dsv_ro_depth_rw_stencil_desc);
        let dsv_ro_words = as_words6(&dsv_ro_both_desc);
        crate::descriptor::create_dsv(std::ptr::null(), depth_res, &dsv_w_words, dsv_write_handle);
        crate::descriptor::create_dsv(
            std::ptr::null(),
            depth_res,
            &dsv_rw_words,
            dsv_ro_depth_rw_stencil_handle,
        );
        crate::descriptor::create_dsv(
            std::ptr::null(),
            depth_res,
            &dsv_ro_words,
            dsv_ro_both_handle,
        );

        // Plane 0 depth SRV (`R32_FLOAT_X8X24_TYPELESS`, format 21, PlaneSlice = 0).
        let srv_handle = view_heap_start + u64::from(SRV_SLOT) * 32;
        let srv_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                    PlaneSlice: 0,
                    ResourceMinLODClamp: 0.0,
                },
            },
        };
        let srv_words = as_words10(&srv_desc);
        crate::descriptor::create_srv(std::ptr::null(), depth_res, &srv_words, srv_handle);

        // 1-plane colour SRV (`R32_FLOAT`, format 41) for the colour-texture path benchmark.
        let color_srv_handle = view_heap_start + u64::from(COLOR_SRV_SLOT) * 32;
        let color_srv_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_FLOAT,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                    PlaneSlice: 0,
                    ResourceMinLODClamp: 0.0,
                },
            },
        };
        let color_srv_words = as_words10(&color_srv_desc);

        // Plane 1 stencil SRV (`X32_TYPELESS_G8X24_UINT`, format 22, PlaneSlice = 1).
        let stencil_srv_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_X32_TYPELESS_G8X24_UINT,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                    PlaneSlice: 1,
                    ResourceMinLODClamp: 0.0,
                },
            },
        };
        crate::descriptor::create_srv(
            std::ptr::null(),
            depth_res,
            &as_words10(&stencil_srv_desc),
            view_heap_start + u64::from(STENCIL_SRV_SLOT) * 32,
        );
        crate::descriptor::create_srv(
            std::ptr::null(),
            color_srv_res,
            &color_srv_words,
            color_srv_handle,
        );

        // Build production `HostPipeline`s wrapped in title `Pipeline` COM objects.
        let s_vs_prefill = make_shader(
            "vertex",
            HwStage::Vs,
            "1000000000000001",
            vs_prefill,
            vec![],
            vec![],
        );
        let s_ps_prefill = make_shader(
            "pixel",
            HwStage::Ps,
            "1000000000000002",
            ps_prefill,
            vec![],
            vec![],
        );
        let pso_prefill = make_pipeline(
            gpu,
            s_vs_prefill,
            s_ps_prefill,
            test_graphics_state(
                DXGI_FORMAT_R32G32B32A32_FLOAT,
                DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
                true,
                true,
                D3D12_COMPARISON_FUNC_ALWAYS,
                false,
                0,
                D3D12_STENCIL_OP_KEEP,
            ),
        )?;

        let s_vs_sand = make_shader(
            "vertex",
            HwStage::Vs,
            "1000000000000003",
            vs_sand,
            vec![],
            vec![],
        );
        let s_ps_sand = make_shader(
            "pixel",
            HwStage::Ps,
            "1000000000000004",
            ps_sand,
            vec![],
            vec![],
        );
        let pso_sand = make_pipeline(
            gpu,
            s_vs_sand,
            s_ps_sand.clone(),
            test_graphics_state(
                DXGI_FORMAT_R32G32B32A32_FLOAT,
                DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
                true,
                true,
                D3D12_COMPARISON_FUNC_GREATER_EQUAL,
                true,
                0xff,
                D3D12_STENCIL_OP_REPLACE,
            ),
        )?;

        let s_vs_water = make_shader(
            "vertex",
            HwStage::Vs,
            "1000000000000005",
            vs_water,
            vec![],
            vec![],
        );
        let s_ps_water_table = make_shader(
            "pixel",
            HwStage::Ps,
            "1000000000000006",
            ps_water_table,
            vec![UserData {
                index: 0,
                slot: 0,
                root: RootType::Table,
                dword: 0,
            }],
            vec![UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 8,
                user_data: 0,
                slot: 0,
            }],
        );
        let s_ps_water_direct = make_shader(
            "pixel",
            HwStage::Ps,
            "1000000000000007",
            ps_water_direct,
            vec![UserData {
                index: 0,
                slot: 0,
                root: RootType::Constants,
                dword: 0,
            }],
            vec![],
        );

        let water_rw_stencil_state = || {
            test_graphics_state(
                DXGI_FORMAT_R32G32B32A32_FLOAT,
                DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
                true,
                false, // depth write OFF
                D3D12_COMPARISON_FUNC_GREATER_EQUAL,
                true,
                0xff, // stencil write ON
                D3D12_STENCIL_OP_REPLACE,
            )
        };
        let water_ro_both_state = || {
            test_graphics_state(
                DXGI_FORMAT_R32G32B32A32_FLOAT,
                DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
                true,
                false, // depth write OFF
                D3D12_COMPARISON_FUNC_GREATER_EQUAL,
                false,
                0, // stencil write OFF
                D3D12_STENCIL_OP_KEEP,
            )
        };

        let pso_stencil_only =
            make_pipeline(gpu, s_vs_water.clone(), s_ps_sand, water_rw_stencil_state())?;
        let pso_water_table_rw_stencil = make_pipeline(
            gpu,
            s_vs_water.clone(),
            s_ps_water_table.clone(),
            water_rw_stencil_state(),
        )?;
        let pso_water_table_ro_both = make_pipeline(
            gpu,
            s_vs_water.clone(),
            s_ps_water_table.clone(),
            water_ro_both_state(),
        )?;
        let color_no_dsv_state = test_graphics_state(
            DXGI_FORMAT_R32G32B32A32_FLOAT,
            DXGI_FORMAT_UNKNOWN,
            false,
            false,
            D3D12_COMPARISON_FUNC_ALWAYS,
            false,
            0,
            D3D12_STENCIL_OP_KEEP,
        );
        let pso_color_no_dsv =
            make_pipeline(gpu, s_vs_water.clone(), s_ps_water_table, color_no_dsv_state)?;
        let pso_water_direct_rw_stencil = make_pipeline(
            gpu,
            s_vs_water.clone(),
            s_ps_water_direct.clone(),
            water_rw_stencil_state(),
        )?;
        let pso_water_direct_ro_both = make_pipeline(
            gpu,
            s_vs_water.clone(),
            s_ps_water_direct.clone(),
            water_ro_both_state(),
        )?;
        let heap_index_data = || {
            vec![UserData {
                index: 0,
                slot: 0,
                root: RootType::Constants,
                dword: 0,
            }]
        };
        let s_vs_water_read = make_shader(
            "vertex",
            HwStage::Vs,
            "1000000000000016",
            vs_water_read,
            heap_index_data(),
            vec![],
        );
        let s_ps_stencil_direct = make_shader(
            "pixel",
            HwStage::Ps,
            "1000000000000017",
            ps_stencil_direct,
            heap_index_data(),
            vec![],
        );
        let pso_water_mixed_ro_both =
            make_pipeline(gpu, s_vs_water_read, s_ps_water_direct, water_ro_both_state())?;
        let pso_stencil_direct_ro_both =
            make_pipeline(gpu, s_vs_water, s_ps_stencil_direct, water_ro_both_state())?;

        Ok(Self {
            gpu,
            _dir: dir,
            _depth_guard: depth_guard,
            _color_guard: color_guard,
            _color_srv_guard: color_srv_guard,
            depth_res,
            color_res,
            color_srv_res,
            _view_heap_guard: ComGuard(view_heap),
            _samp_heap_guard: ComGuard(samp_heap),
            _rtv_heap_guard: ComGuard(rtv_heap),
            _dsv_heap_guard: ComGuard(dsv_heap),
            view_heap,
            samp_heap,
            view_heap_start,
            rtv_handle,
            dsv_write_handle,
            dsv_ro_depth_rw_stencil_handle,
            dsv_ro_both_handle,
            dsv_ro_depth_rw_stencil_desc,
            pso_prefill,
            pso_sand,
            pso_stencil_only,
            pso_water_table_rw_stencil,
            pso_water_table_ro_both,
            pso_water_direct_rw_stencil,
            pso_water_direct_ro_both,
            pso_color_no_dsv,
            pso_water_mixed_ro_both,
            pso_stencil_direct_ro_both,
        })
    }

    fn viewport_and_scissor(state: &mut State, list: &HostList) {
        state.set_viewports(
            list,
            &[D3D12_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: W as f32,
                Height: H as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }],
        );
        state.set_scissors(
            list,
            &[RECT {
                left: 0,
                top: 0,
                right: W as i32,
                bottom: H as i32,
            }],
        );
        state.set_topology(list, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST.0 as u32);
    }

    /// Records Pass 0 (0.875 prefill) -> ClearDepthStencilView(0.0, 0) -> Pass 1
    /// (sloped sand on top half, stencil = 1) through production `draw::State`.
    fn record_prefill_clear_and_sand(&self, state: &mut State, list: &HostList) -> Result<()> {
        let color_tex = crate::resource::host_resource(self.color_res).context("color tex")?;
        let depth_tex = crate::resource::host_resource(self.depth_res).context("depth tex")?;
        let rtv_record = crate::descriptor::rtv_record(self.rtv_handle).context("rtv record")?;
        let dsv_record =
            crate::descriptor::dsv_record(self.dsv_write_handle).context("dsv write record")?;
        let rtv = self.gpu.rtv(Some(color_tex), rtv_record.desc().as_ref());
        let dsv = self.gpu.dsv(depth_tex, dsv_record.depth_desc().as_ref());

        Self::viewport_and_scissor(state, list);
        state.set_heaps(&[self.view_heap, self.samp_heap]);
        state.set_targets(list, &[self.rtv_handle], self.dsv_write_handle);

        // Pass 0: prefill depth DRAM to 0.875 across full 128x128.
        crate::list::ensure_state(list, self.color_res, RENDER_TARGET);
        crate::list::ensure_state(list, self.depth_res, DEPTH_WRITE);
        state.set_pipeline(self.pso_prefill.0);
        state.draw(list, 3, 1, 0, 0);

        // Clear color to 0 and depth/stencil to (0.0, 0) (HTILE fast-clear eligible).
        // SAFETY: open list, live views, resources in RENDER_TARGET and DEPTH_WRITE.
        unsafe {
            list.list.ClearRenderTargetView(rtv, &[0.0; 4], None);
            list.list.ClearDepthStencilView(
                dsv,
                D3D12_CLEAR_FLAG_DEPTH | D3D12_CLEAR_FLAG_STENCIL,
                0.0,
                0,
                None,
            );
        }

        // Pass 1: sloped sand on top half (y < 64), writing stencil = 1.
        state.set_stencil_ref(list, 1);
        state.set_pipeline(self.pso_sand.0);
        state.draw(list, 6, 1, 0, 0);
        Ok(())
    }

    fn readback_color_and_optional_stencil(
        &self,
        list: &HostList,
        read_stencil: bool,
    ) -> Result<(
        ID3D12Resource,
        Option<(ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
    )> {
        let color_tex = crate::resource::host_resource(self.color_res).context("color tex")?;
        let row_pitch = W * 16; // 128 * 16 = 2048 (256-byte aligned)
        let color_rb = make_readback(self.gpu, u64::from(row_pitch * H))?;

        crate::list::ensure_state(list, self.color_res, COPY_SOURCE);
        // SAFETY: open list, valid textures and footprint.
        unsafe {
            let dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&color_rb),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                            Width: W,
                            Height: H,
                            Depth: 1,
                            RowPitch: row_pitch,
                        },
                    },
                },
            };
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(color_tex),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            list.list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        }

        let stencil_rb = if read_stencil {
            let depth_tex = crate::resource::host_resource(self.depth_res).context("depth tex")?;
            let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut total = 0u64;
            // SAFETY: subresource 1 is the stencil plane of a 1-mip, 1-slice R32G8X24_TYPELESS texture.
            unsafe {
                let desc = depth_tex.GetDesc();
                self.gpu.device.GetCopyableFootprints(
                    &desc,
                    1,
                    1,
                    0,
                    Some(&mut fp),
                    None,
                    None,
                    Some(&mut total),
                );
            }
            let rb = make_readback(self.gpu, total)?;
            crate::list::ensure_state(list, self.depth_res, COPY_SOURCE);
            // SAFETY: open list, depth_res is in COPY_SOURCE, subresource 1 is plane 1.
            unsafe {
                let dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&rb),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: fp,
                    },
                };
                let src = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(depth_tex),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: 1,
                    },
                };
                list.list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            }
            Some((rb, fp))
        } else {
            None
        };

        Ok((color_rb, stencil_rb))
    }

    fn finish_and_map(
        &self,
        list: HostList,
        tracked_planes_at_draw: Option<[Option<u32>; 2]>,
        color_rb: ID3D12Resource,
        stencil_rb: Option<(ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
    ) -> Result<Samples> {
        list.close();
        let _ = drain_messages(self.gpu);
        self.gpu.execute(&[&list]);
        let messages = drain_messages(self.gpu);

        let row_pitch = (W * 16) as usize;
        let mut ptr = std::ptr::null_mut();
        // SAFETY: GPU execution finished; readback covers `row_pitch * H` bytes.
        let (dry_rgba, sub_rgba, clr_rgba) = unsafe {
            color_rb.Map(0, None, Some(&mut ptr))?;
            let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), row_pitch * H as usize);
            let px = |x: usize, y: usize| -> [f32; 4] {
                let off = y * row_pitch + x * 16;
                [
                    f32::from_le_bytes(bytes[off..off + 4].try_into().unwrap()),
                    f32::from_le_bytes(bytes[off + 4..off + 8].try_into().unwrap()),
                    f32::from_le_bytes(bytes[off + 8..off + 12].try_into().unwrap()),
                    f32::from_le_bytes(bytes[off + 12..off + 16].try_into().unwrap()),
                ]
            };
            let res = (px(DRY_X, DRY_Y), px(SUB_X, SUB_Y), px(CLR_X, CLR_Y));
            color_rb.Unmap(0, None);
            res
        };

        let (stencil_dry, stencil_sub, stencil_clr) = if let Some((rb, fp)) = stencil_rb {
            let spitch = fp.Footprint.RowPitch as usize;
            let mut sptr = std::ptr::null_mut();
            // SAFETY: GPU execution finished; stencil readback holds `spitch * H` bytes.
            unsafe {
                rb.Map(0, None, Some(&mut sptr))?;
                let bytes = std::slice::from_raw_parts(sptr.cast::<u8>(), spitch * H as usize);
                let s = |x: usize, y: usize| bytes[y * spitch + x];
                let out = (
                    Some(s(DRY_X, DRY_Y)),
                    Some(s(SUB_X, SUB_Y)),
                    Some(s(CLR_X, CLR_Y)),
                );
                rb.Unmap(0, None);
                out
            }
        } else {
            (None, None, None)
        };

        Ok(Samples {
            dry_rgba,
            sub_rgba,
            clr_rgba,
            stencil_dry,
            stencil_sub,
            stencil_clr,
            tracked_state_at_draw: tracked_planes_at_draw.and_then(|p| p[0]),
            tracked_planes_at_draw,
            messages,
        })
    }

    /// Drives the unmodified production `draw::State::draw` path for Pass 2.
    fn run_production_pass2(
        &self,
        table_srv: bool,
        writable_stencil: bool,
        title_barrier_to_read_psr: bool,
        read_stencil: bool,
    ) -> Result<Samples> {
        let list = self.gpu.new_list()?;
        let mut state = State::default();
        self.record_prefill_clear_and_sand(&mut state, &list)?;

        if title_barrier_to_read_psr {
            // Simulate the title issuing a ResourceBarrier to DEPTH_READ | PIXEL_SHADER_RESOURCE
            // before Pass 2, translated through production `list::push_host_barrier`.
            crate::list::test_transition_barrier(
                &list,
                self.depth_res,
                DEPTH_WRITE,
                DEPTH_READ | PIXEL_SHADER_RESOURCE,
            );
        }

        let dsv_handle = if writable_stencil {
            self.dsv_ro_depth_rw_stencil_handle
        } else {
            self.dsv_ro_both_handle
        };
        let pso = match (table_srv, writable_stencil) {
            (true, true) => self.pso_water_table_rw_stencil.0,
            (true, false) => self.pso_water_table_ro_both.0,
            (false, true) => self.pso_water_direct_rw_stencil.0,
            (false, false) => self.pso_water_direct_ro_both.0,
        };

        state.set_targets(&list, &[self.rtv_handle], dsv_handle);
        if writable_stencil {
            state.set_stencil_ref(&list, 2);
        }
        if table_srv {
            let table_handle = self.view_heap_start + u64::from(SRV_SLOT) * 32;
            state.set_table(false, 0, table_handle);
        } else {
            state.set_constants(false, 0, &[SRV_SLOT], 0);
        }
        state.set_pipeline(pso);
        state.draw(&list, 3, 1, 0, 0);

        let tracked = list.test_tracked_plane_states(self.depth_res);
        let (color_rb, stencil_rb) =
            self.readback_color_and_optional_stencil(&list, read_stencil)?;
        self.finish_and_map(list, tracked, color_rb, stencil_rb)
    }

    /// D1b: Pass 2 (`READ_ONLY_BOTH`) after the title's barriers
    /// `(subresource, before, after)` on the depth texture, drawn by `pso`
    /// with the heap index `slot` in its root constant (no table: the views
    /// it reads are picked from the heap).
    fn run_pass2_after(&self, barriers: &[(u32, u32, u32)], pso: This, slot: u32) -> Result<Samples> {
        let list = self.gpu.new_list()?;
        let mut state = State::default();
        self.record_prefill_clear_and_sand(&mut state, &list)?;
        for &(sub, before, after) in barriers {
            crate::list::test_subresource_barrier(&list, self.depth_res, sub, before, after);
        }
        state.set_targets(&list, &[self.rtv_handle], self.dsv_ro_both_handle);
        state.set_constants(false, 0, &[slot], 0);
        state.set_pipeline(pso);
        state.draw(&list, 3, 1, 0, 0);
        let tracked = list.test_tracked_plane_states(self.depth_res);
        let (color_rb, stencil_rb) = self.readback_color_and_optional_stencil(&list, false)?;
        self.finish_and_map(list, tracked, color_rb, stencil_rb)
    }

    /// Correct-state control: uses per-plane D3D12 barriers so plane 0 (depth)
    /// is in `DEPTH_READ | PIXEL_SHADER_RESOURCE` while plane 1 (stencil) stays
    /// in `DEPTH_WRITE`, then draws Pass 2 with writable-stencil `READ_ONLY_DEPTH`
    /// DSV and reads back both sampled depth values and the written stencil plane.
    fn run_per_plane_control(&self, table_srv: bool) -> Result<Samples> {
        let list = self.gpu.new_list()?;
        let mut state = State::default();
        self.record_prefill_clear_and_sand(&mut state, &list)?;

        let color_tex = crate::resource::host_resource(self.color_res).context("color tex")?;
        let depth_tex = crate::resource::host_resource(self.depth_res).context("depth tex")?;
        let rtv_record = crate::descriptor::rtv_record(self.rtv_handle).context("rtv record")?;
        let rtv = self.gpu.rtv(Some(color_tex), rtv_record.desc().as_ref());
        let dsv = self
            .gpu
            .dsv(depth_tex, Some(&self.dsv_ro_depth_rw_stencil_desc));

        let pso_this = if table_srv {
            self.pso_water_table_rw_stencil.0
        } else {
            self.pso_water_direct_rw_stencil.0
        };
        let hp = crate::pipeline::host_pipeline(pso_this).context("water HostPipeline")?;
        let title_view_heap = crate::descriptor::heap(self.view_heap);
        let host_view_heap = title_view_heap
            .host_arc()
            .context("host view heap")?
            .heap
            .clone();
        let title_samp_heap = crate::descriptor::heap(self.samp_heap);
        let host_samp_heap = title_samp_heap
            .host_arc()
            .context("host sampler heap")?
            .heap
            .clone();

        let user_dwords = [if table_srv { SRV_SLOT * 32 } else { SRV_SLOT }, 0, 0, 0];

        // SAFETY: open command list; live resources; plane 0 moves DEPTH_WRITE ->
        // DEPTH_READ | PIXEL_SHADER_RESOURCE while plane 1 stays DEPTH_WRITE,
        // then plane 0 restores to DEPTH_WRITE so whole-resource tracking stays consistent.
        unsafe {
            list.list.ResourceBarrier(&[subresource_transition(
                depth_tex,
                0,
                D3D12_RESOURCE_STATE_DEPTH_WRITE,
                D3D12_RESOURCE_STATE_DEPTH_READ | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
            )]);
            list.list
                .SetDescriptorHeaps(&[Some(host_view_heap), Some(host_samp_heap)]);
            list.list.SetGraphicsRootSignature(&hp.root);
            list.list.SetPipelineState(&hp.pso);
            list.list
                .SetGraphicsRoot32BitConstants(0, 4, user_dwords.as_ptr().cast(), 0);
            list.list
                .OMSetRenderTargets(1, Some(&rtv), false, Some(&dsv));
            list.list.OMSetStencilRef(2);
            list.list.DrawInstanced(3, 1, 0, 0);
            list.list.ResourceBarrier(&[subresource_transition(
                depth_tex,
                0,
                D3D12_RESOURCE_STATE_DEPTH_READ | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_DEPTH_WRITE,
            )]);
        }

        let (color_rb, stencil_rb) = self.readback_color_and_optional_stencil(&list, true)?;
        self.finish_and_map(
            list,
            Some([Some(DEPTH_READ | PIXEL_SHADER_RESOURCE), Some(DEPTH_WRITE)]),
            color_rb,
            stencil_rb,
        )
    }

    /// Deliberately non-conformant raw draw leaving plane 0 in `DEPTH_WRITE`
    /// while binding `READ_ONLY_DEPTH` (writable stencil) and sampling plane 0.
    fn run_raw_invalid_depth_write_srv(&self) -> Result<Samples> {
        let list = self.gpu.new_list()?;
        let mut state = State::default();
        self.record_prefill_clear_and_sand(&mut state, &list)?;

        let color_tex = crate::resource::host_resource(self.color_res).context("color tex")?;
        let depth_tex = crate::resource::host_resource(self.depth_res).context("depth tex")?;
        let rtv_record = crate::descriptor::rtv_record(self.rtv_handle).context("rtv record")?;
        let rtv = self.gpu.rtv(Some(color_tex), rtv_record.desc().as_ref());
        let dsv = self
            .gpu
            .dsv(depth_tex, Some(&self.dsv_ro_depth_rw_stencil_desc));

        let hp = crate::pipeline::host_pipeline(self.pso_water_table_rw_stencil.0)
            .context("water HostPipeline")?;
        let host_view_heap = crate::descriptor::heap(self.view_heap)
            .host_arc()
            .context("host view heap")?
            .heap
            .clone();
        let host_samp_heap = crate::descriptor::heap(self.samp_heap)
            .host_arc()
            .context("host sampler heap")?
            .heap
            .clone();
        let user_dwords = [SRV_SLOT * 32, 0, 0, 0];

        // SAFETY: intentionally leaves `depth_tex` in DEPTH_WRITE for negative-control validation.
        unsafe {
            list.list
                .SetDescriptorHeaps(&[Some(host_view_heap), Some(host_samp_heap)]);
            list.list.SetGraphicsRootSignature(&hp.root);
            list.list.SetPipelineState(&hp.pso);
            list.list
                .SetGraphicsRoot32BitConstants(0, 4, user_dwords.as_ptr().cast(), 0);
            list.list
                .OMSetRenderTargets(1, Some(&rtv), false, Some(&dsv));
            list.list.OMSetStencilRef(2);
            list.list.DrawInstanced(3, 1, 0, 0);
        }

        let (color_rb, stencil_rb) = self.readback_color_and_optional_stencil(&list, false)?;
        self.finish_and_map(
            list,
            Some([Some(DEPTH_WRITE), Some(DEPTH_WRITE)]),
            color_rb,
            stencil_rb,
        )
    }
}

fn init_gpu(with_gbv: bool) -> Result<(&'static Host, String, &'static str)> {
    if with_gbv {
        enable_gbv_state_tracking_before_host()?;
    }
    let gpu = host().context("no host D3D12 device")?;
    let adapter = expected_adapter(gpu)?;
    let debug = require_debug_layer(gpu)?;
    Ok((gpu, adapter, debug))
}

/// Fast non-GPU unit test covering:
/// - [`depth_plane_states_for`]: read-only planes map to `DEPTH_READ` (NOT
///   unconditional `DEPTH_READ | SHADER_RESOURCE`), plus exact `one_readonly` flag;
/// - [`crate::host::keeps_depth_read_superset`]: Mode 1B superset preservation;
/// - [`srv_plane`], [`crate::resource::format_planes`], and [`crate::host::legal_for_plane`].
#[test]
fn depth_plane_states_and_srv_plane_cover_all_combinations() {
    let ro_d = D3D12_DSV_FLAG_READ_ONLY_DEPTH.0;
    let ro_s = D3D12_DSV_FLAG_READ_ONLY_STENCIL.0;

    // Two-plane D32_FLOAT_S8X24_UINT (20) and D24_UNORM_S8_UINT (45):
    // never unconditionally adds SHADER_RESOURCE (Binding Item #2).
    for fmt in [20, 45] {
        assert_eq!(
            depth_plane_states_for(fmt, 0),
            ([DEPTH_WRITE, DEPTH_WRITE], false)
        );
        assert_eq!(
            depth_plane_states_for(fmt, ro_d),
            ([DEPTH_READ, DEPTH_WRITE], true)
        );
        assert_eq!(
            depth_plane_states_for(fmt, ro_s),
            ([DEPTH_WRITE, DEPTH_READ], true)
        );
        assert_eq!(
            depth_plane_states_for(fmt, ro_d | ro_s),
            ([DEPTH_READ, DEPTH_READ], false)
        );
    }
    // Single-plane D32_FLOAT (40) and D16_UNORM (55): both entries match, never one_readonly.
    for fmt in [40, 55] {
        assert_eq!(
            depth_plane_states_for(fmt, 0),
            ([DEPTH_WRITE, DEPTH_WRITE], false)
        );
        assert_eq!(
            depth_plane_states_for(fmt, ro_d),
            ([DEPTH_READ, DEPTH_READ], false)
        );
        assert_eq!(
            depth_plane_states_for(fmt, ro_d | ro_s),
            ([DEPTH_READ, DEPTH_READ], false)
        );
    }

    // Binding Item #1: Mode 1B read-only superset preservation.
    assert!(crate::host::keeps_depth_read_superset(
        DEPTH_READ | PIXEL_SHADER_RESOURCE,
        DEPTH_READ
    ));
    assert!(crate::host::keeps_depth_read_superset(
        DEPTH_READ | SHADER_RESOURCE,
        DEPTH_READ
    ));
    assert!(crate::host::keeps_depth_read_superset(
        DEPTH_READ | COPY_SOURCE,
        DEPTH_READ
    ));
    assert!(crate::host::keeps_depth_read_superset(
        DEPTH_READ,
        DEPTH_READ
    ));
    assert!(!crate::host::keeps_depth_read_superset(
        DEPTH_WRITE,
        DEPTH_READ
    ));
    assert!(!crate::host::keeps_depth_read_superset(
        PIXEL_SHADER_RESOURCE,
        DEPTH_READ
    ));
    assert!(!crate::host::keeps_depth_read_superset(
        DEPTH_READ | DEPTH_WRITE,
        DEPTH_READ
    ));
    assert!(!crate::host::keeps_depth_read_superset(
        DEPTH_READ | PIXEL_SHADER_RESOURCE,
        DEPTH_WRITE
    ));

    // `depth_read_kept` (VICTORY_DEPTH_READ_SAMPLED, D1b): a read-only state
    // is kept with what it lacks added, never a read bit taken away.
    use crate::host::depth_read_kept as kept;
    // As `keeps_depth_read_superset` for a plain `DEPTH_READ` ask.
    for current in [DEPTH_READ, DEPTH_READ | PIXEL_SHADER_RESOURCE, DEPTH_READ | COPY_SOURCE] {
        assert_eq!(kept(current, DEPTH_READ), Some(current));
    }
    // A stage's bit stands for no other (D1b, review 2): 0xa0 serves a
    // pixel read and is kept as it is; a vertex or mesh read adds 0x40, and
    // a read by both stages needs both bits.
    const NON_PIXEL: u32 = 0x40;
    assert_eq!(kept(DEPTH_READ | PIXEL_SHADER_RESOURCE, DEPTH_READ | PIXEL_SHADER_RESOURCE), Some(DEPTH_READ | PIXEL_SHADER_RESOURCE));
    assert_eq!(kept(DEPTH_READ | PIXEL_SHADER_RESOURCE, DEPTH_READ | NON_PIXEL), Some(DEPTH_READ | SHADER_RESOURCE));
    assert_eq!(kept(DEPTH_READ | NON_PIXEL, DEPTH_READ | PIXEL_SHADER_RESOURCE), Some(DEPTH_READ | SHADER_RESOURCE));
    assert_eq!(kept(DEPTH_READ | NON_PIXEL, DEPTH_READ | NON_PIXEL), Some(DEPTH_READ | NON_PIXEL));
    assert_eq!(kept(DEPTH_READ | PIXEL_SHADER_RESOURCE, DEPTH_READ | SHADER_RESOURCE), Some(DEPTH_READ | SHADER_RESOURCE));
    assert_eq!(kept(DEPTH_READ | NON_PIXEL, DEPTH_READ | SHADER_RESOURCE), Some(DEPTH_READ | SHADER_RESOURCE));
    // Bits missing are added; COPY_SOURCE stays.
    assert_eq!(kept(DEPTH_READ, DEPTH_READ | SHADER_RESOURCE), Some(DEPTH_READ | SHADER_RESOURCE));
    assert_eq!(
        kept(DEPTH_READ | COPY_SOURCE, DEPTH_READ | SHADER_RESOURCE),
        Some(DEPTH_READ | COPY_SOURCE | SHADER_RESOURCE)
    );
    assert_eq!(
        kept(DEPTH_READ | COPY_SOURCE | PIXEL_SHADER_RESOURCE, DEPTH_READ | PIXEL_SHADER_RESOURCE),
        Some(DEPTH_READ | COPY_SOURCE | PIXEL_SHADER_RESOURCE)
    );
    assert_eq!(
        kept(DEPTH_READ | COPY_SOURCE | PIXEL_SHADER_RESOURCE, DEPTH_READ | SHADER_RESOURCE),
        Some(DEPTH_READ | COPY_SOURCE | SHADER_RESOURCE)
    );
    // Not read-only, or no DEPTH_READ: the rule does not apply.
    assert_eq!(kept(DEPTH_WRITE, DEPTH_READ | SHADER_RESOURCE), None);
    assert_eq!(kept(SHADER_RESOURCE, DEPTH_READ | SHADER_RESOURCE), None);
    assert_eq!(kept(DEPTH_READ, DEPTH_WRITE), None);

    // Binding Item #3: only DXGI 19/20/44/45 have two planes.
    for fmt in [19, 20, 44, 45] {
        assert_eq!(crate::resource::format_planes(fmt), 2);
    }
    for fmt in [2, 28, 40, 41, 55, 87] {
        assert_eq!(crate::resource::format_planes(fmt), 1);
    }

    // Binding Item #5: legal_for_plane strips forbidden flags per plane.
    let ds_only = D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0 as u32;
    let ds_deny_sr = (D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL
        | D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
        .0 as u32;
    for plane in [0u8, 1] {
        assert_eq!(
            crate::host::legal_for_plane(ds_only, DEPTH_READ | SHADER_RESOURCE | RENDER_TARGET, plane),
            DEPTH_READ | SHADER_RESOURCE
        );
        assert_eq!(
            crate::host::legal_for_plane(ds_deny_sr, DEPTH_READ | SHADER_RESOURCE, plane),
            DEPTH_READ
        );
    }

    // SRV plane identification: stencil formats (22, 47, 120) -> plane 1; depth / none -> plane 0.
    assert_eq!(srv_plane(None), 0);
    assert_eq!(srv_plane(Some(&[21, 4, 5768, 0, 0, 1, 0, 0, 0, 0])), 0);
    assert_eq!(srv_plane(Some(&[22, 4, 5768, 0, 0, 1, 1, 0, 0, 0])), 1);
    assert_eq!(srv_plane(Some(&[46, 4, 5768, 0, 0, 1, 0, 0, 0, 0])), 0);
    assert_eq!(srv_plane(Some(&[47, 4, 5768, 0, 0, 1, 1, 0, 0, 0])), 1);
    assert_eq!(srv_plane(Some(&[119, 4, 5768, 0, 0, 1, 0, 0, 0, 0])), 0);
    assert_eq!(srv_plane(Some(&[120, 4, 5768, 0, 0, 1, 1, 0, 0, 0])), 1);
}

/// Case 1 (HW, no GBV): Mode 1A — table SRV + `READ_ONLY_DEPTH` (writable stencil)
/// through production `draw::State::draw`.
#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn depth_read_state_table_srv_writable_stencil_hw() -> Result<()> {
    let (gpu, adapter, debug) = init_gpu(false)?;
    let rig = Rig::new(gpu)?;
    let s = rig.run_production_pass2(true, true, false, true)?;
    print_report(
        "Case 1: Mode 1A (table SRV + READ_ONLY_DEPTH writable stencil, production path, no GBV)",
        &adapter,
        debug,
        false,
        &s,
    );
    check_values("Case 1", &s, 2.0)?;
    if crate::host::depth_planes() {
        assert_eq!(
            s.tracked_planes_at_draw,
            Some([Some(DEPTH_READ | SHADER_RESOURCE), Some(DEPTH_WRITE)])
        );
        assert_eq!(s.stencil_dry, Some(1));
        assert_eq!(s.stencil_sub, Some(2));
        assert_eq!(s.stencil_clr, Some(2));
    } else {
        assert_eq!(s.tracked_state_at_draw, Some(DEPTH_WRITE));
    }
    Ok(())
}

/// Case 2 (GBV state tracking ON): Mode 1A — table SRV + `READ_ONLY_DEPTH`
/// (writable stencil) through production `draw::State::draw`.
/// Passes with `VICTORY_DEPTH_PLANES=1` (default); fails conformance with `=0`.
#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn depth_read_state_table_srv_writable_stencil_gbv() -> Result<()> {
    let (gpu, adapter, debug) = init_gpu(true)?;
    let rig = Rig::new(gpu)?;
    let s = rig.run_production_pass2(true, true, false, true)?;
    print_report(
        "Case 2: Mode 1A (table SRV + READ_ONLY_DEPTH writable stencil, production path, GBV ON)",
        &adapter,
        debug,
        true,
        &s,
    );
    check_conformance("Case 2", &s, 2.0)?;
    assert_eq!(
        s.tracked_planes_at_draw,
        Some([Some(DEPTH_READ | SHADER_RESOURCE), Some(DEPTH_WRITE)]),
        "Mode 1A must hold plane0=DEPTH_READ|SHADER_RESOURCE (0xe0), plane1=DEPTH_WRITE (0x10)"
    );
    assert_eq!(s.stencil_dry, Some(1), "dry sand must keep stencil 1");
    assert_eq!(s.stencil_sub, Some(2), "submerged sand must write stencil 2");
    assert_eq!(s.stencil_clr, Some(2), "fast-clear area must write stencil 2");
    Ok(())
}

/// Case 3 (HW, no GBV): Mode 1B — direct SM 6.6 heap index + `READ_ONLY_BOTH`
/// after a title `ResourceBarrier` to `DEPTH_READ | PIXEL_SHADER_RESOURCE`.
#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn depth_read_state_direct_heap_readonly_both_hw() -> Result<()> {
    let (gpu, adapter, debug) = init_gpu(false)?;
    let rig = Rig::new(gpu)?;
    let s = rig.run_production_pass2(false, false, true, false)?;
    print_report(
        "Case 3: Mode 1B (direct heap + READ_ONLY_BOTH after title barrier, production path, no GBV)",
        &adapter,
        debug,
        false,
        &s,
    );
    check_values("Case 3", &s, 3.0)?;
    if crate::host::depth_planes() {
        assert_eq!(
            s.tracked_planes_at_draw,
            Some([
                Some(DEPTH_READ | PIXEL_SHADER_RESOURCE),
                Some(DEPTH_READ | PIXEL_SHADER_RESOURCE),
            ])
        );
    } else {
        assert_eq!(s.tracked_state_at_draw, Some(DEPTH_READ));
    }
    Ok(())
}

/// Case 4 (GBV state tracking ON): Mode 1B — direct SM 6.6 heap index +
/// `READ_ONLY_BOTH` after title barrier to `DEPTH_READ | PIXEL_SHADER_RESOURCE`.
/// Passes with `VICTORY_DEPTH_PLANES=1` (default); fails conformance with `=0`.
#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn depth_read_state_direct_heap_readonly_both_gbv() -> Result<()> {
    let (gpu, adapter, debug) = init_gpu(true)?;
    let rig = Rig::new(gpu)?;
    let s = rig.run_production_pass2(false, false, true, false)?;
    print_report(
        "Case 4: Mode 1B (direct heap + READ_ONLY_BOTH after title barrier, production path, GBV ON)",
        &adapter,
        debug,
        true,
        &s,
    );
    check_conformance("Case 4", &s, 3.0)?;
    assert_eq!(
        s.tracked_planes_at_draw,
        Some([
            Some(DEPTH_READ | PIXEL_SHADER_RESOURCE),
            Some(DEPTH_READ | PIXEL_SHADER_RESOURCE),
        ]),
        "Mode 1B must preserve the title barrier's DEPTH_READ|PIXEL_SHADER_RESOURCE (0xa0) on both planes"
    );
    Ok(())
}

/// Case 5 (GBV state tracking ON): Mode 1A+1B — direct SM 6.6 heap index +
/// `READ_ONLY_DEPTH` (writable stencil) after title barrier.
/// Passes with `VICTORY_DEPTH_PLANES=1` (default); fails conformance with `=0`.
#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn depth_read_state_direct_heap_writable_stencil_gbv() -> Result<()> {
    let (gpu, adapter, debug) = init_gpu(true)?;
    let rig = Rig::new(gpu)?;
    let s = rig.run_production_pass2(false, true, true, true)?;
    print_report(
        "Case 5: Mode 1A+1B (direct heap + READ_ONLY_DEPTH writable stencil, production path, GBV ON)",
        &adapter,
        debug,
        true,
        &s,
    );
    check_conformance("Case 5", &s, 3.0)?;
    assert_eq!(
        s.tracked_planes_at_draw,
        Some([Some(DEPTH_READ | PIXEL_SHADER_RESOURCE), Some(DEPTH_WRITE)]),
        "Mode 1A+1B must keep plane0=DEPTH_READ|PIXEL_SHADER_RESOURCE (0xa0) and plane1=DEPTH_WRITE (0x10)"
    );
    assert_eq!(s.stencil_dry, Some(1), "dry sand must keep stencil 1");
    assert_eq!(s.stencil_sub, Some(2), "submerged sand must write stencil 2");
    assert_eq!(s.stencil_clr, Some(2), "fast-clear area must write stencil 2");
    Ok(())
}

/// Case 6 (Controls, GBV state tracking ON): verifies zero debug errors and exact
/// sampled depth values (plus written stencil `0x02`) for:
/// - Control A: production `draw::State::draw` with table SRV + `READ_ONLY_BOTH`
/// - Control B: per-plane barrier with table SRV + writable stencil
/// - Control C: per-plane barrier with direct heap index + writable stencil
#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn depth_read_state_controls_clean_and_exact() -> Result<()> {
    let (gpu, adapter, debug) = init_gpu(true)?;
    let rig = Rig::new(gpu)?;

    let ctrl_a = rig.run_production_pass2(true, false, false, false)?;
    print_report(
        "Control A: production path (table SRV + READ_ONLY_BOTH, GBV ON)",
        &adapter,
        debug,
        true,
        &ctrl_a,
    );
    assert_eq!(
        ctrl_a.tracked_state_at_draw,
        Some(DEPTH_READ | SHADER_RESOURCE),
        "production table-SRV READ_ONLY_BOTH must hold DEPTH_READ | SHADER_RESOURCE (0xe0)"
    );
    check_conformance("Control A", &ctrl_a, 2.0)?;

    let ctrl_b = rig.run_per_plane_control(true)?;
    print_report(
        "Control B: per-plane barrier (table SRV + writable stencil, GBV ON)",
        &adapter,
        debug,
        true,
        &ctrl_b,
    );
    check_conformance("Control B", &ctrl_b, 2.0)?;
    assert_eq!(ctrl_b.stencil_dry, Some(1), "dry sand must keep stencil 1");
    assert_eq!(ctrl_b.stencil_sub, Some(2), "submerged sand must write stencil 2");
    assert_eq!(ctrl_b.stencil_clr, Some(2), "fast-clear area must write stencil 2");

    let ctrl_c = rig.run_per_plane_control(false)?;
    print_report(
        "Control C: per-plane barrier (direct heap + writable stencil, GBV ON)",
        &adapter,
        debug,
        true,
        &ctrl_c,
    );
    check_conformance("Control C", &ctrl_c, 3.0)?;
    assert_eq!(ctrl_c.stencil_dry, Some(1), "dry sand must keep stencil 1");
    assert_eq!(ctrl_c.stencil_sub, Some(2), "submerged sand must write stencil 2");
    assert_eq!(ctrl_c.stencil_clr, Some(2), "fast-clear area must write stencil 2");
    Ok(())
}

/// Case 7 (Negative control — raw recording, not a production path; GBV ON):
/// proves the harness rejects both a raw invalid `DEPTH_WRITE` + SRV draw (via
/// `check_conformance`) and a corrupted sampled value (via `check_values`).
#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn depth_read_state_negative_control_must_fail() -> Result<()> {
    let (gpu, adapter, debug) = init_gpu(true)?;
    let rig = Rig::new(gpu)?;

    let bad = rig.run_raw_invalid_depth_write_srv()?;
    print_report(
        "Negative Control (raw recording, not a production path): raw invalid DEPTH_WRITE + SRV draw (GBV ON)",
        &adapter,
        debug,
        true,
        &bad,
    );
    let err = check_conformance("Negative Control", &bad, 2.0)
        .expect_err("negative control MUST fail conformance check");
    println!("negative_control_rejected_as_expected: {err}");

    // Also prove the value oracle fails when a fast-cleared pixel leaks the 0.875 prefill.
    let corrupted_sample = Samples {
        dry_rgba: [1.0, 0.25, 0.0, 1.0],
        sub_rgba: [expected_sloped_z(SUB_X), WATER_Z - expected_sloped_z(SUB_X), 2.0, 1.0],
        clr_rgba: [PREFILL_Z, WATER_Z - PREFILL_Z, 2.0, 1.0],
        stencil_dry: None,
        stencil_sub: None,
        stencil_clr: None,
        tracked_state_at_draw: Some(DEPTH_WRITE),
        tracked_planes_at_draw: Some([Some(DEPTH_WRITE), Some(DEPTH_WRITE)]),
        messages: Vec::new(),
    };
    let val_err = check_values("Synthetic Corrupted Value", &corrupted_sample, 2.0)
        .expect_err("value oracle MUST reject leaked 0.875 prefill");
    println!("value_oracle_rejected_as_expected: {val_err}");
    Ok(())
}

/// Case 8 (Multi-draw production 1A, GBV ON — Binding Item #6):
/// Pass 2 binds `READ_ONLY_DEPTH` (writable stencil) and runs:
/// 1) Draw 2a: stencil-writing draw (ref=3) with NO depth SRV (also verifies
///    Binding Item #2: plane 0 moves to `DEPTH_READ` 0x20, NOT `DEPTH_READ|SR` 0xe0);
/// 2) Draw 2b: table-SRV depth read + writable stencil (ref=2);
/// 3) Draw 2c: second table-SRV depth read (checks barriers recorded per draw).
/// Passes with `VICTORY_DEPTH_PLANES=1` (0 GBV errors, 0 barriers on Draw 2c);
/// fails conformance with `VICTORY_DEPTH_PLANES=0` (2 barriers/draw + GBV error).
#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn depth_read_state_multidraw_1a_table_gbv() -> Result<()> {
    let (gpu, adapter, debug) = init_gpu(true)?;
    let rig = Rig::new(gpu)?;
    let list = gpu.new_list()?;
    let mut state = State::default();
    rig.record_prefill_clear_and_sand(&mut state, &list)?;

    state.set_targets(&list, &[rig.rtv_handle], rig.dsv_ro_depth_rw_stencil_handle);
    // Draw 2a: stencil-writing draw BEFORE the depth read (no depth SRV).
    state.set_stencil_ref(&list, 3);
    state.set_pipeline(rig.pso_stencil_only.0);
    state.draw(&list, 3, 1, 0, 0);
    let after_stencil_draw = list.test_tracked_plane_states(rig.depth_res);

    // Draw 2b: table SRV depth read + writable stencil (ref=2).
    let table_handle = rig.view_heap_start + u64::from(SRV_SLOT) * 32;
    state.set_stencil_ref(&list, 2);
    state.set_table(false, 0, table_handle);
    state.set_pipeline(rig.pso_water_table_rw_stencil.0);
    crate::host::test_reset_barriers_recorded();
    state.draw(&list, 3, 1, 0, 0);
    let draw2b_barriers = crate::host::test_barriers_recorded();

    // Draw 2c: steady-state second table SRV depth read in the same pass.
    crate::host::test_reset_barriers_recorded();
    state.draw(&list, 3, 1, 0, 0);
    let draw2c_barriers = crate::host::test_barriers_recorded();
    let tracked = list.test_tracked_plane_states(rig.depth_res);

    let (color_rb, stencil_rb) = rig.readback_color_and_optional_stencil(&list, true)?;
    let s = rig.finish_and_map(list, tracked, color_rb, stencil_rb)?;
    print_report(
        "Case 8: Multi-draw production 1A (stencil write -> table SRV depth read, GBV ON)",
        &adapter,
        debug,
        true,
        &s,
    );
    println!(
        "after_stencil_only_draw={after_stencil_draw:?} draw2b_barriers={draw2b_barriers} draw2c_barriers={draw2c_barriers}"
    );
    check_conformance("Case 8 (Multi-draw 1A)", &s, 2.0)?;
    // (Also with `VICTORY_DEPTH_READ_SAMPLED=1`: no stage of this draw
    // reads a view, so it needs no shader bit.)
    assert_eq!(
        after_stencil_draw,
        Some([Some(DEPTH_READ), Some(DEPTH_WRITE)]),
        "depth-test-only stencil draw must NOT add SHADER_RESOURCE (Item #2)"
    );
    assert_eq!(
        tracked,
        Some([Some(DEPTH_READ | SHADER_RESOURCE), Some(DEPTH_WRITE)])
    );
    assert_eq!(draw2c_barriers, 0, "steady-state Mode 1A draw must record 0 barriers");
    assert_eq!(s.stencil_dry, Some(1));
    assert_eq!(s.stencil_sub, Some(2));
    assert_eq!(s.stencil_clr, Some(2));
    Ok(())
}

/// Case 9 (Multi-draw production 1A+1B direct heap, GBV ON — Binding Items #4 & #6):
/// Title issues a single-plane barrier on plane 0 (`sub0: DEPTH_WRITE -> DEPTH_READ | PSR`)
/// through production `list::push_host_barrier` (verifying Item #4: plane 1 is NOT widened).
/// Pass 2 binds `READ_ONLY_DEPTH` (writable stencil) and runs:
/// 1) Draw 2a: stencil-writing draw (ref=3, no depth SRV) — must keep plane 0 in `0xa0`;
/// 2) Draw 2b: direct SM 6.6 heap index depth read + writable stencil (ref=2).
/// Passes with `VICTORY_DEPTH_PLANES=1` (0 GBV errors, 0 Pass-2 barriers);
/// fails conformance with `VICTORY_DEPTH_PLANES=0`.
#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn depth_read_state_multidraw_1a1b_direct_gbv() -> Result<()> {
    let (gpu, adapter, debug) = init_gpu(true)?;
    let rig = Rig::new(gpu)?;
    let list = gpu.new_list()?;
    let mut state = State::default();
    rig.record_prefill_clear_and_sand(&mut state, &list)?;

    // Single-plane title barrier on plane 0 ONLY (exercises Binding Item #4).
    crate::list::test_subresource_barrier(
        &list,
        rig.depth_res,
        0,
        DEPTH_WRITE,
        DEPTH_READ | PIXEL_SHADER_RESOURCE,
    );
    let after_title_barrier = list.test_tracked_plane_states(rig.depth_res);

    state.set_targets(&list, &[rig.rtv_handle], rig.dsv_ro_depth_rw_stencil_handle);
    crate::host::test_reset_barriers_recorded();
    // Draw 2a: stencil-writing draw BEFORE the direct-indexed depth read.
    state.set_stencil_ref(&list, 3);
    state.set_pipeline(rig.pso_stencil_only.0);
    state.draw(&list, 3, 1, 0, 0);
    let after_stencil_draw = list.test_tracked_plane_states(rig.depth_res);

    // Draw 2b: direct SM 6.6 heap index depth read + writable stencil (ref=2).
    state.set_stencil_ref(&list, 2);
    state.set_constants(false, 0, &[SRV_SLOT], 0);
    state.set_pipeline(rig.pso_water_direct_rw_stencil.0);
    state.draw(&list, 3, 1, 0, 0);
    let pass2_barriers = crate::host::test_barriers_recorded();
    let tracked = list.test_tracked_plane_states(rig.depth_res);

    let (color_rb, stencil_rb) = rig.readback_color_and_optional_stencil(&list, true)?;
    let s = rig.finish_and_map(list, tracked, color_rb, stencil_rb)?;
    print_report(
        "Case 9: Multi-draw production 1A+1B (plane-0 title barrier -> stencil write -> direct heap depth read, GBV ON)",
        &adapter,
        debug,
        true,
        &s,
    );
    println!(
        "after_title_barrier={after_title_barrier:?} after_stencil_draw={after_stencil_draw:?} pass2_barriers={pass2_barriers}"
    );
    check_conformance("Case 9 (Multi-draw 1A+1B)", &s, 3.0)?;
    assert_eq!(
        after_title_barrier,
        Some([Some(DEPTH_READ | PIXEL_SHADER_RESOURCE), Some(DEPTH_WRITE)]),
        "plane-0 title barrier must leave plane 1 in DEPTH_WRITE (Item #4)"
    );
    assert_eq!(
        after_stencil_draw,
        Some([Some(DEPTH_READ | PIXEL_SHADER_RESOURCE), Some(DEPTH_WRITE)]),
        "stencil-only draw must preserve plane 0 superset 0xa0 (Item #1)"
    );
    assert_eq!(pass2_barriers, 0, "Pass 2 draws must record 0 extra barriers");
    assert_eq!(s.stencil_dry, Some(1));
    assert_eq!(s.stencil_sub, Some(2));
    assert_eq!(s.stencil_clr, Some(2));
    Ok(())
}

/// Case 10 (1B from `DEPTH_WRITE` with NO title barrier, GBV ON — Binding Items #2 & #6):
/// Pass 1 writes depth (`DEPTH_WRITE`), NO title barrier is issued, and Pass 2 binds
/// `READ_ONLY_BOTH` with direct heap indexing (`ResourceDescriptorHeap[4]`).
/// Because Binding Item #2 forbids unconditionally adding `SHADER_RESOURCE` on
/// read-only depth planes, production moves the texture `DEPTH_WRITE -> DEPTH_READ`
/// (0x20) only. This case checks both RX 9070 XT sampled values (whether `DEPTH_READ`
/// alone decompresses HTILE or leaks prefill `0.875`) and GBV state validation
/// (`DEPTH_STENCIL_READ(0x5)` error on the missing title barrier).
#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn depth_read_state_1b_no_barrier_gbv() -> Result<()> {
    let (gpu, adapter, debug) = init_gpu(true)?;
    let rig = Rig::new(gpu)?;
    let s = rig.run_production_pass2(false, false, false, false)?;
    print_report(
        "Case 10: Mode 1B from DEPTH_WRITE with NO title barrier (direct heap + READ_ONLY_BOTH, GBV ON)",
        &adapter,
        debug,
        true,
        &s,
    );
    if crate::host::depth_read_sampled() {
        // The fix: both read-only planes readable by the pixel stage (the
        // stage that reads views), the values the true depth, and GBV clean
        // (as cases 15 and 16).
        assert_eq!(
            s.tracked_planes_at_draw,
            Some([Some(DEPTH_READ | PIXEL_SHADER_RESOURCE), Some(DEPTH_READ | PIXEL_SHADER_RESOURCE)]),
            "VICTORY_DEPTH_READ_SAMPLED=1: both read-only planes must be in DEPTH_READ|PSR (0xa0)"
        );
        let errs = error_messages(&s.messages);
        ensure!(errs.is_empty(), "Case 10 (sampled): expected 0 GBV errors, got {}: {errs:?}", errs.len());
        check_values("Case 10 (sampled)", &s, 3.0)?;
        println!("case10_summary: sampled values_exact=true clr_z={} gbv_errors=0", s.clr_rgba[0]);
        return Ok(());
    }
    assert_eq!(
        s.tracked_planes_at_draw,
        Some([Some(DEPTH_READ), Some(DEPTH_READ)]),
        "without a title barrier or table SRV, production must leave plane 0 in DEPTH_READ (0x20), NOT DEPTH_READ|SR (Item #2)"
    );
    let errs = error_messages(&s.messages);
    ensure!(
        !errs.is_empty(),
        "Case 10: expected GBV to report missing title-barrier SHADER_RESOURCE state, got 0 errors"
    );
    let values_ok = check_values("Case 10", &s, 3.0).is_ok();
    println!(
        "case10_summary: values_exact={values_ok} clr_z={} gbv_errors={}",
        s.clr_rgba[0],
        errs.len()
    );
    Ok(())
}

/// Case 11 (Cross-list prelude handoff + partial `ClearDepthStencilView` + copy, GBV ON — Binding Item #5):
/// List 1 ends with `depth_res` in split `[0xe0, 0x10]`.
/// List 2 starts with a stencil-only `ClearDepthStencilView(STENCIL)` (verifying plane 0
/// stays `0xe0` across the list prelude and partial clear!), draws direct-heap water
/// (reading plane 0 in `0xe0` while writing plane 1 in `0x10`), then does a full clear
/// + sand + water, and reads back color + stencil (`COPY_SOURCE`).
#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn depth_read_state_cross_list_and_partial_clear_gbv() -> Result<()> {
    let (gpu, adapter, debug) = init_gpu(true)?;
    let rig = Rig::new(gpu)?;

    // List 1: prefill -> clear -> sand -> table-SRV water (ends in split [0xe0, 0x10]).
    let list1 = gpu.new_list()?;
    let mut state1 = State::default();
    rig.record_prefill_clear_and_sand(&mut state1, &list1)?;
    state1.set_targets(&list1, &[rig.rtv_handle], rig.dsv_ro_depth_rw_stencil_handle);
    state1.set_stencil_ref(&list1, 2);
    state1.set_table(false, 0, rig.view_heap_start + u64::from(SRV_SLOT) * 32);
    state1.set_pipeline(rig.pso_water_table_rw_stencil.0);
    state1.draw(&list1, 3, 1, 0, 0);
    let l1_planes = list1.test_tracked_plane_states(rig.depth_res);
    list1.close();

    // List 2: touches ONLY plane 1 via stencil-only clear (flag 2), then runs a
    // table-SRV draw (plane 0 reconciled by prelude from List 1's 0xe0 -> 0xe0 with 0 barrier!),
    // then full clear + sand + water + stencil readback.
    let list2 = gpu.new_list()?;
    let mut state2 = State::default();
    Rig::viewport_and_scissor(&mut state2, &list2);
    state2.set_heaps(&[rig.view_heap, rig.samp_heap]);
    crate::list::test_clear_dsv(&list2, rig.dsv_write_handle, 2, 0.0, 0);
    let after_partial_clear = list2.test_tracked_plane_states(rig.depth_res);
    state2.set_targets(&list2, &[rig.rtv_handle], rig.dsv_ro_depth_rw_stencil_handle);
    state2.set_stencil_ref(&list2, 2);
    state2.set_table(false, 0, rig.view_heap_start + u64::from(SRV_SLOT) * 32);
    state2.set_pipeline(rig.pso_water_table_rw_stencil.0);
    state2.draw(&list2, 3, 1, 0, 0);

    // Full clear + sand + water again on List 2 (split -> DEPTH_WRITE clear -> split -> COPY_SOURCE).
    rig.record_prefill_clear_and_sand(&mut state2, &list2)?;
    state2.set_targets(&list2, &[rig.rtv_handle], rig.dsv_ro_depth_rw_stencil_handle);
    state2.set_stencil_ref(&list2, 2);
    state2.set_table(false, 0, rig.view_heap_start + u64::from(SRV_SLOT) * 32);
    state2.set_pipeline(rig.pso_water_table_rw_stencil.0);
    state2.draw(&list2, 3, 1, 0, 0);
    let l2_planes = list2.test_tracked_plane_states(rig.depth_res);

    let (color_rb, stencil_rb) = rig.readback_color_and_optional_stencil(&list2, true)?;
    list2.close();

    let _ = drain_messages(gpu);
    gpu.execute(&[&list1, &list2]);
    let messages = drain_messages(gpu);

    let row_pitch = (W * 16) as usize;
    let mut ptr = std::ptr::null_mut();
    let (dry_rgba, sub_rgba, clr_rgba) = unsafe {
        color_rb.Map(0, None, Some(&mut ptr))?;
        let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), row_pitch * H as usize);
        let px = |x: usize, y: usize| -> [f32; 4] {
            let off = y * row_pitch + x * 16;
            [
                f32::from_le_bytes(bytes[off..off + 4].try_into().unwrap()),
                f32::from_le_bytes(bytes[off + 4..off + 8].try_into().unwrap()),
                f32::from_le_bytes(bytes[off + 8..off + 12].try_into().unwrap()),
                f32::from_le_bytes(bytes[off + 12..off + 16].try_into().unwrap()),
            ]
        };
        let res = (px(DRY_X, DRY_Y), px(SUB_X, SUB_Y), px(CLR_X, CLR_Y));
        color_rb.Unmap(0, None);
        res
    };
    let (rb, fp) = stencil_rb.context("stencil readback missing")?;
    let spitch = fp.Footprint.RowPitch as usize;
    let mut sptr = std::ptr::null_mut();
    let (stencil_dry, stencil_sub, stencil_clr) = unsafe {
        rb.Map(0, None, Some(&mut sptr))?;
        let bytes = std::slice::from_raw_parts(sptr.cast::<u8>(), spitch * H as usize);
        let s = |x: usize, y: usize| bytes[y * spitch + x];
        let out = (Some(s(DRY_X, DRY_Y)), Some(s(SUB_X, SUB_Y)), Some(s(CLR_X, CLR_Y)));
        rb.Unmap(0, None);
        out
    };

    let s = Samples {
        dry_rgba,
        sub_rgba,
        clr_rgba,
        stencil_dry,
        stencil_sub,
        stencil_clr,
        tracked_state_at_draw: l2_planes.and_then(|p| p[0]),
        tracked_planes_at_draw: l2_planes,
        messages,
    };
    print_report(
        "Case 11: Cross-list split handoff + stencil-only clear + full clear + copy (GBV ON)",
        &adapter,
        debug,
        true,
        &s,
    );
    println!(
        "list1_end_planes={l1_planes:?} after_stencil_only_clear={after_partial_clear:?} list2_draw_planes={l2_planes:?}"
    );
    check_conformance("Case 11", &s, 2.0)?;
    assert_eq!(l1_planes, Some([Some(DEPTH_READ | SHADER_RESOURCE), Some(DEPTH_WRITE)]));
    assert_eq!(
        after_partial_clear,
        Some([None, Some(DEPTH_WRITE)]),
        "stencil-only ClearDepthStencilView must touch ONLY plane 1"
    );
    assert_eq!(l2_planes, Some([Some(DEPTH_READ | SHADER_RESOURCE), Some(DEPTH_WRITE)]));
    assert_eq!(s.stencil_dry, Some(1));
    assert_eq!(s.stencil_sub, Some(2));
    assert_eq!(s.stencil_clr, Some(2));
    Ok(())
}

/// Case 12 (Cost & Barriers-Per-Draw Benchmark, debug layer OFF — Binding Items #3 & #6):
/// 1) Counts exact barriers recorded per draw (`Rec::barriers`) on:
///    - `mode_1a_pass` (256 draws of Mode 1A table SRV + writable stencil)
///    - `mode_1b_pass` (256 draws of Mode 1B direct heap + `READ_ONLY_BOTH` after title barrier)
///    - `depth_test_only_pass` (256 draws of `READ_ONLY_DEPTH` writable stencil, no depth SRV)
/// 2) Measures CPU per-draw recording cost (median ms & us/draw over 9 rounds x 2,048 draws) on:
///    - `colour_texture_path` (1-plane `R32_FLOAT` SRV through table — Binding Item #3)
///    - `mode_1a_table_pass` (2,048 draws of Mode 1A in one pass)
///    - `common_depth_write` (2,048 depth-write draws)
///    - `alternating` (2,048 alternating depth-write and Mode 1A draws)
#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn depth_read_state_recording_cost() -> Result<()> {
    use std::time::Instant;
    let (gpu, adapter, debug) = init_gpu(false)?;
    let rig = Rig::new(gpu)?;
    const BARRIER_DRAWS: usize = 256;
    const DRAWS: usize = 2048;
    const ROUNDS: usize = 9;
    let depth_table = rig.view_heap_start + u64::from(SRV_SLOT) * 32;
    let color_table = rig.view_heap_start + u64::from(COLOR_SRV_SLOT) * 32;

    // Verify our colour benchmark texture takes the 1-plane zero-cost path (Item #3).
    assert!(
        !crate::resource::host_copy(rig.color_srv_res)
            .context("color_srv host copy")?
            .two_planes(),
        "R32_FLOAT colour texture must be 1-plane (never touches stencil_states)"
    );

    // 1. Exact barrier counts per draw.
    let barriers_1a = {
        let list = gpu.new_list()?;
        let mut state = State::default();
        rig.record_prefill_clear_and_sand(&mut state, &list)?;
        state.set_targets(&list, &[rig.rtv_handle], rig.dsv_ro_depth_rw_stencil_handle);
        state.set_stencil_ref(&list, 2);
        state.set_table(false, 0, depth_table);
        state.set_pipeline(rig.pso_water_table_rw_stencil.0);
        crate::host::test_reset_barriers_recorded();
        for _ in 0..BARRIER_DRAWS {
            state.draw(&list, 3, 1, 0, 0);
        }
        let n = crate::host::test_barriers_recorded();
        list.close();
        gpu.execute(&[&list]);
        n
    };
    let barriers_1b = {
        let list = gpu.new_list()?;
        let mut state = State::default();
        rig.record_prefill_clear_and_sand(&mut state, &list)?;
        crate::list::test_transition_barrier(
            &list,
            rig.depth_res,
            DEPTH_WRITE,
            DEPTH_READ | PIXEL_SHADER_RESOURCE,
        );
        state.set_targets(&list, &[rig.rtv_handle], rig.dsv_ro_both_handle);
        state.set_constants(false, 0, &[SRV_SLOT], 0);
        state.set_pipeline(rig.pso_water_direct_ro_both.0);
        crate::host::test_reset_barriers_recorded();
        for _ in 0..BARRIER_DRAWS {
            state.draw(&list, 3, 1, 0, 0);
        }
        let n = crate::host::test_barriers_recorded();
        list.close();
        gpu.execute(&[&list]);
        n
    };
    let (barriers_test_only, test_only_planes) = {
        let list = gpu.new_list()?;
        let mut state = State::default();
        rig.record_prefill_clear_and_sand(&mut state, &list)?;
        state.set_targets(&list, &[rig.rtv_handle], rig.dsv_ro_depth_rw_stencil_handle);
        state.set_stencil_ref(&list, 3);
        state.set_pipeline(rig.pso_stencil_only.0);
        crate::host::test_reset_barriers_recorded();
        for _ in 0..BARRIER_DRAWS {
            state.draw(&list, 3, 1, 0, 0);
        }
        let n = crate::host::test_barriers_recorded();
        let planes = list.test_tracked_plane_states(rig.depth_res);
        list.close();
        gpu.execute(&[&list]);
        (n, planes)
    };
    println!(
        "BARRIERS VICTORY_DEPTH_PLANES={} ({BARRIER_DRAWS} draws): mode_1a={barriers_1a} ({:.3}/draw); mode_1b={barriers_1b} ({:.3}/draw); depth_test_only={barriers_test_only} ({:.3}/draw, planes={test_only_planes:?})",
        crate::host::depth_planes(),
        barriers_1a as f64 / BARRIER_DRAWS as f64,
        barriers_1b as f64 / BARRIER_DRAWS as f64,
        barriers_test_only as f64 / BARRIER_DRAWS as f64,
    );

    // 2. CPU per-draw recording cost (min / median / max of ROUNDS x DRAWS).
    let mut true_color_ms = Vec::with_capacity(ROUNDS);
    let mut two_plane_ro_ms = Vec::with_capacity(ROUNDS);
    let mut mode1a_ms = Vec::with_capacity(ROUNDS);
    let mut common_ms = Vec::with_capacity(ROUNDS);
    let mut alt_ms = Vec::with_capacity(ROUNDS);

    for round in 0..=ROUNDS {
        // 2a. True colour pass: no DSV bound, 1-plane R32_FLOAT colour texture
        // table SRV (zero depth/stencil state access; with VICTORY_READY_ONCE=0
        // `readable` -> `ensure_srv_state` runs per view per draw).
        let list = gpu.new_list()?;
        let mut state = State::default();
        Rig::viewport_and_scissor(&mut state, &list);
        state.set_heaps(&[rig.view_heap, rig.samp_heap]);
        state.set_targets(&list, &[rig.rtv_handle], 0);
        state.set_table(false, 0, color_table);
        state.set_pipeline(rig.pso_color_no_dsv.0);
        let t0 = Instant::now();
        for _ in 0..DRAWS {
            state.draw(&list, 3, 1, 0, 0);
        }
        let elapsed = t0.elapsed().as_secs_f64() * 1e3;
        list.close();
        gpu.execute(&[&list]);
        if round > 0 {
            true_color_ms.push(elapsed);
        }

        // 2b. Two-plane read-only DSV (`D32_FLOAT_S8X24`) + 1-plane colour table SRV
        // (measures `prepare_draw` two-plane depth target overhead + epoch skip).
        let list = gpu.new_list()?;
        let mut state = State::default();
        Rig::viewport_and_scissor(&mut state, &list);
        state.set_heaps(&[rig.view_heap, rig.samp_heap]);
        state.set_targets(&list, &[rig.rtv_handle], rig.dsv_ro_both_handle);
        state.set_table(false, 0, color_table);
        state.set_pipeline(rig.pso_water_table_ro_both.0);
        let t0 = Instant::now();
        for _ in 0..DRAWS {
            state.draw(&list, 3, 1, 0, 0);
        }
        let elapsed = t0.elapsed().as_secs_f64() * 1e3;
        list.close();
        gpu.execute(&[&list]);
        if round > 0 {
            two_plane_ro_ms.push(elapsed);
        }

        // 2c. Mode 1A pass (table SRV of depth + READ_ONLY_DEPTH writable stencil).
        let list = gpu.new_list()?;
        let mut state = State::default();
        Rig::viewport_and_scissor(&mut state, &list);
        state.set_heaps(&[rig.view_heap, rig.samp_heap]);
        state.set_targets(&list, &[rig.rtv_handle], rig.dsv_ro_depth_rw_stencil_handle);
        state.set_stencil_ref(&list, 2);
        state.set_table(false, 0, depth_table);
        state.set_pipeline(rig.pso_water_table_rw_stencil.0);
        let t0 = Instant::now();
        for _ in 0..DRAWS {
            state.draw(&list, 3, 1, 0, 0);
        }
        let elapsed = t0.elapsed().as_secs_f64() * 1e3;
        list.close();
        gpu.execute(&[&list]);
        if round > 0 {
            mode1a_ms.push(elapsed);
        }

        // 2d. Common depth-write-only draws on a two-plane `D32_FLOAT_S8X24` DSV.
        let list = gpu.new_list()?;
        let mut state = State::default();
        Rig::viewport_and_scissor(&mut state, &list);
        state.set_heaps(&[rig.view_heap, rig.samp_heap]);
        state.set_targets(&list, &[rig.rtv_handle], rig.dsv_write_handle);
        state.set_pipeline(rig.pso_sand.0);
        let t0 = Instant::now();
        for _ in 0..DRAWS {
            state.draw(&list, 6, 1, 0, 0);
        }
        let elapsed = t0.elapsed().as_secs_f64() * 1e3;
        list.close();
        gpu.execute(&[&list]);
        if round > 0 {
            common_ms.push(elapsed);
        }

        // 2e. Alternating depth-write and Mode 1A draws.
        let list = gpu.new_list()?;
        let mut state = State::default();
        Rig::viewport_and_scissor(&mut state, &list);
        state.set_heaps(&[rig.view_heap, rig.samp_heap]);
        state.set_table(false, 0, depth_table);
        let t0 = Instant::now();
        for i in 0..DRAWS {
            if i & 1 == 0 {
                state.set_targets(&list, &[rig.rtv_handle], rig.dsv_write_handle);
                state.set_pipeline(rig.pso_sand.0);
                state.draw(&list, 6, 1, 0, 0);
            } else {
                state.set_targets(&list, &[rig.rtv_handle], rig.dsv_ro_depth_rw_stencil_handle);
                state.set_pipeline(rig.pso_water_table_rw_stencil.0);
                state.draw(&list, 3, 1, 0, 0);
            }
        }
        let elapsed = t0.elapsed().as_secs_f64() * 1e3;
        list.close();
        gpu.execute(&[&list]);
        if round > 0 {
            alt_ms.push(elapsed);
        }
    }

    let stats_us = |v: &mut Vec<f64>| -> (f64, f64, f64) {
        v.sort_by(|a, b| a.total_cmp(b));
        let to_us = |ms: f64| ms * 1e3 / DRAWS as f64;
        (to_us(v[0]), to_us(v[v.len() / 2]), to_us(v[v.len() - 1]))
    };
    let (tc_min, tc_med, tc_max) = stats_us(&mut true_color_ms);
    let (tp_min, tp_med, tp_max) = stats_us(&mut two_plane_ro_ms);
    let (m1a_min, m1a_med, m1a_max) = stats_us(&mut mode1a_ms);
    let (dw_min, dw_med, dw_max) = stats_us(&mut common_ms);
    let (alt_min, alt_med, alt_max) = stats_us(&mut alt_ms);
    let ready_once = super::ready_once();
    println!(
        "COST VICTORY_DEPTH_PLANES={} VICTORY_READY_ONCE={} on {adapter} ({debug}) ({DRAWS} draws, {ROUNDS} rounds, us/draw min/med/max): \
         true_colour_srv_no_dsv={tc_min:.3}/{tc_med:.3}/{tc_max:.3}; \
         two_plane_ro_dsv_table_srv={tp_min:.3}/{tp_med:.3}/{tp_max:.3}; \
         mode_1a_pass={m1a_min:.3}/{m1a_med:.3}/{m1a_max:.3}; \
         common_depth_write={dw_min:.3}/{dw_med:.3}/{dw_max:.3}; \
         alternating={alt_min:.3}/{alt_med:.3}/{alt_max:.3}",
        crate::host::depth_planes(),
        u8::from(ready_once),
    );
    Ok(())
}

/// Case 13 (Cross-list Mode 1B with GBV ON — Review Condition N3):
/// List 1 writes depth and records the title barrier `DEPTH_WRITE -> DEPTH_READ | PSR`.
/// List 2 has NO title barrier and NO table SRV: it binds `READ_ONLY_BOTH` and draws
/// direct SM 6.6 heap-indexed depth SRV (`ResourceDescriptorHeap[4]`).
/// Tests both:
/// - Sub-case A (sequential submissions): List 1 executes before List 2 records,
///   exercising `Vacant` seeding from `copy.state` (`0xa0`).
/// - Sub-case B (same submission): `depth_res` is first reset to `DEPTH_WRITE`,
///   then List 3 and List 4 both record before `gpu.execute(&[&list3, &list4])`,
///   exercising `prelude` preserving `real = 0xa0` via `KEEP_SUPERSET_BIT`.
/// Passes with `VICTORY_DEPTH_PLANES=1` (0 GBV errors, 0 step-down barriers);
/// fails conformance with `VICTORY_DEPTH_PLANES=0`.
#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn depth_read_state_cross_list_1b_gbv() -> Result<()> {
    let (gpu, adapter, debug) = init_gpu(true)?;
    let rig = Rig::new(gpu)?;

    // --- Sub-case A: sequential submission (List 1 executes before List 2 records) ---
    let list1 = gpu.new_list()?;
    let mut state1 = State::default();
    rig.record_prefill_clear_and_sand(&mut state1, &list1)?;
    crate::list::test_transition_barrier(
        &list1,
        rig.depth_res,
        DEPTH_WRITE,
        DEPTH_READ | PIXEL_SHADER_RESOURCE,
    );
    list1.close();
    let _ = drain_messages(gpu);
    gpu.execute(&[&list1]);
    let msgs_a1 = drain_messages(gpu);

    let list2 = gpu.new_list()?;
    let mut state2 = State::default();
    Rig::viewport_and_scissor(&mut state2, &list2);
    state2.set_heaps(&[rig.view_heap, rig.samp_heap]);
    state2.set_targets(&list2, &[rig.rtv_handle], rig.dsv_ro_both_handle);
    state2.set_constants(false, 0, &[SRV_SLOT], 0);
    state2.set_pipeline(rig.pso_water_direct_ro_both.0);
    crate::host::test_reset_barriers_recorded();
    state2.draw(&list2, 3, 1, 0, 0);
    let seq_in_list_barriers = crate::host::test_barriers_recorded();
    let seq_tracked = list2.test_tracked_plane_states(rig.depth_res);
    let (color_rb_a, _) = rig.readback_color_and_optional_stencil(&list2, false)?;
    let mut s_a = rig.finish_and_map(list2, seq_tracked, color_rb_a, None)?;
    s_a.messages.splice(0..0, msgs_a1);
    print_report(
        "Case 13A: Cross-list Mode 1B sequential submission (Vacant seed, GBV ON)",
        &adapter,
        debug,
        true,
        &s_a,
    );
    println!("case13a: seq_in_list_barriers={seq_in_list_barriers} seq_tracked={seq_tracked:?}");
    check_conformance("Case 13A (Cross-list 1B sequential)", &s_a, 3.0)?;
    assert_eq!(
        seq_tracked,
        Some([
            Some(DEPTH_READ | PIXEL_SHADER_RESOURCE),
            Some(DEPTH_READ | PIXEL_SHADER_RESOURCE),
        ]),
        "Case 13A: Vacant insert in List 2 must seed DEPTH_READ|PSR from copy state (N3)"
    );
    assert_eq!(
        seq_in_list_barriers, 0,
        "Case 13A: List 2 draw must record 0 in-list barriers"
    );

    // --- Sub-case B: same submission (List 3 and List 4 both record before execute) ---
    // Reset `depth_res` real state to `DEPTH_WRITE` first so List 4's Vacant
    // insert cannot seed `0xa0` from Sub-case A and must rely on `prelude`.
    let list_reset = gpu.new_list()?;
    crate::list::test_transition_barrier(
        &list_reset,
        rig.depth_res,
        DEPTH_READ | PIXEL_SHADER_RESOURCE,
        DEPTH_WRITE,
    );
    list_reset.close();
    gpu.execute(&[&list_reset]);
    let copy_depth = crate::resource::host_copy(rig.depth_res).context("depth host_copy")?;
    assert_eq!(
        copy_depth.state.load(std::sync::atomic::Ordering::Relaxed),
        DEPTH_WRITE,
        "Case 13B setup: depth_res must start in DEPTH_WRITE before List 3+4 record"
    );

    let list3 = gpu.new_list()?;
    let mut state3 = State::default();
    rig.record_prefill_clear_and_sand(&mut state3, &list3)?;
    crate::list::test_transition_barrier(
        &list3,
        rig.depth_res,
        DEPTH_WRITE,
        DEPTH_READ | PIXEL_SHADER_RESOURCE,
    );
    list3.close();

    // Record List 4 while `copy.state` is still `DEPTH_WRITE` (before List 3 executes).
    let list4 = gpu.new_list()?;
    let mut state4 = State::default();
    Rig::viewport_and_scissor(&mut state4, &list4);
    state4.set_heaps(&[rig.view_heap, rig.samp_heap]);
    state4.set_targets(&list4, &[rig.rtv_handle], rig.dsv_ro_both_handle);
    state4.set_constants(false, 0, &[SRV_SLOT], 0);
    state4.set_pipeline(rig.pso_water_direct_ro_both.0);
    state4.draw(&list4, 3, 1, 0, 0);
    let same_sub_tracked = list4.test_tracked_plane_states(rig.depth_res);
    let (color_rb_b, _) = rig.readback_color_and_optional_stencil(&list4, false)?;
    list4.close();

    let _ = drain_messages(gpu);
    gpu.execute(&[&list3, &list4]);
    let msgs_b = drain_messages(gpu);
    let real_after_b = [
        copy_depth.state.load(std::sync::atomic::Ordering::Relaxed),
        copy_depth
            .stencil_state()
            .load(std::sync::atomic::Ordering::Relaxed),
    ];

    let row_pitch = (W * 16) as usize;
    let mut ptr = std::ptr::null_mut();
    let (dry_rgba, sub_rgba, clr_rgba) = unsafe {
        color_rb_b.Map(0, None, Some(&mut ptr))?;
        let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), row_pitch * H as usize);
        let px = |x: usize, y: usize| -> [f32; 4] {
            let off = y * row_pitch + x * 16;
            [
                f32::from_le_bytes(bytes[off..off + 4].try_into().unwrap()),
                f32::from_le_bytes(bytes[off + 4..off + 8].try_into().unwrap()),
                f32::from_le_bytes(bytes[off + 8..off + 12].try_into().unwrap()),
                f32::from_le_bytes(bytes[off + 12..off + 16].try_into().unwrap()),
            ]
        };
        let res = (px(DRY_X, DRY_Y), px(SUB_X, SUB_Y), px(CLR_X, CLR_Y));
        color_rb_b.Unmap(0, None);
        res
    };
    let s_b = Samples {
        dry_rgba,
        sub_rgba,
        clr_rgba,
        stencil_dry: None,
        stencil_sub: None,
        stencil_clr: None,
        tracked_state_at_draw: same_sub_tracked.and_then(|p| p[0]),
        tracked_planes_at_draw: same_sub_tracked,
        messages: msgs_b,
    };
    print_report(
        "Case 13B: Cross-list Mode 1B same submission (prelude KEEP_SUPERSET_BIT, GBV ON)",
        &adapter,
        debug,
        true,
        &s_b,
    );
    println!("case13b: same_sub_tracked={same_sub_tracked:?} real_after_b=[{:#x}, {:#x}]", real_after_b[0], real_after_b[1]);
    check_conformance("Case 13B (Cross-list 1B same submission)", &s_b, 3.0)?;
    assert_eq!(
        real_after_b,
        [
            DEPTH_READ | PIXEL_SHADER_RESOURCE,
            DEPTH_READ | PIXEL_SHADER_RESOURCE,
        ],
        "Case 13B: prelude must preserve real DEPTH_READ|PSR instead of stepping down to DEPTH_READ (N3)"
    );
    Ok(())
}

/// Case 14 (One-plane D32 with colour twin: read-only draw then twin write in
/// the same list while an earlier list leaves `DEPTH_READ | PSR`, GBV ON —
/// Review Defect B1):
/// List 1 clears a twinned `R32_TYPELESS` (`D32_FLOAT`) depth texture and
/// records a title barrier to `DEPTH_READ | PIXEL_SHADER_RESOURCE` (`0xa0`).
/// Before List 1 executes, List 2 records:
/// 1) a read-only `D32_FLOAT` depth-test draw (creates the `Vacant` entry with
///    `first = DEPTH_READ | KEEP_SUPERSET_BIT`),
/// 2) a twin UAV write (`twin_use(d32, true, true)` -> `twin_copy` ->
///    `settle(depth, COPY_SOURCE)`, followed at `list2.close()` by
///    `twins_to_depth` -> `settle(depth, SHADER_RESOURCE)`).
/// `settle`'s `Occupied` arm must clear `KEEP_SUPERSET_BIT` (and
/// `reconcile_plane_state` checks `last == first`) so List 2's prelude emits
/// `0xa0 -> 0x20` to match List 2's in-list `0x20 -> COPY_SOURCE` barrier and
/// stores `SHADER_RESOURCE` (`0xc0`) — NOT `0xa0` — into `copy.state`.
/// A follow-up List 3 clears `d32_res` from `0xc0` to `DEPTH_WRITE` to confirm
/// the stored post-prelude state matches what the card actually holds.
#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn depth_read_state_twin_settle_after_ro_draw_gbv() -> Result<()> {
    let (gpu, adapter, debug) = init_gpu(true)?;
    let rig = Rig::new(gpu)?;

    // 1-plane `R32_TYPELESS` depth texture with `ALLOW_UNORDERED_ACCESS` so it
    // gets a real colour twin (`resource::twin(d32_res).is_some()`).
    let d32_clear = D3D12_CLEAR_VALUE {
        Format: DXGI_FORMAT_D32_FLOAT,
        Anonymous: D3D12_CLEAR_VALUE_0 {
            DepthStencil: D3D12_DEPTH_STENCIL_VALUE {
                Depth: 0.0,
                Stencil: 0,
            },
        },
    };
    let d32_res = crate::resource::test_create_committed_tex2d(
        u64::from(W),
        H,
        DXGI_FORMAT_R32_TYPELESS.0 as u32, // 39 (1-plane depth family)
        (D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS).0
            as u32,
        DEPTH_WRITE,
        Some(&d32_clear),
    );
    let _d32_guard = ComGuard(d32_res);
    ensure!(
        crate::resource::host_resource(d32_res).is_some(),
        "Case 14: host texture for twinned R32_TYPELESS not created"
    );
    ensure!(
        crate::resource::twin(d32_res).is_some(),
        "Case 14: expected colour twin for R32_TYPELESS with ALLOW_UNORDERED_ACCESS"
    );
    let copy_d32 = crate::resource::host_copy(d32_res).context("Case 14: d32 host_copy")?;
    ensure!(
        !copy_d32.two_planes(),
        "Case 14: R32_TYPELESS must be a 1-plane depth texture"
    );

    let (d32_dsv_heap, d32_dsv_start) = crate::descriptor::test_create_heap(3, 2, 0);
    let _d32_dsv_guard = ComGuard(d32_dsv_heap);
    let d32_write_dsv = d32_dsv_start;
    let d32_ro_dsv = d32_dsv_start + 128;
    let mk_d32_dsv = |flags: D3D12_DSV_FLAGS| D3D12_DEPTH_STENCIL_VIEW_DESC {
        Format: DXGI_FORMAT_D32_FLOAT,
        ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D,
        Flags: flags,
        Anonymous: D3D12_DEPTH_STENCIL_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_DSV { MipSlice: 0 },
        },
    };
    let d32_w_words = as_words6(&mk_d32_dsv(D3D12_DSV_FLAG_NONE));
    let d32_ro_words = as_words6(&mk_d32_dsv(D3D12_DSV_FLAG_READ_ONLY_DEPTH));
    crate::descriptor::create_dsv(std::ptr::null(), d32_res, &d32_w_words, d32_write_dsv);
    crate::descriptor::create_dsv(std::ptr::null(), d32_res, &d32_ro_words, d32_ro_dsv);

    let dxc_path = dxc()?;
    let vs_water = compile(&dxc_path, rig._dir.path(), "vs_b1", VS_WATER, "vs_6_6")?;
    let ps_sand = compile(&dxc_path, rig._dir.path(), "ps_b1", PS_SAND, "ps_6_6")?;
    let s_vs = make_shader("vertex", HwStage::Vs, "1000000000000014", vs_water, vec![], vec![]);
    let s_ps = make_shader("pixel", HwStage::Ps, "1000000000000015", ps_sand, vec![], vec![]);
    let d32_ro_state = test_graphics_state(
        DXGI_FORMAT_R32G32B32A32_FLOAT,
        DXGI_FORMAT_D32_FLOAT,
        true,
        false, // depth write OFF
        D3D12_COMPARISON_FUNC_GREATER_EQUAL,
        false,
        0,
        D3D12_STENCIL_OP_KEEP,
    );
    let pso_d32_ro = make_pipeline(gpu, s_vs, s_ps, d32_ro_state)?;

    // List 1: clear d32_res and leave it in `DEPTH_READ | PIXEL_SHADER_RESOURCE` (`0xa0`).
    let list1 = gpu.new_list()?;
    crate::list::test_clear_dsv(&list1, d32_write_dsv, 1, 0.0, 0);
    crate::list::test_transition_barrier(
        &list1,
        d32_res,
        DEPTH_WRITE,
        DEPTH_READ | PIXEL_SHADER_RESOURCE,
    );
    list1.close();

    // Verify `copy_d32.state` is still `DEPTH_WRITE` before List 2 records so
    // List 2 takes the `Vacant` `KEEP_SUPERSET_BIT` path.
    assert_eq!(
        copy_d32.state.load(std::sync::atomic::Ordering::Relaxed),
        DEPTH_WRITE,
        "Case 14 setup: d32 copy.state must still be DEPTH_WRITE while List 2 records"
    );

    // List 2: read-only depth draw (sets `DEPTH_READ | KEEP_SUPERSET_BIT` and
    // marks twin behind), then twin UAV write (`settle` -> `COPY_SOURCE`, then
    // `twins_to_depth` at close -> `COPY_DEST` -> `SHADER_RESOURCE` `0xc0`).
    let list2 = gpu.new_list()?;
    let mut state2 = State::default();
    Rig::viewport_and_scissor(&mut state2, &list2);
    state2.set_heaps(&[rig.view_heap, rig.samp_heap]);
    state2.set_targets(&list2, &[rig.rtv_handle], d32_ro_dsv);
    state2.set_pipeline(pso_d32_ro.0);
    state2.draw(&list2, 3, 1, 0, 0);
    let after_ro_draw = list2.test_tracked_state(d32_res);
    let keep_after_ro_draw = list2.test_has_keep_superset_bit(d32_res);
    // (Also with `VICTORY_DEPTH_READ_SAMPLED=1`: no stage of the draw
    // reads a view.)
    assert_eq!(after_ro_draw, Some(DEPTH_READ));
    assert_eq!(
        keep_after_ro_draw,
        crate::host::depth_planes(),
        "Case 14: after_ro_draw must carry KEEP_SUPERSET_BIT at default and not at =0"
    );
    ensure!(
        list2.twin_use(d32_res, true, true),
        "Case 14: twin_use(colour=true, write=true) must return true for twinned d32"
    );
    let keep_after_settle = list2.test_has_keep_superset_bit(d32_res);
    assert!(
        !keep_after_settle,
        "Case 14: twin settle must clear KEEP_SUPERSET_BIT (B1)"
    );
    list2.twins_written();
    list2.close();
    let after_close = list2.test_tracked_state(d32_res);

    let _ = drain_messages(gpu);
    gpu.execute(&[&list1, &list2]);
    let msgs_12 = drain_messages(gpu);
    let stored_after_12 = copy_d32.state.load(std::sync::atomic::Ordering::Relaxed);

    // List 3: transition from stored state (`0xc0`) to `DEPTH_WRITE` via clear,
    // verifying the stored post-prelude state matches the card's actual state.
    let list3 = gpu.new_list()?;
    crate::list::test_clear_dsv(&list3, d32_write_dsv, 1, 0.0, 0);
    list3.close();
    gpu.execute(&[&list3]);
    let msgs_3 = drain_messages(gpu);
    let stored_after_3 = copy_d32.state.load(std::sync::atomic::Ordering::Relaxed);

    let errs_12 = error_messages(&msgs_12);
    let errs_3 = error_messages(&msgs_3);
    println!(
        "Case 14 (B1 twin settle after RO draw, GBV ON) on {adapter} ({debug}) VICTORY_DEPTH_PLANES={}: \
         after_ro_draw={after_ro_draw:#x?} after_close={after_close:#x?} \
         stored_after_12={stored_after_12:#x} stored_after_3={stored_after_3:#x} \
         errs_12={} errs_3={}",
        crate::host::depth_planes(),
        errs_12.len(),
        errs_3.len(),
    );
    for m in &errs_12 {
        println!("  err_12: {m}");
    }
    for m in &errs_3 {
        println!("  err_3: {m}");
    }
    ensure!(
        errs_12.is_empty(),
        "Case 14: expected 0 D3D12/GBV errors on List 1+2, got {}: {errs_12:?}",
        errs_12.len()
    );
    ensure!(
        errs_3.is_empty(),
        "Case 14: expected 0 D3D12/GBV errors on follow-up List 3, got {}: {errs_3:?}",
        errs_3.len()
    );
    assert_eq!(
        stored_after_12, SHADER_RESOURCE,
        "Case 14: post-prelude copy.state must be SHADER_RESOURCE (0xc0), not stale 0xa0 (B1)"
    );
    assert_eq!(stored_after_3, DEPTH_WRITE);
    Ok(())
}

/// Retirement by ownership (review finding F2): targets set on a list are held by
/// it from the set on, though no draw follows: the views name the host
/// copies by raw pointer, and the title may release the textures before it
/// executes the list.
#[test]
fn targets_set_without_a_draw_are_held_by_the_list() -> Result<()> {
    let Some(gpu) = host() else {
        return Ok(()); // no host GPU here
    };
    if !crate::host::retire_by_owner() {
        return Ok(()); // `VICTORY_RETIRE_BY_OWNER=0`: nothing is held
    }
    let colour_res = crate::resource::test_create_committed_tex2d(
        16,
        16,
        DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32,
        D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0 as u32,
        RENDER_TARGET,
        None,
    );
    let colour = ComGuard(colour_res);
    let depth_res = crate::resource::test_create_committed_tex2d(
        16,
        16,
        DXGI_FORMAT_R32_TYPELESS.0 as u32,
        D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0 as u32,
        DEPTH_WRITE,
        None,
    );
    let depth = ComGuard(depth_res);
    let colour_copy = crate::resource::host_copy(colour_res).context("colour host copy")?;
    let depth_copy = crate::resource::host_copy(depth_res).context("depth host copy")?;
    let (rtv_heap, rtv_start) = crate::descriptor::test_create_heap(2, 1, 0);
    let _rtv_heap = ComGuard(rtv_heap);
    let (dsv_heap, dsv_start) = crate::descriptor::test_create_heap(3, 1, 0);
    let _dsv_heap = ComGuard(dsv_heap);
    let rtv = D3D12_RENDER_TARGET_VIEW_DESC {
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_RENDER_TARGET_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_RTV { MipSlice: 0, PlaneSlice: 0 },
        },
    };
    crate::descriptor::create_rtv(std::ptr::null(), colour_res, &as_words6(&rtv), rtv_start);
    let dsv = D3D12_DEPTH_STENCIL_VIEW_DESC {
        Format: DXGI_FORMAT_D32_FLOAT,
        ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D,
        Flags: D3D12_DSV_FLAG_NONE,
        Anonymous: D3D12_DEPTH_STENCIL_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_DSV { MipSlice: 0 },
        },
    };
    crate::descriptor::create_dsv(std::ptr::null(), depth_res, &as_words6(&dsv), dsv_start);

    let list = gpu.new_list()?;
    let mut state = State::default();
    state.set_targets(&list, &[rtv_start], dsv_start);
    // The same targets again: the bind cache keeps the first views, held once.
    state.set_targets(&list, &[rtv_start], dsv_start);
    ensure!(list.holds(Arc::as_ptr(&colour_copy) as usize), "the render target is not held");
    ensure!(list.holds(Arc::as_ptr(&depth_copy) as usize), "the depth target is not held");
    let held = [Arc::downgrade(&colour_copy), Arc::downgrade(&depth_copy)];
    drop((colour_copy, depth_copy));
    // The title releases both before it executes the list.
    drop((colour, depth));
    ensure!(held.iter().all(|h| h.upgrade().is_some()), "a target went with the title's release");
    list.close();
    gpu.execute(&[&list]);
    Ok(())
}

/// Case 15 (HW, no GBV; the shoreline): case 10's water pass
/// (Mode 1B: depth tested read-only, read through a view picked from the
/// heap, no title barrier) with `VICTORY_DEPTH_READ_SAMPLED=1`. The plane
/// goes to `DEPTH_READ | SHADER_RESOURCE` and the water reads the sand's
/// depth and the clear's 0.0, not the prefill under the compression.
/// Without the switch the same pass is case 10 (prints the prefill).
/// Run with `VICTORY_DEPTH_READ_SAMPLED=1`.
#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn depth_read_sampled_1b_no_barrier_hw() -> Result<()> {
    ensure!(crate::host::depth_read_sampled(), "run with VICTORY_DEPTH_READ_SAMPLED=1");
    let (gpu, adapter, debug) = init_gpu(false)?;
    let rig = Rig::new(gpu)?;
    let s = rig.run_production_pass2(false, false, false, false)?;
    print_report(
        "Case 15: Mode 1B from DEPTH_WRITE, no title barrier, VICTORY_DEPTH_READ_SAMPLED=1 (no GBV)",
        &adapter,
        debug,
        false,
        &s,
    );
    if crate::host::depth_planes() {
        assert_eq!(
            s.tracked_planes_at_draw,
            Some([Some(DEPTH_READ | PIXEL_SHADER_RESOURCE), Some(DEPTH_READ | PIXEL_SHADER_RESOURCE)]),
            "a read-only plane no declared view reads must be readable by the stage that reads views"
        );
    } else {
        assert_eq!(s.tracked_state_at_draw, Some(DEPTH_READ | PIXEL_SHADER_RESOURCE));
    }
    check_values("Case 15", &s, 3.0)
}

/// Case 16 (GBV state tracking ON): case 15 under GPU-based validation: the
/// error case 10 expects (a shader read of a plane in `DEPTH_READ` alone)
/// is gone, and the values are exact. Run with `VICTORY_DEPTH_READ_SAMPLED=1`.
#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn depth_read_sampled_1b_no_barrier_gbv() -> Result<()> {
    ensure!(crate::host::depth_read_sampled(), "run with VICTORY_DEPTH_READ_SAMPLED=1");
    let (gpu, adapter, debug) = init_gpu(true)?;
    let rig = Rig::new(gpu)?;
    let s = rig.run_production_pass2(false, false, false, false)?;
    print_report(
        "Case 16: Mode 1B from DEPTH_WRITE, no title barrier, VICTORY_DEPTH_READ_SAMPLED=1 (GBV ON)",
        &adapter,
        debug,
        true,
        &s,
    );
    check_conformance("Case 16", &s, 3.0)
}

/// Case 17 (cost, debug layer OFF): the card's time of the step the switch
/// changes, on a `D32_FLOAT_S8X24_UINT` target of `w x h` after a fast clear
/// and a partial clear (compressed planes with values other than the
/// clear's): `DEPTH_WRITE -> DEPTH_READ` and back, against `DEPTH_WRITE ->
/// DEPTH_READ | SHADER_RESOURCE` and back. Timestamps around each barrier,
/// 48 rounds, medians in microseconds. Raw lists: what the card does, not
/// the layer's recording.
#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn depth_read_sampled_transition_cost() -> Result<()> {
    let (gpu, adapter, debug) = init_gpu(false)?;
    const ROUNDS: usize = 48;
    let frequency = gpu.test_timestamp_frequency() as f64;
    println!("Case 17 on {adapter} ({debug}), timestamp frequency {frequency}");
    for (w, h) in [(1280u32, 720u32), (1708, 960), (2560, 1440)] {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(w),
            Height: h,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R32G8X24_TYPELESS,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
            ..Default::default()
        };
        let clear = D3D12_CLEAR_VALUE {
            Format: DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
            Anonymous: D3D12_CLEAR_VALUE_0 {
                DepthStencil: D3D12_DEPTH_STENCIL_VALUE { Depth: 0.0, Stencil: 0 },
            },
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut depth: Option<ID3D12Resource> = None;
        let mut dsv_heap: Option<ID3D12DescriptorHeap> = None;
        let mut queries: Option<ID3D12QueryHeap> = None;
        let stamps = (ROUNDS * 2 * 3) as u32;
        // SAFETY: plain creations on the host device.
        unsafe {
            gpu.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_DEPTH_WRITE,
                Some(&clear),
                &mut depth,
            )?;
            gpu.device.CreateDescriptorHeap(
                &D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
                    NumDescriptors: 1,
                    ..Default::default()
                },
            ).map(|h| dsv_heap = Some(h))?;
            gpu.device.CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                    Count: stamps,
                    NodeMask: 0,
                },
                &mut queries,
            )?;
        }
        let depth = depth.context("depth texture")?;
        let dsv_heap = dsv_heap.context("dsv heap")?;
        let queries = queries.context("query heap")?;
        let readback = make_readback(gpu, u64::from(stamps) * 8)?;
        // SAFETY: a live heap and texture.
        let dsv = unsafe {
            let dsv = dsv_heap.GetCPUDescriptorHandleForHeapStart();
            gpu.device.CreateDepthStencilView(
                &depth,
                Some(&D3D12_DEPTH_STENCIL_VIEW_DESC {
                    Format: DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
                    ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                }),
                dsv,
            );
            dsv
        };
        let list = gpu.new_list()?;
        let l = &list.list;
        let half = RECT { left: 0, top: 0, right: (w / 2) as i32, bottom: h as i32 };
        let mut q = 0u32;
        for _ in 0..ROUNDS {
            for read in [DEPTH_READ, DEPTH_READ | SHADER_RESOURCE] {
                // SAFETY: an open list; live texture, view and query heap.
                unsafe {
                    l.ClearDepthStencilView(dsv, D3D12_CLEAR_FLAG_DEPTH | D3D12_CLEAR_FLAG_STENCIL, 0.0, 0, None);
                    l.ClearDepthStencilView(dsv, D3D12_CLEAR_FLAG_DEPTH, 0.6, 0, Some(&[half]));
                    l.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, q);
                    l.ResourceBarrier(&[crate::host::transition(
                        &depth,
                        D3D12_RESOURCE_STATES(DEPTH_WRITE as i32),
                        D3D12_RESOURCE_STATES(read as i32),
                    )]);
                    l.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, q + 1);
                    l.ResourceBarrier(&[crate::host::transition(
                        &depth,
                        D3D12_RESOURCE_STATES(read as i32),
                        D3D12_RESOURCE_STATES(DEPTH_WRITE as i32),
                    )]);
                    l.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, q + 2);
                }
                q += 3;
            }
        }
        // SAFETY: an open list; the readback holds every stamp.
        unsafe { l.ResolveQueryData(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 0, stamps, &readback, 0) };
        list.close();
        gpu.execute(&[&list]);
        let mut ptr = std::ptr::null_mut();
        // SAFETY: the card is done; the readback holds `stamps` ticks.
        let ticks: Vec<u64> = unsafe {
            readback.Map(0, None, Some(&mut ptr))?;
            let t = std::slice::from_raw_parts(ptr.cast::<u64>(), stamps as usize).to_vec();
            readback.Unmap(0, None);
            t
        };
        let median = |mut v: Vec<f64>| {
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        };
        let us = |a: u64, b: u64| b.saturating_sub(a) as f64 * 1e6 / frequency;
        let mut out = [[Vec::new(), Vec::new()], [Vec::new(), Vec::new()]];
        for (i, three) in ticks.chunks_exact(3).enumerate() {
            let v = i % 2;
            out[v][0].push(us(three[0], three[1]));
            out[v][1].push(us(three[1], three[2]));
        }
        let [[plain_to, plain_back], [sampled_to, sampled_back]] = out.map(|pair| pair.map(median));
        println!(
            "case17 {w}x{h}: to DEPTH_READ {plain_to:.1} us, back {plain_back:.1} us; to DEPTH_READ|SR {sampled_to:.1} us, back {sampled_back:.1} us; extra per step {:.1} us",
            sampled_to + sampled_back - plain_to - plain_back
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// D1b (second review): the shader bit of the stage that reads, and the
// prelude decided by what the list needs. Run with the switch off and on.
// ---------------------------------------------------------------------------

const NON_PIXEL_SHADER_RESOURCE: u32 = 0x40;
const WHOLE: u32 = 0xffff_ffff;

/// The colour readback's three sample pixels (dry, submerged, cleared).
fn read_pixels(rb: &ID3D12Resource) -> Result<[[f32; 4]; 3]> {
    let row_pitch = (W * 16) as usize;
    let mut ptr = std::ptr::null_mut();
    // SAFETY: the card finished; the readback covers `row_pitch * H` bytes.
    unsafe {
        rb.Map(0, None, Some(&mut ptr))?;
        let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), row_pitch * H as usize);
        let px = |x: usize, y: usize| -> [f32; 4] {
            let off = y * row_pitch + x * 16;
            std::array::from_fn(|c| f32::from_le_bytes(bytes[off + 4 * c..off + 4 * c + 4].try_into().unwrap()))
        };
        let out = [px(DRY_X, DRY_Y), px(SUB_X, SUB_Y), px(CLR_X, CLR_Y)];
        rb.Unmap(0, None);
        Ok(out)
    }
}

fn hex_planes(p: Option<[Option<u32>; 2]>) -> String {
    format!("{:x?}", p)
}

/// Case 18 (GBV ON): mixed stages in one list. The title moves the depth to
/// `DEPTH_READ | PIXEL_SHADER_RESOURCE` (0xa0), then a read-only draw whose
/// vertex AND pixel stages read the depth through heap picks. 0xa0 lacks the
/// vertex stage's bit: with the switch the plane must go to 0xe0 (0x40
/// added, nothing removed), GBV clean, values exact. Before D1b's second
/// round (either bit accepted) 0xa0 was kept and GBV reported the vertex
/// read. Off: the title's 0xa0 kept as before (the old rule).
#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn depth_read_sampled_mixed_stages_after_pixel_barrier_gbv() -> Result<()> {
    let (gpu, adapter, debug) = init_gpu(true)?;
    let rig = Rig::new(gpu)?;
    let s = rig.run_pass2_after(
        &[(WHOLE, DEPTH_WRITE, DEPTH_READ | PIXEL_SHADER_RESOURCE)],
        rig.pso_water_mixed_ro_both.0,
        SRV_SLOT,
    )?;
    print_report(
        "Case 18: 0xa0 by the title, then vertex+pixel heap reads (GBV ON)",
        &adapter,
        debug,
        true,
        &s,
    );
    if crate::host::depth_read_sampled() {
        assert_eq!(
            s.tracked_planes_at_draw,
            Some([Some(DEPTH_READ | SHADER_RESOURCE), Some(DEPTH_READ | SHADER_RESOURCE)]),
            "Case 18: a vertex-stage read needs NON_PIXEL_SHADER_RESOURCE added to the title's 0xa0"
        );
        check_conformance("Case 18", &s, 3.0)?;
    } else {
        assert_eq!(
            s.tracked_planes_at_draw,
            Some([Some(DEPTH_READ | PIXEL_SHADER_RESOURCE), Some(DEPTH_READ | PIXEL_SHADER_RESOURCE)]),
            "Case 18 (switch off): the title's 0xa0 kept, as before"
        );
        println!("case18_off: gbv_errors={}", error_messages(&s.messages).len());
    }
    Ok(())
}

/// Case 19 (GBV ON): the title moves the depth to `DEPTH_READ |
/// NON_PIXEL_SHADER_RESOURCE` (0x60), then a read-only draw whose pixel
/// stage reads it through a heap pick. 0x60 lacks the pixel bit: with the
/// switch the plane must go to 0xe0, GBV clean, values exact. Off: 0x60
/// kept, as before.
#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn depth_read_sampled_pixel_read_after_non_pixel_barrier_gbv() -> Result<()> {
    let (gpu, adapter, debug) = init_gpu(true)?;
    let rig = Rig::new(gpu)?;
    let s = rig.run_pass2_after(
        &[(WHOLE, DEPTH_WRITE, DEPTH_READ | NON_PIXEL_SHADER_RESOURCE)],
        rig.pso_water_direct_ro_both.0,
        SRV_SLOT,
    )?;
    print_report(
        "Case 19: 0x60 by the title, then a pixel heap read (GBV ON)",
        &adapter,
        debug,
        true,
        &s,
    );
    if crate::host::depth_read_sampled() {
        assert_eq!(
            s.tracked_planes_at_draw,
            Some([Some(DEPTH_READ | SHADER_RESOURCE), Some(DEPTH_READ | SHADER_RESOURCE)]),
            "Case 19: a pixel-stage read needs PIXEL_SHADER_RESOURCE added to the title's 0x60"
        );
        check_conformance("Case 19", &s, 3.0)?;
    } else {
        assert_eq!(
            s.tracked_planes_at_draw,
            Some([Some(DEPTH_READ | NON_PIXEL_SHADER_RESOURCE), Some(DEPTH_READ | NON_PIXEL_SHADER_RESOURCE)]),
            "Case 19 (switch off): the title's 0x60 kept, as before"
        );
        println!("case19_off: gbv_errors={}", error_messages(&s.messages).len());
    }
    Ok(())
}

/// Cases 20 and 21 (GBV ON): two lists of one submission, and the second
/// executed again without a reset.
/// - List A: prefill, clear, sand, then the title moves the depth to 0x60
///   and closes.
/// - List B, recorded while the depth is still in `DEPTH_WRITE`: a
///   read-only draw whose vertex and pixel stages read the depth through
///   heap picks (the list's first touch: a tagged seed), then an explicit
///   pixel read through a table, which needs no barrier in the list.
/// Case 20: `execute([A, B])`. B's prelude finds 0x60 and must give the
/// plane what B needs (0xe0), not keep 0x60. Case 21: another list A2 that
/// also ends at 0x60, then B again: the same. Both GBV clean, values exact.
/// Off: B's first draw reads in plain `DEPTH_READ` (the D1 defect, GBV
/// errors expected); the explicit read is exact.
#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn depth_read_sampled_two_lists_prelude_needs_gbv() -> Result<()> {
    let (gpu, adapter, debug) = init_gpu(true)?;
    let rig = Rig::new(gpu)?;
    let sampled = crate::host::depth_read_sampled();
    let copy = crate::resource::host_copy(rig.depth_res).context("depth host copy")?;
    let record_a = || -> Result<HostList> {
        let a = gpu.new_list()?;
        let mut sa = State::default();
        rig.record_prefill_clear_and_sand(&mut sa, &a)?;
        crate::list::test_transition_barrier(&a, rig.depth_res, DEPTH_WRITE, DEPTH_READ | NON_PIXEL_SHADER_RESOURCE);
        a.close();
        Ok(a)
    };
    let a = record_a()?;
    ensure!(
        copy.state.load(std::sync::atomic::Ordering::Relaxed) == DEPTH_WRITE,
        "Cases 20-21 setup: the depth must be in DEPTH_WRITE while B records"
    );

    let b = gpu.new_list()?;
    let mut sb = State::default();
    Rig::viewport_and_scissor(&mut sb, &b);
    sb.set_heaps(&[rig.view_heap, rig.samp_heap]);
    sb.set_targets(&b, &[rig.rtv_handle], rig.dsv_ro_both_handle);
    sb.set_constants(false, 0, &[SRV_SLOT], 0);
    sb.set_pipeline(rig.pso_water_mixed_ro_both.0);
    sb.draw(&b, 3, 1, 0, 0);
    let after_implicit = b.test_tracked_plane_states(rig.depth_res);
    crate::host::test_reset_barriers_recorded();
    sb.set_table(false, 0, rig.view_heap_start + u64::from(SRV_SLOT) * 32);
    sb.set_pipeline(rig.pso_water_table_ro_both.0);
    sb.draw(&b, 3, 1, 0, 0);
    let explicit_barriers = crate::host::test_barriers_recorded();
    let after_explicit = b.test_tracked_plane_states(rig.depth_res);
    let (color_rb, _) = rig.readback_color_and_optional_stencil(&b, false)?;
    b.close();

    let mut runs = Vec::new();
    for (label, first) in [("Case 20", a), ("Case 21", record_a()?)] {
        let _ = drain_messages(gpu);
        gpu.execute(&[&first, &b]);
        let messages = drain_messages(gpu);
        let [dry_rgba, sub_rgba, clr_rgba] = read_pixels(&color_rb)?;
        let real = [
            copy.state.load(std::sync::atomic::Ordering::Relaxed),
            copy.stencil_state().load(std::sync::atomic::Ordering::Relaxed),
        ];
        let s = Samples {
            dry_rgba,
            sub_rgba,
            clr_rgba,
            stencil_dry: None,
            stencil_sub: None,
            stencil_clr: None,
            tracked_state_at_draw: after_explicit.and_then(|p| p[0]),
            tracked_planes_at_draw: after_explicit,
            messages,
        };
        print_report(&format!("{label}: A ends at 0x60, B (implicit vertex+pixel, then explicit pixel) (GBV ON)"), &adapter, debug, true, &s);
        println!(
            "{label}: after_implicit={} after_explicit={} explicit_barriers={explicit_barriers} real_after=[{:#x}, {:#x}]",
            hex_planes(after_implicit),
            hex_planes(after_explicit),
            real[0],
            real[1]
        );
        runs.push((label, s, real));
    }
    for (label, s, real) in &runs {
        if sampled {
            check_conformance(label, s, 2.0)?;
            assert_eq!(*real, [DEPTH_READ | SHADER_RESOURCE; 2], "{label}: B's prelude must give the planes 0xe0, not keep 0x60");
        } else {
            check_values(label, s, 2.0)?;
            println!("{label}_off: gbv_errors={}", error_messages(&s.messages).len());
        }
    }
    if sampled {
        assert_eq!(after_implicit, Some([Some(DEPTH_READ | SHADER_RESOURCE); 2]));
        assert_eq!(explicit_barriers, 0, "the explicit pixel read needs no barrier in B (the reviewed path)");
    }
    Ok(())
}

/// Case 22 (GBV ON): the stencil plane on its own. The title moves only the
/// stencil plane (subresource 1) to 0x60; a read-only draw's pixel stage
/// reads the stencil through a heap pick. With the switch the stencil plane
/// must go to 0xe0 (the pixel bit added), the depth plane to 0xa0 (the
/// pixel stage's bit), GBV clean, the stencil read exact (sand 1, cleared
/// 0). Off: [0x20, 0x60], as before.
#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn depth_read_sampled_stencil_plane_gbv() -> Result<()> {
    let (gpu, adapter, debug) = init_gpu(true)?;
    let rig = Rig::new(gpu)?;
    let s = rig.run_pass2_after(
        &[(1, DEPTH_WRITE, DEPTH_READ | NON_PIXEL_SHADER_RESOURCE)],
        rig.pso_stencil_direct_ro_both.0,
        STENCIL_SRV_SLOT,
    )?;
    print_report("Case 22: stencil plane 0x60 by the title, then a pixel heap read of the stencil (GBV ON)", &adapter, debug, true, &s);
    let errs = error_messages(&s.messages);
    if crate::host::depth_read_sampled() {
        assert_eq!(
            s.tracked_planes_at_draw,
            Some([Some(DEPTH_READ | PIXEL_SHADER_RESOURCE), Some(DEPTH_READ | SHADER_RESOURCE)]),
            "Case 22: stencil plane 0x60 + pixel read -> 0xe0; depth plane -> 0xa0"
        );
        ensure!(errs.is_empty(), "Case 22: expected 0 GBV errors, got {}: {errs:?}", errs.len());
        let eps = 1e-4;
        ensure!((s.dry_rgba[0] - 1.0).abs() < eps && (s.dry_rgba[2]).abs() < eps, "Case 22: dry sand overwritten: {:?}", s.dry_rgba);
        ensure!((s.sub_rgba[2] - 5.0).abs() < eps && (s.sub_rgba[0] - 1.0).abs() < eps, "Case 22: submerged stencil read {:?} (want 1, marker 5)", s.sub_rgba);
        ensure!((s.clr_rgba[2] - 5.0).abs() < eps && s.clr_rgba[0].abs() < eps, "Case 22: cleared stencil read {:?} (want 0, marker 5)", s.clr_rgba);
    } else {
        assert_eq!(
            s.tracked_planes_at_draw,
            Some([Some(DEPTH_READ), Some(DEPTH_READ | NON_PIXEL_SHADER_RESOURCE)]),
            "Case 22 (switch off): as before"
        );
        println!("case22_off: gbv_errors={}", errs.len());
    }
    Ok(())
}
