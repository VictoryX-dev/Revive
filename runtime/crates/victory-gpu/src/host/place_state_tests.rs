//! Hardware fixtures: the title's buffer copies done in place in a list
//! ([`HostList::place_copy`]), then a read of the destination's host copy,
//! as a draw's or dispatch's would be.
//!
//! What a pass says, and what it does not:
//! - `place_copy` puts a global barrier before and after each copy
//!   (`wait_for_all`: an enhanced global barrier where the card has them,
//!   else a null aliasing and a null UAV barrier). On such a card that, not
//!   the buffer's legacy state, decides whether a later read sees the copy:
//!   a pass shows the bytes arrive, not that the state handling is right.
//!   Each run prints which of the two barriers was taken.
//! - The debug layer does not check the state of what a shader reads through
//!   a root view, and GPU-based validation in this runtime has its state
//!   tracking off. Its messages are read through
//!   [`super::TEST_D3D12_MESSAGES`] (`Host::submit` empties the queue after
//!   every submission); each run prints whether the layer is on.
//! - [`negative_read_recorded_before_the_copy_sees_old_bytes`] must see the
//!   old bytes: it shows the fixture tells a stale read from a fresh one.
//!
//! Cases (one copy A to C unless named a chain A to B to C):
//! - read through a root SRV, a table SRV, or the input assembler (a vertex
//!   buffer);
//! - read in the same list, in a second list of the same submission, or in
//!   the same list sent late (`execute_own`, then settled: needs
//!   `VICTORY_LATE_WAIT`);
//! - host copies with one side, or carded ones (`VICTORY_CARD_ALL=1`; then
//!   there is no control with the fixture's transitions, as the runtime's
//!   sends leave card sides in states of their own).
//!
//! Each in-place case runs as recorded and as a control with the fixture's
//! own transitions (C: COPY_DEST to the read's state and back to COMMON; in
//! the chain also B: COPY_DEST to COPY_SOURCE and back). With
//! `VICTORY_COPIES_IN_PLACE=0` every case is one run with the copies done at
//! submission, and must pass; with copies in place asked, a copy not done in
//! place fails the run.
//!
//! Not covered (would need the title's own objects or production changes):
//! the title-side callers (`list.rs` `buffer_copy` and `copy_memory`, with
//! `copy_late`), the draw and dispatch translation's own root views and
//! refresh checks, indirect arguments, the relay's landing of carded copies
//! under flights in the air, and a run without `wait_for_all` (the
//! negative control here reads before the copy instead).
//!
//! Measured results need the expected adapter: its description must contain
//! `VICTORY_FIXTURE_ADAPTER` (`9070 XT` unless set).

use super::{host, transition};
use crate::host::{Host, HostList};
use anyhow::{Context, Result, ensure};
use std::mem::ManuallyDrop;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_POINTLIST;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32G32B32A32_UINT, DXGI_SAMPLE_DESC,
};
use windows::core::Interface;
use windows::{Win32::Graphics::Direct3D12::*, core::s};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
};

const MEM_WRITE_WATCH: u32 = 0x20_0000;
/// Each title buffer, and where in it the copies go.
const LEN: usize = 64 * 1024;
const AT: usize = 0x100;
/// The bytes copied, and the bytes the read takes of them.
const COPIED: usize = 256;
const READ: usize = 16;

const A_FILL: u8 = 0xa1;
const B_OLD: u8 = 0xb1;
const C_OLD: u8 = 0xc1;

/// Title memory registered as a title buffer (write watched, as the
/// runtime's are), filled with one byte value.
struct TitleBuffer(*mut u8);

impl TitleBuffer {
    fn new(fill: u8) -> Result<Self> {
        Self::sized(fill, LEN)
    }

    /// One of `len` bytes ([`TitleBuffer::bytes`] still gives `LEN`).
    fn sized(fill: u8, len: usize) -> Result<Self> {
        ensure!(len >= LEN, "a title buffer of at least {LEN} bytes");
        // SAFETY: fresh memory of the fixture's own.
        let data = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                len,
                MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
                PAGE_READWRITE,
            )
            .cast::<u8>()
        };
        ensure!(!data.is_null(), "allocate a synthetic title buffer");
        // SAFETY: `len` committed bytes.
        unsafe { data.write_bytes(fill, len) };
        crate::shadow::register(data as usize, data as u64, len as u64);
        Ok(Self(data))
    }

    fn address(&self) -> u64 {
        self.0 as u64
    }

    fn at(&self) -> usize {
        self.0 as usize + AT
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: `LEN` committed bytes, alive as long as `self`.
        unsafe { std::slice::from_raw_parts(self.0, LEN) }
    }
}

impl Drop for TitleBuffer {
    fn drop(&mut self) {
        crate::shadow::unregister(self.0 as usize, self.0 as u64);
        // SAFETY: every submission that used it was waited for.
        unsafe { VirtualFree(self.0.cast(), 0, MEM_RELEASE) };
    }
}

/// The bytes A holds where the copies read: no byte 0 and none equal to a
/// fill.
fn pattern() -> Vec<u8> {
    (0..COPIED).map(|i| 0x40 | (i * 37 % 61) as u8).collect()
}

/// What the read found, said in words.
fn found(read: &[u8], a: &[u8]) -> &'static str {
    if read == &a[..READ] {
        "A's bytes: the copies were seen in order"
    } else if read.iter().all(|&b| b == C_OLD) {
        "C's old bytes: the read did not see the copy into C"
    } else if read.iter().all(|&b| b == B_OLD) {
        "B's old bytes: the second copy read B before the first copy wrote it"
    } else if read.iter().all(|&b| b == 0) {
        "zeros: the first copy's upload memory was not filled"
    } else {
        "other bytes"
    }
}

/// Copies in place as asked (`VICTORY_COPIES_IN_PLACE`, on unless `0`).
fn in_place_asked() -> bool {
    std::env::var_os("VICTORY_COPIES_IN_PLACE").is_none_or(|v| v != "0")
}

/// Carded host copies as asked (`VICTORY_CARD_ALL=1`).
fn carded_asked() -> bool {
    std::env::var_os("VICTORY_CARD_ALL").is_some_and(|v| v == "1")
}

/// The host adapter's description, if it is the expected one; else an error
/// naming the one found.
fn expected_adapter(gpu: &Host) -> Result<String> {
    let want = std::env::var("VICTORY_FIXTURE_ADAPTER").unwrap_or_else(|_| "9070 XT".to_owned());
    let desc = gpu
        .adapter
        .as_ref()
        // SAFETY: a plain query of a live adapter.
        .and_then(|a| unsafe { a.GetDesc1() }.ok())
        .context("the host adapter's description")?;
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

/// Whether the debug layer is on, said; with `VICTORY_D3D12_DEBUG` asked
/// and the layer off (not a diagnostics build), an error.
fn debug_layer(gpu: &Host) -> Result<&'static str> {
    let asked = std::env::var_os("VICTORY_D3D12_DEBUG").is_some_and(|v| v != "0");
    let on = gpu.messages.is_some();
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

/// The debug layer's messages since the last call (severity, text): those
/// still in the queue are moved out first.
fn messages(gpu: &Host) -> Vec<(i32, String)> {
    let _ = gpu.log_messages();
    std::mem::take(
        &mut *super::TEST_D3D12_MESSAGES
            .lock()
            .unwrap_or_else(|e| e.into_inner()),
    )
}

/// Which barrier `place_copy`'s `wait_for_all` records on this card and list.
fn barrier_path(gpu: &Host, list: &HostList) -> &'static str {
    let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
    // SAFETY: a feature structure of its size.
    let known = unsafe {
        gpu.device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS12,
            (&raw mut o).cast(),
            size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>() as u32,
        )
    };
    if known.is_ok()
        && o.EnhancedBarriersSupported.as_bool()
        && list.list.cast::<ID3D12GraphicsCommandList7>().is_ok()
    {
        "enhanced global barrier (SYNC_ALL)"
    } else {
        "legacy null aliasing and null UAV barriers"
    }
}

/// How the read is done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Read {
    /// A compute root SRV.
    RootSrv,
    /// A compute SRV from a descriptor table.
    TableSrv,
    /// A vertex buffer read by the input assembler (a vertex shader stores
    /// the vertex).
    Vertices,
}

impl Read {
    /// The state the fixture's control transitions C to for the read.
    fn state(self) -> D3D12_RESOURCE_STATES {
        match self {
            Read::RootSrv | Read::TableSrv => D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            Read::Vertices => D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER,
        }
    }
}

/// How the lists go to the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Submit {
    /// One list, waited for (`Host::execute`).
    Waited,
    /// The copies in one list, the read in a second, one submission.
    SecondList,
    /// One list sent late (`Host::execute_own`), then settled.
    Late,
}

#[derive(Clone, Copy, Debug)]
struct Case {
    chain: bool,
    read: Read,
    submit: Submit,
    /// The read recorded before the copies (the negative control).
    read_first: bool,
    /// After the copy into C, one within C (out of C's own host copy, which a
    /// shader now writes: through a go-between buffer), and the read of that.
    within: bool,
}

impl Case {
    /// Where in C the read is, past [`AT`].
    fn read_offset(self) -> usize {
        if self.within { COPIED } else { 0 }
    }
}

/// A root signature and pipeline for `read`.
fn pipeline(gpu: &Host, read: Read) -> Result<(ID3D12RootSignature, ID3D12PipelineState)> {
    let (source, target) = match read {
        Read::RootSrv => (
            r#"
ByteAddressBuffer src_data : register(t0);
RWByteAddressBuffer output_data : register(u0);
[RootSignature("SRV(t0), UAV(u0)")]
[numthreads(1, 1, 1)]
void main() { output_data.Store4(0, src_data.Load4(0)); }
"#,
            s!("cs_5_1"),
        ),
        Read::TableSrv => (
            r#"
ByteAddressBuffer src_data : register(t0);
RWByteAddressBuffer output_data : register(u0);
[RootSignature("DescriptorTable(SRV(t0)), UAV(u0)")]
[numthreads(1, 1, 1)]
void main() { output_data.Store4(0, src_data.Load4(0)); }
"#,
            s!("cs_5_1"),
        ),
        Read::Vertices => (
            r#"
RWByteAddressBuffer output_data : register(u0);
[RootSignature("RootFlags(ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT), UAV(u0)")]
float4 main(uint4 v : ATTR) : SV_Position { output_data.Store4(0, v); return float4(0, 0, 0, 1); }
"#,
            s!("vs_5_1"),
        ),
    };
    let code = crate::own::compile(source, s!("main"), target)?;
    // SAFETY: the bytecode lives through the creations.
    let root: ID3D12RootSignature = unsafe { gpu.device.CreateRootSignature(0, &code) }?;
    let shader = D3D12_SHADER_BYTECODE {
        pShaderBytecode: code.as_ptr().cast(),
        BytecodeLength: code.len(),
    };
    let pso: windows::core::Result<ID3D12PipelineState> = if read == Read::Vertices {
        let element = [D3D12_INPUT_ELEMENT_DESC {
            SemanticName: s!("ATTR"),
            SemanticIndex: 0,
            Format: DXGI_FORMAT_R32G32B32A32_UINT,
            InputSlot: 0,
            AlignedByteOffset: 0,
            InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
            InstanceDataStepRate: 0,
        }];
        let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: ManuallyDrop::new(Some(root.clone())),
            VS: shader,
            InputLayout: D3D12_INPUT_LAYOUT_DESC {
                pInputElementDescs: element.as_ptr(),
                NumElements: 1,
            },
            RasterizerState: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_NONE,
                DepthClipEnable: true.into(),
                ..Default::default()
            },
            SampleMask: u32::MAX,
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_POINT,
            NumRenderTargets: 0,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            ..Default::default()
        };
        // SAFETY: a valid description; the element array lives through it.
        let pso = unsafe { gpu.device.CreateGraphicsPipelineState(&desc) };
        drop(ManuallyDrop::into_inner(desc.pRootSignature));
        pso
    } else {
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: ManuallyDrop::new(Some(root.clone())),
            CS: shader,
            ..Default::default()
        };
        // SAFETY: a valid description.
        let pso = unsafe { gpu.device.CreateComputePipelineState(&desc) };
        drop(ManuallyDrop::into_inner(desc.pRootSignature));
        pso
    };
    Ok((root, pso?))
}

#[cfg(feature = "diagnostics")]
pub(crate) fn record_indexed_input_probe(
    gpu: &Host,
    list: &HostList,
    vertex: D3D12_VERTEX_BUFFER_VIEW,
    index: D3D12_INDEX_BUFFER_VIEW,
    output: &ID3D12Resource,
    back: &ID3D12Resource,
) -> Result<()> {
    let (root, pso) = pipeline(gpu, Read::Vertices)?;
    list.keep(&root);
    list.keep(&pso);
    list.keep(output);
    list.keep(back);
    // SAFETY: an open list and live inputs held by the caller's recording.
    unsafe {
        let l = &list.list;
        l.ResourceBarrier(&[transition(output, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        l.SetGraphicsRootSignature(&root);
        l.SetPipelineState(&pso);
        l.SetGraphicsRootUnorderedAccessView(0, output.GetGPUVirtualAddress());
        l.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_POINTLIST);
        l.IASetVertexBuffers(0, Some(&[vertex]));
        l.IASetIndexBuffer(Some(&index));
        l.DrawIndexedInstanced(1, 1, 0, 0, 0);
        l.ResourceBarrier(&[transition(output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        l.CopyBufferRegion(back, 0, output, 0, READ as u64);
        l.ResourceBarrier(&[transition(output, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
    }
    Ok(())
}

/// Records the read of `READ` bytes of `buffer` at `offset` into `output`
/// (in the unordered access state), as `read` does it.
///
/// # Safety
/// An open list that keeps `buffer`, `output` and `heap`.
unsafe fn record_read(
    gpu: &Host,
    list: &HostList,
    read: Read,
    (root, pso): &(ID3D12RootSignature, ID3D12PipelineState),
    (buffer, offset): (&ID3D12Resource, u64),
    output: &ID3D12Resource,
    heap: Option<&ID3D12DescriptorHeap>,
) {
    let l = &list.list;
    // SAFETY: the caller's.
    unsafe {
        let at = buffer.GetGPUVirtualAddress() + offset;
        match read {
            Read::RootSrv => {
                l.SetComputeRootSignature(root);
                l.SetPipelineState(pso);
                l.SetComputeRootShaderResourceView(0, at);
                l.SetComputeRootUnorderedAccessView(1, output.GetGPUVirtualAddress());
                l.Dispatch(1, 1, 1);
            }
            Read::TableSrv => {
                let heap = heap.expect("a descriptor heap for the table read");
                let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_SRV {
                            FirstElement: offset / 4,
                            NumElements: (READ / 4) as u32,
                            StructureByteStride: 0,
                            Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                        },
                    },
                };
                gpu.device.CreateShaderResourceView(
                    buffer,
                    Some(&view),
                    heap.GetCPUDescriptorHandleForHeapStart(),
                );
                l.SetDescriptorHeaps(&[Some(heap.clone())]);
                l.SetComputeRootSignature(root);
                l.SetPipelineState(pso);
                l.SetComputeRootDescriptorTable(0, heap.GetGPUDescriptorHandleForHeapStart());
                l.SetComputeRootUnorderedAccessView(1, output.GetGPUVirtualAddress());
                l.Dispatch(1, 1, 1);
            }
            Read::Vertices => {
                l.SetGraphicsRootSignature(root);
                l.SetPipelineState(pso);
                l.SetGraphicsRootUnorderedAccessView(0, output.GetGPUVirtualAddress());
                l.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_POINTLIST);
                l.IASetVertexBuffers(
                    0,
                    Some(&[D3D12_VERTEX_BUFFER_VIEW {
                        BufferLocation: at,
                        SizeInBytes: READ as u32,
                        StrideInBytes: READ as u32,
                    }]),
                );
                l.DrawInstanced(1, 1, 0, 0);
            }
        }
    }
}

/// What one run found.
struct Found {
    read: Vec<u8>,
    title_c: Vec<u8>,
    carded: bool,
    barriers: &'static str,
    errors: Vec<String>,
    warnings: usize,
}

/// Records the copies (A to C, or A to B to C) into `list`, in place if
/// asked (a copy not done in place then fails), with the fixture's B
/// transitions in the chain's control.
fn record_copies(
    list: &HostList,
    case: Case,
    [a, b, c]: [&TitleBuffer; 3],
    b_buffer: &ID3D12Resource,
    explicit: bool,
) -> Result<()> {
    let asked = in_place_asked();
    let copy = |to: &TitleBuffer, from: &TitleBuffer, what: &str| -> Result<()> {
        let placed = list.place_copy(to.at(), from.at(), COPIED);
        ensure!(
            placed == asked,
            "the copy {what} in place: asked {asked}, done {placed}"
        );
        if !placed {
            list.defer_copy(to.at() as *mut u8, from.at() as *const u8, COPIED);
        }
        Ok(())
    };
    if case.within {
        copy(c, a, "A to C")?;
        let placed = list.place_copy(c.at() + COPIED, c.at(), COPIED);
        ensure!(
            placed == asked,
            "the copy within C in place: asked {asked}, done {placed}"
        );
        if !placed {
            list.defer_copy((c.at() + COPIED) as *mut u8, c.at() as *const u8, COPIED);
        }
        return Ok(());
    }
    if !case.chain {
        return copy(c, a, "A to C");
    }
    copy(b, a, "A to B")?;
    if explicit {
        // SAFETY: an open list; B's host copy is kept by it.
        unsafe {
            list.list.ResourceBarrier(&[transition(
                b_buffer,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )])
        };
    }
    copy(c, b, "B to C")?;
    if explicit {
        // SAFETY: as above.
        unsafe {
            list.list.ResourceBarrier(&[transition(
                b_buffer,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            )])
        };
    }
    Ok(())
}

/// One run on fresh title buffers; `explicit`: with the fixture's
/// transitions (one-sided copies with copies in place only).
fn run(
    gpu: &Host,
    shader: &(ID3D12RootSignature, ID3D12PipelineState),
    case: Case,
    explicit: bool,
) -> Result<Found> {
    let a = TitleBuffer::new(A_FILL)?;
    let b = TitleBuffer::new(B_OLD)?;
    let c = TitleBuffer::new(C_OLD)?;
    // SAFETY: inside A.
    unsafe {
        a.0.add(AT)
            .copy_from_nonoverlapping(pattern().as_ptr(), COPIED)
    };
    let copies: Vec<_> = [&a, &b, &c]
        .iter()
        .map(|t| {
            crate::shadow::find(t.address(), LEN as u64).context("host copy of a title buffer")
        })
        .collect::<Result<_>>()?;
    let carded = copies.iter().all(|s| s.carded());
    ensure!(
        carded == carded_asked() && copies.iter().all(|s| s.carded() == carded),
        "host copies carded: asked {}, found {:?}",
        carded_asked(),
        copies.iter().map(|s| s.carded()).collect::<Vec<_>>()
    );
    let explicit = explicit && in_place_asked() && !carded;
    // The host copies hold the title's bytes, as after earlier submissions.
    let first = gpu.new_list()?;
    for (t, s) in [&a, &b, &c].iter().zip(&copies) {
        s.refresh(&first, t.address(), LEN as u64);
    }
    first.close();
    gpu.execute(&[&first]);
    let _ = messages(gpu);

    let (b_copy, c_copy) = (&copies[1], &copies[2]);
    let c_at = (
        &c_copy.buffer,
        c_copy.offset((c.at() + case.read_offset()) as u64),
    );
    let output = gpu.uav_buffer(READ as u64).context("output buffer")?;
    let result = gpu
        .read_back_buffer(READ as u64)
        .context("read-back buffer")?;
    let heap: Option<ID3D12DescriptorHeap> = if case.read == Read::TableSrv {
        // SAFETY: a valid description.
        Some(unsafe {
            gpu.device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 1,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
        }?)
    } else {
        None
    };
    let copying = gpu.new_list()?;
    let second = (case.submit == Submit::SecondList)
        .then(|| gpu.new_list())
        .transpose()?;
    let reading = second.as_ref().unwrap_or(&copying);
    let barriers = barrier_path(gpu, &copying);
    for list in [&copying, reading] {
        list.keep(&b_copy.buffer);
        list.keep(&c_copy.buffer);
        list.keep(&output);
        list.keep(&result);
        if let Some(heap) = &heap {
            list.keep(heap);
        }
    }
    let buffers = [&a, &b, &c];
    let read = |list: &HostList| {
        // SAFETY: an open list that keeps the buffers, ranges inside them.
        unsafe {
            if explicit {
                list.list.ResourceBarrier(&[transition(
                    c_at.0,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    case.read.state(),
                )]);
            }
            list.list.ResourceBarrier(&[transition(
                &output,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
            record_read(gpu, list, case.read, shader, c_at, &output, heap.as_ref());
            if explicit {
                list.list.ResourceBarrier(&[transition(
                    c_at.0,
                    case.read.state(),
                    D3D12_RESOURCE_STATE_COMMON,
                )]);
            }
            list.list.ResourceBarrier(&[transition(
                &output,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            list.list
                .CopyBufferRegion(&result, 0, &output, 0, READ as u64);
            list.list.ResourceBarrier(&[transition(
                &output,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
        }
    };
    if case.read_first {
        // The negative control: the read before the copies, which must see
        // C's old bytes. (No fixture transitions: C is not copied into yet.)
        ensure!(!explicit, "the negative control has no transition control");
        read(reading);
        record_copies(&copying, case, buffers, &b_copy.buffer, false)?;
    } else {
        record_copies(&copying, case, buffers, &b_copy.buffer, explicit)?;
    }
    if !in_place_asked() {
        // Done at submission: C's host copy takes them from title memory.
        c_copy.refresh(
            &copying,
            c.at() as u64,
            (COPIED + case.read_offset()) as u64,
        );
    }
    if !case.read_first {
        read(reading);
    }
    copying.close();
    if let Some(second) = &second {
        second.close();
    }
    match case.submit {
        // Waited for, in late mode too.
        Submit::Waited => gpu.execute(&[&copying]),
        Submit::SecondList => gpu.execute(&[&copying, reading]),
        Submit::Late => {
            ensure!(
                super::late(),
                "the late case needs VICTORY_LATE_WAIT (1 or 2)"
            );
            let _ = gpu.execute_own(&copying);
            super::settle_for_fence();
        }
    }
    let said = messages(gpu);
    let errors: Vec<String> = said
        .iter()
        .filter(|(severity, _)| *severity <= D3D12_MESSAGE_SEVERITY_ERROR.0)
        .map(|(_, text)| text.clone())
        .collect();
    let warnings = said.len() - errors.len();
    let mut read_bytes = vec![0u8; READ];
    // SAFETY: the submission was waited for or settled; the read-back holds
    // `READ` bytes.
    unsafe {
        let mut data = std::ptr::null_mut();
        result.Map(
            0,
            Some(&D3D12_RANGE {
                Begin: 0,
                End: READ,
            }),
            Some(&mut data),
        )?;
        std::ptr::copy_nonoverlapping(data.cast::<u8>(), read_bytes.as_mut_ptr(), READ);
        result.Unmap(0, Some(&D3D12_RANGE::default()));
    }
    let from = AT + case.read_offset();
    let title_c = c.bytes()[from..from + COPIED].to_vec();
    Ok(Found {
        read: read_bytes,
        title_c,
        carded,
        barriers,
        errors,
        warnings,
    })
}

/// Every run of `case` (as recorded, and the control where there is one),
/// said and checked. The negative control passes when it sees C's old
/// bytes.
fn check(case: Case) -> Result<()> {
    let gpu = host().context("host D3D12 device unavailable")?;
    let adapter = expected_adapter(gpu)?;
    let layer = debug_layer(gpu)?;
    let shader = pipeline(gpu, case.read)?;
    let a = pattern();
    let asked = in_place_asked();
    // The fixture's own transitions are a control for the copies as they
    // were (`VICTORY_PLACE_COPY_STATES=0`); with the buffer barriers a copy
    // leaves no state of its own to transition from.
    let controls = asked && !carded_asked() && !case.read_first && !case.within && !super::states();
    let runs: &[bool] = if controls { &[false, true] } else { &[false] };
    let mut failures = Vec::new();
    for &explicit in runs {
        let name = match (asked, explicit) {
            (false, _) => "copies at submission (VICTORY_COPIES_IN_PLACE=0)",
            (true, false) => "in place, as recorded",
            (true, true) => "in place, control with the fixture's transitions",
        };
        let found_now = run(gpu, &shader, case, explicit)?;
        let Found {
            read,
            title_c,
            carded,
            barriers,
            errors,
            warnings,
        } = &found_now;
        eprintln!(
            "{case:?} on {adapter}, {layer}, {name}, host copies {}, barriers {barriers}: the read found {} ({read:02x?}); \
             title memory at C {}; debug layer: {} errors, {warnings} warnings{}",
            if *carded { "carded" } else { "with one side" },
            found(read, &a),
            if *title_c == a {
                "took A's bytes"
            } else {
                "did not take A's bytes"
            },
            errors.len(),
            errors
                .first()
                .map(|e| format!(", first: {e}"))
                .unwrap_or_default(),
        );
        // Every distinct error, said once each (the first is above).
        let mut said: Vec<&String> = Vec::new();
        for error in errors.iter().skip(1) {
            if !said.contains(&error) {
                said.push(error);
                eprintln!("  debug layer, also: {error}");
            }
        }
        let fresh = read[..] == a[..READ];
        if case.read_first {
            if !read.iter().all(|&b| b == C_OLD) {
                failures.push(format!(
                    "{name}: the negative control did not see C's old bytes ({})",
                    found(read, &a)
                ));
            }
        } else if !fresh {
            failures.push(format!("{name}: the read found {}", found(read, &a)));
        }
        if *title_c != a {
            failures.push(format!("{name}: title memory at C did not take the copy"));
        }
        // (The negative control is judged by its bytes alone: recording the
        // read before the copy is itself what the debug layer names there.)
        if let Some(error) = errors.first().filter(|_| !case.read_first) {
            failures.push(format!("{name}: debug layer: {error}"));
        }
    }
    ensure!(failures.is_empty(), "{case:?}: {}", failures.join("; "));
    Ok(())
}

const ONE: Case = Case {
    chain: false,
    read: Read::RootSrv,
    submit: Submit::Waited,
    read_first: false,
    within: false,
};

#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn one_placed_copy_then_root_srv_read_in_one_list() -> Result<()> {
    check(ONE)
}

#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn placed_copy_chain_then_root_srv_read_in_one_list() -> Result<()> {
    check(Case { chain: true, ..ONE })
}

/// Must see C's old bytes: the fixture tells a stale read from a fresh one.
#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn negative_read_recorded_before_the_copy_sees_old_bytes() -> Result<()> {
    // Copies done at submission reach C before any list runs: no stale read
    // to see then.
    ensure!(
        in_place_asked(),
        "the negative control needs copies in place"
    );
    check(Case {
        read_first: true,
        ..ONE
    })
}

#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn placed_copy_within_one_buffer_then_root_srv_read_in_one_list() -> Result<()> {
    check(Case {
        within: true,
        ..ONE
    })
}

#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn one_placed_copy_then_table_srv_read_in_one_list() -> Result<()> {
    check(Case {
        read: Read::TableSrv,
        ..ONE
    })
}

#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn one_placed_copy_then_vertex_buffer_read_in_one_list() -> Result<()> {
    check(Case {
        read: Read::Vertices,
        ..ONE
    })
}

#[test]
#[ignore = "requires an isolated hardware process on the expected adapter"]
fn one_placed_copy_then_root_srv_read_in_a_second_list() -> Result<()> {
    check(Case {
        submit: Submit::SecondList,
        ..ONE
    })
}

#[test]
#[ignore = "requires an isolated hardware process on the expected adapter and VICTORY_LATE_WAIT"]
fn one_placed_copy_then_root_srv_read_sent_late() -> Result<()> {
    check(Case {
        submit: Submit::Late,
        ..ONE
    })
}

/// Barriers tried around a copy in place, to learn which ones the debug
/// layer accepts for the reads that follow (measurement: prints, asserts
/// nothing).
#[derive(Clone, Copy, Debug)]
enum Mode {
    /// The copy as recorded, then the read.
    AsRecorded,
    /// Legacy: C from COPY_DEST to COMMON after the copy.
    LegacyCommonAfter,
    /// Enhanced buffer barrier after the copy: COPY_DEST to every read access.
    EnhancedAfter,
    /// Enhanced buffer barrier after the copy: COPY_DEST to ACCESS_COMMON.
    EnhancedCommonAfter,
    /// A read first; legacy NON_PIXEL_SHADER_RESOURCE to COPY_DEST before the
    /// copy and COPY_DEST to COMMON after.
    ReadFirstLegacyExact,
    /// A read first; enhanced every read access to COPY_DEST before the copy,
    /// COPY_DEST to every read access after.
    ReadFirstEnhanced,
    /// A read first; enhanced ACCESS_COMMON to COPY_DEST before the copy,
    /// COPY_DEST to ACCESS_COMMON after.
    ReadFirstEnhancedCommon,
}

/// Every access a later read of a host copy may make.
fn reads() -> D3D12_BARRIER_ACCESS {
    D3D12_BARRIER_ACCESS(
        D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0
            | D3D12_BARRIER_ACCESS_VERTEX_BUFFER.0
            | D3D12_BARRIER_ACCESS_CONSTANT_BUFFER.0
            | D3D12_BARRIER_ACCESS_INDEX_BUFFER.0
            | D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT.0
            | D3D12_BARRIER_ACCESS_COPY_SOURCE.0,
    )
}

/// One enhanced buffer barrier on all of `buffer`.
fn buffer_barrier(
    list: &HostList,
    buffer: &ID3D12Resource,
    (sync_before, sync_after): (D3D12_BARRIER_SYNC, D3D12_BARRIER_SYNC),
    (access_before, access_after): (D3D12_BARRIER_ACCESS, D3D12_BARRIER_ACCESS),
) -> Result<()> {
    let list7: ID3D12GraphicsCommandList7 = list.list.cast()?;
    let barrier = [D3D12_BUFFER_BARRIER {
        SyncBefore: sync_before,
        SyncAfter: sync_after,
        AccessBefore: access_before,
        AccessAfter: access_after,
        // SAFETY: a borrowed pointer; the barrier never releases it.
        pResource: unsafe { std::mem::transmute_copy(buffer) },
        Offset: 0,
        Size: u64::MAX,
    }];
    // SAFETY: an open list; the buffer is kept by it.
    unsafe {
        list7.Barrier(&[D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_BUFFER,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 {
                pBufferBarriers: barrier.as_ptr(),
            },
        }])
    };
    Ok(())
}

/// One experiment on fresh buffers: the bytes the last read found and the
/// debug layer's errors.
fn experiment(
    gpu: &Host,
    shader: &(ID3D12RootSignature, ID3D12PipelineState),
    mode: Mode,
) -> Result<(Vec<u8>, Vec<String>)> {
    let a = TitleBuffer::new(A_FILL)?;
    let c = TitleBuffer::new(C_OLD)?;
    // SAFETY: inside A.
    unsafe {
        a.0.add(AT)
            .copy_from_nonoverlapping(pattern().as_ptr(), COPIED)
    };
    let copies: Vec<_> = [&a, &c]
        .iter()
        .map(|t| crate::shadow::find(t.address(), LEN as u64).context("host copy"))
        .collect::<Result<_>>()?;
    let first = gpu.new_list()?;
    for (t, s) in [&a, &c].iter().zip(&copies) {
        s.refresh(&first, t.address(), LEN as u64);
    }
    first.close();
    gpu.execute(&[&first]);
    let _ = messages(gpu);
    let c_copy = &copies[1];
    let c_at = (&c_copy.buffer, c_copy.offset(c.at() as u64));
    let early = gpu.uav_buffer(READ as u64).context("early output")?;
    let output = gpu.uav_buffer(READ as u64).context("output")?;
    let result = gpu.read_back_buffer(READ as u64).context("read-back")?;
    let list = gpu.new_list()?;
    for kept in [&c_copy.buffer, &early, &output, &result] {
        list.keep(kept);
    }
    let read_into = |out: &ID3D12Resource| {
        // SAFETY: an open list keeping the buffers.
        unsafe {
            list.list.ResourceBarrier(&[transition(
                out,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
            record_read(gpu, &list, Read::RootSrv, shader, c_at, out, None);
            list.list.ResourceBarrier(&[transition(
                out,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
        }
    };
    let read_first = matches!(
        mode,
        Mode::ReadFirstLegacyExact | Mode::ReadFirstEnhanced | Mode::ReadFirstEnhancedCommon
    );
    if read_first {
        read_into(&early);
    }
    let all = D3D12_BARRIER_SYNC_ALL;
    let copy = D3D12_BARRIER_SYNC_COPY;
    let common = D3D12_BARRIER_ACCESS_COMMON;
    let dest = D3D12_BARRIER_ACCESS_COPY_DEST;
    match mode {
        // SAFETY: an open list keeping C's host copy.
        Mode::ReadFirstLegacyExact => unsafe {
            list.list.ResourceBarrier(&[transition(
                c_at.0,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )])
        },
        Mode::ReadFirstEnhanced => buffer_barrier(&list, c_at.0, (all, copy), (reads(), dest))?,
        Mode::ReadFirstEnhancedCommon => {
            buffer_barrier(&list, c_at.0, (all, copy), (common, dest))?
        }
        _ => {}
    }
    ensure!(list.place_copy(c.at(), a.at(), COPIED), "the copy in place");
    match mode {
        // SAFETY: as above.
        Mode::LegacyCommonAfter | Mode::ReadFirstLegacyExact => unsafe {
            list.list.ResourceBarrier(&[transition(
                c_at.0,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COMMON,
            )])
        },
        Mode::EnhancedAfter | Mode::ReadFirstEnhanced => {
            buffer_barrier(&list, c_at.0, (copy, all), (dest, reads()))?
        }
        Mode::EnhancedCommonAfter | Mode::ReadFirstEnhancedCommon => {
            buffer_barrier(&list, c_at.0, (copy, all), (dest, common))?
        }
        Mode::AsRecorded => {}
    }
    read_into(&output);
    // SAFETY: as above.
    unsafe {
        list.list.ResourceBarrier(&[transition(
            &output,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        list.list
            .CopyBufferRegion(&result, 0, &output, 0, READ as u64);
        list.list.ResourceBarrier(&[transition(
            &output,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_COMMON,
        )]);
    }
    list.close();
    gpu.execute(&[&list]);
    let errors: Vec<String> = messages(gpu)
        .into_iter()
        .filter(|(severity, _)| *severity <= D3D12_MESSAGE_SEVERITY_ERROR.0)
        .map(|(_, text)| text)
        .collect();
    let mut read = vec![0u8; READ];
    // SAFETY: waited for; `READ` bytes.
    unsafe {
        let mut data = std::ptr::null_mut();
        result.Map(
            0,
            Some(&D3D12_RANGE {
                Begin: 0,
                End: READ,
            }),
            Some(&mut data),
        )?;
        std::ptr::copy_nonoverlapping(data.cast::<u8>(), read.as_mut_ptr(), READ);
        result.Unmap(0, Some(&D3D12_RANGE::default()));
    }
    Ok((read, errors))
}

/// Which barriers around a copy in place the debug layer accepts (a
/// measurement for the production change: prints each mode's result).
#[test]
#[ignore = "a measurement: an isolated hardware process, diagnostics build, VICTORY_D3D12_DEBUG=1"]
fn place_copy_barrier_experiments() -> Result<()> {
    let gpu = host().context("host D3D12 device unavailable")?;
    let adapter = expected_adapter(gpu)?;
    let layer = debug_layer(gpu)?;
    let shader = pipeline(gpu, Read::RootSrv)?;
    let a = pattern();
    for mode in [
        Mode::AsRecorded,
        Mode::LegacyCommonAfter,
        Mode::EnhancedAfter,
        Mode::EnhancedCommonAfter,
        Mode::ReadFirstLegacyExact,
        Mode::ReadFirstEnhanced,
        Mode::ReadFirstEnhancedCommon,
    ] {
        let (read, errors) = experiment(gpu, &shader, mode)?;
        eprintln!(
            "EXPERIMENT {mode:?} on {adapter}, {layer}: the read found {}; {} errors",
            found(&read, &a),
            errors.len()
        );
        let mut said: Vec<&String> = Vec::new();
        for error in &errors {
            if !said.contains(&error) {
                said.push(error);
                eprintln!("  {error}");
            }
        }
    }
    Ok(())
}

/// What copies in place cost: `N` copies of [`COPIED`] bytes with a root SRV
/// read after every 32nd, recorded into one list and run, `ROUNDS` times after
/// one warm-up; the median recording and run (submission included) times,
/// with `VICTORY_PLACE_COPY_STATES` as set.
#[test]
#[ignore = "a measurement: an isolated hardware process on the expected adapter"]
fn place_copy_cost() -> Result<()> {
    const N: usize = 2048;
    const ROUNDS: usize = 9;
    let gpu = host().context("host D3D12 device unavailable")?;
    let adapter = expected_adapter(gpu)?;
    let layer = debug_layer(gpu)?;
    let shader = pipeline(gpu, Read::RootSrv)?;
    let len = N * COPIED;
    let a = TitleBuffer::sized(A_FILL, len)?;
    let c = TitleBuffer::sized(C_OLD, len)?;
    let copies: Vec<_> = [&a, &c]
        .iter()
        .map(|t| crate::shadow::find(t.address(), len as u64).context("host copy"))
        .collect::<Result<_>>()?;
    let first = gpu.new_list()?;
    for (t, s) in [&a, &c].iter().zip(&copies) {
        s.refresh(&first, t.address(), len as u64);
    }
    first.close();
    gpu.execute(&[&first]);
    let _ = messages(gpu);
    let c_copy = &copies[1];
    let output = gpu.uav_buffer(READ as u64).context("output")?;
    let (mut recording, mut running, mut errors) = (Vec::new(), Vec::new(), 0usize);
    let mut path = None;
    for round in 0..=ROUNDS {
        let list = gpu.new_list()?;
        path = Some(barrier_path(gpu, &list));
        list.keep(&c_copy.buffer);
        list.keep(&output);
        let began = std::time::Instant::now();
        for i in 0..N {
            let at = i * COPIED;
            ensure!(
                list.place_copy(c.0 as usize + at, a.0 as usize + at, COPIED),
                "copy {i} in place"
            );
            if i % 32 == 31 {
                let read_at = (&c_copy.buffer, c_copy.offset((c.0 as usize + at) as u64));
                // SAFETY: an open list keeping the buffers.
                unsafe {
                    list.list.ResourceBarrier(&[transition(
                        &output,
                        D3D12_RESOURCE_STATE_COMMON,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    )]);
                    record_read(gpu, &list, Read::RootSrv, &shader, read_at, &output, None);
                    list.list.ResourceBarrier(&[transition(
                        &output,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        D3D12_RESOURCE_STATE_COMMON,
                    )]);
                }
            }
        }
        list.close();
        let recorded = began.elapsed();
        let began = std::time::Instant::now();
        gpu.execute(&[&list]);
        let ran = began.elapsed();
        errors += messages(gpu)
            .iter()
            .filter(|(severity, _)| *severity <= D3D12_MESSAGE_SEVERITY_ERROR.0)
            .count();
        if round > 0 {
            recording.push(recorded);
            running.push(ran);
        }
    }
    recording.sort();
    running.sort();
    let ms = |d: std::time::Duration| d.as_secs_f64() * 1e3;
    eprintln!(
        "COST VICTORY_PLACE_COPY_STATES {} on {adapter}, {layer}, barriers {}: {N} copies of {COPIED} bytes, a read every 32nd; \
         recording median {:.3} ms ({:.2} us a copy, min {:.3}, max {:.3}), run median {:.3} ms (min {:.3}, max {:.3}), \
         {ROUNDS} rounds; {errors} debug errors",
        if super::states() { "on" } else { "0" },
        if super::states() && path.is_some_and(|p| p.starts_with("enhanced")) {
            "buffer barriers around each copy"
        } else {
            path.unwrap_or("none")
        },
        ms(recording[ROUNDS / 2]),
        ms(recording[ROUNDS / 2]) * 1e3 / N as f64,
        ms(recording[0]),
        ms(recording[ROUNDS - 1]),
        ms(running[ROUNDS / 2]),
        ms(running[0]),
        ms(running[ROUNDS - 1]),
    );
    Ok(())
}
