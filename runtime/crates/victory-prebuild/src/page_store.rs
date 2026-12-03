//! Canonical non-overlapping page-store backing and fence-scoped ownership leases.
//!
//! In VictoryX's legacy shadow window design (`victory-gpu/src/shadow.rs`),
//! loose guest-memory windows are keyed by `(start, len)`. Overlapping sized
//! windows, lengthless root-view tails (`TAIL_STEP`), and named buffers create
//! multiple independent committed allocations covering the same 64 KiB guest
//! pages, each with its own `Copied` dirty-page table. Gameplay diagnostics
//! measured ~42% duplicated stale-page copies (468 of 1,105 pages/frame) and
//! ~1,358 MiB of duplicated window memory out of ~3,431 MiB.
//!
//! [`PageStore`] replaces arbitrary overlapping `(start, len)` loose windows
//! with canonical 4 MiB aligned segments ([`SegmentKey`]) and 64 KiB canonical
//! page entries ([`CanonicalPageState`]) with 4 KiB subpage (`u16`) validity
//! tracking:
//!
//! * Every guest 64 KiB page inside loose memory belongs to **at most one**
//!   canonical segment at any point in time (zero overlapping allocations).
//! * Stale pages are copied from guest memory **at most once** per submission
//!   regardless of how many command lists or views overlap those bytes.
//! * Transient remap/unmap failures are recorded as [`PageValidity::TransientZero`]
//!   and **never** stamped fresh with `watch_gen = now`, preventing permanently
//!   cached zeros in geometry buffers.
//! * Idle closed command templates hold **no strong references** to segments.
//!   Only in-flight submissions hold [`ExecutionLease`] handles, so unleased
//!   segments can be reclaimed immediately once their GPU fence retires.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

pub use crate::backing::{
    BackingId, FULL_SUBPAGE_MASK, PAGE_SIZE, SEGMENT_BYTES, SEGMENT_PAGES, SUBPAGE_SIZE,
    canonical_loose_span,
};

/// Canonical 4 MiB aligned cell index (`guest_addr / SEGMENT_BYTES`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SegmentKey(pub u64);

impl SegmentKey {
    /// Returns the canonical 4 MiB segment key containing `guest_addr`.
    #[inline]
    pub const fn of_addr(guest_addr: u64) -> Self {
        Self(guest_addr / SEGMENT_BYTES)
    }

    /// Returns the 4 MiB-aligned guest base address of this segment.
    #[inline]
    pub const fn base_addr(self) -> u64 {
        self.0.saturating_mul(SEGMENT_BYTES)
    }
}

/// Computes the 16-bit 4 KiB subpage mask covered by `[from, to)` inside 64 KiB `page_idx`.
#[inline]
pub fn subpage_mask_for_range(page_idx: u64, from: u64, to: u64) -> u16 {
    let page_start = page_idx.saturating_mul(PAGE_SIZE);
    let page_end = page_start.saturating_add(PAGE_SIZE);
    let lo = from.max(page_start);
    let hi = to.min(page_end);
    if lo >= hi {
        return 0;
    }
    let first_sub = ((lo - page_start) / SUBPAGE_SIZE) as u32;
    let last_sub = ((hi - page_start - 1) / SUBPAGE_SIZE) as u32;
    let count = (last_sub - first_sub + 1).min(16);
    if count >= 16 {
        FULL_SUBPAGE_MASK
    } else {
        (((1u32 << count) - 1) << first_sub) as u16
    }
}

/// Lightweight, non-owning hint cached inside an immutable command template.
///
/// Holding a [`BackingHint`] does **not** keep any backing allocation alive.
/// At submission time, the planner validates `(backing_id, backing_gen, mapping_gen)`
/// against the live [`PageStore`] and [`crate::coherence::CoherenceTracker`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackingHint {
    pub backing_id: BackingId,
    pub backing_gen: u64,
    pub mapping_gen: u64,
    pub host_gpu_va: u64,
    pub byte_offset: u64,
}

/// Validity state of a canonical 64 KiB guest page inside a segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageValidity {
    /// Page has never been copied into this backing.
    Empty,
    /// Page bytes are valid for the subpages in `subpage_mask` as of `watch_gen`.
    Valid {
        /// Write-watch asking generation incorporated into this copy.
        watch_gen: u64,
        /// Which 4 KiB subpages inside the 64 KiB page were populated.
        subpage_mask: u16,
        /// Monotonic content version incremented on each refresh or GPU write.
        content_version: u64,
    },
    /// A guest memory read failed (e.g. concurrent remap or unmapped hole) and
    /// had to substitute zeros for the current draw only.
    ///
    /// **Invariant**: A `TransientZero` page is NEVER treated as fresh on
    /// subsequent submissions; the next refresh always re-reads guest memory
    /// once the mapping stabilizes.
    TransientZero {
        /// Mapping generation observed when the partial/failed read occurred.
        observed_mapping_gen: u64,
    },
}

/// Metadata tracking an authoritative GPU write into a canonical page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GpuPageOwner {
    pub writer_backing: BackingId,
    pub submission_id: u64,
    pub fence: u64,
    pub version: u64,
}

/// Canonical per-64 KiB-page state inside a [`CanonicalSegment`].
#[derive(Clone, Copy, Debug)]
pub struct CanonicalPageState {
    pub mapping_gen: u64,
    pub validity: PageValidity,
    pub last_write_gen: u64,
    pub gpu_owner: Option<GpuPageOwner>,
    pub content_version: u64,
}

impl Default for CanonicalPageState {
    fn default() -> Self {
        Self {
            mapping_gen: 1,
            validity: PageValidity::Empty,
            last_write_gen: 0,
            gpu_owner: None,
            content_version: 0,
        }
    }
}

/// Whether a canonical segment backs loose guest memory or a named buffer object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SegmentKind {
    /// Canonical 4 MiB aligned loose segment.
    CanonicalLoose,
    /// Canonical contiguous multi-4 MiB span for a view crossing a 4 MiB boundary
    /// (vertex/index/indirect/root buffer requiring one contiguous D3D12 GPU VA range).
    CanonicalCrossSpan,
    /// Registered named title buffer covering an explicit guest range.
    NamedBuffer,
}

/// Result of attempting to refresh one canonical page from guest memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageCopyOutcome {
    /// Full requested bytes were read cleanly from guest memory.
    Complete,
    /// One or more pages were unmapped or remapped concurrently; zeros were
    /// substituted for this submission only and must NOT be cached as fresh.
    TransientZero,
}

/// One canonical host backing segment in the [`PageStore`].
pub struct CanonicalSegment {
    pub id: BackingId,
    pub kind: SegmentKind,
    pub base_addr: u64,
    pub len: u64,
    pub backing_gen: u64,
    pub host_gpu_va: u64,
    pages: Mutex<Vec<CanonicalPageState>>,
    /// Optional CPU mirror storage (populated in CPU-backed segments and tests).
    storage: Option<Mutex<Vec<u8>>>,
    /// Active GPU execution leases referencing this segment.
    active_leases: AtomicU32,
    /// Highest submission ID that leased or touched this segment.
    last_used_submission: AtomicU64,
    /// Whether this segment has been evicted from the live index.
    evicted: AtomicU32,
}

impl std::fmt::Debug for CanonicalSegment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CanonicalSegment")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("base_addr", &format_args!("{:#x}", self.base_addr))
            .field("len", &self.len)
            .field("backing_gen", &self.backing_gen)
            .field("active_leases", &self.active_leases())
            .field("evicted", &self.is_evicted())
            .finish()
    }
}

impl CanonicalSegment {
    fn new(
        id: BackingId,
        kind: SegmentKind,
        base_addr: u64,
        len: u64,
        backing_gen: u64,
        host_gpu_va: u64,
        allocate_storage: bool,
    ) -> Self {
        let page_count = (len.div_ceil(PAGE_SIZE) as usize).max(1);
        let storage = allocate_storage.then(|| Mutex::new(vec![0u8; len as usize]));
        Self {
            id,
            kind,
            base_addr,
            len,
            backing_gen,
            host_gpu_va,
            pages: Mutex::new(vec![CanonicalPageState::default(); page_count]),
            storage,
            active_leases: AtomicU32::new(0),
            last_used_submission: AtomicU64::new(0),
            evicted: AtomicU32::new(0),
        }
    }

    /// Number of 64 KiB pages covered by this segment.
    #[inline]
    pub fn page_count(&self) -> usize {
        (self.len.div_ceil(PAGE_SIZE) as usize).max(1)
    }

    /// First global 64 KiB page index covered by this segment.
    #[inline]
    pub fn first_page(&self) -> u64 {
        self.base_addr / PAGE_SIZE
    }

    /// Current number of active in-flight execution leases on this segment.
    #[inline]
    pub fn active_leases(&self) -> u32 {
        self.active_leases.load(Ordering::Acquire)
    }

    /// Whether this segment has been evicted from the live store.
    #[inline]
    pub fn is_evicted(&self) -> bool {
        self.evicted.load(Ordering::Acquire) != 0
    }

    /// Returns a weak [`BackingHint`] for `guest_addr` inside this segment.
    pub fn hint_for(&self, guest_addr: u64) -> Option<BackingHint> {
        if guest_addr < self.base_addr || guest_addr >= self.base_addr.saturating_add(self.len) {
            return None;
        }
        let offset = guest_addr - self.base_addr;
        let local_page = (offset / PAGE_SIZE) as usize;
        let mapping_gen = {
            let pages = self.pages.lock().unwrap_or_else(|e| e.into_inner());
            pages.get(local_page).map_or(1, |p| p.mapping_gen)
        };
        Some(BackingHint {
            backing_id: self.id,
            backing_gen: self.backing_gen,
            mapping_gen,
            host_gpu_va: self.host_gpu_va.saturating_add(offset),
            byte_offset: offset,
        })
    }

    /// Checks whether `local_page` requires a refresh for `needed_mask` given
    /// the latest observed CPU `write_gen` and current `mapping_gen`.
    pub fn page_needs_refresh(
        &self,
        local_page: usize,
        needed_mask: u16,
        write_gen: u64,
        current_mapping_gen: u64,
    ) -> bool {
        let pages = self.pages.lock().unwrap_or_else(|e| e.into_inner());
        let Some(state) = pages.get(local_page) else {
            return true;
        };
        if state.mapping_gen != current_mapping_gen {
            return true;
        }
        match state.validity {
            PageValidity::Empty | PageValidity::TransientZero { .. } => true,
            PageValidity::Valid {
                watch_gen,
                subpage_mask,
                ..
            } => (subpage_mask & needed_mask) != needed_mask || write_gen > watch_gen,
        }
    }

    /// Returns the validity state of `local_page`.
    pub fn page_state(&self, local_page: usize) -> Option<CanonicalPageState> {
        self.pages
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(local_page)
            .copied()
    }

    /// Commits a page refresh outcome into `local_page`.
    ///
    /// If `outcome == PageCopyOutcome::TransientZero`, the page is marked
    /// [`PageValidity::TransientZero`] and NEVER stamped fresh.
    pub fn commit_page_refresh(
        &self,
        local_page: usize,
        copied_mask: u16,
        watch_gen: u64,
        mapping_gen: u64,
        outcome: PageCopyOutcome,
        bytes: Option<&[u8]>,
    ) -> u64 {
        if outcome == PageCopyOutcome::Complete
            && let (Some(storage), Some(src)) = (&self.storage, bytes)
        {
            let offset = local_page * PAGE_SIZE as usize;
            let mut dst = storage.lock().unwrap_or_else(|e| e.into_inner());
            let end = (offset + src.len()).min(dst.len());
            if offset < end {
                dst[offset..end].copy_from_slice(&src[..end - offset]);
            }
        }
        let mut pages = self.pages.lock().unwrap_or_else(|e| e.into_inner());
        let Some(state) = pages.get_mut(local_page) else {
            return 0;
        };
        state.mapping_gen = mapping_gen;
        state.content_version = state.content_version.saturating_add(1);
        match outcome {
            PageCopyOutcome::Complete => {
                let merged_mask = match state.validity {
                    PageValidity::Valid {
                        watch_gen: prev_gen,
                        subpage_mask: prev_mask,
                        ..
                    } if prev_gen >= state.last_write_gen && prev_gen <= watch_gen => {
                        prev_mask | copied_mask
                    }
                    _ => copied_mask,
                };
                state.validity = PageValidity::Valid {
                    watch_gen,
                    subpage_mask: merged_mask,
                    content_version: state.content_version,
                };
            }
            PageCopyOutcome::TransientZero => {
                state.validity = PageValidity::TransientZero {
                    observed_mapping_gen: mapping_gen,
                };
            }
        }
        state.content_version
    }

    /// Reads bytes from the segment's optional CPU mirror storage (used in tests and CPU-side verification).
    pub fn read_storage(&self, offset: usize, len: usize) -> Option<Vec<u8>> {
        let storage = self.storage.as_ref()?;
        let guard = storage.lock().unwrap_or_else(|e| e.into_inner());
        let end = offset.checked_add(len)?;
        if end > guard.len() {
            return None;
        }
        Some(guard[offset..end].to_vec())
    }

    /// Writes bytes directly into the segment's optional CPU mirror storage (e.g. simulating GPU writes).
    pub fn write_storage(&self, offset: usize, data: &[u8]) -> bool {
        let Some(storage) = self.storage.as_ref() else {
            return false;
        };
        let mut guard = storage.lock().unwrap_or_else(|e| e.into_inner());
        let Some(end) = offset.checked_add(data.len()) else {
            return false;
        };
        if end > guard.len() {
            return false;
        }
        guard[offset..end].copy_from_slice(data);
        true
    }

    /// Records a guest remap over `[start, end)` affecting this segment.
    fn invalidate_remap(&self, start: u64, end: u64, new_mapping_gen: u64) {
        let seg_end = self.base_addr.saturating_add(self.len);
        let lo = start.max(self.base_addr);
        let hi = end.min(seg_end);
        if lo >= hi {
            return;
        }
        let first = ((lo - self.base_addr) / PAGE_SIZE) as usize;
        let last = ((hi - self.base_addr - 1) / PAGE_SIZE) as usize;
        let mut pages = self.pages.lock().unwrap_or_else(|e| e.into_inner());
        for state in pages.iter_mut().take(last + 1).skip(first) {
            state.mapping_gen = new_mapping_gen;
            state.validity = PageValidity::Empty;
            state.gpu_owner = None;
            state.content_version = state.content_version.saturating_add(1);
        }
    }

    /// Marks GPU ownership on `[start, end)` inside this segment.
    pub fn mark_gpu_written(
        &self,
        start: u64,
        end: u64,
        writer_backing: BackingId,
        submission_id: u64,
        fence: u64,
    ) {
        let seg_end = self.base_addr.saturating_add(self.len);
        let lo = start.max(self.base_addr);
        let hi = end.min(seg_end);
        if lo >= hi {
            return;
        }
        let first = ((lo - self.base_addr) / PAGE_SIZE) as usize;
        let last = ((hi - self.base_addr - 1) / PAGE_SIZE) as usize;
        let mut pages = self.pages.lock().unwrap_or_else(|e| e.into_inner());
        for state in pages.iter_mut().take(last + 1).skip(first) {
            state.content_version = state.content_version.saturating_add(1);
            state.gpu_owner = Some(GpuPageOwner {
                writer_backing,
                submission_id,
                fence,
                version: state.content_version,
            });
        }
    }
}

/// Fence-scoped strong ownership lease over a [`CanonicalSegment`].
///
/// An [`ExecutionLease`] is held **only** while a submission is prepared or in
/// flight on the GPU. Dropping the lease immediately decrements the segment's
/// `active_leases` count, enabling zero-retention eviction once idle.
pub struct ExecutionLease {
    segment: Arc<CanonicalSegment>,
}

impl ExecutionLease {
    fn acquire(segment: Arc<CanonicalSegment>, submission_id: u64) -> Self {
        segment.active_leases.fetch_add(1, Ordering::AcqRel);
        segment
            .last_used_submission
            .fetch_max(submission_id, Ordering::Relaxed);
        Self { segment }
    }

    /// Returns the leased canonical segment.
    #[inline]
    pub fn segment(&self) -> &Arc<CanonicalSegment> {
        &self.segment
    }
}

impl Drop for ExecutionLease {
    fn drop(&mut self) {
        self.segment.active_leases.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Configuration for [`PageStore`].
#[derive(Clone, Copy, Debug)]
pub struct PageStoreConfig {
    /// Whether to allocate in-memory byte mirrors inside each segment.
    /// Enabled for unit tests and synthetic verification; disabled when
    /// `victory-gpu` provides host D3D12 buffers directly.
    pub allocate_cpu_storage: bool,
    /// Submissions after last use before an unleased loose segment is eligible for eviction.
    pub idle_submission_threshold: u64,
}

impl Default for PageStoreConfig {
    fn default() -> Self {
        Self {
            allocate_cpu_storage: false,
            idle_submission_threshold: 4,
        }
    }
}

/// Snapshot of [`PageStore`] accounting metrics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PageStoreMetrics {
    pub live_loose_segments: usize,
    pub live_cross_segments: usize,
    pub live_named_buffers: usize,
    pub total_loose_bytes: u64,
    pub guest_union_bytes: u64,
    pub overlap_bytes: u64,
    pub active_leased_segments: usize,
    pub total_evictions: u64,
    pub total_segments_created: u64,
    pub transient_zero_events: u64,
}

/// Canonical non-overlapping page store.
pub struct PageStore {
    config: PageStoreConfig,
    next_backing_id: AtomicU64,
    next_backing_gen: AtomicU64,
    global_mapping_gen: AtomicU64,
    /// Canonical non-overlapping 4 MiB loose segments, keyed by aligned cell index.
    segments: RwLock<BTreeMap<SegmentKey, Arc<CanonicalSegment>>>,
    /// Canonical contiguous multi-4 MiB spans for views crossing a 4 MiB boundary,
    /// keyed by `(aligned_start, aligned_len)` with `aligned_len > SEGMENT_BYTES`.
    cross_segments: RwLock<BTreeMap<(u64, u64), Arc<CanonicalSegment>>>,
    /// Registered named buffers keyed by `(start, len)`.
    named_buffers: RwLock<BTreeMap<(u64, u64), Arc<CanonicalSegment>>>,
    /// Secondary lookup by BackingId for fast hint validation and routing.
    by_id: RwLock<BTreeMap<BackingId, Arc<CanonicalSegment>>>,
    max_cross_span_len: AtomicU64,
    max_named_len: AtomicU64,
    total_evictions: AtomicU64,
    total_created: AtomicU64,
    transient_zeros: AtomicU64,
}

impl PageStore {
    /// Creates a new [`PageStore`] with the given configuration.
    pub fn new(config: PageStoreConfig) -> Self {
        Self {
            config,
            next_backing_id: AtomicU64::new(1),
            next_backing_gen: AtomicU64::new(1),
            global_mapping_gen: AtomicU64::new(1),
            segments: RwLock::new(BTreeMap::new()),
            cross_segments: RwLock::new(BTreeMap::new()),
            named_buffers: RwLock::new(BTreeMap::new()),
            by_id: RwLock::new(BTreeMap::new()),
            max_cross_span_len: AtomicU64::new(0),
            max_named_len: AtomicU64::new(0),
            total_evictions: AtomicU64::new(0),
            total_created: AtomicU64::new(0),
            transient_zeros: AtomicU64::new(0),
        }
    }

    /// Current global guest virtual-memory mapping generation.
    #[inline]
    pub fn mapping_gen(&self) -> u64 {
        self.global_mapping_gen.load(Ordering::Acquire)
    }

    /// Registers a named title buffer `[start, start + len)` with a host GPU VA.
    pub fn register_named_buffer(
        &self,
        start: u64,
        len: u64,
        host_gpu_va: u64,
    ) -> Arc<CanonicalSegment> {
        let aligned_len = len.max(1);
        let key = (start, aligned_len);
        {
            let read = self.named_buffers.read().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = read.get(&key) {
                return Arc::clone(existing);
            }
        }
        let mut write = self
            .named_buffers
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = write.get(&key) {
            return Arc::clone(existing);
        }
        let id = BackingId(self.next_backing_id.fetch_add(1, Ordering::Relaxed));
        let backing_gen = self.next_backing_gen.fetch_add(1, Ordering::Relaxed);
        let seg = Arc::new(CanonicalSegment::new(
            id,
            SegmentKind::NamedBuffer,
            start,
            aligned_len,
            backing_gen,
            host_gpu_va,
            self.config.allocate_cpu_storage,
        ));
        write.insert(key, Arc::clone(&seg));
        self.max_named_len.fetch_max(aligned_len, Ordering::Release);
        drop(write);
        self.by_id
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, Arc::clone(&seg));
        self.total_created.fetch_add(1, Ordering::Relaxed);
        seg
    }

    /// Unregisters a named title buffer (e.g. when released by the title).
    pub fn unregister_named_buffer(&self, start: u64, len: u64) -> Option<Arc<CanonicalSegment>> {
        let removed = self
            .named_buffers
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(start, len.max(1)))?;
        removed.evicted.store(1, Ordering::Release);
        self.by_id
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&removed.id);
        Some(removed)
    }

    /// Looks up or creates the canonical 4 MiB loose segment covering `guest_addr`.
    ///
    /// Guarantees that every single-cell loose request inside `[cell, cell + 4 MiB)` —
    /// regardless of requested length or root-view tail offset — shares the
    /// exact same single [`CanonicalSegment`].
    pub fn get_or_create_loose_segment(
        &self,
        guest_addr: u64,
        gpu_va_for_base: impl FnOnce(u64) -> u64,
    ) -> Arc<CanonicalSegment> {
        let key = SegmentKey::of_addr(guest_addr);
        {
            let read = self.segments.read().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = read.get(&key) {
                return Arc::clone(existing);
            }
        }
        let mut write = self.segments.write().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = write.get(&key) {
            return Arc::clone(existing);
        }
        let base_addr = key.base_addr();
        let id = BackingId(self.next_backing_id.fetch_add(1, Ordering::Relaxed));
        let backing_gen = self.next_backing_gen.fetch_add(1, Ordering::Relaxed);
        let gpu_va = gpu_va_for_base(base_addr);
        let seg = Arc::new(CanonicalSegment::new(
            id,
            SegmentKind::CanonicalLoose,
            base_addr,
            SEGMENT_BYTES,
            backing_gen,
            gpu_va,
            self.config.allocate_cpu_storage,
        ));
        write.insert(key, Arc::clone(&seg));
        drop(write);
        self.by_id
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, Arc::clone(&seg));
        self.total_created.fetch_add(1, Ordering::Relaxed);
        seg
    }

    /// Looks up or creates a canonical loose segment for an arbitrary `[address, address + len)`.
    ///
    /// * If `[address, address + len)` lies inside a single 4 MiB cell, returns
    ///   either an existing live covering cross-span (avoiding redundant backing
    ///   allocation when a cross-cell view already covers this cell) or the
    ///   canonical 4 MiB [`SegmentKind::CanonicalLoose`] segment.
    /// * If `[address, address + len)` crosses a 4 MiB boundary (e.g., a vertex,
    ///   index, indirect, or root buffer spanning two adjacent 4 MiB cells),
    ///   returns a single contiguous [`SegmentKind::CanonicalCrossSpan`] aligned
    ///   to [`canonical_loose_span`] so D3D12 views are never truncated.
    pub fn get_or_create_loose_span(
        &self,
        address: u64,
        len: u64,
        gpu_va_for_base: impl FnOnce(u64) -> u64,
    ) -> Arc<CanonicalSegment> {
        let end = address.saturating_add(len.max(1));
        let (span_start, span_len) = canonical_loose_span(address, end);
        let max_cross = self.max_cross_span_len.load(Ordering::Acquire);
        if span_len <= SEGMENT_BYTES {
            // Fast path: check single-cell canonical segment first.
            let cell = SegmentKey::of_addr(address);
            {
                let read = self.segments.read().unwrap_or_else(|e| e.into_inner());
                if let Some(existing) = read.get(&cell) {
                    return Arc::clone(existing);
                }
            }
            // Reuse an already-live covering cross-span if one exists so we do
            // not allocate a duplicate 4 MiB cell alongside it.
            if max_cross > 0 {
                let low = span_start.saturating_sub(max_cross);
                let cross = self
                    .cross_segments
                    .read()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some((_, seg)) =
                    cross
                        .range((low, 0)..=(span_start, u64::MAX))
                        .rev()
                        .find(|(_, seg)| {
                            !seg.is_evicted()
                                && seg.base_addr <= address
                                && seg.base_addr.saturating_add(seg.len) >= end
                        })
                {
                    return Arc::clone(seg);
                }
            }
            return self.get_or_create_loose_segment(address, gpu_va_for_base);
        }

        // Cross-segment path: check for an existing exact or covering cross-span.
        let key = (span_start, span_len);
        {
            let cross = self
                .cross_segments
                .read()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = cross.get(&key) {
                return Arc::clone(existing);
            }
            if max_cross > 0 {
                let low = span_start.saturating_sub(max_cross);
                if let Some((_, covering)) = cross
                    .range((low, 0)..=(span_start, u64::MAX))
                    .rev()
                    .find(|(_, seg)| {
                        !seg.is_evicted()
                            && seg.base_addr <= address
                            && seg.base_addr.saturating_add(seg.len) >= end
                    })
                {
                    return Arc::clone(covering);
                }
            }
        }
        let mut cross = self
            .cross_segments
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = cross.get(&key) {
            return Arc::clone(existing);
        }
        let id = BackingId(self.next_backing_id.fetch_add(1, Ordering::Relaxed));
        let backing_gen = self.next_backing_gen.fetch_add(1, Ordering::Relaxed);
        let gpu_va = gpu_va_for_base(span_start);
        let seg = Arc::new(CanonicalSegment::new(
            id,
            SegmentKind::CanonicalCrossSpan,
            span_start,
            span_len,
            backing_gen,
            gpu_va,
            self.config.allocate_cpu_storage,
        ));
        cross.insert(key, Arc::clone(&seg));
        self.max_cross_span_len
            .fetch_max(span_len, Ordering::Release);
        drop(cross);
        self.by_id
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, Arc::clone(&seg));
        self.total_created.fetch_add(1, Ordering::Relaxed);
        seg
    }

    /// Resolves `[address, address + len)` to the innermost named buffer if one
    /// covers it, otherwise to the canonical loose segment (or contiguous
    /// cross-segment span if `[address, address + len)` crosses a 4 MiB boundary).
    pub fn resolve_segment(
        &self,
        address: u64,
        len: u64,
        gpu_va_for_base: impl FnOnce(u64) -> u64,
    ) -> Arc<CanonicalSegment> {
        let end = address.saturating_add(len.max(1));
        let max_named = self.max_named_len.load(Ordering::Acquire);
        if max_named > 0 {
            let low = address.saturating_sub(max_named);
            let named = self.named_buffers.read().unwrap_or_else(|e| e.into_inner());
            if let Some((_, seg)) =
                named
                    .range((low, 0)..=(address, u64::MAX))
                    .rev()
                    .find(|(_, seg)| {
                        seg.base_addr <= address && seg.base_addr.saturating_add(seg.len) >= end
                    })
            {
                return Arc::clone(seg);
            }
        }
        self.get_or_create_loose_span(address, len, gpu_va_for_base)
    }

    /// Returns any additional live loose, cross-span, or named segments that
    /// also cover `page_idx` (excluding `primary_id`), so a single guest memory
    /// read or GPU write can fan out to all live backings covering that 64 KiB
    /// page without duplicating guest reads or allowing backing divergence.
    pub fn sibling_segments_for_page(
        &self,
        page_idx: u64,
        primary_id: BackingId,
    ) -> Vec<Arc<CanonicalSegment>> {
        let page_addr = page_idx.saturating_mul(PAGE_SIZE);
        let page_end = page_addr.saturating_add(PAGE_SIZE);
        let mut out = Vec::new();
        {
            let single = self.segments.read().unwrap_or_else(|e| e.into_inner());
            if let Some(seg) = single.get(&SegmentKey::of_addr(page_addr))
                && seg.id != primary_id
                && !seg.is_evicted()
            {
                out.push(Arc::clone(seg));
            }
        }
        let max_cross = self.max_cross_span_len.load(Ordering::Acquire);
        if max_cross > 0 {
            let low = page_addr.saturating_sub(max_cross);
            let cross = self
                .cross_segments
                .read()
                .unwrap_or_else(|e| e.into_inner());
            for (_, seg) in cross.range((low, 0)..=(page_addr, u64::MAX)) {
                if seg.id != primary_id
                    && !seg.is_evicted()
                    && seg.base_addr <= page_addr
                    && seg.base_addr.saturating_add(seg.len) >= page_end
                {
                    out.push(Arc::clone(seg));
                }
            }
        }
        let max_named = self.max_named_len.load(Ordering::Acquire);
        if max_named > 0 {
            let low = page_addr.saturating_sub(max_named);
            let named = self.named_buffers.read().unwrap_or_else(|e| e.into_inner());
            for (_, seg) in named.range((low, 0)..(page_end, 0)) {
                if seg.id != primary_id
                    && !seg.is_evicted()
                    && seg.base_addr < page_end
                    && seg.base_addr.saturating_add(seg.len) > page_addr
                {
                    out.push(Arc::clone(seg));
                }
            }
        }
        out
    }

    /// Looks up a live segment by its unique [`BackingId`].
    pub fn segment_by_id(&self, id: BackingId) -> Option<Arc<CanonicalSegment>> {
        self.by_id
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .cloned()
    }

    /// Acquires a fence-scoped [`ExecutionLease`] on `segment` for `submission_id`.
    pub fn lease_segment(
        &self,
        segment: Arc<CanonicalSegment>,
        submission_id: u64,
    ) -> ExecutionLease {
        ExecutionLease::acquire(segment, submission_id)
    }

    /// Validates whether a template's cached [`BackingHint`] still points to
    /// the live, non-evicted backing with a matching mapping generation and
    /// full coverage of `[guest_addr, guest_addr + len)`.
    pub fn validate_hint_range(
        &self,
        hint: BackingHint,
        guest_addr: u64,
        len: u64,
    ) -> Option<Arc<CanonicalSegment>> {
        let seg = self.segment_by_id(hint.backing_id)?;
        if seg.is_evicted() || seg.backing_gen != hint.backing_gen {
            return None;
        }
        let end = guest_addr.checked_add(len.max(1))?;
        if guest_addr < seg.base_addr || end > seg.base_addr.saturating_add(seg.len) {
            return None;
        }
        let first_local = ((guest_addr - seg.base_addr) / PAGE_SIZE) as usize;
        let last_local = ((end - 1 - seg.base_addr) / PAGE_SIZE) as usize;
        for local_page in first_local..=last_local {
            let state = seg.page_state(local_page)?;
            if state.mapping_gen != hint.mapping_gen {
                return None;
            }
        }
        Some(seg)
    }

    /// Validates whether a template's cached [`BackingHint`] still points to
    /// the live, non-evicted backing with a matching mapping generation.
    pub fn validate_hint(
        &self,
        hint: BackingHint,
        guest_addr: u64,
    ) -> Option<Arc<CanonicalSegment>> {
        self.validate_hint_range(hint, guest_addr, 1)
    }

    /// Notifies the store that guest virtual memory `[start, start + len)` was
    /// unmapped, remapped, or had its backing section changed.
    ///
    /// Bumps the mapping generation and invalidates all affected canonical pages
    /// across single-cell loose segments, cross-segment spans, and named buffers
    /// so stale bytes or stale hints are never reused.
    pub fn on_guest_remap(&self, start: u64, len: u64) -> u64 {
        let new_gen = self.global_mapping_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let end = start.saturating_add(len);
        if start >= end {
            return new_gen;
        }
        let first_key = SegmentKey::of_addr(start);
        let last_key = SegmentKey::of_addr(end - 1);
        let loose_hits: Vec<Arc<CanonicalSegment>> = {
            let read = self.segments.read().unwrap_or_else(|e| e.into_inner());
            read.range(first_key..=last_key)
                .map(|(_, s)| Arc::clone(s))
                .collect()
        };
        for seg in loose_hits {
            seg.invalidate_remap(start, end, new_gen);
        }
        let cross_hits: Vec<Arc<CanonicalSegment>> = {
            let read = self
                .cross_segments
                .read()
                .unwrap_or_else(|e| e.into_inner());
            read.values()
                .filter(|s| s.base_addr < end && s.base_addr.saturating_add(s.len) > start)
                .cloned()
                .collect()
        };
        for seg in cross_hits {
            seg.invalidate_remap(start, end, new_gen);
        }
        let named_hits: Vec<Arc<CanonicalSegment>> = {
            let read = self.named_buffers.read().unwrap_or_else(|e| e.into_inner());
            read.values()
                .filter(|s| s.base_addr < end && s.base_addr.saturating_add(s.len) > start)
                .cloned()
                .collect()
        };
        for seg in named_hits {
            seg.invalidate_remap(start, end, new_gen);
        }
        new_gen
    }

    /// Records that a refresh encountered a transient unmapped/remapping page.
    pub fn note_transient_zero(&self) {
        self.transient_zeros.fetch_add(1, Ordering::Relaxed);
    }

    /// Reclaims all loose and cross-span segments that have **zero active
    /// execution leases** and have been idle for at least
    /// `idle_submission_threshold` submissions relative to `completed_submission`.
    ///
    /// Returns the number of reclaimed segments and bytes freed.
    pub fn reclaim_idle(&self, completed_submission: u64) -> (usize, u64) {
        let threshold = self.config.idle_submission_threshold;
        let mut evicted_segments = Vec::new();
        {
            let mut write = self.segments.write().unwrap_or_else(|e| e.into_inner());
            let candidates: Vec<SegmentKey> = write
                .iter()
                .filter_map(|(&key, seg)| {
                    let leases = seg.active_leases.load(Ordering::Acquire);
                    let last = seg.last_used_submission.load(Ordering::Acquire);
                    (leases == 0 && last.saturating_add(threshold) <= completed_submission)
                        .then_some(key)
                })
                .collect();
            for key in candidates {
                if let Some(seg) = write.get(&key)
                    && seg.active_leases.load(Ordering::Acquire) == 0
                    && let Some(removed) = write.remove(&key)
                {
                    removed.evicted.store(1, Ordering::Release);
                    evicted_segments.push(removed);
                }
            }
        }
        {
            let mut write = self
                .cross_segments
                .write()
                .unwrap_or_else(|e| e.into_inner());
            let candidates: Vec<(u64, u64)> = write
                .iter()
                .filter_map(|(&key, seg)| {
                    let leases = seg.active_leases.load(Ordering::Acquire);
                    let last = seg.last_used_submission.load(Ordering::Acquire);
                    (leases == 0 && last.saturating_add(threshold) <= completed_submission)
                        .then_some(key)
                })
                .collect();
            for key in candidates {
                if let Some(seg) = write.get(&key)
                    && seg.active_leases.load(Ordering::Acquire) == 0
                    && let Some(removed) = write.remove(&key)
                {
                    removed.evicted.store(1, Ordering::Release);
                    evicted_segments.push(removed);
                }
            }
        }
        if evicted_segments.is_empty() {
            return (0, 0);
        }
        let mut by_id = self.by_id.write().unwrap_or_else(|e| e.into_inner());
        let mut bytes = 0u64;
        for seg in &evicted_segments {
            by_id.remove(&seg.id);
            bytes = bytes.saturating_add(seg.len);
        }
        let count = evicted_segments.len();
        self.total_evictions
            .fetch_add(count as u64, Ordering::Relaxed);
        (count, bytes)
    }

    /// Collects synchronized store accounting metrics.
    pub fn metrics(&self) -> PageStoreMetrics {
        let loose = self.segments.read().unwrap_or_else(|e| e.into_inner());
        let cross = self
            .cross_segments
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let named = self.named_buffers.read().unwrap_or_else(|e| e.into_inner());
        let mut total_loose_bytes = 0u64;
        let mut active_leased = 0usize;
        let mut covered_cells = std::collections::BTreeSet::new();
        for seg in loose.values() {
            total_loose_bytes = total_loose_bytes.saturating_add(seg.len);
            covered_cells.insert(SegmentKey::of_addr(seg.base_addr));
            if seg.active_leases() > 0 {
                active_leased += 1;
            }
        }
        for seg in cross.values() {
            total_loose_bytes = total_loose_bytes.saturating_add(seg.len);
            let first = seg.base_addr / SEGMENT_BYTES;
            let count = seg.len.div_ceil(SEGMENT_BYTES);
            for c in first..first + count {
                covered_cells.insert(SegmentKey(c));
            }
            if seg.active_leases() > 0 {
                active_leased += 1;
            }
        }
        for seg in named.values() {
            if seg.active_leases() > 0 {
                active_leased += 1;
            }
        }
        let guest_union_bytes = (covered_cells.len() as u64).saturating_mul(SEGMENT_BYTES);
        let overlap_bytes = total_loose_bytes.saturating_sub(guest_union_bytes);
        PageStoreMetrics {
            live_loose_segments: loose.len(),
            live_cross_segments: cross.len(),
            live_named_buffers: named.len(),
            total_loose_bytes,
            guest_union_bytes,
            overlap_bytes,
            active_leased_segments: active_leased,
            total_evictions: self.total_evictions.load(Ordering::Relaxed),
            total_segments_created: self.total_created.load(Ordering::Relaxed),
            transient_zero_events: self.transient_zeros.load(Ordering::Relaxed),
        }
    }
}
