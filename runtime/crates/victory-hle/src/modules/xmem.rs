//! `xmem.dll`: console memory, served from host memory. The GPU side works
//! from CPU addresses (unified memory), so memory types and bandwidth
//! classes change nothing here; what constrains addresses (alignment,
//! 2 MiB pages, address-bit limits) is honoured.
#![allow(non_snake_case)]
// Title code calls these through its import table, passing pointers the real
// API would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::{Layout, alloc, dealloc};
use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_COMMITMENT_LIMIT, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, MEM_ADDRESS_REQUIREMENTS, MEM_COMMIT, MEM_EXTENDED_PARAMETER,
    MEM_PRESERVE_PLACEHOLDER, MEM_RELEASE, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE,
    MEM_RESERVE_PLACEHOLDER, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile3,
    MemExtendedParameterAddressRequirements, PAGE_NOACCESS, PAGE_READWRITE, SEC_COMMIT,
    SEC_RESERVE, UnmapViewOfFile2, VirtualAlloc, VirtualAlloc2, VirtualFree, VirtualQueryEx,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32GetPerformanceInfo, K32GetProcessMemoryInfo, PERFORMANCE_INFORMATION,
    PROCESS_MEMORY_COUNTERS,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use windows_sys::core::BOOL;

use crate::{HleModule, hle_export};

const MIB: usize = 1 << 20;

/// Whether we run under Wine (its ntdll exports `wine_get_version`).
pub(crate) fn on_wine() -> bool {
    static WINE: LazyLock<bool> = LazyLock::new(|| {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
        // SAFETY: plain lookups in ntdll, always loaded.
        unsafe {
            let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
            !ntdll.is_null() && GetProcAddress(ntdll, c"wine_get_version".as_ptr().cast()).is_some()
        }
    });
    *WINE
}

/// Standard memory the title has handed to the system.
static TRANSFERRED: AtomicUsize = AtomicUsize::new(0);

// Console additions to the host's flags.
/// 2 MiB pages; the host reads this bit as large pages, which need a
/// privilege.
const PAGES_2M: u32 = 0x2000_0000;
/// With `PAGES_2M`: 64 KiB pages; the host reads it as AWE memory.
const PAGES_64K_BIT: u32 = 0x40_0000;
const PAGES_64K: u32 = PAGES_2M | PAGES_64K_BIT;
/// The host's protection constants and `PAGE_GUARD`. Above them the console
/// adds GPU access bits (0x800-0x40000). Write-combining and uncached are
/// dropped too: our GPU side reads this memory through the CPU.
const HOST_PROTECTION: u32 = 0x1ff;
/// XMem flags of memory both processors reach: all of ours.
const GRAPHICS: u64 = 3;
/// XMem flag bit of 32-bit graphics memory.
const ADDRESS_32BIT: u64 = 4;
/// The host's write watching (not in windows-sys' memory module).
const MEM_WRITE_WATCH: u32 = 0x20_0000;

/// The addresses XMem `flags` allow, first and last: the low 4 GiB for
/// 32-bit memory; else from 4 GiB (kept for 32-bit requests, which the
/// title's big pools would otherwise crowd out) up to 46 down to 40 bits
/// from the field at bit 12, or 40 bits without one: the console keeps
/// title memory there, and its ray-tracing structures must be (
/// the title's BVH builder refuses one above; the title asks for its GPU heap
/// with no field). Decision 0001.
fn address_range(flags: u64) -> (usize, usize) {
    let bits = match (flags & ADDRESS_32BIT, flags >> 12 & 7) {
        (0, 0) => 40,
        (0, field) => 47 - field,
        _ => return (0, u32::MAX as usize),
    };
    (1 << 32, (1 << bits) - 1)
}

pub extern "system" fn XMemVirtualAlloc(
    base: *mut c_void,
    size: usize,
    kind: u32,
    flags: u64,
    protect: u32,
) -> *mut c_void {
    let (lowest, highest) = address_range(flags);
    let mut requirements = MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: lowest as *mut c_void,
        HighestEndingAddress: highest as *mut c_void,
        Alignment: if kind & (PAGES_2M | PAGES_64K_BIT) == PAGES_2M {
            2 * MIB
        } else {
            0
        },
    };
    let asked = protect;
    let large = kind & (PAGES_2M | PAGES_64K_BIT) == PAGES_2M;
    let mut protect = match protect & HOST_PROTECTION {
        0 => PAGE_NOACCESS,
        p => p,
    };
    // A reservation of 64 KiB pages takes physical pages later
    // (`XMemMapPhysicalPages`); on the host only a placeholder can.
    // shortcut: committing part of such a reservation later would fail
    // (the title's 23 calls never do); replace that part of the
    // placeholder then.
    let placeholder = kind & PAGES_64K == PAGES_64K && kind & MEM_COMMIT == 0;
    if placeholder {
        if kind & MEM_REPLACE_PLACEHOLDER != 0 {
            // Part of a placeholder the title split: it stays one.
            return base;
        }
        protect = PAGE_NOACCESS;
    }
    let mut kind = kind & !(PAGES_2M | PAGES_64K_BIT);
    if placeholder {
        kind |= MEM_RESERVE | MEM_RESERVE_PLACEHOLDER;
    }
    let mut parameter = MEM_EXTENDED_PARAMETER::default();
    parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
    parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
    // Address requirements apply to reservations at an address of our choice.
    let constrained = base.is_null();
    if constrained {
        kind |= MEM_RESERVE;
        // The GPU side copies only the pages the title wrote since its last
        // copy (`victory_gpu`, decision 0007); placeholders cannot be
        // watched (their physical-page views are copied whole).
        if kind & MEM_RESERVE_PLACEHOLDER == 0 {
            kind |= MEM_WRITE_WATCH;
        }
    }
    // SAFETY: the title's own arguments, cleaned of console bits; the
    // parameter points at `requirements`, which outlives the call.
    let at = unsafe {
        VirtualAlloc2(
            GetCurrentProcess(),
            base,
            size,
            kind,
            protect,
            if constrained {
                &mut parameter
            } else {
                std::ptr::null_mut()
            },
            constrained.into(),
        )
    };
    if at.is_null() {
        let error = std::io::Error::last_os_error();
        if kind & MEM_COMMIT != 0 {
            commit_refused(size, "virtual memory", error);
        } else {
            tracing::warn!(
                size,
                kind = format_args!("{kind:#x}"),
                flags = format_args!("{flags:#x}"),
                %error,
                "XMemVirtualAlloc refused"
            );
        }
    }
    if base.is_null() {
        tracing::debug!(
            size,
            kind = format_args!("{kind:#x}"),
            flags = format_args!("{flags:#x}"),
            at = format_args!("{at:p}"),
            "XMemVirtualAlloc"
        );
    }
    if !at.is_null() && !placeholder {
        victory_gpu::title_memory_allocated(at as usize, size);
        // Only a commit gives memory a texture may be waiting on.
        if kind & MEM_COMMIT != 0 {
            victory_gpu::title_memory_committed(at as usize, size);
        }
    }
    // (Grand Theft Auto VI asks for its 32-bit heap with kind 0x42000,
    // without the 64 KiB page bits: not `placeholder` above, though the host
    // makes a placeholder of it all the same.)
    if !at.is_null() && constrained && kind & MEM_COMMIT == 0 && flags & ADDRESS_32BIT != 0 {
        LOW_RESERVATIONS.lock().unwrap_or_else(|e| e.into_inner()).push((at as usize, size));
    }
    note_protection(asked, kind, flags, at as usize, size);
    // What it is, for `VICTORY_WC_NO_BACK` and `VICTORY_WC_STATS` (the newest
    // asked for an address holds; nothing is noted with neither set).
    if !at.is_null() {
        victory_gpu::title_memory_protection(at as usize, size, asked, kind, base.is_null());
    }
    // For the memory breakdown line: what each reservation is.
    if !at.is_null() && base.is_null() {
        victory_gpu::membreak::note_title_allocation(at as usize, size, asked, kind, large);
    }
    at
}

/// What the title asks its memory to be (the console's protection, with the
/// bits that say how each processor reaches it: 0x200 uncached, 0x400
/// write-combined, 0x800 and on the GPU's): said for the 1st, 2nd, 4th.. time of
/// each, with how much so far. (For placing it: memory the CPU reaches
/// uncached or write-combined is memory it does not read.)
fn note_protection(protect: u32, kind: u32, flags: u64, at: usize, size: usize) {
    type Seen = std::collections::HashMap<(u32, u32, u64), (u64, usize)>;
    static SEEN: std::sync::Mutex<Option<Seen>> = std::sync::Mutex::new(None);
    let (n, bytes) = {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let e = seen.get_or_insert_with(Default::default).entry((protect, kind, flags)).or_default();
        *e = (e.0 + 1, e.1 + size);
        *e
    };
    if n.is_power_of_two() {
        tracing::info!(
            "title memory asked for as protection {protect:#x}, kind {kind:#x}, flags {flags:#x}: {n} times, {} MB, last {at:#x}+{size:#x}",
            bytes >> 20
        );
    }
}

/// `MEMORY_BASIC_INFORMATION` (the console's first 0x30 bytes are the
/// same), then the XMem flags and tag.
#[repr(C)]
pub struct BasicInformation {
    host: MEMORY_BASIC_INFORMATION,
    flags: u64,
    tag_code: u32,
    tag: [u8; 4],
}

// shortcut: every committed page reports graphics memory and no tag, since
// all of it is GPU-reachable here (the title's BVH builder, the
// only caller, wants graphics memory); remember the flags of
// `XMemVirtualAlloc` regions if a title tells CPU-only memory apart.
pub extern "system" fn XMemVirtualQuery(
    process: HANDLE,
    address: *const c_void,
    out: *mut BasicInformation,
) -> BOOL {
    let size = size_of::<MEMORY_BASIC_INFORMATION>();
    // SAFETY: the title passes room for the whole structure; the host
    // fails on a null one.
    unsafe {
        if VirtualQueryEx(process, address, out.cast(), size) == 0 {
            return 0;
        }
        let info = &mut *out;
        info.flags = if info.host.State == MEM_COMMIT {
            GRAPHICS
        } else {
            0
        };
        info.tag_code = 0;
        info.tag = [0; 4];
    }
    1
}

// `XMemAlloc` attributes: alignment as log2 (5 bits at 24, 4 bytes and up
// from 2), then the memory type, then bit 33: a 32-bit address.
const ALIGNMENT_SHIFT: u64 = 24;
const ALLOC_32BIT: u64 = 1 << 33;
/// Our block header: the block's size and alignment, just below the
/// pointer handed out.
const HEADER: usize = 2 * size_of::<usize>();

fn layout(size: usize, attributes: u64) -> Option<Layout> {
    // An alignment of at least 16 leaves room for the header.
    let align = 1usize << (attributes >> ALIGNMENT_SHIFT & 0x1f).max(4);
    Layout::from_size_align(size.checked_add(align)?, align).ok()
}

type AllocRoutine = extern "system" fn(usize, u64) -> *mut c_void;
type FreeRoutine = extern "system" fn(*mut c_void, u64);

/// The allocation and free routines the title's exe exports as
/// `__XMemAllocationHooks__` (the title does): `XMemAlloc` and
/// `XMemFree` call them, for the title's own calls and its middleware's;
/// the `…Default` exports do not.
fn hooks() -> [usize; 2] {
    static AT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let at = match AT.get() {
        Some(&at) => at,
        // Looked up once the title is mapped, which is before it runs.
        None => match crate::runtime::main_image() {
            Some(base) => *AT.get_or_init(|| {
                use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
                // SAFETY: a mapped image and a NUL-terminated name.
                let at = unsafe {
                    GetProcAddress(base as _, c"__XMemAllocationHooks__".as_ptr().cast())
                }
                .map_or(0, |f| f as usize);
                tracing::info!(found = at != 0, "xmem allocation hooks");
                at
            }),
            None => 0,
        },
    };
    if at == 0 {
        return [0; 2];
    }
    // SAFETY: the export is two routine pointers.
    unsafe { (at as *const [usize; 2]).read() }
}

/// The title's general allocator, for middleware too: its hook if it has
/// one, else [`XMemAllocDefault`].
pub extern "system" fn XMemAlloc(size: usize, attributes: u64) -> *mut c_void {
    match hooks()[0] {
        0 => XMemAllocDefault(size, attributes),
        hook => {
            // SAFETY: the title's own routine of this type.
            let alloc: AllocRoutine = unsafe { std::mem::transmute(hook) };
            alloc(size, attributes)
        }
    }
}

/// See [`XMemAlloc`].
pub extern "system" fn XMemFree(address: *mut c_void, attributes: u64) {
    match hooks()[1] {
        0 => XMemFreeDefault(address, attributes),
        hook => {
            // SAFETY: the title's own routine of this type.
            let free: FreeRoutine = unsafe { std::mem::transmute(hook) };
            free(address, attributes)
        }
    }
}

/// The system allocator behind [`XMemAlloc`].
pub extern "system" fn XMemAllocDefault(size: usize, attributes: u64) -> *mut c_void {
    if attributes & ALLOC_32BIT != 0 {
        return XMemVirtualAlloc(
            std::ptr::null_mut(),
            size,
            MEM_RESERVE | MEM_COMMIT,
            GRAPHICS | ADDRESS_32BIT,
            PAGE_READWRITE,
        );
    }
    let Some(layout) = layout(size, attributes) else {
        return std::ptr::null_mut();
    };
    // shortcut: the host heap's addresses lie above 2^40, unlike the
    // console's; nothing seen builds ray-tracing structures in this memory
    // (the title uses its GPU heap). Sub-allocate from a
    // reservation below 2^40 if one does.
    // SAFETY: the layout has a non-zero size.
    let block = unsafe { alloc(layout) };
    if block.is_null() {
        tracing::warn!(size, "XMemAllocDefault: the host heap is out of memory");
        return block.cast();
    }
    // SAFETY: the block holds the alignment (at least the header) and then
    // `size` bytes.
    unsafe {
        let user = block.add(layout.align());
        user.sub(HEADER)
            .cast::<[usize; 2]>()
            .write([layout.size(), layout.align()]);
        user.cast()
    }
}

/// Frees what [`XMemAllocDefault`] returned, given the same attributes.
pub extern "system" fn XMemFreeDefault(address: *mut c_void, attributes: u64) {
    if address.is_null() {
        return;
    }
    // SAFETY: the address came from `XMemAlloc` with these attributes: a
    // whole reservation, or a header-prefixed block.
    unsafe {
        if attributes & ALLOC_32BIT != 0 {
            VirtualFree(address, 0, MEM_RELEASE);
            return;
        }
        let user = address.cast::<u8>();
        let [size, align] = user.sub(HEADER).cast::<[usize; 2]>().read();
        dealloc(
            user.sub(align),
            Layout::from_size_align_unchecked(size, align),
        );
    }
}

/// A retail console has no tools memory.
pub extern "system" fn XMemIsToolsMemAvailable() -> BOOL {
    0
}

// Physical pages: on the console, 64 KiB frames a title maps into its own
// reservations, at more than one address if it likes. Here an allocation is
// a pagefile-backed section (a large one several with `VICTORY_SECTION_MB`,
// [`section_pages`]), its pages are 64 KiB slices of them, and a mapping is
// a view of consecutive slices of one section in place of a host placeholder.

const PAGE: usize = 64 << 10;

struct Section {
    handle: HANDLE,
    pages: usize,
    /// A view of the whole section, kept ([`Section::window`]); 0 if the
    /// host gave none.
    window: std::sync::OnceLock<usize>,
    /// A bit per page: committed, as far as [`Section::window`] asked.
    committed: Box<[std::sync::atomic::AtomicU64]>,
    /// Bytes of it counted as locked in RAM (`VICTORY_LOCK_SECTIONS`): taken
    /// off the totals when it goes (its view and so its locks go with it).
    locked: AtomicUsize,
    /// A bit per page: locked through the kept whole view. A page is counted
    /// once, whichever lock took it (locks of one range overlap: window's
    /// and commit_shown's, and racing DirectStorage workers').
    locked_pages: Box<[std::sync::atomic::AtomicU64]>,
    /// The section itself, for the list of sections with pages locked
    /// ([`LOCKED_SECTIONS`]).
    me: std::sync::Weak<Section>,
}

impl Section {
    /// Where bytes of `n` pages from page `index` on can be written,
    /// whether or not the pages are mapped anywhere, committed.
    ///
    /// Every DirectStorage write mapped a view of its pages, committed it,
    /// faulted each of its 4 KiB pages in and unmapped it again, all of it
    /// under the process's one address-space lock, with 24 workers, the
    /// title's own mapping calls (about 100,000 views of one page) and our
    /// guards asking for the same lock. One view of the section, kept,
    /// costs that once per page.
    /// `VICTORY_SECTION_WINDOW=0`: a view for each write, as before.
    fn window(&self, index: usize, n: usize) -> Option<usize> {
        use std::sync::atomic::Ordering;
        static ON: LazyLock<bool> =
            LazyLock::new(|| std::env::var_os("VICTORY_SECTION_WINDOW").is_none_or(|v| v != "0"));
        if !*ON || index + n > self.pages {
            return None;
        }
        let base = self.whole();
        if base == 0 {
            return None;
        }
        let missing = |page: usize| self.committed[page / 64].load(Ordering::Acquire) >> (page % 64) & 1 == 0;
        let mut page = index;
        while page < index + n {
            if !missing(page) {
                page += 1;
                continue;
            }
            let run = (page..index + n).take_while(|&p| missing(p)).count();
            if run == 0 {
                continue; // another worker committed it meanwhile
            }
            if !commit(base + page * PAGE, run * PAGE) {
                return None;
            }
            let mut newly = 0u64;
            for p in page..page + run {
                if self.committed[p / 64].fetch_or(1 << (p % 64), Ordering::AcqRel) & 1 << (p % 64) == 0 {
                    newly += 1;
                }
            }
            victory_gpu::membreak::section_committed(newly * PAGE as u64);
            if newly > 0 && lock_sections() && lock_range(base + page * PAGE, run * PAGE) {
                self.counted_locked(page, run);
            }
            page += run;
        }
        Some(base + index * PAGE)
    }

    /// The kept view of the whole section ([`Section::window`]), made the
    /// first time; 0 if the host gives none.
    fn whole(&self) -> usize {
        use windows_sys::Win32::System::Memory::{FILE_MAP_WRITE, MapViewOfFile};
        *self.window.get_or_init(|| {
            // SAFETY: the whole of a section we own.
            let base = unsafe { MapViewOfFile(self.handle, FILE_MAP_WRITE, 0, 0, self.pages * PAGE) }.Value as usize;
            if base != 0 {
                victory_gpu::membreak::section_view(base, self.pages * PAGE);
            }
            base
        })
    }
}

impl Section {
    /// Pages `[first, first + n)` of this section are locked in RAM: those
    /// not locked before are counted here, in the totals and for the floor
    /// (`victory_gpu::note_locked`), with a line at every GiB.
    fn counted_locked(&self, first: usize, n: usize) {
        use std::sync::atomic::Ordering::Relaxed;
        let bytes = newly_set(&self.locked_pages, first, n.min(self.pages.saturating_sub(first))) * PAGE;
        if bytes == 0 {
            return;
        }
        if self.locked.fetch_add(bytes, Relaxed) == 0 {
            LOCKED_SECTIONS.lock().unwrap_or_else(|e| e.into_inner()).push(self.me.clone());
        }
        let before = LOCKED[0].fetch_add(bytes, Relaxed);
        victory_gpu::note_locked(bytes as u64);
        watch_free_for_locks();
        if before == 0 || (before >> 30) != ((before + bytes) >> 30) {
            tracing::info!(
                "section pages locked in RAM (VICTORY_LOCK_SECTIONS): {} MB, {} MB refused",
                (before + bytes) >> 20,
                LOCKED[1].load(Relaxed) >> 20
            );
        }
    }
}

impl Section {
    /// Commits the pages from `index` on that a view at `base` shows, unless
    /// all of them are ([`lean`]): committed for one view is for all.
    fn commit_shown(&self, index: usize, base: usize, len: usize) -> bool {
        use std::sync::atomic::Ordering;
        let pages = index..(index + len / PAGE).min(self.pages);
        let bit = |p: usize| (&self.committed[p / 64], 1 << (p % 64));
        let done = || {
            pages.clone().all(|p| {
                let (word, bit) = bit(p);
                word.load(Ordering::Acquire) & bit != 0
            })
        };
        if lean() && done() {
            return true;
        }
        if !counted(Call::Commit, || commit(base, len)) {
            return false;
        }
        let mut newly = 0u64;
        for p in pages.clone() {
            let (word, bit) = bit(p);
            if word.fetch_or(bit, Ordering::AcqRel) & bit == 0 {
                newly += 1;
            }
        }
        victory_gpu::membreak::section_committed(newly * PAGE as u64);
        // Locked through the kept whole view, not the title's (a lock is the
        // view's, and the title's views come and go).
        if newly > 0 && lock_sections() && !pages.is_empty() {
            let whole = self.whole();
            // (Every page of the range is locked now: those not locked
            // before are counted.)
            if whole != 0 && lock_range(whole + pages.start * PAGE, pages.len() * PAGE) {
                self.counted_locked(pages.start, pages.len());
            }
        }
        true
    }
}

// SAFETY: a section handle may be used from any thread.
unsafe impl Send for Section {}
// SAFETY: as above.
unsafe impl Sync for Section {}

impl Drop for Section {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Memory::UnmapViewOfFile;
        let committed: u64 = self.committed.iter().map(|w| u64::from(w.load(std::sync::atomic::Ordering::Relaxed).count_ones())).sum();
        victory_gpu::membreak::section_gone((self.pages * PAGE) as u64, committed * PAGE as u64);
        // What its bits say is locked (a lock racing a give-back can leave
        // `locked` above them).
        let locked: usize =
            self.locked_pages.iter().map(|w| w.load(std::sync::atomic::Ordering::Relaxed).count_ones() as usize).sum::<usize>() * PAGE;
        if locked > 0 {
            let _ = LOCKED[0].fetch_update(std::sync::atomic::Ordering::Relaxed, std::sync::atomic::Ordering::Relaxed, |l| Some(l.saturating_sub(locked)));
            victory_gpu::note_unlocked(locked as u64);
        }
        if let Some(&base) = self.window.get()
            && base != 0
        {
            victory_gpu::membreak::section_view(base, 0);
            // SAFETY: our view; whoever writes through it holds the section.
            unsafe {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: base as *mut c_void,
                })
            };
        }
        victory_gpu::title_memory_section_gone(self.handle as usize);
        // SAFETY: our handle; views keep the section alive on their own.
        unsafe { CloseHandle(self.handle) };
    }
}

/// Where a page lives, or what a view starts with: a section and a page
/// index in it.
#[derive(Clone)]
struct Slice {
    section: Arc<Section>,
    index: usize,
}

#[derive(Default)]
struct Physical {
    /// Mapped views by address: their length and what they show.
    views: BTreeMap<usize, (usize, Slice)>,
    /// Placeholders that are some view's own, left by its unmapping: address
    /// and length. The title may have joined one with others since.
    holes: HashMap<usize, usize>,
}

impl Physical {
    /// What the page at `at` shows.
    fn slice_at(&self, at: usize) -> Option<Slice> {
        self.views
            .range(..=at)
            .next_back()
            .filter(|(base, (size, _))| at < *base + size)
            .map(|(base, (_, s))| Slice {
                index: s.index + (at - base) / PAGE,
                section: s.section.clone(),
            })
    }
}

/// The title's pages by number.
struct Pages {
    numbers: Numbers,
    pages: HashMap<usize, Slice>,
}

/// The first page number given out; 0 and the numbers under it stay unused.
const FIRST_PAGE: usize = 0x10_0000;
/// Numbers from here on do not survive the title's 21-bit `number >> 4`
/// ([`FRAMES`]): 124 GiB of pages from [`FIRST_PAGE`] on.
const PAGE_LIMIT: usize = 1 << 25;

/// The page numbers given out. In order while they fit the title's 21 bits,
/// as they always were; past that, the lowest run of freed ones. Numbers
/// only grew before, so a run that allocated and freed 124 GiB in all (the
/// title's streaming does, over hours) was given numbers the title cannot
/// keep: truncated, unknown to us or the number of a live page.
struct Numbers {
    /// The first number never given.
    next: usize,
    /// Numbers given and freed since, all under `next`, as runs: the first
    /// number and the run's length in numbers ([`FRAMES`] a page). Runs
    /// that touch are one.
    free: BTreeMap<usize, usize>,
}

impl Numbers {
    const fn new() -> Numbers {
        Numbers { next: FIRST_PAGE, free: BTreeMap::new() }
    }

    /// The first of `n` numbers for new pages, [`FRAMES`] apart; `None` if no
    /// run of `n` fits under [`PAGE_LIMIT`].
    fn take(&mut self, n: usize) -> Option<usize> {
        let len = n.checked_mul(FRAMES).filter(|&len| len > 0)?;
        if let Some(end) = self.next.checked_add(len).filter(|&end| end <= PAGE_LIMIT) {
            let first = self.next;
            self.next = end;
            return Some(first);
        }
        static REUSING: std::sync::Once = std::sync::Once::new();
        REUSING.call_once(|| tracing::info!("XMemAllocatePhysicalPages: page numbers reach the title's 21 bits: freed ones are given again"));
        // The lowest run that holds `len`; the one that ends at `next` goes
        // on into the numbers never given.
        let tail = PAGE_LIMIT.saturating_sub(self.next);
        let (first, run) = self
            .free
            .iter()
            .map(|(&first, &run)| (first, run))
            .find(|&(first, run)| run >= len || (first + run == self.next && run + tail >= len))?;
        self.free.remove(&first);
        if run > len {
            self.free.insert(first + len, run - len);
        } else if run < len {
            self.next = first + len;
        }
        Some(first)
    }

    /// `number`, given before, is free again.
    fn give_back(&mut self, number: usize) {
        debug_assert!((FIRST_PAGE..self.next).contains(&number) && number % FRAMES == 0);
        let (mut first, mut len) = (number, FRAMES);
        if let Some((&before, &run)) = self.free.range(..number).next_back()
            && before + run == number
        {
            self.free.remove(&before);
            (first, len) = (before, run + len);
        }
        if let Some(run) = self.free.remove(&(number + FRAMES)) {
            len += run;
        }
        self.free.insert(first, len);
    }
}

/// Where the title sees its pages: [`Physical::views`] the other way.
/// Locked apart from them, and only for a moment ([`PAGES`]).
#[derive(Default)]
struct Shown {
    /// The addresses that show a page, by the page's section and index.
    /// Views of more than [`SHORT`] pages are in `long`.
    pages: HashMap<(usize, usize), Vec<usize>>,
    /// Address, bytes, section, first page.
    long: Vec<(usize, usize, usize, usize)>,
}

/// Pages of a view noted page by page in [`Shown::pages`].
const SHORT: usize = 64;

/// Taken after [`PHYSICAL`] where both are.
static SHOWN: LazyLock<RwLock<Shown>> = LazyLock::new(Default::default);

fn shown_mut() -> RwLockWriteGuard<'static, Shown> {
    SHOWN.write().unwrap_or_else(|e| e.into_inner())
}

impl Shown {
    fn note(&mut self, base: usize, len: usize, slice: &Slice) {
        let section = Arc::as_ptr(&slice.section) as usize;
        // Shown again: not a page of the pool's free list any more.
        if victory_gpu::membreak::tracks_pool_trim() {
            unshown_mut().shown(section, slice.index, len / PAGE);
        }
        if len / PAGE > SHORT {
            self.long.push((base, len, section, slice.index));
            return;
        }
        for k in 0..len / PAGE {
            self.pages.entry((section, slice.index + k)).or_default().push(base + k * PAGE);
        }
    }

    fn forget(&mut self, base: usize, len: usize, slice: &Slice) {
        let section = Arc::as_ptr(&slice.section) as usize;
        if len / PAGE > SHORT {
            self.long.retain(|view| view.0 != base);
        } else {
            for k in 0..len / PAGE {
                let key = (section, slice.index + k);
                if let Some(at) = self.pages.get_mut(&key) {
                    at.retain(|&at| at != base + k * PAGE);
                    if at.is_empty() {
                        self.pages.remove(&key);
                    }
                }
            }
        }
        // The pages no view shows now: in the pool's free list, from now.
        if !victory_gpu::membreak::tracks_pool_trim() {
            return;
        }
        let now = clock_ms();
        let mut unshown = unshown_mut();
        for k in 0..len / PAGE {
            if !self.shows(section, slice.index + k) {
                unshown.unshown(section, slice.index + k, &slice.section, now);
            }
        }
    }

    /// Whether a view of the title's shows page `index` of `section`.
    fn shows(&self, section: usize, index: usize) -> bool {
        self.pages.contains_key(&(section, index))
            || self.long.iter().any(|&(_, len, of, first)| of == section && (first..first + len / PAGE).contains(&index))
    }

    /// Where the title sees the page at `slice`: addresses and bytes.
    fn at(&self, slice: &Slice) -> Vec<(usize, usize)> {
        let section = Arc::as_ptr(&slice.section) as usize;
        let mut out: Vec<(usize, usize)> =
            self.pages.get(&(section, slice.index)).into_iter().flatten().map(|&at| (at, PAGE)).collect();
        for &(base, len, of, index) in &self.long {
            if of == section && (index..index + len / PAGE).contains(&slice.index) {
                out.push((base + (slice.index - index) * PAGE, PAGE));
            }
        }
        out
    }
}

// The page pool's free list (`VICTORY_POOL_TRIM_S`).
//
// The title maps and unmaps 64 KiB pages of its physical pages (the
// `TileHeap` and others: sections of ours, `SEC_RESERVE`) and never frees
// the sections; a page no view shows is back in the title's free list,
// read by nobody until the title maps it again. Its bytes stay (the title
// may map it again and read them), so it is never discarded: only taken
// out of RAM (`VirtualUnlock` through our whole-section view, the only
// view of ours that holds it), from where the next touch brings it back.

/// A page no view of the title's shows: since when (ms, [`clock_ms`]),
/// whether it was taken out of RAM since, and its section.
struct Unshown {
    since: u64,
    trimmed: bool,
    section: std::sync::Weak<Section>,
}

/// The pages no view shows, by section and index. Taken after [`SHOWN`].
#[derive(Default)]
struct Unshowns {
    pages: HashMap<(usize, usize), Unshown>,
}

impl Unshowns {
    fn unshown(&mut self, section: usize, index: usize, of: &Arc<Section>, now: u64) {
        let fresh = || Unshown { since: now, trimmed: false, section: Arc::downgrade(of) };
        // (A section gone may have left its address to this one.)
        self.pages.entry((section, index)).and_modify(|u| if u.section.strong_count() == 0 { *u = fresh() }).or_insert_with(fresh);
    }

    fn shown(&mut self, section: usize, from: usize, n: usize) {
        if self.pages.is_empty() {
            return;
        }
        for index in from..from + n {
            self.pages.remove(&(section, index));
        }
    }
}

static UNSHOWN: LazyLock<Mutex<Unshowns>> = LazyLock::new(Default::default);

fn unshown_mut() -> MutexGuard<'static, Unshowns> {
    UNSHOWN.lock().unwrap_or_else(|e| e.into_inner())
}

/// Milliseconds since the first ask.
fn clock_ms() -> u64 {
    static START: LazyLock<std::time::Instant> = LazyLock::new(std::time::Instant::now);
    START.elapsed().as_millis() as u64
}

/// Of `pages` (index, unshown since, trimmed), those to take out of RAM now:
/// unshown at least `older_ms` before `now` and not taken out yet, joined
/// into runs of indexes that touch (index, pages), at most `most` pages.
fn due_runs(mut pages: Vec<(usize, u64, bool)>, now: u64, older_ms: u64, most: usize) -> Vec<(usize, usize)> {
    pages.retain(|&(_, since, trimmed)| !trimmed && since.saturating_add(older_ms) <= now);
    pages.sort_unstable();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (index, _, _) in pages.into_iter().take(most) {
        match runs.last_mut() {
            Some((from, n)) if *from + *n == index => *n += 1,
            _ => runs.push((index, 1)),
        }
    }
    runs
}

/// Takes the pool's pages that no view showed for `older_ms` out of RAM,
/// at most `most` bytes (`victory_gpu::membreak`, once a second): the bytes
/// asked to leave; the ranges (in our whole-section views) go to `out`.
/// Also says the bytes no view shows now, and of them taken out.
fn trim_pool(older_ms: u64, most: u64, out: &mut Vec<(usize, usize)>) -> [u64; 3] {
    // Unlocking a locked page unlocks it (`VICTORY_LOCK_SECTIONS`).
    if lock_sections() {
        return [0; 3];
    }
    let now = clock_ms();
    // The candidates and their sections, looked at under the locks; the
    // unlocking after them.
    let mut work: Vec<(Arc<Section>, usize, usize)> = Vec::new();
    let (unshown_bytes, trimmed_bytes) = {
        let shown = SHOWN.read().unwrap_or_else(|e| e.into_inner());
        let mut unshown = unshown_mut();
        // Sections gone: their pages with them.
        unshown.pages.retain(|_, u| u.section.strong_count() > 0);
        let mut by_section: HashMap<usize, (Arc<Section>, Vec<(usize, u64, bool)>)> = HashMap::new();
        for (&(section, index), u) in &unshown.pages {
            if u.trimmed || u.since.saturating_add(older_ms) > now || shown.shows(section, index) {
                continue;
            }
            let Some(of) = u.section.upgrade() else { continue };
            by_section.entry(section).or_insert_with(|| (of, Vec::new())).1.push((index, u.since, u.trimmed));
        }
        let mut left = (most / PAGE as u64) as usize;
        for (section, (of, pages)) in by_section {
            if left == 0 {
                break;
            }
            // Only pages committed and seen through our whole view: the
            // others are in no working set of ours.
            let Some(&window) = of.window.get().filter(|&&w| w != 0) else { continue };
            let committed = |p: usize| of.committed[p / 64].load(Ordering::Acquire) >> (p % 64) & 1 != 0;
            let pages: Vec<(usize, u64, bool)> = pages.into_iter().filter(|&(p, ..)| p < of.pages && committed(p)).collect();
            for (from, n) in due_runs(pages, now, older_ms, left) {
                for index in from..from + n {
                    if let Some(u) = unshown.pages.get_mut(&(section, index)) {
                        u.trimmed = true;
                    }
                }
                left = left.saturating_sub(n);
                work.push((of.clone(), window + from * PAGE, n * PAGE));
            }
        }
        let all = unshown.pages.len() as u64 * PAGE as u64;
        let trimmed = unshown.pages.values().filter(|u| u.trimmed).count() as u64 * PAGE as u64;
        (all, trimmed)
    };
    let mut bytes = 0u64;
    for (_section, at, len) in work {
        bytes += unlock(at, len) as u64;
        out.push((at, len));
    }
    [bytes, unshown_bytes, trimmed_bytes]
}

/// See [`pages_written`].
pub(crate) fn stream_notice() -> bool {
    static ON: LazyLock<bool> =
        LazyLock::new(|| std::env::var_os("VICTORY_STREAM_NOTICE").is_none_or(|v| v != "0"));
    *ON
}

/// The views, changed by the title's mapping calls; held for as long as
/// those take (the host maps, commits and unmaps under it).
static PHYSICAL: LazyLock<Mutex<Physical>> = LazyLock::new(Default::default);

fn physical() -> MutexGuard<'static, Physical> {
    PHYSICAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title's pages. Apart from the views: DirectStorage looks pages up at
/// every request, from 24 workers, and used to wait there for the title's
/// mapping calls (12,000 waits of 1 to 170 ms in a load of 90 s). Written
/// only where the title allocates or frees pages. Taken after [`PHYSICAL`]
/// where both are.
static PAGES: LazyLock<RwLock<Pages>> = LazyLock::new(|| {
    RwLock::new(Pages {
        // Page numbers are opaque to titles.
        numbers: Numbers::new(),
        pages: HashMap::new(),
    })
});

fn page_table() -> RwLockReadGuard<'static, Pages> {
    PAGES.read().unwrap_or_else(|e| e.into_inner())
}

fn page_table_mut() -> RwLockWriteGuard<'static, Pages> {
    PAGES.write().unwrap_or_else(|e| e.into_inner())
}

/// `count` is in and out (pages wanted, pages given); all or nothing here.
pub extern "system" fn XMemAllocatePhysicalPages(
    flags: u64,
    count: *mut usize,
    pages: *mut usize,
) -> BOOL {
    if count.is_null() || pages.is_null() {
        return 0;
    }
    // SAFETY: checked non-null.
    let n = unsafe { *count };
    if n.checked_mul(PAGE).is_none_or(|size| size == 0) {
        return 0;
    }
    // All of it in one section unless `VICTORY_SECTION_MB` cuts a large one.
    let Some(first) = allocate_physical(n, section_pages(n), flags) else {
        // SAFETY: checked non-null.
        unsafe { count.write(0) };
        return 0;
    };
    for index in 0..n {
        // SAFETY: the title passes room for `n` page numbers.
        unsafe { pages.add(index).write(first + index * FRAMES) };
    }
    1
}

/// `n` new pages (more than 0), in sections of `per` pages (the last one
/// what is left): the first page's number, the others following it
/// [`FRAMES`] apart. `None` if the host refuses a section (those made go
/// with `sections`) or no numbers are left.
fn allocate_physical(n: usize, per: usize, flags: u64) -> Option<usize> {
    let per = per.clamp(1, n);
    let mut sections: Vec<Arc<Section>> = Vec::with_capacity(n.div_ceil(per));
    for start in (0..n).step_by(per) {
        sections.push(make_section((n - start).min(per), n)?);
    }
    tracing::debug!(
        n,
        sections = sections.len(),
        flags = format_args!("{flags:#x}"),
        "XMemAllocatePhysicalPages"
    );
    if sections.len() > 1 {
        tracing::info!(
            n,
            sections = sections.len(),
            section_mb = (per * PAGE) >> 20,
            "XMemAllocatePhysicalPages: a large allocation in sections of their own (VICTORY_SECTION_MB)"
        );
    }
    let mut table = page_table_mut();
    let Some(first) = table.numbers.take(n) else {
        drop(table);
        tracing::warn!(n, "XMemAllocatePhysicalPages: no run of free page numbers the title's 21 bits can keep");
        // (The sections go with `sections`.)
        return None;
    };
    // Numbered on as one allocation, whatever its sections: page `k` of the
    // allocation is page `k % per` of section `k / per`.
    for (k, section) in sections.iter().enumerate() {
        for index in 0..section.pages {
            let slice = Slice {
                section: section.clone(),
                index,
            };
            table.pages.insert(first + (k * per + index) * FRAMES, slice);
        }
    }
    // Title memory is touched without our locks (the caller writes the
    // numbers there): a fault there may wait for a mapping call, which
    // takes them.
    drop(table);
    Some(first)
}

/// A pagefile-backed section of `n` pages (of an allocation of `of`), its
/// pages committed when first mapped or written (`commit`): the title asks
/// for 6.1 GiB at once, which a busy host often cannot commit (error 1450).
/// `None` if the host refuses.
fn make_section(n: usize, of: usize) -> Option<Arc<Section>> {
    let size = n.checked_mul(PAGE)?;
    // SAFETY: plain section creation.
    let handle = unsafe {
        CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            std::ptr::null(),
            // Under Wine a committed section is a sparse file, free until
            // touched, and committing a reserved one page by page costs a
            // wineserver request each that scans every range committed so
            // far: commit it whole there.
            PAGE_READWRITE | if on_wine() { SEC_COMMIT } else { SEC_RESERVE },
            (size as u64 >> 32) as u32,
            size as u32,
            std::ptr::null(),
        )
    };
    if handle.is_null() {
        let error = std::io::Error::last_os_error();
        tracing::warn!(n = of, section_pages = n, %error, "XMemAllocatePhysicalPages failed");
        return None;
    }
    // For the GPU side's in-place census: only a committed section can be
    // opened as a host heap.
    victory_gpu::title_memory_section(handle as usize, size as u64, on_wine());
    victory_gpu::membreak::section_made(size as u64);
    Some(Arc::new_cyclic(|me| Section {
        handle,
        pages: n,
        window: std::sync::OnceLock::new(),
        committed: (0..n.div_ceil(64)).map(|_| std::sync::atomic::AtomicU64::new(0)).collect(),
        locked: AtomicUsize::new(0),
        locked_pages: (0..n.div_ceil(64)).map(|_| std::sync::atomic::AtomicU64::new(0)).collect(),
        me: me.clone(),
    }))
}

/// Pages a section of an allocation of `n` pages holds: sections of
/// `VICTORY_SECTION_MB` MiB (256 by default, at most 2048) for allocations
/// of `VICTORY_SECTION_SPLIT_MB` (1024) or more; `VICTORY_SECTION_MB=0`:
/// `n` (one section, as before).
///
/// Why: the title asks for its 6.1 GiB pool of physical pages in one call
/// and maps it a 64 KiB page at a time, often at several addresses: its one
/// section came to carry about 100,000 views. Windows' large-page rebuilder
/// (`MiRebuildLargePages` < `MiTradePage` < `MiTrimSection`) walks every
/// view of a section for each page it moves, under the section's lock, and
/// the title's `NtMapViewOfSectionEx` / `NtUnmapViewOfSectionEx` wait for it
/// meanwhile. In sections of 2 MiB a walk covers a few dozen views.
///
/// What it costs: a run of pages mapped, or written by DirectStorage, across
/// two sections is two views (and no window in place, [`page_window`]); and
/// a kept whole view, an entry for the locks ([`LOCKED_SECTIONS`]) and one
/// in the in-place census per section. Allocations under the split size stay
/// one section: the title's 185 MB 32-bit graphics heap, which renderer
/// port 1 (`VICTORY_PORT_CONSTANTS`, [`arrange`]) needs as one stretch of one
/// section; with that port the split size is never under
/// [`PORT_HEAP_WHOLE`]. Not under Wine (sections there are committed whole
/// and opened as heaps by handle).
///
/// Diagnostics builds: `VICTORY_AB=...,VICTORY_SECTION_MB` turns it on (the
/// size set, or 2 MiB) and off by phases; only allocations made in a phase
/// go by it, and the title makes its pool before the first phase ends.
fn section_pages(n: usize) -> usize {
    static LIMITS: LazyLock<(usize, usize)> = LazyLock::new(|| {
        let mb = |name: &str, or: usize| std::env::var(name).ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(or);
        // 256 by default since the run of 2026-11-29 17:40 (RX 9070 XT,
        // Ryzen 9 9950X3D): unmaps in long frames 8 µs against 94-310 µs in
        // the four runs before it, frames over 250 ms 0.3 a minute against
        // 1.0-1.4, the worst 264 ms against 541-951. `0`: one section.
        let (section_mb, split_mb) = (mb("VICTORY_SECTION_MB", 256), mb("VICTORY_SECTION_SPLIT_MB", 1024));
        let (per, from) = section_limits(section_mb, split_mb, port_on());
        if per > 0 {
            tracing::info!(
                section_mb = (per * PAGE) >> 20,
                from_mb = (from * PAGE) >> 20,
                port_floor = from != split_mb.saturating_mul(MIB / PAGE),
                "XMemAllocatePhysicalPages: large allocations in sections of their own (VICTORY_SECTION_MB)"
            );
        }
        (per, from)
    });
    if on_wine() {
        return n.max(1);
    }
    #[cfg_attr(not(all(windows, feature = "diagnostics")), allow(unused_mut))]
    let (mut per, from) = *LIMITS;
    #[cfg(all(windows, feature = "diagnostics"))]
    if let Some(on) = victory_gpu::switched("VICTORY_SECTION_MB") {
        per = match (on, per) {
            (false, _) => 0,
            (true, 0) => 2 * MIB / PAGE,
            (true, per) => per,
        };
    }
    split_pages(n, (per, from))
}

/// With renderer port 1, allocations under this many bytes are never cut
/// ([`section_pages`]): its 32-bit heap (185 MB) is one.
const PORT_HEAP_WHOLE: usize = 256 * MIB;

/// [`section_pages`]' limits in pages (a section's, 0: no cut; the
/// allocation's from which it is cut) from `VICTORY_SECTION_MB`,
/// `VICTORY_SECTION_SPLIT_MB` and whether renderer port 1 is on.
fn section_limits(section_mb: usize, split_mb: usize, port: bool) -> (usize, usize) {
    let per = section_mb.min(2048) * (MIB / PAGE);
    let from = split_mb.saturating_mul(MIB / PAGE);
    (per, if port { from.max(PORT_HEAP_WHOLE / PAGE) } else { from })
}

/// [`section_pages`] with the limits (pages a section, 0: no cut; pages from
/// which an allocation is cut). Pure, for testing.
fn split_pages(n: usize, (per, from): (usize, usize)) -> usize {
    if per == 0 || n < from.max(1) || n <= per { n.max(1) } else { per }
}

/// Page numbers count 4 KiB frames, so a 64 KiB page's is a multiple of
/// 16: the title keeps them as 21-bit `number >> 4` and rebuilds
/// them with `<< 4` (128 GiB of pages at most).
const FRAMES: usize = PAGE >> 12;

/// Pages still mapped stay readable through their views until unmapped.
pub extern "system" fn XMemFreePhysicalPages(n: usize, pages: *const usize) -> BOOL {
    if pages.is_null() {
        return 0;
    }
    // SAFETY: the title passes `n` page numbers.
    let numbers = unsafe { std::slice::from_raw_parts(pages, n) }.to_vec();
    let mut guard = page_table_mut();
    let table = &mut *guard;
    // Dropped without the lock: the last page of a section unmaps its window.
    let mut gone: Vec<Slice> = Vec::with_capacity(numbers.len());
    for number in &numbers {
        // (A number freed twice, or never given, is not a page of the table.)
        if let Some(slice) = table.pages.remove(number) {
            table.numbers.give_back(*number);
            gone.push(slice);
        }
    }
    drop(guard);
    drop(gone);
    1
}

/// A view of our own on consecutive slices of one section, committed and
/// writable, unmapped when dropped.
struct View {
    at: MEMORY_MAPPED_VIEW_ADDRESS,
    len: usize,
}

impl View {
    /// Maps `n` slices from `slice` on.
    fn map(slice: &Slice, n: usize) -> Option<View> {
        use windows_sys::Win32::System::Memory::{FILE_MAP_WRITE, MapViewOfFile};
        let (offset, len) = ((slice.index * PAGE) as u64, n * PAGE);
        // SAFETY: slices of a section we own; the view is ours until dropped.
        let at = unsafe {
            MapViewOfFile(
                slice.section.handle,
                FILE_MAP_WRITE,
                (offset >> 32) as u32,
                offset as u32,
                len,
            )
        };
        if at.Value.is_null() {
            tracing::warn!(error = %std::io::Error::last_os_error(), n, "physical pages not mapped for a write");
            return None;
        }
        let view = View { at, len };
        if !commit(at.Value as usize, len) {
            tracing::warn!(error = %std::io::Error::last_os_error(), n, "physical pages not committed for a write");
            return None;
        }
        Some(view)
    }

    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: the view holds `len` committed read-write bytes, ours
        // alone while `self` lives (other views of the slices only alias
        // them, as the console's do).
        unsafe { std::slice::from_raw_parts_mut(self.at.Value.cast(), self.len) }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Memory::UnmapViewOfFile;
        // SAFETY: our view.
        unsafe { UnmapViewOfFile(self.at) };
    }
}

/// The pages behind bytes `[offset, offset + len)` of `pages` (64 KiB
/// each), as runs of consecutive slices of one section: each run's first
/// slice and its length in pages. One look at the page table. `None`
/// if a page is unknown or `pages` ends early.
fn runs(pages: &[usize], offset: usize, len: usize) -> Option<Vec<(Slice, usize)>> {
    let end = offset.checked_add(len)?;
    let pages = pages.get(offset / PAGE..end.div_ceil(PAGE))?;
    let table = page_table();
    let mut runs: Vec<(Slice, usize)> = Vec::new();
    for page in pages {
        let Some(slice) = table.pages.get(page) else {
            tracing::warn!(page, offset, len, "a physical page the title does not own (any more)");
            return None;
        };
        match runs.last_mut() {
            Some((first, n))
                if Arc::ptr_eq(&first.section, &slice.section)
                    && slice.index == first.index + *n =>
            {
                *n += 1;
            }
            _ => runs.push((slice.clone(), 1)),
        }
    }
    Some(runs)
}

/// Whether the title owns every page under bytes `[offset, offset + len)`.
pub(crate) fn pages_known(pages: &[usize], offset: usize, len: usize) -> bool {
    let table = page_table();
    pages
        .get(offset / PAGE..(offset + len).div_ceil(PAGE))
        .is_some_and(|pages| pages.iter().all(|page| table.pages.contains_key(page)))
}

/// Where the title sees the pages under bytes `[offset, offset + len)` now,
/// in order (for the streaming trace: whether that changed while a request
/// wrote them).
pub(crate) fn pages_shown(pages: &[usize], offset: usize, len: usize) -> Vec<(usize, usize)> {
    let numbers = pages.get(offset / PAGE..(offset + len).div_ceil(PAGE)).unwrap_or_default();
    let slices: Vec<Slice> = {
        let table = page_table();
        numbers.iter().filter_map(|n| table.pages.get(n)).cloned().collect()
    };
    let shown = SHOWN.read().unwrap_or_else(|e| e.into_inner());
    let mut at: Vec<(usize, usize)> = slices.iter().flat_map(|slice| shown.at(slice)).collect();
    at.sort_unstable();
    at
}

/// Copies `data` into physical pages, from `offset` bytes into the first,
/// whether or not they are mapped anywhere (DirectStorage destinations).
/// One view per run of consecutive pages, not one per page: each view
/// costs a map, a commit and an unmap (which flushes every core's TLB).
/// False if a page is unknown or the host fails.
pub(crate) fn write_physical(pages: &[usize], offset: usize, data: &[u8]) -> bool {
    let Some(runs) = runs(pages, offset, data.len()) else {
        return false;
    };
    let (mut within, mut done) = (offset % PAGE, 0);
    for (slice, n) in &runs {
        let k = (n * PAGE - within).min(data.len() - done);
        if let Some(at) = slice.section.window(slice.index, *n) {
            // SAFETY: committed bytes of the section's view, which `runs`
            // holds; the title's other uses of them race as on the console.
            unsafe { std::ptr::copy_nonoverlapping(data[done..].as_ptr(), (at + within) as *mut u8, k) };
        } else {
            let Some(mut view) = View::map(slice, *n) else {
                return false;
            };
            view.bytes()[within..within + k].copy_from_slice(&data[done..done + k]);
        }
        (within, done) = (0, done + k);
    }
    true
}

/// Bytes `[offset, offset + len)` of physical pages, writable in place
/// until dropped: DirectStorage decodes into it instead of a buffer it
/// would then copy.
pub(crate) struct PageWindow {
    view: Window,
    within: usize,
    len: usize,
}

enum Window {
    /// In the section's own view, which the section holds.
    Kept(usize, #[expect(dead_code, reason = "held for the view")] Arc<Section>),
    Own(View),
}

impl PageWindow {
    pub(crate) fn bytes(&mut self) -> &mut [u8] {
        let (within, len) = (self.within, self.len);
        match &mut self.view {
            // SAFETY: committed bytes of the section's view, ours alone as
            // far as the runtime goes (other views alias them, as the
            // console's do).
            Window::Kept(at, _) => unsafe { std::slice::from_raw_parts_mut((*at + within) as *mut u8, len) },
            Window::Own(view) => &mut view.bytes()[within..within + len],
        }
    }
}

/// A window on bytes `[offset, offset + len)` of `pages` when they are
/// consecutive pages of one section (how titles usually hand them out;
/// [`section_pages`]); `None` otherwise (pages of several sections, out of order, or
/// unknown, or a host failure), which `write_physical` then handles or
/// reports.
pub(crate) fn page_window(pages: &[usize], offset: usize, len: usize) -> Option<PageWindow> {
    let runs = runs(pages, offset, len)?;
    let [(slice, n)] = runs.as_slice() else {
        return None;
    };
    let view = match slice.section.window(slice.index, *n) {
        Some(at) => Window::Kept(at, slice.section.clone()),
        None => Window::Own(View::map(slice, *n)?),
    };
    Some(PageWindow {
        view,
        within: offset % PAGE,
        len,
    })
}

/// The title addresses that show bytes `[offset, offset + len)` of `pages`
/// now, byte for byte, as runs (address, bytes) in address order: a write
/// to the pages through a view of our own ([`page_window`],
/// [`write_physical`]) lands there too, and nothing that watches those
/// addresses sees it. Empty if no view shows them. Byte for byte, not by
/// whole pages: the title packs several small textures into one page and
/// fills each with a request of its own.
pub(crate) fn shown_at(pages: &[usize], offset: usize, len: usize) -> Vec<(usize, usize)> {
    let Some(end) = offset.checked_add(len) else {
        return Vec::new();
    };
    let first = offset / PAGE;
    let Some(touched) = pages.get(first..end.div_ceil(PAGE)) else {
        return Vec::new();
    };
    let slices: Vec<Option<Slice>> = {
        let table = page_table();
        touched.iter().map(|page| table.pages.get(page).cloned()).collect()
    };
    let mut pieces: Vec<(usize, usize)> = Vec::new();
    {
        let shown = SHOWN.read().unwrap_or_else(|e| e.into_inner());
        for (i, slice) in slices.iter().enumerate() {
            let Some(slice) = slice else { continue };
            // The bytes of this page that the write covers.
            let lo = if i == 0 { offset % PAGE } else { 0 };
            let hi = (end - (first + i) * PAGE).min(PAGE);
            pieces.extend(shown.at(slice).into_iter().map(|(at, _)| (at + lo, hi - lo)));
        }
    }
    pieces.sort_unstable();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (at, bytes) in pieces {
        match runs.last_mut() {
            Some((start, n)) if *start + *n == at => *n += bytes,
            _ => runs.push((at, bytes)),
        }
    }
    runs
}

/// DirectStorage has put bytes `[offset, offset + len)` of `pages` into
/// memory, through a view of our own: the GPU side is told where the title
/// sees them, so that what it copied there before they arrived (a texture
/// uploaded when its view was written holds whatever the pages held then)
/// is copied again. Call when the bytes are there.
/// `VICTORY_STREAM_NOTICE=0`: not told; what is then done is
/// `VICTORY_PAGE_WRITES`' to say (`victory_gpu::title_memory_written`).
pub(crate) fn pages_written(pages: &[usize], offset: usize, len: usize) {
    if len == 0 {
        return;
    }
    for (at, bytes) in shown_at(pages, offset, len) {
        if stream_notice() {
            // (Each address showing the pages is told here: not again by
            // each, `kernel_will_write_here`.)
            victory_gpu::kernel_will_write_here(at, bytes);
        } else {
            victory_gpu::title_memory_written(at, bytes, true);
        }
    }
}

/// What the title's mapping calls cost since the last asking, for the
/// streaming log, counted only while that log is on: calls, pages,
/// milliseconds in all, the longest one's and waiting for the lock; the same
/// of the GPU's page-mapping copies ([`map_alias`]; calls and milliseconds);
/// and by system call (unmap, split, map, commit) how many and their
/// milliseconds.
static MAPPING: [std::sync::atomic::AtomicU64; 15] = [const { std::sync::atomic::AtomicU64::new(0) }; 15];

pub(crate) fn map_costs() -> Option<String> {
    let n: [u64; 15] = std::array::from_fn(|i| MAPPING[i].swap(0, Ordering::Relaxed));
    let time = |i: usize| matches!(i, 2 | 3 | 4 | 6 | 8 | 10 | 12 | 14);
    (n[0] + n[5] > 0).then(|| {
        let all: Vec<String> = n
            .iter()
            .enumerate()
            .map(|(i, &n)| if time(i) { n / 1_000_000 } else { n })
            .map(|n| n.to_string())
            .collect();
        all.join("\t")
    })
}

/// The system calls that change a mapping, as [`MAPPING`] counts them.
#[derive(Clone, Copy)]
enum Call {
    Unmap = 7,
    Split = 9,
    Map = 11,
    Commit = 13,
}

/// Runs `f`, a system call, and counts it while the streaming log is on.
fn counted<T>(call: Call, f: impl FnOnce() -> T) -> T {
    // (Timed for the spike line too: `victory_gpu::remap_step`.)
    let step = match call {
        Call::Unmap => 0,
        Call::Map => 1,
        Call::Split => 2,
        Call::Commit => 3,
    };
    let clock = victory_gpu::remap_clock();
    if !super::dstorage::stream_log::on() {
        let done = f();
        victory_gpu::remap_step(step, clock);
        return done;
    }
    let started = std::time::Instant::now();
    let done = f();
    MAPPING[call as usize].fetch_add(1, Ordering::Relaxed);
    MAPPING[call as usize + 1].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    victory_gpu::remap_step(step, clock);
    done
}

/// Whether a change of mapping that would change nothing is left out. Not
/// any more: `VICTORY_MAP_SKIP_SAME=1` was tried once, and is read no more.
///
/// The run of 2026-11-28 05:06 with it left out 186 of some 950,000 changes
/// (0.02 %), and was the one of the night that lost the card: the
/// submitting thread stood 12.9 s preparing a submission. Nothing ties the
/// two, but the gain is nothing; such changes are still counted (the spike
/// recorder's 5 s line).
fn skip_same() -> bool {
    false
}

/// The pages the title unmapped lately: what each address showed and when
/// (for the spike recorder's count of pages mapped back where they were,
/// [`back_again`]). Under [`PHYSICAL`].
static UNMAPPED: LazyLock<Mutex<HashMap<usize, (usize, usize, std::time::Instant)>>> = LazyLock::new(Default::default);

/// Notes what `[base, base + n pages)` shows before it is unmapped, and
/// counts it.
fn unmapping_noted(physical: &Physical, base: usize, n: usize) {
    let now = std::time::Instant::now();
    let mut unmapped = UNMAPPED.lock().unwrap_or_else(|e| e.into_inner());
    if unmapped.len() > 1 << 16 {
        unmapped.retain(|_, (_, _, at)| now.duration_since(*at).as_millis() < 1000);
    }
    let mut pages = 0;
    for i in 0..n {
        if let Some(slice) = physical.slice_at(base + i * PAGE) {
            unmapped.insert(base + i * PAGE, (Arc::as_ptr(&slice.section) as usize, slice.index, now));
            pages += 1;
        }
    }
    victory_gpu::remap_back(pages, 0);
}

/// Counts the pages of `slices` mapped from `base` on that are what those
/// addresses showed until they were unmapped less than a second ago.
fn back_again(base: usize, slices: &[Option<Slice>]) {
    let mut unmapped = UNMAPPED.lock().unwrap_or_else(|e| e.into_inner());
    let mut back = 0;
    for (i, slice) in slices.iter().enumerate() {
        let Some(slice) = slice else { continue };
        if let Some((section, index, at)) = unmapped.remove(&(base + i * PAGE))
            && section == Arc::as_ptr(&slice.section) as usize
            && index == slice.index
            && at.elapsed().as_millis() < 1000
        {
            back += 1;
        }
    }
    if back > 0 {
        victory_gpu::remap_back(0, back);
    }
}

/// Whether showing `slices` from `base` on, a page each (`None`: none),
/// changes nothing ([`skip_same`]). Under [`PHYSICAL`].
fn changes_nothing(physical: &Physical, base: usize, slices: &[Option<Slice>]) -> bool {
    !slices.is_empty()
        && slices.iter().enumerate().all(|(i, wanted)| match (wanted, physical.slice_at(base + i * PAGE)) {
            (None, None) => true,
            (Some(wanted), Some(there)) => Arc::ptr_eq(&wanted.section, &there.section) && wanted.index == there.index,
            _ => false,
        })
}

/// What a change of the views over `ranges` (address, bytes) holds reads
/// in place off (`victory_gpu::title_memory_remapping_spans`, with
/// `VICTORY_MAP_RANGES=1`): those addresses and the whole of every view they
/// cut into ([`unmap`] takes a view away whole and maps what stays of it
/// again), and every other address that shows a page one of those views
/// shows or that `slices` are to show. Different addresses can show the
/// same physical pages; a read that tells every view of a page what was put
/// into it must not miss one made or taken away meanwhile. Under
/// [`PHYSICAL`], before the change is taken.
fn change_spans(physical: &Physical, ranges: &[(usize, usize)], slices: impl IntoIterator<Item = Slice>) -> Vec<(usize, usize)> {
    let mut spans: Vec<(usize, usize)> = Vec::new();
    // The pages concerned: (section, first page, pages).
    let mut pages: Vec<(usize, usize, usize)> = Vec::new();
    for &(base, len) in ranges.iter().filter(|r| r.1 != 0) {
        let end = base + len;
        spans.push((base, len));
        let first = physical.views.range(..=base).next_back().filter(|(at, (size, _))| *at + size > base);
        for (&at, (size, slice)) in first.into_iter().chain(physical.views.range(base + 1..end)) {
            spans.push((at, *size));
            pages.push((Arc::as_ptr(&slice.section) as usize, slice.index, size / PAGE));
        }
    }
    pages.extend(slices.into_iter().map(|slice| (Arc::as_ptr(&slice.section) as usize, slice.index, 1)));
    let shown = SHOWN.read().unwrap_or_else(|e| e.into_inner());
    for &(section, first, n) in &pages {
        for k in 0..n {
            if let Some(at) = shown.pages.get(&(section, first + k)) {
                spans.extend(at.iter().map(|&at| (at, PAGE)));
            }
        }
        for &(at, bytes, s, from) in &shown.long {
            let to = from + bytes / PAGE;
            if s == section && from < first + n && first < to {
                let (lo, hi) = (from.max(first), to.min(first + n));
                spans.push((at + (lo - from) * PAGE, (hi - lo) * PAGE));
            }
        }
    }
    spans
}

/// Counts a mapping call when dropped.
struct Costed {
    started: std::time::Instant,
    /// `None`: a copy of mappings.
    pages: Option<usize>,
    waited: u64,
}

impl Costed {
    fn begin(pages: Option<usize>) -> Option<Costed> {
        super::dstorage::stream_log::on().then(|| Costed { started: std::time::Instant::now(), pages, waited: 0 })
    }
}

impl Drop for Costed {
    fn drop(&mut self) {
        let ns = self.started.elapsed().as_nanos() as u64;
        let Some(pages) = self.pages else {
            MAPPING[5].fetch_add(1, Ordering::Relaxed);
            MAPPING[6].fetch_add(ns, Ordering::Relaxed);
            return;
        };
        for (i, n) in [1, pages as u64, ns].into_iter().enumerate() {
            MAPPING[i].fetch_add(n, Ordering::Relaxed);
        }
        MAPPING[3].fetch_max(ns, Ordering::Relaxed);
        MAPPING[4].fetch_add(self.waited, Ordering::Relaxed);
    }
}

/// Whether a mapping change asks the host only for what it needs: no split
/// of a placeholder that is already the view's own, no commit of section
/// pages that are committed (`VICTORY_MAP_LEAN=0`: both every time, as
/// before).
///
/// All of the title's streaming goes through one thread, which maps the
/// pages of a batch and then submits it. Each call waits for the process's
/// one address-space lock, behind the guards' and the driver's: 200 to 400
/// us a page in the world against 10 in a menu, 2 to 4 s of every 5 s of
/// that thread (runs stream-1 and -2; all six stacks taken of it in the
/// opening were in these calls), so that models came as fast as their pages
/// could be mapped. A page took up to four calls (unmap, split, map,
/// commit), twice: the title maps a page into its pool and then has the GPU
/// map it into its tiled heap.
fn lean() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| std::env::var_os("VICTORY_MAP_LEAN").is_none_or(|v| v != "0"));
    *ON
}

/// The title's streaming thread runs below normal priority, as do sixteen
/// workers of ours when pipelines are made; on the console nothing else
/// wants its core. Called where that thread maps and submits: lifts a
/// thread that is below normal to above it (`VICTORY_STREAM_PRIORITY=0`:
/// left as the title set it).
pub(crate) fn lift_thread() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
    };
    static ON: LazyLock<bool> =
        LazyLock::new(|| std::env::var_os("VICTORY_STREAM_PRIORITY").is_none_or(|v| v != "0"));
    if !*ON {
        return;
    }
    // SAFETY: plain calls on this thread.
    unsafe {
        let thread = GetCurrentThread();
        if matches!(GetThreadPriority(thread), -2..0) {
            SetThreadPriority(thread, THREAD_PRIORITY_ABOVE_NORMAL);
        }
    }
}

/// Renderer port 1 (`VICTORY_PORT_CONSTANTS=1`; the GPU side's half is
/// `victory_gpu`'s `port`): read here for xmem's part, [`arrange`].
fn port_on() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| std::env::var("VICTORY_PORT_CONSTANTS").is_ok_and(|v| v.trim() == "1"));
    *ON
}

/// The title's reservations of 64 KiB pages for 32-bit graphics memory:
/// base and bytes (one, of 185 MB, in Grand Theft Auto VI).
static LOW_RESERVATIONS: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

/// Pages given another place in their section so far by [`arrange`], and
/// the times it found a page that was not fresh.
static ARRANGED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Before `pages` are mapped at `base`: if `base` lies in a 32-bit graphics
/// reservation ([`LOW_RESERVATIONS`]) whose pages are all one section of
/// the same size, the page numbers are given the slices of that section in
/// the reservation's address order (each page at its offset in the
/// reservation), so that the reservation becomes one stretch of the section
/// and the GPU side can open it as one heap.
///
/// Grand Theft Auto VI takes all the pages of its 185 MB heap in one call
/// and maps its five pieces in another order than their addresses (run
/// port1-1: "Scattered"). Only fresh slices are exchanged: never mapped,
/// never written (no commit bit), so every page still reads as zeros and
/// which slice a number names is not observable by the title.
fn arrange(base: usize, pages: &[usize]) {
    let Some((first, bytes)) = LOW_RESERVATIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .copied()
        .find(|&(at, len)| at <= base && base + pages.len() * PAGE <= at + len)
    else {
        return;
    };
    let mut table = page_table_mut();
    let Some(section) = pages.first().and_then(|p| table.pages.get(p)).map(|s| s.section.clone()) else {
        return;
    };
    if section.pages * PAGE < bytes
        || !pages.iter().all(|p| table.pages.get(p).is_some_and(|s| Arc::ptr_eq(&s.section, &section)))
    {
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 4 {
            tracing::warn!(
                at = format_args!("{base:#x}"),
                pages = pages.len(),
                section_pages = section.pages,
                reservation = bytes / PAGE,
                "renderer port 1: pages mapped into the 32-bit heap are not of one section as big as it: left where they are"
            );
        }
        return;
    }
    let fresh = |index: usize| section.committed[index / 64].load(Ordering::Acquire) >> (index % 64) & 1 == 0;
    // Which number has which slice of the section.
    let mut owner: HashMap<usize, usize> = table
        .pages
        .iter()
        .filter(|(_, s)| Arc::ptr_eq(&s.section, &section))
        .map(|(&number, s)| (s.index, number))
        .collect();
    let mut moved = 0u64;
    for (i, number) in pages.iter().enumerate() {
        let want = (base - first) / PAGE + i;
        let Some(have) = table.pages.get(number).map(|s| s.index) else {
            continue;
        };
        if have == want {
            continue;
        }
        if !fresh(have) || !fresh(want) {
            ARRANGED[1].fetch_add(1, Ordering::Relaxed);
            continue;
        }
        if let Some(other) = owner.get(&want).copied()
            && let Some(slice) = table.pages.get_mut(&other)
        {
            slice.index = have;
            owner.insert(have, other);
        }
        if let Some(slice) = table.pages.get_mut(number) {
            slice.index = want;
        }
        owner.insert(want, *number);
        moved += 1;
    }
    if moved > 0 {
        let all = ARRANGED[0].fetch_add(moved, Ordering::Relaxed) + moved;
        tracing::info!(
            at = format_args!("{base:#x}"),
            pages = pages.len(),
            moved,
            all,
            not_fresh = ARRANGED[1].load(Ordering::Relaxed),
            "renderer port 1: the title's 32-bit graphics pages given their section's slices in address order"
        );
    }
}

/// Maps `n` pages at `address`, in place of what is mapped there; null
/// `pages` unmaps. Returns `address`, or null if a page or the host fails.
pub extern "system" fn XMemMapPhysicalPages(
    address: *mut c_void,
    n: usize,
    pages: *const usize,
) -> *mut c_void {
    let base = address as usize;
    // Read before any lock is taken: a fault in title memory may wait for
    // the mapping call that holds them.
    // SAFETY: the title passes `n` page numbers, or null.
    let pages = (!pages.is_null()).then(|| unsafe { std::slice::from_raw_parts(pages, n) }.to_vec());
    if port_on()
        && let Some(pages) = &pages
    {
        arrange(base, pages);
    }
    let mut costed = Costed::begin(Some(n));
    let _called = victory_gpu::timeline::span("the title's XMemMapPhysicalPages");
    let _busy = Busy::begin();
    let mut physical = physical();
    if let Some(costed) = &mut costed {
        costed.waited = costed.started.elapsed().as_nanos() as u64;
    }
    // Until the pages are mapped again: `unmap` takes whole views away and
    // maps what stays of them again, and a mapped view is a reservation
    // until it is committed. A read of title memory in place must not fall
    // into that gap (`victory_gpu::title_memory_remapping`).
    let slices: Vec<Option<Slice>> = match &pages {
        Some(pages) => {
            let table = page_table();
            pages.iter().map(|page| table.pages.get(page).cloned()).collect()
        }
        None => Vec::new(),
    };
    victory_gpu::remap_alive(physical.views.len());
    match &pages {
        None => unmapping_noted(&physical, base, n),
        Some(_) => back_again(base, &slices),
    }
    let wanted: Vec<Option<Slice>> = if pages.is_some() { slices.clone() } else { vec![None; n] };
    if (pages.is_none() || slices.iter().all(Option::is_some)) && changes_nothing(&physical, base, &wanted) {
        victory_gpu::remap_noop(skip_same());
        if skip_same() {
            return address;
        }
    }
    let spans = change_spans(&physical, &[(base, n * PAGE)], slices.iter().flatten().cloned());
    let _changing = victory_gpu::title_memory_remapping_spans(&spans);
    unmap(&mut physical, base, n * PAGE);
    let Some(pages) = pages else {
        return address;
    };
    let mut i = 0;
    while i < n {
        let Some(first) = slices[i].clone() else {
            tracing::warn!(page = pages[i], "XMemMapPhysicalPages: unknown page");
            return std::ptr::null_mut();
        };
        // One view per run of consecutive slices of one section.
        let run = 1 + slices[i + 1..]
            .iter()
            .zip(1..)
            .take_while(|&(slice, k)| {
                slice.as_ref().is_some_and(|s| {
                    Arc::ptr_eq(&s.section, &first.section) && s.index == first.index + k
                })
            })
            .count();
        if !map(&mut physical, base + i * PAGE, run * PAGE, first) {
            return std::ptr::null_mut();
        }
        i += run;
    }
    address
}

/// One page at each address; null `pages`, or a page number 0, unmaps
/// (the title passes 0 for addresses to clear).
pub extern "system" fn XMemMapPhysicalPagesScatter(
    addresses: *const *mut c_void,
    n: usize,
    pages: *const usize,
) -> BOOL {
    if addresses.is_null() {
        return 0;
    }
    lift_thread();
    if side_by_side() > 1 && n > 1 {
        // Read before any lock is taken, as in `XMemMapPhysicalPages`.
        let wanted: Vec<(usize, usize)> = (0..n)
            // SAFETY: the title passes `n` addresses and, unless null, `n` pages.
            .map(|i| unsafe { (*addresses.add(i) as usize, if pages.is_null() { 0 } else { *pages.add(i) }) })
            .collect();
        if wanted.iter().all(|w| w.0 % PAGE == 0) {
            return scatter(&wanted).into();
        }
    }
    for i in 0..n {
        // SAFETY: the title passes `n` addresses and, unless null, `n` pages.
        let (address, page) = unsafe {
            (
                *addresses.add(i),
                if pages.is_null() || *pages.add(i) == 0 {
                    std::ptr::null()
                } else {
                    pages.add(i)
                },
            )
        };
        if XMemMapPhysicalPages(address, 1, page).is_null() {
            return 0;
        }
    }
    1
}

/// Maps the physical pages shown at `[from, from + len)` at `to` as well,
/// in place of what `to` shows; `from` 0 unmaps. The GPU's page-mapping
/// copies (`victory_gpu`, queue `CopyPageMappingsBatchX`):
/// the title maps pages into a pool view, then has the GPU map them into its tiled
/// heap. Page by page; false if a source page is not mapped physical memory.
pub fn map_alias(to: u64, from: u64, len: u64) -> bool {
    let (to, from, len) = (to as usize, from as usize, len as usize);
    let _costed = Costed::begin(None);
    let _busy = Busy::begin();
    let mut physical = physical();
    // As in `XMemMapPhysicalPages`: no read in place meets the gap.
    let shown: Vec<Slice> =
        if from == 0 { Vec::new() } else { (0..len).step_by(PAGE).filter_map(|k| physical.slice_at(from + k)).collect() };
    victory_gpu::remap_alive(physical.views.len());
    if from == 0 {
        unmapping_noted(&physical, to, len.div_ceil(PAGE));
    } else {
        back_again(to, &shown.iter().cloned().map(Some).collect::<Vec<_>>());
    }
    if from == 0 || shown.len() == len.div_ceil(PAGE) {
        let wanted: Vec<Option<Slice>> =
            if from == 0 { vec![None; len.div_ceil(PAGE)] } else { shown.iter().cloned().map(Some).collect() };
        if changes_nothing(&physical, to, &wanted) {
            victory_gpu::remap_noop(skip_same());
            if skip_same() {
                return true;
            }
        }
    }
    let spans = change_spans(&physical, &[(to, len)], shown);
    let _changing = victory_gpu::title_memory_remapping_spans(&spans);
    unmap(&mut physical, to, len);
    for k in (0..len).step_by(PAGE) {
        if from == 0 {
            break;
        }
        let at = from + k;
        let Some(slice) = physical.slice_at(at) else {
            return false;
        };
        if !map(&mut physical, to + k, PAGE, slice) {
            return false;
        }
    }
    true
}

/// [`map_alias`] of many ranges, in order.
pub fn map_aliases(ranges: &[(u64, u64, u64)]) -> bool {
    let _costed = Costed::begin(None);
    lift_thread();
    if side_by_side() <= 1 {
        return ranges.iter().all(|&(to, from, len)| map_alias(to, from, len));
    }
    // By the page: the address, and the one whose page it is to show.
    let pages: Vec<(usize, Option<usize>)> = ranges
        .iter()
        .flat_map(|&(to, from, len)| {
            (0..len as usize).step_by(PAGE).map(move |k| (to as usize + k, (from != 0).then_some(from as usize + k)))
        })
        .collect();
    if pages.iter().any(|p| p.0 % PAGE != 0 || p.1.is_some_and(|from| from % PAGE != 0)) {
        return ranges.iter().all(|&(to, from, len)| map_alias(to, from, len));
    }
    let mut ok = true;
    let mut at = 0;
    while at < pages.len() {
        let _busy = Busy::begin();
        let mut physical = physical();
        let mut ops: Vec<Op> = Vec::new();
        let mut touched = std::collections::HashSet::new();
        for &(to, from) in &pages[at..] {
            // A page the group changes already, or one it would be mapped
            // from: after it.
            if ops.len() == GROUP || touched.contains(&to) || from.is_some_and(|from| touched.contains(&from)) {
                break;
            }
            let slice = from.map(|from| physical.slice_at(from));
            ok &= !matches!(slice, Some(None));
            touched.insert(to);
            ops.push(Op::new(to, slice.flatten()));
            at += 1;
        }
        victory_gpu::remap_alive(physical.views.len());
        // Pages that show what they are to show already.
        let before = ops.len();
        ops.retain(|op| {
            let same = changes_nothing(&physical, op.at, std::slice::from_ref(&op.slice));
            if same {
                victory_gpu::remap_noop(skip_same());
            }
            !(same && skip_same())
        });
        if ops.is_empty() && before > 0 {
            continue;
        }
        // How many views the group could be: pages next to each other at
        // addresses next to each other.
        let runs = 1 + ops
            .windows(2)
            .filter(|w| {
                let next = w[1].at == w[0].at + PAGE
                    && match (&w[0].slice, &w[1].slice) {
                        (Some(a), Some(b)) => Arc::ptr_eq(&a.section, &b.section) && b.index == a.index + 1,
                        (None, None) => true,
                        _ => false,
                    };
                !next
            })
            .count();
        victory_gpu::remap_runs(ops.len(), runs.min(ops.len()));
        let spans = {
            let ranges: Vec<(usize, usize)> = ops.iter().map(|op| (op.at, PAGE)).collect();
            change_spans(&physical, &ranges, ops.iter().filter_map(|op| op.slice.clone()))
        };
        let _changing = victory_gpu::title_memory_remapping_spans(&spans);
        ok &= change(&mut physical, ops);
    }
    ok
}

/// Maps (page number not 0) or unmaps each address; false if a page is not
/// the title's or the host refuses one.
fn scatter(wanted: &[(usize, usize)]) -> bool {
    let mut ok = true;
    let mut at = 0;
    while at < wanted.len() {
        let _busy = Busy::begin();
        let mut costed = Costed::begin(None);
        let mut ops: Vec<Op> = Vec::new();
        let mut physical = physical();
        if let Some(costed) = &mut costed {
            costed.waited = costed.started.elapsed().as_nanos() as u64;
        }
        {
            let table = page_table();
            let mut touched = std::collections::HashSet::new();
            for &(to, page) in &wanted[at..] {
                if ops.len() == GROUP || !touched.insert(to) {
                    break;
                }
                let slice = table.pages.get(&page).cloned();
                if page != 0 && slice.is_none() {
                    tracing::warn!(page, "XMemMapPhysicalPagesScatter: unknown page");
                    ok = false;
                }
                ops.push(Op::new(to, slice));
                at += 1;
            }
        }
        if let Some(costed) = &mut costed {
            costed.pages = Some(ops.len());
        }
        victory_gpu::remap_alive(physical.views.len());
        // Pages that show what they are to show already.
        let before = ops.len();
        ops.retain(|op| {
            let same = changes_nothing(&physical, op.at, std::slice::from_ref(&op.slice));
            if same {
                victory_gpu::remap_noop(skip_same());
            }
            !(same && skip_same())
        });
        if ops.is_empty() && before > 0 {
            continue;
        }
        // How many views the group could be: pages next to each other at
        // addresses next to each other.
        let runs = 1 + ops
            .windows(2)
            .filter(|w| {
                let next = w[1].at == w[0].at + PAGE
                    && match (&w[0].slice, &w[1].slice) {
                        (Some(a), Some(b)) => Arc::ptr_eq(&a.section, &b.section) && b.index == a.index + 1,
                        (None, None) => true,
                        _ => false,
                    };
                !next
            })
            .count();
        victory_gpu::remap_runs(ops.len(), runs.min(ops.len()));
        let spans = {
            let ranges: Vec<(usize, usize)> = ops.iter().map(|op| (op.at, PAGE)).collect();
            change_spans(&physical, &ranges, ops.iter().filter_map(|op| op.slice.clone()))
        };
        let _changing = victory_gpu::title_memory_remapping_spans(&spans);
        ok &= change(&mut physical, ops);
    }
    ok
}

/// Pages changed under the locks at once.
const GROUP: usize = 64;

/// How many threads map a group of pages side by side (`VICTORY_MAP_THREADS`;
/// 8 unless set; 1: the caller alone, a page after the other; `auto`: 1 while
/// mapping takes little of the time, [`WIDE`] while the title streams as fast
/// as its pages are mapped, [`Busy`]).
///
/// shortcut: `auto` is not the default. The intro's diner was there in time
/// with it (one run, textures-d3), but in the dorm, where each call takes 0.3
/// ms of something that only one at a time gets (until a step of the mission,
/// after which it takes 0.01), 16 threads map no more pages than one, and the
/// groups hold the mapping lock: 260 ms a frame against 125 (textures-d4, -d2).
///
/// Mapping and unmapping a view wait for a lock that every protection change
/// of a view takes too, and our guards make 100,000 of those a second, from
/// many threads, in the world: 0.2 to 4 ms a page. One thread stands in that
/// queue once at a time. In a bench (60,000 views, five threads changing
/// protections) one thread mapped 1,500 pages a second, eight 30,000.
fn side_by_side() -> usize {
    // Diagnostics: 1 and 8 by turns.
    #[cfg(all(windows, feature = "diagnostics"))]
    if let Some(on) = victory_gpu::switched("VICTORY_MAP_THREADS") {
        return if on { 8 } else { 1 };
    }
    match asked_threads() {
        Some(n) => n,
        None if BUSY.2.load(Ordering::Relaxed) => WIDE,
        None => 1,
    }
}

/// Threads while the title streams fast: they stand in the host's queue side
/// by side, each for a millisecond or two a page in the world's first seconds.
const WIDE: usize = 16;

/// `VICTORY_MAP_THREADS` as a number; `None`: by how much there is to map.
fn asked_threads() -> Option<usize> {
    static ASKED: LazyLock<Option<usize>> = LazyLock::new(|| {
        match std::env::var("VICTORY_MAP_THREADS") {
            Ok(v) if v.trim() == "auto" => None,
            v => Some(v.ok().and_then(|v| v.trim().parse().ok()).unwrap_or(8).clamp(1, 32)),
        }
    });
    *ASKED
}

/// Of the window under way: when it began, the nanoseconds spent mapping in
/// it; and whether the last one was busy.
static BUSY: (Mutex<Option<std::time::Instant>>, AtomicU64, std::sync::atomic::AtomicBool) =
    (Mutex::new(None), AtomicU64::new(0), std::sync::atomic::AtomicBool::new(false));

/// Counts the time a mapping call of the title's takes, as long as it lives.
/// More than a quarter of a window, and the calls are what loading waits for
/// (one thread of the title's makes them); less than a twentieth, they are
/// not any more.
struct Busy(std::time::Instant);

impl Busy {
    fn begin() -> Busy {
        Busy(std::time::Instant::now())
    }
}

/// Whether mapping is busy after a window of `window` with `spent` in it.
fn busy_after(was: bool, spent: std::time::Duration, window: std::time::Duration) -> bool {
    spent * if was { 20 } else { 4 } > window
}

impl Drop for Busy {
    fn drop(&mut self) {
        const WINDOW: std::time::Duration = std::time::Duration::from_millis(250);
        let now = std::time::Instant::now();
        let all = BUSY.1.fetch_add((now - self.0).as_nanos() as u64, Ordering::Relaxed) + (now - self.0).as_nanos() as u64;
        let mut began = BUSY.0.lock().unwrap_or_else(|e| e.into_inner());
        let window = now - *began.get_or_insert(self.0);
        if window < WINDOW {
            return;
        }
        *began = Some(now);
        BUSY.1.store(0, Ordering::Relaxed);
        let was = BUSY.2.load(Ordering::Relaxed);
        let is = busy_after(was, std::time::Duration::from_nanos(all), window);
        if was != is {
            BUSY.2.store(is, Ordering::Relaxed);
            static SAID: AtomicU64 = AtomicU64::new(0);
            if asked_threads().is_none() && SAID.fetch_add(1, Ordering::Relaxed) < 200 {
                tracing::info!(
                    "title pages are mapped by {} (VICTORY_MAP_THREADS): {:.0} ms of the last {:.0} ms went into mapping calls",
                    if is { "several threads" } else { "the caller alone" },
                    all as f64 / 1e6,
                    window.as_secs_f64() * 1e3
                );
            }
        }
    }
}

/// A page of address space to unmap and, with a slice, map anew.
struct Op {
    at: usize,
    slice: Option<Slice>,
    /// A view of this page alone is there, to be unmapped.
    had: bool,
    /// The placeholder is the page's own (or will be, after the unmapping).
    own: bool,
}

impl Op {
    fn new(at: usize, slice: Option<Slice>) -> Op {
        Op { at, slice, had: false, own: false }
    }

    /// The system calls; whether the host did as asked.
    fn run(&self) -> bool {
        if self.had {
            // SAFETY: a view we mapped; it becomes a placeholder again.
            let gone = counted(Call::Unmap, || unsafe {
                UnmapViewOfFile2(
                    GetCurrentProcess(),
                    MEMORY_MAPPED_VIEW_ADDRESS { Value: self.at as *mut c_void },
                    MEM_PRESERVE_PLACEHOLDER,
                )
            });
            if gone == 0 {
                return false;
            }
        }
        let Some(slice) = &self.slice else {
            return true;
        };
        show(self.at, PAGE, slice, self.own)
    }
}

/// Does `ops`, each of another page, side by side: first what is noted of
/// the pages goes, then the system calls, then what is there now is noted.
/// With [`PHYSICAL`] and the change of mapping (`title_memory_remapping`)
/// held.
fn change(physical: &mut Physical, mut ops: Vec<Op>) -> bool {
    for op in &mut ops {
        let there = physical
            .views
            .range(..=op.at)
            .next_back()
            .filter(|(base, view)| op.at < **base + view.0)
            .map(|(base, view)| (*base, view.0));
        match there {
            Some((base, PAGE)) if base == op.at => {
                if let Some((size, slice)) = physical.views.remove(&op.at) {
                    shown_mut().forget(op.at, size, &slice);
                    victory_gpu::remap_views(1, size as u64, 0);
                }
                victory_gpu::title_memory_unmapping(op.at, PAGE);
                physical.holes.remove(&op.at);
                (op.had, op.own) = (true, lean());
            }
            // Part of a larger view.
            Some(_) => {
                unmap(physical, op.at, PAGE);
            }
            None => {}
        }
        if op.had {
            continue;
        }
        op.own = physical.holes.remove(&op.at) == Some(PAGE) && lean();
        if op.slice.is_some() && !op.own {
            // Cut out of a larger placeholder here, not side by side: a
            // thread that maps a piece while others cut the same one can
            // fail.
            split(op.at, PAGE);
            op.own = true;
        }
    }
    let done = pool::all(ops);
    let mut ok = true;
    for (op, done) in done {
        match op.slice {
            Some(slice) if done => {
                // As in `map`.
                shown_mut().note(op.at, PAGE, &slice);
                victory_gpu::title_memory_remapped(op.at, PAGE);
                victory_gpu::title_memory_view(op.at, PAGE, slice.section.handle as usize, (slice.index * PAGE) as u64);
                physical.views.insert(op.at, (PAGE, slice));
            }
            None if op.had && done => {
                physical.holes.insert(op.at, PAGE);
            }
            _ => ok &= done,
        }
    }
    ok
}

/// The threads that do the system calls of [`change`].
mod pool {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex, OnceLock};

    use super::{Op, side_by_side};

    struct Batch {
        ops: Vec<(Op, AtomicBool)>,
        next: AtomicUsize,
        /// Ops not done yet.
        left: AtomicUsize,
        over: (Mutex<bool>, Condvar),
    }

    impl Batch {
        /// Does ops until none is left to begin.
        fn work(&self) {
            loop {
                let i = self.next.fetch_add(1, Ordering::Relaxed);
                let Some((op, done)) = self.ops.get(i) else {
                    return;
                };
                done.store(op.run(), Ordering::Release);
                if self.left.fetch_sub(1, Ordering::AcqRel) == 1 {
                    *self.over.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
                    self.over.1.notify_all();
                }
            }
        }
    }

    struct Pool {
        batches: Mutex<VecDeque<Arc<Batch>>>,
        more: Condvar,
    }

    fn pool() -> &'static Pool {
        static POOL: OnceLock<Pool> = OnceLock::new();
        static STARTED: std::sync::Once = std::sync::Once::new();
        let pool = POOL.get_or_init(|| Pool { batches: Mutex::default(), more: Condvar::new() });
        STARTED.call_once(|| {
            let started = (1..super::asked_threads().unwrap_or(super::WIDE).max(side_by_side()))
                .filter(|i| std::thread::Builder::new().name(format!("mapping {i}")).spawn(|| serve(pool)).is_ok())
                .count();
            tracing::info!(started, "threads that map pages side by side (VICTORY_MAP_THREADS=1: none)");
        });
        pool
    }

    fn serve(pool: &Pool) {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
        };
        // SAFETY: a plain call on our own thread.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
        let mut batches = pool.batches.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let Some(batch) = batches.front().cloned() else {
                batches = pool.more.wait(batches).unwrap_or_else(|e| e.into_inner());
                continue;
            };
            if batch.next.load(Ordering::Relaxed) >= batch.ops.len() {
                // All begun: nobody needs to see it any more.
                if batches.front().is_some_and(|b| Arc::ptr_eq(b, &batch)) {
                    batches.pop_front();
                }
                continue;
            }
            drop(batches);
            batch.work();
            batches = pool.batches.lock().unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Runs `ops`; each with whether the host did it.
    pub(super) fn all(ops: Vec<Op>) -> Vec<(Op, bool)> {
        // Waking the others takes longer than a few quick calls.
        if ops.len() < 3 {
            return ops
                .into_iter()
                .map(|op| {
                    let done = op.run();
                    (op, done)
                })
                .collect();
        }
        let n = ops.len();
        let batch = Arc::new(Batch {
            ops: ops.into_iter().map(|op| (op, AtomicBool::new(false))).collect(),
            next: AtomicUsize::new(0),
            left: AtomicUsize::new(n),
            over: Default::default(),
        });
        let pool = pool();
        pool.batches.lock().unwrap_or_else(|e| e.into_inner()).push_back(batch.clone());
        if n > side_by_side() {
            pool.more.notify_all();
        } else {
            (1..n).for_each(|_| pool.more.notify_one());
        }
        batch.work();
        let mut over = batch.over.0.lock().unwrap_or_else(|e| e.into_inner());
        while !*over {
            over = batch.over.1.wait(over).unwrap_or_else(|e| e.into_inner());
        }
        drop(over);
        // No worker changes it any more (one may still hold it for a moment).
        batch
            .ops
            .iter()
            .map(|(op, done)| {
                let op = Op { at: op.at, slice: op.slice.clone(), had: op.had, own: op.own };
                (op, done.load(Ordering::Acquire))
            })
            .collect()
    }
}

/// Maps `slice` and the slices after it over `[base, base + len)`, which
/// must lie in one placeholder.
fn map(physical: &mut Physical, base: usize, len: usize, slice: Slice) -> bool {
    let own = physical.holes.remove(&base) == Some(len) && lean();
    if !show(base, len, &slice, own) {
        return false;
    }
    // Noted before the GPU side is told: bytes DirectStorage put in earlier,
    // without notice at these addresses ([`pages_written`]), are there by
    // the time the copies of them go.
    shown_mut().note(base, len, &slice);
    // New contents, read-write: the GPU side's copies no longer guard it.
    victory_gpu::title_memory_remapped(base, len);
    // What the range shows now, for the GPU side's in-place census.
    victory_gpu::title_memory_view(base, len, slice.section.handle as usize, (slice.index * PAGE) as u64);
    physical.views.insert(base, (len, slice));
    true
}

/// Cuts `[base, base + len)` out of the placeholder it is in (which fails
/// harmlessly when the range is the whole placeholder).
fn split(base: usize, len: usize) {
    // SAFETY: acts only on a placeholder.
    counted(Call::Split, || unsafe {
        VirtualFree(
            base as *mut c_void,
            len,
            MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
        )
    });
}

/// The system calls of [`map`]; `own`: the placeholder at `base` is `len`
/// long already.
fn show(base: usize, len: usize, slice: &Slice, own: bool) -> bool {
    let map_view = || {
        // SAFETY: maps the section over a placeholder; acts only on one.
        counted(Call::Map, || unsafe {
            MapViewOfFile3(
                slice.section.handle,
                GetCurrentProcess(),
                base as *const c_void,
                (slice.index * PAGE) as u64,
                len,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            )
        })
    };
    let mut view = if own { map_view() } else { MEMORY_MAPPED_VIEW_ADDRESS { Value: std::ptr::null_mut() } };
    if view.Value as usize != base {
        split(base, len);
        view = map_view();
    }
    if view.Value as usize != base {
        tracing::warn!(
            address = format_args!("{base:#x}"),
            len,
            error = %std::io::Error::last_os_error(),
            "mapping physical pages failed (not a placeholder?)"
        );
        return false;
    }
    if !slice.section.commit_shown(slice.index, base, len) {
        // SAFETY: the view just mapped, back to a placeholder.
        unsafe { UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER) };
        return false;
    }
    true
}

/// Commits the section pages a view shows (once per page, whichever view).
/// Whether the title's physical pages are locked in RAM as they are
/// committed (`VICTORY_LOCK_SECTIONS=1`; off).
///
/// Kernel trace of the owner's run of 2026-11-28 14:01, with Microsoft's
/// symbols: every push-lock wait of the title's `NtMapViewOfSectionEx` in
/// the worst 5.5 s (454, 336 ms) was in `MiInsertVad`, and the thread that
/// let it go on was Windows' large-page rebuilder (`MiRebuildLargePages` <
/// `MiRebuildLargePage` < `MiFindContiguousPagesEx` < `MiTradePage` <
/// `MiTrimSharedPage` < `MiTrimSection`): to make 2 MiB pages it moves pages
/// of these sections elsewhere, holding the section's lock while it does.
/// A locked page is not moved, nor trimmed. They are locked through the kept
/// whole view of their section ([`Section::whole`]); the minimum working set
/// is raised when the lock needs it. Our own trims of title memory
/// (`VICTORY_TITLE_TRIM`, `VICTORY_POOL_TRIM_S`) are off with it: unlocking
/// a locked page unlocks it.
fn lock_sections() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| std::env::var_os("VICTORY_LOCK_SECTIONS").is_some_and(|v| v == "1"));
    *ON
}

/// Bytes of section pages locked, and those a lock was refused for.
static LOCKED: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

/// Sets the bits of `[first, first + n)` in `bits`; how many were clear.
fn newly_set(bits: &[std::sync::atomic::AtomicU64], first: usize, n: usize) -> usize {
    use std::sync::atomic::Ordering::AcqRel;
    (first..first + n)
        .filter(|&p| bits.get(p / 64).is_some_and(|w| w.fetch_or(1 << (p % 64), AcqRel) & 1 << (p % 64) == 0))
        .count()
}

/// The room above the minimum working set a raise for a lock asks for
/// ([`lock_range`]): what the lock needs and this much. A raise of a quarter
/// of the minimum (+4 GB on a 16 GB floor, run of 2026-11-28 16:19) was more
/// than Windows grants, was not checked, and every lock after the first
/// 47 MB was refused.
const LOCK_RAISE_STEP: usize = 256 << 20;

/// The minimum working set a lock of `len` bytes needs with `locked` bytes
/// locked already: those, it and [`LOCK_RAISE_STEP`]. Bounded by what is
/// locked: raises cannot pile up.
fn lock_raise(locked: usize, len: usize) -> usize {
    (locked + len + LOCK_RAISE_STEP).next_multiple_of(64 << 10)
}

/// The maximum working set set with a minimum raised to `need`: over that
/// minimum (one equal to it is refused as invalid), not under the maximum
/// `max` in force, and over the working set of `held` bytes.
///
/// Windows trims the process down to the maximum at the very call that sets
/// one under its working set, soft as the maximum is (measured 2026-11-28 on
/// Windows 11 build 26300: 330 MB became 96 MB at the call). With the locks
/// alone the maximum in force is Windows' own 1.4 MB or the last raise's, so
/// a maximum of the minimum and 256 MiB took out of RAM, at every raise, all
/// but the locked pages and half a GiB.
fn lock_raise_maximum(need: usize, max: usize, held: usize) -> usize {
    max.max(need + LOCK_RAISE_STEP).max(held + LOCK_RAISE_STEP)
}

/// The process's working set in bytes; 0 if Windows does not say.
fn working_set() -> usize {
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process and a sized structure.
    if unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) } == 0 {
        return 0;
    }
    counters.WorkingSetSize
}

/// Locks `[at, at + len)` of a kept section view in RAM; true if it did
/// (the caller counts it: [`Section::counted_locked`]).
///
/// Not while the PC has under 2 GB free. No lock of ours is held across a
/// `VirtualLock`: a lock of pages just committed brings them in, and 32
/// DirectStorage workers and the title's mapping calls (which hold the
/// mapping state) must not wait in line for one another's page-ins. Only
/// when Windows says the minimum working set is too small
/// (`ERROR_WORKING_SET_QUOTA`) is the minimum read and raised, under the one
/// lock every writer of the limits takes (`victory_gpu::limits_lock`, the
/// floor's too): to what is locked, this lock and [`LOCK_RAISE_STEP`], and
/// never lower than it is. A raise that leaves the lock refused stays (it is
/// bounded by what is locked) and further raises wait [`LOCK_BACKOFF_MS`];
/// a minimum already above that means the quota is something else (run of
/// 2026-11-28 16:19 refused locks with a minimum of a GiB and more and 47 MB
/// locked): said, and no raise. The first five refusals are said in full.
fn lock_range(at: usize, len: usize) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    use windows_sys::Win32::System::Memory::{
        GetProcessWorkingSetSizeEx, QUOTA_LIMITS_HARDWS_MAX_DISABLE, QUOTA_LIMITS_HARDWS_MIN_ENABLE,
        SetProcessWorkingSetSizeEx, VirtualLock,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    const ERROR_WORKING_SET_QUOTA: i32 = 1453;
    static SAID: AtomicUsize = AtomicUsize::new(0);
    static BACKOFF_UNTIL: AtomicU64 = AtomicU64::new(0);
    let free = || {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: plain data the call fills in.
        unsafe {
            let mut m: MEMORYSTATUSEX = std::mem::zeroed();
            m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
            GlobalMemoryStatusEx(&mut m);
            m.ullAvailPhys
        }
    };
    let limits = || {
        let (mut min, mut max, mut flags) = (0usize, 0usize, 0u32);
        // SAFETY: our own process; plain data the call fills in.
        unsafe { GetProcessWorkingSetSizeEx(GetCurrentProcess(), &mut min, &mut max, &mut flags) };
        (min, max, flags)
    };
    let refused = |why: &str, error: Option<std::io::Error>| {
        LOCKED[1].fetch_add(len, Relaxed);
        if SAID.fetch_add(1, Relaxed) < 5 {
            let (min, max, flags) = limits();
            tracing::warn!(
                error = error.map(|e| e.to_string()),
                len,
                min_mb = min >> 20,
                max_mb = max >> 20,
                flags,
                free_mb = free() >> 20,
                locked_mb = LOCKED[0].load(Relaxed) >> 20,
                "section pages locked in RAM (VICTORY_LOCK_SECTIONS): a lock refused ({why}); the pages stay unlocked"
            );
        }
        false
    };
    // Not while the PC is short of memory: locked pages are ones Windows
    // cannot take back, and the graphics driver needs the PC's memory too
    // (the card was lost at 1.1 GB free, run of 2026-11-28 14:05). The pages
    // locked are ones just committed for a write, in RAM anyway: 2 GB, not 4
    // (Series S runs of 2026-11-28 16:03 and 16:08 had a median of 4.1 and
    // 4.8 GB free and dipped to 1.6 and 3.3 GB while streaming).
    if free() < LOCK_FREE_LEAST {
        return refused("the PC has under 2 GB free", None);
    }
    if GAVE_BACK.load(Relaxed) {
        return refused("pages given back lately: none locked until the PC has 3.5 GB free", None);
    }
    let try_lock = || {
        // SAFETY: committed pages of a view we keep mapped.
        unsafe { VirtualLock(at as *const c_void, len) != 0 }
    };
    if try_lock() {
        return true;
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_WORKING_SET_QUOTA) {
        return refused("not the quota", Some(error));
    }
    if clock_ms() < BACKOFF_UNTIL.load(Relaxed) {
        return refused("the quota, raises waiting", Some(error));
    }
    let backoff = || BACKOFF_UNTIL.store(clock_ms() + LOCK_BACKOFF_MS, Relaxed);
    // The limits, read and raised under the lock every writer of them takes;
    // the lock retried after it is let go.
    {
        let _limits = victory_gpu::limits_lock();
        if clock_ms() < BACKOFF_UNTIL.load(Relaxed) {
            return refused("the quota, raises waiting", None);
        }
        let (mut min, mut max, mut flags) = (0usize, 0usize, 0u32);
        // SAFETY: our own process; plain data the call fills in.
        if unsafe { GetProcessWorkingSetSizeEx(GetCurrentProcess(), &mut min, &mut max, &mut flags) } == 0 {
            backoff();
            return refused("the minimum working set unknown", Some(std::io::Error::last_os_error()));
        }
        let _ = flags;
        let need = lock_raise(LOCKED[0].load(Relaxed), len);
        // A minimum above `need` (raised by another thread meanwhile, or the
        // floor's) is left as it is: the retry below tells.
        if min < need {
            if free() < LOCK_FREE_LEAST + len as u64 + LOCK_RAISE_STEP as u64 {
                return refused("the PC has too little free for a raise", None);
            }
            // The maximum stays over the working set, or Windows trims the
            // process to it at the call: no raise without a reading of it.
            let held = working_set();
            if held == 0 {
                backoff();
                return refused("the working set unknown", None);
            }
            // SAFETY: our own process.
            let set = unsafe {
                SetProcessWorkingSetSizeEx(
                    GetCurrentProcess(),
                    need,
                    lock_raise_maximum(need, max, held),
                    QUOTA_LIMITS_HARDWS_MIN_ENABLE | QUOTA_LIMITS_HARDWS_MAX_DISABLE,
                ) != 0
            };
            if !set {
                backoff();
                return refused("a larger minimum working set refused", Some(std::io::Error::last_os_error()));
            }
        }
    }
    if try_lock() {
        return true;
    }
    backoff();
    refused("the quota, with the minimum above what is locked and this", Some(std::io::Error::last_os_error()))
}

/// The least of the PC's memory free under which nothing is locked.
const LOCK_FREE_LEAST: u64 = 2 << 30;
/// How long raises for locks wait after one that did not help.
const LOCK_BACKOFF_MS: u64 = 10_000;

/// Under this much of the PC's memory free, locked pages are given back
/// ([`give_back`]). The lock refuses new locks under 2 GB free, but kept
/// what it held: in the owner's run of 2026-11-28 18:10 (Series S, FSR
/// quality, ray tracing) 4.5 GB stayed locked while the PC's free memory
/// fell to 415 MB and then 18 MB, with 200,000 page faults in a frame.
const GIVE_BACK_BELOW: u64 = 1536 << 20;
/// What a give-back brings the PC's free memory up to, as far as the locks
/// can: what is missing to this is unlocked, half a GiB at least.
const GIVE_BACK_TO: u64 = 3 << 30;
/// After a give-back no page is locked again until the PC has this much
/// free: locking what was just given back would give it back again. (Pages
/// are locked as they are first committed: those given back, and those
/// committed meanwhile, stay unlocked for as long as their section lives.)
const LOCK_RESUME_FREE: u64 = 3584 << 20;
/// What a give-back unlocked shows as free only once Windows has trimmed it
/// and written it out (dirty pages of pagefile-backed sections go through
/// the modified list): for this long it is counted as on its way, and the
/// next give-back asks only for what is missing beyond it.
const GIVE_BACK_SETTLE_MS: u64 = 3000;
/// Under this much free a give-back does not wait for the last one to show.
const GIVE_BACK_URGENT: u64 = 512 << 20;

/// Sections with pages locked, as they were first locked: what a give-back
/// looks through (a section the title freed may live on in its views, out
/// of the page table, with its pages locked).
static LOCKED_SECTIONS: Mutex<Vec<std::sync::Weak<Section>>> = Mutex::new(Vec::new());
/// How often the PC's free memory is looked at (it fell from 415 MB to
/// 18 MB within a second in the run of 18:10).
const GIVE_BACK_LOOK_MS: u64 = 250;

/// Whether the PC short of RAM first has the runtime shed what is ours and
/// made again when needed (`victory_gpu::ram_short_shed`), and the locks
/// wait [`SHED_WAIT_MS`] for it, before any locked page is given back
/// (`VICTORY_SHED_BEFORE_UNLOCK=0`: given back at once, as before). The
/// kernel trace of 2026-11-29 02:38: after give-backs had unlocked 3.4 of
/// 4.2 GB, 93 % of the title's mapping calls' waits were Windows' large-page
/// rebuilder moving its unlocked pages.
fn shed_before_unlock() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| std::env::var_os("VICTORY_SHED_BEFORE_UNLOCK").is_none_or(|v| v != "0"));
    *ON
}
/// How long the locks wait for a shed before giving back.
const SHED_WAIT_MS: u64 = 1500;
/// How long after one ask another may be made.
const SHED_AGAIN_MS: u64 = 5000;
/// Under this much free nothing waits for a shed.
const SHED_URGENT: u64 = 768 << 20;

/// A give-back happened and the PC has not had [`LOCK_RESUME_FREE`] free
/// since: [`lock_range`] locks nothing.
static GAVE_BACK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The PC's physical memory free (available) in bytes.
fn free_ram() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data the call fills in.
    unsafe {
        let mut m: MEMORYSTATUSEX = std::mem::zeroed();
        m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut m) == 0 {
            return u64::MAX;
        }
        m.ullAvailPhys
    }
}

/// Clears up to `most` set bits of the first `pages` bits of `bits`, in
/// runs of consecutive pages: the runs, by first page and length, of the
/// bits this call cleared (a bit cleared by another thread meanwhile is not
/// in them).
fn take_locked_runs(bits: &[std::sync::atomic::AtomicU64], pages: usize, most: usize) -> Vec<(usize, usize)> {
    use std::sync::atomic::Ordering::AcqRel;
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut taken = 0;
    for p in 0..pages.min(bits.len() * 64) {
        if taken >= most {
            break;
        }
        let bit = 1u64 << (p % 64);
        if bits[p / 64].fetch_and(!bit, AcqRel) & bit == 0 {
            continue;
        }
        taken += 1;
        match runs.last_mut() {
            Some((first, n)) if *first + *n == p => *n += 1,
            _ => runs.push((p, 1)),
        }
    }
    runs
}

/// How many bytes a give-back unlocks with `free` bytes free and `locked`
/// bytes locked: what is missing to [`GIVE_BACK_TO`], half a GiB at least,
/// no more than what is locked. (The caller counts what was given back
/// lately as free already.)
fn give_back_bytes(free: u64, locked: u64) -> u64 {
    GIVE_BACK_TO.saturating_sub(free).max(512 << 20).min(locked)
}

/// Starts [`give_back`]'s watch once, with the first page locked.
fn watch_free_for_locks() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("victory-lock-give-back".into()).spawn(|| {
            // The give-backs of the last [`GIVE_BACK_SETTLE_MS`]: when, and
            // what each unlocked (all of them are on their way: in the run of
            // 2026-11-28 20:57 only the last was counted, and five give-backs
            // in one second unlocked all 4.7 GB).
            let mut lately: std::collections::VecDeque<(u64, u64)> = std::collections::VecDeque::new();
            // When ours was last asked to be shed (`shed_before_unlock`).
            let mut shed_at = 0u64;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(GIVE_BACK_LOOK_MS));
                let free = free_ram();
                if free == u64::MAX {
                    continue;
                }
                if GAVE_BACK.load(Ordering::Relaxed) && free >= LOCK_RESUME_FREE {
                    GAVE_BACK.store(false, Ordering::Relaxed);
                    tracing::info!(
                        free_mb = free >> 20,
                        "section pages locked in RAM (VICTORY_LOCK_SECTIONS): the PC has 3.5 GB free again; pages committed from now on are locked (those given back stay unlocked)"
                    );
                }
                if free >= GIVE_BACK_BELOW || LOCKED[0].load(Ordering::Relaxed) == 0 {
                    continue;
                }
                let now = clock_ms();
                // Ours first (`VICTORY_SHED_BEFORE_UNLOCK`): what the runtime
                // makes again when needed goes at its next sweep, and the
                // locks wait for that a moment, unless the PC is nearly out.
                if shed_before_unlock() && free >= SHED_URGENT {
                    if now.saturating_sub(shed_at) >= SHED_AGAIN_MS {
                        victory_gpu::ram_short_shed();
                        shed_at = now;
                        continue;
                    }
                    if now.saturating_sub(shed_at) < SHED_WAIT_MS {
                        continue;
                    }
                }
                // What the give-backs of the last seconds unlocked is on its
                // way to free.
                while lately.front().is_some_and(|&(at, _)| now.saturating_sub(at) >= GIVE_BACK_SETTLE_MS) {
                    lately.pop_front();
                }
                let on_its_way = if free >= GIVE_BACK_URGENT { lately.iter().map(|&(_, b)| b).sum() } else { 0 };
                let want = give_back_bytes(free.saturating_add(on_its_way), LOCKED[0].load(Ordering::Relaxed) as u64);
                if on_its_way > 0 && free.saturating_add(on_its_way) >= GIVE_BACK_TO {
                    continue;
                }
                let given = give_back(free, want as usize);
                if given > 0 {
                    lately.push_back((clock_ms(), given as u64));
                }
            }
        });
        if let Err(error) = spawned {
            tracing::warn!(%error, "section pages locked in RAM (VICTORY_LOCK_SECTIONS): the give-back watch did not start; nothing is given back when the PC runs short");
        }
    });
}

/// The PC is short of memory (`free` bytes free, under [`GIVE_BACK_BELOW`]):
/// locks are refused from now until it has [`LOCK_RESUME_FREE`] free, and
/// about `want` bytes of locked pages are unlocked, the sections that hold
/// the most first. The minimum working set the locks raised comes down to
/// what stays locked and a step (unless the floor, `VICTORY_WS_FLOOR`,
/// keeps the minimum: it gives back on its own under 4 GiB free), so that
/// Windows can trim what was unlocked. Returns the bytes unlocked.
///
/// A run whose unlock fails is unlocked a page at a time: a page that was
/// not locked (a lock in flight raced this) is only taken out of the
/// working set and counted as given; one that stays locked keeps its bit.
fn give_back(free: u64, want: usize) -> usize {
    use std::sync::atomic::Ordering::Relaxed;
    use windows_sys::Win32::System::Memory::{
        GetProcessWorkingSetSizeEx, QUOTA_LIMITS_HARDWS_MAX_DISABLE, QUOTA_LIMITS_HARDWS_MIN_ENABLE,
        SetProcessWorkingSetSizeEx, VirtualUnlock,
    };
    const ERROR_NOT_LOCKED: i32 = 158;
    GAVE_BACK.store(true, Relaxed);
    // The sections holding locked pages, the most first (their counts read
    // once, before the sort).
    let mut sections: Vec<(usize, Arc<Section>)> = {
        let mut list = LOCKED_SECTIONS.lock().unwrap_or_else(|e| e.into_inner());
        list.retain(|w| w.upgrade().is_some_and(|s| s.locked.load(Relaxed) > 0));
        let mut seen = std::collections::HashSet::new();
        list.retain(|w| seen.insert(w.as_ptr() as usize));
        list.iter().filter_map(std::sync::Weak::upgrade).map(|s| (s.locked.load(Relaxed), s)).collect()
    };
    sections.sort_unstable_by_key(|(locked, _)| std::cmp::Reverse(*locked));
    let unlock = |at: usize, len: usize| -> Result<(), i32> {
        // SAFETY: pages of a section's kept whole view, mapped while the
        // section lives (held here).
        if unsafe { VirtualUnlock(at as *const c_void, len) } != 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
        }
    };
    let mut given = 0usize;
    for (_, section) in &sections {
        if given >= want {
            break;
        }
        let base = section.window.get().copied().unwrap_or(0);
        if base == 0 {
            continue;
        }
        let runs = take_locked_runs(&section.locked_pages, section.pages, (want - given).div_ceil(PAGE));
        let mut bytes = 0;
        for (first, n) in runs {
            if unlock(base + first * PAGE, n * PAGE).is_ok() {
                bytes += n * PAGE;
                continue;
            }
            for page in first..first + n {
                match unlock(base + page * PAGE, PAGE) {
                    Ok(()) | Err(ERROR_NOT_LOCKED) => bytes += PAGE,
                    // Still locked: its bit back.
                    Err(_) => {
                        section.locked_pages[page / 64].fetch_or(1 << (page % 64), Relaxed);
                    }
                }
            }
        }
        if bytes == 0 {
            continue;
        }
        let _ = section.locked.fetch_update(Relaxed, Relaxed, |l| Some(l.saturating_sub(bytes)));
        let _ = LOCKED[0].fetch_update(Relaxed, Relaxed, |l| Some(l.saturating_sub(bytes)));
        victory_gpu::note_unlocked(bytes as u64);
        given += bytes;
    }
    if given == 0 {
        return 0;
    }
    // The minimum down to what stays locked and a step, unless the floor
    // keeps it.
    let mut lowered = None;
    if !victory_gpu::ws_floor_on() {
        let _limits = victory_gpu::limits_lock();
        let (mut min, mut max, mut flags) = (0usize, 0usize, 0u32);
        // SAFETY: our own process; plain data the call fills in.
        let known = unsafe { GetProcessWorkingSetSizeEx(GetCurrentProcess(), &mut min, &mut max, &mut flags) } != 0;
        let need = lock_raise(LOCKED[0].load(Relaxed), 0);
        let held = working_set();
        if known && min > need && held != 0 {
            // SAFETY: our own process; the maximum over the working set (a
            // maximum under it trims the process at the call).
            let ok = unsafe {
                SetProcessWorkingSetSizeEx(
                    GetCurrentProcess(),
                    need,
                    lock_raise_maximum(need, max, held),
                    QUOTA_LIMITS_HARDWS_MIN_ENABLE | QUOTA_LIMITS_HARDWS_MAX_DISABLE,
                ) != 0
            };
            lowered = Some(if ok { need >> 20 } else { min >> 20 });
        }
    }
    tracing::warn!(
        free_mb = free >> 20,
        given_mb = given >> 20,
        locked_mb = LOCKED[0].load(Relaxed) >> 20,
        minimum_mb = lowered,
        "section pages locked in RAM (VICTORY_LOCK_SECTIONS): the PC is short of memory: pages given back (they stay unlocked); none locked again until it has 3.5 GB free"
    );
    given
}

fn commit(base: usize, len: usize) -> bool {
    if on_wine() {
        return true; // sections are committed whole there
    }
    // SAFETY: `[base, base + len)` is a view of a reserved section.
    if !unsafe { VirtualAlloc(base as *const c_void, len, MEM_COMMIT, PAGE_READWRITE) }.is_null() {
        return true;
    }
    commit_refused(len, "physical pages", std::io::Error::last_os_error());
    false
}

/// Reports memory the host would not give: at the Windows commit limit to
/// `crashes.log`, since the title usually faults soon after on the null it
/// gets; otherwise as a warning.
fn commit_refused(len: usize, what: &str, error: std::io::Error) {
    if error.raw_os_error() == Some(ERROR_COMMITMENT_LIMIT as i32) {
        let mut info = PERFORMANCE_INFORMATION {
            cb: size_of::<PERFORMANCE_INFORMATION>() as u32,
            ..Default::default()
        };
        // SAFETY: the buffer and size describe a writable PERFORMANCE_INFORMATION.
        let queried = unsafe { K32GetPerformanceInfo(&mut info, info.cb) } != 0;
        victory_loader::log_crash(&commit_limit_message(
            len,
            what,
            &error,
            queried.then_some(&info),
        ));
    } else {
        tracing::warn!(len, %error, "committing {what} failed");
    }
}

fn commit_limit_message(
    len: usize,
    what: &str,
    error: &std::io::Error,
    info: Option<&PERFORMANCE_INFORMATION>,
) -> String {
    let mut message = format!(
        "VIctory: Windows commit limit reached while committing {len} bytes of {what}: {error}.\n"
    );
    if let Some(info) = info {
        use std::fmt::Write;

        let committed = info.CommitTotal * info.PageSize / MIB;
        let limit = info.CommitLimit * info.PageSize / MIB;
        let _ = writeln!(
            message,
            "System commit: {committed} MiB of {limit} MiB in use."
        );
    }
    message.push_str(
        "Close other applications or increase the Windows paging file size, then retry.\n",
    );
    message
}

/// Returns `[base, base + len)` to placeholders; views reaching past it
/// are mapped again outside it.
fn unmap(physical: &mut Physical, base: usize, len: usize) {
    // No bytes: no view to return. The search below would still find the
    // view holding `base` and cut it in two there, and its range of views
    // starting inside would run backwards (which `BTreeMap` panics on).
    if len == 0 {
        return;
    }
    let end = base + len;
    // Views do not overlap: the one holding `base`, then those starting
    // inside (the GPU's page mappings make one view per page).
    let first = physical
        .views
        .range(..=base)
        .next_back()
        .filter(|(at, (size, _))| *at + size > base)
        .map(|(at, _)| *at);
    let hit: Vec<usize> = first
        .into_iter()
        .chain(physical.views.range(base + 1..end).map(|(at, _)| *at))
        .collect();
    let (mut gone, mut bytes, mut again) = (0u64, 0u64, 0u64);
    for at in hit {
        let Some((size, slice)) = physical.views.remove(&at) else {
            continue;
        };
        gone += 1;
        bytes += size as u64;
        again += u64::from(at < base) + u64::from(at + size > end);
        shown_mut().forget(at, size, &slice);
        if at < base || at + size > end {
            // Parts of it stay, and are mapped again below.
            victory_gpu::title_memory_splitting(at, size);
        }
        victory_gpu::title_memory_unmapping(at, size);
        // SAFETY: a view we mapped; it becomes a placeholder again.
        let gone = counted(Call::Unmap, || unsafe {
            UnmapViewOfFile2(
                GetCurrentProcess(),
                MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: at as *mut c_void,
                },
                MEM_PRESERVE_PLACEHOLDER,
            )
        });
        if gone != 0 && at >= base && at + size <= end {
            physical.holes.insert(at, size);
        }
        if at < base {
            map(physical, at, base - at, slice.clone());
        }
        if at + size > end {
            let index = slice.index + (end - at) / PAGE;
            map(physical, end, at + size - end, Slice { index, ..slice });
        }
    }
    victory_gpu::remap_views(gone, bytes, again);
}

/// The oldest layout we know; newer titles pass other flag values (Minecraft
/// 0x20000001) and read the same leading fields.
#[repr(C)]
#[derive(Debug, Default)]
pub struct WorkingSet {
    pub title_limit: usize,
    pub title_used: usize,
    pub tools_limit: usize,
    pub tools_used: usize,
    pub stack_used: u32,
    pub physical_pages: u32,
    pub gpu_optimal_limit: usize,
    pub gpu_optimal_used: usize,
    pub tools_gpu_optimal_limit: usize,
    pub tools_gpu_optimal_used: usize,
    pub kernel_pool_used: u32,
    pub kernel_pool_limit: u32,
}

/// The title's budget and our process's commit as what it uses. No tools
/// memory: a retail console.
// shortcut: all fields are filled whatever the flags ask for, and use is
// not split by bandwidth class (GPU-optimal use reads 0); track
// allocations per class if a title budgets from that field.
pub extern "system" fn XMemGetWorkingSetStatistics(_which: u32, out: *mut WorkingSet) -> BOOL {
    if out.is_null() {
        return 0;
    }
    let (gpu_optimal, standard) = victory_gpu::console::current().title_memory();
    // The title's own memory: its reservations' committed bytes and its
    // physical pages' (`victory_gpu::membreak::title_committed`), not the
    // whole process's commit, which holds the layer's copies and the card's
    // memory too (27 GB told against a limit of 13.5 GB in run 60).
    let [own, reservations, physical_pages] = victory_gpu::membreak::title_committed();
    let stats = WorkingSet {
        title_limit: gpu_optimal + standard - TRANSFERRED.load(Ordering::Relaxed),
        title_used: own as usize,
        gpu_optimal_limit: gpu_optimal,
        ..Default::default()
    };
    // What the title is told, logged at the first asking and at every
    // 1,024th, with the process's commit beside it (what it was told
    // before: a title that budgets its streaming from that believed itself
    // far over its limit).
    static ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let asked = ASKED.fetch_add(1, Ordering::Relaxed);
    if asked.is_multiple_of(1024) && tracing::enabled!(tracing::Level::INFO) {
        let mut counters = PROCESS_MEMORY_COUNTERS {
            cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..Default::default()
        };
        // SAFETY: our own process and a sized structure.
        let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) } != 0;
        tracing::info!(
            asked = asked + 1,
            which = _which,
            limit_mb = stats.title_limit >> 20,
            used_mb = stats.title_used >> 20,
            reservations_mb = reservations >> 20,
            physical_pages_mb = physical_pages >> 20,
            process_commit_mb = ok.then_some(counters.PagefileUsage >> 20),
            "the title asks how much memory it uses (told its own committed memory, not the process's)"
        );
    }
    // SAFETY: checked non-null; the title passes room for the structure.
    unsafe { out.write(stats) };
    1
}

/// Hands title memory (standard, in 2 MiB pages) to the system. The other
/// transfers involve tools memory, which a retail console has none of.
pub extern "system" fn XMemTransferMemory(kind: u32, size: usize) -> BOOL {
    const TITLE_TO_SYSTEM: u32 = 0;
    tracing::info!(kind, size, "XMemTransferMemory");
    if size == 0 {
        return 1;
    }
    let Some(size) = size.checked_next_multiple_of(2 * MIB) else {
        return 0;
    };
    let standard = victory_gpu::console::current().title_memory().1;
    let moved = kind == TITLE_TO_SYSTEM
        && TRANSFERRED
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |t| {
                t.checked_add(size).filter(|&t| t <= standard)
            })
            .is_ok();
    moved.into()
}

/// The title's own `VirtualFree`. What the GPU side noted of the memory goes
/// first: the address may be other memory's the moment it is free.
extern "system" fn title_virtual_free(address: *mut c_void, size: usize, kind: u32) -> BOOL {
    const MEM_COALESCE_PLACEHOLDERS: u32 = 1;
    // Splitting and joining placeholders changes nothing they show.
    if kind & (MEM_PRESERVE_PLACEHOLDER | MEM_COALESCE_PLACEHOLDERS) == 0 {
        victory_gpu::title_memory_freed(address as usize, size);
    }
    let release = if kind == MEM_RELEASE && size == 0 {
        victory_gpu::membreak::title_release_generation(address as usize)
    } else {
        None
    };
    // SAFETY: the title's own arguments.
    let result = unsafe { VirtualFree(address, size, kind) };
    if result != 0 && let Some(generation) = release {
        victory_gpu::membreak::note_title_release(address as usize, generation);
    }
    result
}

/// Takes title memory `[at, at + len)` out of the working set
/// (`victory_gpu::membreak`, `VICTORY_TITLE_TRIM`): the title's view, and
/// where physical pages are mapped there, our whole-section view of the same
/// pages (`Section::window`, which DirectStorage writes through), so that no
/// view keeps the pages in RAM. Unlocking pages that are not locked takes them
/// out of the working set and keeps their bytes (the modified list, then the
/// page file): the next touch, from any view, brings them back. Nothing in the
/// process locks pages. Returns the bytes asked to leave.
fn trim_title(at: usize, len: usize) -> u64 {
    // Unlocking a locked page unlocks it (`VICTORY_LOCK_SECTIONS`).
    if lock_sections() {
        return 0;
    }
    // The other views, found under the lock and taken out after it: the
    // title's mapping calls wait for it.
    let mut aliases: Vec<(Arc<Section>, usize, usize)> = Vec::new();
    {
        let physical = physical();
        for (&base, (size, slice)) in physical.views.range(..at + len).rev() {
            if base + size <= at {
                break;
            }
            let (lo, hi) = (base.max(at), (base + size).min(at + len));
            if let Some(&window) = slice.section.window.get()
                && window != 0
            {
                aliases.push((slice.section.clone(), window + slice.index * PAGE + (lo - base), hi - lo));
            }
        }
    }
    let mut bytes = unlock(at, len);
    for (_section, from, n) in &aliases {
        bytes += unlock(*from, *n);
    }
    bytes as u64
}

/// `VirtualUnlock` of `[at, at + len)`, in 64 KiB pieces where the range as a
/// whole is refused (a part not committed or not mapped); the bytes asked.
fn unlock(at: usize, len: usize) -> usize {
    use windows_sys::Win32::System::Memory::VirtualUnlock;
    const NOT_LOCKED: i32 = 158;
    let try_range = |from: usize, n: usize| {
        // SAFETY: only takes pages out of the working set; their contents
        // and protection stay.
        let trimming = victory_gpu::remap_clock();
        let ok = unsafe { VirtualUnlock(from as *const c_void, n) } != 0;
        victory_gpu::title_trimmed(trimming);
        ok || std::io::Error::last_os_error().raw_os_error() == Some(NOT_LOCKED)
    };
    if try_range(at, len) {
        return len;
    }
    let (mut done, mut from) = (0, at);
    while from < at + len {
        let next = ((from / PAGE + 1) * PAGE).min(at + len);
        if try_range(from, next - from) {
            done += next - from;
        }
        from = next;
    }
    done
}

pub(crate) fn module() -> HleModule {
    victory_gpu::membreak::register_trimmers(trim_title, trim_pool, lock_sections());
    HleModule {
        name: "xmem",
        dlls: &["xmem.dll", "kernel32.dll", "kernelbase.dll", "api-ms-win-core-memory-*"],
        exports: vec![
            crate::HleExport { name: "VirtualFree", address: title_virtual_free as *const () as usize },
            hle_export!(XMemAlloc),
            hle_export!(XMemFree),
            hle_export!(XMemAllocDefault),
            hle_export!(XMemFreeDefault),
            hle_export!(XMemIsToolsMemAvailable),
            hle_export!(XMemAllocatePhysicalPages),
            hle_export!(XMemFreePhysicalPages),
            hle_export!(XMemMapPhysicalPages),
            hle_export!(XMemMapPhysicalPagesScatter),
            hle_export!(XMemVirtualAlloc),
            hle_export!(XMemVirtualQuery),
            hle_export!(XMemGetWorkingSetStatistics),
            hle_export!(XMemTransferMemory),
        ],
    }
}

#[cfg(test)]
mod pool_trim_tests {
    use super::due_runs;

    #[test]
    fn unshown_pages_leave_ram_after_their_while_in_runs() {
        // (index, since, trimmed); now 100 s, 30 s old at least.
        let pages = vec![(5, 10_000, false), (3, 10_000, false), (4, 69_999, false), (9, 90_000, false), (6, 0, true), (7, 0, false)];
        assert_eq!(due_runs(pages.clone(), 100_000, 30_000, usize::MAX), vec![(3, 3), (7, 1)]);
        // At most so many pages.
        assert_eq!(due_runs(pages, 100_000, 30_000, 2), vec![(3, 2)]);
        assert!(due_runs(Vec::new(), 0, 0, 8).is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A raise for a lock asks for what is locked, the lock and 256 MiB:
    /// never more, so raises cannot pile up over a large minimum.
    #[test]
    fn a_raise_for_a_lock_is_what_is_locked_and_a_step() {
        let gib = 1usize << 30;
        assert_eq!(lock_raise(gib, 64 << 10), gib + (64 << 10) + (256 << 20));
        assert_eq!(lock_raise(0, 1), 256 << 20 | 64 << 10);
        // A 16 GB floor already holds 1 GiB locked and a lock: no raise.
        assert!(16 * gib >= lock_raise(gib, 64 << 10));
    }

    /// The maximum set with a raise stays over the working set (Windows
    /// trims the process to a maximum under it at the call), over the new
    /// minimum, and not under the one in force.
    #[test]
    fn a_raise_for_a_lock_keeps_the_maximum_over_the_working_set() {
        let (gib, step) = (1usize << 30, 256usize << 20);
        // The locks alone: Windows' own maximum, 12 GiB held.
        assert_eq!(lock_raise_maximum(gib, 1380 << 10, 12 * gib), 12 * gib + step);
        // A larger maximum in force stays.
        assert_eq!(lock_raise_maximum(gib, 20 * gib, 12 * gib), 20 * gib);
        // Little held: over the new minimum (one equal to it is refused).
        assert_eq!(lock_raise_maximum(2 * gib, 0, 100 << 20), 2 * gib + step);
    }

    /// A give-back clears locked pages in runs, no more than asked, and only
    /// the bits that were set.
    #[test]
    fn a_give_back_takes_locked_pages_in_runs() {
        let bits: Vec<std::sync::atomic::AtomicU64> = (0..2).map(|_| std::sync::atomic::AtomicU64::new(0)).collect();
        newly_set(&bits, 2, 3); // 2, 3, 4
        newly_set(&bits, 62, 4); // 62..66, across the word
        newly_set(&bits, 70, 1);
        assert_eq!(take_locked_runs(&bits, 128, 5), vec![(2, 3), (62, 2)]);
        // What is left: 64, 65 and 70; asked for more than there is.
        assert_eq!(take_locked_runs(&bits, 128, 100), vec![(64, 2), (70, 1)]);
        assert_eq!(take_locked_runs(&bits, 128, 100), vec![]);
        // Pages past the section's end are not looked at.
        newly_set(&bits, 100, 1);
        assert_eq!(take_locked_runs(&bits, 90, 100), vec![]);
    }

    /// A give-back brings the PC to 3 GiB free as far as the locks can, half
    /// a GiB at least.
    #[test]
    fn a_give_back_is_what_is_missing_to_three_gib() {
        let (gib, mib) = (1u64 << 30, 1u64 << 20);
        assert_eq!(give_back_bytes(18 * mib, 5 * gib), 3 * gib - 18 * mib);
        assert_eq!(give_back_bytes(1400 * mib, 5 * gib), 3 * gib - 1400 * mib);
        // Little locked: all of it.
        assert_eq!(give_back_bytes(18 * mib, gib), gib);
        // Close to the line: half a GiB.
        assert_eq!(give_back_bytes(2900 * mib, 5 * gib), 512 * mib);
    }

    /// A page is counted locked once, whichever lock took it.
    #[test]
    fn a_page_is_counted_locked_once() {
        let bits: Vec<std::sync::atomic::AtomicU64> = (0..2).map(|_| std::sync::atomic::AtomicU64::new(0)).collect();
        assert_eq!(newly_set(&bits, 0, 10), 10);
        // Overlapping: only the five new pages.
        assert_eq!(newly_set(&bits, 5, 10), 5);
        // Across the word boundary, all new; again, none.
        assert_eq!(newly_set(&bits, 60, 10), 10);
        assert_eq!(newly_set(&bits, 58, 12), 2);
        // Past the end: nothing.
        assert_eq!(newly_set(&bits, 200, 4), 0);
    }

    /// A range locks (`VICTORY_LOCK_SECTIONS`'s lock; the working set's
    /// minimum is raised for it if need be). Skipped on a PC short of memory.
    #[test]
    fn a_range_locks() {
        use std::sync::atomic::Ordering::Relaxed;
        use windows_sys::Win32::System::Memory::VirtualUnlock;
        let len = 4 << 20;
        // SAFETY: a fresh private allocation of ours, committed.
        let at = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(at, 0);
        // SAFETY: as above.
        unsafe { std::ptr::write_bytes(at as *mut u8, 1, len) };
        let _ = Relaxed;
        if !lock_range(at, len) {
            eprintln!("not locked (short of memory, or the quota): {:?}", LOCKED);
            // SAFETY: our allocation.
            unsafe { VirtualFree(at as *mut c_void, 0, MEM_RELEASE) };
            return;
        }
        // SAFETY: the range just locked; then given back.
        unsafe {
            assert_ne!(VirtualUnlock(at as *const c_void, len), 0, "it was locked");
            VirtualFree(at as *mut c_void, 0, MEM_RELEASE);
        }
    }

    fn query(address: *const c_void) -> BasicInformation {
        // SAFETY: plain data; zero is a valid value.
        let mut info: BasicInformation = unsafe { std::mem::zeroed() };
        // SAFETY: a pseudo handle needs no closing.
        let process = unsafe { GetCurrentProcess() };
        assert_eq!(XMemVirtualQuery(process, address, &mut info), 1);
        info
    }

    #[test]
    fn alloc_honours_alignment_and_frees() {
        for (field, align) in [(0, 16), (4, 16), (0xc, 4096), (0x10, 64 * 1024)] {
            let attributes = field << ALIGNMENT_SHIFT | 1 << 29; // a graphics type
            let p = XMemAlloc(100, attributes);
            assert!(!p.is_null());
            assert_eq!(p as usize % align, 0, "field {field:#x}");
            // SAFETY: 100 bytes were allocated.
            unsafe { p.cast::<u8>().write_bytes(0xab, 100) };
            XMemFree(p, attributes);
        }
        let p = XMemAlloc(4096, ALLOC_32BIT);
        assert!(!p.is_null() && (p as usize) < 1 << 32);
        XMemFree(p, ALLOC_32BIT);
    }

    #[test]
    fn virtual_alloc_meets_console_constraints() {
        const GPU_READ_WRITE: u32 = 0x2000;
        let p = XMemVirtualAlloc(
            std::ptr::null_mut(),
            4 * MIB,
            PAGES_2M | MEM_RESERVE | MEM_COMMIT,
            GRAPHICS | 7 << 12, // 40-bit addresses
            PAGE_READWRITE | GPU_READ_WRITE,
        );
        assert!(!p.is_null());
        assert_eq!(p as usize % (2 * MIB), 0);
        assert!((p as usize) < 1 << 40);
        let info = query(p);
        assert_eq!(info.host.State, MEM_COMMIT);
        assert_eq!(info.host.Protect, PAGE_READWRITE);
        assert_eq!(info.flags & GRAPHICS, GRAPHICS);
        // Write-watched, for the GPU side's copies.
        let (mut found, mut count, mut granularity) = ([0usize; 4], 4, 0);
        // SAFETY: room for `count` addresses.
        let watched = unsafe {
            windows_sys::Win32::System::Memory::GetWriteWatch(
                0,
                p,
                4 * MIB,
                found.as_mut_ptr().cast(),
                &mut count,
                &mut granularity,
            )
        };
        assert_eq!(watched, 0);
        // SAFETY: our own reservation.
        assert_ne!(unsafe { VirtualFree(p, 0, MEM_RELEASE) }, 0);
        assert_eq!(query(p).flags, 0);
        // No address field: above the 32-bit range and below 2^40, where
        // the console keeps it.
        let p = XMemVirtualAlloc(
            std::ptr::null_mut(),
            16 << 30,
            MEM_RESERVE,
            GRAPHICS,
            PAGE_NOACCESS,
        );
        assert!(!p.is_null() && (p as usize) >= 1 << 32, "{p:p}");
        assert!((p as usize) + (16 << 30) <= 1 << 40, "{p:p}");
        // SAFETY: our own reservation.
        assert_ne!(unsafe { VirtualFree(p, 0, MEM_RELEASE) }, 0);
    }

    #[test]
    fn transfers_shrink_the_title_budget() {
        let mut before = WorkingSet::default();
        assert_eq!(XMemGetWorkingSetStatistics(0x2000_0001, &mut before), 1);
        assert_eq!(XMemTransferMemory(0, 128 * MIB - 1), 1);
        assert_eq!(XMemTransferMemory(2, MIB), 0, "no tools memory");
        let standard = victory_gpu::console::current().title_memory().1;
        assert_eq!(XMemTransferMemory(0, standard), 0, "over budget");
        let mut after = WorkingSet::default();
        XMemGetWorkingSetStatistics(0x2000_0001, &mut after);
        assert_eq!(before.title_limit - after.title_limit, 128 * MIB);
    }

    #[test]
    fn successful_virtual_release_retires_only_live_reservation() {
        let base = XMemVirtualAlloc(std::ptr::null_mut(), PAGE, MEM_RESERVE | MEM_COMMIT, GRAPHICS, PAGE_READWRITE);
        assert!(!base.is_null());
        let generation = victory_gpu::membreak::title_release_generation(base as usize).unwrap();
        assert_eq!(title_virtual_free(base, PAGE, MEM_RELEASE), 0);
        assert_eq!(victory_gpu::membreak::title_release_generation(base as usize), Some(generation));
        assert_ne!(title_virtual_free(base, 0, MEM_RELEASE), 0);
        assert_eq!(victory_gpu::membreak::title_release_generation(base as usize), None);
    }

    #[test]
    fn statistics_have_the_console_layout() {
        assert_eq!(size_of::<WorkingSet>(), 0x50);
        assert_eq!(size_of::<BasicInformation>(), 0x40);
        assert_eq!(std::mem::offset_of!(WorkingSet, gpu_optimal_limit), 0x28);
    }

    #[test]
    fn commit_limit_report_includes_request_and_system_commit() {
        let error = std::io::Error::from_raw_os_error(ERROR_COMMITMENT_LIMIT as i32);
        let info = PERFORMANCE_INFORMATION {
            CommitTotal: 512,
            CommitLimit: 768,
            PageSize: 4096,
            ..Default::default()
        };
        let report = commit_limit_message(4 * MIB, "physical pages", &error, Some(&info));
        assert!(report.contains("4194304 bytes of physical pages"));
        assert!(report.contains("2 MiB of 3 MiB in use"));
        let fallback = commit_limit_message(4 * MIB, "virtual memory", &error, None);
        assert!(fallback.contains("4194304 bytes of virtual memory"));
        for report in [&report, &fallback] {
            assert!(report.contains("os error 1455"));
            assert!(report.contains("Windows paging file size"));
        }
        assert!(!fallback.contains("System commit:"));
    }

    #[test]
    fn the_32_bit_heap_gets_its_slices_in_address_order() {
        // As the title's heap: a 32-bit reservation of 64 KiB pages, all of
        // its pages from one call, mapped piece by piece in another order.
        // The title's own kind: reserve and 0x40000, no 64 KiB page bits.
        let base = XMemVirtualAlloc(std::ptr::null_mut(), 4 * PAGE, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER, GRAPHICS | ADDRESS_32BIT, PAGE_NOACCESS);
        assert!(!base.is_null() && (base as usize) < 1 << 32);
        assert!(LOW_RESERVATIONS.lock().unwrap().iter().any(|r| r.0 == base as usize), "the reservation is known");
        let pages = allocate(4);
        let index = |number: usize| page_table().pages.get(&number).map(|s| s.index);
        let at = |page: usize| base.wrapping_byte_add(page * PAGE);
        // The last two pages' place first, from the array's start.
        arrange(at(2) as usize, &pages[..2]);
        assert_eq!(XMemMapPhysicalPages(at(2), 2, pages.as_ptr()), at(2));
        arrange(base as usize, &pages[2..]);
        assert_eq!(XMemMapPhysicalPages(base, 2, pages[2..].as_ptr()), base);
        assert_eq!([index(pages[0]), index(pages[1]), index(pages[2]), index(pages[3])], [Some(2), Some(3), Some(0), Some(1)]);
        // Mapped already: nothing moves any more.
        arrange(base as usize, &pages[..2]);
        assert_eq!(index(pages[0]), Some(2));
        // SAFETY: mapped read-write.
        unsafe { at(3).cast::<u32>().write(7) };
        assert_eq!(XMemMapPhysicalPages(base, 4, std::ptr::null()), base);
        assert_eq!(XMemFreePhysicalPages(4, pages.as_ptr()), 1);
    }

    #[test]
    fn physical_pages_map_alias_and_unmap() {
        let mut pages = [0usize; 3];
        let mut n = 3;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        assert_eq!(n, 3);
        // Packed into 21 bits as `number >> 4`, as the title keeps them.
        for p in pages {
            assert_eq!((p >> 4 & 0x1f_ffff) << 4, p);
        }
        // Reservations of 64 KiB pages, as titles make them for mapping.
        let reserve = || {
            XMemVirtualAlloc(
                std::ptr::null_mut(),
                3 * PAGE,
                MEM_RESERVE | PAGES_64K,
                0,
                PAGE_READWRITE,
            )
        };
        let (a, b) = (reserve(), reserve());
        assert!(!a.is_null() && !b.is_null());
        let at = |p: *mut c_void, page: usize| p.wrapping_byte_add(page * PAGE);
        assert_eq!(XMemMapPhysicalPages(a, 3, pages.as_ptr()), a);

        // The same page at a second address shows the same bytes.
        assert_eq!(
            XMemMapPhysicalPages(at(b, 1), 1, pages[2..].as_ptr()),
            at(b, 1)
        );
        // SAFETY: both pages are mapped read-write.
        unsafe {
            at(a, 2).cast::<u8>().write(7);
            assert_eq!(at(b, 1).cast::<u8>().read(), 7);
            a.cast::<u8>().write(1);
        }
        // Writes into pages (DirectStorage's) show through their views.
        assert!(write_physical(&pages[2..], 1, &[9]));
        // SAFETY: mapped read-write.
        assert_eq!(unsafe { at(b, 1).cast::<u8>().add(1).read() }, 9);

        // Unmapping the middle page keeps its neighbours.
        assert_eq!(
            XMemMapPhysicalPages(at(a, 1), 1, std::ptr::null()),
            at(a, 1)
        );
        assert_eq!(query(at(a, 1)).host.State, MEM_RESERVE);
        assert_eq!(query(a).host.State, MEM_COMMIT);
        assert_eq!(query(at(a, 2)).host.State, MEM_COMMIT);
        // SAFETY: still mapped.
        assert_eq!(unsafe { at(a, 2).cast::<u8>().read() }, 7);

        // A scattered page lands in the hole.
        let addresses = [at(a, 1)];
        assert_eq!(
            XMemMapPhysicalPagesScatter(addresses.as_ptr(), 1, pages.as_ptr()),
            1
        );
        // SAFETY: page 0 is now mapped at both `a` and `a + PAGE`.
        assert_eq!(unsafe { at(a, 1).cast::<u8>().read() }, 1);
        // Page number 0 unmaps.
        assert_eq!(
            XMemMapPhysicalPagesScatter(addresses.as_ptr(), 1, [0usize].as_ptr()),
            1
        );
        assert_eq!(query(at(a, 1)).host.State, MEM_RESERVE);
        // The GPU's page-mapping copy: what `a + 2 pages` shows, at `b`.
        assert!(map_alias(b as u64, at(a, 2) as u64, PAGE as u64));
        // SAFETY: mapped read-write.
        assert_eq!(unsafe { b.cast::<u8>().read() }, 7);
        assert!(map_alias(b as u64, 0, PAGE as u64));
        assert_eq!(query(b).host.State, MEM_RESERVE);
        assert!(!map_alias(b as u64, at(a, 1) as u64, PAGE as u64));
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
        assert_eq!(XMemIsToolsMemAvailable(), 0);
    }

    /// A thread that reads a mapped page in place, as the GPU side reads a
    /// texture, never meets the moment in which the runtime has taken the
    /// page's view away to map it again: mapping the same pages at the same
    /// address unmaps the view and maps a new one, and without the lock the
    /// reader faults on a page "reserved, never committed" (the crashes of
    /// runs 71 and 74).
    /// A change changes nothing only where every address shows the page it
    /// is to show already (an unmapping: none): the same page at an alias
    /// counts there alone; another page, a page away, or a page left out
    /// is a change.
    #[test]
    fn a_change_of_nothing_is_only_the_same_pages_at_the_same_addresses() {
        let mut pages = [0usize; 3];
        let mut n = 3;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        let alloc = || XMemVirtualAlloc(std::ptr::null_mut(), 3 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE) as usize;
        let (one, two) = (alloc(), alloc());
        assert_eq!(XMemMapPhysicalPages(one as *mut c_void, 2, pages.as_ptr()), one as *mut c_void);
        // The first page again at the second address: an alias.
        assert_eq!(XMemMapPhysicalPages(two as *mut c_void, 1, pages.as_ptr()), two as *mut c_void);
        let slices: Vec<Option<Slice>> = {
            let table = page_table();
            pages.iter().map(|p| table.pages.get(p).cloned()).collect()
        };
        let physical = physical();
        assert!(changes_nothing(&physical, one, &slices[..2]), "the same two pages where they are");
        assert!(changes_nothing(&physical, two, &slices[..1]), "the alias, the same page");
        assert!(!changes_nothing(&physical, two, &slices[1..2]), "another page at the alias");
        assert!(!changes_nothing(&physical, one, &[slices[1].clone(), slices[0].clone()]), "the two swapped");
        assert!(!changes_nothing(&physical, one, &slices[..3]), "one more page, where none is");
        assert!(changes_nothing(&physical, one + 2 * PAGE, &[None]), "an unmapping where nothing is");
        assert!(!changes_nothing(&physical, one, &[None]), "an unmapping where a page is");
        assert!(!changes_nothing(&physical, one, &[]), "nothing asked");
        drop(physical);
        for (at, k) in [(one, 2), (two, 1)] {
            assert_eq!(XMemMapPhysicalPages(at as *mut c_void, k, std::ptr::null()), at as *mut c_void);
        }
    }

    /// A page unmapped and mapped back at once at the same address is
    /// counted as back where it was; another page there, or another
    /// address, is not.
    #[test]
    fn a_page_mapped_back_where_it_was_is_found() {
        let mut pages = [0usize; 2];
        let mut n = 2;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        let at = XMemVirtualAlloc(std::ptr::null_mut(), 2 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE) as usize;
        assert_eq!(XMemMapPhysicalPages(at as *mut c_void, 2, pages.as_ptr()), at as *mut c_void);
        let slices: Vec<Option<Slice>> = {
            let table = page_table();
            pages.iter().map(|p| table.pages.get(p).cloned()).collect()
        };
        {
            let physical = physical();
            unmapping_noted(&physical, at, 2);
        }
        let shows = |address: usize| UNMAPPED.lock().unwrap().get(&address).map(|&(s, i, _)| (s, i));
        let first = slices[0].as_ref().map(|s| (Arc::as_ptr(&s.section) as usize, s.index));
        assert_eq!(shows(at), first, "what the address showed is noted");
        // The second page at the first address: not back; then nothing left
        // to find there.
        back_again(at, &slices[1..2]);
        assert_eq!(shows(at), None);
        // The second page back at its own address: found and taken.
        back_again(at + PAGE, &slices[1..2]);
        assert_eq!(shows(at + PAGE), None);
        assert_eq!(XMemMapPhysicalPages(at as *mut c_void, 2, std::ptr::null()), at as *mut c_void);
    }

    /// What a change of a page's mapping holds reads off (`change_spans`):
    /// the address changed, the whole view it cuts into, and the other
    /// address that shows the same physical page.
    #[test]
    fn a_change_of_a_page_holds_its_other_addresses() {
        let mut pages = [0usize; 3];
        let mut n = 3;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        let alloc = || XMemVirtualAlloc(std::ptr::null_mut(), 3 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
        let (one, two) = (alloc(), alloc());
        assert!(!one.is_null() && !two.is_null());
        assert_eq!(XMemMapPhysicalPages(one, 3, pages.as_ptr()), one);
        // The middle page alone at the second address.
        assert_eq!(XMemMapPhysicalPages(two.cast::<u8>().wrapping_add(PAGE).cast(), 1, pages[1..].as_ptr()), two.cast::<u8>().wrapping_add(PAGE).cast());
        let (one, two) = (one as usize, two as usize);
        let spans = change_spans(&physical(), &[(one + PAGE, PAGE)], std::iter::empty());
        let held = |at: usize| spans.iter().any(|&(from, len)| from <= at && at < from + len);
        assert!(held(one + PAGE), "the page changed");
        assert!(held(one) && held(one + 2 * PAGE), "the view it cuts into, whole");
        assert!(held(two + PAGE), "the other address of the page");
        assert!(!held(two) && !held(two + 2 * PAGE), "nothing else");
        for at in [one, two + PAGE] {
            assert_eq!(XMemMapPhysicalPages(at as *mut c_void, if at == one { 3 } else { 1 }, std::ptr::null()), at as *mut c_void);
        }
    }

    /// A bench of how long changing one page's mapping takes, made with the
    /// system calls `unmap` and `map` make (the view the page is in goes
    /// whole with `UnmapViewOfFile2`, its placeholder is cut around the page
    /// with `VirtualFree`, what stays and the page are mapped again with
    /// `MapViewOfFile3`), by the size of the views around it, and under what
    /// the game has beside it: many views alive in the process (the title's
    /// pages are 64 KiB views), threads changing protections (our guards,
    /// some 100,000 a second), and threads on other cores touching the
    /// memory being changed (each unmapping then flushes their TLBs).
    /// Run with
    /// `cargo test --release -p victory-hle -- --ignored view_granularity --nocapture`.
    #[test]
    #[ignore = "a bench"]
    fn view_granularity() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use windows_sys::Win32::System::Memory::{PAGE_READONLY, VirtualProtect};
        const PAGES: usize = 512;
        // SAFETY (all below): our own sections, placeholders and views.
        let section_of = |pages: usize| unsafe {
            let h = CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE | SEC_COMMIT, 0, (pages * PAGE) as u32, std::ptr::null());
            assert!(!h.is_null());
            h as usize
        };
        let section = section_of(PAGES);
        let process = unsafe { GetCurrentProcess() } as usize;
        let map_at = move |section: usize, at: usize, first: usize, n: usize| unsafe {
            let view = MapViewOfFile3(
                section as HANDLE,
                process as HANDLE,
                at as *const c_void,
                (first * PAGE) as u64,
                n * PAGE,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            );
            assert_eq!(view.Value as usize, at, "a view of {n} pages at {at:#x}");
        };
        let cut = |at: usize, n: usize| unsafe {
            VirtualFree(at as *mut c_void, n * PAGE, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER);
        };
        let unmap_at = move |at: usize| unsafe {
            UnmapViewOfFile2(process as HANDLE, MEMORY_MAPPED_VIEW_ADDRESS { Value: at as *mut c_void }, MEM_PRESERVE_PLACEHOLDER);
        };
        let reserve = |pages: usize| unsafe {
            VirtualAlloc2(process as HANDLE, std::ptr::null(), pages * PAGE, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS, std::ptr::null_mut(), 0) as usize
        };
        // Views kept alive beside, one page each, as the title's are.
        let alive_section = section_of(4096);
        let alive_base = reserve(4096);
        let mut alive = 0;
        let mut keep_alive = |want: usize| {
            while alive < want.min(4096) {
                cut(alive_base + alive * PAGE, 1);
                map_at(alive_section, alive_base + alive * PAGE, alive, 1);
                alive += 1;
            }
        };
        // The region changed, where the touching threads read.
        let region = std::sync::Arc::new(AtomicUsize::new(0));
        let rounds = |granule: usize, rounds: usize| -> f64 {
            let mut spent = std::time::Duration::ZERO;
            for round in 0..rounds {
                let base = reserve(PAGES);
                assert_ne!(base, 0);
                for g in (0..PAGES).step_by(granule) {
                    if granule < PAGES {
                        cut(base + g * PAGE, granule);
                    }
                    map_at(section, base + g * PAGE, g, granule);
                }
                region.store(base, Ordering::Release);
                let i = (round * 37 + 5) % PAGES;
                let view = i / granule * granule;
                let began = std::time::Instant::now();
                unmap_at(base + view * PAGE);
                let (left, right) = (i - view, view + granule - i - 1);
                if left > 0 {
                    cut(base + view * PAGE, left);
                    map_at(section, base + view * PAGE, view, left);
                }
                if right > 0 {
                    cut(base + (i + 1) * PAGE, right);
                    map_at(section, base + (i + 1) * PAGE, i + 1, right);
                }
                if granule > 1 {
                    cut(base + i * PAGE, 1);
                }
                map_at(section, base + i * PAGE, i, 1);
                spent += began.elapsed();
                region.store(0, Ordering::Release);
                // Everything back, placeholder by placeholder.
                let mut at = base;
                while at < base + PAGES * PAGE {
                    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
                    unsafe { VirtualQueryEx(process as HANDLE, at as *const c_void, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
                    unmap_at(at);
                    unsafe { VirtualFree(at as *mut c_void, 0, MEM_RELEASE) };
                    at += info.RegionSize.max(PAGE);
                }
            }
            spent.as_secs_f64() * 1e6 / rounds as f64
        };
        let threads = std::thread::available_parallelism().map_or(8, |n| n.get());
        for (alive_views, churners, touchers) in [(0, 0, 0), (4096, 0, 0), (4096, 4, 0), (4096, 0, threads - 2), (4096, 4, threads - 6)] {
            keep_alive(alive_views);
            let stop = std::sync::Arc::new(AtomicBool::new(false));
            let mut helpers = Vec::new();
            for c in 0..churners {
                let stop = stop.clone();
                helpers.push(std::thread::spawn(move || {
                    let buffer = unsafe { VirtualAlloc(std::ptr::null(), 64 << 20, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) } as usize;
                    let (mut old, mut i) = (0, c);
                    while !stop.load(Ordering::Relaxed) {
                        let at = buffer + (i % 1024) * (64 << 10);
                        let protect = if i % 2 == 0 { PAGE_READONLY } else { PAGE_READWRITE };
                        unsafe { VirtualProtect(at as *const c_void, 64 << 10, protect, &mut old) };
                        i += 1;
                    }
                }));
            }
            for t in 0..touchers {
                let (stop, region) = (stop.clone(), region.clone());
                helpers.push(std::thread::spawn(move || {
                    let mut i = t * 7919;
                    while !stop.load(Ordering::Relaxed) {
                        let base = region.load(Ordering::Acquire);
                        if base != 0 {
                            // A read of the region's pages, faults and all
                            // (a page away for its moment is left).
                            let at = base + (i % PAGES) * PAGE + (i % 16) * 4096;
                            let mut byte = 0u8;
                            let _ = read_byte(at, &mut byte);
                        }
                        i = i.wrapping_add(1);
                    }
                }));
            }
            for granule in [PAGES, 32, 8, 1] {
                println!(
                    "view_granularity: views of {granule:3} pages ({:6} KiB), {alive_views} views alive, {churners} threads changing protections, {touchers} threads touching: one page changed in {:7.1} us",
                    (granule * PAGE) >> 10,
                    rounds(granule, 30)
                );
            }
            stop.store(true, Ordering::Relaxed);
            for helper in helpers {
                helper.join().unwrap();
            }
        }
    }

    /// A bench of what a change of a page's mapping waits for in the game:
    /// threads on other cores touching the memory being changed, each
    /// faulting on a fresh view's pages. By how many cores those threads may
    /// run on (all, 16, 8: one CCD of a 9950X3D is 16), and with the fresh
    /// page prefetched into the working set at once (`PrefetchVirtualMemory`)
    /// instead of left to fault 4 KiB at a time. Run with
    /// `cargo test --release -p victory-hle -- --ignored change_under_touching --nocapture`.
    #[test]
    #[ignore = "a bench"]
    fn change_under_touching() {
        use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
        use windows_sys::Win32::System::Memory::{PrefetchVirtualMemory, WIN32_MEMORY_RANGE_ENTRY};
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadAffinityMask};
        const PAGES: usize = 64;
        // SAFETY (all below): our own section, placeholders and views.
        let section = unsafe {
            CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE | SEC_COMMIT, 0, (PAGES * PAGE) as u32, std::ptr::null())
        } as usize;
        assert_ne!(section, 0);
        let process = unsafe { GetCurrentProcess() } as usize;
        let map_at = move |at: usize, first: usize, n: usize| unsafe {
            let view = MapViewOfFile3(
                section as HANDLE,
                process as HANDLE,
                at as *const c_void,
                (first * PAGE) as u64,
                n * PAGE,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            );
            assert_eq!(view.Value as usize, at);
        };
        let base = unsafe {
            VirtualAlloc2(process as HANDLE, std::ptr::null(), PAGES * PAGE, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS, std::ptr::null_mut(), 0)
        } as usize;
        assert_ne!(base, 0);
        for i in 0..PAGES {
            unsafe { VirtualFree((base + i * PAGE) as *mut c_void, PAGE, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER) };
            map_at(base + i * PAGE, i, 1);
        }
        let cores = std::thread::available_parallelism().map_or(8, |n| n.get());
        for (on_cores, prefetch) in [(cores, false), (cores, true), (16.min(cores), false), (8.min(cores), false), (8.min(cores), true)] {
            let stop = std::sync::Arc::new(AtomicBool::new(false));
            let touched = std::sync::Arc::new(AtomicU64::new(0));
            let region = std::sync::Arc::new(AtomicUsize::new(base));
            let touchers = cores.saturating_sub(2).max(1);
            let helpers: Vec<_> = (0..touchers)
                .map(|t| {
                    let (stop, touched, region) = (stop.clone(), touched.clone(), region.clone());
                    std::thread::spawn(move || {
                        // On the first `on_cores` processors only.
                        let mask = if on_cores >= 64 { usize::MAX } else { (1usize << on_cores) - 1 };
                        unsafe { SetThreadAffinityMask(GetCurrentThread(), mask) };
                        let mut i = t * 7919;
                        while !stop.load(Ordering::Relaxed) {
                            let at = region.load(Ordering::Relaxed) + (i % PAGES) * PAGE + (i / PAGES % 16) * 4096;
                            let mut byte = 0u8;
                            if read_byte(at, &mut byte) {
                                touched.fetch_add(1, Ordering::Relaxed);
                            }
                            i = i.wrapping_add(1);
                        }
                    })
                })
                .collect();
            std::thread::sleep(std::time::Duration::from_millis(50));
            const ROUNDS: usize = 400;
            let faults_before = faults();
            let began_all = std::time::Instant::now();
            let mut spent = std::time::Duration::ZERO;
            for round in 0..ROUNDS {
                // A page taken away and mapped again (as a change does),
                // the threads touching it and the others meanwhile.
                let i = (round * 37 + 5) % PAGES;
                let at = base + i * PAGE;
                let began = std::time::Instant::now();
                unsafe { UnmapViewOfFile2(process as HANDLE, MEMORY_MAPPED_VIEW_ADDRESS { Value: at as *mut c_void }, MEM_PRESERVE_PLACEHOLDER) };
                map_at(at, (i + round) % PAGES, 1);
                if prefetch {
                    let mut range = WIN32_MEMORY_RANGE_ENTRY { VirtualAddress: at as *mut c_void, NumberOfBytes: PAGE };
                    unsafe { PrefetchVirtualMemory(process as HANDLE, 1, &mut range, 0) };
                }
                spent += began.elapsed();
            }
            let wall = began_all.elapsed();
            let faults = faults() - faults_before;
            stop.store(true, Ordering::Relaxed);
            for helper in helpers {
                helper.join().unwrap();
            }
            println!(
                "change_under_touching: {touchers} threads touching on {on_cores} of {cores} processors{}: a change (unmap and map a 64 KiB page) {:.1} us; {:.0} touches and {:.0} page faults a second",
                if prefetch { ", the page prefetched after its map" } else { "" },
                spent.as_secs_f64() * 1e6 / ROUNDS as f64,
                touched.load(Ordering::Relaxed) as f64 / wall.as_secs_f64(),
                faults as f64 / wall.as_secs_f64()
            );
        }
    }

    fn faults() -> u64 {
        let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
        // SAFETY: our own process and a sized structure.
        unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
        u64::from(c.PageFaultCount)
    }

    /// Reads a byte of memory that may be away, through the kernel (no fault).
    pub(super) fn read_byte(at: usize, byte: &mut u8) -> bool {
        use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
        let mut done = 0;
        // SAFETY: a byte of ours as the destination; the kernel checks the source.
        unsafe { ReadProcessMemory(GetCurrentProcess(), at as *const c_void, (byte as *mut u8).cast(), 1, &mut done) != 0 }
    }

    #[test]
    fn a_read_in_place_never_meets_the_gap_of_a_remapping() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let mut pages = [0usize; 3];
        let mut n = 3;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        let a = XMemVirtualAlloc(
            std::ptr::null_mut(),
            3 * PAGE,
            MEM_RESERVE | PAGES_64K,
            0,
            PAGE_READWRITE,
        );
        assert!(!a.is_null());
        assert_eq!(XMemMapPhysicalPages(a, 3, pages.as_ptr()), a);
        // SAFETY: mapped read-write.
        unsafe { a.cast::<u8>().write(1) };
        let first = a as usize;
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let reader = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut reads = 0u64;
                // (Once at least: the mapping thread may be done before this
                // one's first turn.)
                while reads == 0 || !stop.load(Ordering::Relaxed) {
                    let _reading = victory_gpu::title_memory_reading();
                    // SAFETY: the page is mapped whenever no change of
                    // mapping is under way, and none is while `_reading`
                    // is held.
                    assert_eq!(unsafe { (first as *const u8).read_volatile() }, 1);
                    reads += 1;
                }
                reads
            })
        };
        for _ in 0..2000 {
            // The same pages at the same address: the view goes and comes
            // back, with the same bytes.
            assert_eq!(XMemMapPhysicalPages(a, 3, pages.as_ptr()), a);
        }
        stop.store(true, Ordering::Relaxed);
        assert!(reader.join().expect("the reader never faulted") > 0);
        assert_eq!(XMemMapPhysicalPages(a, 3, std::ptr::null()), a);
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
    }

    /// A title thread that reads and writes a page of a view while other
    /// pages of the view are unmapped and mapped again, as the console lets
    /// it: the page was never given up.
    #[test]
    fn a_title_thread_goes_on_using_the_rest_of_a_view() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let pages = allocate(4);
        for _ in 0..200 {
            // A new reservation each time: the pieces of a view cut up stay
            // cut up.
            let a = XMemVirtualAlloc(
                std::ptr::null_mut(),
                4 * PAGE,
                MEM_RESERVE | PAGES_64K,
                0,
                PAGE_READWRITE,
            );
            assert!(!a.is_null());
            assert_eq!(XMemMapPhysicalPages(a, 4, pages.as_ptr()), a);
            let (first, stop) = (a as usize, AtomicBool::new(false));
            // SAFETY: mapped read-write.
            unsafe { (first as *mut u64).write_volatile(0) };
            std::thread::scope(|s| {
                let title = s.spawn(|| {
                    let mut n = 0u64;
                    // SAFETY (the block): the first page is the title's all
                    // the time; a fault would end the process.
                    unsafe {
                        while !stop.load(Ordering::Relaxed) {
                            assert_eq!((first as *const u64).read_volatile(), n);
                            n += 1;
                            (first as *mut u64).write_volatile(n);
                        }
                    }
                    n
                });
                // SAFETY: as above.
                while !title.is_finished() && unsafe { (first as *const u64).read_volatile() } < 100 {}
                for page in [3, 2, 1] {
                    let at = a.wrapping_byte_add(page * PAGE);
                    assert_eq!(XMemMapPhysicalPages(at, 1, std::ptr::null()), at);
                    assert_eq!(XMemMapPhysicalPages(at, 1, pages[page..].as_ptr()), at);
                }
                stop.store(true, Ordering::Relaxed);
                assert!(title.join().expect("the title's thread never faulted") > 0);
            });
            assert_eq!(XMemMapPhysicalPages(a, 4, std::ptr::null()), a);
        }
        assert_eq!(XMemFreePhysicalPages(4, pages.as_ptr()), 1);
    }

    /// Many pages in one call: mapped, moved over each other's addresses,
    /// given twice in one list, copied by the GPU's mappings and unmapped.
    #[test]
    fn a_scatter_of_many_pages_is_what_one_after_the_other_is() {
        const N: usize = 200;
        let pages = allocate(N);
        let a = XMemVirtualAlloc(std::ptr::null_mut(), 2 * N * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE) as usize;
        let at = |k: usize| (a + k * PAGE) as *mut c_void;
        let first = |k: usize| at(k).cast::<u64>();
        for round in 0..4_usize {
            // Every address shows another page each round.
            let to: Vec<*mut c_void> = (0..N).map(|i| at((i + 7 * round) % N)).collect();
            assert_eq!(XMemMapPhysicalPagesScatter(to.as_ptr(), N, pages.as_ptr()), 1);
            for i in 0..N {
                // SAFETY: mapped read-write.
                unsafe {
                    if round > 0 {
                        assert_eq!(first((i + 7 * round) % N).read(), (1000 * (round - 1) + i) as u64);
                    }
                    first((i + 7 * round) % N).write((1000 * round + i) as u64);
                }
            }
        }
        // The GPU's copies of the mappings, in ranges and one by one; a page
        // mapped from one the same call has mapped shows the same.
        let half = (N / 2 * PAGE) as u64;
        let (from, to) = (a as u64, at(N) as u64);
        assert!(map_aliases(&[(to, from, half), (to + half, to, half)]));
        for k in 0..N / 2 {
            // SAFETY: mapped read-write.
            unsafe {
                assert_eq!(first(N + k).read(), first(k).read());
                assert_eq!(first(N + N / 2 + k).read(), first(k).read());
                first(N + k).write(5);
                assert_eq!(first(k).read(), 5);
            }
        }
        // An address twice: the last one counts; page 0 unmaps.
        let to = [at(0), at(1), at(0), at(2), at(3), at(0)];
        let what = [pages[5], pages[6], 0, 0, pages[7], pages[8]];
        assert_eq!(XMemMapPhysicalPagesScatter(to.as_ptr(), 6, what.as_ptr()), 1);
        assert_eq!(query(at(2)).host.State, MEM_RESERVE);
        // SAFETY: mapped read-write; the same page at both.
        unsafe {
            first(0).write(77);
            assert_eq!(XMemMapPhysicalPagesScatter([at(2), at(4), at(6)].as_ptr(), 3, [pages[8]; 3].as_ptr()), 1);
            assert_eq!((first(2).read(), first(4).read(), first(6).read()), (77, 77, 77));
        }
        // A page the title does not own.
        assert_eq!(XMemMapPhysicalPagesScatter([at(0), at(1)].as_ptr(), 2, [pages[0], 1].as_ptr()), 0);
        // All gone, also parts of a larger view.
        assert_eq!(XMemMapPhysicalPages(at(0), 4, std::ptr::null()), at(0));
        // SAFETY: placeholders of ours, nothing mapped in them.
        unsafe { VirtualFree(at(0), 4 * PAGE, MEM_RELEASE | 1 /* MEM_COALESCE_PLACEHOLDERS */) };
        assert_eq!(XMemMapPhysicalPages(at(0), 4, pages.as_ptr()), at(0));
        assert!(map_aliases(&[(a as u64, 0, (2 * N * PAGE) as u64)]));
        assert!((0..2 * N).all(|k| query(at(k)).host.State == MEM_RESERVE));
        assert!(physical().views.range(a..a + 2 * N * PAGE).next().is_none());
        assert_eq!(XMemFreePhysicalPages(N, pages.as_ptr()), 1);
    }

    /// Pages keep what they hold however often they are mapped, moved and
    /// unmapped without a commit or a split of their own.
    #[test]
    fn pages_mapped_again_hold_what_they_held() {
        let pages = allocate(3);
        let a = XMemVirtualAlloc(std::ptr::null_mut(), 8 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
        assert!(!a.is_null());
        let at = |k: usize| a.wrapping_byte_add(k * PAGE);
        for round in 0..6_usize {
            for (k, page) in pages.iter().enumerate() {
                let to = at((round + 2 * k) % 8);
                assert_eq!(XMemMapPhysicalPages(to, 1, page), to);
                let first = to.cast::<u64>();
                // SAFETY: mapped read-write; the far end of the page too.
                unsafe {
                    if round > 0 {
                        assert_eq!(first.read(), (round * 16 + k - 16) as u64);
                        assert_eq!(first.add(PAGE / 8 - 1).read(), k as u64);
                    }
                    first.write((round * 16 + k) as u64);
                    first.add(PAGE / 8 - 1).write(k as u64);
                }
            }
            for k in 0..pages.len() {
                let to = at((round + 2 * k) % 8);
                assert_eq!(XMemMapPhysicalPages(to, 1, std::ptr::null()), to);
                assert_eq!(query(to).host.State, MEM_RESERVE);
            }
            // The title joins what it unmapped: the next view splits it anew.
            if round == 3 {
                // SAFETY: placeholders of ours, nothing mapped in them.
                unsafe {
                    VirtualFree(a, 8 * PAGE, MEM_RELEASE | 1 /* MEM_COALESCE_PLACEHOLDERS */)
                };
            }
        }
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
    }

    #[test]
    fn mapping_no_pages_changes_nothing() {
        let pages = allocate(2);
        let a = XMemVirtualAlloc(
            std::ptr::null_mut(),
            2 * PAGE,
            MEM_RESERVE | PAGES_64K,
            0,
            PAGE_READWRITE,
        );
        assert!(!a.is_null());
        assert_eq!(XMemMapPhysicalPages(a, 2, pages.as_ptr()), a);
        // SAFETY: both pages are mapped read-write.
        unsafe { a.cast::<u8>().write(5) };
        let second = a.wrapping_byte_add(PAGE);

        // A count of 0 at the start of a view, inside it and past it: with
        // pages, without (an unmap), and as the GPU's page-mapping copy.
        for at in [a, second, a.wrapping_byte_add(2 * PAGE)] {
            assert_eq!(XMemMapPhysicalPages(at, 0, pages.as_ptr()), at);
            assert_eq!(XMemMapPhysicalPages(at, 0, std::ptr::null()), at);
            assert!(map_alias(at as u64, a as u64, 0));
            assert!(map_alias(at as u64, 0, 0));
        }

        // The view is still the one view it was.
        let view = physical().views.get(&(a as usize)).map(|v| v.0);
        assert_eq!(view, Some(2 * PAGE));
        assert_eq!(query(a).host.State, MEM_COMMIT);
        assert_eq!(query(second).host.State, MEM_COMMIT);
        // SAFETY: still mapped.
        assert_eq!(unsafe { a.cast::<u8>().read() }, 5);

        // A count of 1 still unmaps that page alone.
        assert_eq!(XMemMapPhysicalPages(second, 1, std::ptr::null()), second);
        assert_eq!(query(second).host.State, MEM_RESERVE);
        assert_eq!(query(a).host.State, MEM_COMMIT);
        assert_eq!(XMemMapPhysicalPages(a, 1, std::ptr::null()), a);
        assert_eq!(XMemFreePhysicalPages(2, pages.as_ptr()), 1);
    }

    /// What a title that maps and unmaps pages all the time costs the
    /// workers that write others: 24 threads look pages up, fill one and
    /// tell of it, as a request does, while one maps.
    /// Run with `VICTORY_TITLE_TRIM` on and off in separate processes to
    /// measure free-page tracking. No GPU submission starts the trimmer.
    /// `cargo test --release -p victory-hle --lib map_bench -- --ignored --nocapture`
    #[test]
    #[ignore = "a benchmark"]
    fn map_bench() {
        use std::sync::atomic::AtomicU64;
        use std::time::{Duration, Instant};
        let _ = module();
        println!("pool trim tracking {}", victory_gpu::membreak::tracks_pool_trim());
        let pages = allocate(1024);
        let a = XMemVirtualAlloc(std::ptr::null_mut(), 1024 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE) as usize;
        for mapping in [false, true] {
            let (done, waited, worst, maps) =
                (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));
            let until = Instant::now() + Duration::from_secs(3);
            std::thread::scope(|s| {
                if mapping {
                    s.spawn(|| {
                        let at: Vec<*mut c_void> = (0..256).map(|i| (a + i * PAGE) as *mut c_void).collect();
                        while Instant::now() < until {
                            assert_eq!(XMemMapPhysicalPagesScatter(at.as_ptr(), 256, pages.as_ptr()), 1);
                            assert_eq!(XMemMapPhysicalPagesScatter(at.as_ptr(), 256, std::ptr::null()), 1);
                            maps.fetch_add(512, Ordering::Relaxed);
                        }
                    });
                }
                for t in 0..24 {
                    let (pages, done, waited, worst) = (&pages, &done, &waited, &worst);
                    s.spawn(move || {
                        let mut i = 256 + t * 16;
                        while Instant::now() < until {
                            let page = &pages[i..=i];
                            i = if i == 256 + t * 16 + 15 { 256 + t * 16 } else { i + 1 };
                            let began = Instant::now();
                            assert!(pages_known(page, 0, PAGE));
                            let mut window = page_window(page, 0, PAGE).unwrap();
                            let looked = began.elapsed();
                            window.bytes().fill(t as u8);
                            let began = Instant::now();
                            pages_written(page, 0, PAGE);
                            let took = (looked + began.elapsed()).as_nanos() as u64;
                            waited.fetch_add(took, Ordering::Relaxed);
                            worst.fetch_max(took, Ordering::Relaxed);
                            done.fetch_add(1, Ordering::Relaxed);
                        }
                    });
                }
            });
            let n = done.load(Ordering::Relaxed).max(1);
            println!(
                "mapping {mapping}: {:.0} requests/s, {:.1} us of each on lookups and notices (worst {:.1} ms); {:.0} maps/s",
                n as f64 / 3.0,
                waited.load(Ordering::Relaxed) as f64 / n as f64 / 1e3,
                worst.load(Ordering::Relaxed) as f64 / 1e6,
                maps.load(Ordering::Relaxed) as f64 / 3.0
            );
        }
        assert_eq!(XMemFreePhysicalPages(1024, pages.as_ptr()), 1);
    }

    /// `n` pages of one new allocation.
    fn allocate(n: usize) -> Vec<usize> {
        let (mut pages, mut given) = (vec![0; n], n);
        assert_eq!(
            XMemAllocatePhysicalPages(0, &mut given, pages.as_mut_ptr()),
            1
        );
        assert_eq!(given, n);
        pages
    }

    /// The bytes of one page, through a view of our own.
    fn page_bytes(page: usize) -> Vec<u8> {
        let slice = page_table().pages.get(&page).cloned().expect("known page");
        View::map(&slice, 1).expect("mapped").bytes().to_vec()
    }

    #[test]
    fn runs_group_consecutive_pages_of_one_allocation() {
        let (a, b) = (allocate(3), allocate(1));
        let lengths = |pages: &[usize], offset, len| {
            runs(pages, offset, len).map(|r| r.iter().map(|&(_, n)| n).collect::<Vec<_>>())
        };
        assert_eq!(lengths(&a, 0, 3 * PAGE), Some(vec![3]));
        // Only the pages the bytes reach.
        assert_eq!(lengths(&a, PAGE + 5, 10), Some(vec![1]));
        assert_eq!(lengths(&a, PAGE - 1, 2), Some(vec![2]));
        assert_eq!(lengths(&a, 0, 0), Some(vec![]));
        // Out of order, or across allocations: one run each.
        assert_eq!(
            lengths(&[a[0], a[2], a[1]], 0, 3 * PAGE),
            Some(vec![1, 1, 1])
        );
        assert_eq!(lengths(&[a[1], a[2], b[0]], 0, 3 * PAGE), Some(vec![2, 1]));
        // A slice that follows on in another section starts a run.
        assert_eq!(lengths(&[b[0], a[1]], 0, 2 * PAGE), Some(vec![1, 1]));
        // Too few pages for the bytes, or an unknown one.
        assert_eq!(lengths(&a, 0, 3 * PAGE + 1), None);
        assert_eq!(lengths(&[a[0], 0x10], 0, 2 * PAGE), None);
        assert_eq!(lengths(&a, usize::MAX, 2), None);
        assert_eq!(XMemFreePhysicalPages(3, a.as_ptr()), 1);
        assert_eq!(XMemFreePhysicalPages(1, b.as_ptr()), 1);
    }

    #[test]
    fn writes_cross_runs_and_allocations() {
        let (a, b) = (allocate(2), allocate(1));
        let pages = [a[0], a[1], b[0]];
        let data: Vec<u8> = (0..2 * PAGE + 64).map(|i| (i * 7 % 251) as u8).collect();
        let offset = PAGE - 32;
        // Past the third page: the second run is too short.
        assert!(!write_physical(&pages, offset, &data));
        assert!(write_physical(&pages, offset, &data[..2 * PAGE]));
        let seen: Vec<u8> = pages.iter().flat_map(|&p| page_bytes(p)).collect();
        assert!(seen[..offset].iter().all(|&b| b == 0), "before the offset");
        assert_eq!(seen[offset..offset + 2 * PAGE], data[..2 * PAGE]);
        assert!(seen[offset + 2 * PAGE..].iter().all(|&b| b == 0), "after");
        assert!(
            !write_physical(&[a[0], 0x10], 0, &data[..PAGE + 1]),
            "unknown page"
        );
        assert_eq!(XMemFreePhysicalPages(2, a.as_ptr()), 1);
        assert_eq!(XMemFreePhysicalPages(1, b.as_ptr()), 1);
    }

    /// Pages say where the title has them mapped, byte for byte (after
    /// fork PR #571's test; its runs are whole pages).
    #[test]
    fn pages_say_where_they_are_mapped() {
        let pages = allocate(3);
        let reserve = |n: usize| {
            let at = XMemVirtualAlloc(std::ptr::null_mut(), n * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
            assert!(!at.is_null());
            at
        };
        // `b` keeps a page unmapped at either end, so that no run at `b`
        // ever touches one at `a`, wherever the host puts the two.
        let (a, b) = (reserve(3), reserve(4));
        assert!(shown_at(&pages, 0, 3 * PAGE).is_empty(), "mapped nowhere");
        // All three at `a`; the last two at `b`, from its second page on.
        assert_eq!(XMemMapPhysicalPages(a, 3, pages.as_ptr()), a);
        let second = b.wrapping_byte_add(PAGE);
        assert_eq!(XMemMapPhysicalPages(second, 2, pages[1..].as_ptr()), second);
        let (a, second) = (a as usize, second as usize);
        let sorted = |mut runs: Vec<(usize, usize)>| {
            runs.sort_unstable();
            runs
        };
        assert_eq!(shown_at(&pages, 0, PAGE), vec![(a, PAGE)]);
        // A request for part of a page names those bytes alone.
        assert_eq!(shown_at(&pages, 0x4000, 0x3000), vec![(a + 0x4000, 0x3000)]);
        // Across two pages, shown at two addresses each: one run at each.
        assert_eq!(
            shown_at(&pages, PAGE + 1, PAGE),
            sorted(vec![(a + PAGE + 1, PAGE), (second + 1, PAGE)])
        );
        // A page unmapped in the middle of a view: the rest still shows.
        let middle = (a + PAGE) as *mut c_void;
        assert_eq!(XMemMapPhysicalPages(middle, 1, std::ptr::null()), middle);
        assert_eq!(
            shown_at(&pages, 0, 3 * PAGE),
            sorted(vec![(a, PAGE), (a + 2 * PAGE, PAGE), (second, 2 * PAGE)])
        );
        // Too few pages for the bytes: nothing (the write fails too).
        assert!(shown_at(&pages, 0, 3 * PAGE + 1).is_empty());
        for (at, n) in [(a, 3), (second, 2)] {
            let at = at as *mut c_void;
            assert_eq!(XMemMapPhysicalPages(at, n, std::ptr::null()), at);
        }
        assert!(shown_at(&pages, 0, 3 * PAGE).is_empty());
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
    }

    #[test]
    fn mapping_is_busy_from_a_quarter_of_the_time_to_a_twentieth() {
        let ms = std::time::Duration::from_millis;
        assert!(!busy_after(false, ms(60), ms(250)) && busy_after(false, ms(70), ms(250)));
        assert!(busy_after(true, ms(15), ms(250)) && !busy_after(true, ms(12), ms(250)));
        // A window without a call, then one short one.
        assert!(!busy_after(true, ms(5), ms(4000)));
    }

    #[test]
    fn page_windows_cover_one_run_in_place() {
        let (a, b) = (allocate(3), allocate(1));
        let mut window = page_window(&a, PAGE + 3, PAGE).expect("one run");
        assert_eq!(window.bytes().len(), PAGE);
        window.bytes().fill(0x5a);
        drop(window);
        let (second, third) = (page_bytes(a[1]), page_bytes(a[2]));
        assert!(second[..3].iter().all(|&b| b == 0));
        assert!(second[3..].iter().all(|&b| b == 0x5a));
        assert!(third[..3].iter().all(|&b| b == 0x5a));
        assert!(third[3..].iter().all(|&b| b == 0));
        // Several runs, or an unknown page: no window.
        assert!(page_window(&[a[0], b[0]], 0, PAGE + 1).is_none());
        assert!(page_window(&[a[1], a[0]], 0, PAGE + 1).is_none());
        assert!(page_window(&[0x10], 0, 1).is_none());
        // One page of several is still one run.
        assert!(page_window(&[a[0], b[0]], 0, PAGE).is_some());
        assert_eq!(XMemFreePhysicalPages(3, a.as_ptr()), 1);
        assert_eq!(XMemFreePhysicalPages(1, b.as_ptr()), 1);
    }

    /// What the title keeps of a page number: `number >> 4`, 21 bits.
    fn kept(number: usize) -> usize {
        (number >> 4 & 0x1f_ffff) << 4
    }

    #[test]
    fn page_numbers_are_given_in_order_then_the_lowest_freed_run() {
        let f = |k: usize| FIRST_PAGE + k * FRAMES;
        let mut numbers = Numbers::new();
        assert_eq!(numbers.take(3), Some(f(0)));
        assert_eq!(numbers.take(2), Some(f(3)));
        // Freed numbers are not given again while new ones fit.
        numbers.give_back(f(1));
        assert_eq!(numbers.take(1), Some(f(5)));
        // Runs that touch are one, whichever is freed first.
        numbers.give_back(f(3));
        numbers.give_back(f(2));
        assert_eq!(numbers.free.iter().map(|(&a, &n)| (a, n)).collect::<Vec<_>>(), [(f(1), 3 * FRAMES)]);
        // Near the limit: the last numbers that fit, then the lowest free run
        // that holds the allocation.
        numbers.next = PAGE_LIMIT - 2 * FRAMES;
        assert_eq!(numbers.take(2), Some(PAGE_LIMIT - 2 * FRAMES));
        assert_eq!(numbers.next, PAGE_LIMIT);
        assert_eq!(numbers.take(4), None);
        assert_eq!(numbers.take(2), Some(f(1)));
        assert_eq!(numbers.take(1), Some(f(3)));
        assert!(numbers.free.is_empty());
        assert_eq!(numbers.take(0), None);
        assert_eq!(numbers.take(usize::MAX), None);
        // A freed run that ends where numbers were never given goes on into
        // them.
        let mut numbers = Numbers::new();
        numbers.next = PAGE_LIMIT - 4 * FRAMES;
        assert_eq!(numbers.take(2), Some(PAGE_LIMIT - 4 * FRAMES));
        numbers.give_back(PAGE_LIMIT - 3 * FRAMES);
        assert_eq!(numbers.take(3), Some(PAGE_LIMIT - 3 * FRAMES));
        assert_eq!(numbers.next, PAGE_LIMIT);
        assert!(numbers.free.is_empty());
        assert_eq!(kept(PAGE_LIMIT - FRAMES), PAGE_LIMIT - FRAMES);
        assert_ne!(kept(PAGE_LIMIT), PAGE_LIMIT);
    }

    /// Allocations and frees of 300 GiB in all, more than twice the numbers
    /// the title's 21 bits hold: every number given is one the title keeps
    /// whole, and none is the number of a live page.
    #[test]
    fn page_numbers_freed_and_given_again_past_the_title_s_21_bits_never_alias() {
        let slots = (PAGE_LIMIT - FIRST_PAGE) / FRAMES;
        let mut live = vec![false; slots];
        // Live allocations: their numbers (some freed one by one already).
        let mut held: Vec<Vec<usize>> = Vec::new();
        let mut numbers = Numbers::new();
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut random = move |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        let (mut given, mut refused, mut live_pages) = (0usize, 0usize, 0usize);
        while given < 300 << 14 {
            // Up to 128 MiB at once; frees keep up to 75 GiB live.
            let n = 1 + random(2048);
            if live_pages + n > 1_200_000 || random(3) == 0 {
                if held.is_empty() {
                    continue;
                }
                let i = random(held.len());
                // Whole, or every other page of it (the title frees what it
                // likes).
                let all = held.swap_remove(i);
                let (freed, kept_back): (Vec<usize>, Vec<usize>) = if random(2) == 0 {
                    (all, Vec::new())
                } else {
                    (all.iter().step_by(2).copied().collect(), all.iter().skip(1).step_by(2).copied().collect())
                };
                for number in freed {
                    let slot = (number - FIRST_PAGE) / FRAMES;
                    assert!(live[slot]);
                    live[slot] = false;
                    live_pages -= 1;
                    numbers.give_back(number);
                }
                if !kept_back.is_empty() {
                    held.push(kept_back);
                }
                continue;
            }
            let Some(first) = numbers.take(n) else {
                refused += 1;
                continue;
            };
            let run: Vec<usize> = (0..n).map(|k| first + k * FRAMES).collect();
            for &number in &run {
                assert!(number >= FIRST_PAGE && number < PAGE_LIMIT, "{number:#x} out of the title's 21 bits");
                assert_eq!(kept(number), number);
                let slot = (number - FIRST_PAGE) / FRAMES;
                assert!(!live[slot], "{number:#x} given while live");
                live[slot] = true;
            }
            live_pages += n;
            given += n;
            held.push(run);
        }
        assert!(numbers.next == PAGE_LIMIT, "the numbers in order ran out");
        // Every number is live or free, once.
        let free: usize = numbers.free.values().map(|len| len / FRAMES).sum();
        assert_eq!(free + live_pages, slots - (PAGE_LIMIT - numbers.next) / FRAMES);
        assert!(refused < given / 1000, "{refused} refused");
    }

    #[test]
    fn freed_page_numbers_are_free_runs() {
        let pages = allocate(5);
        assert_eq!(XMemFreePhysicalPages(5, pages.as_ptr()), 1);
        // (Other tests free theirs meanwhile: runs only grow under the limit.)
        let table = page_table();
        for &number in &pages {
            let run = table.numbers.free.range(..=number).next_back();
            assert!(run.is_some_and(|(&first, &len)| number < first + len), "{number:#x} free");
            assert!(!table.pages.contains_key(&number));
        }
    }

    #[test]
    fn only_large_allocations_are_cut_into_sections_and_only_when_asked() {
        let mb = MIB / PAGE;
        // Unset: one section an allocation, as always.
        let off = section_limits(0, 1024, false);
        assert_eq!(off, (0, 1024 * mb));
        assert_eq!(split_pages(97_600, off), 97_600); // the 6.1 GiB pool
        // 2 MiB sections (32 pages) from 1 GiB (16,384 pages) on.
        let on = section_limits(2, 1024, false);
        assert_eq!(on, (32, 16_384));
        assert_eq!(split_pages(3, on), 3);
        assert_eq!(split_pages(2_960, on), 2_960); // the 185 MB graphics heap
        assert_eq!(split_pages(16_383, on), 16_383);
        assert_eq!(split_pages(16_384, on), 32);
        assert_eq!(split_pages(97_600, on), 32);
        // MTrv0's 256 MB, everything cut: the 32-bit heap too, unless
        // renderer port 1 is on, which needs it in one section.
        let all = section_limits(256, 0, false);
        assert_eq!(split_pages(2_960, all), 2_960); // smaller than a section
        assert_eq!(split_pages(2_960, section_limits(2, 0, false)), 32);
        assert_eq!(split_pages(2_960, section_limits(2, 0, true)), 2_960);
        assert_eq!(split_pages(2_960, section_limits(2, 100, true)), 2_960);
        assert_eq!(split_pages(97_600, section_limits(2, 0, true)), 32);
        assert_eq!(section_limits(1 << 20, 0, false).0, 2048 * mb);
        assert_eq!(split_pages(0, on), 1);
    }

    /// An allocation in sections of 2 pages (as `VICTORY_SECTION_MB` makes
    /// them, smaller): numbered as one allocation; runs, windows, writes,
    /// mappings, page lookups and frees across the sections' ends.
    #[test]
    fn an_allocation_in_sections_maps_writes_and_frees_across_them() {
        let first = allocate_physical(5, 2, 0).expect("allocated");
        let pages: Vec<usize> = (0..5).map(|k| first + k * FRAMES).collect();
        let slices: Vec<Slice> = {
            let table = page_table();
            pages.iter().map(|p| table.pages.get(p).cloned().expect("known page")).collect()
        };
        // Sections of 2, 2 and 1 pages, each page its slice in order.
        let section = |k: usize| Arc::as_ptr(&slices[k].section);
        assert_eq!(slices.iter().map(|s| s.index).collect::<Vec<_>>(), [0, 1, 0, 1, 0]);
        assert_eq!(slices.iter().map(|s| s.section.pages).collect::<Vec<_>>(), [2, 2, 2, 2, 1]);
        assert!(section(0) == section(1) && section(1) != section(2) && section(2) == section(3) && section(3) != section(4));
        let lengths =
            |offset: usize, len: usize| runs(&pages, offset, len).map(|r| r.iter().map(|&(_, n)| n).collect::<Vec<_>>());
        assert_eq!(lengths(0, 5 * PAGE), Some(vec![2, 2, 1]));
        assert_eq!(lengths(PAGE, 2 * PAGE), Some(vec![1, 1]));
        assert_eq!(lengths(2 * PAGE, 2 * PAGE), Some(vec![2]));
        assert!(pages_known(&pages, 0, 5 * PAGE));

        // A window in place within a section, none across its end; a write
        // across it lands all the same.
        assert!(page_window(&pages, 2 * PAGE - 1, 1).is_some());
        assert!(page_window(&pages, 2 * PAGE - 1, 2).is_none());
        assert!(write_physical(&pages, 2 * PAGE - 1, &[17, 29]));
        assert_eq!(page_bytes(pages[1])[PAGE - 1], 17);
        assert_eq!(page_bytes(pages[2])[0], 29);

        // Mapped in one call across all three: a view a section, the bytes
        // there, and each page knows where it is shown.
        let at = XMemVirtualAlloc(std::ptr::null_mut(), 5 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
        assert!(!at.is_null());
        assert_eq!(XMemMapPhysicalPages(at, 5, pages.as_ptr()), at);
        let base = at as usize;
        {
            let physical = physical();
            for (k, slice) in slices.iter().enumerate() {
                let there = physical.slice_at(base + k * PAGE).expect("mapped");
                assert!(Arc::ptr_eq(&there.section, &slice.section) && there.index == slice.index, "page {k}");
            }
            let views: Vec<usize> = physical.views.range(base..base + 5 * PAGE).map(|(_, (len, _))| len / PAGE).collect();
            assert_eq!(views, [2, 2, 1]);
        }
        // SAFETY: mapped read-write.
        unsafe {
            assert_eq!(at.cast::<u8>().byte_add(2 * PAGE - 1).read(), 17);
            assert_eq!(at.cast::<u8>().byte_add(2 * PAGE).read(), 29);
            at.cast::<u8>().byte_add(4 * PAGE + 3).write(5);
        }
        assert_eq!(page_bytes(pages[4])[3], 5);
        assert_eq!(shown_at(&pages, 2 * PAGE - 1, 2), vec![(base + 2 * PAGE - 1, 2)]);
        assert_eq!(shown_at(&pages, 0, 5 * PAGE), vec![(base, 5 * PAGE)]);

        // Scattered one page at a time, out of order, across the sections.
        let other = XMemVirtualAlloc(std::ptr::null_mut(), 3 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
        assert!(!other.is_null());
        let addresses = [other, other.wrapping_byte_add(PAGE), other.wrapping_byte_add(2 * PAGE)];
        let scattered = [pages[4], pages[1], pages[2]];
        assert_eq!(XMemMapPhysicalPagesScatter(addresses.as_ptr(), 3, scattered.as_ptr()), 1);
        // SAFETY: mapped read-write.
        unsafe {
            assert_eq!(other.cast::<u8>().byte_add(3).read(), 5);
            assert_eq!(other.cast::<u8>().byte_add(2 * PAGE - 1).read(), 17);
            assert_eq!(other.cast::<u8>().byte_add(2 * PAGE).read(), 29);
        }
        let mut shown = shown_at(&pages, PAGE, 2 * PAGE);
        shown.sort_unstable();
        let mut want = vec![(base + PAGE, 2 * PAGE), (other as usize + PAGE, 2 * PAGE)];
        want.sort_unstable();
        assert_eq!(shown, want);

        // Freed in two calls while mapped: the pages stay readable through
        // their views, and each section goes with its last view.
        let gone: Vec<std::sync::Weak<Section>> = slices.iter().map(|s| Arc::downgrade(&s.section)).collect();
        drop(slices);
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
        assert!(!pages_known(&pages, 0, PAGE) && pages_known(&pages, 3 * PAGE, 2 * PAGE));
        // SAFETY: still mapped.
        assert_eq!(unsafe { at.cast::<u8>().byte_add(2 * PAGE).read() }, 29);
        assert_eq!(XMemFreePhysicalPages(2, pages[3..].as_ptr()), 1);
        assert!(gone.iter().all(|w| w.strong_count() > 0), "views hold their sections");
        assert_eq!(XMemMapPhysicalPages(at, 5, std::ptr::null()), at);
        assert_eq!(XMemMapPhysicalPagesScatter(addresses.as_ptr(), 3, [0usize; 3].as_ptr()), 1);
        assert!(gone.iter().all(|w| w.strong_count() == 0), "no view, no page: the sections are gone");
    }
}
