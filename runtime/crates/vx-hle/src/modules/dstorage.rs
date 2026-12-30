//! The console's DirectStorage (`XCRDAPI.dll`): a factory that opens files
//! and creates request queues and status arrays the title polls. Its
//! interfaces have grown since 2020 (new interface ids, new slots); the
//! slots here are the ones the title calls, read from its call
//! sites. Slots nobody has needed yet log their offset.
//!
//! Submitted requests of every queue run on one pool of workers, as the
//! console's hardware runs them: in parallel, started in queue order,
//! queues served by weighted round robin over their priorities (about 10x
//! per level, counted in bytes), with at most the staging buffer's worth of
//! compressed source in flight. Each request reads its source (a file or
//! memory), inflates zlib data and/or unpacks BCPack data, and writes the
//! destination, an address (a request whose destination is physical pages
//! fails, [`execute`]). Completion is what stays
//! in order: a status entry is written once every request enqueued before
//! it on its queue has finished, with the first failure (in queue order)
//! since the previous status entry, or success.
//!
//! A BCPack request from a file is served from the decoded-result store
//! when it holds the same request's bytes, and its decoded bytes are kept
//! there when not ([`store`]); every other request is decoded.
//! Diagnostics builds count the requests and their time ([`stats`]).
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::{BTreeMap, VecDeque};
use std::ffi::{CStr, c_char, c_void};
use std::ops::{Deref, DerefMut};
use std::os::windows::io::FromRawHandle;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use vx_formats::bcpack::{self, Tables};
use vx_gpu::mips::Destination;
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{
    THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_NORMAL,
};

mod destinations;
mod inflate_cache;
mod io;
mod stats;
mod store;

use stats::{Phase, Served, Stamp};

use super::xasync::{E_INVALIDARG, E_NOTIMPL, E_PENDING};
use super::xgameruntime::{Guid, HRESULT, Methods, Object, S_OK, add_ref, missing, put};
use crate::{HleModule, hle_export};

/// The factory interface the title asks for.
const FACTORY: Guid = Guid::new(
    0x6295_9d11,
    0xd45f,
    0x4884,
    [0xa0, 0xa3, 0xf7, 0x86, 0x2e, 0xa2, 0x43, 0xae],
);
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_INVALID_DATA)`: a bad compressed stream.
const INVALID_DATA: HRESULT = 0x8007_000D_u32 as i32;

type Out = *mut *mut c_void;

static FACTORY_OBJECT: Object = Object::new("dstorage factory", &FACTORY_VTABLE);

pub extern "system" fn DStorageGetFactory(iid: *const Guid, out: Out) -> HRESULT {
    // SAFETY: the title passes a GUID (null tolerated).
    match unsafe { iid.as_ref() } {
        Some(&iid) if iid == FACTORY => {
            put(out, std::ptr::from_ref(&FACTORY_OBJECT).cast_mut().cast())
        }
        iid => {
            tracing::warn!(iid = ?iid.map(Guid::to_string), "DStorageGetFactory: unknown interface");
            E_NOINTERFACE
        }
    }
}

/// One of our objects with state: the runtime's object header (method
/// table first), a reference count, then `T`.
#[repr(C)]
struct Instance<T> {
    base: Object,
    refs: AtomicU32,
    state: T,
}

impl<T> Instance<T> {
    fn create(base: Object, state: T) -> *mut c_void {
        Box::into_raw(Box::new(Instance {
            base,
            refs: AtomicU32::new(1),
            state,
        }))
        .cast()
    }
}

extern "system" fn add_ref_instance<T>(this: *const Instance<T>) -> u32 {
    // SAFETY: an instance we created and the title still holds.
    unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

extern "system" fn release<T>(this: *mut Instance<T>) -> u32 {
    // SAFETY: as above.
    let left = unsafe { &*this }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference; created by `Instance::create`.
        drop(unsafe { Box::from_raw(this) });
    }
    left
}

fn iid_text(iid: *const Guid) -> String {
    // SAFETY: the title passes a GUID (null tolerated).
    unsafe { iid.as_ref() }.map_or_else(|| "null".into(), Guid::to_string)
}

/// `HRESULT_FROM_WIN32` of a host error.
fn from_win32(error: &std::io::Error) -> HRESULT {
    error
        .raw_os_error()
        .map_or(E_INVALIDARG, |e| (0x8007_0000 | (e as u32 & 0xffff)) as i32)
}

// The factory.

type Factory = *const Object;

/// Opens `path` for reading; the file object owns the handle.
extern "system" fn open_file(_: Factory, path: *const u16, iid: *const Guid, out: Out) -> HRESULT {
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_SHARE_READ: u32 = 1;
    const OPEN_EXISTING: u32 = 3;
    if path.is_null() {
        return E_INVALIDARG;
    }
    // Goes through `files`, so paths on our virtual drives work too.
    // Open with `FILE_FLAG_OVERLAPPED` (omitting `FILE_FLAG_RANDOM_ACCESS` by
    // default so Windows OS read-ahead works during area loads; concurrent
    // worker reads still never serialize on NT's `FileObject->Lock`).
    let handle = super::files::create_file_w_as_given(
        path,
        GENERIC_READ,
        FILE_SHARE_READ,
        std::ptr::null(),
        OPEN_EXISTING,
        io::archive_file_flags(),
        std::ptr::null_mut(),
    );
    // SAFETY: the title passes a NUL-terminated path.
    let name = unsafe {
        let len = (0..).take_while(|&i| *path.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(path, len))
    };
    if handle as isize == -1 {
        let error = std::io::Error::last_os_error();
        tracing::warn!(path = name, %error, "dstorage: opening a file failed");
        return from_win32(&error);
    }
    tracing::debug!(path = name, iid = iid_text(iid), "dstorage: file opened");
    // SAFETY: a handle we just opened and nobody else owns.
    let file = unsafe { std::fs::File::from_raw_handle(handle) };
    let id = store::FileId::of(&name, &file);
    static NEXT_FILE_GENERATION: AtomicU64 = AtomicU64::new(1);
    let generation = NEXT_FILE_GENERATION.fetch_add(1, Ordering::Relaxed);
    let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), File { file, id, generation });
    put(out, file)
}

/// `(capacity, name, iid, out)`.
extern "system" fn create_status_array(
    _: Factory,
    capacity: u32,
    name: *const c_char,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    tracing::debug!(
        capacity,
        name = text(name),
        iid = iid_text(iid),
        "dstorage: status array"
    );
    let entries = (0..capacity).map(|_| AtomicI32::new(S_OK)).collect();
    let array = Instance::create(
        Object::new("dstorage status array", &STATUS_VTABLE),
        StatusArray { entries },
    );
    put(out, array)
}

/// The queue's description: as in 2020 (source type, capacity, priority,
/// name), plus a field the title sets to 1.
#[repr(C)]
struct QueueDesc {
    source_type: u64,
    capacity: u16,
    priority: i8,
    name: *const c_char,
    unknown: u64,
}

extern "system" fn create_queue(
    _: Factory,
    desc: *const QueueDesc,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    // SAFETY: the title passes its description (null tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let name = text(desc.name);
    tracing::debug!(
        source = desc.source_type,
        capacity = desc.capacity,
        priority = desc.priority,
        name,
        unknown = desc.unknown,
        iid = iid_text(iid),
        "dstorage: queue"
    );
    let Some(scheduler) = scheduler() else {
        return E_OUTOFMEMORY;
    };
    let mut lanes = scheduler.lock();
    let id = lanes.next_id;
    lanes.next_id += 1;
    let lane = Lane::new(desc.priority, desc.capacity);
    let queue = Queue {
        id,
        unsubmitted: Arc::clone(&lane.unsubmitted),
    };
    lanes.lanes.insert(id, lane);
    drop(lanes);
    put(
        out,
        Instance::create(Object::new("dstorage queue", &QUEUE_VTABLE), queue),
    )
}

fn staging_override() -> Option<u64> {
    static BYTES: OnceLock<Option<u64>> = OnceLock::new();
    *BYTES.get_or_init(|| {
        std::env::var("VICTORYX_DSTORAGE_STAGING_MB")
            .or_else(|_| std::env::var("DARNER_DSTORAGE_STAGING_MB"))
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(|mb| mb.clamp(16, 512) << 20)
    })
}

/// Machine-adaptive staging floor (bytes) so area-load decode bursts are not
/// throttled to the console's 32 MiB limit on PCs with sufficient RAM.
fn staging_floor(ram_gib: Option<u64>) -> u64 {
    match ram_gib {
        Some(gb) if gb >= 20 => 128 << 20,
        Some(gb) if gb >= 14 => 64 << 20,
        Some(_) => STAGING,
        None => 64 << 20,
    }
}

/// The title asks for 32 MiB and stops if this fails.
extern "system" fn set_staging_buffer_size(_: Factory, size: u32) -> HRESULT {
    let floor = staging_floor(total_ram_gib());
    let effective = staging_override().unwrap_or_else(|| u64::from(size).max(floor));
    tracing::debug!(requested = size, effective, "dstorage: staging buffer size");
    if let Some(scheduler) = scheduler() {
        scheduler.lock().staging = effective;
    }
    S_OK
}

fn text(name: *const c_char) -> String {
    if name.is_null() {
        return String::new();
    }
    // SAFETY: a NUL-terminated name from the title.
    unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned()
}

static FACTORY_VTABLE: Methods<16> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    missing::<3> as *const (),            // 0x18 (2020: queue creation)
    open_file as *const (),               // 0x20
    create_status_array as *const (),     // 0x28
    missing::<6> as *const (),            // 0x30 (2020: CPU affinity)
    missing::<7> as *const (),            // 0x38 (2020: debug flags)
    set_staging_buffer_size as *const (), // 0x40
    missing::<9> as *const (),
    create_queue as *const (), // 0x50
    missing::<11> as *const (),
    missing::<12> as *const (),
    missing::<13> as *const (),
    missing::<14> as *const (),
    missing::<15> as *const (),
]);

// Files.

struct File {
    file: std::fs::File,
    /// What the decoded-result store knows it by (`None`: its size and
    /// time could not be read; nothing of it is stored).
    id: Option<store::FileId>,
    /// Monotonic per-open generation so closed/reopened files at the same
    /// address cannot alias in [`inflate_cache`].
    generation: u64,
}

static FILE_VTABLE: Methods<8> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<File> as *const (),
    release::<File> as *const (),
    missing::<3> as *const (),
    missing::<4> as *const (),
    missing::<5> as *const (),
    missing::<6> as *const (),
    missing::<7> as *const (),
]);

// Status arrays.

struct StatusArray {
    entries: Box<[AtomicI32]>,
}

type Array = *mut Instance<StatusArray>;

/// The result of the requests before entry `index`: pending, the first
/// failure, or success.
extern "system" fn status_result(this: Array, index: u32) -> HRESULT {
    // SAFETY: an array we created and the title still holds.
    let entries = &unsafe { &*this }.state.entries;
    entries
        .get(index as usize)
        .map_or(E_INVALIDARG, |e| e.load(Ordering::Acquire))
}

/// The title polls this (entry 0, a `Sleep(1)` loop) and never
/// reads the result itself.
extern "system" fn is_complete(this: Array, index: u32) -> bool {
    status_result(this, index) != E_PENDING
}

static STATUS_VTABLE: Methods<5> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<StatusArray> as *const (),
    release::<StatusArray> as *const (),
    is_complete as *const (),   // 0x18
    status_result as *const (), // 0x20
]);

// Queues.

/// A queue object: its lane in the scheduler.
struct Queue {
    id: u64,
    unsubmitted: Arc<Mutex<Batch>>,
}

/// Enqueue only takes this queue's lock. Submit, close and the pager take
/// lanes first, then this lock. Never wait for lanes while holding a batch.
struct Batch {
    commands: Vec<Command>,
    destinations: destinations::Destinations,
    // Upper bound on the batch size at last submit or capacity check.
    // Completions only make more room, so workers never need this lock.
    limit: usize,
    closed: bool,
}

// SAFETY: the same retained requests and status references as in Lane,
// transferred under the queue mutex and never accessed concurrently.
unsafe impl Send for Batch {}

impl Drop for Queue {
    fn drop(&mut self) {
        close_lane(self.id);
    }
}

type QueueRef = *const Instance<Queue>;

/// Every queue's requests, run by a pool of workers.
struct Scheduler {
    lanes: Mutex<Lanes>,
    /// Requests to start, or staging space freed.
    work: Condvar,
    /// A request finished (for full queues and `close`).
    finished: Condvar,
}

/// Priority weights per class (low, normal, high and real-time), as the
/// console's: about 10x per level, counted against request sizes.
const COST: [u64; 4] = [1000, 100, 10, 1];
/// The console's default staging buffer.
const STAGING: u64 = 32 << 20;
/// Maximum smaller requests that may bypass a blocked minimum-virtual-time
/// winner before `Lanes::start` pauses bypasses so in-flight staging drains.
const MAX_HOL_BYPASS: usize = 4;

#[derive(Clone, Copy)]
struct BlockedWinner {
    lane: u64,
    seq: u64,
    bypasses: usize,
}

struct Lanes {
    lanes: rustc_hash::FxHashMap<u64, Lane>,
    destinations: destinations::Destinations,
    next_id: u64,
    /// Submission order over all queues.
    next_seq: u64,
    /// Bytes of staging held by running requests, and the limit.
    staged: u64,
    staging: u64,
    /// A start waited for staging space since the last finish.
    starved: bool,
    /// Threads currently waiting on `Scheduler::finished` (`queue` full or `close_lane`).
    finished_waiters: usize,
    /// Workers waiting on `Scheduler::work`, counted under this lock on
    /// either side of the wait, so a submit knows how many it can wake
    /// ([`Wake::after_submit`]).
    sleepers: usize,
    /// Blocked minimum-virtual-time winner and its bypass count for HoL fairness.
    blocked: Option<BlockedWinner>,
    /// Weighted round robin: each class's virtual time (bytes × cost), and
    /// the time of the last start; within a class, the lane clock of the
    /// last start.
    clock: [u64; 4],
    now: u64,
    lane_now: [u64; 4],
}

/// A queue's requests in the scheduler.
struct Lane {
    class: usize,
    capacity: usize,
    /// Bytes started, for round robin among the lanes of a class.
    clock: u64,
    /// Enqueued, not yet submitted.
    unsubmitted: Arc<Mutex<Batch>>,
    /// Submitted, by sequence number: reads not started (with when they
    /// were submitted, and their destination: [`Command::Read`]), status
    /// entries not written, reads running, and failures not yet reported.
    reads: VecDeque<(u64, QueuedRequest, Submission, Option<Destination>)>,
    statuses: VecDeque<(u64, Status)>,
    /// Reads running, each with its destination range if it names an
    /// address ([`Request::address_destination`]).
    running: BTreeMap<u64, Option<(usize, usize)>>,
    failures: BTreeMap<u64, HRESULT>,
}

// SAFETY: requests point into title memory and our own objects; file sources
// and status arrays count their references atomically, and title buffers stay
// valid until the title has seen them complete.
unsafe impl Send for Lane {}

/// The diagnostics stamp is empty in ordinary builds. Keep a real clock
/// for queue age in both builds, sampled once per batch.
#[derive(Clone, Copy)]
struct Submission {
    stamp: Stamp,
    at: Instant,
}

/// A read a worker runs.
struct Job {
    lane: u64,
    seq: u64,
    request: QueuedRequest,
    /// Its destination ([`Command::Read`]), taken when it has run.
    into: Option<Destination>,
    staging: u64,
    queued: Stamp,
    boost: bool,
}

// SAFETY: as for `Lane`.
unsafe impl Send for Job {}

#[cfg(windows)]
fn total_ram_gib() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut mem = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `dwLength` is initialized to the struct size and Windows fills the buffer.
    (unsafe { GlobalMemoryStatusEx(&mut mem) } != 0).then_some(mem.ullTotalPhys >> 30)
}

#[cfg(not(windows))]
fn total_ram_gib() -> Option<u64> {
    None
}

/// Physical-RAM worker tiers matching `vx_gpu::pipeline::make::memory_cap`.
///
/// Unset `VICTORYX_DSTORAGE_WORKERS` shares system RAM with concurrent host
/// D3D12 pipeline compilation (~400–600 MiB working set per compile worker,
/// capped by the same tiers) and DirectStorage staging (`STAGING` = 32 MiB
/// default, plus per-worker decode allocations and thread stacks). Bounding
/// default decompression workers to `memory_cap(ram_gib)` (4 at <=16 GiB,
/// 6 at <=24 GiB, 12 at <=32 GiB, 16 at <=64 GiB, 24 above, 8 if unknown;
/// `GlobalMemoryStatusEx` rounds `ullTotalPhys >> 30` down, so 16/24/32/64 GiB
/// hosts typically report 15/23/31/63 GiB) prevents thread/allocator pressure
/// on high-core-count, 16–32 GiB PCs while workers run at
/// `THREAD_PRIORITY_BELOW_NORMAL`. Explicit `VICTORYX_DSTORAGE_WORKERS` /
/// `DARNER_DSTORAGE_WORKERS` stays uncapped by RAM (`clamp(1, 64)`).
fn memory_cap(ram_gib: Option<u64>) -> usize {
    match ram_gib {
        Some(gb) if gb <= 16 => 4,
        Some(gb) if gb <= 24 => 6,
        Some(_) => 8,
        None => 8,
    }
}

fn dstorage_workers_for(ram_gib: Option<u64>, parallelism: usize) -> usize {
    // 8 workers on 12+ logical threads (matching jaxe and in-world benchmarks
    // where 12/16/24 workers increased contention), scaled down on smaller CPUs
    // and capped by installed RAM (`memory_cap`).
    let cpu_cap = if parallelism >= 12 {
        8
    } else if parallelism >= 8 {
        (parallelism / 2).max(4)
    } else {
        parallelism.max(1)
    };
    cpu_cap.min(memory_cap(ram_gib))
}

/// The scheduler, with its workers started on first use; `None` if not
/// even one worker could start.
fn scheduler() -> Option<&'static Scheduler> {
    static SCHEDULER: OnceLock<Option<Scheduler>> = OnceLock::new();
    static STARTED: std::sync::Once = std::sync::Once::new();
    let scheduler = SCHEDULER
        .get_or_init(|| {
            Some(Scheduler {
                lanes: Mutex::new(Lanes {
                    lanes: Default::default(),
                    destinations: Default::default(),
                    next_id: 0,
                    next_seq: 0,
                    staged: 0,
                    staging: staging_override().unwrap_or_else(|| staging_floor(total_ram_gib())),
                    starved: false,
                    finished_waiters: 0,
                    sleepers: 0,
                    blocked: None,
                    clock: [0; 4],
                    now: 0,
                    lane_now: [0; 4],
                }),
                work: Condvar::new(),
                finished: Condvar::new(),
            })
        })
        .as_ref()?;
    STARTED.call_once(|| {
        let parallelism = std::thread::available_parallelism().map_or(4, |n| n.get());
        let default_workers = dstorage_workers_for(total_ram_gib(), parallelism);
        let workers = std::env::var("VICTORYX_DSTORAGE_WORKERS")
            .or_else(|_| std::env::var("DARNER_DSTORAGE_WORKERS"))
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .map(|n| n.clamp(1, 64))
            .unwrap_or(default_workers);
        let mut started = 0usize;
        for i in 0..workers {
            let leading = started < 2;
            if std::thread::Builder::new()
                .name(format!("dstorage {i}"))
                .spawn(move || work(scheduler, leading))
                .is_ok()
            {
                started += 1;
            }
        }
        tracing::debug!(workers = started, "dstorage: workers");
        #[cfg(feature = "diagnostics")]
        vx_gpu::on_report(stats::report);
    });
    Some(scheduler)
}

impl Scheduler {
    fn lock(&self) -> MutexGuard<'_, Lanes> {
        self.lanes.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A worker with nothing to start waits for work, counted as a
    /// sleeper while it does.
    fn sleep<'a>(&self, mut lanes: MutexGuard<'a, Lanes>) -> MutexGuard<'a, Lanes> {
        lanes.sleepers += 1;
        let mut lanes = self.work.wait(lanes).unwrap_or_else(|e| e.into_inner());
        lanes.sleepers -= 1;
        lanes
    }

    /// Wakes workers for a submit, as [`Wake::after_submit`] decided.
    fn wake(&self, wake: Wake) {
        match wake {
            Wake::None => {}
            Wake::All => self.work.notify_all(),
            Wake::Count(n) => (0..n).for_each(|_| self.work.notify_one()),
        }
    }
}

/// Which file workers a submit wakes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wake {
    None,
    All,
    Count(usize),
}

impl Wake {
    /// After a submit that moved `reads` reads to the workers, with
    /// `sleepers` of them waiting: all of them, as always, unless
    /// `VICTORYX_DSTORAGE_TARGETED_WAKE` is on ([`targeted_wake`]); then
    /// only as many as there are new reads, so a submit of one read does
    /// not wake every worker to find nothing and sleep again (a burst of
    /// thread switches at an area change). Waking fewer never strands a
    /// read: each read gets its own wake while any worker sleeps, a worker
    /// that is awake checks for reads under the lock before it sleeps, and
    /// the reads staging holds back are woken for when staging frees
    /// (`starved`), as before. `sleepers` still counts a worker woken but
    /// not yet running; a wake meant for it finds no one only when every
    /// worker is awake already.
    ///
    /// Ported from MrEikka/jaxe 22318a8 (GPL-3.0-or-later), from its
    /// `Scheduler::publish` (jaxe 0d0dc76).
    fn after_submit(reads: usize, sleepers: usize, targeted: bool) -> Wake {
        if !targeted {
            return Wake::All;
        }
        match reads.min(sleepers) {
            0 => Wake::None,
            wake if wake == sleepers => Wake::All,
            wake => Wake::Count(wake),
        }
    }
}

/// `VICTORYX_DSTORAGE_TARGETED_WAKE` (default on; `=0` wakes every worker):
/// a submit wakes only as many file workers as it brought reads
/// ([`Wake::after_submit`]). Read once.
fn targeted_wake() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = vx_core::switch::on_unless_off("VICTORYX_DSTORAGE_TARGETED_WAKE");
        if on {
            tracing::info!("VICTORYX_DSTORAGE_TARGETED_WAKE: a submit wakes as many file workers as it has reads");
        }
        on
    })
}

/// Keeps BCPack requests' decoded bytes in `dir` (a folder of the cache)
/// across runs ([`store`]).
pub fn use_cache(dir: std::path::PathBuf) {
    store::open(dir);
}

/// Requests waiting for a worker and running, over every queue.
#[cfg(feature = "diagnostics")]
fn depth_now() -> (usize, usize) {
    let Some(scheduler) = scheduler() else {
        return (0, 0);
    };
    let lanes = scheduler.lock();
    lanes
        .lanes
        .values()
        .fold((0, 0), |(w, r), l| (w + l.reads.len(), r + l.running.len()))
}

/// Cap on per-worker reusable file-read and intermediate zlib scratch buffers
/// (matching `store.rs` and `larpcity/larp` `#6756`, GPL-3.0-or-later).
const SCRATCH_RETAIN_MAX: usize = 8 << 20;

#[derive(Clone, Copy)]
enum ScratchSlot {
    Read,
    Packed,
}

/// The capacity a scratch buffer of `held` bytes grows to for a request of
/// `size` bytes: doubled like `Vec`'s own growth, but never past
/// [`SCRATCH_RETAIN_MAX`], or the grown buffer would be dropped after one use.
/// `None` when the request itself is over the cap: such a buffer is not kept,
/// so it is allocated beside the held one instead of using it up.
fn grown_scratch(held: usize, size: usize) -> Option<usize> {
    (size <= SCRATCH_RETAIN_MAX).then(|| held.saturating_mul(2).min(SCRATCH_RETAIN_MAX).max(size))
}

/// Takes a buffer of at least `size` initialized bytes, out of `held` where it
/// fits. A new one is allocated zeroed rather than resized: the held bytes are
/// a finished request's, not worth copying.
fn take_scratch(held: &mut Vec<u8>, size: usize) -> Vec<u8> {
    if held.len() >= size {
        return std::mem::take(held);
    }
    match grown_scratch(held.capacity(), size) {
        Some(capacity) => {
            *held = Vec::new();
            vec![0; capacity]
        }
        None => vec![0; size],
    }
}

thread_local! {
    static READ_SCRATCH: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    static PACKED_SCRATCH: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Reusable per-worker scratch buffer that retains its backing allocation up to
/// [`SCRATCH_RETAIN_MAX`] bytes, avoiding per-request heap allocation and
/// zero-fill on steady-state file reads and two-stage zlib+BCPack unpacks.
struct ScratchBuf {
    slot: ScratchSlot,
    buf: Vec<u8>,
    len: usize,
}

impl ScratchBuf {
    fn take(size: usize) -> Self {
        let buf = READ_SCRATCH.with(|cell| take_scratch(&mut cell.borrow_mut(), size));
        Self { slot: ScratchSlot::Read, buf, len: size }
    }

    /// An empty buffer with room for `size` bytes, left uninitialized.
    fn take_packed(size: usize) -> Self {
        let buf = PACKED_SCRATCH.with(|cell| {
            let mut held = cell.borrow_mut();
            if held.capacity() >= size {
                let mut buf = std::mem::take(&mut *held);
                buf.clear();
                return buf;
            }
            match grown_scratch(held.capacity(), size) {
                Some(capacity) => {
                    *held = Vec::new();
                    Vec::with_capacity(capacity)
                }
                None => Vec::with_capacity(size),
            }
        });
        Self { slot: ScratchSlot::Packed, buf, len: 0 }
    }
}

impl Deref for ScratchBuf {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

impl DerefMut for ScratchBuf {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.buf[..self.len]
    }
}

impl Drop for ScratchBuf {
    fn drop(&mut self) {
        let buf = std::mem::take(&mut self.buf);
        if buf.capacity() <= SCRATCH_RETAIN_MAX {
            let target = match self.slot {
                ScratchSlot::Read => &READ_SCRATCH,
                ScratchSlot::Packed => &PACKED_SCRATCH,
            };
            let _ = target.try_with(|cell| {
                let mut slot = cell.borrow_mut();
                if buf.capacity() > slot.capacity() {
                    *slot = buf;
                }
            });
        }
    }
}

enum SourceBytes {
    Borrowed(&'static [u8]),
    Registered(io::RegisteredSlice),
    Scratch(ScratchBuf),
}

impl Deref for SourceBytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            SourceBytes::Borrowed(b) => b,
            SourceBytes::Registered(r) => r,
            SourceBytes::Scratch(s) => s,
        }
    }
}

/// Whether DirectStorage workers boost to `THREAD_PRIORITY_NORMAL` across all
/// cores while queued reads back up (`VICTORYX_DSTORAGE_BOOST=0` disables).
fn burst_boost_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("VICTORYX_DSTORAGE_BOOST")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

/// Queue depth threshold and wait age that trigger worker priority/core boost
/// during fast-driving bursts (adapted from `skuza-oss/vodka` `24c529a`,
/// GPL-3.0-or-later).
const BURST_BOOST_PENDING: usize = 8;
const BURST_BOOST_AGE: Duration = Duration::from_millis(4);

/// Limit matching the frame threads (`THREAD_PRIORITY_ABOVE_NORMAL`) to two
/// leading workers so fast-driving streaming bursts are never starved while
/// leaving the remaining workers at `THREAD_PRIORITY_NORMAL` under burst load.
#[cfg(any(windows, test))]
fn active_priority(base: i32, adaptive: bool, leading: bool, boost: bool) -> i32 {
    if adaptive && boost {
        base.max(if leading {
            THREAD_PRIORITY_ABOVE_NORMAL
        } else {
            THREAD_PRIORITY_NORMAL
        })
    } else {
        base
    }
}

#[cfg(windows)]
fn set_worker_priority(priority: i32) -> bool {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
    // SAFETY: pseudo-handle is valid for the current thread.
    unsafe { SetThreadPriority(GetCurrentThread(), priority) != 0 }
}

#[cfg(not(windows))]
fn set_worker_priority(_priority: i32) -> bool {
    true
}

fn apply_worker_placement(boosted: bool) {
    if boosted {
        crate::modules::placement::clear_background_thread();
    } else {
        crate::modules::placement::background_thread();
    }
}

/// A worker: runs the next read of the most deserving queue.
/// Priority and thread-placement updates always happen outside `scheduler.lanes`
/// so OS syscalls never contend with enqueue/submit/completion locks.
fn work(scheduler: &'static Scheduler, leading: bool) {
    #[cfg(windows)]
    let base = THREAD_PRIORITY_BELOW_NORMAL;
    #[cfg(not(windows))]
    let base = -1;
    let adaptive = burst_boost_enabled();
    let mut current = base;
    let _ = set_worker_priority(base);
    apply_worker_placement(false);
    let mut lanes = scheduler.lock();
    loop {
        let mut job = match lanes.start() {
            Some(job) => job,
            None => {
                if current != base {
                    // Don't hold `lanes` across a priority/placement change.
                    // Recheck `start()` before sleeping so `submit()` cannot lose a wake.
                    drop(lanes);
                    let restored = set_worker_priority(base);
                    apply_worker_placement(false);
                    lanes = scheduler.lock();
                    if restored {
                        current = base;
                        continue;
                    }
                    if let Some(next) = lanes.start() {
                        next
                    } else {
                        lanes = scheduler.sleep(lanes);
                        continue;
                    }
                } else {
                    lanes = scheduler.sleep(lanes);
                    continue;
                }
            }
        };
        drop(lanes);
        let priority = active_priority(base, adaptive, leading, job.boost);
        if priority != current && set_worker_priority(priority) {
            current = priority;
            apply_worker_placement(current != base);
        }
        stats::started(job.queued);
        let result = execute(&job.request, job.into.as_ref());
        // Release source staging budget before synchronous mip landing so another
        // queued read can enter staging without waiting on GPU upload scheduling.
        if matches!(job.into, Some(Destination::Buffer(_))) && job.staging > 0 {
            let mut lanes = scheduler.lock();
            lanes.release_staging(&mut job);
            if std::mem::take(&mut lanes.starved) {
                scheduler.work.notify_all();
            }
        }
        // A read into a mip handle's transient buffer: its bytes are in
        // (or failed), and the buffer it completes is detiled and its copy
        // queued here, before the status entry after it is written
        // (`Lanes::finish`): a view the title writes after the status never
        // names a level whose copy is not queued. Its hold on the buffer's
        // memory goes with it.
        if let Some(into) = job.into.take() {
            vx_gpu::mips::landed(into, result.is_ok());
        }
        stats::finished(&job.request, *result.as_ref().unwrap_or(&Served::Failed));
        // Release the file handle before taking the scheduler lock and before
        // `Lanes::finish` publishes status completion.
        job.request.release_file();
        lanes = scheduler.lock();
        lanes.finish(&job, result.map(drop));
        if std::mem::take(&mut lanes.starved) {
            scheduler.work.notify_all();
        }
        if lanes.finished_waiters > 0 {
            scheduler.finished.notify_all();
        }
    }
}

impl Lanes {
    /// Starts the next read of the class with the least virtual time, from
    /// its lane that has started the fewest bytes, if the staging buffer
    /// has room for it (or nothing else holds any). If the winning lane's
    /// front request exceeds remaining staging, allows up to `MAX_HOL_BYPASS`
    /// smaller front requests from other lanes to bypass, then pauses bypasses
    /// until in-flight staging drains enough for the blocked winner (or
    /// `staged == 0` for oversized requests).
    fn start(&mut self) -> Option<Job> {
        if let Some(blocked) = self.blocked {
            let still_front = self
                .lanes
                .get(&blocked.lane)
                .and_then(|l| l.reads.front())
                .is_some_and(|(seq, ..)| *seq == blocked.seq);
            if !still_front {
                self.blocked = None;
            }
        }

        let clock = self.clock;
        let staged = self.staged;
        let staging = self.staging;
        let key = |l: &Lane, seq: u64| (clock[l.class], l.class, l.clock, seq);
        let fits = |bytes: u64| staged == 0 || staged.saturating_add(bytes) <= staging;

        let mut waiting = 0usize;
        let (_, winner_id, winner_seq, winner_staging) = self
            .lanes
            .iter()
            .filter_map(|(&id, l)| {
                let (seq, req, _, _) = l.reads.front()?;
                waiting += l.reads.len();
                Some((key(l, *seq), id, *seq, staging_bytes(req)))
            })
            .min_by_key(|&(k, _, _, _)| k)?;

        let id = if fits(winner_staging) {
            if self.blocked.is_some_and(|b| b.seq == winner_seq) {
                self.blocked = None;
            }
            winner_id
        } else {
            // Preserve accumulated bypasses if another blocked leader takes
            // over while `staged > 0` so alternating leaders cannot starve.
            let bypasses = self.blocked.map_or(0, |b| b.bypasses);
            if self.blocked.is_none_or(|b| b.seq != winner_seq) {
                self.blocked = Some(BlockedWinner {
                    lane: winner_id,
                    seq: winner_seq,
                    bypasses,
                });
            }
            if bypasses >= MAX_HOL_BYPASS {
                self.starved = true;
                stats::refused();
                return None;
            }
            let Some(bypass_id) = self
                .lanes
                .iter()
                .filter_map(|(&id, l)| {
                    let (seq, req, _, _) = l.reads.front()?;
                    fits(staging_bytes(req)).then_some((key(l, *seq), id))
                })
                .min_by_key(|&(k, _)| k)
                .map(|(_, id)| id)
            else {
                self.starved = true;
                stats::refused();
                return None;
            };
            if let Some(blocked) = &mut self.blocked {
                blocked.bypasses += 1;
            }
            bypass_id
        };
        let lane = self.lanes.get_mut(&id)?;
        let class = lane.class;
        let (seq, request, submitted, into) = lane.reads.pop_front()?;
        let staging = staging_bytes(&request);
        lane.running.insert(seq, request.address_destination());
        self.staged += staging;
        let size = u64::from(request.destination_size.max(request.source_size)).max(1);
        self.now = self.clock[class];
        self.clock[class] += size * COST[class];
        self.lane_now[class] = lane.clock;
        lane.clock += size;
        Some(Job {
            lane: id,
            seq,
            request,
            into,
            staging,
            queued: submitted.stamp,
            boost: waiting >= BURST_BOOST_PENDING || submitted.at.elapsed() >= BURST_BOOST_AGE,
        })
    }

    fn release_staging(&mut self, job: &mut Job) {
        self.staged -= std::mem::take(&mut job.staging);
    }

    fn finish(&mut self, job: &Job, result: Result<(), HRESULT>) {
        self.staged -= job.staging;
        if let Some(lane) = self.lanes.get_mut(&job.lane) {
            if let Some(dest) = lane.running.remove(&job.seq) { self.destinations.remove(dest); }
            if let Err(hr) = result {
                lane.failures.insert(job.seq, hr);
            }
            lane.flush();
        }
    }

    /// Moves a queue's enqueued commands to the workers (on the title's
    /// Submit, or because the queue fills); the number of reads moved.
    fn submit(&mut self, id: u64) -> usize {
        let Some(class) = self.lanes.get(&id).map(|l| l.class) else {
            return 0;
        };
        // A class that had nothing waiting starts from now, not from the
        // credit it left behind.
        if !self
            .lanes
            .values()
            .any(|l| l.class == class && !l.reads.is_empty())
        {
            self.clock[class] = self.clock[class].max(self.now);
        }
        let Some(lane) = self.lanes.get_mut(&id) else {
            return 0;
        };
        if lane.reads.is_empty() {
            lane.clock = lane.clock.max(self.lane_now[class]);
        }
        let mut reads = 0;
        let submitted = Submission {
            stamp: Stamp::now(),
            at: Instant::now(),
        };
        let mut batch = lane.unsubmitted.lock().unwrap_or_else(|e| e.into_inner());
        tracing::trace!(commands = batch.commands.len(), "dstorage: submit");
        for command in batch.commands.drain(..) {
            let seq = self.next_seq;
            self.next_seq += 1;
            match command {
                Command::Read(request, into) => {
                    self.destinations.add(request.address_destination());
                    lane.reads.push_back((seq, request, submitted, into));
                    reads += 1;
                }
                Command::Status(mut status) => {
                    status.submitted = submitted.stamp;
                    lane.statuses.push_back((seq, status));
                }
            }
        }
        batch.destinations = Default::default();
        batch.limit = lane.room();
        drop(batch);
        lane.flush();
        stats::depth(self.lanes.values().map(|l| l.reads.len()).sum());
        reads
    }
}

impl Lane {
    fn new(priority: i8, capacity: u16) -> Lane {
        let capacity = usize::from(capacity.max(2)) - 1;
        Lane {
            // 4 priority classes: -1=Low(0), 0=Normal(1), 1=High(2), 2=Realtime(3) (larpcity #4014).
            class: priority.clamp(-1, 2).wrapping_add(1) as usize,
            capacity,
            clock: 0,
            unsubmitted: Arc::new(Mutex::new(Batch {
                commands: Vec::new(),
                destinations: Default::default(),
                limit: capacity,
                closed: false,
            })),
            reads: VecDeque::new(),
            statuses: VecDeque::new(),
            running: BTreeMap::new(),
            failures: BTreeMap::new(),
        }
    }

    /// Space for unsubmitted commands, keeping one console slot free.
    fn room(&self) -> usize {
        self.capacity
            .saturating_sub(self.reads.len() + self.statuses.len() + self.running.len())
    }

    /// Writes the status entries whose earlier reads have all finished.
    fn flush(&mut self) {
        while let Some(&(seq, _)) = self.statuses.front() {
            let waiting = self.reads.front().map(|r| r.0);
            if waiting.into_iter().chain(self.running.first_key_value().map(|r| *r.0)).any(|s| s < seq) {
                return;
            }
            let Some((_, status)) = self.statuses.pop_front() else {
                return;
            };
            let later = self.failures.split_off(&seq);
            let first = std::mem::replace(&mut self.failures, later)
                .into_values()
                .next();
            status
                .entry()
                .store(first.unwrap_or(S_OK), Ordering::Release);
            stats::status_written(status.submitted);
        }
    }
}

/// Staging bytes a request holds while it runs: what it buffers between
/// the file and the destination. Plain file reads have a bounce buffer too;
/// zlib before BCPack also holds the inflated source alongside the input.
fn charge_plain_reads() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("VICTORYX_DSTORAGE_CHARGE_PLAIN")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"))
    })
}

fn staging_bytes_with(request: &Request, charge_plain: bool) -> u64 {
    let compressed = request.options & (ZLIB | BCPACK) != 0;
    let file = request.options & MEMORY_SOURCE == 0;
    if !compressed {
        // Ordinary plain file reads reuse the worker's bounded TLS scratch.
        // Oversized (> SCRATCH_RETAIN_MAX) bounce buffers still need staging admission control.
        if !file || (!charge_plain && request.source_size as usize <= SCRATCH_RETAIN_MAX) {
            return 0;
        }
        return u64::from(request.source_size);
    }
    let two_stages = request.options & ZLIB != 0 && request.options & BCPACK != 0;
    u64::from(file) * u64::from(request.source_size)
        + u64::from(two_stages) * u64::from(request.intermediate_size)
}

fn staging_bytes(request: &Request) -> u64 {
    staging_bytes_with(request, charge_plain_reads())
}

/// Notifies `vx_gpu::mips` that an unrun read's transient mip buffer failed
/// so its buffer and open mip-change counter are released. Must be called
/// without holding the scheduler lock.
fn drop_unrun(command: Command) {
    if let Command::Read(_, Some(into)) = command {
        vx_gpu::mips::landed(into, false);
    }
}

/// Ends a queue: what was not started is dropped, and this waits for the
/// reads already running (they write title memory).
fn close_lane(id: u64) {
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut dropped = Vec::new();
    // Requests never started: their file references are released once the lock is dropped.
    let mut dropped_requests = Vec::new();
    let mut lanes = scheduler.lock();
    let Lanes { lanes: queues, destinations, .. } = &mut *lanes;
    let Some(lane) = queues.get_mut(&id) else {
        return;
    };
    let pending = {
        let mut batch = lane.unsubmitted.lock().unwrap_or_else(|e| e.into_inner());
        batch.closed = true;
        batch.destinations = Default::default();
        std::mem::take(&mut batch.commands)
    };
    for command in pending {
        if let Command::Read(r, into) = command {
            dropped_requests.push(r);
            if let Some(into) = into {
                dropped.push(into);
            }
        }
    }
    for (_, r, _, into) in lane.reads.drain(..) {
        destinations.remove(r.address_destination());
        dropped_requests.push(r);
        if let Some(into) = into {
            dropped.push(into);
        }
    }
    lane.statuses.clear(); // releases their arrays
    while lanes.lanes.get(&id).is_some_and(|l| !l.running.is_empty()) {
        lanes.finished_waiters += 1;
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
        lanes.finished_waiters -= 1;
    }
    lanes.lanes.remove(&id);
    if lanes.finished_waiters > 0 {
        scheduler.finished.notify_all();
    }
    drop(lanes);
    drop(dropped_requests);
    for into in dropped {
        vx_gpu::mips::landed(into, false);
    }
}

/// A read request as the title builds it, 0x48 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
struct Request {
    options: u64,
    /// An address, or with `PAGE_DESTINATION` an array of 64 KiB page
    /// numbers (such a request fails, [`execute`]).
    destination: *mut c_void,
    /// With `PAGE_DESTINATION`, the low 16 bits are where in the first page
    /// the destination starts.
    _page_offset: u64,
    destination_size: u32,
    /// Our file object, or with `MEMORY_SOURCE` an address.
    source: *const c_void,
    offset: u64,
    source_size: u32,
    /// Compressed size between two decompression stages; unused here.
    intermediate_size: u32,
    /// Matched by cancellation; the title leaves it 0.
    tag: u64,
    name: *const c_char,
}

impl Request {
    /// The range of title memory the read writes, if it names it by address
    /// (not with `PAGE_DESTINATION`).
    fn address_destination(&self) -> Option<(usize, usize)> {
        (self.options & PAGE_DESTINATION == 0).then_some((self.destination as usize, self.destination_size as usize))
    }

    /// Our file object for a file-backed request (`None` for memory sources,
    /// unsupported options that never dereference `source`, or null).
    fn file_source(&self) -> Option<*mut Instance<File>> {
        (self.options & !(ZLIB | BCPACK) == 0 && !self.source.is_null())
            .then(|| self.source.cast_mut().cast())
    }
}

/// A queued read request, holding a reference on its file source (if any) so
/// releasing an `IDStorageFile` after enqueueing cannot free it while the
/// request is still queued or running. Ported from MrEikka/jaxe (`735b23a2`,
/// GPL-3.0-or-later).
struct QueuedRequest {
    request: Request,
}

impl QueuedRequest {
    fn new(request: Request) -> Self {
        if let Some(file) = request.file_source() {
            add_ref_instance(file);
        }
        Self { request }
    }

    /// Releases the held file reference early (outside the scheduler lock and
    /// before status completion is published).
    fn release_file(&mut self) {
        if let Some(file) = self.request.file_source() {
            self.request.source = std::ptr::null();
            release(file);
        }
    }
}

impl Drop for QueuedRequest {
    fn drop(&mut self) {
        self.release_file();
    }
}

impl Deref for QueuedRequest {
    type Target = Request;

    fn deref(&self) -> &Request {
        &self.request
    }
}

/// Whether a read the layer serves, enqueued and not finished or dropped,
/// writes title memory in `[at, at + len)` by address: the streaming
/// allocator's question before it hands a released block out again
/// (`vx_gpu::pager` `install`).
pub fn destination_in_flight(at: usize, len: usize) -> bool {
    let Some(scheduler) = scheduler() else {
        return false;
    };
    in_flight(&scheduler.lock(), at, len)
}

fn in_flight(lanes: &Lanes, at: usize, len: usize) -> bool {
    lanes.destinations.meets(at, len)
        || lanes.lanes.values().any(|l| {
            l.unsubmitted
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .destinations
                .meets(at, len)
        })
}

// Request options.
/// Inflate zlib (RFC 1950) data.
const ZLIB: u64 = 1;
/// Bits 1-4: decode BCPack data of this BC format number (0: none).
const BCPACK: u64 = 0xf << 1;
/// The destination is physical pages: the title's streaming pager's pool
/// named its pages so, and it does not run (`vx_gpu::pager`), so every
/// read names its destination by address. A request with it fails, said
/// once ([`execute`]).
const PAGE_DESTINATION: u64 = 1 << 21;
const MEMORY_SOURCE: u64 = 1 << 22;
// Bits 5-20 select a further transform, bit 23 a source in physical pages;
// The title's packages need neither, so requests with them fail.

enum Command {
    /// A read, with where its address destination lies, asked at its
    /// enqueue (`vx_gpu::mips::destination`; none for page
    /// destinations): from then on the request names that memory, and one
    /// in a mip handle's transient buffer holds the buffer's memory until
    /// the request has run (`vx_gpu::mips::landed`) or is dropped
    /// unrun (a queue closed).
    Read(QueuedRequest, Option<Destination>),
    Status(Status),
}


/// A status entry to write, holding a reference on its array.
struct Status {
    array: Array,
    index: u32,
    /// When the title submitted it.
    submitted: Stamp,
}

impl Drop for Status {
    fn drop(&mut self) {
        release(self.array);
    }
}

impl Status {
    fn entry(&self) -> &AtomicI32 {
        // SAFETY: we hold a reference; the index was checked when enqueued.
        &unsafe { &*self.array }.state.entries[self.index as usize]
    }
}

extern "system" fn enqueue_request(this: QueueRef, request: *const Request) {
    // SAFETY: the title passes its request (null tolerated).
    let Some(&request) = (unsafe { request.as_ref() }) else {
        return;
    };
    let into = request
        .address_destination()
        .map(|(at, len)| vx_gpu::mips::destination(at, len));
    queue(this, Command::Read(QueuedRequest::new(request), into));
}

extern "system" fn enqueue_status(this: QueueRef, array: Array, index: u32) {
    // SAFETY: the title passes an array we created (null tolerated).
    let Some(entries) = (unsafe { array.as_ref() }).map(|a| &a.state.entries) else {
        return;
    };
    let Some(entry) = entries.get(index as usize) else {
        tracing::warn!(index, "dstorage: status entry out of range");
        return;
    };
    entry.store(E_PENDING, Ordering::Release);
    add_ref_instance(array);
    queue(
        this,
        Command::Status(Status {
            array,
            index,
            submitted: Stamp::now(),
        }),
    );
}

/// Adds a command to the queue; blocks while the queue is full. A queue's
/// requests start at the title's Submit and not before.
///
/// The title fills a batch of up to 4,095 requests into a queue of 4,159
/// (`g_xmem_stream_batch_request_limit` 4095, set by sub_1428CB7D0; the
/// queue line in the log says its capacity) and only at its own Submit
/// (`xmem_pager_submit_vfn` 0x1400E88F0) makes their destinations: first
/// `xmem_pager_flush` 0x140F2C470 maps the batch's pages in its CPU window
/// (`XMemMapPhysicalPagesScatter`) and its GPU window (the page-mapping
/// copies) and writes each mapped page's physical frame into
/// `g_xmem_pager_page_frames` (`xmem_pager_set_page_frame` 0x1455AA6A0,
/// called only there), the array a page-destination request names; then
/// it enqueues the status entry and submits. A request started before
/// that reads the page array of the last mapping of those pages (no code
/// clears an entry when a page is unmapped: `xmem_pager_take_page_frame`
/// 0x14221BA60 leaves it) or zeros (`filled`), and an address destination
/// in the CPU window is written before its pages are mapped there: the
/// bytes go to the pages of the range's previous owner, and the pages the
/// title's resource gets keep what they held. The title sees the request
/// complete all the same and places the resource.
///
/// A queue submits on its own only when it is full and the title could
/// otherwise wait for room forever (never with the title's batches, which
/// fit).
fn queue(this: QueueRef, command: Command) {
    // SAFETY: a queue we created and the title still holds.
    let queue = &unsafe { &*this }.state;
    let Some(scheduler) = scheduler() else {
        drop_unrun(command);
        return;
    };
    scheduler.enqueue(queue.id, &queue.unsubmitted, command);
}

impl Scheduler {
    fn enqueue(&self, id: u64, pending: &Mutex<Batch>, command: Command) {
        {
            let mut batch = pending.lock().unwrap_or_else(|e| e.into_inner());
            if !batch.closed && batch.commands.len() < batch.limit {
                if let Command::Read(r, _) = &command {
                    batch.destinations.add(r.address_destination());
                }
                batch.commands.push(command);
                return;
            }
        }
        let mut lanes = self.lock();
        while let Some(lane) = lanes.lanes.get(&id) {
            let mut batch = pending.lock().unwrap_or_else(|e| e.into_inner());
            if batch.closed {
                break;
            }
            // A completion since the last submit may have freed slots.
            // Never flush a batch early against a stale capacity estimate.
            batch.limit = lane.room();
            if batch.commands.len() < batch.limit {
                if let Command::Read(r, _) = &command {
                    batch.destinations.add(r.address_destination());
                }
                batch.commands.push(command);
                return;
            }
            let submit = !batch.commands.is_empty();
            drop(batch);
            if submit {
                let reads = lanes.submit(id);
                self.wake(Wake::after_submit(reads, lanes.sleepers, targeted_wake()));
                continue;
            }
            lanes.finished_waiters += 1;
            lanes = self.finished.wait(lanes).unwrap_or_else(|e| e.into_inner());
            lanes.finished_waiters -= 1;
        }
        drop(lanes);
        drop_unrun(command);
    }
}

extern "system" fn submit(this: QueueRef) {
    let _zone = vx_tracy::zone!("dstorage: the title submits");
    // SAFETY: as above.
    let id = unsafe { &*this }.state.id;
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut lanes = scheduler.lock();
    let reads = lanes.submit(id);
    let wake = Wake::after_submit(reads, lanes.sleepers, targeted_wake());
    // Workers recheck the lane predicate under this lock. Release it first
    // so a woken worker can start a read without contending with Submit.
    drop(lanes);
    scheduler.wake(wake);
}

/// Ends the queue whatever its reference count: what was not started never
/// completes, and this returns once the reads already running have
/// finished. The title calls this, not `Release`.
extern "system" fn close(this: QueueRef) {
    // SAFETY: as above.
    close_lane(unsafe { &*this }.state.id);
}

/// Says why a request failed; its result.
fn fail(request: &Request, hr: HRESULT, why: &str) -> HRESULT {
    tracing::warn!(
        options = format_args!("{:#x}", request.options),
        offset = request.offset,
        source_size = request.source_size,
        destination_size = request.destination_size,
        intermediate_size = request.intermediate_size,
        tag = request.tag,
        name = text(request.name),
        hr = format_args!("{:#010x}", hr as u32),
        "dstorage: request failed: {why}"
    );
    hr
}

/// Reads, inflates and/or unpacks, and writes one request; how it was
/// served.
fn execute(request: &Request, into: Option<&Destination>) -> Result<Served, HRESULT> {
    let _zone = vx_tracy::zone!("dstorage: request", "{} B", request.destination_size);
    let options = request.options;
    let fail = |hr: HRESULT, why: &str| fail(request, hr, why);
    if options & PAGE_DESTINATION != 0 {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::error!(
                options = format_args!("{options:#x}"),
                destination_size = request.destination_size,
                name = text(request.name),
                "dstorage: requests that name their destination by physical pages are not supported: they fail \
                 with their destinations unwritten"
            );
        });
        return Err(E_NOTIMPL);
    }
    if options & !(ZLIB | BCPACK | MEMORY_SOURCE) != 0 {
        return Err(fail(E_NOTIMPL, "unsupported options"));
    }
    if request.source.is_null() || request.destination.is_null() {
        return Err(fail(E_INVALIDARG, "no source or destination"));
    }
    let bc = ((options & BCPACK) >> 1) as u8;
    let size = request.destination_size as usize;
    if options & (ZLIB | BCPACK) == 0 {
        if request.source_size > request.destination_size {
            return Err(fail(E_INVALIDARG, "source larger than destination"));
        }
        let size = request.source_size as usize;
        if !matches!(into, Some(Destination::Title | Destination::Buffer(_))) {
            return Err(fail(E_INVALIDARG, "copying"));
        }
        // A file read into a mip handle's transient buffer is read straight
        // there: the buffer is the layer's own memory, with no guard to fault
        // into, so reading beside it only cost a copy (and, past the retained
        // scratch size, an allocation and its zero-fill). A read that fails
        // may leave part of its bytes there, but the failure is told at
        // `vx_gpu::mips::landed`, which uploads none of a failed buffer's
        // levels; the request fails as before, with the same result.
        //
        // Ported from skuza-oss/vodka 7971c01 (GPL-3.0-or-later).
        if options & MEMORY_SOURCE == 0 && matches!(into, Some(Destination::Buffer(_))) {
            let mut read = Ok(());
            let written = stats::timed(Phase::Write, || {
                into_destination(request, into, size, |out| {
                    read = read_into(request, out);
                    read.map(|()| size)
                })
            });
            read.map_err(|hr| fail(hr, "reading the plain source"))?;
            return written.map(|()| Served::Plain).map_err(|hr| fail(hr, "copying"));
        }
        // A file read into a title address is the kernel's write, and the
        // kernel does not fault into the GPU side's guard: a block guarded
        // again between `kernel_write_begins` and the read (the guard over all
        // the views of a page protects other views from other threads) made
        // the read fail with ERROR_INVALID_USER_BUFFER, and the title stops
        // at the failed request (runs amd-C and amd-C2, seconds after the
        // world's first frame). It is read beside and copied in: our copy
        // faults into the guard like the title's own writes.
        // Opening title pages before file I/O leaves them exposed throughout
        // the disk wait, and reports a write even if no bytes could be read.
        let bytes = if options & MEMORY_SOURCE == 0 {
            Some(read_source(request).map_err(|hr| fail(hr, "reading the plain source"))?)
        } else { None };
        return stats::timed(Phase::Write, || {
            into_destination(request, into, size, |out| {
                if let Some(data) = &bytes { out.copy_from_slice(data); }
                else { read_into(request, out)?; }
                Ok(size)
            })
        })
        .map(|()| Served::Plain)
        .map_err(|hr| fail(hr, "copying"));
    }
    if let Some(result) = inflate_cache::serve(request) {
        let data = result?;
        stats::timed(Phase::Write, || {
            into_destination(request, into, size, |out| {
                out[..data.len()].copy_from_slice(&data);
                Ok(data.len())
            })
        })?;
        return Ok(Served::Decoded);
    }
    let tables = if bc != 0 { Some(bcpack_tables()?) } else { None };
    // The store: a BCPack request from a file it holds is written from
    // there, through the same destination path as a decode.
    let wanted = store::wanted(request, file_id(request));
    let stored = wanted.as_ref().and_then(|w| stats::timed(Phase::Store, || w.get()));
    if let (Some(wanted), Some(stored)) = (&wanted, stored) {
        let bytes = stored.bytes();
        if store::check() {
            let mut decoded = vec![0; size];
            let n = unpacked_source(request, bc)
                .and_then(|source| unpack(request, bc, tables, &source, &mut decoded))
                .ok();
            wanted.checked(request, bytes, n.map(|n| &decoded[..n]));
        }
        let n = bytes.len().min(size);
        stats::timed(Phase::Write, || {
            into_destination(request, into, size, |out| {
                out[..n].copy_from_slice(&bytes[..n]);
                Ok(n)
            })
        })?;
        return Ok(Served::Stored);
    }
    let source = unpacked_source(request, bc)?;
    let mut kept = None;
    stats::timed(Phase::Write, || {
        into_destination(request, into, size, |out| {
            let n = unpack(request, bc, tables, &source, out)?;
            if let Some(wanted) = &wanted {
                kept = stats::timed(Phase::Store, || wanted.keep(&out[..n]));
            }
            Ok(n)
        })
    })?;
    if let (Some(wanted), Some(kept)) = (wanted, kept) {
        wanted.put(kept);
    }
    tracing::trace!(
        options = format_args!("{options:#x}"),
        offset = request.offset,
        size,
        "dstorage: request done"
    );
    Ok(Served::Decoded)
}

/// The store's name for a request's file (none for a memory source).
fn file_id(request: &Request) -> Option<&store::FileId> {
    if request.options & MEMORY_SOURCE != 0 {
        return None;
    }
    // SAFETY: a file object we created; `QueuedRequest` holds a reference on
    // it until the request finishes.
    unsafe { &*request.source.cast::<Instance<File>>() }
        .state
        .id
        .as_ref()
}

/// A compressed request's source as the last stage takes it: read, and
/// with zlib before BCPack (the console's order) inflated into a reusable
/// per-worker scratch buffer (`larpcity/larp` `#6756`).
fn unpacked_source(request: &Request, bc: u8) -> Result<SourceBytes, HRESULT> {
    let source = read_source(request).map_err(|hr| fail(request, hr, "reading the source"))?;
    if bc != 0 && request.options & ZLIB != 0 {
        let room = request.intermediate_size as usize;
        let mut packed = ScratchBuf::take_packed(room);
        let n = inflate_into_vec(&source, &mut packed.buf, room)
            .map_err(|hr| fail(request, hr, "zlib"))?;
        packed.len = n;
        drop(source);
        return Ok(SourceBytes::Scratch(packed));
    }
    Ok(source)
}

/// The last stage into `out` (the destination's size): BCPack with
/// `tables`, else zlib. Returns the bytes it produced.
fn unpack(request: &Request, bc: u8, tables: Option<&Tables>, source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    match tables {
        Some(tables) => stats::timed(Phase::Unpack, || bcpack::decode(bc, source, out, tables))
            .map(|()| out.len())
            .map_err(|e| fail(request, INVALID_DATA, &e.to_string())),
        None => inflate(source, out).map_err(|hr| fail(request, hr, "zlib")),
    }
}

/// Inflates a zlib stream into `out`, returning the bytes written. A stream
/// that ends short of `out` passes: the title's chunks fill it exactly, and
/// nothing says that is required.
fn inflate(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    let _zone = vx_tracy::zone!("dstorage: inflate");
    stats::timed(Phase::Inflate, || inflate_into(source, out))
}

fn inflate_into(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    vx_formats::deflate::zlib_decompress(source, out).map_err(|err| {
        tracing::debug!(?err, "dstorage: zlib stream");
        INVALID_DATA
    })
}

/// Inflates a zlib stream into a reusable `Vec<u8>` of up to `max_out` bytes
/// without zero-initializing it first.
fn inflate_into_vec(source: &[u8], out: &mut Vec<u8>, max_out: usize) -> Result<usize, HRESULT> {
    let _zone = vx_tracy::zone!("dstorage: inflate");
    stats::timed(Phase::Inflate, || {
        vx_formats::deflate::zlib_decompress_into_vec(source, out, max_out).map_err(|err| {
            tracing::debug!(?err, "dstorage: zlib stream");
            INVALID_DATA
        })
    })
}

/// Inflates a zlib stream into a newly allocated buffer of up to `max_out`
/// bytes without zero-initializing it first. (`inflate_cache` misses reserve
/// their room first and use [`inflate_into_vec`], so that a refused
/// allocation is an error there, not an abort.)
#[cfg(test)]
fn inflate_vec(source: &[u8], max_out: usize) -> Result<Vec<u8>, HRESULT> {
    let _zone = vx_tracy::zone!("dstorage: inflate");
    stats::timed(Phase::Inflate, || {
        vx_formats::deflate::zlib_decompress_vec(source, max_out).map_err(|err| {
            tracing::debug!(?err, "dstorage: zlib stream");
            INVALID_DATA
        })
    })
}

/// The BCPack format's constant tables, parsed once for the process. If
/// they do not parse every BCPack request fails: one warning, then debug.
fn bcpack_tables() -> Result<&'static Tables, HRESULT> {
    static TABLES: OnceLock<Result<Tables, String>> = OnceLock::new();
    static WARNED: AtomicBool = AtomicBool::new(false);
    match TABLES.get_or_init(load_bcpack_tables) {
        Ok(tables) => Ok(tables),
        Err(why) if !WARNED.swap(true, Ordering::Relaxed) => {
            tracing::warn!("dstorage: BCPack requests fail: {why}");
            Err(E_NOTIMPL)
        }
        Err(_) => {
            tracing::trace!("dstorage: BCPack request failed: no tables");
            Err(E_NOTIMPL)
        }
    }
}

/// The tables ReVIve ships with.
fn load_bcpack_tables() -> Result<Tables, String> {
    Tables::builtin().map_err(|e| format!("the built-in BCPack tables: {e}"))
}

/// A request's source bytes: borrowed from memory, read directly into the
/// worker's pre-registered 8 MiB `IoRing` buffer (`<= 8 MiB` on Windows 11),
/// or read into a per-worker reusable scratch buffer as fallback.
fn read_source(request: &Request) -> Result<SourceBytes, HRESULT> {
    let _zone = vx_tracy::zone!("dstorage: read the source");
    let size = request.source_size as usize;
    if request.options & MEMORY_SOURCE != 0 {
        // SAFETY: the title's source holds `size` bytes until completion.
        let bytes = unsafe { std::slice::from_raw_parts(request.source.cast(), size) };
        return Ok(SourceBytes::Borrowed(bytes));
    }
    stats::timed(Phase::Read, || {
        if let Some(reg) = read_registered_from(request, size)? {
            return Ok(SourceBytes::Registered(reg));
        }
        let mut bytes = ScratchBuf::take(size);
        read_from(request, &mut bytes)?;
        Ok(SourceBytes::Scratch(bytes))
    })
}

fn read_registered_from(
    request: &Request,
    size: usize,
) -> Result<Option<io::RegisteredSlice>, HRESULT> {
    if size > io::REGISTERED_BUF_BYTES {
        return Ok(None);
    }
    // SAFETY: a file object we created; `QueuedRequest` holds a reference on
    // it until the request finishes.
    let file = &unsafe { &*request.source.cast::<Instance<File>>() }
        .state
        .file;
    let mut waited = 0;
    loop {
        match io::try_read_registered_at(file, size, request.offset) {
            Ok(got) => return Ok(got),
            Err(error) if transient_read_error(&error) && waited < RETRY_WAITS.len() => {
                note_retried_read(&error);
                std::thread::sleep(std::time::Duration::from_millis(RETRY_WAITS[waited]));
                waited += 1;
            }
            Err(error) => return Err(from_win32(&error)),
        }
    }
}

/// Fills `out` (the source size) from the request's file or memory.
fn read_into(request: &Request, out: &mut [u8]) -> Result<(), HRESULT> {
    let _zone = vx_tracy::zone!("dstorage: read");
    stats::timed(Phase::Read, || read_from(request, out))
}

/// The waits between reads that Windows refused for want of a resource, in ms.
/// Adapted from `iceboerg00/larp-amd` (GPL-3.0-or-later).
const RETRY_WAITS: [u64; 8] = [2, 5, 10, 20, 50, 100, 300, 1000];

/// `ERROR_NO_SYSTEM_RESOURCES` (1450), `ERROR_NONPAGED_SYSTEM_RESOURCES` (1451),
/// `ERROR_PAGED_SYSTEM_RESOURCES` (1452), `ERROR_WORKING_SET_QUOTA` (1453),
/// `ERROR_COMMITMENT_LIMIT` (1455), `ERROR_NOT_ENOUGH_MEMORY` (8),
/// `ERROR_OUTOFMEMORY` (14): a read that may succeed a moment later.
fn transient_read_error(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(8 | 14 | 1450 | 1451 | 1452 | 1453 | 1455))
}

fn note_retried_read(error: &std::io::Error) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            %error,
            "dstorage: Windows refused a read for want of a resource; retrying after a short wait (said once)"
        );
    }
}

fn read_from(request: &Request, out: &mut [u8]) -> Result<(), HRESULT> {
    if request.options & MEMORY_SOURCE != 0 {
        // SAFETY: the title's source holds `out.len()` bytes until completion.
        out.copy_from_slice(unsafe { std::slice::from_raw_parts(request.source.cast(), out.len()) });
        return Ok(());
    }
    // SAFETY: a file object we created; `QueuedRequest` holds a reference on
    // it until the request finishes.
    let file = &unsafe { &*request.source.cast::<Instance<File>>() }
        .state
        .file;
    let mut waited = 0;
    loop {
        match io::read_exact_at(file, out, request.offset) {
            Ok(()) => return Ok(()),
            // Windows transiently out of a kernel resource (seen on PCs short of
            // memory as ERROR_NO_SYSTEM_RESOURCES = 1450): wait and retry.
            Err(error) if transient_read_error(&error) && waited < RETRY_WAITS.len() => {
                note_retried_read(&error);
                std::thread::sleep(std::time::Duration::from_millis(RETRY_WAITS[waited]));
                waited += 1;
            }
            Err(error) => return Err(from_win32(&error)),
        }
    }
}

/// Runs `fill` on the destination's first `len` bytes; `fill` returns how
/// many it produced. GPU-visible destinations are host memory like the
/// rest (GPU address = CPU address), so the address is written in place.
/// `into` is where the destination lies, asked at the request's enqueue
/// ([`Command::Read`]). One inside a mip handle's transient buffer
/// (`vx_gpu::mips::read_into`) is the layer's own memory: written
/// there, with nothing announced. One that is a handle, or that runs past
/// such a buffer, is no memory to write: the request fails.
fn into_destination(
    request: &Request,
    into: Option<&Destination>,
    len: usize,
    fill: impl FnOnce(&mut [u8]) -> Result<usize, HRESULT>,
) -> Result<(), HRESULT> {
    let _zone = vx_tracy::zone!("dstorage: into the destination");
    match into {
        Some(Destination::Title) => {}
        Some(Destination::Buffer(_)) => {
            // SAFETY: the buffer holds the request's `destination_size`
            // bytes, at least `len`, and the request's hold keeps them until
            // it has run.
            let out = unsafe { std::slice::from_raw_parts_mut(request.destination.cast::<u8>(), len) };
            return fill(out).map(drop);
        }
        // (None: a page destination, which `execute` fails before.)
        Some(Destination::Refused) | None => return Err(E_INVALIDARG),
    }
    // Opens the guarded blocks. `fill` writes from user mode (a file read is
    // read beside first, see `execute`), so a block guarded again meanwhile
    // faults into the guard instead of failing the write.
    vx_gpu::kernel_write_begins(request.destination as usize, len);
    // SAFETY: the title's destination holds `destination_size` bytes, at
    // least `len`, and nothing else writes it until completion.
    let out = unsafe { std::slice::from_raw_parts_mut(request.destination.cast::<u8>(), len) };
    let done = fill(out);
    // The GPU side is told the bytes changed once they are in: `fill` reads
    // the file and decodes, and told before it a submission or a texture
    // drain that began meanwhile took the destination half written, with
    // nothing to tell it again. (After a failure too: part may be written.)
    vx_gpu::storage_wrote(request.destination as usize, len);
    done.map(drop)
}

/// Slots by the 2020 order, which the argument shapes at
/// the title's call sites match (0x18, 0x20, 0x30 and 0x40 are called).
/// Spare slots follow, as on the factory: a method a newer interface adds
/// logs its offset instead of jumping into whatever lies past the table.
static QUEUE_VTABLE: Methods<16> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<Queue> as *const (),
    release::<Queue> as *const (),
    enqueue_request as *const (), // 0x18
    enqueue_status as *const (),  // 0x20
    missing::<5> as *const (),    // 0x28 (2020: fence signal)
    submit as *const (),          // 0x30
    missing::<7> as *const (),    // 0x38 (2020: cancel by tag)
    close as *const (),           // 0x40
    missing::<9> as *const (),    // 0x48 (2020: error event)
    missing::<10> as *const (),   // 0x50 (2020: error record)
    missing::<11> as *const (),   // 0x58 (2020: queue info)
    missing::<12> as *const (),
    missing::<13> as *const (),
    missing::<14> as *const (),
    missing::<15> as *const (),
]);

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dstorage",
        dlls: &["xcrdapi.dll"],
        exports: vec![hle_export!(DStorageGetFactory)],
    }
}

#[cfg(test)]
mod queue_tests {
    use super::*;

    /// The queue's table has spare slots past the 2020 ones, each its own
    /// logging stub, so a newer method never jumps past the table.
    #[test]
    fn the_queue_table_has_room_after_its_last_method() {
        let table = &QUEUE_VTABLE.0;
        assert!(table.len() >= 16, "{} slots", table.len());
        let spares = &table[12..];
        assert!(spares.iter().all(|f| !f.is_null()));
        for (i, f) in spares.iter().enumerate() {
            assert!(!spares[..i].contains(f), "spare slot {} repeats", 12 + i);
        }
    }

    #[test]
    fn the_staging_gate_charges_compressed_files_and_skips_plain_by_default() {
        let base = Request {
            options: 0, destination: std::ptr::null_mut(), _page_offset: 0, destination_size: 64 << 20,
            source: std::ptr::null(), offset: 0, source_size: 8 << 20, intermediate_size: 24 << 20,
            tag: 0, name: std::ptr::null(),
        };
        let size = |options| staging_bytes_with(&Request { options, ..base }, false);
        assert_eq!(size(0), 0, "plain uncompressed reads <= SCRATCH_RETAIN_MAX reuse per-worker scratch");
        assert_eq!(
            staging_bytes_with(&Request { source_size: (SCRATCH_RETAIN_MAX as u32) + 1, ..base }, false),
            (SCRATCH_RETAIN_MAX as u64) + 1,
            "oversized plain bounce buffers stay bounded by staging"
        );
        assert_eq!(staging_bytes_with(&base, true) * 4, STAGING);
        assert_eq!(size(MEMORY_SOURCE), 0);
        assert_eq!(size(ZLIB), 8 << 20);
        assert_eq!(size(ZLIB | 2), STAGING);
        assert_eq!(size(MEMORY_SOURCE | ZLIB | 2), 24 << 20);

        assert_eq!(staging_floor(Some(8)), 32 << 20);
        assert_eq!(staging_floor(Some(15)), 64 << 20);
        assert_eq!(staging_floor(Some(31)), 128 << 20);
    }

    fn queue_for_test() -> *mut Instance<Queue> {
        let desc = QueueDesc { source_type: 0, capacity: 8, priority: 0, name: std::ptr::null(), unknown: 1 };
        let mut raw = std::ptr::null_mut();
        assert_eq!(create_queue(std::ptr::null(), &desc, std::ptr::null(), &mut raw), S_OK);
        raw.cast()
    }

    #[test]
    fn cancelling_a_queue_leaves_an_overlapping_running_read_protected() {
        let (a, b) = (queue_for_test(), queue_for_test());
        let mut bytes = [0u8; 96];
        let source = [1u8; 32];
        let at = bytes.as_ptr() as usize;
        let r = Request {
            options: MEMORY_SOURCE, destination: bytes.as_mut_ptr().cast(), _page_offset: 0, destination_size: 32,
            source: source.as_ptr().cast(), offset: 0, source_size: 32, intermediate_size: 0, tag: 0, name: std::ptr::null(),
        };
        enqueue_request(a, &r);
        enqueue_request(b, &r);
        enqueue_request(b, &Request { destination: bytes[64..].as_mut_ptr().cast(), ..r });
        assert!(destination_in_flight(at + 64, 32));

        let scheduler = scheduler().unwrap();
        let job = {
            let mut lanes = scheduler.lock();
            // SAFETY: the test holds its newly created queue until `release`.
            let id = unsafe { (*a).state.id };
            lanes.submit(id);
            assert!(lanes.destinations.meets(at, 32));
            let job = lanes.start().expect("the submitted read");
            assert_eq!(job.lane, id);
            job
        };
        close(b);
        assert!(!destination_in_flight(at + 64, 32));
        assert!(destination_in_flight(at + 31, 1));
        scheduler.lock().finish(&job, Err(E_INVALIDARG));
        assert!(!destination_in_flight(at, 32));
        release(a);
        release(b);
    }

    #[test]
    fn dstorage_workers_are_capped_by_installed_memory() {
        assert_eq!(dstorage_workers_for(Some(15), 16), 4);
        assert_eq!(dstorage_workers_for(Some(16), 16), 4);
        assert_eq!(dstorage_workers_for(Some(17), 16), 6);
        assert_eq!(dstorage_workers_for(Some(23), 16), 6);
        assert_eq!(dstorage_workers_for(Some(24), 16), 6);
        assert_eq!(dstorage_workers_for(Some(25), 16), 8);
        assert_eq!(dstorage_workers_for(Some(31), 24), 8);
        assert_eq!(dstorage_workers_for(Some(32), 16), 8);
        assert_eq!(dstorage_workers_for(Some(63), 32), 8);
        assert_eq!(dstorage_workers_for(Some(128), 48), 8);
        assert_eq!(dstorage_workers_for(None, 16), 8);
        assert_eq!(dstorage_workers_for(None, 12), 8);
        assert_eq!(dstorage_workers_for(Some(32), 8), 4);
        assert_eq!(dstorage_workers_for(Some(32), 4), 4);
        assert_eq!(dstorage_workers_for(Some(16), 0), 1);
    }

    #[test]
    fn a_submit_wakes_every_worker_unless_targeted() {
        // Off: every worker, whatever the submit brought (today's notify_all).
        for (reads, sleepers) in [(0, 0), (0, 8), (1, 8), (8, 8), (20, 8)] {
            assert_eq!(Wake::after_submit(reads, sleepers, false), Wake::All);
        }
        // Targeted: one per new read, all of them once the reads cover the sleepers.
        assert_eq!(Wake::after_submit(0, 8, true), Wake::None);
        assert_eq!(Wake::after_submit(3, 0, true), Wake::None);
        assert_eq!(Wake::after_submit(1, 8, true), Wake::Count(1));
        assert_eq!(Wake::after_submit(5, 8, true), Wake::Count(5));
        assert_eq!(Wake::after_submit(8, 8, true), Wake::All);
        assert_eq!(Wake::after_submit(20, 8, true), Wake::All);
    }

    #[test]
    fn submit_counts_the_reads_it_moves() {
        let array = status_array_for_test(1);
        let mut lanes = test_lanes(32 << 20);
        lanes.lanes.insert(1, Lane::new(0, 8));
        assert_eq!(lanes.submit(1), 0);
        {
            let lane = lanes.lanes.get_mut(&1).unwrap();
            let mut unsubmitted = lane.unsubmitted.lock().unwrap();
            unsubmitted.commands.push(Command::Read(QueuedRequest::new(test_req(16, 0)), None));
            unsubmitted.commands.push(Command::Read(QueuedRequest::new(test_req(16, 0)), None));
            unsubmitted.commands.push(test_status(array, 0));
        }
        // a status entry is not a read: no worker runs it
        assert_eq!(lanes.submit(1), 2);
        assert_eq!(lanes.submit(1), 0);
        assert_eq!(lanes.submit(2), 0, "an unknown queue moves nothing");
        let first = lanes.start().unwrap();
        let second = lanes.start().unwrap();
        lanes.finish(&first, Ok(()));
        lanes.finish(&second, Ok(()));
        assert_eq!(status_result(array, 0), S_OK);
        release(array);
    }

    fn test_lanes(staging: u64) -> Lanes {
        Lanes {
            lanes: Default::default(),
            destinations: Default::default(),
            next_id: 0,
            next_seq: 0,
            staged: 0,
            staging,
            starved: false,
            blocked: None,
            clock: [0; 4],
            now: 0,
            lane_now: [0; 4],
            finished_waiters: 0,
            sleepers: 0,
        }
    }

    fn test_req(source_size: u32, options: u64) -> Request {
        Request {
            options,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size: source_size,
            source: std::ptr::null(),
            offset: 0,
            source_size,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        }
    }

    #[test]
    fn submit_keeps_command_capacity_and_global_read_order_across_batches() {
        let mut lanes = test_lanes(32 << 20);
        lanes.lanes.insert(1, Lane::new(0, 8));
        lanes.lanes.insert(2, Lane::new(0, 8));
        let mut capacity = None;
        let mut address = None;
        for (batch, id) in [1, 2, 1].into_iter().enumerate() {
            let lane = lanes.lanes.get_mut(&id).unwrap();
            {
                let mut unsubmitted = lane.unsubmitted.lock().unwrap();
                for item in 0..4 {
                    let mut request = test_req(16, 0);
                    request.tag = (batch * 4 + item) as u64;
                    unsubmitted.commands.push(Command::Read(QueuedRequest::new(request), None));
                }
                if id == 1 {
                    let held = *capacity.get_or_insert(unsubmitted.commands.capacity());
                    let at = *address.get_or_insert(unsubmitted.commands.as_ptr());
                    assert_eq!(unsubmitted.commands.capacity(), held);
                    assert_eq!(unsubmitted.commands.as_ptr(), at);
                }
            }
            lanes.submit(id);
            let lane = &lanes.lanes[&id];
            let unsubmitted = lane.unsubmitted.lock().unwrap();
            assert!(unsubmitted.commands.is_empty());
            if id == 1 {
                assert_eq!(unsubmitted.commands.capacity(), capacity.unwrap());
                assert_eq!(unsubmitted.commands.as_ptr(), address.unwrap());
            }
        }
        assert_eq!(lanes.next_seq, 12);
        let mut reads: Vec<_> = lanes.lanes.values().flat_map(|lane| {
            lane.reads.iter().map(|(seq, request, _, _)| (*seq, request.tag))
        }).collect();
        reads.sort_unstable();
        assert_eq!(reads, (0..12).map(|n| (n, n)).collect::<Vec<_>>());
        lanes.submit(1);
        assert_eq!(lanes.next_seq, 12);
        assert_eq!(lanes.lanes[&1].unsubmitted.lock().unwrap().commands.capacity(), capacity.unwrap());
    }

    fn status_array_for_test(count: u32) -> Array {
        let mut raw = std::ptr::null_mut();
        assert_eq!(create_status_array(std::ptr::null(), count, std::ptr::null(), std::ptr::null(), &mut raw), S_OK);
        raw.cast()
    }

    fn test_status(array: Array, index: u32) -> Command {
        add_ref_instance(array);
        unsafe { &*array }.state.entries[index as usize].store(E_PENDING, Ordering::Release);
        Command::Status(Status { array, index, submitted: Stamp::now() })
    }

    #[test]
    fn repeated_submit_preserves_status_boundaries_and_releases_status_ownership() {
        let array = status_array_for_test(2);
        let mut lanes = test_lanes(32 << 20);
        lanes.lanes.insert(1, Lane::new(0, 8));
        for _ in 0..3 {
            {
                let lane = lanes.lanes.get_mut(&1).unwrap();
                let mut unsubmitted = lane.unsubmitted.lock().unwrap();
                unsubmitted.commands.push(Command::Read(QueuedRequest::new(test_req(16, 0)), None));
                unsubmitted.commands.push(test_status(array, 0));
                unsubmitted.commands.push(Command::Read(QueuedRequest::new(test_req(16, 0)), None));
                unsubmitted.commands.push(test_status(array, 1));
            }
            lanes.submit(1);
            assert_eq!(unsafe { &*array }.refs.load(Ordering::Acquire), 3);
            let first = lanes.start().unwrap();
            let second = lanes.start().unwrap();
            lanes.finish(&second, Err(E_INVALIDARG));
            assert_eq!(status_result(array, 0), E_PENDING);
            assert_eq!(status_result(array, 1), E_PENDING);
            lanes.finish(&first, Ok(()));
            assert_eq!(status_result(array, 0), S_OK);
            assert_eq!(status_result(array, 1), E_INVALIDARG);
            assert_eq!(unsafe { &*array }.refs.load(Ordering::Acquire), 1);
            assert!(lanes.lanes[&1].statuses.is_empty());
            assert!(lanes.lanes[&1].running.is_empty());
        }
        release(array);
    }

    #[test]
    fn closing_unsubmitted_status_releases_ownership_without_completing_it() {
        let queue = queue_for_test();
        let array = status_array_for_test(1);
        enqueue_status(queue, array, 0);
        assert_eq!(unsafe { &*array }.refs.load(Ordering::Acquire), 2);
        close(queue);
        assert_eq!(status_result(array, 0), E_PENDING);
        assert_eq!(unsafe { &*array }.refs.load(Ordering::Acquire), 1);
        release(queue);
        release(array);
    }

    include!("dstorage/submit_bench.rs");

    fn push_read(lanes: &mut Lanes, id: u64, source_size: u32) {
        lanes
            .lanes
            .get_mut(&id)
            .unwrap()
            .unsubmitted
            .lock()
            .unwrap()
            .commands
            .push(Command::Read(QueuedRequest::new(test_req(source_size, ZLIB)), None));
        lanes.submit(id);
    }

    #[test]
    fn priority_boost_triggers_on_backlog_or_queue_age_and_respects_leading_cap() {
        let mut lanes = test_lanes(STAGING);
        lanes.lanes.insert(1, Lane::new(0, 16));
        for _ in 0..BURST_BOOST_PENDING {
            push_read(&mut lanes, 1, 4096);
        }
        let first = lanes.start().unwrap();
        assert!(first.boost);
        assert_eq!(active_priority(-1, true, true, first.boost), THREAD_PRIORITY_ABOVE_NORMAL);
        assert_eq!(active_priority(-1, true, false, first.boost), THREAD_PRIORITY_NORMAL);
        assert_eq!(active_priority(-1, false, true, first.boost), -1);
        assert_eq!(active_priority(-1, true, true, false), -1);
        lanes.finish(&first, Ok(()));
        // Drain below backlog threshold; queue age >= BURST_BOOST_AGE still boosts.
        while lanes.lanes[&1].reads.len() > 1 {
            let j = lanes.start().unwrap();
            lanes.finish(&j, Ok(()));
        }
        let front = lanes.lanes.get_mut(&1).unwrap().reads.front_mut().unwrap();
        front.2.at -= BURST_BOOST_AGE + Duration::from_millis(1);
        assert!(lanes.start().unwrap().boost);
    }

    #[test]
    fn enqueue_is_local_and_pager_sees_every_stage_until_finish_or_close() {
        let mut lanes = test_lanes(STAGING);
        let lane = Lane::new(0, 4);
        let pending = Arc::clone(&lane.unsubmitted);
        lanes.lanes.insert(1, lane);
        let scheduler = Scheduler {
            lanes: Mutex::new(lanes),
            work: Condvar::new(),
            finished: Condvar::new(),
        };
        let read = |at: usize| {
            let request = Request {
                destination: at as *mut c_void,
                ..test_req(64, 0)
            };
            Command::Read(QueuedRequest::new(request), None)
        };
        // Holding lanes must not block an ordinary enqueue.
        std::thread::scope(|scope| {
            let mut lanes = scheduler.lock();
            let (tx, rx) = std::sync::mpsc::channel();
            let s = &scheduler;
            let batch = &pending;
            scope.spawn(move || {
                s.enqueue(1, batch, read(0x1000));
                tx.send(()).unwrap();
            });
            rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(lanes.start().is_none());
            assert!(in_flight(&lanes, 0x103f, 1));
            assert!(!in_flight(&lanes, 0x1040, 1));
            lanes.submit(1);
            assert!(in_flight(&lanes, 0x1000, 64));
            let job = lanes.start().unwrap();
            assert!(in_flight(&lanes, 0x1000, 64));
            lanes.finish(&job, Ok(()));
            assert!(!in_flight(&lanes, 0x1000, 64));
        });
        // Last submit left a conservative limit of two. Completion made
        // room for a third command, so the slow path must not auto-submit.
        for at in [0x2000, 0x3000, 0x4000] {
            scheduler.enqueue(1, &pending, read(at));
        }
        assert!(scheduler.lock().start().is_none());
        // Clean up local test scheduler lane.
        {
            let mut lanes = scheduler.lock();
            let mut batch = pending.lock().unwrap();
            batch.closed = true;
            batch.commands.clear();
            batch.destinations = Default::default();
            lanes.lanes.remove(&1);
        }
        scheduler.enqueue(1, &pending, read(0x5000));
        assert!(pending.lock().unwrap().commands.is_empty());
        assert!(!in_flight(&scheduler.lock(), 0x2000, 0x4000));
    }

    #[test]
    fn full_queue_submits_only_the_previous_batch() {
        let mut lanes = test_lanes(STAGING);
        let lane = Lane::new(0, 2); // One usable slot.
        let pending = Arc::clone(&lane.unsubmitted);
        lanes.lanes.insert(1, lane);
        let scheduler = Scheduler {
            lanes: Mutex::new(lanes),
            work: Condvar::new(),
            finished: Condvar::new(),
        };
        let array = status_array_for_test(1);
        scheduler.enqueue(1, &pending, test_status(array, 0));
        assert_eq!(status_result(array, 0), E_PENDING);
        scheduler.enqueue(
            1,
            &pending,
            Command::Read(QueuedRequest::new(test_req(64, 0)), None),
        );
        assert_eq!(status_result(array, 0), S_OK);
        assert_eq!(pending.lock().unwrap().commands.len(), 1);
        assert!(scheduler.lock().start().is_none());
        release(array);
    }

    #[test]
    fn file_source_identifies_only_file_backed_supported_requests() {
        let mut req = test_req(16, 0);
        assert!(req.file_source().is_none(), "null source is not a file");

        req.source = 0x1000 as *const c_void;
        assert!(req.file_source().is_some(), "plain file request holds ref");

        req.options = ZLIB | (1 << 1);
        assert!(req.file_source().is_some(), "zlib + bcpack file request holds ref");

        req.options = MEMORY_SOURCE;
        assert!(req.file_source().is_none(), "memory source is not a file");

        req.options = PAGE_DESTINATION;
        assert!(req.file_source().is_none(), "unsupported option does not dereference source");
    }

    #[test]
    fn start_bypasses_head_of_line_blocking_across_lanes_and_allows_first_large_request() {
        let mut lanes = test_lanes(16 << 20);
        lanes.lanes.insert(1, Lane::new(1, 8));
        lanes.lanes.insert(2, Lane::new(0, 8));

        // First large request (> staging) is still allowed when staged == 0.
        push_read(&mut lanes, 1, 20 << 20);
        let mut large = lanes.start().expect("first large request allowed");
        assert_eq!(large.lane, 1);
        assert_eq!(lanes.staged, 20 << 20);
        lanes.release_staging(&mut large);
        assert_eq!(lanes.staged, 0);
        assert_eq!(large.staging, 0);
        lanes.finish(&large, Ok(()));
        assert_eq!(lanes.staged, 0);

        // Hold 10 MiB in flight; high-priority lane 1 wants 12 MiB (doesn't fit),
        // normal-priority lane 2 wants 4 MiB (fits) -> lane 2 starts instead of HoL blocking.
        push_read(&mut lanes, 2, 10 << 20);
        let hold = lanes.start().expect("10 MiB request fits");
        assert_eq!(lanes.staged, 10 << 20);

        push_read(&mut lanes, 1, 12 << 20);
        push_read(&mut lanes, 2, 4 << 20);

        let small = lanes.start().expect("smaller lane 2 request bypasses HoL");
        assert_eq!(small.lane, 2);
        assert_eq!(lanes.staged, 14 << 20);
        assert!(!lanes.starved);

        // Now only lane 1's 12 MiB remains and doesn't fit -> starved.
        assert!(lanes.start().is_none());
        assert!(lanes.starved);

        lanes.finish(&hold, Ok(()));
        lanes.finish(&small, Ok(()));
        assert_eq!(lanes.staged, 0);
        let now_fits = lanes.start().expect("lane 1 fits once staging freed");
        assert_eq!(now_fits.lane, 1);
        lanes.finish(&now_fits, Ok(()));
    }

    #[test]
    fn start_prevents_hol_starvation_under_sustained_small_requests() {
        // 1. Sustained stream of small requests while a holding job keeps staging > 0.
        let mut lanes = test_lanes(16 << 20);
        lanes.lanes.insert(1, Lane::new(1, 32));
        lanes.lanes.insert(2, Lane::new(0, 64));

        push_read(&mut lanes, 2, 10 << 20);
        let hold = lanes.start().expect("10 MiB hold starts");
        assert_eq!(lanes.staged, 10 << 20);

        push_read(&mut lanes, 1, 12 << 20);
        for _ in 0..8 {
            push_read(&mut lanes, 2, 2 << 20);
        }

        let mut bypasses = 0usize;
        for _ in 0..(MAX_HOL_BYPASS + 4) {
            if let Some(job) = lanes.start() {
                assert_eq!(job.lane, 2, "only small fitting requests may bypass hold");
                bypasses += 1;
                lanes.finish(&job, Ok(()));
                push_read(&mut lanes, 2, 2 << 20);
            } else {
                assert!(lanes.starved);
                break;
            }
        }
        assert_eq!(bypasses, MAX_HOL_BYPASS);

        lanes.finish(&hold, Ok(()));
        assert_eq!(lanes.staged, 0);
        let large = lanes
            .start()
            .expect("blocked large winner starts immediately after drain");
        assert_eq!(large.lane, 1);
        assert_eq!(large.staging, 12 << 20);
        lanes.finish(&large, Ok(()));

        // 2. Partial drain where hold finishes while a 6 MiB bypass stays in flight:
        //    subsequent 6 MiB requests cannot keep staged >= 6 MiB forever.
        let mut lanes = test_lanes(16 << 20);
        lanes.lanes.insert(1, Lane::new(1, 32));
        lanes.lanes.insert(2, Lane::new(0, 64));

        push_read(&mut lanes, 2, 8 << 20);
        let hold = lanes.start().expect("8 MiB hold starts");
        push_read(&mut lanes, 1, 12 << 20);
        push_read(&mut lanes, 2, 6 << 20);
        push_read(&mut lanes, 2, 6 << 20);

        let mut in_flight = lanes.start().expect("first 6 MiB bypasses hold");
        assert_eq!(in_flight.lane, 2);
        lanes.finish(&hold, Ok(()));
        assert_eq!(lanes.staged, 6 << 20);

        let mut total_bypasses = 1usize;
        for _ in 0..MAX_HOL_BYPASS {
            push_read(&mut lanes, 2, 6 << 20);
            if let Some(next) = lanes.start() {
                assert_eq!(next.lane, 2);
                total_bypasses += 1;
                lanes.finish(&in_flight, Ok(()));
                in_flight = next;
            } else {
                assert!(lanes.starved);
                break;
            }
        }
        assert_eq!(total_bypasses, MAX_HOL_BYPASS);
        assert!(lanes.start().is_none());
        assert!(lanes.starved);

        lanes.finish(&in_flight, Ok(()));
        assert_eq!(lanes.staged, 0);
        let large = lanes
            .start()
            .expect("12 MiB winner starts once remaining bypass drains");
        assert_eq!(large.lane, 1);
        lanes.finish(&large, Ok(()));

        // 3. Oversized winner (> staging) still starts at staged == 0 even with small stream.
        let mut lanes = test_lanes(16 << 20);
        lanes.lanes.insert(1, Lane::new(1, 32));
        lanes.lanes.insert(2, Lane::new(0, 64));

        push_read(&mut lanes, 2, 10 << 20);
        let hold = lanes.start().expect("10 MiB hold starts");
        push_read(&mut lanes, 1, 20 << 20);
        for _ in 0..8 {
            push_read(&mut lanes, 2, 2 << 20);
        }

        for _ in 0..MAX_HOL_BYPASS {
            let job = lanes.start().expect("bypass within budget");
            assert_eq!(job.lane, 2);
            lanes.finish(&job, Ok(()));
            push_read(&mut lanes, 2, 2 << 20);
        }
        assert!(lanes.start().is_none());
        assert!(lanes.starved);

        lanes.finish(&hold, Ok(()));
        assert_eq!(lanes.staged, 0);
        let oversized = lanes
            .start()
            .expect("oversized request starts when staged == 0");
        assert_eq!(oversized.lane, 1);
        assert_eq!(lanes.staged, 20 << 20);
        lanes.finish(&oversized, Ok(()));

        let resumed = lanes
            .start()
            .expect("small stream resumes once oversized finishes");
        assert_eq!(resumed.lane, 2);
        lanes.finish(&resumed, Ok(()));
    }

    fn mip_handle_with_buffer(len: u64) -> (u64, *mut u8) {
        let handle = vx_gpu::mips::hand_out(&vx_gpu::mips::Range {
            kind: vx_gpu::mips::Kind::Whole,
            texinfo: 0x1000,
            class: 0,
            desc: [0; 14],
            first: 0,
            size: len,
            cpu_read: true,
            shifted: false,
            content: None,
        });
        let ptr = vx_gpu::mips::read_into(handle, 0, len);
        vx_gpu::mips::issued(handle);
        assert!(vx_gpu::mips::reads_pending(handle));
        assert!(matches!(
            vx_gpu::mips::destination(ptr as usize, len as usize),
            Destination::Buffer(_)
        ));
        (handle, ptr)
    }

    #[test]
    fn close_lane_releases_unsubmitted_mip_destinations() {
        let q = queue_for_test();
        let (handle, ptr) = mip_handle_with_buffer(64);
        let req = Request {
            options: MEMORY_SOURCE,
            destination: ptr.cast(),
            _page_offset: 0,
            destination_size: 64,
            source: std::ptr::null(),
            offset: 0,
            source_size: 64,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        enqueue_request(q, &req);
        close(q);

        assert!(
            !vx_gpu::mips::reads_pending(handle),
            "closing a queue with an unsubmitted mip read must land it failed"
        );
        assert!(
            matches!(vx_gpu::mips::destination(ptr as usize, 64), Destination::Title),
            "transient mip buffer must be removed after unsubmitted read is dropped"
        );
        vx_gpu::mips::release(handle);
        release(q);
    }

    #[test]
    fn close_lane_releases_submitted_unstarted_mip_destinations() {
        let q = queue_for_test();
        let (handle, ptr) = mip_handle_with_buffer(64);
        let scheduler = scheduler().unwrap();

        // Reserve 1 byte of staging while submitting a read whose staging size
        // equals `lanes.staging`, so workers cannot start it before `close(q)`
        // drains `lane.reads` (without blocking other tests' 0-staging reads).
        let source_size = {
            let mut lanes = scheduler.lock();
            lanes.staged += 1;
            u32::try_from(lanes.staging.max(1)).unwrap_or(u32::MAX)
        };

        let req = Request {
            options: 0,
            destination: ptr.cast(),
            _page_offset: 0,
            destination_size: 64,
            source: std::ptr::null(),
            offset: 0,
            source_size,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        enqueue_request(q, &req);
        {
            let mut lanes = scheduler.lock();
            // SAFETY: test holds `q` until `release(q)`.
            let q_id = unsafe { (*q).state.id };
            lanes.submit(q_id);
            assert_eq!(lanes.lanes[&q_id].reads.len(), 1);
        }

        close(q);
        {
            let mut lanes = scheduler.lock();
            lanes.staged -= 1;
            scheduler.work.notify_all();
        }

        assert!(
            !vx_gpu::mips::reads_pending(handle),
            "closing a queue with a submitted unstarted mip read must land it failed"
        );
        assert!(
            matches!(vx_gpu::mips::destination(ptr as usize, 64), Destination::Title),
            "transient mip buffer must be removed after queued read is dropped"
        );
        vx_gpu::mips::release(handle);
        release(q);
    }

    #[test]
    fn enqueue_on_closed_queue_releases_mip_destination() {
        let q = queue_for_test();
        close(q);

        let (handle, ptr) = mip_handle_with_buffer(64);
        let req = Request {
            options: MEMORY_SOURCE,
            destination: ptr.cast(),
            _page_offset: 0,
            destination_size: 64,
            source: std::ptr::null(),
            offset: 0,
            source_size: 64,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        enqueue_request(q, &req);

        assert!(
            !vx_gpu::mips::reads_pending(handle),
            "enqueueing onto an already-closed queue must land the mip destination failed"
        );
        assert!(
            matches!(vx_gpu::mips::destination(ptr as usize, 64), Destination::Title),
            "transient mip buffer must be removed when enqueue drops a read on a closed queue"
        );
        vx_gpu::mips::release(handle);
        release(q);
    }

    /// A plain file read into a mip handle's buffer is read straight there:
    /// the bytes at the offset, a read past the end failing as before, and
    /// an empty read served.
    #[test]
    fn plain_file_reads_land_straight_in_a_mip_buffer() {
        use std::os::windows::fs::OpenOptionsExt;
        let payload: Vec<u8> = (0..256u32).map(|i| (i * 7 + 3) as u8).collect();
        let dir = std::env::temp_dir().join("revive-dstorage-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{}-direct-mip.bin", std::process::id()));
        std::fs::write(&path, &payload).unwrap();
        let file = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .custom_flags(io::archive_file_flags())
            .open(&path)
            .unwrap();
        let source = Instance::create(
            Object::new("dstorage file", &FILE_VTABLE),
            File { file, id: None, generation: 0 },
        );

        let (handle, ptr) = mip_handle_with_buffer(64);
        let into = vx_gpu::mips::destination(ptr as usize, 64);
        let request = |offset: u64, source_size: u32| Request {
            options: 0,
            destination: ptr.cast(),
            _page_offset: 0,
            destination_size: 64,
            source: source.cast_const(),
            offset,
            source_size,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        assert!(matches!(execute(&request(100, 64), Some(&into)), Ok(Served::Plain)));
        // SAFETY: the hold keeps the buffer's 64 bytes until it lands.
        assert_eq!(unsafe { std::slice::from_raw_parts(ptr, 64) }, &payload[100..164]);
        assert!(execute(&request(224, 64), Some(&into)).is_err(), "a read past the file's end fails");
        assert!(matches!(execute(&request(0, 0), Some(&into)), Ok(Served::Plain)));

        vx_gpu::mips::landed(into, false);
        vx_gpu::mips::release(handle);
        release::<File>(source.cast());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn inflate_handles_exact_short_empty_padded_and_corrupt_streams() {
        let payload: Vec<u8> = (0..16_384).map(|i| ((i * 29) ^ (i >> 4)) as u8).collect();
        let packed = vx_formats::deflate::zlib_compress(&payload, 6);

        // Exact fit
        let mut out = vec![0u8; payload.len()];
        assert_eq!(inflate_into(&packed, &mut out), Ok(payload.len()));
        assert_eq!(out, payload);

        // Stream ending short of destination buffer is allowed
        let mut big = vec![0x55u8; payload.len() + 256];
        assert_eq!(inflate_into(&packed, &mut big), Ok(payload.len()));
        assert_eq!(&big[..payload.len()], payload.as_slice());

        // Trailing sector/alignment padding after the zlib stream is ignored
        let mut padded = packed.clone();
        padded.extend_from_slice(&[0u8; 32]);
        let mut out_padded = vec![0u8; payload.len()];
        assert_eq!(inflate_into(&padded, &mut out_padded), Ok(payload.len()));
        assert_eq!(out_padded, payload);

        // Uninitialized Vec fast path for ZLIB+BCPack intermediate buffers
        assert_eq!(inflate_vec(&packed, payload.len() + 64), Ok(payload.clone()));
        assert_eq!(inflate_vec(&packed, payload.len() - 1), Err(INVALID_DATA));

        // Empty stream into 0-byte destination succeeds; non-empty fails
        let empty = vx_formats::deflate::zlib_compress(&[], 3);
        assert_eq!(inflate_into(&empty, &mut []), Ok(0));
        assert_eq!(inflate_into(&packed, &mut []), Err(INVALID_DATA));

        // Corrupt payload/checksum fails with INVALID_DATA
        let mut bad = packed.clone();
        *bad.last_mut().unwrap() ^= 0x80;
        assert_eq!(inflate_into(&bad, &mut out), Err(INVALID_DATA));
    }

    #[test]
    fn scratch_buf_reuses_within_cap_and_drops_oversized() {
        // Clear any prior thread-local scratch.
        READ_SCRATCH.with(|c| c.borrow_mut().clear());

        let ptr_first = {
            let mut b = ScratchBuf::take(4096);
            assert_eq!(b.len(), 4096);
            b[0] = 0xAB;
            b.as_ptr()
        };
        // Second take of <= size reuses the exact same backing buffer without reallocating.
        {
            let b = ScratchBuf::take(2048);
            assert_eq!(b.len(), 2048);
            assert_eq!(b.as_ptr(), ptr_first);
        }
        // Oversized buffer (> SCRATCH_RETAIN_MAX) is dropped on release instead of retained.
        {
            let b = ScratchBuf::take(SCRATCH_RETAIN_MAX + 4096);
            assert_eq!(b.len(), SCRATCH_RETAIN_MAX + 4096);
        }
        READ_SCRATCH.with(|c| {
            assert!(c.borrow().capacity() <= SCRATCH_RETAIN_MAX);
        });

        // Two-stage ZLIB+BCPack intermediate buffer (`PACKED_SCRATCH`) reuses within cap.
        PACKED_SCRATCH.with(|c| *c.borrow_mut() = Vec::new());
        let payload: Vec<u8> = (0..65_536).map(|i| ((i * 19) ^ (i >> 5)) as u8).collect();
        let compressed = vx_formats::deflate::zlib_compress(&payload, 6);
        let req = Request {
            options: ZLIB | (7 << 1) | MEMORY_SOURCE,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size: 65_536,
            source: compressed.as_ptr().cast(),
            offset: 0,
            source_size: compressed.len() as u32,
            intermediate_size: payload.len() as u32,
            tag: 0,
            name: std::ptr::null(),
        };
        let p1 = {
            let unpacked = unpacked_source(&req, 7).unwrap();
            assert_eq!(&*unpacked, payload.as_slice());
            unpacked.as_ptr()
        };
        {
            let unpacked = unpacked_source(&req, 7).unwrap();
            assert_eq!(&*unpacked, payload.as_slice());
            assert_eq!(unpacked.as_ptr(), p1, "PACKED_SCRATCH should reuse without reallocating");
        }
        // Oversized packed buffer (> SCRATCH_RETAIN_MAX) is dropped instead of retained.
        {
            let big = ScratchBuf::take_packed(SCRATCH_RETAIN_MAX + 4096);
            assert!(big.buf.capacity() > SCRATCH_RETAIN_MAX);
        }
        PACKED_SCRATCH.with(|c| {
            assert!(c.borrow().capacity() <= SCRATCH_RETAIN_MAX);
        });
    }

    #[test]
    fn scratch_survives_oversized_requests_and_growth_near_the_cap() {
        const MIB: usize = 1 << 20;
        let held = |slot: &'static std::thread::LocalKey<std::cell::RefCell<Vec<u8>>>| {
            slot.with(|c| (c.borrow().as_ptr(), c.borrow().capacity()))
        };
        for (slot, take) in [
            (&READ_SCRATCH, ScratchBuf::take as fn(usize) -> ScratchBuf),
            (&PACKED_SCRATCH, ScratchBuf::take_packed),
        ] {
            slot.with(|c| *c.borrow_mut() = Vec::new());
            drop(take(5 * MIB));
            let five = held(slot);
            assert_eq!(five.1, 5 * MIB);
            // Over the cap: served beside the held buffer, which stays.
            drop(take(SCRATCH_RETAIN_MAX + 1));
            assert_eq!(held(slot), five);
            // Doubling 5 MiB would pass the cap and lose the grown buffer.
            drop(take(6 * MIB));
            let grown = held(slot);
            assert_eq!(grown.1, SCRATCH_RETAIN_MAX);
            // So every later request within the cap reuses it.
            for size in [7 * MIB, 4096, SCRATCH_RETAIN_MAX] {
                drop(take(size));
                assert_eq!(held(slot), grown);
            }
        }
    }

    #[test]
    #[ignore = "benchmark"]
    fn bench_packed_scratch_reuse() {
        use std::time::Instant;
        for (label, size, iters) in [
            ("1MiB", 1usize << 20, 400usize),
            ("4MiB", 4usize << 20, 150usize),
        ] {
            let payload: Vec<u8> = (0..size)
                .map(|i| (((i / 13) ^ (i >> 7)).wrapping_mul(37) & 0xff) as u8)
                .collect();
            let compressed = vx_formats::deflate::zlib_compress(&payload, 6);
            let req = Request {
                options: ZLIB | (7 << 1) | MEMORY_SOURCE,
                destination: std::ptr::null_mut(),
                _page_offset: 0,
                destination_size: size as u32,
                source: compressed.as_ptr().cast(),
                offset: 0,
                source_size: compressed.len() as u32,
                intermediate_size: size as u32,
                tag: 0,
                name: std::ptr::null(),
            };
            // Old path: fresh Vec allocation per request (`inflate_vec`).
            let t0 = Instant::now();
            let mut sum0 = 0usize;
            for _ in 0..iters {
                let v = inflate_vec(std::hint::black_box(&compressed), size).unwrap();
                sum0 += std::hint::black_box(v.len());
            }
            let old_us = t0.elapsed().as_secs_f64() * 1e6 / iters as f64;

            // New path: bounded TLS `PACKED_SCRATCH` reuse (`unpacked_source`).
            let _ = unpacked_source(&req, 7).unwrap();
            let t1 = Instant::now();
            let mut sum1 = 0usize;
            for _ in 0..iters {
                let v = unpacked_source(std::hint::black_box(&req), 7).unwrap();
                sum1 += std::hint::black_box(v.len());
            }
            let new_us = t1.elapsed().as_secs_f64() * 1e6 / iters as f64;
            assert_eq!(sum0, sum1);
            println!(
                "DSTORAGE packed_scratch {label}: fresh_vec={old_us:.2} us/req -> tls_scratch={new_us:.2} us/req ({:.2}x)",
                old_us / new_us
            );
        }
    }

    #[test]
    fn transient_win32_resource_errors_are_retried() {
        for code in [8, 14, 1450, 1451, 1452, 1453, 1455] {
            assert!(transient_read_error(&std::io::Error::from_raw_os_error(code)));
        }
        assert!(!transient_read_error(&std::io::Error::from_raw_os_error(2)));
        assert!(!transient_read_error(&std::io::Error::from_raw_os_error(5)));
    }

    #[test]
    fn file_zlib_zero_copy_first_hit_and_cache_second_hit_match_bytes() {
        use std::os::windows::fs::OpenOptionsExt;

        let expected: Vec<u8> = (0..32_768u32)
            .map(|i| ((i.wrapping_mul(43) ^ (i >> 5)) & 0xFF) as u8)
            .collect();
        let compressed = vx_formats::deflate::zlib_compress(&expected, 6);
        let mut archive = vec![0xEEu8; 513];
        archive.extend_from_slice(&compressed);
        archive.extend_from_slice(&[0x77u8; 128]);

        let dir = std::env::temp_dir().join("revive-dstorage-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{}-archive-stream.pak", std::process::id()));
        std::fs::write(&path, &archive).unwrap();

        let file = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .custom_flags(io::archive_file_flags())
            .open(&path)
            .unwrap();
        let source = Instance::create(
            Object::new("dstorage file", &FILE_VTABLE),
            File {
                file,
                id: None,
                generation: 0x55AA_1001,
            },
        );

        READ_SCRATCH.with(|c| *c.borrow_mut() = Vec::new());

        let (handle, ptr) = mip_handle_with_buffer(expected.len() as u64);
        let into = vx_gpu::mips::destination(ptr as usize, expected.len());
        let req = Request {
            options: ZLIB,
            destination: ptr.cast(),
            _page_offset: 0,
            destination_size: expected.len() as u32,
            source: source.cast_const(),
            offset: 513,
            source_size: compressed.len() as u32,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };

        // 1st hit (cold miss): bypasses `inflate_cache`, reads into registered IoRing
        // buffer (when available) and inflates zero-copy straight into `ptr`.
        for pass in 0..3 {
            // SAFETY: hold keeps `ptr[..expected.len()]` valid until `landed`.
            unsafe { std::ptr::write_bytes(ptr, 0, expected.len()) };
            assert!(matches!(execute(&req, Some(&into)), Ok(Served::Decoded)));
            let got = unsafe { std::slice::from_raw_parts(ptr, expected.len()) };
            assert_eq!(got, expected.as_slice(), "pass {pass} mismatch");
        }
        if io::is_registered_on_current_thread() {
            READ_SCRATCH.with(|c| {
                assert_eq!(
                    c.borrow().capacity(),
                    0,
                    "registered IoRing read must not allocate READ_SCRATCH"
                );
            });
        }

        vx_gpu::mips::landed(into, false);
        vx_gpu::mips::release(handle);
        release::<File>(source.cast());
        let _ = std::fs::remove_file(&path);
    }
}
