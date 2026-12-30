//! Command queues. Submitted lists run on the host GPU and are waited for,
//! so fence signals complete at once.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, QUEUE, S_OK, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

const QUEUE_IIDS: [Iid; 4] = [
    guid(
        0x0ec870a6,
        0x5d7e,
        0x4c22,
        [0x8c, 0xfc, 0x5b, 0xaa, 0xe0, 0x76, 0x16, 0xed],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct QueueDesc {
    kind: u32,
    priority: i32,
    flags: u32,
    nodes: u32,
}

static NEXT_PIX_OWNER: AtomicU64 = AtomicU64::new(1);

fn next_pix_owner() -> u64 {
    NEXT_PIX_OWNER.fetch_add(1, Ordering::Relaxed)
}

/// The title reads the list type right after the header.
#[repr(C)]
struct Queue {
    object: Object,
    kind: u32,
    desc: QueueDesc,
    /// What the queue was given after a wait for a fence that had not been
    /// reached, in order; it runs when the fence gets there.
    held: std::sync::Mutex<Vec<Held>>,
    /// The title's calls on the queue, in order, while a submission's lists
    /// ahead of its first cut are sent before the rest is queued
    /// (`REVIVE_THIN_PREFIX_SEND`, [`guest_order`]): taken before `held`.
    order: std::sync::Mutex<()>,
    /// Unique ID of this title queue so shared host queues can unwind and
    /// re-open scopes safely across interleaved `BeginEvent` / `EndEvent`
    /// and queue drops.
    pix_owner: u64,
    /// Set once [`crate::pix::QueueEventStack`] holds tracked scope or
    /// rejected-overflow state for this queue on its host queue.
    pix_active: AtomicBool,
}
const _: () = assert!(std::mem::offset_of!(Queue, kind) == 0x10);

impl Queue {
    fn record_pix_begin(&self, begin: impl FnOnce(u64) -> crate::pix::BeginOutcome) {
        if begin(self.pix_owner).is_tracked() {
            self.pix_active.store(true, Ordering::Release);
        }
    }

    fn record_pix_end(&self, end: impl FnOnce(u64)) {
        if self.pix_active.load(Ordering::Acquire) {
            end(self.pix_owner);
        }
    }

    fn drop_pix_owner(&mut self, drop_owner: impl FnOnce(u64, u32)) {
        if std::mem::replace(self.pix_active.get_mut(), false) {
            drop_owner(self.pix_owner, self.kind);
        }
    }

    fn drop_pix_with_cell(&mut self, cell: &std::sync::OnceLock<Option<crate::host::Host>>) {
        self.drop_pix_owner(|owner, kind| {
            if let Some(host) = crate::host::initialized(cell) {
                host.queue_pix_drop_owner(kind, owner);
            }
        });
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        self.drop_pix_with_cell(crate::host::host_cell());
    }
}

/// One queued PIX operation on a waiting title queue.
#[derive(Clone, Debug, PartialEq, Eq)]
enum PixOp {
    SetMarker(String),
    BeginEvent(String),
    EndEvent,
}

/// One thing a waiting queue holds back.
enum Held {
    /// The queue waits for the fence to reach the value.
    Wait(crate::fence::FenceRef, u64),
    /// A list of the next submission waits for a memory value.
    Value(crate::list::ValueWait),
    /// A submission: the lists' host sides, taken from the title's lists
    /// (which it may reset meanwhile), and the order they run in; and per
    /// host queue (`crate::queues`) the fence value from which the card has
    /// run what came before the bottom-of-pipe write that met a wait before
    /// it ([`value_met`]; 0: none).
    Run(Vec<crate::list::Detached>, Vec<usize>, [u64; 2]),
    /// A signal of the queue's, due after what it holds before it.
    Signal(crate::fence::FenceRef, u64),
    /// A PIX marker/event operation ordered behind held waits/submissions.
    Pix(PixOp),
}

/// The queues that hold something (their addresses). A queue is taken off
/// it and freed with this lock and [`RELEASING`] held ([`release`]): who
/// reads a queue through it holds one of the two.
static WAITING: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

/// One pass of [`release_held`] at a time. A queue's own submissions keep
/// their order without it: a pass holds the queue's `held` lock from
/// taking a submission off its front until the submission is sent, so a
/// second pass cannot send the one behind it first. What it orders is the
/// pass's last word, [`STANDS_AT_VALUE`]: each pass says whether a queue
/// is left standing at an unmet memory value, and with two passes at once
/// an older pass's "no" could land after a newer pass's "yes", and the
/// watcher ([`watch_values`]) would sleep while a queue stands at the gate.
/// It is held for the whole pass, waits for the card included, and is not
/// narrowed: every wait for the card inside a pass is also under the host's
/// submission lock (a submission sent or waited for, a settle for a value
/// wait), which any caller that could send work needs as well, so a
/// narrower lock would free no one to send. It also keeps a queue from
/// being freed while a pass reads it from its copy of [`WAITING`]
/// ([`release`]).
static RELEASING: std::sync::Mutex<()> = std::sync::Mutex::new(());
/// Set when a speculative `release_held(false, _)` sees `RELEASING` busy and
/// returns without blocking; the current holder re-checks after its pass.
static RECHECK: AtomicBool = AtomicBool::new(false);

/// Who waits to take [`RELEASING`] ([`RELEASE_WAITED`]'s places).
#[derive(Clone, Copy)]
pub(crate) enum Releaser {
    /// The title's queue calls: a submission, a wait, the release of a
    /// queue.
    Queue = 0,
    /// The title's present.
    Present = 1,
    /// A fence set at once by a signal (`crate::fence`): the title's
    /// signal on the fence, or a queue's that nothing holds back.
    Fence = 2,
    /// The thread that looks at the queues after a landing
    /// (`crate::host`).
    Helper = 3,
    /// The thread that watches the memory value a queue stands at
    /// ([`watch_values`]).
    Watcher = 4,
}

/// Since the last frame-rate line: microseconds spent waiting to take
/// [`RELEASING`], by [`Releaser`].
static RELEASE_WAITED: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// [`RELEASING`], taken for `by`, its wait counted.
fn releasing(by: Releaser) -> std::sync::MutexGuard<'static, ()> {
    let waiting = std::time::Instant::now();
    let one = lock(&RELEASING);
    RELEASE_WAITED[by as usize].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
    one
}

/// For the frame-rate line: [`RELEASE_WAITED`] since the last one, and
/// zeroed.
pub(crate) fn release_waited() -> [u64; 5] {
    RELEASE_WAITED.each_ref().map(|w| w.swap(0, Ordering::Relaxed))
}

/// Whether a queue stands at a wait for a memory value that is not met
/// ([`release_held`] says so each time it has looked): `0` = no, `1` = yes,
/// waited on via `WaitOnAddress` by [`watch_values`].
static STANDS_AT_VALUE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// How often the memory of a value wait a queue stands at is read.
const VALUE_WATCH: std::time::Duration = std::time::Duration::from_micros(100);

/// The thread that reads the memory value a queue stands at, while one
/// does, and has the queues looked at once it is met.
///
/// A queue's wait for a memory value is the card's on the console: the
/// card goes on when the value is there, whoever stored it. The title
/// stores one such value with its CPU, with no call of ours behind the
/// store: its CPU gate word, by a job that nothing on its CPU waits for.
/// Everything else that
/// looks at the queues is a call of the title's or a landing of ours
/// ([`release_held`]'s callers), and the title need not make one: its
/// render thread, in a synchronous texture read-back, submits and then
/// spins on its fence's memory, the signal of which the queue holds behind
/// the gate's wait. With the store after the last look, no frame followed
/// (five runs, the first frame of the world at a cap of
/// 60).
fn watch_values() {
    crate::host::frame_thread();
    loop {
        while STANDS_AT_VALUE.load(Ordering::Acquire) == 0 {
            let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
            let mut zero = 0u8;
            // SAFETY: `STANDS_AT_VALUE` is a static 1-byte `AtomicU8`.
            unsafe {
                windows_sys::Win32::System::Threading::WaitOnAddress(
                    (&raw const STANDS_AT_VALUE).cast::<std::ffi::c_void>(),
                    (&raw mut zero).cast::<std::ffi::c_void>(),
                    size_of::<u8>(),
                    windows_sys::Win32::System::Threading::INFINITE,
                );
            }
        }
        std::thread::sleep(VALUE_WATCH);
        // Without a wait for a lock a looker holds: it looks itself.
        let met = WAITING.try_lock().is_ok_and(|waiting| {
            waiting.iter().any(|&q| {
                // SAFETY: a live queue: one is freed and taken off the list with the list locked ([`release`]).
                let held = unsafe { &(*(q as *const Queue)).held };
                held.try_lock().is_ok_and(|held| matches!(held.first(), Some(Held::Value(wait)) if wait.met()))
            })
        });
        if met {
            static SEEN: AtomicU64 = AtomicU64::new(0);
            let seen = SEEN.fetch_add(1, Ordering::Relaxed) + 1;
            if seen <= 4 || seen.is_power_of_two() {
                tracing::debug!(
                    times = seen,
                    "queues: a memory value a queue stood at was stored with no call behind it; the queues are looked at"
                );
            }
            release_held(false, Releaser::Watcher);
        }
    }
}

/// Says whether a queue stands at an unmet wait for a memory value
/// ([`STANDS_AT_VALUE`]), and starts the thread that watches for it.
fn stands_at_value(stands: bool) {
    let next = u8::from(stands);
    if STANDS_AT_VALUE.load(Ordering::Acquire) == next {
        return;
    }
    if STANDS_AT_VALUE.swap(next, Ordering::AcqRel) == next {
        return;
    }
    if stands {
        static WATCHER: std::sync::Once = std::sync::Once::new();
        WATCHER.call_once(|| {
            if let Err(e) = std::thread::Builder::new().name("vx-value-wait".into()).spawn(watch_values) {
                tracing::warn!(error = %e, "queues: no thread to watch the memory values they wait for");
            }
        });
        // SAFETY: `STANDS_AT_VALUE` is a static 1-byte `AtomicU8`.
        unsafe {
            windows_sys::Win32::System::Threading::WakeByAddressSingle(
                (&raw const STANDS_AT_VALUE).cast::<std::ffi::c_void>(),
            );
        }
    }
}

/// Outcome of checking whether a queue must emit a D3D12
/// `ID3D12CommandQueue::Wait(fence, value)` on a monotonic fence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WaitDecision {
    /// Target value is `0` (initial fence state) — no GPU wait needed.
    Zero,
    /// This queue already waited on (or observed completion of) `>= value` on
    /// this monotonic fence — skip both `GetCompletedValue()` and `Queue::Wait`.
    AlreadyWaited,
    /// The fence has already completed `>= value` on the GPU — skip `Queue::Wait`.
    AlreadyCompleted { completed: u64 },
    /// Caller must issue `ID3D12CommandQueue::Wait(fence, value)` and then
    /// advance its watermark to `value`.
    IssueWait,
}

/// Decides whether a D3D12 `ID3D12CommandQueue::Wait(fence, value)` is needed
/// on a guaranteed-monotonic internal host fence (`fences[GRAPHICS]`,
/// `fences[COMPUTE]`, `copy_fence`, `tiles_fence`, etc.).
///
/// When `elide` is true and `completed() >= value` (ignoring the D3D12
/// device-removed sentinel `u64::MAX`), advances `*watermark` to
/// `(*watermark).max(done)` so subsequent waits for any value `<= done` skip
/// both `GetCompletedValue()` and `Queue::Wait`.
pub(crate) fn plan_monotonic_wait(
    elide: bool,
    watermark: &mut u64,
    value: u64,
    completed: impl FnOnce() -> u64,
) -> WaitDecision {
    if value == 0 {
        return WaitDecision::Zero;
    }
    if value <= *watermark {
        return WaitDecision::AlreadyWaited;
    }
    let done = completed();
    if done >= value {
        if elide && done != u64::MAX {
            *watermark = (*watermark).max(done);
        }
        return WaitDecision::AlreadyCompleted { completed: done };
    }
    WaitDecision::IssueWait
}

/// Returns true when a wait on a monotonic fence at `value` can be elided
/// without a persistent per-fence watermark (value is `0`, or `elide` is on
/// and `completed() >= value`, excluding D3D12's `u64::MAX` device-removed sentinel).
pub(crate) fn should_elide_completed_wait(
    elide: bool,
    value: u64,
    completed: impl FnOnce() -> u64,
) -> bool {
    if value == 0 {
        return true;
    }
    if !elide {
        return false;
    }
    let done = completed();
    done != u64::MAX && done >= value
}

/// Per-fence wait watermark tracker that safely handles non-monotonic fence
/// rewinds (`Signal(val < last_signalled)`): any rewind resets every queue's
/// cached watermark for that fence back to `0` so no post-rewind wait can ever
/// be falsely elided.
#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
struct RewindSafeFenceTrack<const N: usize> {
    last_signalled: u64,
    waited: [u64; N],
}

#[cfg(test)]
impl<const N: usize> RewindSafeFenceTrack<N> {
    const fn new(initial: u64) -> Self {
        Self {
            last_signalled: initial,
            waited: [0; N],
        }
    }

    /// Records a signal to `value`. If `value < last_signalled`, invalidates
    /// every queue's tracked watermark and returns `true`.
    fn on_signal(&mut self, value: u64) -> bool {
        let rewound = value < self.last_signalled;
        if rewound {
            self.waited = [0; N];
        }
        self.last_signalled = value;
        rewound
    }

    fn plan_wait(
        &mut self,
        queue: usize,
        elide: bool,
        value: u64,
        completed: impl FnOnce() -> u64,
    ) -> WaitDecision {
        plan_monotonic_wait(elide, &mut self.waited[queue], value, completed)
    }

    fn commit_wait(&mut self, queue: usize, value: u64) {
        self.waited[queue] = self.waited[queue].max(value);
    }
}

/// Pure gap check for coalescing two `Held::Run` parts on host queue `hq`:
/// given `after` of the current run, `other_ready` (highest `other_hq` fence
/// already free on `hq` without adding a wait or `bracketed` stall), and the
/// next run's `next_after`, verifies that `next_after[other_hq]` and every
/// intervening wait in `gap` are already satisfied within `free_other`.
/// Returns the updated `after` watermark pair on merge, or `None` to stop.
fn plan_coalesce_gap(
    hq: usize,
    after: [u64; 2],
    other_ready: u64,
    next_after: [u64; 2],
    gap: impl IntoIterator<Item = Option<[u64; 2]>>,
) -> Option<[u64; 2]> {
    let other_hq = 1 - hq;
    let free_other = after[other_hq].max(other_ready);
    if next_after[other_hq] > free_other {
        return None;
    }
    let mut extra_after = after;
    for met in gap {
        let met_after = met?;
        if met_after[other_hq] > free_other {
            return None;
        }
        extra_after[hq] = extra_after[hq].max(met_after[hq]);
        extra_after[other_hq] = extra_after[other_hq].max(met_after[other_hq]);
    }
    extra_after[hq] = extra_after[hq].max(next_after[hq]);
    extra_after[other_hq] = extra_after[other_hq].max(next_after[other_hq]);
    Some(extra_after)
}

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

// Queues wait for fences, and a list is cut into host lists at its waits
// for memory values (`crate::list::cut`): a queue runs a submission part by
// part ([`submit_cut`]), standing at each wait until the value is in
// memory, with everything recorded before the wait run and its
// bottom-of-pipe writes done, as on the console.
//
// Holding a submission whole made the title's queues wait for each other:
// a graphics submission was held for a value a compute list writes, and
// that compute list for a value an earlier list of the same graphics
// submission writes. Nothing moved until the present forced it, and the
// title reached its present only after waiting about 2.5 s, every frame
// (four runs: 2.4-2.9 s from the last submission to the present call,
// 13-32 ms before waits were honoured; the frame's main graphics
// submissions, 88 lists, ran forced, the compute lists before them).
// Held list by list a wait still held its whole list: the title's lists
// are chains of jobs, each behind a wait for a value another queue's list
// writes in the middle of its own chain (one frame: a compute
// list of 433 commands with 13 waits; graphics lists of the form "341
// dispatches, wait, draws"), so two lists each waited for a write behind
// the other's wait and only the present moved them, in the wrong order.
//
// A present runs what queues still hold: a wait is not kept across frames.

/// `REVIVE_THIN_PREFIX_SEND` can send a submission's lists ahead of its
/// first cut while the rest is translated ([`ThinBatch`]). Not with
/// diagnostics (their pass and capture views look at every host list before
/// the detach) or `REVIVE_SUBMIT_AHEAD` (its own line), and only with
/// submissions sent ahead ([`crate::host::late`]). Ported from
/// `skuza-oss/vodka` (`queue.rs`, GPL-3.0-or-later).
fn pipeline_enabled() -> bool {
    !cfg!(feature = "diagnostics")
        && crate::list::thin_prefix_send()
        && crate::host::late()
        && !crate::submitahead::on()
}

/// The title queue's guest order ([`Queue::order`]) with the prefix send on:
/// a signal, wait, present or submission on the queue waits while a
/// submission whose prefix went ahead has not queued the rest. Nothing (no
/// lock) with it off.
fn guest_order<'a>(this: This) -> Option<std::sync::MutexGuard<'a, ()>> {
    (!this.is_null() && pipeline_enabled()).then(|| lock(&queue(this).order))
}

/// One submission (Execute call) with the prefix send on: the lists ahead
/// of its first cut go to the card once translated, if the queue holds
/// nothing then, exactly as [`submit_cut`] would send them at once; the
/// queue's guest order is kept from then until the rest is on the queue's
/// line (`held`), the rewrite gate until the rest is translated. No lock of
/// the ready queue, a recording, the queue's `held` or the host's
/// submission is held while the rest is translated.
///
/// The prefix never waits for anything a title thread holds: it goes only
/// with no pipeline asked for being made, the rewrite gate open
/// (`crate::list::thin_prefix_open`: no global table rewrite registered, and
/// none takes a table lock until the rest is translated) and the queue's
/// guest order free at once (`try_lock`); else the submission goes as with
/// the switch off. The rest's translation then waits for no table write
/// lock, and every call waiting on the guest order waits only for this
/// submission's translation and the queueing of its rest, a rewrite at the
/// gate only for the translation ([`prefix_locks`]).
pub(crate) struct ThinBatch<'a> {
    host: &'a crate::host::Host,
    queue: &'a Queue,
    order: Option<std::sync::MutexGuard<'a, ()>>,
    /// The rewrite gate, kept open from the prefix until the rest is
    /// translated.
    open: Option<crate::list::ThinOpen>,
    /// The lists sent ahead (the first of the submission's lists).
    sent: usize,
    /// Their readbacks' hold for the submission's last part
    /// (`REVIVE_READBACKS_WHOLE`).
    split_held: Option<std::sync::Arc<crate::copyback::buffers::Held>>,
}

/// Why a prefix did not go ([`prefix_locks`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refused {
    /// A global table rewrite is under way (or registered), on this thread
    /// or another.
    Rewriting,
    /// Another call holds the title queue's guest order.
    QueueBusy,
    /// The queue holds work behind a wait: the lists would go behind it.
    QueueHeld,
    /// A pipeline asked for is being made (`crate::pipeline::asked_unmade`):
    /// the rest's translation could wait for its compile with the gate open,
    /// and a rewrite at the gate with it.
    PipelinePending,
}

/// What a prefix goes under, each only tried, in this order: no pipeline
/// asked for being made (`pipeline_pending` false), not inside a rewrite on
/// this thread, the rewrite gate open (`open`), the title queue's guest
/// order (`order`) free, then its `held` line, empty (`held_empty`). On a
/// refusal everything taken is let go again, the order before the gate.
fn prefix_locks<'a, O, H>(
    pipeline_pending: bool,
    rewriting_here: bool,
    open: impl FnOnce() -> Option<O>,
    order: &'a std::sync::Mutex<()>,
    held: &'a std::sync::Mutex<H>,
    held_empty: impl FnOnce(&H) -> bool,
) -> Result<(O, std::sync::MutexGuard<'a, ()>, std::sync::MutexGuard<'a, H>), Refused> {
    if pipeline_pending {
        return Err(Refused::PipelinePending);
    }
    if rewriting_here {
        return Err(Refused::Rewriting);
    }
    let open = open().ok_or(Refused::Rewriting)?;
    // (A poisoned order is left to the path with the switch off, which
    // takes it as it is.)
    let order = order.try_lock().map_err(|_| Refused::QueueBusy)?;
    let held = lock(held);
    if !held_empty(&held) {
        return Err(Refused::QueueHeld);
    }
    Ok((open, order, held))
}

impl ThinBatch<'_> {
    fn send_prefix(&mut self, lists: &[This]) {
        // Only when there is work for the card: else the submission sends
        // them as before.
        if !lists.iter().any(|&l| crate::list::host_lists_of(l).iter().any(|h| !h.untouched())) {
            return;
        }
        let taken = prefix_locks(
            crate::pipeline::asked_unmade(),
            crate::list::tables_rewriting(),
            crate::list::thin_prefix_open,
            &self.queue.order,
            &self.queue.held,
            |held| held.is_empty(),
        );
        let (open, order, held) = match taken {
            Ok(taken) => taken,
            Err(why) => {
                // `submit_cut` would hold them behind what the queue holds,
                // or the guest order or the gate is not free now.
                crate::submitcpu::prefix(
                    match why {
                        Refused::Rewriting => crate::submitcpu::Prefix::Rewriting,
                        Refused::QueueBusy => crate::submitcpu::Prefix::QueueBusy,
                        Refused::QueueHeld => crate::submitcpu::Prefix::QueueHeld,
                        Refused::PipelinePending => crate::submitcpu::Prefix::PipelinePending,
                    },
                    1,
                );
                return;
            }
        };
        crate::submitcpu::prefix(crate::submitcpu::Prefix::Sent, 1);
        self.open = Some(open);
        self.order = Some(order);
        // The cut list behind them has host lists (`Prefix` saw to it), as
        // `submit_cut` requires for this hold.
        if crate::copyback::buffers::whole_enabled() {
            let split = std::sync::Arc::new(crate::copyback::buffers::Held::default());
            for &l in lists {
                for h in crate::list::host_lists_of(l) {
                    h.hold_readbacks(std::sync::Arc::clone(&split), false);
                }
            }
            self.split_held = Some(split);
        }
        send_head(self.host, lists, self.queue.kind, held);
        self.sent = lists.len();
    }
}

/// Sends the lists that run at once (sent ahead, [`crate::host::late`]) to
/// the host queue of `kind`, split as prepared ([`crate::host::sendprep`])
/// or whole; `held` (the queue's) is let go once they are on the host queue.
fn send_head(host: &crate::host::Host, lists: &[This], kind: u32, held: std::sync::MutexGuard<'_, Vec<Held>>) {
    let to = crate::queues::for_kind(kind);
    // Keep `queue(this).held` across split groups so a concurrent signal or
    // wait on this title queue stays ordered behind every group (`q.held ->
    // host.submitted`, matching `drain_held`).
    let sent = crate::host::sendprep::execute(host, lists, to);
    drop(held);
    if !sent {
        // Sent to the card and not waited for: their host sides are taken
        // from the title's lists (which it may reset before they have run)
        // and come back, with their tables' slots, when they are settled.
        let (taken, order) = crate::list::detach(lists);
        host.execute_late(taken, order, to, [0; 2]);
    }
}

/// A submission to a queue whose lists are cut at their waits.
/// The lists before the first one that waits run at once if the queue
/// holds nothing; the rest goes behind what the queue holds, part by part
/// (`crate::list::detach_parts`): the waits of a part, then its host
/// lists. [`release_held`] runs the queue's line as far as the values are
/// there, now and whenever a submission has run. `sent`: the first lists,
/// up to the first cut, went already ([`ThinBatch`]), with `sent_held`
/// their readbacks' hold. `order`: the queue's guest order with the prefix
/// send on ([`guest_order`]), let go once the lists are sent or on the
/// queue's line: what the queue is given later is ordered behind them by
/// that line ([`hold`]) and the host's submissions, as with the switch
/// off, so the release that follows runs without it.
fn submit_cut(
    this: This,
    lists: &[This],
    sent: usize,
    sent_held: Option<std::sync::Arc<crate::copyback::buffers::Held>>,
    order: Option<std::sync::MutexGuard<'_, ()>>,
) {
    let Some(host) = crate::host::host() else {
        return;
    };
    // `REVIVE_SUBMIT_AHEAD=1`: detach host lists on the title thread and
    // prepare/submit on the dedicated layer thread.
    if crate::submitahead::on() {
        debug_assert_eq!(sent, 0, "no prefix send with submit-ahead");
        let began = std::time::Instant::now();
        let ahead = Ahead::take(this, lists);
        crate::dlssfg::submitted(lists);
        crate::submitahead::push_lists(ahead, began);
        return;
    }
    // A prefix sent ahead: the rest starts at its cut; nothing is sent again.
    let held = (sent == 0).then(|| lock(&queue(this).held));
    let first = if sent != 0 {
        sent
    } else if held.as_ref().is_some_and(|q| q.is_empty()) {
        lists
            .iter()
            .position(|&l| crate::list::cut_list(l))
            .unwrap_or(lists.len())
    } else {
        0
    };
    #[cfg(feature = "diagnostics")]
    crate::capture::op(this as usize, || {
        let named: Vec<String> = lists
            .iter()
            .map(|&l| match crate::list::host_list(l) {
                Some(h) => format!("{:#x}", std::ptr::from_ref(h) as usize),
                None => format!("title {l:?}"),
            })
            .collect();
        format!(
            "SUBMIT queue kind {:?} held {} lists {named:?} (the first {first} run at once, the rest part by part)",
            Some(queue(this).kind),
            first < lists.len()
        )
    });
    let split_held = if sent != 0 {
        sent_held
    } else if first < lists.len() && crate::copyback::buffers::whole_enabled() {
        let head_has_lists =
            first > 0 && lists[..first].iter().any(|&l| !crate::list::host_lists_of(l).is_empty());
        let tail_has_lists = lists[first..].iter().any(|&l| !crate::list::host_lists_of(l).is_empty());
        if head_has_lists && tail_has_lists {
            let held = std::sync::Arc::new(crate::copyback::buffers::Held::default());
            for &l in &lists[..first] {
                for h in crate::list::host_lists_of(l) {
                    h.hold_readbacks(std::sync::Arc::clone(&held), false);
                }
            }
            Some(held)
        } else {
            None
        }
    } else {
        None
    };
    let late = first > 0 && crate::host::late();
    if let Some(held) = held.filter(|_| late) {
        send_head(host, &lists[..first], queue(this).kind, held);
    } else if first > 0 && !late {
        debug_assert_eq!(sent, 0, "a prefix is sent only with submissions sent ahead");
        let now: Vec<_> = lists[..first]
            .iter()
            .flat_map(|&l| crate::list::host_lists_of(l))
            .collect();
        host.execute(&now);
        // They have run: their descriptor tables' slots are free again, as
        // on the path without cuts ([`execute`]). This path replaced that
        // one without the call, so the lists that run at once kept their
        // slots until the title's reset and the ring ran out as before
        // (one run: 3,143 of 15,942 tables refused in one frame).
        crate::list::tables_done(&lists[..first]);
    }
    // An upscaler dispatch among them is the one the next present's frame
    // generation goes by, whether its list runs now or is held at a wait:
    // the present runs what the queues still hold before it shows anything.
    crate::dlssfg::submitted(lists);
    if first < lists.len() {
        let parts = crate::list::detach_parts(&lists[first..]);
        if crate::copyback::buffers::whole_enabled() {
            let last_nonempty = parts.iter().rposition(|(_, taken, _)| !taken.is_empty());
            let nonempty_parts = parts.iter().filter(|(_, taken, _)| !taken.is_empty()).count();
            let held = split_held.or_else(|| {
                (nonempty_parts >= 2).then(|| std::sync::Arc::new(crate::copyback::buffers::Held::default()))
            });
            if let (Some(held), Some(last_idx)) = (held, last_nonempty) {
                for (idx, (_, taken, _)) in parts.iter().enumerate() {
                    for d in taken {
                        d.host().hold_readbacks(std::sync::Arc::clone(&held), idx == last_idx);
                    }
                }
            }
        }
        static SEEN: AtomicU64 = AtomicU64::new(0);
        if SEEN.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::debug!(
                kind = queue(this).kind,
                lists = lists.len(),
                run_at_once = first,
                parts = parts.len(),
                waits = parts.iter().map(|p| p.0.len()).sum::<usize>(),
                "queues: a submission is given to its queue part by part (its lists wait for memory values)"
            );
        }
        {
            let mut held = lock(&queue(this).held);
            for (waits, taken, order) in parts {
                held.extend(waits.into_iter().map(Held::Value));
                held.push(Held::Run(taken, order, [0; 2]));
            }
        }
        let mut waiting = lock(&WAITING);
        if !waiting.contains(&(this as usize)) {
            waiting.push(this as usize);
        }
    }
    drop(order);
    // What ran may be what another queue waits for, and what was just
    // given to the queue may be free to run already.
    release_held(false, Releaser::Queue);
}

/// `REVIVE_SUBMIT_AHEAD` (`crate::submitahead`): detached title submission
/// sent on the dedicated layer thread (ported from `iceboerg00/larp-amd`,
/// GPL-3.0-or-later).
pub(crate) struct Ahead {
    queue: usize,
    to: usize,
    head: Vec<(Vec<crate::list::Detached>, Vec<usize>)>,
    tail: crate::list::Parts,
    lists: usize,
}

// SAFETY: detached host command lists are Send, and the queue stays live until
// `release`, which drains `submitahead` first.
unsafe impl Send for Ahead {}

impl Ahead {
    fn take(this: This, lists: &[This]) -> Ahead {
        let cut = lists.iter().position(|&l| crate::list::cut_list(l)).unwrap_or(lists.len());
        let head = if cut > 0 { vec![crate::list::detach(&lists[..cut])] } else { Vec::new() };
        let tail = if cut < lists.len() { crate::list::detach_parts(&lists[cut..]) } else { Vec::new() };
        if crate::copyback::buffers::whole_enabled() {
            let total_nonempty = head.iter().filter(|(t, _)| !t.is_empty()).count()
                + tail.iter().filter(|(_, t, _)| !t.is_empty()).count();
            if total_nonempty >= 2 {
                let held = std::sync::Arc::new(crate::copyback::buffers::Held::default());
                let mut seen = 0usize;
                for (taken, _) in &head {
                    if taken.is_empty() {
                        continue;
                    }
                    seen += 1;
                    let is_last = seen == total_nonempty;
                    for d in taken {
                        d.host().hold_readbacks(std::sync::Arc::clone(&held), is_last);
                    }
                }
                for (_, taken, _) in &tail {
                    if taken.is_empty() {
                        continue;
                    }
                    seen += 1;
                    let is_last = seen == total_nonempty;
                    for d in taken {
                        d.host().hold_readbacks(std::sync::Arc::clone(&held), is_last);
                    }
                }
            }
        }
        Ahead {
            queue: this as usize,
            to: crate::queues::for_kind(queue(this).kind),
            head,
            tail,
            lists: lists.len(),
        }
    }

    pub(crate) fn lists(&self) -> usize {
        self.lists
    }

    pub(crate) fn run(self) {
        let this = self.queue as This;
        let Some(host) = crate::host::host() else {
            return;
        };
        let (now, behind) = if lock(&queue(this).held).is_empty() {
            (self.head, Vec::new())
        } else {
            (Vec::new(), self.head)
        };
        for (taken, order) in now {
            host.execute_late(taken, order, self.to, [0; 2]);
        }
        let mut pushed = false;
        {
            let mut held = lock(&queue(this).held);
            for (taken, order) in behind {
                held.push(Held::Run(taken, order, [0; 2]));
                pushed = true;
            }
            for (waits, taken, order) in self.tail {
                held.extend(waits.into_iter().map(Held::Value));
                held.push(Held::Run(taken, order, [0; 2]));
                pushed = true;
            }
        }
        if pushed {
            let mut waiting = lock(&WAITING);
            if !waiting.contains(&(this as usize)) {
                waiting.push(this as usize);
            }
        }
        release_held(false, Releaser::Queue);
    }
}

/// Adds `what()` to what the queue holds, if it holds anything (it waits
/// for a fence): whether it was added.
fn hold(this: This, what: impl FnOnce() -> Held) -> bool {
    if this.is_null() {
        return false;
    }
    let mut held = lock(&queue(this).held);
    if held.is_empty() {
        return false;
    }
    held.push(what());
    true
}

fn drain_held(all: bool) {
    drain_held_with(all, emit_pix_op);
}

fn drain_held_with(all: bool, mut on_pix: impl FnMut(&Queue, PixOp)) {
    // Whether a queue is left standing at a memory value: the last pass
    // over the queues says (it moves nothing).
    let mut at_value;
    loop {
        at_value = false;
        let queues = lock(&WAITING).clone();
        let mut moved = false;
        for q in queues {
            // SAFETY: a live queue: one is freed and taken off the list
            // only with `RELEASING` held, which this pass holds
            // ([`release`]).
            let held = unsafe { &(*(q as *const Queue)).held };
            let mut held = lock(held);
            loop {
                let met = match held.first() {
                    None => break,
                    Some(Held::Wait(fence, value))
                        if !all && crate::fence::value(fence.as_this()) < *value =>
                    {
                        break;
                    }
                    Some(Held::Value(wait)) => match value_met(wait) {
                        None if !all => {
                            at_value = true;
                            break;
                        }
                        met => met,
                    },
                    Some(_) => None,
                };
                match held.remove(0) {
                    Held::Wait(..) => {}
                    Held::Value(wait) => {
                        // The part behind the wait goes behind the write
                        // that meets it, on whichever host queue.
                        if let Some(after) = met
                            && let Some(Held::Run(_, _, behind)) = held.iter_mut().find(|h| matches!(h, Held::Run(..)))
                        {
                            for (b, a) in behind.iter_mut().zip(after) {
                                *b = (*b).max(a);
                            }
                        }
                        // Passed at a present without being met: what the
                        // queue stood at.
                        if all && met.is_none() {
                            static SEEN: AtomicU64 = AtomicU64::new(0);
                            if SEEN.fetch_add(1, Ordering::Relaxed) < 16 {
                                tracing::warn!(
                                    queue = format_args!("{q:#x}"),
                                    ?wait,
                                    "queues: a wait for a memory value was not met at a present; the queue runs on"
                                );
                            }
                        }
                    }
                    Held::Run(mut lists, mut order, mut after) => {
                        // Diagnostics: the fed heap's check names the
                        // lists a released part (`crate::heapfeed::Released`).
                        #[cfg(feature = "diagnostics")]
                        let _released = crate::heapfeed::Released::part();
                        // Coalesce immediately following `Held::Run` parts separated only by
                        // already-met `Held::Value` (and, with
                        // `REVIVE_ELIDE_REDUNDANT_QUEUE_WAITS`, already-met `Held::Wait`)
                        // waits that require no stricter cross-queue wait than
                        // `after[other_hq].max(other_ready)`, eliminating redundant
                        // `Host::submit`, `card_before`, `copyback`, and
                        // `ExecuteCommandLists` boundaries without weakening ordering or
                        // delaying async-compute overlap.
                        if crate::host::late() {
                            // SAFETY: a live queue, as above.
                            let kind = unsafe { (*(q as *const Queue)).kind };
                            let hq = crate::queues::for_kind(kind);
                            let elide = crate::submitcpu::elide_redundant_queue_waits();
                            let other_ready = if elide {
                                crate::host::host().map_or(0, |host| host.other_queue_coalesce_floor(hq))
                            } else {
                                0
                            };
                            loop {
                                let waits = held
                                    .iter()
                                    .take_while(|h| {
                                        matches!(h, Held::Value(_))
                                            || (elide && matches!(h, Held::Wait(..)))
                                    })
                                    .count();
                                let Some(next_after) = (match held.get(waits) {
                                    Some(Held::Run(_, next_order, _))
                                        if elide && order.len() + next_order.len() > 64 =>
                                    {
                                        None
                                    }
                                    Some(Held::Run(_, _, a)) => Some(*a),
                                    _ => None,
                                }) else {
                                    break;
                                };
                                let Some(merged_after) = plan_coalesce_gap(
                                    hq,
                                    after,
                                    other_ready,
                                    next_after,
                                    held[..waits].iter().map(|h| match h {
                                        Held::Value(w) => value_met(w),
                                        Held::Wait(fence, value) => {
                                            (crate::fence::value(fence.as_this()) >= *value).then_some([0; 2])
                                        }
                                        _ => None,
                                    }),
                                ) else {
                                    break;
                                };
                                #[cfg(feature = "diagnostics")]
                                if waits > 0 {
                                    crate::copystat::add(crate::copystat::C::PartsTogether, 1);
                                }
                                if elide {
                                    crate::submitcpu::runs_coalesced();
                                }
                                held.drain(..waits);
                                if let Held::Run(next_lists, next_order, _) = held.remove(0) {
                                    let base = lists.len();
                                    lists.extend(next_lists);
                                    order.extend(next_order.into_iter().map(|i| base + i));
                                    after = merged_after;
                                }
                            }
                        }
                        #[cfg(feature = "diagnostics")]
                        crate::capture::op(q, || {
                            format!(
                                "RUN held submission of {} lists (forced {all})",
                                order.len()
                            )
                        });
                        if crate::host::late()
                            && let Some(host) = crate::host::host()
                        {
                            // Not waited for: the host keeps the lists
                            // until they are settled.
                            // SAFETY: a live queue, as above.
                            let kind = unsafe { (*(q as *const Queue)).kind };
                            host.execute_late(lists, order, crate::queues::for_kind(kind), after);
                        } else {
                            let _ = after;
                            let ran = {
                                let runs: Vec<&crate::host::HostList> =
                                    order.iter().map(|&i| lists[i].host()).collect();
                                match crate::host::host() {
                                    Some(host) => {
                                        host.execute(&runs);
                                        true
                                    }
                                    None => false,
                                }
                            };
                            // They have run: their host lists are used again.
                            if ran {
                                crate::list::recycle(lists, &order);
                            }
                        }
                        if all {
                            #[cfg(feature = "diagnostics")]
                            crate::copystat::add(crate::copystat::C::Forced, 1);
                            static ONCE: AtomicBool = AtomicBool::new(false);
                            if !ONCE.swap(true, Ordering::Relaxed) {
                                tracing::warn!(
                                    "queues: a queue still held a submission at a present; its fence was not reached"
                                );
                            }
                        }
                    }
                    // Behind what was sent to the card and not waited
                    // for, if anything was.
                    Held::Signal(fence, value) => {
                        if !crate::host::late_signal(fence.as_usize(), value) {
                            crate::fence::set(fence.as_this(), value);
                        }
                    }
                    Held::Pix(op) => {
                        // SAFETY: `q` is a live `Queue` kept alive while `drain_held` runs.
                        let q_ref = unsafe { &*(q as *const Queue) };
                        on_pix(q_ref, op);
                    }
                }
                moved = true;
            }
            if held.is_empty() {
                lock(&WAITING).retain(|&w| w != q);
            }
        }
        if !moved {
            break;
        }
    }
    stands_at_value(at_value);
}

/// Runs what waiting queues hold as far as their fences have been reached
/// (`all`: all of it), each queue's in the order it was given. Called
/// where a fence may have moved: after a signal and after a submission (a
/// list's bottom-of-pipe write may be into a fence), never from inside
/// one. `by` says who calls, for the count of waits to take
/// [`RELEASING`].
pub(crate) fn release_held(all: bool, by: Releaser) {
    if lock(&WAITING).is_empty() {
        return;
    }
    let opt = crate::perf_flags::opt_release_held();
    let _zones = crate::submitzones::enter(crate::submitzones::Place::Release);
    // Only speculative queue/helper/watcher passes may return on contention;
    // fence signals stay synchronous so a rapid fence rewind cannot hide an
    // intermediate signal value, and present drains synchronously.
    let mut guard = if opt && !all && !matches!(by, Releaser::Fence | Releaser::Present) {
        RECHECK.store(true, Ordering::SeqCst);
        match RELEASING.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return,
        }
    } else {
        releasing(by)
    };
    loop {
        RECHECK.store(false, Ordering::SeqCst);
        drain_held(all);
        drop(guard);
        if !crate::perf_flags::opt_release_held() || !RECHECK.load(Ordering::SeqCst) {
            break;
        }
        guard = match RELEASING.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => break,
        };
    }
}

/// At a present: runs the normal pass (when `late`) and then the forced pass
/// under a single `RELEASING` guard so a ready producer is always submitted
/// before any consumer is forced past an unmet wait.
fn release_held_at_present(late: bool) {
    if lock(&WAITING).is_empty() {
        return;
    }
    let _zones = crate::submitzones::enter(crate::submitzones::Place::Release);
    let guard = releasing(Releaser::Present);
    RECHECK.store(false, Ordering::SeqCst);
    if late {
        drain_held(false);
    }
    drain_held(true);
    drop(guard);
    if crate::perf_flags::opt_release_held() && RECHECK.load(Ordering::SeqCst) {
        release_held(false, Releaser::Present);
    }
}

/// What each waiting queue holds, for the stall report (`crate::stall`):
/// its kind, what it stands at with the value there now, and what is
/// behind that. A title thread that waits for a fence a queue holds a
/// signal of, before the present that would run the queue on, waits for
/// good (the title's synchronous texture read-back does, in three runs).
/// Looks without waiting: a lock found held is said.
pub(crate) fn held_report() -> Vec<String> {
    let Ok(waiting) = WAITING.try_lock() else {
        return vec!["queues: the list of waiting queues is locked".into()];
    };
    let mut lines = Vec::new();
    for &q in waiting.iter() {
        // SAFETY: a live queue: one is freed and taken off the list with the list locked ([`release`]).
        let queue = unsafe { &*(q as *const Queue) };
        let Ok(held) = queue.held.try_lock() else {
            lines.push(format!("queue {q:#x} kind {}: what it holds is locked", queue.kind));
            continue;
        };
        let stands = match held.first() {
            None => "nothing".to_string(),
            Some(Held::Wait(fence, value)) => {
                format!(
                    "a wait for the fence {:#x} to reach {value} (now {})",
                    fence.as_usize(),
                    crate::fence::value(fence.as_this())
                )
            }
            Some(Held::Value(wait)) => format!("{wait:?} (in memory now: {:?})", wait.now()),
            Some(Held::Run(_, order, _)) => format!("a submission of {} lists", order.len()),
            Some(Held::Signal(fence, value)) => {
                format!("a signal of the fence {:#x} to {value}", fence.as_usize())
            }
            Some(Held::Pix(op)) => match op {
                PixOp::SetMarker(name) => format!("a PIX marker ({name})"),
                PixOp::BeginEvent(name) => format!("a PIX event ({name})"),
                PixOp::EndEvent => "a PIX event end".to_string(),
            },
        };
        let count = |f: fn(&Held) -> bool| held.iter().filter(|h| f(h)).count();
        let signals: Vec<String> = held
            .iter()
            .filter_map(|h| match h {
                Held::Signal(fence, value) => Some(format!(
                    "{:#x} to {value} (now {})",
                    fence.as_usize(),
                    crate::fence::value(fence.as_this())
                )),
                _ => None,
            })
            .take(4)
            .collect();
        lines.push(format!(
            "queue {q:#x} kind {} stands at {stands}; behind it {} fence waits, {} value waits, {} submissions, {} signals {signals:?}",
            queue.kind,
            count(|h| matches!(h, Held::Wait(..))),
            count(|h| matches!(h, Held::Value(_))),
            count(|h| matches!(h, Held::Run(..))),
            count(|h| matches!(h, Held::Signal(..))),
        ));
    }
    lines
}

/// Whether a queue may pass `wait`: memory holds the value, or, with
/// submissions sent to the card without a wait (`crate::host::late`), it
/// will once those in the air have run. If it may, per host queue the
/// fence value from which the card has run what came before the
/// bottom-of-pipe write that meets it (0: none), which the part behind the
/// wait goes behind.
fn value_met(wait: &crate::list::ValueWait) -> Option<[u64; 2]> {
    if wait.met() {
        return Some([0; 2]);
    }
    if crate::host::late() { crate::host::late_met(wait) } else { None }
}

fn queue<'a>(this: This) -> &'a Queue {
    // SAFETY: called from queue methods only.
    unsafe { &*this.cast::<Queue>() }
}

pub(crate) extern "system" fn create(
    _: This,
    desc: *const QueueDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(?desc, "queues: command queue made");
    let queue = Box::new(Queue {
        object: if crate::device::newer() {
            Object::new(&NEWER_FUNCTIONS)
        } else {
            Object::new(&FUNCTIONS)
        },
        kind: desc.kind,
        desc,
        held: Default::default(),
        order: Default::default(),
        pix_owner: next_pix_owner(),
        pix_active: AtomicBool::new(false),
    });
    object::hand_out(QUEUE, queue, iid, &QUEUE_IIDS, out)
}

/// The console's queue description: an engine or pipe and a queue on it
/// in place of PC's priority and node mask.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct QueueDescX {
    kind: u32,
    flags: u32,
    engine_or_pipe: u32,
    queue: u32,
}

/// Device method `CreateCommandQueueX`. The host picks engines itself, so
/// the queue is created as on PC.
pub(crate) extern "system" fn create_x(
    this: This,
    desc: *const QueueDescX,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&x) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(desc = ?x, "queues: console command queue made");
    let desc = QueueDesc {
        kind: x.kind,
        priority: 0,
        flags: x.flags,
        nodes: 1,
    };
    create(this, &desc, iid, out)
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        QUEUE,
        iid,
        object::is(iid, &QUEUE_IIDS).then_some(this),
        out,
    )
}
/// The title's release of a queue reference. The last one frees the queue,
/// which may still be in [`WAITING`]; whoever reads a queue through that
/// list holds [`RELEASING`] (a pass of [`release_held`], from its copy of
/// the list to its end) or the list's own lock (the memory value watcher,
/// the stall report). So the last release takes both, in a pass's order,
/// takes the queue off the list and frees it before either is let go: no
/// one finds it there freed. A release that leaves a reference takes
/// neither.
extern "system" fn release(this: This) -> u32 {
    let mut held_releasing = false;
    let count = object::release_boxed_held::<Queue, _>(this, || {
        crate::submitahead::drain(crate::submitahead::Drain::Release);
        let one = releasing(Releaser::Queue);
        held_releasing = true;
        let mut waiting = lock(&WAITING);
        waiting.retain(|&q| q != this as usize);
        (one, waiting)
    });
    // Hand off any speculative rescan that saw `RELEASING` busy while this
    // queue was being destroyed.
    if held_releasing && RECHECK.load(Ordering::SeqCst) {
        release_held(false, Releaser::Queue);
    }
    count
}

/// Runs the lists' host lists and waits for them (decision 0007). A queue
/// that waits for a fence keeps them until the fence is reached.
extern "system" fn execute(this: This, count: u32, lists: *const This) {
    if lists.is_null() {
        return;
    }
    let _timed = crate::framewaits::call(crate::framewaits::Call::Execute);
    if let Some(host) = crate::host::host() {
        // SAFETY: the title passes `count` lists.
        let lists = unsafe { std::slice::from_raw_parts(lists, count as usize) };
        // Lists whose calls are written down (`REVIVE_DEFER_LISTS`): the lists
        // of ours translated from them.
        let made;
        let mut batch = None;
        let lists = if crate::list::thin_on() {
            made = if !this.is_null() && lists.len() > 1 && pipeline_enabled() {
                let mut call = ThinBatch { host, queue: queue(this), order: None, open: None, sent: 0, split_held: None };
                let translated = crate::list::thin_submitted_prefix(lists, |ready| call.send_prefix(ready));
                // The rest is translated: nothing of this submission reads a
                // table from here on, so a rewrite waiting at the gate goes
                // now, not after the rest's queueing and the sends and
                // settles behind it (`submit_cut`), which wait for no table
                // lock (they run so with the switch off, under the guest
                // order and with no gate).
                drop(call.open.take());
                batch = Some(call);
                translated
            } else {
                crate::list::thin_submitted(lists)
            };
            &made[..]
        } else {
            lists
        };
        vx_tracy::title_thread_name("title: submits");
        let _zones = crate::submitzones::enter(crate::submitzones::Place::Queue);
        #[cfg(feature = "diagnostics")]
        crate::passes::submitted(
            this as usize,
            if this.is_null() { u32::MAX } else { queue(this).kind },
            lists.iter().flat_map(|&l| crate::list::host_parts(l)),
        );
        if !this.is_null() {
            let began = std::time::Instant::now();
            // With the prefix send: the guest order taken when the prefix
            // went, else taken now, until the rest is on the queue's line
            // (`submit_cut` lets it go then). The gate went once the rest
            // was translated (above).
            let (sent, order, sent_held) =
                batch.map_or((0, None, None), |call| (call.sent, call.order, call.split_held));
            let order = order.or_else(|| guest_order(this));
            submit_cut(this, lists, sent, sent_held, order);
            if crate::list::thin_on() {
                crate::list::thin_sent(began.elapsed());
            }
            return;
        }
        crate::submitahead::drain(crate::submitahead::Drain::Other);
        let kept = hold(this, || {
            let (taken, order) = crate::list::detach(lists);
            Held::Run(taken, order, [0; 2])
        });
        // Diagnostics: the order submissions are made in, next to the
        // commands of the frame's `ops` file (which are in recording order).
        #[cfg(feature = "diagnostics")]
        crate::capture::op(this as usize, || {
            let kind = (!this.is_null()).then(|| queue(this).kind);
            // The lists as the frame's other lines name them (their host sides).
            let named: Vec<String> = lists
                .iter()
                .map(|&l| match crate::list::host_list(l) {
                    Some(h) => format!("{:#x}", std::ptr::from_ref(h) as usize),
                    None => format!("title {l:?}"),
                })
                .collect();
            format!("SUBMIT queue kind {kind:?} held {kept} lists {named:?}")
        });
        if kept {
            return;
        }
        let host_lists: Vec<_> = lists
            .iter()
            .flat_map(|&l| crate::list::host_lists_of(l))
            .collect();
        host.execute(&host_lists);
        crate::list::tables_done(lists);
        // What the lists wrote at the bottom of the pipe may be a fence
        // another queue waits for.
        release_held(false, Releaser::Queue);
        return;
    }
    let _ = this;
    static ONCE: AtomicBool = AtomicBool::new(false);
    if !ONCE.swap(true, Ordering::Relaxed) {
        tracing::warn!(count, "queues: command lists submitted with no host device to run them");
    }
}

/// A present's plane as the title fills it (`frame_submit_thread_main`,
/// 72 bytes each): frame token, the plane's resources, then the part of
/// each that is shown and where on the screen (the title gives the whole
/// of one resource over the whole screen, `crate::planes`) and its colour
/// space.
#[repr(C)]
pub(crate) struct Plane {
    token: u64,
    count: u32,
    resources: *const This,
    _source: *const u8,
    _placement: *const u8,
    colour_space: u32,
    _rest: [u32; 7],
}
const _: () = assert!(std::mem::size_of::<Plane>() == 72);
/// The colour space a plane in HDR10 has: PQ over BT.2020
/// (`DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`).
const HDR10_COLOUR_SPACE: u32 = 12;
/// Submission tagged with the frame it belongs to `(count, lists, frame
/// token, flags)`; frames are paced elsewhere, so it runs as a plain one.
extern "system" fn execute_x(this: This, count: u32, lists: *const This, _token: u64, _flags: u32) {
    execute(this, count, lists);
}
/// Signal with sync settings for the top and bottom of the pipe; our
/// submissions are complete when they return, so it signals at once.
extern "system" fn signal2_x(
    this: This,
    fence: This,
    value: u64,
    _bottom: *const u8,
    _top: *const u8,
) -> HRESULT {
    signal(this, fence, value)
}
fn pix_op_from(marker: crate::pix::DecodedMarker) -> PixOp {
    match marker.kind {
        crate::pix::EventKind::SetMarker => PixOp::SetMarker(marker.name),
        crate::pix::EventKind::BeginEvent => PixOp::BeginEvent(marker.name),
        crate::pix::EventKind::EndEvent => PixOp::EndEvent,
    }
}

fn emit_pix_op(q: &Queue, op: PixOp) {
    let Some(host) = crate::host::host() else {
        return;
    };
    match op {
        PixOp::SetMarker(name) => host.queue_pix_set_marker(q.kind, &name),
        PixOp::BeginEvent(name) => {
            q.record_pix_begin(|owner| host.queue_pix_begin_event(q.kind, owner, &name));
        }
        PixOp::EndEvent => {
            q.record_pix_end(|owner| host.queue_pix_end_event(q.kind, owner));
        }
    }
}

fn apply_pix_marker(this: This, marker: crate::pix::DecodedMarker) {
    if !this.is_null() && crate::pix::forward_enabled() && crate::submitahead::busy() {
        let q = this as usize;
        crate::submitahead::push_call(move || {
            apply_pix_marker_with(q as This, marker, true, emit_pix_op);
        });
        return;
    }
    apply_pix_marker_with(this, marker, crate::pix::forward_enabled(), emit_pix_op);
}

fn apply_pix_marker_with(
    this: This,
    marker: crate::pix::DecodedMarker,
    forward: bool,
    emit_now: impl FnOnce(&Queue, PixOp),
) {
    crate::pix::log_marker("queue", &marker);
    if !forward || this.is_null() {
        return;
    }
    let q = queue(this);
    let op = pix_op_from(marker);
    let mut held = lock(&q.held);
    if !held.is_empty() {
        held.push(Held::Pix(op));
        return;
    }
    drop(held);
    emit_now(q, op);
}

extern "system" fn set_marker(
    this: This,
    metadata: u32,
    data: *const std::ffi::c_void,
    size: u32,
) {
    // SAFETY: caller passes `data` readable for `size` bytes (or null/0) while queued.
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
    // SAFETY: caller passes `data` readable for `size` bytes (or null/0) while queued.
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
    // SAFETY: caller passes `data` readable for `size` bytes (or null/0) while queued.
    if let Some(decoded) = unsafe { crate::pix::decode_gpu_marker_ptr(opcode, data, size) } {
        apply_pix_marker(this, decoded);
    }
}

extern "system" fn insert_timing_marker(_this: This, opcode: u8) {
    if crate::pix::enabled() {
        crate::pix::log_timing_marker("queue", opcode);
    }
}
extern "system" fn signal(this: This, fence: This, value: u64) -> HRESULT {
    if fence.is_null() {
        return E_INVALIDARG;
    }
    let _zones = crate::submitzones::enter(crate::submitzones::Place::Signal);
    let _timed = crate::framewaits::call(crate::framewaits::Call::Signal);
    let _order = guest_order(this);
    crate::framewaits::signalled(fence as usize, value);
    crate::fence::submitted(fence, value);
    if !this.is_null() && crate::submitahead::busy() {
        let (queue, fence) = (this as usize, crate::fence::FenceRef::retain(fence));
        crate::submitahead::push_call(move || {
            let _ = signal_now(queue as This, fence.as_this(), value);
        });
        return S_OK;
    }
    signal_now(this, fence, value)
}

fn signal_now(this: This, fence: This, value: u64) -> HRESULT {
    // A queue that waits signals after what it holds.
    if hold(this, || Held::Signal(crate::fence::FenceRef::retain(fence), value)) {
        return S_OK;
    }
    // Behind the submissions sent to the card and not waited for: the
    // fence is set when they are settled.
    if crate::host::late_signal(fence as usize, value) {
        return S_OK;
    }
    let _ = this;
    crate::fence::signal(fence, value)
}
/// From here on the queue runs nothing it is given until `fence` reaches
/// `value`: how the console orders work between queues (the title's
/// compute queue waits for the depth the graphics queue draws). Our
/// submissions run when they are made, so a wait for a value already
/// reached is nothing; otherwise what the queue is given next is held
/// ([`Held`]) until a signal or a list's bottom-of-pipe write gets the
/// fence there.
extern "system" fn wait(this: This, fence: This, value: u64) -> HRESULT {
    if fence.is_null() {
        return E_INVALIDARG;
    }
    let _zones = crate::submitzones::enter(crate::submitzones::Place::Wait);
    let _timed = crate::framewaits::call(crate::framewaits::Call::Wait);
    let _order = guest_order(this);
    if !this.is_null() && crate::submitahead::busy() {
        let (queue, fence) = (this as usize, crate::fence::FenceRef::retain(fence));
        crate::submitahead::push_call(move || wait_now(queue as This, fence.as_this(), value));
        return S_OK;
    }
    wait_now(this, fence, value);
    S_OK
}

fn wait_now(this: This, fence: This, value: u64) {
    if !this.is_null() {
        let now = crate::fence::value(fence);
        // Whether the title uses this at all (the first calls).
        {
            static CALLS: AtomicU64 = AtomicU64::new(0);
            if CALLS.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::debug!(kind = queue(this).kind, now, value, "queues: a queue is told to wait for a fence");
            }
        }
        #[cfg(feature = "diagnostics")]
        crate::capture::op(this as usize, || format!("WAIT queue kind {} for fence {fence:?} value {value} (now {now})", queue(this).kind));
        let behind = {
            let mut held = lock(&queue(this).held);
            let behind = !held.is_empty() || now < value;
            if behind {
                held.push(Held::Wait(crate::fence::FenceRef::retain(fence), value));
            }
            behind
        };
        if behind {
            static SEEN: AtomicU64 = AtomicU64::new(0);
            if SEEN.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::debug!(
                    kind = queue(this).kind,
                    now,
                    value,
                    "queues: a queue waits for a fence not reached yet"
                );
            }
        }
        if behind {
            {
                let mut waiting = lock(&WAITING);
                if !waiting.contains(&(this as usize)) {
                    waiting.push(this as usize);
                }
            }
            // The fence may have got there meanwhile.
            release_held(false, Releaser::Queue);
        }
    }
    let _ = (this, value);
}
/// Ticks per second of GPU timestamps (see [`Written::GpuTimestamp`]).
extern "system" fn timestamp_frequency(_: This, out: *mut u64) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null.
    unsafe { out.write(TIMESTAMP_FREQUENCY) };
    S_OK
}
const TIMESTAMP_FREQUENCY: u64 = 100_000_000;

/// What a list's bottom-of-pipe write stores when the list has run.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Written {
    Value(u64),
    /// The GPU clock: [`TIMESTAMP_FREQUENCY`] ticks per second since the
    /// process started (our GPU work is done on the CPU's timeline).
    GpuTimestamp,
    /// The CPU's performance counter.
    SystemTimestamp,
    /// The qword at this address of a mapped host buffer the list keeps,
    /// as the list's work left it (a host structure's compacted size).
    Mapped(usize),
    /// The answer of a title query at this address (`crate::query`), as
    /// the lists that counted it left it.
    Answer(usize),
    /// Into the layer's own memory, not the title's (`crate::query`'s
    /// answers): this value.
    Own(u64),
    /// Into the layer's own memory: the qword there plus the one at this
    /// address of a mapped host buffer the list keeps (a host query's
    /// count).
    Add(usize),
}

impl Written {
    /// Stores the low `bytes` (4 or 8) of the value at `at`.
    pub(crate) fn write(self, at: *mut u8, bytes: usize) {
        // The layer's own words: an aligned qword held while the list that
        // writes it is.
        let own = || {
            // SAFETY: as above.
            unsafe { &*at.cast::<std::sync::atomic::AtomicU64>() }
        };
        match self {
            Written::Own(v) => {
                own().store(v, std::sync::atomic::Ordering::Relaxed);
                return;
            }
            Written::Add(from) => {
                // SAFETY: a qword of a mapping the list keeps.
                let n = unsafe { std::ptr::read_volatile(from as *const u64) };
                own().fetch_add(n, std::sync::atomic::Ordering::Relaxed);
                return;
            }
            _ => {}
        }
        let value = match self {
            Written::Value(v) => v,
            Written::GpuTimestamp => {
                static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
                let elapsed = START.get_or_init(std::time::Instant::now).elapsed();
                (elapsed.as_nanos() / (1_000_000_000 / u128::from(TIMESTAMP_FREQUENCY))) as u64
            }
            Written::SystemTimestamp => system_timestamp(),
            // SAFETY: a mapped buffer the list keeps until its reset.
            Written::Mapped(from) => unsafe { std::ptr::read_volatile(from as *const u64) },
            Written::Answer(from) => crate::query::landed(from),
            Written::Own(_) | Written::Add(_) => return,
        };
        // SAFETY: the title names writable GPU memory (unified with ours).
        unsafe {
            if bytes == 4 {
                at.cast::<u32>().write_unaligned(value as u32);
            } else {
                at.cast::<u64>().write_unaligned(value);
            }
        }
        // Into a live piece's system copy: the piece does not see it
        // (counted).
        #[cfg(feature = "diagnostics")]
        crate::pieces::ours(at as usize, bytes, crate::pieces::Ours::BottomOfPipe);
        // Into the heap fed in the card's memory: likewise.
        crate::heapfeed::layer_wrote(at as usize, bytes);
    }
}

fn system_timestamp() -> u64 {
    let mut count = 0;
    // SAFETY: a valid out pointer.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut count) };
    count as u64
}

/// Frames presented so far.
static FRAMES: AtomicU64 = AtomicU64::new(0);

/// What runs after each present, on the presenting thread, once the host's
/// Present has returned (`vx-hle` gameinput: the time from a change of
/// pad state to the presents after it).
static ON_PRESENT: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Sets what runs after each present.
pub fn on_present(hook: fn()) {
    let _ = ON_PRESENT.set(hook);
}

/// Frames presented so far ([`FRAMES`]).
pub(crate) fn presented() -> u64 {
    FRAMES.load(Ordering::Relaxed)
}

/// The plane the others are laid over: the first in the HDR10 colour space
/// that has a resource, else the first plane.
///
/// Under its HDR output mode with an interface plane of its own (which a
/// custom output size brings, through the legacy 4K interface flag), the
/// title gives the interface first (sRGB, 8 bits) and its scene second
/// (HDR10, 10 bits), and the console's display lays the interface over the
/// scene. Taken as the base, the interface would set the swap chain's
/// format (8 bits, so HDR10 never on) and the opaque scene would cover it.
/// Otherwise (SDR, where the scene comes first, or a first plane in the
/// HDR10 colour space) the first plane stays the base.
fn base_plane(planes: &[Plane]) -> usize {
    planes
        .iter()
        .position(|plane| {
            plane.colour_space == HDR10_COLOUR_SPACE
                && plane.count > 0
                && !plane.resources.is_null()
        })
        .unwrap_or(0)
}

/// Shows the planes' first resources in our window, the others laid over
/// the base plane ([`base_plane`], `crate::planes`).
///
/// shortcut: every plane whole over the whole window, whatever part and
/// placement its parameters give; the sources expected in the common
/// state.
extern "system" fn present(
    this: This,
    planes: u32,
    plane_parameters: *const Plane,
    _parameters: *const u8,
) -> HRESULT {
    vx_tracy::title_thread_name("title: presents");
    let _zones = crate::submitzones::enter(crate::submitzones::Place::Present);
    let _timed = crate::framewaits::call(crate::framewaits::Call::Present);
    // With the prefix send: behind a submission whose prefix went until its
    // rest is on the queue's line, so that the release below runs it; let go
    // once that release is done, before the picture is shown (a submission
    // that reaches the host queue between the two is one made after this
    // present's drain, as with the switch off).
    let order = guest_order(this);
    crate::submitahead::drain(crate::submitahead::Drain::Present);
    #[cfg(feature = "diagnostics")]
    crate::copystat::present_begins();
    #[cfg(feature = "diagnostics")]
    crate::passrec::present_begins();
    // The present is sent ahead too: what waits for a value a flight will
    // write runs behind that flight, and nothing is settled here; what a
    // queue holds runs in its own order before anything is forced. Both the
    // normal pass and the forced pass execute under one `RELEASING` guard.
    //
    // shortcut: what a queue still holds at a present runs now, whatever
    // its fence or memory value: a wait is not kept across frames.
    //
    // On the console the queue that stands at a wait stays there, and the
    // present, posted behind it on the same queue, waits with it. The one
    // wait the title leaves to time is its CPU gate:
    // the frame's
    // graphics lists wait on the GPU for the gate word, which a write-back
    // job stores, and nothing on the title's CPU waits for that job before
    // the present of the same frame is posted. So only time orders the
    // gate's store before the present; on the console the present simply
    // runs once the queue has passed the gate. Serving that faithfully
    // means a present held in the queue behind the wait and made by another
    // thread once the queue reaches it. The layer instead runs, at the
    // present, everything a queue still holds, the wait passed unmet. A
    // run's log shows when it happens: "a wait for a memory value was not
    // met at a present" (each wait passed so, the first 16) and "a queue
    // still held a submission at a present" (once).
    release_held_at_present(crate::host::late());
    drop(order);
    let frame = FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
    if cfg!(feature = "diagnostics") && frame.is_power_of_two() {
        let (draws, dispatches) = crate::list::take_counts();
        let (drawn, dispatched) = {
            static DRAWN: AtomicU64 = AtomicU64::new(0);
            static DISPATCHED: AtomicU64 = AtomicU64::new(0);
            let since = |last: &AtomicU64, now: u64| now - last.swap(now, Ordering::Relaxed);
            (
                since(&DRAWN, crate::draw::drawn()),
                since(&DISPATCHED, crate::draw::dispatched()),
            )
        };
        tracing::debug!(
            frame,
            draws,
            drawn,
            dispatches,
            dispatched,
            "present: draws and dispatches since the last line, and those run on the host"
        );
        if frame >= 256 {
            let (hits, misses) = crate::shader_cache::counts();
            tracing::debug!(hits, misses, "shaders: from the cache and translated so far");
        }
    }
    crate::capture::frame_drew(frame, crate::draw::drawn());
    #[cfg(feature = "diagnostics")]
    if crate::capture::listed(frame) {
        crate::capture::dump_targets(frame);
    }
    let all: &[Plane] = if planes > 0 && !plane_parameters.is_null() {
        // SAFETY: the title passes `planes` plane descriptions.
        unsafe { std::slice::from_raw_parts(plane_parameters, planes as usize) }
    } else {
        &[]
    };
    let base = base_plane(all);
    if base != 0 {
        static ONCE: AtomicBool = AtomicBool::new(false);
        if !ONCE.swap(true, Ordering::Relaxed) {
            tracing::info!(
                base,
                planes,
                "present: the plane in the HDR10 colour space is the base, the others are laid over it (said once)"
            );
        }
    }
    if let Some(plane) = all.get(base)
        && plane.count > 0
        && !plane.resources.is_null()
        // SAFETY: the plane lists `count` resources.
        && let resource = unsafe { *plane.resources }
        && let Some((texture, _)) = crate::resource::host_side(resource)
        && let Some(host) = crate::host::host()
    {
        #[cfg(feature = "diagnostics")]
        if crate::capture::listed(frame) {
            tracing::debug!(frame, resource = ?resource, layouts = ?texture.layouts(), "present: a captured frame's picture");
        }
        // The planes other than the base, in their order, each by its first
        // resource.
        let over: Vec<_> = all
            .iter()
            .enumerate()
            .filter(|&(i, plane)| i != base && plane.count > 0 && !plane.resources.is_null())
            // SAFETY: each plane lists `count` resources.
            .filter_map(|(_, plane)| crate::resource::host_copy(unsafe { *plane.resources }))
            .collect();
        let reflex = crate::reflex::present_begin();
        let shown = host.present(&texture, &over, frame);
        crate::reflex::present_end(reflex);
        #[cfg(feature = "diagnostics")]
        blinks(frame, resource, shown);
        #[cfg(not(feature = "diagnostics"))]
        let _ = shown;
    }
    // Diagnostics: the pass recorder's frame, triggers and saves.
    #[cfg(feature = "diagnostics")]
    crate::passrec::presented(frame);
    if let Some(hook) = ON_PRESENT.get() {
        hook();
    }
    // A menu's or loading screen's rest (`REVIVE_LOADING_REST`), outside
    // the present's own time and zone.
    drop(_timed);
    drop(_zones);
    crate::loading_rest::presented();
    // The profiler's frame: from present to present.
    vx_tracy::frame_mark();
    S_OK
}
/// Diagnostics: logs a presented frame that is black after one that was
/// not, with what was presented and how many draws ran since.
#[cfg(feature = "diagnostics")]
fn blinks(frame: u64, resource: This, shown: Option<bool>) {
    static LAST: std::sync::Mutex<(bool, u64, u64)> = std::sync::Mutex::new((false, 0, 0));
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let drawn = crate::draw::drawn();
    let black = shown.unwrap_or(false);
    let draws = crate::draw::take_frame();
    if black && !last.0 {
        last.2 += 1;
        tracing::debug!(
            frame,
            resource = ?resource,
            draws = drawn - last.1,
            copied = shown.is_some(),
            black_frames = last.2,
            levels = ?crate::capture::recent_levels(),
            "present: a black frame after a frame that was not"
        );
        for d in draws {
            tracing::trace!("present: black frame {frame}, draw: {d}");
        }
        AFTER.store(frame + 6, Ordering::Relaxed);
    }
    // Six frames on: the levels around it (a fade or a single drop).
    static AFTER: AtomicU64 = AtomicU64::new(0);
    if AFTER.load(Ordering::Relaxed) == frame {
        tracing::debug!(frame, levels = ?crate::capture::recent_levels(), "present: levels six frames after the black frame");
    }
    *last = (black, drawn, last.2);
}

/// Suspend (0xb8 in newer queues): the title calls it on its way to being
/// suspended (window closed, `vx_hle::modules::lifecycle`), at
/// title+0x24900a5. It got `E_NOTIMPL` from the missing slot, logged as a
/// warning on every exit. The submissions sent to the card are settled so
/// the queue is idle, as a suspended one is; arguments are not read.
extern "system" fn suspend(_: This) -> HRESULT {
    crate::submitahead::drain(crate::submitahead::Drain::Other);
    crate::host::settle_for_suspend();
    S_OK
}

/// Resume (0xc0 in newer queues): nothing was stopped by [`suspend`], so
/// the queue takes work again at once.
extern "system" fn resume(_: This) -> HRESULT {
    S_OK
}

extern "system" fn desc(this: This, out: *mut QueueDesc) {
    if !out.is_null() {
        // SAFETY: checked non-null; the title passes room for a description.
        unsafe { out.write(queue(this).desc) };
    }
}

/// The queue methods by their slot in older titles' queues (the 2020-era
/// layout): IUnknown 3, object 4, device child 1, queue 26 (12 as on PC,
/// then console ones).
const METHODS: [(usize, *const ()); 16] = [
    (0, query as *const ()),
    (2, release as *const ()),
    (7, object::parent_device as *const ()), // 0x38
    (10, execute as *const ()),              // 0x50
    (11, set_marker as *const ()),           // 0x58 set marker
    (12, begin_event as *const ()),          // 0x60 begin event
    (13, end_event as *const ()),            // 0x68 end event
    (14, signal as *const ()),               // 0x70
    (15, wait as *const ()),                 // 0x78
    (16, timestamp_frequency as *const ()),  // 0x80
    (21, suspend as *const ()),              // 0xa8 (newer 0xb8)
    (22, resume as *const ()),               // 0xb0 (newer 0xc0)
    (26, desc as *const ()),                 // 0xd0
    // 29 (0xe8) `CopyPageMappingsBatchX`: the title's streaming pager calls
    // it, and it does not run (`crate::pager`); a call is said by the
    // slot's report.
    (30, present as *const ()),              // 0xf0
    (33, execute_x as *const ()),            // 0x108
    (32, signal2_x as *const ()),            // 0x100
];

/// Newer titles' queues (`ID3D12CommandQueue`) have two more methods after
/// `SetMarker` (11 / 0x58), `BeginEvent` (12 / 0x60), and `EndEvent`
/// (13 / 0x68) and before `Signal`: slot 14 (0x70) = `InsertGpuMarker` and
/// slot 15 (0x78) = `InsertTimingMarker`, so every slot from 0x70 (`>= 14`)
/// on is two later (the methods before it kept in place). Inferred from the
/// title's calls: `Signal` 0x80 `(fence, value)`, timestamp frequency 0x90
/// (title+0x24841a6), suspend and resume 0xb8/0xc0, `PresentX` 0x100, the
/// frame-token submission 0x118 `(count, lists, token, flags)`
/// (title+0x24821dd).
const fn newer_slot(slot: usize) -> usize {
    if slot >= 14 { slot + 2 } else { slot }
}

/// Methods only present in newer title command queue vtables (`0x70`/`0x78`).
const NEWER_METHODS: [(usize, *const ()); 2] = [
    (14, insert_gpu_marker as *const ()),
    (15, insert_timing_marker as *const ()),
];

/// The table has the newer queues' length, 38 methods (to 0x128): a call of
/// one we do not have is answered and said, not a jump past the table.
const fn queue_table(newer: bool) -> [*const (); 38] {
    let mut f = object::d3d12_object(object::missing_table::<QUEUE, 38>());
    let mut i = 0;
    while i < METHODS.len() {
        let (slot, method) = METHODS[i];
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

static FUNCTIONS: Table<38> = Table(queue_table(false));
static NEWER_FUNCTIONS: Table<38> = Table(queue_table(true));

#[cfg(test)]
mod prefix_lock_tests {
    use super::{Refused, prefix_locks};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// An open gate of the model: counts its closes.
    struct Opened(&'static AtomicUsize);
    impl Drop for Opened {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn closes() -> &'static AtomicUsize {
        Box::leak(Box::new(AtomicUsize::new(0)))
    }

    #[test]
    fn send_prefix_declines_on_rewriting_thread_busy_order_and_held() {
        let order = Mutex::new(());
        let empty: Mutex<Vec<u32>> = Mutex::new(Vec::new());
        let holding: Mutex<Vec<u32>> = Mutex::new(vec![1]);

        // A pipeline asked for is being made: the gate is not even asked,
        // nothing is taken.
        let r = prefix_locks(true, false, || -> Option<Opened> { panic!("asked") }, &order, &empty, Vec::is_empty);
        assert_eq!(r.err(), Some(Refused::PipelinePending));
        assert!(order.try_lock().is_ok() && empty.try_lock().is_ok());

        // In a rewrite on this thread: the gate is not even asked.
        let r = prefix_locks(false, true, || -> Option<Opened> { panic!("asked") }, &order, &empty, Vec::is_empty);
        assert_eq!(r.err(), Some(Refused::Rewriting));

        // A rewrite registered elsewhere: the gate is shut.
        let r = prefix_locks(false, false, || None::<Opened>, &order, &empty, Vec::is_empty);
        assert_eq!(r.err(), Some(Refused::Rewriting));

        // Another call holds the guest order: refused at once, the gate
        // let go again.
        let n = closes();
        let busy = order.lock().unwrap();
        let r = prefix_locks(false, false, || Some(Opened(n)), &order, &empty, Vec::is_empty);
        assert_eq!(r.err(), Some(Refused::QueueBusy));
        assert_eq!(n.load(Ordering::SeqCst), 1);
        drop(busy);

        // The queue holds work: refused, everything let go.
        let n = closes();
        let r = prefix_locks(false, false, || Some(Opened(n)), &order, &holding, Vec::is_empty);
        assert_eq!(r.err(), Some(Refused::QueueHeld));
        assert_eq!(n.load(Ordering::SeqCst), 1);
        assert!(order.try_lock().is_ok() && holding.try_lock().is_ok());

        // All free: the three are held until let go.
        let n = closes();
        let (open, guard, held) = prefix_locks(false, false, || Some(Opened(n)), &order, &empty, Vec::is_empty).expect("sent");
        assert!(order.try_lock().is_err() && empty.try_lock().is_err());
        assert_eq!(n.load(Ordering::SeqCst), 0);
        drop((held, guard, open));
        assert_eq!(n.load(Ordering::SeqCst), 1);
        assert!(order.try_lock().is_ok());
    }

    #[test]
    fn a_busy_guest_order_from_another_thread_is_never_waited_for() {
        let order: &'static Mutex<()> = Box::leak(Box::new(Mutex::new(())));
        let empty: Mutex<Vec<u32>> = Mutex::new(Vec::new());
        let (locked_tx, locked) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel::<()>();
        let other = std::thread::spawn(move || {
            let held = order.lock().unwrap();
            locked_tx.send(()).unwrap();
            let _ = release_rx.recv();
            drop(held);
        });
        locked.recv().unwrap();
        let n = closes();
        let began = std::time::Instant::now();
        let r = prefix_locks(false, false, || Some(Opened(n)), order, &empty, Vec::is_empty);
        assert_eq!(r.err(), Some(Refused::QueueBusy));
        assert!(began.elapsed() < std::time::Duration::from_secs(1));
        release.send(()).unwrap();
        other.join().unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRGB: u32 = 0; // DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709

    fn plane(colour_space: u32, resource: &This) -> Plane {
        Plane {
            token: 0,
            count: 1,
            resources: resource,
            _source: std::ptr::null(),
            _placement: std::ptr::null(),
            colour_space,
            _rest: [0; 7],
        }
    }

    #[test]
    fn the_first_plane_is_the_base_in_sdr() {
        let resource: This = std::ptr::null();
        // The scene, then the interface: both sRGB.
        assert_eq!(
            base_plane(&[plane(SRGB, &resource), plane(SRGB, &resource)]),
            0
        );
        assert_eq!(base_plane(&[plane(SRGB, &resource)]), 0);
    }

    #[test]
    fn the_hdr10_scene_is_the_base_when_the_interface_comes_first() {
        let resource: This = std::ptr::null();
        let planes = [plane(SRGB, &resource), plane(HDR10_COLOUR_SPACE, &resource)];
        assert_eq!(base_plane(&planes), 1);
    }

    #[test]
    fn an_hdr10_scene_given_first_stays_the_base() {
        let resource: This = std::ptr::null();
        let planes = [plane(HDR10_COLOUR_SPACE, &resource), plane(SRGB, &resource)];
        assert_eq!(base_plane(&planes), 0);
        assert_eq!(base_plane(&[plane(HDR10_COLOUR_SPACE, &resource)]), 0);
    }

    #[test]
    fn an_hdr10_plane_without_a_resource_is_not_the_base() {
        let resource: This = std::ptr::null();
        let mut empty = plane(HDR10_COLOUR_SPACE, &resource);
        empty.count = 0;
        assert_eq!(base_plane(&[plane(SRGB, &resource), empty]), 0);
        let mut unlisted = plane(HDR10_COLOUR_SPACE, &resource);
        unlisted.resources = std::ptr::null();
        assert_eq!(base_plane(&[plane(SRGB, &resource), unlisted]), 0);
    }

    #[test]
    fn no_plane_gives_the_first() {
        assert_eq!(base_plane(&[]), 0);
    }

    /// Suspend and resume answer where the title calls them in newer
    /// queues (0xb8, 0xc0), and are a success.
    #[test]
    fn suspend_and_resume_are_in_the_newer_table() {
        let newer = queue_table(true);
        assert_eq!(newer[0xb8 / 8], suspend as *const ());
        assert_eq!(newer[0xc0 / 8], resume as *const ());
        assert_eq!(resume(std::ptr::null_mut()), S_OK);
    }

    #[test]
    fn old_and_newer_queue_marker_slots_match_title_layout() {
        let older = queue_table(false);
        assert_eq!(older[11], set_marker as *const ());
        assert_eq!(older[12], begin_event as *const ());
        assert_eq!(older[13], end_event as *const ());
        assert_eq!(older[14], signal as *const ());
        assert_eq!(older[15], wait as *const ());

        let newer = queue_table(true);
        assert_eq!(newer[11], set_marker as *const ());
        assert_eq!(newer[12], begin_event as *const ());
        assert_eq!(newer[13], end_event as *const ());
        assert_eq!(newer[14], insert_gpu_marker as *const ());
        assert_eq!(newer[15], insert_timing_marker as *const ());
        assert_eq!(newer[16], signal as *const ());
        assert_eq!(newer[17], wait as *const ());
    }

    #[test]
    fn two_same_kind_queues_interleave_pix_begin_end_and_drop_safely() {
        let desc = QueueDesc {
            kind: 0,
            priority: 0,
            flags: 0,
            nodes: 0,
        };
        let mut q1 = Queue {
            object: Object::new(&FUNCTIONS),
            kind: desc.kind,
            desc,
            held: Default::default(),
            order: Default::default(),
            pix_owner: next_pix_owner(),
            pix_active: AtomicBool::new(false),
        };
        let mut q2 = Queue {
            object: Object::new(&FUNCTIONS),
            kind: desc.kind,
            desc,
            held: Default::default(),
            order: Default::default(),
            pix_owner: next_pix_owner(),
            pix_active: AtomicBool::new(false),
        };
        assert_eq!(q1.kind, 0);
        assert_eq!(q2.kind, 0);
        assert_eq!(
            crate::queues::for_kind(q1.kind),
            crate::queues::for_kind(q2.kind)
        );
        assert_ne!(q1.pix_owner, q2.pix_owner);

        let mut stack = crate::pix::QueueEventStack::default();
        let emitted: std::cell::RefCell<Vec<&'static str>> = std::cell::RefCell::new(Vec::new());
        let on_begin = |n: &str| {
            emitted.borrow_mut().push(match n {
                "Frame" => "B:Frame",
                "Compute" => "B:Compute",
                "Shadows" => "B:Shadows",
                _ => unreachable!(),
            });
        };
        let on_end = || emitted.borrow_mut().push("E");

        q1.record_pix_begin(|owner| stack.begin(owner, "Frame", on_begin));
        q2.record_pix_begin(|owner| stack.begin(owner, "Compute", on_begin));
        q1.record_pix_begin(|owner| stack.begin(owner, "Shadows", on_begin));
        assert!(q1.pix_active.load(Ordering::Acquire));
        assert!(q2.pix_active.load(Ordering::Acquire));

        q2.record_pix_end(|owner| {
            assert!(stack.end(owner, on_begin, on_end));
        });
        assert_eq!(
            *emitted.borrow(),
            vec!["B:Frame", "B:Compute", "B:Shadows", "E", "E", "B:Shadows"]
        );
        assert_eq!(stack.depth(), 2);

        q2.record_pix_begin(|owner| stack.begin(owner, "Compute", on_begin));
        assert_eq!(stack.depth(), 3);
        let mut closed_q1 = 0;
        q1.drop_pix_owner(|owner, _| {
            closed_q1 = stack.drop_owner(owner, on_begin, on_end);
        });
        assert_eq!(closed_q1, 2);
        assert_eq!(stack.depth(), 1);

        let mut closed_q2 = 0;
        q2.drop_pix_owner(|owner, _| {
            closed_q2 = stack.drop_owner(
                owner,
                |_| unreachable!("no remaining scopes after q2 drops"),
                on_end,
            );
        });
        assert_eq!(closed_q2, 1);
        assert_eq!(stack.depth(), 0);

        let log = emitted.borrow();
        let begins = log.iter().filter(|op| op.starts_with("B:")).count();
        let ends = log.iter().filter(|op| **op == "E").count();
        assert_eq!(begins, ends);
    }

    #[test]
    fn same_kind_queues_track_overflow_begin_end_and_drop_without_corrupting_peer_scopes() {
        let desc = QueueDesc {
            kind: 0,
            priority: 0,
            flags: 0,
            nodes: 0,
        };
        let mut q1 = Queue {
            object: Object::new(&FUNCTIONS),
            kind: desc.kind,
            desc,
            held: Default::default(),
            order: Default::default(),
            pix_owner: next_pix_owner(),
            pix_active: AtomicBool::new(false),
        };
        let mut q2 = Queue {
            object: Object::new(&FUNCTIONS),
            kind: desc.kind,
            desc,
            held: Default::default(),
            order: Default::default(),
            pix_owner: next_pix_owner(),
            pix_active: AtomicBool::new(false),
        };
        assert_eq!(q1.kind, 0);
        assert_eq!(q2.kind, 0);
        assert_eq!(
            crate::queues::for_kind(q1.kind),
            crate::queues::for_kind(q2.kind)
        );
        assert_ne!(q1.pix_owner, q2.pix_owner);

        let mut stack = crate::pix::QueueEventStack::default();
        let host_begins = std::cell::Cell::new(0usize);
        let host_ends = std::cell::Cell::new(0usize);
        let on_begin = |_: &str| host_begins.set(host_begins.get() + 1);
        let on_end = || host_ends.set(host_ends.get() + 1);

        // q1 fills the shared host queue stack to MAX_QUEUE_EVENT_DEPTH (1024).
        for i in 0..crate::pix::MAX_QUEUE_EVENT_DEPTH {
            let name = format!("q1-{i}");
            q1.record_pix_begin(|owner| {
                let out = stack.begin(owner, &name, on_begin);
                assert_eq!(out, crate::pix::BeginOutcome::Pushed);
                out
            });
        }
        assert!(q1.pix_active.load(Ordering::Acquire));
        assert!(!q2.pix_active.load(Ordering::Acquire));
        assert_eq!(stack.depth(), crate::pix::MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(stack.top(), Some((q1.pix_owner, "q1-1023")));
        assert_eq!(host_begins.get(), crate::pix::MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(host_ends.get(), 0);

        // Single-owner overflow through q1's queue forwarding path: 1025th begin
        // is absorbed and its matching end leaves all 1024 q1 scopes intact.
        q1.record_pix_begin(|owner| {
            let out = stack.begin(owner, "q1-overflow", on_begin);
            assert_eq!(out, crate::pix::BeginOutcome::Overflowed);
            out
        });
        assert_eq!(stack.overflow_count(q1.pix_owner), 1);
        assert_eq!(host_begins.get(), crate::pix::MAX_QUEUE_EVENT_DEPTH);
        q1.record_pix_end(|owner| {
            assert!(stack.end(owner, on_begin, on_end));
        });
        assert_eq!(stack.overflow_count(q1.pix_owner), 0);
        assert_eq!(stack.depth(), crate::pix::MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(stack.top(), Some((q1.pix_owner, "q1-1023")));
        assert_eq!(host_ends.get(), 0);

        // Cross-owner overflow: q2 (with 0 tracked scopes!) calls BeginEvent while
        // q1 holds all 1024 slots. q2 becomes pix_active so its EndEvent / Drop
        // consumes q2's overflow without touching q1 or emitting host EndEvent.
        q2.record_pix_begin(|owner| {
            let out = stack.begin(owner, "q2-overflow-1", on_begin);
            assert_eq!(out, crate::pix::BeginOutcome::Overflowed);
            out
        });
        assert!(q2.pix_active.load(Ordering::Acquire));
        assert_eq!(stack.overflow_count(q2.pix_owner), 1);
        assert_eq!(host_begins.get(), crate::pix::MAX_QUEUE_EVENT_DEPTH);

        q2.record_pix_end(|owner| {
            assert!(stack.end(owner, on_begin, on_end));
        });
        assert_eq!(stack.overflow_count(q2.pix_owner), 0);
        assert_eq!(stack.overflow_owners(), 0);
        assert_eq!(stack.depth(), crate::pix::MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(stack.top(), Some((q1.pix_owner, "q1-1023")));
        assert_eq!(host_ends.get(), 0);

        // q2 overflows again and drops before calling EndEvent: drop_owner clears
        // q2's overflow count cleanly while leaving q1's 1024 scopes untouched.
        for _ in 0..2 {
            q2.record_pix_begin(|owner| {
                let out = stack.begin(owner, "q2-overflow-leaked", on_begin);
                assert_eq!(out, crate::pix::BeginOutcome::Overflowed);
                out
            });
        }
        assert_eq!(stack.overflow_count(q2.pix_owner), 2);
        let mut closed_q2 = usize::MAX;
        q2.drop_pix_owner(|owner, _| {
            closed_q2 = stack.drop_owner(owner, on_begin, on_end);
        });
        assert_eq!(closed_q2, 0);
        assert!(!q2.pix_active.load(Ordering::Acquire));
        assert_eq!(stack.overflow_count(q2.pix_owner), 0);
        assert_eq!(stack.overflow_owners(), 0);
        assert_eq!(stack.depth(), crate::pix::MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(stack.top(), Some((q1.pix_owner, "q1-1023")));
        assert_eq!(host_ends.get(), 0);

        // Dropping q1 closes all 1024 tracked scopes and balances host begins/ends.
        let mut closed_q1 = 0;
        q1.drop_pix_owner(|owner, _| {
            closed_q1 = stack.drop_owner(owner, on_begin, on_end);
        });
        assert_eq!(closed_q1, crate::pix::MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(stack.depth(), 0);
        assert_eq!(host_begins.get(), crate::pix::MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(host_ends.get(), crate::pix::MAX_QUEUE_EVENT_DEPTH);
    }

    #[test]
    fn dropping_pix_active_queue_without_host_never_initializes_d3d12() {
        let empty: std::sync::OnceLock<Option<crate::host::Host>> = std::sync::OnceLock::new();
        let desc = QueueDesc {
            kind: 0,
            priority: 0,
            flags: 0,
            nodes: 0,
        };
        let mut q = Queue {
            object: Object::new(&FUNCTIONS),
            kind: desc.kind,
            desc,
            held: Default::default(),
            order: Default::default(),
            pix_owner: next_pix_owner(),
            pix_active: AtomicBool::new(true),
        };
        q.drop_pix_with_cell(&empty);
        assert!(empty.get().is_none());
        assert!(!q.pix_active.load(std::sync::atomic::Ordering::Relaxed));
        drop(q);
    }

    #[test]
    fn held_pix_drains_in_strict_order_behind_fence_waits_and_signals() {
        use crate::pix::{DecodedMarker, EventKind, MarkerColor};

        let make_fence = |initial: u64| -> This {
            let mut out: This = std::ptr::null();
            assert_eq!(
                crate::fence::create(
                    std::ptr::null(),
                    initial,
                    0,
                    &crate::fence::FENCE_IIDS[0],
                    &mut out,
                ),
                S_OK
            );
            out
        };
        let release_com = |obj: This| {
            let rel: extern "system" fn(This) -> u32 =
                unsafe { std::mem::transmute(*(*obj).table().add(2)) };
            rel(obj);
        };

        let desc = QueueDesc {
            kind: 0,
            priority: 0,
            flags: 0,
            nodes: 0,
        };
        let mut q: This = std::ptr::null();
        assert_eq!(
            create(std::ptr::null(), &raw const desc, &QUEUE_IIDS[0], &mut q),
            S_OK
        );
        let gate1 = make_fence(0);
        let gate2 = make_fence(0);
        let progress = make_fence(0);

        let mk = |kind: EventKind, name: &str| DecodedMarker {
            kind,
            name: name.to_owned(),
            color: MarkerColor::None,
            timestamp: 0,
        };

        // Queue stands at `gate1 == 1`; subsequent PIX ops and signals queue in `held`.
        assert_eq!(wait(q, gate1, 1), S_OK);
        apply_pix_marker_with(q, mk(EventKind::BeginEvent, "Frame"), true, |_, _| {
            panic!("must be held behind gate1");
        });
        assert_eq!(signal(q, progress, 10), S_OK);
        apply_pix_marker_with(q, mk(EventKind::SetMarker, "AfterTen"), true, |_, _| {
            panic!("must be held behind gate1");
        });
        assert_eq!(wait(q, gate2, 2), S_OK);
        apply_pix_marker_with(q, DecodedMarker::end_event(), true, |_, _| {
            panic!("must be held behind gate2");
        });
        assert_eq!(signal(q, progress, 20), S_OK);

        let mut drained: Vec<(PixOp, u64)> = Vec::new();
        {
            let _guard = releasing(Releaser::Fence);

            // While gate1 is still 0, nothing drains.
            drain_held_with(false, |_, op| {
                drained.push((op, crate::fence::value(progress)));
            });
            assert!(drained.is_empty());
            assert_eq!(crate::fence::value(progress), 0);

            // Satisfy gate1 -> drains BeginEvent("Frame") (progress==0), Signal(10),
            // SetMarker("AfterTen") (progress==10), then stops at gate2 == 2.
            crate::fence::set(gate1, 1);
            drain_held_with(false, |_, op| {
                drained.push((op, crate::fence::value(progress)));
            });
            assert_eq!(
                drained,
                vec![
                    (PixOp::BeginEvent("Frame".to_owned()), 0),
                    (PixOp::SetMarker("AfterTen".to_owned()), 10),
                ]
            );
            assert_eq!(crate::fence::value(progress), 10);

            // Satisfy gate2 -> drains EndEvent (progress==10), then Signal(20),
            // leaving the queue empty and off WAITING.
            crate::fence::set(gate2, 2);
            drain_held_with(false, |_, op| {
                drained.push((op, crate::fence::value(progress)));
            });
        }

        assert_eq!(
            drained,
            vec![
                (PixOp::BeginEvent("Frame".to_owned()), 0),
                (PixOp::SetMarker("AfterTen".to_owned()), 10),
                (PixOp::EndEvent, 10),
            ]
        );
        assert_eq!(crate::fence::value(progress), 20);
        assert!(!lock(&WAITING).contains(&(q as usize)));

        release_com(q);
        release_com(gate1);
        release_com(gate2);
        release_com(progress);
    }

    #[test]
    fn monotonic_wait_elides_zero_watermark_and_completed_values() {
        let mut watermark = 0u64;
        assert_eq!(
            plan_monotonic_wait(true, &mut watermark, 0, || panic!("zero never queries")),
            WaitDecision::Zero
        );
        assert_eq!(watermark, 0);

        // Incomplete fence requires an actual Queue::Wait.
        assert_eq!(
            plan_monotonic_wait(true, &mut watermark, 5, || 2),
            WaitDecision::IssueWait
        );
        watermark = watermark.max(5);

        // Repeat waits at or below watermark skip both GetCompletedValue() and Queue::Wait.
        assert_eq!(
            plan_monotonic_wait(true, &mut watermark, 5, || panic!("watermark hit must not query")),
            WaitDecision::AlreadyWaited
        );
        assert_eq!(
            plan_monotonic_wait(true, &mut watermark, 3, || panic!("watermark hit must not query")),
            WaitDecision::AlreadyWaited
        );

        // Already-completed fence advances watermark to completed when elide is ON.
        assert_eq!(
            plan_monotonic_wait(true, &mut watermark, 8, || 12),
            WaitDecision::AlreadyCompleted { completed: 12 }
        );
        assert_eq!(watermark, 12);

        // Subsequent waits up to 12 now hit the watermark with zero fence queries.
        assert_eq!(
            plan_monotonic_wait(true, &mut watermark, 10, || panic!("advanced watermark must not query")),
            WaitDecision::AlreadyWaited
        );
        assert_eq!(
            plan_monotonic_wait(true, &mut watermark, 12, || panic!("advanced watermark must not query")),
            WaitDecision::AlreadyWaited
        );

        // Wait above 12 queries again and issues a GPU wait when still incomplete.
        assert_eq!(
            plan_monotonic_wait(true, &mut watermark, 13, || 12),
            WaitDecision::IssueWait
        );

        // With kill switch OFF (`elide = false`), AlreadyCompleted does not advance watermark.
        let mut legacy = 5u64;
        assert_eq!(
            plan_monotonic_wait(false, &mut legacy, 8, || 12),
            WaitDecision::AlreadyCompleted { completed: 12 }
        );
        assert_eq!(legacy, 5);
        let mut queried = 0usize;
        assert_eq!(
            plan_monotonic_wait(false, &mut legacy, 10, || {
                queried += 1;
                12
            }),
            WaitDecision::AlreadyCompleted { completed: 12 }
        );
        assert_eq!(queried, 1);
    }

    #[test]
    fn monotonic_wait_never_poisons_watermark_on_device_removed_u64_max() {
        let mut watermark = 4u64;
        assert_eq!(
            plan_monotonic_wait(true, &mut watermark, 9, || u64::MAX),
            WaitDecision::AlreadyCompleted { completed: u64::MAX }
        );
        assert_eq!(watermark, 4);
    }

    #[test]
    fn should_elide_completed_wait_respects_kill_switch_and_zero() {
        assert!(should_elide_completed_wait(false, 0, || panic!("zero never queries")));
        assert!(should_elide_completed_wait(true, 0, || panic!("zero never queries")));
        assert!(!should_elide_completed_wait(false, 4, || panic!("disabled must not query")));
        assert!(!should_elide_completed_wait(true, 4, || 3));
        assert!(should_elide_completed_wait(true, 4, || 4));
        assert!(should_elide_completed_wait(true, 4, || 9));
        assert!(!should_elide_completed_wait(true, 4, || u64::MAX));
    }

    #[test]
    fn non_monotonic_title_fence_rewind_invalidates_all_queue_watermarks() {
        let mut track = RewindSafeFenceTrack::<3>::new(0);
        assert!(!track.on_signal(10));

        // Direct (0), Compute (1), and Copy (2) queues establish watermarks.
        assert_eq!(
            track.plan_wait(0, true, 10, || 10),
            WaitDecision::AlreadyCompleted { completed: 10 }
        );
        assert_eq!(
            track.plan_wait(1, true, 8, || 10),
            WaitDecision::AlreadyCompleted { completed: 10 }
        );
        assert_eq!(track.plan_wait(2, true, 10, || 6), WaitDecision::IssueWait);
        track.commit_wait(2, 10);

        // Before any rewind, repeat waits <= 10 hit the watermark on every queue.
        for q in 0..3 {
            assert_eq!(
                track.plan_wait(q, true, 8, || panic!("watermark should satisfy before rewind")),
                WaitDecision::AlreadyWaited
            );
        }

        // Non-monotonic title Signal(2) rewinds the fence and resets EVERY queue watermark.
        assert!(track.on_signal(2));
        assert_eq!(track.plan_wait(0, true, 5, || 2), WaitDecision::IssueWait);
        assert_eq!(track.plan_wait(1, true, 5, || 2), WaitDecision::IssueWait);
        assert_eq!(
            track.plan_wait(2, true, 2, || 2),
            WaitDecision::AlreadyCompleted { completed: 2 }
        );
        assert_eq!(track.plan_wait(2, true, 3, || 2), WaitDecision::IssueWait);

        // Subsequent monotonic advance does not invalidate watermarks.
        assert!(!track.on_signal(5));
        assert_eq!(
            track.plan_wait(2, true, 2, || panic!("watermark 2 must survive monotonic signal")),
            WaitDecision::AlreadyWaited
        );
        assert_eq!(
            track.plan_wait(0, true, 5, || 5),
            WaitDecision::AlreadyCompleted { completed: 5 }
        );
    }

    #[test]
    fn held_run_coalescing_respects_cross_queue_waits_and_rewound_title_fences() {
        let compute = crate::queues::COMPUTE;
        let graphics = crate::queues::GRAPHICS;

        // Same-queue wait merges and takes elementwise max.
        assert_eq!(
            plan_coalesce_gap(compute, [3, 4], 0, [2, 9], [Some([1, 7])]),
            Some([3, 9])
        );

        // Stricter cross-queue wait without `other_ready` refuses to merge
        // (preserves async-compute overlap for the earlier run).
        assert_eq!(
            plan_coalesce_gap(compute, [0, 0], 0, [0, 0], [Some([10, 0])]),
            None
        );
        assert_eq!(
            plan_coalesce_gap(compute, [0, 0], 0, [10, 0], []),
            None
        );

        // When `other_ready` covers the cross-queue fence (already ordered or
        // other queue idle), coalescing succeeds with zero extra GPU wait.
        assert_eq!(
            plan_coalesce_gap(compute, [0, 2], 10, [8, 5], [Some([10, 4]), Some([0, 0])]),
            Some([10, 5])
        );

        // Cross-queue wait strictly above `other_ready` still refuses to merge.
        assert_eq!(
            plan_coalesce_gap(compute, [0, 2], 10, [0, 5], [Some([11, 4])]),
            None
        );

        // Any unmet wait (None, e.g. a rewound title fence or unmet value wait) blocks merge.
        assert_eq!(
            plan_coalesce_gap(graphics, [0, 5], 10, [0, 0], [Some([0, 0]), None]),
            None
        );
    }

    #[test]
    fn held_fence_wait_blocks_drain_after_non_monotonic_rewind() {
        let make_fence = |initial: u64| -> This {
            let mut out: This = std::ptr::null();
            assert_eq!(
                crate::fence::create(
                    std::ptr::null(),
                    initial,
                    0,
                    &crate::fence::FENCE_IIDS[0],
                    &mut out,
                ),
                S_OK
            );
            out
        };
        let release_com = |obj: This| {
            let rel: extern "system" fn(This) -> u32 =
                unsafe { std::mem::transmute(*(*obj).table().add(2)) };
            rel(obj);
        };

        let desc = QueueDesc {
            kind: 0,
            priority: 0,
            flags: 0,
            nodes: 0,
        };
        let mut q: This = std::ptr::null();
        assert_eq!(
            create(std::ptr::null(), &raw const desc, &QUEUE_IIDS[0], &mut q),
            S_OK
        );
        let gate1 = make_fence(0);
        // gate2 starts ABOVE the waited value (10 >= 5), then rewinds to 2 before drain.
        let gate2 = make_fence(10);
        let progress = make_fence(0);

        assert_eq!(wait(q, gate1, 5), S_OK);
        assert_eq!(signal(q, progress, 1), S_OK);
        assert_eq!(wait(q, gate2, 5), S_OK);
        assert_eq!(signal(q, progress, 2), S_OK);

        // Rewind gate2 below 5 while queued behind gate1.
        crate::fence::set(gate2, 2);

        {
            let _guard = releasing(Releaser::Fence);
            crate::fence::set(gate1, 5);
            drain_held_with(false, |_, _| {});
            // gate1 drained progress=1, then stopped at rewound gate2 (2 < 5).
            assert_eq!(crate::fence::value(progress), 1);

            crate::fence::set(gate2, 5);
            drain_held_with(false, |_, _| {});
            assert_eq!(crate::fence::value(progress), 2);
        }

        assert!(!lock(&WAITING).contains(&(q as usize)));
        release_com(q);
        release_com(gate1);
        release_com(gate2);
        release_com(progress);
    }

    /// Suspend returns only once what was sent to the card has landed: with
    /// a flight being landed, it waits for the landing to end.
    #[test]
    #[ignore = "requires a D3D12 adapter"]
    fn suspend_returns_once_the_flights_in_the_air_have_landed() {
        use std::time::{Duration, Instant};
        const LANDING: Duration = Duration::from_millis(150);
        crate::host::host().expect("a D3D12 device");
        assert!(crate::host::late(), "flights are settled only with late submission (REVIVE_GPU_TIMING unset)");
        crate::host::set_line_landing(true);
        let landed = std::thread::spawn(|| {
            std::thread::sleep(LANDING);
            crate::host::set_line_landing(false);
        });
        let asked = Instant::now();
        assert_eq!(suspend(std::ptr::null_mut()), S_OK);
        assert!(asked.elapsed() >= LANDING, "suspend returned while a flight was still landing");
        landed.join().unwrap();
        // Nothing in the air: it does not wait (a wait with nothing to land
        // would never end, so a loose bound tells; a tight one could fail
        // on a busy machine).
        let asked = Instant::now();
        assert_eq!(suspend(std::ptr::null_mut()), S_OK);
        assert!(asked.elapsed() < Duration::from_secs(2));
    }
}

/// Microseconds waited to take the releasing lock since the last frame-rate
/// line, all `Releaser`s together (`crate::framerec`).
pub(crate) fn release_waited_us() -> u64 {
    RELEASE_WAITED.iter().map(|w| w.load(std::sync::atomic::Ordering::Relaxed)).sum()
}
