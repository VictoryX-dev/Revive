//! Single-pass canonical submission planner, ephemeral replay contexts,
//! submit-time geometry snapshot isolation, and fence-bound lease retirement.
//!
//! Replaces the 4-pass per-step `Host::submit` walks and serialized
//! `replay::prepare` stalls with:
//!
//! 1. **Single-pass linear page merge (`SubmissionPlanner::plan`)**: Merges
//!    each template's pre-compiled `all_read_pages` into a strictly deduplicated
//!    list of canonical 64 KiB page refreshes and a single coalesced list of
//!    write-watch query spans using reusable [`PlannerScratch`] buffers.
//! 2. **Ephemeral per-execution contexts (`EphemeralSlotPool`)**: Each execution
//!    of a [`CompiledCommandTemplate`] receives its own prelude/scratch/budget
//!    slot, allowing repeated executions of the exact same closed command list
//!    (within one batch or overlapping across submissions) to run concurrently
//!    without stalling the submission lane.
//! 3. **Dynamic binding validation & surgical rebind**: Every dynamic draw/root
//!    binding is validated against [`PageStore`] and [`CoherenceTracker`]. Fast
//!    path keeps baked GPU VAs; invalidated/evicted/aliased bindings rebind
//!    cleanly to the authoritative backing.
//! 4. **Fence-bound lease retirement (`LeaseManager`)**: Holds strong
//!    [`ExecutionLease`]s only until the submission's GPU fence completes, then
//!    immediately drops them so idle backing segments can be reclaimed.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::coherence::{AuthoritativeWrite, CoherenceTracker, InputResolution, QueueId};
use crate::page_store::{
    BackingId, CanonicalSegment, ExecutionLease, FULL_SUBPAGE_MASK, PAGE_SIZE, PageCopyOutcome,
    PageStore,
};
use crate::template::{
    AccessKind, CanonicalPageRange, CompiledCommandTemplate, ReplayCapability, TemplateId,
    coalesce_page_ranges,
};

/// Handle identifying an ephemeral per-execution scratch/prelude/budget slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EphemeralSlotId(pub u32);

/// Pool of ephemeral per-execution resource slots (prelude allocator, scratch
/// upload arena, indirect budget word).
///
/// Decoupling these mutable per-execution resources from [`CompiledCommandTemplate`]
/// lets the exact same closed command list execute concurrently in multiple
/// in-flight submissions without clobbering scratch/budget memory or stalling.
pub struct EphemeralSlotPool {
    next_id: AtomicU64,
    free: Mutex<Vec<EphemeralSlotId>>,
}

impl Default for EphemeralSlotPool {
    fn default() -> Self {
        Self::new()
    }
}

impl EphemeralSlotPool {
    pub fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            free: Mutex::new(Vec::new()),
        }
    }

    /// Acquires an independent ephemeral slot for one command-list execution.
    pub fn acquire(&self) -> EphemeralSlotId {
        if let Some(id) = self.free.lock().unwrap_or_else(|e| e.into_inner()).pop() {
            return id;
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) as u32;
        EphemeralSlotId(id)
    }

    /// Returns an ephemeral slot to the pool once its GPU fence has completed.
    pub fn release(&self, slot: EphemeralSlotId) {
        self.free
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(slot);
    }

    /// Number of currently pooled idle slots.
    pub fn available_count(&self) -> usize {
        self.free.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

/// Immutable per-submission snapshot of dynamic CPU-written geometry pages
/// captured at `ExecuteCommandLists` time (before async lane delay).
///
/// Unlike legacy `submit_take.rs` mode 1 (which mutated a shared window in
/// place and was flagged unreviewed/unsafe), a [`SubmitSnapshot`] is scoped
/// strictly to its single `submission_id`, never overwrites canonical backing
/// pages with older data, and is dropped immediately once prepared.
#[derive(Clone, Debug)]
pub struct SubmitSnapshot {
    pub submission_id: u64,
    pub captured_watch_gen: u64,
    pub pages: HashMap<u64, Arc<[u8]>>,
}

impl SubmitSnapshot {
    pub fn new(submission_id: u64, captured_watch_gen: u64) -> Self {
        Self {
            submission_id,
            captured_watch_gen,
            pages: HashMap::new(),
        }
    }

    /// Captures a 64 KiB guest page snapshot for `submission_id`.
    pub fn capture_page(&mut self, page_idx: u64, bytes: Arc<[u8]>) {
        self.pages.insert(page_idx, bytes);
    }

    /// Returns the captured snapshot bytes for `page_idx`, if present.
    pub fn page_bytes(&self, page_idx: u64) -> Option<&[u8]> {
        self.pages.get(&page_idx).map(Arc::as_ref)
    }
}

/// Why a dynamic binding had to be rebound at submission time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RebindReason {
    /// No hint was cached at recording time.
    NoHint,
    /// Hinted backing was evicted while the command template sat idle.
    BackingEvicted,
    /// Guest virtual memory mapping generation changed (remap/unmap).
    MappingChanged,
    /// A GPU producer (in-list, cross-list, or earlier submission) wrote an
    /// authoritative copy into another backing covering this range.
    AuthoritativeGpuWriter,
    /// A partial GPU write overlapped this range and requires synchronization.
    PartialGpuWriteSync,
}

/// Concrete per-submission resolution of one [`crate::template::DynamicBinding`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BindingResolution {
    /// Cached backing hint is valid and authoritative; keep baked GPU VA.
    KeepBaked {
        slot_index: u32,
        backing_id: BackingId,
        host_gpu_va: u64,
    },
    /// Surgically rebind this slot to the authoritative backing/GPU VA.
    Rebind {
        slot_index: u32,
        backing_id: BackingId,
        host_gpu_va: u64,
        byte_offset: u64,
        reason: RebindReason,
    },
    /// Partial GPU write overlap detected; synchronization/merge required before
    /// reading from the resolved backing.
    SyncRequired {
        slot_index: u32,
        backing_id: BackingId,
        host_gpu_va: u64,
        overlapping_writers: Vec<AuthoritativeWrite>,
    },
}

/// One deduplicated 64 KiB canonical page scheduled for refresh.
#[derive(Clone, Debug)]
pub struct PageRefreshJob {
    pub page_idx: u64,
    pub subpage_mask: u16,
    pub segment: Arc<CanonicalSegment>,
    pub local_page: usize,
    pub watch_gen: u64,
    pub mapping_gen: u64,
    /// If present, a submit-time snapshot isolates this submission's dynamic
    /// geometry bytes from post-submit CPU ring overwrites.
    pub isolated_snapshot: Option<Arc<[u8]>>,
}

/// Per-template execution plan inside a prepared submission.
pub struct ExecutionInstance {
    pub template_id: TemplateId,
    pub execution_index: usize,
    pub ephemeral_slot: EphemeralSlotId,
    pub required_prior_fence: Option<u64>,
    pub bindings: Vec<BindingResolution>,
    pub rebound_count: usize,
    pub sync_required_count: usize,
}

/// Complete single-pass preparation output for one submission.
pub struct SubmissionPlan {
    pub submission_id: u64,
    pub fence: u64,
    /// Minimal coalesced byte ranges `(guest_start, guest_end)` for one write-watch query.
    pub watch_queries: Vec<(u64, u64)>,
    /// Strictly deduplicated canonical 64 KiB page refresh jobs (each dirty page appears at most once!).
    pub refresh_jobs: Vec<PageRefreshJob>,
    /// Total unique canonical pages inspected in this submission.
    pub unique_pages_inspected: u64,
    /// Total raw refresh steps folded across all templates in this submission.
    pub raw_steps_folded: usize,
    /// Per-template execution instances (supports repeated templates in one batch!).
    pub executions: Vec<ExecutionInstance>,
    /// Whether any template required serialization against a prior in-flight execution.
    pub serialized_replays: usize,
    /// Whether any repeated template executed concurrently without stalling.
    pub concurrent_replays: usize,
    /// Strong fence-scoped leases acquired for this submission (moved into [`LeaseManager`]).
    pub leases: Vec<ExecutionLease>,
    /// Ephemeral slots acquired for this submission (returned on fence completion).
    pub ephemeral_slots: Vec<EphemeralSlotId>,
}

/// Reusable scratch buffers for [`SubmissionPlanner`] to avoid per-submission
/// heap allocations on the submitting thread.
#[derive(Default)]
pub struct PlannerScratch {
    raw_ranges: Vec<CanonicalPageRange>,
    leased_ids: HashSet<BackingId>,
    seen_pages: HashSet<u64>,
}

impl PlannerScratch {
    pub fn clear(&mut self) {
        self.raw_ranges.clear();
        self.leased_ids.clear();
        self.seen_pages.clear();
    }
}

/// Record of an in-flight submission whose leases and ephemeral slots are bound
/// to `fence`.
struct InFlightSubmission {
    submission_id: u64,
    fence: u64,
    leases: Vec<ExecutionLease>,
    ephemeral_slots: Vec<EphemeralSlotId>,
    /// Templates with `SerializedSharedTarget` currently in flight on this fence.
    serialized_templates: Vec<TemplateId>,
}

/// Tracks in-flight submissions and releases all dynamic backing leases and
/// ephemeral slots immediately upon GPU fence completion.
pub struct LeaseManager {
    in_flight: Mutex<VecDeque<InFlightSubmission>>,
    /// Maps `SerializedSharedTarget` template IDs to their latest in-flight fence.
    serialized_fences: Mutex<HashMap<TemplateId, u64>>,
    completed_fence: AtomicU64,
    completed_submission: AtomicU64,
}

impl Default for LeaseManager {
    fn default() -> Self {
        Self::new()
    }
}

impl LeaseManager {
    pub fn new() -> Self {
        Self {
            in_flight: Mutex::new(VecDeque::new()),
            serialized_fences: Mutex::new(HashMap::new()),
            completed_fence: AtomicU64::new(0),
            completed_submission: AtomicU64::new(0),
        }
    }

    /// Registers a submitted batch's leases and ephemeral slots under `fence`.
    pub fn track_submission(
        &self,
        submission_id: u64,
        fence: u64,
        leases: Vec<ExecutionLease>,
        ephemeral_slots: Vec<EphemeralSlotId>,
        serialized_templates: Vec<TemplateId>,
    ) {
        if !serialized_templates.is_empty() {
            let mut map = self
                .serialized_fences
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for &id in &serialized_templates {
                map.entry(id)
                    .and_modify(|f| *f = (*f).max(fence))
                    .or_insert(fence);
            }
        }
        self.in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(InFlightSubmission {
                submission_id,
                fence,
                leases,
                ephemeral_slots,
                serialized_templates,
            });
    }

    /// Returns the fence that a `SerializedSharedTarget` template must wait for,
    /// if a previous execution of that exact template is still in flight.
    pub fn pending_serialized_fence(&self, template_id: TemplateId) -> Option<u64> {
        let completed = self.completed_fence.load(Ordering::Acquire);
        let map = self
            .serialized_fences
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.get(&template_id)
            .copied()
            .filter(|&fence| fence > completed)
    }

    /// Retires all in-flight submissions whose `fence <= completed_fence`:
    /// drops all [`ExecutionLease`]s immediately and returns all ephemeral slots
    /// to `slot_pool`.
    ///
    /// Returns `(submissions_retired, leases_released)`.
    pub fn retire_through(
        &self,
        completed_fence: u64,
        slot_pool: &EphemeralSlotPool,
        coherence: &CoherenceTracker,
    ) -> (usize, usize) {
        self.completed_fence
            .fetch_max(completed_fence, Ordering::AcqRel);
        let mut retired = Vec::new();
        {
            let mut q = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
            while q.front().is_some_and(|s| s.fence <= completed_fence) {
                if let Some(sub) = q.pop_front() {
                    retired.push(sub);
                }
            }
        }
        // Always retire coherence intervals & in-flight readers even when no
        // standalone LeaseManager submissions were registered (F-02).
        coherence.retire_through(completed_fence);
        if retired.is_empty() {
            return (0, 0);
        }
        let mut max_sub = 0u64;
        let mut leases_released = 0usize;
        let mut to_prune = Vec::new();
        for sub in retired {
            max_sub = max_sub.max(sub.submission_id);
            leases_released += sub.leases.len();
            for slot in sub.ephemeral_slots {
                slot_pool.release(slot);
            }
            to_prune.extend(sub.serialized_templates);
            // Dropping `sub.leases` decrements `CanonicalSegment::active_leases`.
            drop(sub.leases);
        }
        self.completed_submission
            .fetch_max(max_sub, Ordering::AcqRel);
        if !to_prune.is_empty() {
            let mut map = self
                .serialized_fences
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for id in to_prune {
                if map.get(&id).is_some_and(|&f| f <= completed_fence) {
                    map.remove(&id);
                }
            }
        }
        (1, leases_released)
    }

    /// Number of submissions currently in flight.
    pub fn in_flight_count(&self) -> usize {
        self.in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    /// Highest retired submission ID.
    pub fn completed_submission(&self) -> u64 {
        self.completed_submission.load(Ordering::Acquire)
    }

    /// Highest retired GPU fence.
    pub fn completed_fence(&self) -> u64 {
        self.completed_fence.load(Ordering::Acquire)
    }
}

/// Callback interface supplying write-watch dirty generations for queried ranges.
pub trait WriteWatchSource {
    /// Current asking generation.
    fn current_asking(&self) -> u64;
    /// Returns the latest CPU write-watch generation for `page_idx` (0 if clean).
    fn page_write_gen(&self, page_idx: u64) -> u64;
}

/// Callback interface reading guest memory bytes for a canonical page refresh.
pub trait GuestMemoryReader {
    /// Reads 64 KiB page `page_idx` into `dst`.
    ///
    /// Returns [`PageCopyOutcome::Complete`] if every byte was readable, or
    /// [`PageCopyOutcome::TransientZero`] if an unmapped/remapping page was
    /// encountered (zeros written for this submission only; NEVER cached fresh!).
    fn read_page(&self, page_idx: u64, dst: &mut [u8]) -> PageCopyOutcome;
}

/// Single-pass submission planner coordinating [`PageStore`], [`CoherenceTracker`],
/// [`EphemeralSlotPool`], and [`LeaseManager`].
pub struct SubmissionPlanner {
    next_submission_id: AtomicU64,
    next_fence: AtomicU64,
}

impl Default for SubmissionPlanner {
    fn default() -> Self {
        Self::new()
    }
}

impl SubmissionPlanner {
    pub fn new() -> Self {
        Self {
            next_submission_id: AtomicU64::new(1),
            next_fence: AtomicU64::new(1),
        }
    }

    /// Prepares a submission of one or more [`CompiledCommandTemplate`]s on
    /// [`QueueId::DIRECT`] in a single linear pass over their pre-compiled
    /// canonical page plans.
    #[allow(clippy::too_many_arguments)]
    pub fn plan(
        &self,
        templates: &[Arc<CompiledCommandTemplate>],
        page_store: &PageStore,
        coherence: &CoherenceTracker,
        slot_pool: &EphemeralSlotPool,
        leases_mgr: &LeaseManager,
        watch: &dyn WriteWatchSource,
        submit_snapshot: Option<&SubmitSnapshot>,
        scratch: &mut PlannerScratch,
        gpu_va_for_base: impl FnMut(u64) -> u64,
    ) -> SubmissionPlan {
        self.plan_on_queue(
            QueueId::DIRECT,
            templates,
            page_store,
            coherence,
            slot_pool,
            leases_mgr,
            watch,
            submit_snapshot,
            scratch,
            gpu_va_for_base,
        )
    }

    /// Prepares a submission of one or more [`CompiledCommandTemplate`]s on
    /// `queue` in a single linear pass, verifying cross-queue coherence edges
    /// and registering active in-flight readers.
    #[allow(clippy::too_many_arguments)]
    pub fn plan_on_queue(
        &self,
        queue: QueueId,
        templates: &[Arc<CompiledCommandTemplate>],
        page_store: &PageStore,
        coherence: &CoherenceTracker,
        slot_pool: &EphemeralSlotPool,
        leases_mgr: &LeaseManager,
        watch: &dyn WriteWatchSource,
        submit_snapshot: Option<&SubmitSnapshot>,
        scratch: &mut PlannerScratch,
        mut gpu_va_for_base: impl FnMut(u64) -> u64,
    ) -> SubmissionPlan {
        scratch.clear();
        let submission_id = self.next_submission_id.fetch_add(1, Ordering::AcqRel);
        let fence = self.next_fence.fetch_add(1, Ordering::AcqRel);
        let now_watch_gen = watch.current_asking();
        let current_mapping_gen = page_store.mapping_gen();

        let mut raw_steps_folded = 0usize;
        for tmpl in templates {
            raw_steps_folded += tmpl.raw_step_count;
            scratch.raw_ranges.extend_from_slice(&tmpl.all_read_pages);
        }

        // Single linear sort+merge across all templates in the submission.
        let merged_ranges = coalesce_page_ranges(std::mem::take(&mut scratch.raw_ranges));
        let watch_queries: Vec<(u64, u64)> = merged_ranges
            .iter()
            .map(|r| (r.first_page * PAGE_SIZE, r.end_page * PAGE_SIZE))
            .collect();

        // Register merged read ranges as active in-flight readers on `queue`.
        for &(start, end) in &watch_queries {
            coherence.register_in_flight_reader(queue, fence, start, end.saturating_sub(start));
        }

        let mut leases = Vec::new();
        let mut refresh_jobs = Vec::new();
        let mut unique_pages_inspected = 0u64;

        // Resolve per-template executions (supporting repeated templates in the same
        // submission, concurrent in-flight executions across submissions, and
        // cross-4MiB contiguous views!).
        let mut executions = Vec::with_capacity(templates.len());
        let mut ephemeral_slots = Vec::with_capacity(templates.len());
        let mut seen_templates = HashSet::with_capacity(templates.len());
        let mut serialized_replays = 0usize;
        let mut concurrent_replays = 0usize;

        // Ensure cross-segment dynamic bindings create/lease their contiguous
        // backing BEFORE single-page inspection so page refreshes cover both
        // single-cell and cross-cell backings with a single guest read.
        for tmpl in templates {
            for binding in &tmpl.dynamic_bindings {
                let len = binding.len.max(1);
                let end = binding.guest_addr.saturating_add(len);
                let (_, span_len) =
                    crate::page_store::canonical_loose_span(binding.guest_addr, end);
                if span_len > crate::page_store::SEGMENT_BYTES {
                    let seg =
                        page_store.resolve_segment(binding.guest_addr, len, &mut gpu_va_for_base);
                    if scratch.leased_ids.insert(seg.id) {
                        leases.push(page_store.lease_segment(seg, submission_id));
                    }
                }
            }
        }

        // Deduplicated page inspection & lease acquisition: each canonical 64 KiB
        // page is checked and scheduled AT MOST ONCE per submission regardless of
        // how many templates or overlapping single/cross-cell views reference it.
        for range in &merged_ranges {
            for page_idx in range.first_page..range.end_page {
                if !scratch.seen_pages.insert(page_idx) {
                    continue;
                }
                unique_pages_inspected += 1;
                let guest_addr = page_idx * PAGE_SIZE;
                let needed_mask = range.mask_for_page(page_idx);
                let seg = page_store.resolve_segment(guest_addr, PAGE_SIZE, &mut gpu_va_for_base);
                if scratch.leased_ids.insert(seg.id) {
                    leases.push(page_store.lease_segment(Arc::clone(&seg), submission_id));
                }
                let local_page = ((guest_addr - seg.base_addr) / PAGE_SIZE) as usize;
                let write_gen = watch.page_write_gen(page_idx);
                let isolated_snapshot =
                    submit_snapshot.and_then(|snap| snap.pages.get(&page_idx).cloned());
                let siblings = page_store.sibling_segments_for_page(page_idx, seg.id);
                let sibling_needs_refresh = siblings.iter().any(|sib| {
                    let sib_local = (guest_addr.saturating_sub(sib.base_addr) / PAGE_SIZE) as usize;
                    sib.page_needs_refresh(sib_local, needed_mask, write_gen, current_mapping_gen)
                });
                let needs_refresh = isolated_snapshot.is_some()
                    || seg.page_needs_refresh(
                        local_page,
                        needed_mask,
                        write_gen,
                        current_mapping_gen,
                    )
                    || sibling_needs_refresh;
                if needs_refresh {
                    refresh_jobs.push(PageRefreshJob {
                        page_idx,
                        subpage_mask: needed_mask,
                        segment: seg,
                        local_page,
                        watch_gen: now_watch_gen,
                        mapping_gen: current_mapping_gen,
                        isolated_snapshot,
                    });
                }
            }
        }

        for (execution_index, tmpl) in templates.iter().enumerate() {
            let repeated_in_batch = !seen_templates.insert(tmpl.id);
            let prior_serialized_fence = match tmpl.replay_capability {
                ReplayCapability::ConcurrentSafe => {
                    if repeated_in_batch {
                        concurrent_replays += 1;
                    }
                    None
                }
                ReplayCapability::SerializedSharedTarget => {
                    let pending = leases_mgr.pending_serialized_fence(tmpl.id);
                    if repeated_in_batch || pending.is_some() {
                        serialized_replays += 1;
                    }
                    pending.or(repeated_in_batch.then_some(fence))
                }
            };

            let ephemeral_slot = slot_pool.acquire();
            ephemeral_slots.push(ephemeral_slot);

            // Validate/rebind every dynamic binding in this template.
            let mut bindings = Vec::with_capacity(tmpl.dynamic_bindings.len());
            let mut rebound_count = 0usize;
            let mut sync_required_count = 0usize;

            for binding in &tmpl.dynamic_bindings {
                let len = binding.len.max(1);
                let default_seg =
                    page_store.resolve_segment(binding.guest_addr, len, &mut gpu_va_for_base);
                if scratch.leased_ids.insert(default_seg.id) {
                    leases.push(page_store.lease_segment(Arc::clone(&default_seg), submission_id));
                }

                // 1. Check authoritative GPU write coherence first for draw/buffer inputs.
                if binding.kind.is_draw_input()
                    || matches!(
                        binding.kind,
                        AccessKind::RootSrv
                            | AccessKind::RootCbv
                            | AccessKind::DescriptorTableBuffer
                    )
                {
                    match coherence.resolve_draw_input_on_queue(
                        binding.guest_addr,
                        len,
                        default_seg.id,
                        queue,
                    ) {
                        InputResolution::AliasToWriter(writer) => {
                            if let Some(writer_seg) = page_store.segment_by_id(writer.backing_id) {
                                if scratch.leased_ids.insert(writer_seg.id) {
                                    leases
                                        .push(page_store.lease_segment(writer_seg, submission_id));
                                }
                                let gpu_va = writer
                                    .gpu_va_for(binding.guest_addr)
                                    .unwrap_or(writer.backing_gpu_va);
                                let byte_offset =
                                    binding.guest_addr.saturating_sub(writer.backing_base);
                                rebound_count += 1;
                                bindings.push(BindingResolution::Rebind {
                                    slot_index: binding.slot_index,
                                    backing_id: writer.backing_id,
                                    host_gpu_va: gpu_va,
                                    byte_offset,
                                    reason: RebindReason::AuthoritativeGpuWriter,
                                });
                                continue;
                            }
                        }
                        InputResolution::RequiresSync { overlapping } => {
                            let offset = binding.guest_addr.saturating_sub(default_seg.base_addr);
                            sync_required_count += 1;
                            bindings.push(BindingResolution::SyncRequired {
                                slot_index: binding.slot_index,
                                backing_id: default_seg.id,
                                host_gpu_va: default_seg.host_gpu_va.saturating_add(offset),
                                overlapping_writers: overlapping,
                            });
                            continue;
                        }
                        InputResolution::UseDefault => {}
                    }
                }

                // 2. Validate cached BackingHint against the live canonical PageStore.
                let offset = binding.guest_addr.saturating_sub(default_seg.base_addr);
                let host_gpu_va = default_seg.host_gpu_va.saturating_add(offset);
                match binding.hint {
                    Some(hint) => {
                        if let Some(valid_seg) =
                            page_store.validate_hint_range(hint, binding.guest_addr, len)
                            && valid_seg.id == default_seg.id
                        {
                            bindings.push(BindingResolution::KeepBaked {
                                slot_index: binding.slot_index,
                                backing_id: valid_seg.id,
                                host_gpu_va,
                            });
                        } else {
                            let reason = if page_store.segment_by_id(hint.backing_id).is_none() {
                                RebindReason::BackingEvicted
                            } else {
                                RebindReason::MappingChanged
                            };
                            rebound_count += 1;
                            bindings.push(BindingResolution::Rebind {
                                slot_index: binding.slot_index,
                                backing_id: default_seg.id,
                                host_gpu_va,
                                byte_offset: offset,
                                reason,
                            });
                        }
                    }
                    None => {
                        rebound_count += 1;
                        bindings.push(BindingResolution::Rebind {
                            slot_index: binding.slot_index,
                            backing_id: default_seg.id,
                            host_gpu_va,
                            byte_offset: offset,
                            reason: RebindReason::NoHint,
                        });
                    }
                }
            }

            // Publish this template's recorded GPU writes and CPU copies into CoherenceTracker
            // in exact submission order so subsequent templates in the same batch (or later
            // submissions) immediately observe the authoritative producer!
            for phase in &tmpl.phases {
                for copy in &phase.cpu_copies {
                    coherence.record_cpu_overwrite(copy.dst, copy.len);
                }
                for write in &phase.gpu_writes {
                    let writer_seg = write
                        .writer_backing_hint
                        .and_then(|id| page_store.segment_by_id(id))
                        .unwrap_or_else(|| {
                            page_store.resolve_segment(
                                write.guest_start,
                                write.len.max(1),
                                &mut gpu_va_for_base,
                            )
                        });
                    if scratch.leased_ids.insert(writer_seg.id) {
                        leases
                            .push(page_store.lease_segment(Arc::clone(&writer_seg), submission_id));
                    }
                    let write_end = write.guest_start.saturating_add(write.len);
                    writer_seg.mark_gpu_written(
                        write.guest_start,
                        write_end,
                        writer_seg.id,
                        submission_id,
                        fence,
                    );
                    if write.len > 0 {
                        let first_page = write.guest_start / PAGE_SIZE;
                        let last_page = write_end.saturating_sub(1) / PAGE_SIZE;
                        for page_idx in first_page..=last_page {
                            for sib in page_store.sibling_segments_for_page(page_idx, writer_seg.id)
                            {
                                sib.mark_gpu_written(
                                    write.guest_start,
                                    write_end,
                                    writer_seg.id,
                                    submission_id,
                                    fence,
                                );
                            }
                        }
                    }
                    coherence.record_gpu_write_on_queue(
                        queue,
                        write.guest_start,
                        write.len,
                        writer_seg.id,
                        writer_seg.base_addr,
                        writer_seg.host_gpu_va,
                        submission_id,
                        fence,
                        write.kind,
                    );
                }
            }

            executions.push(ExecutionInstance {
                template_id: tmpl.id,
                execution_index,
                ephemeral_slot,
                required_prior_fence: prior_serialized_fence,
                bindings,
                rebound_count,
                sync_required_count,
            });
        }

        // Preserve buffer capacity in scratch for next submission.
        scratch.raw_ranges = merged_ranges;
        scratch.raw_ranges.clear();

        SubmissionPlan {
            submission_id,
            fence,
            watch_queries,
            refresh_jobs,
            unique_pages_inspected,
            raw_steps_folded,
            executions,
            serialized_replays,
            concurrent_replays,
            leases,
            ephemeral_slots,
        }
    }

    /// Executes the deduplicated [`PageRefreshJob`]s of a [`SubmissionPlan`].
    ///
    /// Reads each dirty guest 64 KiB page **at most once** and fans out the
    /// committed bytes to any sibling live segments (such as a contiguous
    /// cross-4MiB span overlapping a single-cell segment) so single-cell and
    /// cross-cell views remain byte-identical without duplicate guest reads.
    ///
    /// Returns `(pages_copied_complete, pages_transient_zero, pages_from_snapshot)`.
    pub fn execute_refreshes(
        plan: &SubmissionPlan,
        page_store: &PageStore,
        reader: &dyn GuestMemoryReader,
    ) -> (usize, usize, usize) {
        let mut complete = 0usize;
        let mut transient_zero = 0usize;
        let mut from_snapshot = 0usize;
        let mut buf = vec![0u8; PAGE_SIZE as usize];

        for job in &plan.refresh_jobs {
            if job.isolated_snapshot.is_some() {
                // Isolated submit-time snapshots are consumed directly by this
                // submission's staging upload and intentionally do NOT overwrite
                // canonical PageStore bytes with older data.
                from_snapshot += 1;
                continue;
            }
            let outcome = reader.read_page(job.page_idx, &mut buf);
            let siblings = page_store.sibling_segments_for_page(job.page_idx, job.segment.id);
            let page_addr = job.page_idx.saturating_mul(PAGE_SIZE);
            match outcome {
                PageCopyOutcome::Complete => {
                    job.segment.commit_page_refresh(
                        job.local_page,
                        job.subpage_mask,
                        job.watch_gen,
                        job.mapping_gen,
                        PageCopyOutcome::Complete,
                        Some(&buf),
                    );
                    for sib in &siblings {
                        if let Some(off) = page_addr.checked_sub(sib.base_addr) {
                            let sib_local = (off / PAGE_SIZE) as usize;
                            sib.commit_page_refresh(
                                sib_local,
                                job.subpage_mask,
                                job.watch_gen,
                                job.mapping_gen,
                                PageCopyOutcome::Complete,
                                Some(&buf),
                            );
                        } else {
                            let slice_start = (sib.base_addr - page_addr) as usize;
                            let slice_len =
                                (sib.len as usize).min(buf.len().saturating_sub(slice_start));
                            sib.commit_page_refresh(
                                0,
                                job.subpage_mask,
                                job.watch_gen,
                                job.mapping_gen,
                                PageCopyOutcome::Complete,
                                (slice_len > 0).then(|| &buf[slice_start..slice_start + slice_len]),
                            );
                        }
                    }
                    complete += 1;
                }
                PageCopyOutcome::TransientZero => {
                    page_store.note_transient_zero();
                    job.segment.commit_page_refresh(
                        job.local_page,
                        FULL_SUBPAGE_MASK,
                        job.watch_gen,
                        job.mapping_gen,
                        PageCopyOutcome::TransientZero,
                        None,
                    );
                    for sib in &siblings {
                        let sib_local =
                            (page_addr.saturating_sub(sib.base_addr) / PAGE_SIZE) as usize;
                        sib.commit_page_refresh(
                            sib_local,
                            FULL_SUBPAGE_MASK,
                            job.watch_gen,
                            job.mapping_gen,
                            PageCopyOutcome::TransientZero,
                            None,
                        );
                    }
                    transient_zero += 1;
                }
            }
        }
        (complete, transient_zero, from_snapshot)
    }

    /// Commits a prepared [`SubmissionPlan`]'s leases into [`LeaseManager`] so
    /// they stay alive strictly until `plan.fence` completes.
    pub fn commit_leases(
        plan: SubmissionPlan,
        templates: &[Arc<CompiledCommandTemplate>],
        leases_mgr: &LeaseManager,
    ) -> CommittedSubmission {
        let serialized_templates: Vec<TemplateId> = templates
            .iter()
            .filter(|t| t.replay_capability == ReplayCapability::SerializedSharedTarget)
            .map(|t| t.id)
            .collect();
        leases_mgr.track_submission(
            plan.submission_id,
            plan.fence,
            plan.leases,
            plan.ephemeral_slots,
            serialized_templates,
        );
        CommittedSubmission {
            submission_id: plan.submission_id,
            fence: plan.fence,
            unique_pages_inspected: plan.unique_pages_inspected,
            pages_refreshed: plan.refresh_jobs.len(),
            raw_steps_folded: plan.raw_steps_folded,
            serialized_replays: plan.serialized_replays,
            concurrent_replays: plan.concurrent_replays,
            executions: plan.executions,
        }
    }
}

/// Summary returned after committing a submission's leases into [`LeaseManager`].
pub struct CommittedSubmission {
    pub submission_id: u64,
    pub fence: u64,
    pub unique_pages_inspected: u64,
    pub pages_refreshed: usize,
    pub raw_steps_folded: usize,
    pub serialized_replays: usize,
    pub concurrent_replays: usize,
    pub executions: Vec<ExecutionInstance>,
}
