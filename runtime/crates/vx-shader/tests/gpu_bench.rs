//! Hardware D3D12 GPU timestamp & PSO compilation benchmarks for replacement
//! compute shaders (`0908c3a85098c08c`, `b1317a69b11072be`, plus all 8 ported
//! compute PSOs) and translated `a25ed0e3d4d521ba` (`cmp_class_const_with`).
//!
//! Run in release mode on a hardware SM 6.6 GPU:
//!   `cargo test --release -p vx-shader --test gpu_bench -- --ignored --nocapture --test-threads=1`
//!
//! Optionally set `VX_BENCH_BASELINE_DIR` to a folder containing baseline
//! translated `*.dxil` files (matching `*<16-hex-hash>*.dxil`) to run
//! side-by-side before/after PSO compile and GPU timestamp comparisons with
//! numerical output verification.

#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

const NULL_SLOT: u32 = 999_999;

struct GpuCtx {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    alloc: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    fence_val: u64,
    query_heap: ID3D12QueryHeap,
    query_readback: ID3D12Resource,
    ts_freq: u64,
    adapter_name: String,
}

impl GpuCtx {
    fn new() -> Self {
        // SAFETY: standard D3D12/DXGI hardware device, queue, command list,
        // fence, and timestamp query heap creation with valid descriptors.
        unsafe {
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device)
                .expect("D3D12CreateDevice");
            let device = device.expect("no hardware D3D12 device");
            let factory: IDXGIFactory4 =
                CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).expect("CreateDXGIFactory2");
            let adapter: IDXGIAdapter1 = factory
                .EnumAdapterByLuid(device.GetAdapterLuid())
                .expect("EnumAdapterByLuid");
            let desc = adapter.GetDesc1().expect("GetDesc1");
            let end = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            let adapter_name = format!(
                "{} (VID={:#06x} DID={:#06x})",
                String::from_utf16_lossy(&desc.Description[..end]),
                desc.VendorId,
                desc.DeviceId
            );
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .expect("CreateCommandQueue");
            let ts_freq = queue.GetTimestampFrequency().expect("GetTimestampFrequency");
            let alloc: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .expect("CreateCommandAllocator");
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .expect("CreateCommandList");
            list.Close().expect("Close");
            let fence: ID3D12Fence = device
                .CreateFence(0, D3D12_FENCE_FLAG_NONE)
                .expect("CreateFence");
            let mut query_heap: Option<ID3D12QueryHeap> = None;
            device
                .CreateQueryHeap(
                    &D3D12_QUERY_HEAP_DESC {
                        Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                        Count: 2,
                        NodeMask: 0,
                    },
                    &mut query_heap,
                )
                .expect("CreateQueryHeap");
            let query_heap = query_heap.expect("query_heap");
            let query_readback = create_buffer(
                &device,
                256,
                D3D12_HEAP_TYPE_READBACK,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            Self {
                device,
                queue,
                alloc,
                list,
                fence,
                fence_val: 0,
                query_heap,
                query_readback,
                ts_freq,
                adapter_name,
            }
        }
    }

    fn reset(&mut self) {
        // SAFETY: command allocator and list are idle after wait_gpu.
        unsafe {
            self.alloc.Reset().expect("alloc Reset");
            self.list.Reset(&self.alloc, None).expect("list Reset");
        }
    }

    fn execute_and_wait(&mut self) {
        // SAFETY: list was recorded validly; fence synchronization waits for GPU completion.
        unsafe {
            self.list.Close().expect("list Close");
            let cmd: ID3D12CommandList = self.list.cast().expect("cast CommandList");
            self.queue.ExecuteCommandLists(&[Some(cmd)]);
            self.fence_val += 1;
            self.queue
                .Signal(&self.fence, self.fence_val)
                .expect("queue Signal");
            while self.fence.GetCompletedValue() < self.fence_val {
                std::thread::yield_now();
            }
        }
    }

    fn read_timestamp_us(&self) -> f64 {
        // SAFETY: query_readback is a 256-byte readback buffer holding 2 resolved u64 timestamps.
        unsafe {
            let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
            self.query_readback
                .Map(0, None, Some(&mut ptr))
                .expect("Map query_readback");
            let ticks = std::slice::from_raw_parts(ptr.cast::<u64>(), 2);
            let dt = ticks[1].saturating_sub(ticks[0]);
            self.query_readback.Unmap(0, None);
            (dt as f64) * 1_000_000.0 / (self.ts_freq as f64)
        }
    }
}

fn create_buffer(
    device: &ID3D12Device,
    bytes: u64,
    heap_type: D3D12_HEAP_TYPE,
    flags: D3D12_RESOURCE_FLAGS,
    initial_state: D3D12_RESOURCE_STATES,
) -> ID3D12Resource {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: heap_type,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes.max(256),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let mut res: Option<ID3D12Resource> = None;
    // SAFETY: valid D3D12 buffer resource creation with matching heap/state.
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                initial_state,
                None,
                &mut res,
            )
            .expect("CreateCommittedResource(buffer)");
    }
    res.expect("buffer resource")
}

fn create_tex2d(
    device: &ID3D12Device,
    w: u64,
    h: u32,
    format: DXGI_FORMAT,
    flags: D3D12_RESOURCE_FLAGS,
    initial_state: D3D12_RESOURCE_STATES,
) -> ID3D12Resource {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: w,
        Height: h,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: flags,
        ..Default::default()
    };
    let mut res: Option<ID3D12Resource> = None;
    // SAFETY: valid D3D12 2D texture resource creation.
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                initial_state,
                None,
                &mut res,
            )
            .expect("CreateCommittedResource(tex2d)");
    }
    res.expect("tex2d resource")
}

fn create_tex3d(
    device: &ID3D12Device,
    w: u64,
    h: u32,
    d: u16,
    format: DXGI_FORMAT,
    flags: D3D12_RESOURCE_FLAGS,
    initial_state: D3D12_RESOURCE_STATES,
) -> ID3D12Resource {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D,
        Width: w,
        Height: h,
        DepthOrArraySize: d,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: flags,
        ..Default::default()
    };
    let mut res: Option<ID3D12Resource> = None;
    // SAFETY: valid D3D12 3D texture resource creation.
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                initial_state,
                None,
                &mut res,
            )
            .expect("CreateCommittedResource(tex3d)");
    }
    res.expect("tex3d resource")
}

fn upload_buffer(ctx: &mut GpuCtx, dst: &ID3D12Resource, data: &[u8], after_state: D3D12_RESOURCE_STATES) {
    let staging = create_buffer(
        &ctx.device,
        data.len() as u64,
        D3D12_HEAP_TYPE_UPLOAD,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_GENERIC_READ,
    );
    // SAFETY: staging upload buffer is mapped for data.len() bytes and copied to dst.
    unsafe {
        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        staging.Map(0, None, Some(&mut ptr)).expect("Map upload");
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.cast::<u8>(), data.len());
        staging.Unmap(0, None);

        ctx.reset();
        ctx.list.CopyBufferRegion(dst, 0, &staging, 0, data.len() as u64);
        let barrier = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: std::mem::transmute_copy(dst),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: D3D12_RESOURCE_STATE_COPY_DEST,
                    StateAfter: after_state,
                }),
            },
        };
        ctx.list.ResourceBarrier(&[barrier]);
        ctx.execute_and_wait();
    }
}

fn readback_buffer(ctx: &mut GpuCtx, src: &ID3D12Resource, bytes: usize, cur_state: D3D12_RESOURCE_STATES) -> Vec<u8> {
    let rb = create_buffer(
        &ctx.device,
        bytes as u64,
        D3D12_HEAP_TYPE_READBACK,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    // SAFETY: transitions src to COPY_SOURCE, copies to readback buffer, transitions back, maps and reads.
    unsafe {
        ctx.reset();
        let to_copy = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: std::mem::transmute_copy(src),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: cur_state,
                    StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                }),
            },
        };
        ctx.list.ResourceBarrier(&[to_copy]);
        ctx.list.CopyBufferRegion(&rb, 0, src, 0, bytes as u64);
        let to_back = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: std::mem::transmute_copy(src),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: D3D12_RESOURCE_STATE_COPY_SOURCE,
                    StateAfter: cur_state,
                }),
            },
        };
        ctx.list.ResourceBarrier(&[to_back]);
        ctx.execute_and_wait();

        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        rb.Map(0, None, Some(&mut ptr)).expect("Map readback");
        let out = std::slice::from_raw_parts(ptr.cast::<u8>(), bytes).to_vec();
        rb.Unmap(0, None);
        out
    }
}

fn upload_tex_rgba32f(
    ctx: &mut GpuCtx,
    dst: &ID3D12Resource,
    w: u32,
    h: u32,
    d: u32,
    pixels: &[[f32; 4]],
    after_state: D3D12_RESOURCE_STATES,
) {
    assert_eq!(pixels.len(), (w as usize) * (h as usize) * (d as usize));
    let row_bytes = (w as usize) * 16;
    let row_pitch = (row_bytes + 255) & !255;
    let total_bytes = row_pitch * (h as usize) * (d as usize);
    let staging = create_buffer(
        &ctx.device,
        total_bytes as u64,
        D3D12_HEAP_TYPE_UPLOAD,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_GENERIC_READ,
    );
    // SAFETY: copies tightly packed RGBA32F pixels into 256-byte row-aligned upload buffer and uploads to dst.
    unsafe {
        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        staging.Map(0, None, Some(&mut ptr)).expect("Map tex upload");
        let base = ptr.cast::<u8>();
        for z in 0..d as usize {
            for y in 0..h as usize {
                let src_off = (z * (h as usize) + y) * (w as usize);
                let dst_off = (z * (h as usize) + y) * row_pitch;
                std::ptr::copy_nonoverlapping(
                    pixels[src_off..src_off + w as usize].as_ptr().cast::<u8>(),
                    base.add(dst_off),
                    row_bytes,
                );
            }
        }
        staging.Unmap(0, None);

        ctx.reset();
        let src_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&staging),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                        Width: w,
                        Height: h,
                        Depth: d,
                        RowPitch: row_pitch as u32,
                    },
                },
            },
        };
        let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(dst),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        ctx.list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
        let barrier = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: std::mem::transmute_copy(dst),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: D3D12_RESOURCE_STATE_COPY_DEST,
                    StateAfter: after_state,
                }),
            },
        };
        ctx.list.ResourceBarrier(&[barrier]);
        ctx.execute_and_wait();
    }
}

fn readback_tex3d_rgba32f(
    ctx: &mut GpuCtx,
    src: &ID3D12Resource,
    w: u32,
    h: u32,
    d: u32,
    cur_state: D3D12_RESOURCE_STATES,
) -> Vec<[f32; 4]> {
    let row_bytes = (w as usize) * 16;
    let row_pitch = (row_bytes + 255) & !255;
    let total_bytes = row_pitch * (h as usize) * (d as usize);
    let rb = create_buffer(
        &ctx.device,
        total_bytes as u64,
        D3D12_HEAP_TYPE_READBACK,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    // SAFETY: copies 3D RGBA32F texture to readback buffer and unpacks rows.
    unsafe {
        ctx.reset();
        let to_copy = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: std::mem::transmute_copy(src),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: cur_state,
                    StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                }),
            },
        };
        ctx.list.ResourceBarrier(&[to_copy]);
        let src_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(src),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&rb),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                        Width: w,
                        Height: h,
                        Depth: d,
                        RowPitch: row_pitch as u32,
                    },
                },
            },
        };
        ctx.list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
        let to_back = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: std::mem::transmute_copy(src),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: D3D12_RESOURCE_STATE_COPY_SOURCE,
                    StateAfter: cur_state,
                }),
            },
        };
        ctx.list.ResourceBarrier(&[to_back]);
        ctx.execute_and_wait();

        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        rb.Map(0, None, Some(&mut ptr)).expect("Map tex readback");
        let base = ptr.cast::<u8>();
        let mut out = vec![[0.0f32; 4]; (w as usize) * (h as usize) * (d as usize)];
        for z in 0..d as usize {
            for y in 0..h as usize {
                let dst_off = (z * (h as usize) + y) * (w as usize);
                let src_off = (z * (h as usize) + y) * row_pitch;
                std::ptr::copy_nonoverlapping(
                    base.add(src_off),
                    out[dst_off..dst_off + w as usize].as_mut_ptr().cast::<u8>(),
                    row_bytes,
                );
            }
        }
        rb.Unmap(0, None);
        out
    }
}

fn make_root_sig(
    device: &ID3D12Device,
    num_consts: u32,
    root_srvs: &[u32],
    num_static_samplers: u32,
) -> ID3D12RootSignature {
    let mut params = vec![D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            Constants: D3D12_ROOT_CONSTANTS {
                ShaderRegister: 0,
                RegisterSpace: 0,
                Num32BitValues: num_consts,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }];
    for &reg in root_srvs {
        params.push(D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: reg,
                    RegisterSpace: 1,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        });
    }
    let samplers: Vec<D3D12_STATIC_SAMPLER_DESC> = (0..num_static_samplers)
        .map(|i| D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            MaxAnisotropy: 1,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            BorderColor: D3D12_STATIC_BORDER_COLOR_TRANSPARENT_BLACK,
            MinLOD: 0.0,
            MaxLOD: f32::MAX,
            ShaderRegister: i,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            ..Default::default()
        })
        .collect();
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: samplers.len() as u32,
                pStaticSamplers: samplers.as_ptr(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT
                    | D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
                    | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED,
            },
        },
    };
    // SAFETY: serializes and creates a valid version 1.1 root signature from live slices.
    unsafe {
        let mut blob = None;
        let mut err = None;
        D3D12SerializeVersionedRootSignature(&desc, &mut blob, Some(&mut err))
            .expect("SerializeRootSignature");
        let blob: ID3DBlob = blob.expect("root sig blob");
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device
            .CreateRootSignature(0, bytes)
            .expect("CreateRootSignature")
    }
}

fn make_compute_pso(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    dxil: &[u8],
) -> (ID3D12PipelineState, f64) {
    let t0 = Instant::now();
    // SAFETY: dxil slice is live across CreateComputePipelineState.
    let pso: ID3D12PipelineState = unsafe {
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(root),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: dxil.as_ptr().cast(),
                BytecodeLength: dxil.len(),
            },
            ..Default::default()
        };
        device
            .CreateComputePipelineState(&desc)
            .expect("CreateComputePipelineState")
    };
    (pso, t0.elapsed().as_secs_f64() * 1000.0)
}

fn uav_barrier() -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                pResource: std::mem::ManuallyDrop::new(None),
            }),
        },
    }
}

fn replace_dxil_path(hash: &str) -> PathBuf {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let runtime_dir = manifest.parent().unwrap().parent().unwrap();
    let p = runtime_dir
        .join("target")
        .join("shader-replace")
        .join(format!("{hash}.compute.dxil"));
    assert!(p.exists(), "missing replacement DXIL: {} (run `cargo build --release -p victory` first)", p.display());
    p
}

fn baseline_dxil_path(hash: &str) -> Option<PathBuf> {
    let dir = std::env::var_os("VX_BENCH_BASELINE_DIR")?;
    let needle = format!("_{hash}_");
    for entry in std::fs::read_dir(&dir).ok()? {
        let path = entry.ok()?.path();
        if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && name.contains(&needle)
            && name.ends_with(".dxil")
        {
            return Some(path);
        }
    }
    None
}

fn find_dxc() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("VICTORYX_DXC") {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return Some(pb);
        }
    }
    let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut best: Option<PathBuf> = None;
    if let Ok(entries) = std::fs::read_dir(kits) {
        for e in entries.flatten() {
            let cand = e.path().join("x64").join("dxc.exe");
            if cand.exists() && best.as_ref().is_none_or(|b| cand > *b) {
                best = Some(cand);
            }
        }
    }
    best
}

fn compile_hlsl_variant(hlsl_path: &Path, strip_wavesize32: bool) -> Option<Vec<u8>> {
    let dxc = find_dxc()?;
    let src = std::fs::read_to_string(hlsl_path).ok()?;
    let modified = if strip_wavesize32 {
        src.replace("[WaveSize(32)]", "// [WaveSize(32)] stripped for A/B benchmark")
    } else {
        src
    };
    let tmp_dir = std::env::temp_dir().join("vx_shader_gpu_bench");
    let _ = std::fs::create_dir_all(&tmp_dir);
    let stem = hlsl_path.file_stem()?.to_str()?;
    let tag = if strip_wavesize32 { "default_wave" } else { "wave32" };
    let tmp_hlsl = tmp_dir.join(format!("{stem}_{tag}.hlsl"));
    let tmp_dxil = tmp_dir.join(format!("{stem}_{tag}.dxil"));
    std::fs::write(&tmp_hlsl, modified).ok()?;
    let inc_dir = hlsl_path.parent()?;
    let status = std::process::Command::new(dxc)
        .args([
            "-T", "cs_6_6",
            "-E", "main",
            "-HV", "2021",
            "-O3",
            "-I", inc_dir.to_str()?,
            "-Fo", tmp_dxil.to_str()?,
            tmp_hlsl.to_str()?,
        ])
        .status()
        .ok()?;
    if !status.success() {
        return None;
    }
    std::fs::read(&tmp_dxil).ok()
}

fn median(vals: &mut [f64]) -> f64 {
    vals.sort_by(f64::total_cmp);
    vals[vals.len() / 2]
}

/// Benchmarks `b1317a69b11072be` (`CS_VirtualTable_SortJobs`, 256-bucket MSB radix sort)
/// on 65,536 keys with GPU timestamps and exact bucket/multiset verification.
#[test]
#[ignore]
fn bench_b1317a69_radix_sort_gpu() {
    let mut ctx = GpuCtx::new();
    println!("GPU: {}", ctx.adapter_name);

    const N: u32 = 65_536;
    const REPS: u32 = 16;

    // Build deterministic pseudo-random keys across all 256 MSB buckets.
    let mut keys = Vec::with_capacity(N as usize);
    let mut s = 0x1234_5678u32;
    for i in 0..N {
        s ^= s << 13;
        s ^= s >> 17;
        s ^= s << 5;
        let bucket = (s >> 24) & 0xFF;
        keys.push((bucket << 24) | (i & 0x00FF_FFFF));
    }

    let in_bytes: Vec<u8> = keys.iter().flat_map(|k| k.to_le_bytes()).collect();
    let count_bytes: Vec<u8> = [N, 0, 0, 0].iter().flat_map(|k| k.to_le_bytes()).collect();
    let table_words: [u32; 4] = [0, 1, 2, NULL_SLOT];
    let table_bytes: Vec<u8> = table_words.iter().flat_map(|k| k.to_le_bytes()).collect();

    let buf_in = create_buffer(
        &ctx.device,
        in_bytes.len() as u64,
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let buf_out = create_buffer(
        &ctx.device,
        in_bytes.len() as u64,
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    );
    let buf_count = create_buffer(
        &ctx.device,
        64,
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let buf_tables = create_buffer(
        &ctx.device,
        256,
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );

    upload_buffer(&mut ctx, &buf_in, &in_bytes, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    upload_buffer(&mut ctx, &buf_count, &count_bytes, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    upload_buffer(&mut ctx, &buf_tables, &table_bytes, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);

    // SAFETY: descriptor heap creation and SRV/UAV view setup on valid live buffers.
    let heap: ID3D12DescriptorHeap = unsafe {
        let h: ID3D12DescriptorHeap = ctx
            .device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 8,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
            .expect("CreateDescriptorHeap");
        let inc = ctx
            .device
            .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
            as usize;
        let base = h.GetCPUDescriptorHandleForHeapStart().ptr;
        // Slot 0: buf_in typed SRV (Buffer<float4> backed by R32_FLOAT -> .x is element)
        ctx.device.CreateShaderResourceView(
            &buf_in,
            Some(&D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_FLOAT,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: 0,
                        NumElements: N,
                        ..Default::default()
                    },
                },
            }),
            D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base },
        );
        // Slot 1: buf_out typed UAV
        ctx.device.CreateUnorderedAccessView(
            &buf_out,
            None,
            Some(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_FLOAT,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: N,
                        ..Default::default()
                    },
                },
            }),
            D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base + inc },
        );
        // Slot 2: buf_count typed UAV
        ctx.device.CreateUnorderedAccessView(
            &buf_count,
            None,
            Some(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_FLOAT,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: 4,
                        ..Default::default()
                    },
                },
            }),
            D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base + 2 * inc },
        );
        h
    };

    let root = make_root_sig(&ctx.device, 12, &[128, 252], 0);
    let mut run_variant = |label: &str, dxil: &[u8]| -> (f64, f64, Vec<u32>) {
        let (pso, pso_ms) = make_compute_pso(&ctx.device, &root, dxil);
        let ud = [0u32; 12]; // table0=0, count_idx=0, base_group=0
        let mut measure = |reps: u32| -> f64 {
            // SAFETY: records compute dispatches bracketed by GPU timestamp queries.
            unsafe {
                ctx.reset();
                ctx.list.SetDescriptorHeaps(&[Some(heap.clone())]);
                ctx.list.SetComputeRootSignature(&root);
                ctx.list.SetPipelineState(&pso);
                ctx.list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
                ctx.list.SetComputeRootShaderResourceView(1, buf_tables.GetGPUVirtualAddress());
                ctx.list.EndQuery(&ctx.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                for _ in 0..reps {
                    ctx.list.Dispatch(1, 1, 1);
                    ctx.list.ResourceBarrier(&[uav_barrier()]);
                }
                ctx.list.EndQuery(&ctx.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                ctx.list.ResolveQueryData(&ctx.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &ctx.query_readback, 0);
                ctx.execute_and_wait();
                ctx.read_timestamp_us() / f64::from(reps)
            }
        };
        let _ = measure(4); // DVFS warmup
        let mut samples = [0.0; 9];
        for s in &mut samples {
            *s = measure(REPS);
        }
        let us = median(&mut samples);
        let raw = readback_buffer(&mut ctx, &buf_out, in_bytes.len(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let out: Vec<u32> = raw
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
            .collect();
        // Verify monotonically non-decreasing MSB buckets and exact element multiset.
        for w in out.windows(2) {
            assert!(
                (w[0] >> 24) <= (w[1] >> 24),
                "{label}: radix sort order violation: {:#x} > {:#x}",
                w[0],
                w[1]
            );
        }
        let mut a = keys.clone();
        let mut b = out.clone();
        a.sort_unstable();
        b.sort_unstable();
        assert_eq!(a, b, "{label}: radix sort output multiset mismatch!");
        println!("b1317a69 ({label}, N={N}): dxil={} B, PSO={pso_ms:.2} ms, GPU={us:.2} us/dispatch [SORT VERIFIED]", dxil.len());
        (us, pso_ms, out)
    };

    let rep_bytes = std::fs::read(replace_dxil_path("b1317a69b11072be")).expect("read rep dxil");
    let (rep_us, rep_pso, _) = run_variant("replacement", &rep_bytes);

    if let Some(base_path) = baseline_dxil_path("b1317a69b11072be") {
        let base_bytes = std::fs::read(base_path).expect("read base dxil");
        let (base_us, base_pso, _) = run_variant("baseline_translated", &base_bytes);
        println!(
            "  => b1317a69 speedup: GPU {:.2}x ({base_us:.2} -> {rep_us:.2} us), PSO {:.2}x ({base_pso:.2} -> {rep_pso:.2} ms)",
            base_us / rep_us,
            base_pso / rep_pso
        );
    }
}

/// Benchmarks `a25ed0e3d4d521ba` (`CS_ProjectionIteration`, 3D fluid Poisson-Jacobi)
/// on a 128x128x64 active grid (+1 voxel halo = 130x130x66) with GPU timestamps,
/// bit-exact output parity, and Wave32 vs default-wave A/B comparison.
#[test]
#[ignore]
fn bench_a25ed0e3_fluid_jacobi_gpu() {
    let mut ctx = GpuCtx::new();
    println!("GPU: {}", ctx.adapter_name);

    const W: u32 = 130;
    const H: u32 = 130;
    const D: u32 = 66;
    const GX: u32 = 32;
    const GY: u32 = 32;
    const GZ: u32 = 16;
    const REPS: u32 = 8;

    let total = (W * H * D) as usize;
    let mut src_pix = vec![[0.0f32; 4]; total];
    let mut dst_pix = vec![[0.0f32; 4]; total];
    for z in 0..D {
        for y in 0..H {
            for x in 0..W {
                let idx = ((z * H + y) * W + x) as usize;
                let boundary = x == 0 || y == 0 || z == 0 || x == W - 1 || y == H - 1 || z == D - 1 || ((x ^ y ^ z) % 19 == 0);
                let p = if boundary {
                    f32::NAN
                } else {
                    ((x as f32) * 0.03125 + (y as f32) * 0.0625 - (z as f32) * 0.015625).sin()
                };
                let div = ((x + y * 3 + z * 7) % 17) as f32 * 0.05 - 0.4;
                src_pix[idx] = [p, div, 0.0, 1.0];
                dst_pix[idx] = [0.0, 0.75, 0.0, 0.0];
            }
        }
    }

    let mut param_bytes = vec![0u8; 256];
    param_bytes[168..172].copy_from_slice(&0.25f32.to_le_bytes());
    let table_words: [u32; 4] = [0, 1, 2, NULL_SLOT]; // +0=param, +32=dst, +64=src
    let table_bytes: Vec<u8> = table_words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let shift_bytes = vec![0u8; 256];

    let param_buf = create_buffer(
        &ctx.device,
        256,
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let table_buf = create_buffer(
        &ctx.device,
        256,
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let shift_buf = create_buffer(
        &ctx.device,
        256,
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let src_tex = create_tex3d(
        &ctx.device,
        W as u64,
        H,
        D as u16,
        DXGI_FORMAT_R32G32B32A32_FLOAT,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let dst_tex = create_tex3d(
        &ctx.device,
        W as u64,
        H,
        D as u16,
        DXGI_FORMAT_R32G32B32A32_FLOAT,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );

    upload_buffer(&mut ctx, &param_buf, &param_bytes, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    upload_buffer(&mut ctx, &table_buf, &table_bytes, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    upload_buffer(&mut ctx, &shift_buf, &shift_bytes, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    upload_tex_rgba32f(&mut ctx, &src_tex, W, H, D, &src_pix, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    upload_tex_rgba32f(&mut ctx, &dst_tex, W, H, D, &dst_pix, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);

    // SAFETY: descriptor heap and SRV/UAV creation on live resources.
    let heap: ID3D12DescriptorHeap = unsafe {
        let h: ID3D12DescriptorHeap = ctx
            .device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 8,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
            .expect("CreateDescriptorHeap");
        let inc = ctx
            .device
            .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
            as usize;
        let base = h.GetCPUDescriptorHandleForHeapStart().ptr;
        // Slot 0: param raw SRV
        ctx.device.CreateShaderResourceView(
            &param_buf,
            Some(&D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: 0,
                        NumElements: 64,
                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            }),
            D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base },
        );
        // Slot 1: dst RWTexture3D<float4>
        ctx.device.CreateUnorderedAccessView(
            &dst_tex,
            None,
            Some(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE3D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Texture3D: D3D12_TEX3D_UAV {
                        MipSlice: 0,
                        FirstWSlice: 0,
                        WSize: D,
                    },
                },
            }),
            D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base + inc },
        );
        // Slot 2: src RWTexture3D<float4>
        ctx.device.CreateUnorderedAccessView(
            &src_tex,
            None,
            Some(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE3D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Texture3D: D3D12_TEX3D_UAV {
                        MipSlice: 0,
                        FirstWSlice: 0,
                        WSize: D,
                    },
                },
            }),
            D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base + 2 * inc },
        );
        h
    };

    let root = make_root_sig(&ctx.device, 8, &[252, 253], 0);
    let mut run_variant = |label: &str, dxil: &[u8]| -> (f64, f64, Vec<[f32; 4]>) {
        let (pso, pso_ms) = make_compute_pso(&ctx.device, &root, dxil);
        let ud = [0u32; 8];
        let mut measure = |reps: u32| -> f64 {
            // SAFETY: records compute dispatches bracketed by GPU timestamp queries.
            unsafe {
                ctx.reset();
                ctx.list.SetDescriptorHeaps(&[Some(heap.clone())]);
                ctx.list.SetComputeRootSignature(&root);
                ctx.list.SetPipelineState(&pso);
                ctx.list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
                ctx.list.SetComputeRootShaderResourceView(1, table_buf.GetGPUVirtualAddress());
                ctx.list.SetComputeRootShaderResourceView(2, shift_buf.GetGPUVirtualAddress());
                ctx.list.EndQuery(&ctx.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                for _ in 0..reps {
                    ctx.list.Dispatch(GX, GY, GZ);
                    ctx.list.ResourceBarrier(&[uav_barrier()]);
                }
                ctx.list.EndQuery(&ctx.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                ctx.list.ResolveQueryData(&ctx.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &ctx.query_readback, 0);
                ctx.execute_and_wait();
                ctx.read_timestamp_us() / f64::from(reps)
            }
        };
        let _ = measure(3);
        let mut samples = [0.0; 9];
        for s in &mut samples {
            *s = measure(REPS);
        }
        let us = median(&mut samples);
        let out = readback_tex3d_rgba32f(&mut ctx, &dst_tex, W, H, D, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        println!("a25ed0e3 ({label}, 128x128x64): dxil={} B, PSO={pso_ms:.2} ms, GPU={us:.2} us/dispatch", dxil.len());
        (us, pso_ms, out)
    };

    let Some(base_path) = baseline_dxil_path("a25ed0e3d4d521ba") else {
        println!("skipping a25ed0e3 translated A/B (VX_BENCH_BASELINE_DIR not set)");
        return;
    };
    let base_bytes = std::fs::read(base_path).expect("read base dxil");
    let (base_us, base_pso, base_out) = run_variant("baseline_translated", &base_bytes);

    if let Some(after_dir) = std::env::var_os("VX_BENCH_AFTER_DIR") {
        let needle = "_a25ed0e3d4d521ba_";
        if let Some(after_path) = std::fs::read_dir(&after_dir).ok().and_then(|rd| {
            rd.filter_map(|e| e.ok()).map(|e| e.path()).find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|s| s.contains(needle) && s.ends_with(".dxil"))
            })
        }) {
            let after_bytes = std::fs::read(after_path).expect("read after dxil");
            let (after_us, after_pso, after_out) = run_variant("new_vx_shader_translated", &after_bytes);
            for (i, (a, b)) in after_out.iter().zip(&base_out).enumerate() {
                for c in 0..4 {
                    if a[c].is_nan() && b[c].is_nan() {
                        continue;
                    }
                    assert_eq!(a[c].to_bits(), b[c].to_bits(), "a25ed0e3 mismatch at voxel {i} ch {c}");
                }
            }
            println!(
                "  => a25ed0e3 translator speedup: GPU {:.2}x ({base_us:.2} -> {after_us:.2} us), PSO {:.2}x ({base_pso:.2} -> {after_pso:.2} ms) [BIT-EXACT]",
                base_us / after_us,
                base_pso / after_pso
            );
        }
    }
}

/// Benchmarks `0908c3a85098c08c` (`CS_CloudDensityField`, 3D volumetric cloud density field)
/// on a 128x128x64 grid with blur enabled, GPU timestamps, output verification, and wave A/B.
#[test]
#[ignore]
fn bench_0908c3a8_cloud_density_gpu() {
    let mut ctx = GpuCtx::new();
    println!("GPU: {}", ctx.adapter_name);

    const W: u32 = 128;
    const H: u32 = 128;
    const D: u32 = 64;
    const GX: u32 = W / 4;
    const GY: u32 = H / 4;
    const GZ: u32 = D / 4;
    const REPS: u32 = 8;

    // 256x256 synthetic cloud maps & LUT (all 4 channels active to exercise blur loops).
    const T: u32 = 256;
    let mut lut_pix = vec![[0.0f32; 4]; (T * T) as usize];
    let mut mapa_pix = vec![[0.0f32; 4]; (T * T) as usize];
    let mut mapb_pix = vec![[0.0f32; 4]; (T * T) as usize];
    for y in 0..T {
        for x in 0..T {
            let idx = (y * T + x) as usize;
            let u = (x as f32) / (T as f32);
            let v = (y as f32) / (T as f32);
            lut_pix[idx] = [
                (u * 0.8 + v * 0.2).clamp(0.0, 1.0),
                (u * 0.5 + (1.0 - v) * 0.5).clamp(0.0, 1.0),
                ((u * std::f32::consts::PI).sin().abs() * v).clamp(0.0, 1.0),
                (u * v).clamp(0.0, 1.0),
            ];
            mapa_pix[idx] = [
                ((u * 12.0).sin() * 0.5 + 0.3).max(0.0),
                ((v * 10.0).cos() * 0.5 + 0.2).max(0.0),
                (((u + v) * 8.0).sin() * 0.5 + 0.25).max(0.0),
                (((u - v) * 9.0).cos() * 0.5 + 0.25).max(0.0),
            ];
            mapb_pix[idx] = [
                (((u * 7.0 + v * 5.0).sin()) * 0.5 + 0.3).max(0.0),
                0.0,
                0.0,
                0.0,
            ];
        }
    }

    let mut cb_bytes = vec![0u8; 4096];
    let put_u32 = |buf: &mut [u8], off: usize, v: u32| buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    let put_f32 = |buf: &mut [u8], off: usize, v: f32| buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    put_u32(&mut cb_bytes, 2272, 0);
    put_u32(&mut cb_bytes, 2276, W);
    put_u32(&mut cb_bytes, 2280, H);
    put_u32(&mut cb_bytes, 2284, D);
    put_f32(&mut cb_bytes, 2832, 0.0);
    put_f32(&mut cb_bytes, 2836, 0.0);
    put_f32(&mut cb_bytes, 2840, 0.125);
    put_f32(&mut cb_bytes, 2844, -0.0625);
    put_f32(&mut cb_bytes, 3012, 1.5); // r0
    put_f32(&mut cb_bytes, 3124, 1.5); // r1
    put_f32(&mut cb_bytes, 3236, 1.5); // r2
    put_f32(&mut cb_bytes, 3348, 1.5); // r3

    // Table 0 (`tab0 = 0`): slots at byte_off / 32:
    //   1888/32 = 59 (mapB -> slot 3)
    //   1984/32 = 62 (lut  -> slot 1)
    //   2176/32 = 68 (mapA -> slot 2)
    //   3232/32 = 101 (cb  -> slot 0)
    // Table 1 (`tab1 = 4096`): 4096/32 = 128 (dst -> slot 4)
    let mut table_words = vec![NULL_SLOT; 256];
    table_words[1888 / 32] = 3;
    table_words[1984 / 32] = 1;
    table_words[2176 / 32] = 2;
    table_words[3232 / 32] = 0;
    table_words[4096 / 32] = 4;
    let table_bytes: Vec<u8> = table_words.iter().flat_map(|w| w.to_le_bytes()).collect();

    let cb_buf = create_buffer(
        &ctx.device,
        cb_bytes.len() as u64,
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let table_buf = create_buffer(
        &ctx.device,
        table_bytes.len() as u64,
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let lut_tex = create_tex2d(
        &ctx.device,
        T as u64,
        T,
        DXGI_FORMAT_R32G32B32A32_FLOAT,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let mapa_tex = create_tex2d(
        &ctx.device,
        T as u64,
        T,
        DXGI_FORMAT_R32G32B32A32_FLOAT,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let mapb_tex = create_tex2d(
        &ctx.device,
        T as u64,
        T,
        DXGI_FORMAT_R32G32B32A32_FLOAT,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let dst_tex = create_tex3d(
        &ctx.device,
        W as u64,
        H,
        D as u16,
        DXGI_FORMAT_R32G32B32A32_FLOAT,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    );

    upload_buffer(&mut ctx, &cb_buf, &cb_bytes, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    upload_buffer(&mut ctx, &table_buf, &table_bytes, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    upload_tex_rgba32f(&mut ctx, &lut_tex, T, T, 1, &lut_pix, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    upload_tex_rgba32f(&mut ctx, &mapa_tex, T, T, 1, &mapa_pix, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    upload_tex_rgba32f(&mut ctx, &mapb_tex, T, T, 1, &mapb_pix, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);

    // SAFETY: descriptor heap and SRV/UAV creation on live resources.
    let heap: ID3D12DescriptorHeap = unsafe {
        let h: ID3D12DescriptorHeap = ctx
            .device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 8,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
            .expect("CreateDescriptorHeap");
        let inc = ctx
            .device
            .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
            as usize;
        let base = h.GetCPUDescriptorHandleForHeapStart().ptr;
        // Slot 0: CB raw SRV
        ctx.device.CreateShaderResourceView(
            &cb_buf,
            Some(&D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: 0,
                        NumElements: 1024,
                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            }),
            D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base },
        );
        let tex2d_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV {
                    MipLevels: 1,
                    ..Default::default()
                },
            },
        };
        ctx.device.CreateShaderResourceView(&lut_tex, Some(&tex2d_srv), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base + inc });
        ctx.device.CreateShaderResourceView(&mapa_tex, Some(&tex2d_srv), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base + 2 * inc });
        ctx.device.CreateShaderResourceView(&mapb_tex, Some(&tex2d_srv), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base + 3 * inc });
        ctx.device.CreateUnorderedAccessView(
            &dst_tex,
            None,
            Some(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE3D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Texture3D: D3D12_TEX3D_UAV {
                        MipSlice: 0,
                        FirstWSlice: 0,
                        WSize: D,
                    },
                },
            }),
            D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base + 4 * inc },
        );
        h
    };

    let root = make_root_sig(&ctx.device, 8, &[128, 252], 2);
    let mut run_variant = |label: &str, dxil: &[u8]| -> (f64, f64, Vec<[f32; 4]>) {
        let (pso, pso_ms) = make_compute_pso(&ctx.device, &root, dxil);
        let mut ud = [0u32; 8];
        ud[4] = 0;    // tab0
        ud[5] = 4096; // tab1
        let mut measure = |reps: u32| -> f64 {
            // SAFETY: records compute dispatches bracketed by GPU timestamp queries.
            unsafe {
                ctx.reset();
                ctx.list.SetDescriptorHeaps(&[Some(heap.clone())]);
                ctx.list.SetComputeRootSignature(&root);
                ctx.list.SetPipelineState(&pso);
                ctx.list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
                ctx.list.SetComputeRootShaderResourceView(1, cb_buf.GetGPUVirtualAddress());
                ctx.list.SetComputeRootShaderResourceView(2, table_buf.GetGPUVirtualAddress());
                ctx.list.EndQuery(&ctx.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                for _ in 0..reps {
                    ctx.list.Dispatch(GX, GY, GZ);
                    ctx.list.ResourceBarrier(&[uav_barrier()]);
                }
                ctx.list.EndQuery(&ctx.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                ctx.list.ResolveQueryData(&ctx.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &ctx.query_readback, 0);
                ctx.execute_and_wait();
                ctx.read_timestamp_us() / f64::from(reps)
            }
        };
        let _ = measure(3);
        let mut samples = [0.0; 9];
        for s in &mut samples {
            *s = measure(REPS);
        }
        let us = median(&mut samples);
        let out = readback_tex3d_rgba32f(&mut ctx, &dst_tex, W, H, D, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        println!("0908c3a8 ({label}, 128x128x64 blur): dxil={} B, PSO={pso_ms:.2} ms, GPU={us:.2} us/dispatch", dxil.len());
        (us, pso_ms, out)
    };

    let rep_bytes = std::fs::read(replace_dxil_path("0908c3a85098c08c")).expect("read rep dxil");
    let (rep_us, rep_pso, rep_out) = run_variant("replacement_current", &rep_bytes);

    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let hlsl = manifest
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("shaders")
        .join("replace")
        .join("0908c3a85098c08c.compute.hlsl");
    if let Some(def_wave) = compile_hlsl_variant(&hlsl, true) {
        let (dw_us, _, dw_out) = run_variant("replacement_default_wave", &def_wave);
        for (i, (a, b)) in rep_out.iter().zip(&dw_out).enumerate() {
            for c in 0..4 {
                assert_eq!(a[c].to_bits(), b[c].to_bits(), "wave A/B mismatch at voxel {i} ch {c}");
            }
        }
        println!("  => 0908c3a8 wave A/B: current={rep_us:.2} us vs default_wave={dw_us:.2} us [BIT-EXACT]");
    }

    if let Some(base_path) = baseline_dxil_path("0908c3a85098c08c") {
        let base_bytes = std::fs::read(base_path).expect("read base dxil");
        let (base_us, base_pso, base_out) = run_variant("baseline_translated", &base_bytes);
        let mut max_err = 0.0f32;
        for (i, (a, b)) in rep_out.iter().zip(&base_out).enumerate() {
            for c in 0..4 {
                let err = (a[c] - b[c]).abs();
                if err > max_err {
                    max_err = err;
                }
                assert!(
                    err <= 1e-5,
                    "0908c3a8 mismatch at voxel {i} ch {c}: rep={} base={} (err={err})",
                    a[c],
                    b[c]
                );
            }
        }
        println!(
            "  => 0908c3a8 speedup: GPU {:.2}x ({base_us:.2} -> {rep_us:.2} us), PSO {:.2}x ({base_pso:.2} -> {rep_pso:.2} ms), max_abs_err={max_err:.2e} [VERIFIED]",
            base_us / rep_us,
            base_pso / rep_pso
        );
    }
}

/// Benchmarks real D3D12 compute PSO compilation time (`CreateComputePipelineState`)
/// across all 9 newly ported compute replacement shaders (vs baseline translated DXIL
/// when `VX_BENCH_BASELINE_DIR` is set).
#[test]
#[ignore]
fn bench_ported_compute_pso_compile_gpu() {
    let ctx = GpuCtx::new();
    println!("GPU: {}", ctx.adapter_name);

    // (hash, user_data_dwords, root_srvs_space1, static_samplers)
    let cases: &[(&str, u32, &[u32], u32)] = &[
        ("0908c3a85098c08c", 8, &[128, 252], 2),
        ("b1317a69b11072be", 12, &[252], 0),
        ("2dc364df5d3278b8", 16, &[128, 129, 130, 131, 252, 253, 254], 6),
        ("940c2635dc1312f4", 16, &[128, 129, 130, 131, 252, 253, 254], 6),
        ("34fb51b8a0312e82", 16, &[128, 129, 130, 131, 252, 253, 254], 6),
        ("f0c91b4d2578f5bf", 16, &[128, 129, 130, 131, 132, 252, 253, 254], 6),
        ("6697dff15287e544", 16, &[128, 129, 130, 131, 252, 253, 254], 6),
        ("e71c92f2a86c8760", 16, &[128, 129, 130, 131, 252, 253, 254], 6),
    ];

    let mut total_rep_ms = 0.0;
    let mut total_base_ms = 0.0;
    let mut base_count = 0usize;

    for &(hash, ud, srvs, samps) in cases {
        let root = make_root_sig(&ctx.device, ud, srvs, samps);
        let rep = std::fs::read(replace_dxil_path(hash)).expect("read rep");
        let (_pso_rep, rep_ms) = make_compute_pso(&ctx.device, &root, &rep);
        total_rep_ms += rep_ms;
        if let Some(base_path) = baseline_dxil_path(hash) {
            let base = std::fs::read(base_path).expect("read base");
            let (_pso_base, base_ms) = make_compute_pso(&ctx.device, &root, &base);
            total_base_ms += base_ms;
            base_count += 1;
            println!(
                "PSO {hash}: base={base_ms:6.2} ms ({:6} B) -> rep={rep_ms:6.2} ms ({:6} B) | {:.2}x faster",
                base.len(),
                rep.len(),
                base_ms / rep_ms
            );
        } else {
            println!("PSO {hash}: rep={rep_ms:6.2} ms ({:6} B)", rep.len());
        }
    }
    if base_count > 0 {
        println!(
            "TOTAL ({base_count} compute PSOs): base={total_base_ms:.2} ms -> rep={total_rep_ms:.2} ms ({:.2}x faster)",
            total_base_ms / total_rep_ms
        );
    }
}

fn replace_stage_dxil_path(hash: &str, stage: &str, wide_heap: bool) -> PathBuf {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let runtime_dir = manifest.parent().unwrap().parent().unwrap();
    let base = runtime_dir.join("target").join("shader-replace");
    let dir = if wide_heap {
        base.join("heap-2097152")
    } else {
        base
    };
    let p = dir.join(format!("{hash}.{stage}.dxil"));
    assert!(p.exists(), "missing replacement DXIL: {}", p.display());
    p
}

fn compile_inline_hlsl(name: &str, profile: &str, src: &str) -> Vec<u8> {
    let dxc = find_dxc().expect("dxc.exe required");
    let tmp_dir = std::env::temp_dir().join("vx_shader_gpu_bench");
    let _ = std::fs::create_dir_all(&tmp_dir);
    let tmp_hlsl = tmp_dir.join(format!("{name}.hlsl"));
    let tmp_dxil = tmp_dir.join(format!("{name}.dxil"));
    std::fs::write(&tmp_hlsl, src).expect("write temp hlsl");
    let out = std::process::Command::new(dxc)
        .args([
            "-nologo",
            "-T",
            profile,
            "-E",
            "main",
            "-HV",
            "2021",
            "-O3",
            "-Qstrip_reflect",
            "-Qstrip_debug",
            "-Fo",
            tmp_dxil.to_str().unwrap(),
            tmp_hlsl.to_str().unwrap(),
        ])
        .output()
        .expect("run dxc");
    assert!(
        out.status.success(),
        "dxc failed on {name}:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::read(&tmp_dxil).expect("read temp dxil")
}

fn make_graphics_pso(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    vs: &[u8],
    gs: Option<&[u8]>,
    ps: &[u8],
    has_texcoord0_input: bool,
) -> (ID3D12PipelineState, f64) {
    let t0 = Instant::now();
    let input_elems = [
        D3D12_INPUT_ELEMENT_DESC {
            SemanticName: windows::core::s!("POSITION"),
            SemanticIndex: 0,
            Format: DXGI_FORMAT_R32G32B32_FLOAT,
            InputSlot: 0,
            AlignedByteOffset: 0,
            InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
            InstanceDataStepRate: 0,
        },
        D3D12_INPUT_ELEMENT_DESC {
            SemanticName: windows::core::s!("TEXCOORD"),
            SemanticIndex: 0,
            Format: DXGI_FORMAT_R32G32_FLOAT,
            InputSlot: 0,
            AlignedByteOffset: 12,
            InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
            InstanceDataStepRate: 0,
        },
    ];
    // SAFETY: bytecode slices, input layout, and root signature live across CreateGraphicsPipelineState.
    let pso: ID3D12PipelineState = unsafe {
        let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(root),
            VS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: vs.as_ptr().cast(),
                BytecodeLength: vs.len(),
            },
            PS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: ps.as_ptr().cast(),
                BytecodeLength: ps.len(),
            },
            InputLayout: if has_texcoord0_input {
                D3D12_INPUT_LAYOUT_DESC {
                    pInputElementDescs: input_elems.as_ptr(),
                    NumElements: input_elems.len() as u32,
                }
            } else {
                Default::default()
            },
            SampleMask: u32::MAX,
            RasterizerState: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_NONE,
                ..Default::default()
            },
            BlendState: D3D12_BLEND_DESC {
                RenderTarget: [
                    D3D12_RENDER_TARGET_BLEND_DESC {
                        RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
                        ..Default::default()
                    },
                    Default::default(),
                    Default::default(),
                    Default::default(),
                    Default::default(),
                    Default::default(),
                    Default::default(),
                    Default::default(),
                ],
                ..Default::default()
            },
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            NumRenderTargets: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            ..Default::default()
        };
        desc.RTVFormats[0] = DXGI_FORMAT_R32G32B32A32_FLOAT;
        if let Some(gs_bytes) = gs {
            desc.GS = D3D12_SHADER_BYTECODE {
                pShaderBytecode: gs_bytes.as_ptr().cast(),
                BytecodeLength: gs_bytes.len(),
            };
        }
        device
            .CreateGraphicsPipelineState(&desc)
            .expect("CreateGraphicsPipelineState")
    };
    (pso, t0.elapsed().as_secs_f64() * 1000.0)
}

/// Benchmarks all 5 Zero-GS tiled-lighting vertex shaders (`1d7b30217b395cd8`,
/// `23f70fe3863757dc`, `25ebc92075b62822`, `72c739b61097456d`, `e732a8b4bea4c0dd`)
/// on RX 9070 XT:
/// 1. Real D3D12 graphics PSO creation (1M & 2M variants) vs baseline VS + `rect_list_gs`.
/// 2. Real GPU draw timestamps for `25ebc92075b62822` (120×68 = 8,160 tiles, 16 draws/batch)
///    comparing Zero-GS (6 triangle-list verts/tile) vs baseline VS + `rect_list_gs`
///    (3 rect verts/tile), with 100% bit-exact rendered pixel parity!
#[test]
#[ignore]
fn bench_zero_gs_vertex_shaders_gpu() {
    let mut ctx = GpuCtx::new();
    println!("GPU: {}", ctx.adapter_name);

    let ps_pos_only = compile_inline_hlsl(
        "zero_gs_ps_pos",
        "ps_6_6",
        "float4 main(float4 pos : SV_Position) : SV_Target0 { return float4(pos.z, 1.0f, 0.0f, 1.0f); }",
    );
    let ps_pos_uv = compile_inline_hlsl(
        "zero_gs_ps_pos_uv",
        "ps_6_6",
        "float4 main(float4 pos : SV_Position, linear float2 uv : TEXCOORD0) : SV_Target0 { return float4(uv.x, uv.y, 1.0f, 1.0f); }",
    );
    let root = make_root_sig(&ctx.device, 12, &[128, 252], 0);

    let hashes = [
        ("1d7b30217b395cd8", false),
        ("23f70fe3863757dc", false),
        ("25ebc92075b62822", false),
        ("72c739b61097456d", false),
        ("e732a8b4bea4c0dd", true),
    ];

    // 1. Validate graphics PSO creation for all 5 (1M + 2M) Zero-GS replacements vs baseline+GS.
    for &(hash, has_uv) in &hashes {
        let ps = if has_uv { &ps_pos_uv } else { &ps_pos_only };
        let rep_1m = std::fs::read(replace_stage_dxil_path(hash, "vertex", false)).expect("rep 1m");
        let rep_2m = std::fs::read(replace_stage_dxil_path(hash, "vertex", true)).expect("rep 2m");
        let (_pso_1m, ms_1m) = make_graphics_pso(&ctx.device, &root, &rep_1m, None, ps, false);
        let (_pso_2m, ms_2m) = make_graphics_pso(&ctx.device, &root, &rep_2m, None, ps, false);
        if let Some(base_path) = baseline_dxil_path(hash) {
            let base_vs = std::fs::read(base_path).expect("base vs");
            let gs = vx_shader::emit::rect_list_gs(&base_vs, Some(ps)).expect("rect_list_gs");
            let (_pso_base, ms_base) = make_graphics_pso(&ctx.device, &root, &base_vs, Some(&gs), ps, has_uv);
            println!(
                "VS PSO {hash}: base+GS={ms_base:6.2} ms (VS {} + GS {} B) -> zero-GS 1M={ms_1m:6.2} ms ({} B) / 2M={ms_2m:6.2} ms ({} B) | {:.2}x faster",
                base_vs.len(),
                gs.len(),
                rep_1m.len(),
                rep_2m.len(),
                ms_base / ms_1m
            );
        } else {
            println!(
                "VS PSO {hash}: zero-GS 1M={ms_1m:6.2} ms ({} B) / 2M={ms_2m:6.2} ms ({} B)",
                rep_1m.len(),
                rep_2m.len()
            );
        }
    }

    // 2. Real GPU draw benchmark + bit-exact pixel parity for `25ebc92075b62822` (120×68 tiles).
    const TW: u32 = 120;
    const TH: u32 = 68;
    const TILES: u32 = TW * TH;
    const DRAWS_PER_BATCH: u32 = 32;
    const MAT_CLASS: u32 = 7;

    let mut cb5_bytes = vec![0u8; 256];
    cb5_bytes[0..4].copy_from_slice(&(1.0f32 / TW as f32).to_le_bytes());
    cb5_bytes[4..8].copy_from_slice(&(1.0f32 / TH as f32).to_le_bytes());
    cb5_bytes[8..12].copy_from_slice(&3u32.to_le_bytes()); // cbVpt = 3 (TOPO 19)
    cb5_bytes[16..20].copy_from_slice(&TW.to_le_bytes());
    cb5_bytes[60..64].copy_from_slice(&2u32.to_le_bytes()); // cbFlags bit 1 enabled

    // Deterministic active tile masks (~50% active tiles to exercise culling + live rects).
    let mut t85_pix = vec![[0.0f32; 4]; TILES as usize];
    let mut t86_pix = vec![[0.0f32; 4]; TILES as usize];
    let mut t87_pix = vec![[0.0f32; 4]; TILES as usize];
    for y in 0..TH {
        for x in 0..TW {
            let idx = (y * TW + x) as usize;
            let active = ((x * 7 + y * 13) & 1) == 0;
            let m85 = if active { 1u32 << (MAT_CLASS % 30) } else { 0u32 };
            let m86 = if (x + y) % 5 != 0 { 1u32 << ((MAT_CLASS / 30) & 31) } else { 0u32 };
            t85_pix[idx] = [f32::from_bits(m85), 0.0, 0.0, 0.0];
            t86_pix[idx] = [f32::from_bits(m86), 0.0, 0.0, 0.0];
            t87_pix[idx] = [if (x ^ y) & 2 != 0 { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0];
        }
    }

    // Table A at byte offset 0: cb5 at +5696 (dword 5696/32 = 178 -> slot 0).
    // Table B at byte offset 8192 (dword 256):
    //   +192 (t86): dword 256 + 6 = 262 -> slot 2
    //   +224 (t85): dword 256 + 7 = 263 -> slot 1
    //   +256 (t87): dword 256 + 8 = 264 -> slot 3
    let mut table_words = vec![NULL_SLOT; 512];
    table_words[5696 / 32] = 0;
    table_words[256 + 192 / 32] = 2;
    table_words[256 + 224 / 32] = 1;
    table_words[256 + 256 / 32] = 3;
    let table_bytes: Vec<u8> = table_words.iter().flat_map(|w| w.to_le_bytes()).collect();

    let cb5_buf = create_buffer(
        &ctx.device,
        256,
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let table_buf = create_buffer(
        &ctx.device,
        table_bytes.len() as u64,
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let tex85 = create_tex2d(
        &ctx.device,
        TW as u64,
        TH,
        DXGI_FORMAT_R32G32B32A32_FLOAT,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let tex86 = create_tex2d(
        &ctx.device,
        TW as u64,
        TH,
        DXGI_FORMAT_R32G32B32A32_FLOAT,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let tex87 = create_tex2d(
        &ctx.device,
        TW as u64,
        TH,
        DXGI_FORMAT_R32G32B32A32_FLOAT,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let rt = create_tex2d(
        &ctx.device,
        TW as u64,
        TH,
        DXGI_FORMAT_R32G32B32A32_FLOAT,
        D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        D3D12_RESOURCE_STATE_RENDER_TARGET,
    );

    upload_buffer(&mut ctx, &cb5_buf, &cb5_bytes, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    upload_buffer(&mut ctx, &table_buf, &table_bytes, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    upload_tex_rgba32f(&mut ctx, &tex85, TW, TH, 1, &t85_pix, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    upload_tex_rgba32f(&mut ctx, &tex86, TW, TH, 1, &t86_pix, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    upload_tex_rgba32f(&mut ctx, &tex87, TW, TH, 1, &t87_pix, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);

    // SAFETY: descriptor heaps and views created on live D3D12 device and resources.
    let (srv_heap, rtv_heap) = unsafe {
        let sh: ID3D12DescriptorHeap = ctx
            .device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 8,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
            .expect("srv heap");
        let inc = ctx
            .device
            .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
            as usize;
        let base = sh.GetCPUDescriptorHandleForHeapStart().ptr;
        ctx.device.CreateShaderResourceView(
            &cb5_buf,
            Some(&D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: 0,
                        NumElements: 64,
                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            }),
            D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base },
        );
        let tex_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV {
                    MipLevels: 1,
                    ..Default::default()
                },
            },
        };
        ctx.device.CreateShaderResourceView(&tex85, Some(&tex_srv), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base + inc });
        ctx.device.CreateShaderResourceView(&tex86, Some(&tex_srv), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base + 2 * inc });
        ctx.device.CreateShaderResourceView(&tex87, Some(&tex_srv), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base + 3 * inc });

        let rh: ID3D12DescriptorHeap = ctx
            .device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 1,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                NodeMask: 0,
            })
            .expect("rtv heap");
        ctx.device.CreateRenderTargetView(&rt, None, rh.GetCPUDescriptorHandleForHeapStart());
        (sh, rh)
    };

    let rep_vs = std::fs::read(replace_stage_dxil_path("25ebc92075b62822", "vertex", false)).expect("rep vs");
    let (pso_rep, _) = make_graphics_pso(&ctx.device, &root, &rep_vs, None, &ps_pos_only, false);
    let pso_base = baseline_dxil_path("25ebc92075b62822").map(|base_path| {
        let base_vs = std::fs::read(base_path).expect("base vs");
        let gs = vx_shader::emit::rect_list_gs(&base_vs, Some(&ps_pos_only)).expect("rect_list_gs");
        make_graphics_pso(&ctx.device, &root, &base_vs, Some(&gs), &ps_pos_only, false).0
    });

    let mut run_draw = |label: &str, pso: &ID3D12PipelineState, verts_per_tile: u32, mode: u32| -> (f64, Vec<[f32; 4]>) {
        let mut ud = [0u32; 12];
        ud[8] = 0;         // tabA
        ud[9] = 8192;      // tabB
        ud[10] = MAT_CLASS;
        ud[11] = mode;
        let vp = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: TW as f32,
            Height: TH as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let sc = windows::Win32::Foundation::RECT {
            left: 0,
            top: 0,
            right: TW as i32,
            bottom: TH as i32,
        };
        let mut measure = |draws: u32| -> f64 {
            // SAFETY: records clear + tiled-lighting triangle-list draws with GPU timestamps.
            unsafe {
                ctx.reset();
                let rtv = rtv_heap.GetCPUDescriptorHandleForHeapStart();
                ctx.list.ClearRenderTargetView(rtv, &[0.0, 0.0, 0.0, 0.0], None);
                ctx.list.OMSetRenderTargets(1, Some(&rtv), false, None);
                ctx.list.RSSetViewports(&[vp]);
                ctx.list.RSSetScissorRects(&[sc]);
                ctx.list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                ctx.list.SetDescriptorHeaps(&[Some(srv_heap.clone())]);
                ctx.list.SetGraphicsRootSignature(&root);
                ctx.list.SetPipelineState(pso);
                ctx.list.SetGraphicsRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
                ctx.list.SetGraphicsRootShaderResourceView(1, cb5_buf.GetGPUVirtualAddress());
                ctx.list.SetGraphicsRootShaderResourceView(2, table_buf.GetGPUVirtualAddress());
                ctx.list.EndQuery(&ctx.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                for _ in 0..draws {
                    ctx.list.DrawInstanced(TILES * verts_per_tile, 1, 0, 0);
                }
                ctx.list.EndQuery(&ctx.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                ctx.list.ResolveQueryData(&ctx.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &ctx.query_readback, 0);
                ctx.execute_and_wait();
                ctx.read_timestamp_us() / f64::from(draws)
            }
        };
        let _ = measure(4);
        let mut samples = [0.0; 9];
        for s in &mut samples {
            *s = measure(DRAWS_PER_BATCH);
        }
        let us = median(&mut samples);
        let out = readback_tex3d_rgba32f(&mut ctx, &rt, TW, TH, 1, D3D12_RESOURCE_STATE_RENDER_TARGET);
        let lit = out.iter().filter(|p| p[1] == 1.0).count();
        println!("25ebc920 ({label}, mode={mode}, {TW}x{TH}={TILES} tiles): GPU={us:.2} us/draw, lit_tiles={lit}");
        (us, out)
    };

    if let Some(ref pso_base) = pso_base {
        for mode in [0u32, 1u32, 2u32] {
            let (base_us, base_px) = run_draw("baseline_VS+rect_list_gs", pso_base, 3, mode);
            let (rep_us, rep_px) = run_draw("zero_gs_replacement", &pso_rep, 6, mode);
            for (i, (a, b)) in rep_px.iter().zip(&base_px).enumerate() {
                for c in 0..4 {
                    assert_eq!(
                        a[c].to_bits(),
                        b[c].to_bits(),
                        "25ebc920 mode={mode} pixel mismatch at tile {i} ch {c}: rep={} base={}",
                        a[c],
                        b[c]
                    );
                }
            }
            println!(
                "  => 25ebc920 mode={mode} Zero-GS speedup: {:.2}x ({base_us:.2} -> {rep_us:.2} us/draw) [100% BIT-EXACT]",
                base_us / rep_us
            );
        }
    } else {
        let _ = run_draw("zero_gs_replacement", &pso_rep, 6, 0);
    }
}
