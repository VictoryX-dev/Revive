//! Host copies of memory the GPU owns outside the title's alias pool
//! (`crate::shadow`'s owned copies), placed in heaps shared by many.
//!
//! Each such copy was a committed buffer of its own. Making one is a call
//! into the kernel, 1 to 3 ms on an RTX 5060, on the title's render thread
//! that binds the view asking for it. A frame reset made about 210 of them
//! in one frame (190 to 370 ms of the reset's stall), and the world's entry
//! 2,320 (640 ms). Placing a buffer in a heap made already takes
//! microseconds.
//!
//! A copy is placed at the next free offset of the heap made last, and a
//! range is never placed twice: a heap is zeroed when it is made, so a copy
//! starts with zeroed bytes, as a committed buffer did. When a copy does not
//! fit, a new heap is made and the last one is let go here: each placed copy
//! holds its heap (`crate::poolheap::hold`), so a heap goes with the last
//! copy in it, after the card is done with that copy. A copy larger than
//! [`LARGEST`] is committed as before, and so is one whose heap or placement
//! the host refuses.
//!
//! **What heaps keep.** A copy that lives on keeps its whole heap, with the
//! ranges of copies gone before it. So the bytes of the copies alive
//! (`Counts::live`) and of the heaps they keep (`Counts::kept`) are
//! counted, and a heap is made only while the heaps kept, with it, stay
//! within twice the copies alive and [`SLACK`] ([`may_grow`]). Past that a
//! copy is committed on its own until copies are let go. So the heaps
//! kept never pass twice the most bytes of copies alive at once, the slack
//! and the heap being filled; a committed buffer each kept the bytes alive.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ID3D12Heap,
};

/// The bytes of a heap.
const HEAP: u64 = 16 << 20;
/// [`HEAP`] on a UMA host (the heap is system memory the PC also needs; ported
/// from neon-agi/tequila `3b383a4`, GPL-3.0-or-later).
const HEAP_UMA: u64 = 4 << 20;
/// The largest copy placed: one heap holds 16 of them at least (4 on UMA,
/// [`HEAP_UMA`]).
const LARGEST: u64 = 1 << 20;
/// A buffer's placement alignment.
const ALIGN: u64 = 1 << 16;
/// What the heaps kept may hold past twice the copies alive.
const SLACK: u64 = 64 << 20;
/// [`SLACK`] on a UMA host. Ported from neon-agi/tequila `3b383a4`
/// (GPL-3.0-or-later).
const SLACK_UMA: u64 = 16 << 20;

/// The bytes of a heap on a UMA host or not.
fn heap_bytes(uma: bool) -> u64 {
    if uma { HEAP_UMA } else { HEAP }
}

/// What the heaps kept may hold past twice the copies alive, on a UMA host or
/// not.
fn slack_bytes(uma: bool) -> u64 {
    if uma { SLACK_UMA } else { SLACK }
}

/// The bytes of copies placed and alive, and of the heaps that hold them
/// (with the one placed in now).
#[derive(Default)]
struct Counts {
    live: AtomicU64,
    kept: AtomicU64,
}

static COUNTS: Counts = Counts {
    live: AtomicU64::new(0),
    kept: AtomicU64::new(0),
};

/// A heap's share of `Counts::kept`, given back when the last copy in it
/// and the heap's turn as the one placed in are over.
struct Book {
    counts: &'static Counts,
    /// The heap's bytes as counted into `Counts::kept`, so they are given
    /// back as counted.
    heap: u64,
}

impl Drop for Book {
    fn drop(&mut self) {
        self.counts.kept.fetch_sub(self.heap, Relaxed);
    }
}

/// A copy's place: kept with the copy, it counts the copy's bytes as alive
/// and its heap as kept until the copy is let go.
pub(crate) struct Placed {
    book: Arc<Book>,
    bytes: u64,
}

impl Drop for Placed {
    fn drop(&mut self) {
        self.book.counts.live.fetch_sub(self.bytes, Relaxed);
    }
}

/// Where in a heap whose next free offset is `next` a buffer of `size`
/// bytes goes with placement alignment `align` (the offset, and the next
/// free one after it); `None` if it does not fit.
fn fit_aligned(next: u64, size: u64, align: u64, heap: u64) -> Option<(u64, u64)> {
    let at = next.checked_next_multiple_of(align)?;
    let end = at.checked_add(size.checked_next_multiple_of(align)?)?;
    (end <= heap).then_some((at, end))
}

#[cfg(test)]
fn fit(next: u64, size: u64) -> Option<(u64, u64)> {
    fit_aligned(next, size, ALIGN, HEAP)
}

/// Whether one more heap may be made for a copy of `size` bytes, with
/// `live` bytes of copies alive and `kept` bytes of heaps kept.
fn may_grow(live: u64, kept: u64, size: u64, heap: u64, slack: u64) -> bool {
    kept.saturating_add(heap)
        <= live
            .saturating_add(size)
            .saturating_mul(2)
            .saturating_add(slack)
}

/// The heap placed in now, and its next free offset.
struct Now<H> {
    heap: H,
    /// The bytes of `heap`.
    size: u64,
    next: u64,
    book: Arc<Book>,
}

/// The heaps copies are placed in, of `H` (a host heap; a stand-in in the
/// tests).
struct Slabs<H> {
    counts: &'static Counts,
    now: Option<Now<H>>,
}

/// What a placement gave: the heap, offset, lifetime guard, and aligned width
/// (`None`: commit on its own), plus any replaced heap to drop after unlocking
/// `SLABS` so an `ID3D12Heap` release never blocks other placements
/// (ported from `larpcity/larp` #6276, GPL-3.0-or-later).
struct Placing<H> {
    placed: Option<(H, u64, Placed, u64)>,
    gone: Option<H>,
}

impl<H: Clone> Slabs<H> {
    /// A heap and an offset in it, never placed before, for a buffer of
    /// `size` bytes aligned to `align`, made by `make` if the last does not
    /// hold it; no placement for a copy to commit on its own. A heap is `heap`
    /// bytes and the heaps kept may hold `slack` past twice the copies alive
    /// (both from [`heap_bytes`] and [`slack_bytes`], read once by the caller).
    fn place_aligned(
        &mut self,
        size: u64,
        align: u64,
        heap_size: u64,
        slack: u64,
        make: impl FnOnce() -> Option<H>,
    ) -> Placing<H> {
        let mut out = Placing { placed: None, gone: None };
        if size == 0 || size > LARGEST {
            return out;
        }
        let bytes = size.next_multiple_of(align);
        let counts = self.counts;
        if let Some(n) = self.now.as_mut()
            && let Some((at, end)) = fit_aligned(n.next, bytes, align, n.size)
        {
            n.next = end;
            counts.live.fetch_add(bytes, Relaxed);
            let placed = Placed {
                book: n.book.clone(),
                bytes,
            };
            out.placed = Some((n.heap.clone(), at, placed, bytes));
            return out;
        }
        // The last heap is let go here: the copies in it hold it. Its book
        // goes now (an atomic); the heap is dropped by the caller after unlock.
        out.gone = self.now.take().map(|n| n.heap);
        if !may_grow(counts.live.load(Relaxed), counts.kept.load(Relaxed), bytes, heap_size, slack) {
            return out;
        }
        let Some(heap) = make() else { return out };
        let Some((at, end)) = fit_aligned(0, bytes, align, heap_size) else { return out };
        counts.kept.fetch_add(heap_size, Relaxed);
        let book = Arc::new(Book { counts, heap: heap_size });
        counts.live.fetch_add(bytes, Relaxed);
        let placed = Placed {
            book: book.clone(),
            bytes,
        };
        self.now = Some(Now {
            heap: heap.clone(),
            size: heap_size,
            next: end,
            book,
        });
        out.placed = Some((heap, at, placed, bytes));
        out
    }

    #[cfg(test)]
    fn place(&mut self, size: u64, make: impl FnOnce() -> Option<H>) -> Option<(H, u64, Placed)> {
        let (h, at, p, _) = self.place_aligned(size, ALIGN, HEAP, SLACK, make).placed?;
        Some((h, at, p))
    }
}

static SLABS: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs {
    counts: &COUNTS,
    now: None,
});

/// A heap, offset, lifetime guard, aligned buffer width, and whether D3D12
/// Tight Alignment (`D3D12_RESOURCE_FLAG_USE_TIGHT_ALIGNMENT`) should be set
/// on the placed buffer; `None` for a copy to commit on its own.
pub(crate) fn place(size: u64) -> Option<(ID3D12Heap, u64, Placed, u64, bool)> {
    let host = crate::host::host()?;
    let (align, alloc_size, tight) = match crate::texheap::tight_buffer_align(&host.device) {
        Some(min_align) => {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Alignment: 0,
                Width: size.max(1),
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
                    | crate::texheap::D3D12_RESOURCE_FLAG_USE_TIGHT_ALIGNMENT,
            };
            // SAFETY: plain device query for a valid buffer description.
            let info = unsafe { host.device.GetResourceAllocationInfo(0, &[desc]) };
            if info.SizeInBytes != u64::MAX && info.Alignment > 0 && info.Alignment <= ALIGN {
                let a = info.Alignment.max(min_align);
                (a, info.SizeInBytes.max(size.max(1)), true)
            } else {
                (ALIGN, size, false)
            }
        }
        None => (ALIGN, size, false),
    };
    // The host exists here, so `uma_opt()` is settled for the run: the heap
    // made, counted and freed is one size.
    let uma = crate::host::uma_opt();
    let (heap, slack) = (heap_bytes(uma), slack_bytes(uma));
    let p = SLABS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .place_aligned(alloc_size, align, heap, slack, || make(heap));
    // Drop any replaced ID3D12Heap outside SLABS so driver release never stalls placements.
    drop(p.gone);
    let (heap, at, placed, width) = p.placed?;
    Some((heap, at, placed, width, tight))
}

fn make(heap_size: u64) -> Option<ID3D12Heap> {
    let host = crate::host::host()?;
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: heap_size,
        Properties: D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation.
    let made = unsafe { host.device.CreateHeap(&desc, &mut heap) };
    let Some(heap) = made.as_ref().ok().and(heap) else {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(error = ?made.err(), "host copies: no heap to place them in: each is made on its own (said once)")
        });
        return None;
    };
    crate::hostmem::heap(crate::hostmem::Pool::Copies, &heap);
    crate::residency::set_heap(&host.device, &heap, crate::residency::Priority::Elevated);
    crate::host::name(&heap, || "host copies of memory the GPU owns".to_owned());
    tracing::debug!(
        live_mb = COUNTS.live.load(Relaxed) >> 20,
        kept_mb = (COUNTS.kept.load(Relaxed) + heap_size) >> 20,
        "host copies: a heap made for copies of memory the GPU owns"
    );
    Some(heap)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts() -> &'static Counts {
        Box::leak(Box::default())
    }

    #[test]
    fn copies_are_placed_one_after_another_on_64_kib() {
        assert_eq!(fit(0, 1), Some((0, ALIGN)));
        assert_eq!(fit(ALIGN, 3 * ALIGN), Some((ALIGN, 4 * ALIGN)));
        assert_eq!(fit(ALIGN + 1, ALIGN), Some((2 * ALIGN, 3 * ALIGN)));
    }

    #[test]
    fn a_copy_that_does_not_fit_asks_for_a_new_heap() {
        assert_eq!(fit(HEAP - ALIGN, ALIGN), Some((HEAP - ALIGN, HEAP)));
        assert_eq!(fit(HEAP - ALIGN, ALIGN + 1), None);
        assert_eq!(fit(HEAP, 1), None);
        assert_eq!(fit(u64::MAX - 1, ALIGN), None);
    }

    #[test]
    fn the_largest_copy_fits_a_fresh_heap_many_times() {
        const { assert!(LARGEST <= HEAP / 16) };
        assert_eq!(fit(0, LARGEST), Some((0, LARGEST)));
    }

    #[test]
    fn copies_and_heaps_are_counted_until_let_go() {
        let c = counts();
        let mut slabs = Slabs::<u32> {
            counts: c,
            now: None,
        };
        let a = slabs.place(1, || Some(1)).unwrap();
        let b = slabs.place(ALIGN + 1, || unreachable!()).unwrap();
        assert_eq!((a.0, a.1, b.0, b.1), (1, 0, 1, ALIGN));
        assert_eq!(
            (c.live.load(Relaxed), c.kept.load(Relaxed)),
            (3 * ALIGN, HEAP)
        );
        assert!(slabs.place(LARGEST + 1, || unreachable!()).is_none());
        drop((a, b));
        assert_eq!(c.live.load(Relaxed), 0);
        // The heap placed in now is still kept.
        assert_eq!(c.kept.load(Relaxed), HEAP);
        slabs.now = None;
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    /// Places 200,000 copies of 64 KiB, the `n`th let go `life(n)` copies
    /// later (never for `None`), and checks after each that the heaps kept
    /// stay within twice the most copies alive so far, the slack and the
    /// heap being filled. Returns the copies placed, those left to commit,
    /// and the bytes of copies alive and of heaps kept at the end.
    fn churn(life: impl Fn(u32) -> Option<u32>) -> (u32, u32, u64, u64) {
        let c = counts();
        let mut slabs = Slabs::<u32> {
            counts: c,
            now: None,
        };
        let mut alive: std::collections::BTreeMap<u32, Vec<Placed>> = Default::default();
        let mut forever = Vec::new();
        let (mut placed, mut committed, mut most) = (0, 0, 0);
        for n in 0..200_000u32 {
            alive.remove(&n);
            match slabs.place(ALIGN, || Some(n)) {
                Some((_, _, p)) => {
                    placed += 1;
                    match life(n) {
                        Some(l) => alive.entry(n + l.max(1)).or_default().push(p),
                        None => forever.push(p),
                    }
                }
                None => committed += 1,
            }
            let (live, kept) = (c.live.load(Relaxed), c.kept.load(Relaxed));
            most = most.max(live);
            assert!(
                kept <= 2 * most + SLACK + HEAP,
                "kept {kept} most alive {most} at {n}"
            );
        }
        (
            placed,
            committed,
            c.live.load(Relaxed),
            c.kept.load(Relaxed),
        )
    }

    /// Copies let go after a few hundred others, as a frame's are: all are
    /// placed.
    #[test]
    fn short_lived_copies_are_all_placed() {
        let (placed, committed, _, kept) = churn(|n| Some(200 + n % 300));
        assert_eq!((placed, committed), (200_000, 0));
        // The copies of about two heaps alive at the end.
        assert!(kept <= 3 * HEAP, "kept {kept}");
    }

    /// Lifetimes from one copy to about 100,000, spread: the heaps kept stay
    /// within the bound, and every copy is placed or committed.
    #[test]
    fn staggered_lifetimes_stay_within_the_bound() {
        let (placed, committed, _, _) = churn(|n| Some(n.wrapping_mul(2_654_435_761) % 100_000));
        assert_eq!(placed + committed, 200_000);
    }

    /// One copy in seven kept for good pins every heap: past the bound the
    /// rest are committed on their own, and the heaps kept stay within it.
    #[test]
    fn copies_kept_for_good_fall_back_to_their_own_buffers() {
        let (placed, committed, _, _) = churn(|n| (n % 7 != 0).then_some(300));
        assert!(
            placed > 0 && committed > 0,
            "placed {placed} committed {committed}"
        );
    }

    #[test]
    fn tight_aligned_slab_packs_256_byte_buffers_densely() {
        let c = counts();
        let mut slabs = Slabs::<u32> { counts: c, now: None };
        let mut held = Vec::new();
        let mut heaps_made = 0u32;
        for _ in 0..4_000 {
            let (h, _, p, width) = slabs
                .place_aligned(1024, 256, HEAP, SLACK, || {
                    heaps_made += 1;
                    Some(heaps_made)
                })
                .placed
                .unwrap();
            assert_eq!(width, 1024);
            assert_eq!(h, 1, "4000 x 1 KiB tight-aligned buffers (~4 MiB) must fit in one 16 MiB heap");
            held.push(p);
        }
        assert_eq!(heaps_made, 1);
        assert_eq!(c.live.load(Relaxed), 4_000 * 1024);
        assert_eq!(c.kept.load(Relaxed), HEAP);
    }

    #[test]
    fn the_heap_let_go_is_handed_back_for_off_lock_drop() {
        let c = counts();
        let mut slabs = Slabs::<u32> { counts: c, now: None };
        let first = slabs.place_aligned(LARGEST, ALIGN, HEAP, SLACK, || Some(1));
        assert!(first.gone.is_none());
        let mut alive = vec![first.placed.unwrap().2];
        while slabs.now.as_ref().is_some_and(|n| fit_aligned(n.next, LARGEST, ALIGN, HEAP).is_some()) {
            alive.push(slabs.place_aligned(LARGEST, ALIGN, HEAP, SLACK, || unreachable!()).placed.unwrap().2);
        }
        let second = slabs.place_aligned(LARGEST, ALIGN, HEAP, SLACK, || Some(2));
        assert_eq!(second.gone, Some(1));
        assert_eq!(second.placed.as_ref().map(|p| (p.0, p.1)), Some((2, 0)));
        drop(alive);
        drop(second);
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_tight_alignment_vram_and_placement() {
        use std::time::Instant;
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_BARRIER_LAYOUT_UNDEFINED, D3D12_RESOURCE_DESC1,
            D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12CreateDevice, ID3D12Device, ID3D12Device10,
            ID3D12Resource,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
        use windows::core::Interface;

        let mut device: Option<ID3D12Device> = None;
        // SAFETY: standard D3D12 device creation for benchmark.
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.unwrap();
        let device = device.unwrap();
        let tight_align = crate::texheap::probe_tight_buffer_align(&device);

        // Simulate 4,000 realistic small-to-medium title buffers (512 B .. 8 KiB).
        let sizes: Vec<u64> = (0..4_000u64)
            .map(|i| 512 + ((i * 397) % 16) * 512)
            .collect();

        // 64 KiB placement VRAM footprint vs tight alignment footprint.
        let vram_64k: u64 = sizes.iter().map(|s| s.next_multiple_of(ALIGN)).sum();
        let align_tight = tight_align.unwrap_or(256);
        let vram_tight: u64 = sizes.iter().map(|s| s.next_multiple_of(align_tight)).sum();

        // Real D3D12 CreatePlacedResource2 verification if Tight Alignment is supported on this GPU.
        let mut placed_ok = 0usize;
        let mut placed_ms = 0.0f64;
        if let (Some(align), Ok(dev10)) = (tight_align, device.cast::<ID3D12Device10>()) {
            let desc = D3D12_HEAP_DESC {
                SizeInBytes: 32 << 20,
                Properties: D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_DEFAULT,
                    ..Default::default()
                },
                Alignment: 0,
                Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
            };
            let mut heap: Option<ID3D12Heap> = None;
            // SAFETY: valid default buffer heap.
            unsafe { device.CreateHeap(&desc, &mut heap) }.unwrap();
            let heap = heap.unwrap();
            let mut offset = 0u64;
            let mut kept: Vec<ID3D12Resource> = Vec::with_capacity(sizes.len());
            let t0 = Instant::now();
            for &sz in &sizes {
                let width = sz.next_multiple_of(align);
                let rdesc = D3D12_RESOURCE_DESC1 {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: width,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
                        | crate::texheap::D3D12_RESOURCE_FLAG_USE_TIGHT_ALIGNMENT,
                    ..Default::default()
                };
                let mut res: Option<ID3D12Resource> = None;
                // SAFETY: valid tight-aligned placed buffer in live heap.
                unsafe {
                    dev10.CreatePlacedResource2(
                        &heap,
                        offset,
                        &rdesc,
                        D3D12_BARRIER_LAYOUT_UNDEFINED,
                        None,
                        None,
                        &mut res,
                    )
                }
                .unwrap();
                kept.push(res.unwrap());
                offset += width;
                placed_ok += 1;
            }
            placed_ms = t0.elapsed().as_secs_f64() * 1e3;
        }

        eprintln!(
            "PR A1 Tight Alignment --release benchmark (4,000 buffers 0.5-8 KiB):\n\
             Hardware Tight Alignment support: {tight_align:?}\n\
             VRAM footprint: 64 KiB align = {:.2} MiB -> {align_tight} B align = {:.2} MiB ({:.1}x denser, saved {:.2} MiB)\n\
             Real D3D12 CreatePlacedResource2 tight-aligned buffers created: {placed_ok} in {placed_ms:.2} ms",
            vram_64k as f64 / (1024.0 * 1024.0),
            vram_tight as f64 / (1024.0 * 1024.0),
            vram_64k as f64 / vram_tight.max(1) as f64,
            (vram_64k - vram_tight) as f64 / (1024.0 * 1024.0),
        );
    }
}

#[cfg(test)]
mod uma_size_tests {
    use super::*;

    #[test]
    fn heaps_and_slack_are_smaller_on_uma_only() {
        assert_eq!((heap_bytes(true), slack_bytes(true)), (4 << 20, 16 << 20));
        assert_eq!((heap_bytes(false), slack_bytes(false)), (16 << 20, 64 << 20));
        // The largest copy still fits the small heap four times.
        assert!(LARGEST <= heap_bytes(true) / 4);
        assert!(LARGEST <= heap_bytes(false) / 16);
    }
}
