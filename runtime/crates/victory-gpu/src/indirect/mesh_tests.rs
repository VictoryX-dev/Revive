//! GPU-authored mesh argument records through the production clamp paths.

use super::{Clamp, bound, bound_ahead, open_batch, tests::compile_cs, validate_layout};
use crate::host::{Host, host, transition};
use anyhow::{Context, Result, ensure};
use std::{ffi::c_void, mem::ManuallyDrop, path::Path};
use windows::{
    Win32::{
        Foundation::RECT,
        Graphics::{
            Direct3D12::*,
            Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC},
        },
    },
    core::Interface,
};

const MESH: u32 = D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH.0 as u32;
const STRIDE: u32 = size_of::<D3D12_DISPATCH_MESH_ARGUMENTS>() as u32;
const ARGUMENTS: [[u32; 3]; 9] = [
    [2, 1, 1],
    [2, 0, 0], // X-only producer convention with zero padding
    [2, 0, 0], // Explicit zero-work triplet has the same bytes
    [0, 1, 1],
    [2, 0, 1],
    [2, 1, 0],
    [2, 2, 2],
    [65536, 0, 0],
    [u32::MAX; 3],
];
const BUDGET_RECORDS: usize = 17;
const RECORDS: usize = ARGUMENTS.len() + BUDGET_RECORDS;
const WIDTH: usize = 8;
const HEIGHT: usize = ARGUMENTS.len() + 3;
const ROW_PITCH: u32 = D3D12_TEXTURE_DATA_PITCH_ALIGNMENT;

const MS: &str = r#"
cbuffer Args : register(b0) { uint row; };
struct Vertex { float4 position : SV_Position; };

[RootSignature("RootConstants(num32BitConstants=1, b0)")]
[numthreads(1, 1, 1)]
[outputtopology("triangle")]
void main(uint3 group : SV_GroupID, out vertices Vertex vtx[3], out indices uint3 prims[1]) {
    SetMeshOutputCounts(3, 1);
    uint column = group.x + 2 * group.y + 4 * group.z;
    float2 center = float2((float(column) + 0.5) * 0.25 - 1.0,
                           1.0 - (float(row) + 0.5) / 6.0);
    vtx[0].position = float4(center + float2(-0.1, -0.07), 0.0, 1.0);
    vtx[1].position = float4(center + float2(0.1, -0.07), 0.0, 1.0);
    vtx[2].position = float4(center + float2(0.0, 0.07), 0.0, 1.0);
    prims[0] = uint3(0, 1, 2);
}
"#;

const PS: &str = "float4 main() : SV_Target { return float4(1, 0, 0, 1); }";

#[derive(Clone, Copy, Debug)]
enum Route {
    Single,
    Window,
    Batched,
}

fn compile_dxil(dxc: &Path, dir: &Path, source: &str, profile: &str) -> Result<Vec<u8>> {
    let src = dir.join(format!("{profile}.hlsl"));
    let out = dir.join(format!("{profile}.dxil"));
    std::fs::write(&src, source)?;
    let result = std::process::Command::new(dxc)
        .args(["-nologo", "-T", profile, "-E", "main", "-Fo"])
        .arg(&out)
        .arg(&src)
        .output()?;
    ensure!(
        result.status.success(),
        "DXC {profile}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(std::fs::read(out)?)
}

fn mesh_pipeline(gpu: &Host) -> Result<(ID3D12RootSignature, ID3D12PipelineState)> {
    let dxc = std::env::var_os("VICTORY_PC_DXC")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            victory_shader::emit::validator::Validator::default_path()
                .map(|p| p.with_file_name("dxc.exe"))
        })
        .context("locate the installed PC DXC")?;
    let dir = tempfile::tempdir()?;
    let ms = compile_dxil(&dxc, dir.path(), MS, "ms_6_5")?;
    let ps = compile_dxil(&dxc, dir.path(), PS, "ps_6_5")?;
    let code = |bytes: &[u8]| D3D12_SHADER_BYTECODE {
        pShaderBytecode: bytes.as_ptr().cast(),
        BytecodeLength: bytes.len(),
    };

    #[repr(C, align(8))]
    struct Subobject<T>(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE, T);
    #[repr(C)]
    struct Stream {
        root: Subobject<*mut c_void>,
        ms: Subobject<D3D12_SHADER_BYTECODE>,
        ps: Subobject<D3D12_SHADER_BYTECODE>,
        blend: Subobject<D3D12_BLEND_DESC>,
        mask: Subobject<u32>,
        raster: Subobject<D3D12_RASTERIZER_DESC>,
        depth: Subobject<D3D12_DEPTH_STENCIL_DESC>,
        targets: Subobject<D3D12_RT_FORMAT_ARRAY>,
        samples: Subobject<DXGI_SAMPLE_DESC>,
        topology: Subobject<D3D12_PRIMITIVE_TOPOLOGY_TYPE>,
    }
    let mut blend = D3D12_BLEND_DESC::default();
    blend.RenderTarget[0].RenderTargetWriteMask = 15;
    let mut targets = D3D12_RT_FORMAT_ARRAY {
        NumRenderTargets: 1,
        ..Default::default()
    };
    targets.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
    // SAFETY: the compiled mesh shader includes its root signature. The
    // stream and the complete bytecode live through PSO creation.
    unsafe {
        let root: ID3D12RootSignature = gpu.device.CreateRootSignature(0, &ms)?;
        let device = gpu.device.cast::<ID3D12Device2>()?;
        let mut stream = Stream {
            root: Subobject(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE,
                root.as_raw(),
            ),
            ms: Subobject(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, code(&ms)),
            ps: Subobject(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, code(&ps)),
            blend: Subobject(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, blend),
            mask: Subobject(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, u32::MAX),
            raster: Subobject(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER,
                D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
            ),
            depth: Subobject(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL,
                D3D12_DEPTH_STENCIL_DESC {
                    DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ZERO,
                    DepthFunc: D3D12_COMPARISON_FUNC_ALWAYS,
                    ..Default::default()
                },
            ),
            targets: Subobject(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS,
                targets,
            ),
            samples: Subobject(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC,
                DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
            ),
            topology: Subobject(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY,
                D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            ),
        };
        let pso = device.CreatePipelineState(&D3D12_PIPELINE_STATE_STREAM_DESC {
            SizeInBytes: size_of::<Stream>(),
            pPipelineStateSubobjectStream: (&mut stream as *mut Stream).cast(),
        })?;
        Ok((root, pso))
    }
}

fn argument_writer(gpu: &Host) -> Result<Clamp> {
    let rows = ARGUMENTS
        .iter()
        .map(|&[x, y, z]| format!("uint3({x}u, {y}u, {z}u)"))
        .collect::<Vec<_>>()
        .join(", ");
    Ok(compile_cs(
        &gpu.device,
        &format!(
            r#"
RWByteAddressBuffer args : register(u0);
static const uint3 rows[{}] = {{ {rows} }};
[RootSignature("UAV(u0)")]
[numthreads(1, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {{
    uint3 counts = uint3(65535, 1, 1);
    if (id.x < {}) counts = rows[id.x];
    args.Store3(id.x * 12, counts);
}}
"#,
            ARGUMENTS.len(),
            ARGUMENTS.len()
        ),
    )?)
}

fn readback(buffer: &ID3D12Resource, size: usize) -> Result<Vec<u8>> {
    let mut at = std::ptr::null_mut();
    // SAFETY: the caller has waited for this fixture's copies to a live
    // READBACK buffer of the requested size.
    unsafe {
        buffer.Map(
            0,
            Some(&D3D12_RANGE {
                Begin: 0,
                End: size,
            }),
            Some(&mut at),
        )?;
        let bytes = std::slice::from_raw_parts(at.cast::<u8>(), size).to_vec();
        buffer.Unmap(0, Some(&D3D12_RANGE::default()));
        Ok(bytes)
    }
}

fn clamp_generated_arguments(
    gpu: &Host,
    writer: &Clamp,
    route: Route,
) -> Result<(ID3D12Resource, Vec<u64>)> {
    let list = gpu.new_list()?;
    let l = &list.list;
    let len = u64::from(STRIDE) * RECORDS as u64;
    let input = gpu.uav_buffer(len).context("allocate device arguments")?;
    let results = gpu
        .read_back_buffer(2 * len)
        .context("allocate argument readback")?;
    // SAFETY: the writer covers exactly the argument rows and the input
    // remains alive until the direct command list has completed.
    unsafe {
        l.ResourceBarrier(&[transition(
            &input,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )]);
        l.SetComputeRootSignature(&writer.root);
        l.SetPipelineState(&writer.pso);
        l.SetComputeRootUnorderedAccessView(0, input.GetGPUVirtualAddress());
        l.Dispatch(RECORDS as u32, 1, 1);
        l.ResourceBarrier(&[transition(
            &input,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
    }
    let spec = (MESH, STRIDE, RECORDS as u32);
    let packed_offsets = || {
        (0..RECORDS as u64)
            .map(|row| row * u64::from(STRIDE))
            .collect()
    };
    let (bounded, offsets) = match route {
        Route::Single => (
            bound(&list, (&input, 0), None, spec).context("single clamp")?,
            packed_offsets(),
        ),
        Route::Window => (
            bound_ahead(&list, (&input, 0), spec).context("window clamp")?,
            packed_offsets(),
        ),
        Route::Batched => {
            let (mut table, bounded) =
                open_batch(&list, (1, &input), &[]).context("open mesh batch")?;
            let offsets: Vec<u64> = (0..RECORDS as u64)
                .map(|row| {
                    table
                        .place(1, row * u64::from(STRIDE), MESH)
                        .context("place mesh record in batch")
                })
                .collect::<Result<_>>()?;
            (bounded, offsets)
        }
    };
    // SAFETY: exact records in each scratch allocation. Restore the
    // production scratch state before closing the original host list.
    unsafe {
        l.CopyBufferRegion(&results, 0, &input, 0, len);
        l.ResourceBarrier(&[transition(
            &bounded,
            D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        for (row, &offset) in offsets.iter().enumerate() {
            l.CopyBufferRegion(
                &results,
                len + row as u64 * u64::from(STRIDE),
                &bounded,
                offset,
                u64::from(STRIDE),
            );
        }
        l.ResourceBarrier(&[transition(
            &bounded,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
        )]);
    }
    list.close();
    gpu.execute(&[&list]);
    let bytes = readback(&results, (2 * len) as usize)?;
    let words = |at: usize| {
        std::array::from_fn(|i| {
            let start = at * STRIDE as usize + i * 4;
            u32::from_le_bytes(bytes[start..start + 4].try_into().unwrap())
        })
    };
    let expected = [
        [2, 1, 1],
        [2, 0, 0],
        [2, 0, 0],
        [0, 1, 1],
        [2, 0, 1],
        [2, 1, 0],
        [2, 1, 1],
        [0, 0, 0],
        [0, 0, 0],
    ];
    for (row, (&input, &expected)) in ARGUMENTS.iter().zip(&expected).enumerate() {
        assert_eq!(words(row), input, "{route:?}, unchanged input {row}");
        assert_eq!(
            words(RECORDS + row),
            expected,
            "{route:?}, clamped argument {row}"
        );
    }
    for row in ARGUMENTS.len()..RECORDS {
        // The small preceding dispatches plus the first 16 test records
        // are below the 2^27 thread budget. The 17th cannot fit.
        let expected = if row + 1 == RECORDS {
            [0, 0, 0]
        } else {
            [65535, 1, 1]
        };
        assert_eq!(
            words(row),
            [65535, 1, 1],
            "{route:?}, unchanged budget input {row}"
        );
        assert_eq!(
            words(RECORDS + row),
            expected,
            "{route:?}, budget argument {row}"
        );
    }
    Ok((bounded, offsets))
}

fn mesh_signature(gpu: &Host) -> Result<ID3D12CommandSignature> {
    let argument = D3D12_INDIRECT_ARGUMENT_DESC {
        Type: D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH,
        ..Default::default()
    };
    let signature = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: STRIDE,
        NumArgumentDescs: 1,
        pArgumentDescs: &argument,
        NodeMask: 0,
    };
    let mut result = None;
    // SAFETY: the command signature has one complete argument and changes
    // no root parameters.
    unsafe {
        gpu.device
            .CreateCommandSignature(&signature, None::<&ID3D12RootSignature>, &mut result)
    }?;
    result.context("mesh command signature")
}

fn read_primitives(
    gpu: &Host,
    (root, pso): (&ID3D12RootSignature, &ID3D12PipelineState),
    signature: &ID3D12CommandSignature,
    bounded: &ID3D12Resource,
    offsets: &[u64],
) -> Result<Vec<u8>> {
    let list = gpu.new_list()?;
    let l = list.list.cast::<ID3D12GraphicsCommandList6>()?;
    let rt_desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: WIDTH as u64,
        Height: HEIGHT as u32,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        ..Default::default()
    };
    let size = ROW_PITCH as usize * HEIGHT;
    let result = gpu
        .read_back_buffer(size as u64)
        .context("pixel readback buffer")?;
    // SAFETY: all references, descriptors and optimized clear values name
    // test-owned data or resources that outlive the fence wait.
    unsafe {
        let mut rt: Option<ID3D12Resource> = None;
        gpu.device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            D3D12_HEAP_FLAG_NONE,
            &rt_desc,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            None,
            &mut rt,
        )?;
        let rt = rt.context("mesh render target")?;
        let heap: ID3D12DescriptorHeap =
            gpu.device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 1,
                    ..Default::default()
                })?;
        let target = heap.GetCPUDescriptorHandleForHeapStart();
        gpu.device.CreateRenderTargetView(&rt, None, target);
        l.ClearRenderTargetView(target, &[0.0; 4], None);
        l.OMSetRenderTargets(1, Some(&target), false, None);
        l.RSSetViewports(&[D3D12_VIEWPORT {
            Width: WIDTH as f32,
            Height: HEIGHT as f32,
            MaxDepth: 1.0,
            ..Default::default()
        }]);
        l.RSSetScissorRects(&[RECT {
            left: 0,
            top: 0,
            right: WIDTH as i32,
            bottom: HEIGHT as i32,
        }]);
        l.SetGraphicsRootSignature(root);
        l.SetPipelineState(pso);
        l.ResourceBarrier(&[transition(
            bounded,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
        )]);
        for (row, &offset) in offsets.iter().take(ARGUMENTS.len()).enumerate() {
            // Only dispatch the small or empty records checked in readback.
            l.SetGraphicsRoot32BitConstant(0, row as u32, 0);
            l.ExecuteIndirect(signature, 1, bounded, offset, None, 0);
        }
        // Independent PC controls: full 3D, converted by the known X-only
        // fixture producer, and explicitly zero in both trailing dimensions.
        for (i, [x, y, z]) in [[2, 2, 2], [2, 1, 1], [2, 0, 0]].into_iter().enumerate() {
            l.SetGraphicsRoot32BitConstant(0, (ARGUMENTS.len() + i) as u32, 0);
            l.DispatchMesh(x, y, z);
        }
        l.ResourceBarrier(&[transition(
            &rt,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: ManuallyDrop::new(Some(rt.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: ManuallyDrop::new(Some(result.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: rt_desc.Format,
                        Width: WIDTH as u32,
                        Height: HEIGHT as u32,
                        Depth: 1,
                        RowPitch: ROW_PITCH,
                    },
                },
            },
        };
        l.CopyTextureRegion(&to, 0, 0, 0, &from, None);
        drop(ManuallyDrop::into_inner(to.pResource));
        drop(ManuallyDrop::into_inner(from.pResource));
        list.close();
        gpu.execute(&[&list]);
    }
    readback(&result, size)
}

#[test]
#[ignore = "requires installed DXC and mesh shader hardware"]
fn gpu_generated_indirect_mesh_dimensions_and_budget() -> Result<()> {
    ensure!(validate_layout((MESH, STRIDE, u32::MAX), 0, None).is_none());
    ensure!(validate_layout((MESH, STRIDE - 4, 1), 0, None).is_none());
    let gpu = host().context("D3D12 host unavailable")?;
    ensure!(gpu.mesh_shaders(), "D3D12 mesh shaders unavailable");
    let (root, pso) = mesh_pipeline(gpu)?;
    let writer = argument_writer(gpu)?;
    let signature = mesh_signature(gpu)?;
    for route in [Route::Single, Route::Window, Route::Batched] {
        let (bounded, offsets) = clamp_generated_arguments(gpu, &writer, route)?;
        let pixels = read_primitives(gpu, (&root, &pso), &signature, &bounded, &offsets)?;
        let coverage = [2, 0, 0, 0, 0, 0, 2, 0, 0, 8, 2, 0];
        for (row, &filled) in coverage.iter().enumerate() {
            for col in 0..WIDTH {
                let expected = if col < filled {
                    [255, 0, 0, 255]
                } else {
                    [0; 4]
                };
                let offset = row * ROW_PITCH as usize + col * 4;
                assert_eq!(
                    pixels[offset..offset + 4],
                    expected,
                    "{route:?}, mesh pixel {col}, {row}"
                );
            }
        }
    }
    eprintln!(
        "single, window and batched clamps each verified 26 GPU-written records and 96 mesh pixels"
    );
    Ok(())
}
