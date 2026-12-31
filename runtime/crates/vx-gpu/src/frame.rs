//! Frame pacing: the title sets a frame interval and waits for each frame
//! to begin. Ours is a clock started by the first interval set, ticking
//! once per interval; the token is the frame number. Each event kind
//! (origin, vblank, flip) happens once per tick, so two waits for the same
//! kind never end on the same tick: the title polls the origin
//! with "token on time-out" (starting its next frame at once) and is paced
//! by a blocking wait for the flip before each present.
//!
//! shortcut: event offsets are ignored (every event is at the tick); tie
//! the clock to presentation if a title paces by them.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::object::{HRESULT, S_FALSE, S_OK, This};

/// Spin tail after a high-resolution waitable timer wakes: Windows high-res
/// waitable timers still exhibit ~0.3–0.6 ms wake jitter, so waking ~1.2 ms
/// early and spinning to the exact `Instant` achieves sub-50 us frame pacing
/// while sleeping ~93% of a 16.67 ms interval.
const SPIN_TAIL: Duration = Duration::from_micros(1_200);

/// Thread-local high-resolution waitable timer handle (`CreateWaitableTimerExW`
/// with `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`, Windows 10 1803+). Falls back
/// to `None` on environments that refuse it so `sleep_until` degrades cleanly
/// to `std::thread::sleep`.
struct HighResTimer(windows_sys::Win32::Foundation::HANDLE);

impl HighResTimer {
    fn open() -> Option<Self> {
        use windows_sys::Win32::System::Threading::{
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, TIMER_ALL_ACCESS,
        };
        // SAFETY: creating an unnamed, auto-reset high-resolution waitable timer.
        let handle = unsafe {
            CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            )
        };
        if handle.is_null() {
            None
        } else {
            Some(Self(handle))
        }
    }

    fn wait(&self, dur: Duration) -> bool {
        use windows_sys::Win32::System::Threading::{
            INFINITE, SetWaitableTimer, WaitForSingleObject,
        };
        // Relative waitable timer due time is negative in 100-nanosecond units.
        let ticks_100ns = dur.as_nanos() / 100;
        let Ok(ticks) = i64::try_from(ticks_100ns) else {
            return false;
        };
        if ticks <= 0 {
            return true;
        }
        let due = -ticks;
        // SAFETY: `self.0` is a valid waitable timer handle owned by this thread.
        unsafe {
            if SetWaitableTimer(self.0, &due, 0, None, std::ptr::null(), 0) == 0 {
                return false;
            }
            WaitForSingleObject(self.0, INFINITE) == 0
        }
    }
}

impl Drop for HighResTimer {
    fn drop(&mut self) {
        // SAFETY: `self.0` was returned by `CreateWaitableTimerExW` and is non-null.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

thread_local! {
    static WAIT_TIMER: RefCell<Option<Option<HighResTimer>>> = const { RefCell::new(None) };
}

/// Sleeps until `deadline` with sub-50 us precision on Windows 10 1803+ using
/// a cached thread-local high-resolution waitable timer plus a short spin tail.
/// Returns immediately without yielding on a deadline that has passed
/// (zero-timeout origin polls and already-late frames).
///
/// An instant and not a duration: time lost between reading the clock and
/// sleeping (the thread preempted there) comes off the sleep, where a duration
/// taken before it would wake that much after the tick.
fn sleep_until(deadline: Instant) {
    let left = || deadline.saturating_duration_since(Instant::now());
    let dur = left();
    if dur.is_zero() {
        return;
    }
    if dur > SPIN_TAIL {
        let waited = WAIT_TIMER.with(|cell| {
            let mut slot = cell.borrow_mut();
            let timer = slot.get_or_insert_with(HighResTimer::open);
            // What is left now: a thread's first sleep opened the timer.
            timer
                .as_ref()
                .is_some_and(|t| t.wait(left().saturating_sub(SPIN_TAIL)))
        });
        if !waited {
            let dur = left();
            let coarse = dur.saturating_sub(SPIN_TAIL);
            // Fallback for environments without high-resolution waitable timers:
            // coarse `std::thread::sleep` only when there is enough slack to avoid
            // overshooting the spin tail on a 1 ms tick.
            if coarse > Duration::from_millis(2) {
                std::thread::sleep(coarse - Duration::from_millis(1));
            } else {
                std::thread::sleep(dur);
                return;
            }
        }
    }
    // Cap the spin loop to `2 * SPIN_TAIL` in case a fallback sleep returned
    // unexpectedly early, so we never burn CPU indefinitely.
    let mut now = Instant::now();
    if deadline.saturating_duration_since(now) <= SPIN_TAIL * 2 {
        while now < deadline {
            std::hint::spin_loop();
            now = Instant::now();
        }
    } else if now < deadline {
        std::thread::sleep(deadline - now);
    }
}

/// What a wait returns when its time is up first.
const TIMEOUT: HRESULT = S_FALSE;
/// The frame-origin event: the one that starts frames and makes tokens.
const ORIGIN: u32 = 0;
/// Make the frame's token even if the wait times out (the title starts the
/// frame early).
const TOKEN_ON_TIMEOUT: u32 = 2;
const SIXTIETH: Duration = Duration::from_micros(16_667);

struct Clock {
    start: Instant,
    interval: Duration,
    /// The tick number at `start` (ticks go on across interval changes).
    first: u64,
    generation: u64,
    /// Origin, vblank, and flip (including later event kinds).
    last: [u64; 3],
    /// When the last frame began, for even pacing.
    begun: Option<Instant>,
}

/// A wait releases the clock lock before sleeping. Its tick belongs to
/// the schedule it read, even if the cap changes and changes back.
struct Tick {
    generation: u64,
    event: usize,
    number: u64,
    due: Instant,
    even: bool,
}

impl Clock {
    fn new(start: Instant, interval: Duration, first: u64) -> Self {
        Self {
            start,
            interval,
            first,
            generation: 0,
            last: [first; 3],
            begun: None,
        }
    }

    /// The next tick after `now` and after `last`, and when it is.
    fn next(&self, last: u64, now: Instant) -> (u64, Instant) {
        let interval_ns = self.interval.as_nanos().max(1);
        let passed = (now.saturating_duration_since(self.start).as_nanos() / interval_ns) as u64;
        let tick = (self.first + passed + 1).max(last + 1);
        let at = u128::from(tick - self.first) * interval_ns;
        (tick, self.start + Duration::from_nanos(at as u64))
    }

    fn plan(&self, kind: u32, now: Instant, limit: Duration, even_origin: bool) -> Tick {
        let event = (kind as usize).min(self.last.len() - 1);
        let last = self.last[event];
        let (mut number, mut due) = self.next(last, now);
        let even = even_origin && limit >= self.interval;
        if even {
            // Never catch up with a short frame after a late one.
            due = self.begun.map_or(now, |b| b + self.interval);
        } else if limit >= due.saturating_duration_since(now) && number > last + 1 {
            // A tick on this schedule already passed. A blocking wait can
            // use it at once, but a poll keeps its original deadline.
            number -= 1;
            due = now;
        }
        Tick {
            generation: self.generation,
            event,
            number,
            due,
            even,
        }
    }

    fn finish(&mut self, tick: &Tick, now: Instant) {
        if tick.generation != self.generation {
            return;
        }
        self.last[tick.event] = self.last[tick.event].max(tick.number);
        if tick.even {
            // Keep tiny wake-up delays from accumulating. Reset when late.
            let target = self.begun.map_or(now, |b| b + self.interval);
            self.begun = Some(
                if now.saturating_duration_since(target) < Duration::from_millis(2) {
                    target
                } else {
                    now
                },
            );
        }
    }
}

static CLOCK: Mutex<Option<Clock>> = Mutex::new(None);
static FRAME: AtomicU64 = AtomicU64::new(0);

/// `REVIVE_EVEN_PACING=1`: frames begin at least one interval apart, never
/// sooner to catch up (see [`wait`]). Off unless set. (Zelbrad/VIda-VICTORYX 6426a77.)
fn even_pacing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("REVIVE_EVEN_PACING").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("frame pacing: even (a frame begins at least one interval after the last, never sooner to catch up)");
        }
        on
    })
}

fn clock() -> std::sync::MutexGuard<'static, Option<Clock>> {
    CLOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Device method: a frame every `length` microseconds. The period is how
/// many intervals a frame may take to reach the display (pipeline depth),
/// not part of the rate.
pub(crate) extern "system" fn set_interval(
    _: This,
    _output: This,
    length: u32,
    _period: u32,
    _flags: u32,
) -> HRESULT {
    let interval = match length {
        0 => SIXTIETH,
        us => Duration::from_micros(u64::from(us)),
    };
    REQUESTED_US.store(
        u64::try_from(interval.as_micros()).unwrap_or(u64::MAX),
        Ordering::Relaxed,
    );
    let selected = selected_interval(interval);
    let restarted = start_clock(selected);
    tracing::info!(
        ?interval,
        ?selected,
        restarted,
        "frame interval: requested and selected"
    );
    S_OK
}

/// The interval the title last asked for, in microseconds (0: none yet).
static REQUESTED_US: AtomicU64 = AtomicU64::new(0);
/// The frame-rate cap of the title's settings as last applied (the F10
/// menu's or `settings.ini`'s `frame_rate`), 0 before any.
static SETTING_RATE: AtomicU32 = AtomicU32::new(0);

/// Direct unattended runs lack the launcher's explicit host rate.
fn rate_above_sixty() -> Option<u32> {
    let explicit = vx_core::env::var_os("REVIVE_FRAME_RATE");
    let unattended = explicit.is_none()
        && (std::env::var("VIRAGE_AUTO")
            .is_ok_and(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            || std::env::var_os("BENCHMARK_RUN_DIR").is_some_and(|s| !s.is_empty()));
    host_rate(
        SETTING_RATE.load(Ordering::Relaxed),
        explicit.as_deref(),
        unattended,
    )
}

fn host_rate(setting: u32, explicit: Option<&std::ffi::OsStr>, unattended: bool) -> Option<u32> {
    if unattended && explicit.is_none() && setting <= 60 {
        return Some(1000);
    }
    // Match the title's settings parser. An invalid override falls back
    // to the menu rate, while a valid explicit cap still takes priority.
    let rate = explicit
        .and_then(|s| s.to_str()?.trim().parse().ok())
        .filter(|rate| (1..=1000).contains(rate))
        .unwrap_or(setting);
    (61..=1000).contains(&rate).then_some(rate)
}

/// The clock's interval for a requested one. The title still requests a
/// 60 Hz device clock with a higher setting; requests for longer intervals,
/// such as a 30 Hz sequence, are kept.
fn selected_interval(interval: Duration) -> Duration {
    interval_for_rate(interval, rate_above_sixty())
}

fn interval_for_rate(interval: Duration, rate: Option<u32>) -> Duration {
    rate.filter(|_| interval <= SIXTIETH)
        .map_or(interval, |rate| interval.min(Duration::from_secs(1) / rate))
}

/// The clock runs at `interval` from now, after the last tick handed out;
/// one that runs at it already is left alone ([`run_at`]). Whether it was
/// started.
fn start_clock(interval: Duration) -> bool {
    let mut clock = clock();
    run_at(&mut clock, interval, Instant::now())
}

/// Starts `clock` at `now` unless it runs at `interval` already. The title
/// makes its interval anew at every apply of its settings, whether or not the
/// cap changed: starting again when it asks for the same one moved the ticks
/// to the time of the call, and the next present waited up to an interval
/// more (so did the one after a wait under way, whose tick then counted as
/// the new clock's first).
fn run_at(clock: &mut Option<Clock>, interval: Duration, now: Instant) -> bool {
    if clock.as_ref().is_some_and(|c| c.interval == interval) {
        return false;
    }
    // Every event starts at the same tick. A different event getting
    // farther on the old clock does not mean a new tick was missed.
    let first = clock
        .as_ref()
        .and_then(|c| c.last.iter().max())
        .copied()
        .unwrap_or(0);
    let mut next = Clock::new(now, interval, first);
    if let Some(old) = clock {
        next.generation = old.generation.wrapping_add(1);
        next.begun = old.begun;
    }
    *clock = Some(next);
    true
}

/// The title's settings applied a frame-rate cap of `rate` frames a second
/// (`frame_rate`, field 0x660). The title keeps asking for a 60 Hz device
/// clock whatever its cap, so a cap of 120 or 240 takes effect here: the
/// clock is set again from the interval the title asked for.
pub fn setting_rate(rate: u32) {
    if SETTING_RATE.swap(rate, Ordering::Relaxed) == rate {
        return;
    }
    let requested = REQUESTED_US.load(Ordering::Relaxed);
    if requested == 0 {
        return; // set_interval has not run yet; it reads the rate then.
    }
    let interval = Duration::from_micros(requested);
    let selected = selected_interval(interval);
    if start_clock(selected) {
        tracing::info!(
            rate,
            ?interval,
            ?selected,
            "frame interval: the settings' frame-rate cap changed"
        );
    }
}

/// Device method: events are scheduled at every tick.
pub(crate) extern "system" fn schedule(
    _: This,
    _kind: u32,
    _offset: u32,
    _list: *const u8,
    _flags: u32,
) -> HRESULT {
    S_OK
}

/// Frames begun so far (frame waits that ended).
pub fn current() -> u64 {
    FRAME.load(Ordering::Relaxed)
}

/// Read the deadline and the event's history under the same lock.
fn next_tick(kind: u32, limit: Duration) -> (Tick, Instant, Duration) {
    let even_origin = kind == ORIGIN && even_pacing();
    let mut clock = clock();
    let now = Instant::now();
    let c = clock.get_or_insert_with(|| Clock::new(now, SIXTIETH, 0));
    (c.plan(kind, now, limit, even_origin), now, c.interval)
}

#[inline]
fn origin_begins_frame(origin: bool, hr: HRESULT, flags: u32) -> bool {
    origin && (hr == S_OK || flags & TOKEN_ON_TIMEOUT != 0)
}

/// Device method: blocks until the next tick (or the time-out); an origin
/// wait then hands out the new frame's token. Other events keep the token
/// the title passes. Ticks are absolute (start plus whole intervals), so
/// lateness never accumulates.
pub(crate) extern "system" fn wait(
    _: This,
    kind: u32,
    timeout_ms: u32,
    _list: *const u8,
    flags: u32,
    token: *mut u64,
) -> HRESULT {
    vx_tracy::title_thread_name("title: waits for frame events");
    let _zones = crate::submitzones::enter(crate::submitzones::Place::FrameWait);
    let origin = kind == ORIGIN;
    let limit = Duration::from_millis(u64::from(timeout_ms));
    let (tick, now, interval) = next_tick(kind, limit);
    let wait = tick.due.saturating_duration_since(now);
    // A poll: its time is up before the clock's next tick can come.
    let _timed = crate::framewaits::call(if limit < interval {
        crate::framewaits::Call::EventPoll
    } else {
        crate::framewaits::Call::EventWait
    });
    crate::framewaits::slept(wait.min(limit).as_micros() as u64);
    let hr = if wait > limit {
        sleep_until(now + limit);
        TIMEOUT
    } else {
        sleep_until(tick.due);
        if let Some(c) = clock().as_mut() {
            c.finish(&tick, Instant::now());
        }
        S_OK
    };
    #[cfg(feature = "diagnostics")]
    {
        use crate::copystat::{C, add};
        add(C::PaceWaits, 1);
        add(C::PaceUs, wait.min(limit).as_micros() as u64);
    }
    let begun_origin = origin_begins_frame(origin, hr, flags);
    // A frame begun on a time-out takes no tick: its flip still does.
    if begun_origin {
        // Tokens count frames (consecutive), not ticks.
        let frame = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
        // The title's frame as it begins one: the origin event's new token.
        vx_tracy::frame_mark_named!("title frame (origin event)");
        crate::host::tick();
        crate::finer_textures::tick();
        crate::resource::reap_evicted_held_tick();
        crate::stall::start();
        #[cfg(windows)]
        crate::antilag::sync_when_idle();
        if !token.is_null() {
            // SAFETY: checked non-null; the title passes its token.
            unsafe { token.write(frame) };
        }
    }
    #[cfg(feature = "diagnostics")]
    tracing::trace!(
        kind,
        timeout_ms,
        flags,
        hr,
        tick = tick.number,
        wait_us = wait.as_micros() as u64,
        frame = current(),
        "frame wait: returned"
    );
    drop(_timed);
    drop(_zones);
    // Emit RENDERSUBMIT_START only after WaitFrameEventX(ORIGIN) sleeping and
    // frame-origin housekeeping have completed so idle wait time is never
    // charged to RENDERSUBMIT.
    if begun_origin {
        crate::reflex::submit_begin();
    }
    hr
}

/// Device method: no statistics are kept, so none are returned.
pub(crate) extern "system" fn statistics(
    _: This,
    _token: u64,
    _kinds: u32,
    count: *mut u32,
    _out: *mut u8,
) -> HRESULT {
    if !count.is_null() {
        // SAFETY: checked non-null.
        unsafe { count.write(0) };
    }
    S_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unattended_clock_only_lifts_the_default_host_cap() {
        assert_eq!(host_rate(60, None, false), None);
        for setting in [0, 30, 60] {
            let rate = host_rate(setting, None, true);
            assert_eq!(rate, Some(1000));
            assert_eq!(interval_for_rate(SIXTIETH, rate), Duration::from_millis(1));
            assert_eq!(interval_for_rate(SIXTIETH * 2, rate), SIXTIETH * 2);
        }
        assert_eq!(host_rate(120, None, true), Some(120));
        for explicit in ["", "0", "60", "bad"] {
            assert_eq!(host_rate(60, Some(explicit.as_ref()), true), None);
        }
        assert_eq!(host_rate(60, Some("144".as_ref()), true), Some(144));
    }

    #[test]
    fn clock_rejects_the_same_invalid_overrides_as_the_title_settings() {
        let faster = Duration::from_secs(1) / 120;
        for unattended in [false, true] {
            for value in ["0", "1001", "bad", " "] {
                assert_eq!(host_rate(120, Some(value.as_ref()), unattended), Some(120));
                assert_eq!(host_rate(0, Some(value.as_ref()), unattended), None);
            }
            assert_eq!(host_rate(120, None, unattended), Some(120));
            assert_eq!(host_rate(60, Some(" 120 ".as_ref()), unattended), Some(120));
            assert_eq!(host_rate(120, Some("60".as_ref()), unattended), None);
            assert_eq!(host_rate(120, Some("30".as_ref()), unattended), None);
        }
        let max_rate = host_rate(60, Some("1000".as_ref()), false);
        assert_eq!(
            interval_for_rate(SIXTIETH, max_rate),
            Duration::from_millis(1)
        );
        assert_eq!(interval_for_rate(faster, Some(90)), faster);
        let cinematic = Duration::from_secs(1) / 30;
        assert_eq!(interval_for_rate(cinematic, Some(240)), cinematic);
    }

    fn sleep_precise(dur: Duration) {
        sleep_until(Instant::now() + dur);
    }

    #[test]
    fn the_interval_asked_for_again_leaves_the_ticks_where_they_are() {
        let start = Instant::now();
        let mut clock = Some(Clock::new(start, SIXTIETH, 100));
        // Tick 101 was waited for; the settings are applied 10 ms after it.
        clock.as_mut().unwrap().last[2] = 101;
        let again = start + SIXTIETH + Duration::from_millis(10);
        assert!(!run_at(&mut clock, SIXTIETH, again));
        let tick = clock.as_ref().unwrap().plan(2, again, SIXTIETH, false);
        assert_eq!((tick.number, tick.due), (102, start + SIXTIETH * 2));
        // Applied while the wait for tick 102 sleeps, which then ends: the
        // one after it is one interval on, not two after the call.
        assert!(!run_at(&mut clock, SIXTIETH, again));
        let c = clock.as_mut().unwrap();
        c.finish(&tick, tick.due);
        let next = c.plan(2, tick.due, SIXTIETH, false);
        assert_eq!((next.number, next.due), (103, start + SIXTIETH * 3));
    }

    #[test]
    fn another_interval_starts_the_clock_after_the_last_tick() {
        let start = Instant::now();
        let mut clock = None;
        assert!(run_at(&mut clock, SIXTIETH, start));
        clock.as_mut().unwrap().last[2] = 6;
        let changed = start + Duration::from_millis(100);
        let faster = Duration::from_secs(1) / 120;
        assert!(run_at(&mut clock, faster, changed));
        assert_eq!(
            clock.as_ref().unwrap().next(6, changed),
            (7, changed + faster)
        );
    }

    #[test]
    fn a_lagging_event_has_not_missed_a_tick_on_the_new_clock() {
        let start = Instant::now();
        let mut old = Clock::new(start, SIXTIETH, 0);
        old.last = [0, 3, 6];
        let mut clock = Some(old);
        let changed = start + SIXTIETH * 6;
        let interval = Duration::from_millis(10);
        assert!(run_at(&mut clock, interval, changed));
        let c = clock.as_ref().unwrap();
        for kind in [ORIGIN, 1, 2] {
            let tick = c.plan(kind, changed, interval, false);
            assert_eq!((tick.number, tick.due), (7, changed + interval));
        }
        // A genuine missed tick still lets a blocking wait return at once.
        let late = changed + interval + Duration::from_millis(1);
        let tick = c.plan(1, late, interval, false);
        assert_eq!((tick.number, tick.due), (7, late));
        assert!(c.plan(1, late, Duration::ZERO, false).due > late);
    }

    #[test]
    fn a_wait_from_an_old_clock_cannot_advance_a_replacement_at_the_same_rate() {
        let start = Instant::now();
        let mut old = Clock::new(start, SIXTIETH, 10);
        old.begun = Some(start);
        let sleeping = old.plan(ORIGIN, start, SIXTIETH, true);
        let mut clock = Some(old);
        let changed = start + Duration::from_millis(2);
        assert!(run_at(&mut clock, Duration::from_millis(10), changed));
        assert!(run_at(&mut clock, SIXTIETH, changed));
        let c = clock.as_mut().unwrap();
        c.finish(&sleeping, sleeping.due);
        assert_eq!(c.begun, Some(start));
        let next = c.plan(ORIGIN, sleeping.due, SIXTIETH, false);
        assert_eq!((next.number, next.due), (11, changed + SIXTIETH));
        c.finish(&next, next.due);
        assert_eq!(c.last[0], 11);
    }

    #[test]
    fn a_tick_is_due_at_the_same_instant_whenever_in_its_interval_it_is_asked() {
        let start = Instant::now();
        let clock = Clock::new(start, SIXTIETH, 5);
        for us in [0, 1, 4_000, 16_666] {
            assert_eq!(
                clock.next(5, start + Duration::from_micros(us)),
                (6, start + SIXTIETH)
            );
        }
        // On the tick, and after two missed: the next on the same grid.
        assert_eq!(clock.next(6, start + SIXTIETH), (7, start + SIXTIETH * 2));
        assert_eq!(
            clock.next(6, start + SIXTIETH * 3),
            (9, start + SIXTIETH * 4)
        );
    }

    #[test]
    fn sleep_precise_zero_returns_immediately() {
        let t = Instant::now();
        for _ in 0..1000 {
            sleep_precise(Duration::ZERO);
        }
        assert!(t.elapsed() < Duration::from_millis(50));
    }

    #[test]
    fn sleep_precise_reaches_deadline() {
        let target = Duration::from_millis(5);
        let t = Instant::now();
        sleep_precise(target);
        let elapsed = t.elapsed();
        assert!(elapsed >= target, "woke early: {elapsed:?} < {target:?}");
    }

    #[test]
    fn origin_begins_frame_only_for_completed_or_token_on_timeout_origin_waits() {
        assert!(origin_begins_frame(true, S_OK, 0));
        assert!(origin_begins_frame(true, TIMEOUT, TOKEN_ON_TIMEOUT));
        assert!(!origin_begins_frame(true, TIMEOUT, 0));
        assert!(!origin_begins_frame(false, S_OK, 0));
        assert!(!origin_begins_frame(false, S_OK, TOKEN_ON_TIMEOUT));
        assert!(!origin_begins_frame(false, TIMEOUT, TOKEN_ON_TIMEOUT));
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_frame_pacing_sleep_precision() {
        // 1. Zero-timeout poll overhead: std::thread::sleep(ZERO) vs sleep_precise(ZERO).
        const POLLS: usize = 50_000;
        let t0 = Instant::now();
        for _ in 0..POLLS {
            std::thread::sleep(Duration::ZERO);
        }
        let raw_zero_ms = t0.elapsed().as_secs_f64() * 1e3;

        let t1 = Instant::now();
        for _ in 0..POLLS {
            sleep_precise(Duration::ZERO);
        }
        let fast_zero_ms = t1.elapsed().as_secs_f64() * 1e3;

        // 2. 60 Hz frame pacing (16.667 ms) overshoot & jitter: std::thread::sleep vs sleep_precise.
        const FRAMES: usize = 30;
        let target = Duration::from_micros(16_667);
        let mut raw_overshoot_us = Vec::with_capacity(FRAMES);
        for _ in 0..FRAMES {
            let s = Instant::now();
            std::thread::sleep(target);
            raw_overshoot_us.push(s.elapsed().saturating_sub(target).as_micros() as f64);
        }
        let mut precise_overshoot_us = Vec::with_capacity(FRAMES);
        for _ in 0..FRAMES {
            let s = Instant::now();
            sleep_precise(target);
            precise_overshoot_us.push(s.elapsed().saturating_sub(target).as_micros() as f64);
        }
        let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
        let max = |v: &[f64]| v.iter().copied().fold(0.0f64, f64::max);

        eprintln!(
            "Frame pacing --release benchmark:\n\
             1. Zero-timeout polls ({POLLS}): sleep(0)={raw_zero_ms:.2} ms -> sleep_precise(0)={fast_zero_ms:.4} ms ({:.1}x)\n\
             2. 60 Hz (16.667 ms x {FRAMES}) overshoot:\n\
                std::thread::sleep: mean={:.1} us, max={:.1} us\n\
                sleep_precise:      mean={:.1} us, max={:.1} us ({:.1}x lower overshoot)",
            raw_zero_ms / fast_zero_ms.max(1e-6),
            mean(&raw_overshoot_us),
            max(&raw_overshoot_us),
            mean(&precise_overshoot_us),
            max(&precise_overshoot_us),
            mean(&raw_overshoot_us) / mean(&precise_overshoot_us).max(1e-3),
        );
    }
}
