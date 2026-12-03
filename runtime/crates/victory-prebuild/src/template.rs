//! Persistent, immutable compiled command templates decoupled from
//! submission-specific dynamic state.
//!
//! In VictoryX's legacy architecture (`list.rs`, `host.rs`, `draw.rs`), a closed
//! command list holds strong `Arc<Shadow>` references inside `Deferred::copies`
//! and `RecordingMemory::_state.root_srv_slots` until `Reset()` or `Release()`,
//! preventing idle window reclamation and forcing `Host::submit` to re-walk
//! ~28,000 raw `Step`s per frame across ~200 lists.
//!
//! [`CompiledCommandTemplate`] separates immutable translated command metadata
//! from ephemeral execution state:
//!
//! 1. **Close-time compilation (off the submitting thread):** Raw read/write/copy
//!    records are folded into sorted, deduplicated [`CanonicalPageRange`] phases
//!    and a single pre-merged `all_read_pages` summary.
//! 2. **Zero idle backing retention:** Dynamic geometry, root-view, and indirect
//!    bindings are stored as logical guest ranges paired with non-owning
//!    [`BackingHint`]s — **never** strong `Arc` pins on transient windows.
//! 3. **Concurrent replay support:** Templates carry no mutable per-submission
//!    prelude, scratch, budget, or fence fields. Each execution allocates an
//!    independent [`crate::planner::ExecutionInstance`] from a pool.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::coherence::WriteKind;
use crate::page_store::{
    BackingHint, BackingId, FULL_SUBPAGE_MASK, PAGE_SIZE, subpage_mask_for_range,
};

/// Unique monotonic identifier for a compiled command template.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TemplateId(pub u64);

static NEXT_TEMPLATE_ID: AtomicU64 = AtomicU64::new(1);

/// Classification of a dynamic guest-memory binding inside a command list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AccessKind {
    VertexBuffer,
    IndexBuffer,
    IndirectArgs,
    IndirectCount,
    RootCbv,
    RootSrv,
    RootUav,
    DescriptorTableBuffer,
    CpuCopySrc,
    CpuCopyDst,
    GpuCopyDst,
    ComputeUavWrite,
}

impl AccessKind {
    /// Returns true if this binding is a draw/dispatch input sensitive to
    /// geometry corruption or GPU producer aliasing.
    #[inline]
    pub const fn is_draw_input(self) -> bool {
        matches!(
            self,
            Self::VertexBuffer | Self::IndexBuffer | Self::IndirectArgs | Self::IndirectCount
        )
    }
}

/// A patchable dynamic binding recorded in a [`CompiledCommandTemplate`].
///
/// Stores the logical guest address range and an optional non-owning
/// [`BackingHint`] captured during recording. If the hinted backing is evicted
/// while the list sits idle, remapped, or superseded by a newer GPU writer,
/// submission planning surgically rebinds this slot without stale reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DynamicBinding {
    pub slot_index: u32,
    pub guest_addr: u64,
    pub len: u64,
    pub unsized_root: bool,
    pub kind: AccessKind,
    pub hint: Option<BackingHint>,
}

/// A canonical 64 KiB page range `[first_page, end_page)` with exact subpage
/// bitmasks for the first and last pages (interior pages always use [`FULL_SUBPAGE_MASK`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CanonicalPageRange {
    pub first_page: u64,
    pub end_page: u64,
    pub first_mask: u16,
    pub last_mask: u16,
}

impl CanonicalPageRange {
    /// Constructs a canonical page range covering guest byte range `[from, to)`.
    pub fn from_guest_bytes(from: u64, to: u64) -> Option<Self> {
        if from >= to {
            return None;
        }
        let first_page = from / PAGE_SIZE;
        let last_page = (to - 1) / PAGE_SIZE;
        let first_mask = subpage_mask_for_range(first_page, from, to);
        let last_mask = if first_page == last_page {
            first_mask
        } else {
            subpage_mask_for_range(last_page, from, to)
        };
        Some(Self {
            first_page,
            end_page: last_page + 1,
            first_mask,
            last_mask,
        })
    }

    /// Returns the 4 KiB subpage mask required for `page_idx` within this range.
    #[inline]
    pub fn mask_for_page(&self, page_idx: u64) -> u16 {
        debug_assert!(page_idx >= self.first_page && page_idx < self.end_page);
        if page_idx == self.first_page {
            self.first_mask
        } else if page_idx + 1 == self.end_page {
            self.last_mask
        } else {
            FULL_SUBPAGE_MASK
        }
    }

    /// Number of 64 KiB pages covered by this range.
    #[inline]
    pub const fn page_count(&self) -> u64 {
        self.end_page.saturating_sub(self.first_page)
    }
}

/// Coalesces an arbitrary slice of [`CanonicalPageRange`]s into a sorted,
/// non-overlapping, minimal list preserving exact first/last subpage masks.
pub fn coalesce_page_ranges(mut input: Vec<CanonicalPageRange>) -> Vec<CanonicalPageRange> {
    if input.is_empty() {
        return input;
    }
    input.sort_unstable_by_key(|r| (r.first_page, r.end_page));
    let mut out: Vec<CanonicalPageRange> = Vec::with_capacity(input.len());
    for range in input {
        if range.first_page >= range.end_page {
            continue;
        }
        let Some(last) = out.last_mut() else {
            out.push(range);
            continue;
        };
        // Merge overlapping or directly adjacent page ranges.
        if range.first_page <= last.end_page {
            if range.first_page < last.end_page {
                // Overlapping boundary: union subpage masks where single/edge pages meet.
                if last.first_page == range.first_page {
                    last.first_mask |= range.first_mask;
                }
                if range.end_page == last.end_page {
                    if last.first_page + 1 == last.end_page {
                        last.first_mask |= range.last_mask;
                        last.last_mask = last.first_mask;
                    } else {
                        last.last_mask |= range.last_mask;
                    }
                } else if range.end_page > last.end_page {
                    if last.first_page + 1 == last.end_page && range.first_page == last.first_page {
                        // Single page expanding right: first_mask already unioned; interior becomes full.
                        last.first_mask |= range.first_mask;
                    }
                    last.end_page = range.end_page;
                    last.last_mask = range.last_mask;
                }
            } else {
                // Directly adjacent (`range.first_page == last.end_page`):
                // Only merge if the touching boundary pages are full pages, so
                // we never lose partial subpage masks at interior boundaries.
                if last.last_mask == FULL_SUBPAGE_MASK && range.first_mask == FULL_SUBPAGE_MASK {
                    last.end_page = range.end_page;
                    last.last_mask = range.last_mask;
                } else {
                    out.push(range);
                }
            }
        } else {
            out.push(range);
        }
    }
    out
}

/// Recorded GPU write declaration inside a [`PrepPhase`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GpuWriteDecl {
    pub guest_start: u64,
    pub len: u64,
    pub kind: WriteKind,
    pub writer_backing_hint: Option<BackingId>,
}

/// Recorded CPU buffer copy (`Step::Copy`) inside a [`PrepPhase`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuCopyOp {
    pub dst: u64,
    pub src: u64,
    pub len: u64,
}

/// Recorded scratch/upload fill (`Step::Fill`) inside a [`PrepPhase`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FillOp {
    pub src: u64,
    pub len: u64,
}

/// One hazard-ordered preparation phase inside a closed command list.
#[derive(Clone, Debug, Default)]
pub struct PrepPhase {
    /// Sorted, deduplicated canonical pages read in this phase before its barrier.
    pub reads: Box<[CanonicalPageRange]>,
    /// GPU writes declared at the end of this phase.
    pub gpu_writes: Box<[GpuWriteDecl]>,
    /// CPU copies that write guest memory (forming a phase boundary).
    pub cpu_copies: Box<[CpuCopyOp]>,
    /// Upload/constant scratch fills reading guest memory.
    pub fills: Box<[FillOp]>,
    /// Whether an opaque host callback mutating arbitrary guest memory runs here.
    pub has_opaque_run: bool,
}

/// Whether a closed template can safely execute concurrently in multiple
/// in-flight submissions using independent per-execution ephemeral contexts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayCapability {
    /// Immutable commands with per-execution ephemeral prelude/scratch/budget.
    /// Multiple executions may fly concurrently with zero pipeline stalls.
    ConcurrentSafe,
    /// Template writes to a fixed shared readback target or opaque stateful
    /// callback that cannot overlap with an earlier execution of itself.
    SerializedSharedTarget,
}

/// Persistent, immutable compiled command template created at `Close()`.
///
/// Holds **zero** strong `Arc<CanonicalSegment>` or `Arc<Shadow>` allocations.
pub struct CompiledCommandTemplate {
    pub id: TemplateId,
    pub phases: Box<[PrepPhase]>,
    /// Pre-sorted, deduplicated union of all canonical pages read before the
    /// first guest-memory write across the entire template (fast path for
    /// single-pass submission merge and write-watch coalescing).
    pub all_read_pages: Box<[CanonicalPageRange]>,
    /// Patchable dynamic bindings (vertex/index/indirect/root views) with weak hints.
    pub dynamic_bindings: Box<[DynamicBinding]>,
    /// Whether any phase writes guest memory (CPU copy, GPU write, or opaque run).
    pub writes_guest_memory: bool,
    /// Whether this template needs an ephemeral indirect budget slot per execution.
    pub uses_indirect_budget: bool,
    /// Whether this template performs fixed-target readbacks requiring serialization.
    pub replay_capability: ReplayCapability,
    /// Diagnostic: how many raw deferred steps were folded at `Close()`.
    pub raw_step_count: usize,
    /// Diagnostic: total unique 64 KiB pages touched by this template.
    pub unique_page_count: u64,
}

impl CompiledCommandTemplate {
    /// Approximate heap metadata bytes retained while this template sits idle
    /// (excluding zero pinned GPU backing windows!).
    pub fn idle_metadata_bytes(&self) -> usize {
        let phases_bytes: usize = self
            .phases
            .iter()
            .map(|p| {
                std::mem::size_of::<PrepPhase>()
                    + p.reads.len() * std::mem::size_of::<CanonicalPageRange>()
                    + p.gpu_writes.len() * std::mem::size_of::<GpuWriteDecl>()
                    + p.cpu_copies.len() * std::mem::size_of::<CpuCopyOp>()
                    + p.fills.len() * std::mem::size_of::<FillOp>()
            })
            .sum();
        std::mem::size_of::<Self>()
            + phases_bytes
            + self.all_read_pages.len() * std::mem::size_of::<CanonicalPageRange>()
            + self.dynamic_bindings.len() * std::mem::size_of::<DynamicBinding>()
    }
}

/// Close-time builder invoked on the recording/translator thread (off the
/// submitting thread) to compile a command list into an immutable
/// [`CompiledCommandTemplate`].
#[derive(Default)]
pub struct TemplateBuilder {
    phases: Vec<PrepPhaseBuilder>,
    current: PrepPhaseBuilder,
    bindings: Vec<DynamicBinding>,
    writes_guest_memory: bool,
    uses_indirect_budget: bool,
    has_fixed_readback: bool,
    raw_step_count: usize,
}

#[derive(Default)]
struct PrepPhaseBuilder {
    reads: Vec<CanonicalPageRange>,
    gpu_writes: Vec<GpuWriteDecl>,
    cpu_copies: Vec<CpuCopyOp>,
    fills: Vec<FillOp>,
    has_opaque_run: bool,
}

impl PrepPhaseBuilder {
    fn is_empty(&self) -> bool {
        self.reads.is_empty()
            && self.gpu_writes.is_empty()
            && self.cpu_copies.is_empty()
            && self.fills.is_empty()
            && !self.has_opaque_run
    }

    fn finish(self) -> PrepPhase {
        PrepPhase {
            reads: coalesce_page_ranges(self.reads).into_boxed_slice(),
            gpu_writes: self.gpu_writes.into_boxed_slice(),
            cpu_copies: self.cpu_copies.into_boxed_slice(),
            fills: self.fills.into_boxed_slice(),
            has_opaque_run: self.has_opaque_run,
        }
    }
}

impl TemplateBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a guest-memory read `[guest_addr, guest_addr + len)`.
    pub fn record_read(&mut self, guest_addr: u64, len: u64) {
        self.raw_step_count += 1;
        if let Some(end) = guest_addr.checked_add(len)
            && let Some(range) = CanonicalPageRange::from_guest_bytes(guest_addr, end)
        {
            self.current.reads.push(range);
        }
    }

    /// Records a dynamic draw/root/indirect binding with an optional non-owning hint.
    pub fn record_binding(
        &mut self,
        guest_addr: u64,
        len: u64,
        unsized_root: bool,
        kind: AccessKind,
        hint: Option<BackingHint>,
    ) -> u32 {
        let slot_index = self.bindings.len() as u32;
        self.bindings.push(DynamicBinding {
            slot_index,
            guest_addr,
            len,
            unsized_root,
            kind,
            hint,
        });
        if len > 0 {
            self.record_read(guest_addr, len);
        }
        slot_index
    }

    /// Records a GPU write (`CopyBufferRegion` or compute/graphics UAV write).
    pub fn record_gpu_write(
        &mut self,
        guest_start: u64,
        len: u64,
        kind: WriteKind,
        writer_backing_hint: Option<BackingId>,
    ) {
        self.raw_step_count += 1;
        self.writes_guest_memory = true;
        self.current.gpu_writes.push(GpuWriteDecl {
            guest_start,
            len,
            kind,
            writer_backing_hint,
        });
        // Split phase so reads after a GPU write remain ordered after it.
        self.flush_phase();
    }

    /// Records a CPU copy writing guest memory (`Step::Copy`).
    pub fn record_cpu_copy(&mut self, dst: u64, src: u64, len: u64) {
        self.raw_step_count += 1;
        self.writes_guest_memory = true;
        // Coalesce contiguous CPU copies just like legacy `join_copies`.
        if let Some(last) = self.current.cpu_copies.last_mut()
            && last.dst.saturating_add(last.len) == dst
            && last.src.saturating_add(last.len) == src
        {
            last.len = last.len.saturating_add(len);
            return;
        }
        self.current.cpu_copies.push(CpuCopyOp { dst, src, len });
        self.flush_phase();
    }

    /// Records an upload/constant scratch fill (`Step::Fill`).
    pub fn record_fill(&mut self, src: u64, len: u64) {
        self.raw_step_count += 1;
        self.current.fills.push(FillOp { src, len });
    }

    /// Marks that this recording contains an opaque callback mutating guest memory.
    pub fn record_opaque_run(&mut self) {
        self.raw_step_count += 1;
        self.writes_guest_memory = true;
        self.has_fixed_readback = true;
        self.current.has_opaque_run = true;
        self.flush_phase();
    }

    /// Marks that this recording uses an indirect execution budget word.
    pub fn mark_uses_indirect_budget(&mut self) {
        self.uses_indirect_budget = true;
    }

    /// Marks that this recording writes to a fixed readback destination requiring
    /// serialized replay across overlapping executions of the exact same list.
    pub fn mark_fixed_readback(&mut self) {
        self.has_fixed_readback = true;
    }

    fn flush_phase(&mut self) {
        if !self.current.is_empty() {
            let done = std::mem::take(&mut self.current);
            self.phases.push(done);
        }
    }

    /// Compiles and freezes all recorded steps into an immutable [`CompiledCommandTemplate`].
    pub fn finish(mut self) -> Arc<CompiledCommandTemplate> {
        self.flush_phase();
        let phases: Vec<PrepPhase> = self
            .phases
            .into_iter()
            .map(PrepPhaseBuilder::finish)
            .collect();
        let mut all_reads = Vec::new();
        for phase in &phases {
            all_reads.extend_from_slice(&phase.reads);
        }
        let all_read_pages = coalesce_page_ranges(all_reads);
        let unique_page_count: u64 = all_read_pages
            .iter()
            .map(CanonicalPageRange::page_count)
            .sum();
        let has_mutable_ops = phases.iter().any(|p| {
            !p.gpu_writes.is_empty()
                || !p.cpu_copies.is_empty()
                || !p.fills.is_empty()
                || p.has_opaque_run
        });
        let replay_capability = if self.has_fixed_readback
            || self.writes_guest_memory
            || self.uses_indirect_budget
            || has_mutable_ops
        {
            ReplayCapability::SerializedSharedTarget
        } else {
            ReplayCapability::ConcurrentSafe
        };
        Arc::new(CompiledCommandTemplate {
            id: TemplateId(NEXT_TEMPLATE_ID.fetch_add(1, Ordering::Relaxed)),
            phases: phases.into_boxed_slice(),
            all_read_pages: all_read_pages.into_boxed_slice(),
            dynamic_bindings: self.bindings.into_boxed_slice(),
            writes_guest_memory: self.writes_guest_memory,
            uses_indirect_budget: self.uses_indirect_budget,
            replay_capability,
            raw_step_count: self.raw_step_count,
            unique_page_count,
        })
    }
}
