use super::{HostList, fail, fence_reached, made_host, wait_own};
use crate::descriptor::host::HostHeap;
use std::sync::atomic::{AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Arc, OnceLock, RwLock, RwLockWriteGuard};

static VACATES: AtomicU64 = AtomicU64::new(0);
static REPLACEMENTS: AtomicU64 = AtomicU64::new(0);
static OBSOLETE: AtomicU64 = AtomicU64::new(0);
static WAITS: AtomicU64 = AtomicU64::new(0);
static WAIT_US: AtomicU64 = AtomicU64::new(0);

/// Experiment for physical readers of invalidation clears and ordinary
/// shader-view replacements. Guest-queued versions have separate ordering.
pub(crate) fn shared_descriptor_readers() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SHARED_DESCRIPTOR_READERS").is_some_and(|value| value == "1"))
}

#[derive(Default)]
pub(crate) struct SharedReaders {
    admission: RwLock<()>,
    last_reader: AtomicU64,
}

impl SharedReaders {
    pub(crate) fn vacate(&self, publish: impl FnOnce()) {
        self.after_readers(publish);
        VACATES.fetch_add(1, Relaxed);
    }

    pub(crate) fn replace(&self, publish: impl FnOnce() -> bool) -> bool {
        let published = self.after_readers(publish);
        let count = if published { &REPLACEMENTS } else { &OBSOLETE };
        count.fetch_add(1, Relaxed);
        published
    }

    /// The caller holds only this slot's lock. A submission takes exclusive
    /// admission after heap preparation and releases it after enqueue. Wait
    /// on the already-enqueued reader without taking the submission lock.
    fn after_readers<T>(&self, publish: impl FnOnce() -> T) -> T {
        let _admitted = self.admission.read().unwrap_or_else(|e| e.into_inner());
        let target = self.last_reader.load(Acquire);
        if target != 0 {
            let host = made_host().expect("a shared descriptor reader requires a D3D12 host");
            // SAFETY: the runtime's physical DIRECT fence remains alive.
            let completed = unsafe { host.fence.GetCompletedValue() };
            if !fence_reached(completed, target) {
                let started = std::time::Instant::now();
                WAITS.fetch_add(1, Release);
                if completed == u64::MAX
                    || wait_own(&host.fence, target).is_err()
                    || !fence_reached(unsafe { host.fence.GetCompletedValue() }, target)
                {
                    fail(format_args!("could not retire shared descriptor readers for fence {target}"));
                }
                WAIT_US.fetch_add(started.elapsed().as_micros() as u64, Relaxed);
            }
        }
        publish()
    }
}

impl HostList {
    /// Whether this recording may read a guest-owned heap or its metadata.
    /// Consulted only by the experimental guest Execute handoff.
    pub(crate) fn has_title_readers(&self) -> bool {
        !self.title_heaps.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    pub(crate) fn record_title_heap(&self, heap: &Arc<HostHeap>) {
        if !shared_descriptor_readers() {
            return;
        }
        let mut heaps = self.title_heaps.lock().unwrap_or_else(|e| e.into_inner());
        if !heaps.iter().any(|entry| entry.id == heap.id) {
            heaps.push(Arc::clone(heap));
        }
    }
}

pub(super) fn bound_heaps(runs: &[&HostList]) -> Vec<Arc<HostHeap>> {
    let mut heaps: Vec<Arc<HostHeap>> = Vec::new();
    if shared_descriptor_readers() {
        for run in runs {
            let bound = run.title_heaps.lock().unwrap_or_else(|e| e.into_inner());
            for heap in bound.iter() {
                if !heaps.iter().any(|entry| entry.id == heap.id) {
                    heaps.push(Arc::clone(heap));
                }
            }
        }
    }
    heaps
}

/// Take admission only across physical enqueue. All heap work, including
/// the heap sync worker join, must run before taking these guards.
pub(super) fn lock_readers(heaps: &[Arc<HostHeap>]) -> Vec<RwLockWriteGuard<'_, ()>> {
    heaps.iter().map(|heap| {
        heap.shared_readers.admission.write().unwrap_or_else(|e| e.into_inner())
    }).collect()
}

pub(super) fn record_signal_failure(heaps: &[Arc<HostHeap>], signal: &windows::core::Result<()>) {
    if !heaps.is_empty() && let Err(error) = signal {
        fail(format_args!("could not signal shared descriptor readers: {error}"));
    }
}

pub(super) fn vacate_line() {
    if shared_descriptor_readers() {
        let vacates = VACATES.swap(0, Relaxed);
        let waits = WAITS.swap(0, Relaxed);
        let wait_us = WAIT_US.swap(0, Relaxed);
        tracing::info!(vacates, waits, wait_us, "shared descriptor vacates in the meter interval");
        let replacements = REPLACEMENTS.swap(0, Relaxed);
        let obsolete = OBSOLETE.swap(0, Relaxed);
        tracing::info!(replacements, obsolete, "shared descriptor replacements in the meter interval");
    }
}

#[cfg(test)]
pub(crate) fn vacate_counts() -> [u64; 2] {
    [VACATES.load(Relaxed), WAITS.load(Acquire)]
}

/// Stamp the physical signal that covers this list's shader-visible reads.
/// The exclusive heap gates stay held through enqueue and signal.
pub(super) fn stamp_readers(heaps: &[Arc<HostHeap>], target: u64) {
    for heap in heaps {
        heap.shared_readers.last_reader.store(target, Release);
    }
}

/// Publish into a shader-visible heap only when the current physical queue
/// timeline is complete. Hold the submission lock through the write so a
/// newer recording cannot be queued between the check and publication.
/// The caller keeps the operation pending when either check fails.
pub(crate) fn try_descriptor_publication(work: impl FnOnce()) -> bool {
    let Some(host) = made_host() else {
        return false;
    };
    let Ok(submitted) = host.submitted.try_lock() else {
        return false;
    };
    // SAFETY: this is the runtime's live physical queue fence.
    if !fence_reached(unsafe { host.fence.GetCompletedValue() }, *submitted) {
        return false;
    }
    work();
    true
}
