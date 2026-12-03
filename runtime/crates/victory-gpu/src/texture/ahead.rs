//! First uploads of textures picked by index on a copy queue of their own
//! (`VICTORY_UPLOAD_AHEAD`): read, detiled and copied by threads of ours as
//! soon as the texture pass has made them, and the slots that wait for them
//! shown when the copy has run. Recorded into the pass's list, as every other
//! upload is, the copy ran with the frame that needs it, so a slot that shows
//! its texture only after its upload ([`crate::descriptor::host::show_after`])
//! was black or grey in that frame, and in the next.
//!
//! Only a texture that no list has used is taken: made in the last second,
//! in the common state, and never asked for an upload before
//! ([`crate::resource::HostTexture::ahead`]). It stays in the common state
//! (a copy queue's copies leave it there), from which the card's shaders read
//! it as any texture.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::{AcqRel, Acquire, Relaxed, Release}};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::Staging;
use crate::object::This;
use crate::resource::HostTexture;

/// [`HostTexture::ahead`]: no upload was asked for yet; one is on its way
/// here; it has run; uploads belong to regular lists; submission completion is unconfirmed.
pub(crate) const NONE: u8 = 0;
const PENDING: u8 = 1;
const DONE: u8 = 2;
pub(crate) const LISTED: u8 = 3;
const UNAVAILABLE: u8 = 4;

/// Bytes of title memory on their way at most: past it uploads go into the
/// lists, as before.
const MOST: u64 = 96 << 20;
/// Bytes and textures of one submission at most.
const BATCH: (u64, usize) = (16 << 20, 64);
static DISABLED: AtomicBool = AtomicBool::new(false);

/// Whether it is on (`VICTORY_UPLOAD_AHEAD`; off).
pub(crate) fn on() -> bool {
    if failed() {
        return false;
    }
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_UPLOAD_AHEAD") {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_UPLOAD_AHEAD").is_some_and(|v| v != "0"))
}

pub(crate) fn failed() -> bool {
    DISABLED.load(Acquire)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Completion {
    Uploaded,
    RetryOnList,
    Unavailable,
}

type Callback = Box<dyn FnOnce(Completion) + Send>;

enum Callbacks {
    Pending(Vec<Callback>),
    Finished(Completion),
}

struct Notification(Mutex<Callbacks>);

impl Notification {
    fn new() -> Self {
        Self(Mutex::new(Callbacks::Pending(Vec::new())))
    }

    fn then(&self, f: impl FnOnce(Completion) + Send + 'static) {
        let mut callbacks = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let result = match &mut *callbacks {
            Callbacks::Pending(callbacks) => {
                callbacks.push(Box::new(f));
                return;
            }
            Callbacks::Finished(result) => *result,
        };
        drop(callbacks);
        f(result);
    }

    fn finish(&self, result: Completion) {
        let old = std::mem::replace(
            &mut *self.0.lock().unwrap_or_else(|e| e.into_inner()),
            Callbacks::Finished(result),
        );
        if let Callbacks::Pending(callbacks) = old {
            for callback in callbacks {
                callback(result);
            }
        }
    }
}

/// An upload on its way.
pub(crate) struct Job {
    staging: Arc<Staging>,
    copy: Arc<HostTexture>,
    pub(crate) publication_source: crate::descriptor::host::UploadSource,
    asked: std::time::Instant,
    notification: Notification,
    /// The fence and value its copy signals on the copy queue, set when a
    /// worker takes it ([`order_card_write`]).
    ran: Mutex<Option<(ID3D12Fence, u64)>>,
    /// Called off before a worker took it: a copy on the card wrote the
    /// texture since ([`order_card_write`]).
    called_off: AtomicBool,
}

impl Job {
    /// Calls `f` when the copy attempt has finished, or immediately if it already has.
    pub(crate) fn then(&self, f: impl FnOnce(Completion) + Send + 'static) {
        self.notification.then(f);
    }
}

/// What a texture asked for here gets.
pub(crate) enum Taken {
    /// A job of its own, to be [`send`] once what follows it is added.
    New(Arc<Job>),
    /// One already on its way, or that has run.
    Known(Arc<Job>),
}

static QUEUE: (Mutex<VecDeque<Arc<Job>>>, Condvar) = (Mutex::new(VecDeque::new()), Condvar::new());
/// The fence and value of jobs that finished [`Completion::Unavailable`]
/// after they were sent to the card, by host copy: a copy into it on the
/// card waits for them ([`order_card_write`]). A batch or two at most: the
/// uploads ahead stop then.
static UNCONFIRMED: Mutex<Vec<(u64, (ID3D12Fence, u64))>> = Mutex::new(Vec::new());
/// Those on their way, by host copy ([`HostTexture::serial`]).
static ON_THEIR_WAY: Mutex<Vec<(u64, Arc<Job>)>> = Mutex::new(Vec::new());
static LANDED: Condvar = Condvar::new();
static BYTES: AtomicU64 = AtomicU64::new(0);
/// Since the start: uploads, bytes, microseconds from the asking until the
/// copy had run, the longest; askings turned down; waits of lists.
static STATS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// Takes the first upload of `resource`'s levels from `first` on, `there` of
/// whose bytes are mapped (`u64::MAX`: not known). `None`: the list's.
pub(crate) fn take(resource: This, first: u32, there: u64) -> Option<Taken> {
    if on() { claim(resource, first, there) } else { None }
}

fn claim(resource: This, first: u32, there: u64) -> Option<Taken> {
    workers()?;
    let turned_down = || {
        STATS[4].fetch_add(1, Relaxed);
        None
    };
    let copy = crate::resource::host_copy(resource)?;
    if copy.ahead.load(Acquire) == PENDING {
        let way = ON_THEIR_WAY.lock().unwrap_or_else(|e| e.into_inner());
        return way.iter().find(|(serial, _)| *serial == copy.serial).map(|(_, job)| Taken::Known(job.clone()));
    }
    // (The memory budgets: less on its way on a PC of limited RAM, 32 MiB
    // at 32 GiB, none while commit is short.)
    let most = crate::residency::ahead_most().unwrap_or(MOST);
    if !crate::residency::allow_staging_growth(false)
        || BYTES.load(Relaxed) >= most
        || copy.flags() & 0x7 != 0
        || copy.state.load(Relaxed) != 0
        || copy.grown.load(Relaxed)
        || copy.tiled.is_some()
        || copy.holds.lock().unwrap_or_else(|e| e.into_inner()).is_some()
        || !crate::pool::fresh(&copy.texture)
        || super::host_wrote(resource as usize)
        || crate::resource::is_aliased(resource)
    {
        return turned_down();
    }
    if copy.ahead.compare_exchange(NONE, PENDING, AcqRel, Acquire).is_err() {
        return turned_down();
    }
    let publication_source = crate::descriptor::host::UploadSource::from_copy(resource, first, &copy);
    super::PICKING.set(Some(there));
    let staging = super::staging(resource, &copy, first);
    super::PICKING.set(None);
    let Some(staging) = staging.filter(|s| {
        !s.on_demand && s.first == s.level0 && !s.uploaded.load(Relaxed) && s.once.load(Relaxed)
    }) else {
        copy.ahead.store(LISTED, Release);
        LANDED.notify_all();
        return turned_down();
    };
    if super::no_wait() && super::fill_unlocked() {
        staging.expected.store(if there == u64::MAX { super::mapped_bytes(staging.memory, staging.read) } else { there }, Relaxed);
    }
    let job = Arc::new(Job {
        staging,
        copy,
        publication_source,
        asked: std::time::Instant::now(),
        notification: Notification::new(),
        ran: Mutex::new(None),
        called_off: AtomicBool::new(false),
    });
    BYTES.fetch_add(job.staging.read as u64, Relaxed);
    ON_THEIR_WAY.lock().unwrap_or_else(|e| e.into_inner()).push((job.copy.serial, job.clone()));
    Some(Taken::New(job))
}

/// Sends a job of [`take`] on its way.
pub(crate) fn send(job: &Arc<Job>) {
    QUEUE.0.lock().unwrap_or_else(|e| e.into_inner()).push_back(job.clone());
    QUEUE.1.notify_one();
}

/// Puts a job that has not started yet first in line: a slot shows the
/// neutral texture until it has run, not another texture
/// (`crate::descriptor::host::keep_checked`). A job not sent yet is sent.
/// The line may hold up to [`MOST`] bytes of jobs; a worker takes them in
/// rounds from the front.
pub(crate) fn hurry(job: &Arc<Job>, sent: bool) {
    let mut queue = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
    if sent {
        let Some(at) = queue.iter().position(|j| Arc::ptr_eq(j, job)) else {
            return;
        };
        if at == 0 {
            return;
        }
        queue.remove(at);
    }
    queue.push_front(job.clone());
    drop(queue);
    QUEUE.1.notify_one();
}

pub(crate) enum ListAccess {
    Ready,
    Pending,
    Unavailable,
}

/// Whether a regular list can record an upload into `copy`. An earlier copy needs
/// to reach its fence before another queue touches the same resource.
pub(crate) fn listed(copy: &HostTexture) -> ListAccess {
    match copy.ahead.compare_exchange(NONE, LISTED, AcqRel, Acquire) {
        Err(UNAVAILABLE) => return ListAccess::Unavailable,
        Err(PENDING) => {}
        _ => return ListAccess::Ready,
    }
    STATS[5].fetch_add(1, Relaxed);
    let mut way = ON_THEIR_WAY.lock().unwrap_or_else(|e| e.into_inner());
    let started = std::time::Instant::now();
    while copy.ahead.load(Acquire) == PENDING && started.elapsed().as_millis() < 1000 {
        way = LANDED.wait_timeout(way, std::time::Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner()).0;
    }
    crate::spikes::add(crate::spikes::k::TEX_AHEAD, started.elapsed().as_micros() as u64);
    match copy.ahead.load(Acquire) {
        DONE | LISTED => ListAccess::Ready,
        UNAVAILABLE => ListAccess::Unavailable,
        _ => ListAccess::Pending,
    }
}

/// A copy on the card into `copy` is being recorded (the title's recording
/// thread: no wait here). No upload of it starts here from now on (as for a
/// list's upload, [`listed`]); whether one is on its way, which the copy's
/// submission must order itself after ([`order_card_write`]).
pub(crate) fn card_writes(copy: &HostTexture) -> bool {
    matches!(copy.ahead.compare_exchange(NONE, LISTED, AcqRel, Acquire), Err(PENDING | UNAVAILABLE))
}

/// At the submission of a list that copies into `copy` on the card, with an
/// upload of it here on its way when the copy was recorded
/// ([`card_writes`]): a job no worker has taken is called off (the texture
/// goes back to the regular lists, which leave out what the card wrote);
/// one a worker has taken gives the fence and value its copy signals, for
/// the submission's queue to wait for on the card, so that the upload lands
/// before the copy and not over it. No wait on the CPU.
pub(crate) fn order_card_write(copy: &HostTexture) -> Option<(ID3D12Fence, u64)> {
    match copy.ahead.load(Acquire) {
        PENDING => {}
        // Sent to the card, but not seen to have run: its copy may still.
        UNAVAILABLE => {
            let unconfirmed = UNCONFIRMED.lock().unwrap_or_else(|e| e.into_inner());
            return unconfirmed.iter().find(|(serial, _)| *serial == copy.serial).map(|(_, ran)| ran.clone());
        }
        _ => return None,
    }
    // Workers take jobs, and give them their fence values, under this lock.
    let mut queue = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
    let job = {
        let way = ON_THEIR_WAY.lock().unwrap_or_else(|e| e.into_inner());
        way.iter().find(|(serial, _)| *serial == copy.serial).map(|(_, job)| job.clone())?
    };
    if let Some(ran) = job.ran.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        return Some(ran);
    }
    job.called_off.store(true, Release);
    let queued = queue.iter().position(|queued| Arc::ptr_eq(queued, &job)).and_then(|i| queue.remove(i)).is_some();
    drop(queue);
    // (One not sent yet is finished by the worker that takes it.)
    if queued {
        finish(std::slice::from_ref(&job), Completion::RetryOnList);
    }
    None
}

/// Tests: a worker that has taken a batch (and given it its fence value)
/// waits while this is set, before it records it.
#[cfg(test)]
static HOLD: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

/// Tests: holds the workers at a batch they have taken, or lets them go.
#[cfg(test)]
pub(crate) fn hold(on: bool) {
    *HOLD.0.lock().unwrap_or_else(|e| e.into_inner()) = on;
    HOLD.1.notify_all();
}

/// Tests: whether a worker has taken `job` (and given it its fence value).
#[cfg(test)]
pub(crate) fn taken(job: &Job) -> bool {
    job.ran.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

/// The copy queue and its threads, made on first use.
fn workers() -> Option<&'static ID3D12CommandQueue> {
    /// Free-threaded.
    struct Queue(ID3D12CommandQueue);
    // SAFETY: a command queue is free-threaded.
    unsafe impl Send for Queue {}
    // SAFETY: as above.
    unsafe impl Sync for Queue {}
    static WORKERS: OnceLock<Option<Queue>> = OnceLock::new();
    WORKERS
        .get_or_init(|| {
            let host = crate::host::host()?;
            // SAFETY: plain object creation.
            let queue: ID3D12CommandQueue = unsafe {
                host.device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                        Type: D3D12_COMMAND_LIST_TYPE_COPY,
                        ..Default::default()
                    })
                    .ok()?
            };
            for n in 0..2 {
                let worker = Worker::new(&host.device, queue.clone()).ok()?;
                // (Detiling ahead of the frame: background work where
                // `VICTORY_CPU_PLACEMENT` places threads.)
                std::thread::Builder::new()
                    .name(format!("uploads ahead {n}"))
                    .spawn(move || {
                        crate::placement::place_current(crate::placement::Role::Background, "uploads ahead");
                        worker.work()
                    })
                    .ok()?;
            }
            Some(Queue(queue))
        })
        .as_ref()
        .map(|q| &q.0)
}

struct Worker {
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
}

// SAFETY: a worker's objects are its thread's own; the queue is free-threaded.
unsafe impl Send for Worker {}

impl Worker {
    fn new(device: &ID3D12Device, queue: ID3D12CommandQueue) -> windows::core::Result<Worker> {
        // SAFETY: plain object creation.
        unsafe {
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)?;
            list.Close()?;
            Ok(Worker { queue, allocator, list, fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)? })
        }
    }

    fn work(self) {
        let mut value = 0;
        // Hold resources a submitted batch may still be using. This worker also retains its
        // allocator, command list and fence without reusing them.
        let mut unfinished = Vec::new();
        loop {
            let mut jobs = Vec::new();
            let mut called_off = Vec::new();
            {
                let mut queue = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
                while queue.is_empty() {
                    queue = QUEUE.1.wait(queue).unwrap_or_else(|e| e.into_inner());
                }
                let mut bytes = 0;
                while bytes < BATCH.0 && jobs.len() < BATCH.1
                    && let Some(job) = queue.pop_front()
                {
                    if job.called_off.load(Acquire) {
                        called_off.push(job);
                        continue;
                    }
                    bytes += job.staging.read as u64;
                    jobs.push(job);
                }
                // The value this batch signals, whatever becomes of it: a
                // submission may wait for it on the card ([`order_card_write`]).
                if !jobs.is_empty() {
                    value += 1;
                    for job in &jobs {
                        *job.ran.lock().unwrap_or_else(|e| e.into_inner()) = Some((self.fence.clone(), value));
                    }
                }
            }
            #[cfg(test)]
            {
                let mut held = HOLD.0.lock().unwrap_or_else(|e| e.into_inner());
                while *held && !jobs.is_empty() {
                    held = HOLD.1.wait(held).unwrap_or_else(|e| e.into_inner());
                }
            }
            // A panic past this point would leave `value` unsignalled and
            // a submission waiting for it on the card for good
            // ([`order_card_write`]): it is signalled all the same, and the
            // uploads ahead stop.
            let mut executed = false;
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.batch(&called_off, &jobs, value, &mut executed, &mut unfinished)
            }));
            if ran.is_err() && !jobs.is_empty() {
                tracing::error!("copy-ahead uploads stopped by a panic; using regular upload lists");
                DISABLED.store(true, Release);
                self.signal_unused(value);
                let left: Vec<Arc<Job>> = jobs.iter().filter(|job| job.copy.ahead.load(Acquire) == PENDING).cloned().collect();
                if executed {
                    finish(&left, Completion::Unavailable);
                    unfinished.extend(jobs);
                } else {
                    finish(&left, Completion::RetryOnList);
                }
            }
        }
    }

    /// Runs a batch: `called_off` finished, `jobs` copied and signalled
    /// with `value` (`executed` once they are sent to the card).
    fn batch(
        &self, called_off: &[Arc<Job>], jobs: &[Arc<Job>], value: u64, executed: &mut bool, unfinished: &mut Vec<Arc<Job>>,
    ) {
        if !called_off.is_empty() {
            finish(called_off, Completion::RetryOnList);
        }
        if jobs.is_empty() {
            return;
        }
        if DISABLED.load(Acquire) {
            self.signal_unused(value);
            finish(jobs, Completion::RetryOnList);
            return;
        }
        let list = match self.record(jobs) {
            Ok(list) => list,
            Err(error) => {
                tracing::warn!(%error, "could not record copy-ahead uploads; using regular upload lists");
                DISABLED.store(true, Release);
                self.signal_unused(value);
                finish(jobs, Completion::RetryOnList);
                return;
            }
        };
        // SAFETY: jobs own the resources used by the closed list until its fence completes.
        unsafe { self.queue.ExecuteCommandLists(&[Some(list)]) };
        *executed = true;
        if self.wait_for_copy(value) {
            finish(jobs, Completion::Uploaded);
        } else {
            DISABLED.store(true, Release);
            finish(jobs, Completion::Unavailable);
            unfinished.extend(jobs.iter().cloned());
        }
    }

    fn record(&self, jobs: &[Arc<Job>]) -> windows::core::Result<ID3D12CommandList> {
        for job in jobs {
            job.staging.refresh();
        }
        // SAFETY: this worker's allocator and list, whose last submission has
        // run; the jobs hold what the list names until after the wait.
        unsafe {
            self.allocator.Reset()?;
            self.list.Reset(&self.allocator, None)?;
            for job in jobs {
                job.record(&self.list);
            }
            self.list.Close()?;
            self.list.cast()
        }
    }

    /// A batch given `value` that copies nothing: its value is signalled
    /// all the same, for a submission that waits for it on the card.
    fn signal_unused(&self, value: u64) {
        // SAFETY: a signal of this worker's own fence on its queue.
        if let Err(error) = unsafe { self.queue.Signal(&self.fence, value) } {
            tracing::error!(%error, "copy-ahead upload fence could not be signaled");
        }
    }

    fn wait_for_copy(&self, value: u64) -> bool {
        // SAFETY: the signal follows the already submitted copy on this worker's queue.
        if let Err(error) = unsafe { self.queue.Signal(&self.fence, value) } {
            tracing::error!(%error, "copy-ahead upload fence could not be signaled");
            return false;
        }
        // SAFETY: the null event asks D3D12 to wait for this fence's signal before returning.
        let wait = unsafe { self.fence.SetEventOnCompletion(value, windows::Win32::Foundation::HANDLE::default()) };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            // SAFETY: this is a live fence, whose removed-device value is u64::MAX.
            let completed = unsafe { self.fence.GetCompletedValue() };
            if completed == u64::MAX {
                tracing::error!("device removed while waiting for copy-ahead uploads");
                return false;
            }
            if completed >= value {
                return true;
            }
            if std::time::Instant::now() >= deadline {
                tracing::error!(error = ?wait.err(), "copy-ahead upload completion could not be confirmed");
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

impl Job {
    /// # Safety
    /// `list` is an open copy list, and the job lives until it has run.
    unsafe fn record(&self, list: &ID3D12GraphicsCommandList) {
        let (s, texture) = (&self.staging, &self.copy.texture);
        for (i, footprint) in s.footprints.iter().enumerate() {
            let to = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: a borrowed pointer the location never releases.
                pResource: unsafe { std::mem::transmute_copy(texture) },
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: s.first - s.level0 + i as u32 },
            };
            let from = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: as above.
                pResource: unsafe { std::mem::transmute_copy(&s.buffer) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: s.base + footprint.Offset, ..*footprint },
                },
            };
            // SAFETY: the caller's.
            unsafe { list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
        }
    }
}

fn finish(jobs: &[Arc<Job>], result: Completion) {
    for job in jobs {
        let state = match result {
            Completion::Uploaded => {
                job.staging.uploaded.store(true, Relaxed);
                job.staging.dirty.store(false, Relaxed);
                job.staging.note_held();
                DONE
            }
            Completion::RetryOnList => LISTED,
            Completion::Unavailable => {
                if let Some(ran) = job.ran.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                    UNCONFIRMED.lock().unwrap_or_else(|e| e.into_inner()).push((job.copy.serial, ran));
                }
                UNAVAILABLE
            }
        };
        job.copy.ahead.store(state, Release);
        BYTES.fetch_sub(job.staging.read as u64, Relaxed);
    }
    {
        let mut way = ON_THEIR_WAY.lock().unwrap_or_else(|e| e.into_inner());
        way.retain(|(serial, _)| !jobs.iter().any(|job| job.copy.serial == *serial));
        LANDED.notify_all();
    }
    for job in jobs.iter().filter(|_| result == Completion::Uploaded) {
        let us = job.asked.elapsed().as_micros() as u64;
        let n = STATS[0].fetch_add(1, Relaxed) + 1;
        let bytes = STATS[1].fetch_add(job.staging.read as u64, Relaxed) + job.staging.read as u64;
        let all = STATS[2].fetch_add(us, Relaxed) + us;
        let most = STATS[3].fetch_max(us, Relaxed).max(us);
        if n == 1 || n.is_multiple_of(5000) {
            tracing::info!(
                "textures uploaded ahead of the lists (VICTORY_UPLOAD_AHEAD=1), since the start: {n}, {} MB, {:.1} ms from the asking until they were there, the longest {:.0}; {} turned down, {} waited for by lists",
                bytes >> 20,
                all as f64 / n as f64 / 1e3,
                most as f64 / 1e3,
                STATS[4].load(Relaxed),
                STATS[5].load(Relaxed)
            );
        }
    }
    for job in jobs {
        job.notification.finish(result);
    }
    crate::descriptor::host::flip_now();
}

/// Whether `resource`'s host copy was filled here: no list still brings what
/// it shows.
pub(crate) fn there(resource: This) -> bool {
    crate::resource::made_copy(resource).is_some_and(|copy| copy.ahead.load(Acquire) == DONE)
}

/// Whether a previous copy submission could not be confirmed.
pub(crate) fn unavailable(resource: This) -> bool {
    crate::resource::made_copy(resource).is_some_and(|copy| copy.ahead.load(Acquire) == UNAVAILABLE)
}

/// The state of [`HostTexture::ahead`] of a new host copy.
pub(crate) fn fresh() -> AtomicU8 {
    AtomicU8::new(NONE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_ahead_failures_notify_existing_and_late_waiters() {
        for result in [Completion::RetryOnList, Completion::Unavailable] {
            let notification = Notification::new();
            let (send, receive) = std::sync::mpsc::channel();
            let early = send.clone();
            notification.then(move |result| early.send(result).unwrap());
            assert!(receive.try_recv().is_err());
            notification.finish(result);
            notification.then(move |result| send.send(result).unwrap());
            assert_eq!(receive.try_recv(), Ok(result));
            assert_eq!(receive.try_recv(), Ok(result));
        }
    }

    #[test]
    fn only_a_recording_failure_returns_a_texture_to_the_regular_list() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        if crate::host::host().is_none() {
            return;
        }
        for result in [Completion::RetryOnList, Completion::Unavailable] {
            let desc = [3u32, 0, 0, 0, 256, 0, 256, 0x9_0001, 98, 1, 0, 0x105, 0, 0];
            let bytes = crate::resource::placed_bytes(&desc).unwrap() as usize;
            // SAFETY: private zeroed texture backing retained by this process for the test.
            let at = unsafe { VirtualAlloc(std::ptr::null(), bytes, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
            assert!(!at.is_null());
            let texture = crate::resource::texture_at(at as u64, &desc).unwrap();
            crate::resource::want_level(texture, 0);
            let copy = crate::resource::host_copy(texture).unwrap();
            let Some(Taken::New(job)) = claim(texture, 0, u64::MAX) else { panic!("not taken") };
            assert!(Arc::ptr_eq(&job.copy, &copy));
            job.staging.dirty.store(true, Relaxed);
            // Inject the outcome without submitting any GPU work for this test texture.
            finish(std::slice::from_ref(&job), result);
            assert!(!job.staging.uploaded.load(Relaxed));
            assert!(job.staging.dirty.load(Relaxed));
            assert!(!there(texture));
            assert_eq!(matches!(listed(&copy), ListAccess::Ready), result == Completion::RetryOnList);
            assert_eq!(unavailable(texture), result == Completion::Unavailable);
        }
    }

    /// The texels of a placed texture arrive by the copy queue, all levels of
    /// them, and what waits for them is called then; a second asking finds the
    /// first on its way, and a later one is the list's.
    #[test]
    fn a_placed_texture_is_filled_ahead_of_the_lists() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        let Some(host) = crate::host::host() else { return };
        // 256x256 BC7, nine levels.
        let desc = [3u32, 0, 0, 0, 256, 0, 256, 0x9_0001, 98, 1, 0, 0x105, 0, 0];
        let whole = crate::resource::placed_bytes(&desc).unwrap() as usize;
        // SAFETY: memory of our own that stays.
        let at = unsafe { VirtualAlloc(std::ptr::null(), whole, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) }.cast::<u8>();
        // SAFETY: as above.
        unsafe { (0..whole).for_each(|i| at.add(i).write((i * 13 + i / 509) as u8)) };
        let texture = crate::resource::texture_at(at as u64, &desc).unwrap();
        crate::resource::want_level(texture, 0);
        let copy = crate::resource::host_copy(texture).unwrap();
        if !crate::pool::fresh(&copy.texture) {
            return;
        }
        assert!(!there(texture));
        let Some(Taken::New(job)) = claim(texture, 0, u64::MAX) else { panic!("not taken") };
        let (told, heard) = std::sync::mpsc::channel();
        let also = told.clone();
        let Some(Taken::Known(same)) = claim(texture, 0, u64::MAX) else { panic!("not known") };
        assert!(Arc::ptr_eq(&job, &same));
        job.then(move |result| told.send((1, result)).unwrap());
        same.then(move |result| also.send((2, result)).unwrap());
        send(&job);
        let wait = std::time::Duration::from_secs(20);
        assert_eq!(
            (heard.recv_timeout(wait), heard.recv_timeout(wait)),
            (Ok((1, Completion::Uploaded)), Ok((2, Completion::Uploaded))),
        );
        assert!(there(texture) && claim(texture, 0, u64::MAX).is_none());
        // Level 0 as the card has it, and as the layout says.
        let layout = crate::resource::texture_memory(texture)
            .and_then(|(_, d)| crate::resource::texture_layout(&d).map(|t| t.planes[0].layout.clone()))
            .unwrap();
        let (pitch, rows) = (1024usize, 64usize);
        let mut expected = vec![0u8; pitch * rows];
        // SAFETY: the memory above.
        let tiled = unsafe { std::slice::from_raw_parts(at, whole) };
        layout.detile(tiled, 0, 0, &mut expected, pitch, pitch * rows).unwrap();
        let back = host.read_back_buffer((pitch * rows) as u64).unwrap();
        let list = host.new_list().unwrap();
        list.close();
        list.reset();
        let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(98),
                Width: 256,
                Height: 256,
                Depth: 1,
                RowPitch: pitch as u32,
            },
        };
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(&back) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(&copy.texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        // SAFETY: an open list, live resources; the mapping spans the buffer.
        unsafe {
            list.list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
            list.close();
            host.execute(&[&list]);
            let mut data = std::ptr::null_mut();
            back.Map(0, None, Some(&mut data)).unwrap();
            let seen = std::slice::from_raw_parts(data.cast::<u8>(), pitch * rows);
            assert!(seen == expected.as_slice(), "level 0's blocks");
            back.Unmap(0, None);
        }
    }
}
