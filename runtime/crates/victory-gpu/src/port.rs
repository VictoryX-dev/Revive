//! Renderer port #1: the title's 32-bit graphics heap as the card's own
//! memory (`VICTORY_PORT_CONSTANTS`, off by default).
//!
//! What the title does (game_scarlett_master.exe, the routine at image
//! +0x1e86440, reached at its start): one `XMemVirtualAlloc` of the five
//! sizes it is given together (kind 0x42000: a reservation of 64 KiB
//! pages, flags 7: graphics memory below 4 GiB, 185 MB at 0x34310000 in
//! every run so far), split into five placeholders (`VirtualFree` with
//! `MEM_PRESERVE_PLACEHOLDER`), each turned into graphics memory of its own
//! protection (`XMemVirtualAlloc`, kind 0x20406000, flags 0x27); then ONE
//! `XMemAllocatePhysicalPages` for all their pages and five
//! `XMemMapPhysicalPages`, in order, each from the next page of that one
//! array. `xmem` makes one section of all the pages, so the whole
//! reservation is one stretch of one section: views that follow one
//! another in memory and in the section alike. The title's 174 MB buffer at
//! 0x34e10000 (where its ring of constants lies, and what the skinning
//! passes write through one view of all of it) is in it; it is never
//! tile-mapped (`CopyPageMappings` maps the GPU heap's pages, not these).
//!
//! What the layer did with it: a host copy in the card's memory, the title's
//! writes found and sent up (17 MB a frame in ~600 pieces), what shaders
//! wrote fetched back and merged, and every constant buffer read out of it
//! (~6,000 fills a frame) either waited for flights or done on the card
//! from the copy.
//!
//! What is done here instead: the stretch is mapped once more, at an
//! address of ours (a view of the same section: the same physical pages),
//! and opened as a host heap there (`OpenExistingHeapFromAddress1`); title
//! buffers and windows of title memory in it are buffers placed in that
//! heap ([`crate::shadow::Shadow`]'s in-place form): the card reads and
//! writes the title's bytes where the title wrote them. Nothing is tracked,
//! sent up, fetched back or compared for it, and no compare or hash pass
//! of ours ever runs over it (they are for copies in the card's memory:
//! one such pass over memory shared with the PC removed the device on
//! another tree). No tile mapping is ever made into this heap (that removes
//! the device).
//!
//! Why our own view: a heap opened from an address holds the pages it was
//! opened on: the title could not unmap, decommit or protect them while it
//! stands. Opened on our view, the title's own views stay free to change.
//! When the title maps other pages at such an address, what is in place
//! there is let go (`crate::inplace::title_memory_freeing`) and the region
//! forgotten; the view of ours stays (shortcut: it is never unmapped, a
//! few hundred MB of address space at most).
//!
//! What it assumes: the CPU steps of ours that read this memory at
//! submission (fills of constant buffers, the title's buffer copies done on
//! the CPU) read what the title's CPU wrote, not what a submission still in
//! the air writes there: in place nothing tells the flights' writes, so
//! nothing waits for them. The title's constants are its CPU's; how many
//! such steps there are is on the frame-rate line ([`log`]).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows_sys::Win32::System::Memory as mem;

use crate::inplace::{Placed, cover, stretch};

const K64: u64 = 64 << 10;

/// The ported memory lies below this: the title's graphics memory for
/// 32-bit addresses, which only that heap is.
const LOW: u64 = 1 << 32;

/// The most bytes of one region: its pages are locked into the PC's memory
/// while the heap stands.
const MOST: u64 = 512 << 20;

/// `VICTORY_PORT_CONSTANTS`: `1` turns renderer port #1 on (title buffers
/// and windows of title memory in the title's 32-bit graphics memory, view
/// memory that is one stretch of a section, used in place); unset or
/// anything else: off, everything as before.
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // Read once, here: the switch of renderer port #1.
    *ON.get_or_init(|| std::env::var("VICTORY_PORT_CONSTANTS").is_ok_and(|v| v.trim() == "1"))
}

/// A stretch of title memory opened as a heap through a view of ours.
struct Region {
    start: u64,
    end: u64,
    heap: ID3D12Heap,
    /// Our view of the same pages, where the heap was opened: what the card
    /// reads of `start` lies here.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    view: usize,
}

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Region {}

static REGIONS: Mutex<Vec<Region>> = Mutex::new(Vec::new());

/// The lowest start and highest end of every region (both 0: none), for a
/// quick look on the paths that run thousands of times a frame.
static BOUNDS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Since the start: regions opened, their bytes; title buffers and windows
/// placed; refused because the memory is not one stretch of a section,
/// not committed, refused by the host; regions forgotten because the title
/// mapped other pages there. Then, since the last line: fills read out of
/// ported memory on the CPU, their bytes, buffer copies on the CPU that
/// touch it, their bytes.
static STATS: [AtomicU64; 13] = [const { AtomicU64::new(0) }; 13];

/// Whether `[at, at + len)` may be ported: in the title's 32-bit graphics
/// memory.
pub(crate) fn wanted(at: u64, len: u64) -> bool {
    on() && at.checked_add(len).is_some_and(|end| end <= LOW && len > 0)
}

/// Title memory `[start, start + len)` in place, if [`wanted`] and the
/// memory is one stretch of a section: a buffer placed in the region's
/// heap. `None` leaves the caller to do what it did before.
pub(crate) fn place_for(start: u64, len: u64, window: bool) -> Option<Placed> {
    if !wanted(start, len) {
        return None;
    }
    let host = crate::host::host()?;
    match place_in(&host.device, start, len) {
        Ok(placed) => {
            #[cfg(test)]
            crate::shadow::test_pause(6);
            crate::inplace::counted(window, len);
            let n = STATS[2].fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 32 || n.is_power_of_two() {
                tracing::info!(
                    start = format_args!("{start:#x}"),
                    len,
                    window,
                    "renderer port 1: title memory in place, read and written by the card where the title has it"
                );
            }
            Some(placed)
        }
        Err((at, why)) => {
            let n = STATS[at].fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 8 || n.is_power_of_two() {
                tracing::warn!(start = format_args!("{start:#x}"), len, window, why, "renderer port 1: title memory not in place, a copy as before");
            }
            None
        }
    }
}

/// Test only: regions opened, title buffers and windows placed, since the start.
#[cfg(test)]
pub(crate) fn test_counts() -> (u64, u64) {
    (STATS[0].load(Ordering::Relaxed), STATS[2].load(Ordering::Relaxed))
}

/// [`place_for`]'s work: the region holding the pages of `[start, start +
/// len)`, opened if none does, and a buffer placed in it. `Err` with the
/// statistic to count and why.
pub(crate) fn place_in(device: &ID3D12Device, start: u64, len: u64) -> Result<Placed, (usize, String)> {
    let at = start & !(K64 - 1);
    let end = (start + len.max(1)).next_multiple_of(K64);
    let mut regions = REGIONS.lock().unwrap_or_else(|e| e.into_inner());
    let i = match regions.iter().position(|r| r.start <= at && end <= r.end) {
        Some(i) => i,
        None => {
            let region = open_region(device, at, end)?;
            #[cfg(test)]
            crate::shadow::test_pause(7);
            regions.push(region);
            let n = regions.len() - 1;
            let r = &regions[n];
            STATS[0].fetch_add(1, Ordering::Relaxed);
            STATS[1].fetch_add(r.end - r.start, Ordering::Relaxed);
            bounds(&regions);
            n
        }
    };
    let region = &regions[i];
    let buffer = crate::inplace::place(device, &region.heap, at - region.start, end - at).map_err(|e| (6, format!("no buffer placed in the region: {e}")))?;
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() } + (start - at);
    Ok(Placed { buffer, heap: region.heap.clone(), gpu, bias: start - at })
}

/// Opens the stretch around `[at, end)` (64 KiB aligned) as a heap through
/// a view of ours of the same pages.
fn open_region(device: &ID3D12Device, at: u64, end: u64) -> Result<Region, (usize, String)> {
    let Some((first, bytes, section, offset)) = stretch(at as usize, (end - at) as usize) else {
        return Err((3, format!("not one stretch of a section: {:?}", cover(at as usize, (end - at) as usize))));
    };
    // The whole stretch, kept to what may be ported: the next buffer in it
    // finds the region made.
    let (mut first, mut bytes, mut offset) = (first as u64, bytes as u64, offset);
    if first < LOW && first + bytes > LOW {
        bytes = LOW.saturating_sub(first);
    }
    if bytes > MOST {
        // Only what was asked for.
        offset += at - first;
        (first, bytes) = (at, end - at);
    }
    if bytes > MOST {
        return Err((3, format!("{bytes:#x} bytes, over the most of a region")));
    }
    if first > at || first + bytes < end || offset % K64 != 0 {
        return Err((3, format!("the stretch {first:#x}+{bytes:#x} does not hold it")));
    }
    // SAFETY: the section of a view the title has; the runtime keeps its
    // handle open while a view of it is there, and the range is inside it.
    let view = unsafe { mem::MapViewOfFile(section as _, mem::FILE_MAP_WRITE, (offset >> 32) as u32, offset as u32, bytes as usize) }.Value as usize;
    if view == 0 {
        return Err((5, format!("no view of the stretch: {}", std::io::Error::last_os_error())));
    }
    let unmap = || {
        // SAFETY: our own view, nothing opened on it.
        unsafe { mem::UnmapViewOfFile(mem::MEMORY_MAPPED_VIEW_ADDRESS { Value: view as *mut _ }) };
    };
    if !committed(view, bytes as usize) {
        unmap();
        return Err((4, "pages of the stretch are not committed".to_owned()));
    }
    match crate::inplace::open(device, crate::inplace::From::Part(view, bytes as usize)) {
        Ok(heap) => {
            tracing::info!(
                start = format_args!("{first:#x}"),
                bytes,
                section = format_args!("{section:#x}"),
                offset = format_args!("{offset:#x}"),
                view = format_args!("{view:#x}"),
                "renderer port 1: a stretch of the title's graphics memory opened as a host heap through a view of ours"
            );
            // shortcut: the view stays mapped for good (the heap holds its
            // pages while anything names it).
            Ok(Region { start: first, end: first + bytes, heap, view })
        }
        Err(e) => {
            unmap();
            Err((5, format!("refused by the host: {e}")))
        }
    }
}

/// Whether every page of `[at, at + len)` is committed.
fn committed(at: usize, len: usize) -> bool {
    let mut here = at;
    while here < at + len {
        // SAFETY: plain data filled in by the query.
        let mut info: mem::MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        if unsafe { mem::VirtualQuery(here as *const _, &mut info, size_of_val(&info)) } == 0 || info.State != mem::MEM_COMMIT {
            return false;
        }
        here = (info.BaseAddress as usize).saturating_add(info.RegionSize);
    }
    true
}

fn bounds(regions: &[Region]) {
    let lo = regions.iter().map(|r| r.start).min().unwrap_or(0);
    let hi = regions.iter().map(|r| r.end).max().unwrap_or(0);
    BOUNDS[0].store(lo, Ordering::Relaxed);
    BOUNDS[1].store(hi, Ordering::Relaxed);
}

/// The title maps other pages at `[at, at + len)`: the regions over it are
/// forgotten (what is placed in them is let go by the caller).
pub(crate) fn forget(at: usize, len: usize) {
    let (at, end) = (at as u64, (at as u64).saturating_add(len as u64));
    if BOUNDS[1].load(Ordering::Relaxed) <= at || BOUNDS[0].load(Ordering::Relaxed) >= end {
        return;
    }
    let mut regions = REGIONS.lock().unwrap_or_else(|e| e.into_inner());
    let before = regions.len();
    regions.retain(|r| r.end <= at || r.start >= end);
    STATS[7].fetch_add((before - regions.len()) as u64, Ordering::Relaxed);
    bounds(&regions);
}

/// Diagnostics (`VICTORY_STALE_DRAWS`): where in our view of a region the
/// bytes the card reads for title memory `[at, at + len)` lie, if a region
/// holds all of it.
#[cfg(feature = "diagnostics")]
pub(crate) fn our_view_of(at: u64, len: u64) -> Option<usize> {
    let regions = REGIONS.lock().unwrap_or_else(|e| e.into_inner());
    let end = at.checked_add(len)?;
    regions.iter().find(|r| r.start <= at && end <= r.end).map(|r| r.view + (at - r.start) as usize)
}

/// Whether `[at, at + len)` touches ported memory (a quick look).
fn touches(at: usize, len: usize) -> bool {
    let hi = BOUNDS[1].load(Ordering::Relaxed);
    hi != 0 && (at as u64) < hi && (at as u64).saturating_add(len as u64) > BOUNDS[0].load(Ordering::Relaxed)
}

/// A fill of upload memory read `len` bytes at `src` on the CPU.
pub(crate) fn filled(src: usize, len: usize) {
    if touches(src, len) {
        STATS[9].fetch_add(1, Ordering::Relaxed);
        STATS[10].fetch_add(len as u64, Ordering::Relaxed);
    }
}

/// A title buffer copy was done on the CPU.
pub(crate) fn copied(dst: usize, src: usize, len: usize) {
    if touches(dst, len) || touches(src, len) {
        STATS[11].fetch_add(1, Ordering::Relaxed);
        STATS[12].fetch_add(len as u64, Ordering::Relaxed);
    }
}

/// For the frame-rate line: what is in place, and what of ours read or
/// wrote it on the CPU per frame.
pub(crate) fn log(frames: f64) {
    if !on() {
        return;
    }
    let s: Vec<u64> = STATS.iter().map(|s| s.load(Ordering::Relaxed)).collect();
    let per: Vec<f64> = STATS[9..].iter().map(|s| s.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    let missed = crate::shadow::placed_missed_counts();
    tracing::info!(
        "renderer port 1 (VICTORY_PORT_CONSTANTS=1): {} regions of the title's graphics memory in place ({} MB), {} title buffers and windows placed in them \
         (no host copy, nothing sent up or fetched back for them); per frame on the CPU: {:.0} fills read out of them ({:.1} KB), {:.1} buffer copies \
         touching them ({:.1} KB); since the start refused: {} not one stretch of a section, {} not committed, {} by the host, {} no buffer; {} regions \
         forgotten (other pages mapped there); in place and let go at a change of mapping that the bounded looks missed: {} since the start, \
         {:.2} a frame",
        s[0],
        s[1] >> 20,
        s[2],
        per[0],
        per[1] / 1024.0,
        per[2],
        per[3] / 1024.0,
        s[3],
        s[4],
        s[5],
        s[6],
        s[7],
        missed.0,
        missed.1 as f64 / frames,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only the title's 32-bit memory is asked for.
    #[test]
    fn only_memory_below_4_gib_is_wanted_with_the_switch() {
        // The switch is read once from the environment; tests do not set
        // it, so nothing is wanted.
        if !on() {
            assert!(!wanted(0x3431_0000, 0x1000));
        }
        let low = |at: u64, len: u64| at.checked_add(len).is_some_and(|end| end <= LOW && len > 0);
        assert!(low(0x34e1_0000, 0xae0_0000));
        assert!(!low(0xffff_0000, 0x2_0000));
        assert!(!low(0xe_1c80_0000, 0x1000));
        assert!(!low(u64::MAX, 2));
    }

    /// A stretch of a reserved section, mapped as `xmem` maps physical
    /// pages (views of consecutive pages in turn, committed), is opened
    /// through a view of ours: the card reads the bytes the title's views
    /// show, at the buffer's offset, and its writes show in them; a second
    /// buffer in the stretch is placed in the same region.
    #[test]
    fn warp_a_stretch_of_a_reserved_section_is_used_in_place_through_a_view_of_ours() {
        let _turn = crate::indirect::tests::warp_turn();
        let Some(device) = crate::inplace::tests::warp() else { return };
        if windows::core::Interface::cast::<ID3D12Device13>(&device).is_err() {
            return;
        }
        const K: usize = 64 << 10;
        // SAFETY (the whole test): the section, placeholder and views made
        // here.
        unsafe {
            let process = windows_sys::Win32::System::Threading::GetCurrentProcess();
            let section = mem::CreateFileMappingW(
                windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE,
                std::ptr::null(),
                mem::PAGE_READWRITE | mem::SEC_RESERVE,
                0,
                8 * K as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let hole = mem::VirtualAlloc2(process, std::ptr::null(), 8 * K, mem::MEM_RESERVE | mem::MEM_RESERVE_PLACEHOLDER, mem::PAGE_NOACCESS, std::ptr::null_mut(), 0)
                .cast::<u8>();
            assert!(!hole.is_null());
            // Two views, pages 0..3 and 3..8 of the section, in turn.
            mem::VirtualFree(hole.cast(), 3 * K, mem::MEM_RELEASE | mem::MEM_PRESERVE_PLACEHOLDER);
            let mut views = Vec::new();
            for (page, n) in [(0usize, 3usize), (3, 5)] {
                let view = mem::MapViewOfFile3(section, process, hole.add(page * K).cast(), (page * K) as u64, n * K, mem::MEM_REPLACE_PLACEHOLDER, mem::PAGE_READWRITE, std::ptr::null_mut(), 0);
                assert!(!view.Value.is_null(), "{}", std::io::Error::last_os_error());
                assert!(!mem::VirtualAlloc(view.Value, n * K, mem::MEM_COMMIT, mem::PAGE_READWRITE).is_null());
                crate::inplace::title_memory_view(view.Value as usize, n * K, section as usize, (page * K) as u64);
                views.push(view);
            }
            let base = hole as u64;
            let (start, len) = (base + K as u64 + 0x40, 5 * K as u64);
            let placed = place_in(&device, start, len).unwrap_or_else(|e| panic!("not placed: {e:?}"));
            assert_eq!(placed.bias, 0x40);
            let mut rig = crate::inplace::Rig::new(&device).unwrap();
            for (i, b) in std::slice::from_raw_parts_mut(start as *mut u8, len as usize).iter_mut().enumerate() {
                *b = (i * 7 + 3) as u8;
            }
            let got = rig.fetch(&placed.buffer, placed.bias, len as usize).unwrap();
            assert!(got == std::slice::from_raw_parts(start as *const u8, len as usize), "the card reads the title's bytes, across both views");
            rig.store(&placed.buffer, placed.bias + 3 * K as u64, &[0x5a; 256]).unwrap();
            assert!(std::slice::from_raw_parts((start + 3 * K as u64) as *const u8, 256).iter().all(|&b| b == 0x5a), "the card's write shows in the title's view");
            // Another buffer in the same stretch: the same region.
            let regions = REGIONS.lock().unwrap().len();
            let second = place_in(&device, base + 6 * K as u64, 100).unwrap_or_else(|e| panic!("not placed: {e:?}"));
            assert_eq!(REGIONS.lock().unwrap().len(), regions, "one region for the stretch");
            assert_eq!(second.bias, 0);
            // The title's views may change under the heap.
            drop((placed, second));
            forget(base as usize, 8 * K);
            for view in views {
                assert!(mem::UnmapViewOfFile2(process, view, mem::MEM_PRESERVE_PLACEHOLDER) != 0, "the title's own view can be unmapped");
            }
            crate::inplace::views_gone(base as usize, 8 * K);
            mem::VirtualFree(hole.cast(), 0, mem::MEM_RELEASE);
            mem::VirtualFree(hole.add(3 * K).cast(), 0, mem::MEM_RELEASE);
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }
    /// The title maps other pages over the top of memory that a
    /// copy in place holds, and the copy begins far below the change: a
    /// window longer than one 4 MiB cell (the windows' look starts one cell
    /// below the change), a title buffer with more than 256 others starting
    /// between it and the change (the buffers' look takes 256). The card
    /// still reads the old pages through the copy; it must be out of the
    /// tables, and the old looks must have missed both (counted).
    #[test]
    #[ignore = "D3D12 hardware fixture (the host's adapter): run alone"]
    fn c4_a_remap_lets_go_copies_in_place_that_begin_far_below() {
        let _turn = crate::indirect::tests::warp_turn();
        let host = crate::host::host().expect("D3D12 host");
        let device = host.device.clone();
        const M: usize = 1 << 20;
        const LEN: usize = 12 * M;
        const OLD: u8 = 0xa5;
        const NEW: u8 = 0x3c;
        // SAFETY (the whole test): the sections, placeholder and views made here.
        unsafe {
            let process = windows_sys::Win32::System::Threading::GetCurrentProcess();
            let section = |bytes: usize| {
                let s = mem::CreateFileMappingW(
                    windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE,
                    std::ptr::null(),
                    mem::PAGE_READWRITE | mem::SEC_RESERVE,
                    0,
                    bytes as u32,
                    std::ptr::null(),
                );
                assert!(!s.is_null());
                s
            };
            let (first, second) = (section(LEN), section(4 * M));
            let hole = mem::VirtualAlloc2(process, std::ptr::null(), LEN, mem::MEM_RESERVE | mem::MEM_RESERVE_PLACEHOLDER, mem::PAGE_NOACCESS, std::ptr::null_mut(), 0)
                .cast::<u8>();
            assert!(!hole.is_null());
            mem::VirtualFree(hole.cast(), 8 * M, mem::MEM_RELEASE | mem::MEM_PRESERVE_PLACEHOLDER);
            let map = |s, at: *mut u8, offset: usize, bytes: usize| {
                let view = mem::MapViewOfFile3(s, process, at.cast(), offset as u64, bytes, mem::MEM_REPLACE_PLACEHOLDER, mem::PAGE_READWRITE, std::ptr::null_mut(), 0);
                assert!(!view.Value.is_null(), "{}", std::io::Error::last_os_error());
                assert!(!mem::VirtualAlloc(view.Value, bytes, mem::MEM_COMMIT, mem::PAGE_READWRITE).is_null());
                crate::inplace::title_memory_view(view.Value as usize, bytes, s as usize, offset as u64);
                view
            };
            let low = map(first, hole, 0, 8 * M);
            let high = map(first, hole.add(8 * M), 8 * M, 4 * M);
            std::ptr::write_bytes(hole, OLD, LEN);
            let base = hole as u64;
            // The window and the title buffer, both all 12 MiB, in place.
            let window_placed = place_in(&device, base, LEN as u64).unwrap_or_else(|e| panic!("not placed: {e:?}"));
            let buffer_placed = place_in(&device, base, LEN as u64).unwrap_or_else(|e| panic!("not placed: {e:?}"));
            let (window_bias, buffer_bias) = (window_placed.bias, buffer_placed.bias);
            let window = crate::shadow::test_placed(window_placed, base, LEN as u64, true);
            let buffer = crate::shadow::test_placed(buffer_placed, base, LEN as u64, false);
            crate::inplace::counted(true, LEN as u64);
            crate::inplace::counted(false, LEN as u64);
            const RESOURCE: usize = 0xc4c4_0000;
            crate::shadow::test_publish_placed(&window, None);
            crate::shadow::test_publish_placed(&buffer, Some(RESOURCE));
            // 300 title buffers beginning above the big one, below the change's end.
            for i in 0..300usize {
                crate::shadow::register(RESOURCE + 1 + i, base + 0x1000 * (i as u64 + 1), 0x1000);
            }
            let mut rig = crate::inplace::Rig::new(&device).unwrap();
            let at = 8 * M as u64;
            let read = |rig: &mut crate::inplace::Rig, shadow: &crate::shadow::Shadow, bias: u64| rig.fetch(&shadow.buffer, bias + at, 256).unwrap();
            assert!(read(&mut rig, &window, window_bias).iter().all(|&b| b == OLD));
            let (missed_before, _) = crate::shadow::placed_missed_counts();
            // The title maps the second section's pages over the top 4 MiB,
            // as the runtime does: told first, then unmapped and mapped.
            crate::inplace::title_memory_freeing(hole as usize + 8 * M, 4 * M);
            assert!(mem::UnmapViewOfFile2(process, high, mem::MEM_PRESERVE_PLACEHOLDER) != 0);
            crate::inplace::views_gone(hole as usize + 8 * M, 4 * M);
            let _again = map(second, hole.add(8 * M), 0, 4 * M);
            std::ptr::write_bytes(hole.add(8 * M), NEW, 4 * M);
            // The card, through the copies, still reads the old pages.
            let stale = [read(&mut rig, &window, window_bias), read(&mut rig, &buffer, buffer_bias)];
            let old_through_copies = stale.iter().all(|got| got.iter().all(|&b| b == OLD));
            let served = [crate::shadow::test_served(&window, None), crate::shadow::test_served(&buffer, Some(RESOURCE))];
            let (missed_after, _) = crate::shadow::placed_missed_counts();
            eprintln!(
                "in-place fixture: after the remap the title shows {NEW:#x}, the copies in place read {} through the card; \
                 still served: window {}, title buffer {}; let go that the bounded looks missed: {}",
                if old_through_copies { "the old bytes" } else { "other bytes" },
                served[0],
                served[1],
                missed_after - missed_before,
            );
            for i in 0..300usize {
                crate::shadow::unregister(RESOURCE + 1 + i, base + 0x1000 * (i as u64 + 1));
            }
            crate::shadow::unregister(RESOURCE, base);
            assert!(old_through_copies, "the heap holds the pages it was opened on");
            assert_eq!(served, [false, false], "a copy in place over remapped memory is still served");
            assert_eq!(missed_after - missed_before, 2, "the bounded looks missed both");
            drop((window, buffer, rig));
            mem::UnmapViewOfFile2(process, low, mem::MEM_PRESERVE_PLACEHOLDER);
            let _ = mem::UnmapViewOfFile2(process, _again, mem::MEM_PRESERVE_PLACEHOLDER);
            crate::inplace::views_gone(hole as usize, LEN);
            mem::VirtualFree(hole.cast(), 0, mem::MEM_RELEASE);
            mem::VirtualFree(hole.add(8 * M).cast(), 0, mem::MEM_RELEASE);
            windows_sys::Win32::Foundation::CloseHandle(first);
            windows_sys::Win32::Foundation::CloseHandle(second);
        }
    }
    /// From review: a publisher of a copy in place
    /// paused where a change of mapping can come between (1, 2: after its
    /// table is unlocked; 3, 4: before it is locked, its ticket still
    /// there), for a 12 MiB window and for a title buffer behind 300 others;
    /// the change covers the top 4 MiB. The copy made before the change must
    /// not be served after it; the index ends as it began. The copies are
    /// made by a test hook (in place, over a small stretch of our own), the
    /// publishing is the runtime's own.
    #[test]
    #[ignore = "D3D12 hardware fixture (the host's adapter): run alone"]
    fn c4_a_change_of_mapping_racing_a_publication_is_not_missed() {
        use std::sync::{Arc, Mutex as StdMutex};
        let _turn = crate::indirect::tests::warp_turn();
        let host = crate::host::host().expect("D3D12 host");
        let device = host.device.clone();
        const K: usize = 64 << 10;
        const M: u64 = 1 << 20;
        // SAFETY (the whole test): the section, placeholder and view made here.
        unsafe {
            let process = windows_sys::Win32::System::Threading::GetCurrentProcess();
            let section = mem::CreateFileMappingW(
                windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE,
                std::ptr::null(),
                mem::PAGE_READWRITE | mem::SEC_RESERVE,
                0,
                K as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let view = mem::MapViewOfFile3(section, process, std::ptr::null_mut(), 0, K, 0, mem::PAGE_READWRITE, std::ptr::null_mut(), 0);
            assert!(!view.Value.is_null());
            assert!(!mem::VirtualAlloc(view.Value, K, mem::MEM_COMMIT, mem::PAGE_READWRITE).is_null());
            crate::inplace::title_memory_view(view.Value as usize, K, section as usize, 0);
            let one = place_in(&device, view.Value as u64, K as u64).unwrap_or_else(|e| panic!("not placed: {e:?}"));
            let made: Arc<StdMutex<Vec<Arc<crate::shadow::Shadow>>>> = Arc::default();
            {
                let made = made.clone();
                let (buffer, heap, gpu, bias) = (one.buffer.clone(), one.heap.clone(), one.gpu, one.bias);
                *crate::shadow::TEST_MAKE.lock().unwrap() = Some(Arc::new(move |start, len, window| {
                    let placed = crate::inplace::Placed { buffer: buffer.clone(), heap: heap.clone(), gpu, bias };
                    let shadow = crate::shadow::test_placed(placed, start, len, window);
                    made.lock().unwrap().push(shadow.clone());
                    Some(shadow)
                }));
            }
            crate::inplace::counted(true, 12 * M);
            let entries = crate::shadow::test_placed_entries();
            // Addresses no title uses: nothing reads them, the tables name them.
            const WINDOWS: u64 = 0x5c00_0000_0000;
            const BUFFERS: u64 = 0x5d00_0000_0000;
            const RESOURCE: usize = 0xc4c5_0000;
            crate::shadow::register(RESOURCE, BUFFERS, 12 * M);
            for i in 0..300usize {
                crate::shadow::register(RESOURCE + 1 + i, BUFFERS + 0x1000 * (i as u64 + 1), 0x1000);
            }
            let mut lines = Vec::new();
            for (point, window) in [(1u8, true), (3, true), (2, false), (4, false)] {
                let base = if window { WINDOWS } else { BUFFERS };
                made.lock().unwrap().clear();
                let (missed_before, _) = crate::shadow::placed_missed_counts();
                let (reached, go) = crate::shadow::test_pause_at(point);
                let publisher = std::thread::spawn(move || {
                    if window { crate::shadow::find_any(base, 12 * M) } else { crate::shadow::find(base, 12 * M) }
                });
                reached.recv_timeout(std::time::Duration::from_secs(10)).expect("the publisher reached its pause");
                crate::inplace::title_memory_freeing((base + 8 * M) as usize, (4 * M) as usize);
                go.send(()).unwrap();
                let got = publisher.join().unwrap().expect("a copy");
                let made_now = made.lock().unwrap().clone();
                let resource = (!window).then_some(RESOURCE);
                let first_served = crate::shadow::test_served(&made_now[0], resource);
                let (missed_after, _) = crate::shadow::placed_missed_counts();
                lines.push(format!(
                    "point {point} ({}): copies made {}, the one made before the change served after it: {first_served},                      the copy returned is the first: {}, let go that the bounded looks missed: {}",
                    if window { "12 MiB window" } else { "title buffer behind 300" },
                    made_now.len(),
                    Arc::ptr_eq(&got, &made_now[0]),
                    missed_after - missed_before,
                ));
                assert!(!first_served, "point {point}: a copy made before the change is served after it");
                // What is still served (a copy made after the change) goes,
                // as at a change over all of it.
                crate::inplace::title_memory_freeing(base as usize, (12 * M) as usize);
                assert!(made_now.iter().all(|c| !crate::shadow::test_served(c, resource)));
            }
            *crate::shadow::TEST_MAKE.lock().unwrap() = None;
            for i in 0..300usize {
                crate::shadow::unregister(RESOURCE + 1 + i, BUFFERS + 0x1000 * (i as u64 + 1));
            }
            crate::shadow::unregister(RESOURCE, BUFFERS);
            for line in &lines {
                eprintln!("in-place race fixture: {line}");
            }
            let left = crate::shadow::test_placed_entries();
            eprintln!("in-place race fixture: index entries {entries} before, {left} after");
            assert_eq!(left, entries, "the index keeps entries of copies that left their tables");
            drop(one);
            crate::inplace::views_gone(view.Value as usize, K);
            mem::UnmapViewOfFile(view);
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }
    /// A view of a fresh section of `bytes` below 4 GiB (where renderer port
    /// 1 places), committed and told of as title memory.
    unsafe fn low_view(bytes: usize) -> (windows_sys::Win32::Foundation::HANDLE, mem::MEMORY_MAPPED_VIEW_ADDRESS) {
        // SAFETY: the caller's.
        unsafe {
            let process = windows_sys::Win32::System::Threading::GetCurrentProcess();
            let section = mem::CreateFileMappingW(
                windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE,
                std::ptr::null(),
                mem::PAGE_READWRITE | mem::SEC_RESERVE,
                0,
                bytes as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let mut requirements = mem::MEM_ADDRESS_REQUIREMENTS {
                LowestStartingAddress: std::ptr::null_mut(),
                HighestEndingAddress: (LOW as usize - 1) as *mut _,
                Alignment: 0,
            };
            let mut parameter = mem::MEM_EXTENDED_PARAMETER::default();
            parameter.Anonymous1._bitfield = mem::MemExtendedParameterAddressRequirements as u64;
            parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
            let view = mem::MapViewOfFile3(section, process, std::ptr::null(), 0, bytes, 0, mem::PAGE_READWRITE, &mut parameter, 1);
            assert!(!view.Value.is_null(), "{}", std::io::Error::last_os_error());
            assert!((view.Value as u64) + (bytes as u64) <= LOW);
            assert!(!mem::VirtualAlloc(view.Value, bytes, mem::MEM_COMMIT, mem::PAGE_READWRITE).is_null());
            crate::inplace::title_memory_view(view.Value as usize, bytes, section as usize, 0);
            (section, view)
        }
    }

    /// From review, point 1: the first copy in place
    /// of a title buffer, by the runtime's own path (`lookup`, renderer port
    /// 1), paused after its region is opened and before it is counted; then
    /// a change of mapping over it, with nothing in place counted. The copy
    /// placed before the change must not be served: it is placed again.
    #[test]
    #[ignore = "D3D12 hardware fixture (the host's adapter, VICTORY_PORT_CONSTANTS=1): run alone"]
    fn c4_a_change_of_mapping_before_the_first_placement_is_counted() {
        let _turn = crate::indirect::tests::warp_turn();
        assert!(on(), "VICTORY_PORT_CONSTANTS=1");
        assert_eq!(crate::inplace::test_in_place_now(), 0, "run alone: nothing in place before");
        const LEN: usize = 1 << 20;
        // SAFETY (the whole test): the section and view made here.
        unsafe {
            let (section, view) = low_view(LEN);
            let base = view.Value as u64;
            const RESOURCE: usize = 0xc4c6_0000;
            crate::shadow::register(RESOURCE, base, LEN as u64);
            let (regions_before, placed_before) = test_counts();
            let (reached, go) = crate::shadow::test_pause_at(6);
            let publisher = std::thread::spawn(move || crate::shadow::find(base, LEN as u64));
            reached.recv_timeout(std::time::Duration::from_secs(10)).expect("the publisher placed its copy");
            let counted_then = crate::inplace::test_in_place_now();
            crate::inplace::title_memory_freeing(base as usize, LEN);
            go.send(()).unwrap();
            let got = publisher.join().unwrap().expect("a copy");
            let (regions, placed) = test_counts();
            let served = crate::shadow::test_served(&got, Some(RESOURCE));
            eprintln!(
                "in-place first placement: counted in place when the change came: {counted_then}; regions opened {}, copies placed {}; \
                 the copy returned is served: {served}",
                regions - regions_before,
                placed - placed_before
            );
            assert_eq!(counted_then, 0);
            assert!(served);
            assert_eq!(placed - placed_before, 2, "the copy placed before the change was served");
            assert_eq!(regions - regions_before, 2, "the region opened before the change was used again");
            crate::shadow::unregister(RESOURCE, base);
            drop(got);
            forget(base as usize, LEN);
            crate::inplace::views_gone(base as usize, LEN);
            mem::UnmapViewOfFile(view);
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }

    /// From review, point 2: a change of mapping
    /// paused after its look of the index; meanwhile the copy in place it
    /// found leaves (its buffer unregistered, the last owner dropped), the
    /// same buffer comes back and gets an ordinary copy at the same address
    /// (put where the old one lay: the allocator gave no address back in
    /// 200 000 tries here). The ordinary copy must stay.
    #[test]
    #[ignore = "D3D12 hardware fixture (the host's adapter): run alone"]
    fn c4_a_copy_at_a_reused_address_is_not_let_go() {
        let _turn = crate::indirect::tests::warp_turn();
        let host = crate::host::host().expect("D3D12 host");
        let device = host.device.clone();
        const K: usize = 64 << 10;
        const M: u64 = 1 << 20;
        // SAFETY (the whole test): the section and view made here.
        unsafe {
            let (section, view) = low_view(K);
            let one = place_in(&device, view.Value as u64, K as u64).unwrap_or_else(|e| panic!("not placed: {e:?}"));
            let (buffer, data) = host.shared_buffer(K as u64).expect("a buffer");
            // Addresses no title uses: nothing reads them, the tables name them.
            const BASE: u64 = 0x5e00_0000_0000;
            const RESOURCE: usize = 0xc4c7_0000;
            crate::shadow::register(RESOURCE, BASE, 12 * M);
            for i in 0..300usize {
                crate::shadow::register(RESOURCE + 1 + i, BASE + 0x1000 * (i as u64 + 1), 0x1000);
            }
            let first = crate::shadow::test_placed(Placed { buffer: one.buffer.clone(), heap: one.heap.clone(), gpu: one.gpu, bias: one.bias }, BASE, 12 * M, false);
            crate::inplace::counted(false, 12 * M);
            crate::shadow::test_publish_placed(&first, Some(RESOURCE));
            let (reached, go) = crate::shadow::test_pause_at(5);
            let changer = std::thread::spawn(|| crate::inplace::title_memory_freeing((BASE + 8 * M) as usize, (4 * M) as usize));
            reached.recv_timeout(std::time::Duration::from_secs(10)).expect("the change looked at the index");
            crate::shadow::unregister(RESOURCE, BASE);
            let old = std::sync::Arc::as_ptr(&first) as usize;
            let mut replacement = first;
            crate::shadow::register(RESOURCE, BASE, 12 * M);
            crate::shadow::test_reuse_as_ordinary(&mut replacement, buffer.clone(), data, BASE, 12 * M);
            assert_eq!(std::sync::Arc::as_ptr(&replacement) as usize, old);
            crate::shadow::test_publish_placed(&replacement, Some(RESOURCE));
            go.send(()).unwrap();
            changer.join().unwrap();
            let served = crate::shadow::test_served(&replacement, Some(RESOURCE));
            eprintln!("in-place reused address: the ordinary copy at the old copy's address still served after the change: {served}");
            assert!(served, "the change let go of a copy that took the address of the one it found");
            for i in 0..300usize {
                crate::shadow::unregister(RESOURCE + 1 + i, BASE + 0x1000 * (i as u64 + 1));
            }
            crate::shadow::unregister(RESOURCE, BASE);
            drop(replacement);
            drop(one);
            forget(view.Value as usize, K);
            crate::inplace::views_gone(view.Value as usize, K);
            mem::UnmapViewOfFile(view);
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }
    /// From review: views A and B of one section,
    /// side by side. A lookup of B opens the region over both and stops
    /// before keeping it; a change of A's mapping is told meanwhile (its
    /// first mark finds no ticket) and stops before the counts; B goes on and
    /// publishes; a lookup of A takes a new ticket, places in the region
    /// opened before the change and stops before its table; the change of A
    /// goes on (the bounds hold B alone); a change of B forgets the region.
    /// The copy of A placed in the region opened before A's change must not
    /// be published: A's lookup places again, in a region opened after.
    #[test]
    #[ignore = "D3D12 hardware fixture (the host's adapter, VICTORY_PORT_CONSTANTS=1): run alone"]
    fn c4_a_lookup_between_the_marks_of_a_change_is_marked() {
        let _turn = crate::indirect::tests::warp_turn();
        assert!(on(), "VICTORY_PORT_CONSTANTS=1");
        assert_eq!(crate::inplace::test_in_place_now(), 0, "run alone: nothing in place before");
        const K: usize = 64 << 10;
        const WAIT: std::time::Duration = std::time::Duration::from_secs(10);
        // SAFETY (the whole test): the section and view made here.
        unsafe {
            let (section, view) = low_view(2 * K);
            let a = view.Value as u64;
            let b = a + K as u64;
            const RESOURCE: usize = 0xc4c9_0000;
            crate::shadow::register(RESOURCE, a, K as u64);
            crate::shadow::register(RESOURCE + 1, b, K as u64);
            let (regions_before, placed_before) = test_counts();
            let (opened, keep) = crate::shadow::test_pause_at(7);
            let of_b = std::thread::spawn(move || crate::shadow::find(b, K as u64));
            opened.recv_timeout(WAIT).expect("B's lookup opened the region");
            let (marked, count) = crate::shadow::test_pause_at(8);
            let change_a = std::thread::spawn(move || crate::inplace::title_memory_freeing(a as usize, K));
            marked.recv_timeout(WAIT).expect("A's change marked once");
            keep.send(()).unwrap();
            let copy_b = of_b.join().unwrap().expect("a copy of B");
            let (placed_a, publish_a) = crate::shadow::test_pause_at(4);
            let of_a = std::thread::spawn(move || crate::shadow::find(a, K as u64));
            placed_a.recv_timeout(WAIT).expect("A's lookup placed its copy");
            count.send(()).unwrap();
            change_a.join().unwrap();
            crate::inplace::title_memory_freeing(b as usize, K);
            publish_a.send(()).unwrap();
            let copy_a = of_a.join().unwrap().expect("a copy of A");
            let (regions, placed) = test_counts();
            let served = crate::shadow::test_served(&copy_a, Some(RESOURCE));
            eprintln!(
                "in-place between the marks: regions opened {}, copies placed {}; A's copy served: {served}",
                regions - regions_before,
                placed - placed_before
            );
            assert!(served);
            assert_eq!(regions - regions_before, 2, "A's copy in the region opened before A's change was published");
            assert_eq!(placed - placed_before, 3, "A's copy in the region opened before A's change was published");
            crate::shadow::unregister(RESOURCE, a);
            crate::shadow::unregister(RESOURCE + 1, b);
            drop((copy_a, copy_b));
            forget(a as usize, 2 * K);
            crate::inplace::views_gone(a as usize, 2 * K);
            mem::UnmapViewOfFile(view);
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }

    /// What the in-place part of one change-of-mapping notice
    /// (`inplace::title_memory_freeing`) costs, with the tables at the
    /// gameplay sessions' size (3 900 windows, 8 000 title buffers, 4 000 of
    /// them with a copy): (a) nothing in place, (b) one title buffer of 174 MB
    /// in place (the sessions), (c) that and 1 000 more copies in place
    /// among the notices. Notices of 64 KiB over the windows' span, none
    /// over a copy in place (as in the sessions: nothing in place let go).
    #[test]
    #[ignore = "cost fixture: run alone"]
    fn c4_cost_of_a_mapping_notice() {
        let _turn = crate::indirect::tests::warp_turn();
        let host = crate::host::host().expect("D3D12 host");
        let device = host.device.clone();
        const K: usize = 64 << 10;
        const M: u64 = 1 << 20;
        const BASE: u64 = 0x5a00_0000_0000;
        const WINDOWS: u64 = 3900;
        const BUFFERS: u64 = 8000;
        const RESOURCE: usize = 0xc4c8_0000;
        const NOTICES: usize = 20_000;
        // SAFETY (the whole test): the section and view made here.
        unsafe {
            let process = windows_sys::Win32::System::Threading::GetCurrentProcess();
            let section = mem::CreateFileMappingW(
                windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE,
                std::ptr::null(),
                mem::PAGE_READWRITE | mem::SEC_RESERVE,
                0,
                K as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let view = mem::MapViewOfFile3(section, process, std::ptr::null(), 0, K, 0, mem::PAGE_READWRITE, std::ptr::null_mut(), 0);
            assert!(!view.Value.is_null());
            assert!(!mem::VirtualAlloc(view.Value, K, mem::MEM_COMMIT, mem::PAGE_READWRITE).is_null());
            crate::inplace::title_memory_view(view.Value as usize, K, section as usize, 0);
            let one = place_in(&device, view.Value as u64, K as u64).unwrap_or_else(|e| panic!("not placed: {e:?}"));
            let (buffer, data) = host.shared_buffer(K as u64).expect("a buffer");
            let placed = |start: u64, len: u64| {
                crate::shadow::bench_placed(Placed { buffer: one.buffer.clone(), heap: one.heap.clone(), gpu: one.gpu, bias: one.bias }, start, len, false)
            };
            for i in 0..WINDOWS {
                crate::shadow::bench_put_window(crate::shadow::bench_ordinary(buffer.clone(), data, BASE + i * M, M));
            }
            for i in 0..BUFFERS {
                let start = BASE + i * (M / 2) + M / 4;
                let copy = (i % 2 == 0).then(|| crate::shadow::bench_ordinary(buffer.clone(), data, start, K as u64));
                crate::shadow::bench_put_buffer(RESOURCE + i as usize, start, K as u64, copy);
            }
            // Notices on even MiB only; copies in place (c) lie in odd ones.
            let mut seed = 0x9e37_79b9_7f4a_7c15u64;
            let notices: Vec<usize> = (0..NOTICES)
                .map(|_| {
                    seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                    let mib = (seed >> 33) % (WINDOWS / 2) * 2;
                    (BASE + mib * M + ((seed >> 20) % 16) * K as u64) as usize
                })
                .collect();
            let time = |name: &str| {
                let before = crate::shadow::bench_in_place();
                for &at in &notices {
                    crate::inplace::title_memory_freeing(at, K);
                }
                let mut runs: Vec<f64> = (0..7)
                    .map(|_| {
                        let t = std::time::Instant::now();
                        for &at in &notices {
                            crate::inplace::title_memory_freeing(at, K);
                        }
                        t.elapsed().as_nanos() as f64 / NOTICES as f64
                    })
                    .collect();
                runs.sort_by(f64::total_cmp);
                assert_eq!(crate::shadow::bench_in_place(), before, "a notice let go of a copy in place");
                eprintln!(
                    "in-place cost {name}: {:.0} ns a notice (median of 7 runs of {NOTICES}; fastest {:.0}, slowest {:.0}); copies in place {before}",
                    runs[3], runs[0], runs[6]
                );
            };
            time("(a) nothing in place");
            const BIG: u64 = 182_452_224;
            crate::shadow::bench_put_buffer(RESOURCE + BUFFERS as usize, BASE + 0x1_0000_0000, BIG, Some(placed(BASE + 0x1_0000_0000, BIG)));
            crate::inplace::counted(false, BIG);
            time("(b) one title buffer of 174 MB in place");
            for j in 0..1000u64 {
                let start = BASE + (2 * (j * (WINDOWS / 2) / 1000) + 1) * M + M / 2;
                crate::shadow::bench_put_buffer(RESOURCE + BUFFERS as usize + 1 + j as usize, start, K as u64, Some(placed(start, K as u64)));
                crate::inplace::counted(false, K as u64);
            }
            time("(c) and 1000 more in place among the notices");
            drop(crate::shadow::bench_clear());
            drop(one);
            crate::inplace::views_gone(view.Value as usize, K);
            mem::UnmapViewOfFile(view);
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }
}
