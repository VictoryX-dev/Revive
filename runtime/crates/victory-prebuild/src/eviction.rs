//! Adaptive, reuse-aware, and memory-pressure-aware eviction policy for closed
//! command-list host materializations (`F-10`).
//!
//! Replaces immediate `active_flights: 1 -> 0` eviction (which thrashed every
//! reused closed list into frame-by-frame rematerialization on the submitting
//! lane) with bounded exponential backoff for reused recordings, tightened
//! under DXGI shared/VRAM memory pressure, and victim selection prioritizing
//! large root-window footprints with low reconstruction cost.

/// Configuration for [`AdaptiveEvictionPolicy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EvictionPolicyConfig {
    /// Idle frame TTL for a recording executed at most once and never
    /// rematerialized yet.
    pub base_idle_frames: u64,
    /// Base idle frame TTL for a recording that has proven reuse
    /// (`exec_count > 1` or `remat_count > 0`); scales exponentially with
    /// `remat_count` up to `max_idle_frames`.
    pub reused_base_idle_frames: u64,
    /// Upper bound on idle frame TTL so permanently abandoned recordings are
    /// always reclaimed eventually.
    pub max_idle_frames: u64,
    /// Divisor applied to the idle TTL when memory pressure is active
    /// (`VICTORY_SHARED_LINE_PCT` / `RamBand::Watch|High`).
    pub pressure_divisor: u64,
    /// Minimum idle TTL under soft pressure (hard emergency pressure uses 0).
    pub min_pressured_idle_frames: u64,
}

impl Default for EvictionPolicyConfig {
    fn default() -> Self {
        Self {
            base_idle_frames: 8,
            reused_base_idle_frames: 16,
            max_idle_frames: 240,
            pressure_divisor: 4,
            min_pressured_idle_frames: 2,
        }
    }
}

/// Snapshot of a single closed recording's reuse and footprint telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordingEvictionState {
    /// Host frame number (`host::moment()`) when the recording last completed
    /// or executed.
    pub last_used_frame: u64,
    /// Total executions of this closed recording without a reset.
    pub exec_count: u64,
    /// Number of times this recording was evicted and subsequently
    /// rematerialized (higher values indicate thrashing -> longer TTL).
    pub remat_count: u32,
    /// Compact command-stream word count (proxy for rematerialization CPU cost).
    pub word_count: usize,
    /// Approximate root-slot window bytes retained by the host materialization.
    pub root_bytes: u64,
}

/// Evaluates whether an idle closed recording should evict its host
/// materialization and prioritizes eviction victims.
#[derive(Debug, Clone, Copy, Default)]
pub struct AdaptiveEvictionPolicy {
    pub config: EvictionPolicyConfig,
}

impl AdaptiveEvictionPolicy {
    pub const fn new(config: EvictionPolicyConfig) -> Self {
        Self { config }
    }

    /// Computes the idle frame TTL for `state`.
    ///
    /// * Single-use recordings (`exec_count <= 1 && remat_count == 0`) use
    ///   `base_idle_frames` (default 8 frames).
    /// * Reused recordings scale exponentially with `remat_count`
    ///   (`reused_base_idle_frames << remat_count.min(4)`, capped at
    ///   `max_idle_frames`), preventing frame-by-frame rematerialization
    ///   thrashing.
    /// * Under memory pressure (`pressured == true`), the TTL is divided by
    ///   `pressure_divisor` (floored at `min_pressured_idle_frames`).
    pub fn idle_ttl_frames(&self, state: &RecordingEvictionState, pressured: bool) -> u64 {
        let base = if state.exec_count <= 1 && state.remat_count == 0 {
            self.config.base_idle_frames
        } else {
            let shift = state.remat_count.min(4);
            self.config
                .reused_base_idle_frames
                .saturating_mul(1u64 << shift)
                .min(self.config.max_idle_frames)
        };
        if pressured {
            let div = self.config.pressure_divisor.max(1);
            (base / div).max(self.config.min_pressured_idle_frames)
        } else {
            base
        }
    }

    /// Returns `true` if the idle recording should evict its heavy host
    /// materialization at `current_frame`.
    ///
    /// When `hard_pressure` is `true` (e.g., `list::shed_idle()` commit
    /// emergency), any idle recording is eligible immediately regardless of TTL.
    pub fn should_evict(
        &self,
        state: &RecordingEvictionState,
        current_frame: u64,
        pressured: bool,
        hard_pressure: bool,
    ) -> bool {
        if hard_pressure {
            return true;
        }
        let idle_frames = current_frame.saturating_sub(state.last_used_frame);
        idle_frames >= self.idle_ttl_frames(state, pressured)
    }

    /// Victim priority score (higher = evict first): prefers releasing
    /// recordings with large retained root-window footprints and low compact
    /// stream reconstruction cost.
    pub fn victim_score(&self, state: &RecordingEvictionState) -> u64 {
        let cost = (state.word_count as u64).saturating_add(1);
        state.root_bytes / cost
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reused_recording_never_thrashes_across_30_consecutive_frames() {
        let policy = AdaptiveEvictionPolicy::default();
        let mut state = RecordingEvictionState {
            last_used_frame: 0,
            exec_count: 0,
            remat_count: 0,
            word_count: 256,
            root_bytes: 16 << 20,
        };
        let mut evictions = 0u32;
        for frame in 1..=30 {
            // Each frame: execute, land on same frame, then sweep on next frame.
            state.exec_count += 1;
            state.last_used_frame = frame;
            if policy.should_evict(&state, frame, false, false) {
                evictions += 1;
                state.remat_count += 1;
            }
        }
        assert_eq!(
            evictions, 0,
            "a list executed every frame must stay resident with 0 evictions (F-10)"
        );

        // Once abandoned, it evicts after `reused_base_idle_frames` (16 frames).
        assert!(!policy.should_evict(&state, 45, false, false));
        assert!(policy.should_evict(&state, 46, false, false));
    }

    #[test]
    fn exponential_backoff_pressure_tightening_and_victim_scoring() {
        let policy = AdaptiveEvictionPolicy::default();
        let single_use = RecordingEvictionState {
            last_used_frame: 100,
            exec_count: 1,
            remat_count: 0,
            word_count: 64,
            root_bytes: 32 << 20,
        };
        assert_eq!(policy.idle_ttl_frames(&single_use, false), 8);
        assert_eq!(policy.idle_ttl_frames(&single_use, true), 2);
        assert!(policy.should_evict(&single_use, 100, true, true));

        let mut reused = RecordingEvictionState {
            last_used_frame: 100,
            exec_count: 5,
            remat_count: 0,
            word_count: 4096,
            root_bytes: 4 << 20,
        };
        assert_eq!(policy.idle_ttl_frames(&reused, false), 16);
        reused.remat_count = 1;
        assert_eq!(policy.idle_ttl_frames(&reused, false), 32);
        reused.remat_count = 2;
        assert_eq!(policy.idle_ttl_frames(&reused, false), 64);
        reused.remat_count = 10;
        assert_eq!(policy.idle_ttl_frames(&reused, false), 240);
        // Under soft pressure, TTL tightens to 240 / 4 = 60.
        assert_eq!(policy.idle_ttl_frames(&reused, true), 60);

        // Cheap-to-rebuild large footprint outranks expensive-to-rebuild small footprint.
        assert!(policy.victim_score(&single_use) > policy.victim_score(&reused));
    }
}
