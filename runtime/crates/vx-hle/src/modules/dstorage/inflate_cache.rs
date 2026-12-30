//! Short-lived working set for ordinary zlib requests. Changing the camera can
//! repeatedly request the same compressed blocks, even when the file data is
//! already in the OS cache. BCPack uses the separate persistent store.
//!
//! Adapted from `iceboerg00/larp-amd` (GPL-3.0-or-later).
use super::{HRESULT, MEMORY_SOURCE, Request, ZLIB};
use rustc_hash::FxHashMap;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

const SHARDS: usize = 16;
const MIB: usize = 1 << 20;
const MAX_ENTRIES: usize = 4096;
/// Per-worker cap for evicted output buffers kept for reuse (adapted from
/// `skuza-oss/vodka` `eaee8e6`, GPL-3.0-or-later).
const SPARE_BYTES: usize = MIB;
const SPARE_COUNT: usize = 64;

/// Buffers evicted from the cache, kept per worker for its next outputs so
/// steady-state misses reuse resident pages instead of faulting fresh ones.
struct Spares {
    idle: Vec<Vec<u8>>,
    bytes: usize,
}

impl Spares {
    const fn new() -> Self {
        Self {
            idle: Vec::new(),
            bytes: 0,
        }
    }

    /// Smallest spare that holds `size` while wasting at most one eighth
    /// and staying within `limit`.
    fn take_within(&mut self, size: usize, limit: usize) -> Option<Vec<u8>> {
        let max_cap = size.saturating_add(size / 8).min(limit);
        let (i, _) = self
            .idle
            .iter()
            .enumerate()
            .filter(|(_, data)| (size..=max_cap).contains(&data.capacity()))
            .min_by_key(|(_, data)| data.capacity())?;
        let data = self.idle.remove(i);
        self.bytes -= data.capacity();
        Some(data)
    }

    #[cfg(test)]
    fn take(&mut self, size: usize) -> Option<Vec<u8>> {
        self.take_within(size, usize::MAX)
    }

    /// Keeps `data` (cleared, never exposing old bytes) unless too large,
    /// evicting oldest entries when the per-worker cap is reached.
    fn put(&mut self, mut data: Vec<u8>) {
        let capacity = data.capacity();
        if !(1..=SPARE_BYTES).contains(&capacity) {
            return;
        }
        while self.bytes + capacity > SPARE_BYTES || self.idle.len() == SPARE_COUNT {
            self.bytes -= self.idle.remove(0).capacity();
        }
        data.clear();
        self.bytes += capacity;
        self.idle.push(data);
    }
}

thread_local! {
    static SPARES: RefCell<Spares> = const { RefCell::new(Spares::new()) };
}

fn take_spare(size: usize) -> Option<Vec<u8>> {
    take_spare_within(size, usize::MAX)
}

fn take_spare_within(size: usize, limit: usize) -> Option<Vec<u8>> {
    SPARES.with_borrow_mut(|spares| spares.take_within(size, limit))
}

fn put_spare(data: Vec<u8>) {
    SPARES.with_borrow_mut(|spares| spares.put(data));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Source {
    File {
        generation: u64,
        offset: u64,
        bytes: u32,
    },
    Memory([u8; 32]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Key {
    source: Source,
    size: u32,
}

/// Per-shard FIFO ring of 64-bit fingerprints for 2-hit file-backed cache
/// admission (`16 * 512 = 8,192` recent keys across all shards, 64 KiB total).
const RECENT_RING_LEN: usize = 512;

struct RecentRing {
    slots: [u64; RECENT_RING_LEN],
    next: usize,
}

impl Default for RecentRing {
    fn default() -> Self {
        Self {
            slots: [0; RECENT_RING_LEN],
            next: 0,
        }
    }
}

impl RecentRing {
    /// Returns `true` if `fp` (non-zero) is already present in the recent ring;
    /// otherwise records `fp` at the FIFO cursor and returns `false`.
    #[inline]
    fn see(&mut self, fp: u64) -> bool {
        debug_assert_ne!(fp, 0);
        if self.slots.contains(&fp) {
            return true;
        }
        self.slots[self.next] = fp;
        self.next = (self.next + 1) % RECENT_RING_LEN;
        false
    }
}

#[inline]
fn mix64(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[inline]
fn file_key_fingerprint(generation: u64, offset: u64, bytes: u32, size: u32) -> u64 {
    let sizes = (u64::from(bytes) << 32) | u64::from(size);
    let h = mix64(generation ^ 0x9e37_79b9_7f4a_7c15)
        ^ mix64(offset.wrapping_add(0x517c_c1b7_2722_0a95))
        ^ mix64(sizes ^ 0x6c62_272e_07bb_0142);
    match mix64(h) {
        0 => 1,
        nz => nz,
    }
}

/// `VICTORYX_INFLATE_ADMISSION` (default on; `=0` admits on first miss):
/// 1-shot cold file-backed `ZLIB` blocks return `None` on first sighting so
/// `dstorage::execute` inflates zero-copy directly into Window A / mip buffers,
/// promoting only blocks requested a second time into the working-set cache.
fn admission_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = vx_core::switch::on_unless_off("VICTORYX_INFLATE_ADMISSION");
        if on {
            tracing::debug!(
                recent_keys = SHARDS * RECENT_RING_LEN,
                "dstorage: 2-hit zlib cache admission enabled (VICTORYX_INFLATE_ADMISSION)"
            );
        }
        on
    })
}

#[derive(Default)]
struct Shard {
    used: usize,
    order: VecDeque<Key>,
    data: FxHashMap<Key, (Arc<Vec<u8>>, bool)>,
    recent: RecentRing,
}

impl Shard {
    fn get(&mut self, key: &Key) -> Option<Arc<Vec<u8>>> {
        let (value, used) = self.data.get_mut(key)?;
        *used = true;
        Some(value.clone())
    }

    // Second chance for frequently zoomed assets. A scan of unrelated world
    // data should evict cold entries first. One order entry per live key.
    // Evicted blocks go to `retired` while it has room, for the caller to
    // free after the shard's lock ([`insert_and_collect`]); past its room
    // they are freed here, as before.
    fn insert(&mut self, key: Key, value: Arc<Vec<u8>>, budget: usize, retired: &mut Vec<Arc<Vec<u8>>>) {
        let cost = value.capacity();
        if cost > budget || self.data.contains_key(&key) {
            return;
        }
        while self.used + cost > budget || self.order.len() >= MAX_ENTRIES {
            let Some(old) = self.order.pop_front() else {
                return;
            };
            if let Some((_, referenced)) = self.data.get_mut(&old)
                && std::mem::take(referenced)
            {
                self.order.push_back(old);
                continue;
            }
            if let Some((old, _)) = self.data.remove(&old) {
                self.used -= old.capacity();
                if retired.len() < retired.capacity() {
                    retired.push(old);
                }
            }
        }
        self.order.push_back(key);
        self.used += cost;
        self.data.insert(key, (value, false));
    }
}

thread_local! {
    /// The blocks a worker's last insert evicted, freed after the shard's
    /// lock; kept empty between inserts, its room kept for the next.
    static RETIRED: RefCell<Vec<Arc<Vec<u8>>>> = const { RefCell::new(Vec::new()) };
}

/// Inserts `decoded` under `bucket`'s lock and frees what it evicts after
/// the lock: freeing a block of up to 4 MiB is a trip into the allocator
/// (and for large ones the OS), and the other DirectStorage workers that
/// look up the same shard wait for its lock meanwhile, in the bursts of an
/// area change. Room for every entry a shard can hold is reserved before
/// the lock, so nothing is allocated under it.
///
/// Ported from `skuza-oss/vodka` `d494eb0` (GPL-3.0-or-later).
fn insert_and_collect(bucket: &Mutex<Shard>, key: Key, decoded: &Arc<Vec<u8>>, limit: usize) {
    RETIRED.with_borrow_mut(|retired| {
        insert_collecting(bucket, key, decoded, limit, retired);
        for old in retired.drain(..) {
            if let Ok(buf) = Arc::try_unwrap(old) {
                put_spare(buf);
            }
        }
    });
}

/// [`insert_and_collect`]'s step under the lock: what the insert evicts is
/// left in `retired` (emptied first), with the lock already let go.
fn insert_collecting(
    bucket: &Mutex<Shard>,
    key: Key,
    decoded: &Arc<Vec<u8>>,
    limit: usize,
    retired: &mut Vec<Arc<Vec<u8>>>,
) {
    retired.clear();
    let _ = retired.try_reserve_exact(MAX_ENTRIES);
    bucket.lock().unwrap_or_else(|e| e.into_inner()).insert(key, decoded.clone(), limit, retired);
}

/// Room for a decoded block of `size` bytes. When the allocator refuses it,
/// the decoded blocks the cache holds are given back once
/// ([`release_decoded`]) and it is asked again; refused again, the request
/// fails with `E_OUTOFMEMORY` instead of the process aborting.
///
/// Ported from `skuza-oss/vodka` `d494eb0` (GPL-3.0-or-later).
fn allocate_output(
    size: usize,
    mut reserve: impl FnMut(&mut Vec<u8>, usize) -> Result<(), std::collections::TryReserveError>,
    release: impl FnOnce(),
) -> Result<Vec<u8>, ()> {
    let mut data = Vec::new();
    if reserve(&mut data, size).is_err() {
        release();
        reserve(&mut data, size).map_err(|_| ())?;
    }
    Ok(data)
}

/// Gives back every decoded block the cache holds (blocks being copied to
/// the title are their requests' own) as well as the current worker's idle
/// spare buffers. Each shard is emptied under its lock and freed after it.
#[cold]
fn release_decoded() {
    SPARES.with_borrow_mut(|spares| *spares = Spares::new());
    if let Some(shards) = CACHE.get() {
        for shard in shards {
            let old = std::mem::take(&mut *shard.lock().unwrap_or_else(|e| e.into_inner()));
            drop(old);
        }
    }
}

fn budget_mb(ram: Option<u64>) -> usize {
    match ram {
        Some(48..) => 768,
        Some(24..) => 512,
        Some(15..) => 192,
        _ => 0,
    }
}

fn budget() -> usize {
    static BYTES: OnceLock<usize> = OnceLock::new();
    *BYTES.get_or_init(|| {
        let mb = std::env::var("VICTORYX_INFLATE_CACHE_MB")
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or_else(|| budget_mb(super::total_ram_gib()))
            .min(2048);
        tracing::info!(mb, "dstorage: decoded zlib working set");
        mb * MIB / SHARDS
    })
}

static CACHE: OnceLock<[Mutex<Shard>; SHARDS]> = OnceLock::new();

fn shard_in<'a>(shards: &'a [Mutex<Shard>; SHARDS], key: &Key) -> &'a Mutex<Shard> {
    let seed = match key.source {
        Source::File {
            generation, offset, ..
        } => offset ^ generation.wrapping_mul(0x9e3779b97f4a7c15),
        Source::Memory(bytes) => u64::from_le_bytes(bytes[..8].try_into().unwrap()),
    };
    &shards[(seed.wrapping_mul(0x9e3779b97f4a7c15) >> 60) as usize]
}

#[cfg(test)]
fn shard(key: &Key) -> &'static Mutex<Shard> {
    let shards = CACHE.get_or_init(|| std::array::from_fn(|_| Mutex::default()));
    shard_in(shards, key)
}

fn count(hit: bool, size: usize, memory: bool) {
    static REPORT: OnceLock<bool> = OnceLock::new();
    if !*REPORT.get_or_init(|| std::env::var("VICTORYX_INFLATE_STATS").as_deref() == Ok("1")) {
        return;
    }
    static REQUESTS: AtomicU64 = AtomicU64::new(0);
    static MEMORY: AtomicU64 = AtomicU64::new(0);
    static HITS: AtomicU64 = AtomicU64::new(0);
    static BYTES: AtomicU64 = AtomicU64::new(0);
    if hit {
        HITS.fetch_add(1, Relaxed);
        BYTES.fetch_add(size as u64, Relaxed);
    }
    if memory {
        MEMORY.fetch_add(1, Relaxed);
    }
    let requests = REQUESTS.fetch_add(1, Relaxed) + 1;
    if requests.is_multiple_of(1024) {
        tracing::info!(
            requests,
            memory = MEMORY.load(Relaxed),
            hits = HITS.load(Relaxed),
            reused_mb = BYTES.load(Relaxed) >> 20,
            "dstorage: zlib reuse"
        );
    }
}

/// File reads are stable for the life of the open, read-only, `FILE_SHARE_READ`
/// handle. A new open always receives a fresh generation, even at the same
/// path and object address. Memory sources can be overwritten between reads.
pub(super) fn serve(request: &Request) -> Option<Result<Arc<Vec<u8>>, HRESULT>> {
    serve_with_limit(request, budget())
}

fn serve_with_limit(request: &Request, limit: usize) -> Option<Result<Arc<Vec<u8>>, HRESULT>> {
    let shards = CACHE.get_or_init(|| std::array::from_fn(|_| Mutex::default()));
    serve_in(shards, request, limit, admission_enabled())
}

fn serve_in(
    shards: &[Mutex<Shard>; SHARDS],
    request: &Request,
    limit: usize,
    admission: bool,
) -> Option<Result<Arc<Vec<u8>>, HRESULT>> {
    if request.options != ZLIB && request.options != (ZLIB | MEMORY_SOURCE) {
        return None;
    }
    let size = request.destination_size;
    if !(4096..=4 * 1024 * 1024).contains(&size)
        || size as usize > limit
        || request.source_size == 0
        || request.source.is_null()
    {
        return None;
    }
    let memory = request.options & MEMORY_SOURCE != 0;
    let (source, cold_fp) = if memory {
        // SAFETY: request validation and lifetime are the same as `read_source`.
        let bytes = unsafe {
            std::slice::from_raw_parts(request.source.cast::<u8>(), request.source_size as usize)
        };
        (Source::Memory(*blake3::hash(bytes).as_bytes()), None)
    } else {
        // SAFETY: file reference is held by this worker until completion.
        let file = unsafe { &*request.source.cast::<super::Instance<super::File>>() };
        let generation = file.state.generation;
        let offset = request.offset;
        let bytes = request.source_size;
        let fp = admission.then(|| file_key_fingerprint(generation, offset, bytes, size));
        (
            Source::File {
                generation,
                offset,
                bytes,
            },
            fp,
        )
    };
    let key = Key { source, size };
    let bucket = shard_in(shards, &key);
    let (hit, admit) = {
        let mut guard = bucket.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(data) = guard.get(&key) {
            (Some(data), true)
        } else {
            let admit = cold_fp.is_none_or(|fp| guard.recent.see(fp));
            (None, admit)
        }
    };
    count(hit.is_some(), size as usize, memory);
    if let Some(data) = hit {
        return Some(Ok(data));
    }
    if !admit {
        // 1st-seen cold file miss: fingerprint recorded in `guard.recent`.
        // Fall through so `dstorage::execute` decompresses zero-copy directly
        // into the title/mip destination without allocating or evicting warm blocks.
        return None;
    }
    // No lock held during I/O, decoding or copying to the title. Cache only
    // successful results, and never remember uninitialised destination tails.
    Some((|| {
        let compressed = super::unpacked_source(request, 0)?;
        let mut data = match if limit == usize::MAX {
            take_spare(size as usize)
        } else {
            take_spare_within(size as usize, limit)
        } {
            Some(buf) => buf,
            None => allocate_output(size as usize, Vec::try_reserve_exact, release_decoded)
                .map_err(|()| super::fail(request, super::E_OUTOFMEMORY, "allocating zlib output"))?,
        };
        if let Err(hr) = super::inflate_into_vec(&compressed, &mut data, size as usize) {
            put_spare(data);
            return Err(super::fail(request, hr, "zlib"));
        }
        drop(compressed);

        let decoded = Arc::new(data);
        insert_and_collect(bucket, key, &decoded, limit);
        Ok(decoded)
    })())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serialises unit tests that exercise or drain the process-wide `CACHE`
    /// shards (`serve_with_limit` vs `release_decoded`).
    static GLOBAL_CACHE_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn key(i: u64) -> Key {
        Key {
            source: Source::File {
                generation: i,
                offset: 0,
                bytes: 4,
            },
            size: 8,
        }
    }

    #[test]
    fn clock_keeps_hot_entries_and_active_copies_survive_eviction() {
        let mut cache = Shard::default();
        for i in 0..2 {
            cache.insert(key(i), Arc::new(vec![i as u8; 8]), 16, &mut Vec::new());
        }
        let hold = cache.get(&key(0)).unwrap();
        cache.insert(key(2), Arc::new(vec![2; 8]), 16, &mut Vec::new());
        assert!(cache.get(&key(1)).is_none());
        assert!(cache.get(&key(0)).is_some());
        for i in 3..9 {
            cache.insert(key(i), Arc::new(vec![i as u8; 8]), 16, &mut Vec::new());
        }
        assert_eq!(hold.as_slice(), &[0; 8]);
        assert_eq!(cache.used, 16);
    }

    #[test]
    fn concurrent_misses_cannot_double_charge_or_override_a_value() {
        let mut cache = Shard::default();
        for _ in 0..4 {
            cache.insert(key(1), Arc::new(vec![3; 8]), 8, &mut Vec::new());
        }
        assert_eq!((cache.used, cache.order.len()), (8, 1));
        assert!(cache.get(&key(2)).is_none());
        assert!(cache.get(&Key { size: 7, ..key(1) }).is_none());
        cache.insert(key(3), Arc::new(vec![0; 9]), 8, &mut Vec::new());
        assert!(cache.get(&key(1)).is_some());
        assert_eq!(budget_mb(Some(8)), 0);
        assert_eq!(budget_mb(Some(16)), 192);
        assert_eq!(budget_mb(Some(32)), 512);
        assert_eq!(budget_mb(Some(64)), 768);
    }

    /// A refused allocation gives the cache's blocks back once and asks
    /// once more; refused again, it is an error, not an abort.
    #[test]
    fn a_refused_output_releases_the_cache_once_then_fails() {
        for second_refused in [false, true] {
            let mut asked = 0;
            let released = std::cell::Cell::new(0);
            let got = allocate_output(
                4096,
                |data, size| {
                    assert_eq!(released.get(), asked, "released before the second ask only");
                    asked += 1;
                    let refuse = asked == 1 || second_refused;
                    data.try_reserve_exact(if refuse { usize::MAX } else { size })
                },
                || released.set(released.get() + 1),
            );
            assert_eq!((asked, released.get()), (2, 1));
            match got {
                Ok(data) => {
                    assert!(!second_refused);
                    assert!(data.is_empty() && data.capacity() >= 4096);
                }
                Err(()) => assert!(second_refused),
            }
        }
        let data = allocate_output(4096, Vec::try_reserve_exact, || panic!("nothing to release")).unwrap();
        assert!(data.capacity() >= 4096);
    }

    /// What an insert evicts comes back to the caller with the shard's lock
    /// let go, still alive until the caller drops it; blocks a request still
    /// copies stay alive after that.
    #[test]
    fn evicted_blocks_are_freed_after_the_shard_lock() {
        let bucket = Mutex::new(Shard::default());
        let mut retired = Vec::new();
        let budget = 64 * 8;
        let mut weak = Vec::new();
        for i in 0..64 {
            let value = Arc::new(vec![1u8; 8]);
            weak.push(Arc::downgrade(&value));
            insert_collecting(&bucket, key(i), &value, budget, &mut retired);
            assert!(retired.is_empty());
        }
        let copying = bucket.lock().unwrap().get(&key(5)).unwrap();
        let mut big = Vec::with_capacity(budget);
        big.push(2u8);
        let big = Arc::new(big);
        insert_collecting(&bucket, key(1000), &big, budget, &mut retired);
        // Every old block left (the one being copied too: the cache's own
        // reference), and the lock is free while they are still held here.
        assert_eq!(retired.len(), 64);
        {
            let shard = bucket.try_lock().expect("the shard's lock is let go before the frees");
            assert_eq!((shard.used, shard.data.len()), (budget, 1));
        }
        assert!(weak.iter().all(|w| w.upgrade().is_some()));
        retired.clear();
        assert!(weak[0].upgrade().is_none());
        assert_eq!(copying.as_slice(), &[1; 8]);
        // A second insert of the same key evicts nothing and keeps the first.
        insert_collecting(&bucket, key(1000), &Arc::new(vec![3u8; 8]), budget, &mut retired);
        assert!(retired.is_empty());
        assert!(Arc::ptr_eq(&bucket.lock().unwrap().get(&key(1000)).unwrap(), &big));
    }

    /// With no room to note them, evicted blocks are freed under the lock as
    /// before, and the cache's accounting is the same.
    #[test]
    fn evictions_without_room_are_freed_in_place() {
        let mut cache = Shard::default();
        let mut none = Vec::new();
        for i in 0..4 {
            cache.insert(key(i), Arc::new(vec![0u8; 8]), 16, &mut none);
        }
        assert!(none.is_empty());
        assert_eq!((cache.used, cache.data.len()), (16, 2));
    }

    #[test]
    fn repeated_decode_matches_bytes_and_never_reuses_a_mutated_memory_source() {
        let _serial = GLOBAL_CACHE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Two equal-size compressed streams at the same address, shorter than
        // the destination. A cache hit must not change either written length.
        let mut src: [u8; 28] = [
            120, 156, 237, 193, 1, 13, 0, 0, 0, 194, 160, 108, 239, 95, 202, 30, 14, 40, 0, 0, 0,
            160, 115, 3, 255, 173, 16, 61,
        ];
        let mut req = Request {
            options: ZLIB | MEMORY_SOURCE,
            source: src.as_ptr().cast(),
            offset: 0,
            source_size: src.len() as u32,
            destination_size: 8192,
            intermediate_size: 0,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        assert!(serve_with_limit(&req, 0).is_none());
        let first = serve_with_limit(&req, MIB).unwrap().unwrap();
        let again = serve_with_limit(&req, MIB).unwrap().unwrap();
        assert!(Arc::ptr_eq(&first, &again));
        assert_eq!(first.as_slice(), &[0x41; 4096]);
        src.copy_from_slice(&[
            120, 156, 237, 193, 1, 13, 0, 0, 0, 194, 160, 110, 239, 31, 202, 30, 14, 40, 0, 0, 0,
            160, 115, 3, 15, 60, 32, 61,
        ]);
        req.source = src.as_ptr().cast();
        let changed = serve_with_limit(&req, MIB).unwrap().unwrap();
        assert_eq!(changed.as_slice(), &[0x42; 4096]);
        req.options |= super::super::BCPACK;
        assert!(serve_with_limit(&req, MIB).is_none());
    }

    #[test]
    fn source_ranges_and_output_limits_distinguish_entries() {
        let original = key(1);
        let mut other = original;
        if let Source::File { ref mut offset, .. } = other.source {
            *offset = 65536;
        }
        assert_ne!(original, other);
        if let Source::File {
            ref mut offset,
            ref mut bytes,
            ..
        } = other.source
        {
            *offset = 0;
            *bytes += 1;
        }
        assert_ne!(original, other);
        assert_ne!(original, key(2));
    }

    #[test]
    fn spares_reuse_within_slack_bound_and_cap_total_bytes_and_count() {
        let mut spares = Spares::new();
        let mut big = Vec::with_capacity(9000);
        big.extend_from_slice(&[0xAA; 16]);
        let big_ptr = big.as_ptr();
        spares.put(big);
        assert!(spares.take(7999).is_none(), "waste > 1/8 must be rejected");
        assert!(
            spares.take_within(8192, 8192).is_none(),
            "spare exceeding limit must not be spent or discarded"
        );
        let reused = spares.take(8192).expect("within 1/8 slack");
        assert!(reused.is_empty(), "cleared before reuse");
        assert_eq!(reused.as_ptr(), big_ptr);
        assert_eq!(spares.bytes, 0);

        // Oversized buffer (> SPARE_BYTES) is dropped, not retained.
        spares.put(Vec::with_capacity(SPARE_BYTES + 1));
        assert_eq!((spares.idle.len(), spares.bytes), (0, 0));

        // Putting beyond SPARE_BYTES evicts the oldest spares first.
        for _ in 0..5 {
            spares.put(Vec::with_capacity(256 << 10));
        }
        assert!(spares.bytes <= SPARE_BYTES);
        assert_eq!(spares.idle.len(), 4);

        // Putting beyond SPARE_COUNT evicts the oldest spares first.
        let mut count_capped = Spares::new();
        for _ in 0..(SPARE_COUNT + 5) {
            count_capped.put(Vec::with_capacity(64));
        }
        assert_eq!(count_capped.idle.len(), SPARE_COUNT);
        assert_eq!(count_capped.bytes, SPARE_COUNT * 64);
    }

    #[test]
    fn evicted_buffer_recycles_into_spares_after_unlock_when_unique() {
        SPARES.with_borrow_mut(|spares| *spares = Spares::new());
        let bucket = Mutex::new(Shard::default());
        let first = Arc::new(vec![0x11u8; 8192]);
        let first_ptr = first.as_ptr();
        insert_and_collect(&bucket, key(1), &first, 8192);
        drop(first);

        // Shared entry stays alive for its active copy and never enters SPARES.
        let held = bucket.lock().unwrap().get(&key(1)).unwrap();
        let second = Arc::new(vec![0x22u8; 8192]);
        let second_ptr = second.as_ptr();
        insert_and_collect(&bucket, key(2), &second, 8192);
        drop(second);
        assert!(take_spare(8192).is_none());
        assert_eq!(held.as_slice(), &[0x11u8; 8192]);
        assert_eq!(held.as_ptr(), first_ptr);
        drop(held);

        // Unshared evicted entry recycles into SPARES after the shard lock.
        let third = Arc::new(vec![0x33u8; 8192]);
        insert_and_collect(&bucket, key(3), &third, 8192);
        let recycled = take_spare(8192).expect("unique evicted buffer recycled");
        assert!(recycled.is_empty());
        assert_eq!(recycled.as_ptr(), second_ptr);
    }

    #[test]
    fn failed_inflate_returns_spare_and_release_decoded_clears_spares_and_cache() {
        let _serial = GLOBAL_CACHE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        SPARES.with_borrow_mut(|spares| *spares = Spares::new());
        let seed = vec![0x5Au8; 8192];
        let seed_ptr = seed.as_ptr();
        put_spare(seed);

        let mut bad = vx_formats::deflate::zlib_compress(&[0x41u8; 4096], 6);
        *bad.last_mut().unwrap() ^= 1;
        let req = Request {
            options: ZLIB | MEMORY_SOURCE,
            source: bad.as_ptr().cast(),
            offset: 0,
            source_size: bad.len() as u32,
            destination_size: 8192,
            intermediate_size: 0,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        assert!(matches!(serve_with_limit(&req, MIB), Some(Err(_))));
        let returned = take_spare_within(8192, MIB).expect("spare returned after failed inflate");
        assert!(returned.is_empty());
        assert_eq!(returned.as_ptr(), seed_ptr);
        put_spare(returned);

        let probe_key = Key {
            source: Source::File {
                generation: 0xDEAD_BEEF_7777,
                offset: 0,
                bytes: 64,
            },
            size: 8192,
        };
        let probe_bucket = shard(&probe_key);
        insert_and_collect(&probe_bucket, probe_key, &Arc::new(vec![0x77u8; 8192]), MIB);
        assert!(probe_bucket.lock().unwrap().get(&probe_key).is_some());

        release_decoded();
        assert!(take_spare(8192).is_none(), "release_decoded must clear current-thread SPARES");
        assert!(
            probe_bucket.lock().unwrap().get(&probe_key).is_none(),
            "release_decoded must drain CACHE shards"
        );
    }

    #[test]
    fn two_hit_admission_skips_one_shot_file_misses_protects_warm_entries_and_honours_off_mode() {
        use std::os::windows::fs::OpenOptionsExt;

        // Build a neutral `.pak` archive containing 34 distinct 8 KiB ZLIB blocks.
        const BLOCK_LEN: usize = 8192;
        const BLOCKS: usize = 34;
        let mut archive = Vec::new();
        let mut ranges = Vec::with_capacity(BLOCKS);
        let mut expected = Vec::with_capacity(BLOCKS);
        for idx in 0..BLOCKS {
            let plain: Vec<u8> = (0..BLOCK_LEN)
                .map(|b| (((b * 17 + idx * 53) ^ (b >> 4)) & 0xFF) as u8)
                .collect();
            let packed = vx_formats::deflate::zlib_compress(&plain, 6);
            let off = archive.len() as u64;
            let len = packed.len() as u32;
            archive.extend_from_slice(&packed);
            ranges.push((off, len));
            expected.push(plain);
        }

        let dir = std::env::temp_dir().join("revive-dstorage-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{}-admission-test.pak", std::process::id()));
        std::fs::write(&path, &archive).unwrap();
        let file = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .custom_flags(super::super::io::archive_file_flags())
            .open(&path)
            .unwrap();
        let source = super::super::Instance::create(
            super::super::Object::new("dstorage file", &super::super::FILE_VTABLE),
            super::super::File {
                file,
                id: None,
                generation: 0xABCD_1234,
            },
        );

        let make_req = |idx: usize| Request {
            options: ZLIB,
            source: source.cast_const(),
            offset: ranges[idx].0,
            source_size: ranges[idx].1,
            destination_size: BLOCK_LEN as u32,
            intermediate_size: 0,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            tag: 0,
            name: std::ptr::null(),
        };

        // 1. 2-hit admission ON (`admission = true`), tight per-shard budget of 1 block (8 KiB).
        let shards: [Mutex<Shard>; SHARDS] = std::array::from_fn(|_| Mutex::default());
        let req0 = make_req(0);

        // 1st-seen cold miss returns `None` without caching or allocating output.
        assert!(serve_in(&shards, &req0, BLOCK_LEN, true).is_none());

        // 2nd-seen miss admits, inflates, caches, and returns `Some(Ok(Arc))`.
        let cached0 = serve_in(&shards, &req0, BLOCK_LEN, true)
            .expect("2nd hit must admit into inflate_cache")
            .unwrap();
        assert_eq!(cached0.as_slice(), expected[0].as_slice());

        // 3rd hit returns the exact same `Arc` from `Shard` without re-inflating.
        let hit0 = serve_in(&shards, &req0, BLOCK_LEN, true)
            .expect("3rd hit must be served from Shard")
            .unwrap();
        assert!(Arc::ptr_eq(&cached0, &hit0));

        // 1-shot cold scan of 33 other blocks (at least two land in `req0`'s shard
        // by pigeonhole across 16 shards): none are admitted on 1st sighting, so
        // warm `req0` is NEVER evicted despite the 1-block shard budget!
        for idx in 1..BLOCKS {
            assert!(
                serve_in(&shards, &make_req(idx), BLOCK_LEN, true).is_none(),
                "1-shot block {idx} must bypass cache on first sighting"
            );
        }
        let still_cached = serve_in(&shards, &req0, BLOCK_LEN, true)
            .expect("warm entry must survive 1-shot scan")
            .unwrap();
        assert!(Arc::ptr_eq(&cached0, &still_cached));

        // 2. Ring FIFO wrap-around: after `RECENT_RING_LEN` new fingerprints enter a
        // ring, an evicted unpromoted fingerprint requires 2 sightings again.
        let mut ring = RecentRing::default();
        let target_fp = file_key_fingerprint(1, 0, 100, 8192);
        assert!(!ring.see(target_fp), "1st sighting");
        assert!(ring.see(target_fp), "2nd sighting while in window");
        for step in 1..=RECENT_RING_LEN as u64 {
            let other = file_key_fingerprint(1, step * 4096, 100, 8192);
            assert!(!ring.see(other));
        }
        assert!(!ring.see(target_fp), "evicted from FIFO ring after 512 newer keys");
        assert!(ring.see(target_fp), "re-recorded and matched on next sighting");

        // 3. Admission OFF (`admission = false`, matching `VICTORYX_INFLATE_ADMISSION=0`):
        // file-backed miss caches immediately on the 1st call.
        let off_shards: [Mutex<Shard>; SHARDS] = std::array::from_fn(|_| Mutex::default());
        let first_off = serve_in(&off_shards, &make_req(1), BLOCK_LEN, false)
            .expect("admission=false must cache on 1st miss")
            .unwrap();
        assert_eq!(first_off.as_slice(), expected[1].as_slice());
        let second_off = serve_in(&off_shards, &make_req(1), BLOCK_LEN, false)
            .unwrap()
            .unwrap();
        assert!(Arc::ptr_eq(&first_off, &second_off));

        super::super::release::<super::super::File>(source.cast());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    #[ignore = "benchmark"]
    fn inflate_cache_vs_raw_inflate_bench() {
        use std::time::Instant;

        for (label, size, iters) in [
            ("64k", 64 * 1024usize, 2000usize),
            ("512k", 512 * 1024usize, 400usize),
            ("4m", 4 * 1024 * 1024usize, 100usize),
        ] {
            // Semi-compressible payload resembling asset blocks (mix of repeating & varying bytes).
            let payload: Vec<u8> = (0..size)
                .map(|i| (((i / 17) ^ (i >> 6)).wrapping_mul(31) & 0xFF) as u8)
                .collect();
            let packed = vx_formats::deflate::zlib_compress(&payload, 6);
            let mut dst = vec![0u8; size];

            // Warmup allocator and caches before timing.
            for _ in 0..8 {
                let mut v = vec![0u8; size];
                let _ = super::super::inflate_into(&packed, &mut v).unwrap();
                let _ = vx_formats::deflate::zlib_decompress_vec(&packed, size).unwrap();
            }

            // Raw inflate (no cache).
            let t0 = Instant::now();
            let mut sum_raw = 0usize;
            for _ in 0..iters {
                let n = super::super::inflate_into(&packed, &mut dst).unwrap();
                sum_raw += std::hint::black_box(n);
            }
            let raw_us = t0.elapsed().as_secs_f64() * 1e6 / iters as f64;

            // Inflate cache (file-backed key lookup + copy into destination).
            let key = Key {
                source: Source::File {
                    generation: 99_999,
                    offset: size as u64,
                    bytes: packed.len() as u32,
                },
                size: size as u32,
            };
            let bucket = shard(&key);
            bucket
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key, Arc::new(payload.clone()), 16 * MIB, &mut Vec::new());

            let t1 = Instant::now();
            let mut sum_cached = 0usize;
            for _ in 0..iters {
                let data = bucket.lock().unwrap_or_else(|e| e.into_inner()).get(&key).unwrap();
                dst[..data.len()].copy_from_slice(&data);
                sum_cached += std::hint::black_box(data.len());
            }
            let cached_us = t1.elapsed().as_secs_f64() * 1e6 / iters as f64;
            assert_eq!(sum_raw, sum_cached);

            // Cache miss allocation path: old `vec![0; size] + inflate` vs new `inflate_vec` (uninit).
            let t2 = Instant::now();
            for _ in 0..iters {
                let mut v = vec![0u8; size];
                let n = super::super::inflate_into(&packed, &mut v).unwrap();
                v.truncate(n);
                std::hint::black_box(v);
            }
            let old_miss_us = t2.elapsed().as_secs_f64() * 1e6 / iters as f64;

            let t3 = Instant::now();
            for _ in 0..iters {
                let v = vx_formats::deflate::zlib_decompress_vec(&packed, size).unwrap();
                std::hint::black_box(v);
            }
            let new_miss_us = t3.elapsed().as_secs_f64() * 1e6 / iters as f64;

            println!("BENCH zlib_{label}_raw_inflate {raw_us:.2} us/req");
            println!("BENCH zlib_{label}_cache_hit {cached_us:.2} us/req");
            println!(
                "BENCH zlib_{label}_miss_alloc old={old_miss_us:.2} us/req -> uninit={new_miss_us:.2} us/req ({:.2}x)",
                old_miss_us / new_miss_us
            );
        }
    }
}
