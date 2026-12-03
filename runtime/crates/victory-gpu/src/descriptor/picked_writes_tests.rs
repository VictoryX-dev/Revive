//! What a shader writes through a buffer view it picks from the heap by
//! index (declared by nobody, `crate::picked`), and the refreshes that put
//! title memory's older bytes over it when the title writes beside it
//! (`VICTORY_UAV_KEEP`, `VICTORY_PICKED_WRITES`).
//!
//! A title buffer of 256 KiB in title memory, write-watched or a view of a
//! section (guarded); a guest heap with an unordered and a shader resource
//! view of all of it. A compute shader stores a pattern into its first 256
//! bytes through the unordered view picked by index, in a list whose heap
//! pass refreshed the buffer first; a read in the same list sees it (the
//! control). Then the title writes one dword: in another 4 KiB page of the
//! same 64 KiB block, in the same 4 KiB page, or a zero over the zero title
//! memory holds where the pattern begins (a reset of what the shader
//! changed, which a refresh of changed dwords alone cannot see). A second
//! list reads the 256 bytes through the shader resource view, after a
//! refresh of the read range as a draw's table read does it, or after the
//! next frame's heap pass.
//!
//! Generated resources only. One process per environment: the copy is in
//! the card's memory with `VICTORY_CARD_ALL=1`, else in the PC's.

use anyhow::{Context, Result, ensure};

use super::*;
use crate::host::{Host, HostList, transition};
use crate::object::{This, slot};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_WRITE, MEM_COMMIT, MEM_RESERVE, MapViewOfFile, PAGE_READWRITE,
    VirtualAlloc,
};

const LEN: usize = 256 << 10;
const DWORDS: usize = 64;
const MEM_WRITE_WATCH: u32 = 0x20_0000;
const UAV_SLOT: u32 = 0;
const SRV_SLOT: u32 = 1;
const SEED: u32 = 0xc0de_0000;

const WRITER: &str = r#"
cbuffer Args : register(b0) { uint index; uint seed; };

[RootSignature("RootFlags(CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED), RootConstants(num32BitConstants=2, b0)")]
[numthreads(64, 1, 1)]
void main(uint i : SV_DispatchThreadID) {
    RWByteAddressBuffer b = ResourceDescriptorHeap[index];
    b.Store(i * 4, seed + i);
}
"#;

const READER: &str = r#"
cbuffer Args : register(b0) { uint index; };
RWByteAddressBuffer output_data : register(u0);

[RootSignature("RootFlags(CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED), RootConstants(num32BitConstants=1, b0), UAV(u0)")]
[numthreads(64, 1, 1)]
void main(uint i : SV_DispatchThreadID) {
    ByteAddressBuffer b = ResourceDescriptorHeap[index];
    output_data.Store(i * 4, b.Load(i * 4));
}
"#;

/// What title memory the buffer lies in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Memory {
    /// A view of a section: guarded, 64 KiB blocks.
    Guarded,
    /// Write-watched: 4 KiB pages.
    Watched,
    /// Neither: every refresh takes all of it.
    Unwatched,
}

/// Title memory of `memory`'s kind. Never given back: copies of it stay in
/// the guards.
fn title_memory(len: usize, memory: Memory) -> Result<usize> {
    // SAFETY: plain allocations of our own.
    let at = unsafe {
        if memory == Memory::Guarded {
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                len as u32,
                std::ptr::null(),
            );
            ensure!(!section.is_null(), "create a section");
            let at = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, len).Value as usize;
            // As the runtime tells of it.
            crate::title_memory_section(section as usize, len as u64, true);
            crate::title_memory_remapped(at, len);
            crate::title_memory_view(at, len, section as usize, 0);
            at
        } else {
            let watch = if memory == Memory::Watched {
                MEM_WRITE_WATCH
            } else {
                0
            };
            VirtualAlloc(
                std::ptr::null(),
                len,
                MEM_RESERVE | MEM_COMMIT | watch,
                PAGE_READWRITE,
            ) as usize
        }
    };
    ensure!(at != 0, "allocate title memory");
    Ok(at)
}

/// Where the title writes after the shader did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Write {
    /// Another 4 KiB page of the 64 KiB block the pattern is in.
    OtherPage,
    /// The 4 KiB page the pattern is in, past the pattern.
    SamePage,
    /// A zero over the zero title memory holds where the pattern begins.
    Reset,
}

/// How the second list reads the pattern.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Read {
    /// After a refresh of the read range, as a draw's table read does it.
    Table,
    /// After the next frame's heap pass.
    Heap,
}

/// What the second list read: the pattern's dwords found, and whether the
/// first one was the title's reset.
struct Found {
    carded: bool,
    control: usize,
    kept: usize,
    reset_seen: bool,
}

struct GuestHeap(This);
impl Drop for GuestHeap {
    fn drop(&mut self) {
        slot::<extern "system" fn(This) -> u32>(self.0, 0x10)(self.0);
    }
}

fn guest_heap(count: u32) -> Result<GuestHeap> {
    #[repr(C)]
    struct Extended(crate::descriptor::HeapDesc, super::super::Placement);
    let extended = Extended(
        crate::descriptor::HeapDesc {
            kind: 0,
            count,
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
    Ok(GuestHeap(guest))
}

/// The title's description of a buffer of `len` bytes.
fn buffer_resource(len: usize) -> [u32; 14] {
    [1, 0, 0, 0, len as u32, 0, 1, 1 | 1 << 16, 0, 1, 0, 1, 0, 0]
}

/// A raw unordered view of `len` bytes at `at`.
fn uav_desc(at: usize, len: usize) -> [u32; 16] {
    let mut d = [0u32; 16];
    d[..10].copy_from_slice(&[39, 1, 0, 0, (len / 4) as u32, 0, 0, 0, 1, 0]);
    (d[10], d[11]) = (at as u32, (at >> 32) as u32);
    d
}

/// A raw shader resource view of `len` bytes at `at`.
fn srv_desc(at: usize, len: usize) -> [u32; 16] {
    let mut d = [0u32; 16];
    d[..10].copy_from_slice(&[39, 1, 5768, 0, 0, 0, (len / 4) as u32, 0, 1, 0]);
    (d[10], d[11]) = (at as u32, (at >> 32) as u32);
    d
}

/// Records the writer through the heap's unordered view at `slot`.
fn record_writer_at(
    list: &HostList,
    heap: &HostHeap,
    pipe: &(ID3D12RootSignature, ID3D12PipelineState),
    slot: u32,
    seed: u32,
) {
    let constants = [slot, seed];
    // SAFETY: an open list; the heap and pipeline outlive the submission.
    unsafe {
        list.list.SetDescriptorHeaps(&[Some(heap.heap.clone())]);
        list.list.SetComputeRootSignature(&pipe.0);
        list.list.SetPipelineState(&pipe.1);
        list.list
            .SetComputeRoot32BitConstants(0, 2, constants.as_ptr().cast(), 0);
        list.list.Dispatch(1, 1, 1);
    }
}

/// Records the writer through the heap's unordered view.
fn record_writer(
    list: &HostList,
    heap: &HostHeap,
    pipe: &(ID3D12RootSignature, ID3D12PipelineState),
) {
    let constants = [UAV_SLOT, SEED];
    // SAFETY: an open list; the heap and pipeline outlive the submission.
    unsafe {
        list.list.SetDescriptorHeaps(&[Some(heap.heap.clone())]);
        list.list.SetComputeRootSignature(&pipe.0);
        list.list.SetPipelineState(&pipe.1);
        list.list
            .SetComputeRoot32BitConstants(0, 2, constants.as_ptr().cast(), 0);
        list.list.Dispatch(1, 1, 1);
    }
}

/// Records the reader through the heap's shader resource view into
/// `output`, copied to `back`.
fn record_reader(
    list: &HostList,
    heap: &HostHeap,
    pipe: &(ID3D12RootSignature, ID3D12PipelineState),
    output: &ID3D12Resource,
    back: &ID3D12Resource,
) {
    list.keep(output);
    list.keep(back);
    let constants = [SRV_SLOT];
    // SAFETY: an open list; the heap, pipeline and buffers outlive it.
    unsafe {
        // What an earlier dispatch of the list wrote, first.
        list.list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            ..Default::default()
        }]);
        list.list.ResourceBarrier(&[transition(
            output,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )]);
        list.list.SetDescriptorHeaps(&[Some(heap.heap.clone())]);
        list.list.SetComputeRootSignature(&pipe.0);
        list.list.SetPipelineState(&pipe.1);
        list.list
            .SetComputeRoot32BitConstants(0, 1, constants.as_ptr().cast(), 0);
        list.list
            .SetComputeRootUnorderedAccessView(1, output.GetGPUVirtualAddress());
        list.list.Dispatch(1, 1, 1);
        list.list.ResourceBarrier(&[transition(
            output,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        list.list.CopyResource(back, output);
        list.list.ResourceBarrier(&[transition(
            output,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_COMMON,
        )]);
    }
}

fn read_back(back: &ID3D12Resource) -> Result<[u32; DWORDS]> {
    let mut out = [0u32; DWORDS];
    // SAFETY: the list that wrote it was waited for; it holds 256 bytes.
    unsafe {
        let mut data = std::ptr::null_mut();
        back.Map(0, None, Some(&mut data))?;
        std::ptr::copy_nonoverlapping(data.cast::<u32>(), out.as_mut_ptr(), DWORDS);
        back.Unmap(0, None);
    }
    Ok(out)
}

fn pattern_count(words: &[u32; DWORDS]) -> usize {
    words
        .iter()
        .enumerate()
        .filter(|&(i, &w)| w == SEED + i as u32)
        .count()
}

/// One case: fresh memory, buffer and heap.
fn case(
    gpu: &Host,
    writer: &(ID3D12RootSignature, ID3D12PipelineState),
    reader: &(ID3D12RootSignature, ID3D12PipelineState),
    memory: Memory,
    write: Write,
    read: Read,
    first_take: bool,
) -> Result<Found> {
    let start = title_memory(LEN, memory)?;
    // A buffer object of exactly these bytes.
    let key = start;
    crate::shadow::register(key, start as u64, LEN as u64);
    struct Registered(usize);
    impl Drop for Registered {
        fn drop(&mut self) {
            crate::shadow::unregister(self.0, self.0 as u64);
        }
    }
    let _registered = Registered(key);
    let owner = guest_heap(4)?;
    let heap = super::super::heap(owner.0);
    let host = heap.host().context("the guest heap's host heap")?;
    let resource = buffer_resource(LEN);
    let uav = heap.handle(UAV_SLOT).context("handle 0")?;
    let srv = heap.handle(SRV_SLOT).context("handle 1")?;
    crate::descriptor::create_placed_uav(std::ptr::null(), &resource, &uav_desc(start, LEN), uav);
    crate::descriptor::create_placed_srv(std::ptr::null(), &resource, &srv_desc(start, LEN), srv);
    let output = gpu.uav_buffer(256).context("output")?;
    let back = [
        gpu.read_back_buffer(256).context("read-back")?,
        gpu.read_back_buffer(256).context("read-back")?,
    ];

    // The first list: the heap pass, the writer, the control read. For a
    // first take the pass is recorded into a list never sent (the host slots
    // are made, the buffer is not taken): the second list's refresh is the
    // first to take the pages the shader wrote.
    crate::frame::test_advance();
    let first = gpu.new_list()?;
    if first_take {
        let unsent = gpu.new_list()?;
        crate::draw::test_heap_buffer_pass(&unsent, heap, host);
        unsent.close();
    } else {
        crate::draw::test_heap_buffer_pass(&first, heap, host);
    }
    let copy = crate::shadow::peek(start as u64, LEN as u64).context("the buffer's copy")?;
    first.keep(&copy.buffer);
    if crate::picked::on() {
        // What the title's own shader would make happen: the list runs a
        // shader that stores through a picked view, and the compare found
        // the copy written so.
        crate::picked::runs_in(&first);
        crate::picked::found(&copy, 0);
    }
    record_writer(&first, host, writer);
    record_reader(&first, host, reader, &output, &back[0]);
    first.close();
    gpu.execute(&[&first]);
    let control = pattern_count(&read_back(&back[0])?);

    // The title writes.
    let (at, value) = match write {
        Write::OtherPage => (start + (8 << 10), 0x1111_1111u32),
        Write::SamePage => (start + (2 << 10), 0x2222_2222),
        Write::Reset => (start, 0),
    };
    // SAFETY: inside our title memory.
    unsafe { (at as *mut u32).write_volatile(value) };

    // The second list: a refresh, then the read.
    if read == Read::Heap {
        crate::frame::test_advance();
    }
    let second = gpu.new_list()?;
    second.keep(&copy.buffer);
    match read {
        Read::Table => {
            let view = crate::descriptor::view(srv).context("the shader resource view")?;
            crate::draw::test_readable(&second, false, &view);
        }
        Read::Heap => crate::draw::test_heap_buffer_pass(&second, heap, host),
    }
    record_reader(&second, host, reader, &output, &back[1]);
    second.close();
    gpu.execute(&[&second]);
    let words = read_back(&back[1])?;
    drop(owner);
    Ok(Found {
        carded: copy.carded(),
        control,
        kept: pattern_count(&words),
        reset_seen: words[0] == 0,
    })
}

/// Every case, one process: which of them lose what the shader wrote. A
/// regression gate: in copies in the card's memory, with
/// `VICTORY_UAV_KEEP=1` or `VICTORY_PICKED_WRITES=2`, every write beside the
/// shader's must leave its dwords, and without both every one must take
/// them (the mechanism); a reset must be seen, but with `VICTORY_UAV_KEEP=1`
/// alone, where it is lost (the rule's blind spot, kept visible). Copies in
/// the PC's memory lose them in every mode.
#[test]
#[ignore = "requires an isolated hardware process and SM 6.6"]
fn picked_writes_against_the_titles_writes_beside_them() -> Result<()> {
    let gpu = crate::host::host().context("D3D12 host unavailable")?;
    let writer = super::direct_texture_tests::direct_pipeline(gpu, WRITER)?;
    let reader = super::direct_texture_tests::direct_pipeline(gpu, READER)?;
    let picked = std::env::var("VICTORY_PICKED_WRITES").unwrap_or_else(|_| "0".into());
    let keep = crate::shadow::uav_keep();
    let mut cases = Vec::new();
    for memory in [Memory::Guarded, Memory::Watched] {
        for write in [Write::OtherPage, Write::SamePage, Write::Reset] {
            for read in [Read::Table, Read::Heap] {
                cases.push((memory, write, read, false));
            }
        }
    }
    cases.push((Memory::Unwatched, Write::OtherPage, Read::Table, false));
    cases.push((Memory::Guarded, Write::OtherPage, Read::Table, true));
    cases.push((Memory::Watched, Write::OtherPage, Read::Table, true));
    let mut controls_ok = true;
    let mut unexpected = Vec::new();
    let mut lost = 0;
    for &(memory, write, read, first_take) in &cases {
        let f = case(gpu, &writer, &reader, memory, write, read, first_take)?;
        controls_ok &= f.control == DWORDS;
        let landed = f.carded && picked == "2";
        let kept_for_stores = f.carded && keep;
        let (verdict, ok) = match write {
            Write::Reset => {
                let want_seen = landed || !kept_for_stores;
                (
                    if f.reset_seen {
                        "reset seen"
                    } else {
                        "reset lost"
                    },
                    f.reset_seen == want_seen,
                )
            }
            _ => {
                let want_kept = landed || kept_for_stores;
                let verdict = match f.kept {
                    DWORDS => "kept",
                    0 => "overwritten",
                    _ => "partly overwritten",
                };
                if f.kept < DWORDS {
                    lost += 1;
                }
                (verdict, (f.kept == DWORDS) == want_kept)
            }
        };
        let line = format!(
            "copy {} memory {memory:?}{} write {write:?} read {read:?} VICTORY_PICKED_WRITES={picked} VICTORY_UAV_KEEP={}:              control {}/{DWORDS}; after the title's write {}/{DWORDS} of the shader's dwords kept: {verdict}{}",
            if f.carded {
                "on the card"
            } else {
                "in the PC's memory"
            },
            if first_take { " (first take)" } else { "" },
            u8::from(keep),
            f.control,
            f.kept,
            if ok { "" } else { " UNEXPECTED" },
        );
        eprintln!("PICKED_FIXTURE {line}");
        if !ok {
            unexpected.push(line);
        }
    }
    eprintln!(
        "PICKED_FIXTURE summary: {lost} of {} writes beside the shader's took its dwords; {} cases not as expected",
        cases.iter().filter(|c| c.1 != Write::Reset).count(),
        unexpected.len()
    );
    ensure!(
        controls_ok,
        "a control read did not see the shader's writes: the setup is wrong"
    );
    ensure!(unexpected.is_empty(), "not as expected: {unexpected:#?}");
    Ok(())
}

/// The cost at gameplay-like volumes: 2,000 buffers of 64 KiB in guarded
/// memory, each with an unordered and a shader resource view in one heap
/// (4,000 slots), and the title writing a dword into 320 of them a frame
/// (about 20 MB a frame of guarded blocks taken again). Per frame, over 24
/// frames after 4 to warm up: the heap pass (looking at unordered views and
/// not, alternately), the submission that refreshes and sends, the bytes
/// and ranges sent up, and the copies made to keep their stores. One process
/// each for `VICTORY_UAV_KEEP` unset and `1`, with `VICTORY_CARD_ALL=1`.
#[test]
#[ignore = "requires an isolated hardware process"]
fn picked_writes_cost_at_gameplay_volumes() -> Result<()> {
    use std::sync::atomic::Ordering::Relaxed;
    use std::time::Instant;
    const BUFFERS: usize = 2000;
    const SIZE: usize = 64 << 10;
    const WRITTEN: usize = 320;
    const WARM: usize = 4;
    const FRAMES: usize = 24;
    const SHADED: usize = 72;
    let gpu = crate::host::host().context("D3D12 host unavailable")?;
    let base = title_memory(BUFFERS * SIZE, Memory::Guarded)?;
    for i in 0..BUFFERS {
        let at = base + i * SIZE;
        crate::shadow::register(at, at as u64, SIZE as u64);
    }
    let owner = guest_heap(2 * BUFFERS as u32)?;
    let heap = super::super::heap(owner.0);
    let host = heap.host().context("the guest heap's host heap")?;
    let resource = buffer_resource(SIZE);
    for i in 0..BUFFERS {
        let at = base + i * SIZE;
        let uav = heap.handle(2 * i as u32).context("a handle")?;
        let srv = heap.handle(2 * i as u32 + 1).context("a handle")?;
        crate::descriptor::create_placed_uav(std::ptr::null(), &resource, &uav_desc(at, SIZE), uav);
        crate::descriptor::create_placed_srv(std::ptr::null(), &resource, &srv_desc(at, SIZE), srv);
    }
    let writer = super::direct_texture_tests::direct_pipeline(gpu, WRITER)?;
    let mut pass_ns = [Vec::new(), Vec::new()];
    let mut submit_ns = Vec::new();
    let mut read_ns = Vec::new();
    let (mut compared, mut fetched, mut card_waited) = (0u64, 0u64, 0u64);
    let (mut merged, mut merged_all, mut settled, mut settled_read) = (0u64, 0u64, 0u64, 0u64);
    let (mut sent, mut ranges) = (0u64, 0u64);
    let carded_before = crate::shadow::UAV_KEEP_PROMOTED
        .each_ref()
        .map(|n| n.load(Relaxed));
    for frame in 0..WARM + FRAMES {
        // The title's writes: 320 buffers in turn, one dword each.
        for k in 0..WRITTEN {
            let i = (frame * WRITTEN + k) % BUFFERS;
            // SAFETY: inside our title memory.
            unsafe {
                ((base + i * SIZE + 4 * (frame % 1024)) as *mut u32).write_volatile(frame as u32)
            };
        }
        let looked = frame % 2 == 0;
        crate::draw::TEST_UAV_LOOK_OFF.store(!looked, Relaxed);
        crate::frame::test_advance();
        let list = gpu.new_list()?;
        let started = Instant::now();
        crate::draw::test_heap_buffer_pass(&list, heap, host);
        let pass = started.elapsed().as_nanos() as u64;
        // The shader's writes through views picked by index: 72 copies in
        // turn, 256 bytes at the start of each (pieces of 64 KiB: some
        // 4.6 MB a frame to find changed, as picked.rs's capture notes).
        let shaded: Vec<usize> = (0..SHADED)
            .map(|k| (frame * SHADED + k) % BUFFERS)
            .collect();
        for &i in &shaded {
            record_writer_at(&list, host, &writer, 2 * i as u32, SEED + frame as u32);
        }
        if crate::picked::on() {
            // What the title's own shader and the compare would make
            // happen: the list runs a picking shader, every copy is found.
            crate::picked::runs_in(&list);
            if frame == 0 {
                for i in 0..BUFFERS {
                    let at = (base + i * SIZE) as u64;
                    if let Some(copy) = crate::shadow::peek(at, SIZE as u64) {
                        crate::picked::found(&copy, 0);
                    }
                }
            }
        }
        list.close();
        let _ = crate::shadow::card_stats();
        let _ = crate::land::test_stats();
        let _ = crate::host::test_settle_waits();
        let started = Instant::now();
        gpu.execute(&[&list]);
        let submit = started.elapsed().as_nanos() as u64;
        let card = crate::shadow::card_stats();
        // A later list reads what the shader wrote through tables: its
        // refreshes, after the first list's flight.
        let reader = gpu.new_list()?;
        for &i in &shaded {
            if let Some(view) = heap
                .handle(2 * i as u32 + 1)
                .and_then(crate::descriptor::view)
            {
                crate::draw::test_readable(&reader, false, &view);
            }
        }
        reader.close();
        let started = Instant::now();
        gpu.execute(&[&reader]);
        let read = started.elapsed().as_nanos() as u64;
        let card_read = crate::shadow::card_stats();
        let land = crate::land::test_stats();
        let (waits, why_read) = crate::host::test_settle_waits();
        if frame >= WARM {
            pass_ns[usize::from(looked)].push(pass);
            submit_ns.push(submit);
            read_ns.push(read);
            sent += card[0] + card_read[0];
            ranges += card[1] + card_read[1];
            compared += card[2] + card_read[2];
            fetched += card[4] + card_read[4];
            card_waited += card[6] + card_read[6];
            merged += land[crate::land::stat::CARD];
            merged_all += land[crate::land::stat::CARD_ALL];
            settled += waits.iter().sum::<u64>();
            settled_read += waits[why_read];
        }
    }
    // A first pass looks at every slot: fresh heaps of the same views, the
    // look off and on in turn.
    let mut whole_ns = [Vec::new(), Vec::new()];
    for rep in 0..6 {
        let looked = rep % 2 == 1;
        let fresh = guest_heap(2 * BUFFERS as u32)?;
        let fresh_heap = super::super::heap(fresh.0);
        let fresh_host = fresh_heap.host().context("a fresh heap's host heap")?;
        for i in 0..BUFFERS {
            let at = base + i * SIZE;
            let uav = fresh_heap.handle(2 * i as u32).context("a handle")?;
            let srv = fresh_heap.handle(2 * i as u32 + 1).context("a handle")?;
            crate::descriptor::create_placed_uav(
                std::ptr::null(),
                &resource,
                &uav_desc(at, SIZE),
                uav,
            );
            crate::descriptor::create_placed_srv(
                std::ptr::null(),
                &resource,
                &srv_desc(at, SIZE),
                srv,
            );
        }
        crate::draw::TEST_UAV_LOOK_OFF.store(!looked, Relaxed);
        let list = gpu.new_list()?;
        let started = Instant::now();
        crate::draw::test_heap_buffer_pass(&list, fresh_heap, fresh_host);
        whole_ns[usize::from(looked)].push(started.elapsed().as_nanos() as u64);
        list.close();
        gpu.execute(&[&list]);
        drop(fresh);
    }
    crate::draw::TEST_UAV_LOOK_OFF.store(false, Relaxed);
    let median = |v: &mut Vec<u64>| -> f64 {
        v.sort_unstable();
        v.get(v.len() / 2).copied().unwrap_or(0) as f64 / 1e6
    };
    let uav = crate::shadow::UAV_REFRESHED
        .each_ref()
        .map(|n| n.swap(0, Relaxed));
    let kept = crate::shadow::UAV_KEEP_PROMOTED
        .each_ref()
        .map(|n| n.load(Relaxed));
    let copy = crate::shadow::peek(base as u64, SIZE as u64).context("a copy")?;
    eprintln!(
        "PICKED_COST VICTORY_UAV_KEEP={} copies {}: per frame (median of {FRAMES}) heap pass {:.3} ms looking at unordered views, \
         {:.3} ms not; submission with its refreshes and sends {:.3} ms; sent up {:.2} MB in {:.0} ranges a frame; \
         refreshes into copies with unordered views {:.2} MB guarded a frame (card), {:.2} MB (PC); \
         made to keep their stores {} copies, {} given a CPU side ({} MB); a first pass over all {} slots {:.3} ms looking, {:.3} ms not",
        u8::from(crate::shadow::uav_keep()),
        if copy.carded() {
            "on the card"
        } else {
            "in the PC's memory"
        },
        median(&mut pass_ns[1]),
        median(&mut pass_ns[0]),
        median(&mut submit_ns),
        sent as f64 / 1e6 / FRAMES as f64,
        ranges as f64 / FRAMES as f64,
        uav[0] as f64 / 1e6 / (WARM + FRAMES) as f64,
        uav[6] as f64 / 1e6 / (WARM + FRAMES) as f64,
        kept[2] - carded_before[2],
        kept[0] - carded_before[0],
        (kept[1] - carded_before[1]) >> 20,
        2 * BUFFERS,
        median(&mut whole_ns[1]),
        median(&mut whole_ns[0]),
    );
    let per = |v: u64| v as f64 / FRAMES as f64;
    eprintln!(
        "PICKED_COST_LANDING VICTORY_PICKED_WRITES={} VICTORY_UAV_KEEP={}: per frame (mean of {FRAMES}) {SHADED} copies written by the shader; the writing submission {:.3} ms and the reading one {:.3} ms (medians); compared on the card {:.0} pieces of 64 KiB, fetched {:.2} MB, waits for the card {:.3} ms; merging what was fetched {:.3} ms ({:.3} ms on all land threads); waiting in settles {:.3} ms, of it for title memory read {:.3} ms",
        std::env::var("VICTORY_PICKED_WRITES").unwrap_or_else(|_| "0".into()),
        u8::from(crate::shadow::uav_keep()),
        median(&mut submit_ns.clone()),
        median(&mut read_ns),
        per(compared),
        per(fetched) / 1e6,
        per(card_waited) / 1e3,
        per(merged) / 1e3,
        per(merged_all) / 1e3,
        per(settled) / 1e3,
        per(settled_read) / 1e3,
    );
    for i in 0..BUFFERS {
        let at = base + i * SIZE;
        crate::shadow::unregister(at, at as u64);
    }
    drop(owner);
    Ok(())
}
