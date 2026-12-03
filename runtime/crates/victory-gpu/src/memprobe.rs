//! What the D3D12 driver takes of the process's memory per object, measured
//! outside the game (`cargo test -p victory-gpu --lib memprobe -- --ignored
//! --nocapture`): for each kind of object a batch is made and the process's
//! private bytes, its write-combined private memory (a walk of the address
//! space, `PAGE_WRITECOMBINE`), its other private memory and the system's
//! count of the card's and the PC's shared memory are read before and after.
//! The numbers per object are what `crate::membreak` cannot name ("the rest").

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Interface, PCSTR, s};

/// The process now: private bytes; private write-combined and other private
/// committed (host addresses and all); the card's and the PC's shared
/// memory as the system counts them.
#[derive(Clone, Copy, Debug, Default)]
struct Sample {
    private: i64,
    write_combined: i64,
    other_private: i64,
    card: i64,
    shared: i64,
}

fn sample(host: &crate::host::Host) -> Sample {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, PAGE_WRITECOMBINE, VirtualQuery};
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut s = Sample::default();
    let mut c = PROCESS_MEMORY_COUNTERS_EX { cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), c.cb) };
    s.private = c.PrivateUsage as i64;
    let mut at = 0usize;
    loop {
        // SAFETY: plain data filled in by the query.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        if unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } == 0 {
            break;
        }
        if m.State == MEM_COMMIT && m.Type == MEM_PRIVATE {
            if m.Protect & PAGE_WRITECOMBINE != 0 {
                s.write_combined += m.RegionSize as i64;
            } else {
                s.other_private += m.RegionSize as i64;
            }
        }
        let next = (m.BaseAddress as usize).saturating_add(m.RegionSize);
        if next <= at {
            break;
        }
        at = next;
    }
    if let Some([_, card, _, shared]) = host.video_memory() {
        s.card = card as i64;
        s.shared = shared as i64;
    }
    s
}

fn report(what: &str, count: usize, before: Sample, after: Sample) {
    let per = |a: i64, b: i64| (b - a) as f64 / count.max(1) as f64 / 1024.0;
    println!(
        "MEMPROBE {what}: {count} made; per object KiB: private {:.1}, write-combined {:.1}, other private {:.1}, card {:.1}, PC shared {:.1}; \
         in all MB: private {:.1}, write-combined {:.1}, card {:.1}, PC shared {:.1}",
        per(before.private, after.private),
        per(before.write_combined, after.write_combined),
        per(before.other_private, after.other_private),
        per(before.card, after.card),
        per(before.shared, after.shared),
        (after.private - before.private) as f64 / 1048576.0,
        (after.write_combined - before.write_combined) as f64 / 1048576.0,
        (after.card - before.card) as f64 / 1048576.0,
        (after.shared - before.shared) as f64 / 1048576.0,
    );
}

fn compile(source: &str, entry: PCSTR, target: PCSTR) -> Vec<u8> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the source and names live through the call.
    unsafe {
        if D3DCompile(source.as_ptr().cast(), source.len(), s!("probe"), None, None, entry, target, 0, 0, &mut code, Some(&mut errors))
            .is_err()
        {
            let text = errors.map(|e| String::from_utf8_lossy(std::slice::from_raw_parts(e.GetBufferPointer().cast::<u8>(), e.GetBufferSize())).into_owned());
            panic!("{source}
{text:?}");
        }
        let code = code.unwrap();
        std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize()).to_vec()
    }
}

/// A compute shader with its own root signature, made distinct by `n` (a
/// driver may share the code of identical ones), about as long as a
/// title's: `steps` loads and stores.
fn compute_source(n: usize, steps: usize) -> String {
    let mut body = String::new();
    for i in 0..steps {
        body.push_str(&format!("    v = v * {}.0 + b.Load(({i} + id.x * 4) * 4); b.Store(({i} * 4 + 64 + id.x * 256), v);\n", n + i + 1));
    }
    format!(
        "#define RS \"RootConstants(num32BitConstants=4, b0), UAV(u0)\"\n\
         cbuffer C : register(b0) {{ uint4 k; }};\n\
         RWByteAddressBuffer b : register(u0);\n\
         [RootSignature(RS)] [numthreads(64, 1, 1)]\n\
         void main(uint3 id : SV_DispatchThreadID) {{\n    uint v = k.x + {n};\n{body}}}\n"
    )
}

fn graphics_sources(n: usize) -> (String, String) {
    let vs = format!(
        "#define RS \"RootFlags(ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT), RootConstants(num32BitConstants=16, b0), DescriptorTable(SRV(t0, numDescriptors=8)), StaticSampler(s0)\"\n\
         cbuffer C : register(b0) {{ float4x4 m; }};\n\
         struct V {{ float4 at : SV_Position; float2 uv : TEXCOORD0; float3 n : NORMAL; }};\n\
         [RootSignature(RS)] V main(float3 p : POSITION, float2 uv : TEXCOORD0, float3 nm : NORMAL) {{\n\
         V v; v.at = mul(m, float4(p * {n}.0, 1)); v.uv = uv; v.n = nm; return v; }}\n"
    );
    let ps = format!(
        "#define RS \"RootFlags(ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT), RootConstants(num32BitConstants=16, b0), DescriptorTable(SRV(t0, numDescriptors=8)), StaticSampler(s0)\"\n\
         Texture2D<float4> t[8] : register(t0); SamplerState s0 : register(s0);\n\
         struct V {{ float4 at : SV_Position; float2 uv : TEXCOORD0; float3 n : NORMAL; }};\n\
         [RootSignature(RS)] float4 main(V v) : SV_Target {{\n\
         float4 c = 0; [unroll] for (int i = 0; i < 8; i++) c += t[i].Sample(s0, v.uv * (i + {n}));\n\
         return c * saturate(dot(v.n, float3(0.3, 0.5, 0.8))); }}\n"
    );
    (vs, ps)
}

fn root_of(device: &ID3D12Device, code: &[u8]) -> ID3D12RootSignature {
    // SAFETY: bytecode with a root signature in it.
    unsafe { device.CreateRootSignature(0, code) }.unwrap()
}

fn compute_pso(device: &ID3D12Device, code: &[u8], root: &ID3D12RootSignature) -> ID3D12PipelineState {
    let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        // SAFETY: a borrowed pointer the description never releases.
        pRootSignature: unsafe { std::mem::transmute_copy(root) },
        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
        ..Default::default()
    };
    // SAFETY: a valid description.
    unsafe { device.CreateComputePipelineState(&desc) }.unwrap()
}

fn graphics_desc(vs: &[u8], ps: &[u8], root: &ID3D12RootSignature, layout: &[D3D12_INPUT_ELEMENT_DESC]) -> D3D12_GRAPHICS_PIPELINE_STATE_DESC {
    let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
        // SAFETY: as in `compute_pso`.
        pRootSignature: unsafe { std::mem::transmute_copy(root) },
        VS: D3D12_SHADER_BYTECODE { pShaderBytecode: vs.as_ptr().cast(), BytecodeLength: vs.len() },
        PS: D3D12_SHADER_BYTECODE { pShaderBytecode: ps.as_ptr().cast(), BytecodeLength: ps.len() },
        SampleMask: u32::MAX,
        RasterizerState: D3D12_RASTERIZER_DESC {
            FillMode: D3D12_FILL_MODE_SOLID,
            CullMode: D3D12_CULL_MODE_BACK,
            DepthClipEnable: true.into(),
            ..Default::default()
        },
        DepthStencilState: D3D12_DEPTH_STENCIL_DESC {
            DepthEnable: true.into(),
            DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL,
            DepthFunc: D3D12_COMPARISON_FUNC_LESS,
            ..Default::default()
        },
        InputLayout: D3D12_INPUT_LAYOUT_DESC { pInputElementDescs: layout.as_ptr(), NumElements: layout.len() as u32 },
        PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
        NumRenderTargets: 1,
        DSVFormat: DXGI_FORMAT_D32_FLOAT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        ..Default::default()
    };
    desc.RTVFormats[0] = DXGI_FORMAT_R16G16B16A16_FLOAT;
    desc.BlendState.RenderTarget[0].RenderTargetWriteMask = 0xf;
    desc
}

fn buffer_desc(size: u64, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    }
}

fn committed(device: &ID3D12Device, heap: D3D12_HEAP_PROPERTIES, size: u64, flags: D3D12_RESOURCE_FLAGS, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
    let mut out: Option<ID3D12Resource> = None;
    // SAFETY: a valid description.
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &buffer_desc(size, flags), state, None, &mut out) }.unwrap();
    out.unwrap()
}

/// Settles what the driver does lazily, then samples.
fn settled(host: &crate::host::Host) -> Sample {
    std::thread::sleep(std::time::Duration::from_millis(300));
    sample(host)
}

/// Committed buffers on the card by size, and placed ones in one heap: what
/// the card (and the process's commit) takes per buffer.
#[test]
#[ignore = "measures the driver's memory per buffer on the host GPU; run by hand with --nocapture"]
fn card_buffers_by_size() {
    let Some(host) = crate::host::host() else { return };
    let device = &host.device;
    let default = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    for (size, uav) in [(256u64, true), (64 << 10, false), (64 << 10, true), (128 << 10, true), (256 << 10, true), (320 << 10, true), (1 << 20, true), (4 << 20, true)] {
        let flags = if uav { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE };
        let before = settled(host);
        let made: Vec<ID3D12Resource> = (0..500).map(|_| committed(device, default, size, flags, D3D12_RESOURCE_STATE_COMMON)).collect();
        let after = settled(host);
        // SAFETY: a plain query.
        let info = unsafe { device.GetResourceAllocationInfo(0, &[buffer_desc(size, flags)]) };
        report(&format!("committed card buffers of {} KiB (uav {uav}; allocation info {} KiB, alignment {} KiB)", size >> 10, info.SizeInBytes >> 10, info.Alignment >> 10), made.len(), before, after);
        drop(made);
    }
    // Placed: 500 buffers of 64 KiB in one heap of 32 MiB.
    let before = settled(host);
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: a valid description.
    unsafe {
        device.CreateHeap(
            &D3D12_HEAP_DESC { SizeInBytes: 500 * (64 << 10), Properties: default, Alignment: 0, Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS },
            &mut heap,
        )
    }
    .unwrap();
    let heap = heap.unwrap();
    let placed: Vec<ID3D12Resource> = (0..500u64)
        .map(|i| {
            let mut out: Option<ID3D12Resource> = None;
            // SAFETY: a piece of the heap of its own.
            unsafe {
                device.CreatePlacedResource(&heap, i * (64 << 10), &buffer_desc(64 << 10, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS), D3D12_RESOURCE_STATE_COMMON, None, &mut out)
            }
            .unwrap();
            out.unwrap()
        })
        .collect();
    let after = settled(host);
    report("placed card buffers of 64 KiB in one heap", placed.len(), before, after);
    // The same through `crate::pool::card_buffer`, as the card sides of
    // title buffers' copies are made.
    for size in [64u64 << 10, 192 << 10, 320 << 10] {
        let before = settled(host);
        let cut: Vec<ID3D12Resource> = (0..500).filter_map(|_| crate::pool::card_buffer(device, size)).collect();
        let after = settled(host);
        report(&format!("card buffers of {} KiB cut from blocks (crate::pool::card_buffer)", size >> 10), cut.len(), before, after);
    }
}

#[test]
#[ignore = "measures the driver's memory per object on the host GPU; run by hand with --nocapture"]
fn driver_memory_per_object() {
    let Some(host) = crate::host::host() else { return };
    let device = &host.device;
    let n_pso: usize = std::env::var("MEMPROBE_PSOS").ok().and_then(|v| v.parse().ok()).unwrap_or(1000);

    // Compute pipelines, each its own code.
    let codes: Vec<Vec<u8>> = (0..n_pso).map(|n| compute_source(n, 24)).map(|src| compile(&src, s!("main"), s!("cs_5_1"))).collect();
    let root = root_of(device, &codes[0]);
    let before = settled(host);
    let psos: Vec<ID3D12PipelineState> = codes.iter().map(|c| compute_pso(device, c, &root)).collect();
    let after = settled(host);
    report("compute pipelines (distinct code)", psos.len(), before, after);

    // Graphics pipelines (vertex + pixel), each its own code.
    let layout = [
        D3D12_INPUT_ELEMENT_DESC { SemanticName: s!("POSITION"), Format: DXGI_FORMAT_R32G32B32_FLOAT, AlignedByteOffset: 0, ..Default::default() },
        D3D12_INPUT_ELEMENT_DESC { SemanticName: s!("TEXCOORD"), Format: DXGI_FORMAT_R32G32_FLOAT, AlignedByteOffset: 12, ..Default::default() },
        D3D12_INPUT_ELEMENT_DESC { SemanticName: s!("NORMAL"), Format: DXGI_FORMAT_R32G32B32_FLOAT, AlignedByteOffset: 20, ..Default::default() },
    ];
    let shaders: Vec<(Vec<u8>, Vec<u8>)> = (0..n_pso)
        .map(|n| {
            let (vs, ps) = graphics_sources(n);
            (compile(&vs, s!("main"), s!("vs_5_1")), compile(&ps, s!("main"), s!("ps_5_1")))
        })
        .collect();
    let groot = root_of(device, &shaders[0].0);
    let before = settled(host);
    let gpsos: Vec<ID3D12PipelineState> = shaders
        .iter()
        // SAFETY: a valid description.
        .map(|(vs, ps)| unsafe { device.CreateGraphicsPipelineState(&graphics_desc(vs, ps, &groot, &layout)) }.unwrap())
        .collect();
    let after = settled(host);
    report("graphics pipelines (distinct code)", gpsos.len(), before, after);

    // The same through a pipeline library: stored, serialized, a new library
    // made from the bytes, the pipelines loaded from it.
    if let Ok(device1) = device.cast::<ID3D12Device1>() {
        // SAFETY: an empty library, then stores of live pipelines.
        let library: ID3D12PipelineLibrary = unsafe { device1.CreatePipelineLibrary(&[]) }.unwrap();
        let names: Vec<Vec<u16>> = (0..gpsos.len()).map(|i| format!("p{i}\0").encode_utf16().collect()).collect();
        for (name, pso) in names.iter().zip(&gpsos) {
            // SAFETY: a live pipeline, a terminated name.
            unsafe { library.StorePipeline(windows::core::PCWSTR(name.as_ptr()), pso) }.unwrap();
        }
        // SAFETY: plain queries and a buffer of the size asked.
        let blob = unsafe {
            let size = library.GetSerializedSize();
            let mut blob = vec![0u8; size];
            library.Serialize(&mut blob).unwrap();
            blob
        };
        drop(library);
        let before = settled(host);
        // SAFETY: the bytes live as long as the library.
        let loaded_from: ID3D12PipelineLibrary = unsafe { device1.CreatePipelineLibrary(&blob) }.unwrap();
        let after_library = settled(host);
        report("pipeline library made from its bytes (one)", 1, before, after_library);
        let loaded: Vec<ID3D12PipelineState> = names
            .iter()
            .zip(&shaders)
            .map(|(name, (vs, ps))| {
                let desc = graphics_desc(vs, ps, &groot, &layout);
                // SAFETY: a description the library has the pipeline of.
                unsafe { loaded_from.LoadGraphicsPipeline(windows::core::PCWSTR(name.as_ptr()), &desc) }.unwrap()
            })
            .collect();
        let after = settled(host);
        report("graphics pipelines loaded from a library (beside those made)", loaded.len(), after_library, after);
        let before = settled(host);
        drop(loaded);
        drop(loaded_from);
        let after = settled(host);
        report("those loaded and their library released (negative: given back)", gpsos.len(), before, after);
    }
    let before = settled(host);
    drop(gpsos);
    drop(psos);
    let after = settled(host);
    report("all made pipelines released (negative: given back)", 2 * n_pso, before, after);

    // Committed buffers, by kind.
    let kinds: [(&str, D3D12_HEAP_PROPERTIES, D3D12_RESOURCE_FLAGS, D3D12_RESOURCE_STATES); 4] = [
        ("committed default buffers of 64 KiB (card)", D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON),
        ("committed upload buffers of 64 KiB", D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() }, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ),
        ("committed readback buffers of 64 KiB", D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() }, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST),
        (
            "committed custom write-back buffers of 64 KiB (host copies)",
            D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            },
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COMMON,
        ),
    ];
    for (what, heap, flags, state) in kinds {
        let before = settled(host);
        let made: Vec<ID3D12Resource> = (0..2000).map(|_| committed(device, heap, 64 << 10, flags, state)).collect();
        let after = settled(host);
        report(what, made.len(), before, after);
        if heap.Type != D3D12_HEAP_TYPE_DEFAULT {
            let before = after;
            for r in &made {
                let mut p = std::ptr::null_mut();
                // SAFETY: a CPU-visible buffer.
                unsafe { r.Map(0, None, Some(&mut p)) }.unwrap();
            }
            let after = settled(host);
            report(&format!("{what}, mapped"), made.len(), before, after);
        }
    }
    // Card memory the CPU maps (resizable BAR), as windows of title memory.
    if host.mapped_card_memory() {
        let before = settled(host);
        let made: Vec<(ID3D12Resource, *mut u8)> = (0..256).filter_map(|_| host.mapped_card_buffer(4 << 20, true)).collect();
        let after = settled(host);
        report("card buffers of 4 MiB the CPU maps (GPU upload heap)", made.len(), before, after);
    }

    // Command allocators and lists, each recording 4,000 dispatches.
    let before = settled(host);
    let mut lists = Vec::new();
    for _ in 0..100 {
        // SAFETY: plain object creation and recording on our own objects.
        unsafe {
            let a: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let l: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &a, None).unwrap();
            l.Close().unwrap();
            lists.push((a, l));
        }
    }
    let after_made = settled(host);
    report("command allocators with a list, empty", lists.len(), before, after_made);
    let pso = compute_pso(device, &codes[0], &root);
    let target = committed(device, D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }, 1 << 20, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON);
    for (a, l) in &lists {
        // SAFETY: as above.
        unsafe {
            a.Reset().unwrap();
            l.Reset(a, &pso).unwrap();
            l.SetComputeRootSignature(&root);
            l.SetComputeRootUnorderedAccessView(1, target.GetGPUVirtualAddress());
            for i in 0..4000u32 {
                l.SetComputeRoot32BitConstant(0, i, 0);
                l.Dispatch(1, 1, 1);
            }
            l.Close().unwrap();
        }
    }
    let after = settled(host);
    report("command allocators after recording 4,000 dispatches each", lists.len(), after_made, after);

    // Descriptor heaps, shader-visible and not.
    for (what, visible) in [("shader-visible view heap of 1,048,576", true), ("CPU-only view heap of 1,048,576", false)] {
        let before = settled(host);
        // SAFETY: a valid description.
        let heap: ID3D12DescriptorHeap = unsafe {
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 1 << 20,
                Flags: if visible { D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE } else { D3D12_DESCRIPTOR_HEAP_FLAG_NONE },
                NodeMask: 0,
            })
        }
        .unwrap();
        let after = settled(host);
        report(what, 1, before, after);
        drop(heap);
    }
    // Query heaps and fences.
    let before = settled(host);
    // SAFETY: a valid description.
    let queries: ID3D12QueryHeap = unsafe {
        let mut q: Option<ID3D12QueryHeap> = None;
        device
            .CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 65536, NodeMask: 0 }, &mut q)
            .unwrap();
        q.unwrap()
    };
    let after = settled(host);
    report("timestamp query heap of 65,536", 1, before, after);
    drop(queries);
    let before = settled(host);
    // SAFETY: plain fences.
    let fences: Vec<ID3D12Fence> = (0..2000).map(|_| unsafe { device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.unwrap()).collect();
    let after = settled(host);
    report("fences", fences.len(), before, after);
    // Texture blocks (heaps of 64 MiB, as `crate::pool`) with placed textures.
    let before = settled(host);
    let blocks: Vec<ID3D12Heap> = (0..16)
        .map(|_| {
            let mut h: Option<ID3D12Heap> = None;
            // SAFETY: a valid description.
            unsafe {
                device.CreateHeap(
                    &D3D12_HEAP_DESC {
                        SizeInBytes: 64 << 20,
                        Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                        Alignment: 0,
                        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES,
                    },
                    &mut h,
                )
            }
            .unwrap();
            h.unwrap()
        })
        .collect();
    let after = settled(host);
    report("texture blocks of 64 MiB", blocks.len(), before, after);
}

/// What the prelude records for a texture's first upload, on this host: an
/// aliasing barrier naming a committed texture (D3D12: "a placed or
/// reserved resource"), and one naming a texture placed in a heap; and a
/// block-compressed texture made from a level whose sides are not whole
/// blocks. Said, so the crash of the run of 2026-11-27 20:23 (a prelude's
/// `Close` failing with E_INVALIDARG after textures turned down a block
/// were made committed or from fewer levels) can be told from here.
#[test]
#[ignore = "records barriers on the host GPU; run by hand with --nocapture"]
fn prelude_barriers_on_committed_and_placed_textures() {
    let Some(host) = crate::host::host() else { return };
    let device = &host.device;
    let desc = |w: u64, h: u32, format| D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: w,
        Height: h,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        ..Default::default()
    };
    let aliasing = |t: &ID3D12Resource| D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Aliasing: std::mem::ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                pResourceBefore: std::mem::ManuallyDrop::new(None),
                // SAFETY: a borrowed pointer the barrier never releases.
                pResourceAfter: unsafe { std::mem::transmute_copy(t) },
            }),
        },
    };
    let record = |what: &str, barrier: D3D12_RESOURCE_BARRIER| {
        // SAFETY: plain objects of our own, never executed.
        let closed = unsafe {
            let a: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let l: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &a, None).unwrap();
            l.ResourceBarrier(&[barrier]);
            l.Close()
        };
        println!("MEMPROBE prelude: an aliasing barrier on {what}: Close {closed:?}");
        closed
    };
    let mut committed: Option<ID3D12Resource> = None;
    // SAFETY: a valid description.
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            D3D12_HEAP_FLAG_NONE,
            &desc(256, 256, DXGI_FORMAT_R8G8B8A8_UNORM),
            D3D12_RESOURCE_STATE_COMMON,
            None,
            &mut committed,
        )
    }
    .unwrap();
    let committed = committed.unwrap();
    let _ = record("a committed texture", aliasing(&committed));
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: a valid description.
    unsafe {
        device.CreateHeap(
            &D3D12_HEAP_DESC {
                SizeInBytes: 4 << 20,
                Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                Alignment: 0,
                Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES,
            },
            &mut heap,
        )
    }
    .unwrap();
    let heap = heap.unwrap();
    let mut placed: Option<ID3D12Resource> = None;
    // SAFETY: a piece of our heap.
    unsafe {
        device.CreatePlacedResource(&heap, 0, &desc(256, 256, DXGI_FORMAT_R8G8B8A8_UNORM), D3D12_RESOURCE_STATE_COMMON, None, &mut placed)
    }
    .unwrap();
    let on_placed = record("a placed texture", aliasing(&placed.unwrap()));
    // A BC1 texture of 2x2: a level under a whole block.
    let mut bc: Option<ID3D12Resource> = None;
    // SAFETY: a description that may be refused.
    let made = unsafe {
        device.CreatePlacedResource(&heap, 1 << 20, &desc(2, 2, DXGI_FORMAT_BC1_UNORM), D3D12_RESOURCE_STATE_COMMON, None, &mut bc)
    };
    println!("MEMPROBE prelude: a BC1 texture of 2x2 placed: {made:?}");
    assert!(on_placed.is_ok());
}

/// A guarded refresh's two ways (`VICTORY_GUARD_DIFF`), timed against each
/// kind of memory a host copy's CPU side can be in: the whole copy (`0`),
/// the compare by 4 KiB that writes only what differs (`1`), and a plain
/// read of the side. The title's memory is plain committed memory, read
/// once as it is and once read-only (as our guards leave view memory).
/// `cargo test --release -p victory-gpu --lib memprobe::copy_and_diff -- --ignored --nocapture`
#[test]
#[ignore = "times copies and compares against D3D12 heaps on the host GPU; run by hand with --nocapture"]
#[allow(non_snake_case)]
fn copy_and_diff_by_memory_kind() {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READONLY, PAGE_READWRITE, VirtualAlloc, VirtualProtect};
    // Past the CPU's caches (`MEMPROBE_MB`, 256 by default): a frame's
    // guarded blocks lie all over gigabytes of copies.
    let size_mb: usize = std::env::var("MEMPROBE_MB").ok().and_then(|v| v.parse().ok()).unwrap_or(256);
    let SIZE: usize = size_mb << 20;
    const PIECE: usize = 64 << 10;
    let Some(host) = crate::host::host() else { return };
    let device = &host.device;
    // The title: plain committed memory, a quarter of its 4 KiB parts
    // changed against what the copy holds.
    // SAFETY: a fresh allocation of our own.
    let title = unsafe { VirtualAlloc(std::ptr::null(), SIZE, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) } as *mut u8;
    assert!(!title.is_null());
    let base: Vec<u8> = (0..SIZE).map(|i| (i * 31 % 251) as u8).collect();
    // SAFETY: SIZE bytes of ours.
    let title_bytes = unsafe { std::slice::from_raw_parts_mut(title, SIZE) };
    title_bytes.copy_from_slice(&base);
    for part in (0..SIZE / 4096).filter(|p| p % 4 == 0) {
        title_bytes[part * 4096 + 17] ^= 0x5a;
    }
    // The kinds of side (the resources are kept alive with their mapping).
    let mut kinds: Vec<(&str, *mut u8, Option<ID3D12Resource>)> = Vec::new();
    let mut heap_side = vec![0u8; SIZE];
    kinds.push(("process heap (cached)", heap_side.as_mut_ptr(), None));
    let map = |r: &ID3D12Resource| -> *mut u8 {
        let mut data = std::ptr::null_mut();
        // SAFETY: a CPU-visible buffer of ours.
        unsafe { r.Map(0, None, Some(&mut data)) }.unwrap();
        data.cast()
    };
    if let Some((r, data)) = host.shared_buffer(SIZE as u64) {
        kinds.push(("custom heap, write-back L0 (our copies' CPU sides)", data, Some(r)));
    }
    let upload = committed(
        device,
        D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() },
        SIZE as u64,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_GENERIC_READ,
    );
    kinds.push(("upload heap (write-combined)", map(&upload), Some(upload)));
    let readback = committed(
        device,
        D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
        SIZE as u64,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    kinds.push(("readback heap", map(&readback), Some(readback)));
    if let Some((r, data)) = host.mapped_card_buffer(SIZE as u64, true) {
        kinds.push(("GPU-upload heap (the card's memory through the bus: mapped windows)", data, Some(r)));
    }
    // The best of five, or the first where it takes seconds (memory the CPU
    // reads over the bus).
    let best = |f: &mut dyn FnMut() -> std::time::Duration| {
        let mut best = f();
        for _ in 1..5 {
            if best > std::time::Duration::from_secs(1) {
                break;
            }
            best = best.min(f());
        }
        best
    };
    let mbs = |d: std::time::Duration| SIZE as f64 / 1e6 / d.as_secs_f64().max(1e-9);
    for (name, side, _keep) in &kinds {
        // SAFETY: SIZE bytes of the side, ours.
        let side = unsafe { std::slice::from_raw_parts_mut(*side, SIZE) };
        let whole = best(&mut || {
            side.copy_from_slice(&base);
            let t = std::time::Instant::now();
            side.copy_from_slice(title_bytes);
            t.elapsed()
        });
        let mut tls = vec![0u8; PIECE];
        let mut differ = 0usize;
        let diff = best(&mut || {
            side.copy_from_slice(&base);
            let t = std::time::Instant::now();
            differ = 0;
            for at in (0..SIZE).step_by(PIECE) {
                tls.copy_from_slice(&title_bytes[at..at + PIECE]);
                let held = &mut side[at..at + PIECE];
                for (a, b) in crate::shadow::differing_parts(at, &tls, held) {
                    held[a..b].copy_from_slice(&tls[a..b]);
                    differ += b - a;
                }
            }
            let took = t.elapsed();
            assert!(side[..] == title_bytes[..]);
            took
        });
        let read = best(&mut || {
            let t = std::time::Instant::now();
            let sum = side.chunks_exact(8).fold(0u64, |s, c| s.wrapping_add(u64::from_ne_bytes(c.try_into().unwrap())));
            std::hint::black_box(sum);
            t.elapsed()
        });
        println!(
            "MEMPROBE copy/diff, {name}: whole copy {:.0} MB/s; compare by 4 KiB, {:.1} of {} MB written, {:.0} MB/s; read {:.0} MB/s",
            mbs(whole),
            differ as f64 / 1e6,
            SIZE >> 20,
            mbs(diff),
            mbs(read)
        );
    }
    // Reading title memory our guards left read-only.
    let mut old = 0;
    let mut into = vec![0u8; SIZE];
    let plain = best(&mut || {
        let t = std::time::Instant::now();
        into.copy_from_slice(std::hint::black_box(&*title_bytes));
        std::hint::black_box(&into);
        t.elapsed()
    });
    // SAFETY: our own allocation.
    assert!(unsafe { VirtualProtect(title as *const _, SIZE, PAGE_READONLY, &mut old) } != 0);
    let guarded = best(&mut || {
        let t = std::time::Instant::now();
        into.copy_from_slice(std::hint::black_box(&*title_bytes));
        std::hint::black_box(&into);
        t.elapsed()
    });
    println!("MEMPROBE copy/diff, reading title memory: as it is {:.0} MB/s, read-only (guarded) {:.0} MB/s", mbs(plain), mbs(guarded));
    // SAFETY: as above.
    unsafe { VirtualProtect(title as *const _, SIZE, PAGE_READWRITE, &mut old) };
    drop(kinds);
}

// The backing of a window of title memory, without a title: what a buffer
// made as `crate::shadow::make_window` makes one (`Host::shared_buffer`: a
// committed CUSTOM / WRITE_BACK / L0 buffer with unordered access, made not
// resident and waited for as the runtime does) takes of the PC's physical
// memory untouched, with a little of it written, with all of it written,
// evicted and resident again, and released. A CPU-only committed allocation
// of the same size is the control. Each phase is a difference against a
// baseline taken just before (the median of five samples); the baselines'
// spread is the noise. Page faults are the process's count of any kind
// (demand-zero, transition, guard, hard): no disk reads can be read from it.
//
// Bytes released here are not memory the runtime can win back: what a
// window's cells hold beyond what was asked for is a logical gap, and how
// much of it a smaller window would free is a separate question.
//
// By hand, one GPU process at a time, on an idle PC:
// `VICTORY_PROBE_L0=1 cargo test -p victory-gpu --lib memprobe::l0_window_backing -- --ignored --nocapture --test-threads=1`
// `VICTORY_PROBE_L0_MB` (64 to 256; 256), `VICTORY_PROBE_L0_REPS` (1 to 5; 3).

/// One look at the process, the system and the card's adapter; `valid`,
/// `locked` and `shared`: bytes of `range` in the process's working set
/// (`QueryWorkingSetEx`), locked there, and shared pages.
#[derive(Clone, Copy, Debug, Default)]
struct Phys {
    ws: i64,
    private: i64,
    faults: i64,
    avail: i64,
    commit: i64,
    limit: i64,
    nonlocal: i64,
    local: i64,
    valid: i64,
    locked: i64,
    shared: i64,
}

const PHYS_FIELDS: [&str; 11] =
    ["working set", "private", "page faults (any kind)", "available RAM", "system commit", "commit limit", "DXGI non-local", "DXGI local", "range in WS", "range locked", "range shared"];

impl Phys {
    fn fields(&self) -> [i64; 11] {
        [self.ws, self.private, self.faults, self.avail, self.commit, self.limit, self.nonlocal, self.local, self.valid, self.locked, self.shared]
    }

    fn from_fields(f: [i64; 11]) -> Phys {
        Phys {
            ws: f[0],
            private: f[1],
            faults: f[2],
            avail: f[3],
            commit: f[4],
            limit: f[5],
            nonlocal: f[6],
            local: f[7],
            valid: f[8],
            locked: f[9],
            shared: f[10],
        }
    }
}

const PROBE_PAGE: usize = 4096;

fn phys(
    adapter: &windows::Win32::Graphics::Dxgi::IDXGIAdapter3,
    range: Option<(*const u8, usize)>,
    entries: &mut Vec<windows_sys::Win32::System::ProcessStatus::PSAPI_WORKING_SET_EX_INFORMATION>,
) -> Phys {
    use windows::Win32::Graphics::Dxgi::{DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO};
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetPerformanceInfo, K32GetProcessMemoryInfo, K32QueryWorkingSetEx, PERFORMANCE_INFORMATION, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut p = Phys::default();
    let mut c = PROCESS_MEMORY_COUNTERS_EX { cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), c.cb) };
    p.ws = c.WorkingSetSize as i64;
    p.private = c.PrivateUsage as i64;
    p.faults = i64::from(c.PageFaultCount);
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    unsafe { GlobalMemoryStatusEx(&mut m) };
    p.avail = m.ullAvailPhys as i64;
    // SAFETY: plain data the call fills in.
    let mut info: PERFORMANCE_INFORMATION = unsafe { std::mem::zeroed() };
    let cb = size_of::<PERFORMANCE_INFORMATION>() as u32;
    info.cb = cb;
    // SAFETY: a sized structure.
    if unsafe { K32GetPerformanceInfo(&raw mut info, cb) } != 0 {
        p.commit = (info.CommitTotal * info.PageSize) as i64;
        p.limit = (info.CommitLimit * info.PageSize) as i64;
    }
    for (group, out) in [(DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut p.nonlocal), (DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut p.local)] {
        let mut q = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: a sized out structure.
        if unsafe { adapter.QueryVideoMemoryInfo(0, group, &mut q) }.is_ok() {
            *out = q.CurrentUsage as i64;
        }
    }
    if let Some((at, len)) = range {
        let pages = len / PROBE_PAGE;
        entries.clear();
        entries.extend((0..pages).map(|k| {
            let mut e = windows_sys::Win32::System::ProcessStatus::PSAPI_WORKING_SET_EX_INFORMATION::default();
            e.VirtualAddress = at.wrapping_add(k * PROBE_PAGE) as *mut _;
            e
        }));
        let bytes = (entries.len() * size_of::<windows_sys::Win32::System::ProcessStatus::PSAPI_WORKING_SET_EX_INFORMATION>()) as u32;
        // SAFETY: an array of entries of the size given.
        if unsafe { K32QueryWorkingSetEx(GetCurrentProcess(), entries.as_mut_ptr().cast(), bytes) } != 0 {
            for e in entries.iter() {
                // SAFETY: every bit pattern of the union is a usize.
                let flags = unsafe { e.VirtualAttributes.Flags };
                if flags & 1 != 0 {
                    p.valid += PROBE_PAGE as i64;
                    if flags >> 22 & 1 != 0 {
                        p.locked += PROBE_PAGE as i64;
                    }
                    if flags >> 15 & 1 != 0 {
                        p.shared += PROBE_PAGE as i64;
                    }
                }
            }
        }
    }
    p
}

/// Five looks 200 ms apart: their median, and the spread (max - min) of each.
fn phys_baseline(
    adapter: &windows::Win32::Graphics::Dxgi::IDXGIAdapter3,
    entries: &mut Vec<windows_sys::Win32::System::ProcessStatus::PSAPI_WORKING_SET_EX_INFORMATION>,
) -> (Phys, [i64; 11]) {
    let looks: Vec<[i64; 11]> = (0..5)
        .map(|_| {
            std::thread::sleep(std::time::Duration::from_millis(200));
            phys(adapter, None, entries).fields()
        })
        .collect();
    let mut median = [0i64; 11];
    let mut spread = [0i64; 11];
    for i in 0..11 {
        let mut v: Vec<i64> = looks.iter().map(|l| l[i]).collect();
        v.sort_unstable();
        median[i] = v[v.len() / 2];
        spread[i] = v[v.len() - 1] - v[0];
    }
    (Phys::from_fields(median), spread)
}

fn phys_settled(
    adapter: &windows::Win32::Graphics::Dxgi::IDXGIAdapter3,
    range: Option<(*const u8, usize)>,
    entries: &mut Vec<windows_sys::Win32::System::ProcessStatus::PSAPI_WORKING_SET_EX_INFORMATION>,
) -> Phys {
    std::thread::sleep(std::time::Duration::from_millis(500));
    phys(adapter, range, entries)
}

fn mib(b: i64) -> f64 {
    b as f64 / 1048576.0
}

/// Prints a phase against its baseline and keeps it for the summary.
fn phys_phase(kind: &str, phase: &str, rep: usize, base: Phys, now: Phys, kept: &mut Vec<(String, [i64; 11])>) {
    let (b, n) = (base.fields(), now.fields());
    let delta: [i64; 11] = std::array::from_fn(|i| if i >= 8 { n[i] } else { n[i] - b[i] });
    println!(
        "MEMPROBE l0 {kind} rep {rep} {phase}: MB vs baseline: available RAM {:+.1}, working set {:+.1}, private {:+.1}, system commit {:+.1}, \
         commit limit {:+.1}, DXGI non-local {:+.1}, DXGI local {:+.1}; page faults (any kind) {:+}; the range now: {:.1} MB in WS, {:.1} MB locked, {:.1} MB shared",
        mib(delta[3]),
        mib(delta[0]),
        mib(delta[1]),
        mib(delta[4]),
        mib(delta[5]),
        mib(delta[6]),
        mib(delta[7]),
        delta[2],
        mib(delta[8]),
        mib(delta[9]),
        mib(delta[10]),
    );
    kept.push((format!("{kind} {phase}"), delta));
}

/// Writes a byte in each 4 KiB page of `[at, at + len)`; the pattern is
/// read back by [`probe_check`].
fn probe_touch(at: *mut u8, len: usize) {
    for k in 0..len / PROBE_PAGE {
        // SAFETY: inside a live, writable mapping of at least `len` bytes.
        unsafe { at.add(k * PROBE_PAGE).write_volatile(k as u8 ^ 0x5a) };
    }
}

/// Pages of `[at, at + len)` whose byte [`probe_touch`] wrote is not there.
fn probe_check(at: *const u8, len: usize) -> usize {
    // SAFETY: inside a live, readable mapping of at least `len` bytes.
    (0..len / PROBE_PAGE).filter(|&k| unsafe { at.add(k * PROBE_PAGE).read_volatile() } != (k as u8 ^ 0x5a)).count()
}

#[test]
#[ignore = "measures the PC's physical memory behind window-like L0 buffers on the host GPU; VICTORY_PROBE_L0=1, run by hand with --nocapture --test-threads=1"]
fn l0_window_backing_physical_attribution() {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter3, IDXGIFactory4};
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
    const MIB: usize = 1 << 20;
    const GIB: i64 = 1 << 30;
    // Explicit guards: asked for, a host device, a hardware adapter.
    if std::env::var_os("VICTORY_PROBE_L0").is_none_or(|v| v != "1") {
        println!("MEMPROBE l0: skipped (VICTORY_PROBE_L0=1 runs it)");
        return;
    }
    let size_mb = std::env::var("VICTORY_PROBE_L0_MB").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(256).clamp(64, 256);
    let reps = std::env::var("VICTORY_PROBE_L0_REPS").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(3).clamp(1, 5);
    let size = size_mb * MIB;
    let Some(host) = crate::host::host() else {
        println!("MEMPROBE l0: skipped (no host D3D12 device)");
        return;
    };
    let device = &host.device;
    // SAFETY: plain DXGI queries on the adapter the host device runs on.
    let adapter: IDXGIAdapter3 = match unsafe {
        CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)).and_then(|f| f.EnumAdapterByLuid::<IDXGIAdapter3>(device.GetAdapterLuid()))
    } {
        Ok(a) => a,
        Err(e) => {
            println!("MEMPROBE l0: skipped (the host device's adapter: {e})");
            return;
        }
    };
    // SAFETY: a plain query.
    let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
        println!("MEMPROBE l0: skipped (no adapter description)");
        return;
    };
    let name = String::from_utf16_lossy(&desc.Description[..desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len())]);
    if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 || (desc.VendorId == 0x1414 && desc.DeviceId == 0x8c) {
        println!("MEMPROBE l0: skipped (software adapter {name})");
        return;
    }
    let mut architecture = D3D12_FEATURE_DATA_ARCHITECTURE1::default();
    // SAFETY: a sized out structure.
    let _ = unsafe { device.CheckFeatureSupport(D3D12_FEATURE_ARCHITECTURE1, (&raw mut architecture).cast(), size_of_val(&architecture) as u32) };
    println!(
        "MEMPROBE l0: adapter {name} ({:#06x}:{:#06x}), UMA {}, cache-coherent UMA {}; {reps} reps of {size_mb} MiB; VICTORY_WAIT_RESIDENT={:?} VICTORY_RESIDENT_BATCH={:?}",
        desc.VendorId,
        desc.DeviceId,
        architecture.UMA.as_bool(),
        architecture.CacheCoherentUMA.as_bool(),
        std::env::var("VICTORY_WAIT_RESIDENT").ok(),
        std::env::var("VICTORY_RESIDENT_BATCH").ok(),
    );
    let mut entries = Vec::with_capacity(size / PROBE_PAGE);
    // What the host device's own threads settle into first.
    std::thread::sleep(std::time::Duration::from_secs(2));
    let mut kept: Vec<(String, [i64; 11])> = Vec::new();
    let mut noise = [0i64; 11];
    let small = MIB;
    for rep in 0..reps {
        // Never with the PC short: room for twice the probe and 4 GiB besides.
        let (base, spread) = phys_baseline(&adapter, &mut entries);
        noise = std::array::from_fn(|i| noise[i].max(spread[i]));
        if base.avail < 2 * size as i64 + 4 * GIB {
            println!("MEMPROBE l0: stopped before rep {rep}: {:.0} MB available, under twice the probe and 4 GiB", mib(base.avail));
            break;
        }
        // The control: CPU-only committed memory of the same size.
        // SAFETY: a fresh allocation of our own.
        let cpu = unsafe { VirtualAlloc(std::ptr::null(), size, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) }.cast::<u8>();
        assert!(!cpu.is_null(), "the control's VirtualAlloc failed");
        let range = Some((cpu as *const u8, size));
        phys_phase("cpu", "made", rep, base, phys_settled(&adapter, range, &mut entries), &mut kept);
        probe_touch(cpu, small);
        phys_phase("cpu", "1 MiB written", rep, base, phys_settled(&adapter, range, &mut entries), &mut kept);
        probe_touch(cpu, size);
        phys_phase("cpu", "all written", rep, base, phys_settled(&adapter, range, &mut entries), &mut kept);
        // SAFETY: our allocation, nothing else names it.
        unsafe { VirtualFree(cpu.cast(), 0, MEM_RELEASE) };
        phys_phase("cpu", "released", rep, base, phys_settled(&adapter, None, &mut entries), &mut kept);

        // The window-like buffer, made as the runtime makes a window.
        let (base, spread) = phys_baseline(&adapter, &mut entries);
        noise = std::array::from_fn(|i| noise[i].max(spread[i]));
        let Some((buffer, data)) = host.shared_buffer(size as u64) else {
            println!("MEMPROBE l0: Host::shared_buffer refused {size_mb} MiB; stopped");
            break;
        };
        if rep == 0 {
            let mut props = D3D12_HEAP_PROPERTIES::default();
            let mut flags = D3D12_HEAP_FLAGS::default();
            // SAFETY: a live committed resource and sized out structures.
            unsafe { buffer.GetHeapProperties(Some(&raw mut props), Some(&raw mut flags)) }.expect("heap properties of a committed buffer");
            // SAFETY: a live resource.
            let made = unsafe { buffer.GetDesc() };
            // SAFETY: a plain query.
            let info = unsafe { device.GetResourceAllocationInfo(0, &[made]) };
            println!(
                "MEMPROBE l0: the buffer's heap: type {:?}, CPU pages {:?}, pool {:?}, heap flags {:#x}; resource flags {:#x}; allocation {} KiB, alignment {} KiB",
                props.Type, props.CPUPageProperty, props.MemoryPoolPreference, flags.0, made.Flags.0, info.SizeInBytes >> 10, info.Alignment >> 10
            );
            // As `Host::shared_buffer_as` asks, which is what a window of
            // title memory in the PC's memory is (`shadow::make_window`).
            assert_eq!(props.Type, D3D12_HEAP_TYPE_CUSTOM);
            assert_eq!(props.CPUPageProperty, D3D12_CPU_PAGE_PROPERTY_WRITE_BACK);
            assert_eq!(props.MemoryPoolPreference, D3D12_MEMORY_POOL_L0);
            assert_ne!(made.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0, 0);
        }
        let range = Some((data as *const u8, size));
        phys_phase("l0", "made", rep, base, phys_settled(&adapter, range, &mut entries), &mut kept);
        probe_touch(data, small);
        phys_phase("l0", "1 MiB written", rep, base, phys_settled(&adapter, range, &mut entries), &mut kept);
        probe_touch(data, size);
        phys_phase("l0", "all written", rep, base, phys_settled(&adapter, range, &mut entries), &mut kept);
        let pageable: ID3D12Pageable = buffer.cast().expect("a resource is pageable");
        // Nothing reads or writes the buffer while it is evicted; it stays
        // mapped, as a window does.
        // SAFETY: a live resource no queued work names (only the runtime's
        // wait for new memory did, and it has finished).
        let evicted = unsafe { device.Evict(&[Some(pageable.clone())]) };
        phys_phase("l0", &format!("evicted ({})", if evicted.is_ok() { "ok" } else { "refused" }), rep, base, phys_settled(&adapter, range, &mut entries), &mut kept);
        // SAFETY: as above.
        let resident = unsafe { device.MakeResident(&[Some(pageable)]) };
        phys_phase("l0", &format!("resident again ({})", if resident.is_ok() { "ok" } else { "refused" }), rep, base, phys_settled(&adapter, range, &mut entries), &mut kept);
        let lost = probe_check(data, size);
        println!("MEMPROBE l0 rep {rep}: pages whose written byte did not survive eviction: {lost} of {}", size / PROBE_PAGE);
        drop(buffer);
        phys_phase("l0", "released", rep, base, phys_settled(&adapter, None, &mut entries), &mut kept);
        std::thread::sleep(std::time::Duration::from_millis(1500));
        phys_phase("l0", "released +2 s", rep, base, phys(&adapter, None, &mut entries), &mut kept);
    }
    println!(
        "MEMPROBE l0 noise (largest spread of five baseline looks), MB: available RAM {:.1}, working set {:.1}, private {:.1}, system commit {:.1}, DXGI non-local {:.1}, DXGI local {:.1}; page faults {}",
        mib(noise[3]),
        mib(noise[0]),
        mib(noise[1]),
        mib(noise[4]),
        mib(noise[6]),
        mib(noise[7]),
        noise[2]
    );
    let mut phases: Vec<&String> = Vec::new();
    for (phase, _) in &kept {
        if !phases.contains(&phase) {
            phases.push(phase);
        }
    }
    for phase in phases {
        let rows: Vec<&[i64; 11]> = kept.iter().filter(|(p, _)| p == phase).map(|(_, d)| d).collect();
        let median = |i: usize| {
            let mut v: Vec<i64> = rows.iter().map(|d| d[i]).collect();
            v.sort_unstable();
            (v[v.len() / 2], v[0], v[v.len() - 1])
        };
        let text: Vec<String> = [3usize, 0, 1, 4, 6, 7, 8, 9]
            .iter()
            .map(|&i| {
                let (m, lo, hi) = median(i);
                format!("{} {:+.1} [{:+.1}, {:+.1}]", PHYS_FIELDS[i], mib(m), mib(lo), mib(hi))
            })
            .collect();
        println!("MEMPROBE l0 summary {phase} (n={}; median [min, max] MB of {size_mb} MiB): {}", rows.len(), text.join(", "));
    }
}

// Windows of production size in production numbers (RC3): what
// `l0_window_backing_physical_attribution` measured on one 64-256 MiB
// buffer, for a population of 1, 2 and 4 MiB windows, made as the runtime
// makes them and with the launcher's residency settings set by whoever runs
// it (`VICTORY_RESIDENT_BATCH=1`; `VICTORY_WAIT_RESIDENT` unset is on). Per
// size and per way of making a window:
// - `prod`: `Host::shared_buffer`, the PC-memory window of `make_window`;
// - `local`: the same buffer made here step by step (creation, the wait for
//   new memory, `Map`) to time each step; its memory must match `prod`'s,
//   which is what makes `notzeroed` comparable;
// - `notzeroed`: `local` with `D3D12_HEAP_FLAG_CREATE_NOT_ZEROED`;
// - `bar`: `Host::mapped_card_buffer`, the card-memory window of
//   `VICTORY_WINDOWS_BAR_MB` (no RAM expected).
// Phases: made; a share of each window written (the share production asks
// for: `VICTORY_PROBE_L0_WRITE_PCT`, 60, from the memory line's "asked
// within them" over "cells"); the process's working set emptied
// (`EmptyWorkingSet`), the written share read again; for `prod` evicted,
// evicted and emptied, resident again; released. Each phase is against a
// baseline taken just before the windows were made. Making and releasing
// are timed per window.
//
// By hand, one GPU process at a time, on an idle PC:
// `VICTORY_PROBE_L0=1 VICTORY_RESIDENT_BATCH=1 <test exe> memprobe::l0_window_population --ignored --nocapture --test-threads=1`
// `VICTORY_PROBE_L0_KB` (window sizes in KiB, 64 to 65536; 1024,2048,4096),
// `VICTORY_PROBE_L0_TOTAL_MB` (bytes of windows per size, 256 to 8192;
// 3072), `VICTORY_PROBE_L0_VARIANTS` (prod,local,notzeroed,bar).

/// Bytes of `ranges` in the process's working set, locked there, and shared
/// (`QueryWorkingSetEx`, one entry a 4 KiB page).
fn ws_ranges(
    ranges: &[(*const u8, usize)],
    entries: &mut Vec<windows_sys::Win32::System::ProcessStatus::PSAPI_WORKING_SET_EX_INFORMATION>,
) -> (i64, i64, i64) {
    use windows_sys::Win32::System::ProcessStatus::{K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    entries.clear();
    for &(at, len) in ranges {
        entries.extend((0..len / PROBE_PAGE).map(|k| {
            let mut e = PSAPI_WORKING_SET_EX_INFORMATION::default();
            e.VirtualAddress = at.wrapping_add(k * PROBE_PAGE) as *mut _;
            e
        }));
    }
    let (mut valid, mut locked, mut shared) = (0i64, 0i64, 0i64);
    if entries.is_empty() {
        return (0, 0, 0);
    }
    let bytes = (entries.len() * size_of::<PSAPI_WORKING_SET_EX_INFORMATION>()) as u32;
    // SAFETY: an array of entries of the size given.
    if unsafe { K32QueryWorkingSetEx(GetCurrentProcess(), entries.as_mut_ptr().cast(), bytes) } == 0 {
        return (-1, -1, -1);
    }
    for e in entries.iter() {
        // SAFETY: every bit pattern of the union is a usize.
        let flags = unsafe { e.VirtualAttributes.Flags };
        if flags & 1 != 0 {
            valid += PROBE_PAGE as i64;
            if flags >> 22 & 1 != 0 {
                locked += PROBE_PAGE as i64;
            }
            if flags >> 15 & 1 != 0 {
                shared += PROBE_PAGE as i64;
            }
        }
    }
    (valid, locked, shared)
}

/// Microseconds: count, median, 90th and 99th percentile, largest, sum.
fn us_text(v: &[u64]) -> String {
    if v.is_empty() {
        return "none".into();
    }
    let mut s = v.to_vec();
    s.sort_unstable();
    let at = |q: f64| s[((s.len() - 1) as f64 * q).round() as usize];
    format!(
        "n {} median {} us, p90 {} us, p99 {} us, max {} us, sum {:.1} ms",
        s.len(),
        at(0.5),
        at(0.9),
        at(0.99),
        s[s.len() - 1],
        s.iter().sum::<u64>() as f64 / 1000.0
    )
}

/// One phase of a population against its baseline.
#[allow(clippy::too_many_arguments)]
fn pop_phase(
    tag: &str,
    n: usize,
    each: usize,
    phase: &str,
    base: Phys,
    now: Phys,
    ws: (i64, i64, i64),
    summary: &mut Vec<String>,
) {
    let d = |a: i64, b: i64| a - b;
    let total = (n * each) as f64;
    let avail = d(now.avail, base.avail);
    let line = format!(
        "{tag} {phase}: available RAM {:+.1} MB ({:+.0} KiB a window), working set {:+.1} MB, private {:+.1} MB, system commit {:+.1} MB, \
         DXGI non-local {:+.1} MB, DXGI local {:+.1} MB; page faults {:+} ({:.2} a page of the windows); the windows: {:.1} MB in WS of {:.1} MB ({:.1}%), \
         {:.1} MB locked, {:.1} MB shared",
        mib(avail),
        avail as f64 / 1024.0 / n.max(1) as f64,
        mib(d(now.ws, base.ws)),
        mib(d(now.private, base.private)),
        mib(d(now.commit, base.commit)),
        mib(d(now.nonlocal, base.nonlocal)),
        mib(d(now.local, base.local)),
        d(now.faults, base.faults),
        d(now.faults, base.faults) as f64 / (total / PROBE_PAGE as f64).max(1.0),
        mib(ws.0),
        total / 1048576.0,
        100.0 * ws.0 as f64 / total.max(1.0),
        mib(ws.1),
        mib(ws.2),
    );
    println!("MEMPROBE l0pop {line}");
    summary.push(line);
}

/// How a window is made in [`l0_window_population`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PopWay {
    Prod,
    Local,
    NotZeroed,
    Bar,
}

/// A window of `size` bytes made `way`; the microseconds of creation, the
/// wait for new memory and `Map` (the whole call in the first for `prod` and
/// `bar`).
fn pop_make(host: &crate::host::Host, way: PopWay, size: u64) -> Result<(ID3D12Resource, *mut u8, [u64; 3]), String> {
    let started = std::time::Instant::now();
    match way {
        PopWay::Prod => {
            let (buffer, data) = host.shared_buffer(size).ok_or("Host::shared_buffer refused")?;
            Ok((buffer, data, [started.elapsed().as_micros() as u64, 0, 0]))
        }
        PopWay::Bar => {
            let (buffer, data) = host.mapped_card_buffer(size, true).ok_or("Host::mapped_card_buffer refused (no GPU_UPLOAD heaps?)")?;
            Ok((buffer, data, [started.elapsed().as_micros() as u64, 0, 0]))
        }
        PopWay::Local | PopWay::NotZeroed => {
            // As `Host::shared_buffer_as` and `mapped_system_buffer` make it.
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            };
            let flags = crate::host::not_resident() | if way == PopWay::NotZeroed { D3D12_HEAP_FLAG_CREATE_NOT_ZEROED } else { D3D12_HEAP_FLAG_NONE };
            let desc = buffer_desc(size, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
            let mut buffer: Option<ID3D12Resource> = None;
            // SAFETY: a valid description and space for the returned object.
            unsafe { host.device.CreateCommittedResource(&heap, flags, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut buffer) }
                .map_err(|e| format!("CreateCommittedResource: {e}"))?;
            let buffer = buffer.ok_or("no resource")?;
            let created = started.elapsed().as_micros() as u64;
            crate::host::made(&host.device, &buffer, false, true, std::panic::Location::caller()).map_err(|e| format!("made: {e}"))?;
            let waited = started.elapsed().as_micros() as u64;
            let mut data = std::ptr::null_mut();
            // SAFETY: a live CPU-visible resource and space for its mapping.
            unsafe { buffer.Map(0, None, Some(&mut data)) }.map_err(|e| format!("Map: {e}"))?;
            let mapped = started.elapsed().as_micros() as u64;
            Ok((buffer, data.cast(), [created, waited - created, mapped - waited]))
        }
    }
}

fn empty_working_set() -> bool {
    use windows_sys::Win32::System::ProcessStatus::K32EmptyWorkingSet;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: our own process.
    unsafe { K32EmptyWorkingSet(GetCurrentProcess()) != 0 }
}

#[test]
#[ignore = "measures the PC's physical memory behind populations of 1-4 MiB windows on the host GPU; VICTORY_PROBE_L0=1, run by hand with --nocapture --test-threads=1"]
fn l0_window_population() {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter3, IDXGIFactory4};
    const MIB: usize = 1 << 20;
    const GIB: i64 = 1 << 30;
    if std::env::var_os("VICTORY_PROBE_L0").is_none_or(|v| v != "1") {
        println!("MEMPROBE l0pop: skipped (VICTORY_PROBE_L0=1 runs it)");
        return;
    }
    let sizes_kb: Vec<usize> = std::env::var("VICTORY_PROBE_L0_KB")
        .unwrap_or_else(|_| "1024,2048,4096".into())
        .split(',')
        .filter_map(|v| v.trim().parse::<usize>().ok())
        .map(|kb| kb.clamp(64, 65536))
        .collect();
    let total_mb = std::env::var("VICTORY_PROBE_L0_TOTAL_MB").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(3072).clamp(256, 8192);
    let write_pct = std::env::var("VICTORY_PROBE_L0_WRITE_PCT").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(60).clamp(0, 100);
    let ways: Vec<PopWay> = std::env::var("VICTORY_PROBE_L0_VARIANTS")
        .unwrap_or_else(|_| "prod,local,notzeroed,bar".into())
        .split(',')
        .filter_map(|v| match v.trim() {
            "prod" => Some(PopWay::Prod),
            "local" => Some(PopWay::Local),
            "notzeroed" => Some(PopWay::NotZeroed),
            "bar" => Some(PopWay::Bar),
            _ => None,
        })
        .collect();
    let Some(host) = crate::host::host() else {
        println!("MEMPROBE l0pop: skipped (no host D3D12 device)");
        return;
    };
    let device = &host.device;
    // SAFETY: plain DXGI queries on the adapter the host device runs on.
    let adapter: IDXGIAdapter3 = match unsafe {
        CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)).and_then(|f| f.EnumAdapterByLuid::<IDXGIAdapter3>(device.GetAdapterLuid()))
    } {
        Ok(a) => a,
        Err(e) => {
            println!("MEMPROBE l0pop: skipped (the host device's adapter: {e})");
            return;
        }
    };
    // SAFETY: a plain query.
    let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
        println!("MEMPROBE l0pop: skipped (no adapter description)");
        return;
    };
    let name = String::from_utf16_lossy(&desc.Description[..desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len())]);
    if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 || (desc.VendorId == 0x1414 && desc.DeviceId == 0x8c) {
        println!("MEMPROBE l0pop: skipped (software adapter {name})");
        return;
    }
    let vars: Vec<String> = std::env::vars().filter(|(k, _)| k.starts_with("VICTORY_")).map(|(k, v)| format!("{k}={v}")).collect();
    println!(
        "MEMPROBE l0pop: adapter {name} ({:#06x}:{:#06x}); window sizes {sizes_kb:?} KiB, {total_mb} MiB of windows each, {write_pct}% of each written; ways {ways:?}; \
         heap flags of new memory {:#x}; set: {}",
        desc.VendorId,
        desc.DeviceId,
        crate::host::not_resident().0,
        vars.join(" ")
    );
    for &kb in &sizes_kb {
        let d = buffer_desc((kb * 1024) as u64, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        // SAFETY: a plain query.
        let info = unsafe { device.GetResourceAllocationInfo(0, &[d]) };
        println!("MEMPROBE l0pop: a {kb} KiB window: allocation {} KiB, alignment {} KiB", info.SizeInBytes >> 10, info.Alignment >> 10);
    }
    let mut entries = Vec::new();
    std::thread::sleep(std::time::Duration::from_secs(2));
    let mut summary: Vec<String> = Vec::new();
    for &kb in &sizes_kb {
        let each = kb * 1024;
        let n = (total_mb * MIB).div_ceil(each);
        let written = (each * write_pct / 100) / PROBE_PAGE * PROBE_PAGE;
        for &way in &ways {
            let tag = format!("{way:?} {kb} KiB x{n}").to_lowercase();
            let (base, spread) = phys_baseline(&adapter, &mut entries);
            if base.avail < 2 * (n * each) as i64 + 4 * GIB {
                let line = format!("{tag}: not run: {:.0} MB available, under twice the windows and 4 GiB", mib(base.avail));
                println!("MEMPROBE l0pop {line}");
                summary.push(line);
                continue;
            }
            println!(
                "MEMPROBE l0pop {tag}: baseline spread (five looks) MB: available RAM {:.1}, working set {:.1}, private {:.1}, system commit {:.1}, DXGI non-local {:.1}, DXGI local {:.1}",
                mib(spread[3]),
                mib(spread[0]),
                mib(spread[1]),
                mib(spread[4]),
                mib(spread[6]),
                mib(spread[7])
            );
            let mut windows: Vec<(ID3D12Resource, *mut u8)> = Vec::with_capacity(n);
            let mut steps: [Vec<u64>; 3] = [Vec::new(), Vec::new(), Vec::new()];
            let mut whole = Vec::with_capacity(n);
            let made_at = std::time::Instant::now();
            let mut refused = None;
            for _ in 0..n {
                let t = std::time::Instant::now();
                match pop_make(host, way, each as u64) {
                    Ok((buffer, data, s)) => {
                        whole.push(t.elapsed().as_micros() as u64);
                        for (kept, us) in steps.iter_mut().zip(s) {
                            kept.push(us);
                        }
                        windows.push((buffer, data));
                    }
                    Err(e) => {
                        refused = Some(e);
                        break;
                    }
                }
            }
            let made_ms = made_at.elapsed().as_secs_f64() * 1000.0;
            if let Some(e) = refused {
                let line = format!("{tag}: making stopped after {} windows: {e}", windows.len());
                println!("MEMPROBE l0pop {line}");
                summary.push(line);
                if windows.is_empty() {
                    continue;
                }
            }
            let n = windows.len();
            if way == PopWay::Prod {
                let mut props = D3D12_HEAP_PROPERTIES::default();
                let mut flags = D3D12_HEAP_FLAGS::default();
                // SAFETY: a live committed resource and sized out structures.
                unsafe { windows[0].0.GetHeapProperties(Some(&raw mut props), Some(&raw mut flags)) }.expect("heap properties of a committed buffer");
                assert_eq!(props.Type, D3D12_HEAP_TYPE_CUSTOM);
                assert_eq!(props.CPUPageProperty, D3D12_CPU_PAGE_PROPERTY_WRITE_BACK);
                assert_eq!(props.MemoryPoolPreference, D3D12_MEMORY_POOL_L0);
            }
            let line = format!(
                "{tag} making: {n} windows in {made_ms:.1} ms ({:.0} a second); the whole call: {}; creation: {}; the wait for new memory: {}; Map: {}",
                n as f64 / (made_ms / 1000.0).max(1e-9),
                us_text(&whole),
                us_text(&steps[0]),
                us_text(&steps[1]),
                us_text(&steps[2])
            );
            println!("MEMPROBE l0pop {line}");
            summary.push(line);
            let all: Vec<(*const u8, usize)> = windows.iter().map(|&(_, data)| (data.cast_const(), each)).collect();
            let look = |entries: &mut Vec<_>| {
                let now = phys_settled(&adapter, None, entries);
                (now, ws_ranges(&all, entries))
            };
            let (now, ws) = look(&mut entries);
            pop_phase(&tag, n, each, "made", base, now, ws, &mut summary);
            // The share production asks for, written a byte a page.
            let mut touch = Vec::with_capacity(n);
            for &(_, data) in &windows {
                let t = std::time::Instant::now();
                probe_touch(data, written);
                touch.push(t.elapsed().as_micros() as u64);
            }
            let (now, ws) = look(&mut entries);
            pop_phase(&tag, n, each, &format!("{write_pct}% written"), base, now, ws, &mut summary);
            let line = format!("{tag} first write of {} KiB a window: {}", written >> 10, us_text(&touch));
            println!("MEMPROBE l0pop {line}");
            summary.push(line);
            let emptied = empty_working_set();
            let (now, ws) = look(&mut entries);
            pop_phase(&tag, n, each, &format!("working set emptied ({})", if emptied { "ok" } else { "refused" }), base, now, ws, &mut summary);
            let mut again = Vec::with_capacity(n);
            let mut lost = 0;
            for &(_, data) in &windows {
                let t = std::time::Instant::now();
                lost += probe_check(data, written);
                again.push(t.elapsed().as_micros() as u64);
            }
            let (now, ws) = look(&mut entries);
            pop_phase(&tag, n, each, "written share read again", base, now, ws, &mut summary);
            let line = format!("{tag} reading the written share again after the emptying: {}; pages whose byte was lost: {lost}", us_text(&again));
            println!("MEMPROBE l0pop {line}");
            summary.push(line);
            if way == PopWay::Prod {
                let pageables: Vec<Option<ID3D12Pageable>> = windows.iter().map(|(b, _)| Some(b.cast().expect("a resource is pageable"))).collect();
                // SAFETY: live resources no queued work names (only the
                // runtime's wait for new memory did, and it has finished).
                let evicted = unsafe { device.Evict(&pageables) };
                let (now, ws) = look(&mut entries);
                pop_phase(&tag, n, each, &format!("evicted ({})", if evicted.is_ok() { "ok" } else { "refused" }), base, now, ws, &mut summary);
                let emptied = empty_working_set();
                let (now, ws) = look(&mut entries);
                pop_phase(&tag, n, each, &format!("evicted, working set emptied ({})", if emptied { "ok" } else { "refused" }), base, now, ws, &mut summary);
                // SAFETY: as above.
                let resident = unsafe { device.MakeResident(&pageables) };
                let (now, ws) = look(&mut entries);
                pop_phase(&tag, n, each, &format!("resident again ({})", if resident.is_ok() { "ok" } else { "refused" }), base, now, ws, &mut summary);
                let lost: usize = windows.iter().map(|&(_, data)| probe_check(data, written)).sum();
                let line = format!("{tag} pages whose byte did not survive eviction and the emptying: {lost}");
                println!("MEMPROBE l0pop {line}");
                summary.push(line);
            }
            let mut release = Vec::with_capacity(n);
            for window in windows.drain(..) {
                let t = std::time::Instant::now();
                drop(window);
                release.push(t.elapsed().as_micros() as u64);
            }
            let line = format!("{tag} release: {}", us_text(&release));
            println!("MEMPROBE l0pop {line}");
            summary.push(line);
            let now = phys_settled(&adapter, None, &mut entries);
            pop_phase(&tag, n, each, "released", base, now, (0, 0, 0), &mut summary);
            std::thread::sleep(std::time::Duration::from_millis(1500));
            let now = phys(&adapter, None, &mut entries);
            pop_phase(&tag, n, each, "released +2 s", base, now, (0, 0, 0), &mut summary);
        }
    }
    println!("MEMPROBE l0pop summary:");
    for line in summary {
        println!("MEMPROBE l0pop = {line}");
    }
}
