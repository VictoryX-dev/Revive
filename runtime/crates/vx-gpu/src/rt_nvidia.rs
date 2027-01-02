//! NVIDIA's own way through a batch of ray tracing builds (`crate::rt`): on any other card
//! none of this runs, and on NVIDIA the shared path's waits do not.
//!
//! - Builds of one level that the title gives the same scratch memory would wait for each other
//!   for that memory alone. All but the first take scratch of the layer's own here and run side
//!   by side ([`redirect`], [`recording_scratch`]). `BuildBatch` checks the real addresses again
//!   when they are recorded, so a build left on the title's scratch still waits.
//! - The waits before, between and behind the builds name the stages that can have written or
//!   will read, not every stage ([`before_builds`], [`between_builds`], [`behind_builds`]).
//!
//! NVIDIA only, as in the source: AMD's and Intel's drivers have shown broken structures with it.
//! Ported from Tequila v1.1.0 (`larp-gpu/src/rt.rs`, `LARP_RT_PARALLEL_BLAS`, parts of it from
//! larp-more-better v0.6.3; GPL-3.0-or-later). Not measured here.

use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;

use crate::host::HostList;

/// The most scratch of its own one batch takes, and the most the pool keeps.
const BATCH_MOST: u64 = 16 << 20;
const POOL_BYTES: u64 = 32 << 20;
const POOL_SLOTS: usize = 8;

/// (capacity, resource, the recording that took it last.) A later batch of the same recording
/// is ordered behind the earlier one's by [`behind_builds`]; another recording takes a slot only
/// once nobody else holds it, which a recording does until its last submission has finished.
pub(crate) type Pool<T> = Mutex<Vec<(u64, Arc<T>, u64)>>;
pub(crate) static POOL: Pool<ID3D12Resource> = Mutex::new(Vec::new());

/// Scratch of at least `bytes` for recording `list`, from `pool` or made; `None` past
/// [`BATCH_MOST`] or when it cannot be made.
pub(crate) fn recording_scratch<T>(
    pool: &Pool<T>,
    list: u64,
    bytes: u64,
    make: impl FnOnce(u64) -> Option<T>,
) -> Option<Arc<T>> {
    if !(1..=BATCH_MOST).contains(&bytes) {
        return None;
    }
    {
        let mut slots = pool.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, resource, _)) = slots.iter().find(|(n, _, id)| *id == list && *n >= bytes) {
            return Some(resource.clone());
        }
        for (size, resource, owner) in slots.iter_mut() {
            if *size >= bytes && Arc::get_mut(resource).is_some() {
                *owner = list;
                return Some(resource.clone());
            }
        }
    }
    let size = bytes.max(64 << 10).next_power_of_two();
    let resource = Arc::new(make(size)?);
    // Smaller slots nobody holds make room; they are let go behind the lock.
    let mut displaced = Vec::new();
    let mut slots = pool.lock().unwrap_or_else(|e| e.into_inner());
    let mut total = slots.iter().map(|s| s.0).sum::<u64>() + size;
    while slots.len() >= POOL_SLOTS || total > POOL_BYTES {
        let Some(i) = slots
            .iter_mut()
            .position(|(n, r, _)| *n < size && Arc::get_mut(r).is_some())
        else {
            break;
        };
        let (n, old, _) = slots.remove(i);
        total -= n;
        displaced.push(old);
    }
    if slots.len() < POOL_SLOTS && total <= POOL_BYTES {
        let at = slots.partition_point(|s| s.0 < size);
        slots.insert(at, (size, resource.clone(), list));
    }
    Some(resource)
}

/// A build as [`redirect`] sees it.
#[derive(Clone, Copy)]
pub(crate) struct Build {
    pub(crate) top: bool,
    pub(crate) dest: u64,
    pub(crate) result: u64,
    pub(crate) scratch: u64,
}

/// Gives builds that only meet an earlier one's scratch offsets in scratch of the layer's own:
/// `at` (the title's address, or such an offset) is changed once `allocate` gave the bytes they
/// need together, which is what it returns. Nothing changes where no build gains by it, a build
/// is on the layer's scratch already, or the memory is not there. Offsets start again behind a
/// build that waits anyway.
pub(crate) fn redirect<T>(
    builds: &[Build],
    at: &mut [Result<u64, u64>],
    allocate: impl FnOnce(u64) -> Option<T>,
) -> Option<T> {
    if builds.len() < 2 || builds.len() != at.len() {
        return None;
    }
    let mut batch = crate::rt::BuildBatch::default();
    let (mut bytes, mut peak) = (0u64, 0u64);
    let mut moved: Vec<(usize, u64)> = Vec::new();
    for (i, (build, title)) in builds.iter().zip(at.iter()).enumerate() {
        let Ok(title) = *title else { return None };
        let need = build.scratch.max(1);
        let waits = batch.push_with(
            build.top,
            build.dest,
            build.result,
            title,
            build.scratch,
            || {
                if need > BATCH_MOST - bytes {
                    return false;
                }
                moved.push((i, bytes));
                bytes = (bytes + need.next_multiple_of(256)).min(BATCH_MOST);
                true
            },
        );
        peak = peak.max(bytes);
        if waits {
            bytes = 0;
        }
    }
    if peak == 0 {
        return None;
    }
    let made = allocate(peak)?;
    for (i, offset) in moved {
        at[i] = Err(offset);
    }
    Some(made)
}

/// The place of the largest of several top levels (`count` instances each) that is not first
/// already: recorded first, the smaller ones run beside it.
pub(crate) fn largest_first(counts: impl Iterator<Item = u32>) -> Option<usize> {
    let (mut first, mut largest) = (0, 0);
    for (i, count) in counts.enumerate() {
        if count > largest {
            (first, largest) = (i, count);
        }
    }
    (first != 0).then_some(first)
}

const BUILD: D3D12_BARRIER_SYNC = D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE;
const COMPUTE: D3D12_BARRIER_SYNC = D3D12_BARRIER_SYNC_COMPUTE_SHADING;
const SIZES: D3D12_BARRIER_SYNC =
    D3D12_BARRIER_SYNC_EMIT_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO;

fn structure_writes() -> D3D12_BARRIER_ACCESS {
    D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE
        | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
}

fn wait(list: &HostList, wait: D3D12_GLOBAL_BARRIER) {
    // SAFETY: an open recording; the barrier lives through the call.
    unsafe {
        list.list7.Barrier(&[D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 {
                pGlobalBarriers: &wait,
            },
        }]);
    }
}

/// Ahead of a batch's preparation passes or its first build: behind whatever may have written
/// what they read (shaders, clears, copies, earlier structures).
pub(crate) fn before_builds(list: &HostList) {
    // SAFETY: a plain query of an open list.
    let shading = if unsafe { list.list.GetType() } == D3D12_COMMAND_LIST_TYPE_DIRECT {
        D3D12_BARRIER_SYNC_ALL_SHADING
    } else {
        COMPUTE
    };
    wait(
        list,
        D3D12_GLOBAL_BARRIER {
            SyncBefore: shading
                | BUILD
                | SIZES
                | D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE
                | D3D12_BARRIER_SYNC_COPY
                | D3D12_BARRIER_SYNC_CLEAR_UNORDERED_ACCESS_VIEW,
            SyncAfter: BUILD | COMPUTE,
            AccessBefore: structure_writes() | D3D12_BARRIER_ACCESS_COPY_DEST,
            AccessAfter: structure_writes()
                | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ
                | D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
        },
    );
}

/// Between two builds of a batch where the later needs what the earlier ones wrote, or their
/// scratch; and ahead of the ask for the compacted sizes of those before it.
pub(crate) fn between_builds(list: &HostList) {
    wait(
        list,
        D3D12_GLOBAL_BARRIER {
            SyncBefore: BUILD | COMPUTE,
            SyncAfter: BUILD | COMPUTE | SIZES,
            AccessBefore: structure_writes(),
            AccessAfter: structure_writes()
                | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ,
        },
    );
}

/// Behind a batch: anything may read the structures, and write what the builds read.
pub(crate) fn behind_builds(list: &HostList) {
    wait(
        list,
        D3D12_GLOBAL_BARRIER {
            SyncBefore: BUILD | COMPUTE,
            SyncAfter: D3D12_BARRIER_SYNC_ALL,
            AccessBefore: structure_writes(),
            AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(top: bool, dest: u64, scratch: u64) -> Build {
        Build {
            top,
            dest,
            result: 0x100,
            scratch,
        }
    }

    #[test]
    fn builds_on_one_scratch_get_places_of_their_own() {
        let builds = [
            build(false, 0x1000, 256),
            build(false, 0x1100, 300),
            build(false, 0x1200, 10),
        ];
        let mut at = [Ok(0x8000); 3];
        assert_eq!(redirect(&builds, &mut at, Some), Some(768));
        assert_eq!(at, [Ok(0x8000), Err(0), Err(512)]);
        // Apart already: nothing to gain.
        let mut apart = [Ok(0x8000), Ok(0x9000), Ok(0xA000)];
        assert_eq!(
            redirect(&builds, &mut apart, |_| -> Option<u64> { panic!() }),
            None
        );
        // No memory: as the title has it.
        let mut at = [Ok(0x8000); 3];
        assert_eq!(redirect(&builds, &mut at, |_| None::<u64>), None);
        assert_eq!(at, [Ok(0x8000); 3]);
    }

    #[test]
    fn a_change_of_level_still_waits_and_starts_the_scratch_again() {
        let builds = [
            build(false, 0x1000, 256),
            build(false, 0x1100, 256),
            build(true, 0x1200, 256),
            build(true, 0x1300, 256),
        ];
        let mut at = [Ok(0x8000); 4];
        assert_eq!(redirect(&builds, &mut at, Some), Some(256));
        assert_eq!(at, [Ok(0x8000), Err(0), Ok(0x8000), Err(0)]);
        // A build that reads over an earlier result is no matter of scratch.
        let builds = [build(false, 0x1000, 256), build(false, 0x1000, 256)];
        let mut at = [Ok(0x8000); 2];
        assert_eq!(
            redirect(&builds, &mut at, |_| -> Option<u64> { panic!() }),
            None
        );
    }

    #[test]
    fn too_much_scratch_stays_with_the_title() {
        let builds = [
            build(false, 0x1000, 256),
            build(false, 0x1100, BATCH_MOST),
            build(false, 0x1200, 1),
            build(false, 0x1300, u64::MAX),
        ];
        let mut at = [Ok(0x8000); 4];
        assert_eq!(redirect(&builds, &mut at, Some), Some(BATCH_MOST));
        assert_eq!(at, [Ok(0x8000), Err(0), Ok(0x8000), Ok(0x8000)]);
    }

    #[test]
    fn the_largest_top_level_goes_first() {
        assert_eq!(largest_first([3, 9, 9, 1].into_iter()), Some(1));
        assert_eq!(largest_first([9, 3].into_iter()), None);
        assert_eq!(largest_first(std::iter::empty()), None);
    }

    #[test]
    fn scratch_is_shared_within_a_recording_only() {
        let pool: Pool<u64> = Mutex::new(Vec::new());
        let a = recording_scratch(&pool, 1, 1000, Some).unwrap();
        assert_eq!(*a, 64 << 10);
        assert!(Arc::ptr_eq(
            &a,
            &recording_scratch(&pool, 1, 2000, Some).unwrap()
        ));
        let b = recording_scratch(&pool, 2, 1000, Some).unwrap();
        assert!(!Arc::ptr_eq(&a, &b));
        let was = Arc::as_ptr(&a);
        drop(a);
        // Let go of: the next recording takes it.
        let c = recording_scratch(&pool, 3, 1000, |_| -> Option<u64> { panic!() }).unwrap();
        assert_eq!(Arc::as_ptr(&c), was);
        assert!(recording_scratch(&pool, 4, BATCH_MOST + 1, Some).is_none());
    }
}
