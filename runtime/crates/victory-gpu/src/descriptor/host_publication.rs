//! Queued descriptor uploads belong to the lifetime of a particular heap.

use super::Flip;
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

static READY: AtomicUsize = AtomicUsize::new(0);

pub(super) fn any_queued() -> bool {
    READY.load(Ordering::Acquire) != 0
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Revision {
    heap: u64,
    index: u32,
    sequence: u64,
}

struct Slot {
    sequence: u64,
    key: u64,
    ready: Option<Flip>,
}

#[derive(Default)]
struct Pending {
    sequence: u64,
    closed: bool,
    slots: BTreeMap<u32, Slot>,
}

pub(super) struct FlipQueue {
    heap: u64,
    pending: Mutex<Pending>,
    queued: AtomicUsize,
}

impl FlipQueue {
    pub(super) fn new(heap: u64) -> Self {
        Self {
            heap,
            pending: Mutex::default(),
            queued: AtomicUsize::new(0),
        }
    }

    pub(super) fn has_queued(&self) -> bool {
        self.queued.load(Ordering::Acquire) != 0
    }

    fn remove_queued(&self, count: usize) {
        if count != 0 {
            self.queued.fetch_sub(count, Ordering::AcqRel);
            READY.fetch_sub(count, Ordering::AcqRel);
        }
    }

    pub(super) fn request(&self, index: u32, key: u64, coalesce: bool) -> Option<Revision> {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if pending.closed
            || key == 0
            || coalesce
                && pending
                    .slots
                    .get(&index)
                    .is_some_and(|slot| slot.key == key)
        {
            return None;
        }
        let sequence = pending.sequence.checked_add(1)?;
        pending.sequence = sequence;
        let replaced = pending.slots.insert(
            index,
            Slot {
                sequence,
                key,
                ready: None,
            },
        );
        if replaced.is_some_and(|slot| slot.ready.is_some()) {
            self.remove_queued(1);
        }
        Some(Revision {
            heap: self.heap,
            index,
            sequence,
        })
    }

    pub(super) fn revoke(&self, index: u32) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if pending
            .slots
            .remove(&index)
            .is_some_and(|slot| slot.ready.is_some())
        {
            self.remove_queued(1);
        }
    }

    pub(super) fn enqueue(&self, flip: Flip) {
        if flip.revision.heap != self.heap || flip.revision.index != flip.index {
            return;
        }
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let Some(slot) = pending.slots.get_mut(&flip.index) else {
            return;
        };
        if slot.sequence == flip.revision.sequence && slot.ready.is_none() {
            slot.ready = Some(flip);
            self.queued.fetch_add(1, Ordering::AcqRel);
            READY.fetch_add(1, Ordering::AcqRel);
        }
    }

    pub(super) fn take_ready(&self, finished: u64) -> Vec<Flip> {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let mut ready = Vec::new();
        for slot in pending.slots.values_mut() {
            if slot
                .ready
                .as_ref()
                .is_some_and(|flip| flip.after <= finished)
            {
                ready.extend(slot.ready.take());
            }
        }
        self.remove_queued(ready.len());
        ready
    }

    /// Keep a revision and the guest heap lifetime current through the
    /// final validation and publication. Close revokes all future callbacks.
    pub(super) fn finish<T>(&self, revision: Revision, publish: impl FnOnce() -> T) -> Option<T> {
        if revision.heap != self.heap {
            return None;
        }
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if pending.slots.get(&revision.index)?.sequence != revision.sequence {
            return None;
        }
        if pending.slots.remove(&revision.index)?.ready.is_some() {
            self.remove_queued(1);
        }
        Some(publish())
    }

    pub(super) fn close(&self) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.closed = true;
        let ready = pending
            .slots
            .values()
            .filter(|slot| slot.ready.is_some())
            .count();
        self.remove_queued(ready);
        pending.slots.clear();
    }

    #[cfg(test)]
    pub(super) fn queued<T>(&self, inspect: impl FnOnce(&[&Flip]) -> T) -> T {
        let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let ready: Vec<_> = pending
            .slots
            .values()
            .filter_map(|slot| slot.ready.as_ref())
            .collect();
        inspect(&ready)
    }
}

impl Drop for FlipQueue {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flip(revision: Revision, key: u64, after: u64) -> Flip {
        Flip {
            after,
            revision,
            index: revision.index,
            handle: 128,
            key,
            late: None,
            asked: 0,
            retry_upload: false,
            source: None,
        }
    }

    #[test]
    fn latest_publication_replaces_identical_guest_words_and_rejects_recycled_heaps() {
        let queue = FlipQueue::new(1);
        let first = queue.request(3, 10, false).unwrap();
        queue.enqueue(flip(first, 10, 2));
        let ready = queue.take_ready(2);
        assert_eq!(ready.len(), 1);
        queue.revoke(3);
        let latest = queue.request(3, 10, false).unwrap();
        assert!(latest.sequence > first.sequence);
        queue.enqueue(flip(first, 10, 2));
        assert!(queue.finish(ready[0].revision, || unreachable!()).is_none());
        queue.enqueue(flip(latest, 10, 4));
        assert!(queue.take_ready(3).is_empty());
        assert_eq!(queue.take_ready(4).len(), 1);

        queue.close();
        queue.enqueue(flip(latest, 10, 4));
        assert!(queue.take_ready(4).is_empty());
        assert!(queue.request(3, 10, false).is_none());
        let recreated = FlipQueue::new(2);
        let recycled = recreated.request(3, 10, false).unwrap();
        assert_eq!(recycled.sequence, first.sequence);
        recreated.enqueue(flip(first, 10, 2));
        assert!(recreated.take_ready(4).is_empty());
        recreated.enqueue(flip(recycled, 10, 4));
        assert_eq!(recreated.take_ready(4).len(), 1);
        assert_eq!(recreated.finish(recycled, || 10), Some(10));
        assert!(recreated.finish(recycled, || unreachable!()).is_none());
    }
}
