//! Unified range-level write-hazard and backing coherence tracker.
//!
//! VictoryX's legacy `host/draw_inputs.rs` (`VICTORY_DRAW_INPUT_ALIAS=1`) tracks
//! only a **single** `Option<ExactWrite>` per `HostList` for same-list `place_copy`
//! calls. A second copy in the same list overwrites `latest`, any shader store
//! clears it completely, and cross-list / cross-submission GPU producers (such
//! as compute skinning, culling, or indirect argument generation in List A
//! consumed by draws in List B) are completely invisible.
//!
//! [`CoherenceTracker`] maintains a non-overlapping, interval-partitioned table
//! of authoritative GPU writes across within-list, cross-list, and
//! cross-submission boundaries:
//!
//! * Multiple disjoint GPU copies or compute writes coexist simultaneously.
//! * Overlapping writes cleanly split or supersede older intervals without
//!   corrupting untouched neighboring ranges.
//! * CPU copies (`Step::Copy`) and title writes supersede/split GPU write
//!   intervals over the overwritten subrange.
//! * Guest memory remaps immediately invalidate all cached write ownership
//!   over the remapped range.
//! * Draw-input consumers (`Vertex`, `Index`, `IndirectArgs`, `IndirectCount`)
//!   resolve to either:
//!   - [`InputResolution::UseDefault`] when the canonical backing is authoritative,
//!   - [`InputResolution::AliasToWriter`] when an exact GPU overwrite covers the
//!     entire consumer range in a newer backing, or
//!   - [`InputResolution::RequiresSync`] when a partial GPU write or mixed
//!     producer range overlaps the consumer and requires synchronization/merge.

use std::collections::BTreeMap;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::page_store::BackingId;

/// Classification of the producer that wrote a guest byte interval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteKind {
    /// Exact full-range GPU copy (`CopyBufferRegion` / `place_copy`).
    ExactGpuCopy,
    /// GPU compute or graphics shader UAV write.
    GpuShaderUav,
}

/// An authoritative GPU write interval over `[guest_start, guest_end)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuthoritativeWrite {
    pub guest_start: u64,
    pub guest_end: u64,
    pub backing_id: BackingId,
    /// Guest base address of `backing_id` (so offset = `guest_addr - backing_base`).
    pub backing_base: u64,
    /// Host GPU virtual address of `backing_id` base.
    pub backing_gpu_va: u64,
    /// Monotonic version assigned when this write was recorded.
    pub write_version: u64,
    /// Submission that produced this write (0 if recorded in-list before submit).
    pub submission_id: u64,
    /// GPU fence at which this write lands and is merged back (0 if in-list / pending).
    pub fence: u64,
    /// Kind of GPU producer.
    pub kind: WriteKind,
}

impl AuthoritativeWrite {
    /// Computes the host GPU virtual address for `guest_addr` inside this writer's backing.
    #[inline]
    pub fn gpu_va_for(&self, guest_addr: u64) -> Option<u64> {
        let offset = guest_addr.checked_sub(self.backing_base)?;
        Some(self.backing_gpu_va.saturating_add(offset))
    }

    /// Returns whether this interval completely covers `[addr, addr + len)`.
    #[inline]
    pub fn covers(&self, addr: u64, len: u64) -> bool {
        if len == 0 {
            return false;
        }
        let Some(end) = addr.checked_add(len) else {
            return false;
        };
        self.guest_start <= addr && end <= self.guest_end
    }
}

/// Resolution result for a draw or dispatch input `[guest_addr, guest_addr + len)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputResolution {
    /// No newer external GPU writer covers this range; use the default canonical backing.
    UseDefault,
    /// An exact authoritative GPU writer backing covers the entire requested range.
    AliasToWriter(AuthoritativeWrite),
    /// One or more GPU writes partially overlap this range or span multiple
    /// distinct backings; synchronization/merge is required before reading.
    RequiresSync {
        overlapping: Vec<AuthoritativeWrite>,
    },
}

/// Interval-partitioned coherence table tracking authoritative GPU writes.
///
/// Invariant: entries in `intervals` (keyed by `guest_start`) are strictly
/// non-overlapping and non-empty (`guest_start < guest_end`).
pub struct CoherenceTracker {
    next_version: AtomicU64,
    intervals: RwLock<BTreeMap<u64, AuthoritativeWrite>>,
}

impl Default for CoherenceTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl CoherenceTracker {
    pub fn new() -> Self {
        Self {
            next_version: AtomicU64::new(1),
            intervals: RwLock::new(BTreeMap::new()),
        }
    }

    /// Current monotonic write version counter.
    #[inline]
    pub fn current_version(&self) -> u64 {
        self.next_version.load(Ordering::Acquire)
    }

    /// Records a GPU write over `[start, start + len)` into `backing_id`.
    ///
    /// Any existing intervals overlapping `[start, end)` are cleanly split or
    /// replaced so untouched neighboring bytes retain their prior writer.
    #[allow(clippy::too_many_arguments)]
    pub fn record_gpu_write(
        &self,
        start: u64,
        len: u64,
        backing_id: BackingId,
        backing_base: u64,
        backing_gpu_va: u64,
        submission_id: u64,
        fence: u64,
        kind: WriteKind,
    ) -> u64 {
        if len == 0 {
            return self.current_version();
        }
        let Some(end) = start.checked_add(len) else {
            return self.current_version();
        };
        let version = self.next_version.fetch_add(1, Ordering::AcqRel);
        let mut map = self.intervals.write().unwrap_or_else(|e| e.into_inner());
        Self::carve_out(&mut map, start, end);
        map.insert(
            start,
            AuthoritativeWrite {
                guest_start: start,
                guest_end: end,
                backing_id,
                backing_base,
                backing_gpu_va,
                write_version: version,
                submission_id,
                fence,
                kind,
            },
        );
        version
    }

    /// Records a CPU overwrite (e.g. `Step::Copy` or write-watch dirtying after
    /// GPU completion) over `[start, start + len)`, superseding any older GPU
    /// write intervals in that subrange.
    pub fn record_cpu_overwrite(&self, start: u64, len: u64) -> u64 {
        if len == 0 {
            return self.current_version();
        }
        let end = start.saturating_add(len);
        let version = self.next_version.fetch_add(1, Ordering::AcqRel);
        let mut map = self.intervals.write().unwrap_or_else(|e| e.into_inner());
        Self::carve_out(&mut map, start, end);
        version
    }

    /// Invalidates all write tracking over a remapped or unmapped guest range.
    pub fn invalidate_remap(&self, start: u64, len: u64) {
        if len == 0 {
            return;
        }
        let end = start.saturating_add(len);
        let mut map = self.intervals.write().unwrap_or_else(|e| e.into_inner());
        Self::carve_out(&mut map, start, end);
    }

    /// Retires GPU write intervals whose producing fence has completed and been
    /// landed back into canonical/title memory (`write.fence != 0 && write.fence <= completed_fence`).
    pub fn retire_through(&self, completed_fence: u64) -> usize {
        let mut map = self.intervals.write().unwrap_or_else(|e| e.into_inner());
        let before = map.len();
        map.retain(|_, w| w.fence == 0 || w.fence > completed_fence);
        before - map.len()
    }

    /// Stamps pending in-list writes (`submission_id == 0` or matching `submission_id`)
    /// with the concrete `submission_id` and `fence` at submission time.
    pub fn assign_fence(&self, submission_id: u64, fence: u64) {
        let mut map = self.intervals.write().unwrap_or_else(|e| e.into_inner());
        for w in map.values_mut() {
            if (w.submission_id == 0 || w.submission_id == submission_id) && w.fence == 0 {
                w.submission_id = submission_id;
                w.fence = fence;
            }
        }
    }

    /// Resolves the authoritative backing for draw input `[address, address + len)`.
    pub fn resolve_draw_input(
        &self,
        address: u64,
        len: u64,
        default_backing: BackingId,
    ) -> InputResolution {
        if len == 0 {
            return InputResolution::UseDefault;
        }
        let Some(end) = address.checked_add(len) else {
            return InputResolution::UseDefault;
        };
        let map = self.intervals.read().unwrap_or_else(|e| e.into_inner());
        let overlapping = Self::collect_overlapping(&map, address, end);
        if overlapping.is_empty() {
            return InputResolution::UseDefault;
        }
        if overlapping.len() == 1 {
            let w = overlapping[0];
            if w.backing_id == default_backing {
                return InputResolution::UseDefault;
            }
            // Exact full GPU copy covering the entire consumer range can safely
            // alias directly to the writer's backing without a CPU round-trip.
            if w.kind == WriteKind::ExactGpuCopy && w.covers(address, len) {
                return InputResolution::AliasToWriter(w);
            }
            // A full shader UAV write into another backing also makes that backing
            // authoritative for the full range, provided the consumer range is
            // wholly contained and no other backing wrote part of it.
            if w.kind == WriteKind::GpuShaderUav && w.covers(address, len) {
                return InputResolution::AliasToWriter(w);
            }
        }
        // Multiple disjoint writers or partial overlap with the default backing:
        // caller must synchronize / merge rather than silently reading stale bytes.
        InputResolution::RequiresSync { overlapping }
    }

    /// Returns the number of currently tracked active write intervals.
    pub fn active_interval_count(&self) -> usize {
        self.intervals
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    /// Removes `[start, end)` from `map`, splitting any partially overlapped
    /// intervals into left/right remainders.
    fn carve_out(map: &mut BTreeMap<u64, AuthoritativeWrite>, start: u64, end: u64) {
        if start >= end {
            return;
        }
        let affected_keys: Vec<u64> = {
            let mut keys = Vec::new();
            // Check the interval starting immediately before `start`, if it extends past `start`.
            if let Some((&k, w)) = map.range(..start).next_back()
                && w.guest_end > start
            {
                keys.push(k);
            }
            for (&k, _) in map.range(start..end) {
                keys.push(k);
            }
            keys
        };
        let mut remainders = Vec::new();
        for key in affected_keys {
            if let Some(w) = map.remove(&key) {
                if w.guest_start < start {
                    remainders.push(AuthoritativeWrite {
                        guest_end: start,
                        ..w
                    });
                }
                if w.guest_end > end {
                    remainders.push(AuthoritativeWrite {
                        guest_start: end,
                        ..w
                    });
                }
            }
        }
        for rem in remainders {
            map.insert(rem.guest_start, rem);
        }
    }

    fn collect_overlapping(
        map: &BTreeMap<u64, AuthoritativeWrite>,
        start: u64,
        end: u64,
    ) -> Vec<AuthoritativeWrite> {
        let mut out = Vec::new();
        if let Some((_, w)) = map.range(..start).next_back()
            && w.guest_end > start
        {
            out.push(*w);
        }
        for (_, w) in map.range(start..end) {
            out.push(*w);
        }
        out
    }
}
