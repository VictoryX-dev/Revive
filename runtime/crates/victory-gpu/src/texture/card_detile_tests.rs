//! A bounded experiment for immutable texture bytes already on the GPU.

use anyhow::{Context, Result, ensure};
use std::{mem::ManuallyDrop, time::Instant};
use victory_formats::texture::{Desc, Dimension, Layout, Swizzle};
use windows::{
    Win32::Graphics::{
        Direct3D12::*,
        Dxgi::Common::{
            DXGI_FORMAT, DXGI_FORMAT_BC1_UNORM, DXGI_FORMAT_BC7_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_SAMPLE_DESC,
        },
    },
    core::s,
};

use crate::host::{Host, host, transition};

// Generate the immutable tiled bytes on the device. The CPU reference uses
// the same integer function to obtain them without an input transfer.
const FILL: &str = r#"
cbuffer Args : register(b0) { uint words; };
RWByteAddressBuffer tiled : register(u0);
[RootSignature("RootConstants(num32BitConstants=1,b0), UAV(u0)")]
[numthreads(256, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= words) return;
    uint value = id.x * 0x9e3779b9u + 0x85ebca6bu;
    value = (value ^ (value >> 16)) * 0x7feb352du;
    tiled.Store(4 * id.x, value ^ (value >> 15));
}
"#;

const DETILE: &str = r#"
cbuffer Args : register(b0) {
    uint width;
    uint height;
    uint element_bytes;
    uint x_table;
    uint y_table;
    uint base;
    uint dst_offset;
    uint dst_pitch;
};
ByteAddressBuffer tiled : register(t0);
ByteAddressBuffer addresses : register(t1);
RWByteAddressBuffer detiled : register(u0);
[RootSignature("RootConstants(num32BitConstants=8,b0), SRV(t0), SRV(t1), UAV(u0)")]
[numthreads(16, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) return;
    uint src = addresses.Load(x_table + 4 * id.x) + addresses.Load(y_table + 4 * id.y) - base;
    uint dst = dst_offset + id.y * dst_pitch + id.x * element_bytes;
    if (element_bytes == 4) {
        detiled.Store(dst, tiled.Load(src));
    } else if (element_bytes == 8) {
        detiled.Store2(dst, tiled.Load2(src));
    } else {
        detiled.Store4(dst, tiled.Load4(src));
    }
}
"#;

struct Kernel {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

impl Kernel {
    fn new(gpu: &Host, source: &str) -> Result<Self> {
        let code = crate::own::compile(source, s!("main"), s!("cs_5_1"))
            .context("compile HLSL with FXC")?;
        // SAFETY: the compiled shader carries its root signature. Both
        // bytecode and root stay live until the pipeline has been created.
        unsafe {
            let root: ID3D12RootSignature = gpu
                .device
                .CreateRootSignature(0, &code)
                .context("create compute root signature")?;
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: ManuallyDrop::new(Some(root.clone())),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: code.as_ptr().cast(),
                    BytecodeLength: code.len(),
                },
                ..Default::default()
            };
            let pso = gpu.device.CreateComputePipelineState(&desc);
            drop(ManuallyDrop::into_inner(desc.pRootSignature));
            Ok(Self {
                root,
                pso: pso.context("create compute pipeline")?,
            })
        }
    }
}

struct Subresources {
    footprints: Vec<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>,
    rows: Vec<u32>,
    row_bytes: Vec<u64>,
    bytes: u64,
}

impl Subresources {
    fn new(gpu: &Host, desc: &D3D12_RESOURCE_DESC) -> Self {
        let count = usize::from(desc.MipLevels);
        let mut footprints = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); count];
        let (mut rows, mut row_bytes, mut bytes) = (vec![0; count], vec![0; count], 0);
        // SAFETY: arrays have exactly one entry per mip; this fixture uses
        // plane zero of a single-slice texture.
        unsafe {
            gpu.device.GetCopyableFootprints(
                desc,
                0,
                count as u32,
                0,
                Some(footprints.as_mut_ptr()),
                Some(rows.as_mut_ptr()),
                Some(row_bytes.as_mut_ptr()),
                Some(&mut bytes),
            );
        }
        Self {
            footprints,
            rows,
            row_bytes,
            bytes,
        }
    }

    fn cpu_detile(&self, layout: &Layout, tiled: &[u8], linear: &mut [u8]) -> Result<()> {
        for (mip, footprint) in self.footprints.iter().enumerate() {
            let offset = footprint.Offset as usize;
            let pitch = footprint.Footprint.RowPitch as usize;
            let span = pitch * self.rows[mip] as usize;
            let end = (offset + span).min(linear.len());
            layout
                .detile(tiled, mip as u32, 0, &mut linear[offset..end], pitch, span)
                .map_err(|error| anyhow::anyhow!("CPU detiling mip {mip}: {error:?}"))?;
        }
        Ok(())
    }

    // Both paths make the texture using the same CopyTextureRegion
    // footprints. Validation reverses the copy into a READBACK buffer.
    fn record_copy(
        &self,
        list: &ID3D12GraphicsCommandList,
        texture: &ID3D12Resource,
        buffer: &ID3D12Resource,
        to_texture: bool,
    ) {
        for (mip, footprint) in self.footprints.iter().enumerate() {
            // SAFETY: the copy descriptions borrow their resource
            // references. Owners stay alive until this list completes.
            unsafe {
                let part = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(texture),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: mip as u32,
                    },
                };
                let linear = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(buffer),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: *footprint,
                    },
                };
                let (to, from) = if to_texture {
                    (&part, &linear)
                } else {
                    (&linear, &part)
                };
                list.CopyTextureRegion(to, 0, 0, 0, from, None);
            }
        }
    }
}

struct Plan {
    table: Vec<u32>,
    mips: Vec<[u32; 8]>,
}

impl Plan {
    fn new(layout: &Layout, dest: &Subresources) -> Result<Self> {
        let desc = layout.desc;
        ensure!(
            desc.dimension == Dimension::Tex2d
                && desc.depth == 1
                && desc.samples == 1
                && !layout.thick
                && !desc.swizzle.xor()
                && layout.addressable()
                && matches!(desc.element_bytes, 4 | 8 | 16),
            "unsupported detile experiment layout"
        );
        ensure!(
            layout.size > 0 && layout.size <= 16 << 20 && dest.bytes > 0 && dest.bytes <= 16 << 20,
            "detile experiment exceeds its source or scratch bound"
        );
        let mut table = Vec::new();
        let mut mips = Vec::new();
        for (i, (mip, dest_fp)) in layout.mips.iter().zip(&dest.footprints).enumerate() {
            let offset = |x, y| -> Result<u32> {
                let at = layout.offset(i as u32, x, y, 0).map_err(|error| {
                    anyhow::anyhow!("source mip {i}, element {x},{y}: {error:?}")
                })?;
                ensure!(at.is_multiple_of(4), "unaligned source element");
                Ok(u32::try_from(at)?)
            };
            let base = offset(0, 0)?;
            let x_table = u32::try_from(table.len() * 4)?;
            let mut max_x = base;
            for x in 0..mip.width {
                let at = offset(x, 0)?;
                max_x = max_x.max(at);
                table.push(at);
            }
            let y_table = u32::try_from(table.len() * 4)?;
            let mut max_y = base;
            for y in 0..mip.height {
                let at = offset(0, y)?;
                max_y = max_y.max(at);
                table.push(at);
            }
            let row_bytes = u64::from(mip.width) * u64::from(desc.element_bytes);
            let dest_end = dest_fp.Offset
                + u64::from(mip.height - 1) * u64::from(dest_fp.Footprint.RowPitch)
                + row_bytes;
            ensure!(
                dest.rows[i] == mip.height
                    && dest.row_bytes[i] == row_bytes
                    && dest_fp.Footprint.Depth == 1
                    && dest_fp.Offset.is_multiple_of(4)
                    && dest_end <= dest.bytes
                    && u64::from(max_x) + u64::from(max_y - base) + u64::from(desc.element_bytes)
                        <= layout.size,
                "mip {i} footprint does not fit"
            );
            mips.push([
                mip.width,
                mip.height,
                desc.element_bytes,
                x_table,
                y_table,
                base,
                u32::try_from(dest_fp.Offset)?,
                dest_fp.Footprint.RowPitch,
            ]);
        }
        ensure!(
            mips.len() == dest.footprints.len() && mips.len() == layout.mips.len(),
            "mip count mismatch"
        );
        Ok(Self { table, mips })
    }
}

struct Timer {
    heap: ID3D12QueryHeap,
    result: ID3D12Resource,
    us_per_tick: f64,
}

impl Timer {
    fn new(gpu: &Host) -> Result<Self> {
        let desc = D3D12_QUERY_HEAP_DESC {
            Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
            Count: 3,
            NodeMask: 0,
        };
        let mut heap = None;
        // SAFETY: this test uses only the host's direct queue for timestamps.
        let frequency = unsafe {
            gpu.device.CreateQueryHeap(&desc, &mut heap)?;
            gpu.queue().GetTimestampFrequency()?
        };
        ensure!(frequency > 0, "timestamp frequency unavailable");
        Ok(Self {
            heap: heap.context("timestamp heap")?,
            result: gpu.read_back_buffer(24).context("timestamp readback")?,
            us_per_tick: 1e6 / frequency as f64,
        })
    }

    fn mark(&self, list: &ID3D12GraphicsCommandList, index: u32) {
        // SAFETY: the fixture holds the query heap and serializes samples.
        unsafe { list.EndQuery(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, index) };
    }

    fn resolve(&self, list: &ID3D12GraphicsCommandList) {
        // SAFETY: each of the three query slots was written by this list.
        unsafe {
            list.ResolveQueryData(
                &self.heap,
                D3D12_QUERY_TYPE_TIMESTAMP,
                0,
                3,
                &self.result,
                0,
            )
        };
    }

    fn elapsed(&self) -> Result<[f64; 2]> {
        let bytes = readback(&self.result, 24)?;
        let tick = |i| u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
        let times = [tick(0), tick(8), tick(16)];
        ensure!(
            times[0] > 0 && times[0] <= times[1] && times[1] <= times[2],
            "invalid GPU timestamps"
        );
        Ok([times[1] - times[0], times[2] - times[1]].map(|ticks| ticks as f64 * self.us_per_tick))
    }
}

fn readback(buffer: &ID3D12Resource, count: usize) -> Result<Vec<u8>> {
    let mut at = std::ptr::null_mut();
    // SAFETY: this fixture waits for queue completion before reading the
    // private readback buffer and requests only its initialized extent.
    unsafe {
        buffer.Map(
            0,
            Some(&D3D12_RANGE {
                Begin: 0,
                End: count,
            }),
            Some(&mut at),
        )?;
        let bytes = std::slice::from_raw_parts(at.cast::<u8>(), count).to_vec();
        buffer.Unmap(0, Some(&D3D12_RANGE::default()));
        Ok(bytes)
    }
}

fn sampled_texture(gpu: &Host, desc: &D3D12_RESOURCE_DESC) -> Result<ID3D12Resource> {
    let mut resource = None;
    // SAFETY: read-only texture with a valid format, dimensions and mip chain.
    unsafe {
        gpu.device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            D3D12_HEAP_FLAG_NONE,
            desc,
            D3D12_RESOURCE_STATE_COMMON,
            None,
            &mut resource,
        )?;
    }
    resource.context("sampled texture")
}

fn generated_bytes(size: u64) -> Result<Vec<u8>> {
    ensure!(size.is_multiple_of(4), "unaligned tiled source");
    let mut bytes = Vec::with_capacity(size as usize);
    for i in 0..u32::try_from(size / 4)? {
        let value = i.wrapping_mul(0x9e3779b9).wrapping_add(0x85ebca6b);
        let value = (value ^ (value >> 16)).wrapping_mul(0x7feb352d);
        bytes.extend_from_slice(&(value ^ (value >> 15)).to_le_bytes());
    }
    Ok(bytes)
}

struct DeviceData {
    tiled: ID3D12Resource,
    axes: ID3D12Resource,
    table_upload_charge: u64,
    table_cpu_us: f64,
    table_fence_us: f64,
    table_copy_us: f64,
    seed_compute_us: f64,
}

fn prepare_device_data(
    gpu: &Host,
    fill: &Kernel,
    timer: &Timer,
    layout: &Layout,
    plan: &Plan,
) -> Result<DeviceData> {
    let tiled = gpu
        .uav_buffer(layout.size)
        .context("resident tiled source")?;
    // Setup only. One transient upload provides the compact address plan.
    // The test requires no upload of the tiled texture payload.
    let start = Instant::now();
    let table_bytes = (plan.table.len() * 4) as u64;
    let axes = gpu.uav_buffer(table_bytes).context("device address plan")?;
    let (upload, at) = gpu
        .upload_buffer(table_bytes)
        .context("upload address plan")?;
    let copy = gpu.new_list()?;
    let l = &copy.list;
    let words = u32::try_from(layout.size / 4)?;
    // SAFETY: mapped upload owns exactly these words. Both default buffers
    // are live; this list produces the source once and makes it read-only
    // to the detile route after the fence.
    unsafe {
        std::ptr::copy_nonoverlapping(plan.table.as_ptr().cast::<u8>(), at, table_bytes as usize);
        timer.mark(l, 0);
        l.ResourceBarrier(&[transition(
            &axes,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )]);
        l.CopyBufferRegion(&axes, 0, &upload, 0, table_bytes);
        l.ResourceBarrier(&[transition(
            &axes,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COMMON,
        )]);
        timer.mark(l, 1);
        l.ResourceBarrier(&[transition(
            &tiled,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )]);
        l.SetComputeRootSignature(&fill.root);
        l.SetPipelineState(&fill.pso);
        l.SetComputeRoot32BitConstant(0, words, 0);
        l.SetComputeRootUnorderedAccessView(1, tiled.GetGPUVirtualAddress());
        l.Dispatch(words.div_ceil(256), 1, 1);
        l.ResourceBarrier(&[transition(
            &tiled,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COMMON,
        )]);
        timer.mark(l, 2);
    }
    timer.resolve(l);
    copy.close();
    let cpu = start.elapsed().as_secs_f64() * 1e6;
    gpu.execute(&[&copy]);
    let fence = start.elapsed().as_secs_f64() * 1e6;
    let [table_copy_us, seed_compute_us] = timer.elapsed()?;
    Ok(DeviceData {
        tiled,
        axes,
        table_upload_charge: allocation(gpu, &upload),
        table_cpu_us: cpu,
        table_fence_us: fence,
        table_copy_us,
        seed_compute_us,
    })
}

fn allocation(gpu: &Host, resource: &ID3D12Resource) -> u64 {
    // SAFETY: use the created resource's description to query required
    // allocation size. This reports a D3D12 allocation requirement.
    unsafe {
        gpu.device
            .GetResourceAllocationInfo(0, &[resource.GetDesc()])
            .SizeInBytes
    }
}

#[derive(Clone, Copy)]
struct Sample {
    cpu_detile_us: f64,
    cpu_prepare_us: f64,
    gpu_compute_us: f64,
    gpu_copy_us: f64,
    fence_us: f64,
}

enum Route<'a> {
    Cpu {
        layout: &'a Layout,
        tiled: &'a [u8],
        staging: &'a ID3D12Resource,
        linear: &'a mut [u8],
    },
    Gpu {
        inputs: &'a DeviceData,
        plan: &'a Plan,
        kernel: &'a Kernel,
        scratch: &'a ID3D12Resource,
    },
}

fn copy_once(
    gpu: &Host,
    footprints: &Subresources,
    texture: &ID3D12Resource,
    timer: &Timer,
    route: Route<'_>,
) -> Result<Sample> {
    let start = Instant::now();
    let list = gpu.new_list()?;
    let l = &list.list;
    let mut cpu_detile_us = 0.0;
    let is_gpu = matches!(route, Route::Gpu { .. });
    timer.mark(l, 0);
    let linear = match route {
        Route::Cpu {
            layout,
            tiled,
            staging,
            linear,
        } => {
            let started = Instant::now();
            footprints.cpu_detile(layout, tiled, linear)?;
            cpu_detile_us = started.elapsed().as_secs_f64() * 1e6;
            staging
        }
        Route::Gpu {
            inputs,
            plan,
            kernel,
            scratch,
        } => {
            // SAFETY: fixed commands over distinct checked footprint
            // rows and GPU-visible source buffers. The scratch transition
            // orders the writes before CopyTextureRegion reads them.
            unsafe {
                l.ResourceBarrier(&[transition(
                    scratch,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
                l.SetComputeRootSignature(&kernel.root);
                l.SetPipelineState(&kernel.pso);
                l.SetComputeRootShaderResourceView(1, inputs.tiled.GetGPUVirtualAddress());
                l.SetComputeRootShaderResourceView(2, inputs.axes.GetGPUVirtualAddress());
                l.SetComputeRootUnorderedAccessView(3, scratch.GetGPUVirtualAddress());
                for args in &plan.mips {
                    l.SetComputeRoot32BitConstants(0, args.len() as u32, args.as_ptr().cast(), 0);
                    l.Dispatch(args[0].div_ceil(16), args[1].div_ceil(8), 1);
                }
                l.ResourceBarrier(&[transition(
                    scratch,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
            }
            scratch
        }
    };
    timer.mark(l, 1);
    // SAFETY: the target has no readers and its initialized mip footprints
    // are fully available in the staging or scratch resource.
    unsafe {
        l.ResourceBarrier(&[transition(
            texture,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )])
    };
    footprints.record_copy(l, texture, linear, true);
    unsafe {
        l.ResourceBarrier(&[transition(
            texture,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COMMON,
        )]);
        if is_gpu {
            l.ResourceBarrier(&[transition(
                linear,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
        }
    }
    timer.mark(l, 2);
    timer.resolve(l);
    list.close();
    let cpu_prepare_us = start.elapsed().as_secs_f64() * 1e6;
    gpu.execute(&[&list]);
    let fence_us = start.elapsed().as_secs_f64() * 1e6;
    let [gpu_compute_us, gpu_copy_us] = timer.elapsed()?;
    Ok(Sample {
        cpu_detile_us,
        cpu_prepare_us,
        gpu_compute_us: if is_gpu { gpu_compute_us } else { 0.0 },
        gpu_copy_us,
        fence_us,
    })
}

fn texture_rows(
    gpu: &Host,
    texture: &ID3D12Resource,
    subresources: &Subresources,
) -> Result<Vec<u8>> {
    let result = gpu
        .read_back_buffer(subresources.bytes)
        .context("texture readback")?;
    let list = gpu.new_list()?;
    let l = &list.list;
    // SAFETY: this validation copy begins after the timed submission and
    // reads only the initialized texture subresources.
    unsafe {
        l.ResourceBarrier(&[transition(
            texture,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )])
    };
    subresources.record_copy(l, texture, &result, false);
    unsafe {
        l.ResourceBarrier(&[transition(
            texture,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_COMMON,
        )])
    };
    list.close();
    gpu.execute(&[&list]);
    readback(&result, subresources.bytes as usize)
}

fn verify_rows(label: &str, other: &[u8], cpu_linear: &[u8], subs: &Subresources) {
    for (mip, footprint) in subs.footprints.iter().enumerate() {
        let pitch = footprint.Footprint.RowPitch as usize;
        let row_bytes = subs.row_bytes[mip] as usize;
        for row in 0..subs.rows[mip] as usize {
            let start = footprint.Offset as usize + row * pitch;
            let end = start + row_bytes;
            // Pitch padding and unused tile bytes are unspecified. Active
            // BC rows are the exact compressed blocks, not decoded colors.
            assert_eq!(
                other[start..end],
                cpu_linear[start..end],
                "{label} mip {mip}, row {row}"
            );
        }
    }
}

fn share_metrics(label: &str, path: &str, samples: &[Sample]) {
    let stat = |find: fn(&Sample) -> f64| {
        let mut v: Vec<f64> = samples.iter().map(find).collect();
        v.sort_by(f64::total_cmp);
        [
            v[v.len().div_ceil(2) - 1],
            v[(v.len() * 95).div_ceil(100) - 1],
        ]
    };
    eprintln!(
        "detile sample {label} {path} n={} p50_p95_us cpu_detile={:.2?} cpu_prepare={:.2?} gpu_compute={:.2?} gpu_copy={:.2?} ready={:.2?}",
        samples.len(),
        stat(|v| v.cpu_detile_us),
        stat(|v| v.cpu_prepare_us),
        stat(|v| v.gpu_compute_us),
        stat(|v| v.gpu_copy_us),
        stat(|v| v.fence_us),
    );
}

#[derive(Clone, Copy)]
struct Case {
    label: &'static str,
    format: DXGI_FORMAT,
    size: [u32; 2],
    mips: u16,
    block: u32,
    element: u32,
    swizzle: Swizzle,
}

fn measure_case(
    gpu: &Host,
    fill: &Kernel,
    detile: &Kernel,
    timer: &Timer,
    case: Case,
) -> Result<()> {
    let [width, height] = case.size;
    let layout = Layout::new(&Desc {
        dimension: Dimension::Tex2d,
        width,
        height,
        depth: 1,
        mips: u32::from(case.mips),
        element_bytes: case.element,
        block: case.block,
        samples: 1,
        swizzle: case.swizzle,
    })
    .map_err(|error| anyhow::anyhow!("{} layout: {error:?}", case.label))?;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(width),
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: case.mips,
        Format: case.format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        ..Default::default()
    };
    let footprints = Subresources::new(gpu, &desc);
    let building = Instant::now();
    let plan = Plan::new(&layout, &footprints)?;
    let build_us = building.elapsed().as_secs_f64() * 1e6;
    let tiled_cpu = generated_bytes(layout.size)?;
    let inputs = prepare_device_data(gpu, fill, timer, &layout, &plan)
        .context("prepare GPU source and address plan")?;
    let scratch = gpu
        .uav_buffer(footprints.bytes.next_multiple_of(4))
        .context("detile scratch")?;
    let (staging, at) = gpu.upload_buffer(footprints.bytes).context("CPU staging")?;
    // SAFETY: the mapping was allocated for the whole footprint. This
    // test overwrites it only after the previous submission has completed.
    let linear = unsafe { std::slice::from_raw_parts_mut(at, footprints.bytes as usize) };
    let cpu_texture = sampled_texture(gpu, &desc).context("create CPU-path texture")?;
    let gpu_texture = sampled_texture(gpu, &desc).context("create GPU-path texture")?;
    const WARMUP: usize = 2;
    const SAMPLES: usize = 21;
    let mut cpu = Vec::new();
    let mut card = Vec::new();
    let mut cpu_run = || {
        copy_once(
            gpu,
            &footprints,
            &cpu_texture,
            timer,
            Route::Cpu {
                layout: &layout,
                tiled: &tiled_cpu,
                staging: &staging,
                linear,
            },
        )
        .context("CPU detile and upload")
    };
    let card_run = || {
        copy_once(
            gpu,
            &footprints,
            &gpu_texture,
            timer,
            Route::Gpu {
                inputs: &inputs,
                plan: &plan,
                kernel: detile,
                scratch: &scratch,
            },
        )
        .context("GPU detile and copy")
    };
    for i in 0..WARMUP + SAMPLES {
        let (cpu_run, card_run) = if i % 2 == 0 {
            (cpu_run()?, card_run()?)
        } else {
            let card = card_run()?;
            (cpu_run()?, card)
        };
        if i >= WARMUP {
            cpu.push(cpu_run);
            card.push(card_run);
        }
    }
    let cpu_back =
        texture_rows(gpu, &cpu_texture, &footprints).context("read back CPU-path texture")?;
    let gpu_back =
        texture_rows(gpu, &gpu_texture, &footprints).context("read back GPU-path texture")?;
    verify_rows("CPU detile plus upload", &cpu_back, linear, &footprints);
    verify_rows("GPU detile plus copy", &gpu_back, linear, &footprints);
    let active_bytes: u64 = footprints
        .rows
        .iter()
        .zip(&footprints.row_bytes)
        .map(|(&rows, &bytes)| u64::from(rows) * bytes)
        .sum();
    eprintln!(
        "detile bytes {} mips={} tail_start={} verified_per_path={} resident_tiled={} extra_tiled_transfer=0 cpu_upload_payload={} cpu_staging_width={} cpu_staging_allocation={} gpu_scratch_width={} gpu_scratch_allocation={} gpu_plan_copy_once={} gpu_plan_allocation={} one_time_staging_allocation={}",
        case.label,
        case.mips,
        layout.first_tail_mip,
        active_bytes,
        layout.size,
        active_bytes,
        unsafe { staging.GetDesc().Width },
        allocation(gpu, &staging),
        unsafe { scratch.GetDesc().Width },
        allocation(gpu, &scratch),
        plan.table.len() * 4,
        allocation(gpu, &inputs.axes),
        inputs.table_upload_charge,
    );
    eprintln!(
        "detile setup {} cpu_plan_build_us={build_us:.2} cpu_plan_upload_and_seed_record_us={:.2} setup_fence_us={:.2} gpu_plan_copy_us={:.2} gpu_fixture_seed_us={:.2}",
        case.label,
        inputs.table_cpu_us,
        inputs.table_fence_us,
        inputs.table_copy_us,
        inputs.seed_compute_us,
    );
    share_metrics(case.label, "cpu", &cpu);
    share_metrics(case.label, "gpu", &card);
    Ok(())
}

#[test]
#[ignore = "hardware experiment for texture data already on the GPU"]
fn resident_gpu_detile_matches_cpu_upload_and_measures_cost() -> Result<()> {
    let gpu = host().context("D3D12 host unavailable")?;
    let fill = Kernel::new(gpu, FILL).context("create tiled source generator")?;
    let detile = Kernel::new(gpu, DETILE).context("create detiling kernel")?;
    let timer = Timer::new(gpu).context("create benchmark GPU timer")?;
    for case in [
        Case {
            label: "rgba8_1021x643",
            format: DXGI_FORMAT_R8G8B8A8_UNORM,
            size: [1021, 643],
            mips: 10,
            block: 1,
            element: 4,
            swizzle: Swizzle::SW_64KB_S,
        },
        Case {
            label: "bc1_1024x768",
            format: DXGI_FORMAT_BC1_UNORM,
            size: [1024, 768],
            mips: 11,
            block: 4,
            element: 8,
            swizzle: Swizzle::SW_4KB_D,
        },
        Case {
            label: "bc7_132x68",
            format: DXGI_FORMAT_BC7_UNORM,
            size: [132, 68],
            mips: 8,
            block: 4,
            element: 16,
            swizzle: Swizzle::SW_256B_S,
        },
        Case {
            label: "bc7_2048x1024",
            format: DXGI_FORMAT_BC7_UNORM,
            size: [2048, 1024],
            mips: 12,
            block: 4,
            element: 16,
            swizzle: Swizzle::SW_64KB_S,
        },
    ] {
        measure_case(gpu, &fill, &detile, &timer, case)
            .with_context(|| format!("texture case {}", case.label))?;
    }
    Ok(())
}
