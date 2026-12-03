//! Bounded range notifications with independent readers. A reader that
//! misses retained history must recheck all of its placed resources.

use std::collections::VecDeque;

pub(super) struct RangeJournal<const CAPACITY: usize> {
    generation: u64,
    ranges: VecDeque<(u64, u64)>,
}

impl<const CAPACITY: usize> RangeJournal<CAPACITY> {
    pub(super) const fn new() -> Self {
        assert!(CAPACITY != 0);
        Self {
            generation: 0,
            ranges: VecDeque::new(),
        }
    }

    pub(super) fn generation(&self) -> u64 {
        self.generation
    }

    /// Returns whether recording this range evicted an older entry.
    pub(super) fn push(&mut self, start: u64, end: u64) -> bool {
        self.generation = self
            .generation
            .checked_add(1)
            .expect("range journal generation overflow");
        let evicted = self.ranges.len() == CAPACITY;
        if evicted {
            self.ranges.pop_front();
        }
        self.ranges.push_back((start, end));
        evicted
    }

    /// All changes after the reader's generation, or `None` if any fell
    /// out of the retained history.
    pub(super) fn since(&self, generation: u64) -> Option<impl Iterator<Item = (u64, u64)> + '_> {
        let first = self.generation - self.ranges.len() as u64;
        let offset = generation.checked_sub(first)?;
        (generation <= self.generation).then(|| self.ranges.range(offset as usize..).copied())
    }

    pub(super) fn unchanged(&self, generation: u64, start: u64, end: u64) -> bool {
        self.since(generation)
            .is_some_and(|mut changes| !changes.any(|(lo, hi)| lo < end && start < hi))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalidation_history_has_independent_readers_and_bounded_recovery() {
        let mut history = RangeJournal::<2>::new();
        let old = history.generation();
        assert!(!history.push(0x2000, 0x3000));
        let next = history.generation();
        assert!(!history.push(0x3000, 0x4000));
        for reader in [old, next, old] {
            let ranges = history.since(reader).unwrap().collect::<Vec<_>>();
            if reader == old {
                assert_eq!(ranges, [(0x2000, 0x3000), (0x3000, 0x4000)]);
            } else {
                assert_eq!(ranges, [(0x3000, 0x4000)]);
            }
        }
        assert!(history.push(0x9000, 0xa000));
        assert!(history.since(old).is_none());
        assert!(!history.unchanged(old, 0x1000, 0x1100));
        assert!(history.unchanged(next, 0x2000, 0x3000));
        assert!(!history.unchanged(next, 0x2f00, 0x3100));
        assert_eq!(history.since(history.generation()).unwrap().count(), 0);
    }
}
