//! What the frame line times, a present at a time: the frames far over
//! their window's median against the others (`VICTORY_FRAME_METRICS`).
//!
//! The costs are the counters the frame line divides by a second's frames,
//! read at each of the title's presents: what all threads spent between two
//! presents, whichever frame's submissions it was for. The meter takes those
//! counters once a second ([`taking`]); the frame it does that in has no
//! costs and is left out, and counted.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// The costs, as the line names them.
pub(super) const NAMES: [&str; COSTS] = [
    "preparing",
    "copies",
    "textures",
    "heap buffers",
    "heap records' jobs",
    "descriptor mirror",
    "thin translation",
    "waiting at presents",
    "landing",
    "sweep",
    "look for textures to let go",
];
pub(super) const COSTS: usize = 11;

/// A frame is slow past this many hundredths of its window's median.
pub(super) const SLOW_PER_CENT: u64 = 180;

/// Twice a round of the meter's lines: odd while they take their counters.
static TAKING: AtomicU64 = AtomicU64::new(0);

/// The meter's lines begin or end taking their counters
/// (`crate::host::meter_lines`).
pub(crate) fn taking() {
    TAKING.fetch_add(1, Relaxed);
}

/// The round to give for counters read while the meter's lines took them:
/// odd, and no round's own, so neither the frame that ends with them nor
/// the one that begins with them has costs ([`between`]).
const TAKEN: u64 = u64::MAX;

/// The round for counters read between the rounds `before` and `after`.
fn round_of(before: u64, after: u64) -> u64 {
    if before == after { after } else { TAKEN }
}

/// The counters now, in microseconds, and the round of the meter's lines
/// (read before and after them: the lines may begin taking in between).
#[cfg(windows)]
pub(super) fn now() -> ([u64; COSTS], u64) {
    let round = TAKING.load(Relaxed);
    let [preparing, copies, textures, landing] = crate::host::frame_costs();
    let [jobs, mirror] = crate::descriptor::frame_costs();
    let costs = (
        [
            preparing,
            copies,
            textures,
            crate::draw::HEAP_BUFFER_MICROS.load(Relaxed),
            jobs,
            mirror,
            crate::list::thin_translated_us(),
            crate::queue::at_presents_us(),
            landing,
            crate::xfer::stage_us(crate::xfer::Stage::Sweep),
            // (With its slices, `VICTORY_SWEEP_SLICES`.)
            crate::resource::SWEPT_US[1].load(Relaxed) + crate::resource::SLICED[1].load(Relaxed),
        ],
        round,
    );
    (costs.0, round_of(round, TAKING.load(Relaxed)))
}

#[cfg(not(windows))]
pub(super) fn now() -> ([u64; COSTS], u64) {
    ([0; COSTS], TAKING.load(Relaxed))
}

/// What a frame cost between the counters `before` and `after`, if the
/// meter's lines took none of them meanwhile.
pub(super) fn between(before: &([u64; COSTS], u64), after: &([u64; COSTS], u64)) -> Option<[u32; COSTS]> {
    if before.1 != after.1 || after.1 % 2 == 1 {
        return None;
    }
    Some(std::array::from_fn(|i| after.0[i].saturating_sub(before.0[i]).min(u64::from(u32::MAX)) as u32))
}

/// A window's slow frames against its others.
#[derive(Debug, PartialEq)]
pub(super) struct Tail {
    pub(super) median_us: u64,
    /// Frames over the line, with costs and without.
    pub(super) slow: [usize; 2],
    /// The others, the same.
    pub(super) others: [usize; 2],
    /// Mean interval of the slow frames and of the others, microseconds.
    pub(super) interval_us: [f64; 2],
    /// Each cost's mean in the slow frames and in the others, microseconds
    /// (those with costs).
    pub(super) mean_us: [[f64; 2]; COSTS],
}

/// The line over which a frame of a window with that median is slow.
pub(super) fn slow_over(median_us: u64) -> u64 {
    median_us * SLOW_PER_CENT / 100
}

/// `intervals` in the order of the presents; `costs` beside them.
pub(super) fn tail(intervals: &[u64], costs: &[Option<[u32; COSTS]>]) -> Tail {
    let mut sorted = intervals.to_vec();
    sorted.sort_unstable();
    let median_us = sorted.get(sorted.len().div_ceil(2).saturating_sub(1)).copied().unwrap_or(0);
    let over = slow_over(median_us);
    let (mut slow, mut others) = ([0usize; 2], [0usize; 2]);
    let mut interval = [0f64; 2];
    let mut sum = [[0f64; 2]; COSTS];
    for (&us, cost) in intervals.iter().zip(costs) {
        let side = usize::from(us <= over);
        interval[side] += us as f64;
        let n = if side == 0 { &mut slow } else { &mut others };
        match cost {
            Some(cost) => {
                n[0] += 1;
                for (sum, &c) in sum.iter_mut().zip(cost) {
                    sum[side] += f64::from(c);
                }
            }
            None => n[1] += 1,
        }
    }
    let per = |sum: f64, n: usize| if n == 0 { 0.0 } else { sum / n as f64 };
    Tail {
        median_us,
        slow,
        others,
        interval_us: [per(interval[0], slow[0] + slow[1]), per(interval[1], others[0] + others[1])],
        mean_us: sum.map(|s| [per(s[0], slow[0]), per(s[1], others[0])]),
    }
}

impl Tail {
    /// The line of the log.
    pub(super) fn text(&self, first_present: u64, last_present: u64) -> String {
        let costs: Vec<String> = NAMES
            .iter()
            .zip(&self.mean_us)
            .map(|(name, [slow, others])| format!("{name} {:.2} against {:.2}", slow / 1e3, others / 1e3))
            .collect();
        format!(
            "frames over {:.1} times their window's median (VICTORY_FRAME_METRICS) presents {first_present} to {last_present}: {} of {} \
             (median {:.1} ms, slow over {:.1} ms; a slow frame {:.1} ms, another {:.1} ms); ms a frame between two presents, on all \
             threads, in the slow frames against the others: {}; left out as the meter's lines took the counters meanwhile: {} slow \
             frames, {} others",
            SLOW_PER_CENT as f64 / 100.0,
            self.slow[0] + self.slow[1],
            self.slow[0] + self.slow[1] + self.others[0] + self.others[1],
            self.median_us as f64 / 1e3,
            slow_over(self.median_us) as f64 / 1e3,
            self.interval_us[0] / 1e3,
            self.interval_us[1] / 1e3,
            costs.join(", "),
            self.slow[1],
            self.others[1],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cost(preparing: u32, sweep: u32) -> Option<[u32; COSTS]> {
        let mut c = [0; COSTS];
        (c[0], c[9]) = (preparing, sweep);
        Some(c)
    }

    #[test]
    fn slow_frames_are_those_over_the_line_and_their_costs_are_meant_apart() {
        // Ten frames at 20 ms, two at 40 ms (one without costs), one at
        // 36 ms, which is the line itself and not over it.
        let mut intervals = vec![20_000; 10];
        let mut costs = vec![cost(15_000, 0); 10];
        intervals.extend([40_000, 40_000, 36_000]);
        costs.extend([cost(31_000, 14_000), None, cost(17_000, 0)]);
        let t = tail(&intervals, &costs);
        assert_eq!(t.median_us, 20_000);
        assert_eq!(slow_over(t.median_us), 36_000);
        assert_eq!((t.slow, t.others), ([1, 1], [11, 0]));
        assert_eq!(t.interval_us[0], 40_000.0);
        assert!((t.interval_us[1] - 236_000.0 / 11.0).abs() < 1e-6);
        assert_eq!(t.mean_us[0][0], 31_000.0);
        assert!((t.mean_us[0][1] - 167_000.0 / 11.0).abs() < 1e-6);
        assert_eq!(t.mean_us[9], [14_000.0, 0.0]);
        let text = t.text(2, 14);
        assert!(text.contains("2 of 13"), "{text}");
        assert!(text.contains("preparing 31.00 against 15.18"), "{text}");
        assert!(text.contains("sweep 14.00 against 0.00"), "{text}");
        assert!(text.contains("1 slow frames, 0 others"), "{text}");
    }

    #[test]
    fn a_window_without_frames_or_slow_ones_divides_by_nothing() {
        let t = tail(&[], &[]);
        assert_eq!((t.median_us, t.slow, t.others), (0, [0, 0], [0, 0]));
        let t = tail(&[16_000; 4], &[cost(1, 1); 4]);
        assert_eq!((t.slow, t.others), ([0, 0], [4, 0]));
        assert_eq!(t.mean_us[0], [0.0, 1.0]);
    }

    #[test]
    fn a_frame_the_meter_took_counters_in_has_no_costs() {
        let mut before = ([0; COSTS], 4);
        let mut after = ([0; COSTS], 4);
        (before.0[0], after.0[0]) = (1_000, 1_750);
        assert_eq!(between(&before, &after).unwrap()[0], 750);
        // Taken and done in between; being taken at the second present; a
        // counter taken that the round did not show (never below zero).
        assert_eq!(between(&before, &(after.0, 6)), None);
        assert_eq!(between(&(before.0, 5), &(after.0, 5)), None);
        after.0[0] = 10;
        assert_eq!(between(&before, &after).unwrap()[0], 0);
        assert_eq!(NAMES.len(), COSTS);
        // The lines began taking while the counters were read: neither the
        // frame ending there nor the next has costs.
        assert_eq!(round_of(4, 4), 4);
        let taken = (after.0, round_of(4, 5));
        assert_eq!(between(&before, &taken), None);
        assert_eq!(between(&taken, &(after.0, 6)), None);
        assert_eq!(between(&taken, &taken), None);
    }
}
