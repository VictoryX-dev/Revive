use super::{DONE, Ordering, host, relay_exact, settle_for_fence, stage, submissions, transition};
use crate::descriptor::host::HostHeap;
use crate::object::{This, slot};
use anyhow::{Context, Result, ensure};
use std::{
    mem::ManuallyDrop,
    ptr::null_mut,
    sync::{Arc, mpsc},
    time::Duration,
};
use windows::{Win32::Graphics::Direct3D12::*, core::s};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
};

const MEM_WRITE_WATCH: u32 = 0x20_0000;
const TITLE_SIZE: usize = 64 * 1024;
const DESTINATION: usize = 4096;
const CBV_SIZE: usize = 256;
const READBACK_SIZE: usize = 2 * size_of::<u32>();

struct TitleBuffer(*mut u8);

impl TitleBuffer {
    fn new() -> Result<Self> {
        // SAFETY: fresh fixture-owned memory with write watch for the shadow relay.
        let data = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                TITLE_SIZE,
                MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
                PAGE_READWRITE,
            )
            .cast::<u8>()
        };
        ensure!(!data.is_null(), "allocate synthetic title buffer");
        crate::shadow::register(data as usize, data as u64, TITLE_SIZE as u64);
        Ok(Self(data))
    }
}

impl Drop for TitleBuffer {
    fn drop(&mut self) {
        crate::shadow::unregister(self.0 as usize, self.0 as u64);
        // SAFETY: all submissions using the allocation have landed.
        unsafe { VirtualFree(self.0.cast(), 0, MEM_RELEASE) };
    }
}

struct Recording {
    list: This,
    allocator: This,
}

impl Drop for Recording {
    fn drop(&mut self) {
        let release = |this: This| slot::<extern "system" fn(This) -> u32>(this, 0x10)(this);
        release(self.list);
        release(self.allocator);
    }
}

#[test]
#[ignore = "requires isolated hardware with relay and card steps both at stage 2"]
fn detached_replay_restores_a_card_step_constant_descriptor() -> Result<()> {
    ensure!(
        relay_exact() && stage() == 2,
        "enable VICTORY_RELAY=2 and VICTORY_CARD_STEPS=2"
    );
    let gpu = host().context("host D3D12 device unavailable")?;
    let title = TitleBuffer::new()?;
    let address = title.0 as u64;
    let shadow = crate::shadow::find(address, TITLE_SIZE as u64).context("mirror title buffer")?;
    let heap = Arc::new(HostHeap::new(false, 1).context("allocate constant descriptor heap")?);
    let (writer_input, writer_bytes) = gpu
        .upload_buffer(CBV_SIZE as u64)
        .context("allocate producer upload")?;
    let output = gpu
        .uav_buffer(READBACK_SIZE as u64)
        .context("allocate GPU result")?;
    let result = gpu
        .read_back_buffer(READBACK_SIZE as u64)
        .context("allocate GPU readback")?;
    let produced = [0x1302_0405_u32, 0x0918_2736];
    let replayed = [0xabcd_ef21_u32, 0x7654_3908];
    let canary = [0x1122_3344_u32, 0x5566_7788];
    // SAFETY: the upload is mapped for writes. The shader reads the first two words.
    unsafe {
        writer_bytes.write_bytes(0, CBV_SIZE);
        writer_bytes.cast::<[u32; 2]>().write_unaligned(produced);
    }

    let producer = gpu.new_list()?;
    shadow.refresh(&producer, address, CBV_SIZE as u64);
    shadow.gpu_writes(&producer, address, CBV_SIZE as u64);
    producer.keep(&writer_input);
    // SAFETY: the source and mirrored destination cover the full CBV.
    unsafe {
        producer
            .list
            .CopyBufferRegion(&shadow.buffer, 0, &writer_input, 0, CBV_SIZE as u64);
        producer.list.ResourceBarrier(&[transition(
            &shadow.buffer,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COMMON,
        )]);
    }
    producer.close();

    let code = crate::own::compile(
        r#"
cbuffer Data : register(b0) { uint2 words; };
RWByteAddressBuffer output_data : register(u0);
[RootSignature("DescriptorTable(CBV(b0, flags=DESCRIPTORS_VOLATILE)), UAV(u0)")]
[numthreads(1, 1, 1)]
void main() { output_data.Store2(0, words); }
"#,
        s!("main"),
        s!("cs_5_1"),
    )?;
    // SAFETY: the bytecode remains live through pipeline creation.
    let root: ID3D12RootSignature = unsafe { gpu.device.CreateRootSignature(0, &code) }?;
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
    let pso = pso?;
    let (list, allocator) = crate::list::test_list();
    let recording = Recording { list, allocator };
    let mut recorded = false;
    crate::list::with_state(recording.list, |list, state| {
        let Some(index) = state.reserve_descriptors(&heap, 1) else {
            return;
        };
        let Some((constants, original, constant_bytes)) = list.scratch_held(CBV_SIZE as u64) else {
            return;
        };
        // SAFETY: the private descriptor, range and D3D12 objects are held by this recording.
        unsafe {
            let destination = title.0.add(DESTINATION);
            constant_bytes.cast::<[u32; 2]>().write_unaligned(canary);
            list.defer_copy(destination, title.0, CBV_SIZE);
            list.defer_constants(
                constant_bytes,
                destination,
                CBV_SIZE,
                (&heap, index),
                (&constants, original),
            );
            heap.constant_at(index, &constants, original, CBV_SIZE as u32);
            list.bind_pipeline("card-step CBV replay", &pso, &root);
            list.keep(&output);
            list.keep(&result);
            let l = &list.list;
            l.ResourceBarrier(&[transition(
                &output,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
            l.SetDescriptorHeaps(&[Some(heap.heap.clone())]);
            l.SetComputeRootSignature(&root);
            l.SetPipelineState(&pso);
            l.SetComputeRootDescriptorTable(0, heap.gpu_handle(index));
            l.SetComputeRootUnorderedAccessView(1, output.GetGPUVirtualAddress());
            l.Dispatch(1, 1, 1);
            l.ResourceBarrier(&[transition(
                &output,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            l.CopyBufferRegion(&result, 0, &output, 0, READBACK_SIZE as u64);
            l.ResourceBarrier(&[transition(
                &output,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
        }
        list.close();
        recorded = true;
    });
    ensure!(
        recorded,
        "record the replayable list with its private constant descriptor"
    );

    let counts = || {
        (
            DONE[0].load(Ordering::Relaxed),
            DONE[1].load(Ordering::Relaxed),
        )
    };
    let execute = || {
        let (lists, order) = crate::list::detach(&[recording.list]);
        gpu.execute_late(lists, order);
    };
    let read = || -> Result<[u32; 2]> {
        let mut data = null_mut();
        // SAFETY: the preceding submission has landed and the readback has two words.
        unsafe {
            result.Map(
                0,
                Some(&D3D12_RANGE {
                    Begin: 0,
                    End: READBACK_SIZE,
                }),
                Some(&mut data),
            )?;
            let words = data.cast::<[u32; 2]>().read_unaligned();
            result.Unmap(0, Some(&D3D12_RANGE::default()));
            Ok(words)
        }
    };

    // Keep the producer in flight until the card prelude and its consumer are submitted.
    // The watchdog always releases this private gate if the consumer instead waits on CPU.
    let gate: ID3D12Fence = unsafe { gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)? };
    unsafe { gpu.queue().Wait(&gate, 1) }?;
    let (release, requested) = mpsc::channel();
    let watchdog_gate = gate.clone();
    let watchdog = std::thread::spawn(move || {
        let requested = requested.recv_timeout(Duration::from_secs(3)).is_ok();
        unsafe { watchdog_gate.Signal(1) }.map(|_| requested)
    });
    let (fills, copies) = counts();
    let producer_id = gpu.execute_own(&producer);
    execute();
    let (started, landed) = submissions();
    let gate_closed = unsafe { gate.GetCompletedValue() } == 0;
    let released = release.send(()).is_ok();
    let on_request = watchdog
        .join()
        .map_err(|_| anyhow::anyhow!("card-step gate watchdog panicked"));
    settle_for_fence();
    ensure!(
        released
            && on_request??
            && gate_closed
            && started == producer_id + 1
            && landed < producer_id,
        "producer and consumer were not both in flight behind the private gate"
    );
    ensure!(
        counts() == (fills + 1, copies + 1),
        "the stage-2 prelude did not take both the buffer copy and CBV fill"
    );
    assert_eq!(read()?, produced);

    // With no pending GPU writer the identical recording uses an ordinary CPU fill.
    // The descriptor must return to the original upload instead of reading the prelude again.
    unsafe { title.0.cast::<[u32; 2]>().write_unaligned(replayed) };
    execute();
    settle_for_fence();
    ensure!(submissions().0 == started + 1, "lost the replay submission");
    ensure!(
        counts() == (fills + 1, copies + 1),
        "the replay again used a card prelude"
    );
    assert_eq!(read()?, replayed);
    assert_eq!(gpu.log_messages(), None);
    eprintln!(
        "card steps 2, relay 2: one gated GPU copy and one CBV retarget read {produced:08x?}; replay restored the original private CBV and read {replayed:08x?}"
    );
    Ok(())
}
