//! Where the time of a pipeline a draw stands for goes (`super::make::wait_for`).
//!
//! A wait's length alone does not say whether the pipeline stood in the
//! queue, was translated, linked, read from disk or compiled by the driver,
//! nor whether its thread worked or stood itself. The thread that makes one
//! adds up each step here ([`time`]) and leaves the sums with it
//! ([`Making::end`]); the wait's line in the log has them.

use std::cell::Cell;
use std::time::{Duration, Instant};

/// A step of a pipeline's making.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Our translation of its shaders, or their read from the shader cache.
    Translate,
    /// Linking a mesh shader with its pixel shader.
    Link,
    /// Its root signature.
    Root,
    /// The blob's read from disk.
    Read,
    /// The driver's creation call.
    Driver,
    /// The driver's blob of it, asked for after a compile.
    Blob,
}

const STEPS: usize = 6;

thread_local! {
    static TOOK: Cell<[Duration; STEPS]> = const { Cell::new([Duration::ZERO; STEPS]) };
}

/// Adds the time `f` takes to `step`. What the same step adds within `f` is
/// part of it and not added twice.
pub(crate) fn time<R>(step: Step, f: impl FnOnce() -> R) -> R {
    let before = TOOK.get()[step as usize];
    let began = Instant::now();
    let made = f();
    let mut took = TOOK.get();
    took[step as usize] = before + began.elapsed();
    TOOK.set(took);
    made
}

/// What making one pipeline took.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Split {
    pub(crate) began: Instant,
    pub(crate) ended: Instant,
    took: [Duration; STEPS],
    /// Its thread's own processor time, in steps of some 16 ms.
    pub(crate) processor: Duration,
}

impl Split {
    pub(crate) fn of(&self, step: Step) -> Duration {
        self.took[step as usize]
    }

    /// The time in none of the steps.
    pub(crate) fn other(&self) -> Duration {
        (self.ended - self.began).saturating_sub(self.took.iter().sum())
    }
}

/// A making under way on this thread.
pub(crate) struct Making {
    began: Instant,
    processor: Duration,
}

impl Making {
    pub(crate) fn begin() -> Self {
        TOOK.set([Duration::ZERO; STEPS]);
        Self { began: Instant::now(), processor: processor_time() }
    }

    pub(crate) fn end(&self) -> Split {
        Split {
            began: self.began,
            ended: Instant::now(),
            took: TOOK.get(),
            processor: processor_time().saturating_sub(self.processor),
        }
    }
}

/// How a wait that began at `asked` divides: before its making began, how
/// long that was under way already when the wait began, and from its end to
/// `woken`.
pub(crate) fn around(split: &Split, asked: Instant, woken: Instant) -> (Duration, Duration, Duration) {
    (
        split.began.saturating_duration_since(asked),
        asked.saturating_duration_since(split.began),
        woken.saturating_duration_since(split.ended),
    )
}

/// This thread's processor time so far.
fn processor_time() -> Duration {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: our own thread's pseudo handle and four valid out pointers.
    let ok = unsafe { GetThreadTimes(GetCurrentThread(), &mut created, &mut exited, &mut kernel, &mut user) };
    let ticks = |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
    if ok == 0 { Duration::ZERO } else { Duration::from_nanos((ticks(kernel) + ticks(user)) * 100) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn each_step_has_its_own_time_and_a_nested_one_is_not_added_twice() {
        let making = Making::begin();
        time(Step::Translate, || {
            time(Step::Translate, || std::thread::sleep(10 * MS));
            std::thread::sleep(5 * MS);
        });
        time(Step::Driver, || std::thread::sleep(5 * MS));
        time(Step::Driver, || std::thread::sleep(5 * MS));
        let split = making.end();
        let whole = split.ended - split.began;
        assert!(split.of(Step::Translate) >= 15 * MS && split.of(Step::Driver) >= 10 * MS);
        assert!(split.of(Step::Translate) + split.of(Step::Driver) <= whole);
        assert_eq!(split.of(Step::Link), Duration::ZERO);
        assert_eq!(split.other(), whole - split.of(Step::Translate) - split.of(Step::Driver));
        assert_eq!(Making::begin().end().of(Step::Driver), Duration::ZERO, "the next one starts at nothing");
    }

    #[test]
    fn a_wait_divides_around_the_making() {
        let at = Instant::now();
        let split = Split { began: at + 30 * MS, ended: at + 90 * MS, took: [Duration::ZERO; STEPS], processor: MS };
        assert_eq!(around(&split, at, at + 100 * MS), (30 * MS, Duration::ZERO, 10 * MS), "asked before it was taken");
        assert_eq!(around(&split, at + 50 * MS, at + 90 * MS), (Duration::ZERO, 20 * MS, Duration::ZERO), "under way");
    }
}
