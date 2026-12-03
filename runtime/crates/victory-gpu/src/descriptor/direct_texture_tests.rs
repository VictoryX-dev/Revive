//! An isolated D3D12 probe of a directly indexed slot, without a draw-time copy.

use anyhow::{Context, Result, ensure};
use std::{
    mem::{ManuallyDrop, size_of},
    time::{Duration, Instant},
};
use windows::core::Interface;

use super::*;
use crate::host::{Host, HostList, submissions, transition};
use crate::object::{This, guid, slot};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R32_FLOAT, DXGI_SAMPLE_DESC,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
};

const SOURCE_SLOT: u32 = 0;
const WORD: u64 = size_of::<u32>() as u64;
const BYTES: u64 = 6 * WORD;
const OLD: [u32; 6] = [2, 1, 0.25_f32.to_bits(), 0, 0, 1.0_f32.to_bits()];
const NEW: [u32; 6] = [1, 3, 0, 1.0_f32.to_bits(), 0, 1.0_f32.to_bits()];

const TEXTURE_SOURCE: &str = r#"
cbuffer Args : register(b0) { uint index; };
RWByteAddressBuffer output_data : register(u0);

[RootSignature("RootFlags(CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED), RootConstants(num32BitConstants=1, b0), UAV(u0)")]
[numthreads(1, 1, 1)]
void main() {
    Texture2D<float4> tex = ResourceDescriptorHeap[index];
    uint width, height;
    tex.GetDimensions(width, height);
    output_data.Store2(0, uint2(width, height));
    output_data.Store4(8, asuint(tex.Load(int3(0, 0, 0))));
}
"#;

pub(super) fn direct_pipeline(gpu: &Host, hlsl: &str) -> Result<(ID3D12RootSignature, ID3D12PipelineState)> {
    let dxc = std::env::var_os("VICTORY_PC_DXC")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            victory_shader::emit::validator::Validator::default_path()
                .map(|path| path.with_file_name("dxc.exe"))
        })
        .filter(|path| path.is_file())
        .context("Windows SDK dxc.exe unavailable. Set VICTORY_PC_DXC to its installed path")?;
    let parent = std::env::temp_dir();
    victory_core::ensure_outside_repo(&parent)?;
    let temp = tempfile::Builder::new()
        .prefix("victory-bindless-")
        .tempdir_in(parent)?;
    let source = temp.path().join("probe.hlsl");
    let output = temp.path().join("probe.dxil");
    std::fs::write(&source, hlsl)?;
    let compile = std::process::Command::new(dxc)
        .args(["-nologo", "-T", "cs_6_6", "-E", "main", "-Fo"])
        .arg(&output)
        .arg(&source)
        .output()
        .context("run the installed Windows SDK DXC")?;
    ensure!(
        compile.status.success(),
        "direct-index shader compilation failed: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
    compute_pipeline(gpu, &std::fs::read(output)?)
}

struct Texture(This, DXGI_FORMAT);

impl Texture {
    fn new(width: u64, height: u32, format: DXGI_FORMAT) -> Result<Self> {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: width,
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let props = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            CreationNodeMask: 1,
            VisibleNodeMask: 1,
            ..Default::default()
        };
        let iid = ID3D12Resource::IID;
        let iid = guid(iid.data1, iid.data2, iid.data3, iid.data4);
        const {
            assert!(size_of::<D3D12_RESOURCE_DESC>() == size_of::<crate::resource::ResourceDesc>());
            assert!(
                size_of::<D3D12_HEAP_PROPERTIES>() == size_of::<crate::resource::HeapProperties>()
            );
        }
        let mut object = std::ptr::null();
        let hr = crate::resource::create_committed(
            std::ptr::null(),
            (&raw const props).cast(),
            0,
            (&raw const desc).cast(),
            D3D12_RESOURCE_STATE_COMMON.0 as u32,
            std::ptr::null(),
            &iid,
            &mut object,
        );
        ensure!(
            hr == 0 && !object.is_null(),
            "create synthetic guest texture: {hr:#x}"
        );
        Ok(Self(object, format))
    }

    fn clear(&self, gpu: &Host, list: &HostList, colour: [f32; 4]) -> Result<()> {
        let copy = crate::resource::host_copy(self.0).context("allocate runtime host texture")?;
        clear_texture(gpu, list, &copy.texture, colour);
        Ok(())
    }

    fn record(&self, handle: u64) {
        let desc = [
            self.1.0 as u32,
            D3D12_SRV_DIMENSION_TEXTURE2D.0 as u32,
            D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            0, // alignment before the view union
            0,
            1,
            0,
            0,
            0,
            0,
        ];
        crate::descriptor::create_srv(std::ptr::null(), self.0, &desc, handle);
    }
}

fn clear_texture(gpu: &Host, list: &HostList, texture: &ID3D12Resource, colour: [f32; 4]) {
    list.keep(texture);
    // SAFETY: this test is the only user of the texture. Its tracked
    // entry state is COMMON; we restore it after the clear.
    unsafe {
        list.list.ResourceBarrier(&[transition(
            texture,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
        )]);
        list.list.ClearRenderTargetView(gpu.rtv(Some(texture), None), &colour, None);
        list.list.ResourceBarrier(&[transition(
            texture,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            D3D12_RESOURCE_STATE_COMMON,
        )]);
    }
}

struct PlacedTexture {
    memory: *mut std::ffi::c_void,
    bytes: u64,
    resource: [u32; 14],
}

impl PlacedTexture {
    fn new(width: u32, height: u32, format: DXGI_FORMAT) -> Result<Self> {
        let resource = [
            D3D12_RESOURCE_DIMENSION_TEXTURE2D.0 as u32,
            0, // padding
            0, // alignment low word
            0, // alignment high word
            width,
            0, // width high word
            height,
            1 << 16 | 1, // one mip and one layer
            format.0 as u32,
            1, // sample count
            0, // sample quality
            D3D12_TEXTURE_LAYOUT_UNKNOWN.0 as u32,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0 as u32,
            0, // padding
        ];
        let bytes = crate::resource::placed_bytes(&resource).context("sized texture backing")?;
        // SAFETY: commits only this fixture's synthetic backing memory.
        let memory = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                usize::try_from(bytes)?,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE,
            )
        };
        ensure!(!memory.is_null(), "allocate synthetic placed texture backing");
        Ok(Self { memory, bytes, resource })
    }

    fn clear(&self, gpu: &Host, list: &HostList, colour: [f32; 4]) -> Result<()> {
        let this = crate::resource::texture_at(self.memory as u64, &self.resource)
            .context("create the runtime's placed texture")?;
        let (start, bytes) = crate::texture::title_span(this, 0).context("placed texture title span")?;
        ensure!(
            start == self.memory as u64 && bytes != 0 && bytes <= self.bytes,
            "placed texture must retain its synthetic backing span"
        );
        let copy = crate::resource::host_copy(this).context("warm the runtime's placed texture copy")?;
        // SAFETY: the live copy's descriptor is immutable.
        let flags = unsafe { copy.texture.GetDesc() }.Flags;
        ensure!(
            flags.0 & D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0 != 0,
            "placed texture copy cannot be cleared"
        );
        clear_texture(gpu, list, &copy.texture, colour);
        Ok(())
    }

    fn record(&self, handle: u64) {
        let address = self.memory as u64;
        let mut desc = [0; 16];
        desc[..6].copy_from_slice(&[
            self.resource[8],
            D3D12_SRV_DIMENSION_TEXTURE2D.0 as u32,
            D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            0, // padding
            0, // most detailed mip
            1, // mip count
        ]);
        (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
        crate::descriptor::create_placed_srv(std::ptr::null(), &self.resource, &desc, handle);
    }
}

impl Drop for PlacedTexture {
    fn drop(&mut self) {
        // SAFETY: all successful fixture submissions have retired. The
        // isolated process has no other users of this backing.
        unsafe { VirtualFree(self.memory, 0, MEM_RELEASE) };
    }
}

impl Drop for Texture {
    fn drop(&mut self) {
        slot::<extern "system" fn(This) -> u32>(self.0, 0x10)(self.0);
    }
}

struct Read {
    list: HostList,
    result: ID3D12Resource,
}

impl Read {
    fn new(
        gpu: &Host,
        heap: &HostHeap,
        root: &ID3D12RootSignature,
        pso: &ID3D12PipelineState,
        slot: u32,
    ) -> Result<Self> {
        Self::new_constants(gpu, heap, root, pso, &[slot])
    }

    fn new_at(
        gpu: &Host,
        heap: &HostHeap,
        root: &ID3D12RootSignature,
        pso: &ID3D12PipelineState,
        slot: u32,
        x: u32,
        y: u32,
    ) -> Result<Self> {
        Self::new_constants(gpu, heap, root, pso, &[slot, x, y])
    }

    fn new_constants(
        gpu: &Host,
        heap: &HostHeap,
        root: &ID3D12RootSignature,
        pso: &ID3D12PipelineState,
        constants: &[u32],
    ) -> Result<Self> {
        let output = gpu
            .uav_buffer(BYTES)
            .context("allocate direct-index probe output")?;
        let result = gpu
            .read_back_buffer(BYTES)
            .context("allocate direct-index probe readback")?;
        let list = gpu.new_list()?;
        list.keep(&output);
        // SAFETY: this dispatch writes exactly six dwords in its private
        // output. The heap and pipeline outlive the submission.
        unsafe {
            list.list.ResourceBarrier(&[transition(
                &output,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
            list.list.SetDescriptorHeaps(&[Some(heap.heap.clone())]);
            list.list.SetComputeRootSignature(root);
            list.list.SetPipelineState(pso);
            list.list.SetComputeRoot32BitConstants(
                0,
                constants.len() as u32,
                constants.as_ptr().cast(),
                0,
            );
            list.list
                .SetComputeRootUnorderedAccessView(1, output.GetGPUVirtualAddress());
            list.list.Dispatch(1, 1, 1);
            list.list.ResourceBarrier(&[transition(
                &output,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            list.list.CopyBufferRegion(&result, 0, &output, 0, BYTES);
        }
        list.close();
        Ok(Self { list, result })
    }

    fn words(&self) -> Result<[u32; 6]> {
        let mut data = std::ptr::null_mut();
        // SAFETY: called after the queue fence confirms the copy completed.
        unsafe {
            self.result.Map(
                0,
                Some(&D3D12_RANGE {
                    Begin: 0,
                    End: BYTES as usize,
                }),
                Some(&mut data),
            )?;
            let words = data.cast::<[u32; 6]>().read_unaligned();
            self.result
                .Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            Ok(words)
        }
    }
}

fn gated(gpu: &Host, probe: impl FnOnce(&ID3D12Fence) -> Result<()>) -> Result<()> {
    // Both fences are private to the test. The watchdog prevents a host
    // path unexpectedly switching to a synchronous wait from blocking it.
    let gate: ID3D12Fence = unsafe { gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)? };
    let done: ID3D12Fence = unsafe { gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)? };
    unsafe { gpu.queue().Wait(&gate, 1)? };
    std::thread::scope(|scope| {
        let (ready, release) = std::sync::mpsc::channel();
        let watchdog_gate = gate.clone();
        let guard = scope.spawn(move || {
            let _ = release.recv_timeout(Duration::from_secs(3));
            unsafe { watchdog_gate.Signal(1) }
        });
        let check = probe(&gate);
        let signalled = unsafe { gpu.queue().Signal(&done, 2) };
        let explicit = ready.send(()).is_ok();
        guard.join().expect("queue-gate watchdog panicked")?;
        signalled?;
        wait(gpu, &done)?;
        crate::host::settle_for_fence();
        ensure!(
            explicit,
            "queue gate expired while preparing the isolated submission"
        );
        check
    })
}

fn pending(gate: &ID3D12Fence, number: u64) -> bool {
    let (started, finished) = submissions();
    number != 0
        && started == number
        && finished < number
        && unsafe { gate.GetCompletedValue() } == 0
}

/// A warmed placed texture takes the ordinary mirror path even while a
/// DIRECT reader of the previous view is queued. Both resource owners
/// stay live and the queue is gated before its first descriptor read.
#[test]
#[ignore = "requires isolated hardware, VICTORY_LATE_WAIT=1 and VICTORY_SHARED_DESCRIPTOR_READERS=1"]
fn ordinary_placed_texture_mirror_waits_for_bound_reader_and_rejects_recycled_record() -> Result<()> {
    ensure!(
        crate::host::late() && crate::host::shared_descriptor_readers(),
        "run with VICTORY_LATE_WAIT=1 and VICTORY_SHARED_DESCRIPTOR_READERS=1"
    );
    let gpu = host().context("host D3D12 device unavailable")?;
    // Keep ownership even if a physical wait fails in this isolated test.
    let mut owners = ManuallyDrop::new((
        std::sync::Arc::new(HostHeap::new(false, 1).context("allocate reader heap")?),
        direct_pipeline(gpu, TEXTURE_SOURCE)?,
        PlacedTexture::new(2, 1, DXGI_FORMAT_R32_FLOAT)?,
        PlacedTexture::new(1, 3, DXGI_FORMAT_R8G8B8A8_UNORM)?,
        Box::new([0_u32; 4]),
    ));
    let (heap, (root, pso), old, new, record) = &mut *owners;
    let (old, new) = (&*old, &*new);
    let handle = record.as_mut_ptr() as u64;
    let setup = gpu.new_list()?;
    old.clear(gpu, &setup, [0.25, 0.0, 0.0, 1.0])?;
    new.clear(gpu, &setup, [0.0, 1.0, 0.0, 1.0])?;
    setup.close();
    gpu.execute(&[&setup]);
    old.record(handle);
    heap.mirror(SOURCE_SLOT, handle, true)
        .context("publish the old placed texture")?;
    ensure!(
        heap.texture_slot_made_from(SOURCE_SLOT, handle),
        "old placed view was not published"
    );
    let initial = Read::new(gpu, heap, root, pso, SOURCE_SLOT)?;
    gpu.execute(&[&initial.list]);
    let actual = initial.words()?;
    ensure!(actual == OLD, "initial placed texture produced {actual:?}, expected {OLD:?}");

    for (incoming, recycle, prior_words) in [(new, None, OLD), (old, Some(new), NEW)] {
        let prior_key = record_key(handle);
        let mut earlier = ManuallyDrop::new(Read::new(gpu, heap, root, pso, SOURCE_SLOT)?);
        earlier.list.record_title_heap(heap);
        let mut writer = None;
        let mut key_while_pending = None;
        let base_waits = crate::host::vacate_counts()[1];
        let gated_result = gated(gpu, |gate| {
            let reader = gpu.execute_own(&earlier.list);
            ensure!(pending(gate, reader), "reader did not remain pending");
            incoming.record(handle);
            ensure!(record_key(handle) != prior_key, "incoming view did not replace the record");
            let view = crate::descriptor::view(handle).context("incoming placed view")?;
            ensure!(
                matches!(&view, View::Placed(false, ..)) && begun_before(&view).is_none(),
                "the warmed view must take the ordinary mirror path"
            );

            let writing_heap = std::sync::Arc::clone(heap);
            let worker = std::thread::spawn(move || {
                writing_heap.guest_record_written(SOURCE_SLOT);
                let _ = writing_heap.mirror(SOURCE_SLOT, handle, true);
            });
            writer = Some(worker);
            let worker = writer.as_ref().expect("replacement worker");
            let started = Instant::now();
            while !worker.is_finished() && crate::host::vacate_counts()[1] == base_waits {
                ensure!(
                    started.elapsed() < Duration::from_secs(1),
                    "writer did not reach publication"
                );
                std::thread::yield_now();
            }
            ensure!(pending(gate, reader), "reader retired before the publication check");
            key_while_pending = heap.made.get(SOURCE_SLOT);
            if let Some(recycle) = recycle {
                ensure!(
                    crate::host::vacate_counts()[1] == base_waits + 1 && !worker.is_finished(),
                    "replacement must be parked before the guest record recycles"
                );
                // This handle is just a fixture-owned guest record. Writing
                // its words leaves the physical slot to the pending mirror.
                recycle.record(handle);
                ensure!(record_key(handle) == prior_key, "guest record did not recycle");
            }
            Ok(())
        });
        if let Some(writer) = writer {
            writer.join().expect("placed texture writer panicked");
        }
        gated_result?;
        let during = earlier.words()?;
        // SAFETY: the gated reader and the writer are finished.
        unsafe { ManuallyDrop::drop(&mut earlier) };
        ensure!(
            key_while_pending == Some(prior_key) && during == prior_words,
            "ordinary mirror changed the slot of a pending reader: key {key_while_pending:?}, read {during:?}, expected {prior_words:?}"
        );
        ensure!(
            crate::host::vacate_counts()[1] == base_waits + 1,
            "ordinary replacement did not wait for its physical reader"
        );
        ensure!(
            heap.texture_slot_made_from(SOURCE_SLOT, handle),
            "visible slot disagrees with the current guest record after retirement"
        );

        let after = Read::new(gpu, heap, root, pso, SOURCE_SLOT)?;
        after.list.record_title_heap(heap);
        gpu.execute(&[&after.list]);
        let actual = after.words()?;
        ensure!(actual == NEW, "ordinary mirror or recycled record produced {actual:?}, expected {NEW:?}");
    }
    // SAFETY: both queue gates and the final synchronous read completed.
    unsafe { ManuallyDrop::drop(&mut owners) };
    Ok(())
}

/// Run as an isolated hardware process with VICTORY_LATE_WAIT=1.
#[test]
#[ignore = "requires an isolated hardware process, SM 6.6 and runtime late-submit environment"]
fn directly_indexed_texture_flip_waits_for_runtime_fence_and_rejects_recycled_record() -> Result<()>
{
    ensure!(
        crate::host::late(),
        "run with VICTORY_LATE_WAIT=1 and GPU timing unset"
    );
    let gpu = host().context("host D3D12 device unavailable")?;
    // Keep every owner alive if a physical wait fails. Only an isolated
    // test process may run this fixture.
    let mut owners = ManuallyDrop::new((
        HostHeap::new(false, 1).context("allocate runtime bindless view heap")?,
        direct_pipeline(gpu, TEXTURE_SOURCE)?,
        Texture::new(2, 1, DXGI_FORMAT_R32_FLOAT)?,
        Texture::new(1, 3, DXGI_FORMAT_R8G8B8A8_UNORM)?,
        Box::new([0_u32; 4]),
    ));
    let (heap, (root, pso), old, new, record) = &mut *owners;
    let handle = record.as_mut_ptr() as u64;
    old.record(handle);
    let old_key = record_key(handle);
    let setup = gpu.new_list()?;
    old.clear(gpu, &setup, [0.25, 0.0, 0.0, 1.0])?;
    setup.close();
    gpu.execute(&[&setup]);
    heap.mirror(SOURCE_SLOT, handle, true)
        .context("mirror initial texture")?;
    ensure!(
        heap.texture_slot_made_from(SOURCE_SLOT, handle),
        "old key was never published"
    );
    let mut flight = ManuallyDrop::new((
        Read::new(gpu, heap, root, pso, SOURCE_SLOT)?,
        gpu.new_list()?,
        gpu.new_list()?,
    ));
    let (earlier, stale_upload, upload) = &*flight;
    new.clear(gpu, stale_upload, [1.0, 0.0, 0.0, 1.0])?;
    new.record(handle);
    let new_key = record_key(handle);
    ensure!(
        old_key != new_key,
        "replacement did not change the texture record key"
    );
    heap.texture_slot_flip(stale_upload, SOURCE_SLOT, handle, None);
    stale_upload.close();
    gated(gpu, |gate| {
        let reader = gpu.execute_own(&earlier.list);
        let writer = gpu.execute_own(stale_upload);
        ensure!(
            reader < writer && pending(gate, writer),
            "earlier read and stale upload were not simultaneously pending"
        );
        ensure!(
            flip_queued(heap, new_key, writer),
            "stale upload did not enqueue its exact record and submission"
        );
        ensure!(
            heap.texture_slots_flip() == 0,
            "flip considered eligible before the physical queue gate was released"
        );
        // Recycle the guest slot without mirroring its new bytes into the
        // active shader-visible slot. The queued GPU read still uses it.
        old.record(handle);
        ensure!(record_key(handle) == old_key, "guest slot did not recycle");
        Ok(())
    })?;
    ensure!(
        heap.texture_slots_flip() == 0,
        "superseded descriptor record was published"
    );
    ensure!(
        !flip_queued(heap, new_key, 0),
        "superseded descriptor was left queued"
    );
    ensure!(
        heap.texture_slot_made_from(SOURCE_SLOT, handle),
        "superseded write changed the old slot"
    );
    ensure!(
        earlier.words()? == OLD,
        "direct slot did not read the initial R32_FLOAT 2x1 texel"
    );

    new.clear(gpu, upload, [0.0, 1.0, 0.0, 1.0])?;
    new.record(handle);
    heap.texture_slot_flip(upload, SOURCE_SLOT, handle, None);
    upload.close();
    gated(gpu, |gate| {
        let writer = gpu.execute_own(upload);
        ensure!(
            pending(gate, writer),
            "replacement upload completed before the gate"
        );
        ensure!(
            flip_queued(heap, new_key, writer),
            "replacement upload did not enqueue its exact record and submission"
        );
        ensure!(
            heap.texture_slots_flip() == 0,
            "replacement was published before its upload fence"
        );
        Ok(())
    })?;
    let (started, finished) = submissions();
    ensure!(started == finished, "replacement fence did not retire");
    probe_ready_with_newer_reader(gpu, heap, root, pso, new_key, finished)?;
    ensure!(
        heap.texture_slots_flip() == 1,
        "completed replacement was not published once"
    );
    ensure!(
        heap.texture_slot_made_from(SOURCE_SLOT, handle),
        "published key is not the replacement"
    );
    ensure!(
        heap.texture_slots_flip() == 0,
        "replacement was left pending after publication"
    );
    let replacement = Read::new(gpu, heap, root, pso, SOURCE_SLOT)?;
    gpu.execute(&[&replacement.list]);
    ensure!(
        replacement.words()? == NEW,
        "direct slot did not read the replacement RGBA8_UNORM 1x3 texel"
    );
    eprintln!(
        "direct source slot {SOURCE_SLOT}: {OLD:?} -> {NEW:?}; stale publication rejected; runtime retired at {finished}"
    );
    if show_after() {
        probe_show_after(gpu, heap, root, pso, old, handle)?;
    }
    // SAFETY: both queue gates and the final synchronous read completed.
    unsafe {
        ManuallyDrop::drop(&mut flight);
        ManuallyDrop::drop(&mut owners);
    }
    Ok(())
}

fn probe_ready_with_newer_reader(
    gpu: &Host,
    heap: &HostHeap,
    root: &ID3D12RootSignature,
    pso: &ID3D12PipelineState,
    key: u64,
    upload: u64,
) -> Result<()> {
    let mut read = ManuallyDrop::new(Read::new(gpu, heap, root, pso, SOURCE_SLOT)?);
    gated(gpu, |gate| {
        let reader = gpu.execute_own(&read.list);
        ensure!(
            upload < reader && pending(gate, reader),
            "direct reader was not newer than the completed upload"
        );
        let finished = submissions().1;
        ensure!(
            heap.publications.queued(|flips| flips.iter().any(|f| {
                f.key == key && f.index == SOURCE_SLOT && f.after == upload && f.after <= finished
            })),
            "completed replacement was not a publication candidate"
        );
        eprintln!(
            "upload {upload} was eligible by upload fence while newer direct reader {reader} was pending"
        );
        // Check the enqueue exclusion with a harmless callback before
        // asking the guarded publisher to drain the queue.
        let mut called = false;
        ensure!(
            !crate::host::try_descriptor_publication(|| called = true) && !called,
            "descriptor publication admitted an unfinished direct reader"
        );
        ensure!(
            heap.texture_slots_flip() == 0,
            "queued flip published before its reader finished"
        );
        ensure!(
            flip_queued(heap, key, upload),
            "busy reader discarded a ready flip"
        );
        Ok(())
    })?;
    let actual = read.words()?;
    // SAFETY: the gated reader completed.
    unsafe { ManuallyDrop::drop(&mut read) };
    ensure!(
        actual == OLD,
        "gated newer reader did not read the previous texture: {actual:?}"
    );
    Ok(())
}

fn probe_show_after(
    gpu: &Host,
    heap: &HostHeap,
    root: &ID3D12RootSignature,
    pso: &ID3D12PipelineState,
    old: &Texture,
    handle: u64,
) -> Result<()> {
    let keep = keep_shown();
    ensure!(
        keep < 2 || crate::resource::room_lately(),
        "KEEP_SHOWN probe requires card headroom"
    );
    let upload = gpu.new_list()?;
    old.clear(gpu, &upload, [0.5, 0.0, 0.0, 1.0])?;
    old.record(handle);
    // The last reader has completed. SHOW_AFTER may write the neutral
    // descriptor now, before the next reader is even recorded.
    heap.texture_slot_show_after(&upload, SOURCE_SLOT, handle, None);
    upload.close();
    let mut objects = ManuallyDrop::new((upload, Read::new(gpu, heap, root, pso, SOURCE_SLOT)?));
    let (upload, waiting_reader) = &*objects;
    gated(gpu, |gate| {
        let writer = gpu.execute_own(upload);
        let reader = gpu.execute_own(&waiting_reader.list);
        ensure!(
            writer != 0 && writer < reader && pending(gate, reader),
            "SHOW_AFTER reader did not queue behind its upload"
        );
        ensure!(
            flip_queued(heap, record_key(handle), writer),
            "SHOW_AFTER flip was not tagged to its upload"
        );
        Ok(())
    })?;
    let during = waiting_reader.words()?;
    // The waiting reader and producer have both completed. It is now
    // safe to publish the final descriptor over that physical slot.
    heap.texture_slots_flip();
    ensure!(
        heap.texture_slot_made_from(SOURCE_SLOT, handle),
        "SHOW_AFTER did not publish the completed texture"
    );
    let after = Read::new(gpu, heap, root, pso, SOURCE_SLOT)?;
    gpu.execute(&[&after.list]);
    let actual = after.words()?;
    let mut expected = OLD;
    expected[2] = 0.5_f32.to_bits();
    ensure!(
        actual == expected,
        "SHOW_AFTER sampled {actual:?}, expected {expected:?}"
    );
    if keep >= 2 {
        ensure!(
            during == NEW,
            "KEEP_SHOWN lost the old physical descriptor: {during:?}"
        );
    } else {
        let rgba = during[2..]
            .iter()
            .map(|&word| (f32::from_bits(word) * 255.0).round() as u8)
            .collect::<Vec<_>>();
        ensure!(
            during[..2] == [1, 1] && rgba == [128, 128, 128, neutral_alpha()],
            "SHOW_AFTER sampled the wrong neutral descriptor: {during:?}"
        );
    }
    // SAFETY: the gated uploader and reader, and the final synchronous
    // reader completed.
    unsafe { ManuallyDrop::drop(&mut objects) };
    eprintln!("SHOW_AFTER with KEEP_SHOWN={keep}: {during:?} -> {actual:?}");
    Ok(())
}

fn flip_queued(heap: &HostHeap, key: u64, submission: u64) -> bool {
    heap.publications.queued(|flips| {
        flips.iter().any(|flip| {
            flip.index == SOURCE_SLOT
                && flip.key == key
                && (submission == 0 || flip.after == submission)
        })
    })
}

fn compute_pipeline(
    gpu: &crate::host::Host,
    code: &[u8],
) -> Result<(ID3D12RootSignature, ID3D12PipelineState)> {
    // SAFETY: the bytecode includes the root signature; both live through
    // pipeline creation and are retained through dispatch by the test.
    let root: ID3D12RootSignature = unsafe { gpu.device.CreateRootSignature(0, code) }?;
    let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        pRootSignature: ManuallyDrop::new(Some(root.clone())),
        CS: D3D12_SHADER_BYTECODE {
            pShaderBytecode: code.as_ptr().cast(),
            BytecodeLength: code.len(),
        },
        ..Default::default()
    };
    let pso: windows::core::Result<ID3D12PipelineState> =
        unsafe { gpu.device.CreateComputePipelineState(&desc) };
    drop(ManuallyDrop::into_inner(desc.pRootSignature));
    Ok((root, pso?))
}

fn wait(gpu: &crate::host::Host, fence: &ID3D12Fence) -> Result<()> {
    let start = Instant::now();
    loop {
        // SAFETY: the fence and its device outlive the wait.
        let completed = unsafe { fence.GetCompletedValue() };
        unsafe { gpu.device.GetDeviceRemovedReason() }
            .context("device removed during descriptor probe")?;
        ensure!(
            completed != u64::MAX,
            "descriptor probe reported a removed device"
        );
        if completed >= 2 {
            return Ok(());
        }
        ensure!(
            start.elapsed() < Duration::from_secs(5),
            "descriptor probe fence timed out"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Proves a non-tabled placed-texture slot retains its published host copy and
/// descriptor identity (`texture_slot_made_from` / `kept_in`) across a
/// same-address `MapViewOfFile3` section remap, receives a real due requeue via
/// `texture_slots_remapped`, samples exact distinct RGBA8 colors before and
/// after direct `upload_from` (which tests direct upload + due signaling and
/// bypasses the full texture-pass scheduler/picker), and coexists with an
/// identical-view control in slot 1.
#[test]
#[ignore = "requires an isolated hardware process, SM 6.6, and VICTORY_UPLOAD_AHEAD=0"]
fn placed_texture_slot_reads_rebound_backing_and_identical_view_coexists() -> Result<()> {
    ensure!(!crate::texture::ahead::on(), "run with VICTORY_UPLOAD_AHEAD=0");
    let gpu = crate::host::host().context("D3D12 host unavailable")?;
    let (root, pso) = direct_pipeline(gpu, TEXTURE_SOURCE)?;
    let heap = HostHeap::new(false, 4).context("create direct-texture test heap")?;
    let resource = [
        D3D12_RESOURCE_DIMENSION_TEXTURE2D.0 as u32,
        0,
        0,
        0,
        64,
        0,
        64,
        1 << 16 | 1,
        DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32,
        1,
        0,
        D3D12_TEXTURE_LAYOUT_UNKNOWN.0 as u32,
        0,
        0,
    ];
    let bytes = crate::resource::placed_bytes(&resource).context("sized texture backing")?;
    ensure!(
        usize::try_from(bytes)? <= title_slot_gpu_tests::RemappedBuffer::PAGE,
        "placed texture must fit in one 64 KiB section page"
    );
    let mut backing = title_slot_gpu_tests::RemappedBuffer::new(0)?;
    // Page 0: opaque red [1.0, 0.0, 0.0, 1.0].
    backing.map_rgba(0, [0xff, 0x00, 0x00, 0xff])?;

    let record_at = |address: u64, handle: u64| {
        let mut desc = [0u32; 16];
        desc[..6].copy_from_slice(&[
            resource[8],
            D3D12_SRV_DIMENSION_TEXTURE2D.0 as u32,
            D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            0,
            0,
            1,
        ]);
        (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
        crate::descriptor::create_placed_srv(std::ptr::null(), &resource, &desc, handle);
    };

    let mut records = [[0u32; 4]; 2];
    let handle0 = (&raw mut records[0]) as u64;
    let handle1 = (&raw mut records[1]) as u64;
    let address = backing.address() as u64;
    record_at(address, handle0);
    // Materialize the placed view without marking it as read by a table.
    heap.mirror(0, handle0, true).context("mirror initial placed slot 0")?;
    assert!(
        heap.texture_slot_made_from(0, handle0),
        "slot 0 must be published from handle0"
    );

    let this = crate::resource::texture_at(address, &resource).context("lookup placed texture")?;
    let host_copy = crate::resource::host_copy(this).context("lookup placed host copy")?;
    assert_eq!(
        heap.kept_in(0).map(|r| r.as_raw()),
        Some(host_copy.texture.as_raw()),
        "slot 0 must keep the placed texture's host copy"
    );

    let upload0 = gpu.new_list()?;
    crate::texture::upload_from(&upload0, this, 0);
    upload0.close();
    gpu.execute(&[&upload0]);

    let one = 1.0_f32.to_bits();
    let red_expected = [64, 64, one, 0, 0, one];
    let r0 = Read::new(gpu, &heap, &root, &pso, 0)?;
    gpu.execute(&[&r0.list]);
    assert_eq!(r0.words()?, red_expected, "initial placed slot 0 must read opaque red");

    // Consume initial setup remap notifications and initial queue entry so the
    // remap check below cannot pass from setup events.
    let _ = heap.texture_slots_remapped(1);
    let initial = heap.texture_slots_due(2, 8).0;
    let &[(0, write)] = initial.as_slice() else {
        anyhow::bail!("expected exactly one initial queue entry for slot 0, got {initial:?}");
    };
    heap.texture_slot_done(0, write, None);
    assert!(heap.texture_slots_due(u64::MAX, 8).0.is_empty());

    // Remap the same guest address to page 1: opaque green [0.0, 1.0, 0.0, 1.0].
    backing.map_rgba(title_slot_gpu_tests::RemappedBuffer::PAGE, [0x00, 0xff, 0x00, 0xff])?;
    assert_eq!(heap.texture_slots_remapped(2), 1, "map must mark exactly slot 0");
    assert!(heap.texture_slots_due(2, 8).0.is_empty());
    let remapped = heap.texture_slots_due(3, 8).0;
    let &[(0, write)] = remapped.as_slice() else {
        anyhow::bail!("expected remapped slot 0 to become due next frame, got {remapped:?}");
    };
    assert!(
        heap.texture_slot_made_from(0, handle0),
        "slot 0 must retain its published descriptor identity across remap"
    );
    assert_eq!(
        heap.kept_in(0).map(|r| r.as_raw()),
        Some(host_copy.texture.as_raw()),
        "slot 0 must retain its host copy resource identity across remap"
    );

    let upload1 = gpu.new_list()?;
    crate::texture::upload_from(&upload1, this, 0);
    upload1.close();
    gpu.execute(&[&upload1]);

    let green_expected = [64, 64, 0, one, 0, one];
    let r1 = Read::new(gpu, &heap, &root, &pso, 0)?;
    gpu.execute(&[&r1.list]);
    assert_eq!(r1.words()?, green_expected, "placed slot 0 must sample remapped opaque green");
    assert!(heap.texture_slot_made_from(0, handle0));
    let refreshed = crate::resource::host_copy(this).context("lookup refreshed host copy")?;
    assert_eq!(refreshed.texture.as_raw(), host_copy.texture.as_raw());
    assert_eq!(heap.kept_in(0).map(|r| r.as_raw()), Some(refreshed.texture.as_raw()));
    heap.texture_slot_done(0, write, None);

    // Identical-view coexistence control in slot 1: must coexist without nulling slot 0.
    record_at(address, handle1);
    heap.mirror(1, handle1, true)
        .context("mirror identical-view control in slot 1")?;
    let r_slot0 = Read::new(gpu, &heap, &root, &pso, 0)?;
    let r_slot1 = Read::new(gpu, &heap, &root, &pso, 1)?;
    gpu.execute(&[&r_slot0.list, &r_slot1.list]);
    assert_eq!(
        r_slot0.words()?,
        green_expected,
        "slot 0 must stay live alongside identical-view control"
    );
    assert_eq!(
        r_slot1.words()?,
        green_expected,
        "slot 1 identical-view control must read remapped opaque green"
    );
    Ok(())
}

const TEXTURE_SOURCE_AT: &str = r#"
cbuffer Args : register(b0) { uint index; uint x; uint y; };
RWByteAddressBuffer output_data : register(u0);

[RootSignature("RootFlags(CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED), RootConstants(num32BitConstants=3, b0), UAV(u0)")]
[numthreads(1, 1, 1)]
void main() {
    Texture2D<float4> tex = ResourceDescriptorHeap[index];
    uint width, height;
    tex.GetDimensions(width, height);
    output_data.Store2(0, uint2(width, height));
    output_data.Store4(8, asuint(tex.Load(int3(x, y, 0))));
}
"#;

/// Exercises the real `draw::State::heap_textures` picker over a 128 KiB
/// (2 x 64 KiB pages) 256x128 1-mip linear RGBA8 placed texture: page 0 mapped
/// (red) with page 1 unmapped on the first pick, then page 1 mapped (green)
/// with a real `title_memory_remapped` + `frame::test_advance()` second pick,
/// paired with a fully-mapped 2-page control in slot 1.
#[test]
#[ignore = "requires an isolated hardware process, SM 6.6, VICTORY_UPLOAD_AHEAD=0, and VICTORY_HEAP_TEXTURES=1"]
fn picker_partial_first_upload_and_remap_completion() -> Result<()> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER,
        MEM_RESERVE_PLACEHOLDER, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile3, PAGE_NOACCESS,
        UnmapViewOfFile2, VirtualAlloc2,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    ensure!(!crate::texture::ahead::on(), "run with VICTORY_UPLOAD_AHEAD=0");
    ensure!(
        std::env::var_os("VICTORY_HEAP_TEXTURES").is_none_or(|v| v != "0"),
        "run with VICTORY_HEAP_TEXTURES unset or 1"
    );
    let gpu = crate::host::host().context("D3D12 host unavailable")?;
    let (root, pso) = direct_pipeline(gpu, TEXTURE_SOURCE_AT)?;

    struct GuestHeap(This);
    impl Drop for GuestHeap {
        fn drop(&mut self) {
            slot::<extern "system" fn(This) -> u32>(self.0, 0x10)(self.0);
        }
    }

    // Real guest Heap via `Extended(HeapDesc, Placement)` with zero Placement
    // so the heap allocates and owns its own descriptor backing.
    #[repr(C)]
    struct Extended(crate::descriptor::HeapDesc, super::super::Placement);
    let extended = Extended(
        crate::descriptor::HeapDesc {
            kind: 0, // CBV_SRV_UAV
            count: 4,
            flags: 1, // SHADER_VISIBLE
            nodes: 0,
        },
        super::super::Placement { address: 0, size: 0 },
    );
    let mut guest_obj = std::ptr::null();
    let hr = crate::descriptor::create_heap(
        std::ptr::null(),
        &extended.0,
        &crate::descriptor::HEAP_IIDS[0],
        &mut guest_obj,
    );
    ensure!(hr == 0 && !guest_obj.is_null(), "create synthetic guest heap: {hr:#x}");
    let guest_owner = GuestHeap(guest_obj);
    let guest_heap = super::super::heap(guest_owner.0);
    let host = guest_heap.host().context("guest heap host copy")?;

    // 256x128 1-mip linear RGBA8 = 128 KiB = 2 x 64 KiB pages.
    // Valid in-bounds coordinates: (0, 0) in page 0, (0, 64) in page 1.
    const PAGE: usize = 64 << 10;
    let resource = [
        D3D12_RESOURCE_DIMENSION_TEXTURE2D.0 as u32,
        0,
        0,
        0,
        256,
        0,
        128,
        1 << 16 | 1,
        DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32,
        1,
        0,
        D3D12_TEXTURE_LAYOUT_ROW_MAJOR.0 as u32,
        0,
        0,
    ];
    let bytes = crate::resource::placed_bytes(&resource).context("sized linear texture")?;
    ensure!(usize::try_from(bytes)? == 2 * PAGE, "expected exact 128 KiB linear footprint");

    struct TwoPageBacking {
        section: HANDLE,
        base: usize,
        split: bool,
        mapped: [bool; 2],
    }
    impl TwoPageBacking {
        fn new() -> Result<Self> {
            let section = unsafe {
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    std::ptr::null(),
                    PAGE_READWRITE,
                    0,
                    (2 * PAGE) as u32,
                    std::ptr::null(),
                )
            };
            ensure!(!section.is_null(), "create 2-page section");
            crate::title_memory_section(section as usize, (2 * PAGE) as u64, true);
            let mut this = Self {
                section,
                base: 0,
                split: false,
                mapped: [false, false],
            };
            this.base = unsafe {
                VirtualAlloc2(
                    GetCurrentProcess(),
                    std::ptr::null(),
                    2 * PAGE,
                    MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                    PAGE_NOACCESS,
                    std::ptr::null_mut(),
                    0,
                )
            } as usize;
            ensure!(this.base != 0, "reserve 2-page placeholder");
            let split = unsafe {
                VirtualFree(this.base as *mut _, PAGE, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER)
            };
            ensure!(split != 0, "split 2-page placeholder");
            this.split = true;
            Ok(this)
        }

        fn map_page(&mut self, index: usize, pixel: [u8; 4]) -> Result<()> {
            let at = self.base + index * PAGE;
            let offset = (index * PAGE) as u64;
            let _changing = crate::title_memory_remapping_at(at, PAGE);
            let view = unsafe {
                MapViewOfFile3(
                    self.section,
                    GetCurrentProcess(),
                    at as *const _,
                    offset,
                    PAGE,
                    MEM_REPLACE_PLACEHOLDER,
                    PAGE_READWRITE,
                    std::ptr::null_mut(),
                    0,
                )
            };
            ensure!(view.Value as usize == at, "map synthetic page at placeholder");
            self.mapped[index] = true;
            crate::title_memory_remapped(at, PAGE);
            crate::title_memory_view(at, PAGE, self.section as usize, offset);
            // SAFETY: page `index` is mapped writable for `PAGE` bytes.
            unsafe {
                std::slice::from_raw_parts_mut(at as *mut [u8; 4], PAGE / 4).fill(pixel);
            }
            Ok(())
        }
    }
    impl Drop for TwoPageBacking {
        fn drop(&mut self) {
            if self.base != 0 {
                for index in 0..2 {
                    if self.mapped[index] {
                        let at = self.base + index * PAGE;
                        let _changing = crate::title_memory_remapping_at(at, PAGE);
                        crate::title_memory_unmapping(at, PAGE);
                        // SAFETY: mapped view of our own placeholder.
                        let _ = unsafe {
                            UnmapViewOfFile2(
                                GetCurrentProcess(),
                                MEMORY_MAPPED_VIEW_ADDRESS { Value: at as *mut _ },
                                MEM_PRESERVE_PLACEHOLDER,
                            )
                        };
                        self.mapped[index] = false;
                    }
                }
                if self.split {
                    // SAFETY: both split placeholders are unmapped and owned here.
                    unsafe {
                        VirtualFree(self.base as *mut _, 0, MEM_RELEASE);
                        VirtualFree((self.base + PAGE) as *mut _, 0, MEM_RELEASE);
                    }
                } else {
                    unsafe {
                        VirtualFree(self.base as *mut _, 0, MEM_RELEASE);
                    }
                }
            }
            crate::title_memory_section_gone(self.section as usize);
            // SAFETY: owned section handle.
            unsafe {
                CloseHandle(self.section);
            }
        }
    }

    struct FullTwoPage(usize);
    impl Drop for FullTwoPage {
        fn drop(&mut self) {
            if self.0 != 0 {
                unsafe {
                    VirtualFree(self.0 as *mut _, 0, MEM_RELEASE);
                }
            }
        }
    }

    let mut backing = TwoPageBacking::new()?;
    // Map only page 0 (red) of partial texture; page 1 stays unmapped.
    backing.map_page(0, [0xff, 0x00, 0x00, 0xff])?;
    assert_eq!(
        crate::texture::mapped_bytes(backing.base as *const u8, 2 * PAGE),
        PAGE as u64,
        "exactly 64 KiB of 128 KiB must be mapped at first pick"
    );

    // Fully-mapped 2-page control (page 0 red, page 1 green).
    let full = FullTwoPage(unsafe {
        VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE)
    } as usize);
    ensure!(full.0 != 0, "allocate fully-mapped 2-page control");
    unsafe {
        std::slice::from_raw_parts_mut(full.0 as *mut [u8; 4], PAGE / 4)
            .fill([0xff, 0x00, 0x00, 0xff]);
        std::slice::from_raw_parts_mut((full.0 + PAGE) as *mut [u8; 4], PAGE / 4)
            .fill([0x00, 0xff, 0x00, 0xff]);
    }

    let record_at = |address: u64, handle: u64| {
        let mut d = [0u32; 16];
        d[..6].copy_from_slice(&[
            resource[8],
            D3D12_SRV_DIMENSION_TEXTURE2D.0 as u32,
            D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            0,
            0,
            1,
        ]);
        (d[10], d[11]) = (address as u32, (address >> 32) as u32);
        crate::descriptor::create_placed_srv(std::ptr::null(), &resource, &d, handle);
    };

    let h0 = guest_heap.handle(0).context("guest handle 0")?;
    let h1 = guest_heap.handle(1).context("guest handle 1")?;
    record_at(backing.base as u64, h0);
    record_at(full.0 as u64, h1);
    host.mirror(0, h0, false).context("queue partial slot 0")?;
    host.mirror(1, h1, false).context("queue full control slot 1")?;

    let sample_at = |slot_idx: u32, x: u32, y: u32| -> Result<[u32; 6]> {
        let read = Read::new_at(gpu, host, &root, &pso, slot_idx, x, y)?;
        gpu.execute(&[&read.list]);
        read.words()
    };

    // Frame 1: real production picker (`draw::State::heap_textures`).
    crate::frame::test_advance();
    let pass0 = gpu.new_list()?;
    crate::draw::test_heap_textures(&pass0, guest_heap, host);
    pass0.close();
    gpu.execute(&[&pass0]);
    // Publish fence-complete uploads when the launcher-style delayed display is enabled.
    host.texture_slots_flip();

    assert!(host.texture_slot_made_from(0, h0), "picker must publish partial slot 0");
    assert!(host.texture_slot_made_from(1, h1), "picker must publish full control slot 1");
    assert_eq!(
        host.texture_slot_mapped(0),
        PAGE as u64,
        "first picker pass must retain the partial slot with its mapped span"
    );

    let one = 1.0_f32.to_bits();
    let red = [256, 128, one, 0, 0, one];
    let green = [256, 128, 0, one, 0, one];
    let zero = [256, 128, 0, 0, 0, 0];

    assert_eq!(sample_at(1, 0, 0)?, red, "full control (0,0) must be red");
    assert_eq!(sample_at(1, 0, 64)?, green, "full control (0,64) must be green");
    assert_eq!(sample_at(0, 0, 0)?, red, "partial slot 0 (0,0) must be red");
    assert_eq!(sample_at(0, 0, 64)?, zero, "partial slot 0 (0,64) must be zero before page 1 maps");

    // Frame 2: map page 1 (green), verify 128 KiB mapped + requeued, re-run real picker.
    let _ = host.texture_slots_remapped(crate::frame::current());
    backing.map_page(1, [0x00, 0xff, 0x00, 0xff])?;
    assert_eq!(
        crate::texture::mapped_bytes(backing.base as *const u8, 2 * PAGE),
        (2 * PAGE) as u64,
        "all 128 KiB must be mapped after page 1 maps"
    );
    crate::frame::test_advance();
    let frame2 = crate::frame::current();
    assert_eq!(
        host.texture_slots_remapped(frame2),
        1,
        "mapping page 1 must mark only slot 0 remapped"
    );
    assert!(
        host.texture_slots_due(frame2, 8)
            .0
            .iter()
            .any(|&(s, _)| s == 0),
        "slot 0 must be due for the second picker pass"
    );
    let pass1 = gpu.new_list()?;
    crate::draw::test_heap_textures(&pass1, guest_heap, host);
    pass1.close();
    gpu.execute(&[&pass1]);
    host.texture_slots_flip();

    assert_eq!(sample_at(0, 0, 0)?, red, "partial slot 0 (0,0) must stay red");
    assert_eq!(
        sample_at(0, 0, 64)?,
        green,
        "partial slot 0 (0,64) must observe green after page 1 maps and picker re-runs"
    );
    Ok(())
}

const TEXTURE_SOURCE_MIP: &str = r#"
cbuffer Args : register(b0) { uint index; uint mip; };
RWByteAddressBuffer output_data : register(u0);

[RootSignature("RootFlags(CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED), RootConstants(num32BitConstants=2, b0), UAV(u0)")]
[numthreads(1, 1, 1)]
void main() {
    Texture2D<float4> tex = ResourceDescriptorHeap[index];
    uint width, height;
    tex.GetDimensions(width, height);
    output_data.Store2(0, uint2(width, height));
    output_data.Store4(8, asuint(tex.Load(int3(0, 0, mip))));
}
"#;

/// Encodes a valid D3D12 BC7 Mode-6 solid-color block with `P0 = P1 = 0` and
/// equal 7-bit endpoints, decoding independently to `(c << 1) / 255.0` per
/// channel (`127 -> 254.0 / 255.0`, `0 -> 0.0`).
const fn bc7_mode6_solid(r7: u8, g7: u8, b7: u8, a7: u8) -> [u8; 16] {
    let mut v: u128 = 1u128 << 6;
    v |= ((r7 & 0x7f) as u128) << 7;
    v |= ((r7 & 0x7f) as u128) << 14;
    v |= ((g7 & 0x7f) as u128) << 21;
    v |= ((g7 & 0x7f) as u128) << 28;
    v |= ((b7 & 0x7f) as u128) << 35;
    v |= ((b7 & 0x7f) as u128) << 42;
    v |= ((a7 & 0x7f) as u128) << 49;
    v |= ((a7 & 0x7f) as u128) << 56;
    v.to_le_bytes()
}

/// Tests BC7_UNORM `SW_64KB_S` multi-mip and packed mip-tail GPU decode
/// on a full-chain texture (slot 0) and a separate isolated `first_mip = 1`
/// backing (slot 1) so full-chain upload cannot mask `first_mip` errors.
///
/// Scope note: tiled block positions are written via the production `Layout`
/// helper (`layout.offset`), so this tests placement consistency, `upload_from`
/// / `first_mip` subresource indexing, and GPU BC7 Mode-6 decode; it cannot
/// detect a layout formula error common to both writer and reader.
#[test]
#[ignore = "requires an isolated hardware process, SM 6.6, and VICTORY_UPLOAD_AHEAD=0"]
fn bc7_tiled_mip_tail_and_first_mip_view_sample_exact_colors() -> Result<()> {
    use victory_formats::texture::Swizzle;

    ensure!(!crate::texture::ahead::on(), "run with VICTORY_UPLOAD_AHEAD=0");
    ensure!(crate::resource::held_only(), "run with held levels and without levels on demand");
    let gpu = crate::host::host().context("D3D12 host unavailable")?;
    let (root, pso) = direct_pipeline(gpu, TEXTURE_SOURCE_MIP)?;
    let heap = HostHeap::new(false, 4).context("create BC7 test heap")?;

    // 256x256 9-mip BC7_UNORM (98). The description selects the hardware swizzle.
    let desc = [3u32, 0, 0, 0, 256, 0, 256, 0x9_0001, 98, 1, 0, 0x100 | Swizzle::SW_64KB_S.0, 0, 0];
    let whole = usize::try_from(
        crate::resource::placed_bytes(&desc).context("size BC7 SW_64KB_S texture")?,
    )?;

    struct OwnedAlloc(*mut u8);
    impl Drop for OwnedAlloc {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: allocated by `VirtualAlloc` in this test.
                unsafe {
                    VirtualFree(self.0.cast(), 0, MEM_RELEASE);
                }
            }
        }
    }

    let red_block = bc7_mode6_solid(127, 0, 0, 127);
    let green_block = bc7_mode6_solid(0, 127, 0, 127);
    let blue_block = bc7_mode6_solid(0, 0, 127, 127);
    let black_block = bc7_mode6_solid(0, 0, 0, 127);

    let allocate_backing = || -> Result<OwnedAlloc> {
        // SAFETY: private committed backing, released by OwnedAlloc.
        let ptr = unsafe {
            VirtualAlloc(std::ptr::null(), whole, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE)
                .cast::<u8>()
        };
        ensure!(!ptr.is_null(), "allocate BC7 synthetic backing");
        Ok(OwnedAlloc(ptr))
    };
    let mut full_backing = allocate_backing()?;
    let mut sub_backing = allocate_backing()?;
    let tex0 = crate::resource::texture_at(full_backing.0 as u64, &desc)
        .context("lookup full-chain BC7 texture")?;
    let (_, resource_desc) = crate::resource::texture_memory(tex0).context("BC7 texture description")?;
    let texture_layout = crate::resource::texture_layout(&resource_desc).context("BC7 layout")?;
    let layout = &texture_layout.planes[0].layout;
    ensure!(
        layout.desc.swizzle == Swizzle::SW_64KB_S
            && layout.first_tail_mip == 1
            && layout.mips.len() == 9
            && whole == 2 * (64 << 10),
        "expected a 64 KiB base mip followed by eight mips sharing a 64 KiB tile"
    );

    let fill_backing = |alloc: &mut OwnedAlloc, first: usize| -> Result<()> {
        // SAFETY: `whole` bytes are committed and exclusively owned by `alloc`.
        let buf = unsafe { std::slice::from_raw_parts_mut(alloc.0, whole) };
        for (mip, m) in layout.mips.iter().enumerate().skip(first) {
            let block = match mip {
                0 => red_block,
                1 => green_block,
                4 => blue_block,
                _ => black_block,
            };
            for by in 0..m.height {
                for bx in 0..m.width {
                    let at = layout
                        .offset(mip as u32, bx, by, 0)
                        .map_err(|e| anyhow::anyhow!("layout.offset(mip={mip}): {e:?}"))?;
                    let at = usize::try_from(at)?;
                    buf.get_mut(at..at + block.len()).context("BC7 block outside backing")?
                        .copy_from_slice(&block);
                }
            }
        }
        Ok(())
    };

    fill_backing(&mut full_backing, 0)?;
    fill_backing(&mut sub_backing, 1)?;

    let record_srv = |address: u64, first_mip: u32, mip_count: u32, handle: u64| {
        let mut d = [0u32; 16];
        d[..6].copy_from_slice(&[
            desc[8],
            D3D12_SRV_DIMENSION_TEXTURE2D.0 as u32,
            D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            0,
            first_mip,
            mip_count,
        ]);
        (d[10], d[11]) = (address as u32, (address >> 32) as u32);
        crate::descriptor::create_placed_srv(std::ptr::null(), &desc, &d, handle);
    };

    let mut records = [[0u32; 4]; 2];
    let h0 = (&raw mut records[0]) as u64;
    let h1 = (&raw mut records[1]) as u64;

    // Slot 0: full 9-mip chain on `full_backing`.
    record_srv(full_backing.0 as u64, 0, 9, h0);
    heap.mirror(0, h0, true).context("mirror full-chain BC7 slot 0")?;
    assert!(heap.texture_slot_made_from(0, h0));
    assert_eq!(crate::resource::host_copy(tex0).context("full-chain host copy")?.base, 0);
    let u0 = gpu.new_list()?;
    crate::texture::upload_from(&u0, tex0, 0);
    u0.close();
    gpu.execute(&[&u0]);

    // Slot 1: isolated `first_mip = 1` view on separate `sub_backing`.
    record_srv(sub_backing.0 as u64, 1, 8, h1);
    heap.mirror(1, h1, true).context("mirror first_mip=1 BC7 slot 1")?;
    let tex1 = crate::resource::texture_at(sub_backing.0 as u64, &desc)
        .context("lookup first_mip=1 BC7 texture")?;
    assert!(heap.texture_slot_made_from(1, h1));
    assert_eq!(crate::resource::host_copy(tex1).context("cropped host copy")?.base, 1);
    let u1 = gpu.new_list()?;
    crate::texture::upload_from(&u1, tex1, 1);
    u1.close();
    gpu.execute(&[&u1]);

    let sample_mip = |slot_idx: u32, mip: u32| -> Result<[u32; 6]> {
        let read = Read::new_constants(gpu, &heap, &root, &pso, &[slot_idx, mip])?;
        gpu.execute(&[&read.list]);
        read.words()
    };

    let c254 = (254.0_f32 / 255.0_f32).to_bits();
    let expect_rgba = |got: [u32; 6], w: u32, h: u32, r: u32, g: u32, b: u32, a: u32, label: &str| {
        assert_eq!(got, [w, h, r, g, b, a], "{label}");
    };

    expect_rgba(sample_mip(0, 0)?, 256, 256, c254, 0, 0, c254, "slot 0 mip 0 red");
    expect_rgba(sample_mip(0, 1)?, 256, 256, 0, c254, 0, c254, "slot 0 mip 1 green");
    expect_rgba(sample_mip(0, 4)?, 256, 256, 0, 0, c254, c254, "slot 0 mip 4 (tail) blue");

    expect_rgba(sample_mip(1, 0)?, 128, 128, 0, c254, 0, c254, "slot 1 (first_mip=1) mip 0 green");
    expect_rgba(sample_mip(1, 3)?, 128, 128, 0, 0, c254, c254, "slot 1 (first_mip=1) mip 3 (tail) blue");
    Ok(())
}

const TEXTURE_SOURCE_MIP_AT: &str = r#"
cbuffer Args : register(b0) { uint index; uint mip; uint x; uint y; };
RWByteAddressBuffer output_data : register(u0);

[RootSignature("RootFlags(CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED), RootConstants(num32BitConstants=4, b0), UAV(u0)")]
[numthreads(1, 1, 1)]
void main() {
    Texture2D<float4> tex = ResourceDescriptorHeap[index];
    uint width, height;
    tex.GetDimensions(width, height);
    output_data.Store2(0, uint2(width, height));
    output_data.Store4(8, asuint(tex.Load(int3(x, y, mip))));
}
"#;

/// A generated BC7 texture placed in committed memory of its own, filled
/// block by block through the runtime's own layout (as
/// `bc7_tiled_mip_tail_and_first_mip_view_sample_exact_colors`).
struct Bc7Backing {
    memory: *mut u8,
    bytes: usize,
    desc: [u32; 14],
}

impl Bc7Backing {
    /// `block(mip, offset)`: the solid block at that offset of that level.
    fn new(desc: [u32; 14], block: impl Fn(u32, u64) -> [u8; 16]) -> Result<Self> {
        let bytes = usize::try_from(crate::resource::placed_bytes(&desc).context("size BC7 backing")?)?;
        // SAFETY: private committed backing, released by Drop.
        let memory = unsafe { VirtualAlloc(std::ptr::null(), bytes, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) }.cast::<u8>();
        ensure!(!memory.is_null(), "allocate BC7 synthetic backing");
        let this = Self { memory, bytes, desc };
        // SAFETY: `bytes` committed bytes owned by `this`.
        let buf = unsafe { std::slice::from_raw_parts_mut(memory, bytes) };
        for (mip, _, _, at) in this.blocks()? {
            let at_usize = usize::try_from(at)?;
            buf.get_mut(at_usize..at_usize + 16)
                .context("BC7 block outside backing")?
                .copy_from_slice(&block(mip, at));
        }
        Ok(this)
    }

    /// Writes every block again: `block(mip, offset)` (the title writing
    /// the texture's memory).
    fn rewrite(&self, block: impl Fn(u32, u64) -> [u8; 16]) -> Result<()> {
        // SAFETY: `bytes` committed bytes owned by `self`; nothing reads them
        // meanwhile.
        let buf = unsafe { std::slice::from_raw_parts_mut(self.memory, self.bytes) };
        for (mip, _, _, at) in self.blocks()? {
            let at_usize = usize::try_from(at)?;
            buf.get_mut(at_usize..at_usize + 16).context("BC7 block outside backing")?.copy_from_slice(&block(mip, at));
        }
        Ok(())
    }

    fn this(&self) -> Result<This> {
        crate::resource::texture_at(self.memory as u64, &self.desc).context("synthetic BC7 placed texture")
    }

    /// Every block as (level, block x, block y, byte offset).
    fn blocks(&self) -> Result<Vec<(u32, u32, u32, u64)>> {
        let (_, resource_desc) = crate::resource::texture_memory(self.this()?).context("BC7 description")?;
        let texture_layout = crate::resource::texture_layout(&resource_desc).context("BC7 layout")?;
        let layout = &texture_layout.planes[0].layout;
        let mut blocks = Vec::new();
        for (mip, m) in layout.mips.iter().enumerate() {
            for by in 0..m.height {
                for bx in 0..m.width {
                    let at = layout
                        .offset(mip as u32, bx, by, 0)
                        .map_err(|e| anyhow::anyhow!("layout.offset(mip={mip}): {e:?}"))?;
                    blocks.push((mip as u32, bx, by, at));
                }
            }
        }
        Ok(blocks)
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: committed and owned until Drop; written only in `new` and
        // `rewrite`, not while this is borrowed.
        unsafe { std::slice::from_raw_parts(self.memory, self.bytes) }
    }

    fn record(&self, handle: u64, first_mip: u32, mip_count: u32) {
        let address = self.memory as u64;
        let mut d = [0u32; 16];
        d[..6].copy_from_slice(&[
            self.desc[8],
            D3D12_SRV_DIMENSION_TEXTURE2D.0 as u32,
            D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            0,
            first_mip,
            mip_count,
        ]);
        (d[10], d[11]) = (address as u32, (address >> 32) as u32);
        crate::descriptor::create_placed_srv(std::ptr::null(), &self.desc, &d, handle);
    }
}

impl Drop for Bc7Backing {
    fn drop(&mut self) {
        // SAFETY: allocated by `VirtualAlloc` in `new`; the fixture's
        // submissions have retired.
        unsafe { VirtualFree(self.memory.cast(), 0, MEM_RELEASE) };
    }
}

/// The 4 KiB endpoint rule, described here, not imported: Darner 37ff585
/// `descriptor/host.rs` `same_ends` keeps a slot's old texture for a new one
/// of the same description elsewhere when both backings begin and end with
/// the same 4 KiB (all of them under 8 KiB).
fn ends_equal(a: &[u8], b: &[u8]) -> bool {
    const END: usize = 4096;
    a.len() == b.len()
        && if a.len() <= 2 * END {
            a == b
        } else {
            a[..END] == b[..END] && a[a.len() - END..] == b[b.len() - END..]
        }
}

/// What the new record of a rewritten slot views.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NewBacking {
    /// The old texture itself (same address and description).
    Old,
    /// Same description elsewhere, other contents in every level.
    Distinct,
    /// Same description elsewhere, other contents only in level 0 between
    /// the first and last 4 KiB.
    SameEnds,
    /// Same description elsewhere, the same bytes (a genuine move).
    Identical,
    /// [`NewBacking::Identical`] whose level 0 is still zeros when the view
    /// is written and the slot decided, written before its upload runs (a
    /// texture streamed in, its largest level last).
    Late,
    /// [`NewBacking::Identical`] whose memory holds nothing yet (all zeros)
    /// when the view is written and the slot decided, written before its
    /// upload runs.
    Empty,
    /// Same format and shape at half the size, other contents.
    Sized,
    /// The same texture at half the size: its levels are the old one's
    /// from level 1 on (a title streaming it out).
    Shrunk,
    /// The same texture at twice the size: its levels from 1 on are the old
    /// (half-size) one's (a title streaming it in).
    Grown,
}

/// Whose host copy the card wrote (`crate::texture::host_written`): what
/// it holds then is not in title memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Card {
    Neither,
    /// The old texture's, after its upload.
    Old,
    /// The new texture's: filled with the old texture's bytes, its title
    /// memory then given other contents (a copy on the card of the levels
    /// the title kept).
    New,
}

/// The texture a slot shows before its rewrite: 256x256 with 9 levels (red,
/// green, then black), or the same texture at 128x128 with 8 (green, then
/// black).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OldShape {
    Full,
    Half,
}

struct RewriteCase {
    name: &'static str,
    old: OldShape,
    backing: NewBacking,
    card: Card,
    first: u32,
    count: u32,
    kin: Kin,
    /// The new view shows other texels than the old texture's: showing the
    /// old texture meanwhile shows another texture for this record.
    foreign: bool,
    /// The rule can tell that (`descriptor::host` `same_texture`): not for
    /// a card-written copy, and, from title memory read before the upload,
    /// not for a texture that differs from the old one only in larger
    /// levels than its smallest (it may be one whose bytes are on the way).
    told: bool,
}

const REWRITE_CASES: [RewriteCase; 14] = [
    RewriteCase { name: "same-backing-first-mip-1", old: OldShape::Full, backing: NewBacking::Old, card: Card::Neither, first: 1, count: 8, kin: Kin::Same, foreign: false, told: true },
    RewriteCase { name: "same-backing-one-level", old: OldShape::Full, backing: NewBacking::Old, card: Card::Neither, first: 0, count: 1, kin: Kin::Same, foreign: false, told: true },
    RewriteCase { name: "moved-distinct", old: OldShape::Full, backing: NewBacking::Distinct, card: Card::Neither, first: 0, count: 9, kin: Kin::Moved, foreign: true, told: true },
    RewriteCase { name: "moved-distinct-first-mip-1", old: OldShape::Full, backing: NewBacking::Distinct, card: Card::Neither, first: 1, count: 8, kin: Kin::Moved, foreign: true, told: true },
    RewriteCase { name: "moved-same-4k-ends", old: OldShape::Full, backing: NewBacking::SameEnds, card: Card::Neither, first: 0, count: 9, kin: Kin::Moved, foreign: true, told: false },
    // (Old and new read alike: told apart by the record the slot is made from.)
    RewriteCase { name: "moved-identical-bytes", old: OldShape::Full, backing: NewBacking::Identical, card: Card::Neither, first: 0, count: 9, kin: Kin::Moved, foreign: false, told: true },
    RewriteCase { name: "moved-identical-first-mip-1", old: OldShape::Full, backing: NewBacking::Identical, card: Card::Neither, first: 1, count: 8, kin: Kin::Moved, foreign: false, told: true },
    RewriteCase { name: "moved-identical-level-0-late", old: OldShape::Full, backing: NewBacking::Late, card: Card::Neither, first: 0, count: 9, kin: Kin::Moved, foreign: false, told: true },
    RewriteCase { name: "moved-nothing-there-yet", old: OldShape::Full, backing: NewBacking::Empty, card: Card::Neither, first: 0, count: 9, kin: Kin::Moved, foreign: false, told: true },
    RewriteCase { name: "moved-distinct-old-card-written", old: OldShape::Full, backing: NewBacking::Distinct, card: Card::Old, first: 0, count: 9, kin: Kin::Moved, foreign: true, told: false },
    RewriteCase { name: "moved-new-card-written", old: OldShape::Full, backing: NewBacking::Distinct, card: Card::New, first: 0, count: 9, kin: Kin::Moved, foreign: false, told: false },
    RewriteCase { name: "sized-half", old: OldShape::Full, backing: NewBacking::Sized, card: Card::Neither, first: 0, count: 8, kin: Kin::Sized, foreign: true, told: true },
    RewriteCase { name: "sized-half-same-texture", old: OldShape::Full, backing: NewBacking::Shrunk, card: Card::Neither, first: 0, count: 8, kin: Kin::Sized, foreign: false, told: true },
    RewriteCase { name: "sized-double-same-texture", old: OldShape::Half, backing: NewBacking::Grown, card: Card::Neither, first: 0, count: 9, kin: Kin::Sized, foreign: false, told: true },
];

/// The way a rewritten record reaches the slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    /// The texture pass's upload in a list, then `texture_slot_show_after`
    /// (`draw.rs`, `VICTORY_SHOW_AFTER=1`): decided before the upload has
    /// read the new texture (it reads at submission).
    ShowAfter,
    /// What `descriptor::mirror` and heap preparation do when the title
    /// writes the record (`guest_record_written`, then `mirror(index,
    /// handle, false)`): for a placed texture view, the branch that keeps
    /// what the slot shows until the texture pass makes it, which is then
    /// how it is published.
    Stage1,
    /// The texture pass's upload ahead (`VICTORY_UPLOAD_AHEAD=1`):
    /// `texture_slot_show_ahead` before the job has read the new texture.
    /// A case the upload ahead turns down takes [`Route::ShowAfter`], as
    /// `draw.rs` does.
    Ahead,
}

/// One rewrite: the words read while its publication waited, and after.
#[derive(Debug)]
struct RewriteRow {
    name: &'static str,
    route: Route,
    kin: Kin,
    room: bool,
    keep: u8,
    checked: bool,
    foreign: bool,
    told: bool,
    /// What the slot is to show while it waits, by the rule ([`Kin::kept`],
    /// [`keep_shown`], [`keep_checked`]): the old texture where it keeps
    /// it; the neutral texture for another texture told apart, and where
    /// the texture pass decides; by Stage 1 otherwise nothing (`NULL`).
    expected: &'static str,
    ends_equal: bool,
    old_key: u64,
    new_key: u64,
    /// The record the slot was made from while it waited (0: the neutral
    /// texture or nothing).
    during_key: Option<u64>,
    old: [u32; 6],
    new: [u32; 6],
    during: [u32; 6],
    after: [u32; 6],
}

impl RewriteRow {
    fn shown(&self, words: [u32; 6], key: Option<u64>) -> &'static str {
        let rgba = words[2..].iter().map(|&w| (f32::from_bits(w) * 255.0).round() as u8).collect::<Vec<_>>();
        let neutral = words[..2] == [1, 1] && rgba == [128, 128, 128, neutral_alpha()];
        match (words == self.old, words == self.new, neutral) {
            (true, true, _) => match key {
                Some(k) if k == self.old_key => "OLD",
                Some(k) if k == self.new_key => "NEW",
                _ => "old=new",
            },
            (true, false, _) => "OLD",
            (false, true, _) => "NEW",
            (false, false, true) => "NEUTRAL",
            _ if words == [0; 6] => "NULL",
            _ => "OTHER",
        }
    }

    fn during_shown(&self) -> &'static str {
        self.shown(self.during, self.during_key)
    }
}

/// Runs every [`REWRITE_CASES`] rewrite by each of `routes`, in a heap of
/// its own: the slot is made at once from the old texture, then its record
/// is rewritten and reaches the slot by the route. A reader samples the slot
/// while the publication waits, and another after it.
fn slot_rewrite_matrix(routes: &[Route]) -> Result<Vec<RewriteRow>> {
    use victory_formats::texture::Swizzle;

    ensure!(
        crate::host::late() && crate::resource::held_only(),
        "run with VICTORY_LATE_WAIT=1, VICTORY_RELAY=0 and held levels (VICTORY_HELD_LEVELS unset)"
    );
    let ahead = routes.contains(&Route::Ahead);
    ensure!(
        crate::texture::ahead::on() == ahead,
        "run with VICTORY_UPLOAD_AHEAD={} for routes {routes:?}",
        u8::from(ahead)
    );
    let gpu = host().context("host D3D12 device unavailable")?;
    let (root, pso) = direct_pipeline(gpu, TEXTURE_SOURCE_MIP_AT)?;
    let swizzle = 0x100 | Swizzle::SW_64KB_S.0;
    let full = [3u32, 0, 0, 0, 256, 0, 256, 0x9_0001, 98, 1, 0, swizzle, 0, 0];
    let half = [3u32, 0, 0, 0, 128, 0, 128, 0x8_0001, 98, 1, 0, swizzle, 0, 0];
    let (red, green, blue) = (bc7_mode6_solid(127, 0, 0, 127), bc7_mode6_solid(0, 127, 0, 127), bc7_mode6_solid(0, 0, 127, 127));
    let (yellow, cyan, black) = (bc7_mode6_solid(127, 127, 0, 127), bc7_mode6_solid(0, 127, 127, 127), bc7_mode6_solid(0, 0, 0, 127));
    // The smaller levels of other textures: unlike the old one's there too,
    // as different textures are but in flat colours.
    let (dark_blue, dark_cyan) = (bc7_mode6_solid(0, 0, 40, 127), bc7_mode6_solid(0, 40, 40, 127));
    // The texture at 256 (red, green, black...) and the same at 128 (green,
    // black...): a level by its size, whichever chain it is in.
    let full_block = |mip: u32, _: u64| match mip {
        0 => red,
        1 => green,
        _ => black,
    };
    let half_block = |mip: u32, _: u64| if mip == 0 { green } else { black };
    let distinct_block = |mip: u32, _: u64| match mip {
        0 => blue,
        1 => yellow,
        _ => dark_blue,
    };
    let c254 = (254.0_f32 / 255.0_f32).to_bits();
    let solid = |w: u32, [r, g, b]: [bool; 3]| [w, w, [0, c254][r as usize], [0, c254][g as usize], [0, c254][b as usize], c254];

    let mut rows = Vec::new();
    // Every backing lives to the end: a freed address could alias a later
    // case's texture in the runtime's books.
    let mut backings = Vec::new();
    for &route in routes {
        for case in &REWRITE_CASES {
            // (A frame a row: its check within the frame's budget,
            // `CHECK_BUDGET_NS`.)
            crate::frame::test_advance();
            let (old, old_count, old_words) = match case.old {
                OldShape::Full => (Bc7Backing::new(full, full_block)?, 9, solid(256, [true, false, false])),
                OldShape::Half => (Bc7Backing::new(half, half_block)?, 8, solid(128, [false, true, false])),
            };
            let bytes = old.bytes;
            // A level-0 block 8 KiB or more from either end of a full
            // backing: the probe texel, where `SameEnds` differs from the old
            // texture. (Levels are stored smallest first: the mip tail is the
            // first 64 KiB, level 0 the last.)
            let (bx, by) = if case.old == OldShape::Full {
                let blocks = old.blocks()?;
                let level0 = blocks.iter().filter(|b| b.0 == 0).map(|b| b.3);
                let (low, high) = (level0.clone().min().unwrap_or(0), level0.max().unwrap_or(0));
                blocks
                    .iter()
                    .find(|&&(mip, _, _, at)| mip == 0 && at >= 8192 && at + 16 + 8192 <= bytes as u64)
                    .map(|&(_, bx, by, _)| (bx, by))
                    .with_context(|| format!("a level-0 block 8 KiB from both ends of {bytes} bytes (level 0 at {low:#x}..={high:#x})"))?
            } else {
                (0, 0)
            };
            let new = match case.backing {
                NewBacking::Old => None,
                // (Filled as the old texture first, for its copy on the card.)
                NewBacking::Distinct if case.card == Card::New => Some(Bc7Backing::new(full, full_block)?),
                NewBacking::Distinct => Some(Bc7Backing::new(full, distinct_block)?),
                NewBacking::SameEnds => Some(Bc7Backing::new(full, |mip, at| {
                    if mip == 0 && at >= 4096 && at + 4096 < bytes as u64 { blue } else { full_block(mip, at) }
                })?),
                NewBacking::Identical => Some(Bc7Backing::new(full, full_block)?),
                NewBacking::Late => Some(Bc7Backing::new(full, |mip, at| if mip == 0 { [0; 16] } else { full_block(mip, at) })?),
                NewBacking::Empty => Some(Bc7Backing::new(full, |_, _| [0; 16])?),
                NewBacking::Sized => Some(Bc7Backing::new(half, |mip, _| match mip {
                    0 => cyan,
                    _ => dark_cyan,
                })?),
                NewBacking::Shrunk => Some(Bc7Backing::new(half, half_block)?),
                NewBacking::Grown => Some(Bc7Backing::new(full, full_block)?),
            };
            let (at, new_words) = match (case.backing, case.first) {
                (NewBacking::Old, 1) => ((0, 0), solid(128, [false, true, false])),
                (NewBacking::Old, _) => ((bx * 4, by * 4), old_words),
                // (Its host copy holds the old texture's bytes.)
                (NewBacking::Distinct, _) if case.card == Card::New => ((bx * 4, by * 4), old_words),
                (NewBacking::Distinct, 1) => ((0, 0), solid(128, [true, true, false])),
                (NewBacking::Distinct | NewBacking::SameEnds, _) => ((bx * 4, by * 4), solid(256, [false, false, true])),
                (NewBacking::Identical, 1) => ((0, 0), solid(128, [false, true, false])),
                (NewBacking::Identical | NewBacking::Late | NewBacking::Empty, _) => ((bx * 4, by * 4), old_words),
                (NewBacking::Sized, _) => ((0, 0), solid(128, [false, true, true])),
                (NewBacking::Shrunk, _) => ((0, 0), solid(128, [false, true, false])),
                (NewBacking::Grown, _) => ((0, 0), solid(256, [true, false, false])),
            };
            let target = new.as_ref().unwrap_or(&old);
            let ends = ends_equal(old.bytes(), target.bytes());
            if case.backing == NewBacking::SameEnds {
                ensure!(ends && old.bytes() != target.bytes(), "generated same-ends backing must differ only inside");
            }

            let heap = HostHeap::new(false, 2).context("allocate rewrite heap")?;
            let mut record = Box::new([0_u32; 4]);
            let handle = record.as_mut_ptr() as u64;
            old.record(handle, 0, old_count);
            heap.mirror(SOURCE_SLOT, handle, true).context("publish the old texture")?;
            ensure!(heap.texture_slot_made_from(SOURCE_SLOT, handle), "{}: old view was not published", case.name);
            let setup = gpu.new_list()?;
            crate::texture::upload_from(&setup, old.this()?, 0);
            if case.card == Card::New {
                crate::texture::upload_from(&setup, target.this()?, 0);
            }
            setup.close();
            gpu.execute(&[&setup]);
            match case.card {
                Card::Neither => {}
                Card::Old => crate::texture::host_written(old.this()?),
                Card::New => {
                    target.rewrite(distinct_block)?;
                    crate::texture::host_written(target.this()?);
                }
            }
            let read = |at: (u32, u32)| -> Result<[u32; 6]> {
                let read = Read::new_constants(gpu, &heap, &root, &pso, &[SOURCE_SLOT, 0, at.0, at.1])?;
                gpu.execute(&[&read.list]);
                read.words()
            };
            let before = read(at)?;
            ensure!(before == old_words, "{}: the old texture read {before:?}, expected {old_words:?}", case.name);

            let old_key = record_key(handle);
            target.record(handle, case.first, case.count);
            let new_key = record_key(handle);
            ensure!(new_key != 0 && new_key != old_key, "{}: the rewrite did not change the record key", case.name);
            let old_view = view_at(old_key as u32, (old_key >> 32) as u32).context("old view")?;
            let new_view = crate::descriptor::view(handle).context("new view")?;
            let class = kin(&old_view, &new_view);
            ensure!(class == case.kin, "{}: kin {class:?}, expected {:?}", case.name, case.kin);
            let name = case.name;
            let waiting_reader = || Read::new_constants(gpu, &heap, &root, &pso, &[SOURCE_SLOT, 0, at.0, at.1]);
            // The rest of a texture whose bytes were on the way when the slot
            // was decided, before its upload reads them.
            let arrive = || -> Result<()> {
                if matches!(case.backing, NewBacking::Late | NewBacking::Empty) {
                    target.rewrite(full_block)?;
                }
                Ok(())
            };

            // The texture pass's way: the upload in a list, the slot shown
            // once that has run. (`decided`: what was to arrive has.)
            let show_after = |decided: bool| -> Result<(Option<u64>, [u32; 6])> {
                placed_texture(&new_view).context("resolve the new placed texture")?;
                let upload = gpu.new_list()?;
                crate::texture::upload_from(&upload, target.this()?, case.first);
                heap.texture_slot_show_after(&upload, SOURCE_SLOT, handle, None);
                let during_key = heap.made.get(SOURCE_SLOT);
                if !decided {
                    arrive()?;
                }
                upload.close();
                let mut objects = ManuallyDrop::new((upload, waiting_reader()?));
                let (upload, waiting) = &*objects;
                gated(gpu, |gate| {
                    let writer = gpu.execute_own(upload);
                    let reader = gpu.execute_own(&waiting.list);
                    ensure!(writer != 0 && writer < reader && pending(gate, reader), "{name}: the reader did not queue behind the upload");
                    ensure!(flip_queued(&heap, new_key, writer), "{name}: publication was not tagged to its upload");
                    ensure!(!heap.texture_slot_made_from(SOURCE_SLOT, handle), "{name}: the new view was published before its upload ran");
                    Ok(())
                })?;
                let during = waiting.words()?;
                // SAFETY: the gated uploader and reader completed.
                unsafe { ManuallyDrop::drop(&mut objects) };
                heap.texture_slots_flip();
                Ok((during_key, during))
            };

            let (taken, during_key, during) = match route {
                Route::ShowAfter => {
                    let (key, during) = show_after(false)?;
                    (Route::ShowAfter, key, during)
                }
                Route::Stage1 => {
                    // The title's write: kept, or the neutral texture, or
                    // nothing, until the texture pass makes the slot. Nothing
                    // is queued to show it.
                    heap.guest_record_written(SOURCE_SLOT);
                    heap.mirror(SOURCE_SLOT, handle, false);
                    ensure!(!heap.texture_slot_made_from(SOURCE_SLOT, handle), "{name}: Stage 1 published the new view at once");
                    ensure!(!flip_queued(&heap, new_key, 0), "{name}: Stage 1 queued a publication");
                    let during_key = heap.made.get(SOURCE_SLOT);
                    let during = read(at)?;
                    arrive()?;
                    show_after(true)?;
                    (Route::Stage1, during_key, during)
                }
                Route::Ahead => {
                    use crate::texture::ahead::{Completion, Taken};
                    placed_texture(&new_view).context("resolve the new placed texture")?;
                    match crate::texture::ahead::take(target.this()?, case.first, u64::MAX) {
                        None => {
                            let (key, during) = show_after(false)?;
                            (Route::ShowAfter, key, during)
                        }
                        Some(taken) => {
                            let (Taken::New(job) | Taken::Known(job)) = &taken;
                            let hurry = heap.texture_slot_show_ahead(job, SOURCE_SLOT, handle);
                            let during_key = heap.made.get(SOURCE_SLOT);
                            // Read before the job is sent: nothing of the new
                            // texture has been read or uploaded yet.
                            let waiting = waiting_reader()?;
                            gpu.execute(&[&waiting.list]);
                            let during = waiting.words()?;
                            ensure!(!heap.texture_slot_made_from(SOURCE_SLOT, handle), "{name}: the new view was published before its upload");
                            arrive()?;
                            let (done, landed) = std::sync::mpsc::channel();
                            job.then(move |result| {
                                let _ = done.send(result == Completion::Uploaded);
                            });
                            match &taken {
                                Taken::New(job) if hurry => crate::texture::ahead::hurry(job, false),
                                Taken::New(job) => crate::texture::ahead::send(job),
                                Taken::Known(job) if hurry => crate::texture::ahead::hurry(job, true),
                                Taken::Known(_) => {}
                            }
                            ensure!(landed.recv_timeout(Duration::from_secs(5)).unwrap_or(false), "{name}: the upload ahead did not land");
                            let start = Instant::now();
                            while !heap.texture_slot_made_from(SOURCE_SLOT, handle) && start.elapsed() < Duration::from_secs(3) {
                                heap.texture_slots_flip();
                                std::thread::sleep(Duration::from_millis(2));
                            }
                            (Route::Ahead, during_key, during)
                        }
                    }
                }
            };
            ensure!(heap.texture_slot_made_from(SOURCE_SLOT, handle), "{name}: the new view was not published ({taken:?})");
            let after = read(at)?;
            // (What the decision read a moment ago: cached for a tenth of a second.)
            let (room, keep) = (crate::resource::room_lately(), keep_shown());
            let checked = keep == 1 && keep_checked() && matches!(class, Kin::Moved | Kin::Sized);
            let told_apart = checked && case.foreign && case.told;
            let kept = class == Kin::Same || (room && class.kept(keep) && !told_apart);
            let expected = match (kept, told_apart, taken) {
                (true, ..) => "OLD",
                (false, true, _) => "NEUTRAL",
                (false, false, Route::Stage1) => "NULL",
                (false, false, _) => "NEUTRAL",
            };
            let row = RewriteRow {
                name,
                route: taken,
                kin: class,
                room,
                keep,
                checked,
                foreign: case.foreign,
                told: case.told,
                expected,
                ends_equal: ends,
                old_key,
                new_key,
                during_key,
                old: old_words,
                new: new_words,
                during,
                after,
            };
            eprintln!(
                "slot rewrite {} by {:?}: kin {:?}, room {}, KEEP_SHOWN {}, checked {}, foreign {}, told {}, 4 KiB ends equal {}: while waiting {} {:?} (the rule: {}), after {} {:?}",
                row.name, row.route, row.kin, row.room, row.keep, row.checked, row.foreign, row.told, row.ends_equal,
                row.during_shown(), row.during, row.expected, row.shown(row.after, Some(new_key)), row.after,
            );
            rows.push(row);
            drop(heap);
            drop(record);
            backings.push(old);
            backings.extend(new);
        }
    }
    for route in [Route::ShowAfter, Route::Stage1, Route::Ahead] {
        let of = |f: &dyn Fn(&RewriteRow) -> bool| rows.iter().filter(|r| r.route == route && f(r)).count();
        let all = of(&|_| true);
        if all != 0 {
            eprintln!(
                "slot rewrites by {route:?}: {} of {all} showed the neutral texture while waiting ({} for another texture, {} for the same), {} nothing; {} the old texture for another told apart, {} for another the rule cannot tell",
                of(&|r| r.during_shown() == "NEUTRAL"),
                of(&|r| r.foreign && r.during_shown() == "NEUTRAL"),
                of(&|r| !r.foreign && r.during_shown() == "NEUTRAL"),
                of(&|r| r.during_shown() == "NULL"),
                of(&|r| r.foreign && r.told && r.during_shown() == "OLD"),
                of(&|r| r.foreign && !r.told && r.during_shown() == "OLD"),
            );
        }
    }
    Ok(rows)
}

/// What every row read after its publication: exactly the new view.
fn published_exactly(rows: &[RewriteRow]) -> Result<()> {
    for row in rows {
        ensure!(row.after == row.new, "{} by {:?}: after publication {:?}, expected {:?}", row.name, row.route, row.after, row.new);
    }
    Ok(())
}

/// Reads what a slot shows while the publication of its rewritten record
/// waits, by the texture pass and by Stage 1, and checks it against the
/// retention rule ([`Kin::kept`], [`keep_shown`], [`keep_checked`],
/// `room_lately`): the old view where the rule keeps it, the neutral texture
/// or (Stage 1) nothing otherwise, never the new view before its upload ran,
/// and exactly the new view's level once published.
#[test]
#[ignore = "requires an isolated hardware process, SM 6.6, VICTORY_LATE_WAIT=1, VICTORY_RELAY=0 and VICTORY_UPLOAD_AHEAD=0"]
fn slot_rewrite_retention_follows_kin_and_publishes_after_upload() -> Result<()> {
    let rows = slot_rewrite_matrix(&[Route::ShowAfter, Route::Stage1])?;
    for row in &rows {
        let during = row.during_shown();
        ensure!(
            during == row.expected,
            "{} by {:?}: while waiting the slot showed {during} {:?}, the rule says {}",
            row.name,
            row.route,
            row.during,
            row.expected
        );
    }
    published_exactly(&rows)
}

/// The identity criterion without the flashing: a slot whose record names
/// another backing with other texels never shows the previous backing's
/// texels for it while the new view waits, where the rule can tell them
/// apart; and a slot rewritten with the same texture moved, at another size,
/// still arriving or copied on the card goes on showing the old one (not the
/// neutral texture). Every rewrite reads exactly the new view once it is
/// published. The criterion is the identity check's
/// (`VICTORY_KEEP_CHECKED=1`): without it (the default) the rows are held
/// to the rule by kind alone, as
/// [`slot_rewrite_retention_follows_kin_and_publishes_after_upload`] holds
/// them. With it on, at `VICTORY_KEEP_SHOWN=0` this fails on the
/// same-texture rows.
fn never_foreign_never_neutral_for_the_same(rows: &[RewriteRow]) -> Result<()> {
    published_exactly(rows)?;
    if !keep_checked() {
        for row in rows {
            let during = row.during_shown();
            ensure!(during == row.expected, "{} by {:?}: while waiting the slot showed {during} {:?}, by kind alone {}", row.name, row.route, row.during, row.expected);
        }
        eprintln!("the identity check is off (VICTORY_KEEP_CHECKED=1 turns it on): the rows follow the rule by kind alone, and another texture of a kind is shown while the new one waits");
        return Ok(());
    }
    let foreign_old = rows
        .iter()
        .filter(|row| row.foreign && row.told && row.during_shown() == "OLD")
        .map(|row| format!("{} by {:?} (kin {:?}, 4 KiB ends equal {})", row.name, row.route, row.kin, row.ends_equal))
        .collect::<Vec<_>>();
    let same_dropped = rows
        .iter()
        .filter(|row| !row.foreign && row.during_shown() != "OLD")
        .map(|row| format!("{} by {:?} (kin {:?}): {}", row.name, row.route, row.kin, row.during_shown()))
        .collect::<Vec<_>>();
    for row in rows {
        let during = row.during_shown();
        ensure!(matches!(during, "OLD" | "NEUTRAL"), "{} by {:?}: while waiting the slot showed {during} {:?}", row.name, row.route, row.during);
    }
    ensure!(foreign_old.is_empty(), "while publication waited, slots showed another backing's texels: {}", foreign_old.join(", "));
    ensure!(
        same_dropped.is_empty(),
        "while publication waited, slots rewritten with the same texture did not keep showing it: {}",
        same_dropped.join(", ")
    );
    Ok(())
}

#[test]
#[ignore = "requires an isolated hardware process, SM 6.6, VICTORY_LATE_WAIT=1, VICTORY_RELAY=0 and VICTORY_UPLOAD_AHEAD=0"]
fn slot_rewrite_never_shows_a_foreign_texture_while_publication_waits() -> Result<()> {
    never_foreign_never_neutral_for_the_same(&slot_rewrite_matrix(&[Route::ShowAfter, Route::Stage1])?)
}

/// [`slot_rewrite_never_shows_a_foreign_texture_while_publication_waits`]
/// by the upload ahead: the slot is decided before the job has read the new
/// texture, by the sample its host copy will be compared with.
#[test]
#[ignore = "requires an isolated hardware process, SM 6.6, VICTORY_LATE_WAIT=1, VICTORY_RELAY=0 and VICTORY_UPLOAD_AHEAD=1"]
fn slot_rewrite_ahead_never_shows_a_foreign_texture_while_its_upload_runs() -> Result<()> {
    let rows = slot_rewrite_matrix(&[Route::Ahead])?;
    let ahead = rows.iter().filter(|row| row.route == Route::Ahead).count();
    ensure!(ahead >= 4, "only {ahead} rewrites took the upload ahead");
    never_foreign_never_neutral_for_the_same(&rows)
}

/// A slot showing a texture object the title made (`View::Shader`) written
/// with a view of another that has no host copy yet: `mirror`'s branch that
/// keeps views. Two texture objects are never of one kind by `kin`
/// (`Kin::Other`), so the identity rule does not apply: kept only at
/// `VICTORY_KEEP_SHOWN=2`, else nothing until the new one's host copy is
/// made, and then the new texture (made as `descriptor::make_waiting`
/// makes it: `mirror(.., true)`).
#[test]
#[ignore = "requires an isolated hardware process and SM 6.6; lazy host copies (VICTORY_LAZY_TEXTURES unset)"]
fn slot_rewrite_of_a_texture_object_waiting_for_its_copy() -> Result<()> {
    let gpu = host().context("host D3D12 device unavailable")?;
    let mut owners = ManuallyDrop::new((
        HostHeap::new(false, 2).context("allocate runtime bindless view heap")?,
        direct_pipeline(gpu, TEXTURE_SOURCE)?,
        Texture::new(2, 1, DXGI_FORMAT_R32_FLOAT)?,
        Texture::new(1, 3, DXGI_FORMAT_R8G8B8A8_UNORM)?,
        Box::new([0_u32; 4]),
    ));
    let (heap, (root, pso), old, new, record) = &mut *owners;
    let handle = record.as_mut_ptr() as u64;
    old.record(handle);
    let old_key = record_key(handle);
    let setup = gpu.new_list()?;
    old.clear(gpu, &setup, [0.25, 0.0, 0.0, 1.0])?;
    setup.close();
    gpu.execute(&[&setup]);
    heap.mirror(SOURCE_SLOT, handle, true).context("mirror the old texture")?;
    ensure!(heap.texture_slot_made_from(SOURCE_SLOT, handle), "the old texture was not published");
    let read = |heap: &HostHeap| -> Result<[u32; 6]> {
        let read = Read::new(gpu, heap, root, pso, SOURCE_SLOT)?;
        gpu.execute(&[&read.list]);
        read.words()
    };
    ensure!(read(heap)? == OLD, "the old texture did not read as written");

    ensure!(crate::resource::host_waits(new.0), "the new texture object has a host copy already (VICTORY_LAZY_TEXTURES=0?)");
    new.record(handle);
    let new_key = record_key(handle);
    let old_view = view_at(old_key as u32, (old_key >> 32) as u32).context("old view")?;
    let new_view = crate::descriptor::view(handle).context("new view")?;
    let class = kin(&old_view, &new_view);
    heap.guest_record_written(SOURCE_SLOT);
    heap.mirror(SOURCE_SLOT, handle, false);
    let during_key = heap.made.get(SOURCE_SLOT);
    let during = read(heap)?;
    ensure!(!heap.texture_slot_made_from(SOURCE_SLOT, handle), "the new view was published before its host copy");

    let fill = gpu.new_list()?;
    new.clear(gpu, &fill, [0.0, 1.0, 0.0, 1.0])?;
    fill.close();
    gpu.execute(&[&fill]);
    heap.mirror(SOURCE_SLOT, handle, true);
    let after = read(heap)?;
    let (room, keep) = (crate::resource::room_lately(), keep_shown());
    let kept = room && class.kept(keep);
    let shown = |words: [u32; 6]| match words {
        w if w == OLD => "OLD",
        w if w == NEW => "NEW",
        [0, 0, 0, 0, 0, 0] => "NULL",
        _ => "OTHER",
    };
    eprintln!(
        "texture object rewrite: kin {class:?}, room {room}, KEEP_SHOWN {keep}, kept {kept}: while waiting {} {during:?} (made {during_key:?}, old {old_key:#x}, new {new_key:#x}), after {} {after:?}",
        shown(during),
        shown(after)
    );
    ensure!(class == Kin::Other, "kin {class:?} of two texture objects");
    ensure!(shown(during) == if kept { "OLD" } else { "NULL" }, "while waiting the slot showed {} {during:?}", shown(during));
    ensure!(after == NEW, "after its host copy was made the slot read {after:?}");
    ensure!(heap.texture_slot_made_from(SOURCE_SLOT, handle), "the new view was not published");
    Ok(())
}

/// What the identity rule costs where it runs, by hand (`--nocapture`):
/// - on the submitting thread, the samples each upload takes
///   (`texture.rs` `note_held`): a list of `COUNT` uploads of textures
///   whose memory changed, submitted, timed `REPS` times;
/// - what one check is made of, each over all `COUNT` textures: the
///   lookups and layouts of both sides; as before, a sample of every level
///   of the new memory and a look at the smallest level's pages; now, one
///   sample of the smallest level; a whole check now;
/// - in heap preparation, `mirror(.., false)` of `COUNT` slots each
///   rewritten with its texture moved (the same bytes, or another
///   texture's, which shows the neutral texture meanwhile), all in one
///   frame, 32 a frame (a burst) and 8 a frame (run A's rate), each frame
///   timed: with that memory warm, and after the working set was emptied
///   (pages to be faulted in). Past the check's budget a frame
///   (`CHECK_BUDGET_NS`) a rewrite is not told.
///
/// Run once at the default (the check off: nothing is sampled, read ahead
/// or told, which it asserts) and once with `VICTORY_KEEP_CHECKED=1`, each
/// in its own process.
#[test]
#[ignore = "timing; requires an isolated hardware process, VICTORY_LATE_WAIT=1, VICTORY_RELAY=0 and VICTORY_UPLOAD_AHEAD=0"]
fn retention_cost_under_streaming_load() -> Result<()> {
    use victory_formats::texture::Swizzle;
    const COUNT: usize = 256;
    const REPS: usize = 7;
    let gpu = host().context("host D3D12 device unavailable")?;
    // 512x512 BC7 with 10 levels: 349 KiB each.
    let desc = [3u32, 0, 0, 0, 512, 0, 512, 0xa_0001, 98, 1, 0, 0x100 | Swizzle::SW_64KB_S.0, 0, 0];
    let content = |seed: usize| {
        move |mip: u32, at: u64| bc7_mode6_solid((seed % 127) as u8, (mip * 9 % 127) as u8, ((at >> 12) % 127) as u8, 127)
    };
    let olds = (0..COUNT).map(|i| Bc7Backing::new(desc, content(i))).collect::<Result<Vec<_>>>()?;
    let moved = (0..COUNT).map(|i| Bc7Backing::new(desc, content(i))).collect::<Result<Vec<_>>>()?;
    let heap = HostHeap::new(false, COUNT as u32).context("allocate the heap")?;
    let mut records = vec![[0_u32; 4]; COUNT];
    let handles = records.iter_mut().map(|r| r.as_mut_ptr() as u64).collect::<Vec<_>>();
    for (i, old) in olds.iter().enumerate() {
        old.record(handles[i], 0, 10);
        heap.mirror(i as u32, handles[i], true).context("make a slot")?;
    }
    let median = |mut v: Vec<f64>| {
        v.sort_by(f64::total_cmp);
        (v[v.len() / 2], v[v.len() - 1])
    };
    // Submission: every texture changed, uploaded in one list.
    let mut submits = Vec::new();
    for rep in 0..REPS {
        for (i, old) in olds.iter().enumerate() {
            old.rewrite(content(i + rep + 1))?;
        }
        let list = gpu.new_list()?;
        for old in &olds {
            crate::texture::upload_from(&list, old.this()?, 0);
        }
        list.close();
        let began = Instant::now();
        let number = gpu.execute_own(&list);
        submits.push(began.elapsed().as_secs_f64() * 1e3);
        ensure!(number != 0, "the uploads were not submitted");
        let wait = gpu.new_list()?;
        wait.close();
        gpu.execute(&[&wait]);
        drop(list);
    }
    // What one check is made of, each over all the slots (their textures
    // apart in memory, as in a burst): per check, in microseconds.
    let view_of = |backing: &Bc7Backing, record: &mut [u32; 4]| {
        let handle = record.as_mut_ptr() as u64;
        backing.record(handle, 0, 10);
        crate::descriptor::view(handle).context("a recorded view")
    };
    let mut scratch = vec![[0_u32; 4]; 2 * COUNT];
    let (old_records, new_records) = scratch.split_at_mut(COUNT);
    let old_views = olds.iter().zip(old_records.iter_mut()).map(|(b, r)| view_of(b, r)).collect::<Result<Vec<_>>>()?;
    let new_views = moved.iter().zip(new_records.iter_mut()).map(|(b, r)| view_of(b, r)).collect::<Result<Vec<_>>>()?;
    let per = |f: &mut dyn FnMut(usize)| {
        let began = Instant::now();
        for i in 0..COUNT {
            f(i);
        }
        began.elapsed().as_secs_f64() * 1e6 / COUNT as f64
    };
    let mut sink = 0u64;
    let lookups = per(&mut |i| {
        let (old, new) = (Shows::of(&old_views[i]), Shows::of(&new_views[i]));
        sink ^= old.map_or(0, |s| s.memory) ^ new.map_or(0, |s| s.memory);
    });
    let shows = new_views.iter().map(|v| Shows::of(v).context("a texture view")).collect::<Result<Vec<_>>>()?;
    // Before: a sample of every level of the new memory, then whether the
    // smallest level's pages are all there (`VirtualQuery`).
    let all_levels = per(&mut |i| {
        let s = &shows[i];
        let mut last = u32::MAX;
        for level in s.from..s.layout.mips.len() as u32 {
            if let Some((start, bytes, kept)) = crate::texture::level_span(&s.layout, level)
                && kept != last
            {
                last = kept;
                sink ^= crate::texture::sample(s.memory + start, bytes);
            }
        }
    });
    let smallest = |s: &Shows| crate::texture::level_span(&s.layout, s.layout.mips.len() as u32 - 1);
    let query = per(&mut |i| {
        if let Some((start, bytes, _)) = smallest(&shows[i]) {
            sink ^= crate::texture::mapped_bytes((shows[i].memory + start) as *const u8, bytes as usize);
        }
    });
    // Now: one sample of the smallest level, read whole or not at all.
    let one_level = per(&mut |i| {
        if let Some((start, bytes, _)) = smallest(&shows[i]) {
            sink ^= crate::texture::sample_there(shows[i].memory + start, bytes).map_or(0, |(print, _)| print);
        }
    });
    let whole = per(&mut |i| sink ^= u64::from(same_texture(&old_views[i], &new_views[i]) == Some(false)));
    eprintln!(
        "a check, per rewrite ({COUNT} textures): lookups and layouts of both sides {lookups:.2} us; before: every level of the new memory sampled {all_levels:.2} us and its smallest level's pages asked of the system {query:.2} us; now: its smallest level sampled {one_level:.2} us, a whole check {whole:.2} us ({sink:x})"
    );
    // Heap preparation: each slot rewritten with its texture moved, the
    // same bytes or (`foreign`) another texture's, `per_frame` a frame.
    let prepare = |warm: bool, foreign: bool, per_frame: usize| -> Result<Vec<(f64, u64)>> {
        let shift = if foreign { 1 } else { 0 };
        for (i, new) in moved.iter().enumerate() {
            new.rewrite(content(i + REPS + shift))?;
        }
        for (i, old) in olds.iter().enumerate() {
            old.record(handles[i], 0, 10);
            heap.mirror(i as u32, handles[i], true).context("make a slot again")?;
        }
        if !warm {
            // SAFETY: the process's own handle; the pages stay committed.
            unsafe {
                windows_sys::Win32::System::ProcessStatus::K32EmptyWorkingSet(windows_sys::Win32::System::Threading::GetCurrentProcess());
            }
        }
        for (i, new) in moved.iter().enumerate() {
            new.record(handles[i], 0, 10);
        }
        let mut frames = Vec::new();
        for (frame, handles) in handles.chunks(per_frame).enumerate() {
            crate::frame::test_advance();
            let began = Instant::now();
            for (j, &handle) in handles.iter().enumerate() {
                let i = (frame * per_frame + j) as u32;
                heap.guest_record_written(i);
                heap.mirror(i, handle, false);
            }
            frames.push((began.elapsed().as_secs_f64() * 1e3, crate::frame::current()));
        }
        Ok(frames)
    };
    // (Median, 99th percentile and most of frames' times.)
    let spread = |v: &[(f64, u64)]| {
        let mut v = v.iter().map(|&(ms, _)| ms).collect::<Vec<_>>();
        v.sort_by(f64::total_cmp);
        let at = |q: f64| v[((q * v.len() as f64).ceil() as usize).clamp(1, v.len()) - 1];
        (at(0.5), at(0.99), v[v.len() - 1])
    };
    // (Warm, the same pattern again and again: enough frames for the 99th
    // percentile.)
    const WARM_REPS: usize = 16;
    let told_before = crate::descriptor::host::told_ahead_counts();
    let counts_before = crate::descriptor::host::check_counts();
    for (name, foreign, per_frame) in
        [("moved, the same bytes", false, COUNT), ("moved, another texture's bytes", true, COUNT), ("a burst: moved, the same bytes", false, 32), ("run A's rate: moved, the same bytes", false, 8)]
    {
        let counts = crate::descriptor::host::check_counts();
        let mut warm = Vec::new();
        for _ in 0..WARM_REPS {
            warm.extend(prepare(true, foreign, per_frame)?);
        }
        let frames = warm.len();
        let (warm_median, warm_p99, warm_most) = spread(&warm);
        // (The slowest frame, and the frame the neutral texture was made in:
        // its first use makes and fills it, and waits for the card.)
        let slowest = warm.iter().copied().max_by(|a, b| a.0.total_cmp(&b.0)).map_or(0, |(_, frame)| frame);
        let neutral = crate::descriptor::host::neutral_made();
        let cold = prepare(false, foreign, per_frame)?;
        let cold_all = cold.iter().map(|&(ms, _)| ms).sum::<f64>();
        let (cold_median, _, cold_most) = spread(&cold);
        let after = crate::descriptor::host::check_counts();
        let d = |k: usize| after[k] - counts[k];
        eprintln!(
            "heap preparation, {name}, {per_frame} rewrites a frame, VICTORY_KEEP_CHECKED={}: warm, {frames} frames ({WARM_REPS} rounds of {}): a frame {warm_median:.3} ms median, {warm_p99:.3} ms p99, {warm_most:.3} ms most; after the working set was emptied, one round: {cold_all:.3} ms in all, a frame {cold_median:.3} ms median, {cold_most:.3} ms most; told the same {}, another {}, not told {} (of them past the budget {}); the slowest warm frame {slowest}, the neutral texture made {}",
            u8::from(keep_checked()),
            COUNT.div_ceil(per_frame),
            d(0),
            d(1),
            d(2),
            d(3),
            neutral.map_or("not yet".to_string(), |(frame, us)| format!(
                "in frame {frame} ({us} us{})",
                if frame == slowest { ", the slowest" } else { "" }
            )),
        );
    }
    let told = crate::descriptor::host::told_ahead_counts();
    let counts = crate::descriptor::host::check_counts();
    if !keep_checked() {
        // Off (the default): nothing sampled, nothing read or told in heap
        // preparation.
        ensure!(!crate::descriptor::host::samples_wanted(), "samples are taken with the check off");
        ensure!(told == told_before, "title memory was read ahead with the check off: {told_before:?} then {told:?}");
        ensure!(counts == counts_before, "rewrites were told with the check off: {counts_before:?} then {counts:?}");
    }
    let (submit, submit_max) = median(submits);
    eprintln!(
        "retention cost (VICTORY_KEEP_CHECKED={}, samples {}): {COUNT} uploads of 512x512 BC7 submitted in {submit:.3} ms median, {submit_max:.3} ms most ({REPS} reps); title memory read ahead for {} rewrites, used by {}; checks past the budget {}",
        u8::from(keep_checked()),
        crate::descriptor::host::samples_wanted(),
        told[0] - told_before[0],
        told[1] - told_before[1],
        counts[3] - counts_before[3],
    );
    drop(heap);
    drop(records);
    drop(scratch);
    drop((olds, moved));
    Ok(())
}

/// A guest heap of four slots, as the title makes one, and its host heap.
struct GuestHeap(This);

impl Drop for GuestHeap {
    fn drop(&mut self) {
        slot::<extern "system" fn(This) -> u32>(self.0, 0x10)(self.0);
    }
}

fn guest_heap() -> Result<GuestHeap> {
    guest_heap_of(4)
}

/// A guest heap of `count` slots.
fn guest_heap_of(count: u32) -> Result<GuestHeap> {
    #[repr(C)]
    struct Extended(crate::descriptor::HeapDesc, super::super::Placement);
    let extended = Extended(
        crate::descriptor::HeapDesc { kind: 0, count, flags: 1, nodes: 0 },
        super::super::Placement { address: 0, size: 0 },
    );
    let mut guest_obj = std::ptr::null();
    let hr = crate::descriptor::create_heap(std::ptr::null(), &extended.0, &crate::descriptor::HEAP_IIDS[0], &mut guest_obj);
    ensure!(hr == 0 && !guest_obj.is_null(), "create synthetic guest heap: {hr:#x}");
    Ok(GuestHeap(guest_obj))
}

/// Host textures made since the start (`resource::MADE_TEXTURES`).
fn host_textures_made() -> u64 {
    use std::sync::atomic::Ordering::Relaxed;
    crate::resource::MADE_TEXTURES[0].load(Relaxed) + crate::resource::MADE_TEXTURES[2].load(Relaxed)
}

/// What [`same_view_by_the_pass`] saw: whether the slot was made from the
/// new record after the pass; the width it read before the rewrite, after
/// the title's write and after the pass; host textures made by the pass;
/// whether the card had room at the pass; whether the texture's host copy
/// was made from fewer levels for want of room; whether the copy the slot
/// showed before the pass was still the texture's copy after it, and after
/// a second pass (the next use of a slot read by index); host textures made
/// by that second pass, and the width it read then.
struct SameView {
    made: bool,
    widths: [u32; 3],
    textures: u64,
    room: bool,
    capped: bool,
    copy_kept: [bool; 2],
    textures_next: u64,
    width_next: u32,
}

/// A slot read only by index, made from a view of a `side`x`side` RGBA8
/// placed texture with three levels (`from`: first level and count),
/// rewritten by the title with another view of the same texture (`to`,
/// `Kin::Same`), then given to the real texture pass
/// (`draw::State::heap_textures`). `target`: the texture is one the host
/// renders to (`ALLOW_RENDER_TARGET`, a mip chain the title draws into),
/// else one the title fills.
fn same_view_by_the_pass(target: bool, side: u32, from: (u32, u32), to: (u32, u32)) -> Result<SameView> {
    use victory_formats::texture::Swizzle;

    ensure!(!crate::texture::ahead::on(), "run with VICTORY_UPLOAD_AHEAD=0");
    ensure!(crate::resource::held_only(), "run with held levels (VICTORY_HELD_LEVELS unset)");
    ensure!(std::env::var_os("VICTORY_HEAP_TEXTURES").is_none_or(|v| v != "0"), "run with VICTORY_HEAP_TEXTURES unset or 1");
    let gpu = crate::host::host().context("D3D12 host unavailable")?;
    let (root, pso) = direct_pipeline(gpu, TEXTURE_SOURCE_AT)?;
    let guest_owner = guest_heap()?;
    let guest_heap = super::super::heap(guest_owner.0);
    let host = guest_heap.host().context("guest heap host copy")?;

    // [dimension, pad, alignment, width, height, depth | levels << 16,
    // format, samples, quality, layout, flags, pad]
    let flags = if target { D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0 as u32 } else { 0 };
    let resource = [
        D3D12_RESOURCE_DIMENSION_TEXTURE2D.0 as u32,
        0,
        0,
        0,
        side,
        0,
        side,
        3 << 16 | 1,
        DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32,
        1,
        0,
        0x100 | Swizzle::SW_64KB_S.0,
        flags,
        0,
    ];
    let bytes = usize::try_from(crate::resource::placed_bytes(&resource).context("sized texture")?)?;
    struct Memory(usize);
    impl Drop for Memory {
        fn drop(&mut self) {
            // SAFETY: owned allocation.
            unsafe {
                VirtualFree(self.0 as *mut _, 0, MEM_RELEASE);
            }
        }
    }
    // SAFETY: a fresh allocation of ours.
    let memory = Memory(unsafe { VirtualAlloc(std::ptr::null(), bytes, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize);
    ensure!(memory.0 != 0, "allocate {bytes} bytes");
    // SAFETY: `bytes` committed bytes of ours.
    unsafe { std::slice::from_raw_parts_mut(memory.0 as *mut u8, bytes) }.fill(0x80);

    let record = |handle: u64, (first, count): (u32, u32)| {
        let mut d = [0u32; 16];
        d[..6].copy_from_slice(&[
            resource[8],
            D3D12_SRV_DIMENSION_TEXTURE2D.0 as u32,
            D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            0,
            first,
            count,
        ]);
        (d[10], d[11]) = (memory.0 as u32, (memory.0 as u64 >> 32) as u32);
        crate::descriptor::create_placed_srv(std::ptr::null(), &resource, &d, handle);
    };
    let width = || -> Result<u32> {
        let read = Read::new_at(gpu, host, &root, &pso, 0, 0, 0)?;
        gpu.execute(&[&read.list]);
        Ok(read.words()?[0])
    };
    let handle = guest_heap.handle(0).context("guest handle 0")?;
    record(handle, from);
    // Made at once (a draw read it through a table once, or the pass
    // made it: `at_once`).
    host.mirror(0, handle, true).context("make the slot from the first view")?;
    ensure!(host.texture_slot_made_from(0, handle), "the slot was not made from the first view");
    let before = width()?;

    // The title's write: kept (the same texture), nothing else makes it.
    record(handle, to);
    host.guest_record_written(0);
    host.mirror(0, handle, false).context("the title's write")?;
    ensure!(host.texture_slot_shows_other(0, handle), "the rewrite is not another view of the texture shown");
    let written = width()?;

    let room = crate::resource::room(gpu.video_memory());
    // The texture and the copy the slot shows, looked up without a use.
    let this = crate::resource::placed_seen(memory.0 as u64, &resource);
    let copy = this.and_then(crate::resource::made_copy);
    let capped = this.is_some_and(crate::resource::copy_capped);
    let kept = || match (&copy, this.and_then(crate::resource::made_copy)) {
        (Some(was), Some(is)) => std::sync::Arc::ptr_eq(was, &is),
        _ => false,
    };
    let (published, textures) = (crate::draw::SAME_VIEWS_PUBLISHED.load(std::sync::atomic::Ordering::Relaxed), host_textures_made());
    let pass = || -> Result<()> {
        crate::frame::test_advance();
        let pass = gpu.new_list()?;
        crate::draw::test_heap_textures(&pass, guest_heap, host);
        pass.close();
        gpu.execute(&[&pass]);
        host.texture_slots_flip();
        Ok(())
    };
    pass()?;
    let textures = host_textures_made() - textures;
    let made = host.texture_slot_made_from(0, handle);
    let after = width()?;
    let kept_after = kept();
    // The next use of a slot read by index: the next pass, and a read.
    let before_next = host_textures_made();
    pass()?;
    let width_next = width()?;
    let textures_next = host_textures_made() - before_next;
    let kept_next = kept();
    eprintln!(
        "  then: the texture found {}, its copy made from fewer levels for want of room {capped}; the copy shown before the pass still the texture's after it {kept_after}, after a second pass {kept_next}; host textures made by the second pass {textures_next}, width read then {width_next}",
        this.is_some()
    );
    // A draw's use of the slot through a table (`mirror(.., true)`): it
    // shows the new view at once, whatever the room, so a copy that lacks
    // its first level is replaced (`resource::want_level`); said, not
    // asserted (draws are not held back by the texture pass's room).
    host.mirror(0, handle, true).context("a draw's table use of the slot")?;
    let before_table = host_textures_made();
    pass()?;
    let width_table = width()?;
    eprintln!(
        "  a draw's table use then: the copy still the texture's {}, host textures made by the pass after it {}, width read {width_table}",
        kept(),
        host_textures_made() - before_table
    );
    eprintln!(
        "same view by the pass ({}, {side}x{side}, levels {from:?} then {to:?}): room {room}, VICTORY_SAME_VIEW_PUBLISH {}: width before {before}, after the title's write {written}, after the pass {after}; made from the new record {made}; made at once by the pass {}; host textures made by the pass {textures}",
        if target { "a render-target chain" } else { "a texture the title fills" },
        std::env::var("VICTORY_SAME_VIEW_PUBLISH").unwrap_or_else(|_| "unset".into()),
        crate::draw::SAME_VIEWS_PUBLISHED.load(std::sync::atomic::Ordering::Relaxed) - published,
    );
    drop(guest_owner);
    drop(memory);
    Ok(SameView { made, widths: [before, written, after], textures, room, capped, copy_kept: [kept_after, kept_next], textures_next, width_next })
}

fn same_view_publish_on() -> bool {
    std::env::var_os("VICTORY_SAME_VIEW_PUBLISH").is_none_or(|v| v != "0")
}

/// A render-target mip chain whose slot the title points at another level
/// range, read only by index: the texture pass makes it at once
/// (`VICTORY_SAME_VIEW_PUBLISH`, the default); at `0` it stays on the old
/// view, as before.
#[test]
#[ignore = "requires an isolated hardware process, SM 6.6, VICTORY_UPLOAD_AHEAD=0"]
fn same_view_of_a_render_target_chain_is_published_by_the_pass() -> Result<()> {
    let seen = same_view_by_the_pass(true, 512, (0, 3), (1, 2))?;
    let ([before, written, after], made) = (seen.widths, seen.made);
    ensure!(before == 512 && written == 512, "before the pass the slot read widths {before} and {written}, expected the old view's 512");
    if same_view_publish_on() {
        ensure!(made && after == 256, "after the pass: made from the new record {made}, width {after} (expected the new view's 256)");
    } else {
        ensure!(!made && after == 512, "VICTORY_SAME_VIEW_PUBLISH=0: after the pass made {made}, width {after} (expected the old view, as before)");
    }
    Ok(())
}

/// The same for a texture the title fills while the card has no room
/// (`VICTORY_TEXTURE_BUDGET_MB=1`: the slot's own host copy puts it past the
/// line), rewritten with fewer levels (its copy holds them): published by the
/// flip after the upload into the host copy it shows, no host texture made;
/// at `VICTORY_SAME_VIEW_PUBLISH=0` held back, on the old view.
#[test]
#[ignore = "requires an isolated hardware process, SM 6.6, VICTORY_UPLOAD_AHEAD=0, VICTORY_TEXTURE_BUDGET_MB=1"]
fn same_view_on_a_full_card_is_published_after_its_upload() -> Result<()> {
    ensure!(std::env::var("VICTORY_TEXTURE_BUDGET_MB").is_ok_and(|v| v.trim() == "1"), "run with VICTORY_TEXTURE_BUDGET_MB=1");
    let seen = same_view_by_the_pass(false, 1024, (0, 3), (1, 2))?;
    let ([before, written, after], made) = (seen.widths, seen.made);
    ensure!(!seen.room, "the card was not past the line: the case was not forced");
    ensure!(before == 1024 && written == 1024, "before the pass the slot read widths {before} and {written}, expected the old view's 1024");
    ensure!(seen.textures == 0, "the pass made {} host textures on a full card", seen.textures);
    if same_view_publish_on() {
        ensure!(made && after == 512, "after the pass: made from the new record {made}, width {after} (expected the new view's 512)");
    } else {
        ensure!(!made && after == 1024, "VICTORY_SAME_VIEW_PUBLISH=0: after the pass made {made}, width {after} (expected the old view, held back)");
    }
    // Uncapped (a copy made from fewer levels for want of room is guarded
    // otherwise, `crate::vram::take_grow`); the copy shown is the
    // texture's after the pass and after the next one, which makes no host
    // texture.
    ensure!(!seen.capped, "the copy was capped: run it where the card's own budget leaves 1024 texels a side");
    ensure!(seen.copy_kept == [true, true], "the copy shown was not kept: after the pass, after the next {:?}", seen.copy_kept);
    ensure!(seen.textures_next == 0, "the next pass made {} host textures on a full card", seen.textures_next);
    ensure!(seen.width_next == after, "the next pass read width {}, after the pass {after}", seen.width_next);
    Ok(())
}

/// The reverse on a full card: a host copy held from level 1, the slot
/// rewritten with a view from level 0, which the copy lacks. Showing it
/// would make a larger host texture, which a full card refuses: held back
/// on the old view, with the switch on or off, and no host texture made;
/// the check that holds it back leaves the copy as it is (looked up, not
/// used: `same_view_covered`), so the next pass makes none either.
#[test]
#[ignore = "requires an isolated hardware process, SM 6.6, VICTORY_UPLOAD_AHEAD=0, VICTORY_TEXTURE_BUDGET_MB=1"]
fn same_view_on_a_full_card_lacking_its_levels_is_held_back() -> Result<()> {
    ensure!(std::env::var("VICTORY_TEXTURE_BUDGET_MB").is_ok_and(|v| v.trim() == "1"), "run with VICTORY_TEXTURE_BUDGET_MB=1");
    let seen = same_view_by_the_pass(false, 1024, (1, 2), (0, 3))?;
    let ([before, written, after], made) = (seen.widths, seen.made);
    ensure!(!seen.room, "the card was not past the line: the case was not forced");
    ensure!(before == 512 && written == 512, "before the pass the slot read widths {before} and {written}, expected the old view's 512");
    ensure!(seen.textures == 0, "the pass made {} host textures on a full card", seen.textures);
    ensure!(!made && after == 512, "after the pass: made from the new record {made}, width {after} (expected it held back on the old view)");
    // Uncapped (a copy made from fewer levels for want of room is guarded
    // otherwise, `crate::vram::take_grow`); the copy shown is the
    // texture's after the pass and after the next one, which makes no host
    // texture.
    ensure!(!seen.capped, "the copy was capped: run it where the card's own budget leaves 1024 texels a side");
    ensure!(seen.copy_kept == [true, true], "the copy shown was not kept: after the pass, after the next {:?}", seen.copy_kept);
    ensure!(seen.textures_next == 0, "the next pass made {} host textures on a full card", seen.textures_next);
    ensure!(seen.width_next == 512, "the next pass read width {} (expected it still held back, 512)", seen.width_next);
    Ok(())
}

/// A committed render-target chain (a texture object the title made, read
/// through a shader view) whose slot the title points at another level
/// range: made at the title's write (`mirror(.., false)`: a texture object
/// with its host copy is no view that waits), so the texture pass's branch
/// for such objects, which marks their slots done, never finds it on the
/// old view.
#[test]
#[ignore = "requires an isolated hardware process and SM 6.6"]
fn same_view_of_a_committed_render_target_chain_is_made_at_the_write() -> Result<()> {
    let gpu = crate::host::host().context("D3D12 host unavailable")?;
    let (root, pso) = direct_pipeline(gpu, TEXTURE_SOURCE_AT)?;
    let guest_owner = guest_heap()?;
    let guest_heap = super::super::heap(guest_owner.0);
    let host = guest_heap.host().context("guest heap host copy")?;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: 512,
        Height: 512,
        DepthOrArraySize: 1,
        MipLevels: 3,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        ..Default::default()
    };
    let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, CreationNodeMask: 1, VisibleNodeMask: 1, ..Default::default() };
    let iid = ID3D12Resource::IID;
    let iid = guid(iid.data1, iid.data2, iid.data3, iid.data4);
    let mut object = std::ptr::null();
    let hr = crate::resource::create_committed(
        std::ptr::null(),
        (&raw const props).cast(),
        0,
        (&raw const desc).cast(),
        D3D12_RESOURCE_STATE_COMMON.0 as u32,
        std::ptr::null(),
        &iid,
        &mut object,
    );
    ensure!(hr == 0 && !object.is_null(), "create a committed render-target chain: {hr:#x}");
    crate::resource::host_copy(object).context("its host copy")?;
    let record = |handle: u64, first: u32, count: u32| {
        let words = [
            DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32,
            D3D12_SRV_DIMENSION_TEXTURE2D.0 as u32,
            D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            0,
            first,
            count,
            0,
            0,
            0,
            0,
        ];
        crate::descriptor::create_srv(std::ptr::null(), object, &words, handle);
    };
    let width = || -> Result<u32> {
        let read = Read::new_at(gpu, host, &root, &pso, 0, 0, 0)?;
        gpu.execute(&[&read.list]);
        Ok(read.words()?[0])
    };
    let handle = guest_heap.handle(0).context("guest handle 0")?;
    record(handle, 0, 3);
    host.mirror(0, handle, true).context("make the slot from the whole chain")?;
    let before = width()?;
    record(handle, 1, 2);
    host.guest_record_written(0);
    host.mirror(0, handle, false).context("the title's write")?;
    let (made_at_write, written) = (host.texture_slot_made_from(0, handle), width()?);
    crate::frame::test_advance();
    let pass = gpu.new_list()?;
    crate::draw::test_heap_textures(&pass, guest_heap, host);
    pass.close();
    gpu.execute(&[&pass]);
    host.texture_slots_flip();
    let (made, after) = (host.texture_slot_made_from(0, handle), width()?);
    eprintln!(
        "committed render-target chain, levels (0, 3) then (1, 2): width before {before}, after the title's write {written} (made from it {made_at_write}), after the pass {after} (made {made})"
    );
    ensure!(before == 512, "the whole chain read width {before}");
    ensure!(made_at_write && written == 256, "the title's write did not make the slot: made {made_at_write}, width {written}");
    ensure!(made && after == 256, "after the pass: made {made}, width {after}");
    drop(guest_owner);
    Ok(())
}

/// A committed 2D RGBA8 texture object of `side` texels a side and
/// `levels` levels, made as the title makes one (`flags`: the host's
/// render-target flag, or none for one the title fills).
fn committed_texture(side: u64, levels: u16, flags: D3D12_RESOURCE_FLAGS) -> Result<This> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: side,
        Height: side as u32,
        DepthOrArraySize: 1,
        MipLevels: levels,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: flags,
        ..Default::default()
    };
    let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, CreationNodeMask: 1, VisibleNodeMask: 1, ..Default::default() };
    let iid = ID3D12Resource::IID;
    let iid = guid(iid.data1, iid.data2, iid.data3, iid.data4);
    let mut object = std::ptr::null();
    let hr = crate::resource::create_committed(
        std::ptr::null(),
        (&raw const props).cast(),
        0,
        (&raw const desc).cast(),
        D3D12_RESOURCE_STATE_COMMON.0 as u32,
        std::ptr::null(),
        &iid,
        &mut object,
    );
    ensure!(hr == 0 && !object.is_null(), "create a committed texture: {hr:#x}");
    Ok(object)
}

/// The title's write of slot `index` of `heap` with a view of `count`
/// levels of texture object `object` from level `first` (as the title
/// writes a record, and the layer is told of it: `mirror(.., false)`).
fn write_object_view(
    heap: &crate::descriptor::Heap,
    host: &crate::descriptor::host::HostHeap,
    index: u32,
    object: This,
    (first, count): (u32, u32),
) -> Result<u64> {
    let handle = heap.handle(index).context("guest handle")?;
    let words = [
        DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32,
        D3D12_SRV_DIMENSION_TEXTURE2D.0 as u32,
        D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        0,
        first,
        count,
        0,
        0,
        0,
        0,
    ];
    crate::descriptor::create_srv(std::ptr::null(), object, &words, handle);
    host.guest_record_written(index);
    let _ = host.mirror(index, handle, false);
    Ok(handle)
}

/// `VICTORY_TEXTURE_HOST_WRITTEN_UNQUEUED`: a slot the title writes with a
/// view of a committed render target is queued for the texture pass with
/// the switch off, and the pass then marks it done; with it on it is not
/// queued at all. A slot with a view of a texture object the title fills
/// is queued either way. The render target's slot reads the same texture
/// before and after the pass in both (it is made at the write).
#[test]
#[ignore = "requires an isolated hardware process and SM 6.6"]
fn host_written_object_slot_is_queued_as_switched() -> Result<()> {
    use std::sync::atomic::Ordering::Relaxed;
    let gpu = crate::host::host().context("D3D12 host unavailable")?;
    let (root, pso) = direct_pipeline(gpu, TEXTURE_SOURCE_AT)?;
    let guest_owner = guest_heap()?;
    let guest_heap = super::super::heap(guest_owner.0);
    let host = guest_heap.host().context("guest heap host copy")?;
    let target = committed_texture(512, 3, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET)?;
    crate::resource::host_copy(target).context("the render target's host copy")?;
    let filled = committed_texture(256, 1, D3D12_RESOURCE_FLAG_NONE)?;
    ensure!(!crate::resource::title_fills(target) && crate::resource::title_fills(filled), "the two textures' kinds");
    let on = crate::descriptor::host::host_written_unqueued();
    let width = || -> Result<u32> {
        let read = Read::new_at(gpu, host, &root, &pso, 0, 0, 0)?;
        gpu.execute(&[&read.list]);
        Ok(read.words()?[0])
    };
    let not_queued = crate::descriptor::host::HOST_WRITTEN_UNQUEUED.load(Relaxed);
    write_object_view(guest_heap, host, 0, target, (0, 3))?;
    write_object_view(guest_heap, host, 1, filled, (0, 1))?;
    let not_queued = crate::descriptor::host::HOST_WRITTEN_UNQUEUED.load(Relaxed) - not_queued;
    let queued = [host.texture_slot_since(0).is_some(), host.texture_slot_since(1).is_some()];
    let before = width()?;
    let looks = crate::draw::LOOK_ENDS.each_ref().map(|n| n.load(Relaxed));
    crate::frame::test_advance();
    let pass = gpu.new_list()?;
    crate::draw::test_heap_textures(&pass, guest_heap, host);
    pass.close();
    gpu.execute(&[&pass]);
    host.texture_slots_flip();
    let looks: [u64; 4] = std::array::from_fn(|i| crate::draw::LOOK_ENDS[i].load(Relaxed) - looks[i]);
    let (queued_after, after) = (host.texture_slot_since(0).is_some(), width()?);
    eprintln!(
        "VICTORY_TEXTURE_HOST_WRITTEN_UNQUEUED={}: queued after the writes (target, filled) {queued:?}, writes not queued {not_queued}; the pass's looks {} (host-written object {}), target queued after it {queued_after}; width before {before}, after {after}",
        u8::from(on),
        looks[0],
        looks[1],
    );
    ensure!(queued[0] == !on, "the render target's slot queued {}, switch {}", queued[0], u8::from(on));
    ensure!(not_queued == u64::from(on), "writes not queued {not_queued}, switch {}", u8::from(on));
    ensure!(queued[1], "the title-filled texture's slot was not queued");
    ensure!(looks[1] == u64::from(!on), "the pass marked {} host-written objects done, switch {}", looks[1], u8::from(on));
    ensure!(!queued_after, "the render target's slot is still queued after the pass");
    ensure!(before == 512 && after == 512, "the render target's slot read width {before} before the pass and {after} after (expected 512)");
    drop(guest_owner);
    Ok(())
}

/// The cost of the texture pass at a stand's mix (c3A 21:02:48-53: some
/// 800 slots due a pass, all but some 60 of them ending with nothing to
/// bring up to date): 800 slots written with a view of a committed render
/// target and 64 with a view of a texture the title fills, written anew
/// and given to the real pass (`draw::State::heap_textures`) `REPS` times.
/// Prints the median of the writes and of the pass, for
/// `VICTORY_TEXTURE_HOST_WRITTEN_UNQUEUED` off and on (one process each).
#[test]
#[ignore = "requires an isolated hardware process and SM 6.6; a cost test"]
fn host_written_unqueued_cost_at_a_stand_mix() -> Result<()> {
    use std::sync::atomic::Ordering::Relaxed;
    use std::time::Instant;
    const TARGETS: u32 = 800;
    const REPS: usize = 40;
    // (`P2_COST_FILLED=<n>`: another count of title-filled slots, 0 for
    // the pass's cost without them.)
    let filled_count: u32 = std::env::var("P2_COST_FILLED").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(64);
    let gpu = crate::host::host().context("D3D12 host unavailable")?;
    let guest_owner = guest_heap_of(TARGETS + filled_count)?;
    let guest_heap = super::super::heap(guest_owner.0);
    let host = guest_heap.host().context("guest heap host copy")?;
    let target = committed_texture(512, 3, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET)?;
    crate::resource::host_copy(target).context("the render target's host copy")?;
    let filled = committed_texture(256, 2, D3D12_RESOURCE_FLAG_NONE)?;
    let on = crate::descriptor::host::host_written_unqueued();
    // (Each round writes other level ranges than the round before: a write
    // of the record a slot is made from already is no change.)
    let (mut writes, mut passes, mut looks) = (Vec::new(), Vec::new(), Vec::new());
    for rep in 0..=REPS {
        let started = Instant::now();
        for index in 0..TARGETS {
            write_object_view(guest_heap, host, index, target, if rep % 2 == 0 { (0, 3) } else { (1, 2) })?;
        }
        for index in TARGETS..TARGETS + filled_count {
            write_object_view(guest_heap, host, index, filled, if rep % 2 == 0 { (0, 2) } else { (1, 1) })?;
        }
        let wrote = started.elapsed();
        crate::frame::test_advance();
        let before = crate::draw::LOOK_ENDS[0].load(Relaxed);
        let pass = gpu.new_list()?;
        let started = Instant::now();
        crate::draw::test_heap_textures(&pass, guest_heap, host);
        let passed = started.elapsed();
        pass.close();
        gpu.execute(&[&pass]);
        host.texture_slots_flip();
        // (The first round makes and uploads the filled texture's copy.)
        if rep > 0 {
            writes.push(wrote.as_secs_f64() * 1e3);
            passes.push(passed.as_secs_f64() * 1e3);
            looks.push(crate::draw::LOOK_ENDS[0].load(Relaxed) - before);
        }
    }
    let median = |v: &mut Vec<f64>| {
        v.sort_by(f64::total_cmp);
        (v[v.len() / 2], v[v.len() - 1])
    };
    let ((write, write_max), (pass, pass_max)) = (median(&mut writes), median(&mut passes));
    looks.sort_unstable();
    eprintln!(
        "VICTORY_TEXTURE_HOST_WRITTEN_UNQUEUED={}: {TARGETS} render-target slots and {filled_count} title-filled ones, {REPS} rounds: writes {write:.3} ms median ({write_max:.3} most), the pass {pass:.3} ms median ({pass_max:.3} most), its looks {} median",
        u8::from(on),
        looks[looks.len() / 2],
    );
    let expected = if on { u64::from(filled_count) } else { u64::from(TARGETS + filled_count) };
    ensure!(looks[looks.len() / 2] == expected, "the pass looked at {} slots, expected {expected}", looks[looks.len() / 2]);
    drop(guest_owner);
    Ok(())
}

#[path = "title_slot_gpu_tests.rs"]
mod title_slot_gpu_tests;

/// How a page of a partly mapped texture arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Arrival {
    /// A view of a section, its data written there before, mapped over a
    /// placeholder, as streamed pages are (`title_memory_remapped`).
    Mapped,
    /// Committed in a reservation and then written (`title_memory_allocated`
    /// and `title_memory_committed`, as the title's commits are told).
    Committed,
}

/// Which pass brings the texture up to date.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pass {
    /// The texture pass for slots picked by index (`draw` `heap_textures`).
    Picker,
    /// A list's upload of a texture read through a table
    /// (`texture::upload_from`, refreshed at submission).
    Table,
}

const NOTICE_PAGE: usize = 64 << 10;
const NOTICE_PAGES: usize = 3;
/// Frames a page is given to show after it arrives.
const MOST: u32 = 300;

/// Three 64 KiB pages of title memory, none there at first.
struct PartlyBacked {
    arrival: Arrival,
    section: windows_sys::Win32::Foundation::HANDLE,
    base: usize,
    there: [bool; NOTICE_PAGES],
}

impl PartlyBacked {
    fn new(arrival: Arrival) -> Result<Self> {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS,
            VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let size = NOTICE_PAGES * NOTICE_PAGE;
        let mut this = Self {
            arrival,
            section: std::ptr::null_mut(),
            base: 0,
            there: [false; NOTICE_PAGES],
        };
        match arrival {
            Arrival::Mapped => {
                // SAFETY: plain creation of a section of our own.
                this.section = unsafe {
                    CreateFileMappingW(
                        INVALID_HANDLE_VALUE,
                        std::ptr::null(),
                        PAGE_READWRITE,
                        0,
                        size as u32,
                        std::ptr::null(),
                    )
                };
                ensure!(!this.section.is_null(), "create a section");
                crate::title_memory_section(this.section as usize, size as u64, true);
                // SAFETY: a placeholder reservation of our own.
                this.base = unsafe {
                    VirtualAlloc2(
                        GetCurrentProcess(),
                        std::ptr::null(),
                        size,
                        MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                        PAGE_NOACCESS,
                        std::ptr::null_mut(),
                        0,
                    )
                } as usize;
                ensure!(this.base != 0, "reserve a placeholder");
                // One placeholder a page.
                for index in 0..NOTICE_PAGES - 1 {
                    // SAFETY: splits our own placeholder.
                    let split = unsafe {
                        VirtualFree(
                            (this.base + index * NOTICE_PAGE) as *mut _,
                            NOTICE_PAGE,
                            MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
                        )
                    };
                    ensure!(split != 0, "split the placeholder");
                }
            }
            Arrival::Committed => {
                // SAFETY: a reservation of our own.
                this.base =
                    unsafe { VirtualAlloc(std::ptr::null(), size, MEM_RESERVE, PAGE_READWRITE) }
                        as usize;
                ensure!(this.base != 0, "reserve pages");
            }
        }
        Ok(this)
    }

    /// Page `index` arrives, holding `pixel`.
    fn arrive(&mut self, index: usize, pixel: [u8; 4]) -> Result<()> {
        use windows_sys::Win32::System::Memory::{
            FILE_MAP_WRITE, MEM_REPLACE_PLACEHOLDER, MapViewOfFile, MapViewOfFile3, UnmapViewOfFile,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let at = self.base + index * NOTICE_PAGE;
        let fill = |to: usize| {
            // SAFETY: `to` is a writable page of ours.
            unsafe {
                std::slice::from_raw_parts_mut(to as *mut [u8; 4], NOTICE_PAGE / 4).fill(pixel);
            }
        };
        match self.arrival {
            Arrival::Mapped => {
                let offset = (index * NOTICE_PAGE) as u64;
                // The data first, through a view of its own: the page comes
                // with it, as a streamed page does.
                // SAFETY: our own section.
                let staging = unsafe {
                    MapViewOfFile(self.section, FILE_MAP_WRITE, 0, offset as u32, NOTICE_PAGE)
                };
                ensure!(!staging.Value.is_null(), "map a staging view");
                fill(staging.Value as usize);
                // SAFETY: the view mapped above.
                unsafe { UnmapViewOfFile(staging) };
                let _changing = crate::title_memory_remapping_at(at, NOTICE_PAGE);
                // SAFETY: our own section into our own placeholder.
                let view = unsafe {
                    MapViewOfFile3(
                        self.section,
                        GetCurrentProcess(),
                        at as *const _,
                        offset,
                        NOTICE_PAGE,
                        MEM_REPLACE_PLACEHOLDER,
                        PAGE_READWRITE,
                        std::ptr::null_mut(),
                        0,
                    )
                };
                ensure!(view.Value as usize == at, "map a page at its placeholder");
                crate::title_memory_remapped(at, NOTICE_PAGE);
                crate::title_memory_view(at, NOTICE_PAGE, self.section as usize, offset);
            }
            Arrival::Committed => {
                // SAFETY: inside our own reservation.
                let made = unsafe {
                    VirtualAlloc(at as *const _, NOTICE_PAGE, MEM_COMMIT, PAGE_READWRITE)
                };
                ensure!(made as usize == at, "commit a page");
                crate::title_memory_allocated(at, NOTICE_PAGE);
                crate::title_memory_committed(at, NOTICE_PAGE);
                fill(at);
            }
        }
        self.there[index] = true;
        Ok(())
    }
}

impl Drop for PartlyBacked {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::{
            MEM_PRESERVE_PLACEHOLDER, MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        if self.base == 0 {
            return;
        }
        match self.arrival {
            Arrival::Mapped => {
                for index in 0..NOTICE_PAGES {
                    let at = self.base + index * NOTICE_PAGE;
                    if self.there[index] {
                        let _changing = crate::title_memory_remapping_at(at, NOTICE_PAGE);
                        crate::title_memory_unmapping(at, NOTICE_PAGE);
                        // SAFETY: our own mapped view.
                        let _ = unsafe {
                            UnmapViewOfFile2(
                                GetCurrentProcess(),
                                MEMORY_MAPPED_VIEW_ADDRESS {
                                    Value: at as *mut _,
                                },
                                MEM_PRESERVE_PLACEHOLDER,
                            )
                        };
                    }
                    // SAFETY: our own placeholder.
                    unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
                }
                crate::title_memory_section_gone(self.section as usize);
                // SAFETY: our own section handle.
                unsafe { CloseHandle(self.section) };
            }
            Arrival::Committed => {
                // SAFETY: our own reservation.
                unsafe { VirtualFree(self.base as *mut _, 0, MEM_RELEASE) };
            }
        }
    }
}

/// Frames from a page's arrival until a texture still mapped in part shows
/// it. A 256x192 texture of three pages: page 0 is there from the start,
/// page 1 arrives after `WAIT` frames (past the first frames, in which a
/// new texture is read at every check), page 2 never; the pixel at (0, 64)
/// lies in page 1.
fn frames_until_shown(pass: Pass, arrival: Arrival) -> Result<Option<u32>> {
    const WAIT: u32 = 72;
    ensure!(
        !crate::texture::ahead::on(),
        "run with VICTORY_UPLOAD_AHEAD unset or 0"
    );
    ensure!(
        std::env::var_os("VICTORY_HEAP_TEXTURES").is_none_or(|v| v != "0"),
        "run with VICTORY_HEAP_TEXTURES unset or 1"
    );
    let gpu = crate::host::host().context("D3D12 host unavailable")?;
    let resource = [
        D3D12_RESOURCE_DIMENSION_TEXTURE2D.0 as u32,
        0,
        0,
        0,
        256,
        0,
        192,
        1 << 16 | 1,
        DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32,
        1,
        0,
        D3D12_TEXTURE_LAYOUT_ROW_MAJOR.0 as u32,
        0,
        0,
    ];
    ensure!(
        crate::resource::placed_bytes(&resource) == Some((NOTICE_PAGES * NOTICE_PAGE) as u64),
        "a 192 KiB linear texture"
    );
    let red = [0xff, 0x00, 0x00, 0xff];
    let green = [0x00, 0xff, 0x00, 0xff];
    let mut backing = PartlyBacked::new(arrival)?;
    backing.arrive(0, red)?;
    let record_at = |handle: u64| {
        let mut d = [0u32; 16];
        d[..6].copy_from_slice(&[
            resource[8],
            D3D12_SRV_DIMENSION_TEXTURE2D.0 as u32,
            D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            0,
            0,
            1,
        ]);
        (d[10], d[11]) = (backing.base as u32, (backing.base >> 32) as u32);
        crate::descriptor::create_placed_srv(std::ptr::null(), &resource, &d, handle);
    };
    let shown_at = |frames: &mut dyn FnMut() -> Result<bool>| -> Result<Option<u32>> {
        for frame in 1..=MOST {
            if frames()? {
                return Ok(Some(frame));
            }
        }
        Ok(None)
    };
    let found = match pass {
        Pass::Picker => {
            struct GuestHeap(This);
            impl Drop for GuestHeap {
                fn drop(&mut self) {
                    slot::<extern "system" fn(This) -> u32>(self.0, 0x10)(self.0);
                }
            }
            #[repr(C)]
            struct Extended(crate::descriptor::HeapDesc, super::super::Placement);
            let extended = Extended(
                crate::descriptor::HeapDesc {
                    kind: 0,
                    count: 4,
                    flags: 1,
                    nodes: 0,
                },
                super::super::Placement {
                    address: 0,
                    size: 0,
                },
            );
            let mut guest = std::ptr::null();
            let hr = crate::descriptor::create_heap(
                std::ptr::null(),
                &extended.0,
                &crate::descriptor::HEAP_IIDS[0],
                &mut guest,
            );
            ensure!(hr == 0 && !guest.is_null(), "create a guest heap: {hr:#x}");
            let owner = GuestHeap(guest);
            let heap = super::super::heap(owner.0);
            let host = heap.host().context("the guest heap's host heap")?;
            let (root, pso) = direct_pipeline(gpu, TEXTURE_SOURCE_AT)?;
            let handle = heap.handle(0).context("handle 0")?;
            record_at(handle);
            host.mirror(0, handle, false).context("queue slot 0")?;
            let pass_once = || -> Result<[u32; 6]> {
                crate::frame::test_advance();
                let list = gpu.new_list()?;
                crate::draw::test_heap_textures(&list, heap, host);
                list.close();
                gpu.execute(&[&list]);
                host.texture_slots_flip();
                let read = Read::new_at(gpu, host, &root, &pso, 0, 0, 64)?;
                gpu.execute(&[&read.list]);
                read.words()
            };
            let one = 1.0_f32.to_bits();
            let green_words = [256, 192, 0, one, 0, one];
            for _ in 0..WAIT {
                ensure!(pass_once()? != green_words, "shown before the page arrived");
            }
            backing.arrive(1, green)?;
            let found = shown_at(&mut || Ok(pass_once()? == green_words))?;
            drop(owner);
            found
        }
        Pass::Table => {
            // A title's table names it through a descriptor of a heap of its,
            // whose mirror widens the placed textures' span; here that is done
            // as the mirror does it (`BackingTicket::capture`).
            let _ = super::BackingTicket::capture(
                backing.base as u64,
                (backing.base + NOTICE_PAGES * NOTICE_PAGE) as u64,
            );
            let texture = crate::resource::texture_at(backing.base as u64, &resource)
                .context("the placed texture")?;
            let copy = crate::resource::host_copy(texture).context("its host copy")?;
            let pitch = 256 * 4;
            let back = gpu
                .read_back_buffer(u64::from(pitch) * 192)
                .context("read-back")?;
            let pass_once = || -> Result<[u8; 4]> {
                crate::frame::test_advance();
                let list = gpu.new_list()?;
                crate::texture::upload_from(&list, texture, 0);
                list.close();
                gpu.execute(&[&list]);
                let read = gpu.new_list()?;
                read.keep(&back);
                read.keep(&copy.texture);
                // (The upload left it a copy's destination.)
                const COPY_SOURCE: u32 = 0x800;
                crate::list::ensure_state(&read, texture, COPY_SOURCE);
                let to = D3D12_TEXTURE_COPY_LOCATION {
                    // SAFETY: a borrowed pointer the location never releases.
                    pResource: unsafe { std::mem::transmute_copy(&back) },
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                                Width: 256,
                                Height: 192,
                                Depth: 1,
                                RowPitch: pitch,
                            },
                        },
                    },
                };
                let from = D3D12_TEXTURE_COPY_LOCATION {
                    // SAFETY: as above.
                    pResource: unsafe { std::mem::transmute_copy(&copy.texture) },
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: 0,
                    },
                };
                // SAFETY: an open list keeping both resources.
                unsafe { read.list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
                read.close();
                gpu.execute(&[&read]);
                let mut pixel = [0u8; 4];
                // SAFETY: waited for; the read-back holds the whole texture.
                unsafe {
                    let mut data = std::ptr::null_mut();
                    back.Map(0, None, Some(&mut data))?;
                    let row = data.cast::<u8>().add(64 * pitch as usize);
                    std::ptr::copy_nonoverlapping(row, pixel.as_mut_ptr(), 4);
                    back.Unmap(0, None);
                }
                Ok(pixel)
            };
            for _ in 0..WAIT {
                ensure!(pass_once()? != green, "shown before the page arrived");
            }
            backing.arrive(1, green)?;
            shown_at(&mut || Ok(pass_once()? == green))?
        }
    };
    let on = crate::descriptor::host::partial_notice();
    let shown = match found {
        Some(frames) => format!("{frames} frames"),
        None => format!("not within {MOST} frames"),
    };
    eprintln!(
        "PARTIAL_NOTICE {pass:?} {arrival:?} VICTORY_PARTIAL_NOTICE {}: page shown {shown} after it arrived, the texture still mapped in part ({WAIT} frames with one page of three before)",
        if on { "on" } else { "0" }
    );
    Ok(found)
}

/// With the notice a page shows the frame after it arrives; the old
/// behaviour is only measured.
fn check_notice(pass: Pass, arrival: Arrival) -> Result<()> {
    let frames = frames_until_shown(pass, arrival)?;
    if crate::descriptor::host::partial_notice() {
        ensure!(
            frames.is_some_and(|f| f <= 2),
            "{pass:?} {arrival:?}: shown {frames:?} frames after the page arrived"
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires an isolated hardware process, SM 6.6 and VICTORY_UPLOAD_AHEAD unset"]
fn partial_notice_picker_mapped() -> Result<()> {
    check_notice(Pass::Picker, Arrival::Mapped)
}

#[test]
#[ignore = "requires an isolated hardware process, SM 6.6 and VICTORY_UPLOAD_AHEAD unset"]
fn partial_notice_picker_committed() -> Result<()> {
    check_notice(Pass::Picker, Arrival::Committed)
}

#[test]
#[ignore = "requires an isolated hardware process and VICTORY_UPLOAD_AHEAD unset"]
fn partial_notice_table_mapped() -> Result<()> {
    check_notice(Pass::Table, Arrival::Mapped)
}

#[test]
#[ignore = "requires an isolated hardware process and VICTORY_UPLOAD_AHEAD unset"]
fn partial_notice_table_committed() -> Result<()> {
    check_notice(Pass::Table, Arrival::Committed)
}

/// A flood of reservations and commits inside the placed textures' span,
/// none over memory a texture waits on, while a heap's texture pass does not
/// tick: none reaches the remap journal, so the pass that ticks after it
/// does not fall behind the history kept and recheck every placed slot. The
/// same number of ranges pushed as 62311fd's `allocated` pushed every one of
/// them (each in the span) does make it fall behind: measured beside.
#[test]
#[ignore = "requires an isolated hardware process, SM 6.6 and VICTORY_UPLOAD_AHEAD unset"]
fn partial_notice_flood_of_reserves_and_commits() -> Result<()> {
    use std::sync::atomic::Ordering::Relaxed;
    use std::time::Instant;
    const FLOOD: usize = 40_000;
    const REGION: usize = 64 << 20;
    ensure!(
        !crate::texture::ahead::on(),
        "run with VICTORY_UPLOAD_AHEAD unset or 0"
    );
    let gpu = crate::host::host().context("D3D12 host unavailable")?;
    struct GuestHeap(This);
    impl Drop for GuestHeap {
        fn drop(&mut self) {
            slot::<extern "system" fn(This) -> u32>(self.0, 0x10)(self.0);
        }
    }
    #[repr(C)]
    struct Extended(crate::descriptor::HeapDesc, super::super::Placement);
    let extended = Extended(
        crate::descriptor::HeapDesc {
            kind: 0,
            count: 4,
            flags: 1,
            nodes: 0,
        },
        super::super::Placement {
            address: 0,
            size: 0,
        },
    );
    let mut guest = std::ptr::null();
    let hr = crate::descriptor::create_heap(
        std::ptr::null(),
        &extended.0,
        &crate::descriptor::HEAP_IIDS[0],
        &mut guest,
    );
    ensure!(hr == 0 && !guest.is_null(), "create a guest heap: {hr:#x}");
    let owner = GuestHeap(guest);
    let heap = super::super::heap(owner.0);
    let host = heap.host().context("the guest heap's host heap")?;
    // One placed texture, its first page there: it waits on the rest.
    let resource = [
        D3D12_RESOURCE_DIMENSION_TEXTURE2D.0 as u32,
        0,
        0,
        0,
        256,
        0,
        192,
        1 << 16 | 1,
        DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32,
        1,
        0,
        D3D12_TEXTURE_LAYOUT_ROW_MAJOR.0 as u32,
        0,
        0,
    ];
    let mut backing = PartlyBacked::new(Arrival::Committed)?;
    backing.arrive(0, [0xff, 0, 0, 0xff])?;
    let handle = heap.handle(0).context("handle 0")?;
    let mut d = [0u32; 16];
    d[..6].copy_from_slice(&[
        resource[8],
        D3D12_SRV_DIMENSION_TEXTURE2D.0 as u32,
        D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        0,
        0,
        1,
    ]);
    (d[10], d[11]) = (backing.base as u32, (backing.base >> 32) as u32);
    crate::descriptor::create_placed_srv(std::ptr::null(), &resource, &d, handle);
    host.mirror(0, handle, false).context("queue slot 0")?;
    let tick = || -> Result<()> {
        crate::frame::test_advance();
        let list = gpu.new_list()?;
        crate::draw::test_heap_textures(&list, heap, host);
        list.close();
        gpu.execute(&[&list]);
        Ok(())
    };
    tick()?;
    // Memory of the title's elsewhere in the span: reserved, never waited on.
    // SAFETY: a reservation of our own.
    let region =
        unsafe { VirtualAlloc(std::ptr::null(), REGION, MEM_RESERVE, PAGE_READWRITE) } as usize;
    ensure!(region != 0, "reserve the flood's region");
    struct Region(usize);
    impl Drop for Region {
        fn drop(&mut self) {
            // SAFETY: our own reservation.
            unsafe { VirtualFree(self.0 as *mut _, 0, MEM_RELEASE) };
        }
    }
    let _region = Region(region);
    let lo = backing.base.min(region) as u64;
    let hi = (backing.base + NOTICE_PAGES * NOTICE_PAGE).max(region + REGION) as u64;
    let _ = super::BackingTicket::capture(lo, hi);
    let at = |i: usize| region + (i % (REGION / NOTICE_PAGE)) * NOTICE_PAGE;
    let full = || super::REMAP_FULL.each_ref().map(|n| n.load(Relaxed));
    let noted = || [super::STALE[1].load(Relaxed), super::STALE[2].load(Relaxed)];
    let commits = || super::COMMITS_UNDER.each_ref().map(|n| n.load(Relaxed));

    // As the title's memory calls tell them now: half reservations, half
    // commits.
    let (full0, noted0, commits0) = (full(), noted(), commits());
    let started = Instant::now();
    for i in 0..FLOOD {
        crate::title_memory_allocated(at(i), NOTICE_PAGE);
        if i % 2 == 1 {
            crate::title_memory_committed(at(i), NOTICE_PAGE);
        }
    }
    let told = started.elapsed();
    tick()?;
    let (full1, noted1, commits1) = (full(), noted(), commits());
    let new_full = full1[0] - full0[0];
    let new_ranges = noted1[0] - noted0[0];
    let not_noted = commits1[2] - commits0[2];

    // What 62311fd did with the same calls: every one in the span pushed.
    let started = Instant::now();
    for i in 0..FLOOD {
        super::remapped(at(i), NOTICE_PAGE);
    }
    let pushed = started.elapsed();
    let behind = crate::descriptor::host::remap_generation();
    let started = Instant::now();
    let (touched, _) =
        crate::descriptor::host::remapped_since(behind - FLOOD as u64, lo, lo + NOTICE_PAGE as u64);
    let looked = started.elapsed();
    tick()?;
    let (full2, noted2) = (full(), noted());
    let old_full = full2[0] - full1[0];
    let old_slots = full2[1] - full1[1];
    let evicted = noted2[1] - noted1[1];

    let on = crate::descriptor::host::partial_notice();
    eprintln!(
        "PARTIAL_NOTICE flood VICTORY_PARTIAL_NOTICE {}: {FLOOD} reservations and commits told in {:.2} ms \
         ({:.0} ns each): {new_ranges} ranges noted, {not_noted} commits in the span not noted, {new_full} full rechecks; \
         the same pushed as 62311fd did: {:.2} ms ({:.0} ns each), {evicted} evicted, {old_full} full rechecks \
         ({old_slots} slots made due); a reader {FLOOD} behind asked in {:.1} us (touched {touched})",
        if on { "on" } else { "0" },
        told.as_secs_f64() * 1e3,
        told.as_nanos() as f64 / FLOOD as f64,
        pushed.as_secs_f64() * 1e3,
        pushed.as_nanos() as f64 / FLOOD as f64,
        looked.as_secs_f64() * 1e6,
    );
    ensure!(
        new_full == 0,
        "reservations and commits nobody waits on made {new_full} full rechecks"
    );
    ensure!(
        new_ranges == 0,
        "{new_ranges} of them reached the remap journal"
    );
    ensure!(
        old_full >= 1,
        "the old pushes did not make the pass fall behind: the test shows nothing"
    );
    drop(backing);
    drop(owner);
    Ok(())
}
