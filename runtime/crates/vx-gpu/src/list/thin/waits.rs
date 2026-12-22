//! Where a submission's time goes with the lists written down: waiting for
//! lists not translated yet, and what that wait consists of (several lists, or
//! the tail of one), against the rest of the title's call. And what translating
//! costs, with the share of it the threads were on a core.
//!
//! Some readings of the clock a submission and a chunk of words, none a draw.
//! A line every five seconds ([`line_due`]). The times of submissions are the
//! submitting threads' (one, with this title), those of translating are sums
//! over all threads and must not be held against a frame.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// What is counted, in a [`Lane`]'s order (times in nanoseconds).
#[derive(Clone, Copy)]
pub(super) enum Count {
    /// The title's submissions of lists.
    Calls,
    /// Of them, those that found a list not translated to its end.
    Waited,
    /// Lists not finished, at those calls.
    Lists,
    /// Words left to translate in them, the chunks under way included.
    Words,
    /// Words left in the longest of each call.
    Largest,
    /// The calls' time until every list was translated.
    Wait,
    /// Of it: the submitting thread translating.
    Own,
    /// Of it: asleep with one list left.
    OneLeft,
    /// Of it: asleep with more than one left.
    ManyLeft,
    /// The rest of the call: preparing and sending, with any wait for the card
    /// in it, and what other queues held and can go now.
    Rest,
    /// Chunks of words translated, and their words.
    Chunks,
    Translated,
    /// Translating, over all threads.
    Translate,
    /// Of it: on threads of the title's, the submitting one's included.
    TranslateTitle,
    /// Of it: lists a submission was waiting for already.
    TranslateAsked,
    /// Cycles the threads ran while translating, and the clock's over that
    /// time; and both for the lists a submission was waiting for.
    Ran,
    Passed,
    RanAsked,
    PassedAsked,
    /// Calls made outside the stream on a list written down
    /// (`super::for_external`: a method not written down, an upscaler's or a
    /// ray tracing build's recording), and the time they waited for the
    /// list's earlier calls to be translated (`VICTORYX_THIN_EXTERNAL_METER`).
    /// They wait the same with the meter off.
    Externals,
    External,
}

const N: usize = Count::External as usize + 1;

/// The counts of one translating thread (the last: every other thread's), on
/// cache lines of their own.
#[repr(align(128))]
struct Lane([AtomicU64; N]);
static TOTAL: [Lane; super::SHARDS] = [const { Lane([const { AtomicU64::new(0) }; N]) }; super::SHARDS];
/// The longest wait of one call since the last line, in nanoseconds.
static LONGEST: AtomicU64 = AtomicU64::new(0);
/// The longest wait of one call outside the stream since the last line
/// ([`external`]), in nanoseconds.
static LONGEST_EXTERNAL: AtomicU64 = AtomicU64::new(0);

/// A chunk of fewer words is not asked about the cycles it ran: the asking
/// takes longer than such a chunk may.
const SHORT: usize = 64;

pub(super) fn add(what: Count, n: u64) {
    TOTAL[super::SHARD.get().min(super::SHARDS - 1)].0[what as usize].fetch_add(n, Relaxed);
}

pub(super) fn add_time(what: Count, time: Duration) {
    add(what, time.as_nanos() as u64);
}

/// Nanoseconds since the first reading, never 0.
pub(super) fn now() -> u64 {
    static FIRST: OnceLock<Instant> = OnceLock::new();
    FIRST.get_or_init(Instant::now).elapsed().as_nanos() as u64 + 1
}

/// A call's whole wait.
pub(super) fn waited(time: Duration) {
    add_time(Count::Wait, time);
    LONGEST.fetch_max(time.as_nanos() as u64, Relaxed);
}

/// Whether calls made outside the stream time their wait for the list's
/// earlier calls ([`external`]; `VICTORYX_THIN_EXTERNAL_METER`, on unless `0`).
/// Only the reading of the clock: the wait itself is the same either way.
pub(super) fn external_metered() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| super::default_on_flag(std::env::var("VICTORYX_THIN_EXTERNAL_METER").ok().as_deref()))
}

/// One call outside the stream waited `time` for its list's earlier calls.
pub(super) fn external(time: Duration) {
    add(Count::Externals, 1);
    add_time(Count::External, time);
    LONGEST_EXTERNAL.fetch_max(time.as_nanos() as u64, Relaxed);
}

/// The submitting thread slept from `from` to `to`; `ends` are when the lists
/// it waits for were done (`u64::MAX`: not yet).
pub(super) fn asleep(from: u64, to: u64, ends: impl Iterator<Item = u64>) {
    let (several, one) = split(from, to, ends);
    add(Count::ManyLeft, several);
    add(Count::OneLeft, one);
}

/// A sleep's time with several lists left, and with one. The sleeper waits for
/// one list and is not told of the others' ends.
fn split(from: u64, to: u64, ends: impl Iterator<Item = u64>) -> (u64, u64) {
    let (mut last, mut before) = (0, 0);
    for end in ends {
        if end > last {
            (last, before) = (end, last);
        } else if end > before {
            before = end;
        }
    }
    let to = to.max(from);
    let several = before.clamp(from, to) - from;
    (several, to - from - several)
}

/// One chunk of words being translated on this thread.
pub(super) struct Chunk {
    words: usize,
    began: u64,
    /// The thread's cycles and the clock's.
    ran: Option<(u64, u64)>,
}

impl Chunk {
    pub(super) fn begin(words: usize) -> Self {
        let ran = (words >= SHORT).then(|| (cycles(), clock()));
        Chunk { words, ran, began: now() }
    }

    /// `asked`: since when a submission waits for its list (0: none does).
    pub(super) fn end(self, asked: u64, title: bool) {
        let end = now();
        let ran = self.ran.map(|(ran, at)| (cycles().saturating_sub(ran), clock().saturating_sub(at)));
        let time = end.saturating_sub(self.began);
        add(Count::Chunks, 1);
        add(Count::Translated, self.words as u64);
        add(Count::Translate, time);
        if title {
            add(Count::TranslateTitle, time);
        }
        if asked != 0 {
            add(Count::TranslateAsked, end.saturating_sub(self.began.max(asked)));
        }
        if let Some((ran, passed)) = ran {
            add(Count::Ran, ran);
            add(Count::Passed, passed);
            if asked != 0 {
                add(Count::RanAsked, ran);
                add(Count::PassedAsked, passed);
            }
        }
    }
}

/// Cycles this thread has been on a core.
fn cycles() -> u64 {
    use windows_sys::Win32::System::Threading::GetCurrentThread;
    use windows_sys::Win32::System::WindowsProgramming::QueryThreadCycleTime;
    let mut n = 0;
    // SAFETY: the calling thread's own pseudo handle, and a local to write to.
    if unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut n) } == 0 {
        return 0;
    }
    n
}

/// The processor's clock those cycles are counted in.
fn clock() -> u64 {
    // SAFETY: every x86-64 processor has it.
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// The last five seconds' line, when due; called at each submission.
pub(super) fn line_due() {
    static LAST: Mutex<Option<(Instant, [u64; N], u64)>> = Mutex::new(None);
    let Ok(mut last) = LAST.try_lock() else {
        return;
    };
    let now = Instant::now();
    let due = last.as_ref().is_none_or(|l| now.duration_since(l.0) >= Duration::from_secs(5));
    if !due {
        return;
    }
    let total: [u64; N] = std::array::from_fn(|i| TOTAL.iter().map(|l| l.0[i].load(Relaxed)).sum());
    let frame = crate::frame::current();
    let before = last.replace((now, total, frame));
    drop(last);
    let longest = LONGEST.swap(0, Relaxed);
    let longest_external = LONGEST_EXTERNAL.swap(0, Relaxed);
    if let Some((_, counts, first)) = before {
        let d = window(&total, &counts);
        let mut line = say(&d, frame.saturating_sub(first), longest);
        if external_metered() {
            line.push_str(&say_external(&d, frame.saturating_sub(first), longest_external));
        }
        tracing::info!("{line}");
    }
}

/// What was counted since the last line: the running totals less those at it.
fn window(total: &[u64; N], at_last: &[u64; N]) -> [u64; N] {
    std::array::from_fn(|i| total[i].saturating_sub(at_last[i]))
}

/// The line's part on calls made outside the stream ([`external`]).
fn say_external(d: &[u64; N], frames: u64, longest: u64) -> String {
    let f = frames.max(1) as f64;
    format!(
        "; outside the stream {:.1} calls waiting {:.2} ms for their lists (the longest {:.2})",
        d[Count::Externals as usize] as f64 / f,
        d[Count::External as usize] as f64 / 1e6 / f,
        longest as f64 / 1e6,
    )
}

fn say(d: &[u64; N], frames: u64, longest: u64) -> String {
    use Count::*;
    let f = frames.max(1) as f64;
    let per = |c: Count| d[c as usize] as f64 / f;
    let ms = |c: Count| d[c as usize] as f64 / 1e6 / f;
    let share = |ran: Count, passed: Count| 100.0 * d[ran as usize] as f64 / d[passed as usize].max(1) as f64;
    let other = d[Wait as usize].saturating_sub(d[Own as usize] + d[OneLeft as usize] + d[ManyLeft as usize]);
    format!(
        "deferred lists, a frame over {frames} frames: {:.1} submissions, {:.1} of them behind {:.1} lists not \
         translated ({:.0} words left, {:.0} in the longest lists); waiting {:.2} ms (the longest {:.2}): \
         {:.2} translating itself, {:.2} asleep for one list, {:.2} for several, {:.2} else; {:.2} ms in the rest \
         of the calls (waits for the card included); translating {:.2} ms over all threads ({:.2} on the title's), \
         {:.0}% on a core, {:.0} words in {:.0} chunks; of it {:.2} ms of lists a submission waits for, {:.0}% on a core",
        per(Calls),
        per(Waited),
        per(Lists),
        per(Words),
        per(Largest),
        ms(Wait),
        longest as f64 / 1e6,
        ms(Own),
        ms(OneLeft),
        ms(ManyLeft),
        other as f64 / 1e6 / f,
        ms(Rest),
        ms(Translate),
        ms(TranslateTitle),
        share(Ran, Passed),
        per(Translated),
        per(Chunks),
        ms(TranslateAsked),
        share(RanAsked, PassedAsked),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_is_a_frame_s_share() {
        let mut d = [0; N];
        d[Count::Calls as usize] = 80;
        d[Count::Wait as usize] = 90_000_000;
        d[Count::OneLeft as usize] = 60_000_000;
        d[Count::Ran as usize] = 3;
        d[Count::Passed as usize] = 4;
        let line = say(&d, 10, 12_500_000);
        assert!(line.contains("8.0 submissions"), "{line}");
        assert!(line.contains("waiting 9.00 ms (the longest 12.50)"), "{line}");
        assert!(line.contains("6.00 asleep for one list, 0.00 for several, 3.00 else"), "{line}");
        assert!(line.contains("75% on a core"), "{line}");
        assert!(!say(&[0; N], 0, 0).contains("NaN"));
    }

    #[test]
    fn external_waits_add_up_and_start_again_each_line() {
        // Two calls outside the stream: counted and timed in the window.
        let mut total = [0; N];
        let at_last = total;
        for ms in [3, 5] {
            total[Count::Externals as usize] += 1;
            total[Count::External as usize] += ms * 1_000_000;
        }
        let d = window(&total, &at_last);
        assert_eq!(d[Count::Externals as usize], 2);
        assert_eq!(d[Count::External as usize], 8_000_000);
        let line = say_external(&d, 4, 5_000_000);
        assert!(line.contains("0.5 calls waiting 2.00 ms for their lists (the longest 5.00)"), "{line}");
        // The next line counts from this one: nothing since, nothing said.
        let d = window(&total, &total);
        assert!(d.iter().all(|&n| n == 0));
        assert!(say_external(&d, 0, 0).contains("0.0 calls waiting 0.00 ms"));
        // The live counters add up on this thread's lane.
        let before = TOTAL.iter().map(|l| l.0[Count::Externals as usize].load(Relaxed)).sum::<u64>();
        external(Duration::from_millis(1));
        external(Duration::from_millis(2));
        let after = TOTAL.iter().map(|l| l.0[Count::Externals as usize].load(Relaxed)).sum::<u64>();
        assert!(after >= before + 2);
    }

    #[test]
    fn a_sleep_is_split_where_the_last_but_one_ended() {
        const NOT: u64 = u64::MAX;
        // One list: all of it the tail of one.
        assert_eq!(split(100, 160, [NOT].into_iter()), (0, 60));
        assert_eq!(split(100, 160, [155].into_iter()), (0, 60));
        // Two not done: several all the time.
        assert_eq!(split(100, 160, [NOT, 120, NOT].into_iter()), (60, 0));
        // The others ended at 130 at the latest; or before the sleep.
        assert_eq!(split(100, 160, [NOT, 120, 130].into_iter()), (30, 30));
        assert_eq!(split(100, 160, [155, 130].into_iter()), (30, 30));
        assert_eq!(split(100, 160, [NOT, 90].into_iter()), (0, 60));
        // Two that ended together, and a clock that stood.
        assert_eq!(split(100, 160, [140, 140].into_iter()), (40, 20));
        assert_eq!(split(100, 100, [NOT, NOT].into_iter()), (0, 0));
    }

    #[test]
    fn cycles_go_on() {
        let (ran, at) = (cycles(), clock());
        let mut x = 1u64;
        for i in 0..2_000_000u64 {
            x = std::hint::black_box(x.wrapping_mul(i | 1));
        }
        assert!(cycles() > ran && clock() > at, "{x}");
    }
}
