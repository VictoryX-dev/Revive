//! Command allocators and command lists.
//!
//! The title's inlined code writes packets into a list only while its put
//! pointer is below a limit, and calls the list's method otherwise. Our
//! lists keep the pointer and every limit at zero, so every command reaches
//! the table as a call.
//!
//! Each list records onto a host command list as its methods are called
//! (decision 0007); draw state lives in `crate::draw`. Methods not
//! written yet log once with their caller, so a run lists what to do next.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::mem::offset_of;
use std::sync::Arc;

use parking_lot::{Mutex, MutexGuard};

use crate::object::{
    self, ALLOCATOR, E_INVALIDARG, HRESULT, Iid, LIST, Object, S_OK, Table, This, guid,
};
use crate::queue::Written;
use crate::resource::PAGEABLE_IIDS;

const ALLOCATOR_IIDS: [Iid; 4] = [
    guid(
        0x6102dee4,
        0xaf59,
        0x4b09,
        [0xb9, 0x99, 0xb4, 0x4d, 0x73, 0xf0, 0x9b, 0x24],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

/// The list interfaces up to `ID3D12GraphicsCommandList6` (the table has
/// all their slots): those whose ids are the same as on PC, the console's
/// own List5 and List6 (the title asks for List6), then the
/// device child's.
const LIST_IIDS: [Iid; 10] = [
    guid(
        0x7116d91c,
        0xe7e4,
        0x47ce,
        [0xb8, 0xc6, 0xec, 0x81, 0x68, 0xf4, 0x37, 0xe5],
    ),
    guid(
        0x5b160d0f,
        0xac1b,
        0x4185,
        [0x8b, 0xa8, 0xb3, 0xae, 0x42, 0xa5, 0xa4, 0x55],
    ),
    guid(
        0x553103fb,
        0x1fe7,
        0x4557,
        [0xbb, 0x38, 0x94, 0x6d, 0x7d, 0x0e, 0x7c, 0xa7],
    ),
    guid(
        0x38c3e585,
        0xff17,
        0x412c,
        [0x91, 0x50, 0x4f, 0xc6, 0xf9, 0xd7, 0x2a, 0x28],
    ),
    guid(
        0x6fda83a7,
        0xb84c,
        0x4e38,
        [0x9a, 0xc8, 0xc7, 0xbd, 0x22, 0x01, 0x6b, 0x3d],
    ),
    guid(
        0x8754318e,
        0xd3a9,
        0x4541,
        [0x98, 0xcf, 0x64, 0x5b, 0x50, 0xdc, 0x48, 0x74],
    ),
    guid(
        0x55050859,
        0x4024,
        0x474c,
        [0x98, 0xcf, 0x64, 0x5b, 0x51, 0xdc, 0x48, 0x74],
    ),
    guid(
        0xc3827890,
        0x4024,
        0x474c,
        [0x98, 0xcf, 0x64, 0x5b, 0x51, 0xdc, 0x48, 0x74],
    ),
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
struct Allocator {
    object: Object,
    kind: u32,
}

/// The layout the title's inlined code reads.
#[repr(C)]
struct List {
    object: Object,
    kind: u32,
    /// The put pointer, then the plain, draw, API and unbiased API limits:
    /// all zero, so every inline check fails.
    put: [u64; 5],
    reserved: [u32; 64],
    /// State the inline code keeps for building packets; unused by us.
    graphics_root_headers: [u32; 128],
    compute_root_headers: [u32; 128],
    pipeline_shadow: [u32; 8],
    /// Newer titles' lists are larger: the title's state flush
    /// (title+0x32786) copies a pipeline's 32 bytes to +0x544..+0x564 and
    /// tests +0x548, so its layout runs past 0x560. Its size is unknown;
    /// this keeps our fields clear of whatever the title writes there.
    newer: [u32; 256],
    /// Only these fields are borrowed mutably. COM reference counting and
    /// reads of the guest header can continue independently.
    recorded: Mutex<Recorded>,
    /// Open PIX `BeginEvent` names and overflow count currently active on this
    /// title list, kept when `pix::forward_enabled()` so host list splits
    /// (`cut` / `end_at_write`) preserve the event stack on the replacement host
    /// list and excess `EndEvent`s consume overflowed `BeginEvent`s first.
    open_events: Mutex<OpenEvents>,
    /// With `REVIVE_DEFER_LISTS=1`/`auto`, of a title's list: its calls
    /// written down for threads of ours to translate (`thin`).
    thin: Mutex<thin::Front>,
}

/// One ownership domain: a queue takes the commands, uploads and descriptor
/// state together. An open list has one recorder (or one thin translator).
/// Close hands it to any number of submitters until the next exclusive reset.
#[derive(Default)]
struct Recorded {
    uploads: Vec<Vec<u8>>,
    host: Option<Arc<HostLease>>,
    /// Boxed: a submission takes it and gives the list a spare one, and the
    /// state is over a kilobyte, copied at each hand-over when held inline.
    state: Box<crate::draw::State>,
    /// `state` is a spare cleared when its last submission was recycled
    /// ([`spare_state`]), and nothing has used it since: the next reset only
    /// has to bind its pipeline. Every use of the state takes the mark.
    pristine: bool,
    earlier: Vec<Part>,
    gate: Vec<ValueWait>,
    taken: bool,
    worked: bool,
    syncs: u32,
    // Queue planning borrows hosts across calls, possibly while a different
    // queue detaches them. Keep those allocations alive until reset.
    borrowed: bool,
    pins: Vec<Arc<HostLease>>,
}

/// # Safety
/// Only the exclusive recorder or translator may use this projection.
/// No queue may submit an open list. Thin submission waits for the final
/// translation to publish completion before exposing the back to any queue.
/// End the borrow before calling another method on this same recording.
#[inline]
unsafe fn recording<'a>(this: This) -> &'a mut Recorded {
    // SAFETY: the caller owns just the recording, never the whole COM object.
    unsafe { (*this.cast_mut().cast::<List>()).recorded.get_mut() }
}

/// All closed-list access, including inspection before a detach, uses this
/// same lock. A queue never holds two list locks at once.
fn locked_recording<'a>(this: This) -> MutexGuard<'a, Recorded> {
    // SAFETY: callers hold a live list through the operation. During recording
    // the sole recorder must end its exclusive borrow before locking here.
    unsafe { &(*this.cast::<List>()).recorded }.lock()
}

#[derive(Default)]
struct OpenEvents {
    names: Vec<String>,
    overflow: u32,
}

impl OpenEvents {
    fn clear(&mut self) {
        self.names.clear();
        self.overflow = 0;
    }
}

impl Drop for List {
    fn drop(&mut self) {
        crate::dlssfg::discard_recording(std::ptr::from_ref(self).cast());
    }
}

/// One part of a title list cut at its waits: the waits the queue stands
/// at, then the host list that runs once they are met.
struct Part {
    waits: Vec<ValueWait>,
    host: Arc<HostLease>,
}
const _: () = assert!(offset_of!(List, put) == 0x18);
const _: () = assert!(offset_of!(List, pipeline_shadow) + 32 == 0x560);

/// Runs `f` directly on a non-thin list's host list and draw state without
/// `thin::for_external` or mutex overhead.
#[inline]
fn with_back_state(back: &mut Recorded, f: impl FnOnce(&crate::host::HostList, &mut crate::draw::State)) {
    let Some(list) = back.host.as_ref() else { return };
    back.pristine = false;
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    f(list, &mut back.state);
    #[cfg(feature = "diagnostics")]
    crate::copystat::recorded(started);
}

/// Runs `f` with the host list and draw state of a title list, if there
/// is a host GPU.
pub(crate) fn with_state(this: This, f: impl FnOnce(&crate::host::HostList, &mut crate::draw::State)) {
    let this = thin::for_external(this);
    if this.is_null() {
        return;
    }
    // SAFETY: the sole recorder owns this list. `for_external` has waited
    // for any earlier translated chunks to finish.
    with_back_state(unsafe { recording(this) }, f);
}

/// The submission of `lists` has run: each gives its descriptor tables'
/// slots back ([`crate::draw::State::tables_done`]). A list cut at waits
/// keeps them: its state goes with its last part.
pub(crate) fn tables_done(lists: &[This]) {
    for &this in lists {
        if this.is_null() {
            continue;
        }
        let mut list = locked_recording(this);
        if !waits_in(&list) {
            list.pristine = false;
            list.state.tables_done();
        }
    }
}

/// The host lists a title list was recorded into, as the addresses the
/// host knows them by: its earlier parts, then the one it records in.
#[cfg(feature = "diagnostics")]
pub(crate) fn host_parts(this: This) -> Vec<usize> {
    use windows::core::Interface;
    if this.is_null() {
        return Vec::new();
    }
    let list = locked_recording(this);
    (list.earlier.iter().map(|p| &p.host).chain(list.host.as_ref()))
        .map(|h| h.list.as_raw() as usize)
        .collect()
}

/// A host is allocated separately from its owner. A detach moves the `Arc`
/// and leaves a pin for any outstanding queue borrows until exclusive reset.
/// The caller must finish using the reference before reset or final release.
fn borrowed_host<'a>(host: &Arc<HostLease>) -> &'a crate::host::HostList {
    // SAFETY: both callers mark the recording borrowed under its mutex.
    // `take_recording` pins the original allocation before relinquishing it
    // and never moves the replacement on repeated submissions.
    unsafe { &*Arc::as_ptr(host) }
}

/// A recording method borrows only until its next call on this list.
#[inline]
fn recording_host<'a>(this: This) -> Option<&'a crate::host::HostList> {
    if this.is_null() {
        return None;
    }
    let this = thin::for_external(this);
    if this.is_null() {
        return None;
    }
    // SAFETY: the sole recorder owns the back after `for_external` drains it.
    unsafe { recording(this) }.host.as_deref().map(std::ops::Deref::deref)
}

/// The host list behind a title list, if there is a host GPU. Queue
/// diagnostics and tests can overlap a detach by another queue.
#[cfg(any(test, feature = "diagnostics"))]
pub(crate) fn host_list<'a>(this: This) -> Option<&'a crate::host::HostList> {
    if this.is_null() {
        return None;
    }
    let this = thin::for_external(this);
    if this.is_null() {
        return None;
    }
    let mut list = locked_recording(this);
    list.borrowed = true;
    list.host.as_ref().map(borrowed_host)
}

/// All parts in recording order. Queue planning and synchronous execution
/// finish using the returned references before the title can reset the list.
pub(crate) fn host_lists_of<'a>(this: This) -> Vec<&'a crate::host::HostList> {
    let mut hosts = Vec::new();
    append_host_lists(this, &mut hosts);
    hosts
}

/// Append the borrowed parts and read the setup flag from that same recording.
/// As for host_lists_of, the caller finishes before the title may reset it.
pub(crate) fn append_host_lists(this: This, hosts: &mut Vec<&crate::host::HostList>) -> bool {
    if this.is_null() {
        return false;
    }
    let mut list = locked_recording(this);
    list.borrowed = true;
    hosts.extend(list.earlier.iter().map(|p| &p.host).chain(list.host.as_ref()).map(borrowed_host));
    list.syncs != 0
}

/// Visits every host list of `this` in order without heap allocation, stopping
/// early if `f` returns `false`.
pub(crate) fn for_each_host_list(this: This, mut f: impl FnMut(&crate::host::HostList) -> bool) -> bool {
    if this.is_null() {
        return true;
    }
    let list = locked_recording(this);
    for part in &list.earlier {
        if !f(&part.host) {
            return false;
        }
    }
    if let Some(host) = list.host.as_ref() {
        return f(host);
    }
    true
}

/// Runs `f` on the host list and draw state of the title's list `this`, if it is one of
/// ours (its function table is ours) and has a host list: for work of the layer's that a
/// hooked call of the title records in the middle of the list (`crate::rt`).
pub(crate) fn with_recording<R>(
    this: This,
    f: impl FnOnce(&crate::host::HostList, &mut crate::draw::State) -> R,
) -> Option<R> {
    // A title list written down (its table is not one of the two below): the list of ours.
    let this = if this.is_null() { this } else { thin::for_external(this) };
    if this.is_null() {
        return None;
    }
    // SAFETY: the title passes a command list, ours or not: an object whose first field is
    // its function table.
    let table = unsafe { this.cast::<*const ()>().read() };
    if table != LIST_FUNCTIONS.0.as_ptr().cast() && table != NEWER_LIST_FUNCTIONS.0.as_ptr().cast() {
        return None;
    }
    // SAFETY: one of our lists, by its table; exclusively recorded on this thread.
    let list = unsafe { recording(this) };
    list.pristine = false;
    let host = list.host.as_ref()?;
    Some(f(host, &mut list.state))
}

/// The host side of a submitted list, taken from it: a queue that waits
/// for a fence runs it later, and the title may reset the list meanwhile.
/// With it go the upload memory and the dynamic descriptor slots its
/// commands name, kept until it has run.
pub(crate) struct Detached {
    host: Arc<HostLease>,
    _uploads: Vec<Vec<u8>>,
    /// The recording's draw state; none with an earlier part of a list cut
    /// at waits (the state goes with the list's last part).
    _state: Option<Box<crate::draw::State>>,
}

impl Detached {
    pub(crate) fn host(&self) -> &crate::host::HostList {
        &self.host
    }
}

/// A host list that has run and waits to be used again, and the bytes of
/// upload memory it keeps.
/// Boxed: a host list is kilobytes, and a hundred or more a frame go from
/// this pool to a lease and back.
struct Idle(Box<crate::host::HostList>, u64);

// SAFETY: D3D12 objects are free-threaded, and an idle list is touched by
// nobody until it is taken out again.
unsafe impl Send for Idle {}

/// Host lists that have run, given back (`crate::host::HostList::release`:
/// closed, holding no allocator): the host side of a list a queue held, or
/// of a part of a list cut at a wait, is taken from the title's list at its
/// submission, and the title's list needs another. Each was made new and
/// thrown away after its run: a hundred a frame in gameplay, each two
/// command allocators and two lists, and for four in ten a budget and an
/// argument buffer (one run: "104 host lists made 21.2 ms" a frame, and the
/// graphics kernel's time to free them).
/// Separate idle pools for direct (`0`) and hardware async compute (`1`) host lists.
static IDLE: parking_lot::Mutex<([Vec<Idle>; 2], u64)> = parking_lot::Mutex::new(([Vec::new(), Vec::new()], 0));
// Fast skip when IDLE is already at capacity; insertion still checks both limits under IDLE.
static IDLE_FULL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// How many host lists are kept idle now, for the card memory summary: each
/// keeps its constants, budget and argument buffers (`Pool::Bind`).
#[allow(dead_code)]
pub(crate) fn idle_lists() -> usize {
    let idle = IDLE.lock();
    idle.0[0].len() + idle.0[1].len()
}

/// The most host lists kept idle, and the most upload memory they may keep
/// between them (a list keeps no scratch chunks over a reset). The count is
/// above what a frame's flights hold at once, not a budget: a list dropped
/// here is made again at the next need, with its prelude's list and its
/// budget and argument buffers, and on Microsoft's runtime each
/// of those is an allocation of the graphics kernel's own, mapped into the
/// card's address space and unmapped again (one run, native Windows, at
/// 128: 45 host lists made a frame, 250 allocations a second, the card
/// running packets 8% of the time; under vkd3d-proton they are pieces of
/// larger allocations and 7 lists a frame were made).
const IDLE_MOST: (usize, u64) = (1024, 256 << 20);

/// Draw states of lists that have run, cleared (`State::clear`), for the
/// title's lists whose state goes with their submission ([`detach`]): a
/// state taken new there grew its vectors and maps again in every
/// recording. At most [`IDLE_MOST`]'s count of them.
#[expect(
    clippy::vec_box,
    reason = "reuse the recording's boxed state allocation across lists"
)]
static SPARE_STATES: parking_lot::Mutex<Vec<Box<crate::draw::State>>> =
    parking_lot::Mutex::new(Vec::new());

/// A cleared draw state ([`SPARE_STATES`]), or a new one, and whether it
/// came cleared from the pool (a new one is cleared at its first reset).
fn spare_state() -> (Box<crate::draw::State>, bool) {
    match SPARE_STATES.lock().pop() {
        Some(state) => (state, true),
        None => (Box::default(), false),
    }
}

/// Host allocator kind for a title command list of type `kind` (`2` = compute).
#[inline]
fn host_kind(kind: u32) -> usize {
    if kind == 2 && crate::queues::async_compute_queue() {
        crate::allocators::COMPUTE
    } else {
        crate::allocators::DIRECT
    }
}

#[inline]
fn idle_bucket(alloc_kind: usize) -> usize {
    usize::from(alloc_kind == crate::allocators::COMPUTE)
}

/// A host list that has run and was given back ([`IDLE`]), if one of `alloc_kind` is kept.
fn idle_list(alloc_kind: usize) -> Option<Box<crate::host::HostList>> {
    let mut idle = IDLE.lock();
    let Idle(list, bytes) = idle.0[idle_bucket(alloc_kind)].pop()?;
    idle.1 -= bytes;
    IDLE_FULL.store(false, std::sync::atomic::Ordering::Release);
    Some(list)
}

/// A host list open for recording on one of this thread's allocators (for
/// the part after a cut): one that has run, or a new one.
fn fresh_list(alloc_kind: usize) -> Option<Box<crate::host::HostList>> {
    match idle_list(alloc_kind) {
        Some(list) => {
            list.open();
            Some(list)
        }
        None => crate::host::host().and_then(|h| h.new_list_kind(alloc_kind).ok()).map(Box::new),
    }
}

/// A closed host list on no allocator, for a title list whose host side a
/// submission takes: the title's next call on its list is a reset, which
/// opens it on the thread that records ([`reset`]). One that has run, or a
/// new one.
fn spare_list(alloc_kind: usize) -> Option<Box<crate::host::HostList>> {
    idle_list(alloc_kind)
        .or_else(|| crate::host::host().and_then(|h| h.new_closed_list_kind(alloc_kind).ok()).map(Box::new))
}

/// Recycle only after both the queue and any borrowers of this closed list
/// have finished. The final `Arc` may go away on either side of a reset.
struct HostLease {
    /// Boxed for its whole life, as in the idle pool ([`Idle`]).
    host: Option<Box<crate::host::HostList>>,
    ran: std::sync::atomic::AtomicBool,
}

impl HostLease {
    #[allow(clippy::arc_with_non_send_sync)]
    fn new(host: Box<crate::host::HostList>) -> Arc<Self> {
        Arc::new(Self {
            host: Some(host),
            ran: std::sync::atomic::AtomicBool::new(false),
        })
    }
}

impl std::ops::Deref for HostLease {
    type Target = crate::host::HostList;

    fn deref(&self) -> &Self::Target {
        self.host.as_deref().expect("host taken only at drop")
    }
}

impl Drop for HostLease {
    fn drop(&mut self) {
        if !*self.ran.get_mut() {
            return;
        }
        let Some(host) = self.host.take() else { return };
        if IDLE_FULL.load(std::sync::atomic::Ordering::Acquire) {
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::HostListsOver, 1);
            return;
        }
        // As the title's reset does: what the list kept for its commands
        // goes; and its allocators' leases.
        host.release();
        let bytes = host.scratch_kept();
        let mut idle = IDLE.lock();
        let total = idle.0[0].len() + idle.0[1].len();
        if total < IDLE_MOST.0 && idle.1 + bytes <= IDLE_MOST.1 {
            let bucket = idle_bucket(host.alloc_kind());
            idle.0[bucket].push(Idle(host, bytes));
            idle.1 += bytes;
            let full = total + 1 >= IDLE_MOST.0 || idle.1 >= IDLE_MOST.1;
            IDLE_FULL.store(full, std::sync::atomic::Ordering::Release);
        } else {
            IDLE_FULL.store(true, std::sync::atomic::Ordering::Release);
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::HostListsOver, 1);
        }
    }
}

/// The host sides of lists whose submission has run (submissions are
/// waited for; `ran` names the ones it ran, by their place in `lists`):
/// what they held is let go, as before, and the host lists are given back
/// (their allocators with them) and kept for [`fresh_list`] and
/// [`spare_list`].
pub(crate) fn recycle(lists: Vec<Detached>, ran: &[usize]) {
    let batch_states = crate::perf_flags::opt_list_reuse();
    let mut states = if batch_states { Vec::with_capacity(lists.len()) } else { Vec::new() };
    for (i, Detached { host, _uploads, _state }) in lists.into_iter().enumerate() {
        // The descriptor slots and the upload memory its commands named
        // (the state cleared as dropping it did, and kept for another).
        if let Some(mut state) = _state {
            state.clear();
            if batch_states {
                states.push(state);
            } else {
                let mut spare = SPARE_STATES.lock();
                if spare.len() < IDLE_MOST.0 {
                    spare.push(state);
                }
            }
        }
        drop(_uploads);
        if !ran.contains(&i) {
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::HostListsNotRun, 1);
            continue;
        }
        host.ran.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    if !states.is_empty() {
        let mut spare = SPARE_STATES.lock();
        for state in states {
            if spare.len() < IDLE_MOST.0 {
                spare.push(state);
            } else {
                break;
            }
        }
    }
}

/// A wait for a memory value recorded into list `this`: the list is cut
/// there (`crate::queue`). On the console the queue runs the
/// list up to the wait, stands there until the value is in memory, and
/// runs on; the list's bottom-of-pipe writes before the wait are done by
/// then, and other queues may be waiting for exactly those. So the
/// recording is cut here: the host list so far is closed and kept as a
/// part of its own ([`Part`]), the title's calls record into a new host
/// list from here on, and the wait stands before that one. A submission
/// then gives the queue the parts in order ([`detach_parts`]).
///
/// A wait before any work (the first call after a reset, or a wait right
/// after another) cuts nothing: it joins the waits before the current
/// host list.
///
/// The host list after a wait begins with no barrier: what another queue
/// wrote before the value, ordered on the console by the signal and the
/// wait alone, ran in an earlier `ExecuteCommandLists` call, whose
/// completion orders it (`crate::barriers`, the module header).
///
/// A bottom-of-pipe value write that a queue may wait for ends its host
/// list too ([`end_at_write`]), so that a waiter goes behind what was
/// recorded before the write and nothing after it.
fn cut(this: This, wait: ValueWait) {
    let alloc_kind = if this.is_null() {
        crate::allocators::DIRECT
    } else {
        // SAFETY: one of our lists.
        host_kind(unsafe { (*this.cast::<List>()).kind })
    };
    cut_with(this, wait, crate::pix::forward_enabled(), || fresh_list(alloc_kind));
}

fn cut_with(
    this: This,
    wait: ValueWait,
    forward_pix: bool,
    make_fresh: impl FnOnce() -> Option<Box<crate::host::HostList>>,
) {
    waited_at(&wait);
    if this.is_null() {
        return;
    }
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time and is not submitted while it records.
    let list = unsafe { recording(this) };
    let Some(current) = list.host.as_ref() else {
        return;
    };
    if current.untouched() {
        list.gate.push(wait);
        return;
    }
    let Some(fresh) = make_fresh() else {
        // shortcut: without a new host list the wait stands before the part
        // it was recorded in.
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!("command lists: no host list for the part after a wait; the wait moves to the part's start (said once)"));
        list.gate.push(wait);
        return;
    };
    // The title's queries open here go on in the next part.
    let open = crate::query::hand_over(current);
    current.close();
    static CUTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if CUTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 4 {
        tracing::debug!(parts = list.earlier.len() + 2, "command lists: a list is cut at a wait for a memory value");
    }
    if let Some(done) = list.host.replace(HostLease::new(fresh)) {
        let waits = std::mem::replace(&mut list.gate, vec![wait]);
        list.earlier.push(Part { waits, host: done });
    }
    // What the title set so far, on the new host list.
    if let Some(host) = list.host.as_ref() {
        list.state.replay(host);
        crate::query::take_over(host, open);
        // SAFETY: `this` is live and `open_events` is disjoint from `recorded`.
        replay_open_pix_if(unsafe { &*this.cast::<List>() }, host, forward_pix);
    }
}

/// The memory value waits have named, as the 8-byte words they read: a
/// bottom-of-pipe value write into one of them ends its host list
/// ([`end_at_write`]). The title waits for values in slots it keeps for
/// the purpose and writes them every frame (its cross-queue fences), so a
/// slot is named by the first frame's waits; a write into a slot no wait
/// has named yet counts when its flight has run, later than its place,
/// never earlier.
static HAS_WAITED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static WAITED: parking_lot::RwLock<Option<rustc_hash::FxHashSet<u64>>> = parking_lot::RwLock::new(None);

/// Notes the memory `wait` reads ([`WAITED`]).
fn waited_at(wait: &ValueWait) {
    let (address, bytes) = wait.place();
    if address == 0 {
        return;
    }
    let mut waited = WAITED.write();
    let words = waited.get_or_insert_with(Default::default);
    for word in (address as u64 & !7..address as u64 + bytes as u64).step_by(8) {
        words.insert(word);
    }
    HAS_WAITED.store(true, std::sync::atomic::Ordering::Release);
}

/// Whether a value wait has named any of the `bytes` at `address`
/// ([`WAITED`]).
fn waited(address: u64, bytes: usize) -> bool {
    if !HAS_WAITED.load(std::sync::atomic::Ordering::Acquire) {
        return false;
    }
    let waited = WAITED.read();
    let Some(words) = waited.as_ref() else {
        return false;
    };
    (address & !7..address + bytes as u64).step_by(8).any(|word| words.contains(&word))
}

/// A bottom-of-pipe value write into memory a value wait has named
/// ([`WAITED`]), recorded into list `this`: on the console it is made when
/// the work recorded before it in the queue has run, and a queue waiting
/// for it goes on from there, while the work recorded after it runs on.
/// So the host list so far takes the write as its last thing, is closed
/// and kept as a part of its own ([`Part`], with no wait before the part
/// after it), and the title's calls record into a new host list from here
/// on, which takes what the title set so far, as at a wait ([`cut`]). The
/// submission sends the lists in groups, a fence signal behind each list
/// that ends at such a write (`crate::host::Host::submit`), and a queue
/// waiting for the value goes behind that signal.
///
/// With nothing recorded since a part that ended at a write, and no wait
/// between, the write joins that part: nothing lies between the two
/// places. Without a new host list the write stays in the host list it was
/// recorded in and counts when that one has run (said once, counted).
fn end_at_write(this: This, address: u64, what: Written, bytes: usize) {
    // SAFETY: one of our lists.
    let alloc_kind = host_kind(unsafe { (*this.cast::<List>()).kind });
    end_at_write_with(
        this,
        address,
        what,
        bytes,
        crate::pix::forward_enabled(),
        || fresh_list(alloc_kind),
    );
}

fn end_at_write_with(
    this: This,
    address: u64,
    what: Written,
    bytes: usize,
    forward_pix: bool,
    make_fresh: impl FnOnce() -> Option<Box<crate::host::HostList>>,
) {
    use crate::queues::{WRITE_ENDED, WRITE_JOINED, WRITE_NO_LIST, write};
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time and is not submitted while it records.
    let list = unsafe { recording(this) };
    let Some(current) = list.host.as_ref() else {
        return;
    };
    if list.gate.is_empty()
        && current.untouched()
        && let Some(last) = list.earlier.last()
        && last.host.ends_at_write()
    {
        defer_write_on(&last.host, address, what, bytes);
        write(WRITE_JOINED);
        return;
    }
    defer_write_on(current, address, what, bytes);
    let Some(fresh) = make_fresh() else {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(
                "command lists: no host list for the part after a bottom-of-pipe write; it counts when its list has run \
                 (said once)"
            )
        });
        write(WRITE_NO_LIST);
        return;
    };
    // The title's queries open here go on in the next part.
    let open = crate::query::hand_over(current);
    current.end_at_write();
    current.close();
    static ENDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if ENDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 4 {
        tracing::debug!(
            parts = list.earlier.len() + 2,
            address = format_args!("{address:#x}"),
            "command lists: a host list ends at a bottom-of-pipe write a queue may wait for"
        );
    }
    if let Some(done) = list.host.replace(HostLease::new(fresh)) {
        let waits = std::mem::take(&mut list.gate);
        list.earlier.push(Part { waits, host: done });
    }
    // What the title set so far, on the new host list.
    if let Some(host) = list.host.as_ref() {
        list.state.replay(host);
        crate::query::take_over(host, open);
        // SAFETY: `this` is live and `open_events` is disjoint from `recorded`.
        replay_open_pix_if(unsafe { &*this.cast::<List>() }, host, forward_pix);
    }
    write(WRITE_ENDED);
}

/// Whether title list `list` recorded a wait for a memory value: then a
/// submission gives it to its queue part by part ([`detach_parts`]).
fn waits_in(list: &Recorded) -> bool {
    !list.gate.is_empty() || list.earlier.iter().any(|p| !p.waits.is_empty())
}

/// Whether list `this` recorded a wait for a memory value (with waits cut
/// into lists).
pub(crate) fn cut_list(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    waits_in(&locked_recording(this))
}

/// What a queue is given for submitted lists that were cut at their waits:
/// the waits it stands at, the host lists it runs once they are met, and
/// the order those run in.
pub(crate) type Parts = Vec<(Vec<ValueWait>, Vec<Detached>, Vec<usize>)>;

/// Takes the host sides of the submitted `lists`, part by part ([`cut`]),
/// and leaves each list a closed host list for its next reset, as
/// [`detach`] does. What comes back is in the order the queue runs it: a
/// new entry starts at every part that has waits; host lists without
/// waits join the entry before them. The list's upload memory and draw
/// state (its dynamic descriptor slots) go with its last part, which runs
/// last.
/// shortcut: a list the submission names a second time runs again only if
/// it has no wait and its host lists are in the entry being filled;
/// otherwise the second naming is dropped (logged once).
pub(crate) fn detach_parts(lists: &[This]) -> Parts {
    let mut parts: Parts = vec![(Vec::new(), Vec::new(), Vec::new())];
    // The lists taken: where its host lists are (entry, places), or none
    // for a list with a wait.
    let mut seen: Vec<(This, Option<(usize, Vec<usize>)>)> = Vec::new();
    for &this in lists {
        if this.is_null() {
            continue;
        }
        if let Some((_, at)) = seen.iter().find(|(t, _)| *t == this) {
            match at {
                Some((entry, places)) if entry + 1 == parts.len() => parts[*entry].2.extend_from_slice(places),
                _ => {
                    static ONCE: std::sync::Once = std::sync::Once::new();
                    ONCE.call_once(|| {
                        tracing::warn!(
                            "command lists: a list named twice by a submission that waits for memory values runs once \
                             (said once)"
                        )
                    });
                }
            }
            continue;
        }
        let Some((host, earlier, gate, uploads, state)) = take_recording(this) else {
            continue;
        };
        let single = gate.is_empty() && earlier.iter().all(|part| part.waits.is_empty());
        let mut pieces: Vec<(Vec<ValueWait>, Detached)> = earlier
            .into_iter()
            .map(|part| {
                (
                    part.waits,
                    Detached {
                        host: part.host,
                        _uploads: Vec::new(),
                        _state: None,
                    },
                )
            })
            .collect();
        pieces.push((
            gate,
            Detached {
                host,
                _uploads: uploads,
                _state: Some(state),
            },
        ));
        let mut places = Vec::new();
        for (waits, detached) in pieces {
            if !waits.is_empty() {
                parts.push((waits, Vec::new(), Vec::new()));
            }
            let entry = parts.len() - 1;
            let (_, taken, order) = &mut parts[entry];
            let place = taken.len();
            order.push(place);
            taken.push(detached);
            places.push(place);
        }
        seen.push((this, single.then(|| (parts.len() - 1, places))));
    }
    // (The first entry is empty if the first list begins with a wait.)
    parts.retain(|(_, taken, _)| !taken.is_empty());
    parts
}

impl Recorded {
    fn take_payload(&mut self) -> (Vec<Vec<u8>>, Box<crate::draw::State>) {
        let (spare, cleared) = spare_state();
        self.pristine = cleared;
        (std::mem::take(&mut self.uploads), std::mem::replace(&mut self.state, spare))
    }
}

type TakenRecording = (Arc<HostLease>, Vec<Part>, Vec<ValueWait>, Vec<Vec<u8>>, Box<crate::draw::State>);

/// Both detach paths replace the entire recording under the same guard as
/// `tables_done`. A repeated submission takes the spare and repeats only syncs.
fn take_recording(this: This) -> Option<TakenRecording> {
    let mut list = locked_recording(this);
    let alloc_kind = list.host.as_ref()?.alloc_kind();
    let fresh = HostLease::new(spare_list(alloc_kind)?);
    // A setup list may be resubmitted indefinitely without a reset. Leave
    // its empty placeholder in place on repeats, so even a borrowed one
    // never accumulates another pin per submission.
    let again = list.taken;
    let host = if again { fresh } else { list.host.replace(fresh)? };
    let earlier = std::mem::take(&mut list.earlier);
    if !again && std::mem::take(&mut list.borrowed) {
        list.pins.extend(earlier.iter().map(|p| p.host.clone()));
        list.pins.push(host.clone());
    }
    let first = earlier.first().map_or(&host, |part| &part.host);
    if !again {
        list.taken = true;
        list.worked = !first.untouched();
    }
    first.mark(crate::host::Repeat {
        syncs: list.syncs > 0,
        again,
        worked: again && list.worked,
    });
    let gate = std::mem::take(&mut list.gate);
    let (uploads, state) = list.take_payload();
    Some((host, earlier, gate, uploads, state))
}

/// Takes the host sides of submitted lists without waits for memory values
/// (each once, however often the submission names it) and leaves each list
/// a closed host list for its next reset ([`spare_list`]): what was taken,
/// and which of them run in what order. A list cut at its bottom-of-pipe
/// writes ([`end_at_write`]) gives its parts in order, its upload memory and
/// draw state going with the last.
pub(crate) fn detach(lists: &[This]) -> (Vec<Detached>, Vec<usize>) {
    let mut taken: Vec<Detached> = Vec::new();
    // The lists taken, with the places of their host lists in `taken`.
    let mut seen: Vec<(This, Vec<usize>)> = Vec::new();
    let mut order = Vec::new();
    for &this in lists {
        if this.is_null() {
            continue;
        }
        if let Some((_, places)) = seen.iter().find(|(t, _)| *t == this) {
            order.extend_from_slice(places);
            continue;
        }
        let Some((host, earlier, _, uploads, state)) = take_recording(this) else {
            continue;
        };
        let mut places = Vec::with_capacity(earlier.len() + 1);
        for part in earlier {
            places.push(taken.len());
            taken.push(Detached {
                host: part.host,
                _uploads: Vec::new(),
                _state: None,
            });
        }
        places.push(taken.len());
        taken.push(Detached {
            host,
            _uploads: uploads,
            _state: Some(state),
        });
        order.extend_from_slice(&places);
        seen.push((this, places));
    }
    (taken, order)
}

pub(crate) extern "system" fn create_allocator(
    _: This,
    kind: u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let allocator = Box::new(Allocator {
        object: Object::new(&ALLOCATOR_FUNCTIONS),
        kind,
    });
    object::hand_out(ALLOCATOR, allocator, iid, &ALLOCATOR_IIDS, out)
}

/// Lists start open, as in D3D12.
pub(crate) extern "system" fn create_list(
    _: This,
    _nodes: u32,
    kind: u32,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    new_list(kind, allocator, pipeline, iid, out)
}

/// The console's list creation: type, flags, node mask and barrier batch
/// size in a description.
#[repr(C)]
#[derive(Debug)]
pub(crate) struct ListDesc {
    kind: u32,
    flags: u32,
    nodes: u32,
    barrier_batch: u32,
}

pub(crate) extern "system" fn create_list_x(
    _: This,
    desc: *const ListDesc,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(?desc, "command lists: console command list made");
    new_list(desc.kind, allocator, pipeline, iid, out)
}

/// `pipeline` is the list's initial pipeline (null: none), bound until the
/// title sets another, as after a reset.
fn new_list(
    kind: u32,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    tracing::debug!(kind, "command lists: made");
    if thin::on() {
        let mut list = boxed(kind, pipeline, Made::Front);
        list.thin.get_mut().begin(kind, pipeline);
        return object::hand_out(LIST, list, iid, &LIST_IIDS, out);
    }
    object::hand_out(LIST, boxed(kind, pipeline, Made::Title), iid, &LIST_IIDS, out)
}

/// How a list is made ([`boxed`]).
#[derive(Clone, Copy, PartialEq)]
enum Made {
    /// A title's, recording into a host list.
    Title,
    /// A title's whose calls are written down ([`thin`]): no host list.
    Front,
    /// Ours, that a written-down recording is made on ([`thin`]): a host
    /// list closed, opened by the recording's first call (a reset).
    Back,
}

/// A list of ours for [`thin`] to make recordings on.
fn back_list_boxed(kind: u32) -> Box<List> {
    boxed(kind, std::ptr::null(), Made::Back)
}

fn boxed(kind: u32, pipeline: This, made: Made) -> Box<List> {
    let mut recorded = Recorded {
        host: match made {
            Made::Title => crate::host::host().and_then(|h| match h.new_list_kind(host_kind(kind)) {
                Ok(list) => Some(Box::new(list)),
                Err(e) => {
                    tracing::warn!(error = %e, "command lists: no host command list");
                    None
                }
            }),
            Made::Front => None,
            Made::Back => spare_list(host_kind(kind)),
        }
        .map(HostLease::new),
        ..Recorded::default()
    };
    recorded.state.set_pipeline(pipeline);
    Box::new(List {
        object: match (crate::device::newer(), made == Made::Front) {
            (true, false) => Object::new(&NEWER_LIST_FUNCTIONS),
            (false, false) => Object::new(&LIST_FUNCTIONS),
            (true, true) => Object::new(&NEWER_THIN_FUNCTIONS),
            (false, true) => Object::new(&THIN_FUNCTIONS),
        },
        kind,
        put: [0; 5],
        reserved: [0; 64],
        graphics_root_headers: [0; 128],
        compute_root_headers: [0; 128],
        pipeline_shadow: [0; 8],
        newer: [0; 256],
        recorded: Mutex::new(recorded),
        open_events: Mutex::new(OpenEvents::default()),
        thin: Mutex::default(),
    })
}

extern "system" fn allocator_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &ALLOCATOR_IIDS).then_some(this);
    object::answer(ALLOCATOR, iid, found, out)
}
extern "system" fn allocator_release(this: This) -> u32 {
    object::release_boxed::<Allocator>(this)
}
/// Nothing is recorded, so there is nothing to free.
extern "system" fn allocator_reset(_: This) -> HRESULT {
    S_OK
}

extern "system" fn list_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(LIST, iid, object::is(iid, &LIST_IIDS).then_some(this), out)
}
extern "system" fn list_release(this: This) -> u32 {
    object::release_boxed::<List>(this)
}
extern "system" fn list_type(this: This) -> u32 {
    // SAFETY: `this` is one of our lists.
    unsafe { (*this.cast::<List>()).kind }
}
extern "system" fn close(this: This) -> HRESULT {
    let _zone = vx_tracy::zone!("list: close");
    let this = thin::for_external(this);
    if !this.is_null() {
        // SAFETY: the title passes one of our lists; closed on its recording thread.
        let list = unsafe { recording(this) };
        list.pristine = false;
        if let Some(host) = list.host.as_ref() {
            list.state.flush_counts();
            crate::descriptor::host::clear_list_memo(std::ptr::from_ref(&**host) as usize);
            host.close();
        }
    }
    S_OK
}
extern "system" fn reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    vx_tracy::title_thread_name("title: records lists");
    let _zone = vx_tracy::zone!("list: reset");
    crate::dlssfg::discard_recording(this);
    // Every submission of the list has run (submissions are waited for).
    // The parts of a recording that was cut and never submitted go with it
    // (a submission takes the parts it runs).
    let pristine = {
        // SAFETY: the title passes one of our lists, and neither records
        // into it nor submits it during its reset.
        let list = unsafe { recording(this) };
        list.uploads.clear();
        list.earlier.clear();
        list.gate.clear();
        list.pins.clear();
        list.borrowed = false;
        list.taken = false;
        list.worked = false;
        list.syncs = 0;
        // SAFETY: exclusive reset on `this`; `open_events` is disjoint from `recorded`.
        unsafe { (*this.cast_mut().cast::<List>()).open_events.get_mut() }.clear();
        std::mem::take(&mut list.pristine)
    };
    with_state(this, |host, state| {
        crate::descriptor::host::clear_list_memo(std::ptr::from_ref(host) as usize);
        host.reset();
        crate::cardzones::own(host, crate::cardzones::START);
        if pristine {
            // Cleared when its last submission was recycled and untouched since:
            // clearing it again would only walk its empty tables. Ported from
            // skuza-oss/vodka 823ce57 (GPL-3.0-or-later).
            state.reset_cleared(pipeline);
        } else {
            state.reset(pipeline);
        }
    });
    S_OK
}

/// A resource barrier as titles pass it: type, flags, then a resource and
/// either a subresource and two states (transition) or a second resource
/// (aliasing). The same layout as the host's.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Barrier {
    kind: u32,
    flags: u32,
    first: This,
    second: u64,
    last: u64,
}

/// The barrier on host resources, or `None` if it names a resource the host
/// GPU does not have (buffers so far), or is a transition of a texture:
/// recorded here as the texture barrier it stands for
/// (`crate::barriers::list_transition`).
fn host_barrier(
    list: &crate::host::HostList,
    b: &Barrier,
    plain_transitions: bool,
) -> Option<Barrier> {
    match b.kind {
        0 => {
            // A split barrier's first half: its second half transitions.
            const BEGIN_ONLY: u32 = 1;
            if b.flags & BEGIN_ONLY != 0 {
                return None;
            }
            if let Some((_, twin)) = crate::resource::host_side(b.first) {
                let (subresource, before) = (b.second as u32, (b.second >> 32) as u32);
                const UAV: u32 = 0x8;
                let after = b.last as u32;
                let transition =
                    if plain_transitions && twin.is_some() && (before == UAV || after == UAV) {
                        crate::barriers::list_transition
                    } else {
                        crate::barriers::title_transition
                    };
                transition(list, b.first as usize, subresource, before, after);
            }
            None
        }
        _ => legacy_barrier(b, LegacyOperand::resolve, |operand| operand.hold(list)),
    }
}

/// What an operand of a legacy aliasing or unordered access barrier names
/// on the host ([`LegacyOperand::resolve`]), before the list holds it.
enum LegacyOperand {
    /// Every resource: a null operand, or a title texture, whose host
    /// texture enhanced barriers alone name (`crate::barriers`).
    Every,
    /// A texture of the layer's own (an object at a loaded handle), named
    /// as it is.
    Own(Arc<crate::resource::HostTexture>),
    /// A depth texture's colour twin: its unordered access is the twin's
    /// (the host gives the depth texture none), so the barrier is on the
    /// texture shaders write (ported from MrEikka/jaxe c3a9cd2,
    /// GPL-3.0-or-later).
    Twin(Arc<crate::resource::Twin>),
}

impl LegacyOperand {
    /// The host side of `resource`; `uav`: for an unordered access barrier,
    /// which prefers the twin. `None` for a resource the host has no texture
    /// of (a buffer).
    fn resolve(resource: This, uav: bool) -> Option<Self> {
        if resource.is_null() {
            return Some(Self::Every);
        }
        if uav && let Some(twin) = crate::resource::uav_barrier_twin(resource) {
            return Some(Self::Twin(twin));
        }
        let (copy, _) = crate::resource::host_side(resource)?;
        Some(if copy.rest().is_some() { Self::Own(copy) } else { Self::Every })
    }

    /// The raw resource the host barrier names, held by `list` until its
    /// reset, as a view of it would be: the barrier only borrows the
    /// pointer, and a release of the title's object before the list runs
    /// would free what it names.
    fn hold(self, list: &crate::host::HostList) -> This {
        use windows::core::Interface;
        match self {
            Self::Every => std::ptr::null(),
            Self::Own(copy) => {
                let raw = copy.texture.as_raw().cast_const().cast();
                list.hold(Box::new(copy));
                raw
            }
            Self::Twin(twin) => {
                list.holds_twin(&twin);
                twin.colour.texture.as_raw().cast_const().cast()
            }
        }
    }
}

/// A legacy aliasing (kind 1) or unordered access (kind 2) barrier `b` on
/// the host: each operand `resolve`d, then `hold`ed. An aliasing barrier
/// resolves both before it holds either, so one the host cannot name keeps
/// nothing alive for nothing. `None` if an operand has no host side.
/// After skuza-oss/vodka 0baee1c (GPL-3.0-or-later), which took the holds
/// from mynzjerko's larp f93a07e9 by way of ByBogdy.
fn legacy_barrier<T>(
    b: &Barrier,
    resolve: impl Fn(This, bool) -> Option<T>,
    mut hold: impl FnMut(T) -> This,
) -> Option<Barrier> {
    match b.kind {
        1 => {
            let before = resolve(b.first, false)?;
            let after = resolve(b.second as This, false)?;
            Some(Barrier { first: hold(before), second: hold(after) as u64, ..*b })
        }
        2 => Some(Barrier { first: hold(resolve(b.first, true)?), ..*b }),
        _ => None,
    }
}

/// An unordered access barrier on every resource: earlier shader writes
/// finish before later work reads or writes.
const UAV_BARRIER: Barrier = Barrier {
    kind: 2,
    flags: 0,
    first: std::ptr::null(),
    second: 0,
    last: 0,
};

/// Returns the console's barrier "actions" (none).
extern "system" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    let _zone = vx_tracy::zone_fine!("list: barrier");
    if let Some(list) = recording_host(this)
        && !barriers.is_null()
    {
        // SAFETY: the title passes `count` barriers.
        let barriers = unsafe { std::slice::from_raw_parts(barriers, count as usize) };
        // The legacy translator collects alias/UAV waits separately and
        // consumes split transitions at END_ONLY. Never resume a twin across
        // one of these boundaries, even within the same call.
        let plain_transitions = barriers.iter().all(|b| b.kind == 0 && b.flags == 0);
        if !plain_transitions {
            list.flush_pending_twin_outs();
        }
        let mut host: smallvec::SmallVec<[Barrier; 8]> = barriers
            .iter()
            .filter_map(|b| host_barrier(list, b, plain_transitions))
            .collect();
        // Aliasing: another resource's memory may be the depth texture's.
        // Placed after `host_barrier` so any in-batch `kind == 0` transitions
        // (`list_transition` -> `twin_out`) flush first, matching host order.
        if !plain_transitions && barriers.iter().any(|b| b.kind == 1) {
            list.twin_aliasing_barrier();
        }
        // Buffers have host copies, not resources the barrier can name:
        // a barrier on one waits for every shader write before it.
        if barriers.iter().any(|b| {
            b.kind != 1 && !b.first.is_null() && crate::resource::buffer_bytes(b.first).is_some()
        }) {
            host.push(UAV_BARRIER);
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::WaitsForBuffers, 1);
        }
        if !host.is_empty() {
            list.note_list_barrier(false);
            #[cfg(feature = "diagnostics")]
            crate::barriers::other_barrier(list);
            use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_BARRIER;
            const _: () = assert!(size_of::<Barrier>() == size_of::<D3D12_RESOURCE_BARRIER>());
            // SAFETY: the same layout; borrowed resource pointers, never
            // released through this slice.
            let host = unsafe {
                std::slice::from_raw_parts(
                    host.as_ptr().cast::<D3D12_RESOURCE_BARRIER>(),
                    host.len(),
                )
            };
            // SAFETY: an open list and live resources.
            list.mark_work();
            unsafe { list.list.ResourceBarrier(host) };
        }
    }
    0
}

/// A command of the title's about to be recorded into the list uses
/// title texture `resource` in a way that needs legacy state `state`
/// (`crate::host::HostList::uses`): nothing for a resource with no host
/// texture.
#[cfg_attr(feature = "diagnostics", track_caller)]
pub(crate) fn uses(list: &crate::host::HostList, resource: This, state: u32) {
    uses_sub(list, resource, state, crate::barriers::WHOLE);
}

/// Subresource-scoped variant of [`uses`] (`sub` names the subresource range
/// touched when `state` writes a depth texture).
#[cfg_attr(feature = "diagnostics", track_caller)]
pub(crate) fn uses_sub(list: &crate::host::HostList, resource: This, state: u32, sub: [u32; 6]) {
    if let Some((copy, _)) = crate::resource::host_side(resource) {
        list.uses_sub(resource, &copy, state, sub);
    }
}

const COPY_DEST: u32 = 0x400;
const COPY_SOURCE: u32 = 0x800;

/// `len` bytes at `offset` of a title buffer, if they are inside it.
fn buffer_range(buffer: This, offset: u64, len: u64) -> Option<*mut u8> {
    let (data, size) = crate::resource::buffer_bytes(buffer)?;
    let end = offset.checked_add(len)?;
    if end > size {
        tracing::warn!(offset, len, size, "copies: a range reaches outside its buffer");
        return None;
    }
    // SAFETY: inside the buffer, checked above.
    Some(unsafe { data.add(offset as usize) })
}

/// A GPU copy of the title's, `len` bytes from title address `src` to
/// `dst`, of which a side is memory the GPU owns
/// (`crate::regions::owned`), or whose source lies in a buffer object of
/// `crate::bufobj`'s class: recorded where the list stands, on the card,
/// from the source's host copy into the destination's. A side the GPU does
/// not own is handled as a shader's read or write of its copy: the source
/// brought up to date from title memory before the lists, the destination
/// declared written and put back into title memory after the submission. A
/// buffer object's copy holds the object's bytes as they were at the
/// recording (its first use uploads them; `tex_cmd_copy`'s staging buffer
/// is released right after the copy is recorded). False otherwise: the copy
/// is done in title memory at submission, as before.
fn copy_owned(list: &crate::host::HostList, dst: u64, src: u64, len: u64) -> bool {
    let n = len as usize;
    // A buffer object of the class as the destination leaves it first: the
    // copy then finds its mirrored copy.
    crate::bufobj::destination(dst as usize, n);
    // The fed heap (`crate::heapfeed`) as either side: its card buffer holds
    // what the card wrote there, and a copy into it made in title memory
    // would not reach it.
    // A piece (`crate::pieces`) as either side: its bytes are on the card
    // only.
    let owned_side = crate::regions::owned(dst as usize, n)
        || crate::regions::owned(src as usize, n)
        || crate::heapfeed::holds(dst, len)
        || crate::heapfeed::holds(src, len)
        || crate::pieces::holds(dst, len)
        || crate::pieces::holds(src, len);
    if len == 0 || !(owned_side || crate::bufobj::in_one(src as usize, n)) {
        // Partly over a taken buffer (`crate::wcheap`): made in title
        // memory, whose bytes there are not the GPU's (counted).
        if len > 0 && (crate::regions::touches_taken(dst as usize, n) || crate::regions::touches_taken(src as usize, n)) {
            crate::regions::refused(crate::regions::Refused::CopyPart, dst as usize, n);
        }
        return false;
    }
    let (Some(from), Some(to), Some(host)) =
        (crate::shadow::find(src, len), crate::shadow::find(dst, len), crate::host::host())
    else {
        // Only a buffer object's source: done in title memory, which holds
        // its bytes.
        if !owned_side {
            return false;
        }
        crate::regions::refused(crate::regions::Refused::Copy, dst as usize, n);
        return true;
    };
    if from.left(src) < len || to.left(dst) < len {
        if !owned_side {
            return false;
        }
        crate::regions::refused(crate::regions::Refused::Copy, dst as usize, n);
        return true;
    }
    from.refresh(list, src, len, crate::askwhy::Ask::sized(crate::askwhy::Who::CopySource, len));
    to.refresh(list, dst, len, crate::askwhy::Ask::sized(crate::askwhy::Who::CopyDest, len));
    to.gpu_writes(list, dst, len);
    let (at, into) = (from.offset(src), to.offset(dst));
    #[cfg(feature = "diagnostics")]
    if owned_side {
        crate::regions::on_card(dst as usize, src as usize, n);
        list.note_op(|| format!("title copy {src:#x} -> {dst:#x} ({len:#x} bytes) on the card, memory the GPU owns"));
    } else {
        list.note_op(|| format!("title copy {src:#x} -> {dst:#x} ({len:#x} bytes) on the card, from a buffer object's copy"));
    }
    crate::barriers::wait(list, crate::barriers::Wait::CopyBefore);
    // SAFETY: an open list; the ranges lie in the live buffers (checked
    // above), which the list keeps.
    list.mark_work();
    unsafe {
        if std::sync::Arc::ptr_eq(&from, &to) {
            // One buffer: through one of the list's own.
            use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE};
            let Some(through) = host.uav_buffer(crate::hostmem::Pool::Bind, len) else {
                crate::regions::refused(crate::regions::Refused::Copy, dst as usize, n);
                return true;
            };
            list.list.CopyBufferRegion(&through, 0, &from.buffer, at, len);
            list.list.ResourceBarrier(&[crate::host::transition(
                &through,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            crate::barriers::wait(list, crate::barriers::Wait::CopyBetween);
            list.list.CopyBufferRegion(&to.buffer, into, &through, 0, len);
            list.keep(&through);
        } else {
            list.list.CopyBufferRegion(&to.buffer, into, &from.buffer, at, len);
        }
    }
    crate::barriers::wait(list, crate::barriers::Wait::CopyAfter);
    true
}

/// Buffer to buffer: both are host memory, copied at submission (on the
/// card where a side is memory the GPU owns, [`copy_owned`]).
extern "system" fn copy_buffer_region(
    this: This,
    dst: This,
    dst_offset: u64,
    src: This,
    src_offset: u64,
    len: u64,
) {
    let _zone = vx_tracy::zone_fine!("list: copy buffer region");
    if let Some(list) = recording_host(this)
        && let Some(to) = buffer_range(dst, dst_offset, len)
        && let Some(from) = buffer_range(src, src_offset, len)
        && !crate::rt::size_copied(list, to as usize, from as usize, len)
        && !copy_owned(list, to as u64, from as u64, len)
    {
        list.defer_copy(to, from, len as usize, crate::host::StepFrom::CopyRegion);
    }
}

/// Whether one of two resources is a target in a stand-in format and the
/// other is not ([`crate::resource::target_format`]): their texels differ
/// in size, so the host cannot copy between them (logged once).
fn unlike(dst: This, src: This) -> bool {
    let unlike = crate::resource::stands_in(dst) != crate::resource::stands_in(src);
    if unlike {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(?dst, ?src, "copies: a copy between a stand-in target and title-format texels skipped (said once)")
        });
    }
    unlike
}

extern "system" fn copy_resource(this: This, dst: This, src: This) {
    let _zone = vx_tracy::zone_fine!("list: copy resource");
    use windows::core::Interface;
    let Some(list) = recording_host(this) else {
        return;
    };
    if let (Some(to), Some(from)) = (
        crate::resource::host_resource(dst),
        crate::resource::host_resource(src),
    ) {
        if to.as_raw() == from.as_raw() || unlike(dst, src) {
            return;
        }
        // A source the title fills holds what its statements put there
        // (diagnostics: a use before any, counted).
        #[cfg(feature = "diagnostics")]
        if crate::texture::title_written(from) {
            crate::texture::used(src);
        }
        uses(list, dst, COPY_DEST);
        uses(list, src, COPY_SOURCE);
        crate::texture::host_written(dst);
        let (to_copy, back_from_copy) = crate::resource::host_copy(src)
            .map(|copy| crate::barriers::bracket_title_copy(list, &copy, None))
            .unwrap_or_default();
        #[cfg(feature = "diagnostics")]
        list.note_op(|| format!("copy resource {src:?} to {dst:?}"));
        // SAFETY: an open list and live textures.
        list.mark_work();
        crate::barriers::record_textures7(&list.list7, &to_copy);
        unsafe { list.list.CopyResource(to, from) };
        crate::barriers::record_textures7(&list.list7, &back_from_copy);
    } else if let (Some((to, a)), Some((from, b))) = (
        crate::resource::buffer_bytes(dst),
        crate::resource::buffer_bytes(src),
    ) && !copy_owned(list, to as u64, from as u64, a.min(b))
    {
        list.defer_copy(to, from, a.min(b) as usize, crate::host::StepFrom::CopyResource);
    }
}

extern "system" fn copy_resource_x(this: This, dst: This, src: This, _flags: u32) {
    copy_resource(this, dst, src);
}

/// A copy location as titles pass it, laid out as the host's: a resource,
/// then a subresource index (type 0) or a placed footprint (type 1).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct CopyLocation {
    resource: This,
    kind: u32,
    footprint: crate::resource::PlacedFootprint,
}

/// Subresource index encoded in `CopyLocation` when `kind == 0`
/// (`D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX`).
/// Ported from `larpcity/larp#6533` (GPL-3.0-or-later).
fn copy_location_subresource(location: &CopyLocation) -> Option<u32> {
    (location.kind == 0).then_some(location.footprint.offset as u32)
}

/// Whether copying from `src_subresource` (`source_box`) to `dst_subresource`
/// at `(x, y, z)` on the same texture must be skipped: full-subresource copies
/// (`None`), degenerate/empty boxes (`min >= max`), or overlapping regions on
/// the same subresource (ported from `larpcity/larp#6533`, GPL-3.0-or-later).
fn same_subresource_copy_conflicts(
    dst_subresource: u32,
    src_subresource: u32,
    x: u32,
    y: u32,
    z: u32,
    source_box: Option<[u32; 6]>,
) -> bool {
    if dst_subresource != src_subresource {
        return false;
    }
    let Some([left, top, front, right, bottom, back]) = source_box else {
        return true;
    };
    if left >= right || top >= bottom || front >= back {
        return true;
    }
    let overlaps_1d = |src_min: u32, src_max: u32, dst_min: u32| -> bool {
        let extent = u64::from(src_max - src_min);
        let dst_max = u64::from(dst_min) + extent;
        u64::from(src_min) < dst_max && u64::from(dst_min) < u64::from(src_max)
    };
    overlaps_1d(left, right, x) && overlaps_1d(top, bottom, y) && overlaps_1d(front, back, z)
}

/// Texture to texture on the GPU; buffer to texture through an upload
/// buffer filled at submission. Texture to buffer (read back) is not done
/// yet.
extern "system" fn copy_texture_region(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    let _zone = vx_tracy::zone_fine!("list: copy texture region");
    use windows::Win32::Graphics::Direct3D12::{D3D12_BOX, D3D12_TEXTURE_COPY_LOCATION};
    use windows::core::Interface;
    const FOOTPRINT: u32 = 1;
    // SAFETY: the title passes both locations (null is tolerated).
    let (Some(list), Some(&dst), Some(&src)) = (recording_host(this), unsafe { dst.as_ref() }, unsafe {
        src.as_ref()
    }) else {
        return;
    };
    let Some(to) = crate::resource::host_resource(dst.resource) else {
        // Texture to buffer: a read back. The list copies the texels
        // into a host buffer of ours; once it has run they go to the
        // title's buffer (`HostList::defer_read_back`).
        // The title reads two tiny float targets back every frame (5x1
        // and 1x1 RGBA32F, 80 and 16 bytes: one run), and read a buffer
        // nobody wrote.
        static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let made = read_back(list, dst, x, y, z, src, source_box);
        if n <= 16 || n.is_multiple_of(4096) || made.is_err() {
            static REFUSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            if made.is_err() && REFUSED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 16 {
                return;
            }
            let source = crate::resource::host_resource(src.resource).map(|r| {
                // SAFETY: a live resource.
                let d = unsafe { r.GetDesc() };
                format!("{}x{} f{} mips {}", d.Width, d.Height, d.Format.0, d.MipLevels)
            });
            tracing::debug!(
                copies = n,
                made = ?made,
                source = ?source,
                source_kind = src.kind,
                destination_kind = dst.kind,
                destination_offset = dst.footprint.offset,
                destination_bytes = ?dst.footprint.bytes(),
                "copies: a texture to buffer copy (a read back)"
            );
        }
        return;
    };
    if unlike(dst.resource, src.resource) {
        return;
    }
    let mut from = src;
    let _upload; // keeps the source alive while this call records it
    let mut copy_bracket = (smallvec::SmallVec::new(), smallvec::SmallVec::new());
    #[cfg(feature = "diagnostics")]
    let mut read = None;
    if src.kind == FOOTPRINT {
        let (Some(host), Some(bytes)) = (crate::host::host(), src.footprint.bytes()) else {
            return;
        };
        let Some(data) = buffer_range(src.resource, src.footprint.offset, bytes) else {
            return;
        };
        // Memory the GPU owns: from its host copy, on the card.
        let (buffer, offset) = if crate::regions::owned(data as usize, bytes as usize) {
            let Some(placed) = owned_footprint_source(list, host, data as u64, bytes) else {
                return;
            };
            placed
        } else {
            let Some((buffer, staging)) = list.upload(host, bytes) else {
                return;
            };
            // The list owns this mapped D3D12 upload buffer. Wine can report
            // its address as MEM_FREE, so use the host-upload path.
            list.defer_fill(staging, data, bytes as usize, crate::host::StepFrom::FillFootprint);
            (buffer, 0)
        };
        from.resource = buffer.as_raw().cast_const().cast();
        from.footprint.offset = offset;
        #[cfg(feature = "diagnostics")]
        {
            // SAFETY: a live buffer.
            read = Some((unsafe { buffer.GetGPUVirtualAddress() } + offset, bytes));
        }
        _upload = buffer;
    } else {
        let Some(texture) = crate::resource::host_resource(src.resource) else {
            return;
        };
        if to.as_raw() == texture.as_raw()
            && let (Some(dst_sub), Some(src_sub)) =
                (copy_location_subresource(&dst), copy_location_subresource(&src))
        {
            // SAFETY: `source_box`, when non-null, points to a readable title
            // `D3D12_BOX` (`[u32; 6]`), as required by `CopyTextureRegion`.
            let src_box = unsafe { source_box.as_ref() }.copied();
            if same_subresource_copy_conflicts(dst_sub, src_sub, x, y, z, src_box) {
                return;
            }
        }
        #[cfg(feature = "diagnostics")]
        if crate::texture::title_written(texture) {
            crate::texture::used(src.resource);
        }
        uses(list, src.resource, COPY_SOURCE);
        if let Some(src_copy) = crate::resource::host_copy(src.resource) {
            copy_bracket = crate::barriers::bracket_title_copy(list, &src_copy, Some(src.footprint.offset as u32));
        }
        from.resource = texture.as_raw().cast_const().cast();
    }
    let dst_sub_range = if dst.kind == 0 {
        [dst.footprint.offset as u32, 0, 0, 0, 0, 0]
    } else {
        crate::barriers::WHOLE
    };
    uses_sub(list, dst.resource, COPY_DEST, dst_sub_range);
    crate::texture::host_written(dst.resource);
    let mut to_location = dst;
    to_location.resource = to.as_raw().cast_const().cast();
    let host_box = (!source_box.is_null()).then(|| source_box.cast::<D3D12_BOX>());
    #[cfg(feature = "diagnostics")]
    {
        let text = || {
            // SAFETY: a live texture; the box is the title's or null.
            let (d, b) = unsafe { (to.GetDesc(), host_box.map(|b| *b)) };
            format!(
                "copy to {:?} {}x{} f{} sub/kind {} at {x},{y},{z} from {:?} kind {} footprint {:?} box {b:?}",
                dst.resource,
                d.Width,
                d.Height,
                d.Format.0,
                dst.kind,
                src.resource,
                src.kind,
                (src.kind == FOOTPRINT).then_some(src.footprint)
            )
        };
        match read {
            Some(range) => list.note_read(text, range),
            None => list.note_op(text),
        }
    }
    const _: () = {
        assert!(size_of::<CopyLocation>() == size_of::<D3D12_TEXTURE_COPY_LOCATION>());
        assert!(
            std::mem::offset_of!(CopyLocation, footprint)
                == std::mem::offset_of!(D3D12_TEXTURE_COPY_LOCATION, Anonymous)
        );
        assert!(std::mem::offset_of!(crate::resource::PlacedFootprint, offset) == 0);
        assert!(size_of::<[u32; 6]>() == size_of::<D3D12_BOX>());
        assert!(align_of::<[u32; 6]>() == align_of::<D3D12_BOX>());
    };
    // SAFETY: an open list; both locations in the host's layout, naming
    // live resources; the box is the title's (same layout).
    list.mark_work();
    crate::barriers::record_textures7(&list.list7, &copy_bracket.0);
    unsafe {
        list.list.CopyTextureRegion(
            (&raw const to_location).cast(),
            x,
            y,
            z,
            (&raw const from).cast(),
            host_box,
        )
    };
    crate::barriers::record_textures7(&list.list7, &copy_bracket.1);
}

/// The buffer and offset a buffer-to-texture copy reads `bytes` of title
/// memory at `data` from, memory the GPU owns: its host copy, where the
/// offset suits a placed footprint (512 bytes); else a buffer of the list's
/// own the bytes are first copied into on the card. `None` (said once) if
/// there is no host copy.
fn owned_footprint_source(
    list: &crate::host::HostList,
    host: &crate::host::Host,
    data: u64,
    bytes: u64,
) -> Option<(windows::Win32::Graphics::Direct3D12::ID3D12Resource, u64)> {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT,
    };
    let Some(shadow) = crate::shadow::find(data, bytes).filter(|s| s.left(data) >= bytes) else {
        crate::regions::refused(crate::regions::Refused::Copy, data as usize, bytes as usize);
        return None;
    };
    shadow.refresh(list, data, bytes, crate::askwhy::Ask::sized(crate::askwhy::Who::CopySource, bytes));
    #[cfg(feature = "diagnostics")]
    crate::regions::on_card(0, data as usize, bytes as usize);
    let at = shadow.offset(data);
    crate::barriers::wait(list, crate::barriers::Wait::CopyBefore);
    if at.is_multiple_of(u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT)) {
        return Some((shadow.buffer.clone(), at));
    }
    let Some(through) = host.uav_buffer(crate::hostmem::Pool::Bind, bytes) else {
        crate::regions::refused(crate::regions::Refused::Copy, data as usize, bytes as usize);
        return None;
    };
    // SAFETY: an open list; the range lies in the live copy (checked
    // above); `through` is fresh, so in the common state until this copy.
    list.mark_work();
    unsafe {
        list.list.CopyBufferRegion(&through, 0, &shadow.buffer, at, bytes);
        list.list.ResourceBarrier(&[crate::host::transition(
            &through,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
    }
    list.keep(&through);
    Some((through, 0))
}

/// Records a texture to buffer copy (a read back) of [`copy_texture_region`]
/// into `list`, or says why not.
#[allow(clippy::too_many_arguments)] // the method's own arguments
fn read_back(
    list: &crate::host::HostList,
    dst: CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: CopyLocation,
    source_box: *const [u32; 6],
) -> Result<(), &'static str> {
    use windows::Win32::Graphics::Direct3D12::D3D12_BOX;
    use windows::core::Interface;
    const FOOTPRINT: u32 = 1;
    if dst.kind != FOOTPRINT || src.kind == FOOTPRINT {
        return Err("not a texture subresource into a placed footprint");
    }
    if (x, y, z) != (0, 0, 0) {
        return Err("a destination corner other than the footprint's");
    }
    let host = crate::host::host().ok_or("no host")?;
    let (footprint, [size, row, rows, pitch]) = dst.footprint.host_rows().ok_or("an unknown format")?;
    // The title's buffer holds every row at its own pitch.
    let bytes = pitch * (rows - 1) + row;
    let data = buffer_range(dst.resource, dst.footprint.offset, bytes).ok_or("a destination outside its buffer")?;
    // A buffer object of `crate::bufobj`'s class there leaves it: the texels
    // go to title memory.
    crate::bufobj::destination(data as usize, bytes as usize);
    let texture = crate::resource::host_resource(src.resource).ok_or("no host texture")?;
    // Memory the GPU owns: straight into its host copy, on the card, where
    // the title's rows are pitched as the host's and the offset suits a
    // placed footprint; else not made (said once).
    let owned = if crate::regions::owned(data as usize, bytes as usize) {
        use windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT;
        let mut title = dst.footprint;
        title.offset = 0;
        let copy = crate::shadow::find(data as u64, bytes).filter(|s| s.left(data as u64) >= bytes);
        let Some(copy) = copy.filter(|c| {
            title == footprint && c.offset(data as u64).is_multiple_of(u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT))
        }) else {
            crate::regions::refused(crate::regions::Refused::ReadBack, data as usize, bytes as usize);
            return Err("into memory the GPU owns, with rows or an offset the host cannot copy to");
        };
        copy.refresh(
            list,
            data as u64,
            bytes,
            crate::askwhy::Ask::sized(crate::askwhy::Who::CopyDest, bytes),
        );
        copy.gpu_writes(list, data as u64, bytes);
        #[cfg(feature = "diagnostics")]
        crate::regions::on_card(data as usize, 0, bytes as usize);
        title.offset = copy.offset(data as u64);
        Some((copy.buffer.clone(), title))
    } else {
        None
    };
    if let Some((buffer, placed)) = owned {
        #[cfg(feature = "diagnostics")]
        if crate::texture::title_written(texture) {
            crate::texture::used(src.resource);
        }
        uses(list, src.resource, COPY_SOURCE);
        let (to_copy, back_from_copy) = crate::resource::host_copy(src.resource)
            .map(|copy| crate::barriers::bracket_title_copy(list, &copy, Some(src.footprint.offset as u32)))
            .unwrap_or_default();
        let mut from = src;
        from.resource = texture.as_raw().cast_const().cast();
        let mut to = dst;
        to.resource = buffer.as_raw().cast_const().cast();
        to.footprint = placed;
        let host_box = (!source_box.is_null()).then(|| source_box.cast::<D3D12_BOX>());
        crate::barriers::wait(list, crate::barriers::Wait::CopyBefore);
        // SAFETY: an open list; both locations in the host's layout, naming
        // a live texture and the live host copy, which the list keeps; the
        // footprint lies in the copy (checked above); the box is the
        // title's.
        list.mark_work();
        crate::barriers::record_textures7(&list.list7, &to_copy);
        unsafe {
            list.list
                .CopyTextureRegion((&raw const to).cast(), 0, 0, 0, (&raw const from).cast(), host_box)
        };
        crate::barriers::record_textures7(&list.list7, &back_from_copy);
        crate::barriers::wait(list, crate::barriers::Wait::CopyAfter);
        return Ok(());
    }
    let buffer = host.read_back_buffer(crate::hostmem::Pool::ReadBack, size).ok_or("no read-back buffer")?;
    #[cfg(feature = "diagnostics")]
    if crate::texture::title_written(texture) {
        crate::texture::used(src.resource);
    }
    uses(list, src.resource, COPY_SOURCE);
    let (to_copy, back_from_copy) = crate::resource::host_copy(src.resource)
        .map(|copy| crate::barriers::bracket_title_copy(list, &copy, Some(src.footprint.offset as u32)))
        .unwrap_or_default();
    let mut from = src;
    from.resource = texture.as_raw().cast_const().cast();
    let mut to = dst;
    to.resource = buffer.as_raw().cast_const().cast();
    to.footprint = footprint;
    let host_box = (!source_box.is_null()).then(|| source_box.cast::<D3D12_BOX>());
    #[cfg(feature = "diagnostics")]
    list.note_op(|| {
        format!(
            "read back of {:?} sub {} into buffer {:?}+{:#x}: {rows} rows of {row} bytes",
            src.resource, src.footprint.offset as u32, dst.resource, dst.footprint.offset
        )
    });
    // SAFETY: an open list; both locations in the host's layout (asserted
    // in `copy_texture_region`), naming a live texture and our buffer, which
    // the list keeps until it is reset; the box is the title's.
    list.mark_work();
    crate::barriers::record_textures7(&list.list7, &to_copy);
    unsafe {
        list.list
            .CopyTextureRegion((&raw const to).cast(), 0, 0, 0, (&raw const from).cast(), host_box)
    };
    crate::barriers::record_textures7(&list.list7, &back_from_copy);
    list.defer_read_back(buffer, data, [row as usize, rows as usize, pitch as usize]);
    Ok(())
}

/// Bracket decision for [`copy_into_block`] (ported from `larpcity/larp#2259`,
/// GPL-3.0-or-later): fail closed on out-of-range subresources instead of
/// falling through to the unbracketed path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CopyBracket {
    Invalid,
    Unbracketed,
    Around(u32),
}

fn copy_bracket(layout: Option<u32>) -> CopyBracket {
    match layout {
        None => CopyBracket::Invalid,
        Some(l) if crate::barriers::holds(l, crate::barriers::ACCESS_COPY_SOURCE) => CopyBracket::Unbracketed,
        Some(l) => CopyBracket::Around(l),
    }
}

/// The title's copy of a readback item's level, where it states it
/// (`gctx_copy_from_texture_memory_q`, `crate::copyback::buffers`
/// `item_copy`): subresource `subresource` of title texture `resource` into
/// the item's block `buffer` at `footprint`, recorded in title list `this`
/// where it stands, as a read back of [`copy_texture_region`]'s.
/// False if there is no list or host copy.
pub(crate) fn copy_into_block(
    this: This,
    resource: This,
    subresource: u32,
    buffer: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    footprint: windows::Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
) -> bool {
    use windows::Win32::Graphics::Direct3D12::*;
    let (Some(list), Some(copy)) = (recording_host(this), crate::resource::host_copy(resource)) else {
        return false;
    };
    let texture = &copy.texture;
    // The title's `gctx_copy_from_texture_memory_q` uses `CopyMemoryToMemoryX`
    // on the console and may not transition the texture into a copy-source
    // layout first. For title-managed textures (`rest().is_none()`), resolve
    // the exact subresource's layout (including multi-mip/multi-slice textures)
    // and bracket with a layout transition to `COPY_SOURCE` (and back) when it
    // does not allow copy reads, failing closed on out-of-range subresources.
    // Layer-owned textures (`rest().is_some()`) are transitioned by `uses` via
    // `own_use`.
    let bracket = if copy.rest().is_none() {
        match copy_bracket(list.layout_of_now(&copy, subresource)) {
            CopyBracket::Invalid => return false,
            CopyBracket::Unbracketed => None,
            CopyBracket::Around(l) => {
                Some(crate::barriers::around(texture, [subresource, 0, 0, 0, 0, 0], l, crate::barriers::ACCESS_COPY_SOURCE))
            }
        }
    } else {
        None
    };
    #[cfg(feature = "diagnostics")]
    if crate::texture::title_written(texture) {
        crate::texture::used(resource);
    }
    uses(list, resource, COPY_SOURCE);
    #[cfg(feature = "diagnostics")]
    list.note_op(|| format!("copy of {resource:?} sub {subresource} into a readback item's block"));
    if let Some([to_barrier, _]) = bracket {
        crate::barriers::record_textures7(&list.list7, &[to_barrier]);
    } else if copy.rest().is_none() {
        crate::barriers::wait(list, crate::barriers::Wait::CopyBefore);
    }
    // SAFETY: an open list; a live texture and our buffer, which the list
    // keeps until it is reset; the footprint lies in the buffer.
    list.mark_work();
    unsafe {
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(buffer),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(texture),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: subresource },
        };
        list.list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
    }
    if let Some([_, from_barrier]) = bracket {
        crate::barriers::record_textures7(&list.list7, &[from_barrier]);
    } else if copy.rest().is_none() {
        crate::barriers::wait(list, crate::barriers::Wait::CopyAfter);
    }
    list.keep(buffer);
    true
}

#[allow(clippy::too_many_arguments)] // the method's own arguments
extern "system" fn copy_texture_region_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region(this, dst, x, y, z, src, source_box);
}

extern "system" fn resolve(
    this: This,
    dst: This,
    dst_sub: u32,
    src: This,
    src_sub: u32,
    format: u32,
) {
    let _zone = vx_tracy::zone_fine!("list: resolve");
    if let Some(list) = recording_host(this)
        && let (Some(to), Some(from)) = (
            crate::resource::host_resource(dst),
            crate::resource::host_resource(src),
        )
    {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Direct3D12::D3D12_RESOLVE_MODE_AVERAGE;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
        const RESOLVE_DEST: u32 = 0x1000;
        const RESOLVE_SOURCE: u32 = 0x2000;
        if unlike(dst, src) {
            return;
        }
        uses_sub(list, dst, RESOLVE_DEST, [dst_sub, 0, 0, 0, 0, 0]);
        uses(list, src, RESOLVE_SOURCE);
        crate::texture::host_written(dst);
        #[cfg(feature = "diagnostics")]
        list.note_op(|| format!("resolve {src:?} to {dst:?} format {format}"));
        // SAFETY: an open list and live textures; the region is inside both.
        list.mark_work();
        unsafe {
            let (a, b) = (to.GetDesc(), from.GetDesc());
            let format = if crate::resource::stands_in(dst) { a.Format } else { DXGI_FORMAT(format as i32) };
            if (a.Width, a.Height) == (b.Width, b.Height) {
                list.list
                    .ResolveSubresource(to, dst_sub, from, src_sub, format);
            } else {
                // The console clips a larger source to the destination.
                let rect = RECT {
                    left: 0,
                    top: 0,
                    right: a.Width.min(b.Width) as i32,
                    bottom: a.Height.min(b.Height) as i32,
                };
                list.list7.ResolveSubresourceRegion(
                    to,
                    dst_sub,
                    0,
                    0,
                    from,
                    src_sub,
                    Some(&rect),
                    format,
                    D3D12_RESOLVE_MODE_AVERAGE,
                );
            }
        }
    }
}

#[repr(C)]
pub(crate) struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

extern "system" fn clear_rtv(
    this: This,
    handle: u64,
    color: *const [f32; 4],
    count: u32,
    rects: *const Rect,
) {
    let _zone = vx_tracy::zone_fine!("list: clear");
    let (Some(list), Some(record)) = (recording_host(this), crate::descriptor::rtv_record(handle))
    else {
        return;
    };
    let (Some((texture, bounds)), Some(host)) = (
        crate::resource::host_resource_with_bounds(record.resource),
        crate::host::host(),
    ) else {
        return;
    };
    // SAFETY: the title passes four floats (null is tolerated).
    let Some(color) = (unsafe { color.as_ref() }) else {
        return;
    };
    let rects = (count > 0 && !rects.is_null()).then(|| {
        // SAFETY: the title passes `count` rectangles, laid out as the host's.
        unsafe { std::slice::from_raw_parts(rects.cast(), count as usize) }
    });
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || {
        // SAFETY: a live resource.
        let d = unsafe { texture.GetDesc() };
        format!(
            "clear colour of {:#x} {}x{} f{} to {color:?}, {count} rectangles",
            record.resource as usize, d.Width, d.Height, d.Format.0
        )
    });
    #[cfg(feature = "diagnostics")]
    crate::passrec::clear(list, record.resource as usize, || format!("colour to {color:?}, {count} rectangles"));
    const RENDER_TARGET: u32 = 0x4;
    let rtv = host.rtv_with_bounds(0, Some(texture), Some(bounds), record.desc().as_ref());
    // SAFETY: an open list, a fresh view of a live texture.
    list.mark_work();
    unsafe {
        uses(list, record.resource, RENDER_TARGET);
        list.list.ClearRenderTargetView(rtv, color, rects);
    }
}

/// Depth (1) and stencil (2) bits accepted by `ClearDepthStencilView`.
/// Zero means neither plane is cleared and the call is a D3D12-invalid no-op.
fn dsv_clear_flags(flags: u32) -> Option<i32> {
    let clear = (flags & 3) as i32;
    (clear != 0).then_some(clear)
}

/// A DSV names one mip. Its plane field is always zero, even when both
/// planes are cleared. Check the flags separately from mip/slice coverage.
fn dsv_covers_twin(shape: [u32; 3], view: [u32; 6], sub: [u32; 6]) -> bool {
    let [mips, slices, _] = shape;
    let [mip, 1, first, count, 0, 1] = view else {
        return false;
    };
    if mip >= mips || first >= slices || count == 0 || count > slices - first {
        return false;
    }
    if sub == crate::barriers::WHOLE {
        return mips == 1 && count == slices;
    }
    if sub[1] == 0 {
        return crate::barriers::subresource_in_range(shape, view, sub[0]);
    }
    sub[0] == mip
        && sub[1] == 1
        && sub[2] >= first
        && sub[3] != 0
        && sub[2]
            .checked_add(sub[3])
            .is_some_and(|end| end <= first + count)
        && sub[4..] == [0, 1]
}

fn dsv_full_rect(
    rects: &[windows::Win32::Foundation::RECT],
    width: u64,
    height: u32,
    mip: u32,
) -> bool {
    let width = width.checked_shr(mip).unwrap_or(0).max(1);
    let height = height.checked_shr(mip).unwrap_or(0).max(1);
    rects.iter().any(|r| {
        r.left <= 0
            && r.top <= 0
            && u64::from(r.right.max(0) as u32) >= width
            && r.bottom.max(0) as u32 >= height
    })
}

/// Immediately before uses_sub's barrier flush. Keep all other writebacks
/// and record the complete exit batch before the clear, including barriers
/// for unrelated resources. A partial plane clear must preserve its sibling.
fn discard_cleared_twins(
    list: &crate::host::HostList,
    depth: &crate::resource::HostTexture,
    view: [u32; 6],
    clear_flags: i32,
    all_planes_cleared: bool,
) {
    use crate::barriers::{TwinExit, WHOLE};
    use crate::twin_overwrite::DispatchDecision;
    let covered = |id, sub| id == depth.id() && dsv_covers_twin(depth.shape(), view, sub);
    list.resolve_pending_twin_outs(|p| {
        if covered(p.depth.id(), p.sub) && p.overwritten_by_clear(clear_flags) {
            TwinExit::Discard
        } else {
            TwinExit::Flush
        }
    });
    if all_planes_cleared && list.has_pending_twin_ins() {
        if dsv_covers_twin(depth.shape(), view, WHOLE) {
            list.cancel_pending_twin_in_for_discard(depth.id(), WHOLE);
        } else {
            // The discard helper only matches WHOLE or identical encodings.
            // A slice interval can also cover smaller or flattened ranges.
            // mark_work below flushes every survivor before the clear.
            list.resolve_pending_twin_ins(|p| {
                if covered(p.depth.id(), p.sub) {
                    DispatchDecision::Elide
                } else {
                    DispatchDecision::KeepPending
                }
            });
        }
    }
}

/// `ClearDepthStencilView(handle, flags, depth, stencil, count, rects)`;
/// flags: 1 depth, 2 stencil.
extern "system" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    let _zone = vx_tracy::zone_fine!("list: clear");
    use windows::Win32::Graphics::Direct3D12::D3D12_CLEAR_FLAGS;
    let Some(clear_flags) = dsv_clear_flags(flags) else {
        return;
    };
    let (Some(list), Some(record)) = (recording_host(this), crate::descriptor::dsv_record(handle))
    else {
        return;
    };
    let (Some((copy, twin)), Some(host)) = (
        crate::resource::host_side(record.resource),
        crate::host::host(),
    ) else {
        return;
    };
    let texture = &copy.texture;
    let rects = (count > 0 && !rects.is_null()).then(|| {
        // SAFETY: the title passes `count` rectangles, laid out as the host's.
        unsafe { std::slice::from_raw_parts(rects.cast(), count as usize) }
    });
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || {
        // SAFETY: a live resource.
        let d = unsafe { texture.GetDesc() };
        format!(
            "clear depth of {:#x} {}x{} f{} flags {flags:#x} to {depth} stencil {stencil}, {count} rectangles",
            record.resource as usize, d.Width, d.Height, d.Format.0
        )
    });
    #[cfg(feature = "diagnostics")]
    crate::passrec::clear(list, record.resource as usize, || {
        format!("depth flags {flags:#x} to {depth} stencil {stencil}, {count} rectangles")
    });
    const DEPTH_WRITE: u32 = 0x10;
    let sub = record.dsv_subresource_range();
    let desc = record.depth_desc();
    if let Some(twin) = twin
        && desc.as_ref().is_none_or(|d| d.Flags.0 & clear_flags == 0)
    {
        let all_planes_cleared =
            clear_flags & 1 != 0 && (clear_flags == 3 || (!twin.has_plane() && copy.shape()[2] == 1));
        // WHOLE is also the descriptor decoder's unknown/empty fallback.
        // Trust only a default view of a single mip and slice in that case.
        let view = if sub == crate::barriers::WHOLE
            && matches!(copy.shape(), [1, 1, _])
            && desc.as_ref().is_none_or(|d| d.ViewDimension.0 == 3)
        {
            [0, 1, 0, 1, 0, 1]
        } else {
            sub
        };
        if view != crate::barriers::WHOLE
            && rects.is_none_or(|rs| {
                // SAFETY: the host copy holds the resource for this query.
                let d = unsafe { texture.GetDesc() };
                dsv_full_rect(rs, d.Width, d.Height, view[0])
            })
        {
            discard_cleared_twins(list, &copy, view, clear_flags, all_planes_cleared);
        }
    }
    list.uses_sub(record.resource, &copy, DEPTH_WRITE, sub);
    if crate::resource::depth_and_unordered(record.resource) {
        crate::resource::DEPTH_UNORDERED[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    let dsv = host.dsv(texture, desc.as_ref());
    // SAFETY: an open list, a fresh view of a live texture.
    list.mark_work();
    unsafe {
        list.list
            .ClearDepthStencilView(dsv, D3D12_CLEAR_FLAGS(clear_flags), depth, stencil, rects)
    };
}

/// `CopyMemoryToMemoryX(destination, source, size, flags)`: GPU addresses
/// are title memory, copied at submission like buffer copies (if mapped).
extern "system" fn copy_memory(this: This, dst: u64, src: u64, len: u64, _flags: u32) {
    let _zone = vx_tracy::zone_fine!("list: copy memory");
    if let Some(list) = recording_host(this)
        && dst != 0
        && src != 0
        && !copy_owned(list, dst, src, len)
    {
        let len = len as usize;
        list.defer(move || {
            if crate::texture::committed(src as *const u8, len)
                && crate::texture::committed(dst as *const u8, len)
            {
                // SAFETY: both ranges are committed title memory.
                unsafe { std::ptr::copy(src as *const u8, dst as *mut u8, len) };
            }
        });
    }
}

/// `DriverHintX(feature, value)`: no hints for the host.
extern "system" fn driver_hint(_: This, _feature: u64, _value: u64) -> u64 {
    0
}

/// `DispatchX` calls since the last report line, by the value of their
/// flags.
#[cfg(feature = "diagnostics")]
static DISPATCH_X: parking_lot::Mutex<std::collections::BTreeMap<u32, u64>> =
    parking_lot::Mutex::new(std::collections::BTreeMap::new());

/// Of the `DispatchX` calls with [`USE_THREAD_DIMENSIONS`] that reached the
/// host since the last report line: the threads they asked for and the
/// groups dispatched for them.
#[cfg(feature = "diagnostics")]
static DISPATCH_X_RUN: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// A `DispatchX` call with [`USE_THREAD_DIMENSIONS`] goes to the host: the
/// threads it asked for and the groups dispatched for it.
#[cfg(feature = "diagnostics")]
pub(crate) fn note_dispatch_x(threads: u64, groups: u64) {
    DISPATCH_X_RUN[0].fetch_add(threads, std::sync::atomic::Ordering::Relaxed);
    DISPATCH_X_RUN[1].fetch_add(groups, std::sync::atomic::Ordering::Relaxed);
}

/// The report's line of `DispatchX` calls by flags.
#[cfg(feature = "diagnostics")]
pub(crate) fn dispatch_x_line(frames: f64) {
    let by = std::mem::take(&mut *DISPATCH_X.lock());
    let by: Vec<String> = by.iter().map(|(flags, n)| format!("{flags:#x}: {:.1}", *n as f64 / frames)).collect();
    let [threads, groups] =
        [0, 1].map(|k| DISPATCH_X_RUN[k].swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames);
    tracing::debug!(
        "  DispatchX calls per frame by their flags: [{}]; those with bit 5 (x y z count threads) that ran asked for \
         {threads:.1} threads and {groups:.1} groups were dispatched (each count divided by the program's group size, \
         rounded up)",
        by.join(", ")
    );
}

/// `COMPUTE_DISPATCH_INITIATOR.USE_THREAD_DIMENSIONS` in `DispatchX`'s
/// flags: x, y and z count threads, not thread groups; such a dispatch
/// runs the groups that hold the threads it counts.
pub(super) const USE_THREAD_DIMENSIONS: u32 = 1 << 5;

#[cfg(feature = "diagnostics")]
pub(super) fn count_dispatch_x(flags: u32) {
    *DISPATCH_X.lock().entry(flags).or_default() += 1;
}

/// `DispatchX(x, y, z, flags)`: a dispatch with the hardware's
/// `COMPUTE_DISPATCH_INITIATOR` bits in `flags` (the ray-tracing builder
/// dispatches this way). Of them [`USE_THREAD_DIMENSIONS`] is followed;
/// bit 15, waves of 32 lanes, is the program's own.
extern "system" fn dispatch_x(this: This, x: u32, y: u32, z: u32, flags: u32) {
    let _zone = vx_tracy::zone_fine!("list: dispatch");
    #[cfg(feature = "diagnostics")]
    count_dispatch_x(flags);
    state::dispatch_x(this, x, y, z, flags & USE_THREAD_DIMENSIONS != 0);
}

/// `BeginQuery(heap, type, index)`: an occlusion query runs on the host
/// (`crate::query`).
extern "system" fn begin_query(this: This, heap: This, kind: u32, index: u32) {
    if let Some(host) = recording_host(this) {
        crate::query::begin(host, heap, kind, index);
    }
}

/// `EndQuery(heap, type, index)`, likewise.
extern "system" fn end_query(this: This, heap: This, kind: u32, index: u32) {
    if let Some(host) = recording_host(this) {
        crate::query::end(host, heap, kind, index);
    }
}

/// `ResolveQueryData(heap, type, first, count, buffer, offset)`: writes
/// each query's result into the buffer once the list has run. Occlusion
/// counts (0) of an occlusion heap are the answers the host counted
/// (`crate::query`), each as it is when this list has run: the lists that
/// counted them ran before it. Otherwise timestamps (type 2) are the GPU
/// clock then; occlusion counts of a heap the layer does not answer say a
/// million samples passed and binary occlusion (1) visible, so nothing is
/// culled by a query.
/// shortcut: timestamps, binary occlusion and pipeline statistics are not
/// run on the host GPU; their results are plausible values, not measured
/// ones (time spans come out as the submission's length). The title
/// resolves none of them.
/// Checked alignment and bounds test for `ResolveQueryData`:
/// `AlignedDestinationBufferOffset` must be 8-byte aligned and
/// `offset + count * elem_bytes <= size`.
fn resolve_range_fits(offset: u64, count: u64, elem_bytes: u64, size: u64) -> bool {
    if !offset.is_multiple_of(8) {
        return false;
    }
    count
        .checked_mul(elem_bytes)
        .and_then(|total| offset.checked_add(total))
        .is_some_and(|end| end <= size)
}

extern "system" fn resolve_queries(
    this: This,
    heap: This,
    kind: u32,
    first: u32,
    count: u32,
    buffer: This,
    offset: u64,
) {
    let _zone = vx_tracy::zone_fine!("list: resolve queries");
    use crate::query::{BINARY_OCCLUSION as BINARY, OCCLUSION, PIPELINE_STATISTICS, TIMESTAMP};
    let Some((data, size)) = crate::resource::buffer_bytes(buffer) else {
        return;
    };
    if let Some((answers, at)) = crate::query::resolved(heap, kind, first, count) {
        if !resolve_range_fits(offset, at.len() as u64, 8, size) {
            return;
        }
        if let Some(list) = recording_host(this) {
            list.queries().hold(answers);
        }
        for (i, &from) in at.iter().enumerate() {
            // SAFETY: inside the buffer, checked above.
            let to = unsafe { data.add((offset + i as u64 * 8) as usize) };
            defer_write(this, to as u64, Written::Answer(from), 8);
        }
        return;
    }
    let (what, bytes) = match kind {
        OCCLUSION => (Written::Value(1 << 20), 8),
        BINARY => (Written::Value(1), 8),
        TIMESTAMP => (Written::GpuTimestamp, 8),
        PIPELINE_STATISTICS => (Written::Value(0), 88),
        _ => (Written::Value(0), 16),
    };
    if !resolve_range_fits(offset, u64::from(count), bytes, size) {
        return;
    }
    for i in 0..u64::from(count) {
        // Wider results are written as 8-byte pieces.
        for piece in 0..bytes / 8 {
            // SAFETY: inside the buffer, checked above.
            let at = unsafe { data.add((offset + i * bytes + piece * 8) as usize) };
            let what = if piece == 0 { what } else { Written::Value(0) };
            defer_write(this, at as u64, what, 8);
        }
    }
}

/// IUnknown 3, object 4, device child 1, allocator 2.
static ALLOCATOR_FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<ALLOCATOR, 24>());
    f[0] = allocator_query as *const ();
    f[2] = allocator_release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    f[8] = allocator_reset as *const (); // 0x40
    f[9] = object::ignore as *const (); // 0x48 allocation callback
    Table(f)
};

extern "system" fn set_pipeline(this: This, pipeline: This) {
    let _zone = vx_tracy::zone_fine!("list: set pipeline");
    crate::pipeline::bound(pipeline);
    // Asked for now, not at the first draw: one list's missing pipelines
    // are made together (`REVIVE_PIPELINE_ASK_AHEAD`; never waits).
    crate::pipeline::ask_ahead(pipeline);
    with_state(this, |_, state| state.set_pipeline(pipeline));
}

/// Pipeline syncs `(flags, control, address, size)`: the cache
/// write-back or invalidate (vt+0x418 on newer lists) and the wait for
/// earlier work (vt+0x420) of the title's setup lists, and one cache action
/// a list after a texture is created.
/// The title orders no shader write before a read with a sync (it
/// uses barriers). The cache action records nothing (the host's barriers
/// make memory visible).
extern "system" fn sync_cache(this: This, flags: u32, control: u32, _address: u64, _size: u64) {
    if let Some(list) = recording_host(this) {
        list.note_list_barrier(false);
        #[cfg(feature = "diagnostics")]
        crate::barriers::sync_seen(list, true, flags, control, "nothing recorded");
    }
    let _ = (flags, control);
}

/// The wait for earlier work of the pipeline syncs ([`sync_cache`]): a
/// global barrier ALL / COMMON to ALL / COMMON (`crate::barriers::sync_wait`).
extern "system" fn sync_wait(this: This, flags: u32, control: u32, _address: u64, _size: u64) {
    if !this.is_null() {
        // SAFETY: a pipeline sync is recorded by the exclusive recorder.
        let list = unsafe { recording(this) };
        list.syncs = list.syncs.wrapping_add(1);
    }
    if let Some(list) = recording_host(this) {
        #[cfg(feature = "diagnostics")]
        crate::barriers::sync_seen(list, false, flags, control, "a global barrier ALL>ALL access COMMON>COMMON");
        crate::barriers::sync_wait(list);
        #[cfg(feature = "diagnostics")]
        crate::barriers::title_ordered_indirect(list);
    }
    let _ = (this, flags, control);
}

/// Reset with console flags `(allocator, pipeline, flags)`; the flags only
/// tune the console's command memory.
extern "system" fn reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    reset(this, allocator, pipeline)
}

/// Newer lists' 0x4a0 `(size, alignment) -> pointer`: memory the list
/// owns until it is reset, which the CPU writes and the GPU reads at the
/// same address; null on failure. The title's BVH builder puts
/// its instance descriptions and its per-geometry records there and binds
/// them as root views (and wrote through our old `E_NOTIMPL` as a
/// pointer). The block is ours, from our heap: the list's state is told
/// its range, and a root view bound inside it takes the block's bytes
/// (`crate::draw::State::upload_block`).
extern "system" fn allocate_upload(this: This, size: u32, alignment: u32) -> *mut u8 {
    let _zone = vx_tracy::zone_fine!("list: allocate upload");
    // (both 32 bits wide: the upper halves of their registers are not the title's)
    let (size, align) = (u64::from(size), (alignment as usize).max(16));
    let Some(len) = usize::try_from(size).ok().and_then(|s| s.checked_add(align)) else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let mut block = vec![0u8; len];
    let start = block.as_mut_ptr();
    // SAFETY: the offset is below `align`, so `size` bytes fit after it.
    let at = unsafe { start.add(start.align_offset(align)) };
    // The title may request an upload even on a closed list.
    let mut list = locked_recording(this);
    // Moving the vector keeps its heap block where it is.
    list.uploads.push(block);
    with_back_state(&mut list, |_, s| s.upload_block(at as u64, size));
    at
}

/// Draw state the host has no use for (root signatures: ours come with
/// the pipeline; depth order and shading rate hints): any arguments,
/// nothing returned.
extern "system" fn ignored_state(_: This) {}

/// The title's draw state (decision 0007, step 3), kept for its draws or
/// set on the host list at once. Without a host GPU these do nothing.
mod state {
    use super::{This, with_state};
    use crate::draw::{IndexView, VertexView};
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

    /// `count` items at `items`, or none.
    pub(super) fn items<'a, T>(items: *const T, count: u32) -> &'a [T] {
        if items.is_null() || count == 0 {
            return &[];
        }
        // SAFETY: the title passes `count` items.
        unsafe { std::slice::from_raw_parts(items, count as usize) }
    }

    pub(super) extern "system" fn topology(this: This, topology: u32) {
        with_state(this, |list, s| s.set_topology(list, topology));
    }
    pub(super) extern "system" fn viewports(
        this: This,
        count: u32,
        viewports: *const D3D12_VIEWPORT,
    ) {
        // (Through the draw state, which keeps them for the host list
        // that continues this one after a cut: `State::replay`.)
        with_state(this, |list, s| s.set_viewports(list, items(viewports, count)));
    }
    pub(super) extern "system" fn scissors(this: This, count: u32, rects: *const RECT) {
        with_state(this, |list, s| s.set_scissors(list, items(rects, count)));
    }
    pub(super) extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
        with_state(this, |list, s| {
            // SAFETY: the title passes four floats or null.
            s.set_blend_factor(list, unsafe { factor.as_ref() })
        });
    }
    pub(super) extern "system" fn stencil_ref(this: This, reference: u32) {
        with_state(this, |list, s| s.set_stencil_ref(list, reference));
    }
    pub(super) extern "system" fn depth_bounds(this: This, min: f32, max: f32) {
        with_state(this, |list, s| s.set_depth_bounds(list, min, max));
    }
    pub(super) extern "system" fn quad_mask(this: This, mask: u64) {
        with_state(this, |_, s| s.set_quad_mask(mask));
    }
    pub(super) extern "system" fn heaps(this: This, count: u32, heaps: *const This) {
        with_state(this, |_, s| s.set_heaps(items(heaps, count)));
    }
    pub(super) extern "system" fn compute_table(this: This, slot: u32, handle: u64) {
        let _zone = vx_tracy::zone_fine!("list: table");
        with_state(this, |_, s| s.set_table(true, slot, handle));
    }
    pub(super) extern "system" fn graphics_table(this: This, slot: u32, handle: u64) {
        let _zone = vx_tracy::zone_fine!("list: table");
        with_state(this, |_, s| s.set_table(false, slot, handle));
    }
    pub(super) extern "system" fn compute_constant(this: This, slot: u32, value: u32, offset: u32) {
        with_state(this, |_, s| s.set_constants(true, slot, &[value], offset));
    }
    pub(super) extern "system" fn graphics_constant(
        this: This,
        slot: u32,
        value: u32,
        offset: u32,
    ) {
        with_state(this, |_, s| s.set_constants(false, slot, &[value], offset));
    }
    pub(super) extern "system" fn compute_constants(
        this: This,
        slot: u32,
        count: u32,
        values: *const u32,
        offset: u32,
    ) {
        let _zone = vx_tracy::zone_fine!("list: constants");
        with_state(this, |_, s| {
            s.set_constants(true, slot, items(values, count), offset)
        });
    }
    pub(super) extern "system" fn graphics_constants(
        this: This,
        slot: u32,
        count: u32,
        values: *const u32,
        offset: u32,
    ) {
        let _zone = vx_tracy::zone_fine!("list: constants");
        with_state(this, |_, s| {
            s.set_constants(false, slot, items(values, count), offset)
        });
    }
    /// Root constant buffer, shader resource and unordered access views.
    pub(super) extern "system" fn compute_view(this: This, slot: u32, address: u64) {
        let _zone = vx_tracy::zone_fine!("list: root view");
        #[cfg(feature = "diagnostics")]
        crate::writers::view(true, slot, address, false);
        with_state(this, |_, s| s.set_view(true, slot, address, 0));
    }
    pub(super) extern "system" fn graphics_view(this: This, slot: u32, address: u64) {
        let _zone = vx_tracy::zone_fine!("list: root view");
        #[cfg(feature = "diagnostics")]
        crate::writers::view(false, slot, address, false);
        with_state(this, |_, s| s.set_view(false, slot, address, 0));
    }
    /// The size the engine's setter stored for a root view bound now on
    /// this thread (`crate::rootsize::bound`; 0: none, and always 0 on a
    /// build without the hooks): it goes with the view to the draws that
    /// use it. Diagnostics: the bind is counted, and with
    /// `REVIVE_WRITERS=1` its binder noted, apart if the hooks are in and
    /// gave no size.
    pub(super) fn root_size(compute: bool, uav: bool, slot: u32, address: u64) -> u64 {
        let size = crate::rootsize::bound(compute, uav, slot, address);
        #[cfg(feature = "diagnostics")]
        {
            let sizeless = crate::rootsize::is_hooked() && address != 0 && size.is_none();
            crate::writers::view(compute, slot, address, sizeless);
        }
        size.unwrap_or(0)
    }
    /// Root shader resource and unordered access views have entries of
    /// their own: bound as the views above, with the size the engine has
    /// for a shader resource view (`crate::rootsize`).
    pub(super) extern "system" fn compute_srv(this: This, slot: u32, address: u64) {
        let _zone = vx_tracy::zone_fine!("list: root view");
        let size = root_size(true, false, slot, address);
        with_state(this, |_, s| s.set_view(true, slot, address, size));
    }
    pub(super) extern "system" fn graphics_srv(this: This, slot: u32, address: u64) {
        let _zone = vx_tracy::zone_fine!("list: root view");
        let size = root_size(false, false, slot, address);
        with_state(this, |_, s| s.set_view(false, slot, address, size));
    }
    pub(super) extern "system" fn compute_uav(this: This, slot: u32, address: u64) {
        let _zone = vx_tracy::zone_fine!("list: root view");
        let size = root_size(true, true, slot, address);
        with_state(this, |_, s| s.set_view(true, slot, address, size));
    }
    pub(super) extern "system" fn graphics_uav(this: This, slot: u32, address: u64) {
        let _zone = vx_tracy::zone_fine!("list: root view");
        let size = root_size(false, true, slot, address);
        with_state(this, |_, s| s.set_view(false, slot, address, size));
    }
    pub(super) extern "system" fn index_buffer(this: This, view: *const IndexView) {
        let _zone = vx_tracy::zone_fine!("list: index buffer");
        // SAFETY: the title passes a view or null.
        with_state(this, |_, s| s.set_index_buffer(unsafe { view.as_ref() }));
    }
    pub(super) extern "system" fn vertex_buffers(
        this: This,
        start: u32,
        count: u32,
        views: *const VertexView,
    ) {
        let _zone = vx_tracy::zone_fine!("list: vertex buffers");
        with_state(this, |_, s| {
            if views.is_null() {
                s.clear_vertex_buffers(start, count);
            } else {
                s.set_vertex_buffers(start, items(views, count));
            }
        });
    }
    /// `(count, handles, one range, depth)`: with one range, the handles
    /// follow the first at the render target view size (128 bytes).
    pub(super) extern "system" fn targets(
        this: This,
        count: u32,
        handles: *const u64,
        one_range: i32,
        depth: *const u64,
    ) {
        let _zone = vx_tracy::zone_fine!("list: targets");
        // A copy of the handles, on the stack up to the eight targets a
        // list sets at most.
        let mut fixed = [0u64; 8];
        let more: Vec<u64>;
        let handles: &[u64] = if one_range != 0 && !handles.is_null() {
            // SAFETY: the title passes the first handle.
            let first = unsafe { *handles };
            match fixed.get_mut(..count as usize) {
                Some(fixed) => {
                    for (i, h) in fixed.iter_mut().enumerate() {
                        *h = first + 128 * i as u64;
                    }
                    fixed
                }
                None => {
                    more = (0..u64::from(count)).map(|i| first + 128 * i).collect();
                    &more
                }
            }
        } else {
            let given = items(handles, count);
            match fixed.get_mut(..given.len()) {
                Some(fixed) => {
                    fixed.copy_from_slice(given);
                    fixed
                }
                None => {
                    more = given.to_vec();
                    &more
                }
            }
        };
        // SAFETY: the title passes a handle or null.
        let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
        with_state(this, |list, s| s.set_targets(list, handles, depth));
    }
    pub(super) extern "system" fn draw(
        this: This,
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    ) {
        let _zone = vx_tracy::zone_fine!("list: draw");
        super::count_draw();
        with_state(this, |list, s| {
            s.draw(list, vertices, instances, first, first_instance)
        });
    }
    pub(super) extern "system" fn dispatch(this: This, x: u32, y: u32, z: u32) {
        let _zone = vx_tracy::zone_fine!("list: dispatch");
        super::count_dispatch();
        with_state(this, |list, s| s.dispatch(list, x, y, z, false));
    }
    /// `DispatchX`; `threads`: x, y and z count threads.
    pub(super) fn dispatch_x(this: This, x: u32, y: u32, z: u32, threads: bool) {
        super::count_dispatch();
        with_state(this, |list, s| s.dispatch(list, x, y, z, threads));
    }
    /// `DispatchMesh(x, y, z)` (the PC method of List6); the title's mesh
    /// programs take `x` groups only.
    pub(super) extern "system" fn dispatch_mesh(this: This, x: u32, y: u32, z: u32) {
        let _zone = vx_tracy::zone_fine!("list: mesh dispatch");
        super::count_draw();
        if y * z != 1 {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(x, y, z, "mesh dispatches: one with y or z groups; only x is run (said once)"));
        }
        with_state(this, |list, s| s.dispatch_mesh(list, x));
    }
    /// `DispatchMeshX(x, flags, indirect arguments, payload)`.
    /// shortcut: dispatches whose group count is in GPU memory (indirect)
    /// are dropped; make them ExecuteIndirect when the title uses them.
    pub(super) extern "system" fn dispatch_mesh_x(
        this: This,
        x: u32,
        _flags: u64,
        indirect: u64,
        _payload: u64,
    ) {
        let _zone = vx_tracy::zone_fine!("list: mesh dispatch");
        super::count_draw();
        if indirect != 0 {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("mesh dispatches: an indirect one dropped (said once)"));
            return;
        }
        with_state(this, |list, s| s.dispatch_mesh(list, x));
    }
    pub(super) extern "system" fn draw_indexed(
        this: This,
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    ) {
        let _zone = vx_tracy::zone_fine!("list: draw");
        super::count_draw();
        with_state(this, |list, s| {
            s.draw_indexed(list, indices, instances, first, base, first_instance)
        });
    }
}

/// Publish once per translated chunk, including an early exit or unwind.
#[derive(Default)]
struct ChunkCounts {
    draws: u64,
    dispatches: u64,
}

impl Drop for ChunkCounts {
    #[inline]
    fn drop(&mut self) {
        count_draws(self.draws);
        count_dispatches(self.dispatches);
    }
}

/// Cache-line-padded per-thread counter shards so concurrent recording and
/// `vx-list-*` translator threads never ping-pong a shared cache line on
/// every draw or dispatch (`larpcity/larp#6453`, GPL-3.0-or-later).
const LIST_COUNTER_SHARDS: usize = 16;

#[repr(align(128))]
struct ListCounterShard {
    draws: std::sync::atomic::AtomicU64,
    dispatches: std::sync::atomic::AtomicU64,
}

impl ListCounterShard {
    const fn new() -> Self {
        Self {
            draws: std::sync::atomic::AtomicU64::new(0),
            dispatches: std::sync::atomic::AtomicU64::new(0),
        }
    }
}

static LIST_COUNTERS: [ListCounterShard; LIST_COUNTER_SHARDS] =
    [const { ListCounterShard::new() }; LIST_COUNTER_SHARDS];

#[inline]
fn my_list_counter_shard() -> &'static ListCounterShard {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    thread_local! {
        static IDX: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    }
    let idx = IDX.with(|c| {
        let mut v = c.get();
        if v == usize::MAX {
            v = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) & (LIST_COUNTER_SHARDS - 1);
            c.set(v);
        }
        v
    });
    &LIST_COUNTERS[idx]
}

#[inline]
fn count_draws(n: u64) {
    if n == 0 {
        return;
    }
    my_list_counter_shard().draws.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
    if crate::cardzones::times() {
        for _ in 0..n {
            crate::framewaits::happened(crate::framewaits::Then::Draw);
        }
    }
}

#[inline]
fn count_draw() {
    count_draws(1);
}

#[inline]
fn count_dispatches(n: u64) {
    if n == 0 {
        return;
    }
    my_list_counter_shard().dispatches.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
}

#[inline]
fn count_dispatch() {
    count_dispatches(1);
}

/// The byte range read by the supported single-argument host signatures.
/// Padded records are allowed, but each record must contain its argument and
/// stay 4-byte aligned.
fn indirect_record_bytes(args: &[[u32; 4]], stride: u32, max: u32) -> Option<u64> {
    let [[kind, ..]] = args else {
        return None;
    };
    let minimum = match *kind {
        0 => 16,            // draw
        1 => 20,            // indexed draw
        2 | 10 | 105 => 12, // dispatch, mesh, single-pass dispatch
        _ => return None,
    };
    (max != 0 && stride >= minimum && stride.is_multiple_of(4))
        .then(|| u64::from(stride) * u64::from(max))
}

/// Validates an indirect arguments or count buffer offset and byte extent
/// against the buffer's own size without integer overflow.
fn indirect_buffer_address(base: u64, width: u64, offset: u64, bytes: u64) -> Option<u64> {
    if bytes == 0 || !offset.is_multiple_of(4) || offset.checked_add(bytes)? > width {
        return None;
    }
    let address = base.checked_add(offset)?;
    address.checked_add(bytes)?;
    Some(address)
}

/// Resolves a single-argument `ExecuteIndirect` signature and buffer extents
/// without side effects or drop counters, for `thin` render-pass lookahead.
pub(super) fn resolve_indirect_call(
    signature: This,
    max: u32,
    arguments: This,
    offset: u64,
    count: This,
    count_offset: u64,
) -> Option<((u32, u32, u32), u64, Option<u64>)> {
    let (stride, args) = crate::signature::layout(signature)?;
    let bytes = indirect_record_bytes(args, stride, max)?;
    let (p, width) = crate::resource::buffer_bytes(arguments)?;
    let address = indirect_buffer_address(p as u64, width, offset, bytes)?;
    let counter = if count.is_null() {
        None
    } else {
        let (cp, cwidth) = crate::resource::buffer_bytes(count)?;
        Some(indirect_buffer_address(cp as u64, cwidth, count_offset, 4)?)
    };
    let [[kind, ..]] = args else {
        return None;
    };
    const DISPATCH: u32 = 2;
    const DISPATCH_SINGLE: u32 = 105;
    let kind = if *kind == DISPATCH_SINGLE { DISPATCH } else { *kind };
    Some(((kind, stride, max), address, counter))
}

/// Shared body of [`execute_indirect`] and the hoisted translator path in
/// [`thin`] (ported from `skuza-oss/vodka#438`, GPL-3.0-or-later).
#[allow(clippy::too_many_arguments)]
pub(super) fn execute_indirect_with(
    signature: This,
    max: u32,
    arguments: This,
    offset: u64,
    count: This,
    count_offset: u64,
    run_draw: impl FnOnce((u32, u32, u32), u64, Option<u64>) -> bool,
) {
    let Some((stride, args)) = crate::signature::layout(signature) else {
        return;
    };
    let address = indirect_record_bytes(args, stride, max).and_then(|bytes| {
        crate::resource::buffer_bytes(arguments)
            .and_then(|(p, width)| indirect_buffer_address(p as u64, width, offset, bytes))
    });
    let counter = crate::resource::buffer_bytes(count)
        .and_then(|(p, width)| indirect_buffer_address(p as u64, width, count_offset, 4));
    let mut ran = false;
    if let ([[kind, ..]], Some(address)) = (args, address)
        && (count.is_null() || counter.is_some())
    {
        const DISPATCH: u32 = 2;
        const DISPATCH_SINGLE: u32 = 105;
        let kind = if *kind == DISPATCH_SINGLE { DISPATCH } else { *kind };
        ran = run_draw((kind, stride, max), address, counter);
    } else {
        #[cfg(feature = "diagnostics")]
        crate::pipeline::note_why(format!(
            "indirect signature {args:?}: arguments in a buffer {}, count in a buffer {}",
            address.is_some(),
            count.is_null() || counter.is_some()
        ));
    }
    if ran {
        return;
    }
    INDIRECT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    static SEEN: parking_lot::Mutex<Vec<usize>> = parking_lot::Mutex::new(Vec::new());
    let mut seen = SEEN.lock();
    if !seen.contains(&(signature as usize)) {
        seen.push(signature as usize);
        tracing::warn!(
            stride,
            ?args,
            max,
            address = ?address.map(|a| format!("{a:#x}")),
            counted = !count.is_null(),
            "indirect execution: dropped (said once per signature)"
        );
    }
}

/// `ExecuteIndirect(signature, max count, arguments, offset, count buffer,
/// offset)`. The title's signatures (title+0x2479466)
/// hold one argument each: draw (stride 16), indexed draw (20), dispatch
/// (12), mesh dispatch (12), and the console's single-pass dispatch, type
/// 105 (stride 12: the three group counts; its flags live in the
/// signature, the title passes none), run as a plain dispatch. They run
/// through the host's indirect execution (`State::execute_indirect`).
/// shortcut: signatures that change root arguments are dropped (logged
/// once per signature).
extern "system" fn execute_indirect(
    this: This,
    signature: This,
    max: u32,
    arguments: This,
    offset: u64,
    count: This,
    count_offset: u64,
) {
    let _zone = vx_tracy::zone_fine!("list: ExecuteIndirect");
    if max == 0 {
        return;
    }
    count_draw();
    execute_indirect_with(signature, max, arguments, offset, count, count_offset, |spec, address, counter| {
        const DISPATCH: u32 = 2;
        let mut ran = false;
        with_state(this, |list, s| {
            ran = s.execute_indirect(list, spec, address, counter);
            if spec.0 != DISPATCH {
                s.queried(list, ran);
            }
        });
        ran
    });
}

/// Indirect executions dropped since the last call.
pub(crate) fn take_indirect() -> u64 {
    INDIRECT.swap(0, std::sync::atomic::Ordering::Relaxed)
}
static INDIRECT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Draws (any kind, mesh and indirect included) and compute dispatches
/// recorded since the last call.
pub(crate) fn take_counts() -> (u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    let (mut draws, mut dispatches) = (0u64, 0u64);
    for shard in &LIST_COUNTERS {
        draws += shard.draws.swap(0, Relaxed);
        dispatches += shard.dispatches.swap(0, Relaxed);
    }
    (draws, dispatches)
}

/// A GPU wait for a memory value: the list's commands after it run when
/// the value at `address` compares as asked with `reference`. Only
/// 32-bit waits mask the observed word.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ValueWait {
    address: u64,
    comparison: u32,
    reference: u64,
    mask: Option<u32>,
}

impl ValueWait {
    /// Whether the memory holds what is waited for now.
    /// shortcut: the comparison codes are taken to be the comparison
    /// functions' (1 never .. 8 always, value against reference); one not
    /// known counts as met, and so does memory that is not mapped.
    ///
    /// The value is read through the kernel, which reports memory that is
    /// not there instead of faulting (as the copies of title memory are
    /// read, `crate::host::copy_mapped`). Asking Windows first whether the
    /// memory is committed (`VirtualQuery`) walks the page tables to the
    /// end of the region: the title keeps these values in a 1.1 GB
    /// allocation (0xd00000000), where one question took about 8 ms, and a
    /// queue asks at every submission and every signal, for each queue that
    /// stands at a wait (the title has five queues). That was
    /// 1.0-2.2 s of every cutscene frame on the thread that submits (several
    /// runs: "between its submissions ... kernel"; 47 of 110 looks at
    /// that thread in one run found it in this question).
    pub(crate) fn met(&self) -> bool {
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        let met = self.holds();
        #[cfg(feature = "diagnostics")]
        {
            use crate::copystat::{C, add};
            add(C::WaitChecks, 1);
            add(C::WaitCheckNs, started.elapsed().as_nanos() as u64);
        }
        met
    }

    fn holds(&self) -> bool {
        let (address, bytes) = self.place();
        if address == 0 {
            return true;
        }
        // The low `bytes` bytes; the rest stays zero.
        let mut raw = [0u8; 8];
        if !crate::host::read_into(address as *const u8, &mut raw[..bytes]) {
            return true;
        }
        self.holds_for(u64::from_le_bytes(raw))
    }

    /// The raw value at the address now, if the memory is there: for the
    /// stall report.
    pub(crate) fn now(&self) -> Option<u64> {
        let (address, bytes) = self.place();
        let mut raw = [0u8; 8];
        (address != 0 && crate::host::read_into(address as *const u8, &mut raw[..bytes]))
            .then(|| u64::from_le_bytes(raw))
    }

    /// Where the value waited for is: address and bytes.
    pub(crate) fn place(&self) -> (usize, usize) {
        (self.address as usize, if self.mask.is_some() { 4 } else { 8 })
    }

    /// Whether the wait is met with `value` at its address.
    pub(crate) fn holds_for(&self, value: u64) -> bool {
        let value = self.mask.map_or(value, |mask| u64::from(value as u32 & mask));
        let reference = self.reference;
        match self.comparison {
            1 => false,
            2 => value < reference,
            3 => value == reference,
            4 => value <= reference,
            5 => value > reference,
            6 => value != reference,
            7 => value >= reference,
            _ => true,
        }
    }
}

fn wait_for(this: This, address: u64, comparison: u32, reference: u64, mask: Option<u32>) {
    let _zone = vx_tracy::zone_fine!("list: wait for a memory value");
    let wait = ValueWait {
        address,
        comparison,
        reference,
        mask,
    };
    static SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 12 {
        tracing::debug!(
            address = format_args!("{address:#x}"),
            comparison,
            reference,
            ?mask,
            met = wait.met(),
            "command lists: a list waits for a memory value"
        );
    }
    #[cfg(feature = "diagnostics")]
    if let Some(host) = recording_host(this) {
        crate::capture::op(std::ptr::from_ref(host) as usize, || {
            format!(
                "WAIT VALUE at {address:#x} comparison {comparison} reference {reference:#x} mask {mask:#x?} met {}",
                wait.met()
            )
        });
    }
    // The list is cut here, and the wait stands before what follows.
    cut(this, wait);
}
extern "system" fn wait_value(
    this: This,
    address: u64,
    comparison: u32,
    reference: u32,
    mask: u32,
    _flags: u32,
) {
    wait_for(this, address, comparison, u64::from(reference), Some(mask));
}
extern "system" fn wait_value64(
    this: This,
    address: u64,
    comparison: u32,
    reference: u64,
    _flags: u32,
) {
    wait_for(this, address, comparison, reference, None);
}

/// The enhanced barriers `(group count, groups)`: the title's barrier
/// groups, PC `D3D12_BARRIER_GROUP`s of buffer and texture barriers,
/// passed to the host: the buffer barriers as global barriers with their
/// syncs and accesses, the texture barriers on the textures' host copies,
/// which are in the layouts the title states (`crate::barriers`).
extern "system" fn barrier_groups(this: This, count: u32, groups: *const u8) {
    let _zone = vx_tracy::zone_fine!("list: barrier groups");
    // Diagnostics: counted.
    #[cfg(feature = "diagnostics")]
    if count > 0 {
        crate::copystat::add(crate::copystat::C::WaitsForGroups, 1);
    }
    if count > 0
        && let Some(list) = recording_host(this)
    {
        let _orders = crate::barriers::title_groups(list, count, groups);
        #[cfg(feature = "diagnostics")]
        if _orders {
            crate::barriers::title_ordered_indirect(list);
        }
    }
}

/// The bottom-of-pipe value writes `(address, value, flush, flags)`, 32 and
/// 64 bits: made when the work recorded before them has run. Flag 1 writes
/// the GPU timestamp instead (64-bit form), flag 2 the system timestamp.
///
/// A value write into memory a value wait has named ends its host list
/// there ([`end_at_write`]): a queue waiting for it goes on when the work
/// recorded before it has run. Every write is stored in title memory when
/// its flight has run, later than its place and never earlier; for the
/// others that is all there is, which none of their readers can tell: no
/// queue waits for them, and the title's CPU reads them without a fence
/// (the clocks a few frames later for its frame statistics, the
/// watchdog's location markers at a crash).
extern "system" fn write32(this: This, address: u64, value: u32, _flush: u32, _flags: u32) {
    crate::queues::write(crate::queues::WRITE_VALUE32);
    value_written(this, address, u64::from(value));
    write_value(this, address, Written::Value(u64::from(value)), 4);
}
extern "system" fn write64(this: This, address: u64, value: u64, _flush: u32, flags: u32) {
    const GPU_TIMESTAMP: u32 = 1;
    const SYSTEM_TIMESTAMP: u32 = 2;
    let what = match flags {
        GPU_TIMESTAMP => Written::GpuTimestamp,
        SYSTEM_TIMESTAMP => Written::SystemTimestamp,
        _ => Written::Value(value),
    };
    crate::queues::write(match what {
        Written::GpuTimestamp => crate::queues::WRITE_GPU_CLOCK,
        Written::SystemTimestamp => crate::queues::WRITE_SYSTEM_CLOCK,
        _ => crate::queues::WRITE_VALUE64,
    });
    if let Written::Value(value) = what {
        value_written(this, address, value);
        write_value(this, address, what, 8);
    } else {
        defer_write(this, address, what, 8);
    }
}

/// A bottom-of-pipe value write: at its place if a value wait has named
/// its memory ([`end_at_write`]), else when its flight has run. Only where
/// submissions are sent ahead (`crate::host::late`): a submission that
/// runs at once has nothing in the air for a queue to wait behind.
fn write_value(this: This, address: u64, what: Written, bytes: usize) {
    if address != 0 && crate::host::late() && recording_host(this).is_some() && waited(address, bytes) {
        crate::queues::write(crate::queues::WRITE_WAITED);
        end_at_write(this, address, what, bytes);
        return;
    }
    defer_write(this, address, what, bytes);
}

/// The title wrote a value at the bottom of the pipe (not a timestamp, not
/// a query result): listed (diagnostics).
fn value_written(this: This, address: u64, value: u64) {
    let _zone = vx_tracy::zone_fine!("list: write a value");
    if address == 0 || this.is_null() {
        return;
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = value;
    #[cfg(feature = "diagnostics")]
    if let Some(host) = recording_host(this) {
        crate::capture::op(std::ptr::from_ref(host) as usize, || {
            format!("WRITE VALUE at {address:#x} value {value:#x}")
        });
    }
}

fn defer_write(this: This, address: u64, what: Written, bytes: usize) {
    if address == 0 {
        return;
    }
    if let Some(list) = recording_host(this) {
        defer_write_on(list, address, what, bytes);
        return;
    }
    let _ = this;
    // Without a host GPU nothing runs later: write now.
    what.write(address as *mut u8, bytes);
}

/// [`defer_write`] into host list `list`.
fn defer_write_on(list: &crate::host::HostList, address: u64, what: Written, bytes: usize) {
    // At a piece's address (`crate::pieces`): not memory; refused (counted).
    if crate::pieces::holds(address, bytes as u64) {
        crate::pieces::refused(crate::pieces::Refused::ListWrite, address, bytes as u64);
        return;
    }
    // Into a buffer object of `crate::bufobj`'s class: it leaves the
    // class (the write lands in title memory).
    crate::bufobj::destination(address as usize, bytes);
    // Into memory the GPU owns: its host copy does not see it (said
    // once, counted).
    if crate::regions::touches_owned(address as usize, bytes) {
        crate::regions::refused(crate::regions::Refused::Write, address as usize, bytes);
    }
    list.defer_write(address as *mut u8, what, bytes);
}

fn replay_open_pix_if(list: &List, host: &crate::host::HostList, forward: bool) {
    if !forward {
        return;
    }
    for name in &list
        .open_events
        .lock()
        .names
    {
        host.pix_begin_event(name);
    }
}

fn apply_pix_marker(this: This, marker: crate::pix::DecodedMarker) {
    apply_pix_marker_if(this, marker, crate::pix::forward_enabled());
}

fn apply_pix_marker_if(this: This, marker: crate::pix::DecodedMarker, forward: bool) {
    crate::pix::log_marker("list", &marker);
    if !forward || this.is_null() {
        return;
    }
    // SAFETY: `this` is non-null and points to one of our live `List`s.
    let list = unsafe { &*this.cast::<List>() };
    // SAFETY: PIX markers are recorded by the exclusive recorder.
    let Some(host) = (unsafe { recording(this) }).host.as_deref().map(std::ops::Deref::deref) else {
        return;
    };
    match marker.kind {
        crate::pix::EventKind::SetMarker => host.pix_set_marker(&marker.name),
        crate::pix::EventKind::BeginEvent => {
            let mut open = list.open_events.lock();
            if open.names.len() >= crate::pix::MAX_LIST_EVENT_DEPTH {
                open.overflow = open.overflow.saturating_add(1);
                return;
            }
            host.pix_begin_event(&marker.name);
            open.names.push(marker.name);
        }
        crate::pix::EventKind::EndEvent => {
            let mut open = list.open_events.lock();
            if open.overflow > 0 {
                open.overflow -= 1;
                return;
            }
            if open.names.pop().is_some() {
                host.pix_end_event();
            }
        }
    }
}

extern "system" fn set_marker(
    this: This,
    metadata: u32,
    data: *const std::ffi::c_void,
    size: u32,
) {
    // SAFETY: caller passes `data` readable for `size` bytes (or null/0) while recording.
    if let Some(decoded) = unsafe {
        crate::pix::decode_marker_ptr(crate::pix::EventKind::SetMarker, metadata, data, size)
    } {
        apply_pix_marker(this, decoded);
    }
}

extern "system" fn begin_event(
    this: This,
    metadata: u32,
    data: *const std::ffi::c_void,
    size: u32,
) {
    // SAFETY: caller passes `data` readable for `size` bytes (or null/0) while recording.
    if let Some(decoded) = unsafe {
        crate::pix::decode_marker_ptr(crate::pix::EventKind::BeginEvent, metadata, data, size)
    } {
        apply_pix_marker(this, decoded);
    }
}

extern "system" fn end_event(this: This) {
    if crate::pix::enabled() {
        apply_pix_marker(this, crate::pix::DecodedMarker::end_event());
    }
}

extern "system" fn insert_gpu_marker(
    this: This,
    opcode: u8,
    data: *const std::ffi::c_void,
    size: u32,
) {
    // SAFETY: caller passes `data` readable for `size` bytes (or null/0) while recording.
    if let Some(decoded) = unsafe { crate::pix::decode_gpu_marker_ptr(opcode, data, size) } {
        apply_pix_marker(this, decoded);
    }
}

extern "system" fn insert_timing_marker(_this: This, opcode: u8) {
    if crate::pix::enabled() {
        crate::pix::log_timing_marker("list", opcode);
    }
}

/// The list methods by their slot in older titles' lists (the 2020-era
/// layout): IUnknown 3, object 4, device child 1, list 1, graphics list 96
/// (59 as on PC, then console ones), then versions 1-6 (6 + 1 + 1 + 11 + 3
/// + 13): 140 slots.
const METHODS: [(usize, *const ()); 55] = [
    (0, list_query as *const ()),
    (2, list_release as *const ()),
    (7, object::parent_device as *const ()),      // 0x38
    (8, list_type as *const ()),                  // 0x40
    (9, close as *const ()),                      // 0x48
    (10, reset as *const ()),                     // 0x50
    (12, state::draw as *const ()),               // 0x60 instanced
    (13, state::draw_indexed as *const ()),       // 0x68 indexed
    (14, state::dispatch as *const ()),           // 0x70
    (15, copy_buffer_region as *const ()),        // 0x78
    (16, copy_texture_region as *const ()),       // 0x80
    (17, copy_resource as *const ()),             // 0x88
    (19, resolve as *const ()),                   // 0x98
    (20, state::topology as *const ()),           // 0xa0
    (21, state::viewports as *const ()),          // 0xa8
    (22, state::scissors as *const ()),           // 0xb0
    (23, state::blend_factor as *const ()),       // 0xb8
    (24, state::stencil_ref as *const ()),        // 0xc0
    (25, set_pipeline as *const ()),              // 0xc8
    (26, barrier as *const ()),                   // 0xd0
    (32, state::heaps as *const ()),              // 0x100
    (33, ignored_state as *const ()),             // 0x108 compute root signature
    (34, ignored_state as *const ()),             // 0x110 graphics root signature
    (35, state::compute_table as *const ()),      // 0x118
    (36, state::graphics_table as *const ()),     // 0x120
    (37, state::compute_constant as *const ()),   // 0x128
    (38, state::graphics_constant as *const ()),  // 0x130
    (39, state::compute_constants as *const ()),  // 0x138
    (40, state::graphics_constants as *const ()), // 0x140
    (41, state::compute_view as *const ()),       // 0x148 CBV
    (42, state::graphics_view as *const ()),      // 0x150 CBV
    (43, state::compute_srv as *const ()),        // 0x158 SRV
    (44, state::graphics_srv as *const ()),       // 0x160 SRV
    (45, state::compute_uav as *const ()),        // 0x168 UAV
    (46, state::graphics_uav as *const ()),       // 0x170 UAV
    (47, state::index_buffer as *const ()),       // 0x178
    (48, state::vertex_buffers as *const ()),     // 0x180
    (50, state::targets as *const ()),            // 0x190
    (51, clear_dsv as *const ()),                 // 0x198
    (52, clear_rtv as *const ()),                 // 0x1a0
    (56, set_marker as *const ()),                // 0x1c0 PIX SetMarker
    (57, begin_event as *const ()),               // 0x1c8 PIX BeginEvent
    (58, end_event as *const ()),                 // 0x1d0 PIX EndEvent
    (59, execute_indirect as *const ()),          // 0x1d8 indirect
    (60, copy_memory as *const ()),               // 0x1e0
    (68, state::depth_bounds as *const ()),       // 0x220 depth bounds
    (69, write32 as *const ()),                   // 0x228
    (70, write64 as *const ()),                   // 0x230
    (71, wait_value as *const ()),                // 0x238, 32 bits
    (72, wait_value64 as *const ()),              // 0x240, 64 bits
    (73, ignored_state as *const ()),             // 0x248 pixel shader depth order
    (83, copy_texture_region_x as *const ()),     // 0x298
    (84, copy_resource_x as *const ()),           // 0x2a0
    (124, ignored_state as *const ()),            // 0x3e0 shading rate
    (127, state::dispatch_mesh as *const ()),     // 0x3f8 mesh dispatch
];
/// The rest of [`METHODS`], kept apart only to stay readable.
const MORE_METHODS: [(usize, *const ()); 9] = [
    (28, begin_query as *const ()),            // 0xe0 BeginQuery
    (29, end_query as *const ()),              // 0xe8 EndQuery
    (30, resolve_queries as *const ()),        // 0xf0
    (78, dispatch_x as *const ()),             // 0x270
    (98, state::dispatch_mesh_x as *const ()), // 0x310
    (99, driver_hint as *const ()),            // 0x318
    // Pipeline syncs, 0x408 and 0x410 (0x418 and 0x420 on newer lists):
    // a cache action, a wait for earlier work.
    (129, sync_cache as *const ()),
    (130, sync_wait as *const ()),
    (137, reset_x as *const ()), // 0x448
];

/// Newer titles' lists (`ID3D12GraphicsCommandList` and
/// `ID3D12XboxDmaCommandList`) insert two PIX/marker methods right after
/// `SetMarker` (56 / 0x1c0), `BeginEvent` (57 / 0x1c8), and `EndEvent`
/// (58 / 0x1d0), and before `ExecuteIndirect`: slot 59 (0x1d8) =
/// `InsertGpuMarker` and slot 60 (0x1e0) = `InsertTimingMarker`. That shifts
/// `ExecuteIndirect` from 0x1d8 (59) to 0x1e8 (61) and every slot from
/// 0x1d8 (`>= 59`) on by `+2`, matching what is inferred from the title's
/// call shapes: `ExecuteIndirect` 0x1e8, bottom-of-pipe writes 0x238/0x240,
/// waits 0x248/0x250, depth bounds 0x230, shading rate 0x3f0/0x400, syncs
/// 0x418/0x420, `ResetX` 0x458 (asserts on failure).
const fn newer_slot(slot: usize) -> usize {
    if slot >= 59 { slot + 2 } else { slot }
}

/// Methods only newer titles' lists have. Slots 59/60 (`0x1d8`/`0x1e0`)
/// are Xbox `InsertGpuMarker` / `InsertTimingMarker`. `0x490` (146): the enhanced barrier
/// `(group count, groups)`, with 16-byte groups `(type, count, barriers)`
/// and 40-byte buffer barriers (title+0x95e0 builds them). `0x470` (142) `(u64)`:
/// the quad sample mask, sixteen bits of sample enables for each pixel of a
/// 2 x 2 quad, in place of the pipeline's sample mask until the next
/// pipeline set; the title sends it from its state flush before a draw, and
/// fades entities and cross-fades levels of detail with it.
/// Kept by the draw state
/// (`crate::draw::State::set_quad_mask`), which draws with a pipeline's
/// variant that kills the pixels it leaves out.
const NEWER_METHODS: [(usize, *const ()); 5] = [
    (59, insert_gpu_marker as *const ()),
    (60, insert_timing_marker as *const ()),
    (142, state::quad_mask as *const ()),
    (146, barrier_groups as *const ()),
    (148, allocate_upload as *const ()),
];

const fn list_table(newer: bool) -> [*const (); 160] {
    let mut f = object::d3d12_object(object::missing_table::<LIST, 160>());
    let mut i = 0;
    while i < METHODS.len() + MORE_METHODS.len() {
        let (slot, method) = if i < METHODS.len() {
            METHODS[i]
        } else {
            MORE_METHODS[i - METHODS.len()]
        };
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    let mut i = 0;
    while newer && i < NEWER_METHODS.len() {
        f[NEWER_METHODS[i].0] = NEWER_METHODS[i].1;
        i += 1;
    }
    f
}

/// Every slot up to the limit exists and logs, for the methods newer
/// titles add.
static LIST_FUNCTIONS: Table<160> = Table(list_table(false));
static NEWER_LIST_FUNCTIONS: Table<160> = Table(list_table(true));
/// Of lists whose calls are written down ([`thin`]).
static THIN_FUNCTIONS: Table<160> = Table(thin::table(false));
static NEWER_THIN_FUNCTIONS: Table<160> = Table(thin::table(true));

mod thin;

/// Configured Windows priority of the list translators, without starting them.
#[allow(dead_code)]
pub fn translator_priority() -> i32 {
    thin::priority()
}

/// Whether title list calls are written down and translated on worker threads
/// (`REVIVE_DEFER_LISTS=1`/`auto`).
pub(crate) fn thin_on() -> bool {
    thin::on()
}

/// A frame the title presented (`REVIVE_DEFER_LISTS=auto` chooses who
/// translates).
pub(crate) fn thin_frame(now: std::time::Instant) {
    thin::frame(now);
}

/// The lists of ours for the title lists of a submission, each translated to
/// its end.
pub(crate) fn thin_submitted(lists: &[This]) -> Vec<This> {
    thin::submitted(lists)
}

/// [`thin_submitted`], giving `send` the lists ahead of the first cut at a
/// memory wait as soon as they are translated (`REVIVE_THIN_PREFIX_SEND`).
pub(crate) fn thin_submitted_prefix(lists: &[This], send: impl FnOnce(&[This])) -> Vec<This> {
    thin::submitted_prefix(lists, send)
}

/// `REVIVE_THIN_PREFIX_SEND` (off by default; `1` on).
pub(crate) fn thin_prefix_send() -> bool {
    thin::prefix_send()
}

/// The time a submission took after [`thin_submitted`].
pub(crate) fn thin_sent(time: std::time::Duration) {
    thin::sent(time);
}

/// Held around the title's rewrite of a global block's table: excludes draws
/// from reading persistent tables written during the rewrite.
pub fn thin_drain() -> Option<impl Sized> {
    thin::drain()
}

/// Held around a draw's reading of persistent table `i` (none unless list
/// calls are written down: `thin`).
pub(crate) fn table_reading(i: u32) -> Option<impl Sized> {
    thin::reading(i)
}

/// Whether this thread is rewriting a global table.
pub(crate) fn tables_rewriting() -> bool {
    thin::rewriting()
}

/// A submission whose prefix may go to the card now
/// (`REVIVE_THIN_PREFIX_SEND`): none while a global table rewrite is under
/// way. Held until its rest is translated.
pub(crate) fn thin_prefix_open() -> Option<ThinOpen> {
    thin::try_open()
}

/// A submission whose prefix went, until its rest is translated
/// ([`thin_prefix_open`]).
pub(crate) use thin::Open as ThinOpen;

/// Persistent table `i` is about to be written (`crate::tablefill`).
pub(crate) fn table_writing(i: u32) {
    thin::table_writing(i);
}

/// The list a submission names in place of title list `this` (with calls
/// written down, the list of ours they are translated into; for what is
/// keyed by the list until its submission, `crate::dlssfg`).
pub(crate) fn submitted_as(this: This) -> This {
    if thin::on() { thin::submitted_as(this) } else { this }
}

#[cfg(test)]
mod wait_tests;

/// Legacy barriers: an aliasing barrier holds both operands or neither, only
/// an unordered access barrier asks for the twin, and null operands stay
/// every resource. After skuza-oss/vodka 0baee1c (GPL-3.0-or-later).
#[cfg(test)]
mod legacy_barrier_tests {
    use super::{Barrier, LegacyOperand, UAV_BARRIER, legacy_barrier};
    use std::sync::Arc;

    #[test]
    fn aliasing_holds_both_operands_or_neither() {
        let (a, b) = (Arc::new(1u8), Arc::new(2u8));
        let weak = [Arc::downgrade(&a), Arc::downgrade(&b)];
        let alias = Barrier { kind: 1, flags: 3, first: Arc::as_ptr(&a).cast(), second: Arc::as_ptr(&b) as u64, last: 7 };
        let mut held: Vec<Arc<u8>> = Vec::new();
        // The second operand has no host side: nothing is held.
        let only_first = |r, _| (r == alias.first).then(|| a.clone());
        assert!(legacy_barrier(&alias, only_first, |o: Arc<u8>| {
            held.push(o);
            std::ptr::null()
        })
        .is_none());
        assert!(held.is_empty());
        assert_eq!(Arc::strong_count(&a), 1);
        let both = |r, uav: bool| {
            assert!(!uav);
            Some(if r == alias.first { a.clone() } else { b.clone() })
        };
        let mapped = legacy_barrier(&alias, both, |o: Arc<u8>| {
            let raw = Arc::as_ptr(&o).cast();
            held.push(o);
            raw
        })
        .unwrap();
        assert_eq!((mapped.first, mapped.second, mapped.flags, mapped.last), (alias.first, alias.second, 3, 7));
        // The list's holds keep both alive after the title lets go.
        drop((a, b));
        assert!(weak.iter().all(|w| w.strong_count() == 1));
        drop(held);
        assert!(weak.iter().all(|w| w.upgrade().is_none()));
    }

    #[test]
    fn only_unordered_access_asks_for_the_twin_and_null_stays_every_resource() {
        let twin = Arc::new(1u8);
        let uav = Barrier { first: Arc::as_ptr(&twin).cast(), ..UAV_BARRIER };
        let mut held = None;
        let mapped = legacy_barrier(&uav, |_, uav| uav.then(|| twin.clone()), |o: Arc<u8>| {
            let raw = Arc::as_ptr(&o).cast();
            held = Some(o);
            raw
        })
        .unwrap();
        assert_eq!(mapped.first, uav.first);
        assert!(held.is_some());
        for kind in [1, 2] {
            let every = Barrier { kind, ..UAV_BARRIER };
            let mapped = legacy_barrier(&every, LegacyOperand::resolve, |o| {
                assert!(matches!(o, LegacyOperand::Every));
                std::ptr::null()
            })
            .unwrap();
            assert!(mapped.first.is_null() && mapped.second == 0);
        }
        // An operand with no host side drops the barrier.
        assert!(legacy_barrier::<()>(&uav, |_, _| None, |_| unreachable!()).is_none());
        // Transitions are not legacy barriers here.
        assert!(legacy_barrier::<()>(&Barrier { kind: 0, ..UAV_BARRIER }, |_, _| Some(()), |_| std::ptr::null()).is_none());
    }
}

/// A copy of a subresource past the texture's last must not be recorded:
/// the layout lookup finds none, which is not the no-bracket path
/// (ported from `larpcity/larp#2259`, GPL-3.0-or-later).
#[cfg(test)]
mod copy_bracket_tests {
    use super::{CopyBracket, copy_bracket};
    use crate::barriers::{
        ACCESS_COPY_SOURCE, LAYOUT_COMMON, LAYOUT_COPY_DEST, LAYOUT_COPY_SOURCE, LAYOUT_SHADER_RESOURCE,
        LAYOUT_UNORDERED_ACCESS, WHOLE, holds, resolve_subresource_layout,
    };

    #[test]
    fn out_of_range_subresource_fails_closed() {
        let shape = [2, 3, 2];
        let total = shape[0] * shape[1] * shape[2];
        let entries = [(WHOLE, LAYOUT_COPY_SOURCE)];

        let last = resolve_subresource_layout(shape, LAYOUT_COMMON, entries, total - 1).unwrap();
        assert_eq!(copy_bracket(Some(last)), CopyBracket::Unbracketed);

        for subresource in [total, total + 1, u32::MAX] {
            assert_eq!(resolve_subresource_layout(shape, LAYOUT_COMMON, entries, subresource), None);
            assert_eq!(copy_bracket(None), CopyBracket::Invalid);
        }
    }

    #[test]
    fn copy_bracket_separates_held_and_unheld_layouts_from_invalid() {
        assert_eq!(copy_bracket(None), CopyBracket::Invalid);
        for layout in [LAYOUT_COPY_SOURCE, LAYOUT_COMMON] {
            assert!(holds(layout, ACCESS_COPY_SOURCE));
            assert_eq!(copy_bracket(Some(layout)), CopyBracket::Unbracketed);
        }
        for layout in [LAYOUT_COPY_DEST, LAYOUT_UNORDERED_ACCESS, LAYOUT_SHADER_RESOURCE] {
            assert!(!holds(layout, ACCESS_COPY_SOURCE));
            assert_eq!(copy_bracket(Some(layout)), CopyBracket::Around(layout));
        }
    }
}

#[cfg(test)]
mod pix_table_tests {
    use super::*;
    use crate::host::pix_test_support::{MockListPixOp, mock_host_list};
    use crate::pix::{DecodedMarker, EventKind, MAX_LIST_EVENT_DEPTH, MarkerColor};

    pub(super) fn test_list(host: crate::host::HostList) -> Box<List> {
        let recorded = Recorded {
            host: Some(HostLease::new(Box::new(host))),
            ..Recorded::default()
        };
        Box::new(List {
            object: Object::new(&NEWER_LIST_FUNCTIONS),
            kind: 0,
            put: [0; 5],
            reserved: [0; 64],
            graphics_root_headers: [0; 128],
            compute_root_headers: [0; 128],
            pipeline_shadow: [0; 8],
            newer: [0; 256],
            recorded: Mutex::new(recorded),
            open_events: Mutex::new(OpenEvents::default()),
            thin: Mutex::default(),
        })
    }

    fn marker(kind: EventKind, name: &str) -> DecodedMarker {
        DecodedMarker {
            kind,
            name: name.to_owned(),
            color: MarkerColor::None,
            timestamp: 0,
        }
    }

    #[test]
    fn old_and_newer_list_marker_slots_match_title_layout() {
        let older = list_table(false);
        assert_eq!(older[56], set_marker as *const ());
        assert_eq!(older[57], begin_event as *const ());
        assert_eq!(older[58], end_event as *const ());
        assert_eq!(older[59], execute_indirect as *const ());
        assert_eq!(older[60], copy_memory as *const ());

        let newer = list_table(true);
        assert_eq!(newer[56], set_marker as *const ());
        assert_eq!(newer[57], begin_event as *const ());
        assert_eq!(newer[58], end_event as *const ());
        assert_eq!(newer[59], insert_gpu_marker as *const ());
        assert_eq!(newer[60], insert_timing_marker as *const ());
        assert_eq!(newer[61], execute_indirect as *const ());
        assert_eq!(newer[62], copy_memory as *const ());
        assert_eq!(newer[142], state::quad_mask as *const ());
        assert_eq!(newer[146], barrier_groups as *const ());
        assert_eq!(newer[148], allocate_upload as *const ());
    }

    #[test]
    fn replay_open_pix_restores_scopes_across_cut_and_end_at_write() {
        let (part0, log0) = mock_host_list();
        let mut list = test_list(part0);
        let this: This = std::ptr::from_mut::<List>(&mut *list).cast();

        apply_pix_marker_if(this, marker(EventKind::BeginEvent, "Frame"), true);
        apply_pix_marker_if(this, marker(EventKind::BeginEvent, "Shadows"), true);
        apply_pix_marker_if(this, marker(EventKind::SetMarker, "Cascade0"), true);

        // Touch part0 so `cut` splits the recording instead of merging into `gate`.
        let mut scratch_word: u64 = 0;
        let scratch_addr = (&raw mut scratch_word) as u64;
        list.recorded
            .get_mut()
            .host
            .as_ref()
            .unwrap()
            .defer_write(scratch_addr as *mut u8, Written::Value(1), 4);

        let (part1, log1) = mock_host_list();
        let zero_wait = ValueWait {
            address: 0,
            comparison: 0,
            reference: 0,
            mask: None,
        };
        cut_with(this, zero_wait, true, || Some(Box::new(part1)));

        // Part 0 closed with 2 balanced EndEvents; Part 1 immediately replayed
        // both open BeginEvent scopes in stack order.
        log0.assert_no_failures();
        assert_eq!(
            *log0.ops.lock().unwrap(),
            vec![
                MockListPixOp::BeginEvent("Frame".to_owned()),
                MockListPixOp::BeginEvent("Shadows".to_owned()),
                MockListPixOp::SetMarker("Cascade0".to_owned()),
                MockListPixOp::EndEvent,
                MockListPixOp::EndEvent,
                MockListPixOp::Close,
            ]
        );
        assert_eq!(list.recorded.get_mut().host.as_ref().unwrap().pix_depth(), 2);
        log1.assert_no_failures();
        assert_eq!(
            *log1.ops.lock().unwrap(),
            vec![
                MockListPixOp::BeginEvent("Frame".to_owned()),
                MockListPixOp::BeginEvent("Shadows".to_owned()),
            ]
        );

        // Close "Shadows" and open "Lighting" on Part 1, then split via `end_at_write`.
        apply_pix_marker_if(this, DecodedMarker::end_event(), true);
        apply_pix_marker_if(this, marker(EventKind::BeginEvent, "Lighting"), true);
        let (part2, log2) = mock_host_list();
        end_at_write_with(this, scratch_addr, Written::Value(2), 4, true, || {
            Some(Box::new(part2))
        });

        log1.assert_no_failures();
        assert_eq!(
            *log1.ops.lock().unwrap(),
            vec![
                MockListPixOp::BeginEvent("Frame".to_owned()),
                MockListPixOp::BeginEvent("Shadows".to_owned()),
                MockListPixOp::EndEvent,
                MockListPixOp::BeginEvent("Lighting".to_owned()),
                MockListPixOp::EndEvent,
                MockListPixOp::EndEvent,
                MockListPixOp::Close,
            ]
        );
        assert_eq!(list.recorded.get_mut().host.as_ref().unwrap().pix_depth(), 2);
        log2.assert_no_failures();
        assert_eq!(
            *log2.ops.lock().unwrap(),
            vec![
                MockListPixOp::BeginEvent("Frame".to_owned()),
                MockListPixOp::BeginEvent("Lighting".to_owned()),
            ]
        );

        // Final close balances the 2 open scopes on Part 2.
        assert_eq!(close(this), S_OK);
        assert_eq!(list.recorded.get_mut().host.as_ref().unwrap().pix_depth(), 0);
        log2.assert_no_failures();
        assert_eq!(
            *log2.ops.lock().unwrap(),
            vec![
                MockListPixOp::BeginEvent("Frame".to_owned()),
                MockListPixOp::BeginEvent("Lighting".to_owned()),
                MockListPixOp::EndEvent,
                MockListPixOp::EndEvent,
                MockListPixOp::Close,
            ]
        );
    }

    #[test]
    fn list_event_cap_keeps_open_events_and_host_pix_depth_in_sync() {
        let (host, log) = mock_host_list();
        let mut list = test_list(host);
        let this: This = std::ptr::from_mut::<List>(&mut *list).cast();

        // Stray EndEvent on an empty list must never reach the host.
        apply_pix_marker_if(this, DecodedMarker::end_event(), true);
        assert!(log.ops.lock().unwrap().is_empty());

        for i in 0..(MAX_LIST_EVENT_DEPTH + 8) {
            apply_pix_marker_if(this, marker(EventKind::BeginEvent, &format!("s-{i}")), true);
        }

        {
            let open = list.open_events.lock();
            assert_eq!(open.names.len(), MAX_LIST_EVENT_DEPTH);
            assert_eq!(open.overflow, 8);
        }
        assert_eq!(
            list.recorded.get_mut().host.as_ref().unwrap().pix_depth() as usize,
            MAX_LIST_EVENT_DEPTH
        );
        assert_eq!(log.ops.lock().unwrap().len(), MAX_LIST_EVENT_DEPTH);

        // First 8 EndEvents consume the overflowed BeginEvents with zero host EndEvents.
        for _ in 0..8 {
            apply_pix_marker_if(this, DecodedMarker::end_event(), true);
        }
        {
            let open = list.open_events.lock();
            assert_eq!(open.names.len(), MAX_LIST_EVENT_DEPTH);
            assert_eq!(open.overflow, 0);
        }
        assert_eq!(
            list.recorded.get_mut().host.as_ref().unwrap().pix_depth() as usize,
            MAX_LIST_EVENT_DEPTH
        );
        assert_eq!(log.ops.lock().unwrap().len(), MAX_LIST_EVENT_DEPTH);

        // One more EndEvent now closes exactly one real scope.
        apply_pix_marker_if(this, DecodedMarker::end_event(), true);
        assert_eq!(
            list.open_events.lock().names.len(),
            MAX_LIST_EVENT_DEPTH - 1
        );
        assert_eq!(
            list.recorded.get_mut().host.as_ref().unwrap().pix_depth() as usize,
            MAX_LIST_EVENT_DEPTH - 1
        );
        assert_eq!(
            log.ops.lock().unwrap().last(),
            Some(&MockListPixOp::EndEvent)
        );

        // Reopen 1 to reach cap, then overflow by 2, then close those 2 overflowed scopes.
        for i in 0..3 {
            apply_pix_marker_if(
                this,
                marker(EventKind::BeginEvent, &format!("reopen-{i}")),
                true,
            );
        }
        {
            let open = list.open_events.lock();
            assert_eq!(open.names.len(), MAX_LIST_EVENT_DEPTH);
            assert_eq!(open.overflow, 2);
        }
        assert_eq!(
            list.recorded.get_mut().host.as_ref().unwrap().pix_depth() as usize,
            MAX_LIST_EVENT_DEPTH
        );

        for _ in 0..2 {
            apply_pix_marker_if(this, DecodedMarker::end_event(), true);
        }
        {
            let open = list.open_events.lock();
            assert_eq!(open.names.len(), MAX_LIST_EVENT_DEPTH);
            assert_eq!(open.overflow, 0);
        }
        assert_eq!(
            list.recorded.get_mut().host.as_ref().unwrap().pix_depth() as usize,
            MAX_LIST_EVENT_DEPTH
        );

        assert_eq!(close(this), S_OK);
        assert_eq!(list.recorded.get_mut().host.as_ref().unwrap().pix_depth(), 0);
        log.assert_no_failures();
        let recorded = log.ops.lock().unwrap();
        let begins = recorded
            .iter()
            .filter(|op| matches!(op, MockListPixOp::BeginEvent(_)))
            .count();
        let ends = recorded
            .iter()
            .filter(|op| matches!(op, MockListPixOp::EndEvent))
            .count();
        assert_eq!(begins, MAX_LIST_EVENT_DEPTH + 1);
        assert_eq!(begins, ends);
    }
}

#[cfg(test)]
mod spec_guard_tests {
    use super::{
        dsv_clear_flags, indirect_buffer_address, indirect_record_bytes, resolve_range_fits,
        same_subresource_copy_conflicts,
    };

    #[test]
    fn dsv_twin_clear_requires_complete_mip_and_slice_coverage() {
        use super::dsv_covers_twin;
        use crate::barriers::WHOLE;
        let view = [1, 1, 2, 2, 0, 1];
        let covers = |sub| dsv_covers_twin([3, 5, 1], view, sub);
        assert!(covers(view));
        assert!(covers([1, 1, 3, 1, 0, 1]));
        assert!(covers([7, 0, 0, 0, 0, 0]));
        assert!(!covers([8, 0, 0, 0, 0, 0]));
        assert!(!covers([1, 2, 2, 2, 0, 1]));
        assert!(!covers([1, 1, 3, 2, 0, 1]));
        assert!(!covers([1, 1, 3, u32::MAX, 0, 1]));
        assert!(!covers(WHOLE));
        let all = [0, 1, 0, 2, 0, 1];
        assert!(dsv_covers_twin([1, 2, 2], all, WHOLE));
        assert!(!dsv_covers_twin([2, 2, 2], all, WHOLE));
        assert!(!dsv_covers_twin([1, 3, 2], all, WHOLE));
        assert!(!dsv_covers_twin([1, 2, 2], WHOLE, WHOLE));
    }

    #[test]
    fn dsv_twin_rect_must_cover_the_selected_mip_on_its_own() {
        use super::dsv_full_rect;
        use windows::Win32::Foundation::RECT;
        let full = RECT {
            left: 0,
            top: 0,
            right: 8,
            bottom: 4,
        };
        let partial = RECT { left: 1, ..full };
        assert!(!dsv_full_rect(&[partial], 16, 8, 1));
        assert!(!dsv_full_rect(&[full], 16, 8, 0));
        assert!(dsv_full_rect(&[partial, full], 17, 9, 1));
        assert!(!dsv_full_rect(&[RECT { bottom: 0, ..full }], 16, 1, 4));
    }

    #[test]
    #[ignore = "requires the runtime D3D12 host and enhanced barriers, run serially"]
    fn hardware_twin_dsv_clear_discards_only_complete_exits() {
        use super::*;
        use crate::resource::{TRIM_LINE, TRIM_OUT_DISCARDED, TRIM_PLANE_PASSES};
        use std::sync::atomic::Ordering::Relaxed;
        let host = crate::host::host().expect("D3D12 host");
        let enabled = crate::resource::twin_defer_out();
        for (format, flags, width) in [(40, 1, 0), (40, 1, 8), (45, 3, 16), (45, 1, 0)] {
            crate::resource::with_test_depth_twin(format, |resource| {
                let mut title = pix_table_tests::test_list(host.new_list().unwrap());
                let this = std::ptr::from_mut(&mut *title).cast();
                let mut slot = [0u64; 16];
                let handle = slot.as_mut_ptr() as u64;
                let desc = [format, 3, 0, 0, 0, 0];
                crate::descriptor::create_dsv(std::ptr::null_mut(), resource, &desc, handle);
                let (depth, twin) = crate::resource::host_side(resource).unwrap();
                let planar = format == 45;
                if planar {
                    crate::resource::twin_plane_resource(resource).unwrap();
                }
                let transition = |from: u32, to: u32| {
                    let b = Barrier {
                        kind: 0,
                        flags: 0,
                        first: resource,
                        second: (u64::from(from) << 32) | u64::from(u32::MAX),
                        last: u64::from(to),
                    };
                    barrier(this, 1, &b);
                };
                if crate::resource::twin_overwrite_skip() {
                    let list = recording_host(this).unwrap();
                    list.twin_in(&depth, &twin.unwrap(), crate::barriers::WHOLE);
                    assert!(list.has_pending_twin_ins());
                    discard_cleared_twins(
                        list,
                        &depth,
                        [0, 1, 0, 1, 0, 1],
                        if planar { 3 } else { 1 },
                        true,
                    );
                    assert!(!list.has_pending_twin_ins());
                }
                transition(0, 0x10);
                clear_dsv(
                    this,
                    handle,
                    if planar { 3 } else { 1 },
                    0.25,
                    53,
                    0,
                    std::ptr::null(),
                );
                transition(0x10, 8);
                // Force the input and end repeat tracking so this is a real exit.
                recording_host(this).unwrap().mark_work();
                let discarded = TRIM_LINE[TRIM_OUT_DISCARDED].load(Relaxed);
                let passes = TRIM_LINE[TRIM_PLANE_PASSES].load(Relaxed);
                transition(8, 0x10);
                let rect = Rect {
                    left: 0,
                    top: 0,
                    right: width,
                    bottom: 16,
                };
                clear_dsv(this, handle, flags, 0.75, 167, u32::from(width != 0), &rect);
                transition(0x10, 0);
                let list = recording_host(this).unwrap();
                list.close();
                assert_eq!(host.log_messages(), None);
                host.execute(&[list]);
                assert_eq!(host.log_messages(), None);
                let skip = enabled && width != 8 && (!planar || flags == 3);
                assert_eq!(
                    TRIM_LINE[TRIM_OUT_DISCARDED].load(Relaxed) - discarded,
                    u64::from(skip)
                );
                assert_eq!(
                    TRIM_LINE[TRIM_PLANE_PASSES].load(Relaxed) - passes,
                    u64::from(planar && !skip)
                );
                // In COMMON, read back every D32 pixel or the D24S8 stencil
                // plane (which must survive a depth-only clear).
                let plane = u32::from(planar);
                let mut footprint = Default::default();
                let mut bytes = 0;
                // SAFETY: query one existing plane of the live test texture.
                unsafe {
                    host.device.GetCopyableFootprints(
                        &depth.texture.GetDesc(),
                        plane,
                        1,
                        0,
                        Some(&mut footprint),
                        None,
                        None,
                        Some(&mut bytes),
                    );
                }
                let data = host
                    .read_now(&depth.texture, &[(plane, footprint)], bytes)
                    .unwrap();
                for row in data.chunks(footprint.Footprint.RowPitch as usize) {
                    if planar {
                        assert_eq!(row[..16], [if flags == 3 { 167 } else { 53 }; 16]);
                    } else {
                        for (x, pixel) in row[..64].chunks_exact(4).enumerate() {
                            let expected: f32 = if width == 8 && x >= 8 { 0.25 } else { 0.75 };
                            assert_eq!(pixel, expected.to_le_bytes());
                        }
                    }
                }
                assert_eq!(host.log_messages(), None);
            });
        }
    }

    #[test]
    fn same_subresource_copy_conflicts_enforces_subresource_and_box_overlap() {
        assert!(!same_subresource_copy_conflicts(1, 0, 0, 0, 0, None));
        assert!(!same_subresource_copy_conflicts(1, 0, 0, 0, 0, Some([0, 0, 0, 64, 64, 1])));

        assert!(same_subresource_copy_conflicts(0, 0, 0, 0, 0, None));
        assert!(same_subresource_copy_conflicts(0, 0, 64, 0, 0, None));
        assert!(same_subresource_copy_conflicts(0, 0, 64, 0, 0, Some([0, 0, 0, 0, 16, 1])));
        assert!(same_subresource_copy_conflicts(0, 0, 64, 0, 0, Some([8, 0, 0, 4, 16, 1])));
        assert!(same_subresource_copy_conflicts(0, 0, 0, 64, 0, Some([0, 16, 0, 16, 16, 1])));
        assert!(same_subresource_copy_conflicts(0, 0, 0, 0, 1, Some([0, 0, 2, 16, 16, 1])));

        assert!(!same_subresource_copy_conflicts(0, 0, 64, 0, 0, Some([0, 0, 0, 64, 64, 1])));
        assert!(!same_subresource_copy_conflicts(0, 0, 0, 64, 0, Some([0, 0, 0, 64, 64, 1])));
        assert!(!same_subresource_copy_conflicts(0, 0, 0, 0, 1, Some([0, 0, 0, 64, 64, 1])));
        assert!(!same_subresource_copy_conflicts(0, 0, 0, 0, 0, Some([64, 0, 0, 128, 64, 1])));

        assert!(same_subresource_copy_conflicts(0, 0, 0, 0, 0, Some([0, 0, 0, 64, 64, 1])));
        assert!(same_subresource_copy_conflicts(0, 0, 32, 32, 0, Some([0, 0, 0, 64, 64, 1])));
        assert!(same_subresource_copy_conflicts(0, 0, 0, 0, 0, Some([32, 32, 0, 96, 96, 1])));

        assert!(!same_subresource_copy_conflicts(
            0,
            0,
            u32::MAX - 2,
            0,
            0,
            Some([0, 0, 0, 8, 1, 1]),
        ));
        assert!(same_subresource_copy_conflicts(
            0,
            0,
            u32::MAX - 4,
            0,
            0,
            Some([u32::MAX - 8, 0, 0, u32::MAX, 1, 1]),
        ));
    }

    #[test]
    fn dsv_clear_flags_rejects_zero_and_keeps_depth_stencil_bits() {
        assert_eq!(dsv_clear_flags(0), None);
        assert_eq!(dsv_clear_flags(0x8000_0000), None);
        assert_eq!(dsv_clear_flags(0xFFFF_FFFC), None);
        assert_eq!(dsv_clear_flags(1), Some(1));
        assert_eq!(dsv_clear_flags(2), Some(2));
        assert_eq!(dsv_clear_flags(3), Some(3));
        assert_eq!(dsv_clear_flags(0xFFFF_FFFF), Some(3));
    }

    #[test]
    fn resolve_range_fits_rejects_unaligned_overflow_and_out_of_bounds() {
        assert!(resolve_range_fits(0, 4, 8, 32));
        assert!(resolve_range_fits(16, 2, 8, 32));
        assert!(resolve_range_fits(0, 1, 88, 88));
        assert!(resolve_range_fits(8, 0, 8, 8));
        assert!(!resolve_range_fits(4, 1, 8, 32));
        assert!(!resolve_range_fits(1, 1, 8, 32));
        assert!(!resolve_range_fits(7, 1, 8, 32));
        assert!(!resolve_range_fits(24, 2, 8, 32));
        assert!(!resolve_range_fits(u64::MAX - 7, 1, 8, u64::MAX));
        assert!(!resolve_range_fits(0, u64::MAX, 88, u64::MAX));
    }

    #[test]
    fn indirect_record_bytes_validates_stride_alignment_and_max() {
        assert_eq!(indirect_record_bytes(&[[0, 0, 0, 0]], 16, 4), Some(64));
        assert_eq!(indirect_record_bytes(&[[0, 0, 0, 0]], 24, 2), Some(48));
        assert_eq!(indirect_record_bytes(&[[1, 0, 0, 0]], 20, 2), Some(40));
        assert_eq!(indirect_record_bytes(&[[2, 0, 0, 0]], 12, 3), Some(36));
        assert_eq!(indirect_record_bytes(&[[10, 0, 0, 0]], 12, 2), Some(24));
        assert_eq!(indirect_record_bytes(&[[105, 0, 0, 0]], 16, 1), Some(16));
        assert_eq!(indirect_record_bytes(&[[0, 0, 0, 0]], 16, 0), None);
        assert_eq!(indirect_record_bytes(&[[1, 0, 0, 0]], 16, 1), None);
        assert_eq!(indirect_record_bytes(&[[2, 0, 0, 0]], 8, 1), None);
        assert_eq!(indirect_record_bytes(&[[0, 0, 0, 0]], 18, 1), None);
        assert_eq!(indirect_record_bytes(&[], 16, 1), None);
        assert_eq!(indirect_record_bytes(&[[0, 0, 0, 0], [1, 0, 0, 0]], 32, 1), None);
        assert_eq!(indirect_record_bytes(&[[99, 0, 0, 0]], 16, 1), None);
    }

    #[test]
    fn indirect_buffer_address_checks_alignment_width_and_overflow() {
        assert_eq!(indirect_buffer_address(0x1000, 64, 16, 32), Some(0x1010));
        assert_eq!(indirect_buffer_address(0x1000, 64, 32, 32), Some(0x1020));
        assert_eq!(indirect_buffer_address(0x1000, 64, 0, 0), None);
        assert_eq!(indirect_buffer_address(0x1000, 64, 2, 16), None);
        assert_eq!(indirect_buffer_address(0x1000, 64, 48, 32), None);
        assert_eq!(indirect_buffer_address(u64::MAX - 8, 64, 16, 16), None);
        assert_eq!(indirect_buffer_address(0x1000, 64, u64::MAX, 4), None);
    }
}

#[cfg(test)]
mod pristine_tests {
    use super::*;

    /// A submission takes a list's state and leaves it a spare: one cleared
    /// from the pool is pristine (its reset only binds the pipeline), a new
    /// one is not (its first reset clears it as before).
    #[test]
    fn only_a_pooled_spare_leaves_the_list_pristine() {
        let mut recorded = Recorded::default();
        assert!(!recorded.pristine);
        SPARE_STATES.lock().push(Box::default());
        let (_, taken) = recorded.take_payload();
        assert!(recorded.pristine, "the spare came cleared from the pool");
        drop(taken);
        SPARE_STATES.lock().clear();
        let (_, _) = recorded.take_payload();
        assert!(!recorded.pristine, "a new state is cleared at its first reset");
    }

    /// Whatever touches the state of a list with a host takes the mark.
    #[test]
    #[ignore = "requires a D3D12 adapter"]
    fn a_use_of_the_state_takes_the_mark() {
        let Some(host) = crate::host::host() else {
            eprintln!("skip: no D3D12 host");
            return;
        };
        let Ok(list) = host.new_closed_list_kind(crate::allocators::DIRECT) else { return };
        let mut recorded = Recorded { host: Some(HostLease::new(Box::new(list))), pristine: true, ..Recorded::default() };
        with_back_state(&mut recorded, |_, s| s.upload_block(0x1000, 16));
        assert!(!recorded.pristine);
    }
}
