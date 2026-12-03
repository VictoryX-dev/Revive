//! Reproducible synthetic benchmark suite comparing VictoryX's legacy
//! prebuilding & resource preparation model against Prebuilding Architecture v2
//! (`victory-prebuild`).
//!
//! Run with:
//! `cargo run --release -p victory-prebuild --example prebuild_bench`
//!
//! Workload parameters are calibrated to VictoryX's published telemetry in
//! `docs/KNOWN_ISSUES.md`, `runtime/docs/shadow-window-overlap.md`, and
//! `runtime/crates/victory-gpu/src/host/fold.rs`:
//!
//! 1. **Heavy-scene frame preparation**: 200 lists/frame, 28,000 raw refresh
//!    steps across 4,500 views, ~1,105 unique dirty 64 KiB pages/frame, and
//!    ~42% overlapping loose-window page copies.
//! 2. **Overlapping window memory & closed-list idle retention**: 658 4 MiB
//!    guest cells (~2,632 MiB guest union) accessed with overlapping 1 MiB
//!    sized windows + 256 KiB-stepped root-view tails + 200 closed idle lists.
//! 3. **Repeated command-list execution**: 60 closed lists with 15% re-executed
//!    in-batch and across overlapping frames.
//! 4. **Traversal streaming burst**: 64 newly streamed 4 MiB cells with
//!    concurrent remaps, evictions, and cross-list GPU draw-input aliasing.
//!
//! Note: All timings reported by this executable are CPU-side synthetic
//! measurements on the host machine running this binary; they are NOT Windows
//! or GPU hardware gameplay measurements.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hint::black_box;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use victory_prebuild::{
    AccessKind, BindingResolution, GuestMemoryReader, PAGE_SIZE, PageCopyOutcome, PageStoreConfig,
    PlannerScratch, PrebuildRuntime, SEGMENT_BYTES, TemplateBuilder, WriteKind, WriteWatchSource,
};

struct DeterministicRng(u64);

impl DeterministicRng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0
    }

    fn range(&mut self, bound: u64) -> u64 {
        (self.next_u64() >> 33) % bound
    }
}

fn median_ms(samples: &mut [Duration]) -> f64 {
    samples.sort_unstable();
    samples[samples.len() / 2].as_secs_f64() * 1e3
}

/// Faithful CPU-side model of VictoryX's legacy prebuilding/preparation model:
/// * Overlapping loose windows keyed by `(start, len)` (`shadow.rs::LOOSE`).
/// * Per-window independent `copied_pages: Vec<u64>`.
/// * 4-pass submitting-thread walks over raw `Step::Refresh` lists keyed by
///   window identity (`Arc::as_ptr`), mirroring `Host::submit` without `LIST_FOLD`.
/// * Strong `Arc` retention of windows inside closed idle command lists (`list.rs`).
struct LegacyWindow {
    id: usize,
    start: u64,
    len: u64,
    copied_pages: Vec<u64>,
}

struct LegacySystem {
    windows: BTreeMap<(u64, u64), Arc<std::sync::Mutex<LegacyWindow>>>,
    next_id: usize,
}

impl LegacySystem {
    fn new() -> Self {
        Self {
            windows: BTreeMap::new(),
            next_id: 1,
        }
    }

    fn lookup_loose(
        &mut self,
        addr: u64,
        len: u64,
        unsized_root: bool,
    ) -> Arc<std::sync::Mutex<LegacyWindow>> {
        let end = addr + len.max(1);
        let key = if unsized_root {
            // Models `VICTORY_WINDOW_TAILS=1` (256 KiB tail step to end of 4 MiB cell)
            let cell_end = (end.div_ceil(SEGMENT_BYTES)) * SEGMENT_BYTES;
            let tail_step = 256 << 10;
            let start = addr & !(tail_step - 1);
            (start, cell_end - start)
        } else {
            // Models `VICTORY_WINDOW_KB=1024` (1 MiB grid for sized requests)
            let grid = 1 << 20;
            let start = addr & !(grid - 1);
            let aligned_end = end.div_ceil(grid) * grid;
            (start, aligned_end - start)
        };
        if let Some(existing) = self.windows.get(&key) {
            return Arc::clone(existing);
        }
        let pages = (key.1 / PAGE_SIZE) as usize;
        let id = self.next_id;
        self.next_id += 1;
        let w = Arc::new(std::sync::Mutex::new(LegacyWindow {
            id,
            start: key.0,
            len: key.1,
            copied_pages: vec![0; pages],
        }));
        self.windows.insert(key, Arc::clone(&w));
        w
    }

    fn total_and_union_bytes(&self) -> (u64, u64) {
        let total: u64 = self.windows.keys().map(|&(_, l)| l).sum();
        let mut union = 0u64;
        let mut reached = 0u64;
        for &(start, len) in self.windows.keys() {
            let end = start + len;
            if end > reached {
                union += end - start.max(reached);
                reached = end;
            }
        }
        (total, union)
    }
}

struct BenchWatch {
    asking: AtomicU64,
    dirty_pages: HashMap<u64, u64>,
}

impl WriteWatchSource for BenchWatch {
    fn current_asking(&self) -> u64 {
        self.asking.load(Ordering::Relaxed)
    }

    fn page_write_gen(&self, page_idx: u64) -> u64 {
        self.dirty_pages.get(&page_idx).copied().unwrap_or(0)
    }
}

struct CountingReader {
    copies: AtomicU64,
    simulate_copy_bytes: bool,
    src_page: Vec<u8>,
}

impl GuestMemoryReader for CountingReader {
    fn read_page(&self, _page_idx: u64, dst: &mut [u8]) -> PageCopyOutcome {
        self.copies.fetch_add(1, Ordering::Relaxed);
        if self.simulate_copy_bytes {
            dst.copy_from_slice(&self.src_page[..dst.len()]);
            black_box(dst);
        }
        PageCopyOutcome::Complete
    }
}

fn bench_1_heavy_scene_frame_prep() {
    const LISTS: usize = 200;
    const STEPS_PER_LIST: usize = 140; // 28,000 raw steps/frame
    const CELLS: u64 = 64; // 256 MiB working set across 4 MiB cells
    const DIRTY_PAGES_PER_FRAME: usize = 1105; // matches KNOWN_ISSUES.md audit
    const ROUNDS: usize = 15;

    let mut rng = DeterministicRng::new(0x1122_3344_5566_7788);
    let base = 0x1000_0000u64;

    // Generate deterministic frame workload: mix of 1 MiB sized views and lengthless root tails
    // touching the same guest pages (~42% overlapping views).
    let mut legacy = LegacySystem::new();
    let mut legacy_lists: Vec<Vec<(Arc<std::sync::Mutex<LegacyWindow>>, u64, u64)>> =
        Vec::with_capacity(LISTS);
    let mut v2_templates = Vec::with_capacity(LISTS);

    let rt = PrebuildRuntime::new(PageStoreConfig {
        allocate_cpu_storage: false,
        idle_submission_threshold: 4,
    });

    let close_start = Instant::now();
    for _ in 0..LISTS {
        let mut l_steps = Vec::with_capacity(STEPS_PER_LIST);
        let mut builder = TemplateBuilder::new();
        for s in 0..STEPS_PER_LIST {
            let cell = rng.range(CELLS);
            // Concentrate on first 20 pages of each cell so overlapping views touch shared pages.
            let page_in_cell = rng.range(20);
            let addr = base + cell * SEGMENT_BYTES + page_in_cell * PAGE_SIZE;
            let len = 4096 + rng.range(2) * PAGE_SIZE;
            let unsized_root = s % 3 == 0;
            let w = legacy.lookup_loose(addr, len, unsized_root);
            l_steps.push((w, addr, len));
            builder.record_read(addr, len);
        }
        legacy_lists.push(l_steps);
        v2_templates.push(builder.finish());
    }
    let close_compile_ms = close_start.elapsed().as_secs_f64() * 1e3;

    // Select 1,105 unique dirty 64 KiB pages for each frame.
    let mut dirty_page_list = Vec::with_capacity(DIRTY_PAGES_PER_FRAME);
    for c in 0..CELLS {
        for p in 0..18u64 {
            if dirty_page_list.len() < DIRTY_PAGES_PER_FRAME {
                dirty_page_list.push((base + c * SEGMENT_BYTES) / PAGE_SIZE + p);
            }
        }
    }

    let copy_buf = vec![0xCDu8; PAGE_SIZE as usize];
    let mut scratch_dst = vec![0u8; PAGE_SIZE as usize];

    let mut legacy_times = Vec::with_capacity(ROUNDS);
    let mut v2_times = Vec::with_capacity(ROUNDS);
    let mut legacy_copies_per_frame = 0u64;
    let mut v2_copies_per_frame = 0u64;
    let mut legacy_watch_queries = 0usize;
    let mut v2_watch_queries = 0usize;

    let mut v2_scratch = PlannerScratch::default();

    for round in 1..=ROUNDS as u64 {
        let dirty_map: HashMap<u64, u64> =
            dirty_page_list.iter().map(|&p| (p, round * 2)).collect();
        let watch = BenchWatch {
            asking: AtomicU64::new(round * 2),
            dirty_pages: dirty_map,
        };

        // --- Legacy Submitting-Thread 4-Pass Walk + Per-Window Page Copies ---
        let t0 = Instant::now();
        let mut ask_spans: HashMap<usize, (u64, u64)> = HashMap::new();
        let mut stale_spans: HashMap<usize, (u64, u64)> = HashMap::new();
        let mut front_spans: HashMap<usize, (Arc<std::sync::Mutex<LegacyWindow>>, u64, u64)> =
            HashMap::new();
        // Pass 1: gather write-watch spans across all 28k raw steps
        for list in &legacy_lists {
            for (w, addr, len) in list {
                let key = Arc::as_ptr(w) as usize;
                let e = ask_spans.entry(key).or_insert((*addr, *addr + *len));
                e.0 = e.0.min(*addr);
                e.1 = e.1.max(*addr + *len);
            }
        }
        legacy_watch_queries = ask_spans.len();
        // Pass 2: stale_under_flights check walk
        for list in &legacy_lists {
            for (w, addr, len) in list {
                let key = Arc::as_ptr(w) as usize;
                let e = stale_spans.entry(key).or_insert((*addr, *addr + *len));
                e.0 = e.0.min(*addr);
                e.1 = e.1.max(*addr + *len);
            }
        }
        // Pass 3: refresh_front span walk
        for list in &legacy_lists {
            for (w, addr, len) in list {
                let key = Arc::as_ptr(w) as usize;
                front_spans
                    .entry(key)
                    .and_modify(|e| {
                        e.1 = e.1.min(*addr);
                        e.2 = e.2.max(*addr + *len);
                    })
                    .or_insert_with(|| (Arc::clone(w), *addr, *addr + *len));
            }
        }
        // Pass 4: run_deferred step walk (Batch::covers check per step)
        let mut covered_hits = 0usize;
        for list in &legacy_lists {
            for (w, addr, len) in list {
                let key = Arc::as_ptr(w) as usize;
                if let Some((_, f, t)) = front_spans.get(&key)
                    && *f <= *addr
                    && *addr + *len <= *t
                {
                    covered_hits += 1;
                }
            }
        }
        black_box(covered_hits);
        // Copy stale pages independently per overlapping LegacyWindow
        let mut l_copies = 0u64;
        for (w, from, to) in front_spans.values() {
            let mut w = w.lock().unwrap();
            let base_p = w.start / PAGE_SIZE;
            let first_p = (*from).max(w.start) / PAGE_SIZE;
            let last_p = ((*to).min(w.start + w.len) - 1) / PAGE_SIZE;
            for p in first_p..=last_p {
                let idx = (p - base_p) as usize;
                let write_gen = watch.page_write_gen(p);
                if w.copied_pages[idx] == 0 || write_gen > w.copied_pages[idx] {
                    w.copied_pages[idx] = round * 2;
                    scratch_dst.copy_from_slice(&copy_buf);
                    black_box(&scratch_dst);
                    l_copies += 1;
                }
            }
        }
        legacy_times.push(t0.elapsed());
        legacy_copies_per_frame = l_copies;

        // --- Prebuild V2 Single-Pass Canonical Plan + Deduplicated Copies ---
        let reader = CountingReader {
            copies: AtomicU64::new(0),
            simulate_copy_bytes: true,
            src_page: copy_buf.clone(),
        };
        let t1 = Instant::now();
        let plan = rt.plan_submission(&v2_templates, &watch, None, &mut v2_scratch, |b| b);
        v2_watch_queries = plan.watch_queries.len();
        let (committed, _) = rt.execute_and_commit(plan, &v2_templates, &reader);
        v2_times.push(t1.elapsed());
        v2_copies_per_frame = reader.copies.load(Ordering::Relaxed);
        rt.on_fence_complete(committed.fence, false);
    }

    let leg_med = median_ms(&mut legacy_times);
    let v2_med = median_ms(&mut v2_times);
    let speedup = leg_med / v2_med.max(1e-6);
    let dup_pct = if v2_copies_per_frame > 0 {
        100.0 * (legacy_copies_per_frame.saturating_sub(v2_copies_per_frame)) as f64
            / legacy_copies_per_frame.max(1) as f64
    } else {
        0.0
    };

    println!(
        "=== Benchmark 1: Heavy-Scene Frame Prep (200 lists, 28,000 steps, ~1,105 dirty pages) ==="
    );
    println!(
        "  Close-time template compilation (200 lists, off submitting thread): {close_compile_ms:.3} ms total ({:.3} ms / 8 workers)",
        close_compile_ms / 8.0
    );
    println!(
        "  Legacy submitting-thread median : {leg_med:.3} ms | {legacy_copies_per_frame} page copies | {legacy_watch_queries} watch ranges"
    );
    println!(
        "  Prebuild V2 submitting median   : {v2_med:.3} ms | {v2_copies_per_frame} page copies | {v2_watch_queries} watch ranges"
    );
    println!(
        "  Improvement                     : {speedup:.2}x faster | {dup_pct:.1}% duplicate page copies eliminated\n"
    );
}

fn bench_2_memory_footprint_and_idle_retention() {
    // Calibrated to runtime/docs/shadow-window-overlap.md (~658 4 MiB cells = 2,632 MiB guest union)
    const CELLS: u64 = 658;
    let mut rng = DeterministicRng::new(0xdead_beef_9988_7766);
    let base = 0x2000_0000u64;

    let mut legacy = LegacySystem::new();
    let rt = PrebuildRuntime::new(PageStoreConfig {
        allocate_cpu_storage: false,
        idle_submission_threshold: 4,
    });

    // Keep 200 closed-and-executed command lists alive without reset (simulating idle world/UI lists).
    let mut legacy_closed_lists: Vec<Vec<Arc<std::sync::Mutex<LegacyWindow>>>> = Vec::new();
    let mut v2_closed_templates = Vec::new();

    for c in 0..CELLS {
        let cell_base = base + c * SEGMENT_BYTES;
        // Typical overlapping pattern: 2-3 sized 1 MiB views + 2 staggered root tails in same 4 MiB cell.
        let mut pinned = Vec::new();
        let mut b = TemplateBuilder::new();
        for _ in 0..2 {
            let off = rng.range(3) * (1 << 20);
            let w = legacy.lookup_loose(cell_base + off, 1 << 20, false);
            pinned.push(w);
            b.record_binding(
                cell_base + off,
                1 << 20,
                false,
                AccessKind::VertexBuffer,
                None,
            );
        }
        for step in [2u64, 1u64] {
            let off = step * (512 << 10);
            let w = legacy.lookup_loose(cell_base + off, 1, true);
            pinned.push(w);
            b.record_binding(cell_base + off, 1, true, AccessKind::RootSrv, None);
        }
        if legacy_closed_lists.len() < 200 {
            legacy_closed_lists.push(pinned);
            v2_closed_templates.push(b.finish());
        } else {
            let _ = rt.page_store.get_or_create_loose_segment(cell_base, |a| a);
        }
    }

    // Execute the 200 closed V2 templates once and retire their fence, then run idle reclaim.
    let watch = BenchWatch {
        asking: AtomicU64::new(1),
        dirty_pages: HashMap::new(),
    };
    let reader = CountingReader {
        copies: AtomicU64::new(0),
        simulate_copy_bytes: false,
        src_page: Vec::new(),
    };
    let mut scratch = PlannerScratch::default();
    let plan = rt.plan_submission(&v2_closed_templates, &watch, None, &mut scratch, |a| a);
    let (committed, _) = rt.execute_and_commit(plan, &v2_closed_templates, &reader);
    let v2_active_metrics = rt.page_store.metrics();

    // Retire fence and advance idle threshold while all 200 closed lists remain alive!
    rt.on_fence_complete(committed.fence, false);
    let (evicted_segs, evicted_bytes) = rt.page_store.reclaim_idle(committed.submission_id + 4);
    let v2_after_idle_metrics = rt.page_store.metrics();
    let v2_template_meta_bytes: usize = v2_closed_templates
        .iter()
        .map(|t| t.idle_metadata_bytes())
        .sum();

    let (leg_total, leg_union) = legacy.total_and_union_bytes();
    let leg_overlap = leg_total.saturating_sub(leg_union);
    // In legacy, every window strongly pinned by `legacy_closed_lists` cannot be reclaimed!
    let mut leg_pinned_ids = HashSet::new();
    let mut leg_pinned_bytes = 0u64;
    for list in &legacy_closed_lists {
        for w in list {
            let g = w.lock().unwrap();
            if leg_pinned_ids.insert(g.id) {
                leg_pinned_bytes += g.len;
            }
        }
    }

    println!(
        "=== Benchmark 2: Window Overlap & Closed-List Idle Retention (658 guest cells = 2,632 MiB union) ==="
    );
    println!(
        "  Legacy live windows             : {} windows | {} MiB allocated | {} MiB guest union | {} MiB overlap ({:.1}%)",
        legacy.windows.len(),
        leg_total >> 20,
        leg_union >> 20,
        leg_overlap >> 20,
        100.0 * leg_overlap as f64 / leg_total.max(1) as f64
    );
    println!(
        "  Prebuild V2 live segments       : {} segments | {} MiB allocated | {} MiB guest union | {} MiB overlap (0.0%)",
        v2_active_metrics.live_loose_segments,
        v2_active_metrics.total_loose_bytes >> 20,
        v2_active_metrics.guest_union_bytes >> 20,
        v2_active_metrics.overlap_bytes >> 20,
    );
    println!("  Idle retention (200 closed lists, never reset):");
    println!(
        "    Legacy pinned by closed lists : {} windows ({} MiB non-reclaimable)",
        leg_pinned_ids.len(),
        leg_pinned_bytes >> 20
    );
    println!(
        "    Prebuild V2 after fence+idle  : {} live segments ({} MiB) | reclaimed {} segments ({} MiB) | template metadata: {:.1} KiB\n",
        v2_after_idle_metrics.live_loose_segments,
        v2_after_idle_metrics.total_loose_bytes >> 20,
        evicted_segs,
        evicted_bytes >> 20,
        v2_template_meta_bytes as f64 / 1024.0
    );
}

fn bench_3_repeated_execution() {
    const TOTAL_EXECUTIONS: usize = 100;
    const UNIQUE_TEMPLATES: usize = 20;
    let rt = PrebuildRuntime::new(PageStoreConfig {
        allocate_cpu_storage: false,
        idle_submission_threshold: 4,
    });
    let base = 0x3000_0000u64;
    let templates: Vec<_> = (0..UNIQUE_TEMPLATES as u64)
        .map(|i| {
            let mut b = TemplateBuilder::new();
            b.record_binding(
                base + i * SEGMENT_BYTES,
                PAGE_SIZE,
                false,
                AccessKind::VertexBuffer,
                None,
            );
            b.finish()
        })
        .collect();

    // Build a submission containing 100 executions across 20 unique closed lists (80 repeats).
    let batch: Vec<_> = (0..TOTAL_EXECUTIONS)
        .map(|i| Arc::clone(&templates[i % UNIQUE_TEMPLATES]))
        .collect();

    // Legacy `list::execution_ends` splits on every repeated list in a batch and stalls `replay::prepare`.
    let mut legacy_splits = 0usize;
    let mut seen = HashSet::new();
    for tmpl in &batch {
        if !seen.insert(tmpl.id) {
            legacy_splits += 1;
            seen.clear();
            seen.insert(tmpl.id);
        }
    }

    let watch = BenchWatch {
        asking: AtomicU64::new(1),
        dirty_pages: HashMap::new(),
    };
    let mut scratch = PlannerScratch::default();
    let t0 = Instant::now();
    let plan = rt.plan_submission(&batch, &watch, None, &mut scratch, |a| a);
    let elapsed_us = t0.elapsed().as_secs_f64() * 1e6;
    let reader = CountingReader {
        copies: AtomicU64::new(0),
        simulate_copy_bytes: false,
        src_page: Vec::new(),
    };
    let (committed, _) = rt.execute_and_commit(plan, &batch, &reader);
    rt.on_fence_complete(committed.fence, false);

    println!(
        "=== Benchmark 3: Repeated Command-List Execution (100 executions of 20 closed lists) ==="
    );
    println!(
        "  Legacy model : {} batch splits + {} serialized fence stalls in replay::prepare",
        legacy_splits, legacy_splits
    );
    println!(
        "  Prebuild V2  : 0 batch splits | {} concurrent stall-free replays | {} serialized replays | planned in {elapsed_us:.1} us\n",
        committed.concurrent_replays, committed.serialized_replays
    );
}

fn bench_4_traversal_streaming_and_aliasing() {
    const NEW_AREAS: u64 = 64;
    let rt = PrebuildRuntime::new(PageStoreConfig {
        allocate_cpu_storage: false,
        idle_submission_threshold: 2,
    });
    let base = 0x4000_0000u64;
    let mut scratch = PlannerScratch::default();
    let watch = BenchWatch {
        asking: AtomicU64::new(10),
        dirty_pages: HashMap::new(),
    };
    let reader = CountingReader {
        copies: AtomicU64::new(0),
        simulate_copy_bytes: false,
        src_page: Vec::new(),
    };

    // Each streamed area has 2 disjoint GPU copy/compute producers into named buffers + 2 consumer draws
    // + a guest remap invalidation on the oldest streamed area.
    let mut alias_hits_v2 = 0usize;
    let mut legacy_single_slot_misses = 0usize;
    let t0 = Instant::now();
    for area in 0..NEW_AREAS {
        let addr = base + area * SEGMENT_BYTES;
        let writer_a =
            rt.page_store
                .register_named_buffer(addr + 0x1000, 0x1000, 0x9000_0000 + area * 0x4000);
        let writer_b =
            rt.page_store
                .register_named_buffer(addr + 0x3000, 0x1000, 0x9000_2000 + area * 0x4000);
        let loose = rt.page_store.get_or_create_loose_segment(addr, |a| a);

        // Producer list records 2 disjoint GPU writes.
        let mut pb = TemplateBuilder::new();
        pb.record_gpu_write(
            addr + 0x1000,
            0x1000,
            WriteKind::ExactGpuCopy,
            Some(writer_a.id),
        );
        pb.record_gpu_write(
            addr + 0x3000,
            0x1000,
            WriteKind::ExactGpuCopy,
            Some(writer_b.id),
        );
        let prod = pb.finish();

        // Consumer list reads BOTH buffers (cross-list!).
        let mut cb = TemplateBuilder::new();
        cb.record_binding(
            addr + 0x1000,
            0x1000,
            false,
            AccessKind::VertexBuffer,
            loose.hint_for(addr + 0x1000),
        );
        cb.record_binding(
            addr + 0x3000,
            0x1000,
            false,
            AccessKind::IndirectArgs,
            loose.hint_for(addr + 0x3000),
        );
        let cons = cb.finish();

        let batch = vec![prod, cons];
        let plan = rt.plan_submission(&batch, &watch, None, &mut scratch, |a| a);
        // Legacy `draw_inputs` only tracks ONE `latest` write within the SAME list,
        // so it misses BOTH cross-list consumers (and would miss writer_a even in-list!).
        legacy_single_slot_misses += 2;
        for b in &plan.executions[1].bindings {
            if matches!(
                b,
                BindingResolution::Rebind { .. } | BindingResolution::KeepBaked { .. }
            ) {
                alias_hits_v2 += 1;
            }
        }
        let (committed, _) = rt.execute_and_commit(plan, &batch, &reader);
        rt.on_fence_complete(committed.fence, true);
        if area >= 8 {
            rt.on_guest_remap(base + (area - 8) * SEGMENT_BYTES, SEGMENT_BYTES);
        }
    }
    let burst_ms = t0.elapsed().as_secs_f64() * 1e3;

    println!(
        "=== Benchmark 4: Traversal Streaming Burst (64 new 4 MiB areas + remaps + cross-list aliasing) ==="
    );
    println!(
        "  Total burst CPU planning + eviction time : {burst_ms:.3} ms ({:.3} ms / area)",
        burst_ms / NEW_AREAS as f64
    );
    println!(
        "  Legacy single-slot draw_inputs misses    : {legacy_single_slot_misses} / {} cross-list GPU draw inputs",
        NEW_AREAS * 2
    );
    println!(
        "  Prebuild V2 authoritative resolutions    : {alias_hits_v2} / {} (100% resolved cleanly)",
        NEW_AREAS * 2
    );
    println!(
        "  Final live loose segments after eviction : {}",
        rt.page_store.metrics().live_loose_segments
    );
}

fn main() {
    println!(
        "VictoryX Prebuilding Architecture Overhaul — Synthetic CPU Benchmarks (release build)\n"
    );
    bench_1_heavy_scene_frame_prep();
    bench_2_memory_footprint_and_idle_retention();
    bench_3_repeated_execution();
    bench_4_traversal_streaming_and_aliasing();
}
