//! Where the process's memory goes, in release builds too, and the title
//! memory that only the card needs, taken out of RAM.
//!
//! **The breakdown line.** Every `VICTORY_MEM_LINE_S` seconds (10 unless
//! set; `0`: never) a line `memory breakdown` splits the process's private
//! commit and its working set into what holds them:
//!
//! - title memory the HLE committed (`xmem`), by kind: CPU-only,
//!   GPU-visible, GPU-visible write-combined (the CPU only writes it),
//!   physical pages (pagefile-backed sections: `TileHeap` and the title's
//!   other physical pages, shared commit, not in the private bytes), and
//!   which of it is write-watched;
//! - our copies of title memory: host copies of title buffers, windows of
//!   title memory outside buffers, the CPU side of copies in the card's
//!   memory, the "before" twins and the snapshot pool;
//! - upload staging: texture staging, the staging pool's blocks, the host
//!   lists' scratch and other upload buffers;
//! - the host lists and their command allocators (`COMMANDS`): how many
//!   lists live and idle, the allocators they record on
//!   (`crate::host::cmdalloc`), and the buffers the lists keep for
//!   themselves; the driver's command memory has no counter, so "the rest"
//!   is also said per allocator alive (the run of 2026-11-27: 13.2 GB of it
//!   beside 1,459 host lists of two allocators each);
//! - the pipeline library and shader store in memory;
//! - what the system counts of the PC's memory shared with the card (every
//!   D3D12 resource of ours in system memory), the process heap, and the
//!   rest (driver command memory, thread stacks, DirectStorage requests,
//!   audio: no counters of their own).
//!
//! Counters are read every line; what only a walk of the address space
//! can say (committed and resident bytes by kind, sampled with
//! `QueryWorkingSetEx` one page in sixteen) comes from a census every
//! `VICTORY_MEM_CENSUS_S` seconds (120 unless set; `0`: never) and once at
//! each new peak of private bytes (`memory breakdown at a new peak`, at
//! most once a minute). The census skips the title's placeholders and our
//! views of its sections (their counters say what they hold): a query of a
//! region of gigabytes held up other threads' memory calls for 89 ms.
//!
//! **GPU-owned title memory out of RAM** (`VICTORY_TITLE_TRIM`). A texture
//! the title picks by index is detiled once into a staging buffer and
//! uploaded to its host copy on the card; its title memory is never read by
//! us again (`texture.rs`, `once`), unless the card's policy lets the copy
//! go and makes it again. Those pages are the title's texture data, kept
//! in RAM for nobody. Once uploaded, and after `VICTORY_TITLE_TRIM_AFTER_S`
//! seconds (20), they are taken out of the working set (`VirtualUnlock` of
//! pages that are not locked, as the pipeline library's file already is),
//! through the title's view and through our view of the section the pages
//! are in (`xmem`, [`set_trimmer`]). Nothing is discarded: a page taken out
//! keeps its bytes (in the modified list, then the page file) and comes
//! back on the next touch, the title's or ours, so the title can never
//! read zeros where it wrote data. That is the correctness guard; the
//! price of a touch is a page fault. `1`: on; `pressure`: only while the
//! host is short of memory (`crate::residency`); `0` or unset: off. Section
//! locks disable both this and the page pool trim.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const MIB: u64 = 1 << 20;
/// Console addresses lie below this; host allocations above.
const HOST: usize = 1 << 40;
/// One page asked about stands for this much.
const STEP: usize = 64 << 10;

// Title memory, as `xmem` hands it out.

/// What the title asked a reservation to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TitleKind {
    /// Neither processor's GPU bits: the CPU's own memory.
    Cpu,
    /// GPU-visible, cached: both processors read it.
    Gpu,
    /// GPU-visible and write-combined (or uncached): the CPU only writes it.
    GpuWriteCombined,
    /// A placeholder physical pages are mapped into (views of sections).
    PageViews,
}

impl TitleKind {
    const ALL: [TitleKind; 4] = [TitleKind::Cpu, TitleKind::Gpu, TitleKind::GpuWriteCombined, TitleKind::PageViews];

    fn index(self) -> usize {
        self as usize
    }

    fn name(self) -> &'static str {
        match self {
            TitleKind::Cpu => "CPU-only",
            TitleKind::Gpu => "GPU-visible",
            TitleKind::GpuWriteCombined => "GPU-visible write-combined",
            TitleKind::PageViews => "physical page views",
        }
    }
}

/// The host's `MEM_COMMIT`, `MEM_RESERVE_PLACEHOLDER`, write watching.
const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE_PLACEHOLDER: u32 = 0x4_0000;
const MEM_WRITE_WATCH: u32 = 0x20_0000;

/// The kind of a reservation from the console's protection (`protect`: its
/// bits above the host's say how each processor reaches it, 0x200
/// uncached, 0x400 write-combined, 0x800 to 0x40000 the GPU's) and the
/// host's allocation type it was made with (`host_kind`).
pub fn title_kind(protect: u32, host_kind: u32) -> TitleKind {
    const GPU: u32 = 0x7_f800;
    const WRITE_COMBINED: u32 = 0x600;
    if host_kind & MEM_RESERVE_PLACEHOLDER != 0 {
        TitleKind::PageViews
    } else if protect & GPU == 0 {
        TitleKind::Cpu
    } else if protect & WRITE_COMBINED != 0 {
        TitleKind::GpuWriteCombined
    } else {
        TitleKind::Gpu
    }
}

#[derive(Clone, Copy, Debug)]
struct TitleRange {
    len: usize,
    kind: TitleKind,
    watched: bool,
    large: bool,
    initial_commit: u64,
    generation: u64,
}

struct TitleReservations {
    ranges: BTreeMap<usize, TitleRange>,
    generation: u64,
    initial_commit: u64,
}

impl TitleReservations {
    const fn new() -> Self {
        Self { ranges: BTreeMap::new(), generation: 0, initial_commit: 0 }
    }

    fn insert(&mut self, at: usize, mut range: TitleRange) {
        self.generation += 1;
        range.generation = self.generation;
        let replaced = self.ranges.insert(at, range).map_or(0, |old| old.initial_commit);
        self.initial_commit = self.initial_commit - replaced + range.initial_commit;
    }

    fn release(&mut self, at: usize, generation: u64) {
        if let std::collections::btree_map::Entry::Occupied(entry) = self.ranges.entry(at)
            && entry.get().generation == generation
        {
            self.initial_commit -= entry.remove().initial_commit;
        }
    }
}

/// The title's live reservations by address. Full releases retire the exact allocation.
static TITLE: Mutex<TitleReservations> = Mutex::new(TitleReservations::new());
/// Approximation available without scanning, excluding physical page views.
static TITLE_INITIAL_COMMIT: AtomicU64 = AtomicU64::new(0);
/// By [`TitleKind`]: bytes asked for, and of them committed up front.
static TITLE_ASKED: [[AtomicU64; 2]; 4] = [const { [const { AtomicU64::new(0) }; 2] }; 4];

/// `xmem` made a reservation of the title's: `protect` the console's
/// protection, `host_kind` the host's allocation type it was made with,
/// `large`: 2 MiB pages asked for.
pub fn note_title_allocation(at: usize, len: usize, protect: u32, host_kind: u32, large: bool) {
    if at == 0 || len == 0 {
        return;
    }
    let kind = title_kind(protect, host_kind);
    TITLE_ASKED[kind.index()][0].fetch_add(len as u64, Relaxed);
    if host_kind & MEM_COMMIT != 0 {
        TITLE_ASKED[kind.index()][1].fetch_add(len as u64, Relaxed);
    }
    let mut live = lock(&TITLE);
    live.insert(at, TitleRange {
        len,
        kind,
        watched: host_kind & MEM_WRITE_WATCH != 0,
        large,
        initial_commit: if kind != TitleKind::PageViews && host_kind & MEM_COMMIT != 0 { len as u64 } else { 0 },
        generation: 0,
    });
    TITLE_INITIAL_COMMIT.store(live.initial_commit, Relaxed);
}

/// Identifies the reservation before a full VirtualFree. Page views have separate accounting.
pub fn title_release_generation(at: usize) -> Option<u64> {
    lock(&TITLE).ranges.get(&at).filter(|r| r.kind != TitleKind::PageViews).map(|r| r.generation)
}

/// Drops the recorded reservation after a successful release, even if the address was reused.
pub fn note_title_release(at: usize, generation: u64) {
    let mut live = lock(&TITLE);
    live.release(at, generation);
    TITLE_INITIAL_COMMIT.store(live.initial_commit, Relaxed);
}

/// The registered reservation `at` lies in: its start and what it is.
fn title_at(map: &BTreeMap<usize, TitleRange>, at: usize) -> Option<(usize, TitleRange)> {
    map.range(..=at).next_back().filter(|(base, r)| at < *base + r.len).map(|(&b, &r)| (b, r))
}

/// Physical pages (`XMemAllocatePhysicalPages`): bytes of the sections
/// alive, their bytes committed so far, and the sections alive.
static SECTIONS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// Our views of whole sections (`xmem`'s windows, which DirectStorage
/// writes through): address and bytes.
static SECTION_VIEWS: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());

/// A section of `bytes` was made.
pub fn section_made(bytes: u64) {
    SECTIONS[0].fetch_add(bytes, Relaxed);
    SECTIONS[2].fetch_add(1, Relaxed);
}

/// `bytes` more of the sections were committed.
pub fn section_committed(bytes: u64) {
    SECTIONS[1].fetch_add(bytes, Relaxed);
}

/// A section of `bytes`, `committed` of them, is gone.
pub fn section_gone(bytes: u64, committed: u64) {
    sub(&SECTIONS[0], bytes);
    sub(&SECTIONS[1], committed);
    sub(&SECTIONS[2], 1);
}

/// Our view of a whole section at `at`, `len` bytes, was made (`0` len: it
/// is gone).
pub fn section_view(at: usize, len: usize) {
    let mut views = lock(&SECTION_VIEWS);
    if len == 0 {
        views.remove(&at);
    } else {
        views.insert(at, len);
    }
}

fn sub(counter: &AtomicU64, n: u64) {
    let _ = counter.fetch_update(Relaxed, Relaxed, |v| Some(v.saturating_sub(n)));
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// GPU-owned title memory taken out of RAM.

/// What `VICTORY_TITLE_TRIM` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Trim {
    Off,
    On,
    /// Only while the host is short of memory.
    Pressure,
}

pub(crate) fn parse_trim(value: Option<&str>) -> Trim {
    match value.map(str::trim) {
        Some("1") | Some("on") => Trim::On,
        Some("pressure") => Trim::Pressure,
        _ => Trim::Off,
    }
}

fn trim() -> Trim {
    static MODE: std::sync::OnceLock<Trim> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| parse_trim(std::env::var("VICTORY_TITLE_TRIM").ok().as_deref()))
}

/// Seconds between an upload and its title memory leaving RAM.
fn trim_after_ms() -> u64 {
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MS.get_or_init(|| {
        std::env::var("VICTORY_TITLE_TRIM_AFTER_S").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(20) * 1000
    })
}

/// The most bytes taken out a second: the pages go to the modified list,
/// and the system writes them to the page file at its own pace.
const TRIM_PER_SECOND: u64 = 256 << 20;
/// Ranges waiting at most; past that new ones are not noted (counted).
const QUEUED_MOST: usize = 1 << 16;
/// Ranges taken out that the census samples to see what came back.
const DONE_KEPT: usize = 1 << 13;

/// Takes a range of title memory out of the working set, with every view
/// of its pages: returns the bytes asked to leave. Set by `xmem`, which
/// knows the views.
pub type Trimmer = fn(usize, usize) -> u64;
static TRIMMER: std::sync::OnceLock<Trimmer> = std::sync::OnceLock::new();

/// Takes the page pool's pages that no view of the title's showed for a
/// while out of RAM (`xmem`, which knows the views): arguments the age in
/// ms and the most bytes; the ranges taken out go to the vector; returns
/// the bytes asked to leave, the bytes no view shows now and of them those
/// taken out.
pub type PoolTrimmer = fn(u64, u64, &mut Vec<(usize, usize)>) -> [u64; 3];
static POOL_TRIMMER: std::sync::OnceLock<PoolTrimmer> = std::sync::OnceLock::new();

/// Called by `xmem` before the title runs. Section locks and trims are
/// mutually exclusive: a trim must never unlock a section's pages.
pub fn register_trimmers(title: Trimmer, pool: PoolTrimmer, section_locks: bool) {
    let mode = trim();
    if mode == Trim::Off {
        return;
    }
    if section_locks {
        tracing::info!(requested = ?mode, "title memory trims disabled by VICTORY_LOCK_SECTIONS");
        return;
    }
    let _ = TRIMMER.set(title);
    if pool_trim_after_ms() > 0 {
        let _ = POOL_TRIMMER.set(pool);
    }
}

/// Whether `xmem` needs to track the pages that reached the pool's free list.
pub fn tracks_pool_trim() -> bool {
    POOL_TRIMMER.get().is_some()
}

/// Seconds a page of the pool no view shows waits before it leaves RAM
/// (`VICTORY_POOL_TRIM_S`, 30; `0`: never). With `VICTORY_TITLE_TRIM` on
/// (`pressure`: while the host is short of memory).
fn pool_trim_after_ms() -> u64 {
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MS.get_or_init(|| std::env::var("VICTORY_POOL_TRIM_S").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(30) * 1000)
}

/// The page pool, since the start: bytes taken out; now: bytes no view
/// shows, of them taken out; what the last census found back of the
/// ranges taken out, and the bytes it looked at.
static POOL_TRIMS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// The page pool's ranges taken out, newest last.
static POOL_DONE: Mutex<VecDeque<(usize, usize)>> = Mutex::new(VecDeque::new());

/// Takes the pool's free pages out of RAM (on the memory thread, once a
/// second).
fn trim_pool_due() {
    let Some(trimmer) = POOL_TRIMMER.get() else { return };
    let after = pool_trim_after_ms();
    let mode = trim();
    if mode == Trim::Pressure && !crate::residency::pressured() {
        return;
    }
    let mut ranges = Vec::new();
    let [bytes, unshown, taken] = trimmer(after, TRIM_PER_SECOND, &mut ranges);
    POOL_TRIMS[0].fetch_add(bytes, Relaxed);
    POOL_TRIMS[1].store(unshown, Relaxed);
    POOL_TRIMS[2].store(taken, Relaxed);
    let mut done = lock(&POOL_DONE);
    done.extend(ranges);
    while done.len() > DONE_KEPT {
        done.pop_front();
    }
}

/// The title's own committed memory, for what it is told it uses
/// (`XMemGetWorkingSetStatistics`): its reservations' (by the census when
/// there is one, else what was committed up front in live reservations) and
/// its physical pages'. Returns that sum, the reservations' part, the physical pages' part.
pub fn title_committed() -> [u64; 3] {
    let census = *lock(&CENSUS);
    let up_front = TITLE_INITIAL_COMMIT.load(Relaxed);
    let reservations = census.map_or(up_front, |c| c.title[..3].iter().map(|t| t[0]).sum::<u64>() + c.title_other[0]);
    let physical = SECTIONS[1].load(Relaxed);
    [reservations + physical, reservations, physical]
}

/// Waiting: when due (ms), address, bytes.
static QUEUED: Mutex<VecDeque<(u64, usize, usize)>> = Mutex::new(VecDeque::new());
/// Taken out, newest last (for the census's look at what came back).
static DONE: Mutex<VecDeque<(usize, usize)>> = Mutex::new(VecDeque::new());
/// Since the start: ranges noted, not noted (queue full), ranges for which
/// the backend asked Windows to trim pages, and the requested bytes.
static TRIMS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// What the last census found back in memory of the ranges taken out
/// (estimate) and the bytes it looked at.
static CAME_BACK: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The title memory `[at, at + len)` a texture's host copy on the card was
/// filled from: nothing of ours reads it again ([`crate::texture`]'s
/// textures picked by index).
pub(crate) fn gpu_owned(at: usize, len: usize) {
    if TRIMMER.get().is_none() || len < STEP || at >= HOST {
        return;
    }
    // By what the title asked the memory to be ([`trim_rule`]).
    let kind = title_at(&lock(&TITLE).ranges, at).map(|(_, r)| r.kind);
    if !trim_rule(kind) {
        TRIM_KINDS[kind_slot(kind)][1].fetch_add(len as u64, Relaxed);
        return;
    }
    TRIM_KINDS[kind_slot(kind)][0].fetch_add(len as u64, Relaxed);
    let due = crate::host::coarse_ms() + trim_after_ms();
    let mut queue = lock(&QUEUED);
    if queue.len() >= QUEUED_MOST {
        TRIMS[1].fetch_add(1, Relaxed);
        return;
    }
    queue.push_back((due, at, len));
    TRIMS[0].fetch_add(1, Relaxed);
}

/// The ranges due by `now` from the front of `queue` (noted in order, so
/// due in order), whole pages of 4 KiB inside each, at most `most` bytes;
/// joined where they touch or overlap.
fn take_due(queue: &mut VecDeque<(u64, usize, usize)>, now: u64, most: u64) -> Vec<(usize, usize)> {
    const PAGE: usize = 4096;
    let mut out: Vec<(usize, usize)> = Vec::new();
    let mut taken = 0u64;
    while let Some(&(due, at, len)) = queue.front() {
        if due > now || taken >= most {
            break;
        }
        queue.pop_front();
        // Only pages the range holds whole: a page it shares with other
        // data stays (it would come back at once).
        let (from, to) = (at.next_multiple_of(PAGE), (at + len) / PAGE * PAGE);
        if to <= from {
            continue;
        }
        taken += (to - from) as u64;
        out.push((from, to));
    }
    out.sort_unstable();
    let mut joined: Vec<(usize, usize)> = Vec::with_capacity(out.len());
    for (from, to) in out {
        match joined.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ => joined.push((from, to)),
        }
    }
    joined.into_iter().map(|(from, to)| (from, to - from)).collect()
}

/// Whether title memory of `kind` (`None`: in no reservation `xmem` made,
/// the image's or the low heaps') whose texture is on the card may leave
/// RAM. The rules (the owner's group, checked against the code):
/// - GPU-visible write-combined: the CPU only writes it, the card reads our
///   copy: yes;
/// - GPU-visible, cached: both processors read it; only what is provably
///   not read again, as a texture picked by index whose upload ran (the
///   only caller): yes;
/// - views of physical pages (`TileHeap` and others): yes, through the
///   views our trimmer knows (`xmem`'s);
/// - CPU-only, and memory of no reservation: never.
///
/// Taken out is never discarded (`VirtualUnlock`): the next touch brings it
/// back (`CAME_BACK`).
pub(crate) fn trim_rule(kind: Option<TitleKind>) -> bool {
    matches!(kind, Some(TitleKind::GpuWriteCombined | TitleKind::Gpu | TitleKind::PageViews))
}

/// The slot of `kind` in [`TRIM_KINDS`]: the kinds, then none.
fn kind_slot(kind: Option<TitleKind>) -> usize {
    kind.map_or(4, TitleKind::index)
}

/// Since the start, by kind ([`kind_slot`]): bytes noted to leave RAM, and
/// bytes kept by [`trim_rule`].
static TRIM_KINDS: [[AtomicU64; 2]; 5] = [const { [const { AtomicU64::new(0) }; 2] }; 5];

/// Bytes of title memory taken out of RAM since the start.
pub(crate) fn trimmed_bytes() -> u64 {
    TRIMS[3].load(Relaxed)
}

/// Takes out what is due (on the memory thread, once a second).
fn trim_due() {
    let Some(trimmer) = TRIMMER.get() else { return };
    let mode = trim();
    if mode == Trim::Pressure && !crate::residency::pressured() {
        return;
    }
    let mut due = take_due(&mut lock(&QUEUED), crate::host::coarse_ms(), TRIM_PER_SECOND);
    if due.is_empty() {
        return;
    }
    let mut bytes = 0u64;
    due.retain(|&(at, len)| {
        let trimmed = trimmer(at, len);
        bytes += trimmed;
        trimmed != 0
    });
    TRIMS[2].fetch_add(due.len() as u64, Relaxed);
    TRIMS[3].fetch_add(bytes, Relaxed);
    let mut done = lock(&DONE);
    done.extend(due);
    while done.len() > DONE_KEPT {
        done.pop_front();
    }
}

// The line.

/// The census's findings, kept for the lines between censuses.
#[derive(Clone, Copy, Debug, Default)]
struct Census {
    at_ms: u64,
    took_ms: u64,
    regions: u64,
    /// Title private memory by [`TitleKind`]: committed, resident.
    title: [[u64; 2]; 4],
    /// Of the title's committed: write-watched, and on 2 MiB pages.
    title_watched: u64,
    title_large: u64,
    /// Private memory at console addresses no reservation of `xmem` holds
    /// (the title's image data, the low heaps): committed, resident.
    title_other: [u64; 2],
    /// Our views of the title's sections: resident (sampled).
    section_views_resident: u64,
    /// Host addresses: private (committed, resident), of it write-combined
    /// (committed), mapped files and sections (committed, resident),
    /// programs and libraries (committed).
    host_private: [u64; 2],
    host_write_combined: u64,
    /// Of it, in RAM (sampled).
    host_write_combined_resident: u64,
    /// The write-combined regions by size ([`WC_CLASSES`]): count, bytes.
    host_write_combined_classes: [[u64; 2]; WC_CLASSES.len()],
    host_mapped: [u64; 2],
    images: u64,
    /// The process heap: committed, of it allocated (`HeapSummary`).
    heap: [u64; 2],
    /// Memory of ours at console addresses ([`note_ours`]: the arenas of
    /// title memory by address and their directory): committed, resident.
    ours_low: [u64; 2],
    /// `crate::resource::target_accounts`, taken with the census.
    targets: [u64; 8],
}

/// Memory of ours at console addresses (`crate::upload::reserve`), by
/// address: its bytes. Never freed.
static OURS: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());

/// `crate::upload::reserve` made `[at, at + len)`: ours, though at a
/// console address.
pub(crate) fn note_ours(at: usize, len: usize) {
    lock(&OURS).insert(at, len);
}

fn owned_console_backing() -> u64 {
    lock(&OURS).values().map(|&bytes| bytes as u64).sum()
}

static CENSUS: Mutex<Option<Census>> = Mutex::new(None);

/// The process's memory: private bytes, working set, of it private, shared
/// commit (sections), peak private.
fn process() -> [u64; 5] {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX2};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS_EX2 {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process and a sized structure (the call takes the
    // larger structures by their size).
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), c.cb) };
    [c.PrivateUsage as u64, c.WorkingSetSize as u64, c.PrivateWorkingSetSize as u64, c.SharedCommitUsage, c.PeakPagefileUsage as u64]
}

/// The PC: physical memory, of it free, commit left.
fn system() -> [u64; 3] {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    unsafe { GlobalMemoryStatusEx(&mut m) };
    [m.ullTotalPhys, m.ullAvailPhys, m.ullAvailPageFile]
}

/// Of `asked` pages (address, answer), the bytes each stands for added to
/// `present[kind]` where the page is in the working set.
fn resident(asked: &mut Vec<[usize; 2]>, stands: &mut Vec<(usize, u64)>, present: &mut [u64]) {
    use windows_sys::Win32::System::ProcessStatus::K32QueryWorkingSetEx;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    if asked.is_empty() {
        return;
    }
    // SAFETY: our own process; `asked` holds that many entries of two
    // words each, as the call fills them in.
    let ok = unsafe { K32QueryWorkingSetEx(GetCurrentProcess(), asked.as_mut_ptr().cast(), (asked.len() * 16) as u32) } != 0;
    if ok {
        for (a, &(kind, bytes)) in asked.iter().zip(stands.iter()) {
            // Bit 0: the page is in the process's working set.
            if a[1] & 1 != 0 {
                present[kind] += bytes;
            }
        }
    }
    asked.clear();
    stands.clear();
}

/// Samples `[at, at + len)` one page in sixteen into `kind`.
fn sample(at: usize, len: usize, kind: usize, asked: &mut Vec<[usize; 2]>, stands: &mut Vec<(usize, u64)>, present: &mut [u64]) {
    let mut offset = 0;
    while offset < len {
        asked.push([at + offset, 0]);
        stands.push((kind, STEP.min(len - offset) as u64));
        if asked.len() == 4096 {
            resident(asked, stands, present);
        }
        offset += STEP;
    }
}

/// Walks the address space (see the module's comment).
fn census() -> Census {
    use windows_sys::Win32::System::Memory::{
        MEM_IMAGE, MEM_MAPPED, MEMORY_BASIC_INFORMATION, PAGE_WRITECOMBINE, VirtualQuery,
    };
    let started = std::time::Instant::now();
    let title_map = lock(&TITLE).ranges.clone();
    let views = lock(&SECTION_VIEWS).clone();
    let mut c = Census::default();
    // Sample buckets: 0..4 title kinds, 4 title other, 5 host private,
    // 6 host mapped, 7 section views, 8 host private write-combined.
    let mut present = [0u64; 10];
    let ours = lock(&OURS).clone();
    let mut asked: Vec<[usize; 2]> = Vec::with_capacity(4096);
    let mut stands: Vec<(usize, u64)> = Vec::with_capacity(4096);
    let mut at = 0usize;
    loop {
        // Skipped whole: placeholders (physical page views) and our views
        // of sections. Their counters say what they hold.
        if let Some((base, r)) = title_at(&title_map, at).filter(|(_, r)| r.kind == TitleKind::PageViews) {
            at = base + r.len;
            continue;
        }
        if let Some((&base, &len)) = views.range(..=at).next_back().filter(|(b, l)| at < **b + **l) {
            at = base + len;
            continue;
        }
        // SAFETY: plain data filled in by the query.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        if unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } == 0 {
            break;
        }
        c.regions += 1;
        let (base, size) = (m.BaseAddress as usize, m.RegionSize);
        let mut end = base.saturating_add(size);
        // A region that runs into a skipped one is cut there.
        if let Some((&next, _)) = title_map.range(at + 1..).find(|(_, r)| r.kind == TitleKind::PageViews) {
            end = end.min(next.max(at + 1));
        }
        if let Some((&next, _)) = views.range(at + 1..).next() {
            end = end.min(next.max(at + 1));
        }
        let len = end - at;
        if m.State == windows_sys::Win32::System::Memory::MEM_COMMIT {
            let bucket = if m.Type == MEM_IMAGE {
                c.images += len as u64;
                None
            } else if m.Type == MEM_MAPPED {
                c.host_mapped[0] += len as u64;
                Some(6)
            } else if at < HOST {
                match title_at(&title_map, at) {
                    Some((_, r)) => {
                        c.title[r.kind.index()][0] += len as u64;
                        if r.watched {
                            c.title_watched += len as u64;
                        }
                        if r.large {
                            c.title_large += len as u64;
                        }
                        Some(r.kind.index())
                    }
                    None if ours.range(..=at).next_back().is_some_and(|(&b, &l)| at < b + l) => {
                        c.ours_low[0] += len as u64;
                        Some(9)
                    }
                    None => {
                        c.title_other[0] += len as u64;
                        Some(4)
                    }
                }
            } else {
                c.host_private[0] += len as u64;
                if m.Protect & PAGE_WRITECOMBINE != 0 {
                    c.host_write_combined += len as u64;
                    let class = wc_class(len as u64);
                    c.host_write_combined_classes[class][0] += 1;
                    c.host_write_combined_classes[class][1] += len as u64;
                    // (Counted with the host's private memory below too.)
                    sample(at, len, 8, &mut asked, &mut stands, &mut present);
                }
                Some(5)
            };
            if let Some(bucket) = bucket {
                sample(at, len, bucket, &mut asked, &mut stands, &mut present);
            }
        }
        if end <= at {
            break;
        }
        at = end;
    }
    for (&base, &len) in &views {
        sample(base, len, 7, &mut asked, &mut stands, &mut present);
    }
    resident(&mut asked, &mut stands, &mut present);
    for k in 0..4 {
        c.title[k][1] = present[k];
    }
    c.title_other[1] = present[4];
    c.ours_low[1] = present[9];
    #[cfg(windows)]
    {
        c.targets = crate::resource::target_accounts();
    }
    c.host_private[1] = present[5] + present[8];
    c.host_write_combined_resident = present[8];
    c.host_mapped[1] = present[6];
    c.section_views_resident = present[7];
    // What came back of the ranges taken out.
    {
        let done: Vec<(usize, usize)> = lock(&DONE).iter().copied().collect();
        let mut back = [0u64; 1];
        let mut looked = 0u64;
        for (at, len) in done {
            looked += len as u64;
            sample(at, len, 0, &mut asked, &mut stands, &mut back);
        }
        resident(&mut asked, &mut stands, &mut back);
        CAME_BACK[0].store(back[0], Relaxed);
        CAME_BACK[1].store(looked, Relaxed);
        // The same of the page pool's.
        let done: Vec<(usize, usize)> = lock(&POOL_DONE).iter().copied().collect();
        let mut back = [0u64; 1];
        let mut looked = 0u64;
        for (at, len) in done {
            looked += len as u64;
            sample(at, len, 0, &mut asked, &mut stands, &mut back);
        }
        resident(&mut asked, &mut stands, &mut back);
        POOL_TRIMS[3].store(back[0], Relaxed);
        POOL_TRIMS[4].store(looked, Relaxed);
    }
    c.heap = heap_now();
    c.took_ms = started.elapsed().as_millis() as u64;
    c.at_ms = crate::host::now_ms();
    c
}

/// The process heap: committed, allocated (`HeapSummary`), as of at most
/// `VICTORY_HEAP_SUMMARY_S` seconds ago (60). `HeapSummary` walks the whole
/// heap holding its lock, and every thread that allocates waits for it: in
/// the run of 2026-11-30 17:09 (`VICTORY_HEAP_BREAKDOWN=1`, a line every
/// 10 s, a 2.8 GB heap) each memory line was a frame of 520-710 ms, growing
/// with the heap; the run before without it had none.
fn heap_now() -> [u64; 2] {
    use windows_sys::Win32::System::Memory::{GetProcessHeap, HEAP_SUMMARY, HeapSummary};
    static LAST: Mutex<Option<(std::time::Instant, [u64; 2])>> = Mutex::new(None);
    let every = std::time::Duration::from_secs(every("VICTORY_HEAP_SUMMARY_S", 60));
    if let Some((at, heap)) = *lock(&LAST)
        && at.elapsed() < every
    {
        return heap;
    }
    let began = std::time::Instant::now();
    // SAFETY: the process heap, and a sized structure.
    let heap = unsafe {
        let mut s = HEAP_SUMMARY { cb: size_of::<HEAP_SUMMARY>() as u32, ..Default::default() };
        if HeapSummary(GetProcessHeap(), 0, &mut s) != 0 { [s.cbCommitted as u64, s.cbAllocated as u64] } else { [0; 2] }
    };
    let took = began.elapsed();
    *lock(&LAST) = Some((std::time::Instant::now(), heap));
    tracing::info!(
        took_ms = took.as_millis() as u64,
        committed_mb = heap[0] >> 20,
        allocated_mb = heap[1] >> 20,
        "the process heap summed up (HeapSummary: every thread that allocates waits for it; VICTORY_HEAP_SUMMARY_S)"
    );
    heap
}

/// What the process's commit is made of, in bytes (see [`commit_text`]).
#[derive(Clone, Copy, Debug, Default)]
struct CommitParts {
    /// Private commit (`PrivateUsage`) and shared commit (the title's
    /// page-file-backed sections).
    private: u64,
    shared: u64,
    /// Title reservations committed up front (CPU-only, GPU-visible,
    /// write-combined), other private memory at console addresses, the
    /// sections' committed bytes.
    title_up_front: u64,
    title_other: u64,
    /// Our committed reservations at console addresses, including RT arenas.
    console_backing: u64,
    sections: u64,
    /// Our D3D12 resources in the PC's memory, and of them: host copies of
    /// title memory (buffers and windows), CPU sides of copies on the card,
    /// ray-tracing structures (arenas by address: CPU sides and sides in
    /// the PC's memory), staging.
    system_resources: u64,
    copies: u64,
    card_sides: u64,
    ray_tracing: u64,
    staging: u64,
    /// The card's memory in use, charged to our commit too.
    card: u64,
    heap: u64,
}

/// The COMMIT part of the line: the system's (`system`), ours, others',
/// and ours by part; `title_in_ram`: of the title's up-front commit, what
/// the census found in RAM.
fn commit_text(p: &CommitParts, system: Option<crate::commit::System>, title_in_ram: u64) -> String {
    let ours = p.private + p.shared;
    let (total, limit, peak) = system.map_or((0, 0, 0), |s| (s.total, s.limit, s.peak));
    let beyond = rest(p.private, &[p.title_up_front, p.title_other, p.console_backing, p.system_resources, p.card, p.heap]);
    let [times, seconds, shed, refused] = crate::commit::counts();
    format!(
        "the system {} of {} MB (peak {} MB), {} MB left; ours {} MB ({} MB private, {} MB shared), others {} MB. Ours by part: \
         title committed up front {} MB ({} MB of it in RAM now; the rest never touched or paged out), title's other private \
         {} MB, our committed backing at console addresses {} MB, title's physical sections {} MB (shared); our D3D12 resources in the PC's memory {} MB. Overlapping allocation counters: \
         host copies of title memory {} MB, CPU sides of copies on the card {} MB, ray-tracing structures {} MB, staging {} MB. The card's memory \
         in use charged again {} MB; process heap {} MB; beyond that {} MB. Short of commit (VICTORY_COMMIT_FLOOR_MB) {} times, \
         {} s, {} MB shed, {} ray-tracing arenas refused",
        mb(total),
        mb(limit),
        mb(peak),
        mb(limit.saturating_sub(total)),
        mb(ours),
        mb(p.private),
        mb(p.shared),
        mb(total.saturating_sub(ours)),
        mb(p.title_up_front),
        mb(title_in_ram),
        mb(p.title_other),
        mb(p.console_backing),
        mb(p.sections),
        mb(p.system_resources),
        mb(p.copies),
        mb(p.card_sides),
        mb(p.ray_tracing),
        mb(p.staging),
        mb(p.card),
        mb(p.heap),
        mb(beyond),
        times,
        seconds,
        mb(shed),
        refused,
    )
}

/// The process's commit: private, shared (sections), and the card's
/// memory in use that is charged to it (for `crate::commit`'s warning).
pub(crate) fn our_commit() -> [u64; 3] {
    let p = process();
    let card = crate::host::host().and_then(|h| h.video_memory()).map_or(0, |m| m[1]);
    [p[0], p[3], card]
}

/// Upper bounds of the size classes of write-combined regions in the census.
/// Measured outside the game (`crate::memprobe`, RX 9070 XT): every
/// allocation of ours in the card's own memory is backed by as much
/// write-combined private commit of the process, not in RAM (a texture block
/// of 64 MiB: 64 MiB; a committed card buffer of 64 KiB: 256 KiB), so these
/// classes are mostly the card's allocations by size.
const WC_CLASSES: [u64; 6] = [256 << 10, 1 << 20, 4 << 20, 16 << 20, 64 << 20, u64::MAX];

/// The class of a region of `len` bytes.
fn wc_class(len: u64) -> usize {
    WC_CLASSES.iter().position(|&bound| len <= bound).unwrap_or(WC_CLASSES.len() - 1)
}

/// What of the private bytes that no counter names is the card's memory:
/// the system charges the process's commit for what it holds on the card
/// (`card_used`), as write-combined private pages that are not in RAM. The
/// rest beyond that.
fn beyond_the_card(rest: u64, card_used: u64) -> u64 {
    rest.saturating_sub(card_used)
}

/// `total` less `parts`, never below zero: what the counters leave unnamed.
fn rest(total: u64, parts: &[u64]) -> u64 {
    parts.iter().fold(total, |left, &p| left.saturating_sub(p))
}

/// Whether private bytes at `now` make a new peak worth a line: `step`
/// above the last peak said.
fn new_peak(said: u64, now: u64, step: u64) -> bool {
    now >= said.saturating_add(step)
}

fn every(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(default)
}

fn mb(b: u64) -> u64 {
    b / MIB
}

/// The line (`peak`: said at a new peak).
fn line(peak: bool) {
    let [private, working, private_working, shared_commit, peak_private] = process();
    let [total, free, commit_left] = system();
    let census = *lock(&CENSUS);
    let copies = crate::shadow::breakdown();
    let staged = crate::texture::live_staging_bytes();
    let [_, staging_pool_mib] = crate::pool::memory();
    let alive: Vec<u64> = crate::host::ALIVE.iter().map(|a| a.load(Relaxed)).collect();
    let kept = crate::pipeline::kept();
    let card = crate::host::host().and_then(|h| h.video_memory());
    let [card_budget, card_used, shared_budget, shared_used] = card.unwrap_or_default();
    let quiet = crate::host::quiet_sweeps();
    let unsent_held = crate::host::unsent_held();
    let moved = crate::vram::moved();
    let filled = crate::resource::KINDS[1].load(Relaxed);
    let asked = |k: TitleKind, i: usize| TITLE_ASKED[k.index()][i].load(Relaxed);
    let title_text = TitleKind::ALL
        .iter()
        .map(|&k| {
            let (committed, there) = census.map_or((0, 0), |c| (c.title[k.index()][0], c.title[k.index()][1]));
            if k == TitleKind::PageViews {
                format!("{} {} MB reserved", k.name(), mb(asked(k, 0)))
            } else {
                format!(
                    "{} {} MB asked ({} MB committed up front; census: {} MB committed, {} MB in RAM, {} MB committed and not \
                     in RAM: never touched, or taken out by us or the system)",
                    k.name(),
                    mb(asked(k, 0)),
                    mb(asked(k, 1)),
                    mb(committed),
                    mb(there),
                    mb(committed.saturating_sub(there))
                )
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let title_private: u64 = census.map_or(0, |c| c.title.iter().map(|t| t[0]).sum::<u64>() + c.title_other[0]);
    let heap = census.map_or(0, |c| c.heap[0]);
    let console_backing = owned_console_backing();
    let other = rest(private, &[title_private, console_backing, heap, shared_used]);
    let beyond = beyond_the_card(other, card_used);
    let commands = commands_text(alive[0], beyond);
    let commit_text = {
        let title_up_front: u64 = [TitleKind::Cpu, TitleKind::Gpu, TitleKind::GpuWriteCombined].iter().map(|&k| asked(k, 1)).sum();
        let title_in_ram: u64 = census.map_or(0, |c| c.title[0][1] + c.title[1][1] + c.title[2][1]);
        let by_address = crate::shadow::by_address_bytes();
        let staging = staged + (staging_pool_mib << 20) + alive[2];
        let parts = CommitParts {
            private,
            shared: shared_commit,
            title_up_front,
            title_other: census.map_or(0, |c| c.title_other[0]),
            console_backing,
            sections: SECTIONS[1].load(Relaxed),
            system_resources: shared_used,
            copies: copies[1],
            card_sides: copies[6],
            ray_tracing: by_address[0] + by_address[2],
            staging,
            card: card_used,
            heap,
        };
        commit_text(&parts, crate::commit::system(), title_in_ram)
    };
    tracing::info!(
        "memory breakdown{} (VICTORY_MEM_LINE_S): private {} MB (peak {} MB), working set {} MB ({} MB of it private), \
         shared commit {} MB; the PC has {} MB, {} MB free, {} MB left to commit. COMMIT: {}. \
         TITLE (xmem): {}; of the census's committed {} MB write-watched, {} MB on 2 MiB pages, \
         {} MB other private at console addresses ({} MB in RAM); physical pages: {} sections {} MB, {} MB committed \
         (shared commit, not private), {} MB in RAM through our views. \
         OUR COPIES of title memory: {} host copies {} MB, of them {} windows {} MB; CPU sides of copies on the card {} MB; \
         'before' twins in RAM {} MB, snapshot pool {} MB, 'before' twins on the card {} MB. \
         STAGING: texture staging alive {} MB, staging pool {} MB, list scratch {} MB ({} MB spare), lists' other uploads {} MB, \
         {} host lists. COMMANDS: {}. PIPELINES: {} shader containers {} MB, {} translations {} MB, library file {} MB mapped ({} MB let go). \
         THE CARD: {} MB of {} MB in use; the PC's memory shared with it (our D3D12 system-memory resources) {} MB of a budget of {} MB \
         (windows and spare windows kept under {}% of it, VICTORY_SHARED_LINE_PCT); sweeps while nothing was submitted {} ({} ms in all, \
         longest {} ms; {} looks found a submission underway; {} retired objects let go of, retired 2 s or more before; {} sweeps let go of none as a list had been opened within 2 s, {} as a title's list was open, {} as a list the title closed was not executed yet, and {} let go of what was due past one closed and not executed taken for abandoned (VICTORY_SWEEP_LAPSE_MS {}); {} sweeps ran the bury; {} pauses whose bury never ran as a list the title closed was not executed; the bury held now by one for {} ms; VICTORY_SWEEP_WATCH); \
         host copies, twins and windows waiting in retirement {} MB (lists and slots may hold them too); \
         retirement by ownership {} now (VICTORY_RETIRE_BY_OWNER): lists took {} holds of what their commands name by pointer, the draining move left {} copies taken or used between its two looks; {}; \
         title-filled host textures {} MB, textures the host renders to or writes {} MB (the title's targets at its \
         sizes), the swap chain {} MB and frame generation's context {} MB when they were made; card sides of copies cut from blocks (VICTORY_CARD_BUFFER_BLOCKS) {} since the start ({} MB), blocks of them {} MB. MOVED from RAM to the card: windows {} MB, title texture memory taken out \
         of RAM after its upload {} MB in {} ranges ({} ranges noted, {} not noted, {} waiting; of those last looked at {} MB \
         came back of {} MB; the page pool's pages no view shows {} MB, {} MB of them taken out of RAM (VICTORY_POOL_TRIM_S), \
         {} MB taken out since the start, of the last looked at {} MB came back of {} MB; noted by kind: GPU-visible {} MB, write-combined {} MB, page views {} MB; kept in RAM by the \
         rules: CPU-only {} MB, of no reservation {} MB). OTHER: process heap {} MB committed ({} MB allocated), the rest {} MB: of it the card's \
         memory in use, {} MB, which the system charges to our commit too (write-combined private pages, not in RAM), and \
         {} MB beyond it (driver memory, stacks, DirectStorage, audio); census {} s old, {} regions, {} ms",
        if peak { " at a new peak" } else { "" },
        mb(private),
        mb(peak_private),
        mb(working),
        mb(private_working),
        mb(shared_commit),
        mb(total),
        mb(free),
        mb(commit_left),
        commit_text,
        title_text,
        mb(census.map_or(0, |c| c.title_watched)),
        mb(census.map_or(0, |c| c.title_large)),
        mb(census.map_or(0, |c| c.title_other[0])),
        mb(census.map_or(0, |c| c.title_other[1])),
        SECTIONS[2].load(Relaxed),
        mb(SECTIONS[0].load(Relaxed)),
        mb(SECTIONS[1].load(Relaxed)),
        mb(census.map_or(0, |c| c.section_views_resident)),
        copies[0],
        mb(copies[1]),
        copies[2],
        mb(copies[3]),
        mb(copies[6]),
        mb(copies[8]),
        mb(copies[9]),
        mb(copies[7]),
        mb(staged),
        staging_pool_mib,
        mb(alive[2]),
        mb(alive[4]),
        mb(alive[7]),
        alive[0],
        commands,
        kept[0],
        mb(kept[1]),
        kept[2],
        mb(kept[3]),
        mb(kept[4]),
        mb(kept[6]),
        mb(card_used),
        mb(card_budget),
        mb(shared_used),
        mb(shared_budget),
        crate::shadow::shared_line_pct(),
        quiet[0],
        quiet[1] / 1000,
        quiet[2] / 1000,
        quiet[3],
        quiet[4],
        quiet[5],
        quiet[6],
        quiet[7],
        quiet[8],
        unsent_held.1.map_or_else(|| "off".to_string(), |ms| format!("{ms} ms")),
        quiet[9],
        quiet[10],
        unsent_held.0,
        mb(crate::host::retired_bytes()),
        if crate::host::retire_by_owner() { "on" } else { "off" },
        crate::host::BY_OWNER[0].load(Relaxed),
        crate::host::BY_OWNER[1].load(Relaxed),
        crate::host::audit::line(),
        mb(filled),
        mb(crate::host::host_written_texture_bytes()),
        mb(crate::host::SWAP_CHAIN_CARD_BYTES.load(Relaxed)),
        mb(crate::framegen::CONTEXT_CARD_BYTES.load(Relaxed)),
        crate::pool::buffer_block_counts()[0],
        mb(crate::pool::buffer_block_counts()[1]),
        mb(crate::pool::buffer_block_counts()[2]),
        mb(moved[0]),
        mb(TRIMS[3].load(Relaxed)),
        TRIMS[2].load(Relaxed),
        TRIMS[0].load(Relaxed),
        TRIMS[1].load(Relaxed),
        lock(&QUEUED).len(),
        mb(CAME_BACK[0].load(Relaxed)),
        mb(CAME_BACK[1].load(Relaxed)),
        mb(POOL_TRIMS[1].load(Relaxed)),
        mb(POOL_TRIMS[2].load(Relaxed)),
        mb(POOL_TRIMS[0].load(Relaxed)),
        mb(POOL_TRIMS[3].load(Relaxed)),
        mb(POOL_TRIMS[4].load(Relaxed)),
        mb(TRIM_KINDS[1][0].load(Relaxed)),
        mb(TRIM_KINDS[2][0].load(Relaxed)),
        mb(TRIM_KINDS[3][0].load(Relaxed)),
        mb(TRIM_KINDS[0][1].load(Relaxed)),
        mb(TRIM_KINDS[4][1].load(Relaxed)),
        mb(heap),
        mb(census.map_or(0, |c| c.heap[1])),
        mb(other),
        mb(card_used.min(other)),
        mb(beyond),
        census.map_or(0, |c| crate::host::now_ms().saturating_sub(c.at_ms) / 1000),
        census.map_or(0, |c| c.regions),
        census.map_or(0, |c| c.took_ms),
    );
    accounts_line(census.as_ref(), census.map_or(0, |c| c.ours_low[1]));
    if crate::heapbook::enabled() {
        crate::heapbook::line(heap_now(), kept[1] + kept[3] + kept[4]);
    }
    crate::memcensus::line(crate::memcensus::Parts {
        private,
        private_in_ram: private_working,
        card: card_used,
        title_up_front: [TitleKind::Cpu, TitleKind::Gpu, TitleKind::GpuWriteCombined].iter().map(|&k| asked(k, 1)).sum(),
        title_other: census.map_or(0, |c| c.title_other[0]),
        console_backing,
        system_resources: shared_used,
        ours: None,
    });
    if let Some(c) = census {
        tracing::info!(
            "memory census: host private {} MB ({} MB in RAM, {} MB write-combined, {} MB of that in RAM; write-combined regions \
             by size: {}), mapped files and sections at host \
             addresses {} MB ({} MB in RAM), programs and libraries {} MB",
            mb(c.host_private[0]),
            mb(c.host_private[1]),
            mb(c.host_write_combined),
            mb(c.host_write_combined_resident),
            wc_classes_text(&c.host_write_combined_classes),
            mb(c.host_mapped[0]),
            mb(c.host_mapped[1]),
            mb(c.images),
        );
    }
}

/// The line `memory accounts` (with each breakdown line; WP0 of the memory
/// savings plan): what the later work on targets, windows, card copies and
/// spares needs counted, in release builds.
fn accounts_line(census: Option<&Census>, arenas_in_ram: u64) {
    let t = census.map_or([0; 8], |c| c.targets);
    let [never, never_bytes, cells, asked, windows_alive, grid_kb] = crate::shadow::accounts();
    let [small, small_lost] = crate::pool::small_counts();
    let by_address = crate::shadow::by_address_bytes();
    let alive: Vec<u64> = crate::host::ALIVE.iter().map(|a| a.load(Relaxed)).collect();
    let [read_backs, read_back_bytes] = [0, 1].map(|i| crate::host::READ_BACKS[i].load(Relaxed));
    let direct = crate::shadow::direct_counts();
    let staging_pool = match crate::pool::staging_snapshot() {
        Some(s) => format!(
            "{} MB capacity, {} MB live, {} MB resting, {} MB free in occupied blocks, {} MB in {} empty blocks",
            mb(s.capacity),
            mb(s.live),
            mb(s.resting),
            mb(s.free_occupied),
            mb(s.empty_bytes),
            s.empty_blocks,
        ),
        None => "snapshot unavailable".to_owned(),
    };
    tracing::info!(
        "memory accounts: TARGETS (by the census) {} host copies the host renders to or writes, {} MB, their twins {} MB; \
         of them {} placed, {} MB, over {} MB of title addresses (pages shared by address would hold that: {} MB less); \
         {} unmapped by the title and idle 30 s, {} MB. SMALL TEXTURES in blocks {} alive, {} MB lost to the 64 KiB step \
         (VICTORY_POOL_SMALL). CARD COPIES no shader was declared to write {} ({} MB of CPU twins that only pass bytes \
         through); without a CPU twin (VICTORY_CARD_READONLY_DIRECT) {} ({} MB of RAM not taken), given one on a first write          {} ({} MB), {} MB sent from title memory itself. WINDOWS: cells {} MB, asked within them {} MB, {} windows alive, their grid in force {} KiB (VICTORY_WINDOW_KB). {}. SPARES and others in the PC's memory: send spares {} MB, \
         list scratch spares {} MB, read-back buffers made {} ({} MB) since the start, ray-tracing arenas' sides that fell \
         back to the PC's memory {} MB; arenas' backing in RAM {} MB. TEXTURE STAGING POOL (pooled allocations only): {}",
        t[0],
        mb(t[1]),
        mb(t[2]),
        t[3],
        mb(t[4]),
        mb(t[5]),
        mb(t[4].saturating_sub(t[5])),
        t[6],
        mb(t[7]),
        small,
        mb(small_lost),
        never,
        mb(never_bytes),
        direct[0],
        mb(direct[1]),
        direct[2],
        mb(direct[3]),
        mb(direct[4]),
        mb(cells),
        mb(asked),
        windows_alive,
        grid_kb,
        crate::window_holds::line(),
        mb(crate::host::send_spare_bytes()),
        mb(alive[4]),
        read_backs,
        mb(read_back_bytes),
        mb(by_address[2]),
        mb(arenas_in_ram),
        staging_pool,
    );
}

/// The write-combined size classes as text: "up to 256 KiB: n, m MB; ...".
fn wc_classes_text(classes: &[[u64; 2]; WC_CLASSES.len()]) -> String {
    const NAMES: [&str; 6] = ["up to 256 KiB", "to 1 MiB", "to 4 MiB", "to 16 MiB", "to 64 MiB", "larger"];
    NAMES.iter().zip(classes).map(|(name, [n, bytes])| format!("{name} {n} ({} MB)", mb(*bytes))).collect::<Vec<_>>().join(", ")
}

/// Mean bytes per allocator of `rest` bytes over `allocators` (0: none).
fn per_allocator(rest: u64, allocators: u64) -> u64 {
    rest.checked_div(allocators).unwrap_or(0)
}

/// The COMMANDS part of the line: host lists (`lists` alive), the
/// allocators they record on, their own buffers, and "the rest" (`rest`
/// bytes) per allocator alive.
fn commands_text(lists: u64, rest: u64) -> String {
    #[cfg(windows)]
    {
        use crate::host::cmdalloc;
        let idle = crate::list::idle_count();
        let trimmed = crate::list::IDLE_TRIMMED.load(Relaxed);
        let [pc, card] = [0, 1].map(|i| crate::host::LIST_BUFFERS[i].load(Relaxed));
        let made_preludes = crate::host::LISTS[1].load(Relaxed);
        let (allocators, which) = if cmdalloc::on() {
            let [alive, open, draining, spare, made, let_go, recorded] = cmdalloc::census();
            (
                alive,
                format!(
                    "{alive} command allocators, shared (VICTORY_SHARED_ALLOCATORS): {open} taking lists, {draining} retired until their lists have run, {spare} spare (at most {most}; their last cycles recorded {spare_calls} calls); {made} made, {let_go} let go ({grown} grown past a cycle, {full} with the spares full, {trimmed_spares} trimmed for memory, {failed} whose reset failed, {shrunk} past auto's lower most), {recorded} lists recorded on them since the start",
                    most = cmdalloc::spare_most(),
                    spare_calls = cmdalloc::SPARE_CALLS.load(Relaxed),
                    grown = cmdalloc::LET_GO_WHY[cmdalloc::GROWN].load(Relaxed),
                    full = cmdalloc::LET_GO_WHY[cmdalloc::SPARES_FULL].load(Relaxed),
                    trimmed_spares = cmdalloc::LET_GO_WHY[cmdalloc::TRIMMED].load(Relaxed),
                    failed = cmdalloc::LET_GO_WHY[cmdalloc::RESET_FAILED].load(Relaxed),
                    shrunk = cmdalloc::LET_GO_WHY[cmdalloc::SHRUNK].load(Relaxed),
                ),
            )
        } else {
            // One each, and one per prelude made (a list's lives with it).
            let preludes = made_preludes.min(lists);
            (lists + preludes, format!("about {} command allocators, one per list and its prelude (VICTORY_SHARED_ALLOCATORS=0)", lists + preludes))
        };
        format!(
            "{lists} host lists ({idle} idle, {trimmed} idle ones let go since the start; VICTORY_LIST_IDLE_MOST), {which}; their own buffers {} MB in the PC's memory, {} MB on the card; the rest beyond the card's below is {} MB per allocator",
            mb(pc),
            mb(card),
            mb(per_allocator(rest, allocators)),
        )
    }
    #[cfg(not(windows))]
    {
        let _ = rest;
        format!("{lists} host lists")
    }
}

/// Once a second, from the sweep: starts the memory thread.
pub(crate) fn tick() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("victory-memory".into()).spawn(run);
    });
}

fn run() {
    let line_ms = every("VICTORY_MEM_LINE_S", 10) * 1000;
    // Off unless asked: the census walks the address space and held the
    // title's mapping calls and presents up 450 to 600 ms each time (every
    // 30 s with VICTORY_MEM_CENSUS_S=30 in the run of 2026-11-28 20:57: a
    // long frame at each).
    let census_ms = every("VICTORY_MEM_CENSUS_S", 0) * 1000;
    // A new peak is said when private bytes passed the last one said by this.
    const PEAK_STEP: u64 = 512 << 20;
    let (mut last_line, mut last_census) = (crate::host::now_ms(), 0u64);
    let mut peak_said = 0u64;
    loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
        trim_due();
        trim_pool_due();
        let now = crate::host::now_ms();
        let private = process()[0];
        let census_due = census_ms > 0 && (last_census == 0 || now >= last_census + census_ms);
        let peak = new_peak(peak_said, private, PEAK_STEP) && now >= last_census + 60_000 && census_ms > 0;
        if census_due || peak {
            *lock(&CENSUS) = Some(census());
            last_census = crate::host::now_ms();
        }
        if peak {
            peak_said = private;
            line(true);
            last_line = now;
        } else if line_ms > 0 && now >= last_line + line_ms {
            line(false);
            last_line = now;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_follow_the_console_bits() {
        // The run's reservations: 0x22004 with commit and write watch
        // (GPU, cached), 0x2404 (GPU, write-combined), 0x4 (CPU), 0x2004 as
        // a placeholder (the TileHeap: physical pages).
        assert_eq!(title_kind(0x22004, 0x203000), TitleKind::Gpu);
        assert_eq!(title_kind(0x2404, 0x203000), TitleKind::GpuWriteCombined);
        assert_eq!(title_kind(0x4, 0x203000), TitleKind::Cpu);
        assert_eq!(title_kind(0x2004, 0x42000), TitleKind::PageViews);
        assert_eq!(title_kind(0x801, 0x42000), TitleKind::PageViews);
    }

    #[test]
    fn reservations_are_found_by_any_address_inside() {
        let mut map = BTreeMap::new();
        let r = TitleRange { len: 0x1000, kind: TitleKind::Cpu, watched: true, large: false, initial_commit: 0, generation: 0 };
        map.insert(0x10_000, r);
        assert_eq!(title_at(&map, 0x10_000).map(|(b, _)| b), Some(0x10_000));
        assert_eq!(title_at(&map, 0x10_fff).map(|(b, _)| b), Some(0x10_000));
        assert!(title_at(&map, 0x11_000).is_none());
        assert!(title_at(&map, 0xf_fff).is_none());
    }

    #[test]
    fn releasing_reused_title_address_only_unaccounts_the_matching_generation() {
        let mut live = TitleReservations::new();
        let at = 0x10_000;
        let mut range = TitleRange { len: 0x2000, kind: TitleKind::Gpu, watched: true, large: false, initial_commit: 0x2000, generation: 0 };
        live.insert(at, range);
        let old = live.ranges[&at].generation;
        assert_eq!(live.initial_commit, 0x2000);

        range.len = 0x4000;
        range.initial_commit = 0x4000;
        live.insert(at, range);
        live.release(at, old);
        assert_eq!(live.initial_commit, 0x4000);
        let current = live.ranges[&at].generation;
        live.release(at, current);
        live.release(at, current);
        assert_eq!(live.initial_commit, 0);
        assert!(live.ranges.is_empty());
    }

    #[test]
    fn due_ranges_are_whole_pages_joined_and_bounded() {
        let mut q = VecDeque::new();
        // Due at 5: two ranges that touch; one inside a page only; due at 9.
        q.push_back((5, 0x10_0000, 0x1_0000));
        q.push_back((5, 0x11_0000, 0x1_0000));
        q.push_back((5, 0x20_0100, 0x800));
        q.push_back((9, 0x30_0000, 0x1_0000));
        let due = take_due(&mut q, 6, u64::MAX);
        assert_eq!(due, vec![(0x10_0000, 0x2_0000)]);
        assert_eq!(q.len(), 1, "the one not yet due stays");
        // Partial pages at both ends are left.
        let mut q = VecDeque::from([(0, 0x1_0800, 0x3000)]);
        assert_eq!(take_due(&mut q, 0, u64::MAX), vec![(0x1_1000, 0x2000)]);
        // At most `most` bytes a call (a range is taken whole).
        let mut q = VecDeque::from([(0, 0x10_0000, 0x10_0000), (0, 0x40_0000, 0x10_0000)]);
        assert_eq!(take_due(&mut q, 0, 1).len(), 1);
        assert_eq!(q.len(), 1);
    }

    #[test]
    fn trim_switch_values() {
        assert_eq!(parse_trim(None), Trim::Off);
        assert_eq!(parse_trim(Some("0")), Trim::Off);
        assert_eq!(parse_trim(Some("1")), Trim::On);
        assert_eq!(parse_trim(Some(" pressure ")), Trim::Pressure);
        assert_eq!(parse_trim(Some("yes")), Trim::Off);
    }

    #[test]
    fn title_memory_leaves_ram_by_its_kind() {
        assert!(trim_rule(Some(TitleKind::GpuWriteCombined)));
        assert!(trim_rule(Some(TitleKind::Gpu)));
        assert!(trim_rule(Some(TitleKind::PageViews)));
        assert!(!trim_rule(Some(TitleKind::Cpu)));
        assert!(!trim_rule(None));
        assert_eq!(kind_slot(None), 4);
        assert_eq!(kind_slot(Some(TitleKind::GpuWriteCombined)), 2);
    }

    #[test]
    fn our_commit_is_said_by_part() {
        // The owner's ray-tracing run of 2026-11-27 17:58.
        let p = CommitParts {
            private: 30_706 * MIB,
            shared: 7_514 * MIB,
            title_up_front: 4_613 * MIB,
            title_other: 2_001 * MIB,
            console_backing: 0,
            sections: 7_106 * MIB,
            system_resources: 8_206 * MIB,
            copies: 5_819 * MIB,
            card_sides: 3_326 * MIB,
            ray_tracing: 1_928 * MIB,
            staging: 649 * MIB,
            card: 11_978 * MIB,
            heap: 2_994 * MIB,
        };
        let s = crate::commit::System { total: 70_710 * MIB, limit: 72_896 * MIB, peak: 71_000 * MIB };
        let text = commit_text(&p, Some(s), 1_479 * MIB);
        assert!(text.contains("2186 MB left"), "{text}");
        assert!(text.contains("ours 38220 MB"), "{text}");
        assert!(text.contains("others 32490 MB"), "{text}");
        // 30,706 - 4,613 - 2,001 - 8,206 - 11,978 - 2,994.
        assert!(text.contains("beyond that 914 MB"), "{text}");
    }

    #[test]
    fn the_card_is_taken_out_of_the_rest_and_regions_are_classed() {
        // The owner's run of 2026-11-27 17:28: the rest 13,056 MB, the card
        // 12,099 MB in use.
        assert_eq!(beyond_the_card(13_056 * MIB, 12_099 * MIB) / MIB, 957);
        assert_eq!(beyond_the_card(100, 200), 0);
        assert_eq!(wc_class(64 << 10), 0);
        assert_eq!(wc_class(256 << 10), 0);
        assert_eq!(wc_class((256 << 10) + 1), 1);
        assert_eq!(wc_class(4 << 20), 2);
        assert_eq!(wc_class(64 << 20), 4);
        assert_eq!(wc_class(1 << 30), 5);
    }

    #[test]
    fn the_rest_per_allocator() {
        assert_eq!(per_allocator(13 << 30, 0), 0);
        assert_eq!(per_allocator(13_165 * MIB, 2_918) / MIB, 4);
    }

    #[test]
    fn the_rest_never_goes_below_zero_and_peaks_step() {
        assert_eq!(rest(10, &[3, 4]), 3);
        assert_eq!(rest(10, &[30, 4]), 0);
        assert!(new_peak(0, 512 << 20, 512 << 20));
        assert!(!new_peak(20 << 30, (20 << 30) + (100 << 20), 512 << 20));
        assert!(new_peak(20 << 30, (21 << 30), 512 << 20));
    }
}
