//! Why draws, mesh dispatches and dispatches recorded by the title were not
//! run on the host: every one the frame line counts as dropped (`dropped N
//! without a host pipeline`) is counted here by one reason, so that the
//! line after it accounts for all of them. Those that asked for a host
//! pipeline and had none are split further by `crate::prebuilt`'s line
//! (being made, on the bad list, ...).
//!
//! The reason is noted where a draw is found unable to run
//! ([`fail`], inside `State::prepare_for` and `State::bind`) and taken where
//! it is counted ([`count`]), on the same thread.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

/// Why a draw or dispatch was not run on the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dropped {
    /// The title bound no pipeline (a null one).
    NoPipeline,
    /// Its pipeline has no host pipeline (by why in the prebuilt line).
    NoHostPipeline,
    /// A draw with a compute pipeline, or the other way round.
    OtherKind,
    /// A stage of the ray-tracing structure builder, which is off
    /// (`VICTORY_BVH_BUILDER` is not `1`): its stages run all or none.
    BuilderOff,
    /// A stage of the builder, asked for, resting (a program without a host
    /// pipeline, or a stage dropped in this frame or the last).
    BuilderResting,
    /// `VICTORY_SKIP_PIPELINES` (diagnostics).
    Skipped,
    /// A descriptor table found no free slots in the host heap.
    TableFull,
    /// A shader reads title memory by address without a view heap.
    MemoryNoHeap,
    /// A root view (SRV or UAV) could not be bound.
    RootView,
    /// The index buffer has no host copy.
    NoIndexBuffer,
    /// Rectangles that could not be expanded or drawn.
    Rectangles,
    /// `VICTORY_MESH_TEST` left it out.
    MeshTest,
    /// The host list cannot dispatch mesh shaders.
    NoMeshList,
    /// Its pipeline is a stub of a creation method that is not written
    /// (`VICTORY_PIPELINE_METHODS=stub`, `crate::pipeline`): counted by
    /// description there.
    Unwritten,
    /// Dropped where no reason was noted (a gap in this accounting).
    Unknown,
}

impl Dropped {
    pub(crate) const ALL: [Dropped; 15] = [
        Dropped::NoPipeline,
        Dropped::NoHostPipeline,
        Dropped::OtherKind,
        Dropped::BuilderOff,
        Dropped::BuilderResting,
        Dropped::Skipped,
        Dropped::TableFull,
        Dropped::MemoryNoHeap,
        Dropped::RootView,
        Dropped::NoIndexBuffer,
        Dropped::Rectangles,
        Dropped::MeshTest,
        Dropped::NoMeshList,
        Dropped::Unwritten,
        Dropped::Unknown,
    ];

    pub(crate) fn tag(self) -> &'static str {
        match self {
            Dropped::NoPipeline => "no pipeline bound by the title",
            Dropped::NoHostPipeline => "no host pipeline (by why in the line below)",
            Dropped::OtherKind => "a pipeline of the other kind",
            Dropped::BuilderOff => {
                "ray-tracing structure builder off (VICTORY_BVH_BUILDER unset: its stages are dropped, rays miss)"
            }
            Dropped::BuilderResting => "ray-tracing structure builder resting",
            Dropped::Skipped => "VICTORY_SKIP_PIPELINES",
            Dropped::TableFull => "descriptor table without free slots",
            Dropped::MemoryNoHeap => "title memory by address without a view heap",
            Dropped::RootView => "a root view not bound",
            Dropped::NoIndexBuffer => "index buffer without a host copy",
            Dropped::Rectangles => "rectangles not drawn",
            Dropped::MeshTest => "VICTORY_MESH_TEST",
            Dropped::NoMeshList => "no mesh-shader list",
            Dropped::Unwritten => "a pipeline of a creation method that is not written (VICTORY_PIPELINE_METHODS=stub)",
            Dropped::Unknown => "no reason noted",
        }
    }

    fn at(self) -> usize {
        Dropped::ALL.iter().position(|&d| d == self).unwrap_or(Dropped::ALL.len() - 1)
    }
}

static COUNTS: [AtomicU64; 15] = [const { AtomicU64::new(0) }; 15];

thread_local! {
    /// The reason noted by the last [`fail`] on this thread, for [`count`].
    static WHY: Cell<Option<Dropped>> = const { Cell::new(None) };
}

/// Notes why the draw being prepared cannot run; `false`, for the caller to
/// return.
pub(crate) fn fail(why: Dropped) -> bool {
    WHY.set(Some(why));
    false
}

/// Forgets a reason noted before (at the start of a draw's preparation).
pub(crate) fn clear() {
    WHY.set(None);
}

/// The reason noted since [`clear`], taken.
pub(crate) fn noted() -> Dropped {
    WHY.take().unwrap_or(Dropped::Unknown)
}

/// Counts a dropped draw or dispatch for `why`.
pub(crate) fn count(why: Dropped) {
    COUNTS[why.at()].fetch_add(1, Ordering::Relaxed);
}

/// Tests: the drops counted for `why` and not taken yet.
#[cfg(test)]
pub(crate) fn counted(why: Dropped) -> u64 {
    COUNTS[why.at()].load(Ordering::Relaxed)
}

/// The drops since the last call, by [`Dropped::ALL`]'s order.
pub(crate) fn take() -> [u64; 15] {
    COUNTS.each_ref().map(|n| n.swap(0, Ordering::Relaxed))
}

/// The frame line's companion: every dropped draw and dispatch per frame by
/// why, from [`take`] over `frames` frames; `None` when there were none.
pub(crate) fn line(counts: [u64; 15], frames: f64) -> Option<String> {
    let total: u64 = counts.iter().sum();
    if total == 0 {
        return None;
    }
    let frames = frames.max(1.0);
    let mut by: Vec<(Dropped, u64)> = Dropped::ALL.into_iter().zip(counts).filter(|(_, n)| *n > 0).collect();
    by.sort_by_key(|b| std::cmp::Reverse(b.1));
    let by: Vec<String> = by
        .iter()
        .map(|(why, n)| format!("{} {:.1}", why.tag(), *n as f64 / frames))
        .collect();
    // Indirect executions recorded with a stub are counted here and in the
    // frame line's dropped indirect executions, not in its dropped draws.
    let stubs = if counts[Dropped::Unwritten.at()] > 0 {
        "; with stubs, \"in all\" is more than the frame line's dropped draws by the indirect executions recorded with one, which that line counts as dropped indirect executions"
    } else {
        ""
    };
    Some(format!(
        "draws and dispatches dropped per frame, {:.1} in all, by why: {}{stubs}",
        total as f64 / frames,
        by.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_reason_has_a_slot_and_a_tag() {
        for (i, why) in Dropped::ALL.into_iter().enumerate() {
            assert_eq!(why.at(), i);
            assert!(!why.tag().is_empty());
        }
    }

    #[test]
    fn a_noted_reason_is_taken_once() {
        clear();
        assert_eq!(noted(), Dropped::Unknown);
        assert!(!fail(Dropped::NoIndexBuffer));
        assert_eq!(noted(), Dropped::NoIndexBuffer);
        assert_eq!(noted(), Dropped::Unknown);
        fail(Dropped::TableFull);
        clear();
        assert_eq!(noted(), Dropped::Unknown);
    }

    #[test]
    fn the_line_accounts_for_every_drop_largest_first() {
        let mut counts = [0u64; 15];
        assert_eq!(line(counts, 10.0), None);
        counts[Dropped::BuilderOff.at()] = 1200;
        counts[Dropped::NoHostPipeline.at()] = 10;
        counts[Dropped::NoPipeline.at()] = 30;
        let text = line(counts, 10.0).unwrap();
        assert!(text.contains("124.0 in all"), "{text}");
        let builder = text.find("builder off").unwrap();
        let none = text.find("no pipeline bound by the title 3.0").unwrap();
        let host = text.find("no host pipeline (by why in the line below) 1.0").unwrap();
        assert!(builder < none && none < host, "{text}");
        assert!(!text.contains("no reason noted") && !text.contains("with stubs"), "{text}");
        // With stubs the line says why its sum is more than the frame line's.
        counts[Dropped::Unwritten.at()] = 20;
        let text = line(counts, 10.0).unwrap();
        assert!(text.contains("126.0 in all"), "{text}");
        assert!(text.ends_with("which that line counts as dropped indirect executions"), "{text}");
    }
}
