//! Reservation-safe write-watch range planner (`F-11`, `F-13`).
//!
//! Coalesces strictly overlapping write-watch spans (`a < last.1`) in-place
//! using a reusable scratch buffer so `victory-gpu`'s `Host::submit` Pass 1
//! avoids per-submission `Vec` churn while **never** merging merely touching
//! ranges (`a == last.1`) across distinct Windows `VirtualAlloc` reservations
//! (which `GetWriteWatch` refuses with `asking refused`).

/// Reusable reservation-safe write-watch range coalescer.
#[derive(Debug, Default)]
pub struct WatchRangePlanner {
    ranges: Vec<(usize, usize)>,
}

impl WatchRangePlanner {
    pub const fn new() -> Self {
        Self { ranges: Vec::new() }
    }

    /// Resets the scratch buffer for a new submission without releasing its
    /// backing allocation.
    #[inline]
    pub fn begin(&mut self) {
        self.ranges.clear();
    }

    /// Appends a candidate byte range `[from, to)` (empty/inverted ranges are
    /// ignored).
    #[inline]
    pub fn push(&mut self, from: usize, to: usize) {
        if from < to {
            self.ranges.push((from, to));
        }
    }

    /// Sorts and merges **strictly overlapping** ranges (`a < last.1`) in-place,
    /// returning the coalesced slice.
    ///
    /// Merely touching ranges (`a == last.1`) are intentionally kept separate
    /// because two distinct Win32 `VirtualAlloc(..., MEM_WRITE_WATCH)`
    /// reservations (or a write-watched reservation and a mapped section view)
    /// may meet at a 64 KiB boundary; querying `GetWriteWatch` across both is
    /// refused by the Windows kernel (`F-13`, matching `watch/between.rs`).
    pub fn finish(&mut self) -> &[(usize, usize)] {
        if self.ranges.len() <= 1 {
            return &self.ranges;
        }
        self.ranges.sort_unstable();
        let mut write = 0usize;
        for read in 1..self.ranges.len() {
            let (a, b) = self.ranges[read];
            if a < self.ranges[write].1 {
                self.ranges[write].1 = self.ranges[write].1.max(b);
            } else {
                write += 1;
                self.ranges[write] = (a, b);
            }
        }
        self.ranges.truncate(write + 1);
        &self.ranges
    }

    /// Returns the currently prepared slice.
    #[inline]
    pub fn as_slice(&self) -> &[(usize, usize)] {
        &self.ranges
    }

    /// Current scratch capacity (for zero-allocation reuse tests).
    #[inline]
    pub fn capacity(&self) -> usize {
        self.ranges.capacity()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_strictly_overlapping_but_never_touching_reservations_f13() {
        let mut planner = WatchRangePlanner::new();
        // Two touching 64 KiB reservations meeting at 0x1_0040_0000 MUST NOT merge.
        planner.begin();
        planner.push(0x1_003F_0000, 0x1_0040_0000);
        planner.push(0x1_0040_0000, 0x1_0041_0000);
        assert_eq!(
            planner.finish(),
            &[
                (0x1_003F_0000, 0x1_0040_0000),
                (0x1_0040_0000, 0x1_0041_0000)
            ],
            "touching ranges across a 64 KiB reservation boundary MUST NOT merge (F-13)"
        );

        // Strictly overlapping ranges inside one reservation DO merge.
        let cap_before = planner.capacity();
        planner.begin();
        planner.push(0x2_0002_0000, 0x2_0005_0000);
        planner.push(0x2_0000_0000, 0x2_0003_0000);
        planner.push(0x2_0004_0000, 0x2_0004_8000);
        planner.push(0x2_0005_0000, 0x2_0006_0000); // touches 0x2_0005_0000 -> kept separate!
        planner.push(0x2_0001_0000, 0x2_0001_0000); // empty -> ignored
        assert_eq!(
            planner.finish(),
            &[
                (0x2_0000_0000, 0x2_0005_0000),
                (0x2_0005_0000, 0x2_0006_0000)
            ]
        );
        assert!(planner.capacity() >= cap_before);
    }
}
