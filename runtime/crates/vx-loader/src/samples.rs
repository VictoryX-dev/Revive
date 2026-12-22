//! Where the processor's time goes: `VICTORYX_CPU_SAMPLES=<file>` looks about a
//! hundred times a second which threads have run since, stops each for some
//! microseconds, notes its stack, and writes the stacks with their counts to
//! the file, in sections of ten seconds (the last one, not full when the game
//! ends, is not written). The addresses are named afterwards, from the build's
//! symbols (`module+rva`, as in a crash report).
//!
//! A stack noted says where the thread is, not that it is at work: a thread
//! that has run a little and waits again has its wait on top. The two are
//! counted apart (is it running now?); how much processor time there is to
//! share out among the first, the thread's share says. One seen waiting with no
//! system call on top was at work and had lost its processor to another.
//!
//! The file's lines, words apart by tabs:
//! - `section <from> <to> <looks>`: UTC times, in milliseconds since 1970.
//! - `thread <id> <share of one processor> <times seen running> <times seen
//!   waiting> <base priority> <name>`
//! - `frame <number> <module+rva>`: before the first stack with it, once.
//! - `stack <thread id> <running> <waiting> <frame number>...`, the innermost
//!   frame first.

use std::collections::HashMap;
use std::io::Write;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, OpenThread, SetThreadPriority, THREAD_GET_CONTEXT, THREAD_PRIORITY_HIGHEST,
    THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME,
};
use windows_sys::Win32::System::WindowsProgramming::QueryThreadCycleTime;

use crate::stacks::{frames_of, name_of, thread_ids};

/// A section of the file.
const SECTION: Duration = Duration::from_secs(10);
/// How often threads made since are looked for.
const THREADS: Duration = Duration::from_secs(5);
/// The shortest and longest time between two looks, in microseconds: uneven,
/// so that the looks do not keep step with the frames.
const LOOK_US: (u64, u64) = (6_000, 14_000);
/// Cycles since the last look from which a waiting thread is worth stopping
/// (some microseconds), and from which it is when the last look stopped it: the
/// stop itself costs the thread some tens of thousands of cycles, and without
/// the second bound each thread seen once would be stopped for ever.
const RAN: u64 = 20_000;
const RAN_AFTER_A_STOP: u64 = 200_000;
/// About what a stop costs a thread that waits, taken off its share.
const STOP_COST: u64 = 37_000;

/// Reads `VICTORYX_CPU_SAMPLES` and, if it names a file, starts the thread
/// that fills it.
pub fn sample_cpu() {
    let Some(file) = std::env::var_os("VICTORYX_CPU_SAMPLES").filter(|f| !f.is_empty()) else {
        return;
    };
    let out = match std::fs::File::create(&file) {
        Ok(f) => std::io::BufWriter::with_capacity(1 << 20, f),
        Err(error) => {
            tracing::warn!(%error, "VICTORYX_CPU_SAMPLES: the file cannot be written; no samples");
            return;
        }
    };
    let started = std::thread::Builder::new().name("vx-cpu-samples".into()).spawn(move || run(out));
    match started {
        Ok(_) => tracing::info!("VICTORYX_CPU_SAMPLES: threads' stacks are sampled; the game runs somewhat slower"),
        Err(error) => tracing::warn!(%error, "VICTORYX_CPU_SAMPLES: no thread; no samples"),
    }
}

/// A thread being watched.
struct Thread {
    handle: HANDLE,
    name: String,
    /// Its cycles at the last look, and at the section's start.
    last: u64,
    first: u64,
    running: u32,
    waiting: u32,
    /// Whether the last look stopped it.
    stopped: bool,
    /// Its base priority, as last seen (0-31).
    base: i32,
    ended: bool,
}

impl Drop for Thread {
    fn drop(&mut self) {
        // SAFETY: `open` opened it, and nothing else closes it.
        unsafe { CloseHandle(self.handle) };
    }
}

fn open(id: u32) -> Option<Thread> {
    // SAFETY: opens a thread by its id; null when it has ended.
    let handle = unsafe { OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION, 0, id) };
    if handle.is_null() {
        return None;
    }
    let now = cycles(handle).unwrap_or(0);
    Some(Thread {
        handle,
        name: name_of(handle),
        last: now,
        first: now,
        running: 0,
        waiting: 0,
        stopped: false,
        base: 0,
        ended: false,
    })
}

/// The cycles a thread has run.
fn cycles(thread: HANDLE) -> Option<u64> {
    let mut n = 0;
    // SAFETY: an open handle and a local to write to.
    (unsafe { QueryThreadCycleTime(thread, &mut n) } != 0).then_some(n)
}

/// The processor's clock those cycles are counted in.
fn clock() -> u64 {
    // SAFETY: every x86-64 processor has it.
    unsafe { core::arch::x86_64::_rdtsc() }
}

fn utc_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis())
}

/// The next time between two looks (a multiplicative generator is even enough).
fn pause(seed: &mut u64) -> Duration {
    *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
    Duration::from_micros(LOOK_US.0 + (*seed >> 33) % (LOOK_US.1 - LOOK_US.0))
}

/// The addresses written so far, with their numbers.
type Names = HashMap<u64, usize>;
/// How often a thread was seen with a stack: running, and waiting.
type Stacks = HashMap<(u32, Vec<u64>), [u32; 2]>;

/// A thread looked at: whether to note its stack, and if it runs. `ran` are its
/// cycles since the last look, `on` whether they go on right now.
fn worth(ran: u64, on: bool, stopped: bool) -> bool {
    ran >= if on || !stopped { RAN } else { RAN_AFTER_A_STOP }
}

fn run(mut out: std::io::BufWriter<std::fs::File>) {
    // SAFETY: the calling thread's own pseudo handle and id.
    let me = unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        GetCurrentThreadId()
    };
    let mut threads: HashMap<u32, Thread> = HashMap::new();
    let mut names = Names::default();
    let mut seed = clock();
    loop {
        let (began, from, at) = (Instant::now(), utc_ms(), clock());
        let mut stacks: Stacks = HashMap::new();
        let mut looked_for = None::<Instant>;
        let mut looks = 0u32;
        threads.retain(|_, t| !t.ended);
        for t in threads.values_mut() {
            t.last = cycles(t.handle).unwrap_or(t.last);
            t.first = t.last;
            (t.running, t.waiting) = (0, 0);
        }
        while began.elapsed() < SECTION {
            if looked_for.is_none_or(|t| t.elapsed() >= THREADS) {
                looked_for = Some(Instant::now());
                let ids = thread_ids(me);
                // (One that ended is kept until its section is written; its
                // open handle keeps the id from being given again.)
                for (id, t) in &mut threads {
                    t.ended = !ids.is_empty() && !ids.contains(id);
                }
                for id in ids {
                    if let std::collections::hash_map::Entry::Vacant(e) = threads.entry(id)
                        && let Some(t) = open(id)
                    {
                        e.insert(t);
                    }
                }
            }
            std::thread::sleep(pause(&mut seed));
            looks += 1;
            for (&id, t) in &mut threads {
                let Some(now) = cycles(t.handle) else { continue };
                let ran = now.saturating_sub(t.last);
                t.last = now;
                // A thread on a processor gets on between two askings.
                let on = ran >= RAN && cycles(t.handle).is_some_and(|n| n != now);
                t.stopped = worth(ran, on, t.stopped);
                if !t.stopped {
                    continue;
                }
                let (frames, (_, base)) = frames_of(t.handle);
                if !frames.is_empty() {
                    t.base = base;
                    *(if on { &mut t.running } else { &mut t.waiting }) += 1;
                    stacks.entry((id, frames)).or_default()[usize::from(!on)] += 1;
                }
            }
        }
        for t in threads.values_mut().filter(|t| !t.ended) {
            // A name is often given after the thread has begun.
            t.name = name_of(t.handle);
        }
        let passed = clock().saturating_sub(at).max(1);
        if let Err(error) = write(&mut out, (from, utc_ms(), looks), passed, &threads, &stacks, &mut names) {
            tracing::warn!(%error, "VICTORYX_CPU_SAMPLES: the file cannot be written further");
            return;
        }
    }
}

fn write(
    out: &mut impl Write,
    (from, to, looks): (u128, u128, u32),
    passed: u64,
    threads: &HashMap<u32, Thread>,
    stacks: &Stacks,
    names: &mut Names,
) -> std::io::Result<()> {
    writeln!(out, "section\t{from}\t{to}\t{looks}")?;
    for (id, t) in threads {
        let ran = t.last.saturating_sub(t.first).saturating_sub(STOP_COST * u64::from(t.waiting));
        let share = ran as f64 / passed as f64;
        if t.running + t.waiting != 0 || share >= 0.0005 {
            writeln!(out, "thread\t{id}\t{share:.4}\t{}\t{}\t{}\t{}", t.running, t.waiting, t.base, t.name)?;
        }
    }
    for ((id, frames), [running, waiting]) in stacks {
        for &pc in frames {
            let next = names.len();
            if let std::collections::hash_map::Entry::Vacant(e) = names.entry(pc) {
                e.insert(next);
                writeln!(out, "frame\t{next}\t{}", crate::crash::locate(pc as usize))?;
            }
        }
        write!(out, "stack\t{id}\t{running}\t{waiting}")?;
        for pc in frames {
            write!(out, "\t{}", names[pc])?;
        }
        writeln!(out)?;
    }
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pauses_are_uneven_and_bounded() {
        let mut seed = 7;
        let all: Vec<_> = (0..200).map(|_| pause(&mut seed).as_micros() as u64).collect();
        assert!(all.iter().all(|&t| (LOOK_US.0..LOOK_US.1).contains(&t)), "{all:?}");
        assert!(all.iter().min() < Some(&8_000) && all.iter().max() > Some(&12_000), "{all:?}");
    }

    #[test]
    fn a_waiting_thread_is_not_stopped_for_its_last_stop() {
        assert!(!worth(RAN - 1, false, false));
        assert!(worth(RAN, false, false));
        assert!(!worth(49_000, false, true), "a stop's own cost");
        assert!(worth(RAN_AFTER_A_STOP, false, true));
        assert!(worth(RAN, true, true), "a running thread at every look");
    }

    /// A busy thread is found, named, stopped and goes on.
    #[test]
    fn a_busy_thread_is_seen() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
        let stop = Arc::new(AtomicBool::new(false));
        let turns = Arc::new(AtomicU64::new(0));
        let worker = std::thread::Builder::new()
            .name("sampled".into())
            .spawn({
                let (stop, turns) = (stop.clone(), turns.clone());
                move || {
                    while !stop.load(Relaxed) {
                        turns.fetch_add(1, Relaxed);
                    }
                }
            })
            .unwrap();
        while turns.load(Relaxed) == 0 {
            std::thread::yield_now();
        }
        // SAFETY: the calling thread's id.
        let ids = thread_ids(unsafe { GetCurrentThreadId() });
        let mut found: Vec<_> = ids.into_iter().filter_map(|id| Some((id, open(id)?))).collect();
        found.retain(|(_, t)| t.name == "sampled");
        assert_eq!(found.len(), 1);
        let (id, mut t) = found.pop().unwrap();
        let mut stacks: Stacks = HashMap::new();
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(2));
            t.last = cycles(t.handle).unwrap();
            let (frames, _) = frames_of(t.handle);
            assert!(frames.len() > 1, "{frames:?}");
            t.running += 1;
            stacks.entry((id, frames)).or_default()[0] += 1;
        }
        assert!(t.last > t.first);
        let before = turns.load(Relaxed);
        std::thread::sleep(Duration::from_millis(5));
        assert!(turns.load(Relaxed) > before, "the thread did not go on");
        stop.store(true, Relaxed);
        worker.join().unwrap();

        let mut text = Vec::new();
        let threads = HashMap::from([(id, t)]);
        write(&mut text, (1, 2, 20), 1_000_000, &threads, &stacks, &mut Names::new()).unwrap();
        let text = String::from_utf8(text).unwrap();
        assert!(text.starts_with("section\t1\t2\t20\n"), "{text}");
        assert!(text.contains("\t20\t0\t0\tsampled\n"), "{text}");
        let counted: u32 = text
            .lines()
            .filter_map(|l| l.strip_prefix(&format!("stack\t{id}\t")))
            .map(|l| l.split('\t').next().unwrap().parse::<u32>().unwrap())
            .sum();
        assert_eq!(counted, 20, "{text}");
        assert!(text.contains(".exe+0x"), "{text}");
    }
}

#[cfg(test)]
mod samples_more_tests {
    use super::*;
    use std::collections::HashSet;

    fn current() -> Thread {
        // SAFETY: the calling thread's id.
        open(unsafe { GetCurrentThreadId() }).expect("open current thread")
    }

    #[test]
    fn worth_only_bypasses_the_stop_threshold_while_running() {
        assert!(!worth(RAN - 1, true, true));
        assert!(worth(RAN, true, true));
        assert!(!worth(RAN - 1, true, false));
        assert!(!worth(RAN_AFTER_A_STOP - 1, false, true));
        assert!(worth(RAN_AFTER_A_STOP, false, true));
        assert!(worth(RAN_AFTER_A_STOP, false, false));
    }

    #[test]
    fn pause_is_a_repeatable_generator_of_the_same_seed() {
        let (mut a, mut b) = (7u64, 7u64);
        let first: Vec<_> = (0..20).map(|_| pause(&mut a)).collect();
        let second: Vec<_> = (0..20).map(|_| pause(&mut b)).collect();
        assert_eq!(first, second);
        assert_ne!(a, 7);
        assert!(first.iter().all(
            |d| d.as_micros() >= u128::from(LOOK_US.0) && d.as_micros() < u128::from(LOOK_US.1)
        ));
        assert_ne!(first[0], first[1]);
    }

    #[test]
    fn write_prints_working_threads_with_share_and_waiting_stops_taken_off() {
        let make = |name: &str, first, last, running, waiting, base| {
            let mut t = current();
            t.name = name.into();
            t.first = first;
            t.last = last;
            t.running = running;
            t.waiting = waiting;
            t.base = base;
            t
        };
        let threads = HashMap::from([
            (42, make("busy", 1_000, 6_000, 2, 0, 8)),
            (43, make("tiny", 0, 499, 0, 0, 8)),
            (44, make("held", 0, 74_000 + 600, 0, 2, 0)),
            (45, make("saturating", 100, 200, 0, 1, 15)),
        ]);
        let stacks: Stacks = HashMap::new();
        let mut out = Vec::new();
        write(
            &mut out,
            (10, 20, 40),
            1_000_000,
            &threads,
            &stacks,
            &mut Names::new(),
        )
        .unwrap();
        let text = String::from_utf8(out).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines[0], "section\t10\t20\t40");
        assert!(!text.contains("tiny"), "{text}");
        assert!(
            lines.contains(&"thread\t42\t0.0050\t2\t0\t8\tbusy"),
            "{text}"
        );
        assert!(
            lines.contains(&"thread\t44\t0.0006\t0\t2\t0\theld"),
            "{text}"
        );
        assert!(
            lines.contains(&"thread\t45\t0.0000\t0\t1\t15\tsaturating"),
            "{text}"
        );
        assert_eq!(
            lines.iter().filter(|l| l.starts_with("thread\t")).count(),
            3
        );
        assert_eq!(lines.len(), 4);
    }

    #[test]
    fn write_numbers_each_frame_once_across_stacks() {
        let (a, b, c) = (0x1111usize, 0x2222usize, 0x3333usize);
        let stacks: Stacks = HashMap::from([
            ((7, vec![a as u64, b as u64]), [3, 0]),
            ((8, vec![b as u64, c as u64]), [1, 2]),
        ]);
        let threads = HashMap::new();
        let mut out = Vec::new();
        write(
            &mut out,
            (100, 200, 5),
            500,
            &threads,
            &stacks,
            &mut Names::new(),
        )
        .unwrap();
        let text = String::from_utf8(out).unwrap();
        let mut lines = text.lines();
        assert_eq!(lines.next(), Some("section\t100\t200\t5"));
        let mut frames = Vec::new();
        let mut found_stacks = Vec::new();
        for line in lines {
            let parts: Vec<_> = line.split('\t').collect();
            if parts[0] == "frame" {
                let id: usize = parts[1].parse().unwrap();
                let at: usize = match parts[2].strip_prefix("0x") {
                    Some(hex) => usize::from_str_radix(hex, 16).unwrap(),
                    None => {
                        usize::from_str_radix(parts[2].rsplit_once("+0x").unwrap().1, 16).unwrap()
                    }
                };
                frames.push((id, at));
            } else if parts[0] == "stack" {
                let id: u32 = parts[1].parse().unwrap();
                let counts = (
                    parts[2].parse::<u32>().unwrap(),
                    parts[3].parse::<u32>().unwrap(),
                );
                found_stacks.push((id, counts, line.to_string()));
            } else {
                panic!("unexpected line {line}");
            }
        }
        assert_eq!(frames.len(), 3);
        let by_id: HashMap<usize, usize> = frames.iter().map(|&(id, at)| (id, at)).collect();
        assert_eq!(by_id.len(), frames.len());
        assert_eq!(
            by_id.values().copied().collect::<HashSet<_>>(),
            HashSet::from([a, b, c])
        );
        assert_eq!(found_stacks.len(), 2);
        assert!(found_stacks.iter().all(|(_, _, l)| l.starts_with("stack\t7\t3\t0") || l.starts_with("stack\t8\t1\t2")));
        let line7 = &found_stacks.iter().find(|(id, _, _)| *id == 7).unwrap().2;
        let line8 = &found_stacks.iter().find(|(id, _, _)| *id == 8).unwrap().2;
        let ids = |line: &str| -> Vec<usize> {
            line.split('\t')
                .skip(4)
                .map(|s| s.parse().unwrap())
                .collect()
        };
        let id_of = |at: usize| frames.iter().find(|(_, v)| *v == at).unwrap().0;
        assert_eq!(ids(line7), [id_of(a), id_of(b)]);
        assert_eq!(ids(line8), [id_of(b), id_of(c)]);
    }
}
