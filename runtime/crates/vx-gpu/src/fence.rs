//! Fences: a 64-bit value and the events waiting for it. Nothing runs on a
//! GPU yet, so only signals (the title's, later our queues') move one.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::RwLock;
use rustc_hash::{FxBuildHasher, FxHashMap};

use crate::object::{self, FENCE, HRESULT, Iid, Object, S_OK, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

pub(crate) const FENCE_IIDS: [Iid; 4] = [
    guid(
        0x0a753dcf,
        0xc4d8,
        0x4b91,
        [0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9, 0x5a, 0x76],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
struct Fence {
    object: Object,
    /// Titles also read it straight from memory, at the fence's GPU
    /// address.
    value: AtomicU64,
    flags: u32,
    /// Events to set once the value reaches theirs (handles as integers).
    waiters: Mutex<Vec<(u64, usize)>>,
    /// Number of callers currently blocked in [`wait_null_event_with`] on
    /// `WaitOnAddress(&self.value)` so [`set`] skips `WakeByAddressAll` on
    /// the common 0-waiter path.
    null_waiters: AtomicU32,
    /// The highest value a queue was told to signal ([`submitted`]): a
    /// title poll for a value up to it will see it set ([`wait_polled`]).
    submitted: AtomicU64,
}

fn fence<'a>(this: This) -> &'a Fence {
    // SAFETY: called from fence methods only.
    unsafe { &*this.cast::<Fence>() }
}

pub(crate) extern "system" fn create(
    _: This,
    initial: u64,
    flags: u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    tracing::debug!(initial, flags, "fence: made");
    let fence = Box::new(Fence {
        object: Object::new(&FUNCTIONS),
        value: AtomicU64::new(initial),
        flags,
        waiters: Mutex::new(Vec::new()),
        null_waiters: AtomicU32::new(0),
        submitted: AtomicU64::new(initial),
    });
    let hr = object::hand_out(FENCE, fence, iid, &FENCE_IIDS, out);
    if poll_sleep() && hr == S_OK && !out.is_null() {
        // SAFETY: checked non-null; `hand_out` wrote the new fence there.
        let this = unsafe { out.read() };
        register_polled(this);
    }
    hr
}

fn set_event(event: usize) {
    // SAFETY: the title passed an event handle.
    unsafe { windows_sys::Win32::System::Threading::SetEvent(event as *mut c_void) };
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        FENCE,
        iid,
        object::is(iid, &FENCE_IIDS).then_some(this),
        out,
    )
}
extern "system" fn release(this: This) -> u32 {
    if !poll_sleep() && !POLLED_ACTIVE.load(Ordering::Acquire) {
        return object::release_boxed::<Fence>(this);
    }
    // Found by its value's address ([`wait_polled`]): the last release
    // takes it off that list, under the list's write lock, before it is freed.
    object::release_boxed_held::<Fence, _>(this, || {
        let mut list = POLLED.write();
        list.remove(&((&raw const fence(this).value) as usize));
        list
    })
}

/// Owned COM reference to a [`Fence`], preventing use-after-free when a queue
/// or `submitahead` holds a `Wait` or `Signal` after the title releases its
/// own reference (ported from `iceboerg00/larp-amd`, GPL-3.0-or-later).
pub(crate) struct FenceRef(usize);

impl FenceRef {
    pub(crate) fn retain(this: This) -> Self {
        object::add_ref(this);
        Self(this as usize)
    }

    pub(crate) fn as_this(&self) -> This {
        self.0 as This
    }

    pub(crate) fn as_usize(&self) -> usize {
        self.0
    }
}

impl Drop for FenceRef {
    fn drop(&mut self) {
        release(self.as_this());
    }
}
/// The title's call: the value.
extern "system" fn completed(this: This) -> u64 {
    let _zone = vx_tracy::zone_fine!("fence: completed value");
    fence(this).value.load(Ordering::Acquire)
}
/// The value, for the layer's own looks.
pub(crate) fn value(this: This) -> u64 {
    fence(this).value.load(Ordering::Acquire)
}
impl Fence {
    /// Blocks until `self.value` reaches at least `value` (`SetEventOnCompletion`
    /// with a null event handle). Invokes `settle` once without holding any lock
    /// when `value` has not been reached yet, then waits directly on `self.value`
    /// via `WaitOnAddress` so signals from [`set`] cannot be lost.
    fn wait_null_event_with(&self, value: u64, settle: impl FnOnce()) -> HRESULT {
        if self.value.load(Ordering::Acquire) >= value {
            return S_OK;
        }
        settle();
        struct WaiterGuard<'a>(&'a AtomicU32);
        impl Drop for WaiterGuard<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::AcqRel);
            }
        }
        self.null_waiters.fetch_add(1, Ordering::SeqCst);
        let _guard = WaiterGuard(&self.null_waiters);
        loop {
            let mut cur = self.value.load(Ordering::SeqCst);
            if cur >= value {
                return S_OK;
            }
            // SAFETY: `self.value` is a live 8-byte `AtomicU64`; `WaitOnAddress`
            // atomically re-checks `self.value == cur` before parking.
            unsafe {
                windows_sys::Win32::System::Threading::WaitOnAddress(
                    (&raw const self.value).cast::<c_void>(),
                    (&raw mut cur).cast::<c_void>(),
                    size_of::<u64>(),
                    windows_sys::Win32::System::Threading::INFINITE,
                );
            }
        }
    }
}

extern "system" fn set_event_on_completion(this: This, value: u64, event: *mut c_void) -> HRESULT {
    let _zone = vx_tracy::zone!("fence: SetEventOnCompletion");
    let fence = fence(this);
    if event.is_null() {
        return fence.wait_null_event_with(value, || {
            // With submissions sent to the card and not waited for
            // (`crate::host::late`) the signal may be behind them: settle
            // them without holding `fence.waiters` before blocking.
            if crate::host::late() {
                crate::submitahead::drain(crate::submitahead::Drain::Fence);
                crate::host::settle_for_fence();
            }
        });
    }
    let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
    if fence.value.load(Ordering::Acquire) >= value {
        set_event(event as usize);
        return S_OK;
    }
    waiters.push((value, event as usize));
    #[cfg(feature = "diagnostics")]
    crate::copystat::fence_asked(event as usize);
    S_OK
}
/// Moves the fence to `value` and sets the events that waited for it.
pub(crate) fn set(this: This, value: u64) {
    let fence = fence(this);
    let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
    fence.value.store(value, Ordering::SeqCst);
    crate::framewaits::reached(this as usize, value);
    waiters.retain(|&(wanted, event)| {
        let reached = wanted <= value;
        if reached {
            set_event(event);
            #[cfg(feature = "diagnostics")]
            crate::copystat::fence_set(event);
        }
        !reached
    });
    drop(waiters);
    if fence.null_waiters.load(Ordering::SeqCst) != 0 {
        // SAFETY: `fence.value` is a live 8-byte `AtomicU64`.
        unsafe {
            windows_sys::Win32::System::Threading::WakeByAddressAll(
                (&raw const fence.value).cast::<c_void>(),
            );
        }
    }
}
/// A queue was told to signal the fence to `value`: it will be set there
/// once what the queue runs before it has run.
pub(crate) fn submitted(this: This, value: u64) {
    fence(this).submitted.fetch_max(value, Ordering::AcqRel);
}

const POLL_SLEEP_SWITCH: &str = "REVIVE_FENCE_POLL_SLEEP";

/// `REVIVE_FENCE_POLL_SLEEP`: on by default (`0`, `off`, `false`, `no` or
/// empty restores the title's `Sleep(0)` spin); read once. With it the
/// title's fence poll sleeps on the fence (`vx_loader::fence_poll`,
/// [`wait_polled`]).
pub fn poll_sleep() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| vx_core::switch::on_unless_off(POLL_SLEEP_SWITCH))
}

/// Fences by the address of their value (with [`poll_sleep`] only).
static POLLED: RwLock<FxHashMap<usize, usize>> =
    RwLock::new(FxHashMap::with_hasher(FxBuildHasher));
static POLLED_ACTIVE: AtomicBool = AtomicBool::new(false);

fn register_polled(this: This) {
    POLLED_ACTIVE.store(true, Ordering::Release);
    POLLED
        .write()
        .insert((&raw const fence(this).value) as usize, this as usize);
}

/// The longest a title poll sleeps here, and the slice it sleeps in: the
/// poll then tests the value itself, as it would after its `Sleep(0)`.
/// `WakeByAddressAll` in [`set`] wakes `WaitOnAddress` in microseconds as
/// soon as the GPU fence completes; the 1 ms slice is only a safety re-poll
/// timeout.
const POLL_SLEEP_MOST: Duration = Duration::from_millis(8);
const POLL_SLEEP_SLICE_MS: u32 = 1;
const POLL_SPIN_CHECKS: usize = 64;

/// The title's fence poll (`vx_loader::fence_poll`): sleeps until the fence
/// whose value is at `address` reaches `target`; true if it has. False at
/// once, for the title's `Sleep(0)`, unless `address` is one of our fences
/// and a queue was told to signal it to `target` or more: then it will be
/// set ([`set`], which wakes this), and the sleep ends there, after
/// [`POLL_SLEEP_MOST`] at the latest. Ported from PengVIn
/// (rad:z2K8fticzSEZb5PF9YDFk2GHY3V3b) bd66bed `d3d12x/fence.rs`
/// `wait_polled` (GPL-3.0-or-later).
pub extern "C" fn wait_polled(address: u64, target: u64) -> bool {
    let this = {
        let list = POLLED.read();
        let Some(&this) = list.get(&(address as usize)) else {
            return false;
        };
        // A fence whose last reference is gone is being freed: not ours to wait on.
        if !object::add_ref_live(this as This) {
            return false;
        }
        this as This
    };
    let began = Instant::now();
    let polled = fence(this).sleep_until(target, POLL_SLEEP_MOST);
    release(this);
    match polled {
        Polled::Reached => true,
        Polled::NotSubmitted => false,
        Polled::Slept { reached } => {
            // Counted where the title's `Sleep(0)` there would have been,
            // so the time at the fence is the same figure in both arms.
            crate::framewaits::poll_slept(POLL_PLACE.load(Ordering::Relaxed), began, Instant::now());
            reached
        }
    }
}

/// The offset in the title's image that its fence poll's `Sleep(0)` is
/// called from (the return address `Sleep` sees), for
/// [`crate::framewaits::poll_slept`]; 0 until [`set_poll_place`].
static POLL_PLACE: AtomicUsize = AtomicUsize::new(0);

/// Where in the title the poll [`wait_polled`] serves calls `Sleep(0)`
/// from (`vx_loader::fence_poll::SLEEP_PLACE`): its sleeps on the fence
/// are counted there with `REVIVE_CARD_TIMES`.
pub fn set_poll_place(at: usize) {
    POLL_PLACE.store(at, Ordering::Relaxed);
}

/// What [`Fence::sleep_until`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Polled {
    /// The value had reached the target already: no sleep.
    Reached,
    /// No queue was told to signal that far: no sleep, the title's
    /// `Sleep(0)` follows.
    NotSubmitted,
    /// Slept; whether the value reached the target by the end.
    Slept { reached: bool },
}

impl Fence {
    /// Sleeps until the value reaches `target`, for at most `most`, in
    /// slices; only if a queue was told to signal that far.
    fn sleep_until(&self, target: u64, most: Duration) -> Polled {
        if self.value.load(Ordering::Acquire) >= target {
            return Polled::Reached;
        }
        if self.submitted.load(Ordering::Acquire) < target {
            return Polled::NotSubmitted;
        }
        for _ in 0..POLL_SPIN_CHECKS {
            std::hint::spin_loop();
            if self.value.load(Ordering::Acquire) >= target {
                return Polled::Reached;
            }
        }
        struct Waiting<'a>(&'a AtomicU32);
        impl Drop for Waiting<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::AcqRel);
            }
        }
        // Counted before the value is looked at again, so a [`set`] after
        // that look wakes the wait.
        self.null_waiters.fetch_add(1, Ordering::SeqCst);
        let _waiting = Waiting(&self.null_waiters);
        let end = Instant::now() + most;
        loop {
            let mut now = self.value.load(Ordering::SeqCst);
            if now >= target {
                return Polled::Slept { reached: true };
            }
            if Instant::now() >= end {
                return Polled::Slept { reached: false };
            }
            // SAFETY: `self.value` is a live 8-byte `AtomicU64`; the wait
            // ends at once if it no longer holds `now`.
            unsafe {
                windows_sys::Win32::System::Threading::WaitOnAddress(
                    (&raw const self.value).cast::<c_void>(),
                    (&raw mut now).cast::<c_void>(),
                    size_of::<u64>(),
                    POLL_SLEEP_SLICE_MS,
                );
            }
        }
    }
}

pub(crate) extern "system" fn signal(this: This, value: u64) -> HRESULT {
    set(this, value);
    // A queue may have waited for it: what it held runs now.
    crate::queue::release_held(false, crate::queue::Releaser::Fence);
    S_OK
}

extern "system" fn creation_flags(this: This) -> u32 {
    fence(this).flags
}
/// Where the value lives (GPU addresses are CPU addresses).
extern "system" fn gpu_address(this: This) -> u64 {
    (&raw const fence(this).value) as u64
}

/// IUnknown 3, object 4, device child 1, fence 3, fence 1 (2, a console
/// one among them).
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<FENCE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    f[8] = completed as *const (); // 0x40
    f[9] = set_event_on_completion as *const (); // 0x48
    f[10] = signal as *const (); // 0x50
    f[11] = creation_flags as *const (); // 0x58
    f[12] = gpu_address as *const (); // 0x60
    Table(f)
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::time::{Duration, Instant};

    struct TestFence(This);
    // SAFETY: `Fence` synchronizes all mutable fields via atomics, `Mutex`, and `Condvar`.
    unsafe impl Send for TestFence {}
    unsafe impl Sync for TestFence {}

    impl TestFence {
        fn new(initial: u64) -> Self {
            let mut out: This = std::ptr::null();
            let hr = create(std::ptr::null(), initial, 0, &FENCE_IIDS[0], &mut out);
            assert_eq!(hr, S_OK);
            assert!(!out.is_null());
            Self(out)
        }

        fn ptr(&self) -> This {
            self.0
        }
    }

    impl Drop for TestFence {
        fn drop(&mut self) {
            release(self.0);
        }
    }

    fn wait_until_true(flag: &AtomicBool, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while !flag.load(Ordering::Acquire) {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        true
    }

    #[test]
    fn null_event_returns_immediately_when_value_already_reached() {
        let f = TestFence::new(5);
        assert_eq!(set_event_on_completion(f.ptr(), 5, std::ptr::null_mut()), S_OK);
        assert_eq!(set_event_on_completion(f.ptr(), 3, std::ptr::null_mut()), S_OK);
    }

    #[test]
    fn null_event_blocks_until_set_reaches_target_value() {
        let f = Arc::new(TestFence::new(0));
        let done = Arc::new(AtomicBool::new(false));
        let f_w = Arc::clone(&f);
        let done_w = Arc::clone(&done);

        let waiter = std::thread::spawn(move || {
            let hr = set_event_on_completion(f_w.ptr(), 5, std::ptr::null_mut());
            done_w.store(true, Ordering::Release);
            hr
        });

        // Intermediate value below target must not unblock the waiter.
        set(f.ptr(), 3);
        std::thread::sleep(Duration::from_millis(20));
        assert!(!done.load(Ordering::Acquire));

        set(f.ptr(), 5);
        assert!(wait_until_true(&done, Duration::from_secs(2)));
        assert_eq!(waiter.join().unwrap(), S_OK);
    }

    #[test]
    fn null_event_wakes_multiple_waiters_at_their_respective_thresholds() {
        let f = Arc::new(TestFence::new(0));
        let done_3 = Arc::new(AtomicBool::new(false));
        let done_5_a = Arc::new(AtomicBool::new(false));
        let done_5_b = Arc::new(AtomicBool::new(false));

        let spawn_waiter = |target: u64, flag: &Arc<AtomicBool>| {
            let f = Arc::clone(&f);
            let flag = Arc::clone(flag);
            std::thread::spawn(move || {
                let hr = set_event_on_completion(f.ptr(), target, std::ptr::null_mut());
                flag.store(true, Ordering::Release);
                hr
            })
        };

        let w3 = spawn_waiter(3, &done_3);
        let w5a = spawn_waiter(5, &done_5_a);
        let w5b = spawn_waiter(5, &done_5_b);

        set(f.ptr(), 3);
        assert!(wait_until_true(&done_3, Duration::from_secs(2)));
        std::thread::sleep(Duration::from_millis(20));
        assert!(!done_5_a.load(Ordering::Acquire));
        assert!(!done_5_b.load(Ordering::Acquire));

        set(f.ptr(), 5);
        assert!(wait_until_true(&done_5_a, Duration::from_secs(2)));
        assert!(wait_until_true(&done_5_b, Duration::from_secs(2)));
        assert_eq!(w3.join().unwrap(), S_OK);
        assert_eq!(w5a.join().unwrap(), S_OK);
        assert_eq!(w5b.join().unwrap(), S_OK);
    }

    #[test]
    fn null_event_does_not_lose_signal_between_initial_check_and_wait() {
        // Exercises the window between the initial unlocked check and entering
        // `Condvar::wait` (including confirming `settle` runs without holding
        // `waiters`, so calling `set` inside or concurrently with `settle`
        // cannot deadlock or lose the wakeup).
        let f = Arc::new(TestFence::new(0));
        let settle_calls = AtomicUsize::new(0);
        let ptr = f.ptr();
        let hr = fence(ptr).wait_null_event_with(7, || {
            settle_calls.fetch_add(1, Ordering::Relaxed);
            set(ptr, 7);
        });
        assert_eq!(hr, S_OK);
        assert_eq!(settle_calls.load(Ordering::Relaxed), 1);

        // Repeated concurrent check-to-wait stress rounds: signaller races
        // directly against the waiter entering `wait_null_event_with`.
        for round in 1..=64u64 {
            let target = 10 + round;
            let f_s = Arc::clone(&f);
            let signaller = std::thread::spawn(move || {
                set(f_s.ptr(), target);
            });
            let hr = fence(f.ptr()).wait_null_event_with(target, || {
                std::thread::yield_now();
            });
            assert_eq!(hr, S_OK);
            signaller.join().unwrap();
        }
    }

    #[test]
    fn non_null_event_registration_and_signal_behavior_unchanged() {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

        let f = TestFence::new(1);
        // SAFETY: creating an unnamed manual-reset Win32 event.
        let ev_already = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        let ev_later = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        assert!(!ev_already.is_null() && !ev_later.is_null());

        assert_eq!(set_event_on_completion(f.ptr(), 1, ev_already), S_OK);
        assert_eq!(unsafe { WaitForSingleObject(ev_already, 0) }, WAIT_OBJECT_0);

        assert_eq!(set_event_on_completion(f.ptr(), 4, ev_later), S_OK);
        assert_eq!(unsafe { WaitForSingleObject(ev_later, 0) }, WAIT_TIMEOUT);

        set(f.ptr(), 4);
        assert_eq!(unsafe { WaitForSingleObject(ev_later, 1000) }, WAIT_OBJECT_0);

        unsafe {
            CloseHandle(ev_already);
            CloseHandle(ev_later);
        }
    }

    #[test]
    fn fence_ref_keeps_fence_alive_past_title_release() {
        let mut out: This = std::ptr::null();
        assert_eq!(create(std::ptr::null(), 10, 0, &FENCE_IIDS[0], &mut out), S_OK);
        let retained = FenceRef::retain(out);
        // Title releases its reference; `FenceRef` still holds refcount 1.
        assert_eq!(release(out), 1);
        set(retained.as_this(), 42);
        assert_eq!(value(retained.as_this()), 42);
        drop(retained);
    }

    #[test]
    fn a_poll_sleeps_only_for_a_value_a_queue_was_told_to_signal() {
        let f = TestFence::new(3);
        let started = Instant::now();
        assert_eq!(fence(f.ptr()).sleep_until(3, Duration::from_secs(5)), Polled::Reached, "reached: at once");
        assert_eq!(
            fence(f.ptr()).sleep_until(4, Duration::from_secs(5)),
            Polled::NotSubmitted,
            "not submitted: the title's Sleep(0)"
        );
        assert!(started.elapsed() < Duration::from_secs(1), "neither slept");
        submitted(f.ptr(), 4);
        let started = Instant::now();
        assert_eq!(
            fence(f.ptr()).sleep_until(4, Duration::from_millis(2)),
            Polled::Slept { reached: false },
            "submitted, never set: gives up"
        );
        assert!(started.elapsed() >= Duration::from_millis(2));
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(fence(f.ptr()).null_waiters.load(Ordering::SeqCst), 0, "no waiter left counted");
    }

    #[test]
    fn a_poll_asleep_wakes_when_the_fence_is_set() {
        let f = Arc::new(TestFence::new(0));
        submitted(f.ptr(), 9);
        submitted(f.ptr(), 7);
        assert_eq!(fence(f.ptr()).submitted.load(Ordering::Acquire), 9, "the highest one counts");
        let setter = {
            let f = Arc::clone(&f);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(5));
                set(f.ptr(), 9);
            })
        };
        // Long enough that only the set ends it.
        let started = Instant::now();
        assert_eq!(fence(f.ptr()).sleep_until(9, Duration::from_secs(10)), Polled::Slept { reached: true });
        assert!(started.elapsed() < Duration::from_secs(1), "woken directly by WakeByAddressAll");
        setter.join().unwrap();
    }

    #[test]
    fn poll_sleep_defaults_to_on_and_registers_new_fences() {
        assert_eq!(POLL_SPIN_CHECKS, 64);
        assert_eq!(POLL_SLEEP_SLICE_MS, 1);
        if std::env::var_os(POLL_SLEEP_SWITCH).is_none()
            && std::env::var_os("VICTORYX_FENCE_POLL_SLEEP").is_none()
        {
            assert!(poll_sleep(), "REVIVE_FENCE_POLL_SLEEP must be enabled by default");
            let f = TestFence::new(11);
            let addr = gpu_address(f.ptr()) as usize;
            assert!(POLLED.read().contains_key(&addr), "new fences register automatically when poll_sleep is on");
            assert!(wait_polled(addr as u64, 11));
        }
    }

    #[test]
    fn wake_by_address_wakes_polled_waiter_without_slice_oversleep() {
        let f = Arc::new(TestFence::new(0));
        // 16 rounds where the signaller fires 100 us after submission: if
        // WaitOnAddress overslept a 1 ms or 15.6 ms timer tick on each round,
        // 16 rounds would take >= 16..250 ms; direct WakeByAddressAll finishes
        // in a few milliseconds total.
        let ready = Arc::new(std::sync::Barrier::new(2));
        let f_sig = Arc::clone(&f);
        let ready_sig = Arc::clone(&ready);
        let signaller = std::thread::spawn(move || {
            ready_sig.wait();
            for target in 1..=16u64 {
                std::thread::sleep(Duration::from_micros(150));
                set(f_sig.ptr(), target);
            }
        });
        submitted(f.ptr(), 16);
        ready.wait();
        let total_start = Instant::now();
        for target in 1..=16u64 {
            assert_eq!(
                fence(f.ptr()).sleep_until(target, Duration::from_secs(2)),
                Polled::Slept { reached: true }
            );
        }
        assert!(
            total_start.elapsed() < Duration::from_millis(500),
            "WakeByAddressAll must wake WaitOnAddress promptly: {:?}",
            total_start.elapsed()
        );
        assert_eq!(fence(f.ptr()).null_waiters.load(Ordering::SeqCst), 0);
        signaller.join().unwrap();
    }

    #[test]
    fn an_address_that_is_no_fence_of_ours_falls_back_to_the_title_sleep() {
        let other = AtomicU64::new(0);
        assert!(!wait_polled((&raw const other) as u64, 1));
    }

    #[test]
    fn wait_polled_allows_concurrent_shared_reads_and_clean_release() {
        let f = Arc::new(TestFence::new(0));
        if !poll_sleep() {
            register_polled(f.ptr());
        }
        let addr = gpu_address(f.ptr());
        assert!(POLLED.read().contains_key(&(addr as usize)));

        // Not yet submitted -> false immediately.
        assert!(!wait_polled(addr, 1));

        // Submitted and set concurrently while 16 threads hammer `wait_polled`
        // under shared `POLLED.read()` alongside transient fence churn.
        let barrier = std::sync::Barrier::new(18);
        std::thread::scope(|scope| {
            for _ in 0..16 {
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    for target in 1..=16u64 {
                        while !wait_polled(addr, target) {
                            std::hint::spin_loop();
                        }
                    }
                });
            }
            let f_sig = Arc::clone(&f);
            let barrier_sig = &barrier;
            scope.spawn(move || {
                barrier_sig.wait();
                for target in 1..=16u64 {
                    submitted(f_sig.ptr(), target);
                    if target % 4 == 0 {
                        std::thread::sleep(Duration::from_micros(250));
                    }
                    set(f_sig.ptr(), target);
                }
            });
            let barrier_churn = &barrier;
            scope.spawn(move || {
                barrier_churn.wait();
                for i in 0..32u64 {
                    let temp = TestFence::new(i);
                    if !poll_sleep() {
                        register_polled(temp.ptr());
                    }
                    let temp_addr = gpu_address(temp.ptr());
                    assert!(wait_polled(temp_addr, i));
                    drop(temp);
                    assert!(!wait_polled(temp_addr, i));
                }
            });
        });

        drop(f);
        assert!(!POLLED.read().contains_key(&(addr as usize)));
        assert!(!wait_polled(addr, 1));
    }
}
