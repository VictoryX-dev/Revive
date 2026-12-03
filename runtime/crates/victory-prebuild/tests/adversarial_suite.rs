//! Adversarial regression tests explicitly designed to stress and break
//! VictoryX Prebuilding Architecture v2 invariants:
//!
//! 1. Cross-4 MiB-segment vertex/index/indirect/root views overlapping single
//!    cells (zero truncation, zero duplicate guest reads, byte-identical fan-out).
//! 2. Multi-queue producer/consumer hazards (Compute -> Direct with & without
//!    fence sync, Copy -> Direct, in-flight reader vs concurrent writer,
//!    out-of-order per-queue retirement).
//! 3. High-contention 8-thread eviction-vs-replay race with aggressive
//!    `idle_submission_threshold = 0`.
//! 4. Rematerialization storm: evict -> remap -> GPU write -> partial CPU split
//!    -> replay.
//! 5. Parallel worker `TransientZero` isolation and recovery without write-watch bump.
//! 6. Concurrent replay safety matrix across all mutable hazard classes.
//! 7. Extreme boundary / overflow arithmetic fuzzing.
//! 8. Cross-segment `BackingHint` validation catching remaps in the tail cell.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::thread;

use victory_prebuild::{
    AccessKind, BindingResolution, GuestMemoryReader, InputResolution, PAGE_SIZE, PageCopyOutcome,
    PageStoreConfig, PageValidity, PlannerScratch, PrebuildRuntime, QueueId, RebindReason,
    ReplayCapability, SEGMENT_BYTES, SegmentKind, TemplateBuilder, WriteKind, WriteWatchSource,
    canonical_loose_span,
};

struct TestWatch {
    asking: AtomicU64,
    dirty: RwLock<HashMap<u64, u64>>,
}

impl TestWatch {
    fn new(initial: u64) -> Self {
        Self {
            asking: AtomicU64::new(initial),
            dirty: RwLock::new(HashMap::new()),
        }
    }

    fn bump(&self) -> u64 {
        self.asking.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn mark_dirty_range(&self, start: u64, len: u64) -> u64 {
        let g = self.bump();
        let first = start / PAGE_SIZE;
        let last = start.saturating_add(len.max(1) - 1) / PAGE_SIZE;
        let mut map = self.dirty.write().unwrap();
        for p in first..=last {
            map.insert(p, g);
        }
        g
    }
}

impl WriteWatchSource for TestWatch {
    fn current_asking(&self) -> u64 {
        self.asking.load(Ordering::Acquire)
    }

    fn page_write_gen(&self, page_idx: u64) -> u64 {
        self.dirty
            .read()
            .unwrap()
            .get(&page_idx)
            .copied()
            .unwrap_or(0)
    }
}

struct CountingGuestMem {
    pages: RwLock<HashMap<u64, u8>>,
    transient_pages: RwLock<HashMap<u64, bool>>,
    reads_per_page: RwLock<HashMap<u64, usize>>,
    total_reads: AtomicUsize,
}

impl CountingGuestMem {
    fn new() -> Self {
        Self {
            pages: RwLock::new(HashMap::new()),
            transient_pages: RwLock::new(HashMap::new()),
            reads_per_page: RwLock::new(HashMap::new()),
            total_reads: AtomicUsize::new(0),
        }
    }

    fn fill_range(&self, start: u64, len: u64, byte: u8) {
        let first = start / PAGE_SIZE;
        let last = start.saturating_add(len.max(1) - 1) / PAGE_SIZE;
        let mut pages = self.pages.write().unwrap();
        for p in first..=last {
            pages.insert(p, byte);
        }
    }

    fn set_transient(&self, page_idx: u64, fail: bool) {
        self.transient_pages.write().unwrap().insert(page_idx, fail);
    }

    fn reads_of(&self, page_idx: u64) -> usize {
        self.reads_per_page
            .read()
            .unwrap()
            .get(&page_idx)
            .copied()
            .unwrap_or(0)
    }

    fn reset_counts(&self) {
        self.reads_per_page.write().unwrap().clear();
        self.total_reads.store(0, Ordering::Relaxed);
    }
}

impl GuestMemoryReader for CountingGuestMem {
    fn read_page(&self, page_idx: u64, dst: &mut [u8]) -> PageCopyOutcome {
        self.total_reads.fetch_add(1, Ordering::Relaxed);
        *self
            .reads_per_page
            .write()
            .unwrap()
            .entry(page_idx)
            .or_insert(0) += 1;
        if self
            .transient_pages
            .read()
            .unwrap()
            .get(&page_idx)
            .copied()
            .unwrap_or(false)
        {
            dst.fill(0);
            return PageCopyOutcome::TransientZero;
        }
        let val = self
            .pages
            .read()
            .unwrap()
            .get(&page_idx)
            .copied()
            .unwrap_or(0xAA);
        dst.fill(val);
        PageCopyOutcome::Complete
    }
}

/// Adversarial Test 1:
/// Cross-4 MiB-segment vertex, index, indirect, and root-buffer views
/// overlapping live single-cell segments must:
/// - never truncate at the 4 MiB boundary,
/// - read each dirty 64 KiB page from guest memory AT MOST ONCE,
/// - fan out identical bytes to both single-cell and cross-cell backings,
/// - invalidate both on cross-boundary remap,
/// - reclaim both once fences retire and idle threshold passes.
#[test]
fn adversarial_cross_4mib_segment_views_overlap_single_cells_without_truncation_or_duplicate_reads()
{
    let rt = PrebuildRuntime::new(PageStoreConfig {
        allocate_cpu_storage: true,
        idle_submission_threshold: 0,
    });
    let watch = TestWatch::new(1);
    let mem = CountingGuestMem::new();

    let cell2 = SEGMENT_BYTES * 2;
    let cell3 = SEGMENT_BYTES * 3;
    // Boundary-crossing views spanning cell 2 -> cell 3.
    let vb_addr = cell3 - 8192;
    let vb_len = 24_576; // 8 KiB in cell 2 + 16 KiB in cell 3
    let ib_addr = cell3 - PAGE_SIZE;
    let ib_len = PAGE_SIZE * 2; // 1 page in cell 2 + 1 page in cell 3
    let indirect_addr = cell3 - 4096;
    let indirect_len = 8192;
    let root_addr = cell3 - 16_384;
    let root_len = 32_768;

    // Pre-populate single-cell segments in cell 2 and cell 3 first (worst-case
    // ordering: single-cell backings already exist before cross-cell views arrive!).
    let seg2 = rt
        .page_store
        .get_or_create_loose_segment(cell2, |b| 0x1000_0000_0000 + b);
    let seg3 = rt
        .page_store
        .get_or_create_loose_segment(cell3, |b| 0x1000_0000_0000 + b);
    assert_eq!(seg2.kind, SegmentKind::CanonicalLoose);
    assert_eq!(seg3.kind, SegmentKind::CanonicalLoose);

    mem.fill_range(ib_addr, ib_len, 0x5C);
    watch.mark_dirty_range(ib_addr, ib_len);

    // Build two overlapping templates: T1 binds cross-4 MiB vertex/index/indirect/root views,
    // T2 reads overlapping single-cell ranges inside cell 2 and cell 3.
    let mut b1 = TemplateBuilder::new();
    b1.record_binding(vb_addr, vb_len, false, AccessKind::VertexBuffer, None);
    b1.record_binding(ib_addr, ib_len, false, AccessKind::IndexBuffer, None);
    b1.record_binding(
        indirect_addr,
        indirect_len,
        false,
        AccessKind::IndirectArgs,
        None,
    );
    b1.record_binding(root_addr, root_len, false, AccessKind::RootSrv, None);
    let t1 = b1.finish();

    let mut b2 = TemplateBuilder::new();
    b2.record_binding(
        cell3 - PAGE_SIZE,
        4096,
        false,
        AccessKind::VertexBuffer,
        None,
    );
    b2.record_binding(cell3, 4096, false, AccessKind::RootSrv, None);
    let t2 = b2.finish();

    let mut scratch = PlannerScratch::default();
    let templates = vec![Arc::clone(&t1), Arc::clone(&t2)];
    let plan = rt.plan_submission(&templates, &watch, None, &mut scratch, |b| {
        0x1000_0000_0000 + b
    });

    // Verify every cross-4 MiB binding resolved to ONE contiguous 8 MiB CrossSpan
    // covering the ENTIRE view without truncation!
    for res in &plan.executions[0].bindings {
        let (bid, va, off) = match res {
            BindingResolution::Rebind {
                backing_id,
                host_gpu_va,
                byte_offset,
                ..
            } => (*backing_id, *host_gpu_va, *byte_offset),
            other => panic!("expected Rebind on first submission, got {other:?}"),
        };
        let seg = rt.page_store.segment_by_id(bid).expect("live cross-span");
        assert_eq!(seg.kind, SegmentKind::CanonicalCrossSpan);
        assert_eq!(seg.base_addr, cell2);
        assert_eq!(seg.len, SEGMENT_BYTES * 2);
        assert_eq!(va, seg.host_gpu_va + off);
    }

    let (complete, tz, snap) = rt.execute_and_commit(plan, &templates, &mem).1;
    assert_eq!((complete, tz, snap), (2, 0, 0));

    // CRITICAL: Only 2 unique 64 KiB pages span [cell3 - 64 KiB, cell3 + 64 KiB),
    // and each MUST have been read from guest memory EXACTLY ONCE despite both
    // single-cell segments AND the 8 MiB cross-span being live!
    let p_before = (cell3 - PAGE_SIZE) / PAGE_SIZE;
    let p_after = cell3 / PAGE_SIZE;
    assert_eq!(
        mem.reads_of(p_before),
        1,
        "page before boundary read twice!"
    );
    assert_eq!(mem.reads_of(p_after), 1, "page after boundary read twice!");
    assert_eq!(mem.total_reads.load(Ordering::Relaxed), 2);

    // Verify byte-identical fan-out across single-cell segments AND cross-span!
    let cross_seg = rt
        .page_store
        .resolve_segment(ib_addr, ib_len, |b| 0x1000_0000_0000 + b);
    assert_eq!(cross_seg.kind, SegmentKind::CanonicalCrossSpan);
    assert_eq!(
        cross_seg
            .read_storage((ib_addr - cross_seg.base_addr) as usize, 64)
            .unwrap(),
        vec![0x5C; 64]
    );
    assert_eq!(
        cross_seg
            .read_storage((cell3 - cross_seg.base_addr) as usize, 64)
            .unwrap(),
        vec![0x5C; 64]
    );
    assert_eq!(
        seg2.read_storage((ib_addr - seg2.base_addr) as usize, 64)
            .unwrap(),
        vec![0x5C; 64]
    );
    assert_eq!(seg3.read_storage(0, 64).unwrap(), vec![0x5C; 64]);

    // Now test reverse ordering on fresh cells 6..8: cross-cell view arrives FIRST,
    // then single-cell asks arrive -> must reuse the live covering cross-span!
    let cell6 = SEGMENT_BYTES * 6;
    let cell7 = SEGMENT_BYTES * 7;
    let cross67 = rt
        .page_store
        .resolve_segment(cell7 - 4096, 8192, |b| 0x1000_0000_0000 + b);
    let reused6 = rt
        .page_store
        .resolve_segment(cell6 + 4096, 4096, |b| 0x1000_0000_0000 + b);
    let reused7 = rt
        .page_store
        .resolve_segment(cell7 + 4096, 4096, |b| 0x1000_0000_0000 + b);
    assert_eq!(
        cross67.id, reused6.id,
        "single-cell ask should reuse covering cross-span"
    );
    assert_eq!(
        cross67.id, reused7.id,
        "single-cell ask should reuse covering cross-span"
    );

    // Cross-boundary remap invalidates BOTH single-cell and cross-cell backings.
    rt.on_guest_remap(ib_addr, ib_len);
    mem.fill_range(ib_addr, ib_len, 0xD7);
    mem.reset_counts();
    let plan2 = rt.plan_submission(&templates, &watch, None, &mut scratch, |b| {
        0x1000_0000_0000 + b
    });
    let (complete2, _, _) = rt.execute_and_commit(plan2, &templates, &mem).1;
    assert_eq!(complete2, 2);
    assert_eq!(
        cross_seg
            .read_storage((cell3 - cross_seg.base_addr) as usize, 16)
            .unwrap(),
        vec![0xD7; 16]
    );

    // Retire fences and verify idle reclamation reclaims ALL loose + cross segments!
    let (_, reclaimed, _) = rt.on_fence_complete(u64::MAX, true);
    assert!(reclaimed >= 4);
    let m = rt.page_store.metrics();
    assert_eq!(m.live_loose_segments, 0);
    assert_eq!(m.live_cross_segments, 0);
}

/// Adversarial Test 2:
/// Multi-queue producer/consumer hazards:
/// - Compute queue UAV write is NOT visible to Direct queue until fence sync.
/// - Once `record_queue_sync(COMPUTE, fence, DIRECT)` is recorded, Direct queue
///   cleanly aliases the authoritative Compute backing.
/// - Active in-flight reader on Direct queue conflicts with Copy queue writer
///   and CPU writer until synchronized or retired.
/// - Out-of-order queue retirement retires Copy queue without dropping pending
///   Compute queue writes.
#[test]
fn adversarial_multi_queue_producer_consumer_hazards_and_out_of_order_retirement() {
    let rt = PrebuildRuntime::new(PageStoreConfig {
        allocate_cpu_storage: false,
        idle_submission_threshold: 4,
    });
    let watch = TestWatch::new(1);
    let mem = CountingGuestMem::new();
    let mut scratch = PlannerScratch::default();

    let buf_addr = SEGMENT_BYTES * 10 + 0x1_0000;
    let buf_len = 0x4000;

    // Distinct producer named buffer vs consumer loose backing over the same guest range.
    let compute_buf = rt
        .page_store
        .register_named_buffer(buf_addr, buf_len, 0x2000_0000_0000);
    let consumer_default = rt
        .page_store
        .get_or_create_loose_segment(buf_addr, |b| 0x1000_0000_0000 + b);

    // Compute queue writes [buf_addr, buf_addr + buf_len) via exact GPU copy on fence 10.
    rt.coherence.record_gpu_write_on_queue(
        QueueId::COMPUTE,
        buf_addr,
        buf_len,
        compute_buf.id,
        compute_buf.base_addr,
        compute_buf.host_gpu_va,
        10,
        10,
        WriteKind::ExactGpuCopy,
    );

    // Direct queue tries to read WITHOUT waiting on Compute fence 10 -> MUST RequireSync!
    match rt.coherence.resolve_draw_input_on_queue(
        buf_addr,
        buf_len,
        consumer_default.id,
        QueueId::DIRECT,
    ) {
        InputResolution::RequiresSync { overlapping } => {
            assert_eq!(overlapping.len(), 1);
            assert_eq!(overlapping[0].producer_queue, QueueId::COMPUTE);
        }
        other => panic!("expected RequiresSync before cross-queue fence wait, got {other:?}"),
    }

    // Same queue (Compute -> Compute) is FIFO-ordered and immediately aliasable for ExactGpuCopy.
    match rt.coherence.resolve_draw_input_on_queue(
        buf_addr,
        buf_len,
        consumer_default.id,
        QueueId::COMPUTE,
    ) {
        InputResolution::AliasToWriter(w) => assert_eq!(w.backing_id, compute_buf.id),
        other => panic!("expected same-queue alias, got {other:?}"),
    }

    // Now Direct queue waits on Compute fence 10!
    rt.coherence
        .record_queue_sync(QueueId::COMPUTE, 10, QueueId::DIRECT);
    match rt.coherence.resolve_draw_input_on_queue(
        buf_addr,
        buf_len,
        consumer_default.id,
        QueueId::DIRECT,
    ) {
        InputResolution::AliasToWriter(w) => {
            assert_eq!(w.backing_id, compute_buf.id);
            assert_eq!(w.producer_queue, QueueId::COMPUTE);
        }
        other => panic!("expected AliasToWriter after queue fence sync, got {other:?}"),
    }

    // Submit a Direct queue reader via SubmissionPlanner -> registers in-flight reader.
    let mut reader_builder = TemplateBuilder::new();
    reader_builder.record_binding(buf_addr, buf_len, false, AccessKind::VertexBuffer, None);
    let reader_tmpl = reader_builder.finish();
    let plan = rt.plan_submission_on_queue(
        QueueId::DIRECT,
        &[Arc::clone(&reader_tmpl)],
        &watch,
        None,
        &mut scratch,
        |b| 0x1000_0000_0000 + b,
    );
    let direct_fence = plan.fence;
    let _ = rt.execute_and_commit(plan, &[reader_tmpl], &mem);

    // Unsynchronized Copy queue writer and CPU writer MUST detect the active Direct reader!
    assert_eq!(
        rt.coherence
            .overlapping_in_flight_readers(buf_addr, buf_len, Some(QueueId::COPY))
            .len(),
        1
    );
    assert_eq!(
        rt.coherence
            .overlapping_in_flight_readers(buf_addr, buf_len, None)
            .len(),
        1
    );
    // Same queue (Direct) is FIFO ordered after the reader -> 0 conflicts.
    assert!(
        rt.coherence
            .overlapping_in_flight_readers(buf_addr, buf_len, Some(QueueId::DIRECT))
            .is_empty()
    );

    // Copy queue waits on Direct's fence -> conflict clears for Copy queue, still blocks CPU!
    rt.coherence
        .record_queue_sync(QueueId::DIRECT, direct_fence, QueueId::COPY);
    assert!(
        rt.coherence
            .overlapping_in_flight_readers(buf_addr, buf_len, Some(QueueId::COPY))
            .is_empty()
    );
    assert_eq!(
        rt.coherence
            .overlapping_in_flight_readers(buf_addr, buf_len, None)
            .len(),
        1
    );

    // Out-of-order queue retirement: Copy queue writes another range on fence 20 and retires
    // BEFORE Compute queue fence 10 finishes!
    let copy_addr = SEGMENT_BYTES * 11 + 0x2000;
    let copy_buf = rt
        .page_store
        .register_named_buffer(copy_addr, 4096, 0x3000_0000_0000);
    rt.coherence.record_gpu_write_on_queue(
        QueueId::COPY,
        copy_addr,
        4096,
        copy_buf.id,
        copy_buf.base_addr,
        copy_buf.host_gpu_va,
        20,
        20,
        WriteKind::ExactGpuCopy,
    );
    let retired_copy = rt.coherence.retire_queue_through(QueueId::COPY, 20);
    assert_eq!(retired_copy, 1);
    // Compute fence 10 write MUST STILL be active!
    assert_eq!(rt.coherence.active_interval_count(), 1);
    // Retiring Direct clears the in-flight reader for CPU writers too.
    rt.coherence
        .retire_queue_through(QueueId::DIRECT, direct_fence);
    assert!(
        rt.coherence
            .overlapping_in_flight_readers(buf_addr, buf_len, None)
            .is_empty()
    );
    // Finally retire Compute fence 10 -> 0 active intervals left.
    assert_eq!(rt.coherence.retire_queue_through(QueueId::COMPUTE, 10), 1);
    assert_eq!(rt.coherence.active_interval_count(), 0);
}

/// Adversarial Test 3:
/// 8-thread eviction-vs-replay race with `idle_submission_threshold = 0`,
/// hammering simultaneous submissions, fence retirements, aggressive idle
/// reclamations, and guest remaps on overlapping single-cell and cross-4 MiB
/// templates.
#[test]
fn adversarial_eviction_vs_concurrent_replay_race_8_threads() {
    let rt = Arc::new(PrebuildRuntime::new(PageStoreConfig {
        allocate_cpu_storage: true,
        idle_submission_threshold: 0,
    }));
    let watch = Arc::new(TestWatch::new(1));
    let mem = Arc::new(CountingGuestMem::new());

    // Build 16 closed templates including cross-4 MiB views.
    let templates: Vec<Arc<_>> = (0..16u64)
        .map(|i| {
            let mut b = TemplateBuilder::new();
            let base = SEGMENT_BYTES * (20 + (i % 4));
            if i % 4 == 3 {
                // Cross-4 MiB boundary view.
                b.record_binding(
                    base + SEGMENT_BYTES - 8192,
                    16384,
                    false,
                    AccessKind::VertexBuffer,
                    None,
                );
            } else {
                b.record_binding(base + i * 4096, 8192, false, AccessKind::VertexBuffer, None);
                b.record_binding(base + PAGE_SIZE * 2, 4096, false, AccessKind::RootSrv, None);
            }
            b.finish()
        })
        .collect();
    let templates = Arc::new(templates);
    let stop = Arc::new(AtomicBool::new(false));

    // Reclaimer + remapper thread aggressively evicting idle segments and bumping remaps.
    let rt_reclaim = Arc::clone(&rt);
    let stop_reclaim = Arc::clone(&stop);
    let reclaimer = thread::spawn(move || {
        let mut iter = 0u64;
        while !stop_reclaim.load(Ordering::Relaxed) {
            let completed = rt_reclaim.leases.completed_fence();
            let _ = rt_reclaim.page_store.reclaim_idle(completed);
            if iter.is_multiple_of(7) {
                let addr = SEGMENT_BYTES * (20 + (iter % 4)) + (iter % 8) * PAGE_SIZE;
                rt_reclaim.on_guest_remap(addr, PAGE_SIZE * 2);
            }
            iter += 1;
            thread::yield_now();
        }
    });

    // 7 concurrent replay/submission threads racing against the reclaimer!
    let mut workers = Vec::new();
    for tid in 0..7u64 {
        let rt_w = Arc::clone(&rt);
        let watch_w = Arc::clone(&watch);
        let mem_w = Arc::clone(&mem);
        let tmpls_w = Arc::clone(&templates);
        workers.push(thread::spawn(move || {
            let mut scratch = PlannerScratch::default();
            for round in 0..40u64 {
                let idx = ((tid * 13 + round) % tmpls_w.len() as u64) as usize;
                let batch = vec![Arc::clone(&tmpls_w[idx]), Arc::clone(&tmpls_w[idx])];
                if round.is_multiple_of(5) {
                    watch_w.bump();
                }
                let plan =
                    rt_w.plan_submission(&batch, watch_w.as_ref(), None, &mut scratch, |b| {
                        0x4000_0000_0000 + b
                    });
                // Every binding MUST resolve to a live segment that covers its entire range!
                for exec in &plan.executions {
                    for res in &exec.bindings {
                        let bid = match res {
                            BindingResolution::KeepBaked { backing_id, .. }
                            | BindingResolution::Rebind { backing_id, .. }
                            | BindingResolution::SyncRequired { backing_id, .. } => *backing_id,
                        };
                        // Even if evicted a microsecond later after lease drops, our
                        // submission's `plan.leases` MUST hold `active_leases >= 1` right now!
                        assert!(
                            plan.leases
                                .iter()
                                .any(|l| l.segment().id == bid && l.segment().active_leases() >= 1),
                            "planned binding {bid:?} was not leased!"
                        );
                    }
                }
                let (committed, _) = rt_w.execute_and_commit(plan, &batch, mem_w.as_ref());
                // Retire this fence + aggressively reclaim idle segments.
                let _ = rt_w.on_fence_complete(committed.fence, true);
            }
        }));
    }

    for w in workers {
        w.join().expect("worker thread panicked");
    }
    stop.store(true, Ordering::Relaxed);
    reclaimer.join().expect("reclaimer thread panicked");

    // Drain any remaining fences and verify ZERO leaked leases or pinned idle segments!
    let _ = rt.on_fence_complete(u64::MAX, true);
    let m = rt.page_store.metrics();
    assert_eq!(m.active_leased_segments, 0, "leaked active segment leases!");
    assert_eq!(
        m.live_loose_segments, 0,
        "idle loose segments failed to reclaim!"
    );
    assert_eq!(
        m.live_cross_segments, 0,
        "idle cross segments failed to reclaim!"
    );
}

/// Adversarial Test 4:
/// Rematerialization storm: repeatedly execute -> land -> evict to 0 bytes ->
/// guest remap -> GPU write -> partial CPU overwrite splitting the GPU write ->
/// replay the SAME closed template across 50 storm rounds.
#[test]
fn adversarial_rematerialization_storm_evict_remap_gpu_write_cpu_split_replay() {
    let rt = PrebuildRuntime::new(PageStoreConfig {
        allocate_cpu_storage: true,
        idle_submission_threshold: 0,
    });
    let watch = TestWatch::new(1);
    let mem = CountingGuestMem::new();
    let mut scratch = PlannerScratch::default();

    let base = SEGMENT_BYTES * 30;
    let writer_named = rt
        .page_store
        .register_named_buffer(base, 0x3_0000, 0x5000_0000_0000);

    // Closed template reading 3 subranges: left [0..64K), middle [64K..128K), right [128K..192K),
    // plus a mixed span crossing middle+right [96K..160K).
    let mut b = TemplateBuilder::new();
    b.record_binding(base, PAGE_SIZE, false, AccessKind::VertexBuffer, None);
    b.record_binding(
        base + PAGE_SIZE,
        PAGE_SIZE,
        false,
        AccessKind::VertexBuffer,
        None,
    );
    b.record_binding(
        base + PAGE_SIZE * 2,
        PAGE_SIZE,
        false,
        AccessKind::VertexBuffer,
        None,
    );
    b.record_binding(
        base + PAGE_SIZE + 32768,
        PAGE_SIZE,
        false,
        AccessKind::IndexBuffer,
        None,
    );
    let tmpl = b.finish();

    for round in 1..=50u64 {
        // 1. Remap & dirty guest memory.
        rt.on_guest_remap(base, PAGE_SIZE * 3);
        mem.fill_range(base, PAGE_SIZE * 3, (round as u8).wrapping_add(1));
        watch.mark_dirty_range(base, PAGE_SIZE * 3);

        // 2. GPU writes the whole [0..192K) into `writer_named`, then CPU overwrites middle [64K..128K).
        rt.coherence.record_gpu_write(
            base,
            PAGE_SIZE * 3,
            writer_named.id,
            writer_named.base_addr,
            writer_named.host_gpu_va,
            round * 10,
            round * 10,
            WriteKind::ExactGpuCopy,
        );
        rt.coherence
            .record_cpu_overwrite(base + PAGE_SIZE, PAGE_SIZE);

        // 3. Replay closed template (without rebuilding it!).
        let plan = rt.plan_submission(&[Arc::clone(&tmpl)], &watch, None, &mut scratch, |addr| {
            0x1000_0000_0000 + addr
        });
        let exec = &plan.executions[0];
        // Note: because `writer_named` covers [base..base+192K), `resolve_segment` returns
        // `writer_named` directly as default; test against a loose consumer range slightly
        // outside `writer_named` or verify exact coherence resolution directly:
        let loose_default = rt
            .page_store
            .get_or_create_loose_segment(base, |a| 0x1000_0000_0000 + a);
        assert!(matches!(
            rt.coherence.resolve_draw_input(base, PAGE_SIZE, loose_default.id),
            InputResolution::AliasToWriter(w) if w.backing_id == writer_named.id
        ));
        assert!(matches!(
            rt.coherence
                .resolve_draw_input(base + PAGE_SIZE, PAGE_SIZE, loose_default.id),
            InputResolution::UseDefault
        ));
        assert!(matches!(
            rt.coherence
                .resolve_draw_input(base + PAGE_SIZE * 2, PAGE_SIZE, loose_default.id),
            InputResolution::AliasToWriter(w) if w.backing_id == writer_named.id
        ));
        assert!(matches!(
            rt.coherence
                .resolve_draw_input(base + PAGE_SIZE + 32768, PAGE_SIZE, loose_default.id),
            InputResolution::RequiresSync { .. }
        ));
        assert_eq!(exec.bindings.len(), 4);

        let (committed, _) = rt.execute_and_commit(plan, &[Arc::clone(&tmpl)], &mem);
        // Retire fence + evict all idle loose segments to 0 bytes before next storm round.
        let _ = rt.on_fence_complete(committed.fence.max(round * 10), true);
        assert_eq!(rt.page_store.metrics().live_loose_segments, 0);
        assert_eq!(rt.coherence.active_interval_count(), 0);
    }
}

/// Adversarial Test 5:
/// Parallel worker `TransientZero` isolation:
/// 8 threads refresh 8 independent shadows concurrently. Odd threads hit
/// `TransientZero`, even threads return `Complete`.
/// - Even shadows MUST be stamped `Valid` (never tainted by odd threads!).
/// - Odd shadows MUST be stamped `TransientZero` (never stamped `Valid`!).
/// - Next submission with ZERO write-watch bump automatically recovers odd
///   shadows while even shadows perform 0 redundant reads.
#[test]
fn adversarial_transient_zero_parallel_worker_isolation_and_recovery() {
    let rt = Arc::new(PrebuildRuntime::new(PageStoreConfig {
        allocate_cpu_storage: true,
        idle_submission_threshold: 16,
    }));
    let watch = Arc::new(TestWatch::new(5));
    let mem = Arc::new(CountingGuestMem::new());

    for i in 0..8u64 {
        let addr = SEGMENT_BYTES * (40 + i);
        let page = addr / PAGE_SIZE;
        mem.fill_range(addr, PAGE_SIZE, 0x30 + i as u8);
        mem.set_transient(page, i % 2 == 1);
    }

    let handles: Vec<_> = (0..8u64)
        .map(|i| {
            let rt_t = Arc::clone(&rt);
            let watch_t = Arc::clone(&watch);
            let mem_t = Arc::clone(&mem);
            thread::spawn(move || {
                let addr = SEGMENT_BYTES * (40 + i);
                let mut b = TemplateBuilder::new();
                b.record_read(addr, PAGE_SIZE);
                let t = b.finish();
                let mut scratch = PlannerScratch::default();
                let plan = rt_t.plan_submission(
                    &[Arc::clone(&t)],
                    watch_t.as_ref(),
                    None,
                    &mut scratch,
                    |a| 0x6000_0000_0000 + a,
                );
                let (committed, (complete, tz, _)) =
                    rt_t.execute_and_commit(plan, &[t], mem_t.as_ref());
                if i % 2 == 1 {
                    assert_eq!((complete, tz), (0, 1));
                } else {
                    assert_eq!((complete, tz), (1, 0));
                }
                committed.fence
            })
        })
        .collect();

    for h in handles {
        let _ = h.join().unwrap();
    }

    // Verify exact per-shadow page validity after concurrent wave!
    for i in 0..8u64 {
        let addr = SEGMENT_BYTES * (40 + i);
        let seg = rt.page_store.resolve_segment(addr, PAGE_SIZE, |a| a);
        let st = seg.page_state(0).unwrap();
        if i % 2 == 1 {
            assert!(
                matches!(st.validity, PageValidity::TransientZero { .. }),
                "odd shadow {i} wrongly cached transient zeros as fresh!"
            );
        } else {
            assert!(
                matches!(st.validity, PageValidity::Valid { .. }),
                "even shadow {i} was falsely invalidated by concurrent odd shadow!"
            );
            assert_eq!(seg.read_storage(0, 8).unwrap(), vec![0x30 + i as u8; 8]);
        }
    }

    // Remapping stabilizes: clear transient failure WITHOUT bumping write-watch!
    for i in 0..8u64 {
        let page = (SEGMENT_BYTES * (40 + i)) / PAGE_SIZE;
        mem.set_transient(page, false);
    }
    mem.reset_counts();

    let mut scratch = PlannerScratch::default();
    for i in 0..8u64 {
        let addr = SEGMENT_BYTES * (40 + i);
        let mut b = TemplateBuilder::new();
        b.record_read(addr, PAGE_SIZE);
        let t = b.finish();
        let plan = rt.plan_submission(&[Arc::clone(&t)], watch.as_ref(), None, &mut scratch, |a| {
            0x6000_0000_0000 + a
        });
        let (_, (complete, tz, _)) = rt.execute_and_commit(plan, &[t], mem.as_ref());
        if i % 2 == 1 {
            assert_eq!((complete, tz), (1, 0), "odd shadow {i} failed to recover!");
            let seg = rt.page_store.resolve_segment(addr, PAGE_SIZE, |a| a);
            assert_eq!(seg.read_storage(0, 8).unwrap(), vec![0x30 + i as u8; 8]);
        } else {
            assert_eq!(
                (complete, tz),
                (0, 0),
                "even shadow {i} performed redundant copy!"
            );
        }
    }
}

/// Adversarial Test 6:
/// Concurrent replay safety matrix: verifies EVERY mutable hazard class is
/// strictly serialized while pure read-only templates execute concurrently.
#[test]
fn adversarial_concurrent_replay_safety_matrix_all_mutable_hazards_serialized() {
    let rt = PrebuildRuntime::new(PageStoreConfig::default());
    let watch = TestWatch::new(1);
    let mem = CountingGuestMem::new();
    let mut scratch = PlannerScratch::default();
    let base = SEGMENT_BYTES * 50;

    // 1. Pure immutable read-only template -> ConcurrentSafe.
    let mut ro = TemplateBuilder::new();
    ro.record_binding(base, 4096, false, AccessKind::VertexBuffer, None);
    let t_ro = ro.finish();
    assert_eq!(t_ro.replay_capability, ReplayCapability::ConcurrentSafe);

    // 2. Shader UAV write -> SerializedSharedTarget.
    let mut uav = TemplateBuilder::new();
    uav.record_gpu_write(base + PAGE_SIZE, 4096, WriteKind::GpuShaderUav, None);
    let t_uav = uav.finish();
    assert_eq!(
        t_uav.replay_capability,
        ReplayCapability::SerializedSharedTarget
    );

    // 3. Exact GPU copy -> SerializedSharedTarget.
    let mut gpu_copy = TemplateBuilder::new();
    gpu_copy.record_gpu_write(base + PAGE_SIZE * 2, 4096, WriteKind::ExactGpuCopy, None);
    let t_gpu_copy = gpu_copy.finish();
    assert_eq!(
        t_gpu_copy.replay_capability,
        ReplayCapability::SerializedSharedTarget
    );

    // 4. Fixed readback -> SerializedSharedTarget.
    let mut rb = TemplateBuilder::new();
    rb.record_read(base + PAGE_SIZE * 3, 4096);
    rb.mark_fixed_readback();
    let t_rb = rb.finish();
    assert_eq!(
        t_rb.replay_capability,
        ReplayCapability::SerializedSharedTarget
    );

    // 5. Indirect budget -> uses_indirect_budget = true.
    let mut budget = TemplateBuilder::new();
    budget.record_read(base + PAGE_SIZE * 4, 4096);
    budget.mark_uses_indirect_budget();
    let t_budget = budget.finish();
    assert!(t_budget.uses_indirect_budget);

    // Verify same-batch replay behavior for RO vs every serialized class.
    let ro_batch = vec![Arc::clone(&t_ro), Arc::clone(&t_ro), Arc::clone(&t_ro)];
    let plan_ro = rt.plan_submission(&ro_batch, &watch, None, &mut scratch, |a| a);
    assert_eq!(plan_ro.concurrent_replays, 2);
    assert_eq!(plan_ro.serialized_replays, 0);
    assert!(
        plan_ro
            .executions
            .iter()
            .all(|e| e.required_prior_fence.is_none())
    );
    let _ = rt.execute_and_commit(plan_ro, &ro_batch, &mem);

    for serialized in [t_uav, t_gpu_copy, t_rb] {
        let batch = vec![Arc::clone(&serialized), Arc::clone(&serialized)];
        let plan = rt.plan_submission(&batch, &watch, None, &mut scratch, |a| a);
        assert_eq!(plan.serialized_replays, 1);
        assert!(plan.executions[1].required_prior_fence.is_some());
        let _ = rt.execute_and_commit(plan, &batch, &mem);
    }
}

/// Adversarial Test 7:
/// Extreme boundary & overflow arithmetic fuzzing across `canonical_loose_span`,
/// `CoherenceTracker`, `PageStore`, and `TemplateBuilder`.
#[test]
fn adversarial_boundary_arithmetic_and_zero_length_inputs() {
    // canonical_loose_span edge cases (0, 1, exact boundary, near u64::MAX).
    assert_eq!(canonical_loose_span(0, 0), (0, SEGMENT_BYTES));
    assert_eq!(canonical_loose_span(0, 1), (0, SEGMENT_BYTES));
    assert_eq!(
        canonical_loose_span(SEGMENT_BYTES - 1, SEGMENT_BYTES),
        (0, SEGMENT_BYTES)
    );
    assert_eq!(
        canonical_loose_span(SEGMENT_BYTES - 1, SEGMENT_BYTES + 1),
        (0, SEGMENT_BYTES * 2)
    );
    let _ = canonical_loose_span(u64::MAX - 16, u64::MAX);

    let rt = PrebuildRuntime::new(PageStoreConfig::default());
    let seg = rt.page_store.resolve_segment(0x1000, 0, |a| a);
    // Zero-length & overflowing writes/overwrites/remaps must be harmless no-ops.
    rt.coherence.record_gpu_write(
        0x1000,
        0,
        seg.id,
        seg.base_addr,
        seg.host_gpu_va,
        1,
        1,
        WriteKind::ExactGpuCopy,
    );
    rt.coherence.record_gpu_write(
        u64::MAX - 8,
        64,
        seg.id,
        seg.base_addr,
        seg.host_gpu_va,
        1,
        1,
        WriteKind::ExactGpuCopy,
    );
    assert_eq!(rt.coherence.active_interval_count(), 0);
    assert_eq!(
        rt.coherence.resolve_draw_input(u64::MAX - 8, 64, seg.id),
        InputResolution::UseDefault
    );
    assert_eq!(
        rt.coherence.resolve_draw_input(0x1000, 0, seg.id),
        InputResolution::UseDefault
    );
    rt.on_guest_remap(0x1000, 0);
    rt.on_guest_remap(u64::MAX - 16, 1024);

    // Adjacent 1-byte intervals must never merge incorrectly or corrupt neighbors.
    let seg_a = rt.page_store.register_named_buffer(0x10_0000, 64, 0xA000);
    let seg_b = rt.page_store.register_named_buffer(0x20_0000, 64, 0xB000);
    for off in 0..16u64 {
        let writer = if off.is_multiple_of(2) {
            &seg_a
        } else {
            &seg_b
        };
        rt.coherence.record_gpu_write(
            0x30_0000 + off,
            1,
            writer.id,
            writer.base_addr,
            writer.host_gpu_va,
            1,
            1,
            WriteKind::ExactGpuCopy,
        );
    }
    assert_eq!(rt.coherence.active_interval_count(), 16);
    // Reading across two adjacent 1-byte writers MUST RequireSync!
    assert!(matches!(
        rt.coherence.resolve_draw_input(0x30_0000, 2, seg.id),
        InputResolution::RequiresSync { overlapping } if overlapping.len() == 2
    ));
}

/// Adversarial Test 8:
/// Cross-segment `BackingHint` validation must catch a remap affecting ONLY
/// the second (tail) 4 MiB cell even though the view's start address lies in
/// the untouched first 4 MiB cell.
#[test]
fn adversarial_cross_segment_hint_validation_detects_second_cell_remap() {
    let rt = PrebuildRuntime::new(PageStoreConfig {
        allocate_cpu_storage: true,
        idle_submission_threshold: 16,
    });
    let watch = TestWatch::new(1);
    let mut scratch = PlannerScratch::default();

    let cell1 = SEGMENT_BYTES * 61;
    let cross_addr = cell1 - PAGE_SIZE;
    let cross_len = PAGE_SIZE * 2; // 1 page in cell0, 1 page in cell1

    let cross_seg = rt
        .page_store
        .resolve_segment(cross_addr, cross_len, |b| 0x7000_0000_0000 + b);
    let hint = cross_seg.hint_for(cross_addr).expect("valid cross hint");

    let mut b = TemplateBuilder::new();
    b.record_binding(
        cross_addr,
        cross_len,
        false,
        AccessKind::VertexBuffer,
        Some(hint),
    );
    let tmpl = b.finish();

    // Before remap: hint is valid -> KeepBaked!
    let plan1 = rt.plan_submission(&[Arc::clone(&tmpl)], &watch, None, &mut scratch, |a| {
        0x7000_0000_0000 + a
    });
    assert!(matches!(
        plan1.executions[0].bindings[0],
        BindingResolution::KeepBaked { .. }
    ));

    // Now remap ONLY the page inside cell1 (leaving `cross_addr` in cell0 untouched!).
    rt.on_guest_remap(cell1, PAGE_SIZE);

    // Hint validation MUST detect the mapping_gen change in cell1 and force Rebind!
    let plan2 = rt.plan_submission(&[Arc::clone(&tmpl)], &watch, None, &mut scratch, |a| {
        0x7000_0000_0000 + a
    });
    assert!(
        matches!(
            plan2.executions[0].bindings[0],
            BindingResolution::Rebind {
                reason: RebindReason::MappingChanged,
                ..
            }
        ),
        "tail-cell remap was missed by cross-segment hint validation: {:?}",
        plan2.executions[0].bindings[0]
    );
}

/// Adversarial Test 9 (F-06):
/// Authoritative GPU-written bytes in a page MUST NOT be clobbered with zeros
/// when a concurrent guest remap triggers `PageCopyOutcome::TransientZero`.
#[test]
fn adversarial_transient_zero_preserves_gpu_written_storage() {
    let rt = PrebuildRuntime::new(PageStoreConfig {
        allocate_cpu_storage: true,
        idle_submission_threshold: 16,
    });
    let watch = TestWatch::new(1);
    let mem = CountingGuestMem::new();
    let addr = SEGMENT_BYTES * 60;
    let page = addr / PAGE_SIZE;

    // 1. Initial clean load + GPU write populating authoritative `0xEE` bytes.
    let seg = rt
        .page_store
        .get_or_create_loose_segment(addr, |a| 0x8000_0000_0000 + a);
    let gpu_bytes = vec![0xEEu8; PAGE_SIZE as usize];
    seg.commit_page_refresh(
        0,
        victory_prebuild::FULL_SUBPAGE_MASK,
        1,
        0,
        PageCopyOutcome::Complete,
        Some(&gpu_bytes),
    );
    seg.mark_gpu_written(addr, addr + PAGE_SIZE, seg.id, 7, 7);
    assert_eq!(seg.read_storage(0, 16).unwrap(), vec![0xEEu8; 16]);

    // 2. Concurrent guest remap causes `TransientZero` on the page.
    watch.mark_dirty_range(addr, PAGE_SIZE);
    mem.set_transient(page, true);
    let mut b = TemplateBuilder::new();
    b.record_read(addr, PAGE_SIZE);
    let tmpl = b.finish();
    let mut scratch = PlannerScratch::default();
    let plan = rt.plan_submission(&[Arc::clone(&tmpl)], &watch, None, &mut scratch, |a| {
        0x8000_0000_0000 + a
    });
    let (_committed, (complete, tz, _)) = rt.execute_and_commit(plan, &[tmpl], &mem);
    assert_eq!((complete, tz), (0, 1));

    // Authoritative GPU bytes `0xEE` MUST remain intact (never overwritten with `0x00`),
    // while validity is `TransientZero` so the next clean refresh will re-read.
    assert_eq!(
        seg.read_storage(0, 16).unwrap(),
        vec![0xEEu8; 16],
        "TransientZero overwrote authoritative GPU bytes with zeros (F-06)"
    );
    assert!(matches!(
        seg.page_state(0).unwrap().validity,
        PageValidity::TransientZero { .. }
    ));
}

/// Adversarial Test 10 (F-08):
/// More than 16 smaller cross-spans nested inside a wide covering cross-span
/// MUST NOT truncate lookup or sibling discovery, named buffers MUST be
/// included in sibling discovery, and GPU writes MUST fan out to siblings.
#[test]
fn adversarial_page_store_25_nested_cross_spans_and_named_sibling_gpu_fanout_f08() {
    let rt = PrebuildRuntime::new(PageStoreConfig {
        allocate_cpu_storage: true,
        idle_submission_threshold: 16,
    });
    let watch = TestWatch::new(1);
    let s = SEGMENT_BYTES;

    // Create a wide 30-cell cross-span at cell 100..130.
    let base = s * 100;
    let wide = rt
        .page_store
        .get_or_create_loose_span(base, s * 30, |a| 0x9000_0000_0000 + a);
    assert_eq!(wide.kind, SegmentKind::CanonicalCrossSpan);

    // Insert 25 staggered 2-cell cross-spans starting at cells 101..=125 (beyond former .take(16) cap!).
    for i in 1..=25u64 {
        let _ = rt
            .page_store
            .get_or_create_loose_span(base + s * i, s * 2, |a| 0x9000_0000_0000 + a);
    }

    // Asking inside cell 128 MUST reuse `wide` (not create a duplicate 4 MiB cell!).
    let reused = rt
        .page_store
        .get_or_create_loose_span(base + s * 28 + 0x1000, 4096, |a| 0x9000_0000_0000 + a);
    assert_eq!(
        reused.id, wide.id,
        "25 nested cross-spans truncated covering cross-span lookup (F-08)"
    );

    // Register a named buffer inside cell 128 and verify sibling discovery includes it.
    let named_addr = base + s * 28 + 0x20000;
    let named = rt
        .page_store
        .register_named_buffer(named_addr, PAGE_SIZE, 0xA000_0000_0000);
    let page_idx = named_addr / PAGE_SIZE;
    let sibs_of_wide = rt.page_store.sibling_segments_for_page(page_idx, wide.id);
    assert!(
        sibs_of_wide.iter().any(|seg| seg.id == named.id),
        "named buffer missing from sibling_segments_for_page (F-08)"
    );

    // GPU write targeting `named` MUST fan out `gpu_owner` to overlapping sibling `wide`.
    let mut b = TemplateBuilder::new();
    b.record_gpu_write(
        named_addr,
        PAGE_SIZE,
        WriteKind::GpuShaderUav,
        Some(named.id),
    );
    let tmpl = b.finish();
    let mut scratch = PlannerScratch::default();
    let _plan = rt.plan_submission(&[tmpl], &watch, None, &mut scratch, |a| {
        0x9000_0000_0000 + a
    });
    let wide_local_page = ((named_addr - wide.base_addr) / PAGE_SIZE) as usize;
    assert!(
        wide.page_state(wide_local_page)
            .unwrap()
            .gpu_owner
            .is_some(),
        "GPU write on named buffer failed to fan out gpu_owner to overlapping sibling (F-08)"
    );
}

/// Adversarial Test 11 (F-02, F-03):
/// 1. `on_fence_complete` MUST retire `CoherenceTracker` intervals and in-flight
///    readers even when `LeaseManager::in_flight` is completely empty (F-02).
/// 2. Pending unsubmitted writes (`fence == 0`) MUST NEVER be visible in global
///    `resolve_draw_input_on_queue` (even on the same queue), and `assign_fence`
///    MUST NEVER hijack unrelated `submission_id == 0` entries (F-03).
/// 3. `WriteKind::GpuShaderUav` MUST NEVER return `AliasToWriter` (F-03).
#[test]
fn adversarial_coherence_unconditional_retirement_and_strict_submission_ordering_f02_f03() {
    let rt = PrebuildRuntime::new(PageStoreConfig {
        allocate_cpu_storage: false,
        idle_submission_threshold: 4,
    });
    let writer = victory_prebuild::BackingId(101);
    let default = victory_prebuild::BackingId(202);
    let addr = 0x3000_0000u64;

    // 1. Unsubmitted `fence == 0` write MUST NOT be aliasable globally on the same queue.
    rt.coherence.record_gpu_write_on_queue(
        QueueId::DIRECT,
        addr,
        4096,
        writer,
        addr,
        0x5000_0000,
        0,
        0,
        WriteKind::ExactGpuCopy,
    );
    assert!(
        matches!(
            rt.coherence
                .resolve_draw_input_on_queue(addr, 4096, default, QueueId::DIRECT),
            InputResolution::RequiresSync { .. }
        ),
        "unsubmitted fence==0 write must not alias in global CoherenceTracker (F-03)"
    );
    // `assign_fence(5, 5)` MUST NOT hijack `submission_id == 0` intervals!
    rt.coherence.assign_fence(5, 5);
    assert!(
        matches!(
            rt.coherence
                .resolve_draw_input_on_queue(addr, 4096, default, QueueId::DIRECT),
            InputResolution::RequiresSync { .. }
        ),
        "assign_fence must never hijack submission_id == 0 entries (F-03)"
    );
    rt.coherence.clear();

    // 2. Submitted coarse `GpuShaderUav` MUST conservatively return `RequiresSync`.
    rt.coherence.record_gpu_write_on_queue(
        QueueId::DIRECT,
        addr,
        4096,
        writer,
        addr,
        0x5000_0000,
        12,
        12,
        WriteKind::GpuShaderUav,
    );
    assert!(
        matches!(
            rt.coherence
                .resolve_draw_input_on_queue(addr, 4096, default, QueueId::DIRECT),
            InputResolution::RequiresSync { .. }
        ),
        "WriteKind::GpuShaderUav must conservatively return RequiresSync (F-03)"
    );

    // 3. Register an in-flight reader and retire with `LeaseManager::in_flight` EMPTY (F-02).
    rt.coherence
        .register_in_flight_reader(QueueId::DIRECT, 12, addr, 4096);
    assert_eq!(rt.leases.in_flight_count(), 0);
    assert_eq!(rt.coherence.active_interval_count(), 1);
    assert_eq!(rt.coherence.active_reader_count(), 1);

    let _ = rt.on_fence_complete(12, false);
    assert_eq!(
        rt.coherence.active_interval_count(),
        0,
        "on_fence_complete must retire CoherenceTracker even when LeaseManager::in_flight is empty (F-02)"
    );
    assert_eq!(
        rt.coherence.active_reader_count(),
        0,
        "on_fence_complete must retire in-flight readers unconditionally (F-02)"
    );
}
