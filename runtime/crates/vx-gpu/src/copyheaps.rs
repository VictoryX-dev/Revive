//! The small host copies of `crate::shadow` packed into heaps they share.
//! Ported from MrEikka/jaxe (GPL-3.0-or-later).
//!
//! A copy of memory the GPU owns and a buffer object's copy (`Shadow`'s
//! `owned_copy` and `uploaded_copy`) are buffers of their bytes on 64 KiB,
//! most of them 64 KiB. Made committed, each takes an allocation of its own
//! on an AMD card of at least [`SLAB`] bytes: a Radeon Memory Visualizer
//! trace of a 6-minute drive (RX 6600 XT, 8 GB) had 5,770 such copies alive
//! in 256 KiB allocations each, 1.4 GB of the card's memory for 361 MB of
//! copies. Their pool counts them at 64 KiB (`crate::hostmem`), so the rest
//! was memory nothing named.
//!
//! Here a copy of up to [`MOST`] bytes is placed in a heap of [`SLAB`]
//! bytes of the card's memory, buffers only, from the heap's first byte up:
//! four copies of 64 KiB to a heap. A place is used once. The heap is new
//! and made zeroed, so a copy placed in it is zeroed as a committed one is,
//! with no clear. A heap a copy no longer fits into is let go here; each
//! copy placed in it holds it (private data), so it goes with the last of
//! them, and the pool counts it whole until then.
//!
//! Copies come and go by the thousand a minute, and a heap stays as long as
//! any of its copies: replaying the trace's copies, heaps of 256 KiB held
//! 421 MB at its end, of 1 MiB 530, of 16 MiB 1,264 (1,488 committed).
//!
//! Packing saves memory and nothing else, so it is for AMD cards under the
//! share line (`crate::cardmem::pack_copies`); elsewhere every copy uses
//! `ownedslab` or committed allocation as before. A copy that cannot be
//! placed falls back to committed allocation too.
//!
//! On a UMA host (`crate::host::wb_uploads`) copies the CPU maps for good
//! are packed the same way into heaps of their own memory, one being filled
//! per kind ([`buffer_wb_l0`], [`buffer_gpu_upload`]). So are those of a
//! discrete card written over a resizable BAR
//! (`crate::host::rebar_direct_uploads`), whichever its maker: `ownedslab`
//! has no CPU-mapped slabs, so each would be committed otherwise. Their bytes
//! are bounded where they are made (`crate::shadow`'s `REBAR_MOST`).
//!
//! A small stock of fresh slabs stands ready for each memory kind. Only
//! unused heaps enter the stock, so a title copy always starts zeroed.
//! Pressure drops the stock and invalidates any refill in the driver.
//! Adapted from Xiaohu's copyheaps.rs (GPL-3.0-or-later).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc;

use parking_lot::Mutex;

use windows::Win32::Graphics::Direct3D12::{ID3D12Heap, ID3D12Resource};

use crate::hostmem::Pool;

/// A heap's bytes: what an AMD driver gives a committed buffer of 64 KiB.
pub(crate) const SLAB: u64 = 256 << 10;
/// The largest copy packed. One of a whole heap's bytes saves nothing.
pub(crate) const MOST: u64 = SLAB - STEP;
/// The step a buffer is placed on in a heap
/// (`D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT`).
const STEP: u64 = 64 << 10;

/// Where the next copy goes in the heap being filled.
#[derive(Debug, Default)]
struct Cutter {
    used: u64,
}

impl Cutter {
    /// The offset of a copy of `size` bytes in the heap, from where the
    /// last copy ended; `None` where it does not fit (a new heap is due).
    fn cut(&mut self, size: u64) -> Option<u64> {
        // Bounded before rounding: a size near `u64::MAX` would overflow.
        if size > MOST {
            return None;
        }
        let size = size.max(1).next_multiple_of(STEP);
        let at = self.used;
        if at + size > SLAB {
            return None;
        }
        self.used = at + size;
        Some(at)
    }
}

/// Whether a copy of `size` bytes is one to pack. `MOST` is on a step, so a
/// size up to it stays up to it once rounded; nothing is rounded here, so a
/// size near `u64::MAX` cannot overflow.
fn packed(size: u64) -> bool {
    size <= MOST
}
const _: () = assert!(MOST % STEP == 0);

/// The heap being filled.
struct Filling {
    heap: ID3D12Heap,
    cutter: Cutter,
}

#[derive(Clone, Copy)]
#[repr(usize)]
enum Kind {
    Card,
    WbL0,
    GpuUpload,
}

impl Kind {
    const ALL: [Self; 3] = [Self::Card, Self::WbL0, Self::GpuUpload];

    fn limit(self) -> usize {
        match self {
            Self::Card => 8,
            Self::WbL0 | Self::GpuUpload => 2,
        }
    }

    /// Whether copies of this kind are packed: `by_card` as
    /// `crate::cardmem::pack_copies` says, and `GPU_UPLOAD` ones also with
    /// `rebar` (`crate::host::rebar_direct_uploads`), unless packing is
    /// switched off (`forced`, `REVIVE_PACK_COPIES`).
    fn packs(self, by_card: bool, forced: Option<bool>, rebar: impl FnOnce() -> bool) -> bool {
        by_card || (matches!(self, Self::GpuUpload) && forced != Some(false) && rebar())
    }

    fn pool(self) -> &'static CopyPool {
        &POOLS[self as usize]
    }

    fn make(self, host: &crate::host::Host) -> Option<ID3D12Heap> {
        let (heap, name) = match self {
            Self::Card => (host.buffer_heap(Pool::Copies, SLAB)?, "small host copies, a heap of them"),
            Self::WbL0 => (host.buffer_wb_l0_heap(Pool::Copies, SLAB)?, "small WB L0 host copies, a heap of them"),
            Self::GpuUpload => (host.buffer_gpu_upload_heap(Pool::Copies, SLAB)?, "small GPU_UPLOAD host copies, a heap of them"),
        };
        crate::host::name(&heap, || name.to_owned());
        if HEAPS.fetch_add(1, Relaxed) == 0 {
            tracing::info!(
                slab = SLAB,
                most = MOST,
                "host copies: copies of up to {} KiB packed into heaps of {} KiB of the card's memory they share \
                 (an AMD card with a budget under the pack line, copies written over a resizable BAR, or \
                 REVIVE_PACK_COPIES=1)",
                MOST >> 10,
                SLAB >> 10
            );
        }
        Some(heap)
    }
}

/// A stock contains only heaps that have never had a resource placed in
/// them. An epoch prevents an in-progress refill from undoing a trim.
struct Standing<H> {
    heaps: Vec<H>,
    epoch: u64,
}

impl<H> Standing<H> {
    const fn new() -> Self {
        Self { heaps: Vec::new(), epoch: 0 }
    }

    fn refill_epoch(&self, limit: usize) -> Option<u64> {
        (self.heaps.len() < limit).then_some(self.epoch)
    }

    fn insert(&mut self, heap: H, epoch: u64, limit: usize) -> Result<(), H> {
        if self.refill_epoch(limit) == Some(epoch) {
            self.heaps.push(heap);
            Ok(())
        } else {
            Err(heap)
        }
    }

    fn trim(&mut self) -> Vec<H> {
        self.epoch = self.epoch.wrapping_add(1);
        std::mem::take(&mut self.heaps)
    }
}

struct CopyPool {
    filling: Mutex<Option<Filling>>,
    making: Mutex<()>,
    standing: Mutex<Standing<ID3D12Heap>>,
}

impl CopyPool {
    const fn new() -> Self {
        Self { filling: Mutex::new(None), making: Mutex::new(()), standing: Mutex::new(Standing::new()) }
    }

    fn cut(&self, size: u64) -> Option<(ID3D12Heap, u64)> {
        let mut filling = self.filling.lock();
        let f = filling.as_mut()?;
        let offset = f.cutter.cut(size)?;
        Some((f.heap.clone(), offset))
    }
}

static POOLS: [CopyPool; 3] = [const { CopyPool::new() }; 3];
static PLACED: AtomicU64 = AtomicU64::new(0);
static HEAPS: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static REFILLS: AtomicU8 = AtomicU8::new(0);

/// Take solely unplaced slabs. The current slab and slabs owned by live
/// buffers remain on their normal ownership path. Drop outside each lock.
pub(crate) fn trim_standing() {
    for pool in &POOLS {
        let released = pool.standing.lock().trim();
        drop(released);
    }
}

fn refill(kind: Kind) {
    let Some(host) = crate::host::host_if_initialized() else { return };
    let pool = kind.pool();
    let limit = kind.limit();
    for _ in 0..limit {
        if crate::cardmem::above_watermark() {
            trim_standing();
            return;
        }
        let Some(epoch) = pool.standing.lock().refill_epoch(limit) else { return };
        let Some(heap) = kind.make(host) else { return };
        if crate::cardmem::above_watermark() {
            trim_standing();
            return;
        }
        // Keep the result until the lock is let go, including on rejection.
        let inserted = pool.standing.lock().insert(heap, epoch, limit);
        if inserted.is_err() {
            return;
        }
    }
}

fn refill_soon(kind: Kind) {
    static WORKER: OnceLock<Option<mpsc::SyncSender<()>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::Builder::new().name("vx-copy-heaps".into()).spawn(move || {
            while rx.recv().is_ok() {
                let pending = REFILLS.swap(0, Relaxed);
                for kind in Kind::ALL {
                    if pending & (1 << kind as usize) != 0 {
                        refill(kind);
                    }
                }
            }
        }).ok().map(|_| tx)
    });
    if let Some(worker) = worker {
        REFILLS.fetch_or(1 << kind as usize, Relaxed);
        let _ = worker.try_send(());
    }
}

fn place(kind: Kind, size: u64) -> Option<(ID3D12Heap, u64)> {
    let pool = kind.pool();
    if let Some(cut) = pool.cut(size) {
        return Some(cut);
    }
    // Serialize foreground makers without blocking cuts or pressure trims
    // on WDDM. A small cut may still fit in the old slab during creation.
    let making = pool.making.lock();
    if let Some(cut) = pool.cut(size) {
        return Some(cut);
    }
    let hold = crate::heaps::upload_heap_hold_enabled();
    let pressure = hold && crate::cardmem::above_watermark();
    if pressure {
        trim_standing();
    }
    let standby = if hold && !pressure { pool.standing.lock().heaps.pop() } else { None };
    let heap = standby.or_else(|| kind.make(crate::host::host()?))?;
    let mut cutter = Cutter::default();
    let offset = cutter.cut(size)?;
    let old = pool.filling.lock().replace(Filling { heap: heap.clone(), cutter });
    drop(making);
    if hold && !pressure {
        refill_soon(kind);
    }
    drop(old);
    Some((heap, offset))
}

/// Place a small copy in a fresh range of card memory where copy packing
/// is enabled. The caller falls back to a committed copy on failure.
pub(crate) fn buffer(size: u64, make: impl FnOnce(&ID3D12Heap, u64) -> Option<ID3D12Resource>) -> Option<ID3D12Resource> {
    buffer_in(Kind::Card, size, make)
}

/// Place a small CPU-mapped copy in a fresh write-back L0 range.
/// Mapped copy packing was ported from neon-agi/tequila 3b383a4.
pub(crate) fn buffer_wb_l0(
    size: u64,
    make: impl FnOnce(&ID3D12Heap, u64) -> Option<ID3D12Resource>,
) -> Option<ID3D12Resource> {
    buffer_in(Kind::WbL0, size, make)
}

/// Place a small CPU-mapped copy in a fresh GPU_UPLOAD range.
pub(crate) fn buffer_gpu_upload(
    size: u64,
    make: impl FnOnce(&ID3D12Heap, u64) -> Option<ID3D12Resource>,
) -> Option<ID3D12Resource> {
    buffer_in(Kind::GpuUpload, size, make)
}

fn buffer_in(
    kind: Kind,
    size: u64,
    make: impl FnOnce(&ID3D12Heap, u64) -> Option<ID3D12Resource>,
) -> Option<ID3D12Resource> {
    use crate::cardmem::{pack_copies, pack_copies_forced};
    if !packed(size)
        || !kind.packs(
            pack_copies(),
            pack_copies_forced(),
            crate::host::rebar_direct_uploads,
        )
    {
        return None;
    }
    let placed = place(kind, size).and_then(|(heap, offset)| make(&heap, offset).filter(|buffer| hold(buffer, &heap)));
    match placed {
        Some(_) => PLACED.fetch_add(1, Relaxed),
        None => REFUSED.fetch_add(1, Relaxed),
    };
    placed
}

/// Copies placed, heaps made and places refused, since the start (for the
/// copies' lines).
#[allow(dead_code)]
pub(crate) fn counts() -> [u64; 3] {
    [PLACED.load(Relaxed), HEAPS.load(Relaxed), REFUSED.load(Relaxed)]
}

/// `buffer`, placed in `heap`, holds it until the host destroys it.
/// `false` where it cannot be made to (said once): the caller lets the
/// buffer go and makes the copy committed.
fn hold(buffer: &ID3D12Resource, heap: &ID3D12Heap) -> bool {
    // {3C7B1E52-9A40-4F0D-8B6E-2D5A91C0F7A3}
    const KEY: windows::core::GUID = windows::core::GUID::from_u128(0x3c7b1e52_9a40_4f0d_8b6e_2d5a91c0f7a3);
    // SAFETY: a plain call on a live object; the host takes a reference of
    // its own to the heap and releases it when it destroys the buffer.
    match unsafe { buffer.SetPrivateDataInterface(&KEY, heap) } {
        Ok(()) => true,
        Err(e) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(
                    error = %e,
                    "host copies: a copy placed in a shared heap could not be made to hold it: made committed (said once)"
                )
            });
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Cutter, Kind, MOST, SLAB, Standing, packed};

    const K64: u64 = 64 << 10;

    #[test]
    fn four_copies_of_64_kib_fill_a_heap_and_a_fifth_needs_another() {
        let mut c = Cutter::default();
        assert_eq!(c.cut(K64), Some(0));
        assert_eq!(c.cut(K64), Some(K64));
        assert_eq!(c.cut(K64), Some(2 * K64));
        assert_eq!(c.cut(K64), Some(3 * K64));
        assert_eq!(c.cut(K64), None);
    }

    #[test]
    fn copies_are_placed_on_64_kib_and_never_past_the_heap() {
        let mut c = Cutter::default();
        // A copy's size is on 64 KiB; anything less takes a whole step.
        assert_eq!(c.cut(1), Some(0));
        assert_eq!(c.cut(K64 + 1), Some(K64));
        assert_eq!(c.cut(K64), Some(3 * K64));
        assert_eq!(c.cut(1), None);

        let mut c = Cutter::default();
        assert_eq!(c.cut(3 * K64), Some(0));
        assert_eq!(c.cut(2 * K64), None, "no room left: a new heap");
        assert_eq!(c.cut(K64), Some(3 * K64), "what fits still goes in");
        assert_eq!(c.cut(K64), None);
    }

    #[test]
    fn only_copies_smaller_than_a_heap_are_packed() {
        assert!(packed(0));
        assert!(packed(K64));
        assert!(packed(MOST));
        assert!(!packed(MOST + 1));
        assert!(!packed(SLAB));
        assert!(!packed(16 << 20));
        assert_eq!(Cutter::default().cut(SLAB), None);
    }

    #[test]
    fn sizes_near_the_largest_u64_are_refused_without_overflow() {
        // Rounding these up to 64 KiB would overflow (the second is the
        // first that does; the third is the last step below it).
        for size in [u64::MAX, u64::MAX - K64 + 2, u64::MAX - K64 + 1] {
            assert!(!packed(size), "{size:#x}");
            assert_eq!(Cutter::default().cut(size), None, "{size:#x}");
            let mut c = Cutter::default();
            assert_eq!(c.cut(K64), Some(0));
            assert_eq!(c.cut(size), None, "{size:#x}");
            assert_eq!(c.cut(K64), Some(K64), "a refused size leaves the heap as it was");
        }
    }

    #[test]
    fn only_gpu_upload_copies_are_packed_for_a_resizable_bar() {
        for kind in Kind::ALL {
            // The card's rule holds for every kind, and asks nothing more.
            assert!(kind.packs(true, None, || panic!("not asked")));
            assert!(!kind.packs(false, None, || false));
            // Switched off: committed, resizable BAR or not.
            assert!(!kind.packs(false, Some(false), || true));
        }
        assert!(Kind::GpuUpload.packs(false, None, || true));
        assert!(!Kind::Card.packs(false, None, || true));
        assert!(!Kind::WbL0.packs(false, None, || true));
    }

    #[test]
    fn pressure_discards_ready_slabs_and_rejects_a_refill_in_flight() {
        use parking_lot::Mutex;
        use std::{sync::mpsc, thread, time::Duration};

        let stock = Mutex::new(Standing::new());
        let old_epoch = stock.lock().refill_epoch(2).unwrap();
        assert_eq!(stock.lock().insert(1, old_epoch, 2), Ok(()));
        let (began, started) = mpsc::channel();
        let (finish, complete) = mpsc::channel();
        thread::scope(|s| {
            let stock = &stock;
            s.spawn(move || {
                let epoch = stock.lock().refill_epoch(2).unwrap();
                began.send(()).unwrap();
                complete.recv_timeout(Duration::from_secs(2)).unwrap();
                assert_eq!(stock.lock().insert(2, epoch, 2), Err(2));
            });
            started.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(stock.lock().trim(), [1]);
            finish.send(()).unwrap();
        });
        let mut stock = stock.lock();
        assert!(stock.heaps.is_empty());
        let epoch = stock.refill_epoch(2).unwrap();
        assert_eq!(stock.insert(3, epoch, 2), Ok(()));
        assert_eq!(stock.insert(4, epoch, 2), Ok(()));
        assert_eq!(stock.insert(5, epoch, 2), Err(5));
        assert_eq!(stock.heaps.pop(), Some(4));
        assert_eq!(stock.trim(), [3]);
    }

}
