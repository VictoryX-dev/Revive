//! VictoryX Prebuilding Architecture v2 (`victory-prebuild`).
//!
//! Separates persistent, immutable translated command templates from dynamic
//! submission-specific state, canonicalizes backing storage at 64 KiB page /
//! 4 MiB segment granularity, and tracks cross-list / cross-submission GPU and
//! CPU write coherence uniformly.
//!
//! ## Architectural pillars
//!
//! * [`page_store`]: Canonical non-overlapping [`PageStore`] eliminating
//!   overlapping window allocations, ~42% duplicate page copies, and permanent
//!   caching of transient remap zeros.
//! * [`coherence`]: Interval-partitioned [`CoherenceTracker`] tracking exact
//!   GPU copies, compute/UAV writes, CPU overwrites, and remap invalidations
//!   across within-list, cross-list, and cross-submission boundaries.
//! * [`template`]: Immutable [`CompiledCommandTemplate`] built at `Close()` off
//!   the submitting thread, retaining zero strong references to backing windows
//!   or per-execution scratch/prelude resources while idle.
//! * [`planner`]: Single-pass linear [`SubmissionPlanner`] with reusable
//!   scratch buffers, [`EphemeralSlotPool`] for stall-free concurrent replay of
//!   closed lists, isolated [`SubmitSnapshot`]s, and fence-bound [`LeaseManager`].

pub mod backing;
pub mod coherence;
pub mod eviction;
pub mod page_store;
pub mod planner;
pub mod template;
pub mod transient_zero;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

pub use backing::{
    BackingId, FULL_SUBPAGE_MASK, PAGE_SIZE, SEGMENT_BYTES, SEGMENT_PAGES, SUBPAGE_SIZE, SpanEntry,
    SpanOverlapIndex, canonical_loose_span,
};
pub use coherence::{
    AuthoritativeWrite, CoherenceTracker, InFlightReader, InputResolution, QueueId, WriteKind,
};
pub use eviction::{AdaptiveEvictionPolicy, EvictionPolicyConfig, RecordingEvictionState};
pub use page_store::{
    BackingHint, CanonicalPageState, CanonicalSegment, ExecutionLease, GpuPageOwner,
    PageCopyOutcome, PageStore, PageStoreConfig, PageStoreMetrics, PageValidity, SegmentKey,
    SegmentKind, subpage_mask_for_range,
};
pub use planner::{
    BindingResolution, CommittedSubmission, EphemeralSlotId, EphemeralSlotPool, ExecutionInstance,
    GuestMemoryReader, LeaseManager, PageRefreshJob, PlannerScratch, RebindReason, SubmissionPlan,
    SubmissionPlanner, SubmitSnapshot, WriteWatchSource,
};
pub use template::{
    AccessKind, CanonicalPageRange, CompiledCommandTemplate, CpuCopyOp, DynamicBinding, FillOp,
    GpuWriteDecl, PrepPhase, ReplayCapability, TemplateBuilder, TemplateId, coalesce_page_ranges,
};

/// Aggregate runtime diagnostics counters for [`PrebuildRuntime`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PrebuildStats {
    pub submissions_planned: u64,
    pub raw_steps_folded: u64,
    pub unique_pages_inspected: u64,
    pub unique_pages_refreshed: u64,
    pub bindings_kept_baked: u64,
    pub bindings_rebound: u64,
    pub bindings_sync_required: u64,
    pub concurrent_replays: u64,
    pub serialized_replays: u64,
    pub idle_segments_reclaimed: u64,
    pub idle_bytes_reclaimed: u64,
}

/// Unified runtime facade combining [`PageStore`], [`CoherenceTracker`],
/// [`EphemeralSlotPool`], [`LeaseManager`], and [`SubmissionPlanner`].
pub struct PrebuildRuntime {
    pub page_store: PageStore,
    pub coherence: CoherenceTracker,
    pub slot_pool: EphemeralSlotPool,
    pub leases: LeaseManager,
    pub planner: SubmissionPlanner,
    stats: [AtomicU64; 11],
}

impl PrebuildRuntime {
    pub fn new(config: PageStoreConfig) -> Self {
        Self {
            page_store: PageStore::new(config),
            coherence: CoherenceTracker::new(),
            slot_pool: EphemeralSlotPool::new(),
            leases: LeaseManager::new(),
            planner: SubmissionPlanner::new(),
            stats: [const { AtomicU64::new(0) }; 11],
        }
    }

    /// Notifies both [`PageStore`] and [`CoherenceTracker`] of a guest virtual
    /// memory remap or unmap over `[start, start + len)`.
    pub fn on_guest_remap(&self, start: u64, len: u64) -> u64 {
        self.coherence.invalidate_remap(start, len);
        self.page_store.on_guest_remap(start, len)
    }

    /// Plans a submission on [`QueueId::DIRECT`] in a single pass and records
    /// telemetry counters.
    pub fn plan_submission(
        &self,
        templates: &[Arc<CompiledCommandTemplate>],
        watch: &dyn WriteWatchSource,
        submit_snapshot: Option<&SubmitSnapshot>,
        scratch: &mut PlannerScratch,
        gpu_va_for_base: impl FnMut(u64) -> u64,
    ) -> SubmissionPlan {
        self.plan_submission_on_queue(
            QueueId::DIRECT,
            templates,
            watch,
            submit_snapshot,
            scratch,
            gpu_va_for_base,
        )
    }

    /// Plans a submission on `queue` in a single pass and records telemetry counters.
    pub fn plan_submission_on_queue(
        &self,
        queue: QueueId,
        templates: &[Arc<CompiledCommandTemplate>],
        watch: &dyn WriteWatchSource,
        submit_snapshot: Option<&SubmitSnapshot>,
        scratch: &mut PlannerScratch,
        gpu_va_for_base: impl FnMut(u64) -> u64,
    ) -> SubmissionPlan {
        let plan = self.planner.plan_on_queue(
            queue,
            templates,
            &self.page_store,
            &self.coherence,
            &self.slot_pool,
            &self.leases,
            watch,
            submit_snapshot,
            scratch,
            gpu_va_for_base,
        );
        self.stats[0].fetch_add(1, Ordering::Relaxed);
        self.stats[1].fetch_add(plan.raw_steps_folded as u64, Ordering::Relaxed);
        self.stats[2].fetch_add(plan.unique_pages_inspected, Ordering::Relaxed);
        self.stats[3].fetch_add(plan.refresh_jobs.len() as u64, Ordering::Relaxed);
        let mut kept = 0u64;
        let mut rebound = 0u64;
        let mut sync_req = 0u64;
        for exec in &plan.executions {
            for b in &exec.bindings {
                match b {
                    BindingResolution::KeepBaked { .. } => kept += 1,
                    BindingResolution::Rebind { .. } => rebound += 1,
                    BindingResolution::SyncRequired { .. } => sync_req += 1,
                }
            }
        }
        self.stats[4].fetch_add(kept, Ordering::Relaxed);
        self.stats[5].fetch_add(rebound, Ordering::Relaxed);
        self.stats[6].fetch_add(sync_req, Ordering::Relaxed);
        self.stats[7].fetch_add(plan.concurrent_replays as u64, Ordering::Relaxed);
        self.stats[8].fetch_add(plan.serialized_replays as u64, Ordering::Relaxed);
        plan
    }

    /// Executes refreshes and commits fence-bound leases for `plan`.
    pub fn execute_and_commit(
        &self,
        plan: SubmissionPlan,
        templates: &[Arc<CompiledCommandTemplate>],
        reader: &dyn GuestMemoryReader,
    ) -> (CommittedSubmission, (usize, usize, usize)) {
        let refresh_counts = SubmissionPlanner::execute_refreshes(&plan, &self.page_store, reader);
        let committed = SubmissionPlanner::commit_leases(plan, templates, &self.leases);
        (committed, refresh_counts)
    }

    /// Retires all in-flight submissions through `completed_fence` and optionally
    /// reclaims idle unleased segments.
    pub fn on_fence_complete(
        &self,
        completed_fence: u64,
        reclaim_idle: bool,
    ) -> (usize, usize, u64) {
        let (_subs, leases_released) =
            self.leases
                .retire_through(completed_fence, &self.slot_pool, &self.coherence);
        let (reclaimed_segs, reclaimed_bytes) = if reclaim_idle {
            self.page_store
                .reclaim_idle(self.leases.completed_submission())
        } else {
            (0, 0)
        };
        if reclaimed_segs > 0 {
            self.stats[9].fetch_add(reclaimed_segs as u64, Ordering::Relaxed);
            self.stats[10].fetch_add(reclaimed_bytes, Ordering::Relaxed);
        }
        (leases_released, reclaimed_segs, reclaimed_bytes)
    }

    /// Returns a snapshot of accumulated runtime statistics.
    pub fn stats(&self) -> PrebuildStats {
        PrebuildStats {
            submissions_planned: self.stats[0].load(Ordering::Relaxed),
            raw_steps_folded: self.stats[1].load(Ordering::Relaxed),
            unique_pages_inspected: self.stats[2].load(Ordering::Relaxed),
            unique_pages_refreshed: self.stats[3].load(Ordering::Relaxed),
            bindings_kept_baked: self.stats[4].load(Ordering::Relaxed),
            bindings_rebound: self.stats[5].load(Ordering::Relaxed),
            bindings_sync_required: self.stats[6].load(Ordering::Relaxed),
            concurrent_replays: self.stats[7].load(Ordering::Relaxed),
            serialized_replays: self.stats[8].load(Ordering::Relaxed),
            idle_segments_reclaimed: self.stats[9].load(Ordering::Relaxed),
            idle_bytes_reclaimed: self.stats[10].load(Ordering::Relaxed),
        }
    }
}
