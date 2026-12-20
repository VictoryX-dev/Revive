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
        Self { idle: Vec::new(), bytes: 0 }
    }

    /// Smallest spare that holds `size` while wasting at most one eighth.
    fn take(&mut self, size: usize) -> Option<Vec<u8>> {
        let (i, _) = self
            .idle
            .iter()
            .enumerate()
            .filter(|(_, data)| (size..=size + size / 8).contains(&data.capacity()))
            .min_by_key(|(_, data)| data.capacity())?;
        let data = self.idle.remove(i);
        self.bytes -= data.capacity();
        Some(data)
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

fn take_spare(size: usize, limit: usize) -> Option<Vec<u8>> {
    let data = SPARES.with_borrow_mut(|spares| spares.take(size))?;
    // Never spend an output the cache would refuse for its capacity.
    (data.capacity() <= limit).then_some(data)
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

#[derive(Default)]
struct Shard {
    used: usize,
    order: VecDeque<Key>,
    data: FxHashMap<Key, (Arc<Vec<u8>>, bool)>,
}

impl Shard {
    fn get(&mut self, key: &Key) -> Option<Arc<Vec<u8>>> {
        let (value, used) = self.data.get_mut(key)?;
        *used = true;
        Some(value.clone())
    }

    // Second chance for frequently zoomed assets. A scan of unrelated world
    // data should evict cold entries first. One order entry per live key.
    // Evicted entries are returned in `evicted` so dropping/recycling happens
    // outside the shard lock.
    fn insert(
        &mut self,
        key: Key,
        value: Arc<Vec<u8>>,
        budget: usize,
        evicted: &mut Vec<Arc<Vec<u8>>>,
    ) {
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
                evicted.push(old);
            }
        }
        self.order.push_back(key);
        self.used += cost;
        self.data.insert(key, (value, false));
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

fn shard(key: &Key) -> &'static Mutex<Shard> {
    static CACHE: OnceLock<[Mutex<Shard>; SHARDS]> = OnceLock::new();
    let shards = CACHE.get_or_init(|| std::array::from_fn(|_| Mutex::default()));
    let seed = match key.source {
        Source::File {
            generation, offset, ..
        } => offset ^ generation.wrapping_mul(0x9e3779b97f4a7c15),
        Source::Memory(bytes) => u64::from_le_bytes(bytes[..8].try_into().unwrap()),
    };
    &shards[(seed.wrapping_mul(0x9e3779b97f4a7c15) >> 60) as usize]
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
    let source = if memory {
        // SAFETY: request validation and lifetime are the same as `read_source`.
        let bytes = unsafe {
            std::slice::from_raw_parts(request.source.cast::<u8>(), request.source_size as usize)
        };
        Source::Memory(*blake3::hash(bytes).as_bytes())
    } else {
        // SAFETY: file reference is held by this worker until completion.
        let file = unsafe { &*request.source.cast::<super::Instance<super::File>>() };
        Source::File {
            generation: file.state.generation,
            offset: request.offset,
            bytes: request.source_size,
        }
    };
    let key = Key { source, size };
    let bucket = shard(&key);
    let hit = bucket.lock().unwrap_or_else(|e| e.into_inner()).get(&key);
    count(hit.is_some(), size as usize, memory);
    if let Some(data) = hit {
        return Some(Ok(data));
    }
    // No lock held during I/O, decoding or copying to the title. Cache only
    // successful results, and never remember uninitialised destination tails.
    Some((|| {
        let compressed = super::unpacked_source(request, 0)?;
        let mut data = take_spare(size as usize, limit).unwrap_or_default();
        if let Err(hr) = super::inflate_into_vec(&compressed, &mut data, size as usize) {
            put_spare(data);
            return Err(super::fail(request, hr, "zlib"));
        }
        drop(compressed);

        let decoded = Arc::new(data);
        let mut evicted = Vec::new();
        bucket
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, decoded.clone(), limit, &mut evicted);
        for old in evicted {
            if let Ok(buf) = Arc::try_unwrap(old) {
                put_spare(buf);
            }
        }
        Ok(decoded)
    })())
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let mut evicted = Vec::new();
        for i in 0..2 {
            cache.insert(key(i), Arc::new(vec![i as u8; 8]), 16, &mut evicted);
        }
        let hold = cache.get(&key(0)).unwrap();
        cache.insert(key(2), Arc::new(vec![2; 8]), 16, &mut evicted);
        assert!(cache.get(&key(1)).is_none());
        assert!(cache.get(&key(0)).is_some());
        for i in 3..9 {
            cache.insert(key(i), Arc::new(vec![i as u8; 8]), 16, &mut evicted);
        }
        assert_eq!(hold.as_slice(), &[0; 8]);
        assert_eq!(cache.used, 16);
    }

    #[test]
    fn concurrent_misses_cannot_double_charge_or_override_a_value() {
        let mut cache = Shard::default();
        let mut evicted = Vec::new();
        for _ in 0..4 {
            cache.insert(key(1), Arc::new(vec![3; 8]), 8, &mut evicted);
        }
        assert_eq!((cache.used, cache.order.len()), (8, 1));
        assert!(cache.get(&key(2)).is_none());
        assert!(cache.get(&Key { size: 7, ..key(1) }).is_none());
        cache.insert(key(3), Arc::new(vec![0; 9]), 8, &mut evicted);
        assert!(cache.get(&key(1)).is_some());
        assert_eq!(budget_mb(Some(8)), 0);
        assert_eq!(budget_mb(Some(16)), 192);
        assert_eq!(budget_mb(Some(32)), 512);
        assert_eq!(budget_mb(Some(64)), 768);
    }

    #[test]
    fn repeated_decode_matches_bytes_and_never_reuses_a_mutated_memory_source() {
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
    fn spares_reuse_within_slack_bound_and_cap_total_bytes() {
        let mut spares = Spares::new();
        let mut big = Vec::with_capacity(9000);
        big.extend_from_slice(&[0xAA; 16]);
        let big_ptr = big.as_ptr();
        spares.put(big);
        assert!(spares.take(7999).is_none(), "waste > 1/8 must be rejected");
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
    }

    #[test]
    fn evicted_buffer_is_reused_when_unique_and_never_when_shared() {
        let mut cache = Shard::default();
        let mut evicted = Vec::new();
        let first = Arc::new(vec![0x11u8; 8192]);
        let first_ptr = first.as_ptr();
        cache.insert(key(1), first, 8192, &mut evicted);
        assert!(evicted.is_empty());

        // Shared entry stays valid and cannot be unwrapped into spares.
        let held = cache.get(&key(1)).unwrap();
        cache.insert(key(2), Arc::new(vec![0x22u8; 8192]), 8192, &mut evicted);
        assert_eq!(evicted.len(), 1);
        assert!(Arc::try_unwrap(evicted.pop().unwrap()).is_err());
        assert_eq!(held.as_slice(), &[0x11u8; 8192]);
        drop(held);

        // Unshared evicted entry unwraps cleanly for spare reuse.
        cache.insert(key(3), Arc::new(vec![0x33u8; 8192]), 8192, &mut evicted);
        assert_eq!(evicted.len(), 1);
        let buf = Arc::try_unwrap(evicted.pop().unwrap()).expect("unique evicted buffer");
        assert_eq!(buf.capacity(), 8192);
        // Reference first_ptr to verify the first held buffer stayed distinct.
        assert_ne!(buf.as_ptr(), first_ptr);
    }

    #[test]
    fn failed_inflate_returns_spare_without_exposing_stale_bytes() {
        SPARES.set(Spares::new());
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
        let returned = take_spare(8192, MIB).expect("spare returned after failed inflate");
        assert!(returned.is_empty());
        assert_eq!(returned.as_ptr(), seed_ptr);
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
            let mut evicted = Vec::new();
            bucket
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key, Arc::new(payload.clone()), 16 * MIB, &mut evicted);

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
