//! Reversible integration bridge for VictoryX Prebuilding Architecture v2
//! (`VICTORY_PREBUILD_V2=1`; off by default to preserve the existing public
//! implementation as a rollback baseline; A/B-capable in diagnostics builds).
//!
//! Also hosts the narrowly scoped standalone correctness switch
//! `VICTORY_NO_CACHE_ZEROS=1` (independently A/B-able, and automatically active
//! under `VICTORY_PREBUILD_V2=1`) which prevents transient guest remap/unmap
//! zero-reads from being stamped fresh into shadow page tables.
//!
//! Connects [`victory_prebuild`] into `victory-gpu`'s live D3D12 command
//! recording, shadow-backing, draw-input routing, submission preparation,
//! repeated execution, compact recording eviction/rematerialization, and
//! fence-retirement paths:
//!
//! 1. **Canonical loose segments & cross-segment spans (`shadow.rs`)**: Maps
//!    overlapping sized and lengthless loose window asks inside the same 4 MiB
//!    cell onto one canonical 4 MiB aligned key, and maps cross-4 MiB views
//!    onto contiguous canonical multi-cell spans without truncation.
//! 2. **Transient-zero protection (`shadow.rs`, `host.rs`)**: Exact per-call /
//!    per-worker `thread_source_zero_count()` isolation prevents failed guest
//!    reads during concurrent remaps from stamping pages as fresh.
//! 3. **Cross-list & multi-write coherence (`host/draw_inputs.rs`, `host/place.rs`, `host.rs`)**:
//!    Replaces the single-slot `Option<ExactWrite>` with `CoherenceTracker`,
//!    tracking multiple disjoint GPU copies and shader UAV writes across lists
//!    and superseding them on CPU overwrites or remaps, holding only `Weak<Shadow>`.
//! 4. **Close-time compiled templates & single-pass submission prep (`host.rs`)**:
//!    Compiles a `CompiledCommandTemplate` at `HostList::close()` (off the
//!    submitting thread) and merges pre-sorted canonical page spans in one
//!    linear pass at `Host::submit()`, preserving full parity with
//!    `VICTORY_PREP_PIPELINE` and `VICTORY_LIST_FOLD`.
//! 5. **Compact persistent recording retention, idle eviction & rematerialization (`list/thin.rs`, `list.rs`)**:
//!    Retains eligible closed thin recordings as compact word streams with
//!    verified COM object refcounts, actually drops idle `HostList`, `RootSlots`,
//!    `RecordingDescriptors`, and `Deferred` strong references once all in-flight
//!    executions land, and safely rematerializes on demand if executed again.
//! 6. **Stall-free concurrent replay for immutable lists (`host/replay.rs`)**:
//!    Allows immutable, readback-free, prelude-free recordings to re-execute
//!    without stalling the submission lane waiting for `landed_through()`.

use std::sync::OnceLock;

/// Whether Prebuilding Architecture v2 is enabled (`VICTORY_PREBUILD_V2=1`).
///
/// Defaults to `false` so the existing public implementation remains intact as
/// a rollback baseline. Strictly startup-only (never toggled mid-run via
/// `VICTORY_AB`, because V2 changes shadow keying, coherence tracking, and
/// recording lifecycle invariants across submissions).
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let enabled = crate::switch::on("VICTORY_PREBUILD_V2");
        if enabled {
            tracing::info!(
                "VICTORY_PREBUILD_V2=1: canonical loose segments, compact idle eviction & rematerialization, submission-ordered coherence, and transient-zero guard enabled"
            );
        }
        enabled
    })
}

#[cfg(test)]
thread_local! {
    static TEST_NO_CACHE_ZEROS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// RAII thread-local override for [`no_cache_zeros`] in unit/integration tests
/// so CI runs can exercise `VICTORY_NO_CACHE_ZEROS=1` without mutating process
/// environment variables or racing with parallel test threads.
#[cfg(test)]
pub(crate) struct ScopedNoCacheZeros(Option<bool>);

#[cfg(test)]
impl ScopedNoCacheZeros {
    pub(crate) fn enable() -> Self {
        let prev = TEST_NO_CACHE_ZEROS.with(|c| c.replace(Some(true)));
        Self(prev)
    }
}

#[cfg(test)]
impl Drop for ScopedNoCacheZeros {
    fn drop(&mut self) {
        TEST_NO_CACHE_ZEROS.with(|c| c.set(self.0));
    }
}

/// Whether transient zero-filled guest reads during concurrent remaps are
/// prevented from being stamped fresh into shadow page tables
/// (`VICTORY_NO_CACHE_ZEROS=1`, or implied by `VICTORY_PREBUILD_V2=1`).
///
/// Defaults to `false` when both switches are off so legacy behavior is
/// preserved verbatim. Supports live A/B toggling via `VICTORY_AB` in
/// diagnostics builds so the transient-zero correctness fix can be validated
/// independently of the broader Prebuild v2 architecture.
pub fn no_cache_zeros() -> bool {
    #[cfg(test)]
    if let Some(forced) = TEST_NO_CACHE_ZEROS.with(std::cell::Cell::get) {
        return forced;
    }
    if on() {
        return true;
    }
    #[cfg(all(windows, feature = "diagnostics"))]
    if let Some(active) = crate::ab::pick("VICTORY_NO_CACHE_ZEROS") {
        return active;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let enabled = crate::switch::on("VICTORY_NO_CACHE_ZEROS");
        if enabled {
            tracing::info!(
                "VICTORY_NO_CACHE_ZEROS=1: transient remap/unmap zero-reads will not be stamped fresh in shadow page tables"
            );
        }
        enabled
    })
}

#[cfg(windows)]
mod win {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, OnceLock, RwLock, Weak};

    use victory_prebuild::{
        BackingId, CanonicalPageRange, CompiledCommandTemplate, InputResolution, PageStoreConfig,
        PrebuildRuntime, ReplayCapability, TemplateBuilder, WriteKind, canonical_loose_span,
        coalesce_page_ranges,
    };

    use crate::shadow::Shadow;

    /// Global `PrebuildRuntime` coordinating `PageStore`, `CoherenceTracker`,
    /// `EphemeralSlotPool`, `LeaseManager`, and `SubmissionPlanner`.
    pub(crate) fn runtime() -> &'static PrebuildRuntime {
        static RT: OnceLock<PrebuildRuntime> = OnceLock::new();
        RT.get_or_init(|| {
            PrebuildRuntime::new(PageStoreConfig {
                // Host D3D12 resources own the real memory; no duplicate CPU Vec needed.
                allocate_cpu_storage: false,
                idle_submission_threshold: 4,
            })
        })
    }

    /// Non-owning lookup table mapping `BackingId` -> `Weak<Shadow>` so
    /// `CoherenceTracker` can route draw inputs across lists without ever
    /// pinning idle shadows in memory.
    static SHADOWS: OnceLock<RwLock<HashMap<BackingId, Weak<Shadow>>>> = OnceLock::new();
    /// Reverse index mapping `Shadow::id()` -> `BackingId`.
    static SHADOW_TO_BACKING: OnceLock<RwLock<HashMap<u64, BackingId>>> = OnceLock::new();

    /// Diagnostics counters:
    /// [0] canonical loose lookups
    /// [1] cross-list/multi-write draw input aliases
    /// [2] transient-zero pages kept stale
    /// [3] templates compiled at close
    /// [4] single-pass watch-range merges
    /// [5] concurrent replays without stall
    /// [6] compact persistent recordings retained
    /// [7] recordings pinned (external host API touched)
    /// [8] recordings pinned (referenced COM object already released)
    /// [9] idle recordings whose host materialization was evicted
    /// [10] host RootSlots window holds released on idle eviction
    /// [11] host RootSlots window bytes released on idle eviction
    /// [12] evicted recordings rematerialized on replay
    static COUNTS: [AtomicU64; 13] = [const { AtomicU64::new(0) }; 13];

    fn shadows_map() -> &'static RwLock<HashMap<BackingId, Weak<Shadow>>> {
        SHADOWS.get_or_init(|| RwLock::new(HashMap::new()))
    }

    fn shadow_to_backing() -> &'static RwLock<HashMap<u64, BackingId>> {
        SHADOW_TO_BACKING.get_or_init(|| RwLock::new(HashMap::new()))
    }

    /// Maps any loose window request `[address, end)` onto the canonical 4 MiB
    /// aligned loose segment span (or contiguous multi-4 MiB span when a view
    /// crosses a 4 MiB boundary), eliminating overlapping sized/tail windows.
    #[inline]
    pub(crate) fn canonical_loose_key(address: u64, end: u64) -> (u64, u64) {
        COUNTS[0].fetch_add(1, Ordering::Relaxed);
        canonical_loose_span(address, end)
    }

    /// Registers a `Shadow` in the canonical `PageStore` (if not already
    /// registered) and returns its stable ABA-free [`BackingId`].
    pub(crate) fn ensure_backing_id(shadow: &Arc<Shadow>) -> BackingId {
        let shadow_id = shadow.id();
        if let Some(&id) = shadow_to_backing()
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&shadow_id)
        {
            return id;
        }
        let (start, len) = shadow.span();
        let gpu_va = shadow.gpu(start);
        let rt = runtime();
        let seg = if shadow.window_bytes().is_some() {
            rt.page_store
                .get_or_create_loose_span(start, len, |_| gpu_va)
        } else {
            rt.page_store.register_named_buffer(start, len, gpu_va)
        };
        let id = seg.id;
        shadow_to_backing()
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(shadow_id, id);
        shadows_map()
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, Arc::downgrade(shadow));
        id
    }

    /// Records an exact full-range GPU copy (`place_copy` / `CopyBufferRegion`)
    /// into `CoherenceTracker`, supporting multiple disjoint copies per list
    /// and cross-list producers.
    pub(crate) fn record_exact_gpu_copy(shadow: &Arc<Shadow>, dst: u64, len: u64) {
        if !super::on() || len == 0 {
            return;
        }
        let backing_id = ensure_backing_id(shadow);
        let (base, _) = shadow.span();
        let base_gpu = shadow.gpu(base);
        runtime().coherence.record_gpu_write(
            dst,
            len,
            backing_id,
            base,
            base_gpu,
            0,
            0,
            WriteKind::ExactGpuCopy,
        );
    }

    /// Records a shader UAV write declaration into `CoherenceTracker`.
    pub(crate) fn record_shader_uav_write(
        shadow: &Arc<Shadow>,
        dst: u64,
        len: u64,
        submission_id: u64,
        fence: u64,
    ) {
        if !super::on() || len == 0 {
            return;
        }
        let backing_id = ensure_backing_id(shadow);
        let (base, _) = shadow.span();
        let base_gpu = shadow.gpu(base);
        runtime().coherence.record_gpu_write(
            dst,
            len,
            backing_id,
            base,
            base_gpu,
            submission_id,
            fence,
            WriteKind::GpuShaderUav,
        );
    }

    /// Binds pending in-list GPU write intervals to `submission_id` so they
    /// retire automatically once `bury(submission_id)` runs after landing.
    pub(crate) fn assign_submission_fence(submission_id: u64) {
        if !super::on() {
            return;
        }
        runtime()
            .coherence
            .assign_fence(submission_id, submission_id);
    }

    /// Records a CPU overwrite (`Step::Copy`), superseding older GPU write
    /// intervals over `[dst, dst + len)`.
    pub(crate) fn record_cpu_copy(dst: u64, len: u64) {
        if !super::on() || len == 0 {
            return;
        }
        runtime().coherence.record_cpu_overwrite(dst, len);
    }

    /// Propagates guest virtual-memory remaps/unmaps to `PageStore` and
    /// `CoherenceTracker`.
    pub(crate) fn on_guest_remap(start: u64, len: u64) {
        if !super::on() || len == 0 {
            return;
        }
        runtime().on_guest_remap(start, len);
    }

    /// Notes that a guest read encountered a transient unmapped/remapping page
    /// and substituted zeros; the caller must NOT stamp that page fresh.
    pub(crate) fn note_transient_zero() {
        COUNTS[2].fetch_add(1, Ordering::Relaxed);
        runtime().page_store.note_transient_zero();
    }

    /// Notes that a closed recording retained a compact command stream for
    /// idle eviction and safe rematerialization.
    pub(crate) fn note_compact_retained() {
        COUNTS[6].fetch_add(1, Ordering::Relaxed);
    }

    /// Notes that a closed recording stayed pinned because an external host API
    /// recorded directly onto its back list.
    pub(crate) fn note_pinned_external() {
        COUNTS[7].fetch_add(1, Ordering::Relaxed);
    }

    /// Notes that a closed recording stayed pinned because a referenced title
    /// COM object had already reached refcount 0 before translation finished.
    pub(crate) fn note_pinned_released_object() {
        COUNTS[8].fetch_add(1, Ordering::Relaxed);
    }

    /// Notes that an idle closed recording evicted its host materialization
    /// (`HostList`, `RootSlots`, `RecordingDescriptors`) after its last flight
    /// landed, releasing `root_windows` strong window holds (`root_bytes` bytes).
    pub(crate) fn note_idle_evicted(root_windows: u64, root_bytes: u64) {
        COUNTS[9].fetch_add(1, Ordering::Relaxed);
        COUNTS[10].fetch_add(root_windows, Ordering::Relaxed);
        COUNTS[11].fetch_add(root_bytes, Ordering::Relaxed);
    }

    /// Notes that an evicted closed recording was safely rematerialized from
    /// its compact command stream upon re-execution.
    pub(crate) fn note_rematerialized() {
        COUNTS[12].fetch_add(1, Ordering::Relaxed);
    }

    /// Resolves draw input `[address, address + len)` against the unified
    /// `CoherenceTracker` across in-list and cross-list GPU producers.
    ///
    /// Returns `Some(writer_shadow)` if a distinct, live, published GPU writer
    /// backing holds the authoritative bytes for the full range.
    pub(crate) fn resolve_draw_input_alias(
        address: u64,
        len: u64,
        default: &Arc<Shadow>,
    ) -> Option<Arc<Shadow>> {
        if !super::on() || len == 0 || default.in_place() {
            return None;
        }
        let default_id = ensure_backing_id(default);
        match runtime()
            .coherence
            .resolve_draw_input(address, len, default_id)
        {
            InputResolution::AliasToWriter(writer) => {
                let candidate = shadows_map()
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&writer.backing_id)
                    .and_then(Weak::upgrade)?;
                if Arc::ptr_eq(&candidate, default) || !candidate.current_draw_input() {
                    return None;
                }
                COUNTS[1].fetch_add(1, Ordering::Relaxed);
                Some(candidate)
            }
            InputResolution::UseDefault | InputResolution::RequiresSync { .. } => None,
        }
    }

    /// Compiles a closed command list's deferred operations into an immutable
    /// [`CompiledCommandTemplate`] off the submitting thread.
    pub(crate) fn compile_template(
        mut builder: TemplateBuilder,
        has_fixed_readback: bool,
        uses_indirect_budget: bool,
    ) -> Arc<CompiledCommandTemplate> {
        if has_fixed_readback {
            builder.mark_fixed_readback();
        }
        if uses_indirect_budget {
            builder.mark_uses_indirect_budget();
        }
        COUNTS[3].fetch_add(1, Ordering::Relaxed);
        builder.finish()
    }

    /// Merges pre-compiled canonical page spans across a submission's templates
    /// into one minimal coalesced list of `(start_byte, end_byte)` write-watch
    /// ranges without walking raw per-step arrays.
    pub(crate) fn merge_watch_ranges(
        templates: &[Option<&Arc<CompiledCommandTemplate>>],
    ) -> Option<Vec<(usize, usize)>> {
        if !super::on() || templates.is_empty() || templates.iter().any(Option::is_none) {
            return None;
        }
        let mut all: Vec<CanonicalPageRange> = Vec::new();
        for tmpl in templates.iter().flatten() {
            all.extend_from_slice(&tmpl.all_read_pages);
        }
        let merged = coalesce_page_ranges(all);
        COUNTS[4].fetch_add(1, Ordering::Relaxed);
        let page_bytes = victory_prebuild::PAGE_SIZE;
        Some(
            merged
                .into_iter()
                .map(|r| {
                    (
                        (r.first_page * page_bytes) as usize,
                        (r.end_page * page_bytes) as usize,
                    )
                })
                .collect(),
        )
    }

    /// Returns true if a closed recording is immutable and safe for concurrent
    /// replay without stalling the submission lane in `replay::prepare`.
    pub(crate) fn can_concurrent_replay(
        template: Option<&Arc<CompiledCommandTemplate>>,
        has_mutable_prelude_or_readback: bool,
    ) -> bool {
        if !super::on() || has_mutable_prelude_or_readback {
            return false;
        }
        let ok = template.is_some_and(|t| {
            t.replay_capability == ReplayCapability::ConcurrentSafe && !t.uses_indirect_budget
        });
        if ok {
            COUNTS[5].fetch_add(1, Ordering::Relaxed);
        }
        ok
    }

    /// Retires completed GPU fences in the global `PrebuildRuntime` and prunes
    /// dead weak shadow entries periodically.
    pub(crate) fn on_fence_landed(finished_fence: u64) {
        if !super::on() {
            return;
        }
        let rt = runtime();
        let _ = rt.on_fence_complete(finished_fence, false);
        if finished_fence.is_multiple_of(64) {
            shadows_map()
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|_, w| w.strong_count() > 0);
        }
    }

    /// Snapshot of current counters (for unit tests and diagnostics).
    #[cfg(test)]
    pub(crate) fn counts_snapshot() -> [u64; 13] {
        COUNTS.each_ref().map(|a| a.load(Ordering::Relaxed))
    }

    /// Periodic telemetry line for the frame summary.
    pub(crate) fn line(frames: f64) {
        if !super::on() && !super::no_cache_zeros() {
            return;
        }
        let frames = frames.max(1.0);
        let c = COUNTS.each_ref().map(|a| a.swap(0, Ordering::Relaxed) as f64 / frames);
        if !super::on() {
            if c[2] > 0.0 {
                tracing::info!(
                    "transient-zero guard per frame (VICTORY_NO_CACHE_ZEROS=1): {:.2} transient-zero pages kept stale",
                    c[2],
                );
            }
            return;
        }
        let metrics = runtime().page_store.metrics();
        tracing::info!(
            "prebuild v2 per frame (VICTORY_PREBUILD_V2=1): {:.1} canonical loose lookups, {:.1} cross-list/multi-write aliases, \
             {:.2} transient-zero pages kept stale, {:.1} templates compiled at close, {:.1} single-pass watch merges, \
             {:.1} stall-free concurrent replays; retention: {:.1} compact retained, {:.1} idle evicted ({:.1} root windows / {:.1} MiB released), \
             {:.1} rematerialized, {:.2} pinned(ext) / {:.2} pinned(released); store: {} loose + {} cross segments ({} MiB, {} MiB overlap)",
            c[0],
            c[1],
            c[2],
            c[3],
            c[4],
            c[5],
            c[6],
            c[9],
            c[10],
            c[11] / (1024.0 * 1024.0),
            c[12],
            c[7],
            c[8],
            metrics.live_loose_segments,
            metrics.live_cross_segments,
            metrics.total_loose_bytes >> 20,
            metrics.overlap_bytes >> 20,
        );
    }
}

#[cfg(windows)]
pub(crate) use win::*;

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn canonical_loose_key_handles_single_cell_and_cross_cell_spans() {
        let seg = victory_prebuild::SEGMENT_BYTES;
        // Single-cell sized and lengthless asks inside cell 3 collapse identically.
        assert_eq!(canonical_loose_key(seg * 3 + 0x100, seg * 3 + 0x200), (seg * 3, seg));
        assert_eq!(canonical_loose_key(seg * 3 + 0x3F_0000, seg * 3 + 0x3F_0001), (seg * 3, seg));
        // Cross-cell view spanning cell 3 -> cell 4 produces a contiguous 8 MiB span.
        assert_eq!(
            canonical_loose_key(seg * 3 + seg - 4096, seg * 4 + 8192),
            (seg * 3, seg * 2)
        );
    }

    #[test]
    fn default_switches_preserve_legacy_behavior() {
        // Unless explicitly enabled via env vars, both switches default off.
        if std::env::var_os("VICTORY_PREBUILD_V2").is_none() {
            assert!(!on());
            if std::env::var_os("VICTORY_NO_CACHE_ZEROS").is_none() {
                assert!(!no_cache_zeros());
            }
        }
    }
}
