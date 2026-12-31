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
    if let Some(p) = std::env::var_os("REVIVE_DXC") {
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
/// across ported compute replacement shaders (using sidecar-promoted root signatures
/// where `.cbvs`/`.srvs`/`.tsrvs`/`.tuavs` exist, and comparing vs baseline translated
/// DXIL when `VX_BENCH_BASELINE_DIR` is set).
#[test]
#[ignore]
fn bench_ported_compute_pso_compile_gpu() {
    let ctx = GpuCtx::new();
    println!("GPU: {}", ctx.adapter_name);
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let replace_dir = manifest
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("shaders")
        .join("replace");

    // (hash, user_data_dwords, fallback_root_srvs_space1, static_samplers)
    let cases: &[(&str, u32, &[u32], u32)] = &[
        ("0908c3a85098c08c", 8, &[128, 252], 2),
        ("b1317a69b11072be", 12, &[252], 0),
        ("2dc364df5d3278b8", 8, &[128, 129, 130, 131, 252, 253, 254], 2),
        ("940c2635dc1312f4", 8, &[128, 129, 130, 131, 252, 253, 254], 2),
        ("34fb51b8a0312e82", 8, &[128, 129, 130, 131, 252, 253, 254], 2),
        ("f0c91b4d2578f5bf", 8, &[128, 129, 130, 131, 132, 252, 253, 254], 1),
        ("6697dff15287e544", 16, &[128, 129, 130, 131, 252, 253, 254], 6),
        ("e71c92f2a86c8760", 16, &[128, 129, 130, 131, 252, 253, 254], 6),
    ];

    let mut total_rep_ms = 0.0;
    let mut total_base_ms = 0.0;
    let mut base_count = 0usize;

    for &(hash, ud, srvs, samps) in cases {
        let cbvs = parse_sidecar_regs(&replace_dir.join(format!("{hash}.compute.cbvs")), false);
        let sidecar_srvs =
            parse_sidecar_regs(&replace_dir.join(format!("{hash}.compute.srvs")), true);
        let tsrvs = parse_sidecar_regs(&replace_dir.join(format!("{hash}.compute.tsrvs")), false);
        let tuavs = parse_sidecar_regs(&replace_dir.join(format!("{hash}.compute.tuavs")), false);
        let has_sidecars = !cbvs.is_empty()
            || !sidecar_srvs.is_empty()
            || !tsrvs.is_empty()
            || !tuavs.is_empty();
        let root_rep = if has_sidecars {
            let tsrvs_n = tsrvs.iter().copied().max().map_or(0, |m| m + 1);
            let tuavs_n = tuavs.iter().copied().max().map_or(0, |m| m + 1);
            make_promoted_compute_root_sig(
                &ctx.device,
                ud,
                &cbvs,
                &sidecar_srvs,
                tsrvs_n,
                tuavs_n,
                true,
                false,
                samps,
            )
        } else {
            make_root_sig(&ctx.device, ud, srvs, samps)
        };
        let rep = compile_replace_hlsl(hash, 1_000_000);
        let (_pso_rep, rep_ms) = make_compute_pso(&ctx.device, &root_rep, &rep);
        total_rep_ms += rep_ms;
        if let Some(base_path) = baseline_dxil_path(hash) {
            let root_base = make_root_sig(&ctx.device, ud, srvs, samps);
            let base = std::fs::read(base_path).expect("read base");
            let (_pso_base, base_ms) = make_compute_pso(&ctx.device, &root_base, &base);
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
    compile_inline_with_flags(name, profile, src, &[])
}

fn compile_inline_with_flags(name: &str, profile: &str, src: &str, flags: &[&str]) -> Vec<u8> {
    let dxc = find_dxc().expect("dxc.exe required");
    let tmp_dir = std::env::temp_dir().join("vx_shader_gpu_bench");
    let _ = std::fs::create_dir_all(&tmp_dir);
    let tmp_hlsl = tmp_dir.join(format!("{name}.hlsl"));
    let tmp_dxil = tmp_dir.join(format!("{name}.dxil"));
    std::fs::write(&tmp_hlsl, src).expect("write temp hlsl");
    let out = std::process::Command::new(dxc)
        .args(flags)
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

/// Builds a D3D12 root signature matching a promoted replacement compute shader's
/// sidecar layout (`.cbvs`, `.srvs`, `.tsrvs`, `.tuavs`) plus `t252`/`t253` and
/// immediate static samplers.
#[allow(clippy::too_many_arguments)]
fn make_promoted_compute_root_sig(
    device: &ID3D12Device,
    ud_dwords: u32,
    root_cbvs: &[u32],
    root_srvs: &[u32],
    table_srvs_count: u32,
    table_uavs_count: u32,
    has_tables: bool,
    has_shifts: bool,
    static_samplers: u32,
) -> ID3D12RootSignature {
    let mut params = Vec::new();
    let mut ranges: Vec<Box<D3D12_DESCRIPTOR_RANGE1>> = Vec::new();
    params.push(D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            Constants: D3D12_ROOT_CONSTANTS {
                ShaderRegister: 0,
                RegisterSpace: 0,
                Num32BitValues: ud_dwords,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    });
    for &reg in root_cbvs {
        params.push(D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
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
    if has_tables {
        ranges.push(Box::new(D3D12_DESCRIPTOR_RANGE1 {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 1,
            BaseShaderRegister: u32::from(vx_shader::emit::SLOT_TABLES),
            RegisterSpace: 1,
            Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE,
            OffsetInDescriptorsFromTableStart: 0,
        }));
        let p: *const D3D12_DESCRIPTOR_RANGE1 = &**ranges.last().unwrap();
        params.push(D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: p,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        });
    }
    if has_shifts {
        params.push(D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: u32::from(vx_shader::emit::SLOT_SHIFTS),
                    RegisterSpace: 1,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        });
    }
    if table_srvs_count > 0 {
        ranges.push(Box::new(D3D12_DESCRIPTOR_RANGE1 {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: table_srvs_count,
            BaseShaderRegister: 0,
            RegisterSpace: vx_shader::emit::PROMOTED_TABLE_SRV_SPACE,
            Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE
                | D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_STATIC_KEEPING_BUFFER_BOUNDS_CHECKS,
            OffsetInDescriptorsFromTableStart: 0,
        }));
        let p: *const D3D12_DESCRIPTOR_RANGE1 = &**ranges.last().unwrap();
        params.push(D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: p,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        });
    }
    if table_uavs_count > 0 {
        ranges.push(Box::new(D3D12_DESCRIPTOR_RANGE1 {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
            NumDescriptors: table_uavs_count,
            BaseShaderRegister: 0,
            RegisterSpace: vx_shader::emit::PROMOTED_TABLE_SRV_SPACE,
            Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
            OffsetInDescriptorsFromTableStart: 0,
        }));
        let p: *const D3D12_DESCRIPTOR_RANGE1 = &**ranges.last().unwrap();
        params.push(D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: p,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        });
    }
    let samplers: Vec<D3D12_STATIC_SAMPLER_DESC> = (0..static_samplers)
        .map(|i| D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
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
                Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
                    | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED,
            },
        },
    };
    let mut blob = None;
    let mut err_blob = None;
    // SAFETY: `params`, `ranges`, and `samplers` live across serialization and root signature creation.
    unsafe {
        if let Err(e) = D3D12SerializeVersionedRootSignature(&desc, &mut blob, Some(&mut err_blob)) {
            let msg = err_blob
                .map(|b| {
                    std::str::from_utf8(std::slice::from_raw_parts(
                        b.GetBufferPointer().cast::<u8>(),
                        b.GetBufferSize(),
                    ))
                    .unwrap_or("")
                    .to_owned()
                })
                .unwrap_or_default();
            panic!("D3D12SerializeVersionedRootSignature failed: {e}: {msg}");
        }
        let blob = blob.expect("root sig blob");
        let bytes = std::slice::from_raw_parts(
            blob.GetBufferPointer().cast::<u8>(),
            blob.GetBufferSize(),
        );
        device
            .CreateRootSignature(0, bytes)
            .expect("CreateRootSignature")
    }
}

fn compile_replace_hlsl(hash: &str, heap_size: u32) -> Vec<u8> {
    let dxc = find_dxc().expect("dxc.exe required");
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let replace_dir = manifest.parent().unwrap().parent().unwrap().join("shaders").join("replace");
    let hlsl = replace_dir.join(format!("{hash}.compute.hlsl"));
    let tmp_dir = std::env::temp_dir().join("vx_shader_p4_bench");
    let _ = std::fs::create_dir_all(&tmp_dir);
    let out_dxil = tmp_dir.join(format!("{hash}_{heap_size}.dxil"));
    let def_arg = format!("-DREVIVE_VIEW_HEAP_SIZE={heap_size}u");
    let out = std::process::Command::new(dxc)
        .args([
            "-nologo",
            "-T",
            "cs_6_6",
            "-E",
            "main",
            "-HV",
            "2021",
            "-O3",
            "-enable-16bit-types",
            "-Qstrip_reflect",
            "-Qstrip_debug",
            &def_arg,
            "-I",
            replace_dir.to_str().unwrap(),
            "-Fo",
            out_dxil.to_str().unwrap(),
            hlsl.to_str().unwrap(),
        ])
        .output()
        .expect("run dxc");
    assert!(
        out.status.success(),
        "dxc failed on {hash} (heap={heap_size}):\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::read(&out_dxil).expect("read dxil")
}

fn parse_sidecar_regs(path: &Path, skip_shift: bool) -> Vec<u32> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut regs = Vec::new();
    for line in text.lines() {
        let s = line.trim();
        if s.is_empty() || s.starts_with('#') {
            continue;
        }
        let mut parts = s.split_whitespace();
        let Some(first) = parts.next() else { continue };
        if skip_shift && first == "shift" {
            continue;
        }
        if let Ok(r) = first.parse::<u32>() {
            regs.push(r);
        }
    }
    regs
}

/// Phase 4 verification: compiles all 5 ported compute shaders (1M & 2M heap variants)
/// directly from `runtime/shaders/replace/*.compute.hlsl` + sidecars, validates with
/// `dxil.dll`, and creates real D3D12 PSOs on the hardware GPU (including `[WaveSize(32)]`).
#[test]
#[ignore]
fn bench_p4_five_compute_pso_gpu() {
    let ctx = GpuCtx::new();
    println!("GPU: {}", ctx.adapter_name);
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let replace_dir = manifest.parent().unwrap().parent().unwrap().join("shaders").join("replace");
    let mut validator = vx_shader::emit::validator::Validator::load(
        vx_shader::emit::validator::Validator::default_path().as_deref(),
    )
    .expect("dxil.dll validator");

    // (hash, ud_dwords, has_tables, has_shifts, static_samplers)
    let cases: &[(&str, u32, bool, bool, u32)] = &[
        ("2dc364df5d3278b8", 8, false, false, 2),
        ("34fb51b8a0312e82", 8, true, false, 2),
        ("940c2635dc1312f4", 8, false, false, 2),
        ("f0c91b4d2578f5bf", 8, false, false, 1),
        ("a25ed0e3d4d521ba", 8, true, true, 0),
    ];

    for &(hash, ud, has_tables, has_shifts, samps) in cases {
        let cbvs = parse_sidecar_regs(&replace_dir.join(format!("{hash}.compute.cbvs")), false);
        let srvs = parse_sidecar_regs(&replace_dir.join(format!("{hash}.compute.srvs")), true);
        let tsrvs = parse_sidecar_regs(&replace_dir.join(format!("{hash}.compute.tsrvs")), false);
        let tuavs = parse_sidecar_regs(&replace_dir.join(format!("{hash}.compute.tuavs")), false);
        let tsrvs_n = tsrvs.iter().copied().max().map_or(0, |m| m + 1);
        let tuavs_n = tuavs.iter().copied().max().map_or(0, |m| m + 1);
        let root = make_promoted_compute_root_sig(
            &ctx.device,
            ud,
            &cbvs,
            &srvs,
            tsrvs_n,
            tuavs_n,
            has_tables,
            has_shifts,
            samps,
        );
        for heap_size in [1_000_000u32, 2_097_152u32] {
            let mut dxil = compile_replace_hlsl(hash, heap_size);
            validator
                .validate(&mut dxil)
                .unwrap_or_else(|e| panic!("dxil validate failed on {hash}: {e}"));
            let (_pso, pso_ms) = make_compute_pso(&ctx.device, &root, &dxil);
            println!(
                "P4 Compute PSO {hash} (heap={heap_size}): DXIL={} B, cbvs={}, srvs={}, tsrvs={}, tuavs={}, PSO={pso_ms:.2} ms [OK]",
                dxil.len(),
                cbvs.len(),
                srvs.len(),
                tsrvs.len(),
                tuavs.len()
            );
        }
    }
}

fn load_corpus_containers(path: &Path) -> Vec<Vec<u8>> {
    let raw = std::fs::read(path).expect("read VX_BENCH_CORPUS_BIN");
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 4 <= raw.len() {
        let len = u32::from_le_bytes(raw[pos..pos + 4].try_into().unwrap()) as usize;
        pos += 4;
        if pos + len > raw.len() {
            break;
        }
        out.push(raw[pos..pos + len].to_vec());
        pos += len;
    }
    out
}

/// Phase 4 full corpus validation across all shaders in `VX_BENCH_CORPUS_BIN`.
/// Configure target via env:
///   - `VX_BENCH_WAVE=64` (default: AMD RDNA 4 Wave64) or `32` (NVIDIA Wave32)
///   - `REVIVE_PROMOTE_BINDINGS=1` (default) or `0`
#[test]
#[ignore]
fn validate_p4_corpus_rpf() {
    let Some(path) = std::env::var_os("VX_BENCH_CORPUS_BIN").map(PathBuf::from) else {
        eprintln!("skipping validate_p4_corpus_rpf: VX_BENCH_CORPUS_BIN not set");
        return;
    };
    let wave: u32 = std::env::var("VX_BENCH_WAVE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(64);
    if wave == 32 {
        vx_shader::emit::set_host_max_wave(32);
        vx_shader::emit::set_host_amd(false);
        vx_shader::emit::set_host_amd_rdna4(false);
        vx_shader::emit::set_host_nvidia(true);
    } else {
        vx_shader::emit::set_host_max_wave(64);
        vx_shader::emit::set_host_amd(true);
        vx_shader::emit::set_host_amd_rdna4(true);
        vx_shader::emit::set_host_nvidia(false);
    }
    let containers = load_corpus_containers(&path);
    let threads = std::thread::available_parallelism().map_or(8, |n| n.get()).min(16);
    let next_idx = std::sync::atomic::AtomicUsize::new(0);
    let t0 = Instant::now();

    #[derive(Default)]
    struct Stats {
        translated: usize,
        failed: usize,
        val_failed: usize,
        cs_translated: usize,
        cs_val_failed: usize,
        overshoots: usize,
        with_promotions: usize,
        promoted_cbvs: usize,
        promoted_srvs: usize,
        promoted_table_srvs: usize,
        bundled_srvs: usize,
        promoted_samplers: usize,
        promoted_table_uavs: usize,
        packed_shifts: usize,
        dxil_bytes: u64,
        root_dwords_sum: u64,
        max_root_dwords: u32,
        fail_reasons: std::collections::BTreeMap<String, usize>,
        val_reasons: std::collections::BTreeMap<String, (usize, String)>,
    }

    let merged = std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                s.spawn(|| {
                    let mut st = Stats::default();
                    let mut val = vx_shader::emit::validator::Validator::load(
                        vx_shader::emit::validator::Validator::default_path().as_deref(),
                    )
                    .expect("dxil.dll validator");
                    loop {
                        let i = next_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if i >= containers.len() {
                            break;
                        }
                        let c = &containers[i];
                        let dig = vx_shader::emit::container_digest(c);
                        let short = u64::from_be_bytes(dig[..8].try_into().unwrap());
                        match vx_shader::emit::translate(c) {
                            Ok(mut hs) => {
                                st.translated += 1;
                                if hs.stage == vx_shader::HwStage::Cs {
                                    st.cs_translated += 1;
                                }
                                st.dxil_bytes += hs.dxil.len() as u64;
                                let rd = hs.root_dwords();
                                st.root_dwords_sum += u64::from(rd);
                                st.max_root_dwords = st.max_root_dwords.max(rd);
                                if rd > vx_shader::emit::ROOT_SIGNATURE_DWORDS {
                                    st.overshoots += 1;
                                }
                                if hs.has_promotions() {
                                    st.with_promotions += 1;
                                }
                                st.promoted_cbvs += hs.promoted_cbvs.len();
                                st.promoted_srvs += hs.promoted_srvs.len();
                                st.promoted_table_srvs += hs.promoted_table_srvs.len();
                                st.bundled_srvs += usize::from(hs.promoted_bundle);
                                st.promoted_samplers += hs.promoted_samplers.len();
                                st.promoted_table_uavs += hs.promoted_table_uavs.len();
                                st.packed_shifts += usize::from(hs.packed_shifts);
                                if let Err(e) = val.validate(&mut hs.dxil) {
                                    st.val_failed += 1;
                                    if hs.stage == vx_shader::HwStage::Cs {
                                        st.cs_val_failed += 1;
                                    }
                                    let first = e
                                        .lines()
                                        .find(|l| l.contains("error"))
                                        .unwrap_or(e.lines().next().unwrap_or(""))
                                        .trim()
                                        .to_owned();
                                    let entry = st
                                        .val_reasons
                                        .entry(first)
                                        .or_insert_with(|| (0, format!("{short:016x} ({:?})", hs.stage)));
                                    entry.0 += 1;
                                }
                            }
                            Err(e) => {
                                st.failed += 1;
                                *st.fail_reasons.entry(e.to_string()).or_default() += 1;
                            }
                        }
                    }
                    st
                })
            })
            .collect();
        let mut total = Stats::default();
        for h in handles {
            let st = h.join().unwrap();
            total.translated += st.translated;
            total.failed += st.failed;
            total.val_failed += st.val_failed;
            total.cs_translated += st.cs_translated;
            total.cs_val_failed += st.cs_val_failed;
            total.overshoots += st.overshoots;
            total.with_promotions += st.with_promotions;
            total.promoted_cbvs += st.promoted_cbvs;
            total.promoted_srvs += st.promoted_srvs;
            total.promoted_table_srvs += st.promoted_table_srvs;
            total.bundled_srvs += st.bundled_srvs;
            total.promoted_samplers += st.promoted_samplers;
            total.promoted_table_uavs += st.promoted_table_uavs;
            total.packed_shifts += st.packed_shifts;
            total.dxil_bytes += st.dxil_bytes;
            total.root_dwords_sum += st.root_dwords_sum;
            total.max_root_dwords = total.max_root_dwords.max(st.max_root_dwords);
            for (k, n) in st.fail_reasons {
                *total.fail_reasons.entry(k).or_default() += n;
            }
            for (k, (n, ex)) in st.val_reasons {
                let e = total.val_reasons.entry(k).or_insert((0, ex));
                e.0 += n;
            }
        }
        total
    });

    let elapsed = t0.elapsed().as_secs_f64();
    let promote_env = std::env::var("REVIVE_PROMOTE_BINDINGS").unwrap_or_else(|_| "1".into());
    println!(
        "=== CORPUS VALIDATION (wave={wave}, PROMOTE={promote_env}, dxc_opt={}, {:.2}s, {threads}T) ===",
        vx_shader::emit::dxc_opt_enabled(),
        elapsed
    );
    println!(
        "containers={} translated={} (CS={}) failed={} validated={} val_failed={} (CS_val_failed={}) overshoots(>64DW)={}",
        containers.len(),
        merged.translated,
        merged.cs_translated,
        merged.failed,
        merged.translated - merged.val_failed,
        merged.val_failed,
        merged.cs_val_failed,
        merged.overshoots
    );
    println!(
        "promotions: shaders_with_promo={} ({:.1}%) cbvs={} root_srvs={} table_srvs={} bundled={} samplers={} table_uavs={} packed_shifts={}",
        merged.with_promotions,
        100.0 * merged.with_promotions as f64 / merged.translated.max(1) as f64,
        merged.promoted_cbvs,
        merged.promoted_srvs,
        merged.promoted_table_srvs,
        merged.bundled_srvs,
        merged.promoted_samplers,
        merged.promoted_table_uavs,
        merged.packed_shifts
    );
    println!(
        "dxil_total={} MiB, avg_root_dwords={:.2}, max_root_dwords={}",
        merged.dxil_bytes / (1024 * 1024),
        merged.root_dwords_sum as f64 / merged.translated.max(1) as f64,
        merged.max_root_dwords
    );
    let mut non_preexisting_val = 0usize;
    for (reason, (count, ex)) in &merged.val_reasons {
        println!("  dxil_val ({count:5}): {reason}  [e.g. {ex}]");
        let known_preexisting = reason.contains("Pipeline State Validation")
            || reason.contains("WaveSize")
            || reason.contains("Program Output Signature")
            || reason.contains("Program Input Signature")
            || reason.contains("vertex plus primitive output size is greater than 32768");
        if !known_preexisting {
            non_preexisting_val += *count;
        }
    }
    assert_eq!(merged.cs_val_failed, 0, "Compute DXIL validation failures detected!");
    assert_eq!(non_preexisting_val, 0, "New non-preexisting DXIL validation failures detected!");
    assert_eq!(merged.overshoots, 0, "Root signature >64 DWORD overshoots detected!");
}

/// Phase 4 A/B benchmark of `REVIVE_DXC_OPT` (`0` vs `1`) on RX 9070 XT:
/// measures translation/optimization latency, DXIL byte size, `dxil.dll` validation,
/// real D3D12 PSO compilation time, and real GPU dispatch timing + bit-exact output parity.
#[cfg(feature = "host")]
#[test]
#[ignore]
fn bench_p4_dxc_opt_ab_gpu() {
    use vx_shader::emit::dxc_opt::{DEFAULT_PASSES, DxcOptimizer};
    use vx_shader::emit::host::Host;
    use vx_shader::emit::validator::Validator;

    let ctx = GpuCtx::new();
    println!("GPU: {}", ctx.adapter_name);
    let host = Host::new().expect("Host::new");
    let mut val = Validator::load(Validator::default_path().as_deref()).expect("dxil.dll");
    let mut opt = DxcOptimizer::load(DxcOptimizer::default_path().as_deref())
        .expect("dxcompiler.dll DxcOptimizer");
    let pass_count = opt.available_pass_count().expect("available_pass_count");
    println!("DxcOptimizer loaded: {pass_count} available LLVM passes");

    vx_shader::emit::set_host_max_wave(64);
    vx_shader::emit::set_host_amd(true);
    vx_shader::emit::set_host_amd_rdna4(true);

    // Part 1: Real corpus largest compute + pixel + mesh shaders A/B (translate + optimize + validate + RX 9070 XT PSO compile).
    if let Some(path) = std::env::var_os("VX_BENCH_CORPUS_BIN").map(PathBuf::from) {
        let containers = load_corpus_containers(&path);
        // Select the 8 largest compute shaders, 4 largest pixel shaders, and 4 largest mesh shaders.
        let mut by_stage: [Vec<(usize, usize, u64)>; 3] = Default::default();
        for (idx, c) in containers.iter().enumerate() {
            let Ok(parsed) = vx_shader::Container::parse(c) else { continue };
            let Some(part) = parsed.part(vx_shader::FourCC::DXIL) else { continue };
            let Ok(progs) = vx_shader::native_programs(part.data) else { continue };
            for p in &progs {
                let bucket = match p.stage {
                    vx_shader::HwStage::Cs => 0,
                    vx_shader::HwStage::Ps => 1,
                    vx_shader::HwStage::Ms => 2,
                    _ => continue,
                };
                by_stage[bucket].push((p.code.len(), idx, vx_shader::emit::code_key(&p.code)));
            }
        }
        let mut picked: Vec<(usize, u64)> = Vec::new();
        for (bucket, take_n) in [(0usize, 8usize), (1, 4), (2, 4)] {
            by_stage[bucket].sort_unstable_by(|a, b| b.0.cmp(&a.0));
            for &(_, idx, key) in by_stage[bucket].iter().take(take_n) {
                picked.push((idx, key));
            }
        }
        println!("\n--- Real Corpus Top-16 Heavy Shaders: REVIVE_DXC_OPT=0 vs =1 ---");
        let mut total_tr_ms = 0.0f64;
        let mut total_opt_ms = 0.0f64;
        let mut total_off_bytes = 0usize;
        let mut total_on_bytes = 0usize;
        let mut total_off_pso = 0.0f64;
        let mut total_on_pso = 0.0f64;
        let mut cs_count = 0usize;
        for (idx, short) in picked {
            let c = &containers[idx];
            let t_tr = Instant::now();
            let Ok(mut hs_off) = vx_shader::emit::translate(c) else { continue };
            let tr_ms = t_tr.elapsed().as_secs_f64() * 1000.0;
            if hs_off.stage == vx_shader::HwStage::Cs {
                val.validate(&mut hs_off.dxil).expect("validate cs off");
            }

            let cont = vx_shader::Container::parse(&hs_off.dxil).expect("parse dxil");
            let dxil_part = cont.part(vx_shader::FourCC(*b"DXIL")).expect("DXIL part");
            let bc_off = u32::from_le_bytes(dxil_part.data[16..20].try_into().unwrap()) as usize;
            let bc_len = u32::from_le_bytes(dxil_part.data[20..24].try_into().unwrap()) as usize;
            let raw_bc = &dxil_part.data[8 + bc_off..8 + bc_off + bc_len];

            let t_opt = Instant::now();
            let opt_bc = opt.optimize(raw_bc, DEFAULT_PASSES).expect("dxc optimize");
            let opt_ms = t_opt.elapsed().as_secs_f64() * 1000.0;
            total_tr_ms += tr_ms;
            total_opt_ms += opt_ms;
            total_off_bytes += raw_bc.len();
            total_on_bytes += opt_bc.len();

            let mut hs_on = hs_off.clone();
            let mut new_dxil_part = dxil_part.data[..8 + bc_off].to_vec();
            let pad = (4 - (opt_bc.len() % 4)) % 4;
            let total_dwords = ((opt_bc.len() + pad) / 4 + 6) as u32;
            new_dxil_part[4..8].copy_from_slice(&total_dwords.to_le_bytes());
            new_dxil_part[20..24].copy_from_slice(&(opt_bc.len() as u32).to_le_bytes());
            new_dxil_part.extend_from_slice(&opt_bc);
            new_dxil_part.resize(new_dxil_part.len() + pad, 0);
            let mut parts_data: Vec<(vx_shader::FourCC, Vec<u8>)> = cont
                .parts
                .iter()
                .map(|p| {
                    if p.fourcc == vx_shader::FourCC(*b"DXIL") {
                        (p.fourcc, new_dxil_part.clone())
                    } else {
                        (p.fourcc, p.data.to_vec())
                    }
                })
                .collect();
            let mut rebuilt = Vec::new();
            rebuilt.extend_from_slice(b"DXBC");
            rebuilt.extend_from_slice(&[0u8; 16]);
            rebuilt.extend_from_slice(&1u32.to_le_bytes());
            rebuilt.extend_from_slice(&0u32.to_le_bytes());
            rebuilt.extend_from_slice(&(parts_data.len() as u32).to_le_bytes());
            let mut offset = 32 + 4 * parts_data.len();
            for (_, data) in &parts_data {
                rebuilt.extend_from_slice(&(offset as u32).to_le_bytes());
                offset += 8 + data.len();
            }
            for (cc, data) in parts_data.drain(..) {
                rebuilt.extend_from_slice(&cc.0);
                rebuilt.extend_from_slice(&(data.len() as u32).to_le_bytes());
                rebuilt.extend_from_slice(&data);
            }
            let total_len = rebuilt.len() as u32;
            rebuilt[24..28].copy_from_slice(&total_len.to_le_bytes());
            hs_on.dxil = rebuilt;
            if hs_on.stage == vx_shader::HwStage::Cs {
                val.validate(&mut hs_on.dxil).expect("validate cs on");
            }

            if hs_off.stage == vx_shader::HwStage::Cs {
                let t0 = Instant::now();
                let _ = host.compute_pipeline(&hs_off).expect("pso off");
                let pso_off = t0.elapsed().as_secs_f64() * 1000.0;
                let t1 = Instant::now();
                let _ = host.compute_pipeline(&hs_on).expect("pso on");
                let pso_on = t1.elapsed().as_secs_f64() * 1000.0;
                total_off_pso += pso_off;
                total_on_pso += pso_on;
                cs_count += 1;
                println!(
                    "  {short:016x} (CS): tr={tr_ms:6.2}ms opt={opt_ms:6.2}ms | bc {:7} -> {:7} B ({:+.1}%) | PSO {pso_off:7.2} -> {pso_on:7.2} ms",
                    raw_bc.len(),
                    opt_bc.len(),
                    100.0 * (opt_bc.len() as f64 - raw_bc.len() as f64) / raw_bc.len() as f64
                );
            } else {
                println!(
                    "  {short:016x} ({:?}): tr={tr_ms:6.2}ms opt={opt_ms:6.2}ms | bc {:7} -> {:7} B ({:+.1}%)",
                    hs_off.stage,
                    raw_bc.len(),
                    opt_bc.len(),
                    100.0 * (opt_bc.len() as f64 - raw_bc.len() as f64) / raw_bc.len() as f64
                );
            }
        }
        if total_off_bytes > 0 {
            println!(
                "SUMMARY (top-16 heavy, {cs_count} CS PSOs): tr={total_tr_ms:.2} ms, opt_overhead={total_opt_ms:.2} ms ({:.2}x tr), bitcode {total_off_bytes} -> {total_on_bytes} B ({:+.1}%), CS PSO compile {total_off_pso:.2} -> {total_on_pso:.2} ms ({:.2}x)",
                total_opt_ms / total_tr_ms.max(0.01),
                100.0 * (total_on_bytes as f64 - total_off_bytes as f64) / total_off_bytes as f64,
                total_off_pso / total_on_pso.max(0.01)
            );
        }
    }

    // Part 2: Real RX 9070 XT GPU dispatch A/B (`DXC_OPT=0` vs `DXC_OPT=1`) on a heavy
    // looping compute shader (256 iterations of dependent FMA + bitops + conditionals)
    // with hardware timestamp queries and 100% bit-exact readback verification.
    let mut ctx_mut = GpuCtx::new();
    let hlsl_src = r#"
cbuffer Params : register(b0, space0) { uint4 ud[2]; };
RWByteAddressBuffer dst : register(u0, space1);
[numthreads(64, 1, 1)]
void main(uint3 dtid : SV_DispatchThreadID) {
    uint id = dtid.x;
    float a = asfloat(0x3f800000u + (id & 1023u) * 16u);
    float b = asfloat(ud[0].x);
    float acc = 0.0f;
    uint m = id ^ ud[0].y;
    [loop]
    for (uint i = 0u; i < 256u; ++i) {
        uint k = (m + i * 3u) & 255u;
        float x = a + (float)k * 0.00390625f;
        float y = x * b + 0.125f;
        float z = (x * b + 0.125f) * 0.5f + y;
        acc += ((k & 1u) != 0u) ? (z * 0.999f) : (z * 1.001f);
        m = (m * 1664525u + 1013904223u);
    }
    dst.Store((id & 65535u) << 2u, asuint(acc) ^ m);
}
"#;
    // Compile with -Od so DXC emits unoptimized bitcode resembling translated DXIL, then A/B DxcOptimizer!
    let dxc = find_dxc().expect("dxc.exe");
    let tmp_dir = std::env::temp_dir().join("vx_shader_p4_bench");
    let _ = std::fs::create_dir_all(&tmp_dir);
    let hlsl_path = tmp_dir.join("dxc_opt_ab_kernel.hlsl");
    let dxil_path = tmp_dir.join("dxc_opt_ab_kernel.dxil");
    std::fs::write(&hlsl_path, hlsl_src).expect("write kernel");
    let out = std::process::Command::new(dxc)
        .args([
            "-nologo", "-T", "cs_6_6", "-E", "main", "-HV", "2021", "-Od",
            "-Qstrip_reflect", "-Qstrip_debug",
            "-Fo", dxil_path.to_str().unwrap(),
            hlsl_path.to_str().unwrap(),
        ])
        .output()
        .expect("dxc -Od");
    assert!(out.status.success(), "dxc -Od failed: {}", String::from_utf8_lossy(&out.stderr));
    let mut dxil_off = std::fs::read(&dxil_path).expect("read dxil_off");
    val.validate(&mut dxil_off).expect("val dxil_off");

    let cont = vx_shader::Container::parse(&dxil_off).expect("parse");
    let dxil_part = cont.part(vx_shader::FourCC(*b"DXIL")).expect("DXIL");
    let bc_off = u32::from_le_bytes(dxil_part.data[16..20].try_into().unwrap()) as usize;
    let bc_len = u32::from_le_bytes(dxil_part.data[20..24].try_into().unwrap()) as usize;
    let raw_bc = &dxil_part.data[8 + bc_off..8 + bc_off + bc_len];
    let t_opt = Instant::now();
    let opt_bc = opt.optimize(raw_bc, DEFAULT_PASSES).expect("dxc optimize kernel");
    let opt_ms = t_opt.elapsed().as_secs_f64() * 1000.0;

    let mut new_dxil = dxil_part.data[..8 + bc_off].to_vec();
    let pad = (4 - (opt_bc.len() % 4)) % 4;
    let total_dwords = ((opt_bc.len() + pad) / 4 + 6) as u32;
    new_dxil[4..8].copy_from_slice(&total_dwords.to_le_bytes());
    new_dxil[20..24].copy_from_slice(&(opt_bc.len() as u32).to_le_bytes());
    new_dxil.extend_from_slice(&opt_bc);
    new_dxil.resize(new_dxil.len() + pad, 0);
    let mut dxil_on = Vec::new();
    let parts_data: Vec<(vx_shader::FourCC, Vec<u8>)> = cont
        .parts
        .iter()
        .map(|p| {
            if p.fourcc == vx_shader::FourCC(*b"DXIL") {
                (p.fourcc, new_dxil.clone())
            } else {
                (p.fourcc, p.data.to_vec())
            }
        })
        .collect();
    dxil_on.extend_from_slice(b"DXBC");
    dxil_on.extend_from_slice(&[0u8; 16]);
    dxil_on.extend_from_slice(&1u32.to_le_bytes());
    dxil_on.extend_from_slice(&0u32.to_le_bytes());
    dxil_on.extend_from_slice(&(parts_data.len() as u32).to_le_bytes());
    let mut off = 32 + 4 * parts_data.len();
    for (_, d) in &parts_data {
        dxil_on.extend_from_slice(&(off as u32).to_le_bytes());
        off += 8 + d.len();
    }
    for (cc, d) in parts_data {
        dxil_on.extend_from_slice(&cc.0);
        dxil_on.extend_from_slice(&(d.len() as u32).to_le_bytes());
        dxil_on.extend_from_slice(&d);
    }
    let total_len = dxil_on.len() as u32;
    dxil_on[24..28].copy_from_slice(&total_len.to_le_bytes());
    val.validate(&mut dxil_on).expect("val dxil_on");

    // Root sig: b0 space0 (8 dwords), u0 space1 (root UAV).
    let root = {
        let params = [
            D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                        Num32BitValues: 8,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                        ShaderRegister: 0,
                        RegisterSpace: 1,
                        Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    NumParameters: 2,
                    pParameters: params.as_ptr(),
                    NumStaticSamplers: 0,
                    pStaticSamplers: std::ptr::null(),
                    Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
                },
            },
        };
        let mut blob = None;
        // SAFETY: valid root signature descriptor and out blob.
        unsafe {
            D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).expect("serialize");
            let blob = blob.unwrap();
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            ctx_mut.device.CreateRootSignature::<ID3D12RootSignature>(0, bytes).expect("CreateRootSignature")
        }
    };
    let (pso_off, pso_off_ms) = make_compute_pso(&ctx_mut.device, &root, &dxil_off);
    let (pso_on, pso_on_ms) = make_compute_pso(&ctx_mut.device, &root, &dxil_on);

    const OUT_DWORDS: usize = 65536;
    let out_buf = create_buffer(
        &ctx_mut.device,
        (OUT_DWORDS * 4) as u64,
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    );
    let rb_buf = create_buffer(
        &ctx_mut.device,
        (OUT_DWORDS * 4) as u64,
        D3D12_HEAP_TYPE_READBACK,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );

    let mut run_kernel = |label: &str, pso: &ID3D12PipelineState| -> (f64, Vec<u32>) {
        let ud = [0.75f32.to_bits(), 0x1357_9BDFu32, 0, 0, 0, 0, 0, 0];
        let mut measure = |reps: u32| -> f64 {
            // SAFETY: valid compute root bindings, dispatches, and GPU timestamp queries.
            unsafe {
                ctx_mut.reset();
                ctx_mut.list.SetComputeRootSignature(&root);
                ctx_mut.list.SetPipelineState(pso);
                ctx_mut.list.SetComputeRoot32BitConstants(0, 8, ud.as_ptr().cast(), 0);
                ctx_mut.list.SetComputeRootUnorderedAccessView(1, out_buf.GetGPUVirtualAddress());
                ctx_mut.list.EndQuery(&ctx_mut.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                for _ in 0..reps {
                    ctx_mut.list.Dispatch(16384, 1, 1);
                }
                ctx_mut.list.EndQuery(&ctx_mut.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                ctx_mut.list.ResolveQueryData(&ctx_mut.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &ctx_mut.query_readback, 0);
                ctx_mut.execute_and_wait();
                ctx_mut.read_timestamp_us() / f64::from(reps)
            }
        };
        let _ = measure(4);
        let mut samples = [0.0f64; 9];
        for s in &mut samples {
            *s = measure(32);
        }
        let us = median(&mut samples);
        // Read back output buffer for bit-exact parity verification.
        // SAFETY: valid barrier + copy + map on live buffers.
        let got = unsafe {
            ctx_mut.reset();
            let b0 = D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::transmute_copy(&out_buf),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                    }),
                },
            };
            ctx_mut.list.ResourceBarrier(&[b0]);
            ctx_mut.list.CopyResource(&rb_buf, &out_buf);
            let b1 = D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::transmute_copy(&out_buf),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: D3D12_RESOURCE_STATE_COPY_SOURCE,
                        StateAfter: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    }),
                },
            };
            ctx_mut.list.ResourceBarrier(&[b1]);
            ctx_mut.execute_and_wait();
            let mut ptr = std::ptr::null_mut();
            rb_buf.Map(0, None, Some(&mut ptr)).expect("map rb");
            let v = std::slice::from_raw_parts(ptr.cast::<u32>(), OUT_DWORDS).to_vec();
            rb_buf.Unmap(0, None);
            v
        };
        println!("  GPU kernel ({label}): {us:.2} us/dispatch");
        (us, got)
    };

    println!("\n--- RX 9070 XT Compute Dispatch A/B (16384x64 threads, 256-iter loop) ---");
    let (off_us, off_out) = run_kernel("DXC_OPT=0", &pso_off);
    let (on_us, on_out) = run_kernel("DXC_OPT=1", &pso_on);
    assert_eq!(off_out, on_out, "DXC_OPT=0 vs =1 GPU output mismatch!");
    println!(
        "  => Kernel A/B: bc {} -> {} B ({:+.1}%), opt={opt_ms:.2}ms, PSO {pso_off_ms:.2} -> {pso_on_ms:.2}ms, GPU {off_us:.2} -> {on_us:.2} us ({:.2}x) [100% BIT-EXACT]",
        raw_bc.len(),
        opt_bc.len(),
        100.0 * (opt_bc.len() as f64 - raw_bc.len() as f64) / raw_bc.len() as f64,
        off_us / on_us
    );
}

/// Forms of the console's `v_mul_legacy_f32` (`0 × anything = +0`), as HLSL over `a` and `b`.
/// The first is what the translator writes (`Lower::legacy_mul`); `plain` is no such multiply,
/// but what one would cost if the host had it as an instruction.
const LEGACY_FORMS: [(&str, &str); 6] = [
    ("two tests (now)", "select(or(a == 0.0, b == 0.0), 0.0, a * b)"),
    ("one test on min", "select(min(abs(a), abs(b)) == 0.0, 0.0, a * b)"),
    ("nested selects", "select(a == 0.0, 0.0, select(b == 0.0, 0.0, a * b))"),
    ("test of the product", "select(!(abs(a * b) > 0.0), 0.0, a * b)"),
    ("product + 0", "(a * b + 0.0)"),
    ("plain product", "(a * b)"),
];

/// Times [`LEGACY_FORMS`] on the card and compares each one's bits with the first one's over
/// every pair of a set of edge values (zeros, denormals, infinities, NaNs, the least normals).
#[test]
#[ignore = "GPU microbenchmark"]
fn bench_legacy_mul_forms_gpu() {
    const N: usize = 1 << 18;
    let mut ctx = GpuCtx::new();
    println!("GPU: {}", ctx.adapter_name);

    let mut edges: Vec<u32> = [
        0.0f32, 1.0, 0.5, 2.0, 3.1, 1.0e-20, 1.0e-30, 1.0e20, 1.0e30, f32::MAX, f32::MIN_POSITIVE,
        f32::EPSILON, 1.0e-45, 1.0e-40, f32::INFINITY,
    ]
    .iter()
    .flat_map(|x| [x.to_bits(), (-x).to_bits()])
    .collect();
    edges.extend([0x7FC0_0000, 0xFFC0_0000, 0x7FC1_2345, 0x7F80_0001]);
    let e = edges.len();

    let mut s = 0x1234_5678u32;
    let mut words = edges.clone();
    words.resize(64, 0);
    words.extend((0..N).map(|_| {
        s ^= s << 13;
        s ^= s >> 17;
        s ^= s << 5;
        (0.2 + 0.25 * (s as f32 / u32::MAX as f32)).to_bits()
    }));
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let input = create_buffer(
        &ctx.device, bytes.len() as u64, D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST,
    );
    upload_buffer(&mut ctx, &input, &bytes, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    let output = create_buffer(
        &ctx.device, (N * 4) as u64, D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    );
    let heap = raw_output_heap(&ctx.device, &output, N as u32);
    let root = make_root_sig(&ctx.device, 1, &[0], 0);

    let device = ctx.device.clone();
    let mut run = |pso: &ID3D12PipelineState, groups: u32, reps: u32| -> f64 {
        // SAFETY: records dispatches between two timestamps over live resources.
        unsafe {
            ctx.reset();
            ctx.list.SetDescriptorHeaps(&[Some(heap.clone())]);
            ctx.list.SetComputeRootSignature(&root);
            ctx.list.SetPipelineState(pso);
            ctx.list.SetComputeRootShaderResourceView(1, input.GetGPUVirtualAddress());
            ctx.list.EndQuery(&ctx.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
            for _ in 0..reps {
                ctx.list.Dispatch(groups, 1, 1);
                ctx.list.ResourceBarrier(&[uav_barrier()]);
            }
            ctx.list.EndQuery(&ctx.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
            ctx.list.ResolveQueryData(&ctx.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &ctx.query_readback, 0);
            ctx.execute_and_wait();
            ctx.read_timestamp_us() / f64::from(reps)
        }
    };
    // `precise`: no fast-math flag on the tests or the product, as the translator writes them.
    let head = |form: &str| {
        format!(
            "StructuredBuffer<float> In : register(t0, space1);\n\
             float lm(float a, float b) {{ precise float r = {form}; return r; }}\n"
        )
    };
    let mut psos = Vec::new();
    for (k, (name, form)) in LEGACY_FORMS.iter().enumerate() {
        let speed = format!(
            "{}[numthreads(64,1,1)] void main(uint i : SV_DispatchThreadID) {{\n\
             RWByteAddressBuffer Out = ResourceDescriptorHeap[0];\n\
             float s[4]; float c[4]; uint k;\n\
             for (k = 0; k < 4; k++) {{ s[k] = In[64 + ((i + k * 977) & {mask})]; c[k] = In[64 + ((i + k * 4099 + 13) & {mask})]; }}\n\
             [loop] for (uint n = 0; n < 256; n++) {{\n\
             precise float a = mad(s[1], c[0], lm(s[0], c[1]));\n\
             precise float b = mad(s[2], c[1], lm(s[1], c[2]));\n\
             precise float d = mad(s[3], c[2], lm(s[2], c[3]));\n\
             precise float e = mad(s[0], c[3], lm(s[3], c[0]));\n\
             s[0] = a + 0.1; s[1] = b + 0.1; s[2] = d + 0.1; s[3] = e + 0.1; }}\n\
             Out.Store(i * 4, asuint(s[0] + s[1] + s[2] + s[3])); }}\n",
            head(form),
            mask = N - 1,
        );
        let exact = format!(
            "{}[numthreads(64,1,1)] void main(uint i : SV_DispatchThreadID) {{\n\
             RWByteAddressBuffer Out = ResourceDescriptorHeap[0];\n\
             if (i < {total}) Out.Store(i * 4, asuint(lm(In[i / {e}], In[i % {e}]))); }}\n",
            head(form),
            total = e * e,
        );
        let speed = compile_inline_hlsl(&format!("legacy_speed_{k}"), "cs_6_6", &speed);
        let exact = compile_inline_hlsl(&format!("legacy_exact_{k}"), "cs_6_6", &exact);
        psos.push((*name, make_compute_pso(&device, &root, &speed).0, make_compute_pso(&device, &root, &exact).0));
    }
    let groups = (N / 64) as u32;
    let mut times = vec![Vec::new(); psos.len()];
    for (_, pso, _) in &psos {
        run(pso, groups, 8);
    }
    for _ in 0..15 {
        for (t, (_, pso, _)) in times.iter_mut().zip(&psos) {
            t.push(run(pso, groups, 8));
        }
    }
    let mut want: Vec<u32> = Vec::new();
    let base = median(&mut times[0].clone());
    for (k, (name, _, pso)) in psos.iter().enumerate() {
        // SAFETY: as in `run`; one dispatch whose output is read back.
        unsafe {
            ctx.reset();
            ctx.list.SetDescriptorHeaps(&[Some(heap.clone())]);
            ctx.list.SetComputeRootSignature(&root);
            ctx.list.SetPipelineState(pso);
            ctx.list.SetComputeRootShaderResourceView(1, input.GetGPUVirtualAddress());
            ctx.list.Dispatch((e * e).div_ceil(64) as u32, 1, 1);
            ctx.execute_and_wait();
        }
        let got: Vec<u32> = readback_buffer(&mut ctx, &output, e * e * 4, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
            .collect();
        if k == 0 {
            want.clone_from(&got);
        }
        let nan = |b: u32| f32::from_bits(b).is_nan();
        let differ: Vec<usize> = (0..e * e).filter(|&i| got[i] != want[i] && !(nan(got[i]) && nan(want[i]))).collect();
        let sign = differ.iter().filter(|&&i| (got[i] | want[i]) == 0x8000_0000).count();
        let us = median(&mut times[k]);
        println!("{name:22} {us:8.2} us  x{:.2}  differs {:4} of {} ({sign} only the sign of zero)", base / us, differ.len(), e * e);
        for &i in differ.iter().filter(|&&i| (got[i] | want[i]) != 0x8000_0000).take(3) {
            println!("    {:e} x {:e}: {:e}, not {:e}", f32::from_bits(edges[i / e]), f32::from_bits(edges[i % e]), f32::from_bits(got[i]), f32::from_bits(want[i]));
        }
    }
}

fn raw_output_heap(
    device: &ID3D12Device,
    output: &ID3D12Resource,
    words: u32,
) -> ID3D12DescriptorHeap {
    // SAFETY: one shader-visible heap with a raw view of the live `output` buffer in slot 0.
    unsafe {
        let h: ID3D12DescriptorHeap = device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 1,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
            .expect("CreateDescriptorHeap");
        device.CreateUnorderedAccessView(
            output,
            None,
            Some(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: words,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            }),
            h.GetCPUDescriptorHandleForHeapStart(),
        );
        h
    }
}

/// Compare the production decal reductions against the previous algorithms
/// on a real device, with the same strict DXC arithmetic as shader-replace.
#[test]
#[ignore = "requires a hardware SM 6.6 device and DXC"]
fn verify_decal_tiles_gpu() {
    const GROUPS: u32 = 4096;
    const WORDS: u32 = GROUPS * 64 * 8;
    let mut ctx = GpuCtx::new();
    println!("GPU: {}", ctx.adapter_name);
    let root = make_root_sig(&ctx.device, 1, &[], 0);
    let mut limits = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
    // SAFETY: the feature ID, structure and byte count agree.
    unsafe {
        ctx.device
            .CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS1,
                (&raw mut limits).cast(),
                size_of_val(&limits) as u32,
            )
            .expect("wave size range");
    }
    let source = include_str!("../../../shaders/replace/decal_tile.hlsli");
    let check = include_str!("decal_tile.hlsl");
    let mut evaluate = |name: &str, defines: &str| {
        let text = format!("{defines}\n{source}\n{check}");
        let bytes = compile_inline_with_flags(name, "cs_6_6", &text, &["-Gis"]);
        let pso = make_compute_pso(&ctx.device, &root, &bytes).0;
        // Never reuse the reference contents if a variant skips a store.
        let output = create_buffer(
            &ctx.device,
            u64::from(WORDS) * 4,
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );
        let heap = raw_output_heap(&ctx.device, &output, WORDS);
        // SAFETY: one 32-byte record per lane, with one raw output UAV in
        // the heap. The queue is idle before each readback and reuse.
        unsafe {
            ctx.reset();
            ctx.list.SetDescriptorHeaps(&[Some(heap.clone())]);
            ctx.list.SetComputeRootSignature(&root);
            ctx.list.SetPipelineState(&pso);
            ctx.list.Dispatch(GROUPS, 1, 1);
            ctx.execute_and_wait();
        }
        readback_buffer(
            &mut ctx,
            &output,
            WORDS as usize * 4,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )
    };
    let reference = evaluate("decal_reference", "#define REFERENCE");
    for width in [0, 32, 64] {
        if width != 0 && !(limits.WaveLaneCountMin..=limits.WaveLaneCountMax).contains(&width) {
            continue;
        }
        let defines = if width == 0 {
            String::new()
        } else {
            format!("#define WIDTH {width}")
        };
        let actual = evaluate(&format!("decal_tile_{width}"), &defines);
        for (i, (a, b)) in reference
            .chunks_exact(32)
            .zip(actual.chunks_exact(32))
            .enumerate()
        {
            assert_eq!(a, b, "wave {width}, tile {}, lane {}", i / 64, i % 64);
            assert_eq!(
                u32::from_le_bytes(b[28..32].try_into().unwrap()),
                i as u32 + 1
            );
        }
        println!(
            "wave {width} (0 = driver default), {GROUPS} tiles, {} bytes matched",
            actual.len()
        );
    }
}
