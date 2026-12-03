//! Comprehensive regression test suite for VictoryX Prebuilding Architecture v2.
//!
//! Covers:
//! 1. Memory ownership, fence-scoped leases, and zero idle retention by closed command lists.
//! 2. Repeated command-list execution (concurrent-safe vs serialized shared-target).
//! 3. Overlapping memory windows and 0% page-copy duplication (plus 4 KiB subpage masks).
//! 4. Resource aliasing (same-list multi-copy, cross-list GPU producer -> draw, partial
//!    overwrite sync detection, CPU-after-GPU interval splitting, remap invalidation).
//! 5. Multi-threaded concurrent readers, planners, remappers, and fence retirement.
//! 6. Dynamic draw inputs: isolated submit-time snapshots (async ring overwrite safety)
//!    and `TransientZero` non-caching protection against permanent geometry corruption.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;

use victory_prebuild::{
    AccessKind, BindingResolution, GuestMemoryReader, PAGE_SIZE, PageCopyOutcome, PageStoreConfig,
    PageValidity, PlannerScratch, PrebuildRuntime, RebindReason, ReplayCapability, SEGMENT_BYTES,
    SubmitSnapshot, TemplateBuilder, WriteKind, WriteWatchSource, canonical_loose_span,
};

struct MockWatch {
    asking: AtomicU64,
    dirty: RwLock<HashMap<u64, u64>>,
}

impl MockWatch {
    fn new(initial: u64) -> Self {
        Self {
            asking: AtomicU64::new(initial),
            dirty: RwLock::new(HashMap::new()),
        }
    }

    fn mark_dirty(&self, page_idx: u64) -> u64 {
        let gen_now = self.asking.fetch_add(1, Ordering::AcqRel) + 1;
        self.dirty.write().unwrap().insert(page_idx, gen_now);
        gen_now
    }

    fn advance(&self) -> u64 {
        self.asking.fetch_add(1, Ordering::AcqRel) + 1
    }
}

impl WriteWatchSource for MockWatch {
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

struct MockGuestMemory {
    pages: RwLock<HashMap<u64, Vec<u8>>>,
    unmapped_pages: RwLock<HashMap<u64, bool>>,
    copy_calls: AtomicU64,
}

impl MockGuestMemory {
    fn new() -> Self {
        Self {
            pages: RwLock::new(HashMap::new()),
            unmapped_pages: RwLock::new(HashMap::new()),
            copy_calls: AtomicU64::new(0),
        }
    }

    fn fill_page(&self, page_idx: u64, byte: u8) {
        self.pages
            .write()
            .unwrap()
            .insert(page_idx, vec![byte; PAGE_SIZE as usize]);
        self.unmapped_pages.write().unwrap().remove(&page_idx);
    }

    fn set_unmapped(&self, page_idx: u64, unmapped: bool) {
        if unmapped {
            self.unmapped_pages.write().unwrap().insert(page_idx, true);
        } else {
            self.unmapped_pages.write().unwrap().remove(&page_idx);
        }
    }

    fn copies(&self) -> u64 {
        self.copy_calls.load(Ordering::Relaxed)
    }
}

impl GuestMemoryReader for MockGuestMemory {
    fn read_page(&self, page_idx: u64, dst: &mut [u8]) -> PageCopyOutcome {
        self.copy_calls.fetch_add(1, Ordering::Relaxed);
        if self
            .unmapped_pages
            .read()
            .unwrap()
            .get(&page_idx)
            .copied()
            .unwrap_or(false)
        {
            dst.fill(0);
            return PageCopyOutcome::TransientZero;
        }
        if let Some(src) = self.pages.read().unwrap().get(&page_idx) {
            dst.copy_from_slice(&src[..dst.len()]);
        } else {
            dst.fill(0xAA);
        }
        PageCopyOutcome::Complete
    }
}

fn mock_gpu_va(base: u64) -> u64 {
    0x1000_0000_0000 + base
}

/// Regression 1: Closed command templates hold ZERO strong leases on backing
/// segments after their submission fence retires. Idle segments are reclaimed
/// completely while the closed template stays alive and cleanly rebinds on
/// re-execution.
#[test]
fn closed_templates_retain_zero_backing_leases_and_rebind_after_eviction() {
    let rt = PrebuildRuntime::new(PageStoreConfig {
        allocate_cpu_storage: true,
        idle_submission_threshold: 2,
    });
    let watch = MockWatch::new(10);
    let mem = MockGuestMemory::new();
    let guest_addr = 0x0040_0000u64; // 4 MiB aligned
    let page_idx = guest_addr / PAGE_SIZE;
    mem.fill_page(page_idx, 0x5A);

    // Record a closed template holding only a weak BackingHint.
    let seg_initial = rt
        .page_store
        .get_or_create_loose_segment(guest_addr, mock_gpu_va);
    let hint = seg_initial.hint_for(guest_addr + 256).unwrap();
    let mut b = TemplateBuilder::new();
    b.record_binding(
        guest_addr + 256,
        4096,
        false,
        AccessKind::VertexBuffer,
        Some(hint),
    );
    let tmpl = b.finish();
    // Drop our local Arc; the template MUST NOT keep the segment leased.
    drop(seg_initial);
    assert_eq!(rt.page_store.metrics().active_leased_segments, 0);

    let mut scratch = PlannerScratch::default();
    let plan1 = rt.plan_submission(
        &[Arc::clone(&tmpl)],
        &watch,
        None,
        &mut scratch,
        mock_gpu_va,
    );
    assert_eq!(rt.page_store.metrics().active_leased_segments, 1);
    assert!(matches!(
        plan1.executions[0].bindings[0],
        BindingResolution::KeepBaked { .. }
    ));
    let (committed1, _) = rt.execute_and_commit(plan1, &[Arc::clone(&tmpl)], &mem);

    // While fence 1 is in flight, reclaim_idle MUST NOT evict the leased segment!
    let (reclaimed_while_flying, _) = rt.page_store.reclaim_idle(committed1.submission_id + 100);
    assert_eq!(reclaimed_while_flying, 0);
    assert_eq!(rt.page_store.metrics().live_loose_segments, 1);

    // Retire fence 1: active leases drop to 0 immediately even though `tmpl` is still alive!
    let (leases_released, _, _) = rt.on_fence_complete(committed1.fence, false);
    assert_eq!(leases_released, 1);
    assert_eq!(rt.page_store.metrics().active_leased_segments, 0);

    // Advance past idle threshold: segment is evicted even though `tmpl` was never reset!
    let (evicted, freed_bytes) = rt.page_store.reclaim_idle(committed1.submission_id + 2);
    assert_eq!(evicted, 1);
    assert_eq!(freed_bytes, SEGMENT_BYTES);
    assert_eq!(rt.page_store.metrics().live_loose_segments, 0);

    // Re-execute the exact same closed template after eviction: it cleanly rebinds!
    mem.fill_page(page_idx, 0x7E);
    let plan2 = rt.plan_submission(
        &[Arc::clone(&tmpl)],
        &watch,
        None,
        &mut scratch,
        mock_gpu_va,
    );
    assert_eq!(plan2.executions[0].rebound_count, 1);
    assert!(matches!(
        plan2.executions[0].bindings[0],
        BindingResolution::Rebind {
            reason: RebindReason::BackingEvicted,
            ..
        }
    ));
    let (committed2, (copied, _, _)) = rt.execute_and_commit(plan2, &[Arc::clone(&tmpl)], &mem);
    assert_eq!(copied, 1);

    let seg_new = rt
        .page_store
        .get_or_create_loose_segment(guest_addr, mock_gpu_va);
    assert_eq!(seg_new.read_storage(256, 16).unwrap(), vec![0x7E; 16]);
    rt.on_fence_complete(committed2.fence, false);
}

/// Regression 2: Repeated execution of the same closed command template works
/// concurrently without stalls for `ConcurrentSafe` templates, and strictly
/// enforces fence ordering for `SerializedSharedTarget` templates.
#[test]
fn repeated_command_list_execution_concurrent_and_serialized_modes() {
    let rt = PrebuildRuntime::new(PageStoreConfig {
        allocate_cpu_storage: true,
        idle_submission_threshold: 4,
    });
    let watch = MockWatch::new(1);
    let mem = MockGuestMemory::new();
    let guest_addr = 0x0080_0000u64;
    mem.fill_page(guest_addr / PAGE_SIZE, 0x33);

    // A) Concurrent-safe template executed 3x in ONE submission + overlapping 2nd submission.
    let mut b = TemplateBuilder::new();
    b.record_binding(guest_addr, 8192, false, AccessKind::VertexBuffer, None);
    let concurrent_tmpl = b.finish();
    assert_eq!(
        concurrent_tmpl.replay_capability,
        ReplayCapability::ConcurrentSafe
    );

    let mut scratch = PlannerScratch::default();
    let batch = vec![
        Arc::clone(&concurrent_tmpl),
        Arc::clone(&concurrent_tmpl),
        Arc::clone(&concurrent_tmpl),
    ];
    let plan1 = rt.plan_submission(&batch, &watch, None, &mut scratch, mock_gpu_va);
    assert_eq!(plan1.concurrent_replays, 2);
    assert_eq!(plan1.serialized_replays, 0);
    // All 3 executions must receive distinct ephemeral slots (no scratch collision!).
    let slots1: Vec<_> = plan1.executions.iter().map(|e| e.ephemeral_slot).collect();
    assert_ne!(slots1[0], slots1[1]);
    assert_ne!(slots1[1], slots1[2]);
    assert_ne!(slots1[0], slots1[2]);
    assert!(
        plan1
            .executions
            .iter()
            .all(|e| e.required_prior_fence.is_none())
    );
    // Even though 3 copies of the template touch the same page, it is refreshed ONLY ONCE!
    assert_eq!(plan1.refresh_jobs.len(), 1);
    let (c1, _) = rt.execute_and_commit(plan1, &batch, &mem);

    // Overlapping second submission while submission 1 is still in flight: still zero stalls!
    let plan2 = rt.plan_submission(
        &[Arc::clone(&concurrent_tmpl)],
        &watch,
        None,
        &mut scratch,
        mock_gpu_va,
    );
    assert!(plan2.executions[0].required_prior_fence.is_none());
    assert!(!slots1.contains(&plan2.executions[0].ephemeral_slot));
    let (c2, _) = rt.execute_and_commit(plan2, &[Arc::clone(&concurrent_tmpl)], &mem);

    // Retiring fence 1 frees 3 ephemeral slots; fence 2 still holds 1.
    rt.on_fence_complete(c1.fence, false);
    assert_eq!(rt.slot_pool.available_count(), 3);
    rt.on_fence_complete(c2.fence, false);
    assert_eq!(rt.slot_pool.available_count(), 4);

    // B) Serialized template (fixed readback target) must require prior fence!
    let mut sb = TemplateBuilder::new();
    sb.record_read(guest_addr, 4096);
    sb.mark_fixed_readback();
    let serial_tmpl = sb.finish();
    assert_eq!(
        serial_tmpl.replay_capability,
        ReplayCapability::SerializedSharedTarget
    );

    let sp1 = rt.plan_submission(
        &[Arc::clone(&serial_tmpl)],
        &watch,
        None,
        &mut scratch,
        mock_gpu_va,
    );
    assert_eq!(sp1.executions[0].required_prior_fence, None);
    let (sc1, _) = rt.execute_and_commit(sp1, &[Arc::clone(&serial_tmpl)], &mem);

    let sp2 = rt.plan_submission(
        &[Arc::clone(&serial_tmpl)],
        &watch,
        None,
        &mut scratch,
        mock_gpu_va,
    );
    assert_eq!(sp2.serialized_replays, 1);
    assert_eq!(sp2.executions[0].required_prior_fence, Some(sc1.fence));
    let (sc2, _) = rt.execute_and_commit(sp2, &[Arc::clone(&serial_tmpl)], &mem);
    rt.on_fence_complete(sc2.fence, false);
}

/// Regression 3: Overlapping sized views, lengthless root-view tails, and
/// multi-list refreshes share one canonical 4 MiB segment with 0% overlap and
/// 0% duplicate page copies, while tracking 4 KiB subpage bitmasks accurately.
#[test]
fn overlapping_views_zero_duplication_and_subpage_tracking() {
    let rt = PrebuildRuntime::new(PageStoreConfig {
        allocate_cpu_storage: true,
        idle_submission_threshold: 4,
    });
    let watch = MockWatch::new(1);
    let mem = MockGuestMemory::new();
    let cell_base = 0x0100_0000u64; // 16 MiB
    for p in 0..8u64 {
        mem.fill_page(cell_base / PAGE_SIZE + p, (0x10 + p) as u8);
    }

    // Verify canonical loose span maps sized views and lengthless root tails to the same 4 MiB cell.
    assert_eq!(
        canonical_loose_span(cell_base + 0x1000, cell_base + 0x5000),
        (cell_base, SEGMENT_BYTES)
    );
    assert_eq!(
        canonical_loose_span(cell_base + 0x8_0000, cell_base + 0x8_0001),
        (cell_base, SEGMENT_BYTES)
    );

    // 8 templates touching overlapping pages inside the same 4 MiB cell.
    let mut templates = Vec::new();
    for i in 0..8u64 {
        let mut b = TemplateBuilder::new();
        // Overlapping reads across pages 0..4 plus unique tail page `i`.
        b.record_read(cell_base, 4 * PAGE_SIZE);
        b.record_read(cell_base + i * PAGE_SIZE, PAGE_SIZE);
        templates.push(b.finish());
    }

    let mut scratch = PlannerScratch::default();
    let plan = rt.plan_submission(&templates, &watch, None, &mut scratch, mock_gpu_va);
    // 16 raw refresh steps folded into exactly 8 unique canonical pages!
    assert_eq!(plan.unique_pages_inspected, 8);
    assert_eq!(plan.refresh_jobs.len(), 8);
    let (c1, (copied, _, _)) = rt.execute_and_commit(plan, &templates, &mem);
    assert_eq!(copied, 8);
    assert_eq!(
        mem.copies(),
        8,
        "each dirty page must be copied exactly once"
    );

    let metrics = rt.page_store.metrics();
    assert_eq!(metrics.live_loose_segments, 1);
    assert_eq!(metrics.overlap_bytes, 0);

    // Second submission with no writes: 0 copies!
    let plan2 = rt.plan_submission(&templates, &watch, None, &mut scratch, mock_gpu_va);
    assert_eq!(plan2.refresh_jobs.len(), 0);
    let (c2, (copied2, _, _)) = rt.execute_and_commit(plan2, &templates, &mem);
    assert_eq!(copied2, 0);
    assert_eq!(mem.copies(), 8);

    // Dirty only page 2: exactly 1 page copied across all 8 templates!
    watch.mark_dirty(cell_base / PAGE_SIZE + 2);
    mem.fill_page(cell_base / PAGE_SIZE + 2, 0xEE);
    let plan3 = rt.plan_submission(&templates, &watch, None, &mut scratch, mock_gpu_va);
    assert_eq!(plan3.refresh_jobs.len(), 1);
    assert_eq!(plan3.refresh_jobs[0].page_idx, cell_base / PAGE_SIZE + 2);
    let (c3, (copied3, _, _)) = rt.execute_and_commit(plan3, &templates, &mem);
    assert_eq!(copied3, 1);
    assert_eq!(mem.copies(), 9);

    rt.on_fence_complete(c1.fence.max(c2.fence).max(c3.fence), false);

    // Verify partial 4 KiB subpage mask tracking on a fresh page (page 10).
    let partial_addr = cell_base + 10 * PAGE_SIZE;
    mem.fill_page(partial_addr / PAGE_SIZE, 0xAB);
    let mut b_lo = TemplateBuilder::new();
    b_lo.record_read(partial_addr, 4096); // subpage 0 only
    let t_lo = b_lo.finish();
    let p_lo = rt.plan_submission(
        &[Arc::clone(&t_lo)],
        &watch,
        None,
        &mut scratch,
        mock_gpu_va,
    );
    assert_eq!(p_lo.refresh_jobs.len(), 1);
    assert_eq!(p_lo.refresh_jobs[0].subpage_mask, 0x0001);
    let (c_lo, _) = rt.execute_and_commit(p_lo, &[Arc::clone(&t_lo)], &mem);

    // Reading subpage 1 of the same 64 KiB page MUST still trigger a refresh!
    let mut b_hi = TemplateBuilder::new();
    b_hi.record_read(partial_addr + 4096, 4096); // subpage 1
    let t_hi = b_hi.finish();
    let p_hi = rt.plan_submission(
        &[Arc::clone(&t_hi)],
        &watch,
        None,
        &mut scratch,
        mock_gpu_va,
    );
    assert_eq!(p_hi.refresh_jobs.len(), 1);
    assert_eq!(p_hi.refresh_jobs[0].subpage_mask, 0x0002);
    let (c_hi, _) = rt.execute_and_commit(p_hi, &[Arc::clone(&t_hi)], &mem);

    // Reading both subpages 0 and 1 together is now completely satisfied!
    let mut b_both = TemplateBuilder::new();
    b_both.record_read(partial_addr, 8192);
    let t_both = b_both.finish();
    let p_both = rt.plan_submission(
        &[Arc::clone(&t_both)],
        &watch,
        None,
        &mut scratch,
        mock_gpu_va,
    );
    assert_eq!(p_both.refresh_jobs.len(), 0);
    let (c_both, _) = rt.execute_and_commit(p_both, &[Arc::clone(&t_both)], &mem);
    rt.on_fence_complete(c_lo.fence.max(c_hi.fence).max(c_both.fence), false);
}

/// Regression 4: Resource aliasing across multiple in-list GPU copies,
/// cross-list GPU compute/copy producers -> draw consumers, partial overwrite
/// sync detection, CPU-after-GPU interval splitting, and remap invalidation.
#[test]
fn resource_aliasing_multi_copy_cross_list_partial_cpu_split_and_remap() {
    let rt = PrebuildRuntime::new(PageStoreConfig {
        allocate_cpu_storage: true,
        idle_submission_threshold: 4,
    });
    let watch = MockWatch::new(1);
    let mem = MockGuestMemory::new();

    // Named writer buffers overlapping two distinct ranges in the same 4 MiB loose cell.
    let base = 0x0200_0000u64;
    let writer_a = rt
        .page_store
        .register_named_buffer(base + 0x1000, 0x1000, 0xAAAA_0000);
    let writer_b = rt
        .page_store
        .register_named_buffer(base + 0x4000, 0x1000, 0xBBBB_0000);
    let writer_c = rt
        .page_store
        .register_named_buffer(base + 0x8000, 0x1000, 0xCCCC_0000);
    let loose_default = rt.page_store.get_or_create_loose_segment(base, mock_gpu_va);

    // List 1 produces TWO disjoint exact GPU copies (`writer_a`, `writer_c`)
    // plus a coarse shader UAV write (`writer_b`).
    // (Legacy `host/draw_inputs.rs` only stored one `latest: Option<ExactWrite>`,
    // losing writer_a as soon as another copy was recorded.)
    let mut prod = TemplateBuilder::new();
    prod.record_gpu_write(
        base + 0x1000,
        0x1000,
        WriteKind::ExactGpuCopy,
        Some(writer_a.id),
    );
    prod.record_gpu_write(
        base + 0x4000,
        0x1000,
        WriteKind::GpuShaderUav,
        Some(writer_b.id),
    );
    prod.record_gpu_write(
        base + 0x8000,
        0x1000,
        WriteKind::ExactGpuCopy,
        Some(writer_c.id),
    );
    let list_producer = prod.finish();

    // List 2 (a separate command list!) draws using:
    // - slot 0: vertex buffer inside writer_a
    // - slot 1: indirect args inside writer_b (coarse UAV -> RequiresSync!)
    // - slot 2: vertex buffer partially overlapping writer_a (0x1800..0x2800 -> partial!)
    let mut cons = TemplateBuilder::new();
    cons.record_binding(
        base + 0x1000,
        0x800,
        false,
        AccessKind::VertexBuffer,
        loose_default.hint_for(base + 0x1000),
    );
    cons.record_binding(
        base + 0x4200,
        0x400,
        false,
        AccessKind::IndirectArgs,
        loose_default.hint_for(base + 0x4200),
    );
    cons.record_binding(
        base + 0x1800,
        0x1000, // extends past writer_a end (0x2000)!
        false,
        AccessKind::VertexBuffer,
        loose_default.hint_for(base + 0x1800),
    );
    let list_consumer = cons.finish();

    let mut scratch = PlannerScratch::default();
    let batch = vec![Arc::clone(&list_producer), Arc::clone(&list_consumer)];
    let plan = rt.plan_submission(&batch, &watch, None, &mut scratch, mock_gpu_va);

    // Exact GPU copies (`writer_a` and `writer_c`) both alias cleanly, while
    // coarse `GpuShaderUav` (`writer_b`) conservatively returns `RequiresSync` (F-03).
    let res_a = rt
        .coherence
        .resolve_draw_input(base + 0x1000, 0x800, loose_default.id);
    assert!(matches!(
        res_a,
        victory_prebuild::InputResolution::AliasToWriter(w) if w.backing_id == writer_a.id
    ));
    let res_c = rt
        .coherence
        .resolve_draw_input(base + 0x8200, 0x400, loose_default.id);
    assert!(matches!(
        res_c,
        victory_prebuild::InputResolution::AliasToWriter(w) if w.backing_id == writer_c.id
    ));
    let res_b = rt
        .coherence
        .resolve_draw_input(base + 0x4200, 0x400, loose_default.id);
    assert!(matches!(
        res_b,
        victory_prebuild::InputResolution::RequiresSync { ref overlapping }
            if overlapping.len() == 1 && overlapping[0].backing_id == writer_b.id
    ));
    let res_partial = rt
        .coherence
        .resolve_draw_input(base + 0x1800, 0x1000, loose_default.id);
    assert!(matches!(
        res_partial,
        victory_prebuild::InputResolution::RequiresSync { .. }
    ));
    assert!(matches!(
        plan.executions[1].bindings[2],
        BindingResolution::SyncRequired { .. }
    ));

    let (c1, _) = rt.execute_and_commit(plan, &batch, &mem);

    // CPU copy overwrites the middle of writer_a [0x1400, 0x1800):
    // interval splits cleanly into [0x1000, 0x1400) and [0x1800, 0x2000), while middle is UseDefault!
    rt.coherence.record_cpu_overwrite(base + 0x1400, 0x400);
    assert!(matches!(
        rt.coherence
            .resolve_draw_input(base + 0x1000, 0x400, loose_default.id),
        victory_prebuild::InputResolution::AliasToWriter(w) if w.backing_id == writer_a.id
    ));
    assert_eq!(
        rt.coherence
            .resolve_draw_input(base + 0x1400, 0x400, loose_default.id),
        victory_prebuild::InputResolution::UseDefault
    );
    assert!(matches!(
        rt.coherence
            .resolve_draw_input(base + 0x1800, 0x800, loose_default.id),
        victory_prebuild::InputResolution::AliasToWriter(w) if w.backing_id == writer_a.id
    ));

    // Guest remap over writer_b invalidates writer_b immediately!
    rt.on_guest_remap(base + 0x4000, 0x1000);
    assert_eq!(
        rt.coherence
            .resolve_draw_input(base + 0x4200, 0x400, loose_default.id),
        victory_prebuild::InputResolution::UseDefault
    );

    // Retiring c1's fence clears all completed GPU write intervals.
    rt.on_fence_complete(c1.fence, false);
    assert_eq!(rt.coherence.active_interval_count(), 0);
}

/// Regression 5: Multi-threaded stress test with concurrent template readers,
/// submission planners, remappers, evictors, and fence retirement.
#[test]
fn concurrent_readers_remappers_and_fence_retirement_stress() {
    let rt = Arc::new(PrebuildRuntime::new(PageStoreConfig {
        allocate_cpu_storage: true,
        idle_submission_threshold: 2,
    }));
    let watch = Arc::new(MockWatch::new(1));
    let mem = Arc::new(MockGuestMemory::new());
    let base = 0x0400_0000u64;
    for p in 0..32u64 {
        mem.fill_page(base / PAGE_SIZE + p, (p as u8).wrapping_mul(7));
    }

    // Build shared reusable templates across 4 segments.
    let templates: Arc<Vec<_>> = Arc::new(
        (0..8u64)
            .map(|i| {
                let addr = base + (i % 4) * SEGMENT_BYTES + (i * 2) * PAGE_SIZE;
                let mut b = TemplateBuilder::new();
                b.record_binding(addr, 2 * PAGE_SIZE, false, AccessKind::VertexBuffer, None);
                b.record_binding(addr + PAGE_SIZE, 4096, false, AccessKind::IndexBuffer, None);
                b.finish()
            })
            .collect(),
    );

    let stop = Arc::new(AtomicBool::new(false));
    let max_fence = Arc::new(AtomicU64::new(0));
    let retire_lock = Arc::new(Mutex::new(()));

    let mut handles = Vec::new();
    // 6 concurrent planner/reader threads
    for tid in 0..6u64 {
        let rt = Arc::clone(&rt);
        let watch = Arc::clone(&watch);
        let mem = Arc::clone(&mem);
        let templates = Arc::clone(&templates);
        let max_fence = Arc::clone(&max_fence);
        handles.push(thread::spawn(move || {
            let mut scratch = PlannerScratch::default();
            for round in 0..60u64 {
                let idx = ((tid + round) as usize) % templates.len();
                let batch = vec![
                    Arc::clone(&templates[idx]),
                    Arc::clone(&templates[(idx + 1) % templates.len()]),
                ];
                let plan = rt.plan_submission(&batch, &*watch, None, &mut scratch, mock_gpu_va);
                let (committed, _) = rt.execute_and_commit(plan, &batch, &*mem);
                max_fence.fetch_max(committed.fence, Ordering::AcqRel);
            }
        }));
    }

    // 1 remapper + dirtying thread
    {
        let rt = Arc::clone(&rt);
        let watch = Arc::clone(&watch);
        let stop = Arc::clone(&stop);
        handles.push(thread::spawn(move || {
            let mut step = 0u64;
            while !stop.load(Ordering::Acquire) {
                let seg_off = (step % 4) * SEGMENT_BYTES;
                let page_off = (step % 8) * PAGE_SIZE;
                if step.is_multiple_of(3) {
                    rt.on_guest_remap(base + seg_off + page_off, PAGE_SIZE);
                } else {
                    watch.mark_dirty((base + seg_off + page_off) / PAGE_SIZE);
                }
                step += 1;
                thread::yield_now();
            }
        }));
    }

    // 1 relay fence-retirement + idle-reclamation thread
    {
        let rt = Arc::clone(&rt);
        let stop = Arc::clone(&stop);
        let max_fence = Arc::clone(&max_fence);
        let retire_lock = Arc::clone(&retire_lock);
        handles.push(thread::spawn(move || {
            while !stop.load(Ordering::Acquire) {
                let f = max_fence.load(Ordering::Acquire);
                if f > 0 {
                    let _g = retire_lock.lock().unwrap();
                    rt.on_fence_complete(f, true);
                }
                thread::yield_now();
            }
        }));
    }

    // Wait for all 6 planner threads to finish.
    for h in handles.drain(..6) {
        h.join().unwrap();
    }
    stop.store(true, Ordering::Release);
    for h in handles {
        h.join().unwrap();
    }

    // Final fence retirement: ZERO leases left, ZERO overlap bytes!
    let final_fence = max_fence.load(Ordering::Acquire);
    rt.on_fence_complete(final_fence, false);
    assert_eq!(rt.leases.in_flight_count(), 0);
    let metrics = rt.page_store.metrics();
    assert_eq!(metrics.active_leased_segments, 0);
    assert_eq!(metrics.overlap_bytes, 0);
    assert!(rt.stats().submissions_planned >= 360);
}

/// Regression 6: Dynamic draw inputs under async submit (isolated submit-time
/// snapshots prevent ring overwrites without poisoning PageStore) AND
/// `TransientZero` protection prevents permanent caching of unmapped remap zeros.
#[test]
fn dynamic_draw_inputs_isolated_snapshots_and_transient_zero_recovery() {
    let rt = PrebuildRuntime::new(PageStoreConfig {
        allocate_cpu_storage: true,
        idle_submission_threshold: 4,
    });
    let watch = MockWatch::new(1);
    let mem = MockGuestMemory::new();
    let ring_addr = 0x0800_0000u64;
    let ring_page = ring_addr / PAGE_SIZE;

    let mut b = TemplateBuilder::new();
    b.record_binding(ring_addr, 4096, false, AccessKind::VertexBuffer, None);
    let tmpl = b.finish();
    let mut scratch = PlannerScratch::default();

    // Part A: Post-submit CPU ring overwrite isolation.
    // At ExecuteCommandLists for frame 1, guest memory holds 0x11 -> captured in SubmitSnapshot.
    let mut snap_frame1 = SubmitSnapshot::new(1, watch.advance());
    snap_frame1.capture_page(ring_page, Arc::from(vec![0x11u8; PAGE_SIZE as usize]));

    // Before frame 1 is prepared on the async lane, title overwrites guest memory with frame 2's 0x22!
    mem.fill_page(ring_page, 0x22);
    watch.mark_dirty(ring_page);

    // Frame 1 prepares using its isolated SubmitSnapshot: receives 0x11 without poisoning canonical PageStore!
    let plan1 = rt.plan_submission(
        &[Arc::clone(&tmpl)],
        &watch,
        Some(&snap_frame1),
        &mut scratch,
        mock_gpu_va,
    );
    assert_eq!(plan1.refresh_jobs.len(), 1);
    assert_eq!(
        plan1.refresh_jobs[0].isolated_snapshot.as_deref().unwrap()[0],
        0x11
    );
    let (c1, (copied1, _, from_snap1)) = rt.execute_and_commit(plan1, &[Arc::clone(&tmpl)], &mem);
    assert_eq!(copied1, 0);
    assert_eq!(from_snap1, 1);

    // Frame 2 prepares normally without snapshot: canonical page is NOT poisoned with 0x11,
    // so it copies frame 2's real 0x22 bytes!
    let plan2 = rt.plan_submission(
        &[Arc::clone(&tmpl)],
        &watch,
        None,
        &mut scratch,
        mock_gpu_va,
    );
    assert_eq!(plan2.refresh_jobs.len(), 1);
    let (c2, (copied2, _, _)) = rt.execute_and_commit(plan2, &[Arc::clone(&tmpl)], &mem);
    assert_eq!(copied2, 1);
    let seg = rt
        .page_store
        .get_or_create_loose_segment(ring_addr, mock_gpu_va);
    assert_eq!(seg.read_storage(0, 16).unwrap(), vec![0x22; 16]);
    rt.on_fence_complete(c1.fence.max(c2.fence), false);

    // Part B: TransientZero protection on a page temporarily unmapped during a remap.
    let remap_addr = 0x0840_0000u64;
    let remap_page = remap_addr / PAGE_SIZE;
    mem.set_unmapped(remap_page, true);

    let mut b2 = TemplateBuilder::new();
    b2.record_binding(remap_addr, 4096, false, AccessKind::VertexBuffer, None);
    let tmpl2 = b2.finish();

    let p_zero = rt.plan_submission(
        &[Arc::clone(&tmpl2)],
        &watch,
        None,
        &mut scratch,
        mock_gpu_va,
    );
    let (c_zero, (comp_z, tz_z, _)) = rt.execute_and_commit(p_zero, &[Arc::clone(&tmpl2)], &mem);
    assert_eq!(comp_z, 0);
    assert_eq!(tz_z, 1);

    let seg2 = rt
        .page_store
        .get_or_create_loose_segment(remap_addr, mock_gpu_va);
    assert!(matches!(
        seg2.page_state(0).unwrap().validity,
        PageValidity::TransientZero { .. }
    ));

    // Page becomes mapped with real geometry 0x99 — WITHOUT any new write-watch event!
    mem.fill_page(remap_page, 0x99);
    let p_recover = rt.plan_submission(
        &[Arc::clone(&tmpl2)],
        &watch,
        None,
        &mut scratch,
        mock_gpu_va,
    );
    assert_eq!(
        p_recover.refresh_jobs.len(),
        1,
        "TransientZero page MUST NOT be cached fresh and must re-read automatically!"
    );
    let (c_rec, (comp_r, tz_r, _)) = rt.execute_and_commit(p_recover, &[Arc::clone(&tmpl2)], &mem);
    assert_eq!(comp_r, 1);
    assert_eq!(tz_r, 0);
    assert_eq!(seg2.read_storage(0, 16).unwrap(), vec![0x99; 16]);
    rt.on_fence_complete(c_zero.fence.max(c_rec.fence), false);
}

/// Regression 7: Randomized property test verifying `coalesce_page_ranges`
/// matches a brute-force per-page/per-subpage bitmask oracle across 2,000
/// random overlapping and disjoint guest byte ranges.
#[test]
fn coalesce_page_ranges_matches_brute_force_subpage_oracle() {
    use victory_prebuild::{CanonicalPageRange, coalesce_page_ranges, subpage_mask_for_range};

    let mut seed = 0x5eed_cafe_1234_5678u64;
    let mut next = |bound: u64| -> u64 {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) % bound
    };

    for round in 0..2000 {
        let count = 1 + next(20) as usize;
        let mut ranges = Vec::with_capacity(count);
        let mut oracle: HashMap<u64, u16> = HashMap::new();
        for _ in 0..count {
            let from = 0x10_0000 + next(16 * PAGE_SIZE);
            let len = 1 + next(3 * PAGE_SIZE);
            let to = from + len;
            let r = CanonicalPageRange::from_guest_bytes(from, to).unwrap();
            ranges.push(r);
            let first_p = from / PAGE_SIZE;
            let last_p = (to - 1) / PAGE_SIZE;
            for p in first_p..=last_p {
                let mask = subpage_mask_for_range(p, from, to);
                *oracle.entry(p).or_insert(0) |= mask;
            }
        }
        let coalesced = coalesce_page_ranges(ranges);
        // Verify sorted, non-overlapping invariant.
        for pair in coalesced.windows(2) {
            assert!(
                pair[0].end_page <= pair[1].first_page,
                "round {round}: overlapping coalesced ranges {pair:?}"
            );
        }
        // Verify every page/subpage required by the oracle is covered.
        let mut got: HashMap<u64, u16> = HashMap::new();
        for r in &coalesced {
            for p in r.first_page..r.end_page {
                *got.entry(p).or_insert(0) |= r.mask_for_page(p);
            }
        }
        assert_eq!(
            got.len(),
            oracle.len(),
            "round {round}: exact same set of 64 KiB pages must be covered"
        );
        for (p, want_mask) in &oracle {
            let got_mask = got.get(p).copied().unwrap_or(0);
            assert_eq!(
                got_mask & want_mask,
                *want_mask,
                "round {round} page {p}: coalesced mask {got_mask:#x} missed subpages of {want_mask:#x}"
            );
        }
    }
}

/// Regression 8: Overflow-safe address arithmetic and cross-submission GPU
/// write persistence across multiple submissions until the producing fence lands.
#[test]
fn overflow_bounds_and_cross_submission_coherence_persistence() {
    let rt = PrebuildRuntime::new(PageStoreConfig {
        allocate_cpu_storage: true,
        idle_submission_threshold: 4,
    });
    let watch = MockWatch::new(1);
    let mem = MockGuestMemory::new();

    // Overflowing guest ranges must never panic or wrap around.
    let seg_default = rt
        .page_store
        .get_or_create_loose_segment(0x0040_0000, mock_gpu_va);
    assert_eq!(
        rt.coherence
            .resolve_draw_input(u64::MAX - 4, 16, seg_default.id),
        victory_prebuild::InputResolution::UseDefault
    );
    assert_eq!(
        rt.coherence
            .resolve_draw_input(0x0040_0000, 0, seg_default.id),
        victory_prebuild::InputResolution::UseDefault
    );

    // Submission 1a: compute shader UAV write has unknown byte-level coverage ->
    // MUST conservatively return `RequiresSync` (NEVER `AliasToWriter`, F-03).
    let skin_addr = 0x0C00_0000u64;
    let skin_buf = rt
        .page_store
        .register_named_buffer(skin_addr, 0x2000, 0xDEAD_0000);
    let loose_skin = rt
        .page_store
        .get_or_create_loose_segment(skin_addr, mock_gpu_va);

    let mut b_sub1 = TemplateBuilder::new();
    b_sub1.record_gpu_write(
        skin_addr,
        0x2000,
        WriteKind::GpuShaderUav,
        Some(skin_buf.id),
    );
    let tmpl_sub1 = b_sub1.finish();

    let mut scratch = PlannerScratch::default();
    let p1 = rt.plan_submission(
        &[Arc::clone(&tmpl_sub1)],
        &watch,
        None,
        &mut scratch,
        mock_gpu_va,
    );
    let (c1, _) = rt.execute_and_commit(p1, &[Arc::clone(&tmpl_sub1)], &mem);

    let res_uav = rt
        .coherence
        .resolve_draw_input(skin_addr + 0x400, 0x800, loose_skin.id);
    assert!(
        matches!(
            res_uav,
            victory_prebuild::InputResolution::RequiresSync { ref overlapping }
                if overlapping.len() == 1 && overlapping[0].backing_id == skin_buf.id && overlapping[0].fence == c1.fence
        ),
        "coarse shader UAV write must conservatively require sync, got {res_uav:?}"
    );
    rt.on_fence_complete(c1.fence, false);
    assert_eq!(
        rt.coherence
            .resolve_draw_input(skin_addr + 0x400, 0x800, loose_skin.id),
        victory_prebuild::InputResolution::UseDefault
    );

    // Submission 2: exact full-range GPU copy DOES alias across submissions until retired.
    let mut b_sub2 = TemplateBuilder::new();
    b_sub2.record_gpu_write(
        skin_addr,
        0x2000,
        WriteKind::ExactGpuCopy,
        Some(skin_buf.id),
    );
    let tmpl_sub2 = b_sub2.finish();
    let p2 = rt.plan_submission(
        &[Arc::clone(&tmpl_sub2)],
        &watch,
        None,
        &mut scratch,
        mock_gpu_va,
    );
    let (c2, _) = rt.execute_and_commit(p2, &[Arc::clone(&tmpl_sub2)], &mem);

    let res_exact = rt
        .coherence
        .resolve_draw_input(skin_addr + 0x400, 0x800, loose_skin.id);
    assert!(matches!(
        res_exact,
        victory_prebuild::InputResolution::AliasToWriter(w)
            if w.backing_id == skin_buf.id && w.fence == c2.fence
    ));

    // After fence 2 completes and lands back into canonical memory, coherence retires cleanly.
    rt.on_fence_complete(c2.fence, false);
    assert_eq!(
        rt.coherence
            .resolve_draw_input(skin_addr + 0x400, 0x800, loose_skin.id),
        victory_prebuild::InputResolution::UseDefault
    );
}
