//! Reversible integration bridge for VictoryX Prebuilding Architecture v2
//! (`VICTORY_PREBUILD_V2=1`; off by default to preserve the existing public
//! implementation as a rollback baseline; strictly startup-only).
//!
//! Also hosts the narrowly scoped standalone correctness switch
//! `VICTORY_NO_CACHE_ZEROS=1` (independently A/B-capable via `VICTORY_AB` in
//! diagnostics builds, and automatically active under `VICTORY_PREBUILD_V2=1`)
//! which prevents transient guest remap/unmap zero-reads from overwriting
//! authoritative GPU/prior bytes or stamping pages/ranges fresh.
//!
//! Connects [`victory_prebuild`]'s 5 production primitives into `victory-gpu`:
//!
//! 1. **Unified backing identity & cross-segment overlap coherence (`shadow.rs`, `backing.rs`)**:
//!    Uses `BackingId(shadow.id())` directly with `SpanOverlapIndex` (pruned on
//!    every shadow retirement path), canonical 4 MiB loose spans and contiguous
//!    multi-cell spans, unbounded `served_within` lookup, and overlap stale fan-out.
//! 2. **Transient-zero protection (`shadow.rs`, `host.rs`, `host/send.rs`, `transient_zero.rs`)**:
//!    Preserves fallback GPU/prior bytes on unmapped guest holes and invalidates
//!    both `copied.pages` and overlapping `copied.ranges` across direct and
//!    deferred paths using exact per-worker `thread_source_zero_count()`.
//! 3. **Submission-ordered GPU coherence (`host/draw_inputs.rs`, `host/place.rs`, `host.rs`, `queue.rs`, `coherence.rs`)**:
//!    Recording-time draw-input aliasing uses strictly per-list state honoring
//!    `can_alias_inputs(p)` and explicit `RequiresSync` GPU subrange merges;
//!    global `CoherenceTracker` publishes in submission order with real queue
//!    sync edges, cross-queue WAR reader hazard checks, and unconditional fence
//!    retirement in `on_fence_landed`.
//! 4. **Unified close-time prep & reservation-safe watch planning (`host/fold.rs`, `host.rs`, `watch_plan.rs`)**:
//!    Enables `fold::on()` at `HostList::close()` (accelerating all 4 submission
//!    passes without a duplicate template pass) and coalesces dynamic
//!    `shadow.asked_ahead()` spans through reusable `WatchRangePlanner` without
//!    merging touching Win32 `VirtualAlloc` reservations.
//! 5. **Guest-safe compact recording retention, adaptive eviction & off-lane rematerialization (`list/thin.rs`, `list.rs`, `eviction.rs`)**:
//!    Retains eligible closed thin recordings via weak watcher invalidation
//!    (never `AddRef`-ing guest COM objects), fails loudly on rematerialization
//!    errors instead of dropping lists, evicts lazily via `AdaptiveEvictionPolicy`,
//!    and schedules rematerialization off `victory-submit` onto `victory-list-*`.
//! 6. **Stall-free concurrent replay for immutable lists (`host/replay.rs`, `host.rs`)**:
//!    Precomputes lock-free `AtomicBool` replay safety at `HostList::close()`
//!    (disqualifying any GPU UAV write even on in-place/`VICTORY_WC_NO_BACK` early
//!    returns) with zero hot-path overhead when `VICTORY_PREBUILD_V2=0`.

use std::sync::OnceLock;

#[cfg(test)]
thread_local! {
    static TEST_PREBUILD_V2: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// RAII thread-local override for [`on`] in unit/integration tests so CI runs
/// can exercise `VICTORY_PREBUILD_V2=1` production paths without mutating
/// process environment variables or racing with parallel test threads.
#[cfg(test)]
pub(crate) struct ScopedPrebuildV2(Option<bool>);

#[cfg(test)]
impl ScopedPrebuildV2 {
    pub(crate) fn enable() -> Self {
        let prev = TEST_PREBUILD_V2.with(|c| c.replace(Some(true)));
        Self(prev)
    }
}

#[cfg(test)]
impl Drop for ScopedPrebuildV2 {
    fn drop(&mut self) {
        TEST_PREBUILD_V2.with(|c| c.set(self.0));
    }
}

/// Whether Prebuilding Architecture v2 is enabled (`VICTORY_PREBUILD_V2=1`).
///
/// Defaults to `false` so the existing public implementation remains intact as
/// a rollback baseline. Strictly startup-only (never toggled mid-run via
/// `VICTORY_AB`, because V2 changes shadow keying, coherence tracking, and
/// recording lifecycle invariants across submissions).
pub fn on() -> bool {
    #[cfg(test)]
    if let Some(forced) = TEST_PREBUILD_V2.with(std::cell::Cell::get) {
        return forced;
    }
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
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};

    use victory_prebuild::{
        BackingId, CoherenceTracker, InputResolution, QueueId, SpanOverlapIndex, WatchRangePlanner,
        WriteKind, canonical_loose_span,
    };

    use crate::shadow::Shadow;

    thread_local! {
        /// Active guest queue kind (`D3D12_COMMAND_LIST_TYPE`: 0=DIRECT,
        /// 2=COMPUTE, 3=COPY) for the submission currently executing on this
        /// thread.
        static CURRENT_SUBMIT_QUEUE: Cell<u32> = const { Cell::new(0) };
    }

    /// RAII guard restoring the active submission queue kind on drop.
    pub(crate) struct ScopedSubmitQueue(u32);

    impl Drop for ScopedSubmitQueue {
        fn drop(&mut self) {
            CURRENT_SUBMIT_QUEUE.with(|c| c.set(self.0));
        }
    }

    /// Sets the active guest queue kind for the current submission scope.
    pub(crate) fn enter_submit_queue(kind: u32) -> ScopedSubmitQueue {
        let prev = CURRENT_SUBMIT_QUEUE.with(|c| c.replace(kind));
        ScopedSubmitQueue(prev)
    }

    /// Maps a D3D12 command queue type (`0` = DIRECT, `2` = COMPUTE, `3` = COPY)
    /// to [`QueueId`].
    #[inline]
    pub(crate) fn queue_id_for_kind(kind: u32) -> QueueId {
        match kind {
            0 => QueueId::DIRECT,
            2 => QueueId::COMPUTE,
            3 => QueueId::COPY,
            other => QueueId(other),
        }
    }

    /// Returns the active [`QueueId`] for the current submission thread.
    #[inline]
    pub(crate) fn current_submit_queue() -> QueueId {
        queue_id_for_kind(CURRENT_SUBMIT_QUEUE.with(Cell::get))
    }

    /// Global submission-ordered [`CoherenceTracker`].
    pub(crate) fn coherence() -> &'static CoherenceTracker {
        static TRACKER: OnceLock<CoherenceTracker> = OnceLock::new();
        TRACKER.get_or_init(CoherenceTracker::new)
    }

    /// Non-owning lookup table mapping `BackingId(shadow.id())` -> `Weak<Shadow>`.
    ///
    /// Because `Shadow::id()` is globally unique and strictly monotonic across
    /// the process lifetime, `BackingId(shadow.id())` is ABA-free by
    /// construction with no secondary reverse table or duplicate segment store.
    static SHADOWS: OnceLock<RwLock<HashMap<BackingId, Weak<Shadow>>>> = OnceLock::new();

    /// Unbounded overlap index over live tracked shadows (loose windows AND
    /// named buffers), pruned immediately in [`on_shadow_retired`].
    static SPAN_INDEX: OnceLock<RwLock<SpanOverlapIndex>> = OnceLock::new();

    /// Maps guest fence address -> recent `(fence_value, producer_queue, host_submission)`
    /// signals so `queue::wait` can emit real cross-queue synchronization edges
    /// into `CoherenceTracker::record_queue_sync`, pruned on `on_fence_landed`.
    static FENCE_SIGNALS: OnceLock<RwLock<HashMap<usize, Vec<(u64, QueueId, u64)>>>> =
        OnceLock::new();

    /// Reusable reservation-safe [`WatchRangePlanner`] for `Host::submit` Pass 1
    /// (`Host::submit` already serializes on `self.submitted`, so contention is
    /// zero and per-submission `Vec` reallocations are eliminated — F-11, F-13).
    static WATCH_PLANNER: OnceLock<Mutex<WatchRangePlanner>> = OnceLock::new();

    /// Diagnostics counters:
    /// [0] canonical loose lookups
    /// [1] same-list multi-write draw input aliases
    /// [2] transient-zero pages kept stale
    /// [3] unused (retained slot for stable index numbering)
    /// [4] reservation-safe watch-range merges
    /// [5] stall-free concurrent replays avoided
    /// [6] compact persistent recordings retained
    /// [7] recordings pinned (external host API touched)
    /// [8] recordings pinned (referenced COM object already released)
    /// [9] idle recordings whose host materialization was evicted
    /// [10] host RootSlots window holds released on idle eviction
    /// [11] host RootSlots window bytes released on idle eviction
    /// [12] evicted recordings rematerialized on replay
    /// [13] explicit RequiresSync GPU subrange merges & submission coherence settles
    static COUNTS: [AtomicU64; 14] = [const { AtomicU64::new(0) }; 14];

    fn shadows_map() -> &'static RwLock<HashMap<BackingId, Weak<Shadow>>> {
        SHADOWS.get_or_init(|| RwLock::new(HashMap::new()))
    }

    fn span_index() -> &'static RwLock<SpanOverlapIndex> {
        SPAN_INDEX.get_or_init(|| RwLock::new(SpanOverlapIndex::new()))
    }

    fn fence_signals() -> &'static RwLock<HashMap<usize, Vec<(u64, QueueId, u64)>>> {
        FENCE_SIGNALS.get_or_init(|| RwLock::new(HashMap::new()))
    }

    /// Acquires the reusable reservation-safe [`WatchRangePlanner`] for
    /// `Host::submit` Pass 1 (`watch::ask_once`), merging only strictly
    /// overlapping dynamic spans (`a < last.1`) so distinct Win32
    /// `VirtualAlloc` reservations never merge (`F-11`, `F-13`).
    pub(crate) fn plan_watch_ranges(
        spans: impl IntoIterator<Item = (usize, usize)>,
    ) -> std::sync::MutexGuard<'static, WatchRangePlanner> {
        let mut guard = WATCH_PLANNER
            .get_or_init(|| Mutex::new(WatchRangePlanner::new()))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.begin();
        for (from, to) in spans {
            guard.push(from, to);
        }
        let _ = guard.finish();
        COUNTS[4].fetch_add(1, Ordering::Relaxed);
        guard
    }

    /// Maps any loose window request `[address, end)` onto the canonical 4 MiB
    /// aligned loose segment span (or contiguous multi-4 MiB span when a view
    /// crosses a 4 MiB boundary), eliminating overlapping sized/tail windows.
    #[inline]
    pub(crate) fn canonical_loose_key(address: u64, end: u64) -> (u64, u64) {
        COUNTS[0].fetch_add(1, Ordering::Relaxed);
        canonical_loose_span(address, end)
    }

    /// Returns the authoritative ABA-free [`BackingId`] directly wrapping
    /// `Shadow::id()`, registering `Weak<Shadow>` and its guest span in
    /// [`SPAN_INDEX`] on first observation (zero secondary ID allocation and
    /// zero duplicate `PageStore` segments — F-07).
    pub(crate) fn ensure_backing_id(shadow: &Arc<Shadow>) -> BackingId {
        let id = BackingId(shadow.id());
        if shadows_map()
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&id)
        {
            return id;
        }
        let (start, len) = shadow.span();
        let is_loose = shadow.window_bytes().is_some();
        shadows_map()
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, Arc::downgrade(shadow));
        span_index()
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, start, len, is_loose);
        id
    }

    /// Registers a newly published loose or named `Shadow` in [`SHADOWS`] and
    /// [`SPAN_INDEX`] when `VICTORY_PREBUILD_V2=1` so overlapping multi-cell
    /// windows maintain explicit overlap coherence (F-08).
    pub(crate) fn register_shadow(shadow: &Arc<Shadow>) {
        if !super::on() {
            return;
        }
        let _ = ensure_backing_id(shadow);
    }

    /// Retires a shadow from [`SHADOWS`], [`SPAN_INDEX`], and `CoherenceTracker`
    /// upon unregistration, idle eviction, replacement, or `Drop` (F-07).
    pub(crate) fn on_shadow_retired(shadow_id: u64) {
        if !super::on() {
            return;
        }
        let id = BackingId(shadow_id);
        let removed = shadows_map()
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id)
            .is_some();
        if removed {
            span_index()
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .remove(id);
            let _ = coherence().invalidate_backing(id);
        }
    }

    /// Marks overlapping sibling shadows stale over `[from, to)` when a GPU
    /// write lands or a guest remap occurs, maintaining explicit coherence
    /// across partially overlapping multi-cell spans and named buffers (F-08).
    pub(crate) fn notify_overlapping_shadows_stale(
        exclude_shadow_id: Option<u64>,
        from: usize,
        to: usize,
    ) {
        if !super::on() || from >= to {
            return;
        }
        let mut sibling_ids = Vec::new();
        span_index()
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .overlapping_siblings(
                from as u64,
                to as u64,
                exclude_shadow_id.map(BackingId),
                &mut sibling_ids,
            );
        if sibling_ids.is_empty() {
            return;
        }
        let live: Vec<Arc<Shadow>> = {
            let map = shadows_map().read().unwrap_or_else(|e| e.into_inner());
            sibling_ids
                .into_iter()
                .filter_map(|id| map.get(&id).and_then(Weak::upgrade))
                .collect()
        };
        for sibling in live {
            sibling.mark_pages_stale(from, to);
        }
    }

    /// Test helper: returns `(shadows_map_len, span_index_len)`.
    #[cfg(test)]
    pub(crate) fn tracked_backing_counts() -> (usize, usize) {
        let s = shadows_map().read().unwrap_or_else(|e| e.into_inner()).len();
        let i = span_index().read().unwrap_or_else(|e| e.into_inner()).len();
        (s, i)
    }

    /// Records a guest queue `Signal(fence, value)` in submission order so a
    /// subsequent consumer queue `Wait(fence, value)` establishes a concrete
    /// cross-queue synchronization edge in `CoherenceTracker` (F-02).
    pub(crate) fn note_queue_signal(
        queue_kind: u32,
        fence_addr: usize,
        fence_val: u64,
        host_submission: u64,
    ) {
        if !super::on() || fence_addr == 0 || host_submission == 0 {
            return;
        }
        let producer_q = queue_id_for_kind(queue_kind);
        let mut map = fence_signals().write().unwrap_or_else(|e| e.into_inner());
        let entries = map.entry(fence_addr).or_default();
        entries.push((fence_val, producer_q, host_submission));
        if entries.len() > 64 {
            let drain = entries.len() - 64;
            entries.drain(..drain);
        }
    }

    /// Records a satisfied guest queue `Wait(fence, value)`, publishing the
    /// corresponding cross-queue sync edge into `CoherenceTracker` (F-02).
    pub(crate) fn note_queue_wait(consumer_kind: u32, fence_addr: usize, fence_val: u64) {
        if !super::on() || fence_addr == 0 {
            return;
        }
        let consumer_q = queue_id_for_kind(consumer_kind);
        let syncs: Vec<(QueueId, u64)> = {
            let map = fence_signals().read().unwrap_or_else(|e| e.into_inner());
            map.get(&fence_addr)
                .map(|entries| {
                    entries
                        .iter()
                        .filter(|&&(v, producer_q, _)| v >= fence_val && producer_q != consumer_q)
                        .map(|&(_, producer_q, host_sub)| (producer_q, host_sub))
                        .collect()
                })
                .unwrap_or_default()
        };
        let coh = coherence();
        for (producer_q, host_sub) in syncs {
            coh.record_queue_sync(producer_q, host_sub, consumer_q);
        }
    }

    /// Records that the current queue waited on the internal copy queue
    /// (`Host::wait_ahead`) through `host_submission`.
    pub(crate) fn note_copy_queue_sync(host_submission: u64) {
        if !super::on() || host_submission == 0 {
            return;
        }
        let consumer_q = current_submit_queue();
        if consumer_q != QueueId::COPY {
            coherence().record_queue_sync(QueueId::COPY, host_submission, consumer_q);
        }
    }

    /// Publishes an actual submitted GPU write (`Step::Placed` or `Step::GpuWrite`)
    /// into the global `CoherenceTracker` strictly in submission order on the
    /// active queue with a concrete non-zero `submission_id` / fence (F-02, F-03).
    pub(crate) fn record_submitted_gpu_write(
        shadow: &Arc<Shadow>,
        dst: u64,
        len: u64,
        submission_id: u64,
        kind: WriteKind,
    ) {
        if !super::on() || len == 0 || submission_id == 0 {
            return;
        }
        let backing_id = ensure_backing_id(shadow);
        let (base, _) = shadow.span();
        let base_gpu = shadow.gpu(base);
        let queue = current_submit_queue();
        coherence().record_gpu_write_on_queue(
            queue,
            dst,
            len,
            backing_id,
            base,
            base_gpu,
            submission_id,
            submission_id,
            kind,
        );
    }

    /// Registers an active in-flight GPU reader (`Step::Refresh`) on the active
    /// submission queue so cross-queue writes detect WAR hazards before
    /// overwriting live reader data (F-02).
    pub(crate) fn register_in_flight_reader(addr: u64, len: u64, submission_id: u64) {
        if !super::on() || len == 0 || submission_id == 0 {
            return;
        }
        coherence().register_in_flight_reader(current_submit_queue(), submission_id, addr, len);
    }

    /// Returns `true` if refreshing `default` over `[address, address + len)` on
    /// the current submission queue overlaps an active in-flight GPU write on a
    /// distinct backing, an unsynchronized cross-queue producer, or multiple
    /// overlapping writers — requiring an explicit settle before refresh (F-01, F-02).
    pub(crate) fn submission_read_requires_sync(
        address: u64,
        len: u64,
        default: &Arc<Shadow>,
    ) -> bool {
        if !super::on() || len == 0 {
            return false;
        }
        let default_id = BackingId(default.id());
        let queue = current_submit_queue();
        match coherence().resolve_draw_input_on_queue(address, len, default_id, queue) {
            InputResolution::UseDefault => false,
            InputResolution::AliasToWriter(_) | InputResolution::RequiresSync { .. } => true,
        }
    }

    /// Returns `true` if a GPU write to `[address, address + len)` on the current
    /// submission queue overlaps an unsynchronized in-flight reader on another
    /// queue (cross-queue WAR hazard, F-02).
    pub(crate) fn submission_write_has_reader_hazard(address: u64, len: u64) -> bool {
        if !super::on() || len == 0 {
            return false;
        }
        let queue = current_submit_queue();
        !coherence()
            .overlapping_in_flight_readers(address, len, Some(queue))
            .is_empty()
    }

    /// Records a CPU overwrite (`Step::Copy` or write-watch detected CPU store
    /// in `Shadow::copy_stale`), superseding older GPU write intervals over
    /// `[dst, dst + len)` (F-02).
    pub(crate) fn record_cpu_copy(dst: u64, len: u64) {
        if !super::on() || len == 0 {
            return;
        }
        coherence().record_cpu_overwrite(dst, len);
    }

    /// Propagates guest virtual-memory remaps/unmaps to `CoherenceTracker`
    /// and invalidates cached freshness on any overlapping tracked shadows.
    pub(crate) fn on_guest_remap(start: u64, len: u64) {
        if !super::on() || len == 0 {
            return;
        }
        coherence().invalidate_remap(start, len);
        notify_overlapping_shadows_stale(None, start as usize, start.saturating_add(len) as usize);
    }

    /// Notes a same-list multi-write draw-input alias hit.
    pub(crate) fn note_draw_input_alias() {
        COUNTS[1].fetch_add(1, Ordering::Relaxed);
    }

    /// Notes a stall-free concurrent replay avoided in `replay::prepare`.
    pub(crate) fn note_concurrent_replay() {
        COUNTS[5].fetch_add(1, Ordering::Relaxed);
    }

    /// Notes an explicit `RequiresSync` GPU subrange merge or submission
    /// coherence settle (F-01).
    pub(crate) fn note_sync_merge() {
        COUNTS[13].fetch_add(1, Ordering::Relaxed);
    }

    /// Notes that a guest read encountered a transient unmapped/remapping page
    /// and substituted zeros; the caller must NOT stamp that page fresh.
    pub(crate) fn note_transient_zero() {
        COUNTS[2].fetch_add(1, Ordering::Relaxed);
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
    /// (`HostList`, `RootSlots`, `RecordingDescriptors`) via adaptive eviction,
    /// releasing `root_windows` strong window holds (`root_bytes` bytes).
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

    /// Retires completed GPU fences unconditionally in the global
    /// `CoherenceTracker`, updates per-queue completion watermarks, prunes
    /// landed fence signal edges, and sweeps dead weak shadows (F-02, F-07).
    pub(crate) fn on_fence_landed(finished_fence: u64) {
        if !super::on() {
            return;
        }
        let coh = coherence();
        let _ = coh.retire_through(finished_fence);
        coh.retire_queue_through(QueueId::DIRECT, finished_fence);
        coh.retire_queue_through(QueueId::COMPUTE, finished_fence);
        coh.retire_queue_through(QueueId::COPY, finished_fence);
        if let Some(map) = FENCE_SIGNALS.get() {
            let mut map = map.write().unwrap_or_else(|e| e.into_inner());
            map.retain(|_, entries| {
                entries.retain(|&(_, _, host_sub)| host_sub > finished_fence);
                !entries.is_empty()
            });
        }
        if finished_fence.is_multiple_of(64) {
            let mut dead = Vec::new();
            shadows_map()
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|&id, w| {
                    if w.strong_count() > 0 {
                        true
                    } else {
                        dead.push(id);
                        false
                    }
                });
            if !dead.is_empty() {
                let mut idx = span_index().write().unwrap_or_else(|e| e.into_inner());
                for id in dead {
                    idx.remove(id);
                    let _ = coh.invalidate_backing(id);
                }
            }
        }
    }

    /// Snapshot of current counters (for unit tests and diagnostics).
    #[cfg(test)]
    pub(crate) fn counts_snapshot() -> [u64; 14] {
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
        let (loose_count, named_count, loose_bytes) = {
            let idx = span_index().read().unwrap_or_else(|e| e.into_inner());
            (idx.loose_count(), idx.named_count(), idx.loose_bytes())
        };
        tracing::info!(
            "prebuild v2 per frame (VICTORY_PREBUILD_V2=1): {:.1} canonical loose lookups, {:.1} multi-write aliases, \
             {:.1} sync merges/settles, {:.2} transient-zero pages kept stale, {:.1} reservation-safe watch merges, \
             {:.1} stall-free concurrent replays; retention: {:.1} compact retained, {:.1} idle evicted \
             ({:.1} root windows / {:.1} MiB released), {:.1} rematerialized, {:.2} pinned(ext) / {:.2} pinned(released); \
             tracked: {} loose ({} MiB) + {} named backings",
            c[0],
            c[1],
            c[13],
            c[2],
            c[4],
            c[5],
            c[6],
            c[9],
            c[10],
            c[11] / (1024.0 * 1024.0),
            c[12],
            c[7],
            c[8],
            loose_count,
            loose_bytes >> 20,
            named_count,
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
