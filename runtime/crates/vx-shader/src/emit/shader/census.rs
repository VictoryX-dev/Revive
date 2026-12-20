//! The translate tool's census (`revive-runtime translate --counts`): what a translation
//! holds that a later change could act on, counted without changing what is emitted. It
//! tells which programs a change would reach before it is written and measured:
//!
//! - lane reads at a lane computed from the reader's own quad (`waveReadLaneAt` of
//!   `(lane & ~3) | k`), which a quad read could take instead;
//! - pixel programs whose only discard is the watchdog's exit
//!   ([`super::Shader::abort`]), which alone keeps their early depth test off;
//! - wave votes and nested selects [`crate::emit::bitcode`]'s `fold_exec_masks` would fold
//!   (`VICTORYX_EXEC_CLEANUP`).
//!
//! Off unless the tool turns it on ([`set_wanted`]), so the layer's translations pay nothing.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

/// What the census found in one translation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Census {
    /// Lane reads at a lane computed from the reader's own quad.
    pub quad_lane_reads: usize,
    /// A pixel program whose only discard is the watchdog's exit.
    pub watchdog_only_discard: bool,
    /// Wave votes whose answer the way into their block fixes.
    pub exec_votes: usize,
    /// Select arms nested on their own condition.
    pub exec_selects: usize,
}

static WANTED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static LAST: Cell<Census> = const {
        Cell::new(Census {
            quad_lane_reads: 0,
            watchdog_only_discard: false,
            exec_votes: 0,
            exec_selects: 0,
        })
    };
}

/// Whether translations count what [`Census`] holds.
pub(crate) fn wanted() -> bool {
    WANTED.load(Ordering::Relaxed)
}

/// Turns the census on or off for every thread.
pub(crate) fn set_wanted(on: bool) {
    WANTED.store(on, Ordering::Relaxed);
}

pub(crate) fn record(found: Census) {
    LAST.set(found);
}

/// The census of the last translation on this thread since the last call (all zero if
/// none was counted).
pub(crate) fn take() -> Census {
    LAST.take()
}
