//! After a crash the process ends, whatever else is stuck
//! (`REVIVE_CRASH_EXIT_S`, 20 s; `0`: it may take for ever, as before).
//!
//! When our report is written the title's own handler for crashes runs. It
//! waits for things that may never come on a PC, a lock of a thread that is
//! stuck for one, and with no limit the game's window stays, "not
//! responding", until the player ends it. Now a thread of ours ends the
//! process when that handler has not come back in time. The last steps of a
//! host GPU failure ([`arm`]) get the same limit: they wait for other
//! threads too.
//!
//! That thread is there from the start: one made in a crash could wait for
//! good for the loader's lock. At the end it asks for no memory, since the
//! heap's lock may be held by whoever is stuck.
//!
//! Nothing changes for a run that does not crash: the thread sleeps on a
//! condition variable and is never woken.
//!
//! Ported from Xiaohu 4.1.0 3e0a7d7
//! (`crates/xiaohu-loader/src/crash_exit.rs`, GPL-3.0-or-later); the limit
//! for a host GPU failure is ours.

use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS;

const SWITCH: &str = "REVIVE_CRASH_EXIT_S";
const USUAL_S: u64 = 20;
/// The longest limit: ten minutes.
const MOST_S: u64 = 600;

/// The end that is due: when, and the code the process ends with.
struct Watch {
    due: Mutex<Option<(Instant, u32)>>,
    changed: Condvar,
}

static WATCH: Watch = Watch::new();
/// Set by [`start`]; none: off, or no thread.
static LIMIT: OnceLock<Option<Duration>> = OnceLock::new();

/// Whole seconds, at most ten minutes; `None`: off.
fn limit_of(value: Option<&str>) -> Option<Duration> {
    let value = value.unwrap_or_default().trim();
    if vx_core::switch::on_off(value) == Some(false) {
        return None;
    }
    // (`1` is an on word: nobody means one second by it.)
    let seconds = value.parse::<u64>().ok().filter(|&s| s > 1).unwrap_or(USUAL_S);
    Some(Duration::from_secs(seconds.min(MOST_S)))
}

impl Watch {
    const fn new() -> Watch {
        Watch { due: Mutex::new(None), changed: Condvar::new() }
    }

    /// The process ends `limit` from now, unless [`Self::over`] is said
    /// before. False: an end is due already, by another thread's crash.
    fn due(&self, limit: Duration, code: u32) -> bool {
        let mut due = self.due.lock().unwrap_or_else(|e| e.into_inner());
        if due.is_some() {
            return false;
        }
        *due = Some((Instant::now() + limit, code));
        self.changed.notify_all();
        true
    }

    fn over(&self) {
        *self.due.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.changed.notify_all();
    }

    /// Waits for an end that is due and comes; its code.
    fn wait(&self) -> u32 {
        let mut due = self.due.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            due = match *due {
                None => self.changed.wait(due).unwrap_or_else(|e| e.into_inner()),
                Some((at, code)) => {
                    let left = at.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return code;
                    }
                    self.changed.wait_timeout(due, left).unwrap_or_else(|e| e.into_inner()).0
                }
            };
        }
    }
}

/// Starts the thread; before any title code runs.
pub(crate) fn start() {
    LIMIT.get_or_init(|| {
        let limit = limit_of(std::env::var(SWITCH).ok().as_deref())?;
        let spawned = std::thread::Builder::new().name("vx-crash-exit".into()).stack_size(128 << 10).spawn(|| {
            use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
            let code = WATCH.wait();
            // No exit functions and no detach code: they could wait for a
            // lock of a stuck thread.
            // SAFETY: our own process.
            unsafe { TerminateProcess(GetCurrentProcess(), code) };
        });
        spawned.is_ok().then_some(limit)
    });
}

/// Runs `handler`, the title's own for the crash `info` tells of, for a
/// limited time. What it answers is given on.
///
/// # Safety
/// `info` is null or comes from the system, for an exception being
/// dispatched.
pub unsafe fn limited(info: *const EXCEPTION_POINTERS, handler: impl FnOnce() -> i32) -> i32 {
    // SAFETY: forwarded from the caller.
    unsafe { limited_by(&WATCH, LIMIT.get().copied().flatten(), info, handler) }
}

/// [`limited`], with the watch and the limit it goes by.
///
/// # Safety
/// As [`limited`].
unsafe fn limited_by(
    watch: &Watch,
    limit: Option<Duration>,
    info: *const EXCEPTION_POINTERS,
    handler: impl FnOnce() -> i32,
) -> i32 {
    let Some(limit) = limit else { return handler() };
    // SAFETY: by contract.
    let record = unsafe { info.as_ref().and_then(|i| i.ExceptionRecord.as_ref()) };
    let code = record.map_or(1, |record| record.ExceptionCode as u32);
    // (0 would be a good end.)
    if !watch.due(limit, code.max(1)) {
        return handler();
    }
    crate::log_crash(&format!(
        "  the title's own crash handler runs; the process ends in {} s if it does not come back ({SWITCH})",
        limit.as_secs()
    ));
    let answer = handler();
    watch.over();
    answer
}

/// A failure that ends the run by itself and never comes back (the host
/// GPU's) begins its last steps: the process ends with `code` when the
/// limit has passed, whatever those steps wait for. The seconds it has, or
/// none when the limit is off or an end is due already.
pub fn arm(code: u32) -> Option<u64> {
    let limit = LIMIT.get().copied().flatten()?;
    WATCH.due(limit, code.max(1)).then_some(limit.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_is_whole_seconds_and_twenty_unless_it_says() {
        for (value, seconds) in [
            (None, 20),
            (Some(""), 20),
            (Some("soon"), 20),
            (Some("1"), 20),
            (Some("on"), 20),
            (Some(" 4 "), 4),
            (Some("20"), 20),
            (Some("9999"), 600),
        ] {
            assert_eq!(limit_of(value), Some(Duration::from_secs(seconds)), "{value:?}");
        }
        for off in ["0", "off", " OFF ", "false", "no"] {
            assert_eq!(limit_of(Some(off)), None, "{off:?}");
        }
    }

    #[test]
    fn a_handler_that_hangs_brings_the_end_and_one_that_returns_does_not() {
        static OF_THE_TEST: Watch = Watch::new();
        let ms = Duration::from_millis;
        let end = std::thread::spawn(|| (OF_THE_TEST.wait(), Instant::now()));
        assert!(OF_THE_TEST.due(ms(200), 5));
        assert!(!OF_THE_TEST.due(ms(1), 6), "the first crash's end stays");
        OF_THE_TEST.over();
        std::thread::sleep(ms(300));
        assert!(!end.is_finished(), "that handler came back");
        let began = Instant::now();
        assert!(OF_THE_TEST.due(ms(100), 7));
        let (code, at) = end.join().unwrap();
        assert_eq!(code, 7);
        assert!(at.duration_since(began) >= ms(100));
    }

    fn due_now(watch: &Watch) -> Option<u32> {
        watch.due.lock().unwrap().map(|(_, code)| code)
    }

    /// The title's handler has the limit while it runs, with the crash's
    /// own code for the end, and none when it has come back.
    #[test]
    fn the_limit_holds_while_the_titles_handler_runs_and_no_longer() {
        use windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD;
        static OF_THE_TEST: Watch = Watch::new();
        let long = Some(Duration::from_secs(3_600));
        // SAFETY: plain data of the system's, all zero but the code.
        let mut record: EXCEPTION_RECORD = unsafe { std::mem::zeroed() };
        record.ExceptionCode = 0xC000_0005_u32 as i32;
        let info = EXCEPTION_POINTERS { ExceptionRecord: &mut record, ContextRecord: std::ptr::null_mut() };
        // SAFETY: the record above, as the system would pass it.
        let answer = unsafe {
            limited_by(&OF_THE_TEST, long, &info, || {
                assert_eq!(due_now(&OF_THE_TEST), Some(0xC000_0005));
                // Another thread's crash meanwhile: its handler runs too,
                // and the first one's end stays.
                assert_eq!(limited_by(&OF_THE_TEST, long, std::ptr::null(), || 3), 3);
                assert_eq!(due_now(&OF_THE_TEST), Some(0xC000_0005));
                1
            })
        };
        assert_eq!(answer, 1);
        assert_eq!(due_now(&OF_THE_TEST), None, "the handler came back");
        // No record: the end still has a code that is no good end's.
        // SAFETY: null is allowed.
        let seen = unsafe { limited_by(&OF_THE_TEST, long, std::ptr::null(), || due_now(&OF_THE_TEST).map_or(-1, |code| code as i32)) };
        assert_eq!(seen, 1);
        // Off: the handler runs, and nothing is due.
        // SAFETY: as above.
        let answer = unsafe { limited_by(&OF_THE_TEST, None, &info, || due_now(&OF_THE_TEST).map_or(7, |_| 0)) };
        assert_eq!(answer, 7);
    }
}
