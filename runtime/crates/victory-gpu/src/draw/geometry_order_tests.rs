//! Hardware fixtures for the two orders most likely behind stretched,
//! expanding geometry (the owner, 2026-12-02; `VICTORY_GEOMETRY_TRACE`),
//! with generated data only:
//!
//! 1. A refresh over a shader-written vertex buffer. A buffer of 256 KiB in
//!    title memory; a compute shader stores a pattern into its first 256
//!    bytes through a root unordered view, declared as the runtime declares
//!    a title shader's root view (`Shadow::gpu_writes`) or not declared (a
//!    write the runtime does not see). Then the title writes one dword
//!    beside it, and a second list refreshes the whole buffer as a draw
//!    does for a vertex buffer it binds (`State::prepare_draw`) and reads
//!    the 256 bytes back. Said: how many of the shader's dwords are left,
//!    and what the trace counted of the buffer.
//!
//! 2. Indirect arguments read before the pass that writes them. Two
//!    dispatch records in a title buffer; the first is executed, then a
//!    dispatch writes the second (declared), then the second is executed,
//!    with and without the title's wait between (`State::synced`), through
//!    `State::batched` as `State::execute_indirect` goes. Said: how many
//!    groups the second execution ran (3: what the dispatch wrote; 0: what
//!    was there before), and what the look at the record noted
//!    (`crate::indirect::check`).
//!
//! One process per test and environment: `VICTORY_INDIRECT_BATCH` 0, 1 and
//! 2 for the second, `VICTORY_GEOMETRY_TRACE=1` for the trace's counts,
//! `VICTORY_CARD_ALL=1` for copies in the card's memory.

use anyhow::{Context, Result, ensure};
use windows::core::s;
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_WRITE, MEM_COMMIT, MEM_RESERVE, MapViewOfFile, PAGE_READWRITE, VirtualAlloc,
};

use super::*;
use crate::host::{Host, transition};

const LEN: usize = 256 << 10;
const DWORDS: usize = 64;
const MEM_WRITE_WATCH: u32 = 0x20_0000;
const SEED: u32 = 0x6e0_0000;
const UNORDERED: i32 = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0;

/// Stores `seed + i` into the first 64 dwords.
const WRITER: &str = r#"
cbuffer Args : register(b0) { uint seed; };
RWByteAddressBuffer target : register(u0);
[RootSignature("RootConstants(num32BitConstants=1, b0), UAV(u0)")]
[numthreads(64, 1, 1)]
void main(uint i : SV_DispatchThreadID) {
    target.Store(i * 4, seed + i);
}
"#;

/// Copies the first 64 dwords out.
const READER: &str = r#"
RWByteAddressBuffer source : register(u0);
RWByteAddressBuffer output_data : register(u1);
[RootSignature("UAV(u0), UAV(u1)")]
[numthreads(64, 1, 1)]
void main(uint i : SV_DispatchThreadID) {
    output_data.Store(i * 4, source.Load(i * 4));
}
"#;

/// Writes a dispatch record of (`groups`, 1, 1) at byte 32.
const PRODUCER: &str = r#"
cbuffer Args : register(b0) { uint groups; };
RWByteAddressBuffer arguments : register(u0);
[RootSignature("RootConstants(num32BitConstants=1, b0), UAV(u0)")]
[numthreads(1, 1, 1)]
void main() {
    arguments.Store3(32, uint3(groups, 1, 1));
}
"#;

/// Records the producer's dispatch into the buffer at `target`.
fn record_producer(list: &HostList, producer: &Pipe, target: u64, groups: u32) {
    // SAFETY: an open list; the pipeline and the buffer outlive it.
    unsafe {
        let l = &list.list;
        l.SetComputeRootSignature(&producer.0);
        l.SetPipelineState(&producer.1);
        l.SetComputeRoot32BitConstants(0, 1, std::ptr::from_ref(&groups).cast(), 0);
        l.SetComputeRootUnorderedAccessView(1, target);
        l.Dispatch(1, 1, 1);
    }
}

/// Counts the groups it runs.
const WORKER: &str = r#"
RWByteAddressBuffer hits : register(u0);
[RootSignature("UAV(u0)")]
[numthreads(1, 1, 1)]
void main() {
    uint was;
    hits.InterlockedAdd(0, 1, was);
}
"#;

type Pipe = (ID3D12RootSignature, ID3D12PipelineState);

fn pipe(gpu: &Host, source: &str) -> Result<Pipe> {
    let code = crate::host::compile(source, s!("main"), s!("cs_5_1"))?;
    // SAFETY: the root signature is inside the shader; the bytecode lives
    // through the creation.
    unsafe {
        let root: ID3D12RootSignature = gpu.device.CreateRootSignature(0, &code)?;
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        };
        let pso: windows::core::Result<ID3D12PipelineState> = gpu.device.CreateComputePipelineState(&desc);
        drop(std::mem::ManuallyDrop::into_inner(desc.pRootSignature));
        Ok((root, pso?))
    }
}

/// Title memory: a view of a section (guarded) or write-watched pages.
/// Never given back: copies of it stay in the guards.
fn title_memory(len: usize, guarded: bool) -> Result<usize> {
    // SAFETY: plain allocations of our own.
    let at = unsafe {
        if guarded {
            let section = CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, len as u32, std::ptr::null());
            ensure!(!section.is_null(), "create a section");
            let at = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, len).Value as usize;
            // As the runtime tells of it.
            crate::title_memory_section(section as usize, len as u64, true);
            crate::title_memory_remapped(at, len);
            crate::title_memory_view(at, len, section as usize, 0);
            at
        } else {
            VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) as usize
        }
    };
    ensure!(at != 0, "allocate title memory");
    Ok(at)
}

struct Registered(usize);
impl Drop for Registered {
    fn drop(&mut self) {
        crate::shadow::unregister(self.0, self.0 as u64);
    }
}

/// A title buffer of [`LEN`] bytes at fresh title memory, and its copy.
fn title_buffer(guarded: bool) -> Result<(usize, Registered, Arc<crate::shadow::Shadow>)> {
    let start = title_memory(LEN, guarded)?;
    crate::shadow::register(start, start as u64, LEN as u64);
    let registered = Registered(start);
    let copy = crate::shadow::find_any(start as u64, LEN as u64).context("the buffer's copy")?;
    // SAFETY: a live buffer.
    ensure!(unsafe { copy.buffer.GetDesc() }.Flags.0 & UNORDERED != 0, "the copy is not one shaders can write");
    Ok((start, registered, copy))
}

fn uav_wait(list: &HostList) {
    // SAFETY: an open list.
    unsafe {
        list.list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() }]);
    }
}

/// Records the reader of `copy`'s first 256 bytes into `output`, copied to
/// `back`.
fn record_reader(list: &HostList, reader: &Pipe, source: u64, output: &ID3D12Resource, back: &ID3D12Resource) {
    list.keep(output);
    list.keep(back);
    uav_wait(list);
    // SAFETY: an open list; the pipeline and buffers outlive it.
    unsafe {
        let l = &list.list;
        l.ResourceBarrier(&[transition(output, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        l.SetComputeRootSignature(&reader.0);
        l.SetPipelineState(&reader.1);
        l.SetComputeRootUnorderedAccessView(0, source);
        l.SetComputeRootUnorderedAccessView(1, output.GetGPUVirtualAddress());
        l.Dispatch(1, 1, 1);
        l.ResourceBarrier(&[transition(output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        l.CopyResource(back, output);
        l.ResourceBarrier(&[transition(output, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
    }
}

fn pattern_count(back: &ID3D12Resource) -> Result<usize> {
    let out = read_words::<DWORDS>(back)?;
    Ok(out.iter().enumerate().filter(|&(i, &w)| w == SEED + i as u32).count())
}

fn read_words<const N: usize>(back: &ID3D12Resource) -> Result<[u32; N]> {
    let mut out = [0u32; N];
    // SAFETY: the caller has waited for this readback and N words fit it.
    unsafe {
        let mut data = std::ptr::null_mut();
        back.Map(0, None, Some(&mut data))?;
        std::ptr::copy_nonoverlapping(data.cast::<u32>(), out.as_mut_ptr(), N);
        back.Unmap(0, None);
    }
    Ok(out)
}

/// What a case of the first fixture found.
struct Kept {
    carded: bool,
    control: usize,
    kept: usize,
    trace: (crate::host::geomtrace::Counts, crate::host::geomtrace::Writer, u64),
}

/// One case of the first fixture: `declared`, whether the shader's write is
/// declared; `same_page`, whether the title writes in the 4 KiB page of the
/// pattern or in another page of its 64 KiB block; `next_frame`, whether
/// the second list is of the next frame.
fn refresh_case(gpu: &Host, pipes: &[Pipe; 2], guarded: bool, declared: bool, same_page: bool, next_frame: bool) -> Result<Kept> {
    let (start, _registered, copy) = title_buffer(guarded)?;
    let output = gpu.uav_buffer(256).context("output")?;
    let back = [gpu.read_back_buffer(256).context("read-back")?, gpu.read_back_buffer(256).context("read-back")?];

    // The first list: the buffer bound and brought up to date, the shader's
    // write, the control read.
    crate::frame::test_advance();
    let first = gpu.new_list()?;
    first.keep(&copy.buffer);
    copy.refresh(&first, start as u64, LEN as u64);
    if declared {
        copy.gpu_writes(&first, start as u64, 4 * DWORDS as u64);
    }
    // SAFETY: an open list; the pipeline and the copy outlive it.
    unsafe {
        let l = &first.list;
        l.SetComputeRootSignature(&pipes[0].0);
        l.SetPipelineState(&pipes[0].1);
        l.SetComputeRoot32BitConstants(0, 1, std::ptr::from_ref(&SEED).cast(), 0);
        l.SetComputeRootUnorderedAccessView(1, copy.gpu(start as u64));
        l.Dispatch(1, 1, 1);
    }
    record_reader(&first, &pipes[1], copy.gpu(start as u64), &output, &back[0]);
    first.close();
    gpu.execute(&[&first]);
    let control = pattern_count(&back[0])?;

    // The title writes beside it.
    let at = start + if same_page { 2 << 10 } else { 8 << 10 };
    // SAFETY: inside our title memory.
    unsafe { (at as *mut u32).write_volatile(0x1111_1111) };

    // The second list: the refresh a draw that binds the buffer as a vertex
    // buffer asks for, then the read.
    if next_frame {
        crate::frame::test_advance();
    }
    let second = gpu.new_list()?;
    second.keep(&copy.buffer);
    copy.refresh(&second, start as u64, LEN as u64);
    record_reader(&second, &pipes[1], copy.gpu(start as u64), &output, &back[1]);
    second.close();
    gpu.execute(&[&second]);
    Ok(Kept { carded: copy.carded(), control, kept: pattern_count(&back[1])?, trace: crate::host::geomtrace::test_counts(&copy) })
}

/// The first fixture: which refreshes take what a shader wrote into a
/// vertex buffer. A measurement with one gate: the control read must see
/// the shader's write. With `VICTORY_GEOMETRY_TRACE` set, the trace's counts
/// of each buffer are said beside it.
#[test]
#[ignore = "requires an isolated hardware process"]
fn a_refresh_over_a_shader_written_vertex_buffer() -> Result<()> {
    let gpu = crate::host::host().context("D3D12 host unavailable")?;
    let pipes = [pipe(gpu, WRITER)?, pipe(gpu, READER)?];
    let traced = crate::host::geomtrace::on();
    let (mut controls_ok, mut lost, mut cases) = (true, 0, 0);
    for guarded in [true, false] {
        for declared in [true, false] {
            for same_page in [false, true] {
                for next_frame in [false, true] {
                    let f = refresh_case(gpu, &pipes, guarded, declared, same_page, next_frame)?;
                    controls_ok &= f.control == DWORDS;
                    cases += 1;
                    lost += usize::from(f.kept < DWORDS);
                    let (n, writer, generation) = f.trace;
                    eprintln!(
                        "GEOMETRY_FIXTURE refresh: copy {} memory {} write {} title wrote {} second list {}: control {}/{DWORDS}; after \
                         the refresh {}/{DWORDS} of the shader's dwords left: {}; trace {}: last writer {writer:?}, generation \
                         {generation}, shader writes sent {}, landed {}, refreshes {} ({} bytes, {} first takes), over kept {}, over \
                         in flight {}, over undeclared views {}",
                        if f.carded { "on the card" } else { "in the PC's memory" },
                        if guarded { "guarded" } else { "watched" },
                        if declared { "declared" } else { "not declared" },
                        if same_page { "in the pattern's page" } else { "in another page of its block" },
                        if next_frame { "of the next frame" } else { "of the same frame" },
                        f.control,
                        f.kept,
                        match f.kept {
                            DWORDS => "kept",
                            0 => "overwritten",
                            _ => "partly overwritten",
                        },
                        if traced { "on" } else { "off" },
                        n.shader_writes,
                        n.landings,
                        n.refreshes,
                        n.refreshed,
                        n.first_takes,
                        n.over_kept,
                        n.over_pending,
                        n.over_shown,
                    );
                }
            }
        }
    }
    eprintln!("GEOMETRY_FIXTURE refresh summary: {lost} of {cases} refreshes took dwords a shader wrote");
    ensure!(controls_ok, "a control read did not see the shader's write: the setup is wrong");
    Ok(())
}

#[path = "geometry_alias_tests.rs"]
mod alias_tests;

/// What a case of the second fixture found.
struct Ran {
    /// The groups the two executions ran in all.
    hits: u32,
    /// Where the second execution read its record, and whether a dispatch
    /// was recorded after that batch's pass.
    read: &'static str,
    late: bool,
    /// The budget buffer's words after the run.
    notes: Option<[u32; 9]>,
    /// Executions counted as reading a record from a batch opened before a
    /// write to their arguments, proven and possible, and batches ended for
    /// one.
    counted: [u64; 3],
}

/// One execution of the dispatch record at `address`, as
/// `State::execute_indirect` reads it: from a batch, else clamped alone.
fn execute_record(
    state: &mut State,
    list: &HostList,
    args: &Arc<crate::shadow::Shadow>,
    address: u64,
    worker: &Pipe,
    hits: u64,
) -> Result<(&'static str, bool)> {
    const DISPATCH: u32 = 2;
    let mode = batches();
    if mode == 0 {
        state.batch = None;
    }
    args.refresh(list, address, 12);
    let batch = if mode > 0 { state.batched(list, args, address, DISPATCH) } else { None };
    let (scratch, at, read, late) = match batch {
        Some((scratch, at, late)) => (scratch, at, "a batch", late),
        None => {
            let scratch = crate::indirect::bound(list, (&args.buffer, args.offset(address)), None, (DISPATCH, 12, 1))
                .context("the clamp of one record")?;
            (scratch, 0, "its own clamp", false)
        }
    };
    if crate::host::geomtrace::checks() {
        let unknown = crate::indirect::check::UNKNOWN;
        ensure!(
            crate::indirect::check::record(list, (&args.buffer, args.offset(address)), (&scratch, at), DISPATCH, false, [unknown; 2]),
            "the look at the record was not recorded"
        );
    }
    let signature = host_signature(DISPATCH, 12).context("a dispatch signature")?;
    // SAFETY: an open list; the pipeline and buffers outlive it; the scratch
    // buffer is readable as arguments after its clamp.
    unsafe {
        let l = &list.list;
        l.SetComputeRootSignature(&worker.0);
        l.SetPipelineState(&worker.1);
        l.SetComputeRootUnorderedAccessView(0, hits);
        l.ExecuteIndirect(&signature, 1, &scratch, at, None, 0);
    }
    Ok((read, late))
}

/// One case of the second fixture: `wait`, whether the title waits for the
/// dispatch that writes the second record before it executes it.
fn order_case(gpu: &Host, pipes: &[Pipe; 2], wait: bool, by_address: bool) -> Result<Ran> {
    let (start, _registered, args) = title_buffer(false)?;
    // The first record runs one group; the second nothing, until the
    // dispatch writes it.
    for (w, word) in [1u32, 1, 1].into_iter().enumerate() {
        // SAFETY: inside our title memory.
        unsafe { (start as *mut u32).add(w).write_volatile(word) };
    }
    let (hits_buffer, hits_ptr) = gpu.shared_buffer(256).context("hits")?;
    // SAFETY: a live buffer; a mapping of 256 bytes nothing reads yet.
    let hits = unsafe {
        std::ptr::write_bytes(hits_ptr, 0, 256);
        hits_buffer.GetGPUVirtualAddress()
    };
    crate::frame::test_advance();
    let list = gpu.new_list()?;
    list.keep(&args.buffer);
    list.keep(&hits_buffer);
    let mut state = State::default();
    let stale = || -> [u64; 6] { std::array::from_fn(|i| STALE_READS[i].load(Ordering::Relaxed)) };
    let stale_before = stale();
    args.refresh(&list, start as u64, LEN as u64);
    // A store by address is declared once a list and buffer: by a dispatch
    // before the batch here (it writes two groups), and not again by the
    // one after it.
    if by_address {
        args.gpu_writes(&list, start as u64 + 32, 12);
        record_producer(&list, &pipes[0], args.gpu(start as u64), 2);
        state.arguments_written(|| (false, true));
        uav_wait(&list);
        state.synced();
    }
    execute_record(&mut state, &list, &args, start as u64, &pipes[1], hits)?;
    // The dispatch that writes the second record, as a title's with a root
    // unordered view of the buffer.
    if !by_address {
        // (As `State::bind` begins for a dispatch: its writes are gathered.)
        state.gather_writes(true);
        args.gpu_writes(&list, start as u64 + 32, 12);
    }
    record_producer(&list, &pipes[0], args.gpu(start as u64), 3);
    state.arguments_written(|| (false, by_address));
    if wait {
        uav_wait(&list);
        state.synced();
    }
    let (read, late) = execute_record(&mut state, &list, &args, start as u64 + 32, &pipes[1], hits)?;
    list.close();
    gpu.execute(&[&list]);
    // SAFETY: the list has run; a mapped buffer.
    let hits = unsafe { hits_ptr.cast::<u32>().read_volatile() };
    let stale = stale();
    let d: [u64; 6] = std::array::from_fn(|i| stale[i] - stale_before[i]);
    let counted = [d[0] + d[1], d[2] + d[3], d[4] + d[5]];
    Ok(Ran { hits, read, late, notes: list.test_budget_words(), counted })
}

/// The second fixture: whether an indirect execution runs what a dispatch
/// recorded before it wrote into its arguments. With the title's wait every
/// mode must run it (1 + 3 groups); without, a batch a dispatch leaves open
/// (`VICTORY_INDIRECT_BATCH=2`) is the one way to run the record as it was
/// before (1 + 0 groups), which is that mode's stated rule, and with a
/// store by address, which is declared once a list and buffer, also when
/// the write was declared before the batch and is repeated after it; with
/// `VICTORY_INDIRECT_BATCH_SAFE=1` it must not happen either: said, and with
/// `VICTORY_GEOMETRY_TRACE=1` the look at the record must have counted it.
#[test]
#[ignore = "requires an isolated hardware process"]
fn indirect_arguments_read_before_the_pass_that_writes_them() -> Result<()> {
    let gpu = crate::host::host().context("D3D12 host unavailable")?;
    let pipes = [pipe(gpu, PRODUCER)?, pipe(gpu, WORKER)?];
    let (mode, safe, checks) = (batches(), batch_safe(), crate::host::geomtrace::checks());
    for (wait, by_address) in [(true, false), (false, false), (true, true), (false, true)] {
        let r = order_case(gpu, &pipes, wait, by_address)?;
        // As it was before the dispatch: nothing, or with a store by
        // address the two groups the first one wrote.
        let before = if by_address { 3 } else { 1 };
        let old = r.hits == before;
        let noted = r.notes.map(|n| [n[5], n[6], n[7], n[8]]);
        eprintln!(
            "GEOMETRY_FIXTURE order: VICTORY_INDIRECT_BATCH={mode} VICTORY_INDIRECT_BATCH_SAFE={} title {}, the write {}: the second execution read {}{}; groups run {} (4: the record the dispatch wrote; {before}: the record as it was before): {}; counted as read from a batch opened before a write: proven {}, possible {}, batches ended for one {}; looks at records (VICTORY_GEOMETRY_TRACE=1 {}): {noted:?} (looked at, ran empty where the arguments ask for work, other counts, past a buffer)",
            u8::from(safe),
            if wait { "waits for the dispatch" } else { "does not wait" },
            if by_address { "by address, declared once before the batch and not again" } else { "declared" },
            r.read,
            if r.late { ", a dispatch recorded after its pass" } else { "" },
            r.hits,
            if old { "ARGUMENTS READ BEFORE THE PASS THAT WRITES THEM" } else { "as written" },
            r.counted[0],
            r.counted[1],
            r.counted[2],
            if checks { "on" } else { "off" },
        );
        ensure!(r.hits == 4 || r.hits == before, "the executions ran {} groups: the setup is wrong", r.hits);
        if wait || mode != 2 || safe {
            ensure!(!old, "the record was read before the dispatch that writes it, with batches {mode}, safe {safe} and wait {wait}");
        }
        // Whatever ran old was counted, and with the switch ended instead.
        ensure!(!old || r.counted[0] + r.counted[1] > 0, "an old record was run and not counted");
        if mode == 2 && !wait {
            // A declared write of the record's bytes is proven; a store by
            // address, declared before the batch only, is possible.
            let expected = match (safe, by_address) {
                (true, _) => [0, 0, 1],
                (false, false) => [1, 0, 0],
                (false, true) => [0, 1, 0],
            };
            ensure!(r.counted == expected, "counted {:?}, expected {expected:?}", r.counted);
        }
        if checks {
            let noted = noted.context("no budget words to read the looks from")?;
            ensure!(noted[0] == 2, "two records were to be looked at: {noted:?}");
            ensure!((noted[1] + noted[2] == 1) == old, "the look and the run disagree: {noted:?}, groups {}", r.hits);
        }
    }
    Ok(())
}

/// What [`dispatches_between`] found.
struct Open {
    hits: u32,
    batches: u64,
    /// Records counted as read from a batch opened before a write: proven,
    /// possible; batches ended for one.
    proven: u64,
    stale: u64,
    ended: u64,
    /// Recording time an execution with its dispatch, in nanoseconds.
    each: u128,
}

/// `ROUNDS` times: a dispatch that writes (declared) the arguments' own
/// buffer (`own`) or another one, then an execution of a record of one
/// group, with no wait of the title's between.
fn dispatches_between(gpu: &Host, pipes: &[Pipe; 2], own: bool) -> Result<Open> {
    const ROUNDS: u64 = 64;
    let (start, _registered, args) = title_buffer(false)?;
    let (other_start, _other_registered, other) = title_buffer(false)?;
    // Sixteen records of one group, from byte 64 on (the producer writes
    // at byte 32).
    for record in 0..16 {
        for w in 0..3 {
            // SAFETY: inside our title memory.
            unsafe { (start as *mut u32).add(16 + record * 8 + w).write_volatile(1) };
        }
    }
    let (hits_buffer, hits_ptr) = gpu.shared_buffer(256).context("hits")?;
    // SAFETY: a live buffer; a mapping of 256 bytes nothing reads yet.
    let hits = unsafe {
        std::ptr::write_bytes(hits_ptr, 0, 256);
        hits_buffer.GetGPUVirtualAddress()
    };
    crate::frame::test_advance();
    let list = gpu.new_list()?;
    list.keep(&args.buffer);
    list.keep(&other.buffer);
    list.keep(&hits_buffer);
    let mut state = State::default();
    args.refresh(&list, start as u64, LEN as u64);
    other.refresh(&list, other_start as u64, LEN as u64);
    let (written, written_at) = if own { (&args, start as u64) } else { (&other, other_start as u64) };
    let before = (INDIRECT_READS[reads::BATCHES].load(Ordering::Relaxed), std::array::from_fn::<u64, 6, _>(|i| STALE_READS[i].load(Ordering::Relaxed)));
    let began = std::time::Instant::now();
    for round in 0..ROUNDS {
        state.gather_writes(true);
        written.gpu_writes(&list, written_at + 32, 12);
        record_producer(&list, &pipes[0], written.gpu(written_at), 3);
        state.arguments_written(|| (false, false));
        execute_record(&mut state, &list, &args, start as u64 + 64 + (round % 16) * 32, &pipes[1], hits)?;
    }
    let each = began.elapsed().as_nanos() / u128::from(ROUNDS);
    list.close();
    gpu.execute(&[&list]);
    let now: [u64; 6] = std::array::from_fn(|i| STALE_READS[i].load(Ordering::Relaxed) - before.1[i]);
    Ok(Open {
        // SAFETY: the list has run; a mapped buffer.
        hits: unsafe { hits_ptr.cast::<u32>().read_volatile() },
        batches: INDIRECT_READS[reads::BATCHES].load(Ordering::Relaxed) - before.0,
        proven: now[0] + now[1],
        stale: now[2] + now[3],
        ended: now[4] + now[5],
        each,
    })
}

/// What `VICTORY_INDIRECT_BATCH_SAFE=1` costs: 64 executions with a
/// dispatch before each that writes another buffer than their arguments
/// (the common case: the batch must stay open, one pass for all, as
/// without the switch), and with one that writes the arguments' own buffer
/// (every batch ends: as many passes as `VICTORY_INDIRECT_BATCH=1` makes).
/// Every execution runs its one group in either. Run with
/// `VICTORY_INDIRECT_BATCH=2`, with and without the switch.
#[test]
#[ignore = "requires an isolated hardware process"]
fn safe_batches_stay_open_over_dispatches_that_write_other_buffers() -> Result<()> {
    let gpu = crate::host::host().context("D3D12 host unavailable")?;
    let pipes = [pipe(gpu, PRODUCER)?, pipe(gpu, WORKER)?];
    let (mode, safe) = (batches(), batch_safe());
    for own in [false, true] {
        let k = dispatches_between(gpu, &pipes, own)?;
        eprintln!(
            "GEOMETRY_FIXTURE safe: VICTORY_INDIRECT_BATCH={mode} VICTORY_INDIRECT_BATCH_SAFE={}: 64 executions, each after a dispatch \
             that writes {}: {} batches opened, {} batches ended for a write to the arguments, {} records read from a batch opened \
             before a write of their own bytes (proven) and {} before one elsewhere in their buffer (possible), {} groups run (64: every execution its one), {} ns of recording an execution with its dispatch",
            u8::from(safe),
            if own { "the arguments' own buffer" } else { "another buffer" },
            k.batches,
            k.ended,
            k.proven,
            k.stale,
            k.hits,
            k.each,
        );
        ensure!(k.hits == 64, "{} groups run of 64", k.hits);
        if mode == 2 {
            if own {
                // Counted or ended, by the switch: 63 after the first.
                // (The dispatch writes byte 32 on, the records lie from byte
                // 64 on: a write elsewhere in the buffer, so possible.)
                ensure!((k.ended, k.stale, k.proven) == if safe { (63, 0, 0) } else { (0, 63, 0) }, "ended {}, possible {}, proven {}", k.ended, k.stale, k.proven);
                ensure!(k.batches == if safe { 64 } else { 1 }, "{} batches", k.batches);
            } else {
                ensure!((k.batches, k.ended, k.stale, k.proven) == (1, 0, 0, 0), "another buffer's writes ended batches: {} opened, {} ended, {} possible, {} proven", k.batches, k.ended, k.stale, k.proven);
            }
        }
    }
    Ok(())
}
