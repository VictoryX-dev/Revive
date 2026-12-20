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
//!
//! **Concurrent misses.** A miss reserves the candidate heap's bytes
//! (`Counts::reserved`) under the mutex, counted with `kept`, before releasing
//! it to call `make` (ported from `larpcity/larp` #6433, GPL-3.0-or-later). A
//! burst of misses therefore cannot all pass [`may_grow`] with nothing counted
//! as in flight and commit heaps at once past the budget; the bytes committed
//! at once stay within it. The heap placed in now stays in place across `make`
//! while copies still hold it, so its tail can serve smaller concurrent copies.
//! A drained heap that cannot fit this request is retired before the budget
//! check, and retired heaps are always dropped outside the mutex.
//!
//! **Mirrored copies** (`VICTORYX_MIRROR_SLABS=1`, [`place_wb_l0`]). A small
//! copy of any other title buffer (under 1 MiB, in the PC's memory) is a
//! committed CPU-mapped buffer of its own, made on the recording thread
//! that first binds the buffer; an area change makes hundreds. With the
//! switch they are placed the same way in heaps of their own, of the very
//! memory such a buffer was made in (custom, CPU write-back, `L0`), by the
//! same rule: a range is never placed twice, so a copy starts zeroed, and
//! each copy holds its heap. A thread of its own (`vx-mirror-slabs`) makes
//! the next heap once the one placed in now is half full. Ported from
//! `larp-more-better/larp-more-better` `2f3d9c9` `copyslab.rs` (standing
//! write-back heaps for small mirrored copies, GPL-3.0-or-later), with our
//! placement rule in place of its reuse of zeroed ranges.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_CPU_PAGE_PROPERTY_WRITE_BACK, D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_CUSTOM, D3D12_HEAP_TYPE_DEFAULT, D3D12_MEMORY_POOL_L0,
    D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    D3D12_RESOURCE_STATE_COMMON, D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ID3D12Device, ID3D12Heap, ID3D12Resource,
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

/// The bytes of copies placed and alive, of the heaps that hold them (with
/// the one placed in now), and of the heaps being made now. A heap being made
/// has its bytes reserved under the slab mutex and counted alongside [`Self::kept`]
/// in the budget check, so a burst of concurrent misses cannot all pass
/// [`may_grow`] with nothing counted as in flight and commit heaps at once past
/// the budget.
#[derive(Default)]
struct Counts {
    live: AtomicU64,
    kept: AtomicU64,
    reserved: AtomicU64,
    /// Copies left to be committed on their own because one more heap
    /// would pass the bound ([`may_grow`]), since the last [`refusals`]
    /// (batch B5: measured before the bound is touched).
    refused: AtomicU64,
}

impl Counts {
    const fn new() -> Counts {
        Counts {
            live: AtomicU64::new(0),
            kept: AtomicU64::new(0),
            reserved: AtomicU64::new(0),
            refused: AtomicU64::new(0),
        }
    }
}

static COUNTS: Counts = Counts::new();

/// Accounts for a heap being made outside the slab mutex, including unwinding.
struct Reservation {
    counts: &'static Counts,
    heap: u64,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.counts.reserved.fetch_sub(self.heap, Relaxed);
    }
}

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

impl<H: Clone> Slabs<H> {
    /// Tries to place `bytes` (already aligned to `align`) in the current heap
    /// without making a new one.
    fn try_fit(&mut self, bytes: u64, align: u64) -> Option<(H, u64, Placed, u64)> {
        let counts = self.counts;
        let n = self.now.as_mut()?;
        let (at, end) = fit_aligned(n.next, bytes, align, n.size)?;
        n.next = end;
        counts.live.fetch_add(bytes, Relaxed);
        let placed = Placed {
            book: n.book.clone(),
            bytes,
        };
        Some((n.heap.clone(), at, placed, bytes))
    }
}

/// Places a copy of `size` bytes aligned to `align` in `slabs`, releasing the
/// mutex across `make` (`device.CreateHeap`) and across any retired/unused heap
/// drop so concurrent recording threads are never stalled by a kernel heap
/// creation (ported from `larpcity/larp` #6433, GPL-3.0-or-later, preserving
/// UMA heap/slack sizing and Tight Alignment support).
fn place_in<H: Clone>(
    slabs: &Mutex<Slabs<H>>,
    size: u64,
    align: u64,
    heap_size: u64,
    slack: u64,
    make: impl FnOnce() -> Option<H>,
) -> Option<(H, u64, Placed, u64)> {
    if size == 0 || size > LARGEST {
        return None;
    }
    let bytes = size.next_multiple_of(align);
    // Retired heap objects are always dropped after the slab mutex is released.
    let mut retired: Vec<H> = Vec::new();
    let (counts, reservation) = {
        let mut s = slabs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = s.try_fit(bytes, align) {
            return Some(hit);
        }
        // A drained current heap cannot serve this copy and must stop pinning its
        // budget before the pre-make check. Drop its Book under the lock so the
        // kept count reflects the freed heap, but defer the heap drop until after
        // the mutex is released.
        if s.now
            .as_ref()
            .is_some_and(|n| Arc::strong_count(&n.book) == 1)
            && let Some(now) = s.now.take()
        {
            let Now { heap, book, .. } = now;
            drop(book);
            retired.push(heap);
        }
        let pressure = s
            .counts
            .kept
            .load(Relaxed)
            .saturating_add(s.counts.reserved.load(Relaxed));
        if !may_grow(s.counts.live.load(Relaxed), pressure, bytes, heap_size, slack) {
            s.counts.refused.fetch_add(1, Relaxed);
            drop(s);
            drop(retired);
            return None;
        }
        s.counts.reserved.fetch_add(heap_size, Relaxed);
        (s.counts, Reservation { counts: s.counts, heap: heap_size })
    };
    // `make` runs unlocked; the reservation is released even if `make` panics.
    let heap = make();
    let mut s = slabs.lock().unwrap_or_else(|e| e.into_inner());
    drop(reservation);
    if let Some(hit) = s.try_fit(bytes, align) {
        drop(s);
        drop(heap);
        drop(retired);
        return Some(hit);
    }
    if s.now
        .as_ref()
        .is_some_and(|n| Arc::strong_count(&n.book) == 1)
        && let Some(now) = s.now.take()
    {
        let Now { heap: old, book, .. } = now;
        drop(book);
        retired.push(old);
    }
    if !may_grow(counts.live.load(Relaxed), counts.kept.load(Relaxed), bytes, heap_size, slack) {
        counts.refused.fetch_add(1, Relaxed);
        drop(s);
        drop(heap);
        drop(retired);
        return None;
    }
    let Some(heap) = heap else {
        drop(s);
        drop(retired);
        return None;
    };
    counts.kept.fetch_add(heap_size, Relaxed);
    let replaced = s.now.replace(Now {
        heap,
        size: heap_size,
        next: 0,
        book: Arc::new(Book { counts, heap: heap_size }),
    });
    let result = s.try_fit(bytes, align);
    drop(s);
    if let Some(now) = replaced {
        drop(now);
    }
    drop(retired);
    result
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
    let (heap_size, slack) = (heap_bytes(uma), slack_bytes(uma));
    let (heap, at, placed, width) = place_in(&SLABS, alloc_size, align, heap_size, slack, || make(heap_size))?;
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

/// Since the last call: copies committed on their own because one more
/// heap would pass the bound ([`may_grow`]), of memory the GPU owns and,
/// with `VICTORYX_MIRROR_SLABS`, mirrored copies (batch B5, for the release
/// line of copies made, `crate::shadow::makers_line`).
pub(crate) fn refusals() -> [u64; 2] {
    [&COUNTS, &WB_COUNTS].map(|c| c.refused.swap(0, Relaxed))
}

// batch B5: heaps of small mirrored copies (module comment, "Mirrored
// copies").

/// The bytes of a heap of mirrored copies: four of the largest. A copy kept
/// for long keeps its whole heap (a range is never placed twice), so these
/// are smaller than [`HEAP`]; `larp-more-better` uses 4 MiB too.
const WB_HEAP: u64 = 4 << 20;
/// What the heaps of mirrored copies kept may hold past twice the copies
/// alive.
const WB_SLACK: u64 = 16 << 20;

static WB_COUNTS: Counts = Counts::new();
static WB_SLABS: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs {
    counts: &WB_COUNTS,
    now: None,
});
/// The next heap of mirrored copies, made ahead by `vx-mirror-slabs`
/// ([`ask_ahead`]); taken by the next placement that needs a heap. It was
/// zeroed when it was made and nothing was placed in it.
static WB_READY: Mutex<Option<ID3D12Heap>> = Mutex::new(None);
/// Since the start: heaps of mirrored copies made, of them made ahead, and
/// heaps made ahead that a placement took.
static WB_HEAPS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The heaps of mirrored copies: [`Host::shared_buffer`]'s memory exactly
/// (custom, CPU write-back, the PC's memory, `L0`), so a placed copy is
/// read and written as the committed one it replaces.
///
/// [`Host::shared_buffer`]: crate::host::Host::shared_buffer
fn wb_properties() -> D3D12_HEAP_PROPERTIES {
    D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_CUSTOM,
        CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
        MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
        ..Default::default()
    }
}

/// A buffer of `size` bytes (under [`LARGEST`]) for a small mirrored copy,
/// placed in a heap of such copies and mapped for good: the buffer, its
/// mapping, and its place, kept with the copy. Laid out as
/// [`Host::shared_buffer`] makes one (a row-major buffer that shaders may
/// write, starting in the common state) in a range never placed before,
/// so still zeroed; it holds its heap. `None`: commit it as before.
///
/// [`Host::shared_buffer`]: crate::host::Host::shared_buffer
pub(crate) fn place_wb_l0(size: u64) -> Option<(ID3D12Resource, *mut u8, Placed)> {
    let host = crate::host::host()?;
    let device = &host.device;
    let (heap, at, placed, width) = place_in(&WB_SLABS, size, ALIGN, WB_HEAP, WB_SLACK, || {
        take_ready().or_else(|| make_wb(device))
    })?;
    // Past half of the heap placed in now: the next one is made ahead, so
    // the miss that fills this one finds it made.
    if at + width > WB_HEAP / 2 {
        ask_ahead();
    }
    let (buffer, data) = placed_wb_buffer(device, &heap, at, width)?;
    crate::poolheap::hold(&buffer, &heap).then_some((buffer, data, placed))
}

/// The heap made ahead, if there is one.
fn take_ready() -> Option<ID3D12Heap> {
    let heap = WB_READY.lock().unwrap_or_else(|e| e.into_inner()).take()?;
    WB_HEAPS[2].fetch_add(1, Relaxed);
    Some(heap)
}

/// A zeroed heap of mirrored copies, counted and named; `None` (said once)
/// where the device refuses it.
fn make_wb(device: &ID3D12Device) -> Option<ID3D12Heap> {
    crate::made::at("heap of mirrored copies", WB_HEAP);
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: WB_HEAP,
        Properties: wb_properties(),
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation.
    let made = unsafe { device.CreateHeap(&desc, &mut heap) };
    let Some(heap) = made.as_ref().ok().and(heap) else {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(error = ?made.err(), "host copies: no heap for small mirrored copies: each is made on its own (said once)")
        });
        return None;
    };
    crate::hostmem::heap(crate::hostmem::Pool::Copies, &heap);
    crate::residency::set_heap(device, &heap, crate::residency::Priority::Low);
    crate::host::name(&heap, || "host copies of small title buffers".to_owned());
    WB_HEAPS[0].fetch_add(1, Relaxed);
    Some(heap)
}

/// The placed buffer of `size` bytes at `at` of `heap`, and its mapping.
fn placed_wb_buffer(device: &ID3D12Device, heap: &ID3D12Heap, at: u64, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut buffer: Option<ID3D12Resource> = None;
    let mut data = std::ptr::null_mut();
    // SAFETY: a buffer placed in a live heap, in a range no other resource
    // was placed in, then mapped.
    let made = unsafe {
        device
            .CreatePlacedResource(heap, at, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut buffer)
            .and_then(|()| {
                let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                b.Map(0, None, Some(&mut data))
            })
    };
    match made {
        Ok(()) => Some((buffer?, data.cast())),
        Err(error) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(%error, size, "host copies: a small mirrored copy not placed: made on its own (said once)"));
            None
        }
    }
}

/// Wakes `vx-mirror-slabs` to make the next heap ([`make_ahead`]), unless
/// it is still at the last one.
fn ask_ahead() {
    use std::sync::mpsc::{SyncSender, sync_channel};
    static WORKER: std::sync::OnceLock<Option<Mutex<SyncSender<()>>>> = std::sync::OnceLock::new();
    if WB_READY.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
        return;
    }
    let worker = WORKER.get_or_init(|| {
        let (ask, asked) = sync_channel::<()>(1);
        std::thread::Builder::new()
            .name("vx-mirror-slabs".into())
            .spawn(move || {
                while asked.recv().is_ok() {
                    make_ahead();
                }
            })
            .ok()
            .map(|_| Mutex::new(ask))
    });
    if let Some(ask) = worker {
        // Full: the worker has an ask it has not taken yet.
        let _ = ask.lock().unwrap_or_else(|e| e.into_inner()).try_send(());
    }
}

/// On `vx-mirror-slabs`: the next heap of mirrored copies, made if none is
/// ready, the bound would let a placement make it ([`may_grow`]), and the
/// PC is not short of memory (`crate::host::host_ram_ok`).
fn make_ahead() {
    if WB_READY.lock().unwrap_or_else(|e| e.into_inner()).is_some() || !crate::host::host_ram_ok() {
        return;
    }
    let c = &WB_COUNTS;
    let pressure = c.kept.load(Relaxed).saturating_add(c.reserved.load(Relaxed));
    if !may_grow(c.live.load(Relaxed), pressure, 0, WB_HEAP, WB_SLACK) {
        return;
    }
    let Some(host) = crate::host::host() else { return };
    let Some(heap) = make_wb(&host.device) else { return };
    WB_HEAPS[1].fetch_add(1, Relaxed);
    let mut ready = WB_READY.lock().unwrap_or_else(|e| e.into_inner());
    if ready.is_none() {
        *ready = Some(heap);
    } else {
        drop(ready);
        drop(heap);
    }
}

/// Of mirrored copies' heaps, since the start: heaps made, of them made
/// ahead, those made ahead that a placement took; and now, the bytes of
/// copies placed and alive and of the heaps that hold them.
pub(crate) fn wb_counts() -> [u64; 5] {
    let [made, ahead, taken] = WB_HEAPS.each_ref().map(|c| c.load(Relaxed));
    [made, ahead, taken, WB_COUNTS.live.load(Relaxed), WB_COUNTS.kept.load(Relaxed)]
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
        let slabs = Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
        });
        let a = place_in(&slabs, 1, ALIGN, HEAP, SLACK, || Some(1)).unwrap();
        let b = place_in(&slabs, ALIGN + 1, ALIGN, HEAP, SLACK, || unreachable!()).unwrap();
        assert_eq!((a.0, a.1, b.0, b.1), (1, 0, 1, ALIGN));
        assert_eq!(
            (c.live.load(Relaxed), c.kept.load(Relaxed)),
            (3 * ALIGN, HEAP)
        );
        assert!(place_in(&slabs, LARGEST + 1, ALIGN, HEAP, SLACK, || unreachable!()).is_none());
        drop((a, b));
        assert_eq!(c.live.load(Relaxed), 0);
        // The heap placed in now is still kept.
        assert_eq!(c.kept.load(Relaxed), HEAP);
        slabs.lock().unwrap().now = None;
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    /// Places 200,000 copies of 64 KiB, the `n`th let go `life(n)` copies
    /// later (never for `None`), and checks after each that the heaps kept
    /// stay within twice the most copies alive so far, the slack and the
    /// heap being filled. Returns the copies placed, those left to commit,
    /// and the bytes of copies alive and of heaps kept at the end.
    fn churn(life: impl Fn(u32) -> Option<u32>) -> (u32, u32, u64, u64) {
        let c = counts();
        let slabs = Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
        });
        let mut alive: std::collections::BTreeMap<u32, Vec<Placed>> = Default::default();
        let mut forever = Vec::new();
        let (mut placed, mut committed, mut most) = (0, 0, 0);
        for n in 0..200_000u32 {
            alive.remove(&n);
            match place_in(&slabs, ALIGN, ALIGN, HEAP, SLACK, || Some(n)) {
                Some((_, _, p, _)) => {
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
        let slabs = Mutex::new(Slabs::<u32> { counts: c, now: None });
        let mut held = Vec::new();
        let mut heaps_made = 0u32;
        for _ in 0..4_000 {
            let (h, _, p, width) = place_in(&slabs, 1024, 256, HEAP, SLACK, || {
                heaps_made += 1;
                Some(heaps_made)
            })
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
    fn slabs_mutex_is_released_across_heap_creation_and_drop() {
        use std::sync::Weak;

        #[derive(Clone)]
        struct DropProbe {
            slabs: Weak<Mutex<Slabs<DropProbe>>>,
        }
        impl Drop for DropProbe {
            fn drop(&mut self) {
                if let Some(slabs) = self.slabs.upgrade() {
                    assert!(
                        slabs.try_lock().is_ok(),
                        "a retired heap must be dropped after releasing the SLABS mutex"
                    );
                }
            }
        }

        let c = counts();
        let slabs = Arc::new(Mutex::new(Slabs::<DropProbe> { counts: c, now: None }));
        let first = place_in(&slabs, LARGEST, ALIGN, HEAP, SLACK, || {
            assert!(slabs.try_lock().is_ok(), "SLABS mutex must not be held during CreateHeap");
            Some(DropProbe { slabs: Arc::downgrade(&slabs) })
        })
        .unwrap();
        let mut alive = vec![first.2];
        while slabs
            .lock()
            .unwrap()
            .now
            .as_ref()
            .is_some_and(|n| fit_aligned(n.next, LARGEST, ALIGN, HEAP).is_some())
        {
            alive.push(place_in(&slabs, LARGEST, ALIGN, HEAP, SLACK, || unreachable!()).unwrap().2);
        }
        // Trigger a heap miss and verify `make` and retired heap drops run unlocked.
        let second = place_in(&slabs, LARGEST, ALIGN, HEAP, SLACK, || {
            assert!(slabs.try_lock().is_ok(), "SLABS mutex must not be held during CreateHeap");
            Some(DropProbe { slabs: Arc::downgrade(&slabs) })
        })
        .unwrap();
        assert_eq!(second.1, 0);
        drop(alive);
        drop(second);
    }

    #[test]
    fn concurrent_heap_creation_reuses_winner_without_double_counting_kept() {
        let c = counts();
        let slabs = Mutex::new(Slabs::<u32> { counts: c, now: None });
        let mut winner_placed = None;
        let loser_placed = place_in(&slabs, ALIGN, ALIGN, HEAP, SLACK, || {
            winner_placed = place_in(&slabs, ALIGN, ALIGN, HEAP, SLACK, || Some(100));
            Some(200)
        })
        .unwrap();
        let winner_placed = winner_placed.unwrap();
        assert_eq!((winner_placed.0, winner_placed.1), (100, 0));
        assert_eq!((loser_placed.0, loser_placed.1), (100, ALIGN));
        assert_eq!(c.live.load(Relaxed), 2 * ALIGN);
        assert_eq!(c.kept.load(Relaxed), HEAP);
        assert_eq!(c.reserved.load(Relaxed), 0);
    }

    #[test]
    #[ignore = "microbenchmark: 8-thread concurrent slab misses (locked vs unlocked CreateHeap)"]
    fn bench_ownedslab_concurrent_misses() {
        use std::sync::Barrier;
        use std::time::{Duration, Instant};

        let threads = 8usize;
        // 1 thread misses and creates a 16 MiB heap (~1.5 ms kernel CreateHeap),
        // while 7 concurrent recording threads place small copies into the current heap's tail.
        let run_unlocked = || -> f64 {
            let c = counts();
            let slabs = Arc::new(Mutex::new(Slabs::<u32> { counts: c, now: None }));
            let mut held = Vec::new();
            // Fill 15 MiB of the 16 MiB heap, leaving 1 MiB tail (enough for small copies, not LARGEST+ALIGN).
            for _ in 0..15 {
                held.push(place_in(&slabs, LARGEST, ALIGN, HEAP, SLACK, || Some(1)).unwrap().2);
            }
            // Take 64 KiB so remaining is 15 * 64 KiB < LARGEST (1 MiB) -> large miss, small hits!
            held.push(place_in(&slabs, ALIGN, ALIGN, HEAP, SLACK, || unreachable!()).unwrap().2);
            let b = Arc::new(Barrier::new(threads));
            let mut hs = Vec::new();
            {
                let b = b.clone();
                let s = slabs.clone();
                hs.push(std::thread::spawn(move || {
                    b.wait();
                    let _ = place_in(&s, LARGEST, ALIGN, HEAP, SLACK, || {
                        std::thread::sleep(Duration::from_micros(1500));
                        Some(2)
                    });
                    0.0
                }));
            }
            for _ in 1..threads {
                let b = b.clone();
                let s = slabs.clone();
                hs.push(std::thread::spawn(move || {
                    b.wait();
                    std::thread::sleep(Duration::from_micros(100));
                    let t0 = Instant::now();
                    let _ = place_in(&s, ALIGN, ALIGN, HEAP, SLACK, || Some(3));
                    t0.elapsed().as_secs_f64() * 1e6
                }));
            }
            let mut waits: Vec<f64> = hs.into_iter().map(|h| h.join().unwrap()).skip(1).collect();
            waits.sort_by(|a, b| a.total_cmp(b));
            drop(held);
            waits[waits.len() / 2]
        };

        let run_locked = || -> f64 {
            let c = counts();
            let slabs = Arc::new(Mutex::new(Slabs::<u32> { counts: c, now: None }));
            let mut held = Vec::new();
            for _ in 0..15 {
                held.push(place_in(&slabs, LARGEST, ALIGN, HEAP, SLACK, || Some(1)).unwrap().2);
            }
            held.push(place_in(&slabs, ALIGN, ALIGN, HEAP, SLACK, || unreachable!()).unwrap().2);
            let b = Arc::new(Barrier::new(threads));
            let mut hs = Vec::new();
            {
                let b = b.clone();
                let s = slabs.clone();
                hs.push(std::thread::spawn(move || {
                    b.wait();
                    let _g = s.lock().unwrap();
                    std::thread::sleep(Duration::from_micros(1500));
                    0.0
                }));
            }
            for _ in 1..threads {
                let b = b.clone();
                let s = slabs.clone();
                hs.push(std::thread::spawn(move || {
                    b.wait();
                    std::thread::sleep(Duration::from_micros(100));
                    let t0 = Instant::now();
                    let _g = s.lock().unwrap();
                    t0.elapsed().as_secs_f64() * 1e6
                }));
            }
            let mut waits: Vec<f64> = hs.into_iter().map(|h| h.join().unwrap()).skip(1).collect();
            waits.sort_by(|a, b| a.total_cmp(b));
            drop(held);
            waits[waits.len() / 2]
        };

        let mut old_us = Vec::new();
        let mut new_us = Vec::new();
        for i in 0..10 {
            if i % 2 == 0 {
                old_us.push(run_locked());
                new_us.push(run_unlocked());
            } else {
                new_us.push(run_unlocked());
                old_us.push(run_locked());
            }
        }
        old_us.sort_by(|a, b| a.total_cmp(b));
        new_us.sort_by(|a, b| a.total_cmp(b));
        let om = old_us[old_us.len() / 2];
        let nm = new_us[new_us.len() / 2];
        println!(
            "ownedslab 7 sibling threads wait during 1.5 ms CreateHeap: locked={om:.1} us | unlocked={nm:.1} us | speedup={:.1}x",
            om / nm.max(0.01)
        );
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

#[cfg(test)]
mod wb_tests {
    use super::*;

    /// Copies kept for good past the bound: each one left to be committed
    /// is counted once as refused, and a refusal is not counted twice.
    #[test]
    fn copies_past_the_bound_are_counted_as_refused() {
        let c: &'static Counts = Box::leak(Box::default());
        let slabs = Mutex::new(Slabs::<u32> { counts: c, now: None });
        let (mut held, mut committed, mut heaps) = (Vec::new(), 0u64, 0u32);
        for _ in 0..4_096 {
            match place_in(&slabs, LARGEST, ALIGN, WB_HEAP, WB_SLACK, || {
                heaps += 1;
                Some(heaps)
            }) {
                Some((_, _, placed, _)) => held.push(placed),
                None => committed += 1,
            }
        }
        assert_eq!(committed, 0, "a bound of twice the alive copies never refuses copies kept alive");
        // A copy past a full heap with nothing alive and no slack is refused.
        let lone: &'static Counts = Box::leak(Box::default());
        let tight = Mutex::new(Slabs::<u32> { counts: lone, now: None });
        assert!(place_in(&tight, ALIGN, ALIGN, WB_HEAP, 0, || Some(1)).is_none());
        assert!(place_in(&tight, ALIGN, ALIGN, WB_HEAP, 0, || unreachable!()).is_none());
        assert_eq!(lone.refused.swap(0, Relaxed), 2);
        assert_eq!(c.refused.load(Relaxed), 0);
    }

    /// The largest copy fits a heap of mirrored copies four times, and a
    /// copy is placed in its own range: never twice, so it starts zeroed.
    #[test]
    fn mirrored_heaps_hold_four_of_the_largest_in_ranges_never_placed_twice() {
        const { assert!(4 * LARGEST <= WB_HEAP) };
        let c: &'static Counts = Box::leak(Box::default());
        let slabs = Mutex::new(Slabs::<u32> { counts: c, now: None });
        let mut ranges = Vec::new();
        for n in 0..64u32 {
            let (heap, at, placed, width) = place_in(&slabs, ALIGN + 1, ALIGN, WB_HEAP, WB_SLACK, || Some(n)).unwrap();
            ranges.push((heap, at, at + width));
            // Let go at once: its range is still not placed again.
            drop(placed);
        }
        ranges.sort();
        assert!(ranges.windows(2).all(|w| w[0].0 != w[1].0 || w[0].2 <= w[1].1), "{ranges:?}");
    }

    /// The heaps of mirrored copies are those of the committed buffer they
    /// replace (`Host::shared_buffer`): custom, CPU write-back, `L0`.
    #[test]
    fn mirrored_heaps_are_write_back_l0() {
        let p = wb_properties();
        assert_eq!(p.Type, D3D12_HEAP_TYPE_CUSTOM);
        assert_eq!(p.CPUPageProperty, D3D12_CPU_PAGE_PROPERTY_WRITE_BACK);
        assert_eq!(p.MemoryPoolPreference, D3D12_MEMORY_POOL_L0);
        assert_eq!((p.CreationNodeMask, p.VisibleNodeMask), (0, 0));
    }
}
