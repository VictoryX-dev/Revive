//! Upload buffers of host lists kept for the next list that asks
//! (`VICTORY_UPLOAD_POOL=1`; off by default (see [`on`]), else one buffer made per upload
//! as before; A/B-able with `VICTORY_AB=<s>,VICTORY_UPLOAD_POOL`).
//!
//! [`HostList::upload`] made a committed upload buffer for every title copy
//! into a texture and every upload of its own, and let it go when the list
//! was reset: a WDDM allocation and a release each time. Ported from
//! crossducking/RAZDA4A-XEN (4e6f7ed2e2, add7698bed, 6dcc320216; GPL-3.0),
//! whose runs measured the allocation's median fall from 16.3 to 0.69 ms
//! with the pool, and the worst freezes halve.
//!
//! When a buffer goes back: when the list's [`Deferred`] goes (the list is
//! reset, which is only after its last submission ran, or the list is
//! dropped), and only if nothing else holds it (one COM reference, ours;
//! the steps that name it are dropped first, the fix of 6dcc320216). It is
//! stamped with the submissions begun by then ([`retire`]'s count), and
//! handed out again only once all of those have finished: both the list's
//! lifetime and our fences say the card is done with it.
//!
//! The bounds: buffers are made at a size class (a power of two from
//! 64 KiB to 1 MiB, then whole MiB) up to [`MOST_ONE`]; bigger ones are made
//! at their size and never kept. Of one kind and class at most
//! [`CLASS_MOST`] buffers and a quarter of the cap; in all the cap
//! (`VICTORY_UPLOAD_POOL_MB`, 128; 64 on a PC of limited RAM; less with
//! `VICTORY_SPARES_BY_COMMIT=1` as commit runs short), half of it under
//! memory pressure and an eighth with commit critically short
//! ([`crate::residency`]). The sweep trims the pool to that every second,
//! and shedding (commit or RAM short) to [`SHED_FLOOR`].
//!
//! The memory [`card_steps`] lets the card fill (`VICTORY_CARD_STEPS=2`, a
//! custom heap the card can write) is of its own kind ([`Kind::Shared`]):
//! never handed out for upload memory, nor the other way round. Its buffer
//! between reading and writing is a list's of its own (`card_steps::POOL`),
//! never in this pool.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::*;

/// The memory a pooled buffer is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    /// The upload heap.
    Upload,
    /// The custom heap the card writes ([`Host::shared_buffer`], with
    /// [`card_steps`]).
    Shared,
}

/// The smallest class.
pub(super) const LEAST: u64 = 64 << 10;
/// The largest class kept.
pub(super) const MOST_ONE: u64 = 32 << 20;
/// The most buffers of one kind and class kept.
pub(super) const CLASS_MOST: usize = 64;
/// What shedding keeps (commit or RAM short, `shed_spares`).
pub(super) const SHED_FLOOR: u64 = 16 << 20;

/// The size class a buffer of `size` bytes is made at, if it is one the
/// pool keeps.
pub(super) fn class(size: u64) -> Option<u64> {
    let s = size.max(LEAST);
    let c = if s <= 1 << 20 {
        s.next_power_of_two()
    } else {
        s.next_multiple_of(1 << 20)
    };
    (c <= MOST_ONE).then_some(c)
}

/// The cap now, of `cap` bytes: half of it under memory pressure, an eighth
/// with commit critically short.
pub(super) fn most_for(cap: u64, pressured: bool, critical: bool) -> u64 {
    if critical {
        cap / 8
    } else if pressured {
        cap / 2
    } else {
        cap
    }
}

struct Kept<T> {
    item: T,
    kind: Kind,
    class: u64,
    /// Handed out once the submissions up to this one have finished.
    after: u64,
}

/// Buffers no list holds, oldest first.
pub(super) struct Pool<T> {
    kept: Vec<Kept<T>>,
    bytes: u64,
}

impl<T> Pool<T> {
    pub(super) const fn new() -> Self {
        Pool {
            kept: Vec::new(),
            bytes: 0,
        }
    }

    /// A kept buffer of `kind` for `class` bytes, with `finished`
    /// submissions finished: the smallest of a class from `class` to twice
    /// it, the oldest of those; and its class.
    pub(super) fn take(&mut self, kind: Kind, class: u64, finished: u64) -> Option<(T, u64)> {
        let fits = |k: &Kept<T>| {
            k.kind == kind
                && k.after <= finished
                && k.class >= class
                && k.class <= class.saturating_mul(2)
        };
        let mut best: Option<usize> = None;
        for (i, k) in self.kept.iter().enumerate() {
            if fits(k) && best.is_none_or(|b| k.class < self.kept[b].class) {
                best = Some(i);
            }
        }
        let k = self.kept.remove(best?);
        self.bytes -= k.class;
        Some((k.item, k.class))
    }

    /// Keeps `item` (of `kind`, `class` bytes, in use until submission
    /// `after` has finished), unless that takes the pool past `most` bytes,
    /// its class past [`CLASS_MOST`] buffers or a quarter of `most` (one
    /// buffer at least), or the class is not one kept: then it comes back.
    pub(super) fn give(
        &mut self,
        item: T,
        kind: Kind,
        class: u64,
        after: u64,
        most: u64,
    ) -> Result<(), T> {
        if class > MOST_ONE || self.bytes + class > most {
            return Err(item);
        }
        let (count, bytes) = self
            .kept
            .iter()
            .filter(|k| k.kind == kind && k.class == class)
            .fold((0usize, 0u64), |(n, b), k| (n + 1, b + k.class));
        if count >= CLASS_MOST || (count > 0 && bytes + class > most / 4) {
            return Err(item);
        }
        self.bytes += class;
        self.kept.push(Kept {
            item,
            kind,
            class,
            after,
        });
        Ok(())
    }

    /// The oldest buffers past `most` bytes, taken out.
    pub(super) fn trim(&mut self, most: u64) -> Vec<T> {
        let mut n = 0;
        let mut bytes = self.bytes;
        while bytes > most && n < self.kept.len() {
            bytes -= self.kept[n].class;
            n += 1;
        }
        self.bytes = bytes;
        self.kept.drain(..n).map(|k| k.item).collect()
    }

    /// Buffers kept, and their bytes.
    pub(super) fn held(&self) -> (usize, u64) {
        (self.kept.len(), self.bytes)
    }
}

/// Whether the pool is used (`VICTORY_UPLOAD_POOL=1`; off by default). It
/// was on by default in 3ddabf7, whose two runs of 2026-11-29 (16:46, 16:55)
/// showed boats with stretched triangles and a white shirt drawn black as
/// their data loaded; nothing else new in that build reaches what uploads
/// carry, so it stays off until an A/B run clears or convicts it.
pub(super) fn on() -> bool {
    // (The tests exercise it, as they did while it was on by default.)
    if cfg!(test) {
        return true;
    }
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_UPLOAD_POOL") {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_UPLOAD_POOL").is_some_and(|v| v == "1"))
}

/// The cap (`VICTORY_UPLOAD_POOL_MB`; 128, 64 on a PC of limited RAM), as
/// it is now ([`most_for`], [`crate::commit::spares_now`]).
pub(super) fn most() -> u64 {
    static CAP: OnceLock<Option<u64>> = OnceLock::new();
    let asked = *CAP.get_or_init(|| {
        std::env::var("VICTORY_UPLOAD_POOL_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(|mb| mb << 20)
    });
    let cap = asked.unwrap_or(if crate::residency::limited_host_ram() {
        64 << 20
    } else {
        128 << 20
    });
    let cap = crate::commit::spares_now(cap, SHED_FLOOR);
    most_for(
        cap,
        crate::residency::pressured(),
        crate::residency::critical_commit(),
    )
}

/// A pooled buffer: the resource and its persistent mapping.
pub(super) struct Pooled {
    pub(super) buffer: ID3D12Resource,
    pub(super) data: usize,
}

// SAFETY: a D3D12 resource (free-threaded) and its persistent mapping,
// written only by the list that holds the buffer.
unsafe impl Send for Pooled {}

static POOL: Mutex<Pool<Pooled>> = Mutex::new(Pool::new());

/// Since the last line: uploads served from the pool, buffers made, µs
/// making them, the longest, buffers given back and kept, let go.
static STATS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
const SERVED: usize = 0;
const MADE: usize = 1;
const MAKING_US: usize = 2;
const LONGEST_US: usize = 3;
const KEPT: usize = 4;
const LET_GO: usize = 5;

/// A kept buffer for `class` bytes of `kind`, free on the card now.
pub(super) fn take(kind: Kind, class: u64) -> Option<(Pooled, u64)> {
    let finished = FINISHED.load(Ordering::Acquire);
    let got = POOL
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take(kind, class, finished);
    if got.is_some() {
        STATS[SERVED].fetch_add(1, Relaxed);
    }
    got
}

/// A buffer was made for an upload, in `us` µs.
pub(super) fn made(us: u64) {
    STATS[MADE].fetch_add(1, Relaxed);
    STATS[MAKING_US].fetch_add(us, Relaxed);
    STATS[LONGEST_US].fetch_max(us, Relaxed);
}

/// An upload buffer a list held, given back when its [`Deferred`] goes.
pub(super) struct Held {
    pub(super) buffer: ID3D12Resource,
    pub(super) data: usize,
    /// The bytes it was made with.
    pub(super) size: u64,
    /// Its kind, if it may be kept (made at a class).
    pub(super) pool: Option<Kind>,
}

/// A list is done with `held` (its submissions have run): those the pool
/// may keep are kept, the rest let go outside the lock.
pub(super) fn give(held: Vec<Held>) {
    if !held.iter().any(|h| h.pool.is_some()) {
        return;
    }
    let on = on();
    let most = if on { most() } else { 0 };
    // Every submission begun now (and those the title has queued) is one
    // that may still read it ([`retire`]'s count).
    let after = STARTED.load(Ordering::Acquire) + crate::queue::queued();
    let mut gone = Vec::new();
    let (mut kept, mut let_go) = (0, 0);
    {
        let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        for h in held {
            let Some(kind) = h.pool else {
                gone.push(h.buffer);
                continue;
            };
            // Nothing else holds it: no slot, no step, no caller.
            if !on || references(&h.buffer) != 1 {
                let_go += 1;
                gone.push(h.buffer);
                continue;
            }
            match pool.give(
                Pooled {
                    buffer: h.buffer,
                    data: h.data,
                },
                kind,
                h.size,
                after,
                most,
            ) {
                Ok(()) => kept += 1,
                Err(p) => {
                    let_go += 1;
                    gone.push(p.buffer);
                }
            }
        }
    }
    STATS[KEPT].fetch_add(kept, Relaxed);
    STATS[LET_GO].fetch_add(let_go, Relaxed);
    drop(gone);
}

/// Trims the pool to `most` bytes: the bytes let go.
pub(super) fn trim(most: u64) -> u64 {
    let gone = {
        let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        let before = pool.held().1;
        let gone = pool.trim(most);
        (gone, before - pool.held().1)
    };
    gone.1
}

/// At the sweep: the pool to the cap of now (none while off).
pub(super) fn sweep() {
    trim(if on() { most() } else { 0 });
}

/// The 5 s line: uploads served from the pool against buffers made, the
/// time making them, and what the pool holds.
pub(super) fn line() {
    let s = STATS.each_ref().map(|a| a.swap(0, Relaxed));
    let (count, bytes) = POOL.lock().unwrap_or_else(|e| e.into_inner()).held();
    if s[SERVED] + s[MADE] + s[KEPT] + s[LET_GO] == 0 && count == 0 {
        return;
    }
    let ms = s[MAKING_US] as f64 / 1000.0;
    tracing::info!(
        "host lists' upload buffers in the last 5 s (VICTORY_UPLOAD_POOL {}): {} served from the pool, {} made new ({:.1} ms making \
         them, {:.3} ms each, the longest {:.2} ms); {} given back and kept, {} let go (held elsewhere, past the caps, or off); the pool \
         holds {} buffers, {:.1} MB of {} MB",
        if on() { "on" } else { "off" },
        s[SERVED],
        s[MADE],
        ms,
        if s[MADE] > 0 {
            ms / s[MADE] as f64
        } else {
            0.0
        },
        s[LONGEST_US] as f64 / 1000.0,
        s[KEPT],
        s[LET_GO],
        count,
        bytes as f64 / (1 << 20) as f64,
        most() >> 20,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const K: u64 = 1 << 10;
    const M: u64 = 1 << 20;

    #[test]
    fn sizes_go_to_their_class() {
        assert_eq!(class(0), Some(64 * K));
        assert_eq!(class(1), Some(64 * K));
        assert_eq!(class(64 * K), Some(64 * K));
        assert_eq!(class(64 * K + 1), Some(128 * K));
        assert_eq!(class(700 * K), Some(M));
        assert_eq!(class(M), Some(M));
        assert_eq!(class(M + 1), Some(2 * M));
        assert_eq!(class(5 * M + 3), Some(6 * M));
        assert_eq!(class(32 * M), Some(32 * M));
        assert_eq!(class(32 * M + 1), None);
    }

    #[test]
    fn a_buffer_is_handed_out_only_once_its_submissions_have_finished() {
        let mut pool = Pool::new();
        pool.give(1, Kind::Upload, 64 * K, 10, 128 * M).unwrap();
        assert!(pool.take(Kind::Upload, 64 * K, 9).is_none());
        assert_eq!(pool.held(), (1, 64 * K));
        assert_eq!(pool.take(Kind::Upload, 64 * K, 10), Some((1, 64 * K)));
        assert_eq!(pool.held(), (0, 0));
        assert!(pool.take(Kind::Upload, 64 * K, u64::MAX).is_none());
    }

    #[test]
    fn kinds_never_mix() {
        let mut pool = Pool::new();
        pool.give(1, Kind::Shared, M, 0, 128 * M).unwrap();
        assert!(pool.take(Kind::Upload, M, 0).is_none());
        pool.give(2, Kind::Upload, M, 0, 128 * M).unwrap();
        assert_eq!(pool.take(Kind::Upload, M, 0), Some((2, M)));
        assert_eq!(pool.take(Kind::Shared, M, 0), Some((1, M)));
    }

    #[test]
    fn the_smallest_fit_up_to_twice_the_class_is_taken() {
        let mut pool = Pool::new();
        pool.give(4, Kind::Upload, 4 * M, 0, 128 * M).unwrap();
        pool.give(1, Kind::Upload, M, 0, 128 * M).unwrap();
        pool.give(2, Kind::Upload, 2 * M, 0, 128 * M).unwrap();
        pool.give(22, Kind::Upload, 2 * M, 0, 128 * M).unwrap();
        // 1 MiB: itself; then 2 MiB fits 1 MiB, but 4 MiB is too big for it.
        assert_eq!(pool.take(Kind::Upload, M, 0), Some((1, M)));
        assert_eq!(pool.take(Kind::Upload, M, 0), Some((2, 2 * M)));
        assert_eq!(pool.take(Kind::Upload, M, 0), Some((22, 2 * M)));
        assert!(pool.take(Kind::Upload, M, 0).is_none());
        // Never a smaller one.
        assert!(pool.take(Kind::Upload, 8 * M, 0).is_none());
        assert_eq!(pool.take(Kind::Upload, 3 * M, 0), Some((4, 4 * M)));
        assert_eq!(pool.held(), (0, 0));
    }

    #[test]
    fn the_cap_in_all_is_kept() {
        let mut pool = Pool::new();
        // Classes apart, each within its quarter.
        pool.give(1, Kind::Upload, 8 * M, 0, 32 * M).unwrap();
        pool.give(2, Kind::Upload, 7 * M, 0, 32 * M).unwrap();
        pool.give(3, Kind::Upload, 6 * M, 0, 32 * M).unwrap();
        pool.give(4, Kind::Shared, 8 * M, 0, 32 * M).unwrap();
        assert_eq!(pool.held(), (4, 29 * M));
        assert_eq!(pool.give(5, Kind::Upload, 4 * M, 0, 32 * M), Err(5));
        assert_eq!(pool.give(6, Kind::Upload, 3 * M, 0, 32 * M), Ok(()));
        assert_eq!(pool.held(), (5, 32 * M));
        // Nothing kept with no room at all, and never a buffer past the
        // largest class.
        assert_eq!(Pool::new().give(7, Kind::Upload, 64 * K, 0, 0), Err(7));
        assert_eq!(
            Pool::new().give(8, Kind::Upload, 33 * M, 0, u64::MAX),
            Err(8)
        );
    }

    #[test]
    fn a_class_keeps_a_quarter_of_the_cap_and_so_many_buffers() {
        let mut pool = Pool::new();
        // A quarter of 16 MiB: four of 1 MiB, the fifth comes back.
        for i in 0..4 {
            pool.give(i, Kind::Upload, M, 0, 16 * M).unwrap();
        }
        assert_eq!(pool.give(4, Kind::Upload, M, 0, 16 * M), Err(4));
        // The other kind's class is its own.
        pool.give(5, Kind::Shared, M, 0, 16 * M).unwrap();
        // A class bigger than the quarter: one buffer.
        pool.give(6, Kind::Upload, 8 * M, 0, 16 * M).unwrap();
        assert_eq!(pool.give(7, Kind::Upload, 8 * M, 0, 32 * M), Err(7));
        // So many of a small class, whatever the cap.
        let mut pool = Pool::new();
        for i in 0..CLASS_MOST {
            pool.give(i, Kind::Upload, 64 * K, 0, u64::MAX).unwrap();
        }
        assert_eq!(
            pool.give(CLASS_MOST, Kind::Upload, 64 * K, 0, u64::MAX),
            Err(CLASS_MOST)
        );
        assert_eq!(pool.held(), (CLASS_MOST, CLASS_MOST as u64 * 64 * K));
    }

    #[test]
    fn trimming_lets_the_oldest_go_first() {
        let mut pool = Pool::new();
        pool.give(1, Kind::Upload, 4 * M, 0, 128 * M).unwrap();
        pool.give(2, Kind::Upload, 2 * M, 0, 128 * M).unwrap();
        pool.give(3, Kind::Shared, M, 0, 128 * M).unwrap();
        assert!(pool.trim(7 * M).is_empty());
        assert_eq!(pool.trim(3 * M), vec![1]);
        assert_eq!(pool.held(), (2, 3 * M));
        assert_eq!(pool.trim(M + 1), vec![2]);
        assert_eq!(pool.trim(0), vec![3]);
        assert_eq!(pool.held(), (0, 0));
        assert!(pool.trim(0).is_empty());
    }

    #[test]
    fn pressure_lowers_the_cap() {
        assert_eq!(most_for(128 * M, false, false), 128 * M);
        assert_eq!(most_for(128 * M, true, false), 64 * M);
        assert_eq!(most_for(128 * M, false, true), 16 * M);
        assert_eq!(most_for(128 * M, true, true), 16 * M);
    }

    /// With a card: a list's upload buffer, named by a step of the list
    /// (`Step::Fill` holding it, as with `VICTORY_CARD_STEPS=2`), goes back
    /// to the pool when the list is reset (the steps go first: 6dcc320216),
    /// and the next list that asks for the class takes it.
    #[test]
    fn a_reset_list_gives_its_upload_buffer_to_the_next() {
        let Some(host) = host() else {
            return;
        };
        // An odd class, which no other test asks for.
        let size = 23 * M + 12345;
        if !on() || most() < 2 * class(size).unwrap() {
            return;
        }
        let list = host.new_list().unwrap();
        let (buffer, data) = list.upload(host, size).unwrap();
        // SAFETY: a mapped buffer of at least `size` bytes.
        unsafe { std::ptr::write_bytes(data, 0x5a, size as usize) };
        list.deferred().copies.push(Step::Fill(
            0,
            0,
            0,
            Some(card_steps::FillTo::Buffer(buffer.clone())),
        ));
        let raw = buffer.as_raw() as usize;
        drop(buffer);
        list.close();
        list.reset();
        let held = |raw: usize| {
            POOL.lock()
                .unwrap()
                .kept
                .iter()
                .any(|k| k.item.buffer.as_raw() as usize == raw)
        };
        assert!(held(raw), "the buffer was let go, not kept");
        // Free once what had begun when it went back has finished (other
        // tests may be submitting meanwhile).
        let stamp = STARTED.load(Ordering::Acquire) + crate::queue::queued();
        let free = FINISHED.load(Ordering::Acquire) >= stamp;
        let other = host.new_list().unwrap();
        let (again, at) = other.upload(host, size - 7).unwrap();
        if free {
            assert_eq!(again.as_raw() as usize, raw);
            assert_eq!(at, data);
        }
        drop(again);
        other.close();
        other.reset();
    }
}
