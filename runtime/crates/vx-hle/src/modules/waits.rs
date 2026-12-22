//! The title's `Sleep`, passed to the host with the call's place in the
//! title noted for the frame's waits (`vx_gpu::framewaits`): its
//! polls sleep where its render thread ends a frame and where one of its
//! pools has run out, and only the place tells those apart.
//!
//! The `VICTORYX_WAIT_SPIN_US` setting lets title-imported non-alertable single-object waits poll briefly
//! before blocking; it auto-enables at 50 µs on CPUs with 12+ logical threads (0 below), and `0` disables it.
//! `VICTORYX_WAIT_POLL_MAX_US` caps the pause between those polls (16 µs unless set).
#![allow(non_snake_case)]

use std::hint::spin_loop;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HANDLE, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{
    WaitForSingleObject as host_wait_for_single_object,
    WaitForSingleObjectEx as host_wait_for_single_object_ex,
};

use crate::{HleModule, hle_export, runtime};

/// `Sleep(ms)`: the return address is the place, and it is on the stack
/// only here, before any frame of ours.
#[unsafe(naked)]
extern "system" fn Sleep(_ms: u32) {
    core::arch::naked_asm!("mov rdx, [rsp]", "jmp {from}", from = sym sleep_from)
}

/// `Sleep(ms)` called from `caller`.
extern "system" fn sleep_from(ms: u32, caller: usize) {
    // An offset past the image's end is a caller above the title, and
    // reads as one.
    let place = runtime::main_image()
        .and_then(|base| caller.checked_sub(base))
        .unwrap_or(0);
    // SAFETY: plain wait.
    vx_gpu::framewaits::title_sleep(place, ms, || unsafe {
        windows_sys::Win32::System::Threading::Sleep(ms)
    });
}

/// Maximum spin window accepted from the environment. Longer windows
/// have already shown diminishing returns and can steal time from workers.
const MAX_WAIT_SPIN_US: u32 = 200;

/// Logical-thread floor above which wait polling auto-enables at [`AUTO_WAIT_SPIN_US`].
const AUTO_WAIT_SPIN_THREADS: usize = 12;
const AUTO_WAIT_SPIN_US: u32 = 50;

/// Initial poll cadence and exponential-backoff cap while in the short spin window.
/// Doubling `1 -> 2 -> 4 -> 8 -> 16 us` keeps <1 us initial wakeup latency while
/// cutting ring-0 `WaitForSingleObject(handle, 0)` syscalls per 50 us wait from ~50 to ~6.
const WAIT_POLL_INITIAL_US: u64 = 1;
const WAIT_POLL_MAX_US: u64 = 16;
/// The name of the setting that caps the backoff lower ([`wait_poll_max_us`]).
const WAIT_POLL_MAX_VAR: &str = "VICTORYX_WAIT_POLL_MAX_US";
/// `PAUSE` iterations between `Instant::now()` timestamp reads during spin waits.
const WAIT_SPIN_BATCH: u32 = 16;

/// Default spin window for a host with `logical_threads` hardware threads.
fn default_wait_spin_us(logical_threads: usize) -> u32 {
    if logical_threads >= AUTO_WAIT_SPIN_THREADS {
        AUTO_WAIT_SPIN_US
    } else {
        0
    }
}

/// Parse the spin window, falling back to `default_us` when unset and 0 on malformed values.
fn parse_wait_spin_us(raw: Option<&str>, default_us: u32) -> u32 {
    match raw {
        None => default_us.min(MAX_WAIT_SPIN_US),
        Some(value) if value.trim().is_empty() => default_us.min(MAX_WAIT_SPIN_US),
        Some(value) => value
            .trim()
            .parse::<u32>()
            .unwrap_or(0)
            .min(MAX_WAIT_SPIN_US),
    }
}

/// The spin window is fixed at module initialization, before title imports are resolved.
fn wait_spin_us() -> u32 {
    static SPIN_US: OnceLock<u32> = OnceLock::new();
    *SPIN_US.get_or_init(|| {
        let logical = std::thread::available_parallelism().map_or(1, |n| n.get());
        let default_us = default_wait_spin_us(logical);
        let raw = std::env::var("VICTORYX_WAIT_SPIN_US").ok();
        let requested = raw
            .as_deref()
            .and_then(|value| value.trim().parse::<u32>().ok());
        let spin_us = parse_wait_spin_us(raw.as_deref(), default_us);

        if let Some(requested) = requested {
            if requested > MAX_WAIT_SPIN_US {
                tracing::warn!(
                    requested_us = requested,
                    max_us = MAX_WAIT_SPIN_US,
                    "VICTORYX_WAIT_SPIN_US was clamped"
                );
            }
        } else if raw.as_deref().is_some_and(|v| !v.trim().is_empty()) {
            tracing::warn!("invalid VICTORYX_WAIT_SPIN_US; wait polling remains disabled");
        }

        if spin_us != 0 {
            tracing::info!(
                spin_us,
                logical,
                auto = raw.is_none(),
                "title wait polling enabled (non-alertable single-object waits; VICTORYX_WAIT_SPIN_US=0 disables)"
            );
        }
        spin_us
    })
}

/// `VICTORYX_WAIT_POLL_MAX_US`: the longest pause between two polls in the
/// spin window, 1 to [`WAIT_POLL_MAX_US`] µs; unset, the backoff as it is
/// (1, 2, 4, 8, 16). `1` polls about every microsecond for the whole window,
/// as jaxe does (its 48.5 to 52.3 fps on an RX 9070 XT was measured with that
/// cadence together with other changes, so this one's share is not known):
/// a waiter sees its signal sooner, for more zero-timeout wait calls on the
/// polling threads. Read once. Ported from MrEikka/jaxe 22318a8
/// (GPL-3.0-or-later).
fn wait_poll_max_us() -> u64 {
    static MAX_US: OnceLock<u64> = OnceLock::new();
    *MAX_US.get_or_init(|| {
        let raw = std::env::var(WAIT_POLL_MAX_VAR).ok();
        let (max_us, said) = parse_wait_poll_max_us(raw.as_deref());
        let raw = raw.unwrap_or_default();
        match said {
            PollSaid::Unset => {}
            PollSaid::Taken => {
                tracing::info!("{WAIT_POLL_MAX_VAR}: title wait polls at most {max_us} µs apart")
            }
            PollSaid::Clamped => {
                tracing::warn!("{WAIT_POLL_MAX_VAR}={raw:?} is outside 1..=16; {max_us} taken")
            }
            PollSaid::Invalid => {
                tracing::warn!("{WAIT_POLL_MAX_VAR}={raw:?} is not a number; 16 taken")
            }
        }
        max_us
    })
}

/// What [`parse_wait_poll_max_us`] made of the value, for the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PollSaid {
    Unset,
    Taken,
    Clamped,
    Invalid,
}

/// The poll cap from the setting's value: [`WAIT_POLL_MAX_US`] when unset,
/// empty or not a number, else the value held to `1..=WAIT_POLL_MAX_US`.
fn parse_wait_poll_max_us(raw: Option<&str>) -> (u64, PollSaid) {
    let Some(value) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return (WAIT_POLL_MAX_US, PollSaid::Unset);
    };
    match value.parse::<u64>() {
        Ok(us) if (1..=WAIT_POLL_MAX_US).contains(&us) => (us, PollSaid::Taken),
        Ok(us) => (us.clamp(1, WAIT_POLL_MAX_US), PollSaid::Clamped),
        Err(_) => (WAIT_POLL_MAX_US, PollSaid::Invalid),
    }
}

/// Poll a waitable object briefly before making the requested blocking wait,
/// the polls at most [`wait_poll_max_us`] apart.
#[inline]
fn wait_with_spin(timeout_ms: u32, spin_us: u32, wait: impl FnMut(u32) -> u32) -> u32 {
    wait_with_spin_capped(timeout_ms, spin_us, wait_poll_max_us(), wait)
}

/// Poll a waitable object briefly before making the requested blocking wait.
///
/// A zero-timeout wait is not a peek: if the object is signaled, the call
/// performs the normal acquisition/auto-reset and that result belongs to
/// the caller. Only WAIT_TIMEOUT is safe to retry. If the object is signaled
/// after the last poll, it remains signaled for the final blocking wait.
///
/// A finite timeout can be extended by the spin window plus one in-flight poll;
/// INFINITE remains infinite because internal WAIT_TIMEOUT results are never returned.
/// The pause between polls doubles from [`WAIT_POLL_INITIAL_US`] up to `max_poll_us`.
#[inline]
fn wait_with_spin_capped(
    timeout_ms: u32,
    spin_us: u32,
    max_poll_us: u64,
    mut wait: impl FnMut(u32) -> u32,
) -> u32 {
    if timeout_ms == 0 || spin_us == 0 {
        return wait(timeout_ms);
    }

    let deadline = Instant::now() + Duration::from_micros(u64::from(spin_us));
    let mut poll_us = WAIT_POLL_INITIAL_US;
    let mut first_poll = true;
    loop {
        if !first_poll && Instant::now() >= deadline {
            break;
        }
        first_poll = false;

        let result = wait(0);
        if result != WAIT_TIMEOUT {
            return result;
        }

        let now = Instant::now();
        if now >= deadline {
            break;
        }

        let next_poll = (now + Duration::from_micros(poll_us)).min(deadline);
        poll_us = (poll_us << 1).min(max_poll_us);
        loop {
            for _ in 0..WAIT_SPIN_BATCH {
                spin_loop();
            }
            if Instant::now() >= next_poll {
                break;
            }
        }
    }

    wait(timeout_ms)
}

/// Alertable waits are passed straight through so APC delivery remains exactly
/// the host API's responsibility.
#[inline]
fn wait_ex_with_spin(
    timeout_ms: u32,
    spin_us: u32,
    alertable: i32,
    mut wait: impl FnMut(u32, i32) -> u32,
) -> u32 {
    if alertable != 0 {
        return wait(timeout_ms, alertable);
    }

    wait_with_spin(timeout_ms, spin_us, |timeout| wait(timeout, alertable))
}

/// The title's WaitForSingleObject, with the optional poll-before-block path.
extern "system" fn WaitForSingleObject(handle: HANDLE, timeout_ms: u32) -> u32 {
    wait_with_spin(timeout_ms, wait_spin_us(), |timeout| unsafe {
        host_wait_for_single_object(handle, timeout)
    })
}

/// The title's WaitForSingleObjectEx; alertable waits are never polled.
extern "system" fn WaitForSingleObjectEx(handle: HANDLE, timeout_ms: u32, alertable: i32) -> u32 {
    wait_ex_with_spin(
        timeout_ms,
        wait_spin_us(),
        alertable,
        |timeout, alertable| unsafe { host_wait_for_single_object_ex(handle, timeout, alertable) },
    )
}

pub(crate) fn module() -> HleModule {
    let mut exports = vec![hle_export!(Sleep)];
    // Do not install wait hooks at all unless explicitly enabled. The default
    // path therefore adds no per-wait branch or atomic read.
    if wait_spin_us() != 0 {
        // read (and said) once here, before the first poll
        wait_poll_max_us();
        exports.push(hle_export!(WaitForSingleObject));
        exports.push(hle_export!(WaitForSingleObjectEx));
    }

    HleModule {
        name: "waits",
        dlls: &["kernel32.dll", "kernelbase.dll", "api-ms-win-core-synch-*"],
        exports,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, CreateMutexW, ReleaseMutex, SetEvent,
    };

    #[test]
    fn spin_setting_is_adaptive_and_bounded() {
        assert_eq!(default_wait_spin_us(8), 0);
        assert_eq!(default_wait_spin_us(11), 0);
        assert_eq!(default_wait_spin_us(12), 50);
        assert_eq!(default_wait_spin_us(32), 50);

        assert_eq!(parse_wait_spin_us(None, 0), 0);
        assert_eq!(parse_wait_spin_us(None, 50), 50);
        assert_eq!(parse_wait_spin_us(Some(""), 50), 50);
        assert_eq!(parse_wait_spin_us(Some("0"), 50), 0);
        assert_eq!(parse_wait_spin_us(Some(" 50 "), 0), 50);
        assert_eq!(parse_wait_spin_us(Some("200"), 0), 200);
        assert_eq!(parse_wait_spin_us(Some("201"), 0), MAX_WAIT_SPIN_US);
        assert_eq!(parse_wait_spin_us(Some("not-a-number"), 50), 0);
    }

    #[test]
    fn signaled_poll_result_is_returned_without_a_second_wait() {
        let mut calls = Vec::new();
        let result = wait_with_spin(100, 50, |timeout| {
            calls.push(timeout);
            WAIT_OBJECT_0
        });

        assert_eq!(result, WAIT_OBJECT_0);
        assert_eq!(calls, [0]);
    }

    #[test]
    fn zero_timeout_is_not_extended_by_the_spin_window() {
        let mut calls = Vec::new();
        let result = wait_with_spin(0, 50, |timeout| {
            calls.push(timeout);
            WAIT_TIMEOUT
        });

        assert_eq!(result, WAIT_TIMEOUT);
        assert_eq!(calls, [0]);
    }

    #[test]
    fn disabled_spin_uses_the_original_timeout_once() {
        let mut calls = Vec::new();
        let result = wait_with_spin(17, 0, |timeout| {
            calls.push(timeout);
            WAIT_TIMEOUT
        });

        assert_eq!(result, WAIT_TIMEOUT);
        assert_eq!(calls, [17]);
    }

    #[test]
    fn final_wait_keeps_the_callers_original_timeout() {
        for original_timeout in [17, u32::MAX] {
            let mut calls = Vec::new();
            let result = wait_with_spin(original_timeout, 1, |timeout| {
                calls.push(timeout);
                if timeout == 0 {
                    WAIT_TIMEOUT
                } else {
                    WAIT_OBJECT_0
                }
            });

            assert_eq!(result, WAIT_OBJECT_0);
            assert_eq!(calls.first(), Some(&0));
            assert_eq!(calls.last(), Some(&original_timeout));
        }
    }

    #[test]
    fn non_timeout_statuses_are_returned_without_retrying() {
        for status in [0x80, u32::MAX] {
            let mut calls = 0;
            let result = wait_with_spin(17, 50, |_| {
                calls += 1;
                status
            });

            assert_eq!(result, status);
            assert_eq!(calls, 1);
        }
    }

    #[test]
    fn alertable_waits_bypass_polling() {
        let mut calls = Vec::new();
        let result = wait_ex_with_spin(17, 50, 1, |timeout, alertable| {
            calls.push((timeout, alertable));
            WAIT_TIMEOUT
        });

        assert_eq!(result, WAIT_TIMEOUT);
        assert_eq!(calls, [(17, 1)]);
    }

    #[test]
    fn auto_reset_event_poll_consumes_the_signal_exactly_once() {
        // SAFETY: create and close an event owned by this test.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        assert!(!event.is_null());
        // SAFETY: event is valid and owned by this test.
        assert_ne!(unsafe { SetEvent(event) }, 0);

        let result = wait_ex_with_spin(u32::MAX, 50, 0, |timeout, alertable| unsafe {
            host_wait_for_single_object_ex(event, timeout, alertable)
        });
        assert_eq!(result, WAIT_OBJECT_0);

        // The successful poll was the caller's wait and consumed the auto-reset
        // signal; it must not be consumed a second time.
        // SAFETY: event remains valid until CloseHandle below.
        assert_eq!(
            unsafe { host_wait_for_single_object(event, 0) },
            WAIT_TIMEOUT
        );
        // SAFETY: close the handle created above.
        assert_ne!(unsafe { CloseHandle(event) }, 0);
    }

    #[test]
    fn abandoned_mutex_result_is_returned_and_ownership_is_granted_once() {
        // SAFETY: create and close a mutex owned by this test.
        let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, std::ptr::null()) };
        assert!(!mutex.is_null());

        let mutex_handle = mutex as usize;
        let owner = std::thread::spawn(move || {
            // SAFETY: the parent keeps the mutex handle open until this thread joins.
            assert_eq!(
                unsafe { host_wait_for_single_object(mutex_handle as HANDLE, u32::MAX) },
                WAIT_OBJECT_0
            );
            // Exiting while owning the mutex deliberately makes it abandoned.
        });
        owner.join().expect("mutex owner thread");

        let mut calls = Vec::new();
        let result = wait_ex_with_spin(1_000, 50, 0, |timeout, alertable| {
            calls.push(timeout);
            // SAFETY: the mutex remains valid and is not owned by another thread.
            unsafe { host_wait_for_single_object_ex(mutex, timeout, alertable) }
        });

        assert_eq!(result, 0x80); // WAIT_ABANDONED_0
        assert_eq!(calls, [0]);
        // SAFETY: WAIT_ABANDONED granted ownership to this thread.
        assert_ne!(unsafe { ReleaseMutex(mutex) }, 0);
        // SAFETY: close the mutex created above.
        assert_ne!(unsafe { CloseHandle(mutex) }, 0);
    }

    #[test]
    fn signal_after_the_spin_window_is_seen_by_the_final_wait() {
        // SAFETY: create an event shared with the signaling test thread.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        assert!(!event.is_null());

        let signal_handle = event as usize;
        let signaler = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            // SAFETY: the parent keeps the event alive until this thread joins.
            assert_ne!(unsafe { SetEvent(signal_handle as HANDLE) }, 0);
        });

        let result = wait_ex_with_spin(1_000, 50, 0, |timeout, alertable| unsafe {
            host_wait_for_single_object_ex(event, timeout, alertable)
        });
        assert_eq!(result, WAIT_OBJECT_0);
        signaler.join().expect("event signaler thread");

        // SAFETY: close the handle created above after the signaler has joined.
        assert_ne!(unsafe { CloseHandle(event) }, 0);
    }

    #[test]
    fn exponential_backoff_bounds_zero_timeout_polls() {
        let mut zero_polls = 0u32;
        let result = wait_with_spin(1, 50, |timeout| {
            if timeout == 0 {
                zero_polls += 1;
            }
            WAIT_TIMEOUT
        });
        assert_eq!(result, WAIT_TIMEOUT);
        assert!(
            (2..=10).contains(&zero_polls),
            "50 us spin with 1->2->4->8->16 us backoff should poll 2..=10 times, got {zero_polls}"
        );
    }

    #[test]
    fn the_poll_cap_reads_1_to_16_and_keeps_16_otherwise() {
        assert_eq!(parse_wait_poll_max_us(None), (16, PollSaid::Unset));
        assert_eq!(parse_wait_poll_max_us(Some(" ")), (16, PollSaid::Unset));
        assert_eq!(parse_wait_poll_max_us(Some("1")), (1, PollSaid::Taken));
        assert_eq!(parse_wait_poll_max_us(Some(" 4 ")), (4, PollSaid::Taken));
        assert_eq!(parse_wait_poll_max_us(Some("16")), (16, PollSaid::Taken));
        assert_eq!(parse_wait_poll_max_us(Some("0")), (1, PollSaid::Clamped));
        assert_eq!(parse_wait_poll_max_us(Some("64")), (16, PollSaid::Clamped));
        assert_eq!(parse_wait_poll_max_us(Some("-1")), (16, PollSaid::Invalid));
        assert_eq!(
            parse_wait_poll_max_us(Some("fast")),
            (16, PollSaid::Invalid)
        );
    }

    #[test]
    fn a_lower_poll_cap_polls_more_often_in_the_same_window() {
        let polls = |max_poll_us| {
            let mut zero_polls = 0u32;
            let result = wait_with_spin_capped(1, 400, max_poll_us, |timeout| {
                zero_polls += u32::from(timeout == 0);
                WAIT_TIMEOUT
            });
            assert_eq!(result, WAIT_TIMEOUT);
            zero_polls
        };
        // The backoff polls at most about 5 + 400 / 16 times however the
        // thread runs; the flat cadence polls far more often unless the test
        // thread is put aside, so it gets the best of three tries.
        let flat = (0..3).map(|_| polls(1)).max().unwrap();
        let backoff = polls(WAIT_POLL_MAX_US);
        assert!(
            flat > backoff,
            "1 us cap: {flat} polls, 16 us cap: {backoff}"
        );
    }

    /// Compares fixed 1 us polling (old) vs exponential backoff (new) on real
    /// Windows `WaitForSingleObject` kernel transitions across 16 concurrent threads.
    #[test]
    #[ignore = "benchmark"]
    fn bench_wait_spin_kernel_syscalls() {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::{Arc, Barrier};

        fn old_wait_with_spin(timeout_ms: u32, spin_us: u32, mut wait: impl FnMut(u32) -> u32) -> u32 {
            if timeout_ms == 0 || spin_us == 0 {
                return wait(timeout_ms);
            }
            let deadline = Instant::now() + Duration::from_micros(u64::from(spin_us));
            let mut first = true;
            loop {
                if !first && Instant::now() >= deadline {
                    break;
                }
                first = false;
                let r = wait(0);
                if r != WAIT_TIMEOUT {
                    return r;
                }
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let next_poll = now + Duration::from_micros(1);
                while {
                    let now = Instant::now();
                    now < next_poll && now < deadline
                } {
                    spin_loop();
                }
            }
            wait(timeout_ms)
        }

        const THREADS: usize = 16;
        const ITERS: usize = 500;
        let run = |label: &str, use_new: bool| {
            let calls = Arc::new(AtomicU64::new(0));
            let barrier = Arc::new(Barrier::new(THREADS));
            let t0 = Instant::now();
            std::thread::scope(|s| {
                for _ in 0..THREADS {
                    let calls = calls.clone();
                    let barrier = barrier.clone();
                    s.spawn(move || {
                        // SAFETY: unsignaled event owned by this thread and closed below.
                        let ev = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
                        assert!(!ev.is_null());
                        barrier.wait();
                        let mut local = 0u64;
                        for _ in 0..ITERS {
                            let cb = |timeout: u32| {
                                if timeout == 0 {
                                    local += 1;
                                    // SAFETY: valid unsignaled event handle.
                                    unsafe { host_wait_for_single_object(ev, 0) }
                                } else {
                                    WAIT_TIMEOUT
                                }
                            };
                            if use_new {
                                wait_with_spin(1, 50, cb);
                            } else {
                                old_wait_with_spin(1, 50, cb);
                            }
                        }
                        calls.fetch_add(local, Ordering::Relaxed);
                        // SAFETY: valid handle created above.
                        unsafe { CloseHandle(ev) };
                    });
                }
            });
            let elapsed = t0.elapsed();
            let total_syscalls = calls.load(Ordering::Relaxed);
            let per_wait = total_syscalls as f64 / (THREADS * ITERS) as f64;
            println!(
                "WAITS [{label:12}] 16T x {ITERS} waits (50 us spin): total_syscalls={total_syscalls:7} ({per_wait:4.1}/wait), wall={:.2} ms",
                elapsed.as_secs_f64() * 1e3
            );
        };
        run("fixed-1us", false);
        run("exp-backoff", true);
    }
}
