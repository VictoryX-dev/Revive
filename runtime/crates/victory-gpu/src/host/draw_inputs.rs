//! A full GPU copy in this recording overrides older writes to its title
//! bytes, including those from other lists submitted before this one.
//! A shader binding only describes where it can write.

use super::*;
use crate::shadow::Shadow;
use std::sync::Arc;

/// `VICTORY_DRAW_INPUT_ALIAS=1` (off). Read for each copy as it is recorded:
/// off, no exact write is noted and every binding keeps the default lookup,
/// so `VICTORY_AB` may alternate it (named in `ab.rs`).
pub(crate) fn on() -> bool {
    crate::asked!("VICTORY_DRAW_INPUT_ALIAS")
}

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Argument,
    Count,
    Index,
    Vertex,
}

#[derive(Clone)]
pub(crate) struct ExactWrite {
    shadow: Arc<Shadow>,
    from: u64,
    to: u64,
}

fn covers(from: u64, to: u64, address: u64, len: u64) -> bool {
    len != 0 && address >= from && address <= to && len <= to - address
}

#[derive(Default)]
pub(super) struct Inputs {
    latest: Option<ExactWrite>,
    #[cfg(feature = "diagnostics")]
    trace: trace::Recording,
}

impl Inputs {
    pub(super) fn invalidate(&mut self) {
        self.latest = None;
    }
}

impl HostList {
    pub(crate) fn has_draw_input_history(&self) -> bool {
        self.has_draw_input_writer.load(Ordering::Relaxed)
    }

    pub(super) fn exact_draw_input(
        &self,
        deferred: &mut Deferred,
        shadow: &Arc<Shadow>,
        from: u64,
        len: u64,
    ) {
        let inputs = deferred.draw_inputs.get_or_insert_with(Default::default);
        inputs.latest = Some(ExactWrite {
            shadow: shadow.clone(),
            from,
            to: from + len,
        });
        self.has_draw_input_writer.store(true, Ordering::Relaxed);
    }

    pub(crate) fn invalidate_draw_inputs(&self) {
        if self.has_draw_input_history()
            && let Some(inputs) = self.deferred().draw_inputs.as_mut()
        {
            inputs.invalidate();
        }
    }

    /// Fetch once per command. A closed list can replay the same proof:
    /// the in-list copy is complete before its consumer on every execution.
    pub(crate) fn draw_input_writer(&self, allowed: impl FnOnce() -> bool) -> Option<ExactWrite> {
        if !self.has_draw_input_history() || !allowed() {
            return None;
        }
        let writer = self.deferred().draw_inputs.as_ref()?.latest.clone()?;
        writer.shadow.current_draw_input().then_some(writer)
    }

    pub(crate) fn draw_input(
        &self,
        writer: Option<&ExactWrite>,
        address: u64,
        len: u64,
        kind: Kind,
    ) -> Option<(Arc<Shadow>, bool)> {
        let default = crate::shadow::find_any(address, len)?;
        if let Some(writer) = writer.filter(|w| covers(w.from, w.to, address, len)) {
            if Arc::ptr_eq(&writer.shadow, &default) || default.in_place() {
                return Some((default, false));
            }
            // Preserve the default backing's submission-time refresh. The
            // already-recorded exact copy holds the writer and orders its use.
            default.refresh(self, address, len);
            #[cfg(feature = "diagnostics")]
            if trace::on() {
                self.trace_draw_input(kind, &default, &writer.shadow, address, len);
            }
            let _ = kind;
            return Some((writer.shadow.clone(), true));
        }
        if let Some(aliased) = crate::prebuild_v2::resolve_draw_input_alias(address, len, &default) {
            // Preserve the default backing's submission-time refresh while
            // routing this draw input to the authoritative GPU writer backing
            // tracked across multiple in-list or cross-list producers.
            default.refresh(self, address, len);
            #[cfg(feature = "diagnostics")]
            if trace::on() {
                self.trace_draw_input(kind, &default, &aliased, address, len);
            }
            let _ = kind;
            return Some((aliased, true));
        }
        let _ = kind;
        Some((default, false))
    }
}

#[cfg(feature = "diagnostics")]
mod trace;

#[cfg(feature = "diagnostics")]
pub(super) use trace::{landed, line};

#[cfg(all(test, feature = "diagnostics"))]
pub(crate) use trace::test_difference;

#[cfg(test)]
mod tests {
    use super::covers;

    #[test]
    fn a_binding_must_fit_one_exact_write() {
        assert!(covers(32, 80, 32, 48));
        assert!(covers(32, 80, 76, 4));
        assert!(!covers(32, 80, 31, 49));
        assert!(!covers(32, 80, 76, 5));
        assert!(!covers(32, 80, 80, 0));
        assert!(!covers(32, 80, u64::MAX, 4));
    }
}
