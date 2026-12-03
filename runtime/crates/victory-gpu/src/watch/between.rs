//! Askings between submissions (`VICTORY_ASK_BETWEEN=1`; off by default).
//!
//! A submission's one asking ([`super::ask_once`]) is the lane's "write
//! watch" stage, 3.5-3.7 ms a frame at the heavy stand (gameplay sessions of 2026-12-02). Of
//! that the kernel is some 2.8 ms: 276 askings over 1.75 GB that find 3,100
//! pages of 4 KiB written. Measured apart (`ask_costs`), the walk over the
//! ranges is 0.45 us a MB (0.8 ms for the frame's), and the rest is the
//! reset of what is found: a flush of the page's translation on every
//! processor the process runs on, some 3 us for each 2 MiB with written
//! pages, three times what it is with no other thread running. Neither
//! fewer, larger askings (4.1 against 3.4 ms a frame) nor askings on several
//! threads (5.1-6.3 ms: the kernel resets one at a time) take it away.
//!
//! What moves it off the lane: between one submission's refreshes and the
//! next one's asking (card copies, the heaps, sending, presenting: some 6 ms
//! a frame) a thread of ours asks, with the reset, about the ranges
//! submissions asked about lately. The next submission's own asking is the
//! same as before, and finds (and resets) only what was written since.
//!
//! Nothing is seen later than before. These are askings as any thread's
//! ([`super::writes`]' kernel branch): the range held while it is asked and
//! noted, the pages noted under a number taken after the kernel's reset, so
//! a copy numbered at or above it read the memory after the write. They are
//! made only between submissions (from the end of one's `Host::submit` to
//! the beginning of the next one's, [`Submission`]: no asking of the
//! submission's stands, and none of its flushes holds everything), and one
//! about to begin waits only for the piece being asked ([`PIECE`], 16 MiB at
//! most): the
//! notes are older than the next submission's asking, which the journal
//! answers from as before. The pages are copied by that submission's
//! refreshes, once, as they would have been.

use super::{Asking, PAGE, journal_mut, kernel_written, next_asking, note_shared, port_journal, published, refused_as_view};
use std::sync::atomic::Ordering::{Relaxed, SeqCst};
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Condvar, Mutex};

/// Whether submissions' ranges are asked about between submissions.
pub(super) fn on() -> bool {
    #[cfg(test)]
    if ON_IN_TEST.get() {
        return true;
    }
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_ASK_BETWEEN") {
        return on;
    }
    // Read here: askings between submissions.
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_ASK_BETWEEN").is_some_and(|v| v == "1"))
}

#[cfg(test)]
thread_local! {
    /// Tests: on for this thread's submissions.
    pub(super) static ON_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The most pages one asking here covers: a submission's asking about to
/// begin waits for one at most.
pub(super) const PIECE: usize = (16 << 20) / PAGE;
/// Ranges no submission asked about in so many submissions are let go.
const KEEP: u64 = 36;

/// A submission is being prepared (its asking stands, or is about to):
/// nothing is asked here. Changed under [`RECENT`]'s lock, so that the
/// thread here, which looks at it under that lock, misses no change.
static STANDING: AtomicBool = AtomicBool::new(false);

struct Recent {
    /// Page ranges `[first, last)` submissions asked about, in order, apart,
    /// with the submission that last did.
    ranges: Vec<(usize, usize, u64)>,
    /// Submissions' askings so far.
    round: u64,
    /// The round asked about here last.
    served: u64,
}

static RECENT: (Mutex<Recent>, Condvar) = (Mutex::new(Recent { ranges: Vec::new(), round: 0, served: 0 }), Condvar::new());

/// Since the last frame line: pieces asked, pages of 4 KiB found written,
/// microseconds, passes cut short by a submission's asking, pieces refused.
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// A submission is being prepared, or its asking begins: none here from now
/// on (one under way ends first, holding its piece).
pub(super) fn standing() {
    // (Off, nothing is asked here: the flag is left to the switch's users.)
    if on() {
        STANDING.store(true, SeqCst);
    }
}

/// From its beginning to its end in `Host::submit`, the preparing of a
/// submission: nothing is asked here meanwhile, not even between a flush
/// that ends the submission's asking (`ask_once_end`, a step that runs
/// title code) and the askings ahead that follow it.
pub(crate) struct Submission(());

impl Submission {
    pub(crate) fn begins() -> Submission {
        standing();
        Submission(())
    }
}

impl Drop for Submission {
    fn drop(&mut self) {
        ended();
    }
}

/// The submission is prepared and sent: askings here may begin.
fn ended() {
    if !on() {
        return;
    }
    {
        // Under the lock the thread here waits with: it cannot have looked at
        // the flag and not yet be waiting.
        let _recent = RECENT.0.lock().unwrap_or_else(|e| e.into_inner());
        STANDING.store(false, SeqCst);
    }
    RECENT.1.notify_one();
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("victory-ask-between".into()).spawn(serve);
    });
}

/// A submission asked about the page ranges `asked` (the ranges its asking
/// holds).
pub(super) fn asked(asked: &[(usize, usize)]) {
    if !on() || asked.is_empty() {
        return;
    }
    let mut recent = RECENT.0.lock().unwrap_or_else(|e| e.into_inner());
    recent.round += 1;
    let round = recent.round;
    let mut all: Vec<(usize, usize, u64)> = std::mem::take(&mut recent.ranges);
    all.retain(|r| r.2 + KEEP > round);
    all.extend(asked.iter().filter(|r| r.0 < r.1).map(|&(a, b)| (a, b, round)));
    all.sort_unstable();
    // Joined where they overlap, the later round kept: pages asked about
    // both times lie in one reservation, so the whole does. (Not where they
    // only touch: two reservations may meet there, and an asking across both
    // is refused.)
    let mut joined: Vec<(usize, usize, u64)> = Vec::with_capacity(all.len());
    for (a, b, r) in all {
        match joined.last_mut() {
            Some(last) if a < last.1 => {
                last.1 = last.1.max(b);
                last.2 = last.2.max(r);
            }
            _ => joined.push((a, b, r)),
        }
    }
    recent.ranges = joined;
}

/// The pieces of a pass: the ranges asked about latest first, each cut in
/// pieces of [`PIECE`] pages at most.
fn pieces(ranges: &[(usize, usize, u64)]) -> Vec<(usize, usize)> {
    let mut by_round: Vec<&(usize, usize, u64)> = ranges.iter().collect();
    by_round.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(&b.0)));
    let mut out = Vec::new();
    for &&(a, b, _) in &by_round {
        let mut at = a;
        while at < b {
            let to = b.min(at + PIECE);
            out.push((at, to));
            at = to;
        }
    }
    out
}

fn serve() -> ! {
    loop {
        let pass = {
            let mut recent = RECENT.0.lock().unwrap_or_else(|e| e.into_inner());
            // Once for each submission's asking, while none stands.
            while recent.served == recent.round || recent.ranges.is_empty() || STANDING.load(SeqCst) {
                recent = RECENT.1.wait(recent).unwrap_or_else(|e| e.into_inner());
            }
            recent.served = recent.round;
            pieces(&recent.ranges)
        };
        let began = std::time::Instant::now();
        for (first, last) in pass {
            if ask(first, last) == Asked::Cut {
                COUNTS[3].fetch_add(1, Relaxed);
                break;
            }
        }
        COUNTS[2].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
    }
}

#[derive(PartialEq, Debug)]
pub(super) enum Asked {
    /// Asked and noted (nothing found, or refused, included).
    Done,
    /// Left: a submission's asking stands, or is about to.
    Cut,
}

/// Asks about pages `[first, last)` with the reset and notes what is
/// found, as `writes` does in its kernel branch; unless a submission's
/// asking stands.
pub(super) fn ask(first: usize, last: usize) -> Asked {
    if STANDING.load(SeqCst) {
        return Asked::Cut;
    }
    // Memory the kernel would refuse, or known by its bits: not asked
    // about, as `ask_ahead` leaves it.
    if published(first * PAGE, last * PAGE) || refused_as_view(first * PAGE, last * PAGE) {
        return Asked::Done;
    }
    let _range = Asking::hold(first, last);
    // (Looked at again holding it: a submission's asking that began meanwhile
    // waits for the hold of everything, which this piece delays.)
    if STANDING.load(SeqCst) {
        return Asked::Cut;
    }
    COUNTS[0].fetch_add(1, Relaxed);
    let Some(pages) = kernel_written(first, last) else {
        COUNTS[4].fetch_add(1, Relaxed);
        return Asked::Done;
    };
    if pages.is_empty() {
        return Asked::Done;
    }
    COUNTS[1].fetch_add(pages.iter().map(|p| u64::from(p.1.count_ones())).sum(), Relaxed);
    // The number after the kernel's reset, the range still held.
    if port_journal() {
        note_shared(&pages);
    } else {
        let mut j = journal_mut();
        let now = next_asking();
        for &(page, parts) in &pages {
            j.notes.note(page, parts, now);
        }
    }
    Asked::Done
}

/// Diagnostics, for the frame lines: what was asked here, per frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    let [pieces, pages, us, cut, refused] = COUNTS.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames);
    if !on() && pieces == 0.0 {
        return;
    }
    let ranges = RECENT.0.lock().unwrap_or_else(|e| e.into_inner()).ranges.iter().map(|r| (r.1 - r.0) * PAGE).sum::<usize>();
    tracing::info!(
        "asked between submissions per frame (VICTORY_ASK_BETWEEN): {pieces:.1} askings, {pages:.0} pages of 4 KiB found written, \
         {:.2} ms, {cut:.1} passes cut short by a submission's asking, {refused:.1} refused; {:.0} MB asked about lately",
        us / 1e3,
        ranges as f64 / f64::from(1 << 20)
    );
}

#[cfg(test)]
mod tests {
    use super::super::{ask_ahead_done, ask_once, ask_once_end, writes};
    use super::*;
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};

    const MEM_WRITE_WATCH: u32 = 0x20_0000;

    fn reserve(bytes: usize) -> usize {
        // SAFETY: a fresh write-watched reservation of ours.
        let at = unsafe { VirtualAlloc(std::ptr::null(), bytes, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) } as usize;
        assert_ne!(at, 0);
        at
    }

    /// One test of these at a time: the flag and the ranges are the
    /// process's.
    fn turn() -> std::sync::MutexGuard<'static, ()> {
        static TURN: Mutex<()> = Mutex::new(());
        TURN.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn free(at: usize) {
        // SAFETY: a reservation made by `reserve`.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn pieces_latest_first_and_cut() {
        let ranges = [(0, 3 * PIECE + 1, 1), (10 * PIECE, 10 * PIECE + 5, 7), (20 * PIECE, 21 * PIECE, 3)];
        assert_eq!(
            pieces(&ranges),
            [
                (10 * PIECE, 10 * PIECE + 5),
                (20 * PIECE, 21 * PIECE),
                (0, PIECE),
                (PIECE, 2 * PIECE),
                (2 * PIECE, 3 * PIECE),
                (3 * PIECE, 3 * PIECE + 1)
            ]
        );
    }

    /// Nothing asked while a submission's asking stands.
    #[test]
    fn nothing_asked_while_an_asking_stands() {
        let _turn = turn();
        ON_IN_TEST.set(true);
        let at = reserve(4 * PAGE);
        standing();
        assert_eq!(ask(at / PAGE, at / PAGE + 4), Asked::Cut);
        ended();
        assert_eq!(ask(at / PAGE, at / PAGE + 4), Asked::Done);
        ON_IN_TEST.set(false);
        free(at);
    }

    /// A submission's asking ended in the middle of its preparing (a step
    /// that runs title code) opens no window: only the submission's end does.
    #[test]
    fn only_a_submissions_end_opens_the_window() {
        let _turn = turn();
        ON_IN_TEST.set(true);
        let at = reserve(4 * PAGE);
        let preparing = Submission::begins();
        ask_once(&[(at, at + 4 * PAGE)]);
        ask_once_end();
        assert_eq!(ask(at / PAGE, at / PAGE + 4), Asked::Cut, "an asking between steps of one submission");
        drop(preparing);
        assert_eq!(ask(at / PAGE, at / PAGE + 4), Asked::Done);
        ON_IN_TEST.set(false);
        free(at);
    }

    /// Ranges are joined where they overlap, not where they only touch (two
    /// reservations may meet there).
    #[test]
    fn touching_ranges_are_kept_apart() {
        let _turn = turn();
        ON_IN_TEST.set(true);
        let base = 1usize << 40;
        asked(&[(base, base + 4), (base + 4, base + 8), (base + 6, base + 10)]);
        let recent: Vec<(usize, usize)> =
            RECENT.0.lock().unwrap().ranges.iter().filter(|r| r.0 >= base && r.0 < base + 16).map(|r| (r.0, r.1)).collect();
        ON_IN_TEST.set(false);
        assert_eq!(recent, [(base, base + 4), (base + 4, base + 10)]);
    }

    /// Pages the title writes between submissions, found and reset by an
    /// asking here, are still told to the next submission's asking: each
    /// read of a written page from the standing asking gives a number above
    /// the one its last copy was taken at.
    #[test]
    fn pages_found_between_reach_the_next_submission() {
        rounds(true);
    }

    /// [`pages_found_between_reach_the_next_submission`] with nothing asked
    /// between submissions: the same rounds as before the switch.
    #[test]
    fn pages_written_between_reach_the_next_submission_without() {
        rounds(false);
    }

    fn rounds(between: bool) {
        let _turn = turn();
        const PAGES: usize = 24;
        ON_IN_TEST.set(between);
        let at = reserve(PAGES * PAGE);
        let ranges: Vec<(usize, usize)> = (0..4).map(|k| (at + k * 6 * PAGE, at + (k * 6 + 5) * PAGE)).collect();
        let mut last = [0u64; PAGES];
        let mut seed = 7u64;
        let mut rng = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        let asked_before = COUNTS[0].load(Relaxed);
        let mut found_between = 0;
        for round in 1..=300u64 {
            // The title writes between submissions (pages the ranges hold).
            let mut written: Vec<usize> = (0..3).map(|_| rng(4) * 6 + rng(5)).collect();
            written.sort_unstable();
            written.dedup();
            for &p in &written {
                // SAFETY: committed memory of ours.
                unsafe { ((at + p * PAGE + 8 * (round as usize % 64)) as *mut u64).write_volatile(round) };
            }
            // Room for an asking here (it may or may not come first).
            let found = COUNTS[1].load(Relaxed);
            let until = std::time::Instant::now() + std::time::Duration::from_millis(2);
            while COUNTS[1].load(Relaxed) == found && std::time::Instant::now() < until {
                std::thread::yield_now();
            }
            found_between += usize::from(COUNTS[1].load(Relaxed) != found);
            let preparing = Submission::begins();
            ask_once(&ranges);
            for &p in &written {
                let (now, notes) = writes(at + p * PAGE, at + (p + 1) * PAGE, false).expect("write-watched");
                let number = notes.iter().find(|w| w.0 == at / PAGE + p).map_or(0, |w| w.1);
                assert!(number > last[p], "round {round}, page {p}: written at {number}, its copy taken at {}", last[p]);
                last[p] = now;
            }
            ask_ahead_done();
            ask_once_end();
            drop(preparing);
        }
        ON_IN_TEST.set(false);
        free(at);
        if between {
            assert!(COUNTS[0].load(Relaxed) > asked_before, "askings between submissions were made");
            assert!(found_between > 0, "some written pages were found between submissions");
        }
    }

    /// The lane's write-watch stage at the heavy stand's mix (ignored: a
    /// measurement), through `ask_once` itself: a frame of 18 submissions
    /// asking about the same 15 ranges (97 MB) in one reservation, the
    /// title writing 3,100 pages of 4 KiB a frame of 25 ms into them on a
    /// thread of its own, 8 more threads busy; each submission's asking is
    /// followed by 1.1 ms of preparing (its asking standing) and 0.3 ms
    /// between submissions (c3A: 18 preparings in 25.7 ms, 19.9 of them
    /// preparing). Prints the lane's milliseconds in `ask_once` a frame,
    /// without and with askings between submissions.
    #[test]
    #[ignore]
    fn ask_between_heavy_mix() {
        let _turn = turn();
        const RANGES: usize = 15;
        const RANGE: usize = (97 << 20) / RANGES / PAGE * PAGE;
        const SPAN: usize = 2 * RANGE;
        const FRAMES: usize = 40;
        let at = reserve(RANGES * SPAN);
        // Every page touched once: its page tables are there.
        for p in (0..RANGES * SPAN).step_by(4096) {
            // SAFETY: committed memory of ours.
            unsafe { ((at + p) as *mut u8).write_volatile(1) };
        }
        let ranges: Vec<(usize, usize)> = (0..RANGES).map(|k| (at + k * SPAN, at + k * SPAN + RANGE)).collect();
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();
        for _ in 0..8 {
            let stop = stop.clone();
            threads.push(std::thread::spawn(move || {
                let mut v = vec![0u8; 1 << 20];
                let mut i = 0usize;
                while !stop.load(Relaxed) {
                    let k = i % v.len();
                    v[k] = v[k].wrapping_add(1);
                    i = i.wrapping_add(4097);
                }
            }));
        }
        {
            let (stop, ranges) = (stop.clone(), ranges.clone());
            // The title: 3,100 pages of 4 KiB a 25 ms, spread over the ranges.
            threads.push(std::thread::spawn(move || {
                let mut seed = 1u64;
                let every = std::time::Duration::from_micros(25_000 / 3100);
                let mut next = std::time::Instant::now();
                while !stop.load(Relaxed) {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    let (a, _) = ranges[(seed >> 40) as usize % RANGES];
                    let page = (seed >> 13) as usize % (RANGE / 4096);
                    // SAFETY: committed memory of ours.
                    unsafe { ((a + page * 4096) as *mut u8).write_volatile(seed as u8) };
                    next += every;
                    while std::time::Instant::now() < next {
                        std::hint::spin_loop();
                    }
                }
            }));
        }
        let spin = |us: u64| {
            let until = std::time::Instant::now() + std::time::Duration::from_micros(us);
            while std::time::Instant::now() < until {
                std::hint::spin_loop();
            }
        };
        for between in [false, true, false, true] {
            ON_IN_TEST.set(between);
            let asked_before = COUNTS[0].load(Relaxed);
            let mut ms = Vec::new();
            for _ in 0..FRAMES {
                let mut frame = 0.0;
                for _ in 0..18 {
                    let preparing = Submission::begins();
                    let t = std::time::Instant::now();
                    ask_once(&ranges);
                    frame += t.elapsed().as_secs_f64() * 1e3;
                    spin(1100);
                    ask_ahead_done();
                    ask_once_end();
                    drop(preparing);
                    spin(300);
                }
                ms.push(frame);
            }
            ms.sort_by(f64::total_cmp);
            println!(
                "asking between submissions {}: the lane's ask_once {:.2} ms a frame (median of {FRAMES}; p90 {:.2}); {} askings between",
                if between { "on " } else { "off" },
                ms[FRAMES / 2],
                ms[FRAMES * 9 / 10],
                COUNTS[0].load(Relaxed) - asked_before
            );
        }
        ON_IN_TEST.set(false);
        stop.store(true, Relaxed);
        for t in threads {
            t.join().unwrap();
        }
        free(at);
    }
}
