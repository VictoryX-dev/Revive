//! Replay a synthetic descriptor-table read through the attached queue path.

use super::execute;
use crate::descriptor::host::{DYNAMIC, HostHeap};
use crate::host::{Host, HostList, host, transition};
use crate::object::{HRESULT, S_OK, This, slot};
use anyhow::{Context, Result, ensure};
use std::{
    mem::ManuallyDrop,
    ptr::null,
    sync::{Arc, mpsc},
    time::Duration,
};
use windows::{
    Win32::Graphics::{Direct3D12::*, Dxgi::Common::DXGI_FORMAT_R32_TYPELESS},
    core::s,
};

const WORD: u64 = size_of::<u32>() as u64;
const OLD: u32 = 0x1357_2468;
const NEW: u32 = 0x89ab_cdef;

struct TestList {
    guest: This,
    allocator: This,
    result: ID3D12Resource,
    phase: *mut u32,
    descriptor: u32,
}

enum Table<'a> {
    Private(&'a ID3D12Resource),
    Shared(u32),
}

impl Drop for TestList {
    fn drop(&mut self) {
        let release = |this: This| slot::<extern "system" fn(This) -> u32>(this, 0x10)(this);
        release(self.guest);
        release(self.allocator);
    }
}

impl TestList {
    fn record(
        gpu: &Host,
        heap: &Arc<HostHeap>,
        root: &ID3D12RootSignature,
        pso: &ID3D12PipelineState,
        source: &ID3D12Resource,
    ) -> Result<Self> {
        Self::record_inner(gpu, heap, root, pso, Table::Private(source), |_, _| {})
    }

    fn record_inner(
        gpu: &Host,
        heap: &Arc<HostHeap>,
        root: &ID3D12RootSignature,
        pso: &ID3D12PipelineState,
        table: Table<'_>,
        prepare: impl FnOnce(&HostList, *mut u32),
    ) -> Result<Self> {
        let (phase, phase_ptr) = input(gpu, 1)?;
        let output = gpu.uav_buffer(2 * WORD).context("allocate output")?;
        let result = gpu
            .read_back_buffer(2 * WORD)
            .context("allocate readback")?;
        let (guest, allocator) = crate::list::test_list();
        let mut recorded = Self {
            guest,
            allocator,
            result,
            phase: phase_ptr,
            descriptor: 0,
        };
        let mut descriptor = None;
        crate::list::with_state(guest, |list, state| {
            let index = match table {
                Table::Private(source) => {
                    let Some(index) = state.reserve_descriptors(heap, 1) else {
                        return;
                    };
                    heap.raw_at(index, source, 0, WORD);
                    index
                }
                Table::Shared(index) => {
                    list.record_title_heap(heap);
                    index
                }
            };
            descriptor = Some(index);
            list.bind_pipeline("descriptor replay", pso, root);
            list.keep(&phase);
            list.keep(&output);
            list.keep(&recorded.result);
            prepare(list, phase_ptr);
            // Both calls to ExecuteCommandLists start with this output in
            // COMMON. Each keeps its inputs and descriptor table alive.
            unsafe {
                let l = &list.list;
                l.ResourceBarrier(&[transition(
                    &output,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
                l.SetDescriptorHeaps(&[Some(heap.heap.clone())]);
                l.SetComputeRootSignature(root);
                l.SetPipelineState(pso);
                l.SetComputeRootDescriptorTable(0, heap.gpu_handle(index));
                l.SetComputeRootShaderResourceView(1, phase.GetGPUVirtualAddress());
                l.SetComputeRootUnorderedAccessView(2, output.GetGPUVirtualAddress());
                l.Dispatch(1, 1, 1);
                l.ResourceBarrier(&[transition(
                    &output,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                l.CopyBufferRegion(&recorded.result, 0, &output, 0, 2 * WORD);
                l.ResourceBarrier(&[transition(
                    &output,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_COMMON,
                )]);
            }
            list.close();
        });
        recorded.descriptor = descriptor.context("bind a recorded table slot")?;
        Ok(recorded)
    }

    fn words(&self) -> Result<[u32; 2]> {
        let mut data = std::ptr::null_mut();
        // SAFETY: the caller has waited for this recording's execution.
        unsafe {
            self.result
                .Map(0, Some(&D3D12_RANGE { Begin: 0, End: 8 }), Some(&mut data))?;
            let words = data.cast::<[u32; 2]>().read_unaligned();
            self.result.Unmap(0, Some(&D3D12_RANGE::default()));
            Ok(words)
        }
    }

    fn reset(&self) -> Result<()> {
        let reset = slot::<extern "system" fn(This, This, This) -> HRESULT>(self.guest, 0x50);
        ensure!(
            reset(self.guest, self.allocator, null()) == S_OK,
            "reset recording"
        );
        Ok(())
    }
}

struct TestQueue(This);

impl TestQueue {
    fn new() -> Result<Self> {
        let mut queue = null();
        let desc = super::QueueDesc {
            kind: 0,
            priority: 0,
            flags: 0,
            nodes: 1,
        };
        ensure!(super::create(null(), &desc, &super::QUEUE_IIDS[0], &mut queue) == S_OK && !queue.is_null());
        Ok(Self(queue))
    }
}

impl Drop for TestQueue {
    fn drop(&mut self) {
        super::release(self.0);
    }
}

fn input(gpu: &Host, value: u32) -> Result<(ID3D12Resource, *mut u32)> {
    let (buffer, bytes) = gpu.upload_buffer(WORD).context("allocate upload input")?;
    let data = bytes.cast::<u32>();
    // SAFETY: this is a fresh writable mapping of a one-word buffer.
    unsafe { data.write_unaligned(value) };
    Ok((buffer, data))
}

#[repr(align(64))]
struct GuestWords([u32; 32]);

struct PlacedSource(Box<GuestWords>);

impl PlacedSource {
    fn new(gpu: &Host, word: u32) -> Result<Self> {
        let source = Self(Box::new(GuestWords([word; 32])));
        let address = source.address();
        let bytes = size_of::<GuestWords>() as u64;
        crate::shadow::register(address as usize, address, bytes);
        let copy = crate::shadow::find_any(address, bytes).context("resolve placed buffer backing")?;
        let upload = gpu.new_list()?;
        copy.refresh(&upload, address, bytes);
        upload.close();
        gpu.execute(&[&upload]);
        Ok(source)
    }

    fn address(&self) -> u64 {
        self.0.0.as_ptr() as u64
    }

    fn record(&self, handle: u64) {
        let mut resource = [0; 14];
        resource[0] = 1; // buffer dimension
        resource[4] = size_of::<GuestWords>() as u32;
        let mut srv = [0; 16];
        srv[0] = DXGI_FORMAT_R32_TYPELESS.0 as u32;
        srv[1] = D3D12_SRV_DIMENSION_BUFFER.0 as u32;
        srv[2] = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
        // Raw SRV union at byte 16: first element 0, one word, no stride.
        srv[6] = 1;
        srv[8] = D3D12_BUFFER_SRV_FLAG_RAW.0 as u32;
        let address = self.address();
        (srv[10], srv[11]) = (address as u32, (address >> 32) as u32);
        crate::descriptor::create_placed_srv(null(), &resource, &srv, handle);
    }
}

impl Drop for PlacedSource {
    fn drop(&mut self) {
        crate::shadow::unregister(self.address() as usize, self.address());
    }
}

fn pipeline(gpu: &Host) -> Result<(ID3D12RootSignature, ID3D12PipelineState)> {
    let code = crate::own::compile(
        r#"
ByteAddressBuffer data : register(t0);
ByteAddressBuffer phase : register(t1);
RWByteAddressBuffer output_data : register(u0);

[RootSignature("DescriptorTable(SRV(t0)), SRV(t1), UAV(u0)")]
[numthreads(1, 1, 1)]
void main() { output_data.Store2(0, uint2(data.Load(0), phase.Load(0))); }
"#,
        s!("main"),
        s!("cs_5_1"),
    )?;
    // SAFETY: the compiled shader carries its root signature. The descriptor
    // points at bytecode which remains live throughout pipeline creation.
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
    Ok((root, pso?))
}

#[test]
#[ignore = "requires an isolated hardware process and VICTORY_DYNAMIC_SLOTS=262144"]
fn attached_replay_retains_descriptor_table_until_reset() -> Result<()> {
    check_capacity()?;
    let gpu = host().context("host D3D12 device unavailable")?;
    let heap = Arc::new(HostHeap::new(false, 1).context("allocate replay view heap")?);
    let (root, pso) = pipeline(gpu)?;
    let (old, _) = input(gpu, OLD)?;
    let (new, _) = input(gpu, NEW)?;
    heap.raw_at(0, &old, 0, WORD);
    let first = TestList::record(gpu, &heap, &root, &pso, &old)?;
    let first_slot = first.descriptor;
    drop(old);
    let owner = Arc::downgrade(&heap);
    drop(heap);

    execute(null(), 1, &first.guest);
    assert_eq!(first.words()?, [OLD, 1]);
    let heap = owner
        .upgrade()
        .context("recording released its heap wrapper after submit")?;
    // A competing allocation fills all other slots. With completion-based
    // reclamation the old slot is returned here. Stop before any overwrite.
    let rest = heap
        .dynamic(DYNAMIC - 1)
        .context("reserve remaining slots")?;
    ensure!(
        heap.dynamic(1).is_none(),
        "completion freed a replayable table"
    );
    heap.release(rest, 1);
    heap.raw_at(0, &new, 0, WORD);
    let second = TestList::record(gpu, &heap, &root, &pso, &new)?;
    ensure!(
        second.descriptor != first_slot,
        "competing list reused a live slot"
    );
    // SAFETY: the first synchronous execution is complete, and this phase
    // word belongs to the recording's own upload buffer.
    unsafe { first.phase.write_unaligned(2) };
    execute(null(), 2, [first.guest, second.guest].as_ptr());
    assert_eq!(first.words()?, [OLD, 2]);
    assert_eq!(second.words()?, [NEW, 1]);
    first.reset()?;
    let recycled = heap.dynamic(1).context("reset left replay slot reserved")?;
    assert_eq!(recycled, first_slot);
    let second_slot = second.descriptor;
    drop(second);
    let after_release = heap
        .dynamic(1)
        .context("released list left slot reserved")?;
    assert_eq!(after_release, second_slot);
    heap.release(recycled, 1);
    heap.release(after_release, 1);
    heap.release(rest + 1, DYNAMIC - 2);
    eprintln!(
        "attached replay read the original table twice; competing table read its replacement; reset recycled slot {recycled}"
    );
    Ok(())
}

fn check_capacity() -> Result<()> {
    ensure!(
        std::env::var("VICTORY_DYNAMIC_SLOTS")
            .ok()
            .and_then(|v| v.parse().ok())
            == Some(DYNAMIC),
        "set VICTORY_DYNAMIC_SLOTS={DYNAMIC} to bound the capacity probe"
    );
    Ok(())
}

#[test]
#[ignore = "requires an isolated hardware process and runtime late submit"]
fn detached_submissions_keep_independent_tables_while_pending() -> Result<()> {
    check_capacity()?;
    ensure!(
        crate::host::late() && !crate::host::relay(),
        "enable late submission with relay off"
    );
    let gpu = host().context("host D3D12 device unavailable")?;
    let heap = Arc::new(HostHeap::new(false, 1).context("allocate replay view heap")?);
    let (root, pso) = pipeline(gpu)?;
    let (old, _) = input(gpu, OLD)?;
    let (new, _) = input(gpu, NEW)?;
    let first = TestList::record(gpu, &heap, &root, &pso, &old)?;
    let second = TestList::record(gpu, &heap, &root, &pso, &new)?;
    ensure!(second.descriptor == first.descriptor + 1);
    let rest = heap
        .dynamic(DYNAMIC - 2)
        .context("reserve remaining slots")?;
    let (first_list, first_order) = crate::list::detach(&[first.guest]);
    let (second_list, second_order) = crate::list::detach(&[second.guest]);

    // SAFETY: this test is alone on the main queue. A watchdog opens its
    // private fence even if late submission unexpectedly blocks.
    let gate: ID3D12Fence = unsafe { gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)? };
    let (signal, requested) = mpsc::channel();
    let watchdog_gate = gate.clone();
    let watchdog = std::thread::spawn(move || {
        let requested = requested.recv_timeout(Duration::from_secs(2)).is_ok();
        unsafe { watchdog_gate.Signal(1) }.map(|_| requested)
    });
    unsafe { gpu.queue().Wait(&gate, 1) }?;
    let (before, _) = crate::host::submissions();
    gpu.execute_late(first_list, first_order);
    gpu.execute_late(second_list, second_order);
    let (started, finished) = crate::host::submissions();
    let gated = unsafe { gate.GetCompletedValue() } == 0;
    // Reset both guest objects while the physical submissions remain
    // gated. The flights are now the only owners of the original tables.
    let reset = first.reset().and_then(|()| second.reset());
    let held = heap.dynamic(1).is_none();
    let sent = signal.send(()).is_ok();
    let released = watchdog
        .join()
        .map_err(|_| anyhow::anyhow!("descriptor gate watchdog panicked"));
    crate::host::settle_for_fence();
    reset?;
    ensure!(
        sent && released?? && gated && started == before + 2 && finished < before + 1,
        "could not demonstrate two pending runtime submissions"
    );
    ensure!(held, "a queued submission lost its descriptor slot");
    assert_eq!(first.words()?, [OLD, 1]);
    assert_eq!(second.words()?, [NEW, 1]);
    let slots = heap.dynamic(2).context("landed slots did not retire")?;
    assert_eq!(slots, first.descriptor);
    heap.release(slots, 2);
    heap.release(rest, DYNAMIC - 2);
    eprintln!(
        "two gated runtime submissions read distinct tables and returned both slots on landing"
    );
    Ok(())
}

#[test]
#[ignore = "requires an isolated hardware process and runtime late submit"]
fn detached_guest_recording_replays_before_reset() -> Result<()> {
    use std::sync::atomic::Ordering::Acquire;
    use std::time::Instant;
    check_capacity()?;
    ensure!(
        crate::host::late() && super::cuts() && !super::behind::on(),
        "enable late submission with cut waits and asynchronous preparation off"
    );
    let gpu = host().context("host D3D12 device unavailable")?;
    let heap = Arc::new(HostHeap::new(false, 1).context("allocate replay view heap")?);
    let (root, pso) = pipeline(gpu)?;
    let (old, _) = input(gpu, OLD)?;
    let (new, _) = input(gpu, NEW)?;
    let first = TestList::record_inner(gpu, &heap, &root, &pso, Table::Private(&old), |list, phase_ptr| {
        use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
        let phase_at = phase_ptr as usize;
        let phase = AtomicU32::new(0);
        list.defer_host(move || {
            let value = phase.fetch_add(1, Relaxed) + 1;
            // SAFETY: this recording retains the mapped upload. A replay
            // waits for its previous read before refilling.
            unsafe { (phase_at as *mut u32).write_unaligned(value) };
        });
    })?;
    let other = TestList::record(gpu, &heap, &root, &pso, &new)?;
    let rest = heap
        .dynamic(DYNAMIC - 2)
        .context("reserve remaining slots")?;

    let queue = TestQueue::new()?;

    // SAFETY: this fixture is alone on the main queue. A watchdog opens
    // its owned gate even if the replay takes an unexpected path.
    let gate: ID3D12Fence = unsafe { gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)? };
    let watchdog_gate = gate.clone();
    let waiting = crate::host::WAITING_FOR_REPLAY.load(Acquire);
    let (before, _) = crate::host::submissions();
    let watchdog = std::thread::spawn(move || {
        let start = Instant::now();
        while crate::host::WAITING_FOR_REPLAY.load(Acquire) == waiting
            && start.elapsed() < Duration::from_secs(2)
        {
            std::thread::sleep(Duration::from_millis(1));
        }
        let saw_replay = crate::host::WAITING_FOR_REPLAY.load(Acquire) > waiting;
        let (started, landed) = crate::host::submissions();
        let first_only = started == before + 1 && landed < started;
        unsafe { watchdog_gate.Signal(1) }.map(|_| saw_replay && first_only)
    });
    unsafe { gpu.queue().Wait(&gate, 1) }?;
    execute(queue.0, 1, &first.guest);
    let (started, finished) = crate::host::submissions();
    let first_pending = started == before + 1 && finished < started;
    let start = Instant::now();
    execute(queue.0, 3, [first.guest, other.guest, first.guest].as_ptr());
    let replay_elapsed = start.elapsed();
    let released = watchdog
        .join()
        .map_err(|_| anyhow::anyhow!("replay gate watchdog panicked"));
    crate::host::settle_for_fence();
    ensure!(
        first_pending && released??,
        "no targeted wait for the pending previous replay"
    );
    ensure!(
        crate::host::submissions().0 == before + 3,
        "lost a repeated execution"
    );
    assert_eq!(first.words()?, [OLD, 3]);
    assert_eq!(other.words()?, [NEW, 1]);
    ensure!(
        heap.dynamic(1).is_none(),
        "completion retired a still-replayable table"
    );
    first.reset()?;
    let recycled = heap.dynamic(1).context("reset left replay slot reserved")?;
    assert_eq!(recycled, first.descriptor);
    let second_slot = other.descriptor;
    drop(other);
    let released_slot = heap
        .dynamic(1)
        .context("guest release left a table reserved")?;
    assert_eq!(released_slot, second_slot);
    heap.release(recycled, 1);
    heap.release(released_slot, 1);
    heap.release(rest, DYNAMIC - 2);
    eprintln!(
        "detached replay read the original table in phase 3, preserved a competing table, and recycled on reset/release (repeat submit {} us including its test gate and preparation)",
        replay_elapsed.as_micros()
    );
    Ok(())
}

#[test]
#[ignore = "requires an isolated hardware process and asynchronous descriptor queue claims"]
fn guest_execute_claim_preserves_shared_slot_across_replay() -> Result<()> {
    use std::{
        sync::atomic::{AtomicU32, Ordering::Relaxed},
        thread,
        time::Instant,
    };

    ensure!(
        crate::host::shared_descriptor_readers()
            && std::env::var_os("VICTORY_DESCRIPTOR_QUEUE_CLAIM").is_some_and(|v| v == "1")
            && super::behind::on()
            && !crate::list::thin::on(),
        "enable shared readers and queue claims with VICTORY_ASYNC_SUBMIT=1, VICTORY_LATE_WAIT=3 and thin lists off"
    );
    let gpu = host().context("host D3D12 device unavailable")?;
    let heap = Arc::new(HostHeap::new(false, 1).context("allocate shared replay view heap")?);
    let (root, pso) = pipeline(gpu)?;
    let old = PlacedSource::new(gpu, OLD)?;
    let new = PlacedSource::new(gpu, NEW)?;
    let queue = TestQueue::new()?;
    let mut guest_record = Box::new([0u32; 4]);
    let handle = guest_record.as_mut_ptr() as u64;
    old.record(handle);
    heap.mirror(0, handle, true).context("mirror the initial placed SRV")?;

    let (at_preparation, preparing) = mpsc::channel();
    let (allow_issue, may_issue) = mpsc::channel();
    let (resumed, did_resume) = mpsc::channel();
    let first = TestList::record_inner(gpu, &heap, &root, &pso, Table::Shared(0), |list, phase_ptr| {
        let phase_at = phase_ptr as usize;
        let phase = AtomicU32::new(0);
        list.defer_host(move || {
            let value = phase.fetch_add(1, Relaxed) + 1;
            if value == 1 {
                let _ = at_preparation.send(thread::current().name() == Some("victory-submit"));
                let _ = resumed.send(may_issue.recv_timeout(Duration::from_secs(4)).is_ok());
            }
            // SAFETY: this recording owns the mapped upload and its replay
            // runs after the first phase has been read.
            unsafe { (phase_at as *mut u32).write_unaligned(value) };
        });
    })?;

    // Two independent gates separate the guest return, physical enqueue
    // and GPU completion. The watchdog always releases this private fence.
    let fence: ID3D12Fence = unsafe { gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)? };
    let watchdog_fence = fence.clone();
    let (finish_gpu, released) = mpsc::channel();
    let watchdog = thread::spawn(move || {
        let released = released.recv_timeout(Duration::from_secs(8)).is_ok();
        unsafe { watchdog_fence.Signal(1) }.map(|_| released)
    });

    let claims = super::behind::descriptor_claim_counts();
    let (before, _) = crate::host::submissions();
    let (queue_addr, list_addr) = (queue.0 as usize, first.guest as usize);
    let result = thread::scope(|scope| -> Result<()> {
        let (returned, did_return) = mpsc::channel();
        scope.spawn(move || {
            let guest = list_addr as This;
            execute(queue_addr as This, 1, &guest);
            let _ = returned.send(());
        });
        ensure!(preparing.recv_timeout(Duration::from_secs(2))?, "preparation did not use the behind worker");
        let guest_stayed_blocked = matches!(
            did_return.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        // The worker is at the deferred callback before physical enqueue.
        // SAFETY: the isolated test owns this fence and main queue ordering.
        unsafe { gpu.queue().Wait(&fence, 1) }?;
        allow_issue.send(())?;
        ensure!(did_resume.recv_timeout(Duration::from_secs(2))?, "preparation latch timed out");
        ensure!(guest_stayed_blocked, "guest Execute returned before physical issue");
        did_return.recv_timeout(Duration::from_secs(2)).context("guest Execute waited beyond issue")?;
        let (started, finished) = crate::host::submissions();
        ensure!(
            super::behind::descriptor_claim_counts() == [claims[0] + 1, claims[1]]
                && started == before + 1 && finished < started
                && unsafe { fence.GetCompletedValue() } == 0,
            "guest return did not acknowledge a claimed submission still pending on the GPU"
        );

        // This guest write is ordered after Execute returns. Production
        // mirroring must defer replacing the fixed shared slot until that
        // physical reader completes.
        new.record(handle);
        let base_waits = crate::host::vacate_counts()[1];
        let writer = scope.spawn(|| heap.mirror(0, handle, true).is_some());
        let started_wait = Instant::now();
        while !writer.is_finished() && crate::host::vacate_counts()[1] == base_waits
            && started_wait.elapsed() < Duration::from_secs(2)
        {
            thread::yield_now();
        }
        let waited_for_reader = !writer.is_finished()
            && crate::host::vacate_counts()[1] == base_waits + 1
            && unsafe { fence.GetCompletedValue() } == 0;
        finish_gpu.send(())?;
        let mirrored = writer.join().map_err(|_| anyhow::anyhow!("descriptor mirror panicked"))?;
        ensure!(waited_for_reader && mirrored, "replacement did not wait for the physical reader");
        Ok(())
    });
    // Always release the GPU gate before settling or releasing test backing.
    let _ = finish_gpu.send(());
    let opened = watchdog.join().map_err(|_| anyhow::anyhow!("queue watchdog panicked"))??;
    crate::host::settle_for_fence();
    result?;
    ensure!(opened, "physical queue gate timed out");
    assert_eq!(first.words()?, [OLD, 1], "issued reader must see the old shared SRV");

    execute(queue.0, 1, &first.guest);
    crate::host::settle_for_fence();
    assert_eq!(super::behind::descriptor_claim_counts(), [claims[0] + 2, claims[1]]);
    assert_eq!(first.words()?, [NEW, 2], "replay must see the replacement shared SRV");
    eprintln!("guest Execute acknowledged physical issue, a pending reader saw the old SRV, and replay saw its replacement");
    Ok(())
}

#[test]
#[ignore = "requires an isolated hardware process and asynchronous descriptor queue rounds"]
fn parked_guest_reader_sees_replacement_after_wait() -> Result<()> {
    ensure!(
        crate::host::shared_descriptor_readers()
            && std::env::var_os("VICTORY_DESCRIPTOR_QUEUE_CLAIM").is_some_and(|v| v == "1")
            && std::env::var_os("VICTORY_DESCRIPTOR_QUEUE_ROUNDS").is_some_and(|v| v == "1")
            && crate::port_journal::on()
            && super::behind::on()
            && !crate::list::thin::on(),
        "enable shared readers, queue claims, queue rounds and the journal with async submit and thin lists off"
    );
    let gpu = host().context("host D3D12 device unavailable")?;
    let heap = Arc::new(HostHeap::new(false, 1).context("allocate shared replay view heap")?);
    let (root, pso) = pipeline(gpu)?;
    let old = PlacedSource::new(gpu, OLD)?;
    let new = PlacedSource::new(gpu, NEW)?;
    let parked = TestQueue::new()?;
    let independent = TestQueue::new()?;
    let first = TestList::record_inner(gpu, &heap, &root, &pso, Table::Shared(0), |_, _| {})?;
    let later = TestList::record_inner(gpu, &heap, &root, &pso, Table::Shared(0), |_, _| {})?;
    let mut guest_record = Box::new([0u32; 4]);
    let handle = guest_record.as_mut_ptr() as u64;
    old.record(handle);
    heap.mirror(0, handle, true).context("mirror the initial placed SRV")?;

    struct GuestFence(This);
    impl Drop for GuestFence {
        fn drop(&mut self) {
            slot::<extern "system" fn(This) -> u32>(self.0, 0x10)(self.0);
        }
    }

    let mut fence = null();
    ensure!(crate::fence::create(null(), 0, 0, &crate::fence::FENCE_IIDS[0], &mut fence) == S_OK);
    let fence = GuestFence(fence);
    let fence_addr = fence.0 as usize;
    let (allow_release, release) = mpsc::channel();
    let watchdog = std::thread::spawn(move || {
        let released = release.recv_timeout(Duration::from_secs(8)).is_ok();
        crate::fence::set(fence_addr as This, 1);
        super::behind::wake();
        released
    });

    let claims = super::behind::descriptor_claim_counts();
    let (before, _) = crate::host::submissions();
    let result = (|| -> Result<()> {
        ensure!(super::wait(parked.0, fence.0, 1) == S_OK);
        execute(parked.0, 1, &later.guest);
        ensure!(crate::fence::completed(fence.0) == 0, "parked Execute blocked waiting for the fence");
        execute(independent.0, 1, &first.guest);
        super::behind::drain();
        crate::host::settle_for_fence();
        let (submitted, landed) = crate::host::submissions();
        ensure!(
            submitted == before + 1 && landed == submitted && crate::fence::completed(fence.0) == 0,
            "only the independent reader may run before the guest fence is met"
        );
        assert_eq!(super::behind::descriptor_claim_counts(), [claims[0], claims[1] + 2]);
        ensure!(first.words()? == [OLD, 1], "the independent reader did not see the original SRV");

        new.record(handle);
        heap.mirror(0, handle, true).context("mirror the replacement before meeting the guest wait")?;
        Ok(())
    })();
    // Always release the owned guest wait and settle before dropping its inputs.
    let _ = allow_release.send(());
    let signaled = watchdog.join().map_err(|_| anyhow::anyhow!("guest fence watchdog panicked"))?;
    super::behind::drain();
    crate::host::settle_for_fence();
    result?;
    ensure!(signaled, "the guest fence watchdog had to unblock submission");
    let (submitted, landed) = crate::host::submissions();
    ensure!(submitted == before + 2 && landed == submitted, "the parked reader was lost");
    assert_eq!(later.words()?, [NEW, 1], "the parked reader must see writes before the wait is met");
    eprintln!("independent busy-lane readback preserved OLD and the parked guest reader saw NEW after its wait");
    Ok(())
}
