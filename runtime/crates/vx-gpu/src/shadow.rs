//! Host copies of title buffers (decision 0007, step 3 and "Copies of title
//! memory"). Title buffers are title memory, which the host GPU cannot
//! read, so a buffer a draw uses gets a persistent host buffer of its size
//! on first use (system memory shaders may also write), and the ranges each
//! submission reads (vertex, index and constant data, buffer views) are
//! brought up to date from title memory before it runs: the 64 KiB pages
//! the title wrote since they were last copied ([`crate::watch`]: write
//! watching, or read-only guards on physical-page views), all of it where
//! neither works. A title GPU address inside the buffer is the same offset
//! in its copy. Ranges shaders write go back to title memory after the
//! submission ([`Shadow::gpu_writes`]).
//!
//! Root views of the engine's size are taken exactly that far, whole
//! (`crate::rootsize`, `Shadow::take_exact`).
//! The rules about ranges shaders write are the same there.
//!
//! The copy-back of what shaders wrote runs on a thread of its own (the
//! relay), beside the submitting thread and outside the submission lock;
//! `crate::host::late` says what it does (it is off in the timing run;
//! what follows is not). So a copy keeps:
//!
//! - the ranges shaders may be writing are counted per submission
//!   ([`Flights`]): a range two flights declared stays closed to refreshes
//!   until both have been copied back;
//! - the merge of what the card wrote never stores into memory the card
//!   may be writing ([`merge_piece`]): what it learns goes into title
//!   memory and into the copy's reference (the snapshot, or the CPU's side
//!   of a copy in the card's memory), under that reference's lock. Into
//!   title memory it stores only the bytes the card changed: the title's
//!   threads may be writing the bytes between them ([`store_runs`]);
//! - what goes up to a copy in the card's memory is numbered
//!   ([`card_dirty`]), so that a merge can tell the title's bytes the card
//!   had not received from bytes the card wrote.
//!
//! The table of title buffers' lock, and the lock of the uploads waiting
//! ([`first_sends`]), protect what they hold; a host call that makes memory
//! is made with no such lock held, since the frame's threads wait for
//! them, and its result is stored under the lock with the entry looked up
//! again ([`lookup`], [`owned_upload`], `crate::staging`).
//!
//! shortcut: only the ranges draws are known to read are brought up to
//! date (vertex and index buffer views, constant buffers in tables, root
//! descriptors, buffer views in tables); buffers read through directly
//! indexed heaps keep what their first use copied.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use parking_lot::{Condvar, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

use smallvec::{SmallVec, smallvec};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::{HostList, host};
use crate::watch::PAGE;

pub(crate) mod cold_skip;

/// Per-page copied timestamps together with per-2 MiB chunk verification marks
/// (`cold_skip`), protected by one mutex so chunk-skipping adds zero extra lock
/// operations to [`Shadow::copy_stale`].
struct CopiedState {
    pages: Vec<u64>,
    verified: Vec<u64>,
}

impl std::ops::Deref for CopiedState {
    type Target = Vec<u64>;
    fn deref(&self) -> &Self::Target {
        &self.pages
    }
}

impl std::ops::DerefMut for CopiedState {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.pages
    }
}

/// Whether `copy_stale` skips 2 MiB chunks with unchanged journal marks
/// (`VICTORYX_COLD_SKIP=0` disables, `VICTORYX_COLD_SKIP=alt` alternates; on by default).
fn cold_skip() -> bool {
    match cold_skip::mode() {
        0 => false,
        1 => true,
        _ => {
            static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
            let on = (EPOCH.get_or_init(std::time::Instant::now).elapsed().as_secs() / 20)
                .is_multiple_of(2);
            static LAST: AtomicU8 = AtomicU8::new(2);
            if LAST.swap(u8::from(on), Ordering::Relaxed) != u8::from(on) {
                tracing::info!(
                    "refreshes pass over chunks with no write since from now (VICTORYX_COLD_SKIP=alt): {}",
                    if on {
                        "ON"
                    } else {
                        "off, every page looked at as usual"
                    }
                );
            }
            on
        }
    }
}

/// With [`cold_skip`], since start: pages looked at one by one, pages passed
/// over without walking.
static COLD_SKIP: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// A title buffer's host copy.
pub(crate) struct Shadow {
    pub(crate) buffer: ID3D12Resource,
    /// `buffer`'s bytes and creation flags, asked of the host once
    /// ([`Shadow::host_shape`]).
    host_shape: std::sync::OnceLock<(u64, windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS)>,
    data: *mut u8,
    gpu: u64,
    /// Cached `buffer.GetGPUVirtualAddress()` so callers compute offsets into
    /// `buffer` without a per-bind COM virtual call.
    buffer_gpu: u64,
    /// Where the title buffer starts and how long it is.
    start: u64,
    len: u64,
    /// Per page of title memory from `start`'s on: the write-watch asking
    /// after which it was last copied (0: never), plus per-2 MiB chunk marks.
    copied: Mutex<CopiedState>,
    /// Whether the memory is write-watched: unknown, yes, no.
    watched: AtomicU8,
    /// Ranges shaders of a submission not yet copied back may be writing:
    /// title memory there is older than the copy.
    pending: Mutex<Pending>,
    /// How many submissions not yet copied back declared each range of `pending` ([`Flights`]). Locked inside `pending`'s
    /// lock.
    flights: Mutex<Flights>,
    /// The copy's bytes before the submission ran, for the ranges its
    /// shaders write (`pending`), each at its offset in the copy: what the
    /// GPU wrote differs. Room for the whole copy; only those ranges' bytes
    /// are set (and read).
    before: Mutex<Option<Vec<u8>>>,
    /// When the copy was last asked for (`crate::host::moment`): a window
    /// outside buffers nothing asked for in a while, and nothing holds, is
    /// let go ([`let_go_idle`]).
    used: AtomicU64,
    /// The lowest and highest title address asked for in the copy (a
    /// window is 4 MiB whatever was asked: measured for the memory line).
    asked: [AtomicU64; 2],
    /// Asks for the copy that gave no length (root views: they read from
    /// their address to the copy's end, whatever lies there).
    unsized_asks: AtomicU64,
    /// A number no other copy has had. Its address is no name for a copy:
    /// one let go and another made may share it.
    id: u64,
    /// With [`cards`], for a big title buffer: `buffer` is in the card's
    /// own memory, and this is the rest of the copy.
    card: Option<Card>,
    /// The frame a title buffer's copy was last asked for in (for the
    /// count of small copies asked for per frame, [`SMALL`]).
    seen: AtomicU64,
    /// Last frame in which this copy was whole-refreshed by the heap-buffers
    /// pass when unwatched (`u64::MAX`: never). Replaces the unbounded global
    /// `WHOLE` mutex map in `draw.rs`.
    last_whole_frame: AtomicU64,
    /// A window of title memory outside buffers, not a title buffer's copy.
    window: bool,
    /// `buffer` is in the card's memory and `data` maps it there
    /// (write-combined, over the bus): the CPU writes it and must not read
    /// it ([`WINDOW_MAPPED_MOST`]).
    mapped: bool,
    /// The memory is the GPU's
    /// ([`Shadow::owned`]). `buffer` is in the card's memory and the only
    /// holder of the bytes; `data` is null and nothing is copied either way.
    owned: bool,
    /// Of such a copy: a buffer of the write-combined heap the GPU owns from
    /// its creation to its release (`crate::wcheap`), not the alias pool.
    taken: bool,
    /// Of such a copy: a buffer of pieces (`crate::pieces`), over the
    /// pieces' addresses of its slots, not a title buffer's.
    pieces: bool,
    /// Of such a copy: the title's graphics heap fed in the card's memory
    /// (`crate::heapfeed`, [`Shadow::fed_copy`]). Shaped as the copy of
    /// memory the GPU owns, but its truth is title memory, whose bytes go
    /// up to it at its making and at each range the title announces
    /// written; what shaders write stays in it.
    fed: bool,
    /// Of the fed heap: the host heap `buffer` is placed over, for buffers
    /// of the same bytes on another element grid ([`Shadow::on_element`]).
    lines: Option<Lines>,
    /// Of such a copy: a buffer object the CPU writes and the GPU only
    /// reads (`crate::bufobj`). Shaped as the copy of memory the GPU owns,
    /// but its truth is title memory, whose bytes go up to it at its first
    /// use and at each close of a write lock on it.
    uploaded: Option<Arc<crate::bufobj::Object>>,
    /// Of such a copy, once a close sent it up whole: per 4 KiB page from its start, the
    /// fingerprint of the bytes last sent up ([`fingerprint`]), so that a later close sends only
    /// the pages that changed ([`owned_upload`]). An object written once before its first use
    /// (most) keeps none. Held by a close from its read to its queue, so closes of one object
    /// queue in turn.
    sent: Mutex<Option<Vec<[u64; 4]>>>,
    /// Of a taken buffer's copy: a readback object (`crate::copyback`),
    /// whose ranges the lists declare written are copied back into title
    /// memory behind their submission.
    readback: Option<Arc<crate::copyback::readbacks::Readback>>,
    /// What the copy holds of final ranges (streamed chunks, the
    /// write-combined heap's buffers), and at which generation
    /// (`crate::finals`).
    held: crate::finals::Held,
    /// Its place in a heap shared with other copies (`crate::ownedslab`).
    slab: Option<crate::ownedslab::Placed>,
    /// Actual allocated host buffer width in bytes (`>= len`; exact for
    /// tight-aligned placed buffers as well as 64 KiB committed/pooled buffers).
    room_width: u64,
    /// Of a buffer object's or a taken buffer's copy on a UMA host
    /// (`crate::host::wb_uploads`) or a discrete card with a resizable BAR
    /// (`crate::host::rebar_direct_uploads`), read once, when it was made:
    /// `buffer` is CPU-mapped for good at `data` and title memory's bytes are
    /// written into it directly, not uploaded through the copy queue. Kept
    /// with the copy, so it is written as what it was made.
    direct: Direct,
    /// Serializes direct writes to the copy ([`direct_object_upload`],
    /// [`direct_taken_upload`]) from threads closing locks at once. Holds,
    /// of a buffer object's copy the CPU must not read
    /// ([`Direct::GpuUpload`]), its [`Mirror`].
    direct_lock: Mutex<Option<Mirror>>,
    /// Of a direct buffer object's copy: the write-watch asking after which
    /// all of it was last brought up to date with no write lock open (0:
    /// never), so the next update diff-copies only pages written since
    /// ([`direct_object_upload`]).
    direct_watch_since: AtomicU64,
    /// Of a direct copy on a discrete card: its bytes' part of
    /// [`REBAR_MOST`], given back when the copy is dropped.
    _rebar: Option<RebarLease>,
}

/// The bytes a direct buffer object's copy in `GPU_UPLOAD` memory holds,
/// kept in the PC's memory: what a close compares title memory with, since
/// reading the copy itself over the bus is far too slow. Always equal to the
/// copy, byte for byte: only the CPU writes a buffer object (it leaves the
/// class otherwise, `crate::bufobj::Leave`), and every write to the copy is
/// made from here ([`diff_copy_wc_mirrored`], [`mirrored_fill`]).
///
/// A taken buffer's copy has none: shaders write that copy in place
/// (`crate::wcheap`) and title memory never holds what they wrote, so no
/// bytes kept here would say what is on the card ([`direct_taken_upload`]).
type Mirror = Box<[u8]>;

/// The most bytes alive of direct copies in the card's memory over a
/// resizable BAR ([`RebarLease`]), each counted on 64 KiB; one past it is
/// made and uploaded as without them. Bounds what they take of the card (the
/// heaps they share, `crate::copyheaps`, hold a little more) and the PC's
/// memory of their [`Mirror`]s.
const REBAR_MOST: u64 = 256 << 20;

/// Bytes alive of the copies [`REBAR_MOST`] bounds.
static REBAR_BYTES: AtomicU64 = AtomicU64::new(0);

/// A direct copy's bytes, counted in `live` until dropped.
struct RebarLease {
    live: &'static AtomicU64,
    bytes: u64,
}

impl RebarLease {
    /// `bytes` of the room under `most` in `live`, if they fit and
    /// `may_place` allows them.
    fn take(
        live: &'static AtomicU64,
        most: u64,
        bytes: u64,
        may_place: impl FnOnce() -> bool,
    ) -> Result<Self, CopyRefusal> {
        reserve_copy(live, most, bytes, |_| may_place())?;
        Ok(Self { live, bytes })
    }
}

impl Drop for RebarLease {
    fn drop(&mut self) {
        self.live.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

/// How a copy's CPU mapping is written directly ([`Shadow::direct`]).
/// Ported from neon-agi/tequila `3b383a4`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direct {
    /// Not: it goes up through the copy queue (`owned_upload`).
    No,
    /// `CUSTOM` write-back `L0` memory: the CPU reads it at full speed, so
    /// only changed bytes are written ([`diff_copy_wb`]).
    WbL0,
    /// `GPU_UPLOAD` memory, write-combined: the CPU must not read it. A
    /// buffer object's is written where title memory differs from its
    /// [`Mirror`] ([`diff_copy_wc_mirrored`]), a taken buffer's whole.
    GpuUpload,
}

/// The host heap a copy's buffer is placed in, from [`LEAD`] to its end,
/// and the buffers placed in it from another 64 KiB line on
/// ([`Shadow::on_element`]).
struct Lines {
    heap: windows::Win32::Graphics::Direct3D12::ID3D12Heap,
    /// The copy's buffer's bytes; the heap has [`LEAD`] more below them.
    bytes: u64,
    /// By the heap byte it starts at: the buffer from there to the heap's
    /// end. Made at the first view that needs it and kept while the copy
    /// stands.
    made: Mutex<Vec<(u64, ID3D12Resource)>>,
}

/// Bytes of a fed heap's host heap below its copy's buffer: two 64 KiB
/// lines, from which buffers start before the copy, for typed views in
/// its first lines off the copy's element grid (12-byte elements move
/// 4 bytes a line, so two lines below reach every dword) ([`grid_start`]).
const LEAD: u64 = 2 << 16;

/// For a view `offset` bytes into a copy placed `lead` bytes into its host
/// heap, with elements of `element` bytes: the heap byte, on a 64 KiB line
/// and not the copy's own first byte, from which a buffer has the view's
/// first byte a whole number of elements in. Lines above the copy's start
/// are tried before those below it, nearest first. `None` if no line up to
/// the view's byte has it, or `element` is 0.
fn grid_start(offset: u64, element: u64, lead: u64) -> Option<u64> {
    const LINE: u64 = 1 << 16;
    if element == 0 {
        return None;
    }
    let at = lead.checked_add(offset)?;
    // The grid repeats within `element` lines either way.
    let above = (1..element).map(|k| lead + k * LINE);
    let below = (1..element).filter_map(|k| lead.checked_sub(k * LINE));
    above.chain(below).find(|&from| from <= at && (at - from).is_multiple_of(element))
}

/// What a copy in the card's memory ([`cards`]) has beside the buffer
/// shaders see.
struct Card {
    /// The CPU's side, in the PC's memory: what `data` maps. Title memory
    /// is copied into it as into any copy, and what changed in it goes to
    /// the card's side before the next submission.
    staging: ID3D12Resource,
    /// The card side's bytes as they were when the submission's shaders
    /// started, in the card's memory too: made when shader writes are
    /// first declared for the copy, and compared with the card's side, on
    /// the card, after each submission that declares some.
    before: Mutex<Option<ID3D12Resource>>,
    /// Offsets of the copy whose bytes changed on the CPU's side and have
    /// not gone to the card's side yet.
    dirty: Mutex<Vec<(usize, usize)>>,
    /// The offsets that went from `dirty` to the card's side, each with the number of the send that took it
    /// ([`card_dirty`]), kept until a fetch sent after it has been merged.
    /// Locked inside `dirty`'s lock.
    sent: Mutex<Vec<(usize, usize, u64)>>,
    /// The buffers' bytes (the title buffer's, rounded up to 64 KiB).
    size: u64,
}

/// Small title buffers' copies (under [`CARD_LEAST`]), alive
/// (they stay in the PC's memory). Then, since the frame-rate line that
/// last logged them (it takes them): 1/2 copies asked for (bound, or brought
/// up to date) in the card's memory and in the PC's only.
pub(crate) static SMALL: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Since the last frame line, why `Shadow::merge_under_writes` asked for
/// a settle: the copy not write-watched, the journal could not say what
/// the title wrote, no snapshot, more changed runs than a submission
/// takes for copies in the card's memory.
pub(crate) static MERGE_SETTLES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The host copies of big title buffers are in the card's own memory
/// (since one run showed it holds: the BVH skinning list went from 50.5 to
/// 4.5 ms on the card).
///
/// Every host copy was a buffer in the PC's memory that the card reads
/// and writes over the bus, so that our code can fill it and compare it.
/// The title's shaders read almost all their buffer data from a few big
/// title buffers (in the gameplay frame of one run, 190-330 MB of distinct
/// ranges of the 174 MB heap per list against 0-13 MB elsewhere), and a
/// skinning dispatch of ONE group of 32 threads took 1.8 ms on the card:
/// the time of some 170 loads one after the other, not of the
/// arithmetic.
///
/// A title buffer of [`CARD_LEAST`] bytes or more has two
/// sides. Shaders see `Shadow::buffer`, in the card's memory. The CPU's
/// side (`Card::staging`, what `Shadow::data` maps) takes title memory as
/// before, and the ranges that changed in it are copied to the card's side
/// before each submission (`Host::card_before`). What shaders wrote is
/// found on the card: after the submission's lists a compute pass of ours
/// compares each declared range, by 64 KiB piece, with the card side's
/// bytes from before (`Card::before`), and only the pieces that differ are
/// fetched and merged into title memory, byte by byte as
/// [`Shadow::copy_back_with`] does (`Host::card_back`, [`Shadow::card_merge`]).
/// No snapshot is taken and nothing is compared on the CPU for such a copy.
///
/// What it assumes: shaders write a copy only in
/// ranges declared as written. A write outside them is seen by later
/// shaders, as before, and goes back to the title the next time a declared
/// range holds its piece (before: never).
///
/// The smallest title buffer whose copy goes to the card's memory, in
/// bytes. One run's gameplay has ten title buffers of 16 MiB or more, 494
/// MB, and 1,650 MB of the card's budget free. From 1 MiB up and 1,024 MB
/// in all ([`CARD_MOST`]; it was 16 and 512): the shader writes of the
/// smaller buffers are then found by the card's hashes too, and with that
/// the first room's walls were drawn in every run.
const CARD_LEAST: u64 = 1 << 20;
/// The most bytes of copies in the card's memory (their "before" twins not
/// counted: a copy shaders write takes its size twice).
const CARD_MOST: u64 = 1024 << 20;

/// Bytes alive of copies' card sides, and of their "before" twins.
static CARD_BYTES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// batch B5: since the last [`makers_line`], bytes of copies [`card_for`]
/// left in the PC's memory for want of room: by [`CARD_MOST`], by the
/// layer's budget of the card (`crate::cardmem::may_place`), and below the
/// host RAM floor (`crate::host::host_ram_ok`). Measured before either
/// bound is moved.
static CARD_REFUSED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The copies in the card's memory.
static CARDED: Mutex<Vec<std::sync::Weak<Shadow>>> = Mutex::new(Vec::new());

/// Since the last frame line: bytes copied to card sides and the ranges
/// they were; pieces compared on the card, pieces fetched and their
/// bytes; the waits for the card the fetches added and their microseconds.
pub(crate) static CARD_STATS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// [`CARD_STATS`], taken; then the copies in the card's memory, their
/// bytes and their "before" twins' bytes.
pub(crate) fn card_stats() -> [u64; 10] {
    let mut out = [0u64; 10];
    for (i, stat) in CARD_STATS.iter().enumerate() {
        out[i] = stat.swap(0, Ordering::Relaxed);
    }
    out[7] = CARDED.lock().iter().filter(|w| w.strong_count() > 0).count() as u64;
    out[8] = CARD_BYTES[0].load(Ordering::Relaxed);
    out[9] = CARD_BYTES[1].load(Ordering::Relaxed);
    out
}

/// The bytes of the hashes kept on the card for a copy of `size` bytes: 16
/// for each 64 KiB piece (a copy that does not start on a piece boundary
/// has one piece more).
pub(crate) fn card_hash_bytes(size: u64) -> u64 {
    (size / PIECE as u64 + 2) * 16
}

/// Indices in [`CARD_REFUSED`] for the two memory limits.
#[derive(Debug, PartialEq, Eq)]
enum CopyRefusal {
    LocalCap = 0,
    CardBudget = 1,
}

/// Take the pool's room first. A successful card budget charge lasts until
/// the next sample, so it must never be made for a copy the pool refuses.
fn reserve_copy(
    live: &AtomicU64,
    cap: u64,
    size: u64,
    may_place: impl FnOnce(u64) -> bool,
) -> Result<(), CopyRefusal> {
    live.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
        used.checked_add(size).filter(|&next| next <= cap)
    })
    .map_err(|_| CopyRefusal::LocalCap)?;
    if !may_place(size) {
        live.fetch_sub(size, Ordering::Relaxed);
        return Err(CopyRefusal::CardBudget);
    }
    Ok(())
}

/// A buffer of `size` bytes in the card's memory for a title buffer's
/// copy, if the copy is to be there: the size is at least [`CARD_LEAST`]
/// and below 1 GiB (the compare counts in 32 bits), and the
/// host has what it takes (`Host::card_ready`).
fn card_for(size: u64) -> Option<ID3D12Resource> {
    let (least, most) = (CARD_LEAST, CARD_MOST);
    if size < least || size >= 1 << 30 {
        return None;
    }
    let host = host()?;
    if !host.card_ready() {
        return None;
    }
    // Below the host RAM floor (Kelvaroq 0091/0099, ported) a new card
    // copy is not made either: the copy stays on the host. Uploads that
    // return host memory are never gated on this.
    if !crate::host::host_ram_ok() {
        CARD_REFUSED[2].fetch_add(size, Ordering::Relaxed);
        return None;
    }
    if let Err(why) = reserve_copy(&CARD_BYTES[0], most, size, crate::cardmem::may_place) {
        CARD_REFUSED[why as usize].fetch_add(size, Ordering::Relaxed);
        return None;
    }
    let buffer = host.uav_buffer(crate::hostmem::Pool::Copies, size);
    if buffer.is_none() {
        CARD_BYTES[0].fetch_sub(size, Ordering::Relaxed);
    }
    buffer
}

/// The most bytes of windows outside buffers whose copies are buffers in
/// the card's memory that the CPU maps (a GPU upload heap: write-combined
/// over the large BAR): 4,096 MB.
///
/// Windows hold what draws and dispatches read from the title's own
/// allocator (root views, vertices, indices, views of memory): one run had
/// 1,452 of them alive, 5,976 MB, every one in the PC's memory, so every
/// such read crossed the bus (the walks' page directory, in that memory,
/// cost the walks 71 ms a frame against 12 in the card's). A mapped window
/// is one buffer: the refresh copies title memory into it as before, the
/// stores going over the bus as the card's copies do now ("sent up"), and
/// shaders read it in the card's memory. Nothing is staged, hashed or sent.
///
/// What it needs is that the CPU never reads the copy: the refresh writes
/// it, and the paths that read a copy are those for shader writes (the
/// snapshot before a submission, the compare and copy-back after), which
/// windows do not take (that run: "0.0 MB compared in 0 ranges of windows outside
/// buffers"; counted on the memory line if one does: it works, slowly),
/// and diagnostics.
///
/// A window is mapped while the bytes are under this number and the card
/// has room by the layer's budget, as for title buffers (`card_for`).
const WINDOW_MAPPED_MOST: u64 = 4096 << 20;

/// Mapped windows ([`WINDOW_MAPPED_MOST`]): bytes alive, windows made,
/// windows left in the PC's memory for room, and declarations of shader
/// writes to them (each makes the CPU read the copy over the bus).
pub(crate) static MAPPED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Bytes the CPU read from copies mapped in the card's memory (`data` of a
/// copy with `mapped`, write-combined over the bus) since the last
/// frame-rate line, by caller: a snapshot of a declared range (0), the
/// compare of the relay's landing and of a waited-for submission (1,
/// `find_all`), unused (2), the relay's merge (3), diagnostics (4:
/// `cpu_side`).
pub(crate) static MAPPED_READ: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// Counts `bytes` read by the CPU from a mapped copy, for `caller` of
/// [`MAPPED_READ`].
fn mapped_read(caller: usize, bytes: usize) {
    MAPPED_READ[caller].fetch_add(bytes as u64, Ordering::Relaxed);
}

/// What can lose or spoil bytes shaders wrote between their submission
/// and its landing, counted since the last frame-rate line (each also said
/// in a warning, the first few times):
///
/// 0. a declared range released (no longer closed to refreshes, its
///    snapshot free to be given back or taken again) by a landing flight
///    while another flight still in the air declared it too
///    (`crate::host`'s landing);
/// 1. a range a landing flight would have released twice, once as a range
///    its shaders write and once as a range its card copies write (it is
///    released once);
/// 2. a snapshot given back with parts still noted for
///    [`take_snapshots`] (they would be copied into memory handed to
///    another copy, and the range compared with nothing);
/// 3. unused;
/// 4. a landing's compare or merge of a declared range of a copy in the
///    PC's memory that found no snapshot: what shaders wrote there is not
///    put back;
/// 5. pieces a landing's merge left because title memory was not there
///    (for a copy in the card's memory: its CPU side took the card's bytes
///    and title memory did not);
/// 6. snapshot parts taken by [`take_snapshots`] (for scale);
/// 7. 4 KiB pieces of our writes into title memory
///    (`crate::host::write_mapped`) that failed: a page not there, or one
///    guarded again between its opening and the write
///    (`crate::watch::our_write`).
pub(crate) static RACE: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// Counts one of [`RACE`]'s kinds and, the first eight times of each,
/// says it with `what`.
pub(crate) fn race(kind: usize, what: impl FnOnce() -> String) {
    let n = RACE[kind].fetch_add(1, Ordering::Relaxed);
    static SAID: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
    if kind != 6 && SAID[kind].fetch_add(1, Ordering::Relaxed) < 8 {
        tracing::warn!(kind, count = n + 1, "shader-written bytes at risk: {}", what());
    }
}

/// A buffer of `size` bytes in the card's memory that the CPU maps, for a
/// window, if it is to be there ([`WINDOW_MAPPED_MOST`]).
fn window_mapped_for(size: u64) -> Option<(ID3D12Resource, *mut u8)> {
    let host = host()?;
    if !host.card_mapped_available() {
        return None;
    }
    if reserve_copy(&MAPPED[0], WINDOW_MAPPED_MOST, size, crate::cardmem::may_place).is_err() {
        MAPPED[2].fetch_add(1, Ordering::Relaxed);
        return None;
    }
    let made = host.card_mapped_buffer_as(crate::hostmem::Pool::Copies, size, true);
    if made.is_none() {
        MAPPED[0].fetch_sub(size, Ordering::Relaxed);
    } else {
        MAPPED[1].fetch_add(1, Ordering::Relaxed);
    }
    made
}

/// The copies in the card's memory whose CPU side changed since they were
/// last asked: each with the changed offsets, in order and joined where
/// they touch. The ranges are taken: the caller copies them to the card's
/// side (`Host::card_before`).
///
/// `sent_as` is the number of the send that takes them
/// (`crate::host`'s order of the queue): each range is noted with it, in
/// the same lock that took it, so that a merge of pieces fetched before
/// that send knows the card did not hold these bytes yet
/// ([`Shadow::card_merge_relay`]). Notes of sends that every fetch still to
/// be merged came after are dropped.
pub(crate) fn card_dirty(sent_as: u64) -> Vec<(Arc<Shadow>, Vec<(usize, usize)>)> {
    let mut out = Vec::new();
    let mut carded = CARDED.lock();
    let fetched = RELAY_FETCHED.load(Ordering::Acquire);
    carded.retain(|weak| {
        let Some(shadow) = weak.upgrade() else {
            return false;
        };
        let ranges = shadow
            .card
            .as_ref()
            .map(|c| {
                let mut dirty = c.dirty.lock();
                let ranges = std::mem::take(&mut *dirty);
                let mut sent = c.sent.lock();
                sent.retain(|s| s.2 > fetched);
                sent.extend(ranges.iter().map(|&(a, b)| (a, b, sent_as)));
                ranges
            })
            .unwrap_or_default();
        if !ranges.is_empty() {
            out.push((shadow, joined(ranges)));
        }
        true
    });
    out
}

type SmallRanges = SmallVec<[(usize, usize); 8]>;

/// Ranges in order, those that overlap or touch as one (stack-allocated for <= 8 ranges).
fn joined_small(mut ranges: SmallRanges) -> SmallRanges {
    ranges.sort_unstable();
    let mut out = SmallRanges::new();
    for (from, to) in ranges {
        match out.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ => out.push((from, to)),
        }
    }
    out
}

/// Appends `[from, to)` without the sorted ranges of `skip_sorted` into `out`.
fn outside_sorted_into(from: usize, to: usize, skip_sorted: &[(usize, usize)], out: &mut SmallRanges) {
    let mut at = from;
    for &(a, b) in skip_sorted {
        if b <= at {
            continue;
        }
        if a >= to {
            break;
        }
        if a > at {
            out.push((at, a));
        }
        at = at.max(b);
    }
    if at < to {
        out.push((at, to));
    }
}

/// Ranges in order, those that overlap or touch as one.
pub(crate) fn joined(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (from, to) in ranges {
        match out.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ => out.push((from, to)),
        }
    }
    out
}

/// A declared range of a copy in the card's memory, as the compare on the
/// card takes it: its offsets in the copy, its first 64 KiB piece (pieces
/// are cut at multiples of 64 KiB of title memory; piece 0 holds offset
/// 0), how many pieces hold it, and where the copy starts in piece 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CardSpan {
    pub(crate) from: u32,
    pub(crate) to: u32,
    pub(crate) first: u32,
    pub(crate) pieces: u32,
    pub(crate) skew: u32,
}

/// [`CardSpan`] for offsets `[from, to)` (`from < to`) of a copy of title
/// memory from `start` on.
fn card_span_of(start: usize, from: usize, to: usize) -> CardSpan {
    let pieces = pieces_of(start, from, to);
    CardSpan {
        from: from as u32,
        to: to as u32,
        first: pieces.start as u32,
        pieces: pieces.len() as u32,
        skew: (start % PIECE) as u32,
    }
}

/// The offsets of piece `i` of `span` that lie in the span, for a copy of
/// `len` bytes of title memory from `start` on: what is fetched and merged
/// of a piece the compare found differing.
fn card_piece_of(start: usize, len: usize, span: &CardSpan, i: u32) -> (usize, usize) {
    let (lo, hi) = piece_at(start, len, (span.first + i) as usize);
    (lo.max(span.from as usize), hi.min(span.to as usize))
}

/// The submission being prepared (its number among those started): what
/// [`Shadow::writing`] counts a declared range for ([`Flights`]).
static PREPARED: AtomicU64 = AtomicU64::new(0);

/// A submission's preparing begins (`crate::host`, under the submission
/// lock).
pub(crate) fn preparing(number: u64) {
    PREPARED.store(number, Ordering::Relaxed);
}

/// The number of the last send of changed ranges to the
/// card (`crate::host`'s order of the queue) that every fetch still to be
/// merged came after. Notes of sends up to it are of no use any more.
static RELAY_FETCHED: AtomicU64 = AtomicU64::new(0);

/// A fetch sent after send `number` is the oldest one that may still be
/// merged ([`RELAY_FETCHED`]).
pub(crate) fn relay_fetched(number: u64) {
    RELAY_FETCHED.fetch_max(number, Ordering::AcqRel);
}

/// How many submissions that are not copied back yet declared each range shaders may be writing (range, count, the last
/// submission that declared it).
///
/// Without it a range declared by two flights was one entry, and the end
/// of the first flight's copy-back removed it while the second was still
/// writing: the next refresh would have put title bytes over what the
/// second flight's shaders were writing.
///
/// A map by range (one run: a list searched from the start at each of the
/// 6,900 declarations a frame, with every flight in the air holding its
/// ranges once the settles were gone).
/// A copy's ranges shaders may be writing ([`Shadow::writing`]), in the
/// order declared, with a set of them: whether a range is there already is
/// asked at every declaration (6,900 a frame in that run), and a list of the
/// ranges of every flight in the air was searched from the start each
/// time.
///
/// `closed` holds the ranges declared only by [`Shadow::closing`]: closed
/// to refreshes and with no snapshot (nothing of them is put back).
#[derive(Default)]
struct Pending {
    list: Vec<(usize, usize)>,
    set: crate::host::FastSet<(usize, usize)>,
    closed: crate::host::FastSet<(usize, usize)>,
}

impl Pending {
    fn contains(&self, range: &(usize, usize)) -> bool {
        self.set.contains(range)
    }

    fn push(&mut self, range: (usize, usize)) {
        if self.set.insert(range) {
            self.list.push(range);
        }
    }

    fn retain(&mut self, mut keep: impl FnMut(&(usize, usize)) -> bool) {
        let (set, closed) = (&mut self.set, &mut self.closed);
        self.list.retain(|r| {
            let kept = keep(r);
            if !kept {
                set.remove(r);
                closed.remove(r);
            }
            kept
        });
    }

    /// Whether `range` is declared only as closed ([`Shadow::closing`]).
    fn closed(&self, range: &(usize, usize)) -> bool {
        !self.closed.is_empty() && self.closed.contains(range)
    }
}

impl std::ops::Deref for Pending {
    type Target = [(usize, usize)];
    fn deref(&self) -> &[(usize, usize)] {
        &self.list
    }
}

#[derive(Default)]
struct Flights(crate::host::FastMap<(usize, usize), (u32, u64)>);

impl Flights {
    /// Submission `number` declares `range`: counted once for it, however
    /// often it declares it.
    fn declare(&mut self, range: (usize, usize), number: u64) {
        let f = self.0.entry(range).or_insert((0, 0));
        if f.0 == 0 || f.1 != number {
            f.0 += 1;
            f.1 = number;
        }
    }

    /// One submission that declared `ranges` (each once) is copied back:
    /// the ranges no other submission still holds.
    fn done(&mut self, ranges: &[(usize, usize)]) -> Vec<(usize, usize)> {
        let mut free = Vec::new();
        for range in ranges {
            match self.0.get_mut(range) {
                Some(f) => {
                    f.0 = f.0.saturating_sub(1);
                    if f.0 == 0 {
                        self.0.remove(range);
                        free.push(*range);
                    }
                }
                // Not counted (declared before anything counted): free.
                None => free.push(*range),
            }
        }
        free
    }
}

/// The merge of what the card wrote in a stretch of a copy. `now` is what
/// the card's memory holds there, read once; `was` is the copy's reference
/// for the stretch (its snapshot, or the CPU's side of a copy in the card's
/// memory): what the card's memory held when it was last looked at;
/// `title` is title memory as just read. Every byte the card changed
/// (`now` differs from `was`) goes into `title`; every other byte of
/// `title` keeps what was read, so a byte the title wrote and the card did
/// not keeps the title's value. The runs of changed bytes that title memory
/// did not already hold are added to `runs`, as (offset in the stretch plus
/// `at`, bytes): those, and only those, are stored into title memory
/// ([`store_runs`]). A byte between them is not stored, not even with the
/// value just read: a title thread may write it between the read and the
/// store, and nothing excludes it (title writes to write-watched memory
/// fault nowhere), so the store would undo the title's write.
///
/// Nothing is stored into `now`'s source here, and the relay's callers
/// store nothing there: the card may be writing it for a later flight at
/// this moment, and a store there, even of the value just read, could undo
/// that write. Each caller sets the reference itself. (The merge of a
/// waited-for submission stores the merged stretch back into the copy.)
fn merge_piece(now: &[u8], was: &[u8], title: &mut [u8], at: usize, runs: &mut Vec<(usize, usize)>) {
    for (a, n) in changed_runs(now, was) {
        let (card, title) = (&now[a..a + n], &mut title[a..a + n]);
        if title != card {
            title.copy_from_slice(card);
            runs.push((at + a, n));
        }
    }
}

/// Stores the runs of a merge ([`merge_piece`]) into title memory: `runs`
/// are (offset, bytes) in `bytes`, whose offset 0 is title address `start`,
/// in order. One [`crate::watch::our_write`] over the runs' cover, from the
/// first run's first byte to the last run's last: the notices of a layer
/// write (final ranges, buffer objects, the title's textures, the fed heap)
/// and the opening of the guarded blocks are made once for the cover, under
/// one hold of the guards' lock, and the runs are written one by one
/// inside it. The notices over the cover are more than was stored, never
/// less: each only makes its consumer take title memory again. The bytes
/// between runs are not written, so the kernel's write watch marks only
/// the pages of runs; a title write between them marks its own.
///
/// What it costs: one kernel write (`crate::host::write_mapped`) per run,
/// all of them inside the one hold of the guards' lock, which a title
/// write to a guarded block anywhere waits for. A stretch of values the
/// card changed in some bytes and not others (floats whose high byte
/// stays) is a run every few bytes ([`STORED`] counts them). The bytes
/// stored.
fn store_runs(start: usize, bytes: &[u8], runs: &[(usize, usize)]) -> usize {
    let (Some(&(first, _)), Some(&(last, n))) = (runs.first(), runs.last()) else {
        return 0;
    };
    let span_start = start + first;
    let span_len = last + n - first;
    // Install `safecopy`'s VEH backstop and hold off concurrent remaps BEFORE
    // `watch::our_write` may acquire `GUARDS`.
    crate::safecopy::ensure_installed();
    let in_heap = crate::regions::in_committed_heap(span_start, span_len);
    let _reading = (!in_heap).then(|| crate::watch::title_memory_reading_now(span_start, span_len)).flatten();
    crate::watch::our_write(span_start, span_len, || {
        if in_heap {
            // Committed title heap: always PAGE_READWRITE and never remapped.
            for &(a, n) in runs {
                // SAFETY: `bytes[a..a + n]` is a valid slice and `[start + a, start + a + n)`
                // lies inside a committed writable title heap.
                unsafe {
                    std::ptr::copy_nonoverlapping(bytes[a..a + n].as_ptr(), (start + a) as *mut u8, n);
                }
            }
        } else if _reading.is_some() {
            // View memory whose guards `our_write` just opened while remaps are held off:
            // write in place via VEH-protected `rep movsb` (~5 ns/run instead of a kernel
            // `NtWriteVirtualMemory` syscall per run), falling back to `write_mapped` on any
            // unexpected unmapped/read-only page.
            for &(a, n) in runs {
                let dst = (start + a) as *mut u8;
                let src = bytes[a..a + n].as_ptr();
                if !crate::safecopy::write_in_place(dst, src, n) {
                    crate::host::write_mapped(dst, src, n);
                }
            }
        } else {
            for &(a, n) in runs {
                crate::host::write_mapped((start + a) as *mut u8, bytes[a..a + n].as_ptr(), n);
            }
        }
    });
    let stored: usize = runs.iter().map(|&(_, n)| n).sum();
    #[cfg(feature = "diagnostics")]
    for (count, v) in STORED.iter().zip([1, runs.len(), span_len, stored]) {
        count.fetch_add(v as u64, Ordering::Relaxed);
    }
    stored
}

/// Diagnostics, since the last frame-rate line, of [`store_runs`]: stores,
/// their runs, the bytes from each store's first run to its last, and the
/// bytes stored ([`back_line`] says them).
#[cfg(feature = "diagnostics")]
static STORED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// `[from, to)` without the ranges of `skip`, in order.
pub(crate) fn outside(from: usize, to: usize, mut skip: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    skip.sort_unstable();
    let mut out = Vec::new();
    let mut at = from;
    for (a, b) in skip {
        if b <= at {
            continue;
        }
        if a >= to {
            break;
        }
        if a > at {
            out.push((at, a));
        }
        at = at.max(b);
    }
    if at < to {
        out.push((at, to));
    }
    out
}

/// Snapshot memory kept for reuse (already touched, so no page faults).
static POOL: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());

/// An empty buffer with room for `n` bytes, from the pool if it has one
/// of about that size: a small copy's snapshot took the 174 MB buffer kept
/// for the big heap's, which then got another, until eight of them were
/// reserved (1.4 GB in one run).
fn pooled(n: usize) -> Vec<u8> {
    let mut pool = POOL.lock();
    let most = n.saturating_mul(4).max(1 << 20);
    let fit = pool
        .iter()
        .enumerate()
        .filter(|(_, v)| v.capacity() >= n && v.capacity() <= most)
        .min_by_key(|(_, v)| v.capacity())
        .map(|(i, _)| i);
    let mut v = match fit {
        Some(i) => pool.swap_remove(i),
        None => Vec::with_capacity(n),
    };
    v.clear();
    v
}

/// Maximum total capacity (64 MiB) and single-buffer ceiling retained in [`POOL`].
const SNAPSHOT_POOL_KEPT: usize = 64 << 20;

/// Returns a snapshot buffer to the pool: refuses zero-capacity buffers and
/// single buffers larger than [`SNAPSHOT_POOL_KEPT`], keeps at most 8 buffers
/// totaling at most [`SNAPSHOT_POOL_KEPT`] bytes, and drops evictions outside
/// [`POOL`]'s lock.
fn give_back(v: Vec<u8>) {
    if v.capacity() == 0 || v.capacity() > SNAPSHOT_POOL_KEPT {
        return;
    }
    let dropped = {
        let mut pool = POOL.lock();
        pool.push(v);
        pool.sort_by_key(|v| std::cmp::Reverse(v.capacity()));
        let mut dropped = if pool.len() > 8 {
            pool.drain(8..).collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let mut total = 0usize;
        let mut i = 0;
        while i < pool.len() {
            let next = total.saturating_add(pool[i].capacity());
            if next <= SNAPSHOT_POOL_KEPT {
                total = next;
                i += 1;
            } else {
                dropped.push(pool.remove(i));
            }
        }
        dropped
    };
    drop(dropped);
}

const NOT_WATCHED: u8 = 2;

// Fixed-size equality compiles to two SIMD comparisons on Windows x64.
// Only the first or last unequal chunk needs a byte-wise search.
const DIFF_CHUNK: usize = 32;

#[cfg(target_arch = "x86_64")]
#[inline]
fn has_avx2() -> bool {
    use std::sync::atomic::{AtomicU8, Ordering};
    static STATE: AtomicU8 = AtomicU8::new(0);
    match STATE.load(Ordering::Relaxed) {
        2 => true,
        1 => false,
        _ => {
            let yes = std::arch::is_x86_feature_detected!("avx2");
            STATE.store(if yes { 2 } else { 1 }, Ordering::Relaxed);
            yes
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn first_difference_avx2(a: &[u8], b: &[u8]) -> Option<usize> {
    use std::arch::x86_64::{
        __m256i, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8,
    };
    let len = a.len().min(b.len());
    let ap = a.as_ptr();
    let bp = b.as_ptr();
    let mut i = 0usize;
    while i + 64 <= len {
        // SAFETY: `i + 64 <= len <= a.len(), b.len()`; unaligned loads allowed.
        let (m0, m1) = unsafe {
            let a0 = _mm256_loadu_si256(ap.add(i).cast::<__m256i>());
            let b0 = _mm256_loadu_si256(bp.add(i).cast::<__m256i>());
            let a1 = _mm256_loadu_si256(ap.add(i + 32).cast::<__m256i>());
            let b1 = _mm256_loadu_si256(bp.add(i + 32).cast::<__m256i>());
            (
                _mm256_movemask_epi8(_mm256_cmpeq_epi8(a0, b0)) as u32,
                _mm256_movemask_epi8(_mm256_cmpeq_epi8(a1, b1)) as u32,
            )
        };
        if (m0 & m1) != u32::MAX {
            if m0 != u32::MAX {
                return Some(i + (!m0).trailing_zeros() as usize);
            }
            return Some(i + 32 + (!m1).trailing_zeros() as usize);
        }
        i += 64;
    }
    if i + 32 <= len {
        // SAFETY: `i + 32 <= len`.
        let m = unsafe {
            let av = _mm256_loadu_si256(ap.add(i).cast::<__m256i>());
            let bv = _mm256_loadu_si256(bp.add(i).cast::<__m256i>());
            _mm256_movemask_epi8(_mm256_cmpeq_epi8(av, bv)) as u32
        };
        if m != u32::MAX {
            return Some(i + (!m).trailing_zeros() as usize);
        }
        i += 32;
    }
    while i + 8 <= len {
        // SAFETY: `i + 8 <= len`.
        let (aw, bw) = unsafe {
            (
                (ap.add(i) as *const u64).read_unaligned(),
                (bp.add(i) as *const u64).read_unaligned(),
            )
        };
        if aw != bw {
            return Some(i + ((aw ^ bw).trailing_zeros() as usize / 8));
        }
        i += 8;
    }
    while i < len {
        if a[i] != b[i] {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Where `a` and `b` first differ within their common length.
fn first_difference(a: &[u8], b: &[u8]) -> Option<usize> {
    #[cfg(target_arch = "x86_64")]
    if a.len().min(b.len()) >= 32 && has_avx2() {
        // SAFETY: runtime AVX2 check passed.
        return unsafe { first_difference_avx2(a, b) };
    }
    first_difference_scalar(a, b)
}

fn first_difference_scalar(a: &[u8], b: &[u8]) -> Option<usize> {
    let len = a.len().min(b.len());
    let (a_chunks, a_tail) = a[..len].as_chunks::<DIFF_CHUNK>();
    let (b_chunks, b_tail) = b[..len].as_chunks::<DIFF_CHUNK>();
    let (offset, a, b) = match a_chunks.iter().zip(b_chunks).position(|(x, y)| x != y) {
        Some(i) => (i * DIFF_CHUNK, &a_chunks[i][..], &b_chunks[i][..]),
        None => (len - a_tail.len(), a_tail, b_tail),
    };
    a.iter().zip(b).position(|(x, y)| x != y).map(|i| offset + i)
}

/// Where `a` and `b` last differ within their common length.
fn last_difference(a: &[u8], b: &[u8]) -> Option<usize> {
    let len = a.len().min(b.len());
    let (a_chunks, a_tail) = a[..len].as_chunks::<DIFF_CHUNK>();
    let (b_chunks, b_tail) = b[..len].as_chunks::<DIFF_CHUNK>();
    if let Some(i) = a_tail.iter().zip(b_tail).rposition(|(x, y)| x != y) {
        return Some(len - a_tail.len() + i);
    }
    let chunk = a_chunks.iter().zip(b_chunks).rposition(|(x, y)| x != y)?;
    a_chunks[chunk]
        .iter()
        .zip(&b_chunks[chunk])
        .rposition(|(x, y)| x != y)
        .map(|i| chunk * DIFF_CHUNK + i)
}

/// The unit shader writes are looked for and put back in.
const PIECE: usize = 64 << 10;

// The snapshots of a submission's shader-written ranges, and the compare
// that finds what the shaders wrote, run on several threads across ranges.
//
// Both ran range by range on the submitting thread, a range on several
// threads only if it was 16 MiB or more. The ranges left on the CPU's side
// since the big buffers went to the card are small and many: in one run,
// 7,024 declared ranges a frame, 375 MB of them compared after the card
// ran in 563 pieces of work, none of 16 MiB: 51 ms a frame of snapshots
// and 35 ms of comparing, one thread, bound by one core's memory speed.
//
// So a submission's snapshots are noted as it is prepared
// and taken together when its refreshes are done, just before it goes to
// the card ([`take_snapshots`]), and the compares of everything declared
// run together after the card ([`find_all`]), both cut into pieces of
// work of about 1 MiB for a few threads that are kept ([`wide`]). The
// bytes taken and the bytes compared are the same ones: a range's bytes
// cannot change between the moment it is declared and the end of the
// preparing (a declared range is left alone by every refresh, the title's
// own copies write title memory and not the copy, and the card runs the
// lists only afterwards).

type Job = Box<dyn FnOnce() + Send>;

/// Threads kept for [`wide`]: what they are to do, a batch to each call
/// of it, and the word that there is something.
struct Workers {
    jobs: Mutex<Vec<WideBatch>>,
    more: Condvar,
}

/// The jobs of one call of [`wide`] not yet taken: the call's number
/// (diagnostics), the jobs, and the shared remaining count waited on via
/// `WaitOnAddress`.
struct WideBatch {
    #[cfg(feature = "diagnostics")]
    id: u64,
    jobs: std::collections::VecDeque<Job>,
    left: Arc<AtomicU32>,
}

fn finish_wide_job(left: &AtomicU32) {
    if left.fetch_sub(1, Ordering::AcqRel) == 1 {
        // SAFETY: `left` is a live 4-byte `AtomicU32` (Win8+ `WakeByAddressSingle`).
        unsafe {
            windows_sys::Win32::System::Threading::WakeByAddressSingle(
                (left as *const AtomicU32).cast::<std::ffi::c_void>(),
            );
        }
    }
}

thread_local! {
    /// The written pages' list a refresh of this thread fills
    /// (`Shadow::update_free`, `crate::watch::writes_marked_into`), kept from
    /// call to call so that a refresh allocates none once it has grown;
    /// emptied above `crate::host::KEEP_BYTES` ([`PutBack`]). Taken out while
    /// in use, so a refresh nested in another finds it empty and makes its own.
    ///
    /// Ported from `skuza-oss/vodka` `ec760fe` (GPL-3.0-or-later).
    static WRITTEN: std::cell::Cell<Vec<(usize, u64)>> = const { std::cell::Cell::new(Vec::new()) };
}

/// Puts a list taken from [`WRITTEN`] back when dropped, on every way out.
struct PutBack(Vec<(usize, u64)>);

impl Drop for PutBack {
    fn drop(&mut self) {
        use crate::host::Reuse;
        let mut kept = std::mem::take(&mut self.0);
        kept.reuse();
        // At thread exit the slot may be gone: the list is dropped instead.
        let _ = WRITTEN.try_with(|slot| slot.set(kept));
    }
}

#[cfg(feature = "diagnostics")]
thread_local! {
    /// This thread's calls of [`wide`] are counted apart ([`wide_behind`]).
    static WIDE_BEHIND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The calling thread's calls of [`wide`] are counted apart from the
/// submitting side's ([`WIDE_POOL`]: the thread that lands flights).
pub(crate) fn wide_behind() {
    #[cfg(feature = "diagnostics")]
    WIDE_BEHIND.with(|b| b.set(true));
}

/// Since the last frame-rate line, of [`wide`] calls of more than one job:
/// calls of the submitting side and their wall time (microseconds), the
/// time those callers waited for the kept threads after their own jobs;
/// the same for calls from behind ([`wide_behind`]); jobs of another call
/// run by a caller.
#[cfg(feature = "diagnostics")]
static WIDE_POOL: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// [`WIDE_POOL`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn wide_stats() -> [u64; 7] {
    std::array::from_fn(|i| WIDE_POOL[i].swap(0, Ordering::Relaxed))
}

/// The next job: the first batch's; empty batches are let go.
fn next_job(batches: &mut Vec<WideBatch>) -> Option<(Job, Arc<AtomicU32>)> {
    let pick = batches.iter().position(|b| !b.jobs.is_empty())?;
    let left = Arc::clone(&batches[pick].left);
    let job = batches[pick].jobs.pop_front()?;
    batches.retain(|b| !b.jobs.is_empty());
    Some((job, left))
}

/// Keep the original frame-bound workers. Extra workers on hybrid CPUs run
/// unbound across background processors (`skuza-oss/vodka` #4905, GPL-3.0-or-later).
fn wide_worker_counts(cpus: crate::host::WorkerCpus) -> (usize, usize) {
    let count = |logical: usize| (logical / 4).clamp(2, 6);
    let bound = count(cpus.frame);
    (bound, count(cpus.unbound))
}

fn workers() -> &'static Workers {
    static WORKERS: std::sync::OnceLock<Workers> = std::sync::OnceLock::new();
    static STARTED: std::sync::Once = std::sync::Once::new();
    let workers = WORKERS.get_or_init(|| Workers {
        jobs: Mutex::new(Vec::new()),
        more: Condvar::new(),
    });
    STARTED.call_once(|| {
        let (bound, n) = wide_worker_counts(crate::host::WorkerCpus::current());
        for i in 0..n {
            let _ = std::thread::Builder::new().name(format!("vx-wide-{i}")).spawn(move || {
                if i < bound {
                    crate::host::frame_thread();
                }
                let workers = WORKERS.get().expect("made above");
                loop {
                    let (job, left) = {
                        let mut jobs = workers.jobs.lock();
                        let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
                        loop {
                            if let Some(item) = next_job(&mut jobs) {
                                break item;
                            }
                            workers.more.wait(&mut jobs);
                        }
                    };
                    let _zone = vx_tracy::zone!("refresh job");
                    job();
                    finish_wide_job(&left);
                }
            });
        }
    });
    workers
}

/// Runs `jobs` on the kept threads and on this one, and returns when all
/// of them are done. The jobs copy and compare memory; they do not panic.
fn wide(jobs: Vec<Job>) {
    let _zone = vx_tracy::zone!("refreshes spread over threads");
    if jobs.len() < 2 {
        for job in jobs {
            job();
        }
        return;
    }
    #[cfg(feature = "diagnostics")]
    let (id, behind, started) = {
        static CALLS: AtomicU64 = AtomicU64::new(0);
        (
            CALLS.fetch_add(1, Ordering::Relaxed),
            WIDE_BEHIND.with(|b| b.get()),
            std::time::Instant::now(),
        )
    };
    let workers = workers();
    let left = Arc::new(AtomicU32::new(jobs.len() as u32));
    {
        let mut queue = workers.jobs.lock();
        queue.push(WideBatch {
            #[cfg(feature = "diagnostics")]
            id,
            jobs: jobs.into_iter().collect(),
            left: Arc::clone(&left),
        });
    }
    workers.more.notify_all();
    loop {
        let item = {
            let mut queue = workers.jobs.lock();
            // Whatever is at the head of the line.
            #[cfg(feature = "diagnostics")]
            let foreign = queue.iter().position(|b| !b.jobs.is_empty()).is_some_and(|i| queue[i].id != id);
            let item = next_job(&mut queue);
            #[cfg(feature = "diagnostics")]
            if foreign && item.is_some() {
                WIDE_POOL[6].fetch_add(1, Ordering::Relaxed);
            }
            item
        };
        match item {
            Some((job, batch_left)) => {
                let _zone = vx_tracy::zone!("refresh job");
                job();
                finish_wide_job(&batch_left);
            }
            None => break,
        }
    }
    #[cfg(feature = "diagnostics")]
    let ran = started.elapsed();
    let mut remaining = left.load(Ordering::Acquire);
    let _noted = crate::stall::doing(crate::stall::Doing::WideWait, remaining as u64);
    while remaining > 0 {
        // SAFETY: `left` is a live 4-byte `AtomicU32`; `WaitOnAddress` atomically
        // re-checks `*left == remaining` before parking.
        unsafe {
            windows_sys::Win32::System::Threading::WaitOnAddress(
                Arc::as_ptr(&left).cast::<std::ffi::c_void>(),
                (&raw mut remaining).cast::<std::ffi::c_void>(),
                size_of::<u32>(),
                windows_sys::Win32::System::Threading::INFINITE,
            );
        }
        remaining = left.load(Ordering::Acquire);
    }
    #[cfg(feature = "diagnostics")]
    {
        let at = if behind { 3 } else { 0 };
        WIDE_POOL[at].fetch_add(1, Ordering::Relaxed);
        WIDE_POOL[at + 1].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        WIDE_POOL[at + 2].fetch_add(started.elapsed().saturating_sub(ran).as_micros() as u64, Ordering::Relaxed);
    }
}

/// [`wide`], for the host's own work on host copies (a submission's
/// refreshes, the merge of what shaders wrote to card copies).
pub(crate) fn wide_run(jobs: Vec<Box<dyn FnOnce() + Send>>) {
    wide(jobs);
}

/// About this many bytes to a piece of work for [`wide`].
const WIDE_JOB: usize = 1 << 20;

/// The snapshots noted while a submission is prepared
/// (from, to, bytes), taken by [`take_snapshots`].
static SNAPS: Mutex<Vec<(usize, usize, usize)>> = Mutex::new(Vec::new());

/// When a submission's refreshes are done and before its lists go to the
/// card: takes the snapshots [`Shadow::writing`] noted.
pub(crate) fn take_snapshots() {
    let _zone = vx_tracy::zone!("snapshots of ranges shaders may write");
    let snaps = std::mem::take(&mut *SNAPS.lock());
    if snaps.is_empty() {
        return;
    }
    RACE[6].fetch_add(snaps.len() as u64, Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    let _timed = Timed(std::time::Instant::now(), 9);
    #[cfg(feature = "diagnostics")]
    SNAP_STATS[8].fetch_add(1, Ordering::Relaxed);
    wide(copy_jobs(snaps));
}

/// Diagnostics, since the last frame-rate line: refreshes around declared
/// ranges ([`Shadow::update`]) and the gaps they refreshed.
#[cfg(feature = "diagnostics")]
static GAPS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// [`GAPS`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn gaps_stats() -> [u64; 2] {
    std::array::from_fn(|i| GAPS[i].swap(0, Ordering::Relaxed))
}

/// Diagnostics, since the last frame-rate line, of [`Shadow::writing`]:
/// calls (0), declared ranges they found in the copy (1), microseconds
/// waiting for the lock of `pending` (2), of the flights' counts (3), of
/// `before` (4), (5 unused); snapshot buffers made (6) and
/// the microseconds that took (7); [`take_snapshots`] calls (8) and their
/// microseconds (9); bytes noted for snapshots (10); flights' counted
/// ranges the calls found (11); calls that found the snapshot's memory
/// without `before`'s lock (12).
#[cfg(feature = "diagnostics")]
static SNAP_STATS: [AtomicU64; 13] = [const { AtomicU64::new(0) }; 13];

/// [`SNAP_STATS`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn snap_stats() -> [u64; 13] {
    std::array::from_fn(|i| SNAP_STATS[i].swap(0, Ordering::Relaxed))
}

/// Diagnostics: adds the microseconds since its start to [`SNAP_STATS`]'s
/// slot when dropped.
#[cfg(feature = "diagnostics")]
struct Timed(std::time::Instant, usize);

#[cfg(feature = "diagnostics")]
impl Drop for Timed {
    fn drop(&mut self) {
        SNAP_STATS[self.1].fetch_add(self.0.elapsed().as_micros() as u64, Ordering::Relaxed);
    }
}

/// `m` locked; with diagnostics, the time spent waiting for it (only when
/// it was held) counted in [`SNAP_STATS`]'s slot `slot`.
fn locked<T>(m: &Mutex<T>, slot: usize) -> MutexGuard<'_, T> {
    match m.try_lock() {
        Some(g) => g,
        None => {
            #[cfg(feature = "diagnostics")]
            let waiting = std::time::Instant::now();
            let g = m.lock();
            #[cfg(feature = "diagnostics")]
            SNAP_STATS[slot].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
            #[cfg(not(feature = "diagnostics"))]
            let _ = slot;
            g
        }
    }
}

/// `copies` (from, to, bytes) as pieces of work of about [`WIDE_JOB`]
/// bytes each: long ones cut, short ones together.
fn copy_jobs(copies: Vec<(usize, usize, usize)>) -> Vec<Job> {
    let mut jobs: Vec<Job> = Vec::new();
    let mut group: Vec<(usize, usize, usize)> = Vec::new();
    let mut bytes = 0;
    let flush = |group: &mut Vec<(usize, usize, usize)>, jobs: &mut Vec<Job>| {
        let group = std::mem::take(group);
        if !group.is_empty() {
            jobs.push(Box::new(move || {
                for (src, dst, len) in group {
                    // SAFETY: the caller's ranges: a host copy's mapping and
                    // its snapshot, which do not overlap.
                    unsafe { std::ptr::copy_nonoverlapping(src as *const u8, dst as *mut u8, len) };
                }
            }));
        }
    };
    for (src, dst, len) in copies {
        let mut at = 0;
        while at < len {
            let n = (WIDE_JOB - bytes).min(len - at);
            group.push((src + at, dst + at, n));
            at += n;
            bytes += n;
            if bytes >= WIDE_JOB {
                flush(&mut group, &mut jobs);
                bytes = 0;
            }
        }
    }
    flush(&mut group, &mut jobs);
    jobs
}

/// For each of `work` (a copy not in the card's memory
/// and a range `[address, end)` its shaders may have written, declared and
/// not yet done), the 64 KiB pieces that differ from the snapshot, as
/// [`Shadow::copy_back_with`] takes them; found on several threads.
pub(crate) fn find_all(work: &[(Arc<Shadow>, usize, usize)]) -> Vec<Vec<(usize, usize)>> {
    let _zone = vx_tracy::zone!("what shaders wrote: find changed pieces");
    let scans = work
        .iter()
        .map(|(shadow, address, end)| {
            let (from, to) = shadow.inside(*address, end.saturating_sub(*address));
            if shadow.mapped {
                mapped_read(1, to.saturating_sub(from));
            }
            // The snapshot's memory stays until the range is done with
            // (`copy_back_done`), which comes after this.
            match shadow.before.lock().as_ref() {
                Some(before) => (shadow.data as usize, before.as_ptr() as usize, shadow.start as usize, from, to),
                None => {
                    if from < to {
                        let id = shadow.id;
                        race(4, || format!("copy {id}: compare of {address:#x}..{end:#x} found no snapshot"));
                    }
                    (0, 0, 0, 0, 0)
                }
            }
        })
        .collect();
    find_pieces(scans)
}

/// For each of `scans` (where a copy's bytes are, where its snapshot's
/// are, the title address the copy starts at, offsets from and to): the
/// 64 KiB pieces (cut at multiples of 64 KiB of title memory, as
/// [`Shadow::differing`] cuts them) of `[from, to)` whose bytes differ, as
/// (offset, bytes) in order. On several threads ([`wide`]), in pieces of
/// work of about [`WIDE_JOB`] bytes that hold whole pieces.
fn find_pieces(scans: Vec<(usize, usize, usize, usize, usize)>) -> Vec<Vec<(usize, usize)>> {
    // What a job finds: (which scan, its place among that scan's jobs, the
    // pieces).
    type Found = Vec<(usize, usize, Vec<(usize, usize)>)>;
    // A job's part of a scan: the scan, then which and place.
    type Part = (usize, usize, usize, usize, usize, usize, usize);
    let found: Arc<Mutex<Found>> = Arc::default();
    let mut jobs: Vec<Job> = Vec::new();
    let mut group: Vec<Part> = Vec::new();
    let mut bytes = 0;
    let flush = |group: &mut Vec<Part>, jobs: &mut Vec<Job>| {
        let group = std::mem::take(group);
        if group.is_empty() {
            return;
        }
        let found = found.clone();
        jobs.push(Box::new(move || {
            let mut mine: Found = Vec::with_capacity(group.len());
            for (data, before, start, from, to, which, place) in group {
                let mut pieces = Vec::new();
                let mut at = from;
                while at < to {
                    let n = (PIECE - (start + at) % PIECE).min(to - at);
                    // SAFETY: inside the copy's mapping and its snapshot
                    // (which holds the copy's bytes at the copy's offsets);
                    // nothing writes either while a submission's results
                    // are compared.
                    let (now, old) = unsafe {
                        (
                            std::slice::from_raw_parts((data + at) as *const u8, n),
                            std::slice::from_raw_parts((before + at) as *const u8, n),
                        )
                    };
                    if now != old {
                        pieces.push((at, n));
                    }
                    at += n;
                }
                mine.push((which, place, pieces));
            }
            found.lock().extend(mine);
        }));
    };
    let count = scans.len();
    for (which, (data, before, start, from, to)) in scans.into_iter().enumerate() {
        let (mut at, mut place) = (from, 0);
        while at < to {
            // Cut where pieces end, so that every job sees whole pieces.
            let room = (WIDE_JOB - bytes).max(PIECE);
            let mut next = (at + room).min(to);
            if next < to {
                next -= (start + next) % PIECE;
                if next <= at {
                    next = (at + PIECE - (start + at) % PIECE).min(to);
                }
            }
            group.push((data, before, start, at, next, which, place));
            bytes += next - at;
            place += 1;
            at = next;
            if bytes >= WIDE_JOB {
                flush(&mut group, &mut jobs);
                bytes = 0;
            }
        }
    }
    flush(&mut group, &mut jobs);
    wide(jobs);
    let mut found = std::mem::take(&mut *found.lock());
    found.sort_unstable_by_key(|f| (f.0, f.1));
    let mut out = vec![Vec::new(); count];
    for (which, _, pieces) in found {
        out[which].extend(pieces);
    }
    out
}

/// Since the last frame-rate line, of the shader-written ranges looked for
/// on the CPU (copies not in the card's memory): bytes snapshotted in
/// windows outside buffers and in title buffers' copies; bytes compared in
/// windows, in buffers' copies, and of those in copies of 1 MiB or more;
/// ranges compared in windows and in buffers' copies.
static BACK_CLASS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// For the frame-rate line: where the CPU's search for shader writes goes
/// (per frame). A copy of a title buffer can go to the card's memory,
/// where the card does the search ([`CARD_LEAST`]); a
/// window outside buffers cannot as the code stands.
pub(crate) fn back_line(frames: f64) {
    #[cfg(feature = "diagnostics")]
    {
        let s = STORED.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
        if s[0] > 0.0 {
            tracing::debug!(
                "what the card changed, stored into title memory per frame: {:.1} stores of {:.1} runs, {:.1} KB stored \
                 of {:.1} KB from each store's first run to its last",
                s[0],
                s[1],
                s[3] / 1024.0,
                s[2] / 1024.0,
            );
        }
    }
    let c: Vec<f64> = BACK_CLASS.iter().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    if c.iter().all(|&v| v == 0.0) {
        return;
    }
    let mb = |v: f64| v / (1 << 20) as f64;
    tracing::debug!(
        "shader writes looked for on the CPU per frame: {:.1} MB compared in {:.0} ranges of windows outside buffers ({:.1} MB \
         snapshotted), {:.1} MB in {:.0} ranges of title buffers' copies ({:.1} MB snapshotted), of them {:.1} MB in copies \
         of 1 MiB or more (the card would look there)",
        mb(c[2]),
        c[5],
        mb(c[0]),
        mb(c[3]),
        c[6],
        mb(c[1]),
        mb(c[4]),
    );
}

/// What [`Shadow::copy_back_with`] does with a piece that differs from the
/// snapshot: `host` is the copy's bytes there, `old` the snapshot's. From
/// the first byte that differs to the last, title memory is read into
/// `title` (scratch, sized to that stretch) by `read` (the stretch's offset
/// in the piece, where to), the GPU's bytes are put in ([`merge_piece`])
/// and `host` takes the result. The stretch's offset in the piece, with
/// `runs` (scratch) holding the runs to store, as offsets in the stretch
/// (the bytes are `title`'s); none if nothing differs or title memory is
/// not there.
fn back_piece(
    host: &mut [u8],
    old: &[u8],
    title: &mut Vec<u8>,
    runs: &mut Vec<(usize, usize)>,
    read: impl FnOnce(usize, &mut [u8]) -> bool,
) -> Option<usize> {
    // From the first byte that differs to the last: title memory is read
    // there only (a shader that sets a few words of a piece cost a read, a
    // walk and a write of all 64 KiB of it).
    let first = first_difference(host, old)?;
    let last = last_difference(host, old).unwrap_or(first);
    let n = last + 1 - first;
    let (host, old) = (&mut host[first..=last], &old[first..=last]);
    title.clear();
    title.resize(n, 0);
    if !read(first, title) {
        return None;
    }
    // Title memory with the GPU's bytes put in; the copy takes the title's
    // bytes in turn (a title write after the read marks its page written,
    // and the copy's next refresh takes it).
    runs.clear();
    merge_piece(host, old, title, 0, runs);
    host.copy_from_slice(title);
    (!runs.is_empty()).then_some(first)
}

/// Since the last frame-rate line, of [`Shadow::merge_under_writes`]: pages
/// compared, changed runs put in, and their bytes.
static MERGED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// [`MERGED`], taken.
pub(crate) fn merged_stats() -> [u64; 3] {
    [0, 1, 2].map(|i| MERGED[i].swap(0, Ordering::Relaxed))
}

/// The runs of bytes where `now` differs from `was` (of one length), as
/// (offset, bytes) in order: every differing byte is in a run and no equal
/// byte is.
fn changed_runs_scalar(now: &[u8], was: &[u8]) -> Vec<(usize, usize)> {
    let n = now.len().min(was.len());
    let mut runs = Vec::new();
    let mut i = 0;
    while i < n {
        // Equal bytes, eight at a time while they last.
        while i + 8 <= n && now[i..i + 8] == was[i..i + 8] {
            i += 8;
        }
        while i < n && now[i] == was[i] {
            i += 1;
        }
        if i >= n {
            break;
        }
        let first = i;
        while i < n && now[i] != was[i] {
            i += 1;
        }
        runs.push((first, i - first));
    }
    runs
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn changed_runs_avx2(now: &[u8], was: &[u8]) -> Vec<(usize, usize)> {
    use std::arch::x86_64::{__m256i, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8};

    let n = now.len().min(was.len());
    let now_ptr = now.as_ptr();
    let was_ptr = was.as_ptr();
    let mut runs = Vec::new();
    let mut i = 0;
    while i < n {
        // Skip equal bytes 32 at a time using AVX2 unaligned loads.
        while i + 32 <= n {
            // SAFETY: i + 32 <= n <= now.len(), was.len(), and _mm256_loadu_si256
            // permits arbitrary byte alignment.
            let eq = unsafe {
                let a = _mm256_loadu_si256(now_ptr.add(i) as *const __m256i);
                let b = _mm256_loadu_si256(was_ptr.add(i) as *const __m256i);
                _mm256_movemask_epi8(_mm256_cmpeq_epi8(a, b)) as u32
            };
            if eq == u32::MAX {
                i += 32;
            } else {
                i += (!eq).trailing_zeros() as usize;
                break;
            }
        }
        while i + 8 <= n && now[i..i + 8] == was[i..i + 8] {
            i += 8;
        }
        while i < n && now[i] == was[i] {
            i += 1;
        }
        if i >= n {
            break;
        }
        let first = i;
        // Skip differing bytes 32 at a time using AVX2 unaligned loads.
        while i + 32 <= n {
            // SAFETY: i + 32 <= n <= now.len(), was.len().
            let eq = unsafe {
                let a = _mm256_loadu_si256(now_ptr.add(i) as *const __m256i);
                let b = _mm256_loadu_si256(was_ptr.add(i) as *const __m256i);
                _mm256_movemask_epi8(_mm256_cmpeq_epi8(a, b)) as u32
            };
            if eq == 0 {
                i += 32;
            } else {
                i += eq.trailing_zeros() as usize;
                break;
            }
        }
        while i < n && now[i] != was[i] {
            i += 1;
        }
        runs.push((first, i - first));
    }
    runs
}

#[cfg(target_arch = "x86_64")]
#[inline]
fn has_avx512bw() -> bool {
    use std::sync::atomic::{AtomicU8, Ordering};
    static STATE: AtomicU8 = AtomicU8::new(0);
    match STATE.load(Ordering::Relaxed) {
        2 => true,
        1 => false,
        _ => {
            let yes = std::arch::is_x86_feature_detected!("avx512f")
                && std::arch::is_x86_feature_detected!("avx512bw");
            STATE.store(if yes { 2 } else { 1 }, Ordering::Relaxed);
            yes
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512bw")]
unsafe fn changed_runs_avx512(now: &[u8], was: &[u8]) -> Vec<(usize, usize)> {
    use std::arch::x86_64::{
        __m256i, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8,
        _mm512_cmpeq_epi8_mask, _mm512_cmpneq_epi8_mask, _mm512_loadu_si512,
    };

    let n = now.len().min(was.len());
    let now_ptr = now.as_ptr();
    let was_ptr = was.as_ptr();
    let mut runs = Vec::new();
    let mut i = 0;
    while i < n {
        'find_diff: {
            // Skip equal bytes 128 at a time (2× unrolled 512-bit masks saturate dual load ports).
            while i + 128 <= n {
                // SAFETY: `i + 128 <= n <= now.len(), was.len()`, unaligned loads permitted.
                let (m0, m1) = unsafe {
                    let a0 = _mm512_loadu_si512(now_ptr.add(i).cast());
                    let b0 = _mm512_loadu_si512(was_ptr.add(i).cast());
                    let a1 = _mm512_loadu_si512(now_ptr.add(i + 64).cast());
                    let b1 = _mm512_loadu_si512(was_ptr.add(i + 64).cast());
                    (
                        _mm512_cmpneq_epi8_mask(a0, b0),
                        _mm512_cmpneq_epi8_mask(a1, b1),
                    )
                };
                if (m0 | m1) == 0 {
                    i += 128;
                } else if m0 != 0 {
                    i += m0.trailing_zeros() as usize;
                    break 'find_diff;
                } else {
                    i += 64 + m1.trailing_zeros() as usize;
                    break 'find_diff;
                }
            }
            // Remaining < 128 bytes at end of buffer.
            if i + 64 <= n {
                // SAFETY: `i + 64 <= n <= now.len(), was.len()`.
                let neq = unsafe {
                    let a = _mm512_loadu_si512(now_ptr.add(i).cast());
                    let b = _mm512_loadu_si512(was_ptr.add(i).cast());
                    _mm512_cmpneq_epi8_mask(a, b)
                };
                if neq == 0 {
                    i += 64;
                } else {
                    i += neq.trailing_zeros() as usize;
                    break 'find_diff;
                }
            }
            if i + 32 <= n {
                // SAFETY: `i + 32 <= n <= now.len(), was.len()`.
                let eq = unsafe {
                    let a = _mm256_loadu_si256(now_ptr.add(i) as *const __m256i);
                    let b = _mm256_loadu_si256(was_ptr.add(i) as *const __m256i);
                    _mm256_movemask_epi8(_mm256_cmpeq_epi8(a, b)) as u32
                };
                if eq == u32::MAX {
                    i += 32;
                } else {
                    i += (!eq).trailing_zeros() as usize;
                    break 'find_diff;
                }
            }
            while i + 8 <= n && now[i..i + 8] == was[i..i + 8] {
                i += 8;
            }
            while i < n && now[i] == was[i] {
                i += 1;
            }
        }
        if i >= n {
            break;
        }
        let first = i;
        'find_eq: {
            // Skip differing bytes 64 at a time using AVX-512BW compare-to-mask.
            while i + 64 <= n {
                // SAFETY: `i + 64 <= n <= now.len(), was.len()`.
                let eq = unsafe {
                    let a = _mm512_loadu_si512(now_ptr.add(i).cast());
                    let b = _mm512_loadu_si512(was_ptr.add(i).cast());
                    _mm512_cmpeq_epi8_mask(a, b)
                };
                if eq == 0 {
                    i += 64;
                } else {
                    i += eq.trailing_zeros() as usize;
                    break 'find_eq;
                }
            }
            if i + 32 <= n {
                // SAFETY: `i + 32 <= n <= now.len(), was.len()`.
                let eq = unsafe {
                    let a = _mm256_loadu_si256(now_ptr.add(i) as *const __m256i);
                    let b = _mm256_loadu_si256(was_ptr.add(i) as *const __m256i);
                    _mm256_movemask_epi8(_mm256_cmpeq_epi8(a, b)) as u32
                };
                if eq == 0 {
                    i += 32;
                } else {
                    i += eq.trailing_zeros() as usize;
                    break 'find_eq;
                }
            }
            while i < n && now[i] != was[i] {
                i += 1;
            }
        }
        runs.push((first, i - first));
    }
    runs
}

fn changed_runs(now: &[u8], was: &[u8]) -> Vec<(usize, usize)> {
    #[cfg(target_arch = "x86_64")]
    {
        let n = now.len().min(was.len());
        if n >= 64 && has_avx512bw() {
            // SAFETY: runtime AVX-512F/BW feature check succeeded above.
            return unsafe { changed_runs_avx512(now, was) };
        }
        if n >= 32 && std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: runtime AVX2 feature check succeeded above.
            return unsafe { changed_runs_avx2(now, was) };
        }
    }
    changed_runs_scalar(now, was)
}

// Diff copy: write only the bytes of `src` that differ from `dst`.
// Ported from neon-agi/tequila 3b383a4 (GPL-3.0-or-later), crates/larp-gpu/src/shadow.rs;
// adapted to a raw destination pointer so the callee can sit on mapped GPU memory.

/// Scalar reference of [`diff_copy_wb`].
///
/// # Safety
/// `dst` must be valid for reads and writes of `src.len()` bytes and must not
/// overlap `src`.
unsafe fn diff_copy_scalar(dst: *mut u8, src: &[u8]) -> usize {
    let n = src.len();
    let s = src.as_ptr();
    let mut written = 0usize;
    let mut i = 0usize;
    while i + 8 <= n {
        // SAFETY: `i + 8 <= n`; the caller guarantees `dst` covers `n` bytes.
        let (a, b) = unsafe {
            (
                (s.add(i) as *const u64).read_unaligned(),
                (dst.add(i) as *const u64).read_unaligned(),
            )
        };
        if a != b {
            for k in 0..8 {
                // SAFETY: `i + k < n`.
                unsafe {
                    let v = *s.add(i + k);
                    if v != *dst.add(i + k) {
                        *dst.add(i + k) = v;
                        written += 1;
                    }
                }
            }
        }
        i += 8;
    }
    while i < n {
        // SAFETY: `i < n`.
        unsafe {
            let v = *s.add(i);
            if v != *dst.add(i) {
                *dst.add(i) = v;
                written += 1;
            }
        }
        i += 1;
    }
    written
}

/// Writes the changed bytes of one 32-byte block from the already-loaded
/// source register (the source is never re-read). `mask` is the
/// `movemask(cmpeq)` of the block: -1 means unchanged, 0 means all changed.
///
/// # Safety
/// `d_ptr` must be valid for writes of 32 bytes; AVX2 must be available.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn store_diff_32(d_ptr: *mut u8, sv: std::arch::x86_64::__m256i, mask: i32) -> usize {
    use std::arch::x86_64::_mm256_storeu_si256;
    if mask == -1 {
        return 0;
    }
    if mask == 0 {
        // All 32 bytes changed: one unaligned 256-bit store.
        unsafe { _mm256_storeu_si256(d_ptr.cast(), sv) };
        return 32;
    }
    let mut tmp = [0u8; 32];
    unsafe { _mm256_storeu_si256(tmp.as_mut_ptr().cast(), sv) };
    let mut diff = !(mask as u32);
    let mut written = 0usize;
    while diff != 0 {
        let bit = diff.trailing_zeros() as usize;
        // SAFETY: `bit < 32`.
        unsafe { *d_ptr.add(bit) = *tmp.get_unchecked(bit) };
        written += 1;
        diff &= diff - 1;
    }
    written
}

/// AVX2 variant of [`diff_copy_wb`].
///
/// # Safety
/// As [`diff_copy_scalar`], and AVX2 must be available.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn diff_copy_avx2(dst: *mut u8, src: &[u8]) -> usize {
    use std::arch::x86_64::{
        __m256i, _mm256_and_si256, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8,
    };
    let n = src.len();
    let s_ptr = src.as_ptr();
    let mut written = 0usize;
    let mut i = 0usize;
    while i + 64 <= n {
        // SAFETY: `i + 64 <= n`.
        let (sv0, dv0, sv1, dv1) = unsafe {
            (
                _mm256_loadu_si256(s_ptr.add(i).cast::<__m256i>()),
                _mm256_loadu_si256(dst.add(i).cast::<__m256i>()),
                _mm256_loadu_si256(s_ptr.add(i + 32).cast::<__m256i>()),
                _mm256_loadu_si256(dst.add(i + 32).cast::<__m256i>()),
            )
        };
        let eq0 = _mm256_cmpeq_epi8(sv0, dv0);
        let eq1 = _mm256_cmpeq_epi8(sv1, dv1);
        if _mm256_movemask_epi8(_mm256_and_si256(eq0, eq1)) != -1 {
            let m0 = _mm256_movemask_epi8(eq0);
            let m1 = _mm256_movemask_epi8(eq1);
            written += unsafe { store_diff_32(dst.add(i), sv0, m0) };
            written += unsafe { store_diff_32(dst.add(i + 32), sv1, m1) };
        }
        i += 64;
    }
    while i + 32 <= n {
        // SAFETY: `i + 32 <= n`.
        let (sv, dv) = unsafe {
            (
                _mm256_loadu_si256(s_ptr.add(i).cast::<__m256i>()),
                _mm256_loadu_si256(dst.add(i).cast::<__m256i>()),
            )
        };
        let mask = _mm256_movemask_epi8(_mm256_cmpeq_epi8(sv, dv));
        if mask != -1 {
            written += unsafe { store_diff_32(dst.add(i), sv, mask) };
        }
        i += 32;
    }
    if i < n {
        written += unsafe { diff_copy_scalar(dst.add(i), &src[i..]) };
    }
    written
}

/// AVX-512BW variant of [`diff_copy_wb`]. Byte-masked stores (`vmovdqu8 {k}`)
/// write only the changed bytes and never touch a byte outside the mask.
///
/// # Safety
/// As [`diff_copy_scalar`], and AVX-512F and AVX-512BW must be available.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512bw")]
unsafe fn diff_copy_avx512(dst: *mut u8, src: &[u8]) -> usize {
    use std::arch::x86_64::{_mm512_cmpneq_epi8_mask, _mm512_loadu_si512, _mm512_mask_storeu_epi8};
    let n = src.len();
    let s_ptr = src.as_ptr();
    let mut written = 0usize;
    let mut i = 0usize;
    while i + 128 <= n {
        // SAFETY: `i + 128 <= n`.
        let (sv0, dv0, sv1, dv1) = unsafe {
            (
                _mm512_loadu_si512(s_ptr.add(i).cast()),
                _mm512_loadu_si512(dst.add(i).cast_const().cast()),
                _mm512_loadu_si512(s_ptr.add(i + 64).cast()),
                _mm512_loadu_si512(dst.add(i + 64).cast_const().cast()),
            )
        };
        let neq0 = _mm512_cmpneq_epi8_mask(sv0, dv0);
        let neq1 = _mm512_cmpneq_epi8_mask(sv1, dv1);
        if (neq0 | neq1) != 0 {
            if neq0 != 0 {
                unsafe { _mm512_mask_storeu_epi8(dst.add(i).cast(), neq0, sv0) };
                written += neq0.count_ones() as usize;
            }
            if neq1 != 0 {
                unsafe { _mm512_mask_storeu_epi8(dst.add(i + 64).cast(), neq1, sv1) };
                written += neq1.count_ones() as usize;
            }
        }
        i += 128;
    }
    while i + 64 <= n {
        // SAFETY: `i + 64 <= n`.
        let (sv, dv) = unsafe {
            (
                _mm512_loadu_si512(s_ptr.add(i).cast()),
                _mm512_loadu_si512(dst.add(i).cast_const().cast()),
            )
        };
        let neq = _mm512_cmpneq_epi8_mask(sv, dv);
        if neq != 0 {
            unsafe { _mm512_mask_storeu_epi8(dst.add(i).cast(), neq, sv) };
            written += neq.count_ones() as usize;
        }
        i += 64;
    }
    if i < n {
        // SAFETY: AVX-512 implies AVX2; the tail is inside `[0, n)`.
        written += unsafe { diff_copy_avx2(dst.add(i), &src[i..]) };
    }
    written
}

/// Copies into `dst` only the bytes of `src` that differ from what `dst`
/// already holds, and returns how many bytes it wrote. Picks AVX-512BW, AVX2
/// or scalar at run time. Ported from neon-agi/tequila `3b383a4`.
///
/// `dst` is read in full. Use it only on WRITE_BACK (CPU-cached) memory, never
/// on WRITE_COMBINE or uncached mappings, where those reads are extremely slow.
/// On WRITE_BACK/UMA memory the point is that unchanged bytes are never
/// written: a GPU reader of the unchanged part of an in-flight buffer cannot
/// see them torn, and no store is spent on them. Changed bytes inside a
/// partial 32-byte block are written byte by byte (`store_diff_32`), so a
/// concurrent GPU reader of a changed multi-byte value can still see it torn;
/// only unchanged bytes are guaranteed untouched.
///
/// # Safety
/// `dst` must be valid for reads and writes of `src.len()` bytes, must not
/// overlap `src`, and nothing else may write it during the call. No byte
/// outside `[dst, dst + src.len())` is read or written.
pub(crate) unsafe fn diff_copy_wb(dst: *mut u8, src: &[u8]) -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        let n = src.len();
        if n >= 64 && has_avx512bw() {
            // SAFETY: runtime AVX-512F/BW check succeeded above; caller contract.
            return unsafe { diff_copy_avx512(dst, src) };
        }
        if n >= 32 && std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: runtime AVX2 check succeeded above; caller contract.
            return unsafe { diff_copy_avx2(dst, src) };
        }
    }
    // SAFETY: caller contract.
    unsafe { diff_copy_scalar(dst, src) }
}

/// The bytes of one of the CPU's write-combining buffers.
const WC_LINE: usize = 64;

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn differing_lines_avx2(a: &[u8], b: &[u8]) -> usize {
    use std::arch::x86_64::{
        __m256i, _mm256_and_si256, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8,
    };
    let lines = a.len().min(b.len()) / WC_LINE;
    let ap = a.as_ptr();
    let bp = b.as_ptr();
    let mut k = 0usize;
    while k < lines {
        let off = k * WC_LINE;
        // SAFETY: `off + 64 <= lines * WC_LINE <= a.len(), b.len()`.
        let same = unsafe {
            let a0 = _mm256_loadu_si256(ap.add(off).cast::<__m256i>());
            let b0 = _mm256_loadu_si256(bp.add(off).cast::<__m256i>());
            let a1 = _mm256_loadu_si256(ap.add(off + 32).cast::<__m256i>());
            let b1 = _mm256_loadu_si256(bp.add(off + 32).cast::<__m256i>());
            _mm256_movemask_epi8(_mm256_and_si256(
                _mm256_cmpeq_epi8(a0, b0),
                _mm256_cmpeq_epi8(a1, b1),
            )) == -1
        };
        if same {
            break;
        }
        k += 1;
    }
    k
}

/// How many whole [`WC_LINE`]s from the first of `a` and `b` on differ, each
/// of them in some byte.
fn differing_lines(a: &[u8], b: &[u8]) -> usize {
    #[cfg(target_arch = "x86_64")]
    if a.len().min(b.len()) >= WC_LINE && has_avx2() {
        // SAFETY: runtime AVX2 check passed.
        return unsafe { differing_lines_avx2(a, b) };
    }
    differing_lines_scalar(a, b)
}

fn differing_lines_scalar(a: &[u8], b: &[u8]) -> usize {
    let (a, b) = (a.as_chunks::<WC_LINE>().0, b.as_chunks::<WC_LINE>().0);
    a.iter().zip(b).take_while(|(a, b)| a != b).count()
}

/// [`diff_copy_wb`] for a destination the CPU must not read (write-combined
/// memory over the bus): `mirror` holds what `dst_wc` holds, `src` is compared
/// with it, and each run of `dst_wc`'s [`WC_LINE`]s with a changed byte is
/// stored in `mirror` and, in one ascending copy, in `dst_wc`. Lines with no
/// change are not written: shaders reading them in an earlier slice of a ring
/// are not disturbed. Returns the bytes written; the caller flushes them
/// ([`wc_flush`]).
///
/// Whole lines, not the changed words alone: a line written in part leaves
/// its write-combining buffer in pieces, one bus write each, which for
/// vertices with fields that stay as they are cost several times the upload
/// through the copy queue. The words written with them are the bytes the copy
/// already holds (`mirror`), so a shader reading them reads the same.
///
/// The title may write `src` meanwhile. `dst_wc` is therefore written from
/// `mirror`, never from a second read of `src`: with other bytes than the
/// mirror's the copy would stay wrong until the title changed them again.
///
/// # Safety
/// `dst_wc` must be valid for writes of `src.len()` bytes and overlap neither
/// `src` nor `mirror`, and nothing else may write it during the call. It is
/// never read, and no byte outside `[dst_wc, dst_wc + src.len())` is written.
unsafe fn diff_copy_wc_mirrored(dst_wc: *mut u8, mirror: &mut [u8], src: &[u8]) -> usize {
    let n = src.len();
    assert_eq!(mirror.len(), n);
    // How far into a line of its own the destination starts.
    let skew = dst_wc as usize % WC_LINE;
    let (mut at, mut written) = (0, 0);
    while let Some(first) = first_difference(&src[at..], &mirror[at..]) {
        // The line of the changed byte, as far as it lies in the range, and
        // the changed ones after it. (A last line that is cut short is a run
        // of its own.)
        let line = (skew + at + first) / WC_LINE * WC_LINE;
        let from = line.saturating_sub(skew);
        let mut to = (line + WC_LINE - skew).min(n);
        to += differing_lines(&src[to..], &mirror[to..]) * WC_LINE;
        mirror[from..to].copy_from_slice(&src[from..to]);
        // Keeps the two copies from being made one out of `src`.
        std::sync::atomic::compiler_fence(Ordering::SeqCst);
        // SAFETY: `from < to <= n`; the caller's contract.
        unsafe {
            std::ptr::copy_nonoverlapping(mirror.as_ptr().add(from), dst_wc.add(from), to - from)
        };
        written += to - from;
        at = to;
    }
    written
}

/// The first bytes of a buffer object's copy in `GPU_UPLOAD` memory: the `n`
/// bytes of title memory from `start` (zeros where they cannot be read, as
/// [`owned_upload_held`]'s), written whole to `dst_wc` and flushed. Returns
/// them, the copy's [`Mirror`].
///
/// # Safety
/// `dst_wc` must be valid for writes of `n` bytes, which nothing else may
/// write during the call. It is never read.
unsafe fn mirrored_fill(dst_wc: *mut u8, start: usize, n: usize) -> Mirror {
    let mut mirror = vec![0u8; n].into_boxed_slice();
    if !crate::host::read_title(start as *const u8, &mut mirror) {
        mirror.fill(0);
    }
    std::sync::atomic::compiler_fence(Ordering::SeqCst);
    // SAFETY: the caller's contract; `mirror` is memory of ours.
    unsafe { std::ptr::copy_nonoverlapping(mirror.as_ptr(), dst_wc, n) };
    wc_flush();
    mirror
}

/// Host copies alive (also those only a list, a descriptor pass or a
/// snapshot still holds) and the bytes of title memory they copy.
pub(crate) static LIVE: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Of them, copies of memory the GPU owns ([`Shadow::owned`]): how many,
/// their buffers' bytes in the card's memory, and how many are windows
/// outside buffers.
static OWNED_LIVE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// For the reservations' lines: [`OWNED_LIVE`].
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn owned_copies() -> [u64; 3] {
    std::array::from_fn(|i| OWNED_LIVE[i].load(Ordering::Relaxed))
}

/// For the alias pool's line (`crate::regions::log_pool`): the copies of
/// memory the GPU owns that start in `[from, to)` and are not taken
/// buffers' ([`Shadow::owned`]), each once: its title memory (start,
/// length) and whether it is a window outside buffers. Read only.
#[cfg(feature = "diagnostics")]
pub(crate) fn owned_in(from: u64, to: u64) -> Vec<(u64, u64, bool)> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    let mut add = |s: &Arc<Shadow>| {
        if s.owned && !s.taken && !s.fed && !s.pieces && s.uploaded.is_none() && seen.insert(Arc::as_ptr(s) as usize) {
            out.push((s.start, s.len, s.window));
        }
    };
    for entry in buffers().range((from, 0)..(to, 0)) {
        if let Some(s) = &entry.1.shadow {
            add(s);
        }
    }
    for s in LOOSE.read().range((from, 0)..(to, 0)) {
        add(s.1);
    }
    out
}

/// Of them, copies of taken buffers of the write-combined heap
/// ([`Shadow::taken`]): how many, and their buffers' bytes in the card's
/// memory.
static TAKEN_LIVE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// For the write-combined heap's lines: [`TAKEN_LIVE`].
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn taken_copies() -> [u64; 2] {
    std::array::from_fn(|i| TAKEN_LIVE[i].load(Ordering::Relaxed))
}

/// Copies of buffer objects of `crate::bufobj` ([`Shadow::uploaded_copy`]): how
/// many, and their buffers' bytes in the card's memory. Not among
/// [`OWNED_LIVE`].
static UPLOADED_LIVE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// For the buffer objects' lines: [`UPLOADED_LIVE`].
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn uploaded_copies() -> [u64; 2] {
    std::array::from_fn(|i| UPLOADED_LIVE[i].load(Ordering::Relaxed))
}

impl Drop for Shadow {
    fn drop(&mut self) {
        // Never counted (`Shadow::pieces`).
        if self.pieces {
            return;
        }
        LIVE[0].fetch_sub(1, Ordering::Relaxed);
        LIVE[1].fetch_sub(self.len, Ordering::Relaxed);
        let window = self.window;
        if self.mapped {
            MAPPED[0].fetch_sub(self.len, Ordering::Relaxed);
        }
        if self.uploaded.is_some() {
            UPLOADED_LIVE[0].fetch_sub(1, Ordering::Relaxed);
            UPLOADED_LIVE[1].fetch_sub(self.room_width, Ordering::Relaxed);
        } else if self.fed {
            // Not among the copies of memory the GPU owns.
        } else if self.owned {
            OWNED_LIVE[0].fetch_sub(1, Ordering::Relaxed);
            OWNED_LIVE[1].fetch_sub(self.room_width, Ordering::Relaxed);
            if window {
                OWNED_LIVE[2].fetch_sub(1, Ordering::Relaxed);
            }
            if self.taken {
                TAKEN_LIVE[0].fetch_sub(1, Ordering::Relaxed);
                TAKEN_LIVE[1].fetch_sub(self.room_width, Ordering::Relaxed);
            }
        } else if self.card.is_none() && !window && !self.mapped && self.len.next_multiple_of(1 << 16) < CARD_LEAST {
            SMALL[0].fetch_sub(1, Ordering::Relaxed);
        }
        if let Some(card) = &mut self.card {
            CARD_BYTES[0].fetch_sub(card.size, Ordering::Relaxed);
            if card.before.get_mut().is_some() {
                CARD_BYTES[1].fetch_sub(card_hash_bytes(card.size), Ordering::Relaxed);
            }
        }
    }
}

/// The 64 KiB pieces, cut at multiples of 64 KiB of title memory, that
/// hold offsets `[from, to)` of a copy of memory from `start` on
/// (`from < to`); piece 0 holds offset 0.
fn pieces_of(start: usize, from: usize, to: usize) -> std::ops::Range<usize> {
    let first = start / PIECE;
    (start + from) / PIECE - first..(start + to - 1) / PIECE - first + 1
}

/// The offsets that piece `piece` holds of a copy of `len` bytes of memory
/// from `start` on.
fn piece_at(start: usize, len: usize, piece: usize) -> (usize, usize) {
    let first = start / PIECE;
    let lo = ((first + piece) * PIECE).saturating_sub(start);
    let hi = ((first + piece + 1) * PIECE - start).min(len);
    (lo, hi)
}

/// Copies of windows outside buffers let go since the start, and their
/// bytes.
static LET_GO: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// For the memory line: the windows let go since the start and their
/// bytes, and of the bytes of the windows alive, how many lie between the
/// lowest and the highest address ever asked for in each.
#[cfg(feature = "diagnostics")]
pub(crate) fn windows() -> [u64; 3] {
    let asked: u64 = {
        let loose = LOOSE.read();
        loose
            .values()
            .map(|s| {
                let low = s.asked[0].load(Ordering::Relaxed);
                let high = s.asked[1].load(Ordering::Relaxed);
                high.saturating_sub(low)
            })
            .sum()
    };
    [LET_GO[0].load(Ordering::Relaxed), LET_GO[1].load(Ordering::Relaxed), asked]
}

/// For the memory line, of the windows alive: the bytes of their pages
/// ever copied from title memory (the rest of each window is memory the
/// host zeroed and nothing read: what a window made no bigger than what is
/// read would not hold); the windows a descriptor slot shows and their
/// bytes (they stay until the title writes the slot again); the windows a
/// list or a pass over the heap holds and their bytes; and the windows
/// asked for without a length (root views) and their bytes.
#[cfg(feature = "diagnostics")]
pub(crate) fn window_use() -> [u64; 7] {
    let mut out = [0u64; 7];
    let loose = LOOSE.read();
    for s in loose.values() {
        let copied = s.copied.lock();
        let pages = copied.iter().filter(|&&at| at != 0).count() as u64;
        out[0] += (pages * PAGE as u64).min(s.len);
        if crate::host::references(&s.buffer) > 1 {
            out[1] += 1;
            out[2] += s.len;
        }
        if Arc::strong_count(s) > 1 {
            out[3] += 1;
            out[4] += s.len;
        }
        if s.unsized_asks.load(Ordering::Relaxed) > 0 {
            out[5] += 1;
            out[6] += s.len;
        }
    }
    out
}

/// Lets go of the copies of windows outside buffers that nothing names any
/// more. They were never freed, and the world's streaming keeps asking for
/// new ones: 648 windows (2.8 GB) when the cutscene began, 974 (4.3 GB)
/// eight minutes later. A window goes when
/// - only the table of windows holds its copy: no list not yet reset reads
///   or writes it, no pass over the heap keeps its range, no submission is
///   comparing it;
/// - only the copy holds its host buffer: no descriptor slot views it (a
///   slot keeps the buffer it views, `HostHeap::kept`), so no draw can read
///   it through a slot made earlier;
/// - nothing asked for it for `IDLE_MS` and `IDLE_FRAMES` frames.
///
/// The next read of that memory makes a new copy and copies the window
/// again. Called before a submission starts, by the thread that submits.
pub(crate) fn let_go_idle() {
    const IDLE_FRAMES: u64 = 4;
    let idle_ms = crate::host::ram_idle_ms(crate::host::available_physical_ram());
    // With the card's memory at its target, a window whose copy is in
    // it goes after the shortest wait, whatever the PC's memory says.
    let vram_tight = crate::cardmem::figures().is_some_and(|f| f.used + f.reserve() >= f.target());
    let vram_idle_ms = if vram_tight { idle_ms.min(2_000) } else { idle_ms };
    let idle = |s: &Arc<Shadow>| {
        // A window of memory the GPU owns holds its bytes alone:
        // kept.
        let limit_ms = if s.mapped || s.card.is_some() { vram_idle_ms } else { idle_ms };
        !s.owned
            && Arc::strong_count(s) == 1
            && crate::host::long_ago(s.used.load(Ordering::Relaxed), limit_ms, IDLE_FRAMES)
            && crate::host::references(&s.buffer) == 1
    };
    // With `VICTORYX_LOOSE_UNLOCKED_MAKE=1` the windows are looked over
    // sharing the lock with the asks; only when some look idle is it taken
    // alone, and they are looked at again then.
    if loose_unlocked_make() {
        let map = LOOSE.read();
        if !map.values().any(idle) {
            return;
        }
    }
    let gone: Vec<Arc<Shadow>> = {
        // Held from the look to the removal: `loose` hands a copy out
        // under the same lock (shared, or alone), so none is handed out
        // in between.
        let mut map = LOOSE.write();
        if map.is_empty() {
            return;
        }
        let idle: Vec<(u64, u64)> = map.iter().filter(|(_, s)| idle(s)).map(|(key, _)| *key).collect();
        idle.into_iter().filter_map(|key| map.remove(&key)).collect()
    };
    if !gone.is_empty() {
        let (went, bytes) = (gone.len(), gone.iter().map(|s| s.len).sum::<u64>());
        crate::host::trail(|| {
            format!("sweep: {went} host copies of windows of title memory let go ({} KiB), held by no list and no slot", bytes >> 10)
        });
    }
    for shadow in gone {
        LET_GO[0].fetch_add(1, Ordering::Relaxed);
        LET_GO[1].fetch_add(shadow.len, Ordering::Relaxed);
        // Hand off release-only Shadow drop to bounded vx-reaper once
        // in-flight submissions complete (never blocks the submit thread).
        crate::host::retire_release(shadow.len as usize, shadow);
    }
}

/// Of windows outside buffers, each given as its copy (the `Arc`'s
/// address), its bytes, the holders of the `Arc` and the references on its
/// host buffer, each copy once: how many there are and their bytes; those
/// something holds beside their table (a list not yet reset, a pass over
/// the heap, a numbering of `crate::memory`) and their bytes; those a view
/// slot shows (a slot keeps the buffer it views) and their bytes. The last
/// two are what [`let_go_idle`] leaves however long nothing asked for them.
fn windows_held(windows: impl Iterator<Item = (usize, u64, usize, u32)>) -> [u64; 6] {
    let mut seen = std::collections::HashSet::new();
    let mut out = [0u64; 6];
    for (copy, bytes, holders, references) in windows {
        if !seen.insert(copy) {
            continue;
        }
        out[0] += 1;
        out[1] += bytes;
        if holders > 1 {
            out[2] += 1;
            out[3] += bytes;
        }
        if references > 1 {
            out[4] += 1;
            out[5] += bytes;
        }
    }
    out
}

/// Every build's memory line, once a minute and at the first report: the
/// process's memory beside what of the layer's grows with the time played
/// and what keeps it (a run whose memory grows for hours says here which of
/// these grew with it).
pub(crate) fn memory_line() {
    const EVERY_MS: u64 = 60_000;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    let next = NEXT.load(Ordering::Relaxed);
    if now < next || NEXT.compare_exchange(next, now + EVERY_MS, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    let windows = {
        let loose = LOOSE.read();
        windows_held(loose.values().map(|s| {
            (Arc::as_ptr(s) as usize, s.len, Arc::strong_count(s), crate::host::references(&s.buffer))
        }))
    };
    let kept: u64 = POOL.lock().iter().map(|v| v.capacity() as u64).sum();
    let numbered = crate::memory::held();
    let (started, finished) = crate::host::submissions();
    let waiting = crate::host::retired_waiting();
    tracing::info!(
        "memory: process {} MB private and resident; host copies of title memory {} alive {} MB; placed textures kept \
         {}; snapshot buffers kept {} MB; submissions started and not finished {}; objects waiting for one to finish {}",
        crate::host::private_resident() >> 20,
        LIVE[0].load(Ordering::Relaxed),
        LIVE[1].load(Ordering::Relaxed) >> 20,
        crate::resource::placed_textures(),
        kept >> 20,
        started.saturating_sub(finished),
        waiting,
    );
    tracing::info!(
        "  windows of title memory outside buffers {} alive {} MB ({} MB mapped in the card's memory), {} of them {} MB \
         held beside their table, {} of them {} MB shown by a view slot, {} let go so far {} MB",
        windows[0],
        windows[1] >> 20,
        MAPPED[0].load(Ordering::Relaxed) >> 20,
        windows[2],
        windows[3] >> 20,
        windows[4],
        windows[5] >> 20,
        LET_GO[0].load(Ordering::Relaxed),
        LET_GO[1].load(Ordering::Relaxed) >> 20,
    );
    tracing::info!(
        "  copies numbered for shaders that read title memory by address {} alive {} MB, {} of them {} MB named by \
         none lately, {} held by nothing else let go so far {} MB",
        numbered[0],
        numbered[1] >> 20,
        numbered[2],
        numbered[3] >> 20,
        numbered[4],
        numbered[5] >> 20,
    );
}

/// For the memory line: host copies alive and their bytes, of them the
/// windows of memory outside buffers and their bytes, and the snapshot
/// buffers kept for reuse and the bytes they reserve.
#[cfg(feature = "diagnostics")]
pub(crate) fn memory() -> [u64; 6] {
    let (windows, window_bytes) = {
        let loose = LOOSE.read();
        // Each copy once: a window may stand under several keys.
        let mut seen = std::collections::HashSet::new();
        let bytes: u64 = loose
            .values()
            .filter(|s| seen.insert(Arc::as_ptr(s) as usize))
            .map(|s| s.len)
            .sum();
        (seen.len() as u64, bytes)
    };
    let (kept, kept_bytes) = {
        let pool = POOL.lock();
        (pool.len() as u64, pool.iter().map(|v| v.capacity() as u64).sum::<u64>())
    };
    [
        LIVE[0].load(Ordering::Relaxed),
        LIVE[1].load(Ordering::Relaxed),
        windows,
        window_bytes,
        kept,
        kept_bytes,
    ]
}

// SAFETY: D3D12 resources are free-threaded; `data` is a persistent mapping
// written only on the submitting thread.
unsafe impl Send for Shadow {}
// SAFETY: as above.
unsafe impl Sync for Shadow {}

impl Shadow {
    /// The host GPU address of a title address inside the buffer.
    pub(crate) fn gpu(&self, address: u64) -> u64 {
        self.gpu + (address - self.start)
    }

    /// Byte offset of a title address from the start of `self.buffer`
    /// (`self.gpu(address) - self.buffer.GetGPUVirtualAddress()`), without a
    /// COM virtual call.
    #[inline]
    pub(crate) fn buffer_offset(&self, address: u64) -> u64 {
        self.gpu(address) - self.buffer_gpu
    }

    /// The title memory the copy is of: its start and length.
    pub(crate) fn span(&self) -> (u64, u64) {
        (self.start, self.len)
    }

    /// The offset of a title address in the copy, if it lies in it.
    pub(crate) fn offset_in(&self, address: u64) -> Option<u64> {
        address.checked_sub(self.start).filter(|&at| at < self.len)
    }

    /// Bytes from a title address to the buffer's end.
    pub(crate) fn left(&self, address: u64) -> u64 {
        (self.start + self.len).saturating_sub(address)
    }

    /// Bytes from a title address to the end of the host buffer: a copy in
    /// the card's memory is made on 64 KiB ([`Shadow::owned_copy`],
    /// [`Shadow::uploaded_copy`]), so a view the host wants on 256 bytes
    /// has room past the title's last byte.
    pub(crate) fn room(&self, address: u64) -> u64 {
        (self.start + self.room_width).saturating_sub(address)
    }

    /// Whether the memory behind the copy turned out not to be write-watched:
    /// every refresh then copies its whole range.
    pub(crate) fn unwatched(&self) -> bool {
        self.watched.load(Ordering::Relaxed) == NOT_WATCHED
    }

    /// Claims the once-per-frame whole refresh for an unwatched copy in `frame`.
    /// Returns `true` if this copy has not yet been whole-refreshed in `frame`.
    #[inline]
    pub(crate) fn claim_whole_frame(&self, frame: u64) -> bool {
        let prev = self.last_whole_frame.load(Ordering::Relaxed);
        if prev != u64::MAX && frame <= prev {
            return false;
        }
        self.last_whole_frame
            .compare_exchange(prev, frame, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    }

    /// Batched per-frame refresh for the `heap_buffers` pass:
    /// - Deduplicates unwatched whole refreshes lock-free on each `Shadow`
    ///   (eliminating the global `WHOLE` mutex and unbounded ID leak).
    /// - Holds all `owned` copies under a single `HostList::deferred()` lock
    ///   via [`HostList::hold_copies_batch`] instead of locking per copy.
    pub(crate) fn refresh_heap_spans(
        list: &HostList,
        spans: &[(Arc<Self>, u64, u64)],
        frame: u64,
    ) {
        use crate::askwhy::{Ask, Who};
        if spans.is_empty() {
            return;
        }
        thread_local! {
            static BATCH_IDX: std::cell::RefCell<(Vec<usize>, Vec<usize>)> =
                const { std::cell::RefCell::new((Vec::new(), Vec::new())) };
        }
        BATCH_IDX.with(|cell| {
            let (owned_held, non_owned) = &mut *cell.borrow_mut();
            owned_held.clear();
            non_owned.clear();
            for (idx, (shadow, _, _)) in spans.iter().enumerate() {
                if shadow.unwatched() && !shadow.claim_whole_frame(frame) {
                    continue;
                }
                if shadow.owned {
                    owned_held.push(idx);
                } else {
                    non_owned.push(idx);
                }
            }
            if !owned_held.is_empty() {
                list.hold_copies_batch(owned_held.iter().map(|&i| &spans[i].0), owned_held.len());
                for &i in owned_held.iter() {
                    let (shadow, from, to) = &spans[i];
                    if let Some(object) = &shadow.uploaded {
                        if object.lock_open() && list.note_open_use(object) {
                            #[cfg(feature = "diagnostics")]
                            {
                                let asked = to - from;
                                let len = asked.min(shadow.start + shadow.len - *from);
                                crate::bufobj::rings::used(
                                    object,
                                    *from,
                                    asked,
                                    len,
                                    Ask::sized(Who::HeapViews, asked).who_words(),
                                );
                            }
                        }
                        continue;
                    }
                    #[cfg(feature = "diagnostics")]
                    {
                        let asked = to - from;
                        let len = asked.min(shadow.start + shadow.len - *from);
                        if shadow.fed {
                            if crate::heapfeed::check_on() {
                                list.fed_read(*from, len, Ask::sized(Who::HeapViews, asked));
                            }
                        } else {
                            crate::regions::kept(*from as usize, len as usize);
                        }
                    }
                    #[cfg(not(feature = "diagnostics"))]
                    let _ = (from, to);
                }
            }
            for &i in non_owned.iter() {
                let (shadow, from, to) = &spans[i];
                let len = (to - from).min(shadow.start + shadow.len - *from);
                list.defer_refresh(
                    shadow,
                    *from as usize,
                    len as usize,
                    Ask::sized(Who::HeapViews, to - from),
                );
            }
        });
    }

    /// The copy's own number (see the field).
    #[cfg(any(feature = "diagnostics", test))]
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// An answer of [`find`] the bind path kept (`crate::draw`) is used again: a window's use is noted
    /// as [`loose`] notes each ask, so that [`let_go_idle`] lets it go only
    /// after the idle time from its last use.
    pub(crate) fn used_again(&self) {
        if self.window {
            crate::host::note_used(&self.used);
        }
    }

    /// A use by `list` of `len` bytes at `address` of a copy it asked for
    /// already ([`Shadow::refresh`]) with nothing emptied since
    /// (`HostList::refresh_key`): the list holds the copy and brings it up
    /// to date, so what is left of the ask is the window's use noted
    /// ([`Shadow::used_again`]) and, for a buffer object's copy, the list's
    /// use of it while a write lock on it is open (a lock may open between
    /// two uses).
    pub(crate) fn used_by(self: &Arc<Self>, list: &HostList, address: u64, len: u64, ask: crate::askwhy::Ask) {
        self.used_again();
        if let Some(object) = &self.uploaded
            && object.lock_open()
            && list.note_open_use(object)
        {
            #[cfg(feature = "diagnostics")]
            crate::bufobj::rings::used(object, address, len, len.min(self.start + self.len - address), ask.who_words());
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = (address, len, ask);
    }

    /// Whether the copy is a window of memory in no known buffer.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn window(&self) -> bool {
        self.window
    }

    /// Offset of a title address from the buffer's start.
    pub(crate) fn offset(&self, address: u64) -> u64 {
        address - self.start
    }

    /// Brings `len` bytes at `address` up to date when `list` is submitted,
    /// and keeps the copy alive until the list is reset. `ask`: who asks,
    /// and what the title declared (diagnostics, `crate::askwhy`).
    pub(crate) fn refresh(self: &Arc<Self>, list: &HostList, address: u64, len: u64, ask: crate::askwhy::Ask) {
        let _zone = vx_tracy::zone_fine!("mirror: refresh asked");
        // The layer's card buffer: only held.
        if self.owned {
            self.owned_use(list, address, len, ask);
            return;
        }
        let len = len.min(self.start + self.len - address);
        list.defer_refresh(self, address as usize, len as usize, ask);
    }

    /// Diagnostics (the bind path's repeat check, `crate::draw`): whether
    /// [`Shadow::refresh`] of `len` bytes at `address` in `list` would push
    /// nothing now: the list asked it since its refreshes were last emptied,
    /// or holds this copy whose card buffer is the layer's.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn refresh_asked(self: &Arc<Self>, list: &HostList, address: u64, len: u64) -> bool {
        if self.owned {
            return list.holds_copy(self);
        }
        let len = len.min(self.start + self.len - address);
        list.refresh_asked(self, address as usize, len as usize)
    }

    /// Whether the copy's card buffer is the layer's own (memory the GPU
    /// owns, a buffer of pieces, and unlike [`Shadow::owned`] also a buffer
    /// object's copy and the fed heap): what a list needs of it is only
    /// that the list holds it ([`Shadow::owned_use`]).
    pub(crate) fn only_held(&self) -> bool {
        self.owned
    }

    /// An ask of `list` for `asked` bytes at `address` (by `ask`) of a copy
    /// whose card buffer is the layer's ([`Shadow::only_held`]): nothing to
    /// bring up to date; the copy, and with it its buffer, lives until the
    /// list is reset, and the submission's plan counts it as read by the
    /// list (`HostList::hold_copy`, once per list). Whether this was the
    /// list's first hold of it. A buffer object's copy also notes the use
    /// if a write lock on the object is open now: a list's read of it under
    /// an open lock is asked here, or follows an ask in the same list made
    /// while that lock was open (`crate::bufobj::opened`).
    pub(crate) fn owned_use(self: &Arc<Self>, list: &HostList, address: u64, asked: u64, ask: crate::askwhy::Ask) -> bool {
        let len = asked.min(self.start + self.len - address);
        let first = list.hold_copy(self);
        // A buffer object's copy: its truth is title memory, which is not
        // the GPU's. A list that uses it while a write lock on it is open is
        // noted (the open-lock count), and the first use of each list said
        // to the open-lock diagnostic of the two watched rings.
        if let Some(object) = &self.uploaded {
            if object.lock_open() && list.note_open_use(object) {
                #[cfg(feature = "diagnostics")]
                crate::bufobj::rings::used(object, address, asked, len, ask.who_words());
            }
            #[cfg(not(feature = "diagnostics"))]
            let _ = (address, len, asked, ask);
            return first;
        }
        // The fed heap: its truth is title memory, not the GPU's. With the
        // feed's check the list notes the read, for its submission.
        if self.fed {
            #[cfg(feature = "diagnostics")]
            if crate::heapfeed::check_on() {
                list.fed_read(address, len, ask);
            }
            return first;
        }
        #[cfg(feature = "diagnostics")]
        crate::regions::kept(address as usize, len as usize);
        #[cfg(not(feature = "diagnostics"))]
        let _ = (address, len);
        first
    }

    /// Brings exactly `len` bytes at `address` up to date when `list` is
    /// submitted, copied whole from title memory with nothing asked of the
    /// guards or the write watch ([`Shadow::take_exact`]): a root view read
    /// by the engine's size (`crate::rootsize`). Keeps the copy alive until
    /// the list is reset.
    pub(crate) fn refresh_exact(self: &Arc<Self>, list: &HostList, address: u64, len: u64, ask: crate::askwhy::Ask) {
        let _zone = vx_tracy::zone_fine!("mirror: exact refresh asked");
        if self.owned {
            self.owned_use(list, address, len, ask);
            return;
        }
        let len = len.min(self.start + self.len - address);
        list.defer_exact(self, address as usize, len as usize, ask);
    }

    /// The host buffer's bytes and its creation flags: what every buffer
    /// view made on it is bounded and typed by. Asked of the host once, a
    /// call into it otherwise at every view.
    pub(crate) fn host_shape(&self) -> (u64, windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS) {
        *self.host_shape.get_or_init(|| {
            // SAFETY: a live buffer.
            let d = unsafe { self.buffer.GetDesc() };
            (d.Width, d.Flags)
        })
    }

    fn new(buffer: ID3D12Resource, data: *mut u8, gpu: u64, start: u64, len: u64) -> Shadow {
        let pages = (start + len).div_ceil(PAGE as u64) - start / PAGE as u64;
        // SAFETY: a live buffer.
        let buffer_gpu = unsafe { buffer.GetGPUVirtualAddress() };
        LIVE[0].fetch_add(1, Ordering::Relaxed);
        LIVE[1].fetch_add(len, Ordering::Relaxed);
        Shadow {
            buffer,
            host_shape: std::sync::OnceLock::new(),
            data,
            gpu,
            buffer_gpu,
            start,
            len,
            copied: Mutex::new(CopiedState {
                pages: vec![0; pages as usize],
                verified: Vec::new(),
            }),
            watched: AtomicU8::new(0),
            pending: Mutex::default(),
            flights: Mutex::default(),
            before: Mutex::default(),
            used: AtomicU64::new(crate::host::moment()),
            asked: [AtomicU64::new(u64::MAX), AtomicU64::new(0)],
            unsized_asks: AtomicU64::new(0),
            id: {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                NEXT.fetch_add(1, Ordering::Relaxed)
            },
            card: None,
            seen: AtomicU64::new(u64::MAX),
            last_whole_frame: AtomicU64::new(u64::MAX),
            window: false,
            mapped: false,
            owned: false,
            taken: false,
            pieces: false,
            fed: false,
            lines: None,
            uploaded: None,
            sent: Mutex::new(None),
            readback: None,
            held: Default::default(),
            slab: None,
            room_width: len,
            direct: Direct::No,
            direct_lock: Mutex::new(None),
            direct_watch_since: AtomicU64::new(0),
            _rebar: None,
        }
    }

    /// The host copy object of a buffer of pieces (`crate::pieces`):
    /// `buffer` holds the pieces at addresses `[start, start + len)` (`start`
    /// on 64 KiB), and the copy is memory the GPU owns, as
    /// [`Shadow::owned_copy`]'s, with no page of it noted and not counted
    /// with the copies.
    pub(crate) fn pieces(buffer: ID3D12Resource, start: u64, len: u64) -> Shadow {
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let mut shadow = Shadow::new(buffer, std::ptr::null_mut(), gpu, start, 0);
        LIVE[0].fetch_sub(1, Ordering::Relaxed);
        shadow.len = len;
        shadow.room_width = len.next_multiple_of(1 << 16);
        *shadow.watched.get_mut() = NOT_WATCHED;
        shadow.owned = true;
        shadow.pieces = true;
        shadow
    }

    /// Whether this is a buffer of pieces (`crate::pieces`).
    pub(crate) fn pieces_buffer(&self) -> bool {
        self.pieces
    }

    /// The host copy of `[start, start + len)`, memory the GPU owns
    /// (`crate::regions::owned`): a buffer in the card's memory of the
    /// copy's size on 64 KiB, made zeroed, that no CPU maps. Shaped as a
    /// copy so that everything that binds, views or keeps one works on it
    /// unchanged; what copies does nothing ([`Shadow::refresh`],
    /// [`Shadow::gpu_writes`], [`Shadow::update`]).
    ///
    /// A buffer of the title's alias pool is placed in the pool's heap
    /// where its host copies share memory (`crate::poolheap`): its bytes
    /// are then another resource's outside its own passes, as on the
    /// console, and it is not zeroed. Another copy of 1 MiB or less is
    /// placed in a heap shared with other such copies, in a range never
    /// placed before (`crate::ownedslab`), so it is still zeroed.
    ///
    /// `written`: of a taken buffer, its title memory holds bytes the CPU
    /// wrote before this first use.
    fn owned_copy(start: u64, len: u64, window: bool, written: bool) -> Option<Shadow> {
        let size_64k = len.next_multiple_of(1 << 16);
        let mut actual_size = size_64k;
        let pooled = if window { None } else { crate::poolheap::buffer(start as usize, size_64k) }.and_then(|(heap, offset)| {
            let buffer = host()?
                .owned_title_buffer(size_64k, Some((&heap, offset)), false)
                .filter(|buffer| crate::poolheap::hold(buffer, &heap));
            if buffer.is_none() {
                crate::poolheap::refused();
            }
            buffer
        });
        // Else placed with other copies (`crate::copyheaps` 256 KiB heaps on
        // constrained/non-tight AMD GPUs or as overflow fallback before
        // committed allocations; `crate::ownedslab` 16 MiB tight-aligned slabs
        // elsewhere), zeroed as a committed buffer is.
        let mut slab = None;
        let place_copyheap = || {
            crate::copyheaps::buffer(size_64k, |heap, offset| {
                host()?.owned_title_buffer(size_64k, Some((heap, offset)), false)
            })
        };
        let mut place_slab = || {
            let (heap, offset, placed, width, tight) = crate::ownedslab::place(len)?;
            let buffer = host()?
                .owned_title_buffer(width, Some((&heap, offset)), tight)
                .filter(|buffer| crate::poolheap::hold(buffer, &heap))?;
            actual_size = width;
            slab = Some(placed);
            Some(buffer)
        };
        // A taken buffer with no readback object, not placed in the alias
        // pool's heap, of up to 512 KiB ([`direct_kinds`]): a buffer the CPU
        // maps for good that its title memory is written into directly
        // ([`direct_taken_upload`]): on a UMA host write-back `L0` memory
        // else `GPU_UPLOAD`, on a discrete card with a resizable BAR
        // `GPU_UPLOAD` if the CPU writes it. Where none is made, placed as
        // elsewhere. Ported from neon-agi/tequila `3b383a4`.
        let mut direct = Direct::No;
        let mut data = std::ptr::null_mut();
        let mut lease = None;
        let kinds = if window {
            &[]
        } else {
            direct_kinds(DirectOf::Taken { written }, len)
        };
        let pooled = match pooled {
            None if !kinds.is_empty()
                && crate::regions::in_taken(start as usize, len as usize)
                && crate::copyback::readbacks::of(start as usize, len as usize).is_none() =>
            {
                direct_made(kinds, size_64k).map(|made| {
                    data = made.data;
                    direct = made.kind;
                    lease = made.lease;
                    made.buffer
                })
            }
            pooled => pooled,
        };
        let pooled = if crate::cardmem::prefer_copyheaps_first() {
            pooled.or_else(place_copyheap).or_else(&mut place_slab)
        } else {
            pooled.or_else(&mut place_slab).or_else(place_copyheap)
        };
        let buffer = match pooled {
            Some(buffer) => buffer,
            None => host()?.owned_title_buffer(size_64k, None, false)?,
        };
        if direct == Direct::No {
            crate::host::name(&buffer, || {
                format!("title memory {start:#x}+{len:#x}, the GPU's")
            });
        } else {
            crate::host::name(&buffer, || {
                format!(
                    "title memory {start:#x}+{len:#x}, taken ({} {direct:?})",
                    direct_host(&lease)
                )
            });
        }
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let mut shadow = Shadow::new(buffer, data, gpu, start, len);
        *shadow.watched.get_mut() = NOT_WATCHED;
        shadow.window = window;
        shadow.owned = true;
        shadow.slab = slab;
        shadow.direct = direct;
        shadow._rebar = lease;
        shadow.room_width = actual_size;
        shadow.taken = !window && crate::regions::in_taken(start as usize, len as usize);
        OWNED_LIVE[0].fetch_add(1, Ordering::Relaxed);
        OWNED_LIVE[1].fetch_add(actual_size, Ordering::Relaxed);
        if window {
            OWNED_LIVE[2].fetch_add(1, Ordering::Relaxed);
        }
        if shadow.taken {
            TAKEN_LIVE[0].fetch_add(1, Ordering::Relaxed);
            TAKEN_LIVE[1].fetch_add(actual_size, Ordering::Relaxed);
            shadow.readback = crate::copyback::readbacks::of(start as usize, len as usize);
        }
        tracing::trace!(
            start = format_args!("{start:#x}"),
            len,
            window,
            "host copy: of memory the GPU owns, made in the card's memory"
        );
        Some(shadow)
    }

    /// Whether the memory is the GPU's (`crate::regions::owned`): the
    /// copy is the only holder of its bytes, in the card's memory. Not a
    /// buffer object's copy ([`Shadow::uploaded_copy`]) nor the fed heap
    /// ([`Shadow::fed_copy`]): they have that shape, but title memory holds
    /// their bytes too, and the layer's readers read them there.
    pub(crate) fn owned(&self) -> bool {
        self.owned && self.uploaded.is_none() && !self.fed
    }

    /// The title's graphics heap fed (`crate::heapfeed`): a buffer in the
    /// card's memory of the heap's title buffer's size on 64 KiB, made
    /// zeroed, that no CPU maps, placed over a host heap of its own
    /// ([`Shadow::on_element`] places more in it). Shaped as [`Shadow::owned_copy`]'s, so that
    /// everything that binds, views or keeps a copy works on it unchanged:
    /// nothing refreshes it, guards it, compares it or copies it back
    /// ([`Shadow::refresh`], [`Shadow::gpu_writes`], [`Shadow::update`]);
    /// its bytes go up from title memory through the feed. Not counted with
    /// the copies of memory the GPU owns.
    /// With `VICTORYX_FEED_DIRECT` (auto-on when the host supports
    /// `D3D12_HEAP_TYPE_GPU_UPLOAD`, `VICTORYX_FEED_DIRECT=0` disables),
    /// places the fed heap buffer in a `GPU_UPLOAD` heap and maps it once for
    /// direct CPU writes; falls back to the default heap on any failure or
    /// when disabled. Ported from MrEikka/jaxe (GPL-3.0-or-later).
    fn fed_copy(start: u64, len: u64) -> Option<(Shadow, Option<crate::heapfeed::Mapped>)> {
        use windows::Win32::Graphics::Direct3D12::{D3D12_HEAP_TYPE_GPU_UPLOAD, D3D12_RANGE};
        let size = len.next_multiple_of(1 << 16);
        let host = host()?;
        let pool = crate::hostmem::Pool::FedHeap;
        let direct = if crate::heapfeed::direct_wanted(host.gpu_upload_supported()) {
            host.uav_buffer_in_heap_of(pool, size, LEAD, D3D12_HEAP_TYPE_GPU_UPLOAD)
                .and_then(|(buffer, heap)| {
                    let mut at: *mut std::ffi::c_void = std::ptr::null_mut();
                    // SAFETY: a live buffer in a CPU-mappable heap; an empty read
                    // range states the CPU only writes and never reads back.
                    let mapped = unsafe {
                        buffer.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut at))
                    };
                    let made = mapped.is_ok().then(|| {
                        let owner = buffer.clone();
                        // SAFETY: unmaps the buffer mapped above once on drop.
                        let unmap: Box<dyn FnOnce() + Send> = Box::new(move || unsafe { owner.Unmap(0, None) });
                        crate::heapfeed::Mapped::new(at.cast(), size as usize, unmap)
                    });
                    match made.flatten() {
                        Some(m) => Some((buffer, heap, m)),
                        None => {
                            tracing::warn!(
                                "the fed graphics heap: its GPU upload buffer could not be mapped; fed through copies"
                            );
                            None
                        }
                    }
                })
        } else {
            None
        };
        let (buffer, heap, mapped) = match direct {
            Some((buffer, heap, m)) => (buffer, heap, Some(m)),
            None => {
                let (buffer, heap) = host.uav_buffer_in_heap(pool, size, LEAD)?;
                (buffer, heap, None)
            }
        };
        crate::host::name(&buffer, || format!("the title's graphics heap {start:#x}+{len:#x}, fed in the card's memory"));
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let mut shadow = Shadow::new(buffer, std::ptr::null_mut(), gpu, start, len);
        *shadow.watched.get_mut() = NOT_WATCHED;
        shadow.owned = true;
        shadow.fed = true;
        shadow.room_width = size;
        shadow.lines = Some(Lines { heap, bytes: size, made: Mutex::new(Vec::new()) });
        Some((shadow, mapped))
    }

    /// Whether the copy's bytes can be had in a buffer on another element
    /// grid ([`Shadow::on_element`]): the fed heap.
    pub(crate) fn has_grids(&self) -> bool {
        self.lines.is_some()
    }

    /// A host buffer showing the copy's bytes in which title address
    /// `address` lies a whole number of `element`s from the buffer's first
    /// byte: the buffer, the offset of `address` in it, and its bytes.
    /// `None` if the copy has no such buffer.
    ///
    /// A host typed buffer view begins a whole number of elements into its
    /// buffer (`FirstElement`); the console's begins at any address on 4
    /// bytes. The title's views of 12-byte elements (R32G32B32: the entity
    /// boxes `CS_ShadowTileClassify` reads, which the title puts on a
    /// transient page on 16 bytes each frame) are so on an element of the
    /// copy's buffer one time in three, and the other two the view read
    /// nothing. A buffer placed in the same host heap 64 KiB further moves
    /// the grid by 65,536 mod 12 = 4 bytes, so a buffer from the heap's 0th,
    /// 1st or 2nd line has such a view on an element.
    ///
    /// The fed heap's copy is placed in a heap of the layer's for this
    /// ([`Shadow::fed_copy`]), [`LEAD`] bytes up: the buffers from its other
    /// lines take no memory and show the copy's bytes, which
    /// reach the card through the copy's own buffer alone (the feed's
    /// copies, in submissions of their own ahead of the lists'; shaders'
    /// writes). No aliasing barrier is recorded between a list's write
    /// through the copy's buffer and its read of the same bytes through
    /// one of these, which D3D12 asks for of overlapping placed resources
    /// within one submission: the host is taken to read a buffer's bytes
    /// where they lie.
    ///
    /// A view in the copy's first lines has no line above the copy's start
    /// below it: its buffer starts in the [`LEAD`] lines below the copy,
    /// whose bytes no view reads (a view begins in the copy). Every other
    /// copy is a buffer of its own with no heap to place in: its views off
    /// its elements are left null. Unordered views off an element are not
    /// made here at all (`crate::descriptor::host` `buffer_uav`).
    pub(crate) fn on_element(&self, address: u64, element: u64) -> Option<(ID3D12Resource, u64, u64)> {
        let lines = self.lines.as_ref()?;
        let offset = address.checked_sub(self.start)?;
        let from = grid_start(offset, element, LEAD)?;
        let end = LEAD + lines.bytes;
        if from >= end {
            return None;
        }
        let bytes = end - from;
        let at = LEAD + offset - from;
        let mut made = lines.made.lock();
        if let Some(buffer) = made.iter().find(|m| m.0 == from) {
            return Some((buffer.1.clone(), at, bytes));
        }
        let buffer = host()?.uav_buffer_from(&lines.heap, from, bytes)?;
        crate::host::name(&buffer, || {
            format!("the title's graphics heap fed in the card's memory from {from:#x}, for typed views on an element")
        });
        tracing::debug!(
            "fed graphics heap: a buffer of {} MB placed at {from:#x} of its host heap of {} MB for typed buffer views of \
             {element}-byte elements on its element grid",
            bytes >> 20,
            end >> 20
        );
        made.push((from, buffer.clone()));
        Some((buffer, at, bytes))
    }

    /// Whether this is the fed heap ([`Shadow::fed_copy`]).
    pub(crate) fn fed(&self) -> bool {
        self.fed
    }

    /// Whether what shaders write stays in the host buffer with nothing to
    /// declare, compare or copy back: the fed heap (its card buffer holds
    /// the card's writes alone).
    pub(crate) fn writes_stay(&self) -> bool {
        self.fed
    }

    /// The readback object this is the copy of (`crate::copyback`).
    pub(crate) fn readback(&self) -> Option<&Arc<crate::copyback::readbacks::Readback>> {
        self.readback.as_ref()
    }

    /// Whether this is the copy of a buffer object of `crate::bufobj`'s
    /// class ([`Shadow::uploaded_copy`]).
    pub(crate) fn uploaded(&self) -> bool {
        self.uploaded.is_some()
    }

    /// Diagnostics (the bind path's repeat check, `crate::draw`): the buffer
    /// object this is the copy of.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn object(&self) -> Option<&Arc<crate::bufobj::Object>> {
        self.uploaded.as_ref()
    }

    /// The copy of the buffer object `object` (`crate::bufobj`): as
    /// [`Shadow::owned_copy`]'s, a buffer in the card's memory of the
    /// object's size on 64 KiB, made zeroed, that no CPU maps; counted
    /// apart from the copies of memory the GPU owns.
    ///
    /// On a UMA host (`crate::host::wb_uploads`), for an object of up to
    /// 512 KiB ([`direct_size_ok`]), the buffer is in write-back `L0`
    /// memory the CPU maps for good, and title memory's bytes are
    /// written into it directly, only the changed ones at a lock's close
    /// ([`direct_object_upload`]); placed as elsewhere where it cannot be
    /// made. Ported from neon-agi/tequila `3b383a4`.
    ///
    /// On a discrete card with a resizable BAR
    /// (`crate::host::rebar_direct_uploads`) the same, in `GPU_UPLOAD`
    /// memory, which the CPU never reads: the copy has a [`Mirror`], and both
    /// are filled here, with no lock of the table held; [`lookup`] writes
    /// what changed since.
    fn uploaded_copy(object: Arc<crate::bufobj::Object>) -> Option<Shadow> {
        let (start, len) = (object.start as u64, object.len as u64);
        let size_64k = len.next_multiple_of(1 << 16);
        let mut actual_size = size_64k;
        let mut slab = None;
        let (buffer, data, direct, lease) = match direct_made(direct_kinds(DirectOf::Object, len), size_64k) {
            Some(made) => (made.buffer, made.data, made.kind, made.lease),
            None => {
                let place_copyheap = || {
                    crate::copyheaps::buffer(size_64k, |heap, offset| {
                        host()?.owned_title_buffer(size_64k, Some((heap, offset)), false)
                    })
                };
                let mut place_slab = || {
                    let (heap, offset, placed, width, tight) = crate::ownedslab::place(len)?;
                    let buffer = host()?
                        .owned_title_buffer(width, Some((&heap, offset)), tight)
                        .filter(|buffer| crate::poolheap::hold(buffer, &heap))?;
                    actual_size = width;
                    slab = Some(placed);
                    Some(buffer)
                };
                let placed = if crate::cardmem::prefer_copyheaps_first() {
                    place_copyheap().or_else(&mut place_slab)
                } else {
                    place_slab().or_else(place_copyheap)
                };
                let buffer = match placed {
                    Some(buffer) => buffer,
                    None => host()?.uav_buffer(crate::hostmem::Pool::Copies, size_64k)?,
                };
                (buffer, std::ptr::null_mut(), Direct::No, None)
            }
        };
        if direct == Direct::No {
            crate::host::name(&buffer, || {
                format!("buffer object {start:#x}+{len:#x}, uploaded")
            });
        } else {
            crate::host::name(&buffer, || {
                format!(
                    "buffer object {start:#x}+{len:#x}, uploaded ({} {direct:?})",
                    direct_host(&lease)
                )
            });
        }
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let mut shadow = Shadow::new(buffer, data, gpu, start, len);
        *shadow.watched.get_mut() = NOT_WATCHED;
        shadow.owned = true;
        shadow.slab = slab;
        shadow.direct = direct;
        shadow._rebar = lease;
        shadow.room_width = actual_size;
        shadow.uploaded = Some(object);
        if direct == Direct::GpuUpload {
            // SAFETY: the new copy's mapping, of `size_64k` bytes, which no
            // other thread knows of.
            *shadow.direct_lock.get_mut() =
                Some(unsafe { mirrored_fill(data, start as usize, len as usize) });
        }
        UPLOADED_LIVE[0].fetch_add(1, Ordering::Relaxed);
        UPLOADED_LIVE[1].fetch_add(actual_size, Ordering::Relaxed);
        Some(shadow)
    }

    /// `[address, address + len)` cut to the buffer, as offsets in the copy.
    fn inside(&self, address: usize, len: usize) -> (usize, usize) {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let from = address.clamp(start, end);
        (from - start, (address + len).clamp(from, end) - start)
    }

    /// Shaders of `list` may write `[address, address + len)` of the copy
    /// (unordered access): after the list's submission has run, the range
    /// is copied back into title memory, where the title reads it; until
    /// then no refresh copies title memory over it. Call after the
    /// [`Shadow::refresh`] that gives the shaders the title's data.
    ///
    /// shortcut: what shaders wrote is found by keeping the range's bytes
    /// before the submission (a copy per declared range and submission);
    /// a GPU-side dirty mask would save that if big ranges make it slow.
    #[track_caller]
    pub(crate) fn gpu_writes(self: &Arc<Self>, list: &HostList, address: u64, len: u64) {
        let _zone = vx_tracy::zone_fine!("mirror: shader writes declared");
        // The fed heap: what shaders write stays in its card buffer, and
        // nothing comes back (the title's CPU reads none of it). The list
        // holds it, as any copy it uses.
        if self.fed {
            list.hold_copy(self);
            return;
        }
        let len = len.min(self.left(address));
        // A buffer object's copy: shaders writing it is a fault of the
        // class's rule. The object leaves the class (mirrored from its next
        // lookup); what these shaders write stays in this copy.
        if let Some(object) = &self.uploaded {
            object.leave(crate::bufobj::Leave::ShaderWrites);
            list.hold_copy(self);
            return;
        }
        // Memory the GPU owns: what shaders write stays in the copy; of a
        // readback object it is copied back behind the submission.
        if self.owned {
            if self.pieces {
                crate::pieces::gpu_written(address, len);
            }
            list.hold_copy(self);
            if self.readback.is_some() {
                list.note_readback(self, address as usize, len as usize);
            }
            #[cfg(feature = "diagnostics")]
            crate::regions::unbacked(address as usize, len as usize);
            return;
        }
        list.defer_gpu_write(self, address as usize, len as usize);
    }

    /// At submission: a card copy of a flight writes `[address, address +
    /// len)` of this copy from another copy's bytes (`crate::host`'s
    /// refreshes done on the card, its `Closed` ranges). As [`Shadow::writing`]
    /// for refreshes (they leave the range alone until the flight lands)
    /// and for the flights' counts, but with no snapshot: nothing of such a
    /// range is put back into title memory, and the title's bytes are not
    /// put in beside it either ([`Shadow::merge_under_writes`]: the card
    /// copy would write over them).
    ///
    /// Five runs: these ranges were declared with `writing`, and in
    /// windows mapped in the card's memory ([`WINDOW_MAPPED_MOST`]) its
    /// snapshot read them over the bus, write-combined:
    /// under 1 MB a frame took the snapshots from 2.3 ms (a run that had no
    /// such ranges) to 26-120 ms, 62% of the submitting thread (a run's
    /// profile: `copy_jobs` in `take_snapshots`, the loads of the copy).
    pub(crate) fn closing(&self, address: usize, len: usize) {
        if self.owned {
            return;
        }
        let range = (address, address + len);
        let mut pending = self.pending.lock();
        self.flights.lock().declare(range, PREPARED.load(Ordering::Relaxed));
        if pending.contains(&range) {
            return;
        }
        pending.push(range);
        pending.closed.insert(range);
    }

    /// At submission, after the range's refresh: a submitted list's shaders
    /// write this range. Its bytes are kept to tell later what the GPU wrote:
    /// one snapshot per copy and submission, each byte taken once, when the
    /// first range holding it is declared (the world declares overlapping
    /// views of its 174 MB heap dozens of times, from different offsets: a
    /// snapshot grown to cover each was copied whole every time), in reused
    /// memory (fresh snapshots cost ~2.3 million page faults per world
    /// frame).
    pub(crate) fn writing(&self, address: usize, len: usize) {
        if self.owned {
            return;
        }
        if self.mapped {
            MAPPED[3].fetch_add(1, Ordering::Relaxed);
        }
        let range = (address, address + len);
        let mut pending = locked(&self.pending, 2);
        #[cfg(feature = "diagnostics")]
        {
            SNAP_STATS[0].fetch_add(1, Ordering::Relaxed);
            SNAP_STATS[1].fetch_add(pending.len() as u64, Ordering::Relaxed);
        }
        // Counted for this submission (once), whether or not an earlier one
        // still holds the range (the copy-back runs on its own thread).
        {
            let mut flights = locked(&self.flights, 3);
            #[cfg(feature = "diagnostics")]
            SNAP_STATS[11].fetch_add(flights.0.len() as u64, Ordering::Relaxed);
            flights.declare(range, PREPARED.load(Ordering::Relaxed));
        }
        // Dispatches declare the same ranges thousands of times. A range
        // declared closed only (`closing`) has no snapshot yet: it gets one
        // now, as a range shaders write.
        if pending.contains(&range) {
            if !pending.closed(&range) || self.card.is_some() {
                return;
            }
            pending.closed.remove(&range);
        }
        // In the card's memory: no snapshot. What shaders wrote is found on
        // the card (`Host::card_before` reads the declared ranges from the
        // lists).
        if self.card.is_some() {
            pending.push(range);
            return;
        }
        // The parts no declared range holds yet: their bytes are taken now,
        // just after the range's refresh (a part declared earlier has not
        // been refreshed since, and keeps the bytes taken then).
        let mut parts: SmallRanges = smallvec![self.inside(address, len)];
        for &(a, e) in pending.iter() {
            // (Most declared ranges lie elsewhere in the copy. A closed
            // range has no bytes in the snapshot.)
            if e <= address || a >= address + len || (a, e) == range || pending.closed(&(a, e)) {
                continue;
            }
            let (a, e) = self.inside(a, e - a);
            let mut rest = SmallRanges::new();
            for (from, to) in parts {
                if e <= from || a >= to {
                    rest.push((from, to));
                    continue;
                }
                if from < a {
                    rest.push((from, a));
                }
                if e < to {
                    rest.push((e, to));
                }
            }
            parts = rest;
        }
        pending.push(range);
        let taken: usize = parts.iter().map(|&(from, to)| to.saturating_sub(from)).sum();
        BACK_CLASS[usize::from(!self.window)].fetch_add(taken as u64, Ordering::Relaxed);
        if self.mapped {
            mapped_read(0, taken);
        }
        let total = self.len as usize;
        let mut before = locked(&self.before, 4);
        #[cfg(feature = "diagnostics")]
        let made = std::time::Instant::now();
        let snapshot = before.get_or_insert_with(|| {
            #[cfg(feature = "diagnostics")]
            SNAP_STATS[6].fetch_add(1, Ordering::Relaxed);
            pooled(total)
        });
        #[cfg(feature = "diagnostics")]
        SNAP_STATS[7].fetch_add(made.elapsed().as_micros() as u64, Ordering::Relaxed);
        let at = snapshot.as_mut_ptr() as usize;
        // Noted, and taken with the submission's other snapshots when its
        // refreshes are done (`take_snapshots`): the range is declared from
        // here on, so nothing changes its bytes before then. The snapshot's
        // memory stays where it is until the range is done with
        // (`copy_back_done`).
        #[cfg(feature = "diagnostics")]
        SNAP_STATS[10].fetch_add(taken as u64, Ordering::Relaxed);
        let mut snaps = SNAPS.lock();
        let data = self.data as usize;
        snaps.extend(parts.into_iter().filter(|&(from, to)| from < to).map(|(from, to)| (data + from, at + from, to - from)));
    }

    /// After the submission ran: copies the bytes its shaders wrote back
    /// into title memory (unmapped pages left alone), and only those: the
    /// title's threads write the same buffers while the GPU runs (its
    /// command memory shares the big GPU heap with what shaders write), and
    /// putting back the copy's older bytes there broke the title's own
    /// records (a fence list read as -1, title+0x4e9b54a). So not the
    /// title's bytes either, as they were read a moment before: only the
    /// runs of bytes the GPU changed are stored ([`merge_piece`],
    /// [`store_runs`]). Returns the bytes
    /// written. The range must lie in ranges declared with
    /// [`Shadow::writing`] and not yet done: `Host::execute` passes the
    /// union of a submission's ranges, each byte once, then calls
    /// [`Shadow::copy_back_done`]. `found` is the pieces of the range that
    /// differ from the snapshot, found beforehand ([`find_all`]).
    pub(crate) fn copy_back_with(&self, address: usize, len: usize, found: Vec<(usize, usize)>) -> usize {
        let _zone = vx_tracy::zone!("what shaders wrote: copy back");
        // (Memory the GPU owns has no declared ranges to put back.)
        if self.owned {
            return 0;
        }
        let snapshot = self.before.lock();
        let mut written = 0;
        let (from, to) = self.inside(address, len);
        let start = self.start as usize;
        self.compared(from, to);
        if let Some(before) = &*snapshot
            && from < to
        {
            // SAFETY: `writing` set the snapshot's bytes of every declared
            // range, at the copy's offsets.
            let before = unsafe { std::slice::from_raw_parts(before.as_ptr().add(from), to - from) };
            // By 64 KiB piece: title memory read only where the GPU wrote.
            let differing = found;
            #[cfg(feature = "diagnostics")]
            let syncing = {
                use crate::copystat::{C, add};
                add(C::BackDiffer, differing.len() as u64);
                std::time::Instant::now()
            };
            // The pieces' guards opened together.
            self.opening(differing.iter().copied());
            // Sized to each stretch read (`back_piece`): a zeroed 64 KiB per
            // range, most of whose ranges differ nowhere, was most of the
            // work for small ranges.
            let (mut title, mut runs) = (Vec::new(), Vec::new());
            for (at, n) in differing {
                // SAFETY: inside the mapping; only the submitting thread
                // writes it.
                let host = unsafe { std::slice::from_raw_parts_mut(self.data.add(at), n) };
                let old = &before[at - from..at - from + n];
                let read = |first: usize, title: &mut [u8]| crate::host::read_into((start + at + first) as *const u8, title);
                let Some(first) = back_piece(host, old, &mut title, &mut runs, read) else {
                    continue;
                };
                // Only the runs the GPU changed ([`merge_piece`]).
                written += store_runs(start + at + first, &title, &runs);
            }
            // Our write shows as a title write at the copy's next refresh,
            // which copies those pages once more (some dozens of MB a
            // frame). Asking about the whole range here, to note them
            // current, cost more: 19-31 askings a frame over 110-174 MB of
            // view memory, each a walk of its guards.
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::BackSyncUs, syncing.elapsed().as_micros() as u64);
        }
        written
    }

    /// Offsets `[from, to)` of the copy are compared with the snapshot: for
    /// the frame line's counts.
    fn compared(&self, from: usize, to: usize) {
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::BackCompared, (to - from) as u64);
        let (bytes, ranges) = if self.window { (2, 5) } else { (3, 6) };
        BACK_CLASS[bytes].fetch_add((to - from) as u64, Ordering::Relaxed);
        BACK_CLASS[ranges].fetch_add(1, Ordering::Relaxed);
        if !self.window && self.len >= 1 << 20 {
            BACK_CLASS[4].fetch_add((to - from) as u64, Ordering::Relaxed);
        }
    }

    /// The relay: the declared range `[address, address + len)` of a copy
    /// in the PC's memory is about to be looked through
    /// (`crate::shadow::find_all`) by the thread that settles: counted as
    /// [`Shadow::copy_back_with`] counts it.
    pub(crate) fn relay_compared(&self, address: usize, len: usize) {
        let (from, to) = self.inside(address, len);
        self.compared(from, to);
    }

    /// The relay, for a copy in the PC's memory: offsets `[at, at + n)`
    /// are a 64 KiB piece of a declared range that differed from the
    /// snapshot when it was looked through. What the card wrote there
    /// since the snapshot was last brought up goes into title memory, those
    /// bytes only ([`merge_piece`]), and the stretch from the first to the
    /// last of them into the snapshot, so that the next flight's merge
    /// finds only what the card writes from now on.
    /// The copy is read once and never written: a later flight's shaders
    /// may be writing it at this moment. Under the snapshot's lock, which
    /// [`Shadow::merge_under_writes`] holds while it reads title memory
    /// and puts the title's bytes into the copy and the snapshot: the two
    /// never see each other half done. `now` and `title` are scratch
    /// memory. Returns the bytes written to title memory.
    pub(crate) fn relay_merge(&self, at: usize, n: usize, now: &mut Vec<u8>, title: &mut Vec<u8>) -> usize {
        let start = self.start as usize;
        if self.card.is_some() || self.owned || n == 0 || at + n > self.len as usize {
            return 0;
        }
        let mut snapshot = self.before.lock();
        let Some(before) = snapshot.as_mut() else {
            let (id, start) = (self.id, self.start as usize);
            race(4, || format!("copy {id}: merge of {:#x}+{n:#x} found no snapshot", start + at));
            return 0;
        };
        if self.mapped {
            mapped_read(3, n);
        }
        now.clear();
        now.reserve(n);
        // SAFETY: inside the copy's mapping (checked above), read into
        // room just reserved; the card may write the mapping meanwhile, and
        // each byte read is one it held at some moment.
        unsafe {
            std::ptr::copy_nonoverlapping(self.data.add(at), now.as_mut_ptr(), n);
            now.set_len(n);
        }
        // SAFETY: the snapshot's allocation holds the copy's length
        // (`writing`), and these offsets are in a range declared and not
        // done with, whose bytes it holds; nothing else touches them
        // without the lock held here.
        let held = unsafe { std::slice::from_raw_parts_mut(before.as_mut_ptr().add(at), n) };
        let Some(first) = first_difference(now, held) else {
            return 0;
        };
        let last = last_difference(now, held).unwrap_or(first);
        let (at, n) = (at + first, last + 1 - first);
        let (now, held) = (&now[first..=last], &mut held[first..=last]);
        title.clear();
        title.resize(n, 0);
        // Title memory not there: looked at again when the next flight
        // that declared the range lands (the snapshot stays as it is).
        if !crate::host::read_into((start + at) as *const u8, title) {
            let id = self.id;
            race(5, || format!("copy {id}: merge of {:#x}+{n:#x} left, title memory not there", start + at));
            return 0;
        }
        let mut runs = Vec::new();
        merge_piece(now, held, title, 0, &mut runs);
        held.copy_from_slice(now);
        store_runs(start + at, title, &runs)
    }

    /// After [`Shadow::copy_back_with`] of a submission's ranges: every submitted
    /// step that declared one of `ranges` (`(address, end)`, as declared) is
    /// done with it (one submission runs at a time), and the snapshot with
    /// the last range.
    ///
    /// Several submissions may hold a range: `ranges` are
    /// those of one of them (each once), and a range is done with when the
    /// last submission that declared it is ([`Flights`]).
    pub(crate) fn copy_back_done(&self, ranges: &[(usize, usize)]) {
        let mut pending = self.pending.lock();
        let free = self.flights.lock().done(ranges);
        if !free.is_empty() {
            if free.len() <= 8 {
                pending.retain(|r| !free.contains(r));
            } else {
                let free: crate::host::FastSet<(usize, usize)> = free.into_iter().collect();
                pending.retain(|r| !free.contains(r));
            }
        }
        if !pending.is_empty() || self.card.is_some() {
            return;
        }
        let mut before = self.before.lock();
        if let Some(bytes) = before.take() {
            drop(before);
            // Parts noted for the snapshot and not yet taken: none, if
            // nothing declared is released early (the lock order is
            // `pending`, `before`, `SNAPS`, as in `writing`).
            {
                let (lo, hi) = (bytes.as_ptr() as usize, bytes.as_ptr() as usize + bytes.capacity());
                let snaps = SNAPS.lock();
                let noted = snaps.iter().filter(|&&(_, to, _)| to >= lo && to < hi).count();
                if noted > 0 {
                    let (id, start) = (self.id, self.start);
                    race(2, || format!("copy {id} at {start:#x}: snapshot given back with {noted} parts noted, {} ranges released now", ranges.len()));
                }
            }
            give_back(bytes);
        }
    }

    /// Whether `range` (address, end) is among the ranges shaders may be
    /// writing ([`Shadow::writing`], [`Shadow::closing`]) not yet done.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn holds(&self, range: (usize, usize)) -> bool {
        self.pending.lock().contains(&range)
    }

    /// Whether shaders of a submission not yet copied back may be writing
    /// the copy.
    pub(crate) fn writes_pending(&self) -> bool {
        !self.pending.lock().is_empty()
    }

    /// Whether [`Shadow::update`] of `[address, address + len)` would leave
    /// title bytes behind, and why: a range shaders may be writing holds a
    /// page the title wrote since the copy last took it. The answer comes
    /// from the write-watch journal alone, as the submission's one asking
    /// left it (`crate::watch::asked_any`); where the journal cannot say it is
    /// yes. A page the copy never took whole counts as written if the title
    /// ever wrote it. Why: 0 the memory
    /// is not write-watched, 1 the submission's asking did not cover the
    /// range (view memory that is guarded and not write-watched), 2 the
    /// journal has a page there that the title wrote since the copy took
    /// it (whole 64 KiB pages: the title may have written other bytes of
    /// the page than the declared ones).
    pub(crate) fn stale_why(&self, address: usize, len: usize) -> Option<usize> {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        if from >= to {
            return None;
        }
        let busy: Vec<(usize, usize)> = self
            .pending
            .lock()
            .iter()
            .filter(|&&(a, e)| a < to && e > from)
            .map(|&(a, e)| (a.max(from), e.min(to)))
            .collect();
        if busy.is_empty() {
            return None;
        }
        if self.watched.load(Ordering::Relaxed) == NOT_WATCHED {
            return Some(0);
        }
        let base = start / PAGE;
        let copied = self.copied.lock();
        // Whether one such page exists is all that is asked: the journal is
        // walked in place and stops at the first (no list of the pages).
        busy.into_iter().find_map(|(a, e)| {
            match crate::watch::asked_any(a, e, |page, write| {
                page >= base && copied.get(page - base).is_none_or(|&at| at == 0 || write > at)
            }) {
                Some(stale) => stale.then_some(2),
                None => Some(1),
            }
        })
    }

    /// Where [`Shadow::stale_why`] says yes: puts the bytes the
    /// title changed into the copy, in the ranges shaders may be writing,
    /// and only those bytes, so that what the shaders write beside them
    /// stays (`crate::host::late`). For each page of such a range
    /// that the title wrote since the copy last took it, title memory as
    /// it is now is compared with what the copy held when the range was
    /// given to the shaders: the copy's CPU side for a copy in the card's
    /// memory (the changed runs go up before the next submission, each a
    /// copy of its own bytes, `runs_left` of them at most), the snapshot
    /// for the others (the changed bytes go into the copy and into the
    /// snapshot, so the compare after the card ran takes them for the
    /// title's and not the shaders').
    ///
    /// Whether the caller must still settle the flights: the journal
    /// cannot say what was written, a snapshot is missing, or `runs_left`
    /// ran out. Pages done before that stay done.
    pub(crate) fn merge_under_writes(&self, address: usize, len: usize, runs_left: &mut usize) -> bool {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        // Memory the GPU owns: the title's bytes are never put in.
        if from >= to || self.owned {
            return false;
        }
        // Not the closed ranges ([`Shadow::closing`]): a card copy of a
        // flight writes them over whatever is put in now, and the step
        // that reads them is itself done on the card behind it.
        let busy: Vec<(usize, usize)> = {
            let pending = self.pending.lock();
            pending
                .iter()
                .filter(|&&(a, e)| a < to && e > from && !pending.closed(&(a, e)))
                .map(|&(a, e)| (a.max(from), e.min(to)))
                .collect()
        };
        if busy.is_empty() {
            return false;
        }
        if self.watched.load(Ordering::Relaxed) == NOT_WATCHED {
            MERGE_SETTLES[0].fetch_add(1, Ordering::Relaxed);
            return true;
        }
        let base = start / PAGE;
        let mut title = vec![0u8; PAGE];
        for (a, e) in busy {
            // As the refresh itself asks (`update_free`): the journal if
            // the submission's asking covered the range, else the kernel,
            // else the guards. The journal alone said nothing for copies
            // of view memory, which is guarded and not write-watched, and
            // those were all of one run's cases: the flights were settled
            // 4-5 times a frame for "0 pages looked at".
            let Some((now, written)) = crate::watch::writes(a, e) else {
                MERGE_SETTLES[1].fetch_add(1, Ordering::Relaxed);
                return true;
            };
            let stale: Vec<usize> = {
                let copied = self.copied.lock();
                written
                    .into_iter()
                    .filter(|&(page, write)| page >= base && copied.get(page - base).is_none_or(|&at| at == 0 || write > at))
                    .map(|(page, _)| page)
                    .collect()
            };
            for page in stale {
                let (lo, hi) = ((page * PAGE).max(a), ((page + 1) * PAGE).min(e));
                if lo >= hi {
                    continue;
                }
                let n = hi - lo;
                let title = &mut title[..n];
                // The lock of the copy's reference (the snapshot, or the
                // CPU's side of a copy in the card's memory), from before
                // title memory is read until the title's bytes are in: with
                // the copy-back on its own thread (the module's notes) that thread
                // puts what the card wrote into title memory and into the
                // reference under the same lock, and a page read before
                // such a merge and compared after it would take the card's
                // bytes for the title's.
                let mut before = self.before.lock();
                // A page that is not there is left as it is, and looked at
                // again next time.
                if !crate::host::read_into(lo as *const u8, title) {
                    continue;
                }
                MERGED[0].fetch_add(1, Ordering::Relaxed);
                let at = lo - start;
                if self.card.is_some() {
                    // SAFETY: inside the mapping of the copy's CPU side,
                    // which only the submitting thread writes.
                    let held = unsafe { std::slice::from_raw_parts_mut(self.data.add(at), n) };
                    let runs = changed_runs(title, held);
                    if runs.len() > *runs_left {
                        MERGE_SETTLES[3].fetch_add(1, Ordering::Relaxed);
                        return true;
                    }
                    *runs_left -= runs.len();
                    for (r, m) in runs {
                        held[r..r + m].copy_from_slice(&title[r..r + m]);
                        self.card_changed(at + r, at + r + m);
                        MERGED[1].fetch_add(1, Ordering::Relaxed);
                        MERGED[2].fetch_add(m as u64, Ordering::Relaxed);
                    }
                } else {
                    let Some(snapshot) = before.as_mut() else {
                        MERGE_SETTLES[2].fetch_add(1, Ordering::Relaxed);
                        return true;
                    };
                    // SAFETY: the snapshot's allocation holds the copy's
                    // bytes at the copy's offsets (`writing`), and these
                    // are in a declared range.
                    let held = unsafe { std::slice::from_raw_parts_mut(snapshot.as_mut_ptr().add(at), n) };
                    for (r, m) in changed_runs(title, held) {
                        // SAFETY: inside the copy's mapping. The card may be
                        // writing the copy beside these bytes; they are
                        // written here and nothing around them.
                        unsafe { std::ptr::copy_nonoverlapping(title.as_ptr().add(r), self.data.add(at + r), m) };
                        held[r..r + m].copy_from_slice(&title[r..r + m]);
                        MERGED[1].fetch_add(1, Ordering::Relaxed);
                        MERGED[2].fetch_add(m as u64, Ordering::Relaxed);
                    }
                }
                drop(before);
                // Taken, if the range holds all of the page that is in the
                // copy; else the rest of it is the refresh's, which notes
                // only whole pages, and the page is looked at again.
                if (page * PAGE).max(start) >= a && ((page + 1) * PAGE).min(end) <= e {
                    let mut copied = self.copied.lock();
                    if let Some(at) = copied.get_mut(page - base) {
                        *at = now;
                    }
                }
            }
        }
        false
    }

    /// At submission: copies what changed of `[address, address + len)`
    /// since it was last copied (all of it if the memory is not
    /// write-watched). Returns the bytes copied.
    pub(crate) fn update(&self, address: usize, len: usize) -> usize {
        let _zone = vx_tracy::zone_fine!("mirror: bring a range up to date");
        // Memory the GPU owns: the copy holds its bytes.
        if self.owned {
            return 0;
        }
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        if from >= to {
            return 0;
        }
        let mut busy: Vec<(usize, usize)> = self
            .pending
            .lock()
            .iter()
            .copied()
            .filter(|&(a, e)| a < to && e > from)
            .collect();
        // Diagnostics: the bytes left alone under shader writes
        // (`crate::askwhy`).
        #[cfg(feature = "diagnostics")]
        if !busy.is_empty() && crate::askwhy::on() {
            let left: usize = outside(from, to, busy.clone()).iter().map(|r| r.1 - r.0).sum();
            crate::askwhy::busy(to - from - left);
        }
        // Diagnostics: the write-combined heap's bytes asked about, by
        // class (`crate::wcheap`).
        #[cfg(feature = "diagnostics")]
        if crate::regions::meets_wc_heap(from, to - from) {
            crate::wcheap::refresh(&self.held, &outside(from, to, busy.clone()));
        }
        // Final ranges there (`crate::finals`): taken once per generation,
        // never asked about; the rest as below.
        if crate::finals::touches(from, to) {
            if let Some(bytes) = self.update_final(&outside(from, to, busy.clone())) {
                return bytes;
            }
        }
        if !busy.is_empty() {
            // Around ranges shaders are writing: the gaps, each as below
            // (in the world most submissions have such ranges; copying the
            // gaps whole cost ~1 s per frame).
            busy.sort_unstable();
            let mut gaps = Vec::new();
            let mut at = from;
            for (a, e) in busy {
                if a > at {
                    gaps.push((at, a));
                }
                at = at.max(e);
            }
            if at < to {
                gaps.push((at, to));
            }
            #[cfg(feature = "diagnostics")]
            {
                GAPS[0].fetch_add(1, Ordering::Relaxed);
                GAPS[1].fetch_add(gaps.len() as u64, Ordering::Relaxed);
            }
            return gaps.into_iter().map(|(a, e)| self.update_free(a, e)).sum();
        }
        self.update_free(from, to)
    }

    /// [`Shadow::update`] of `gaps` (in order, apart; where no shader
    /// writes) when final ranges lie there (`crate::finals::refresh`):
    /// their parts the copy does not hold at their generation are copied,
    /// the others left alone with nothing asked, and the rest of each gap
    /// is brought up to date as
    /// [`Shadow::update_free`] does ([`Shadow::update_pieces`]). `None`
    /// (nothing done) if no final range meets a gap.
    fn update_final(&self, gaps: &[(usize, usize)]) -> Option<usize> {
        let mut any = false;
        let mut bytes = 0;
        // The parts outside final ranges, each with its gap.
        let mut pieces: Vec<(usize, usize, (usize, usize))> = Vec::new();
        for &(from, to) in gaps {
            let once = |a: usize, b: usize| {
                #[cfg(feature = "diagnostics")]
                crate::regions::why(a, b, crate::regions::Why::Final);
                self.copy(a, b)
            };
            match crate::finals::refresh(&self.held, from, to, crate::finals::Path::Refresh, once) {
                Some((plain, copied)) => {
                    any = true;
                    bytes += copied;
                    pieces.extend(plain.into_iter().map(|(a, b)| (a, b, (from, to))));
                }
                None => pieces.push((from, to, (from, to))),
            }
        }
        if !any {
            return None;
        }
        #[cfg(feature = "diagnostics")]
        if crate::askwhy::on() {
            let all: usize = gaps.iter().map(|g| g.1 - g.0).sum();
            let plain: usize = pieces.iter().map(|p| p.1 - p.0).sum();
            crate::askwhy::finals(all - plain);
        }
        Some(bytes + self.update_pieces(&pieces))
    }

    /// Brings `pieces` (in order, apart; each with the gap of
    /// [`Shadow::update`] it lies in) up to date as [`Shadow::update_free`]
    /// does, where the rest of their gaps is final ranges just brought up
    /// to date. The pieces of a gap whose pages meet are one asking of the
    /// write watch or the guards; a final range that covers a whole page
    /// between two pieces splits them, and its pages are not asked about. A
    /// page is noted copied if its gap holds all of it that is in the copy:
    /// the bytes of it outside the pieces are final and in the copy.
    fn update_pieces(&self, pieces: &[(usize, usize, (usize, usize))]) -> usize {
        let mut bytes = 0;
        let mut i = 0;
        while i < pieces.len() {
            let span = pieces[i].2;
            let mut k = i + 1;
            while k < pieces.len() && pieces[k].2 == span && pieces[k].0 / PAGE <= (pieces[k - 1].1 - 1) / PAGE + 1 {
                k += 1;
            }
            let group: Vec<(usize, usize)> = pieces[i..k].iter().map(|&(a, b, _)| (a, b)).collect();
            i = k;
            let (first, last) = (group[0].0, group[group.len() - 1].1);
            if self.watched.load(Ordering::Relaxed) != NOT_WATCHED {
                #[cfg(feature = "diagnostics")]
                let asking = std::time::Instant::now();
                if let Some((now, written)) = crate::watch::writes(first, last) {
                    self.watched.store(1, Ordering::Relaxed);
                    #[cfg(feature = "diagnostics")]
                    {
                        crate::watch::observe(first, last);
                        let us = asking.elapsed().as_micros() as u64;
                        crate::regions::asked(first, us);
                        crate::askwhy::asked(first, last, us);
                    }
                    let copied = self.copy_stale_pieces(&group, span, now, &written);
                    #[cfg(feature = "diagnostics")]
                    {
                        use crate::copystat::{C, add};
                        let asked: usize = group.iter().map(|r| r.1 - r.0).sum();
                        add(C::Checked, asked as u64);
                        add(C::Unchanged, asked.saturating_sub(copied) as u64);
                    }
                    bytes += copied;
                    continue;
                }
                self.watched.store(NOT_WATCHED, Ordering::Relaxed);
            }
            // Not watched (or nothing asked): copied whole.
            bytes += group.iter().map(|&(a, b)| self.update_free(a, b)).sum::<usize>();
        }
        bytes
    }

    /// [`Shadow::copy_stale`] of the pieces of one asking (in order, apart,
    /// in the gap `span`): which pages are stale is decided for all of
    /// them before any page is noted, so a page two pieces share is copied
    /// in both; a page is noted copied at `now` if `span` holds all of it
    /// that is in the copy.
    fn copy_stale_pieces(&self, pieces: &[(usize, usize)], span: (usize, usize), now: u64, written: &[(usize, u64)]) -> usize {
        let base = self.start as usize / PAGE;
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let first = pieces[0].0 / PAGE;
        let last = (pieces[pieces.len() - 1].1 - 1) / PAGE;
        let mut copied = self.copied.lock();
        let mut writes = written.iter().skip_while(|&&(p, _)| p < first).peekable();
        // Per page of the pieces: stale, and why.
        let mut stale: Vec<Option<bool>> = Vec::with_capacity(last + 1 - first);
        for page in first..=last {
            let write = match writes.peek() {
                Some(&&(p, w)) if p == page => {
                    writes.next();
                    w
                }
                _ => 0,
            };
            let at = &mut copied[page - base];
            if *at == 0 || write > *at {
                stale.push(Some(*at == 0));
                if (page * PAGE).max(start) >= span.0 && ((page + 1) * PAGE).min(end) <= span.1 {
                    *at = now;
                }
            } else {
                stale.push(None);
            }
        }
        let mut bytes = 0;
        for &(a, b) in pieces {
            let mut run: Option<usize> = None;
            let (lo, hi) = (a / PAGE, (b - 1) / PAGE);
            for page in lo..=hi + 1 {
                let is_stale = page <= hi && stale[page - first].is_some();
                #[cfg(feature = "diagnostics")]
                if let Some(Some(never)) = (page <= hi).then(|| stale[page - first]) {
                    let (x, y) = ((page * PAGE).max(a), ((page + 1) * PAGE).min(b));
                    crate::regions::why(x, y, if never { crate::regions::Why::First } else { crate::regions::Why::Written });
                    crate::askwhy::said(y - x);
                }
                if is_stale {
                    run.get_or_insert(page);
                } else if let Some(r) = run.take() {
                    bytes += self.copy((r * PAGE).max(a), (page * PAGE).min(b));
                }
            }
        }
        bytes
    }

    /// [`Shadow::update`] of `[from, to)` (inside the buffer) where no
    /// shader writes.
    fn update_free(&self, from: usize, to: usize) -> usize {
        if self.watched.load(Ordering::Relaxed) != NOT_WATCHED {
            #[cfg(feature = "diagnostics")]
            let asking = std::time::Instant::now();
            let skip = cold_skip();
            let mut marks = Vec::new();
            if skip
                && crate::watch::ahead_chunk_marks(from, to, &mut marks)
                && self.all_chunks_unchanged(from, to, &marks)
            {
                self.watched.store(1, Ordering::Relaxed);
                #[cfg(feature = "diagnostics")]
                {
                    crate::watch::observe(from, to);
                    let us = asking.elapsed().as_micros() as u64;
                    crate::regions::asked(from, us);
                    crate::askwhy::asked(from, to, us);
                    use crate::copystat::{C, add};
                    add(C::Checked, (to - from) as u64);
                    add(C::Unchanged, (to - from) as u64);
                }
                return 0;
            }
            marks.clear();
            // The pages' list goes into this thread's kept one (`WRITTEN`), not a
            // new one a call: a refresh runs per range, on recording threads.
            let mut written = WRITTEN.try_with(std::cell::Cell::take).unwrap_or_default();
            let watched = crate::watch::writes_marked_into(from, to, skip.then_some(&mut marks), &mut written);
            let kept = PutBack(written);
            let written = kept.0.as_slice();
            if let Some(now) = watched {
                self.watched.store(1, Ordering::Relaxed);
                #[cfg(feature = "diagnostics")]
                {
                    crate::watch::observe(from, to);
                    let us = asking.elapsed().as_micros() as u64;
                    crate::regions::asked(from, us);
                    crate::askwhy::asked(from, to, us);
                }
                let copied = self.copy_stale(from, to, now, written, skip.then_some(marks.as_slice()));
                #[cfg(feature = "diagnostics")]
                {
                    use crate::copystat::{C, add};
                    add(C::Checked, (to - from) as u64);
                    add(C::Unchanged, (to - from).saturating_sub(copied) as u64);
                }
                return copied;
            }
            self.watched.store(NOT_WATCHED, Ordering::Relaxed);
        }
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::WholeBytes, (to - from) as u64);
        #[cfg(feature = "diagnostics")]
        crate::askwhy::whole(to - from);
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        crate::regions::why(from, to, crate::regions::Why::Unwatched);
        self.copy(from, to);
        #[cfg(feature = "diagnostics")]
        crate::copystat::whole(from, to - from, started.elapsed().as_micros() as u64);
        to - from
    }

    /// Fast check for `VICTORYX_COLD_SKIP`: returns `true` when every 2 MiB
    /// chunk overlapping `[from, to)` was already verified fresh and its
    /// journal mark has not moved, skipping `PageU64::collect_range` and the
    /// per-page loop completely.
    fn all_chunks_unchanged(&self, from: usize, to: usize, marks: &[(usize, u64)]) -> bool {
        let base = self.start as usize / PAGE;
        let first = from / PAGE;
        let last = (to - 1) / PAGE;
        let guard = self.copied.lock();
        if cold_skip::all_unchanged(&guard.verified, base, first, last, marks) {
            COLD_SKIP[1].fetch_add((last + 1 - first) as u64, Ordering::Relaxed);
            true
        } else {
            false
        }
    }

    /// Copies the pages of `[from, to)` written after their last copy
    /// (`written`: last writes by page, in page order; `now`: this
    /// asking), whole pages within the buffer. When `marks` is `Some`,
    /// 2 MiB chunks whose journal write mark has not advanced since they
    /// were last verified fresh are skipped in O(1) (`VICTORYX_COLD_SKIP`).
    fn copy_stale(
        &self,
        from: usize,
        to: usize,
        now: u64,
        written: &[(usize, u64)],
        marks: Option<&[(usize, u64)]>,
    ) -> usize {
        let base = self.start as usize / PAGE;
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let mut guard = self.copied.lock();
        let CopiedState { pages: copied, verified } = &mut *guard;
        let mut chunks = marks.map(|m| cold_skip::Chunks::new(verified, base..base + copied.len(), m));
        let mut writes = written.iter().peekable();
        let (mut bytes, mut run): (usize, Option<usize>) = (0, None);
        let (mut walked, mut passed) = (0usize, 0usize);
        let last = (to - 1) / PAGE;
        for span in cold_skip::spans(from / PAGE, last) {
            if chunks.as_ref().is_some_and(|c| c.unchanged(&span)) {
                if let Some(first) = run.take() {
                    bytes += self.copy((first * PAGE).max(from), (span.start * PAGE).min(to));
                }
                passed += span.len();
                continue;
            }
            walked += span.len();
            let mut all_fresh = true;
            for page in span.clone() {
                while writes.peek().is_some_and(|w| w.0 < page) {
                    writes.next();
                }
                let write = match writes.peek() {
                    Some(&&(p, w)) if p == page => {
                        writes.next();
                        w
                    }
                    _ => 0,
                };
                let at = &mut copied[page - base];
                if *at == 0 || write > *at {
                    #[cfg(feature = "diagnostics")]
                    {
                        let (x, y) = ((page * PAGE).max(from), ((page + 1) * PAGE).min(to));
                        crate::regions::why(
                            x,
                            y,
                            if *at == 0 {
                                crate::regions::Why::First
                            } else {
                                crate::regions::Why::Written
                            },
                        );
                        crate::askwhy::said(y - x);
                    }
                    // A page only partly in the range is copied in part: it
                    // stays stale for the rest.
                    if (page * PAGE).max(start) >= from && ((page + 1) * PAGE).min(end) <= to {
                        *at = now;
                    }
                    all_fresh &= cold_skip::fresh(*at, write);
                    run.get_or_insert(page);
                } else {
                    all_fresh &= cold_skip::fresh(*at, write);
                    if let Some(first) = run.take() {
                        bytes += self.copy((first * PAGE).max(from), (page * PAGE).min(to));
                    }
                }
            }
            if let Some(chunks) = chunks.as_mut() {
                chunks.walked(&span, all_fresh);
            }
        }
        // Cut to the range: next to it shaders may be writing the copy.
        if let Some(first) = run {
            bytes += self.copy((first * PAGE).max(from), ((last + 1) * PAGE).min(to));
        }
        if marks.is_some() {
            COLD_SKIP[0].fetch_add(walked as u64, Ordering::Relaxed);
            COLD_SKIP[1].fetch_add(passed as u64, Ordering::Relaxed);
        }
        bytes
    }

    /// Copies title memory `[from, to)`, cut to the buffer, into the copy.
    fn copy(&self, from: usize, to: usize) -> usize {
        // batch B5: the refresh's own copying in a profile, apart from its
        // askings (thousands a frame, so only with `VICTORYX_TRACY_FINE=1`).
        let _zone = vx_tracy::zone_fine!("host copy: refresh memcpy");
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (from.max(start), to.min(end));
        #[cfg(feature = "diagnostics")]
        if from < to {
            crate::regions::read(from, to);
        }
        // SAFETY: inside the mapping (`from` and `to` are within the buffer).
        let at = unsafe { self.data.add(from - start) };
        crate::host::copy_mapped(at, from as *const u8, to - from, false);
        self.card_changed(from - start, to - start);
        to - from
    }

    /// At submission, the ranges of title memory a submission's lists read
    /// through views of the engine's size (`crate::rootsize`), in any
    /// order: each is copied whole ([`Shadow::take_exact`]) but where
    /// shaders of a submission not yet copied back may be writing (those
    /// parts are left as [`Shadow::update`] leaves them), and where final
    /// ranges the copy holds lie (`crate::finals`).
    /// Returns the ranges after joining, the bytes copied and the bytes
    /// left alone under shader writes.
    pub(crate) fn take_exact(&self, ranges: &[(usize, usize)]) -> (usize, usize, usize) {
        if self.owned {
            return (0, 0, 0);
        }
        let ranges = self.cut(ranges);
        let (Some(&(from, _)), Some(&(_, to))) = (ranges.first(), ranges.last()) else {
            return (0, 0, 0);
        };
        let mut busy = self.busy(from, to);
        busy.sort_unstable();
        let mut free = SmallRanges::new();
        for &(lo, hi) in &ranges {
            outside_sorted_into(lo, hi, &busy, &mut free);
        }
        let mut copied = 0;
        for &(lo, hi) in &free {
            // Final ranges there (`crate::finals`): taken once per
            // generation, then left alone.
            let once = |a: usize, b: usize| {
                crate::regions::why(a, b, crate::regions::Why::Final);
                self.copy(a, b)
            };
            match crate::finals::refresh(&self.held, lo, hi, crate::finals::Path::BySize, once) {
                Some((plain, bytes)) => {
                    copied += bytes;
                    for (a, b) in plain {
                        crate::regions::why(a, b, crate::regions::Why::BySize);
                        copied += self.copy(a, b);
                    }
                }
                None => {
                    crate::regions::why(lo, hi, crate::regions::Why::BySize);
                    copied += self.copy(lo, hi);
                }
            }
        }
        let asked: usize = ranges.iter().map(|r| r.1 - r.0).sum();
        let free_bytes: usize = free.iter().map(|r| r.1 - r.0).sum();
        (ranges.len(), copied, asked - free_bytes)
    }

    /// `ranges` of title memory cut to the buffer, in order, those that
    /// overlap or touch as one.
    fn cut(&self, ranges: &[(usize, usize)]) -> SmallRanges {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let mut cut = SmallRanges::new();
        for &(a, b) in ranges {
            let (lo, hi) = (a.max(start), b.min(end));
            if lo < hi {
                cut.push((lo, hi));
            }
        }
        joined_small(cut)
    }

    /// The ranges shaders of a submission not yet copied back may be
    /// writing, cut to title memory `[from, to)`: what a refresh leaves
    /// alone, as [`Shadow::update`] does.
    fn busy(&self, from: usize, to: usize) -> SmallRanges {
        self.pending
            .lock()
            .iter()
            .filter(|&&(a, e)| a < to && e > from)
            .map(|&(a, e)| (a.max(from), e.min(to)))
            .collect()
    }

    /// Whether shaders read and write this copy in the card's own memory
    /// ([`cards`]).
    pub(crate) fn carded(&self) -> bool {
        self.card.is_some()
    }

    /// The CPU side's bytes at offsets `[from, to)` changed: they go to the
    /// card's side before the next submission.
    fn card_changed(&self, from: usize, to: usize) {
        let Some(card) = &self.card else {
            return;
        };
        if from >= to {
            return;
        }
        let mut dirty = card.dirty.lock();
        match dirty.last_mut() {
            Some(last) if from <= last.1 && to >= last.0 => *last = (last.0.min(from), last.1.max(to)),
            _ => dirty.push((from, to)),
        }
    }

    /// Of a copy in the card's memory: the CPU's side (PC memory), the
    /// card side's bytes from before if made yet, and their size.
    pub(crate) fn card_sides(&self) -> Option<(&ID3D12Resource, Option<ID3D12Resource>, u64)> {
        let card = self.card.as_ref()?;
        let before = card.before.lock().clone();
        Some((&card.staging, before, card.size))
    }

    /// Shader writes are declared for a copy in the card's memory: makes
    /// its "before" twin with `make` (bytes to buffer) if it has none.
    /// Whether one was made now: the caller fills it, whole, from the
    /// card's side before the submission's lists run. Without one (no
    /// memory) every piece of a declared range is fetched.
    pub(crate) fn card_make_before(&self, make: impl FnOnce(u64) -> Option<ID3D12Resource>) -> bool {
        let Some(card) = &self.card else {
            return false;
        };
        let mut before = card.before.lock();
        if before.is_some() {
            return false;
        }
        *before = make(card.size);
        if before.is_some() {
            CARD_BYTES[1].fetch_add(card_hash_bytes(card.size), Ordering::Relaxed);
        }
        before.is_some()
    }

    /// The declared range `[address, end)` as the compare on the card
    /// takes it; `None` if none of it lies in the copy.
    pub(crate) fn card_span(&self, address: usize, end: usize) -> Option<CardSpan> {
        let (from, to) = self.inside(address, end.saturating_sub(address));
        (from < to).then(|| card_span_of(self.start as usize, from, to))
    }

    /// The pieces that hold offsets `[from, to)` of the copy (cut to it),
    /// as the card's hashing takes them.
    pub(crate) fn card_run(&self, from: usize, to: usize) -> CardSpan {
        let to = to.min(self.len as usize);
        card_span_of(self.start as usize, from.min(to.saturating_sub(1)), to)
    }

    /// The offsets of piece `i` of `span` that lie in the span.
    pub(crate) fn card_piece(&self, span: &CardSpan, i: u32) -> (usize, usize) {
        card_piece_of(self.start as usize, self.len as usize, span, i)
    }

    /// Before a copy-back puts `pieces` (offset in the copy, bytes) into
    /// title memory: their guards opened together
    /// (`crate::watch::opening`).
    pub(crate) fn opening(&self, pieces: impl Iterator<Item = (usize, usize)>) {
        let start = self.start as usize;
        crate::watch::opening(pieces.map(|(at, n)| (start + at, n)));
    }

    /// After a submission, for a copy in the card's memory: `gpu` is what
    /// the card's side holds at offset `at` on, in a piece the compare
    /// found differing. The bytes shaders wrote (those that differ from the
    /// CPU's side, which is what the card's side held when they started)
    /// go into title memory, those bytes only, as
    /// [`Shadow::copy_back_with`] puts them; the CPU's side takes the
    /// stretch from the first to the last of them merged (the title's
    /// bytes as read between them) and sends it up before the next
    /// submission. `title` is scratch memory.
    /// Returns the bytes written to title memory.
    pub(crate) fn card_merge(&self, at: usize, gpu: &[u8], title: &mut Vec<u8>) -> usize {
        let start = self.start as usize;
        if self.card.is_none() || at + gpu.len() > self.len as usize {
            return 0;
        }
        // SAFETY: inside the mapping (checked above); only the submitting
        // thread writes it.
        let old = unsafe { std::slice::from_raw_parts_mut(self.data.add(at), gpu.len()) };
        let Some(first) = first_difference(gpu, old) else {
            return 0;
        };
        let last = last_difference(gpu, old).unwrap_or(first);
        let (at, n) = (at + first, last + 1 - first);
        let (gpu, old) = (&gpu[first..=last], &mut old[first..=last]);
        title.clear();
        title.resize(n, 0);
        let mut written = 0;
        if crate::host::read_into((start + at) as *const u8, title) {
            // As in `copy_back_with`: the card's byte where it is not what
            // it was before the submission, else the title's as read; the
            // CPU's side takes that, and only the card's runs are stored.
            let mut runs = Vec::new();
            merge_piece(gpu, old, title, 0, &mut runs);
            old.copy_from_slice(title);
            written = store_runs(start + at, title, &runs);
        } else {
            // Title memory is not mapped there: the copy keeps what the
            // card wrote, as before.
            old.copy_from_slice(gpu);
        }
        // The card's side and its "before" take the result.
        self.card_changed(at, at + n);
        written
    }

    /// The relay, for a copy in the card's memory: `gpu` is what the
    /// card's side held at offset `at` on when a fetch sent after send
    /// `fetched_after` (`crate::host`'s order of the queue) ran, in a piece
    /// the compare found differing. The bytes that differ from the CPU's
    /// side are what shaders wrote; they go into title memory, those bytes
    /// only ([`merge_piece`]), and into the CPU's side. Nothing is sent
    /// up afterwards (the card holds these bytes or newer ones: sending
    /// them up could undo a later flight's write), and the title's other
    /// bytes are left to the refresh.
    ///
    /// Left out: bytes of the CPU's side that hold title bytes the card
    /// had not received when the fetch ran, those still to go up and those
    /// that went up with a later send. There the card's side is the older
    /// one, and taking it for a shader's write would put it over what the
    /// title wrote. Under the CPU side's lock (the snapshot's, which such
    /// a copy has no other use for), as [`Shadow::merge_under_writes`].
    /// `title` is scratch memory. Returns the bytes written to title
    /// memory.
    pub(crate) fn card_merge_relay(&self, at: usize, gpu: &[u8], fetched_after: u64, title: &mut Vec<u8>) -> usize {
        let start = self.start as usize;
        let Some(card) = &self.card else {
            return 0;
        };
        if at + gpu.len() > self.len as usize {
            return 0;
        }
        let _side = self.before.lock();
        // SAFETY: inside the mapping (checked above). The offsets are in a
        // range declared and not done with, which no refresh writes; what
        // does write it (the title's bytes put in under shader writes)
        // holds the lock held here.
        let held = unsafe { std::slice::from_raw_parts_mut(self.data.add(at), gpu.len()) };
        let Some(first) = first_difference(gpu, held) else {
            return 0;
        };
        let last = last_difference(gpu, held).unwrap_or(first);
        let (at, n) = (at + first, last + 1 - first);
        let (gpu, held) = (&gpu[first..=last], &mut held[first..=last]);
        let skip: Vec<(usize, usize)> = {
            let dirty = card.dirty.lock();
            let sent = card.sent.lock();
            dirty
                .iter()
                .copied()
                .chain(sent.iter().filter(|s| s.2 > fetched_after).map(|s| (s.0, s.1)))
                .filter(|&(a, b)| a < at + n && b > at)
                .collect()
        };
        title.clear();
        title.resize(n, 0);
        let mapped = crate::host::read_into((start + at) as *const u8, title);
        let mut runs = Vec::new();
        for (a, b) in outside(at, at + n, skip) {
            let (a, b) = (a - at, b - at);
            // Title memory that is not mapped: the CPU's side keeps what
            // the card wrote, as before; `title` is scratch then.
            merge_piece(&gpu[a..b], &held[a..b], &mut title[a..b], a, &mut runs);
            held[a..b].copy_from_slice(&gpu[a..b]);
        }
        if !mapped && !runs.is_empty() {
            let id = self.id;
            race(5, || format!("copy {id} (card): merge of {:#x}+{n:#x} into its CPU side only, title memory not there", start + at));
        }
        if !mapped {
            return 0;
        }
        store_runs(start + at, title, &runs)
    }
}

/// Diagnostics. Nothing here changes a copy or counts as a use of it.
#[cfg(feature = "diagnostics")]
impl Shadow {
    /// Where shaders find the copy: "card" (a card side), "mapped" (the
    /// card's memory the CPU maps), "fed" (the graphics heap fed in the
    /// card's memory),
    /// "pcw" and "pcb" (a window, a title buffer's copy, in the PC's
    /// memory).
    pub(crate) fn placement(&self) -> &'static str {
        if self.pieces {
            "pieces"
        } else if self.uploaded.is_some() {
            "uploaded"
        } else if self.fed {
            "fed"
        } else if self.owned {
            "owned"
        } else if self.card.is_some() {
            "card"
        } else if self.mapped {
            "mapped"
        } else if self.window {
            "pcw"
        } else {
            "pcb"
        }
    }
}

struct Entry {
    end: u64,
    shadow: Option<Arc<Shadow>>,
    /// A buffer of the write-combined heap the GPU owns (`crate::wcheap`):
    /// its copy is made in the card's memory, never from title memory.
    taken: bool,
    /// Of such a buffer: title memory holds bytes the CPU wrote (initial
    /// data, a write lock closed) that go up to the copy once it is made.
    upload: bool,
    /// A buffer object of `crate::bufobj`, in its class or not: while in
    /// the class its copy is [`Shadow::uploaded_copy`], made at its first
    /// use; once it has left the class, a mirrored copy.
    object: Option<Arc<crate::bufobj::Object>>,
}

/// Title buffers by (start address, resource), with their copy once made.
/// Read by every lookup ([`find`]) of every recording thread; written where
/// an entry is registered, removed or reclassed, or its copy is made or let
/// go.
static BUFFERS: RwLock<BTreeMap<(u64, usize), Entry>> = RwLock::new(BTreeMap::new());

type Buffers = BTreeMap<(u64, usize), Entry>;

fn buffers() -> RwLockReadGuard<'static, Buffers> {
    BUFFERS.read()
}

fn buffers_mut() -> RwLockWriteGuard<'static, Buffers> {
    let map = BUFFERS.write();
    // Under the lock, before anything changes: an answer a thread kept
    // ([`Kept`]) is given no more.
    OPENED.fetch_add(1, Ordering::Release);
    map
}

/// How often the table of title buffers was opened for a change
/// ([`buffers_mut`]).
static OPENED: AtomicU64 = AtomicU64::new(0);

/// An answer of [`lookup`] a thread keeps: while the table is as it was
/// (`opened`), every ask `[address, end)` with `from <= address < until` and
/// `end <= self.end` finds the same buffer, whose copy is `copy`, the fed
/// heap's.
///
/// The answer holds the copy (`copy`, counted on this thread alone): an ask
/// it answers takes a count of the thread's and writes nothing another
/// thread reads ([`Found`]). A copy the table has let go stays with the
/// thread until its next ask no answer meets ([`found`]): at most [`KEPT`]
/// copies, with a thread that asks no more.
///
/// Why the span answers alike ([`holding_span`]): the buffer that holds an
/// ask is the first, going down from the ask's address among the buffers
/// that start at or below it, that ends at or past the ask's end. From
/// `from` to `until` the buffers that start at or below the address are the
/// same ones in the same order, and those passed over before the holder end
/// at or below `from`, so they hold no ask that begins there.
struct Kept {
    opened: u64,
    from: u64,
    until: u64,
    end: u64,
    copy: std::rc::Rc<Arc<Shadow>>,
}

/// A copy [`found`] gives. One a thread's kept answer gives ([`Kept`]) is
/// counted on that thread alone: taking it and letting it go write nothing
/// the other recording threads read, where a count on the copy itself is
/// one line of memory all of them write at every view made and every
/// address looked up. [`Found::shared`] takes the copy's own count, for
/// what outlives the ask or leaves the thread.
pub(crate) enum Found {
    Kept(std::rc::Rc<Arc<Shadow>>),
    Shared(Arc<Shadow>),
    /// The fed heap's one copy, made once and held for the run
    /// (`crate::heapfeed::copy_holding`): nothing is counted.
    Fed(&'static Arc<Shadow>),
}

impl std::ops::Deref for Found {
    type Target = Arc<Shadow>;

    fn deref(&self) -> &Arc<Shadow> {
        match self {
            Found::Kept(copy) => copy,
            Found::Shared(copy) => copy,
            Found::Fed(copy) => copy,
        }
    }
}

impl Found {
    /// The copy, counted on itself.
    pub(crate) fn shared(self) -> Arc<Shadow> {
        match self {
            Found::Kept(copy) => Arc::clone(&copy),
            Found::Shared(copy) => copy,
            Found::Fed(copy) => Arc::clone(copy),
        }
    }
}

/// Answers a thread keeps at a time.
const KEPT: usize = 4;

thread_local! {
    /// The thread's kept answers and the place of the next one.
    static KEPT_ANSWERS: std::cell::RefCell<(Vec<Kept>, usize)> = const { std::cell::RefCell::new((Vec::new(), 0)) };
}

/// Asks for the fed heap answered by a kept answer, and by the table
/// (diagnostics builds).
#[cfg(feature = "diagnostics")]
static KEPT_ASKS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// [`OPENED`] at the last report.
#[cfg(feature = "diagnostics")]
static OPENED_SEEN: AtomicU64 = AtomicU64::new(0);

/// The diagnostics report's line of [`KEPT_ASKS`] (the copies lost are in
/// [`makers_line`]).
#[cfg(feature = "diagnostics")]
pub(crate) fn kept_report(frames: f64) {
    let n = |k: usize| KEPT_ASKS[k].swap(0, Ordering::Relaxed) as f64 / frames;
    let opened = OPENED.load(Ordering::Relaxed);
    tracing::debug!(
        "the fed heap's copy found by address per frame: {:.0} by an answer the thread kept, {:.0} by the table \
         of title buffers; the table opened for a change {:.1} times a frame",
        n(0),
        n(1),
        opened.abs_diff(OPENED_SEEN.swap(opened, Ordering::Relaxed)) as f64 / frames,
    );
}

/// `f` of the copy a kept answer of the calling thread gives for `[address,
/// end)`, if one does.
fn kept<R>(address: u64, end: u64, f: impl FnOnce(&std::rc::Rc<Arc<Shadow>>) -> R) -> Option<R> {
    let opened = OPENED.load(Ordering::Acquire);
    KEPT_ANSWERS.with_borrow(|(kept, _)| {
        kept.iter()
            .find(|k| k.opened == opened && k.from <= address && address < k.until && end <= k.end)
            .map(|k| f(&k.copy))
    })
}

/// The calling thread keeps `answer`, and lets go the answers the table's
/// change has ended, with their copies; with none ended and no place free,
/// in the place of the oldest.
fn keep(answer: Kept) {
    KEPT_ANSWERS.with_borrow_mut(|(kept, next)| {
        kept.retain(|k| k.opened == answer.opened);
        if kept.len() < KEPT {
            kept.push(answer);
        } else {
            *next %= KEPT;
            kept[*next] = answer;
            *next = (*next + 1) % KEPT;
        }
    });
}

/// How the layer registers a title buffer (`crate::wcheap::registering`).
pub(crate) enum Registered {
    /// Mirrored, as any title memory.
    Mirrored,
    /// A buffer of the write-combined heap the GPU owns (`crate::wcheap`):
    /// with whether it has bytes the CPU wrote (initial data).
    Taken(bool),
    /// A buffer object of `crate::bufobj`.
    Uploaded(Arc<crate::bufobj::Object>),
}

/// A title buffer exists at `start` (`len` bytes). Inside the title's
/// creation of a buffer the write-combined heap gives to the GPU
/// (`crate::wcheap::registering`), it is taken here, before anything can
/// ask for its copy: a copy of another title buffer still registered over
/// its bytes (the buffer that had the address before, kept past its
/// release) is let go first, and windows outside buffers already over it
/// are counted (`crate::regions::Refused::WindowBefore`). Inside the
/// creation of a buffer object of `crate::bufobj` this registration is the
/// object's, and other title buffers still registered over its bytes are
/// let go the same way.
pub(crate) fn register(resource: usize, start: u64, len: u64) {
    let class = crate::wcheap::registering(start as usize, len as usize);
    insert(resource, start, len, class);
}

/// The buffer object `object` (`crate::bufobj`), which no resource of the
/// API registered inside its creation, at the creation's return: with
/// count x stride, under no resource (key 0).
pub(crate) fn register_object(object: Arc<crate::bufobj::Object>) {
    let (start, len) = (object.start as u64, object.len as u64);
    insert(0, start, len, Registered::Uploaded(object));
}

/// Whether a registered title buffer shares a byte with `[start, start +
/// len)`.
pub(crate) fn meets_registered(start: usize, len: usize) -> bool {
    let (start, end) = (start as u64, (start + len.max(1)) as u64);
    buffers().range(..(end, 0)).rev().take(256).any(|(_, e)| e.end > start)
}

fn insert(resource: usize, start: u64, len: u64, class: Registered) {
    let end = start + len;
    let take = match class {
        Registered::Taken(data) => Some(data),
        _ => None,
    };
    let uploaded = matches!(class, Registered::Uploaded(_));
    let mut stale: Vec<Arc<Shadow>> = Vec::new();
    // The end of an entry this one replaces under the same key, if longer:
    // its range is told changed too.
    let mut told = end;
    {
        let mut map = buffers_mut();
        // Another buffer registered over a buffer object in its class: its
        // entry is not the object's (counted, must be 0).
        if !uploaded
            && crate::bufobj::any()
            && map
                .range(..(end, 0))
                .rev()
                .take(256)
                .any(|(_, e)| e.end > start && e.object.as_ref().is_some_and(|o| o.in_class()))
        {
            crate::bufobj::registered_over(start as usize, len as usize);
        }
        if take.is_some() || uploaded {
            let over: Vec<(u64, usize)> = map
                .range(..(end, 0))
                .rev()
                .take(256)
                .filter(|(k, e)| e.end > start && (k.1 != resource || uploaded))
                .map(|(k, _)| *k)
                .collect();
            for key in over {
                let gone = map.remove(&key);
                if let Some(entry) = &gone {
                    crate::descriptor::stage::changed(key.0, entry.end);
                }
                let gone = gone.and_then(|e| e.shadow);
                if take.is_some() {
                    crate::wcheap::stale_entry(gone.is_some());
                }
                stale.extend(gone);
            }
        }
        let (taken, upload, object) = match class {
            Registered::Mirrored => (false, false, None),
            Registered::Taken(data) => (true, data, None),
            Registered::Uploaded(object) => (false, false, Some(object)),
        };
        if let Some(old) = map.insert((start, resource), Entry { end, shadow: None, taken, upload, object }) {
            told = told.max(old.end);
        }
        // The buffer answers for its range from now on (and the one it
        // replaced no more for its own). Told under the lock, as every
        // other change is: no find sees the new map with the old count.
        crate::descriptor::stage::changed(start, told);
    }
    if !stale.is_empty() {
        let bytes = stale.iter().fold(0usize, |acc, s| acc.saturating_add(s.len as usize));
        crate::host::retire_release(bytes, stale);
    }
    if take.is_some() {
        let windows = {
            let loose = LOOSE.read();
            loose.range((start.saturating_sub(WINDOW), 0)..(end, 0)).filter(|(k, _)| k.0 + k.1 > start).count()
        };
        for _ in 0..windows {
            crate::regions::refused(crate::regions::Refused::WindowBefore, start as usize, len as usize);
        }
    }
}

/// The buffer object `object` (`crate::bufobj`) is released, or another
/// creation took its memory: its entries go, however they were registered,
/// with their copies, which the lists and uploads that hold them keep
/// alive.
pub(crate) fn let_go_object(object: &Arc<crate::bufobj::Object>) {
    let start = object.start as u64;
    let gone: Vec<Arc<Shadow>> = {
        let mut map = buffers_mut();
        let keys: Vec<(u64, usize)> = map
            .range((start, 0)..=(start, usize::MAX))
            .filter(|(_, e)| e.object.as_ref().is_some_and(|o| Arc::ptr_eq(o, object)))
            .map(|(k, _)| *k)
            .collect();
        keys.into_iter()
            .filter_map(|k| map.remove(&k))
            .filter_map(|e| {
                crate::descriptor::stage::changed(start, e.end);
                e.shadow
            })
            .collect()
    };
    if !gone.is_empty() {
        let bytes = gone.iter().fold(0usize, |acc, s| acc.saturating_add(s.len as usize));
        crate::host::retire_release(bytes, gone);
    }
}

/// A buffer of `size` bytes for a direct copy in memory of `kind` (not
/// [`Direct::No`]), with its CPU mapping: packed with other copies in a heap
/// of that memory (`crate::copyheaps`) where copies are packed, else
/// committed. Ported from neon-agi/tequila `3b383a4`.
fn direct_buffer(size: u64, kind: Direct) -> Option<(ID3D12Resource, *mut u8, Direct)> {
    use windows::Win32::Graphics::Direct3D12::ID3D12Heap;
    fn made(
        h: &crate::host::Host,
        kind: Direct,
        size: u64,
        placement: Option<(&ID3D12Heap, u64)>,
    ) -> Option<(ID3D12Resource, *mut u8)> {
        match kind {
            Direct::WbL0 => h.owned_title_wb_l0_buffer(size, placement),
            Direct::GpuUpload => h.owned_title_gpu_upload_buffer(size, placement),
            Direct::No => None,
        }
    }
    let h = host()?;
    let mut data = std::ptr::null_mut();
    let place = |heap: &ID3D12Heap, offset: u64| {
        let (buffer, at) = made(h, kind, size, Some((heap, offset)))?;
        data = at;
        Some(buffer)
    };
    let packed = match kind {
        Direct::WbL0 => crate::copyheaps::buffer_wb_l0(size, place),
        Direct::GpuUpload => crate::copyheaps::buffer_gpu_upload(size, place),
        Direct::No => return None,
    };
    match packed {
        Some(buffer) => Some((buffer, data, kind)),
        None => made(h, kind, size, None).map(|(buffer, at)| (buffer, at, kind)),
    }
}

/// What a direct copy is of ([`direct_kinds`]).
#[derive(Clone, Copy, Debug)]
enum DirectOf {
    /// A buffer object of `crate::bufobj`.
    Object,
    /// A taken buffer (`crate::wcheap`); `written`: the CPU wrote its title
    /// memory before the copy's first use.
    Taken { written: bool },
}

/// The kinds of memory a direct copy of `len` bytes of title memory is made
/// in on this host, in the order they are tried; none where its bytes go
/// through the copy queue ([`direct_kinds_on`]).
fn direct_kinds(of: DirectOf, len: u64) -> &'static [Direct] {
    if !direct_size_ok(len) {
        return &[];
    }
    direct_kinds_on(
        of,
        crate::host::wb_uploads(),
        crate::host::rebar_direct_uploads(),
    )
}

/// [`direct_kinds`] with `crate::host::wb_uploads` (`uma`) and
/// `crate::host::rebar_direct_uploads` (`rebar`) given. A taken buffer the
/// CPU has not written by its first use is most likely the shaders' alone:
/// on a discrete card it takes none of [`REBAR_MOST`].
fn direct_kinds_on(of: DirectOf, uma: bool, rebar: bool) -> &'static [Direct] {
    match of {
        DirectOf::Object if uma => &[Direct::WbL0],
        DirectOf::Taken { .. } if uma => &[Direct::WbL0, Direct::GpuUpload],
        DirectOf::Object | DirectOf::Taken { written: true } if rebar => &[Direct::GpuUpload],
        _ => &[],
    }
}

/// A direct copy's buffer and its CPU mapping ([`direct_made`]).
struct DirectMade {
    buffer: ID3D12Resource,
    data: *mut u8,
    kind: Direct,
    /// On a discrete card, its part of [`REBAR_MOST`].
    lease: Option<RebarLease>,
}

/// A buffer of `size` bytes in the first of `kinds` one can be made in. On a
/// discrete card only with room under [`REBAR_MOST`], below the residency
/// watermark (past it the system moves `GPU_UPLOAD` memory out to the PC's)
/// and above the host RAM floor (the copy's [`Mirror`]); and after one could
/// not be made there, no more are tried (said once).
fn direct_made(kinds: &[Direct], size: u64) -> Option<DirectMade> {
    static FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if kinds.is_empty() {
        return None;
    }
    let lease = if crate::host::rebar_direct_uploads() {
        if FAILED.load(Ordering::Relaxed) {
            return None;
        }
        let may_place = || !crate::cardmem::above_watermark() && crate::host::host_ram_ok();
        match RebarLease::take(&REBAR_BYTES, REBAR_MOST, size, may_place) {
            Ok(lease) => Some(lease),
            Err(why) => {
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| {
                    tracing::info!(
                        ?why,
                        most_mib = REBAR_MOST >> 20,
                        "buffer objects: no room for another copy written over the resizable BAR; uploaded instead (said once)"
                    )
                });
                return None;
            }
        }
    } else {
        None
    };
    let made = kinds.iter().find_map(|&kind| direct_buffer(size, kind));
    if made.is_none() && lease.is_some() && !FAILED.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            size,
            "buffer objects: no copy could be made over the resizable BAR; later ones are uploaded"
        );
    }
    made.map(|(buffer, data, kind)| DirectMade {
        buffer,
        data,
        kind,
        lease,
    })
}

/// For a direct copy's name: the host it is direct on.
fn direct_host(lease: &Option<RebarLease>) -> &'static str {
    if lease.is_some() { "ReBAR" } else { "UMA" }
}

/// Flushes the CPU's write-combining buffers after direct writes to
/// `GPU_UPLOAD` memory, so the GPU sees every store before a later
/// submission on any thread. Ported from neon-agi/tequila `3b383a4`.
#[inline]
fn wc_flush() {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: SSE2 `sfence` is on every x86-64 CPU.
    unsafe {
        std::arch::x86_64::_mm_sfence();
    }
    std::sync::atomic::fence(Ordering::Release);
}

/// The ranges of `[base, base + len)` to bring up to date, given the
/// numbers of the pages of `page` bytes written since the last update
/// (`dirty`, in any order): `(offset from base, length)` each, ascending,
/// adjacent and repeated pages merged, the first and last cut to the range;
/// pages outside it give nothing. Ported from neon-agi/tequila `3b383a4`.
fn watch_pages_to_copy(
    dirty: &[usize],
    base: usize,
    len: usize,
    page: usize,
) -> Vec<(usize, usize)> {
    let end = base + len;
    let mut pages = dirty.to_vec();
    pages.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::new();
    for p in pages {
        let (from, to) = ((p * page).max(base), ((p + 1) * page).min(end));
        if from >= to {
            continue;
        }
        let (from, to) = (from - base, to - base);
        match out.last_mut() {
            Some((at, n)) if from <= *at + *n => *n = (*n).max(to - *at),
            _ => out.push((from, to - from)),
        }
    }
    out
}

/// How an update of a direct buffer object's copy of 256 KiB or more uses
/// the write watch, given its watermark `since` (0: none) and whether the
/// watch answered from an asking made now (`fresh`), not from the one made
/// ahead for the submission being prepared (`crate::watch::ask_once`),
/// which misses what was written after it: `(pages_only, may_mark)`, only
/// the pages written after `since` are diffed, and the watermark may move
/// to the answer's asking. A stale answer diffs the whole copy and leaves
/// the watermark where it is, so no write after that asking is skipped
/// later. Ported from neon-agi/tequila `3b383a4` (the stale case added).
fn watch_plan(since: u64, fresh: bool) -> (bool, bool) {
    (fresh && since != 0, fresh)
}

/// Whether a copy of `len` bytes may be direct ([`Shadow::direct`]): only
/// one whose first upload is written directly too ([`DIRECT_FIRST_MOST`]).
/// A bigger one's first upload would be staged for the next submission,
/// and a lock close before it, written directly, would be overwritten by
/// those older bytes when the submission's copy lands.
fn direct_size_ok(len: u64) -> bool {
    len <= DIRECT_FIRST_MOST
}

/// Writes into a direct buffer object's copy only the bytes of title memory
/// that differ from it, for `why`: compared with the copy itself in
/// write-back memory ([`Direct::WbL0`], [`diff_copy_wb`]), with its
/// [`Mirror`] in `GPU_UPLOAD` memory, which is never read
/// ([`diff_copy_wc_mirrored`]). Unchanged bytes are never touched (there: or
/// written as they are, beside a changed one), so shaders reading an earlier
/// slice of an open-lock ring are not disturbed. With the
/// object inside a heap kept committed (`crate::regions::in_committed_heap`),
/// read in place, and for 256 KiB and more only the pages the write watch
/// says were written since the last update with no lock open
/// ([`watch_plan`]); else read through a 16 KiB buffer on the stack. Ported
/// from neon-agi/tequila `3b383a4` (the mirror added).
fn direct_object_upload(shadow: &Shadow, object: &crate::bufobj::Object, why: crate::bufobj::Sent) {
    const CHUNK: usize = 16 << 10;
    const WATCH_MIN_BYTES: usize = 256 << 10;
    debug_assert_ne!(shadow.direct, Direct::No);
    let mut mirror = shadow.direct_lock.lock();
    let n = shadow.len as usize;
    let start = shadow.start as usize;
    let dst = shadow.data;
    if shadow.direct == Direct::GpuUpload && mirror.is_none() {
        // (Not met: `Shadow::uploaded_copy` fills both.)
        // SAFETY: the copy's mapping of at least `n` bytes, written only
        // under `direct_lock`.
        let filled = mirror.insert(unsafe { mirrored_fill(dst, start, n) });
        crate::bufobj::sent(object, why, filled);
        return;
    }
    let mut written = 0usize;
    // Title memory's bytes `src` at `at` on, `at + src.len() <= n`.
    let mut put = |at: usize, src: &[u8]| {
        written += match mirror.as_deref_mut() {
            // SAFETY: `dst` is the copy's mapping of at least `n` bytes,
            // written only under `direct_lock`; not read.
            Some(mirror) => unsafe {
                diff_copy_wc_mirrored(dst.add(at), &mut mirror[at..at + src.len()], src)
            },
            // SAFETY: as above, and with no mirror write-back memory.
            None => unsafe { diff_copy_wb(dst.add(at), src) },
        };
    };
    if crate::regions::in_committed_heap(start, n) {
        // SAFETY: `in_committed_heap` says `[start, start + n)` is committed
        // read-write title memory for the rest of the run.
        let src = unsafe { std::slice::from_raw_parts(start as *const u8, n) };
        // (Not at a first use, made under the table's lock: the watch has
        // locks of its own and may ask the system.)
        if n >= WATCH_MIN_BYTES
            && matches!(why, crate::bufobj::Sent::Close)
            && let Some((now, dirty, fresh)) = crate::watch::writes_fresh(start, start + n)
        {
            let since = shadow.direct_watch_since.load(Ordering::Relaxed);
            let (pages_only, may_mark) = watch_plan(since, fresh);
            if !pages_only {
                put(0, src);
            } else {
                let pages: Vec<usize> = dirty
                    .iter()
                    .filter(|&&(_, w)| w > since)
                    .map(|&(p, _)| p)
                    .collect();
                for (at, len) in watch_pages_to_copy(&pages, start, n, PAGE) {
                    put(at, &src[at..at + len]);
                }
            }
            // Only with no write lock open: a write under an open lock is
            // looked at again when it closes.
            if may_mark && !object.lock_open() {
                shadow.direct_watch_since.store(now, Ordering::Relaxed);
            }
        } else {
            put(0, src);
        }
    } else {
        let mut buf = [0u8; CHUNK];
        let mut at = 0usize;
        while at < n {
            let step = (n - at).min(CHUNK);
            let slice = &mut buf[..step];
            if !crate::host::read_title((start + at) as *const u8, slice) {
                slice.fill(0);
            }
            put(at, slice);
            at += step;
        }
    }
    let bytes = match mirror.as_deref() {
        Some(mirror) => {
            if written != 0 {
                wc_flush();
            }
            mirror
        }
        None => {
            std::sync::atomic::fence(Ordering::Release);
            // SAFETY: the write-back mapping of `n` bytes, written above
            // under `direct_lock`.
            unsafe { std::slice::from_raw_parts(dst, n) }
        }
    };
    crate::bufobj::sent(object, why, bytes);
}

/// Writes a direct taken buffer's copy from title memory: in write-back
/// `L0` memory only the changed bytes ([`diff_copy_wb`]); in `GPU_UPLOAD`
/// memory (write-combined, never read) all of it, then the write-combining
/// buffers flushed. Ported from neon-agi/tequila `3b383a4`.
///
/// All of it, and not only where title memory differs from what was last
/// written ([`Mirror`]): every taken buffer has a GPU-write bind, and shaders
/// rewrite the ring members the CPU fills in place (`crate::wcheap`). Where
/// the CPU writes the same bytes again (an instance that did not move), only
/// the card's bytes differ from them, which the CPU cannot see: they would
/// stay the shaders'. The upload through the copy queue sends the whole
/// buffer too, ordered after nothing on the card either
/// (`Host::small_and_heap_send`): the title writes a member again only once
/// the lists of its last use are done, and a member is a buffer of its own,
/// so the others of its ring are not touched.
fn direct_taken_upload(shadow: &Shadow, why: Upload) {
    const CHUNK: usize = 16 << 10;
    let _guard = shadow.direct_lock.lock();
    let n = shadow.len as usize;
    let start = shadow.start as usize;
    let dst = shadow.data;
    match shadow.direct {
        Direct::WbL0 => {
            if crate::regions::in_committed_heap(start, n) {
                // SAFETY: `in_committed_heap` says `[start, start + n)` is
                // committed read-write title memory; `dst` is the copy's
                // write-back mapping of at least `n` bytes, written only
                // under `direct_lock`.
                let src = unsafe { std::slice::from_raw_parts(start as *const u8, n) };
                unsafe { diff_copy_wb(dst, src) };
            } else {
                let mut buf = [0u8; CHUNK];
                let mut at = 0usize;
                while at < n {
                    let step = (n - at).min(CHUNK);
                    let slice = &mut buf[..step];
                    if !crate::host::read_title((start + at) as *const u8, slice) {
                        slice.fill(0);
                    }
                    // SAFETY: as above; `at + step <= n`.
                    unsafe { diff_copy_wb(dst.add(at), slice) };
                    at += step;
                }
            }
        }
        Direct::GpuUpload => {
            // SAFETY: `dst` is the copy's `GPU_UPLOAD` mapping of at least `n`
            // bytes, written only under `direct_lock`; overwritten whole,
            // never read.
            let into = unsafe { std::slice::from_raw_parts_mut(dst, n) };
            if !crate::host::read_title(start as *const u8, into) {
                into.fill(0);
            }
            wc_flush();
        }
        Direct::No => return,
    }
    std::sync::atomic::fence(Ordering::Release);
    if !matches!(why, Upload::Readback) {
        let i = why as usize * 2;
        OWNED_UPLOADS[i].fetch_add(1, Ordering::Relaxed);
        OWNED_UPLOADS[i + 1].fetch_add(shadow.len, Ordering::Relaxed);
    }
}

/// A write lock on the buffer object `object` (`crate::bufobj`) closed:
/// the whole object goes up from title memory to its copy, ordered before
/// the next submission ([`owned_sends`]); before its first use nothing
/// does (that use reads title memory). A direct copy is written now instead
/// ([`direct_object_upload`]).
/// Ported from neon-agi/tequila `3b383a4` (the direct copy).
pub(crate) fn object_written(object: &Arc<crate::bufobj::Object>) -> crate::bufobj::Closed {
    let start = object.start as u64;
    let shadow = {
        let map = buffers();
        map.range((start, 0)..=(start, usize::MAX))
            .find(|(_, e)| e.object.as_ref().is_some_and(|o| Arc::ptr_eq(o, object)))
            .and_then(|(_, e)| e.shadow.clone())
            .filter(|s| s.uploaded.is_some())
    };
    match shadow {
        Some(shadow) => {
            if shadow.direct != Direct::No && !shadow.data.is_null() {
                direct_object_upload(&shadow, object, crate::bufobj::Sent::Close);
            } else {
                owned_upload(&shadow, Upload::Written);
            }
            crate::bufobj::Closed::Sent
        }
        None => crate::bufobj::Closed::BeforeUse,
    }
}

/// The taken buffer at `start` (`crate::wcheap`) closed a write lock: the
/// whole buffer goes up from title memory to its copy, ordered before the
/// next submission ([`owned_sends`]), or when the copy is made if it is not
/// yet. Some(true) if it went up now, Some(false) if it waits for the copy,
/// None if no taken buffer is registered there. A direct copy is written
/// now instead ([`direct_taken_upload`]).
/// Ported from neon-agi/tequila `3b383a4` (the direct copy).
pub(crate) fn taken_written(start: u64) -> Option<bool> {
    // Its copy made, as at most closes: found with the table left as it is.
    let made = buffers()
        .range((start, 0)..=(start, usize::MAX))
        .map(|(_, e)| e)
        .find(|e| e.taken)
        .and_then(|e| e.shadow.clone().filter(|s| s.taken));
    if let Some(shadow) = made {
        taken_upload(&shadow);
        return Some(true);
    }
    let shadow = {
        let mut map = buffers_mut();
        let entry = map.range_mut((start, 0)..=(start, usize::MAX)).map(|(_, e)| e).find(|e| e.taken)?;
        match &entry.shadow {
            Some(shadow) if shadow.taken => shadow.clone(),
            _ => {
                entry.upload = true;
                return Some(false);
            }
        }
    };
    taken_upload(&shadow);
    Some(true)
}

/// A taken buffer's copy brought up to date at a lock's close: written now
/// if it is direct, else uploaded ahead of the next submission.
/// Ported from neon-agi/tequila `3b383a4`.
fn taken_upload(shadow: &Arc<Shadow>) {
    if shadow.direct != Direct::No && !shadow.data.is_null() {
        direct_taken_upload(shadow, Upload::Written);
    } else {
        owned_upload(shadow, Upload::Written);
    }
}

/// The readback object at `start` (`crate::copyback`) holds a CPU write
/// found at a lock's close: the whole object goes up from title memory to
/// its copy ahead of the next submission, or when the copy is made if it is
/// not yet. True if it went up now.
pub(crate) fn readback_written(start: u64) -> bool {
    let shadow = {
        let mut map = buffers_mut();
        let Some(entry) = map.range_mut((start, 0)..=(start, usize::MAX)).map(|(_, e)| e).find(|e| e.taken) else {
            return false;
        };
        match &entry.shadow {
            Some(shadow) if shadow.readback.is_some() => shadow.clone(),
            _ => {
                entry.upload = true;
                return false;
            }
        }
    };
    owned_upload(&shadow, Upload::Readback);
    true
}

/// The taken buffer at `start` is released (`crate::wcheap`): out of the
/// table with its copy, which the lists that hold it keep alive. Returns
/// whether one was there.
pub(crate) fn let_go_taken(start: u64) -> bool {
    let gone: Vec<Option<Arc<Shadow>>> = {
        let mut map = buffers_mut();
        let keys: Vec<(u64, usize)> =
            map.range((start, 0)..=(start, usize::MAX)).filter(|(_, e)| e.taken).map(|(k, _)| *k).collect();
        keys.into_iter()
            .filter_map(|k| map.remove(&k))
            .map(|e| {
                crate::descriptor::stage::changed(start, e.end);
                e.shadow
            })
            .collect()
    };
    let any = !gone.is_empty();
    let gone: Vec<Arc<Shadow>> = gone.into_iter().flatten().collect();
    if !gone.is_empty() {
        let bytes = gone.iter().fold(0usize, |acc, s| acc.saturating_add(s.len as usize));
        crate::host::retire_release(bytes, gone);
    }
    any
}

/// Why a taken buffer's or a buffer object's bytes go up from title
/// memory.
#[derive(Clone, Copy)]
pub(crate) enum Upload {
    /// Its initial data, or a write lock closed before its copy was made
    /// (a buffer object: its first use).
    First,
    /// A write lock closed.
    Written,
    /// A readback object's CPU write, found at a lock's close
    /// (`crate::copyback`, which counts it).
    Readback,
}

/// The most bytes of a direct copy's first upload written under the
/// table's write lock ([`lookup`]); a bigger one goes up as elsewhere
/// ([`first_sends`]). Ported from neon-agi/tequila `3b383a4`.
const DIRECT_FIRST_MOST: u64 = 512 << 10;

/// An upload of title memory to a copy in the card's memory, waiting for
/// the next submission ([`owned_sends`]): the caller copies `len` bytes
/// from `offset` in `upload` to `at` in `copy` ahead of the submission's lists.
pub(crate) struct OwnedSend {
    pub(crate) copy: Arc<Shadow>,
    pub(crate) upload: ID3D12Resource,
    pub(crate) offset: u64,
    /// Where in `copy` the bytes go (0 but for a close's changed pages, [`owned_upload`]).
    pub(crate) at: u64,
    pub(crate) len: u64,
    /// The upload arena it was cut from (`crate::staging::Piece`); none for
    /// a buffer of its own, which the caller retires once it is on the queue.
    arena: Option<usize>,
}

impl OwnedSend {
    /// Whether `upload` is a buffer of its own (retired by the caller).
    pub(crate) fn own_buffer(&self) -> bool {
        self.arena.is_none()
    }
}

/// The uploads waiting, and the upload memory they are cut from.
struct Sends {
    sends: Vec<OwnedSend>,
    staging: crate::staging::Staging,
}

static OWNED_SENDS: Mutex<Sends> = Mutex::new(Sends {
    sends: Vec::new(),
    staging: crate::staging::Staging::new("upload memory of buffer objects and taken buffers", crate::bufobj::upload_memory),
});

pub(crate) fn trim_uploads(finished: u64, now: u64) {
    let released = match OWNED_SENDS.try_lock() {
        Some(mut sends) => sends.staging.trim(finished, now),
        None => return,
    };
    if !released.is_empty() {
        tracing::debug!(arenas = released.len(), "buffer objects: released idle upload arenas");
    }
}

#[repr(align(64))]
struct AlignedBool(std::sync::atomic::AtomicBool);

impl std::ops::Deref for AlignedBool {
    type Target = std::sync::atomic::AtomicBool;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Whether [`OWNED_SENDS`] may hold any (asked at every submission).
/// Isolated on its own cache line away from [`OWNED_UPLOADS`].
static OWNED_WAITING: AlignedBool = AlignedBool(std::sync::atomic::AtomicBool::new(false));

/// Uploads of taken buffers' bytes since the start, by [`Upload`]: count
/// and bytes each, then those that found no upload buffer.
pub(crate) static OWNED_UPLOADS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// [`OWNED_SENDS`] taken for a copy's first upload ([`Upload::First`]) by
/// [`lookup`], with the piece of upload memory cut for it: under the table's
/// write lock, before the copy is stored in the table and before that lock
/// is let go. The caller stores the copy, lets the table go and queues the
/// upload ([`owned_upload_held`]). Another thread finds the copy only once
/// the table is let go, so its next submission ([`owned_sends`]) waits for
/// this lock and takes the upload, and a close's upload of the copy
/// ([`object_written`], [`taken_written`], [`readback_written`]) queues
/// behind it, with later bytes. A submission asks first whether any upload
/// waits ([`owned_sends_waiting`]): told so here, before the table is let
/// go.
///
/// The piece is cut here, before anything is stored: `Err` where upload
/// memory must be made first. The caller then stores nothing, lets both
/// locks go, makes it ([`crate::staging::Want::make`]) and tries the store
/// again with it (`made`), so that the copy is never in the table while its
/// first upload is not queued and [`OWNED_SENDS`] is free. What of `made`
/// is not used stays in it, for the caller to drop with no lock held.
///
/// One of two places locks nest under the table's write lock, in this
/// order. Nothing done under [`OWNED_SENDS`] takes the table's lock, waits for a thread that holds
/// it, or makes memory on the host: the cut from upload memory made
/// already, the store of the copy with what goes with it (the buffer
/// object's first use, the readback's note of its copy, the staged views'
/// change: locks of their own, under which nothing else is taken), the
/// read of title memory (it does not wait for a change of the mapping,
/// `crate::safecopy::read`), and the counts' and checks' own locks. Its
/// cost: the table's write lock, which every recording thread's
/// find waits for, is held while this waits for an upload under way on
/// another thread (a cut and a read of title memory), at a copy's first use
/// only; this copy's own bytes are read with the table let go.
///
/// The other: a direct copy's first upload of up to [`DIRECT_FIRST_MOST`]
/// bytes ([`lookup`]) is written under the table's write lock, and a direct
/// taken buffer's takes its `Shadow::direct_lock` there
/// ([`direct_taken_upload`]), so the table's lock nests over `direct_lock`
/// too, in that order. Deliberate, as tequila does it (neon-agi/tequila
/// `3b383a4`), so a close on another thread comes after the first bytes;
/// and only on the hosts whose copies are direct, an AMD APU
/// (`crate::host::wb_uploads`) and a discrete card with a resizable BAR
/// (`crate::host::rebar_direct_uploads`), where a buffer object's first bytes
/// are written before the lock is taken and only what changed since under it
/// ([`Shadow::uploaded_copy`]). The copy is new and not yet in the table, so
/// no other thread holds its `direct_lock`; nothing done under
/// `direct_lock` takes the table's lock or [`OWNED_SENDS`] (it reads title
/// memory, asks the write watch, writes the mapping and counts). Its cost:
/// the table's write lock is held while up to 512 KiB of title memory is
/// read and compared, at a direct copy's first use only.
fn first_sends(
    len: u64,
    made: &mut Option<crate::staging::Made>,
) -> Result<(MutexGuard<'static, Sends>, crate::staging::Piece), crate::staging::Want> {
    let mut sends = OWNED_SENDS.lock();
    let piece = sends.staging.cut_from(len, made)?;
    OWNED_WAITING.store(true, Ordering::Release);
    Ok((sends, piece))
}

/// The bytes of title memory under the copy `shadow` (a taken buffer's, a
/// buffer object's), now, into upload memory that goes to the copy on the
/// card ahead of the next submission's lists ([`owned_sends`];
/// `Host::small_send`). The piece is cut, the bytes read and the upload
/// queued in one section of [`OWNED_SENDS`]: a later upload holds later
/// bytes, whichever threads make them. Upload memory is made with the lock
/// let go (`crate::staging`): the submitting thread waits for this lock.
///
/// A buffer object's close after the one that sent it whole sends only the pages whose bytes
/// differ from those last sent ([`Shadow::sent`]; port-gellhorn 0.8.4: some 70 closes a frame
/// sent 20 MB of objects of which 0.5 MB had changed, and the copy queue held the card). The
/// object is written by the CPU only, so its copy on the card is what was last sent. Whole in
/// diagnostics builds (the check hashes whole objects) and with `VICTORYX_OBJECT_PAGES=0`. The
/// object's own lock is taken first and held to the queue, so its closes queue in turn; its
/// pages are read and compared under it alone, and [`OWNED_SENDS`] is taken only to cut and
/// queue (the two nest in this order only).
fn owned_upload(shadow: &Arc<Shadow>, why: Upload) {
    let mut made: Option<crate::staging::Made> = None;
    let by_pages = matches!(why, Upload::Written) && shadow.uploaded.is_some() && object_pages();
    let mut sent = by_pages.then(|| shadow.sent.lock());
    loop {
        if let Some(prints) = sent.as_mut().and_then(|s| s.as_mut()) {
            let (runs, bytes, now) = changed_pages(shadow, prints);
            if bytes.is_empty() {
                if let Some(object) = &shadow.uploaded {
                    crate::bufobj::sent(object, crate::bufobj::Sent::Close, &[]);
                }
                return;
            }
            let mut sends = OWNED_SENDS.lock();
            match sends.staging.cut_from(bytes.len() as u64, &mut made) {
                Ok(piece) => {
                    let crate::staging::Piece { buffer: upload, offset, data, arena } = piece;
                    // SAFETY: the upload memory's mapping, `bytes.len()` at least.
                    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len()) };
                    for (page, print) in now {
                        prints[page] = print;
                    }
                    let mut from = 0;
                    for (i, (at, len)) in runs.into_iter().enumerate() {
                        // Each further send of the piece is waited for in its arena too.
                        if i > 0 {
                            sends.staging.shared(arena);
                        }
                        sends.sends.push(OwnedSend { copy: shadow.clone(), upload: upload.clone(), offset: offset + from, at, len, arena });
                        from += len;
                    }
                    if let Some(object) = &shadow.uploaded {
                        crate::bufobj::sent(object, crate::bufobj::Sent::Close, &bytes);
                    }
                    OWNED_WAITING.store(true, Ordering::Release);
                    drop(sends);
                    drop(made);
                    return;
                }
                Err(want) => {
                    drop(sends);
                    drop(made.take());
                    match want.make() {
                        Some(m) => made = Some(m),
                        None => {
                            no_upload(shadow);
                            return;
                        }
                    }
                    continue;
                }
            }
        }
        let mut sends = OWNED_SENDS.lock();
        match sends.staging.cut_from(shadow.len, &mut made) {
            Ok(piece) => {
                owned_upload_held(sends, piece, shadow, why, sent.as_deref_mut());
                // (Made for another length: dropped unlocked.)
                drop(made);
                return;
            }
            Err(want) => {
                drop(sends);
                drop(made.take());
                match want.make() {
                    Some(m) => made = Some(m),
                    None => {
                        no_upload(shadow);
                        return;
                    }
                }
            }
        }
    }
}

/// No upload memory could be made for the copy `shadow`'s upload: its bytes
/// did not go up (counted; said once).
fn no_upload(shadow: &Shadow) {
    if shadow.uploaded.is_some() {
        crate::bufobj::no_upload();
    } else if OWNED_UPLOADS[4].fetch_add(1, Ordering::Relaxed) == 0 {
        tracing::warn!(
            start = format_args!("{:#x}", shadow.start),
            len = shadow.len,
            "taken buffer: its bytes could not go up to its copy, no upload buffer"
        );
    }
}

/// Whether a buffer object's later closes send only their changed pages ([`owned_upload`]):
/// not in diagnostics builds, nor with `VICTORYX_OBJECT_PAGES=0`.
fn object_pages() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !cfg!(feature = "diagnostics")
        && *ON.get_or_init(|| {
            let on = !std::env::var("VICTORYX_OBJECT_PAGES").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false"));
            tracing::info!(on, "buffer objects: a close sends only the pages that changed since the last (VICTORYX_OBJECT_PAGES)");
            on
        })
}

/// The page of a buffer object's [`Shadow::sent`].
const SENT_PAGE: usize = 4096;

/// A 256-bit fingerprint of a page's bytes: four lanes of a multiply-rotate mix over its
/// 8-byte words, each step one-to-one in the lane and in the word, so any one word changed
/// always changes it. Not a cryptographic hash: words changed so that their lane comes out
/// equal go unseen (some 2^-64 a page); a cryptographic one would cost the closing threads
/// many times more. As port-gellhorn's.
fn fingerprint(bytes: &[u8]) -> [u64; 4] {
    const K: [u64; 4] = [0x9e37_79b9_7f4a_7c15, 0xc2b2_ae3d_27d4_eb4f, 0x1656_67b1_9e37_79f9, 0xff51_afd7_ed55_8ccd];
    let mut h = K;
    let mut mix = |c: &[u8]| {
        for (lane, w) in c.chunks_exact(8).enumerate() {
            let w = u64::from_le_bytes([w[0], w[1], w[2], w[3], w[4], w[5], w[6], w[7]]);
            h[lane] = (h[lane] ^ w).wrapping_mul(K[lane]).rotate_left(29);
        }
    };
    let mut words = bytes.chunks_exact(32);
    words.by_ref().for_each(&mut mix);
    if !words.remainder().is_empty() {
        let mut tail = [0u8; 32];
        tail[..words.remainder().len()].copy_from_slice(words.remainder());
        mix(&tail);
    }
    h
}

/// The pages of `shadow`'s title memory (from its start) whose fingerprint differs from
/// `prints`, those last sent up: joined runs (offset, length), their bytes now in order, and
/// their fingerprints now. Nothing is changed.
#[allow(clippy::type_complexity)]
fn changed_pages(shadow: &Shadow, prints: &[[u64; 4]]) -> (Vec<(u64, u64)>, Vec<u8>, Vec<(usize, [u64; 4])>) {
    let (mut runs, mut bytes, mut now): (Vec<(u64, u64)>, Vec<u8>, Vec<_>) = (Vec::new(), Vec::new(), Vec::new());
    let mut page = [0u8; SENT_PAGE];
    for (i, last) in prints.iter().enumerate() {
        let at = i * SENT_PAGE;
        let read = &mut page[..(shadow.len as usize).saturating_sub(at).min(SENT_PAGE)];
        if read.is_empty() {
            break;
        }
        if !crate::host::read_title((shadow.start as usize + at) as *const u8, read) {
            read.fill(0);
        }
        let print = fingerprint(read);
        if print != *last {
            match runs.last_mut() {
                Some(run) if run.0 + run.1 == at as u64 => run.1 += read.len() as u64,
                _ => runs.push((at as u64, read.len() as u64)),
            }
            bytes.extend_from_slice(read);
            now.push((i, print));
        }
    }
    (runs, bytes, now)
}

/// [`owned_upload`] with [`OWNED_SENDS`] held already (`sends`) and the
/// piece of upload memory cut in that same section (`piece`, of
/// `shadow.len` bytes at least); `sent`, the copy's [`Shadow::sent`] held by
/// a close that may send pages later (a first use's upload keeps no
/// fingerprints).
fn owned_upload_held(
    mut sends: MutexGuard<'static, Sends>,
    piece: crate::staging::Piece,
    shadow: &Arc<Shadow>,
    why: Upload,
    sent: Option<&mut Option<Vec<[u64; 4]>>>,
) {
    let len = shadow.len;
    let crate::staging::Piece { buffer: upload, offset, data, arena } = piece;
    // SAFETY: the upload memory's mapping, `len` bytes at least.
    let into = unsafe { std::slice::from_raw_parts_mut(data, len as usize) };
    match &shadow.uploaded {
        Some(object) => {
            let why = match why {
                Upload::First => crate::bufobj::Sent::First,
                Upload::Written | Upload::Readback => crate::bufobj::Sent::Close,
            };
            // Diagnostics builds' check hashes what goes up: read beside,
            // not from the upload memory (write-combined).
            #[cfg(feature = "diagnostics")]
            {
                let _ = &sent;
                let mut beside = vec![0u8; len as usize];
                if !crate::host::read_title(shadow.start as *const u8, &mut beside) {
                    beside.fill(0);
                }
                into.copy_from_slice(&beside);
                crate::bufobj::sent(object, why, &beside);
            }
            #[cfg(not(feature = "diagnostics"))]
            {
                // A close that may send pages later keeps what it sent, read beside (the
                // upload memory is write-combined), as the next close's fingerprints.
                if let Some(sent) = sent {
                    let mut last = vec![0u8; len as usize];
                    if !crate::host::read_title(shadow.start as *const u8, &mut last) {
                        last.fill(0);
                    }
                    into.copy_from_slice(&last);
                    crate::bufobj::sent(object, why, &last);
                    *sent = Some(last.chunks(SENT_PAGE).map(fingerprint).collect());
                } else {
                    if !crate::host::read_title(shadow.start as *const u8, into) {
                        into.fill(0);
                    }
                    crate::bufobj::sent(object, why, into);
                }
            }
        }
        None => {
            // A readback object: what goes up is what the layer left on the
            // card, hashed beside (the upload memory is write-combined).
            if let Some(rb) = &shadow.readback {
                let mut beside = vec![0u8; len as usize];
                if !crate::host::read_title(shadow.start as *const u8, &mut beside) {
                    beside.fill(0);
                }
                into.copy_from_slice(&beside);
                crate::copyback::readbacks::sent_up(rb, &beside);
            } else if !crate::host::read_title(shadow.start as *const u8, into) {
                // A page not readable reads as zeros.
                into.fill(0);
            }
            if !matches!(why, Upload::Readback) {
                let i = why as usize * 2;
                OWNED_UPLOADS[i].fetch_add(1, Ordering::Relaxed);
                OWNED_UPLOADS[i + 1].fetch_add(len, Ordering::Relaxed);
            }
        }
    }
    sends.sends.push(OwnedSend { copy: shadow.clone(), upload, offset, at: 0, len, arena });
    OWNED_WAITING.store(true, Ordering::Release);
}

/// Whether uploads of taken buffers or buffer objects wait for a
/// submission ([`owned_sends`]).
pub(crate) fn owned_sends_waiting() -> bool {
    OWNED_WAITING.load(Ordering::Acquire)
}

/// The uploads waiting, in the order they were made, taken by submission
/// `number`: the caller copies each ahead of the submission's lists and
/// retires the upload buffers of their own once they are on the queue. The
/// arenas they were cut from are used again once that submission has
/// finished.
pub(crate) fn owned_sends(number: u64) -> Vec<OwnedSend> {
    let mut s = OWNED_SENDS.lock();
    OWNED_WAITING.store(false, Ordering::Release);
    let sends = std::mem::take(&mut s.sends);
    for send in &sends {
        s.staging.taken(send.arena, number);
    }
    sends
}

/// The title released it; lists that still hold its copy keep it alive.
pub(crate) fn unregister(resource: usize, start: u64) {
    let mut map = buffers_mut();
    // Another buffer or a window answers for its range from now on (told
    // under the lock).
    if let Some(entry) = map.remove(&(start, resource)) {
        crate::descriptor::stage::changed(start, entry.end);
    }
}

/// Whether `buffer` is the copy of a title buffer that holds `address`. Makes
/// none. Ported from `larpcity/larp#6271` (GPL-3.0-or-later).
pub(crate) fn copies(address: u64, buffer: &ID3D12Resource) -> bool {
    buffers()
        .range(..=(address, usize::MAX))
        .rev()
        .take(64)
        .any(|(_, e)| e.end > address && e.shadow.as_ref().is_some_and(|s| s.buffer == *buffer))
}

/// The title buffer holding `address`, as (start, length), without making
/// its copy (diagnostics: which buffer a dropped program's root view names;
/// `crate::bufahead`: whether the copy [`find`] would make fits its frame).
pub(crate) fn extent(address: u64) -> Option<(u64, u64)> {
    buffers()
        .range(..=(address, usize::MAX))
        .rev()
        .take(64)
        .find(|(_, e)| e.end > address)
        .map(|(k, e)| (k.0, e.end - k.0))
}

/// The copy of the innermost title buffer holding `[address, address +
/// len)`, made on first use. A `len` of 0 or 1 is an ask without a length
/// (a root view: the caller reads on to the copy's end).
#[track_caller]
pub(crate) fn find(address: u64, len: u64) -> Option<Arc<Shadow>> {
    found(address, len).map(Found::shared)
}

/// [`find`], with the copy as the calling thread has it ([`Found`]): for an
/// ask that uses the copy and lets it go.
#[track_caller]
pub(crate) fn found(address: u64, len: u64) -> Option<Found> {
    let end = address.checked_add(len.max(1))?;
    // A piece's address (`crate::pieces`): its buffer's host copy object.
    if crate::pieces::holds(address, len) {
        return crate::pieces::answer(address).map(Found::Shared);
    }
    // The fed heap: its one copy answers for every title buffer in it,
    // whatever is registered or released (as `crate::draw`'s `Memo::find`),
    // so a change of the table does not send the ask to the table's lock.
    // Diagnostics builds look it up: their checks compare against that.
    #[cfg(not(feature = "diagnostics"))]
    if let Some(fed) = crate::heapfeed::copy_holding(address, len.max(1)) {
        return Some(Found::Fed(fed));
    }
    // An address of the streaming allocator's arena reaching the card with
    // no piece: answered as any title memory, and counted with its asker.
    #[cfg(feature = "diagnostics")]
    if crate::pager::in_arena(address as usize, 1) {
        crate::pieces::arena_asked(address, std::panic::Location::caller());
    }
    // The fed heap, asked about by the thread before, the table as it was
    // then: the same copy, with no lock taken.
    if let Some(copy) = kept(address, end, std::rc::Rc::clone) {
        #[cfg(feature = "diagnostics")]
        KEPT_ASKS[0].fetch_add(1, Ordering::Relaxed);
        return Some(Found::Kept(copy));
    }
    // Not answered: the answers the table's change has ended go, with
    // their copies, whatever this ask finds.
    let opened = OPENED.load(Ordering::Acquire);
    KEPT_ANSWERS.with_borrow_mut(|(kept, _)| {
        if kept.iter().any(|k| k.opened != opened) {
            kept.retain(|k| k.opened == opened);
        }
    });
    lookup(address, len, end).map(Found::Shared)
}

/// The first 64 KiB of the address space: never mapped on Windows (nor
/// under Wine), and no title memory on the console.
///
/// An ask for title memory there outside any buffer gets no copy, nor an
/// ask outside buffers whose window would begin there (`loose`): the caller
/// then does what it does for memory with no copy (a view is left null, a
/// vertex buffer unbound, an indexed draw dropped), and a root constant
/// buffer or shader resource view there is bound to a buffer of zeros
/// (`crate::draw`, [`zeros`]): what a null view reads. Such an ask would
/// otherwise make the 4 MiB window at 0, whose bytes are whatever the host
/// has from 0x10000 on (on Wine a thread's stack, read through its guard
/// page).
///
/// One run: the window at 0 refreshed 0.4-3.1 times a frame, each time all
/// 4 MiB from 0 (1.6-13 MB a frame, 1-45 ms): only a root shader
/// resource view brings a copy up to date from its address to the copy's
/// end (`crate::draw`'s `root_view`), so that is a root view at address 0.
/// The asks the diagnostics named were at 0 (lengths 0, 1, 32, 80, 96 and
/// 480), at 2 (480) and at 7 (48).
const NULL_PAGE: u64 = 0x1_0000;

/// Asks for a copy of memory in the first 64 KiB outside any buffer since
/// the start.
pub(crate) static NULL_ASKS: AtomicU64 = AtomicU64::new(0);

/// Whether `address` lies in the first 64 KiB, where nothing is mapped.
pub(crate) fn in_null_page(address: u64) -> bool {
    address < NULL_PAGE
}

/// A committed buffer of `bytes` zeros in `pool`, named `what`: what nothing writes
/// and a shader reads in place of a view the title did not give. Its GPU
/// address and the buffer, or `None` if it could not be made.
/// Ported from `larpcity/larp#6324` (GPL-3.0-or-later).
fn zeros_of(
    bytes: u64,
    pool: crate::hostmem::Pool,
    what: &'static str,
) -> Option<(ID3D12Resource, u64)> {
    // A committed resource starts zeroed.
    let (buffer, _) = host()?.shared_buffer(pool, bytes)?;
    crate::host::name(&buffer, || what.into());
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    Some((buffer, gpu))
}

/// The value of `cell`, which `make` makes at the first ask that succeeds. A failed make (a
/// buffer the host could not allocate under pressure) is not kept: a later ask makes again, but
/// not within the `frame` it failed in (`failed` holds that frame plus one), as every draw of a
/// frame asks. Two asks racing may both make; one value is kept and the other dropped unused.
fn kept_once<'a, T>(
    cell: &'a std::sync::OnceLock<T>,
    failed: &std::sync::atomic::AtomicU64,
    frame: u64,
    make: impl FnOnce() -> Option<T>,
) -> Option<&'a T> {
    use std::sync::atomic::Ordering::Relaxed;
    if let Some(kept) = cell.get() {
        return Some(kept);
    }
    if failed.load(Relaxed) == frame.saturating_add(1) {
        return None;
    }
    let Some(made) = make() else {
        failed.store(frame.saturating_add(1), Relaxed);
        return None;
    };
    Some(cell.get_or_init(|| made))
}

/// A buffer of zeros of 64 KiB, that nothing writes: what a root view at a
/// null address reads ([`NULL_PAGE`]), and the most a constant buffer view
/// can reach. Made at the first ask that can ([`kept_once`]). Its GPU
/// address, or `None` if this ask could not make it.
pub(crate) fn zeros() -> Option<u64> {
    static ZEROS: std::sync::OnceLock<(ID3D12Resource, u64)> = std::sync::OnceLock::new();
    static FAILED: AtomicU64 = AtomicU64::new(0);
    kept_once(&ZEROS, &FAILED, crate::frame::current(), || {
        zeros_of(
            NULL_PAGE,
            crate::hostmem::Pool::Copies,
            "zeros for views at a null address",
        )
    })
    .map(|z| z.1)
}

/// The bytes of a table the shaders index by a view heap slot
/// (`vx_shader::emit::SLOT_STRIDES`, `SLOT_SHIFTS`): a dword for each of
/// the [`vx_shader::emit::SLOT_STRIDES_COUNT`] slots a shader can name.
const HEAP_TABLE_BYTES: u64 = vx_shader::emit::SLOT_STRIDES_COUNT as u64 * 4;

/// A buffer of [`HEAP_TABLE_BYTES`] zeros that nothing writes, made at the first ask that can
/// ([`kept_once`]):
/// what a shader that picks buffers by view heap slot reads when no view
/// heap is bound, for the stride and the shift of every slot it can name
/// (a root view has no size, so a shorter buffer is read past its end).
/// Its GPU address, or `None` if this ask could not make it.
pub(crate) fn heap_table_zeros() -> Option<u64> {
    static ZEROS: std::sync::OnceLock<(ID3D12Resource, u64)> = std::sync::OnceLock::new();
    static FAILED: AtomicU64 = AtomicU64::new(0);
    kept_once(&ZEROS, &FAILED, crate::frame::current(), || {
        zeros_of(
            HEAP_TABLE_BYTES,
            crate::hostmem::Pool::Bind,
            "zeros for the tables of a view heap that is not set",
        )
    })
    .map(|z| z.1)
}

/// Diagnostics: asks in the first 64 KiB outside any buffer, by where in
/// our code they were made (`std::panic::Location` of the caller of
/// `find`; s1's backtraces had no symbols): the first of each
/// place said with its address and length, then every power of two.
#[cfg(feature = "diagnostics")]
fn say_null_ask(address: u64, len: u64, at: &'static std::panic::Location<'static>) {
    static SAID: Mutex<Vec<(&'static std::panic::Location<'static>, u64)>> = Mutex::new(Vec::new());
    let times = {
        let mut said = SAID.lock();
        match said.iter_mut().find(|s| s.0 == at) {
            Some(s) => {
                s.1 += 1;
                s.1
            }
            None => {
                said.push((at, 1));
                1
            }
        }
    };
    if !times.is_power_of_two() {
        return;
    }
    tracing::warn!(
        address = format_args!("{address:#x}"),
        len,
        times,
        asked_at = %at,
        "host copy: of title memory asked for in the first 64 KiB, or outside buffers where its window would begin there, \
         none is made"
    );
}

/// The innermost title buffer holding `[address, end)`: as [`lookup`]
/// finds it, among the 64 that start at or below `address`.
fn holding(map: &Buffers, address: u64, end: u64) -> Option<(u64, usize)> {
    map.range(..=(address, usize::MAX)).rev().take(64).find(|(_, e)| e.end >= end).map(|(k, _)| *k)
}

/// The outermost registered title buffer of the graphics heap that holds
/// the buffer `key`, as `[start, end)`: the heap's own title buffer (the
/// title's resource over its transient pool, frame heaps and pools), inside
/// which every other buffer of the heap lies. `None` if `key` is not in the
/// graphics heap.
fn heap_buffer(map: &Buffers, key: (u64, usize)) -> Option<(u64, u64)> {
    let end = map.get(&key)?.end;
    if !crate::regions::in_graphics_heap(key.0 as usize, end as usize) {
        return None;
    }
    map.range(..=(key.0, usize::MAX))
        .filter(|(k, e)| e.end >= end && crate::regions::in_graphics_heap(k.0 as usize, e.end as usize))
        .map(|(k, e)| (k.0, e.end))
        .min_by_key(|&(start, end)| (start, std::cmp::Reverse(end)))
}

/// [`holding`], with the span of addresses whose asks ending at or below
/// the holder's end find the same holder while the table is as it is
/// ([`Kept`]): from the start of the first buffer at or below `address`, or
/// the furthest end of the buffers passed over if that is higher, up to the
/// start of the next buffer above `address`.
fn holding_span(map: &Buffers, address: u64, end: u64) -> Option<((u64, usize), u64, u64)> {
    let mut from = None;
    let mut passed = 0;
    for (k, e) in map.range(..=(address, usize::MAX)).rev().take(64) {
        let from = *from.get_or_insert(k.0);
        if e.end >= end {
            let until = map
                .range((std::ops::Bound::Excluded((address, usize::MAX)), std::ops::Bound::Unbounded))
                .next()
                .map_or(u64::MAX, |(k, _)| k.0);
            return Some((*k, from.max(passed), until));
        }
        passed = passed.max(e.end);
    }
    None
}

/// The bytes from `base` a buffer view described as `[base, base + width)`
/// is found by, the view's elements ending at `read_end`: `width`, or the
/// size of the buffer registered at `base` where the description pads it.
///
/// The title describes the placed views of its vertex and index buffers
/// with the buffer's count x stride rounded up to 16 B
/// (`desc_create_buffer_srv_r16_q` 0x1415E6C70, `desc_create_buffer_srv_raw_q`
/// 0x144EC5A70; `gbuf_create_resource` 0x14006DC20 sizes their API resource
/// so too), while their memory is count x stride, allocated on 16 B, and
/// such a buffer with no API resource is registered with count x stride
/// (`crate::bufobj`). The view's elements end inside count x stride; the 4
/// to 12 bytes past it are the allocation's alignment. Found by the padded
/// width, no registered buffer held the view and the lookup made a window
/// outside buffers over it. So when
/// no registered buffer holds `[base, base + width)`, `width` is the
/// longest buffer at `base` rounded up to 16 B and the view's elements end
/// inside that buffer, the view is that buffer's.
pub(crate) fn view_extent(base: u64, width: u64, read_end: u64) -> u64 {
    if width == 0 || !width.is_multiple_of(16) {
        return width;
    }
    let Some(end) = base.checked_add(width) else { return width };
    // (A kept answer: a registered buffer holds it.)
    if kept(base, end, |_| ()).is_some() {
        return width;
    }
    let map = buffers();
    if holding(&map, base, end).is_some() {
        return width;
    }
    let Some((_, entry)) = map.range((base, 0)..=(base, usize::MAX)).max_by_key(|(_, e)| e.end) else {
        return width;
    };
    let len = entry.end - base;
    let padded = len.next_multiple_of(16) == width;
    let inside = read_end <= entry.end;
    #[cfg(feature = "diagnostics")]
    {
        // Another buffer registered in the bytes the cut leaves out: they
        // would not be the allocation's alignment (must be 0).
        let tail_held = map.range((entry.end, 0)..(end, 0)).next().is_some();
        let chain = entry.object.as_ref().map(|o| o.chain());
        drop(map);
        padded::seen(base, len, width, padded, inside, tail_held, chain);
    }
    if padded && inside { len } else { width }
}

/// Diagnostics of [`view_extent`] and of the windows outside buffers in the
/// two heaps.
#[cfg(feature = "diagnostics")]
mod padded {
    use std::collections::{HashMap, HashSet};
    use parking_lot::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use crate::writers::DEPTH;

    /// Views found by their buffer cut to its size, by the bytes cut
    /// (1 to 15); left to the padded width: not the buffer rounded up to
    /// 16 B, the view's elements past the buffer's end; cut with another
    /// buffer registered in the bytes left out; windows outside buffers
    /// made for asks in the two heaps.
    const CUT: usize = 0;
    const NOT_PADDED: usize = 16;
    const READ_PAST: usize = 17;
    const TAIL_HELD: usize = 18;
    const WINDOWS: usize = 19;
    const N: usize = 20;
    static COUNTS: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];
    /// The counts at the last report.
    static LAST: Mutex<[u64; N]> = Mutex::new([0; N]);

    /// Per creation chain of the buffer cut to (none: a buffer of the
    /// API's): views cut, distinct buffers, the most bytes cut.
    #[derive(Default)]
    struct Site {
        views: u64,
        buffers: u64,
        most: u64,
    }
    type Sites = HashMap<[u64; DEPTH], Site>;
    static SITES: Mutex<Option<Sites>> = Mutex::new(None);
    /// The buffers (start, bytes) cut to so far, at most [`BUFFERS_MOST`].
    static CUT_TO: Mutex<Option<HashSet<(u64, u64)>>> = Mutex::new(None);
    const BUFFERS_MOST: usize = 1 << 16;

    pub(super) fn seen(
        base: u64,
        len: u64,
        width: u64,
        padded: bool,
        inside: bool,
        tail_held: bool,
        chain: Option<[u64; DEPTH]>,
    ) {
        let add = |i: usize| COUNTS[i].fetch_add(1, Relaxed);
        if !padded {
            add(NOT_PADDED);
            return;
        }
        if !inside {
            add(READ_PAST);
            return;
        }
        let cut = width - len;
        add(CUT + cut as usize);
        if tail_held {
            add(TAIL_HELD);
        }
        let new = {
            let mut set = CUT_TO.lock();
            let set = set.get_or_insert_with(HashSet::new);
            set.len() < BUFFERS_MOST && set.insert((base, len))
        };
        let mut sites = SITES.lock();
        let site = sites.get_or_insert_with(HashMap::new).entry(chain.unwrap_or([0; DEPTH])).or_default();
        site.views += 1;
        site.buffers += u64::from(new);
        site.most = site.most.max(cut);
    }

    /// A window outside buffers was made for an ask in the two heaps.
    pub(super) fn window_made() {
        COUNTS[WINDOWS].fetch_add(1, Relaxed);
    }

    pub(super) fn report(frames: f64) {
        let now: [u64; N] = std::array::from_fn(|i| COUNTS[i].load(Relaxed));
        let last = std::mem::replace(&mut *LAST.lock(), now);
        let per = |i: usize| (now[i] - last[i]) as f64 / frames.max(1.0);
        let cut_now: u64 = now[CUT..CUT + 16].iter().sum();
        let cut_last: u64 = last[CUT..CUT + 16].iter().sum();
        let by_bytes: Vec<String> =
            (1..16).filter(|&b| now[CUT + b] > 0).map(|b| format!("{b} B {}", now[CUT + b])).collect();
        let sites: Vec<String> = {
            let sites = SITES.lock();
            let mut rows: Vec<(&[u64; DEPTH], &Site)> = sites.iter().flatten().collect();
            rows.sort_by_key(|r| std::cmp::Reverse(r.1.views));
            rows.iter()
                .take(12)
                .map(|(chain, s)| {
                    let by = if chain.iter().all(|&f| f == 0) {
                        "a buffer of the API's".to_owned()
                    } else {
                        crate::writers::chain_text(chain)
                    };
                    format!("{} views, {} buffers, up to {} B cut: {by}", s.views, s.buffers, s.most)
                })
                .collect()
        };
        let (alive, alive_bytes) = super::windows_in_heaps();
        tracing::debug!(
            "  buffer views whose description pads their buffer (the width rounded up to 16 B past it), per frame: \
             found by the buffer cut to its size {:.1} ({cut_now} since the start; by the bytes cut: {}); left to the \
             padded width: not the buffer's size rounded up to 16 B {:.1} ({} since the start), elements past the \
             buffer's end {:.1} ({} since the start); cut with another buffer registered in the bytes left out (must \
             be 0) {} since the start; by the creation of the buffer cut to, since the start: {}. Windows outside \
             buffers for asks in the two heaps: made {:.2} a frame ({} since the start), alive {alive} ({:.1} MB)",
            (cut_now - cut_last) as f64 / frames.max(1.0),
            if by_bytes.is_empty() { "none".to_owned() } else { by_bytes.join(", ") },
            per(NOT_PADDED),
            now[NOT_PADDED],
            per(READ_PAST),
            now[READ_PAST],
            now[TAIL_HELD],
            if sites.is_empty() { "none".to_owned() } else { sites.join("; ") },
            per(WINDOWS),
            now[WINDOWS],
            alive_bytes as f64 / 1e6,
        );
    }
}

/// Diagnostics: the frame line of [`view_extent`] and of the windows
/// outside buffers in the two heaps.
#[cfg(feature = "diagnostics")]
pub(crate) fn padded_report(frames: f64) {
    padded::report(frames);
}

/// Diagnostics: the windows outside buffers alive whose lowest ask lies in
/// the two heaps, and their bytes.
#[cfg(feature = "diagnostics")]
fn windows_in_heaps() -> (u64, u64) {
    let loose = LOOSE.read();
    loose
        .values()
        .filter(|s| crate::bufobj::counts_miss(s.asked[0].load(Ordering::Relaxed) as usize))
        .fold((0, 0), |(n, bytes), s| (n + 1, bytes + s.len))
}

/// Small copies asked for this frame, by placement ([`SMALL`]).
fn note_small(shadow: &Shadow) {
    if !shadow.owned && !shadow.mapped && shadow.len.next_multiple_of(1 << 16) < CARD_LEAST {
        // Read first: most asks find it noted (a store each time made
        // every binding thread write the copy's line).
        let frame = crate::frame::current();
        if shadow.seen.load(Ordering::Relaxed) != frame && shadow.seen.swap(frame, Ordering::Relaxed) != frame {
            SMALL[if shadow.card.is_some() { 1 } else { 2 }].fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// How [`lookup`] makes a title buffer's copy: decided under the table's
/// read lock, made with no lock held.
enum Plan {
    /// A buffer object in its class (`crate::bufobj`): its copy
    /// ([`Shadow::uploaded_copy`]), to which title memory's bytes go up
    /// ahead of the next submission.
    Uploaded(Arc<crate::bufobj::Object>),
    /// Memory the GPU owns (`crate::regions::owned`): a copy in the card's
    /// memory and nothing else ([`Shadow::owned_copy`]); whether it is a
    /// taken buffer's whose title memory holds bytes the CPU wrote.
    Owned { written: bool },
    /// The title's graphics heap while it is fed (`crate::heapfeed`): the
    /// fed heap's copy, which the heap's title buffer `[.0, .1)` is made
    /// and filled as if it is not yet ([`fed_for`]).
    Fed(u64, u64),
    /// Any other title memory: a copy of its own ([`mirrored`]).
    Mirrored,
}

/// What [`lookup`] read of a table entry when it decided its [`Plan`]:
/// the copy made is stored only in an entry that is still so.
struct Seen {
    end: u64,
    taken: bool,
    object: Option<Arc<crate::bufobj::Object>>,
    in_class: bool,
}

impl Seen {
    fn of(entry: &Entry) -> Seen {
        Seen {
            end: entry.end,
            taken: entry.taken,
            object: entry.object.clone(),
            in_class: entry.object.as_ref().is_some_and(|o| o.in_class()),
        }
    }

    fn holds(&self, entry: &Entry) -> bool {
        entry.end == self.end
            && entry.taken == self.taken
            && match (&entry.object, &self.object) {
                (None, None) => true,
                (Some(now), Some(then)) => Arc::ptr_eq(now, then) && now.in_class() == self.in_class,
                _ => false,
            }
    }
}

/// Copies [`lookup`] made and let go because another thread stored one
/// first, or the entry changed meanwhile, since the last [`makers_line`]
/// (batch B5: a release count, for the A/B of `VICTORYX_ONE_MAKER`).
static LOST: AtomicU64 = AtomicU64::new(0);

/// [`found`] by the table of title buffers.
///
/// The table's lock protects the table; the host's calls that make a copy
/// are made with no lock of the table held, since every recording thread's
/// find waits for its write lock. So an ask that finds no copy decides what
/// to make under the read lock ([`Plan`], [`Seen`]), makes it with no lock
/// held, and stores it under the write lock with the entry looked up again:
/// if the buffer that holds the ask, its end or its class changed
/// meanwhile, it starts over; if another thread stored a usable copy
/// first, that one is the answer. A copy made and not stored is dropped
/// with the table let go; no submission named it, so it is not retired.
/// What its making counted (the host's account of its memory, the copies
/// alive, the bytes of copies in the card's memory, the small copies) its
/// drop takes back (`impl Drop for Shadow`).
#[track_caller]
fn lookup(address: u64, len: u64, end: u64) -> Option<Arc<Shadow>> {
    // Upload memory made for a copy's first upload ([`first_sends`]),
    // carried to the next try. Declared before the table's guards: what is
    // left of it is dropped after they are let go.
    let mut upload: Option<crate::staging::Made> = None;
    'ask: loop {
        // Most asks find the buffer's copy made and its class as it was:
        // under the read lock, which all recording threads share. Else what
        // to make is decided there.
        let (key, seen, plan) = {
            let map = buffers();
            let Some((key, from, until)) = holding_span(&map, address, end) else {
                return missed(map, address, end, len);
            };
            let entry = &map[&key];
            if let Some(shadow) = &entry.shadow {
                // The fed heap, which is no buffer object's: its copy stands
                // until the table is opened, and the thread keeps the answer
                // (under the read lock: the count is the table's as read).
                if entry.object.is_none() && shadow.fed {
                    #[cfg(feature = "diagnostics")]
                    KEPT_ASKS[1].fetch_add(1, Ordering::Relaxed);
                    keep(Kept {
                        opened: OPENED.load(Ordering::Acquire),
                        from,
                        until,
                        end: entry.end,
                        copy: std::rc::Rc::new(shadow.clone()),
                    });
                }
                match &entry.object {
                    // A buffer object in its class: its copy as made.
                    Some(object) if object.in_class() => return Some(shadow.clone()),
                    // One that left its class: once its uploaded copy is
                    // replaced (below), the mirrored copy.
                    Some(_) if shadow.uploaded.is_some() => {}
                    _ => {
                        note_small(shadow);
                        return Some(shadow.clone());
                    }
                }
            }
            let bytes = entry.end - key.0;
            let plan = match &entry.object {
                // A buffer object in its class: its copy is made at its first
                // use, and title memory's bytes go up to it ahead of the next
                // submission. Once it has left the class: its copy goes (the
                // lists and views holding it keep it) and another is made as
                // for any title buffer.
                Some(object) if object.in_class() => Plan::Uploaded(object.clone()),
                _ if crate::regions::owned(key.0 as usize, bytes as usize) => Plan::Owned {
                    written: entry.taken && entry.upload,
                },
                // The title's graphics heap, whatever the size: fed in the
                // card's memory, another title buffer inside it sharing its
                // copy. While the card buffer is not yet made, the heap's own
                // title buffer is what is fed, whichever buffer of the heap is
                // asked for first ([`heap_buffer`]).
                _ if crate::regions::in_graphics_heap(key.0 as usize, (key.0 + bytes) as usize)
                    && crate::heapfeed::feeding(key.0, bytes) =>
                {
                    let heap = if crate::heapfeed::on() && !crate::heapfeed::made() { heap_buffer(&map, key) } else { None };
                    let (from, to) = heap.unwrap_or((key.0, key.0 + bytes));
                    Plan::Fed(from, to)
                }
                _ => Plan::Mirrored,
            };
            (key, Seen::of(entry), plan)
        };
        let bytes = seen.end - key.0;
        // With `VICTORYX_ONE_MAKER`, one thread at a time makes the copy of
        // a buffer as read ([`MakerTurn`]); one that waited for another's
        // asks again and finds it stored. The turn is held until the copy
        // is stored or let go (the end of this pass of the loop). The fed
        // heap has a maker's lock of its own ([`fed_for`]).
        let _turn = match plan {
            Plan::Fed(..) => None,
            _ if !one_maker() => None,
            _ => match MakerTurn::take((key.0, seen.end, seen.object.as_ref().map_or(0, |o| Arc::as_ptr(o) as usize))) {
                Turn::Mine(turn) => turn,
                Turn::Waited => continue 'ask,
            },
        };
        // Made with no lock held. (Told to `crate::bufahead`, whose worker
        // tells a copy it made from one it found.)
        crate::bufahead::creating();
        let copy = match plan {
            Plan::Uploaded(object) => Arc::new(Shadow::uploaded_copy(object)?),
            Plan::Owned { written } => Arc::new(Shadow::owned_copy(key.0, bytes, false, written)?),
            Plan::Fed(from, to) => match fed_for(key.0, bytes, from, to) {
                Some(fed) => fed,
                None => Arc::new(mirrored(key.0, bytes)?),
            },
            Plan::Mirrored => Arc::new(mirrored(key.0, bytes)?),
        };
        // Whether no upload memory could be made for its first upload: it
        // is stored without one.
        let mut no_memory = false;
        // Stored under the write lock, the entry found again.
        loop {
            let mut map = buffers_mut();
            let entry = match holding(&map, address, end) {
                Some(k) if k == key => map.get_mut(&key).filter(|e| seen.holds(e)),
                _ => None,
            };
            let Some(entry) = entry else {
                drop(map);
                lost(copy);
                continue 'ask;
            };
            // An uploaded copy of a buffer object that left its class is
            // replaced; any other copy another thread stored is the answer.
            let stale = !seen.in_class && entry.shadow.as_ref().is_some_and(|s| s.uploaded.is_some());
            if !stale && let Some(shadow) = &entry.shadow {
                let shadow = shadow.clone();
                drop(map);
                lost(copy);
                note_small(&shadow);
                return Some(shadow);
            }
            // A taken buffer whose title memory holds bytes the CPU wrote
            // (read here: a close may have said so since the plan) and a
            // buffer object: their bytes go up once, ahead of the next
            // submission, queued before another thread can find the copy
            // ([`first_sends`]). A direct copy ([`Shadow::direct`]) of up to
            // [`DIRECT_FIRST_MOST`] bytes is written now instead, under the
            // table's lock, so a close on another thread comes after it.
            // Ported from neon-agi/tequila `3b383a4`.
            let direct_first = copy.direct != Direct::No
                && (copy.uploaded.is_some() || (entry.taken && entry.upload && copy.taken))
                && !copy.data.is_null()
                && copy.len <= DIRECT_FIRST_MOST;
            let first = !direct_first
                && (copy.uploaded.is_some() || (entry.taken && entry.upload && copy.taken));
            let sends = if first && !no_memory {
                match first_sends(copy.len, &mut upload) {
                    Ok(sends) => Some(sends),
                    Err(want) => {
                        // Nothing stored: both locks let go while it is made.
                        drop(map);
                        drop(upload.take());
                        match want.make() {
                            Some(made) => upload = Some(made),
                            None => no_memory = true,
                        }
                        continue;
                    }
                }
            } else {
                None
            };
            if direct_first {
                match &copy.uploaded {
                    // Filled when it was made: what the title wrote since.
                    Some(object) if copy.direct == Direct::GpuUpload => {
                        direct_object_upload(&copy, object, crate::bufobj::Sent::First);
                    }
                    Some(object) => {
                        let n = copy.len as usize;
                        // SAFETY: the copy's write-back mapping of at least
                        // `n` bytes; no other thread can find the copy yet.
                        let into = unsafe { std::slice::from_raw_parts_mut(copy.data, n) };
                        if !crate::host::read_title(copy.start as *const u8, into) {
                            into.fill(0);
                        }
                        std::sync::atomic::fence(Ordering::Release);
                        crate::bufobj::sent(object, crate::bufobj::Sent::First, into);
                    }
                    None => {
                        direct_taken_upload(&copy, Upload::First);
                        entry.upload = false;
                    }
                }
            }
            if let Some(object) = &copy.uploaded {
                object.first_use();
            }
            if let Some(rb) = &copy.readback {
                rb.copy_made(&copy);
            }
            if first && copy.uploaded.is_none() {
                entry.upload = false;
            }
            let old = if stale { entry.shadow.take() } else { None };
            if old.is_some() {
                crate::descriptor::stage::changed(key.0, entry.end);
            }
            entry.shadow = Some(copy.clone());
            drop(map);
            match sends {
                Some((sends, piece)) => owned_upload_held(sends, piece, &copy, Upload::First, None),
                None if first => no_upload(&copy),
                None => {}
            }
            if let Some(old) = old {
                crate::host::retire_release(old.len as usize, old);
            }
            if copy.card.is_some() {
                CARDED.lock().push(Arc::downgrade(&copy));
            }
            note_small(&copy);
            return Some(copy);
        }
    }
}

/// A copy [`lookup`] made and did not store, let go with no lock of the
/// table held (counted). The fed heap's copy is not lost: the feed holds
/// it.
fn lost(copy: Arc<Shadow>) {
    if !copy.fed {
        LOST.fetch_add(1, Ordering::Relaxed);
    }
    drop(copy);
}

/// batch B5: whether one thread at a time makes the copy of a title
/// buffer (`VICTORYX_ONE_MAKER=1`). Off, as before: threads that meet a new
/// buffer at once each make a copy and all but the first are let go
/// ([`LOST`]). Ported from `larp-more-better/larp-more-better` `2f3d9c9`
/// (`LARP_ONE_MAKER`, GPL-3.0-or-later).
fn one_maker() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = vx_core::switch::on("VICTORYX_ONE_MAKER");
        if on {
            tracing::info!("host copies: one thread at a time makes a title buffer's copy (VICTORYX_ONE_MAKER)");
        }
        on
    })
}

/// A title buffer as [`lookup`] read it: its start, end, and buffer
/// object (its address; 0 for none).
type Making = (u64, u64, usize);

/// The buffers whose copies are being made now, by one thread each
/// ([`MakerTurn`]); a few at most, one per making thread.
static MAKING: Mutex<Vec<Making>> = Mutex::new(Vec::new());
/// Woken when a turn ends.
static MADE_ONE: Condvar = Condvar::new();
/// How long a thread waits for another's copy before it makes its own, as
/// without the switch: a maker that waits on something the waiter holds
/// is not waited for longer than this.
const MAKER_WAIT: std::time::Duration = std::time::Duration::from_millis(200);
/// Since the last [`makers_line`]: asks that waited for another thread's
/// copy and asked again, and those that waited [`MAKER_WAIT`] in vain.
static MAKER_WAITS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

thread_local! {
    /// Whether this thread holds a turn: a copy made inside the making of
    /// another (none is now, but a wait there could never end) takes none.
    static HOLDS_TURN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A thread's turn to make a buffer's copy ([`one_maker`]): let go when
/// dropped, which wakes the threads waiting for it.
struct MakerTurn(Making);

/// What [`MakerTurn::take`] gives.
enum Turn {
    /// This thread makes the copy: under its turn, or with none where it
    /// holds one already or waited in vain.
    Mine(Option<MakerTurn>),
    /// Another thread's turn for the buffer ended: ask again.
    Waited,
}

impl MakerTurn {
    fn take(making: Making) -> Turn {
        if HOLDS_TURN.try_with(std::cell::Cell::get).unwrap_or(true) {
            return Turn::Mine(None);
        }
        let mut list = MAKING.lock();
        if !list.contains(&making) {
            list.push(making);
            drop(list);
            let _ = HOLDS_TURN.try_with(|h| h.set(true));
            return Turn::Mine(Some(MakerTurn(making)));
        }
        #[cfg(test)]
        WAITING.lock().push(making);
        let until = std::time::Instant::now() + MAKER_WAIT;
        let mut in_vain = false;
        while list.contains(&making) {
            if MADE_ONE.wait_until(&mut list, until).timed_out() && list.contains(&making) {
                in_vain = true;
                break;
            }
        }
        #[cfg(test)]
        {
            let mut waiting = WAITING.lock();
            if let Some(at) = waiting.iter().position(|m| *m == making) {
                waiting.swap_remove(at);
            }
        }
        if in_vain {
            MAKER_WAITS[1].fetch_add(1, Ordering::Relaxed);
            return Turn::Mine(None);
        }
        MAKER_WAITS[0].fetch_add(1, Ordering::Relaxed);
        Turn::Waited
    }
}

/// Tests only: the buffers a thread is waiting for in [`MakerTurn::take`],
/// put there under the [`MAKING`] lock just before the wait. A test that
/// sees its buffer here knows the waiter is inside the wait (the turn's
/// drop needs that lock), so it can end the turn without a sleep that a
/// loaded machine may outlast.
#[cfg(test)]
static WAITING: Mutex<Vec<Making>> = Mutex::new(Vec::new());

impl Drop for MakerTurn {
    fn drop(&mut self) {
        let mut list = MAKING.lock();
        if let Some(at) = list.iter().position(|m| *m == self.0) {
            list.swap_remove(at);
        }
        drop(list);
        let _ = HOLDS_TURN.try_with(|h| h.set(false));
        MADE_ONE.notify_all();
    }
}

/// batch B5: the release line of title buffers' copies made per frame: copies
/// made twice and let go ([`LOST`]); with `VICTORYX_ONE_MAKER`, asks that
/// waited for another thread's copy (and in vain); small mirrored copies
/// placed in shared heaps and committed on their own, with what those
/// heaps hold (`VICTORYX_MIRROR_SLABS`); copies committed because their
/// slabs' bound refused another heap (`crate::ownedslab`); and the bytes
/// [`card_for`] left in the PC's memory, by reason.
pub(crate) fn makers_line(frames: f64) {
    let per = |c: &AtomicU64| c.swap(0, Ordering::Relaxed) as f64 / frames;
    let lost = per(&LOST);
    let [waited, waited_out] = MAKER_WAITS.each_ref().map(per);
    let [placed, committed] = MIRRORED_SMALL.each_ref().map(per);
    let [owned_refused, mirrored_refused] = crate::ownedslab::refusals().map(|n| n as f64 / frames);
    let [most, budget, ram] = CARD_REFUSED.each_ref().map(|c| per(c) / (1 << 20) as f64);
    if [lost, waited, waited_out, placed, committed, owned_refused, mirrored_refused, most, budget, ram]
        .iter()
        .all(|&v| v == 0.0)
    {
        return;
    }
    let [heaps, ahead, taken, live, kept] = crate::ownedslab::wb_counts();
    tracing::debug!(
        "title buffers' copies per frame: {lost:.2} made twice and let go, {waited:.2} asks waited for another thread's \
         ({waited_out:.2} in vain); small mirrored copies {placed:.1} placed, {committed:.1} committed (their heaps since \
         the start {heaps}, {ahead} made ahead, {taken} of those used; {:.1} MB of copies alive in {:.1} MB of heaps); \
         committed past the slabs' bound {owned_refused:.2} owned, {mirrored_refused:.2} mirrored; left in the PC's \
         memory {most:.2} MB by the card copies' cap, {budget:.2} MB by the card budget, {ram:.2} MB below the RAM floor",
        live as f64 / (1 << 20) as f64,
        kept as f64 / (1 << 20) as f64,
    );
}

/// The fed heap's copy for the title buffer `[start, start + len)` of the
/// graphics heap, made and filled if it is not yet (`crate::heapfeed`
/// [`fill`](crate::heapfeed::fill)) as the copy of the heap's title buffer
/// `[from, to)`. `None` where the heap is not fed, or the card buffer is
/// made and does not hold the buffer: the buffer then has a copy of its own.
///
/// Made with no lock of the table held, under a lock of its own: it is made
/// once a run, and two threads would each make a card buffer of the heap's
/// size and the upload memory of its first fill.
fn fed_for(start: u64, len: u64, from: u64, to: u64) -> Option<Arc<Shadow>> {
    static MAKING: Mutex<()> = Mutex::new(());
    let making = MAKING.lock();
    if !crate::heapfeed::feeding(start, len) {
        return None;
    }
    if let Some(fed) = crate::heapfeed::holding(start, len) {
        return Some(fed);
    }
    if crate::heapfeed::made() {
        crate::heapfeed::beside(start, len);
        return None;
    }
    let (fed, mapped) = match Shadow::fed_copy(from, to - from) {
        Some((fed, mapped)) => (Some(Arc::new(fed)), mapped),
        None => (None, None),
    };
    if let Some(fed) = &fed
        && crate::heapfeed::fill(fed, mapped)
    {
        return Some(fed.clone());
    }
    let filled = crate::heapfeed::holding(start, len);
    if filled.is_none() {
        crate::heapfeed::refused(start, len, "its card buffer, or upload memory for its first fill, could not be made");
    }
    // What was made and not filled goes with the lock let go.
    drop(making);
    drop(fed);
    filled
}

/// A mirrored copy of the title buffer `[start, start + len)`: a buffer in
/// the PC's memory of its size on 64 KiB (views ending in the buffer's last
/// 256 bytes fit; shaders write some buffers, so not upload memory), and,
/// for a big one with `cards`, a buffer in the card's memory that shaders
/// see, the one in the PC's memory then the CPU's side ([`card_for`]).
fn mirrored(start: u64, len: u64) -> Option<Shadow> {
    let size = len.next_multiple_of(1 << 16);
    // A small one (it stays in the PC's memory: `card_for` makes none below
    // CARD_LEAST): placed with others in a heap of the same memory, with
    // `VICTORYX_MIRROR_SLABS` (`crate::ownedslab::place_wb_l0`); else, or
    // where that refuses, committed on its own as before.
    let mut slab = None;
    let placed = if size < CARD_LEAST && mirror_slabs() {
        crate::ownedslab::place_wb_l0(size).map(|(buffer, data, placed)| {
            slab = Some(placed);
            (buffer, data)
        })
    } else {
        None
    };
    if size < CARD_LEAST {
        MIRRORED_SMALL[usize::from(placed.is_none())].fetch_add(1, Ordering::Relaxed);
    }
    let (buffer, data) = match placed {
        Some(placed) => placed,
        None => host()?.shared_buffer(crate::hostmem::Pool::Copies, size)?,
    };
    crate::host::name(&buffer, || format!("title buffer {start:#x}+{len:#x}"));
    let (buffer, card) = match card_for(size) {
        Some(on_card) => {
            crate::host::name(&on_card, || format!("title buffer {start:#x}+{len:#x} on the card"));
            tracing::debug!(start = format_args!("{start:#x}"), len, "host copy: a buffer's is in the card's memory");
            let card = Card {
                staging: buffer,
                before: Mutex::default(),
                dirty: Mutex::default(),
                sent: Mutex::default(),
                size,
            };
            (on_card, Some(card))
        }
        None => (buffer, None),
    };
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    if len >= 16 << 20 {
        tracing::debug!(start = format_args!("{start:#x}"), len, "host copy: a large buffer's made");
    } else {
        tracing::trace!(start = format_args!("{start:#x}"), len, "host copy: a buffer's made");
    }
    let mut shadow = Shadow::new(buffer, data, gpu, start, len);
    // A small one in the PC's memory alone: counted alive until its drop.
    if card.is_none() && size < CARD_LEAST {
        SMALL[0].fetch_add(1, Ordering::Relaxed);
    }
    shadow.card = card;
    shadow.slab = slab;
    Some(shadow)
}

/// batch B5: whether small mirrored copies are placed in heaps shared by
/// many (`VICTORYX_MIRROR_SLABS=1`; off: each is committed on its own, as
/// before). A copy holds its whole heap while it lives, so the memory held
/// changes; measured at area changes before it is on. Ported from
/// `larp-more-better/larp-more-better` `2f3d9c9` (GPL-3.0-or-later).
fn mirror_slabs() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = vx_core::switch::on("VICTORYX_MIRROR_SLABS");
        if on {
            tracing::info!("host copies: small mirrored copies placed in shared write-back heaps (VICTORYX_MIRROR_SLABS)");
        }
        on
    })
}

/// batch B5: since the last [`makers_line`], small mirrored copies (under
/// [`CARD_LEAST`]) placed in a shared heap and committed on their own.
static MIRRORED_SMALL: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// An ask that no registered title buffer holds (`map`, the table as the
/// lookup read it, is let go first): no copy in the first 64 KiB, else the
/// window outside buffers ([`loose`]).
#[track_caller]
fn missed<M: std::ops::Deref<Target = Buffers>>(map: M, address: u64, end: u64, len: u64) -> Option<Arc<Shadow>> {
    // The miss count (`crate::bufobj`): an ask in the two heaps that
    // finds no registered object, and whether it begins inside a
    // registered buffer and ends beyond it.
    #[cfg(feature = "diagnostics")]
    let crossing = crate::bufobj::counts_miss(address as usize).then(|| {
        map.range(..=(address, usize::MAX)).rev().take(64).any(|(k, e)| k.0 <= address && e.end > address)
    });
    drop(map);
    // An ask in the first 64 KiB, which nothing maps (one run: a window
    // at 0 refreshed 2.2 times a frame, 15 ms, reaching a thread's
    // stack at 0x10000; a refresh of 0x0+0x20).
    if address < NULL_PAGE {
        #[cfg(feature = "diagnostics")]
        say_null_ask(address, len, std::panic::Location::caller());
        NULL_ASKS.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    #[cfg(feature = "diagnostics")]
    if let Some(crossing) = crossing {
        use crate::bufobj::Miss;
        let what = if crossing { Miss::Crossing } else { Miss::Unknown };
        crate::bufobj::missed(address as usize, (end - address) as usize, std::panic::Location::caller(), what);
    }
    loose(address, end, len <= 1)
}

/// Titles also use memory outside any buffer object as GPU memory (
/// the title's interface vertices, from its own allocator). Such memory
/// gets copies of the aligned windows it touches.
/// A window nothing names any more is let go ([`let_go_idle`]).
/// shortcut: a window is 4 MiB however little of it is read (the memory
/// line says how much was ever asked for, and how much was ever copied):
/// 803 windows held 3.3 GB in one run's gameplay, and all that was ever
/// asked for in them lay within 1.6 GB; of one run's 3,236 MB of windows,
/// 1,988 MB were ever copied, and 513 of its 782 windows (2,052 MB) were
/// asked for without a length, a root view that reads from its address to
/// the window's end. Cut on a 256 KiB grid, windows of draws that
/// bound different ranges of the same memory each copied their range: 350
/// MB copied per frame against 120 MB, 7,087 write-watch askings against
/// 2,600, and 5,263 windows (4.5 GB) let go in two minutes against 393 in
/// a whole run.
const WINDOW: u64 = 4 << 20;

/// The window (start, bytes) of title memory for an ask of `[address,
/// end)` on a grid of `grid` bytes.
fn window_of(address: u64, end: u64, grid: u64) -> (u64, u64) {
    let start = address & !(grid - 1);
    (start, end.next_multiple_of(grid) - start)
}

/// For the memory line: the bytes of title memory the windows alive lie
/// over (each byte once), beside the windows' own bytes in
/// [`memory`]: the difference is memory that is in more than one window,
/// which is copied once for each.
#[cfg(feature = "diagnostics")]
pub(crate) fn window_cover() -> u64 {
    let loose = LOOSE.read();
    cover(loose.keys().copied())
}

/// The bytes `windows` (start, bytes; in order of start) lie over, each
/// byte once.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
fn cover(windows: impl Iterator<Item = (u64, u64)>) -> u64 {
    let (mut covered, mut reached) = (0, 0);
    for (start, bytes) in windows {
        let end = start + bytes;
        if end > reached {
            covered += end - start.max(reached);
            reached = end;
        }
    }
    covered
}

/// Copies of title memory outside buffers, by (start, length). Asks that
/// find their window share the lock with `VICTORYX_LOOSE_UNLOCKED_MAKE=1`
/// ([`loose`]); everything that changes the table takes it alone.
static LOOSE: RwLock<BTreeMap<(u64, u64), Arc<Shadow>>> = RwLock::new(BTreeMap::new());
/// Held by the one thread making a window ([`loose`] with
/// `VICTORYX_LOOSE_UNLOCKED_MAKE=1`), from its second look in the table to
/// the window's insertion. Taken before [`LOOSE`], never under it.
static MAKING_LOOSE: Mutex<()> = Mutex::new(());

/// Whether a window of title memory is made with no lock on [`LOOSE`]
/// (`VICTORYX_LOOSE_UNLOCKED_MAKE=1`; default off, the table locked
/// throughout). Making one is a 4 MiB buffer creation (1 to 3 ms, more at
/// an area change), and every recording thread that asks for any window,
/// even one that is there, waits behind it while the lock is held; with
/// the switch, asks that find their window share the lock and only makers
/// wait for each other.
///
/// Ported from `skuza-oss/vodka` `0585b40` (GPL-3.0-or-later).
fn loose_unlocked_make() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = vx_core::switch::on_unless_off("VICTORYX_LOOSE_UNLOCKED_MAKE");
        if on {
            tracing::info!("host copies: windows of title memory made outside the table's lock (VICTORYX_LOOSE_UNLOCKED_MAKE=1)");
        }
        on
    })
}

/// The title memory an ask through a window reads, as (address, bytes):
/// its own range `[address, end)`, or, for an ask without a length (a root
/// view, which reads on to its copy's end), from its address to the
/// window's end.
fn window_reach(address: u64, end: u64, window_end: u64, unsized_ask: bool) -> (u64, u64) {
    let until = if unsized_ask { window_end } else { end };
    (address, until.max(address.saturating_add(1)) - address)
}

#[track_caller]
fn loose(address: u64, end: u64, unsized_ask: bool) -> Option<Arc<Shadow>> {
    let (start, len) = window_of(address, end, WINDOW);
    // A window that would begin in the first 64 KiB, for an ask above it
    // ([`NULL_PAGE`]): none either. One run refused every ask below
    // 0x10000 and still had the window at 0 (1.3 refreshes a frame, 5.6 MB,
    // 4.6 ms): an ask at 0x10000 or a little above, outside every buffer,
    // makes the 4 MiB window from 0 all the same. Such asks come from the
    // directory of title memory by address (`crate::memory`), which makes
    // a copy for a 64 KiB page a shader reached by a raw address (the
    // structure builder's stages reached page 0x10000) and asks for the page's start
    // without a length; on Wine 0x10000 holds a thread's stack ("a copy of
    // title memory spans a guard page ... copy=0x0+0x400000 region=0x11000").
    if start < NULL_PAGE {
        #[cfg(feature = "diagnostics")]
        say_null_ask(address, end - address, std::panic::Location::caller());
        NULL_ASKS.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    let ask = WindowAsk { address, end, unsized_ask, start, len, at: std::panic::Location::caller() };
    if !loose_unlocked_make() {
        // The table locked from the look to the insertion, the making with it.
        let mut map = LOOSE.write();
        if let Some(shadow) = map.get(&(start, len)) {
            return Some(ask.found(shadow));
        }
        let owned = crate::regions::owned(start as usize, len as usize);
        if !owned {
            ask.over_taken();
        }
        let shadow = ask.make(owned)?;
        return Some(ask.insert(&mut map, shadow));
    }
    if let Some(shadow) = LOOSE.read().get(&(start, len)) {
        return Some(ask.found(shadow));
    }
    // One maker at a time, and no lock on the table while it makes: asks
    // that find their window go on meanwhile. Another maker may have made
    // this window while this one waited.
    let _making = MAKING_LOOSE.lock();
    if let Some(shadow) = LOOSE.read().get(&(start, len)) {
        return Some(ask.found(shadow));
    }
    let owned = crate::regions::owned(start as usize, len as usize);
    let made = ask.make(owned)?;
    let mut map = LOOSE.write();
    // Only makers insert, one at a time: the window cannot be there. Were
    // it, the one in the table is handed out and this one dropped.
    if let Some(shadow) = map.get(&(start, len)) {
        tracing::warn!(start = format_args!("{start:#x}"), len, "host copy: a window made twice; the second dropped");
        return Some(ask.found(shadow));
    }
    // What is said of a window over a taken buffer is said under the
    // table's lock, as when the window is made under it.
    if !owned {
        ask.over_taken();
    }
    Some(ask.insert(&mut map, made))
}

/// One ask of [`loose`]: the ask's range and kind, and its window.
struct WindowAsk {
    address: u64,
    end: u64,
    unsized_ask: bool,
    start: u64,
    len: u64,
    at: &'static std::panic::Location<'static>,
}

impl WindowAsk {
    /// Notes the ask on `shadow`, under the table's lock, with the handing
    /// out: see `let_go_idle`.
    fn note(&self, shadow: &Shadow) {
        crate::host::note_used(&shadow.used);
        shadow.asked[0].fetch_min(self.address, Ordering::Relaxed);
        shadow.asked[1].fetch_max(self.end, Ordering::Relaxed);
        if self.unsized_ask {
            shadow.unsized_asks.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The window in the table, handed out. Every ask is checked here as
    /// when a window is made: a buffer taken since the window was made may
    /// lie in its reach (an ask without a length reads on to the window's
    /// end; a sized ask may start below the buffer and run into it).
    fn found(&self, shadow: &Arc<Shadow>) -> Arc<Shadow> {
        let (at, bytes) = window_reach(self.address, self.end, self.start + self.len, self.unsized_ask);
        if crate::regions::touches_taken(at as usize, bytes as usize) {
            crate::regions::ask_reaches_taken(
                self.address as usize,
                bytes as usize,
                self.start as usize,
                self.len as usize,
                self.at,
            );
        }
        self.note(shadow);
        shadow.clone()
    }

    /// Partly over a taken buffer (`crate::wcheap`): mirrored as any window,
    /// its bytes there title memory's (counted). That is wrong only for an
    /// ask that reads them: an ask inside a buffer gets the buffer's copy
    /// (`lookup`), and a view through the window reads its own range alone,
    /// so only an ask whose reach meets the taken buffer is said as an error.
    fn over_taken(&self) {
        let (start, len) = (self.start, self.len);
        if crate::regions::touches_taken(start as usize, len as usize) {
            crate::regions::window_over_taken(
                self.address as usize,
                (self.end - self.address) as usize,
                start as usize,
                len as usize,
                self.at,
            );
            let (at, bytes) = window_reach(self.address, self.end, start + len, self.unsized_ask);
            if crate::regions::touches_taken(at as usize, bytes as usize) {
                crate::regions::ask_reaches_taken(self.address as usize, bytes as usize, start as usize, len as usize, self.at);
            }
        }
    }

    /// The window's copy, made. Memory the GPU owns (`owned`): a window of
    /// its own in the card's memory, kept for the run. Outside buffers there
    /// it shows bytes no buffer's copy shares (said once: no such ask is
    /// expected, the title's pool holds buffer and texture objects only).
    /// Else mapped in the card's memory, with room (`WINDOW_MAPPED_MOST`),
    /// or in the PC's.
    fn make(&self, owned: bool) -> Option<Shadow> {
        let (start, len) = (self.start, self.len);
        if owned {
            crate::regions::refused(
                crate::regions::Refused::Window,
                self.address as usize,
                (self.end - self.address) as usize,
            );
            return Shadow::owned_copy(start, len, true, false);
        }
        crate::bufahead::creating();
        let mapped = window_mapped_for(len);
        let is_mapped = mapped.is_some();
        let (buffer, data) = match mapped {
            Some(made) => made,
            None => host()?.shared_buffer(crate::hostmem::Pool::Copies, len)?,
        };
        crate::host::name(&buffer, || format!("title memory {start:#x}+{len:#x}"));
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        tracing::trace!(
            start = format_args!("{start:#x}"),
            len,
            "host copy: of loose memory, made"
        );
        #[cfg(feature = "diagnostics")]
        if crate::bufobj::counts_miss(self.address as usize) {
            padded::window_made();
        }
        let mut shadow = Shadow::new(buffer, data, gpu, start, len);
        shadow.window = true;
        shadow.mapped = is_mapped;
        Some(shadow)
    }

    /// `shadow`, made for this ask, into the table (held alone).
    fn insert(&self, map: &mut BTreeMap<(u64, u64), Arc<Shadow>>, shadow: Shadow) -> Arc<Shadow> {
        let shadow = Arc::new(shadow);
        self.note(&shadow);
        map.insert((self.start, self.len), shadow.clone());
        crate::descriptor::stage::changed(self.start, self.start + self.len);
        shadow
    }
}

/// For device-removed reports: the copy of title memory whose host range
/// starts closest below host GPU address `va`, and where `va` is in it.
pub(crate) fn near(va: u64) -> String {
    let mut all: Vec<(u64, u64, u64)> = buffers()
        .values()
        .filter_map(|e| e.shadow.as_deref().map(|s| (s.gpu, s.start, s.len)))
        .collect();
    all.extend(
        LOOSE
            .read()
            .values()
            .map(|s| (s.gpu, s.start, s.len)),
    );
    let below = all.iter().filter(|c| c.0 <= va).max();
    let above = all.iter().filter(|c| c.0 > va).min();
    let mut text = match below {
        Some(&(gpu, start, len)) => format!(
            "; the nearest title memory copy below it: {start:#x}+{len:#x} at host {gpu:#x}, offset {:#x}",
            va - gpu
        ),
        None => "; no title memory copy below it".into(),
    };
    if let Some(&(gpu, start, len)) = above {
        text.push_str(&format!(
            "; the nearest above: {start:#x}+{len:#x} at host {gpu:#x} ({} copies in all)",
            all.len()
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_caps_refuse_before_charging_and_undo_budget_denials() {
        for cap in [CARD_MOST, WINDOW_MAPPED_MOST] {
            let live = AtomicU64::new(cap - 16);
            for bytes in [17, u64::MAX] {
                assert_eq!(
                    reserve_copy(&live, cap, bytes, |_| panic!("no budget charge beyond local cap")),
                    Err(CopyRefusal::LocalCap),
                );
                assert_eq!(live.load(Ordering::Relaxed), cap - 16);
            }
            assert_eq!(
                reserve_copy(&live, cap, 16, |bytes| {
                    assert_eq!(bytes, 16);
                    assert_eq!(live.load(Ordering::Relaxed), cap);
                    false
                }),
                Err(CopyRefusal::CardBudget),
            );
            assert_eq!(live.load(Ordering::Relaxed), cap - 16);
            assert_eq!(reserve_copy(&live, cap, 16, |_| true), Ok(()));
            assert_eq!(live.load(Ordering::Relaxed), cap);
        }
    }

    /// A make that fails is asked again, but not in the frame it failed in; one that succeeded
    /// is kept, and no later ask makes again.
    #[test]
    fn a_failed_make_is_retried_next_frame_and_a_made_value_is_kept() {
        let cell = std::sync::OnceLock::new();
        let failed = AtomicU64::new(0);
        let mut makes = 0;
        let mut ask = |frame: u64, value: Option<u32>| {
            kept_once(&cell, &failed, frame, || {
                makes += 1;
                value
            })
            .copied()
        };
        assert_eq!(ask(5, None), None);
        assert_eq!(ask(5, Some(7)), None);
        assert_eq!(ask(6, None), None);
        assert_eq!(ask(6, Some(7)), None);
        assert_eq!(ask(8, Some(7)), Some(7));
        assert_eq!(ask(8, Some(9)), Some(7));
        assert_eq!(ask(9, None), Some(7));
        assert_eq!(makes, 3);
        let cell = std::sync::OnceLock::new();
        let failed = AtomicU64::new(0);
        assert_eq!(kept_once(&cell, &failed, 0, || None::<u32>), None);
        assert_eq!(kept_once(&cell, &failed, 0, || Some(1)), None);
        assert_eq!(kept_once(&cell, &failed, 1, || Some(1)), Some(&1));
    }

    /// A shader clamps the heap index it computes to `SLOT_STRIDES_COUNT - 1`
    /// and reads that dword of each table through a root view, which has no
    /// size: the buffer of zeros standing for a table holds the dword of
    /// every index it can name, which the 64 KiB buffer of zeros does not.
    #[test]
    fn the_zeros_of_a_heap_table_hold_every_index_a_shader_can_name() {
        let last = u64::from(vx_shader::emit::SLOT_STRIDES_COUNT - 1);
        assert!((last + 1) * 4 <= HEAP_TABLE_BYTES);
        const { assert!(HEAP_TABLE_BYTES > NULL_PAGE) };
    }

    /// Any one 8-byte word changed changes a page's fingerprint; the same bytes give the same.
    #[test]
    fn a_page_fingerprint_sees_every_word() {
        let page: Vec<u8> = (0..SENT_PAGE).map(|i| (i * 7 % 251) as u8).collect();
        let print = fingerprint(&page);
        assert_eq!(print, fingerprint(&page.clone()));
        for word in (0..SENT_PAGE).step_by(8) {
            let mut changed = page.clone();
            changed[word] ^= 1;
            assert_ne!(fingerprint(&changed), print, "word at {word}");
        }
        // A short last page: its tail counts.
        let short = &page[..1000];
        let mut changed = short.to_vec();
        changed[999] ^= 0x80;
        assert_ne!(fingerprint(short), fingerprint(&changed));
    }

    const P: usize = 64 << 10;

    #[test]
    fn watch_plan_skips_pages_only_on_a_fresh_answer_past_a_watermark() {
        // (pages_only, may_mark)
        assert_eq!(
            watch_plan(0, true),
            (false, true),
            "no watermark: all, then mark"
        );
        assert_eq!(
            watch_plan(7, true),
            (true, true),
            "fresh with a watermark: pages"
        );
        assert_eq!(
            watch_plan(7, false),
            (false, false),
            "ask-ahead answer: all, no mark"
        );
        assert_eq!(watch_plan(0, false), (false, false));
    }

    #[test]
    fn direct_copies_are_only_those_whose_first_upload_is_direct() {
        assert!(direct_size_ok(0));
        assert!(direct_size_ok(64 << 10));
        assert!(direct_size_ok(DIRECT_FIRST_MOST));
        assert!(!direct_size_ok(DIRECT_FIRST_MOST + 1));
        assert!(!direct_size_ok(1 << 20));
    }

    #[test]
    fn watch_pages_to_copy_with_no_dirty_page_copies_nothing() {
        assert!(watch_pages_to_copy(&[], 10 * P, 4 * P, P).is_empty());
    }

    #[test]
    fn watch_pages_to_copy_one_page_inside_the_range() {
        // Range of 4 pages from page 10; page 11 written.
        assert_eq!(watch_pages_to_copy(&[11], 10 * P, 4 * P, P), vec![(P, P)]);
    }

    #[test]
    fn watch_pages_to_copy_merges_adjacent_pages() {
        assert_eq!(
            watch_pages_to_copy(&[10, 11, 13], 10 * P, 4 * P, P),
            vec![(0, 2 * P), (3 * P, P)]
        );
        // Duplicates and adjacency merge into one run.
        assert_eq!(
            watch_pages_to_copy(&[10, 10, 11, 12], 10 * P, 4 * P, P),
            vec![(0, 3 * P)]
        );
        // Out of order: sorted first.
        assert_eq!(
            watch_pages_to_copy(&[13, 10, 11], 10 * P, 4 * P, P),
            vec![(0, 2 * P), (3 * P, P)]
        );
    }

    #[test]
    fn watch_pages_to_copy_clips_at_both_ends() {
        // The range starts 100 bytes into page 10 and ends 200 bytes into
        // page 13: the first and last page are cut to it.
        let (base, len) = (10 * P + 100, 3 * P + 100);
        assert_eq!(watch_pages_to_copy(&[10], base, len, P), vec![(0, P - 100)]);
        assert_eq!(
            watch_pages_to_copy(&[13], base, len, P),
            vec![(3 * P - 100, 200)]
        );
        assert_eq!(
            watch_pages_to_copy(&[10, 11, 12, 13], base, len, P),
            vec![(0, len)]
        );
        // Pages outside the range give nothing.
        assert!(watch_pages_to_copy(&[9, 14, 20], base, len, P).is_empty());
    }

    #[test]
    fn snapshot_pool_caps_at_kept_and_rejects_oversized_single_buffers() {
        let _drain = std::mem::take(&mut *POOL.lock());
        // Single buffer > 64 MiB must be refused, not kept.
        give_back(Vec::with_capacity(SNAPSHOT_POOL_KEPT + 4096));
        assert!(POOL.lock().is_empty());

        // Returning 3 * 30 MiB = 90 MiB keeps total <= 64 MiB (at most 2 buffers = 60 MiB).
        for _ in 0..3 {
            give_back(Vec::with_capacity(30 << 20));
        }
        {
            let pool = POOL.lock();
            let total: usize = pool.iter().map(Vec::capacity).sum();
            assert!(total <= SNAPSHOT_POOL_KEPT, "total {total} exceeded {SNAPSHOT_POOL_KEPT}");
            assert_eq!(pool.len(), 2);
        }

        // Reuse pops a matching buffer.
        let reused = pooled(20 << 20);
        assert!(reused.capacity() >= (20 << 20));
        assert_eq!(POOL.lock().len(), 1);
        drop(reused);
        let _drain = std::mem::take(&mut *POOL.lock());
    }

    /// The memory line's count of windows: each copy once, and apart those
    /// the sweep cannot let go, by what keeps them.
    #[test]
    fn windows_are_counted_once_and_by_what_keeps_them() {
        const MIB: u64 = 1 << 20;
        // Copy, bytes, holders of the `Arc`, references on the host buffer.
        let windows = [
            // Held by the table alone, shown by no slot: the sweep's to take.
            (0x1000, 4 * MIB, 1, 1),
            // A list, a pass or a numbering holds it too.
            (0x2000, 4 * MIB, 2, 1),
            // A view slot shows its buffer.
            (0x3000, 8 * MIB, 1, 2),
            // Both.
            (0x4000, 4 * MIB, 3, 5),
            // The first again, under another key.
            (0x1000, 4 * MIB, 1, 1),
        ];
        assert_eq!(windows_held(windows.into_iter()), [4, 20 * MIB, 2, 8 * MIB, 2, 12 * MIB]);
        assert_eq!(windows_held(std::iter::empty()), [0; 6]);
    }

    /// A window's place and size follow from the ask alone, so the same
    /// memory asked for again finds the same window and the table gains no
    /// entry: it grows only with the memory the title's asks reach.
    #[test]
    fn asks_in_one_window_share_its_key() {
        let first = window_of(0x4000_1000, 0x4000_1001, WINDOW);
        assert_eq!(first, (0x4000_0000, WINDOW));
        assert_eq!(window_of(0x403f_ff00, 0x4040_0000, WINDOW), first);
        // An ask that crosses the window's end takes the next one too,
        // under a key of its own.
        assert_eq!(window_of(0x403f_ff00, 0x4040_0001, WINDOW), (0x4000_0000, 2 * WINDOW));
    }

    #[test]
    fn changed_runs_matches_scalar_across_edge_cases_and_fuzz() {
        let verify = |a: &[u8], b: &[u8]| {
            let want = changed_runs_scalar(a, b);
            assert_eq!(changed_runs(a, b), want);
            #[cfg(target_arch = "x86_64")]
            {
                if std::arch::is_x86_feature_detected!("avx2") {
                    assert_eq!(unsafe { changed_runs_avx2(a, b) }, want);
                }
                if has_avx512bw() {
                    assert_eq!(unsafe { changed_runs_avx512(a, b) }, want);
                }
            }
            want
        };

        // Empty, short, and exact-boundary lengths (32/64/128/256-byte edges).
        for len in [0usize, 1, 7, 8, 15, 31, 32, 33, 63, 64, 65, 95, 96, 127, 128, 129, 191, 192, 193, 255, 256, 257] {
            let a = vec![0x5Au8; len];
            let b = vec![0x5Au8; len];
            verify(&a, &b);

            let c = vec![0xA5u8; len];
            verify(&a, &c);
        }

        // Single-byte diff at every offset 0..160 and unaligned sub-slice offsets 0..64.
        let base = vec![0x11u8; 224];
        for start in 0..64 {
            let a = &base[start..start + 160];
            for pos in 0..160 {
                let mut b = a.to_vec();
                b[pos] ^= 0xFF;
                assert_eq!(verify(a, &b), vec![(pos, 1)]);
            }
        }

        // Unequal slice lengths: must stop at min(now.len(), was.len()).
        let short = vec![1u8; 40];
        let long = vec![2u8; 196];
        verify(&short, &long);
        verify(&long, &short);

        // Deterministic fuzz across 4 KiB buffers with sparse, dense, and alternating runs.
        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for case in 0..64 {
            let len = 4096 - (case % 65);
            let mut a = vec![0u8; len];
            for byte in &mut a {
                *byte = (next() & 0xFF) as u8;
            }
            let mut b = a.clone();
            match case % 4 {
                0 => {
                    // Sparse 1..96 byte runs.
                    for _ in 0..12 {
                        let off = (next() as usize) % len;
                        let run = (1 + (next() as usize) % 96).min(len - off);
                        for j in off..off + run {
                            b[j] ^= 1;
                        }
                    }
                }
                1 => {
                    // Alternating equal/diff every few bytes (float-like pattern).
                    for j in (0..len).step_by(4) {
                        b[j] ^= 0x0F;
                        if j + 1 < len {
                            b[j + 1] ^= 0xF0;
                        }
                    }
                }
                2 => {
                    // Long contiguous diff crossing multiple 64/128-byte boundaries.
                    let off = 17 + (case % 63);
                    let end = (len - 19).max(off);
                    for j in off..end {
                        b[j] = b[j].wrapping_add(1);
                    }
                }
                _ => {
                    // Identical buffer (hot unchanged-page fast path).
                }
            }
            verify(&a, &b);
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    #[ignore = "benchmark"]
    fn changed_runs_avx2_vs_avx512_bench() {
        use std::hint::black_box;
        use std::time::Instant;
        assert!(has_avx512bw(), "host CPU lacks AVX-512BW");

        fn bench(iters: usize, mut f: impl FnMut()) -> f64 {
            let mut samples = [0f64; 15];
            f();
            for s in &mut samples {
                let t = Instant::now();
                for _ in 0..iters {
                    f();
                }
                *s = t.elapsed().as_secs_f64() * 1e6 / iters as f64;
            }
            samples.sort_by(f64::total_cmp);
            samples[7]
        }

        eprintln!(
            "{:<26} {:>10} {:>10} {:>10} {:>10} {:>8}",
            "case", "avx2 us", "avx512 us", "avx2 GB/s", "512 GB/s", "speedup"
        );
        for &(label, size, mode, iters) in &[
            ("4 KiB unchanged", 4 << 10, 0u8, 4096usize),
            ("64 KiB unchanged", 64 << 10, 0, 512),
            ("1 MiB unchanged", 1 << 20, 0, 64),
            ("4 MiB unchanged", 4 << 20, 0, 16),
            ("64 KiB sparse (8 runs)", 64 << 10, 1, 256),
            ("1 MiB sparse (32 runs)", 1 << 20, 1, 32),
            ("64 KiB all-changed", 64 << 10, 2, 256),
            ("1 MiB all-changed", 1 << 20, 2, 32),
        ] {
            let a = vec![0x3Cu8; size];
            let mut b = a.clone();
            if mode == 1 {
                let stride = (size / 32).max(256);
                let mut p = 13;
                while p + 48 < size {
                    for x in &mut b[p..p + 48] {
                        *x ^= 0xFF;
                    }
                    p += stride;
                }
            } else if mode == 2 {
                b.fill(0xC3);
            }
            assert_eq!(
                unsafe { changed_runs_avx2(&a, &b) },
                unsafe { changed_runs_avx512(&a, &b) }
            );
            let t2 = bench(iters, || {
                black_box(unsafe { changed_runs_avx2(black_box(&a), black_box(&b)) });
            });
            let t5 = bench(iters, || {
                black_box(unsafe { changed_runs_avx512(black_box(&a), black_box(&b)) });
            });
            let gb = size as f64 / (1024.0 * 1024.0 * 1024.0);
            eprintln!(
                "{:<26} {:>10.3} {:>10.3} {:>10.2} {:>10.2} {:>7.2}x",
                label,
                t2,
                t5,
                gb / (t2 * 1e-6),
                gb / (t5 * 1e-6),
                t2 / t5
            );
        }
    }

    /// Every diff-copy variant this CPU can run, by name.
    fn diff_copy_variants() -> Vec<(&'static str, unsafe fn(*mut u8, &[u8]) -> usize)> {
        let mut v: Vec<(&'static str, unsafe fn(*mut u8, &[u8]) -> usize)> =
            vec![("scalar", diff_copy_scalar), ("wb", diff_copy_wb)];
        #[cfg(target_arch = "x86_64")]
        {
            if std::arch::is_x86_feature_detected!("avx2") {
                v.push(("avx2", diff_copy_avx2));
            }
            if has_avx512bw() {
                v.push(("avx512", diff_copy_avx512));
            }
        }
        v
    }

    #[test]
    fn diff_copy_matches_scalar_over_offsets_and_lengths_with_guards() {
        const GUARD: u8 = 0xEE;
        const PAD: usize = 64;
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for (name, f) in diff_copy_variants() {
            for off in 0..64usize {
                for len in 0..300usize {
                    // Guards before and after the destination region.
                    let mut buf = vec![GUARD; PAD + off + len + PAD];
                    let base: Vec<u8> = (0..len).map(|_| rnd() as u8).collect();
                    buf[PAD + off..PAD + off + len].copy_from_slice(&base);
                    let mut src = base.clone();
                    // Random diffs: a mix of sparse bytes and short runs.
                    let flips = if len == 0 {
                        0
                    } else {
                        (rnd() as usize % len.min(40)) + 1
                    };
                    for _ in 0..flips {
                        let p = rnd() as usize % len.max(1);
                        let run = 1 + rnd() as usize % 9;
                        for b in src.iter_mut().skip(p).take(run) {
                            *b = b.wrapping_add(1 + (rnd() as u8 | 1) % 255);
                        }
                    }
                    let expected = src.iter().zip(&base).filter(|(a, b)| a != b).count();
                    // SAFETY: the region lies inside `buf` and does not overlap `src`.
                    let written = unsafe { f(buf.as_mut_ptr().add(PAD + off), &src) };
                    assert!(
                        written <= len,
                        "{name} off={off} len={len}: wrote {written} > len"
                    );
                    assert_eq!(written, expected, "{name} off={off} len={len}: count");
                    assert_eq!(
                        &buf[PAD + off..PAD + off + len],
                        &src[..],
                        "{name} off={off} len={len}: dst != src"
                    );
                    assert!(
                        buf[..PAD + off].iter().all(|&b| b == GUARD),
                        "{name} off={off} len={len}: guard before clobbered"
                    );
                    assert!(
                        buf[PAD + off + len..].iter().all(|&b| b == GUARD),
                        "{name} off={off} len={len}: guard after clobbered"
                    );
                    // A second pass has nothing to write.
                    let again = unsafe { f(buf.as_mut_ptr().add(PAD + off), &src) };
                    assert_eq!(again, 0, "{name} off={off} len={len}: second pass wrote");
                }
            }
        }
    }

    #[test]
    fn diff_copy_single_changed_byte_in_every_slot() {
        for (name, f) in diff_copy_variants() {
            for pos in 0..320usize {
                let base = vec![0x3Cu8; 320];
                let mut src = base.clone();
                src[pos] = 0xC3;
                let mut dst = base.clone();
                let w = unsafe { f(dst.as_mut_ptr(), &src) };
                assert_eq!((w, &dst), (1, &src), "{name} pos={pos}");
            }
        }
    }

    /// A small reproducible stream of numbers.
    fn numbers(mut seed: u64) -> impl FnMut() -> usize {
        move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 8) as usize
        }
    }

    /// Bytes from the start of a line of their own on, as a copy's mapping is.
    #[repr(C, align(64))]
    struct Lines<const N: usize>([u8; N]);

    /// Over places in a line, lengths and changes: the mirror ends as the
    /// source, exactly the lines with a changed byte are written, and the
    /// destination's other bytes stay as they were. They hold here what
    /// neither the mirror nor the source does, so a read of the destination
    /// would show in what is written.
    #[test]
    fn a_mirrored_diff_writes_the_changed_lines_alone_and_never_reads_the_copy() {
        const OTHER: u8 = 0xEE;
        let mut rnd = numbers(0x9E37_79B9_7F4A_7C15);
        for off in [0, 1, 7, 8, 40, 63, 64] {
            for len in 0..400usize {
                let old: Vec<u8> = (0..len).map(|_| (rnd() % 0x70) as u8).collect();
                let mut src = old.clone();
                for _ in 0..if len == 0 { 0 } else { rnd() % 4 } {
                    let at = rnd() % len;
                    for b in src.iter_mut().skip(at).take(1 + rnd() % 40) {
                        *b = (*b + 1 + (rnd() % 0x60) as u8) % 0x70;
                    }
                }
                let mut want = Lines([OTHER; 640]);
                let mut count = 0;
                for line in (0..640).step_by(WC_LINE) {
                    // What of the line lies in the range.
                    let (from, to) = (line.max(off), (line + WC_LINE).min(off + len));
                    if from < to && src[from - off..to - off] != old[from - off..to - off] {
                        count += to - from;
                        want.0[from..to].copy_from_slice(&src[from - off..to - off]);
                    }
                }
                let mut dst = Lines([OTHER; 640]);
                let mut mirror = old;
                // SAFETY: `len` bytes inside `dst`, which is neither other slice.
                let mut go = |mirror: &mut [u8]| unsafe {
                    diff_copy_wc_mirrored(dst.0.as_mut_ptr().add(off), mirror, &src)
                };
                assert_eq!(go(&mut mirror), count, "off={off} len={len}");
                assert_eq!(
                    go(&mut mirror),
                    0,
                    "off={off} len={len}: nothing changed since"
                );
                assert_eq!(mirror, src, "off={off} len={len}: mirror");
                assert_eq!(dst.0, want.0, "off={off} len={len}: copy");
            }
        }
    }

    #[test]
    fn differing_lines_stops_at_the_first_equal_line() {
        for len in [0, 63, 64, 65, 200, 1027usize] {
            let a = vec![1u8; len];
            // One byte of a line is enough for it to differ.
            let differs: Vec<u8> = (0..len).map(|i| if i % 64 == 33 { 2 } else { 1 }).collect();
            assert_eq!(differing_lines(&a, &differs), len / 64, "len={len}");
            assert_eq!(differing_lines_scalar(&a, &differs), len / 64, "len={len}");
            for equal in 0..len / 64 {
                let mut b = differs.clone();
                b[equal * 64 + 33] = 1;
                assert_eq!(differing_lines(&a, &b), equal, "len={len}");
                assert_eq!(differing_lines_scalar(&a, &b), equal, "len={len}");
            }
        }
        // Verify every byte lane 0..64 and unaligned slice offsets match scalar reference.
        let base = vec![0x5Au8; 320];
        for skew in 0..17usize {
            let a = &base[skew..skew + 259];
            assert_eq!(first_difference(a, a), None);
            for pos in 0..a.len() {
                let mut b = a.to_vec();
                b[pos] ^= 0x01;
                assert_eq!(first_difference(a, &b), Some(pos), "skew={skew} pos={pos}");
                assert_eq!(
                    first_difference(a, &b),
                    first_difference_scalar(a, &b),
                    "skew={skew} pos={pos}"
                );
                assert_eq!(
                    differing_lines(a, &b),
                    differing_lines_scalar(a, &b),
                    "skew={skew} pos={pos}"
                );
            }
        }
    }

    /// Each byte on its own, and runs that end at the last one.
    #[test]
    fn a_mirrored_diff_finds_every_byte_and_ends_runs_at_the_end() {
        const LEN: usize = 131; // The last line is of 3 bytes.
        for at in 0..LEN {
            for to_end in [false, true] {
                let mut src = vec![0x3C_u8; LEN];
                let end = if to_end { LEN } else { at + 1 };
                src[at..end].fill(0xC3);
                let (mut mirror, mut dst) = (vec![0x3C_u8; LEN], Lines([0x3C_u8; LEN]));
                // SAFETY: `dst` holds `LEN` bytes and is neither other slice.
                let written =
                    unsafe { diff_copy_wc_mirrored(dst.0.as_mut_ptr(), &mut mirror, &src) };
                let want = end.next_multiple_of(WC_LINE).min(LEN) - at / WC_LINE * WC_LINE;
                assert_eq!(written, want, "at={at} to_end={to_end}");
                assert_eq!(mirror, src, "at={at} to_end={to_end}");
                assert_eq!(dst.0[..], src[..], "at={at} to_end={to_end}");
            }
        }
    }

    /// A ring in one object, its slices written in turn while the card reads
    /// the others: a slice's close writes no line of another, and where two
    /// share a line the other's bytes in it are written as they are.
    #[test]
    fn a_mirrored_diff_leaves_the_other_slices_of_a_ring_alone() {
        const SLICES: usize = 3;
        const MOST: usize = 4096;
        for slice_len in [MOST, 1000] {
            let mut title = vec![0u8; slice_len * SLICES];
            let mut mirror = title.clone();
            let mut card = Lines([0u8; MOST * SLICES]);
            for turn in 1..=7u8 {
                let from = usize::from(turn) % SLICES * slice_len;
                let slice = from..from + slice_len;
                title[slice.clone()].fill(turn);
                let before = card.0;
                // SAFETY: `card` holds the ring's bytes and is neither other slice.
                let go = |to: &mut Lines<{ MOST * SLICES }>, mirror: &mut [u8]| unsafe {
                    diff_copy_wc_mirrored(to.0.as_mut_ptr(), mirror, &title)
                };
                // Where it writes: over bytes that are nowhere else.
                let mut shown = Lines([0xEE; MOST * SLICES]);
                let written = go(&mut shown, &mut mirror.clone());
                let lines = slice.start / WC_LINE * WC_LINE
                    ..slice.end.next_multiple_of(WC_LINE).min(title.len());
                assert_eq!(written, lines.len(), "slices of {slice_len}, turn {turn}");
                for (i, &b) in shown.0.iter().enumerate() {
                    let want = if slice.contains(&i) {
                        turn
                    } else if lines.contains(&i) {
                        before[i]
                    } else {
                        0xEE
                    };
                    assert_eq!(b, want, "slices of {slice_len}, turn {turn}, byte {i}");
                }
                go(&mut card, &mut mirror);
                assert_eq!(
                    card.0[..title.len()],
                    title[..],
                    "slices of {slice_len}, turn {turn}"
                );
            }
        }
    }

    /// Why a taken buffer's copy has no [`Mirror`]: shaders rewrite it in
    /// place, and where the CPU writes the same bytes again a diff against
    /// what the CPU last wrote finds nothing to restore. The whole buffer
    /// written ([`direct_taken_upload`]) does.
    #[test]
    fn a_mirror_cannot_restore_what_shaders_rewrote() {
        let title = [7u8; 64];
        let (mut mirror, mut card) = (title, title);
        card[16..32].fill(9);
        // SAFETY: `card` holds 64 bytes and is neither other slice.
        assert_eq!(
            unsafe { diff_copy_wc_mirrored(card.as_mut_ptr(), &mut mirror, &title) },
            0
        );
        assert_ne!(card, title);
        card.copy_from_slice(&title);
        assert_eq!(card, title);
    }

    #[test]
    fn direct_kinds_by_host_and_buffer() {
        use Direct::{GpuUpload, WbL0};
        let (object, written, unwritten) = (
            DirectOf::Object,
            DirectOf::Taken { written: true },
            DirectOf::Taken { written: false },
        );
        // UMA: as before the resizable BAR, whatever the CPU wrote.
        assert_eq!(direct_kinds_on(object, true, false), [WbL0]);
        assert_eq!(direct_kinds_on(written, true, false), [WbL0, GpuUpload]);
        assert_eq!(direct_kinds_on(unwritten, true, false), [WbL0, GpuUpload]);
        // A discrete card with one: never write-back, and no buffer the
        // shaders have to themselves.
        assert_eq!(direct_kinds_on(object, false, true), [GpuUpload]);
        assert_eq!(direct_kinds_on(written, false, true), [GpuUpload]);
        assert_eq!(direct_kinds_on(unwritten, false, true), []);
        for of in [object, written, unwritten] {
            assert_eq!(direct_kinds_on(of, false, false), []);
            assert_eq!(direct_kinds(of, DIRECT_FIRST_MOST + 1), []);
        }
    }

    #[test]
    fn a_rebar_lease_is_bounded_and_given_back() {
        const K64: u64 = 64 << 10;
        static LIVE: AtomicU64 = AtomicU64::new(0);
        let live = || LIVE.load(Ordering::Relaxed);
        let take = |bytes| RebarLease::take(&LIVE, 4 * K64, bytes, || true);
        let first = take(3 * K64).expect("room");
        // Past the bound: refused with nothing counted, and what fits still is.
        assert_eq!(take(2 * K64).err(), Some(CopyRefusal::LocalCap));
        assert_eq!(take(u64::MAX).err(), Some(CopyRefusal::LocalCap));
        assert_eq!(live(), 3 * K64);
        let second = take(K64).expect("room for one");
        assert_eq!(live(), 4 * K64);
        drop(first);
        assert_eq!(live(), K64);
        // The card's memory short: refused, and the bytes given back.
        let short = RebarLease::take(&LIVE, 4 * K64, K64, || false);
        assert_eq!(short.err(), Some(CopyRefusal::CardBudget));
        assert_eq!(live(), K64);
        drop(second);
        assert_eq!(live(), 0);
        // Many threads never hold more than the bound together.
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    for _ in 0..500 {
                        let held = take(K64);
                        assert!(live() <= 4 * K64);
                        drop(held);
                    }
                });
            }
        });
        assert_eq!(live(), 0);
    }

    /// Fraction-of-lines bench input: `a` and `b` differ on `pct` percent of
    /// 64-byte lines (spread evenly), byte-wise on the whole line.
    #[cfg(target_arch = "x86_64")]
    fn diff_copy_inputs(size: usize, pct: usize) -> (Vec<u8>, Vec<u8>) {
        let a: Vec<u8> = (0..size)
            .map(|i| (i.wrapping_mul(131) >> 3) as u8)
            .collect();
        let mut b = a.clone();
        let lines = size / 64;
        let want = lines * pct / 100;
        for k in 0..want {
            let line = k * lines / want.max(1);
            for x in &mut b[line * 64..line * 64 + 64] {
                *x = !*x;
            }
        }
        (a, b)
    }

    /// Plain full-width temporal-store copy (no streaming stores, no compare).
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn copy_storeu_avx2(dst: *mut u8, src: &[u8]) -> usize {
        use std::arch::x86_64::{__m256i, _mm256_loadu_si256, _mm256_storeu_si256};
        let n = src.len();
        let mut i = 0;
        while i + 32 <= n {
            unsafe {
                let v = _mm256_loadu_si256(src.as_ptr().add(i).cast::<__m256i>());
                _mm256_storeu_si256(dst.add(i).cast::<__m256i>(), v);
            }
            i += 32;
        }
        unsafe { std::ptr::copy_nonoverlapping(src.as_ptr().add(i), dst.add(i), n - i) };
        n
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx512f,avx512bw")]
    unsafe fn copy_storeu_avx512(dst: *mut u8, src: &[u8]) -> usize {
        use std::arch::x86_64::{_mm512_loadu_si512, _mm512_storeu_si512};
        let n = src.len();
        let mut i = 0;
        while i + 64 <= n {
            unsafe {
                let v = _mm512_loadu_si512(src.as_ptr().add(i).cast());
                _mm512_storeu_si512(dst.add(i).cast(), v);
            }
            i += 64;
        }
        unsafe { std::ptr::copy_nonoverlapping(src.as_ptr().add(i), dst.add(i), n - i) };
        n
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    #[ignore = "benchmark"]
    fn diff_copy_vs_copy_bench() {
        use std::hint::black_box;
        use std::time::Instant;
        // Diff-copy reads all of `dst`, so by design it is used only on WRITE_BACK
        // (CPU-cached) memory; WC/GPU_UPLOAD paths blind-overwrite instead. This
        // bench therefore measures ordinary memory only, never write-combined.
        // `copy` is the CRT memcpy (may switch to non-temporal stores for large
        // sizes); `copy_storeu` is a plain temporal-store SIMD loop as a fair baseline.
        // Each timed unit alternates `a` and `b` into one destination so every
        // call sees `pct` percent changed lines; one call's time is half a pair.
        let avx2 = std::arch::is_x86_feature_detected!("avx2");
        let avx512 = has_avx512bw();
        eprintln!("bench cpu: avx2={avx2} avx512bw={avx512}");
        for &size in &[64usize << 10, 1 << 20, 8 << 20] {
            let size_label = match size {
                s if s == 64 << 10 => "64KiB",
                s if s == 1 << 20 => "1MiB",
                _ => "8MiB",
            };
            for &pct in &[0usize, 5, 50, 100] {
                let (a, b) = diff_copy_inputs(size, pct);
                let pairs = ((32usize << 20) / size).max(1);
                let mut variants: Vec<(&str, unsafe fn(*mut u8, &[u8]) -> usize)> = Vec::new();
                variants.push(("copy", |d, s| {
                    unsafe { std::ptr::copy_nonoverlapping(s.as_ptr(), d, s.len()) };
                    s.len()
                }));
                if avx512 {
                    variants.push(("copy_storeu", copy_storeu_avx512));
                } else if avx2 {
                    variants.push(("copy_storeu", copy_storeu_avx2));
                }
                if avx2 {
                    variants.push(("avx2", diff_copy_avx2));
                }
                if avx512 {
                    variants.push(("avx512", diff_copy_avx512));
                }
                for (name, f) in variants {
                    let mut dst = a.clone();
                    let mut best = f64::MAX;
                    // Run 0 is a warm-up; best of the 20 that follow.
                    for run in 0..21 {
                        let t = Instant::now();
                        for _ in 0..pairs {
                            // SAFETY: `dst` is `size` bytes and disjoint from `a`/`b`.
                            black_box(unsafe { f(black_box(dst.as_mut_ptr()), black_box(&b)) });
                            black_box(unsafe { f(black_box(dst.as_mut_ptr()), black_box(&a)) });
                        }
                        let per_call = t.elapsed().as_secs_f64() / (2 * pairs) as f64;
                        if run > 0 {
                            best = best.min(per_call);
                        }
                    }
                    assert_eq!(dst, a);
                    let gbps = size as f64 / 1e9 / best;
                    println!("BENCH diff_copy/{name}/{size_label}/{pct} {gbps:.2} GB/s");
                }
            }
        }
    }
}

/// Direct copies over a resizable BAR on the real card: run alone, with
/// `--ignored --test-threads=1`.
#[cfg(test)]
mod rebar_hardware_tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D12::*;

    /// A queue of its own on the host's device, waited for after each list.
    struct Card {
        host: &'static crate::host::Host,
        queue: ID3D12CommandQueue,
    }

    impl Card {
        /// `None` (said) where this host has no direct copies of the kind.
        fn new() -> Option<Card> {
            let host = host().expect("host device");
            if !crate::host::rebar_direct_uploads() {
                eprintln!("skipping: no direct copies over a resizable BAR on this host");
                return None;
            }
            // SAFETY: plain creation on a live device.
            let queue = unsafe {
                host.device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default())
            }
            .unwrap();
            Some(Card { host, queue })
        }

        fn run(&self, record: impl FnOnce(&ID3D12GraphicsCommandList)) {
            // SAFETY: plain creation and submission on live objects, which
            // all outlive the wait.
            unsafe {
                let device = &self.host.device;
                let allocator: ID3D12CommandAllocator = device
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                    .unwrap();
                let list: ID3D12GraphicsCommandList = device
                    .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
                    .unwrap();
                record(&list);
                list.Close().unwrap();
                self.queue
                    .ExecuteCommandLists(&[Some(windows::core::Interface::cast(&list).unwrap())]);
                let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
                self.queue.Signal(&fence, 1).unwrap();
                // (No event: the call returns once the fence is reached.)
                fence.SetEventOnCompletion(1, Default::default()).unwrap();
                device.GetDeviceRemovedReason().unwrap();
            }
        }

        /// The bytes the card reads in `shadow`'s copy.
        fn reads(&self, shadow: &Shadow) -> Vec<u8> {
            let len = shadow.len as usize;
            let back = self
                .host
                .read_back_buffer(crate::hostmem::Pool::ReadBack, shadow.len)
                .unwrap();
            // SAFETY: live buffers of `len` bytes at least; mapped after the copy is done.
            self.run(|list| unsafe {
                list.CopyBufferRegion(&back, 0, &shadow.buffer, 0, shadow.len)
            });
            let mut at = std::ptr::null_mut();
            unsafe {
                back.Map(0, None, Some(&mut at)).unwrap();
                std::slice::from_raw_parts(at.cast::<u8>(), len).to_vec()
            }
        }

        /// The card writes `bytes` at `at` in `shadow`'s copy.
        fn writes(&self, shadow: &Shadow, at: usize, bytes: &[u8]) {
            let (from, data) = self
                .host
                .upload_buffer(crate::hostmem::Pool::Upload, bytes.len() as u64)
                .unwrap();
            // SAFETY: the upload buffer's mapping; the range lies in the copy.
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
                self.run(|list| {
                    list.CopyBufferRegion(&shadow.buffer, at as u64, &from, 0, bytes.len() as u64)
                });
            }
        }
    }

    /// `len` bytes of committed, write-watched memory standing for a title
    /// heap reserved with these arguments, kept for the process's life (a
    /// heap committed at its reservation is taken to be).
    fn heap(len: usize, kind: u32, flags: u64, protect: u32) -> usize {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc,
        };
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        // SAFETY: a plain allocation.
        let base = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                len,
                MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
                PAGE_READWRITE,
            )
        } as usize;
        assert_ne!(base, 0);
        crate::regions::reserved(base, len, kind, flags, protect, false);
        assert!(crate::regions::in_committed_heap(base, len));
        base
    }

    /// The title's bytes at `at`, through its address.
    fn title<'a>(at: usize, len: usize) -> &'a mut [u8] {
        // SAFETY: inside a [`heap`], used by one thread.
        unsafe { std::slice::from_raw_parts_mut(at as *mut u8, len) }
    }

    fn object(start: usize, len: usize) -> Arc<crate::bufobj::Object> {
        crate::bufobj::Object::new(
            start,
            len,
            0x8,
            0,
            crate::bufobj::Heap::Coherent,
            false,
            false,
        )
    }

    #[test]
    #[ignore = "real GPU: buffer objects written over a resizable BAR"]
    fn hardware_rebar_buffer_objects_hold_title_memory_after_every_close() {
        let Some(card) = Card::new() else { return };
        let base = heap(8 << 20, 0x3000, 0x183, 0x2_2004);
        let mut seed = 0x1234_5678_9ABC_DEF1u64;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 8) as usize
        };
        // By start in its 64 KiB and length; the last two ask the write watch.
        let shapes = [
            (0, 100),
            (0x104, 4096 + 5),
            (0, 64 << 10),
            (16, 200_000),
            (0, 300 << 10),
            (0, 512 << 10),
        ];
        for (i, (from, len)) in shapes.into_iter().enumerate() {
            let start = base + (i << 20) + from;
            title(start, len).iter_mut().for_each(|b| *b = rnd() as u8);
            let object = object(start, len);
            register_object(object.clone());
            let copy = find(start as u64, len as u64).expect("the object's copy");
            assert_eq!(copy.direct, Direct::GpuUpload);
            assert!(!owned_sends_waiting(), "nothing staged");
            assert_eq!(card.reads(&copy), title(start, len), "first use of {len}");
            for round in 0..24 {
                for _ in 0..rnd() % 4 {
                    let at = rnd() % len;
                    let most = if round % 2 == 0 { 64 } else { len };
                    let end = (at + 1 + rnd() % most).min(len);
                    title(start, len)[at..end]
                        .iter_mut()
                        .for_each(|b| *b = rnd() as u8);
                }
                assert!(matches!(
                    object_written(&object),
                    crate::bufobj::Closed::Sent
                ));
                assert!(!owned_sends_waiting(), "nothing staged");
                assert_eq!(
                    copy.direct_lock.lock().as_deref().unwrap(),
                    title(start, len)
                );
                assert!(
                    card.reads(&copy) == title(start, len),
                    "{len} bytes, close {round}"
                );
            }
            // Lines the title does not change are not written: what is put
            // there behind the copy's back stays over a close.
            if len >= 4096 {
                let there = card.reads(&copy)[1024..1040].to_vec();
                let other: Vec<u8> = there.iter().map(|b| !b).collect();
                card.writes(&copy, 1024, &other);
                title(start, len)[2048] ^= 0xFF;
                object_written(&object);
                let mut want = title(start, len).to_vec();
                want[1024..1040].copy_from_slice(&other);
                assert!(
                    card.reads(&copy) == want,
                    "{len} bytes: an unchanged line was written"
                );
            }
            let_go_object(&object);
        }
    }

    #[test]
    #[ignore = "real GPU: the bound on copies over a resizable BAR"]
    fn hardware_rebar_copies_are_bounded_and_uploaded_past_the_bound() {
        let Some(_card) = Card::new() else { return };
        let base = heap(1 << 20, 0x3000, 0x183, 0x2_2004);
        let live = || REBAR_BYTES.load(Ordering::Relaxed);
        let before = live();
        let copy = Shadow::uploaded_copy(object(base, 100_000)).unwrap();
        assert_eq!(
            (copy.direct, live()),
            (Direct::GpuUpload, before + (128 << 10))
        );
        let rest =
            RebarLease::take(&REBAR_BYTES, REBAR_MOST, REBAR_MOST - live(), || true).unwrap();
        let past = Shadow::uploaded_copy(object(base, 100_000)).unwrap();
        assert_eq!(
            (past.direct, past.data.is_null(), live()),
            (Direct::No, true, REBAR_MOST)
        );
        drop((past, rest));
        drop(copy);
        assert_eq!(live(), before);
    }

    /// The bytes the CPU writes again are on the card also where the card
    /// wrote others over them and the CPU's did not change.
    #[test]
    #[ignore = "real GPU: taken buffers written over a resizable BAR"]
    fn hardware_rebar_taken_buffers_are_written_whole_over_the_shaders_bytes() {
        let Some(card) = Card::new() else { return };
        const LEN: usize = 128 << 10;
        let base = heap(4 << 20, 0x2000_3000, 0x283, 0x2404);
        let make = |start: usize, written: bool| {
            crate::wcheap::creating(0x80, 0, true, false);
            register(1, start as u64, LEN as u64);
            crate::wcheap::create_ended(true);
            if written {
                assert_eq!(
                    taken_written(start as u64),
                    Some(false),
                    "before its copy is made"
                );
            }
            find(start as u64, LEN as u64).expect("the buffer's copy")
        };
        title(base, LEN)
            .iter_mut()
            .enumerate()
            .for_each(|(i, b)| *b = (i * 7 % 251) as u8);
        let copy = make(base, true);
        assert!(copy.taken);
        assert_eq!(copy.direct, Direct::GpuUpload);
        assert!(
            copy.direct_lock.lock().is_none(),
            "a taken buffer has no mirror"
        );
        assert!(card.reads(&copy) == title(base, LEN), "first use");
        for round in 0..16u8 {
            card.writes(&copy, 4096 * usize::from(round), &[0xEE; 8192]);
            assert!(card.reads(&copy) != title(base, LEN));
            title(base, LEN)[usize::from(round)] ^= 0xFF;
            assert_eq!(taken_written(base as u64), Some(true));
            assert!(!owned_sends_waiting(), "nothing staged");
            assert!(card.reads(&copy) == title(base, LEN), "close {round}");
        }
        // One the CPU has not written by its first use is the shaders'.
        let shaders = make(base + (1 << 20), false);
        assert!(shaders.taken);
        assert_eq!(shaders.direct, Direct::No);
        assert!(card.reads(&shaders).iter().all(|&b| b == 0), "made zeroed");
        crate::wcheap::released(base, 0);
        crate::wcheap::released(base + (1 << 20), 0);
    }

    /// The closing thread's time for a close, written over the BAR and
    /// staged (without the staged one's copy on the card). By how the title
    /// changes the object: its first bytes, or `n` words of each `of`
    /// (vertices with fields that stay as they are; 8 of 16: every other
    /// line).
    #[test]
    #[ignore = "benchmark"]
    fn hardware_rebar_close_bench() {
        let Some(card) = Card::new() else { return };
        let base = heap(4 << 20, 0x3000, 0x183, 0x2_2004);
        eprintln!(
            "{:>8} {:>14} {:>10} {:>10}",
            "object", "changed", "direct us", "staged us"
        );
        for len in [4 << 10, 64 << 10, 256 << 10, 512usize << 10] {
            let firsts = [0, 256, len / 4, len].map(|n| (format!("first {n}"), n, 1, 1));
            let words = [(1, 8), (1, 2), (7, 8), (8, 16)]
                .map(|(n, of)| (format!("{n} of {of} words"), len, n, of));
            for (name, most, n, of) in firsts.into_iter().chain(words) {
                let us = [false, true].map(|staged| {
                    let rest = staged.then(|| {
                        let left = REBAR_MOST - REBAR_BYTES.load(Ordering::Relaxed);
                        RebarLease::take(&REBAR_BYTES, REBAR_MOST, left, || true).unwrap()
                    });
                    let object = object(base, len);
                    register_object(object.clone());
                    let copy = find(base as u64, len as u64).unwrap();
                    drop(rest);
                    assert_eq!(copy.direct == Direct::No, staged);
                    let mut times: Vec<f64> = (0..200)
                        .map(|i| {
                            for element in title(base, len)[..most].chunks_mut(of * 8) {
                                element[..n * 8].fill(i as u8);
                            }
                            let at = std::time::Instant::now();
                            object_written(&object);
                            let us = at.elapsed().as_secs_f64() * 1e6;
                            drop(owned_sends(0));
                            us
                        })
                        .collect();
                    if !staged {
                        assert!(card.reads(&copy) == title(base, len));
                    }
                    let_go_object(&object);
                    times.sort_by(f64::total_cmp);
                    times[times.len() / 2]
                });
                eprintln!(
                    "{:>7}K {name:>14} {:>10.2} {:>10.2}",
                    len >> 10,
                    us[0],
                    us[1]
                );
            }
        }
    }
}

#[cfg(test)]
mod window_reach_tests {
    use super::window_reach;
    use crate::regions::{take, touches_taken, untake};

    /// Whether an ask through a window would be said as reading a taken
    /// buffer, as `loose` decides it.
    fn reaches_taken(address: u64, end: u64, window_end: u64, unsized_ask: bool) -> bool {
        let (at, bytes) = window_reach(address, end, window_end, unsized_ask);
        touches_taken(at as usize, bytes as usize)
    }

    /// An ask whose window would begin in the first 64 KiB gets none, and
    /// takes neither lock of the table on the way (`loose`, either way
    /// `VICTORYX_LOOSE_UNLOCKED_MAKE` is set): with the table held alone
    /// elsewhere it still answers.
    #[test]
    fn a_window_in_the_null_page_is_refused_before_any_lock() {
        use std::sync::atomic::Ordering;
        let held = super::LOOSE.write();
        let making = super::MAKING_LOOSE.lock();
        let before = super::NULL_ASKS.load(Ordering::Relaxed);
        assert!(super::loose(0x1_0000, 0x1_0100, false).is_none());
        assert!(super::loose(0x2_0000, 0x2_0004, true).is_none());
        assert!(super::NULL_ASKS.load(Ordering::Relaxed) >= before + 2);
        drop((making, held));
    }

    #[test]
    fn a_sized_ask_reads_its_own_range() {
        assert_eq!(window_reach(0x1000, 0x1800, 0x40_0000, false), (0x1000, 0x800));
    }

    #[test]
    fn an_unsized_ask_reads_to_the_window_end() {
        assert_eq!(window_reach(0x1000, 0x1001, 0x40_0000, true), (0x1000, 0x40_0000 - 0x1000));
    }

    #[test]
    fn an_empty_ask_still_reads_a_byte() {
        assert_eq!(window_reach(0x1000, 0x1000, 0x40_0000, false), (0x1000, 1));
    }

    /// The first case a play run said as an error: a 2 KiB view through a
    /// 4 MiB window that holds a taken buffer 6.9 KB below it. Placed far
    /// from other tests' addresses.
    #[test]
    fn a_view_beside_a_taken_buffer_does_not_reach_it() {
        const BASE: u64 = 0x7e00_0000_0000;
        let (window, window_end) = (BASE + 0x15cc0_0000, BASE + 0x15cc0_0000 + 0x40_0000);
        let taken = BASE + 0x15cc2_b980;
        assert!(take(taken as usize, 0x158));
        // The window as a whole meets the taken buffer.
        assert!(touches_taken(window as usize, (window_end - window) as usize));
        // The view does not: it reads 0x15cc2d5d0+2048.
        let view = BASE + 0x15cc2_d5d0;
        assert!(!reaches_taken(view, view + 2048, window_end, false));
        // A view over the taken buffer's end does.
        assert!(reaches_taken(taken + 0x100, taken + 0x200, window_end, false));
        // An unsized ask below the buffer reads on into it; one above does not.
        assert!(reaches_taken(taken - 0x40, taken - 0x3f, window_end, true));
        assert!(!reaches_taken(view, view + 1, window_end, true));
        assert!(untake(taken as usize));
    }

    /// A sized ask through a window made before a buffer in it was taken,
    /// starting below the buffer and running into it, reaches it: a
    /// reused window checks it as a new one does.
    #[test]
    fn a_sized_ask_into_a_buffer_taken_later_reaches_it() {
        const BASE: u64 = 0x7e00_0100_0000;
        let window_end = BASE + 0x40_0000;
        let ask = BASE + 0x1000;
        assert!(!reaches_taken(ask, ask + 0x200, window_end, false));
        let taken = ask + 0x100;
        assert!(take(taken as usize, 0x100));
        assert!(reaches_taken(ask, ask + 0x200, window_end, false));
        // One that ends below the buffer does not.
        assert!(!reaches_taken(ask, ask + 0x100, window_end, false));
        assert!(untake(taken as usize));
    }
}

#[cfg(test)]
mod grid_start_tests {
    use super::{LEAD, grid_start};

    const LINE: u64 = 1 << 16;

    /// The view's first byte lies a whole number of elements into the
    /// buffer from `from`, and inside the copy.
    fn on_grid(offset: u64, element: u64, from: u64) -> bool {
        let at = LEAD + offset;
        from != LEAD && from % LINE == 0 && from <= at && (at - from) % element == 0
    }

    /// The two views two play runs left null: 12-byte elements in the
    /// copy's first line, 8 and 4 bytes past an element.
    #[test]
    fn first_line_views_get_a_buffer_from_below_the_copy() {
        for offset in [30_032, 8_656] {
            let from = grid_start(offset, 12, LEAD).expect("a line below the copy");
            assert!(from < LEAD, "offset {offset}: from {from:#x}");
            assert!(on_grid(offset, 12, from), "offset {offset}");
        }
    }

    /// Without the lines below, as before, they had none.
    #[test]
    fn without_a_lead_first_line_views_have_none() {
        assert_eq!(grid_start(30_032, 12, 0), None);
        assert_eq!(grid_start(8_656, 12, 0), None);
    }

    /// Views past the first lines keep the buffer above the copy's start
    /// they had before (one line up for 4 past an element, two for 8).
    #[test]
    fn later_views_keep_their_line_above() {
        let four_past = 3 * LINE + 4 * 12 + 4 - (3 * LINE) % 12;
        let from = grid_start(four_past, 12, LEAD).unwrap();
        assert!(from > LEAD && on_grid(four_past, 12, from));
        assert_eq!(grid_start(four_past, 12, 0).map(|f| f + LEAD), Some(from));
    }

    /// Every dword of the copy's first lines is reached for 12-byte elements.
    #[test]
    fn every_dword_in_the_first_lines_is_reached() {
        for offset in (0..2 * LINE).step_by(4) {
            if offset % 12 == 0 {
                continue;
            }
            let from = grid_start(offset, 12, LEAD).unwrap_or_else(|| panic!("offset {offset}"));
            assert!(on_grid(offset, 12, from), "offset {offset}");
        }
    }

    #[test]
    fn no_element_no_grid() {
        assert_eq!(grid_start(100, 0, LEAD), None);
    }
}

#[cfg(test)]
mod maker_turn_tests {
    use super::{MAKER_WAIT, MakerTurn, Making, Turn, WAITING};
    use std::time::Instant;

    fn mine(turn: Turn) -> Option<MakerTurn> {
        match turn {
            Turn::Mine(turn) => turn,
            Turn::Waited => panic!("waited with no other maker"),
        }
    }

    /// The first thread makes; a second that meets the same buffer waits
    /// for it and asks again, and the buffer is free once the turn ends.
    #[test]
    fn a_second_maker_waits_for_the_first_and_asks_again() {
        let key: Making = (0x7100_0000, 0x7101_0000, 0);
        // The turn ends only once the waiter is inside its wait (WAITING), so
        // the order is certain. Only a test thread kept off the CPU for all
        // of MAKER_WAIT between that and the drop sees the waiter give up;
        // that is the bounded wait working, and the round is run again.
        let mut rounds = 0;
        loop {
            rounds += 1;
            let turn = mine(MakerTurn::take(key)).expect("the first maker holds a turn");
            let waiter = std::thread::spawn(move || {
                let started = Instant::now();
                (matches!(MakerTurn::take(key), Turn::Waited), started.elapsed())
            });
            while !WAITING.lock().contains(&key) && !waiter.is_finished() {
                std::thread::yield_now();
            }
            drop(turn);
            let (waited, took) = waiter.join().unwrap();
            if waited {
                break;
            }
            assert!(took >= MAKER_WAIT, "gave up after {took:?} with the turn held");
            assert!(rounds < 5, "the waiter gave up in every round");
        }
        assert!(mine(MakerTurn::take(key)).is_some());
    }

    /// A thread that holds a turn takes none inside it, for any buffer, so
    /// it never waits for itself; another buffer is not held up.
    #[test]
    fn a_thread_holding_a_turn_takes_none_inside_it() {
        let outer = mine(MakerTurn::take((0x7200_0000, 0x7201_0000, 0))).expect("a turn");
        assert!(mine(MakerTurn::take((0x7200_0000, 0x7201_0000, 0))).is_none());
        assert!(mine(MakerTurn::take((0x7300_0000, 0x7301_0000, 0))).is_none());
        drop(outer);
        let other = std::thread::spawn(|| mine(MakerTurn::take((0x7300_0000, 0x7301_0000, 0))).is_some());
        assert!(other.join().unwrap());
    }

    /// A maker that never ends its turn is waited for [`MAKER_WAIT`] at
    /// most; the waiter then makes its own copy without a turn.
    #[test]
    fn a_stuck_maker_is_waited_for_a_bounded_time() {
        let key = (0x7400_0000, 0x7401_0000, 0x1234);
        let turn = mine(MakerTurn::take(key)).expect("a turn");
        let started = Instant::now();
        let waiter = std::thread::spawn(move || matches!(MakerTurn::take(key), Turn::Mine(None)));
        assert!(waiter.join().unwrap());
        let took = started.elapsed();
        assert!(took >= MAKER_WAIT && took < MAKER_WAIT * 10, "{took:?}");
        drop(turn);
        // Another object at the same range is another buffer.
        let other = std::thread::spawn(move || mine(MakerTurn::take((key.0, key.1, 0x5678))).is_some());
        assert!(other.join().unwrap());
    }

    #[test]
    fn wide_hybrid_workers_expand_beyond_the_frame_mask() {
        use crate::host::WorkerCpus;
        for (frame, background, available, bound, total) in [
            (8, 16, 24, 2, 6),
            (8, 16, 12, 2, 3),
            (12, 8, 20, 3, 5),
            (16, 8, 24, 4, 6),
            (8, 0, 8, 2, 2),
            (8, 0, 16, 2, 2),
        ] {
            let cpus = WorkerCpus::new(frame, background, available);
            assert_eq!(super::wide_worker_counts(cpus), (bound, total));
        }
    }
}
