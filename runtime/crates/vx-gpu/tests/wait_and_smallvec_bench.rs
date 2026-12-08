//! Release microbenchmarks for Item 2 (`WaitOnAddress`) and Item 3 (`SmallVec`):
//! 1. `shadow::wide()` batch dispatch + completion barrier:
//!    `Arc<(Mutex, Condvar)>` + per-job `Box` wrapper vs `Arc<AtomicU32>` + `WaitOnAddress`
//! 2. `fence::set()` notify path (0 waiters common case) & null-event wait:
//!    `Condvar::notify_all()` vs `AtomicU32` guard + `WakeByAddressAll`
//! 3. `queue::stands_at_value()` toggle check:
//!    `Mutex<bool>` + `Condvar` vs `AtomicU8` + `WakeByAddressSingle`
//! 4. `shadow::take_exact()` range cut/busy/outside pipeline:
//!    5x `Vec` allocs + `busy.clone()` vs `SmallVec<[(usize, usize); 8]>`
//! 5. `list::barrier()` / `barriers::bracket()` small barrier list:
//!    `Vec` vs `SmallVec`
//!
//! Run with:
//! `cargo test -p vx-gpu --test wait_and_smallvec_bench --release --locked -- --ignored --nocapture`

use std::ffi::c_void;
use std::hint::black_box;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use smallvec::SmallVec;
use windows_sys::Win32::System::Threading::{
    INFINITE, WaitOnAddress, WakeByAddressAll, WakeByAddressSingle,
};

fn wait_u32(atom: &AtomicU32, undesired: u32) {
    let mut cmp = undesired;
    unsafe {
        WaitOnAddress(
            (atom as *const AtomicU32).cast::<c_void>(),
            (&raw mut cmp).cast::<c_void>(),
            size_of::<u32>(),
            INFINITE,
        );
    }
}

fn wake_one_u32(atom: &AtomicU32) {
    unsafe { WakeByAddressSingle((atom as *const AtomicU32).cast::<c_void>()) };
}

fn wake_all_u64(atom: &AtomicU64) {
    unsafe { WakeByAddressAll((atom as *const AtomicU64).cast::<c_void>()) };
}

fn wake_one_u8(atom: &AtomicU8) {
    unsafe { WakeByAddressSingle((atom as *const AtomicU8).cast::<c_void>()) };
}

// --- Benchmark 1: shadow::wide() completion barrier (4 jobs/batch) ---

fn bench_wide_barrier() {
    const BATCHES: usize = 20_000;
    const JOBS: usize = 4;
    println!("\n=== 1. shadow::wide() completion barrier ({BATCHES} batches x {JOBS} jobs) ===");

    // Baseline: Arc<(Mutex<usize>, Condvar)> + Box wrap per job
    {
        type Job = Box<dyn FnOnce() + Send>;
        let queue = Arc::new((Mutex::new(Vec::<Job>::new()), Condvar::new()));
        let stop = Arc::new(AtomicU32::new(0));
        let mut threads = Vec::new();
        for _ in 0..3 {
            let q = Arc::clone(&queue);
            let s = Arc::clone(&stop);
            threads.push(std::thread::spawn(move || loop {
                let job = {
                    let mut g = q.0.lock().unwrap();
                    loop {
                        if let Some(j) = g.pop() {
                            break Some(j);
                        }
                        if s.load(Ordering::Acquire) != 0 {
                            break None;
                        }
                        g = q.1.wait(g).unwrap();
                    }
                };
                match job {
                    Some(j) => j(),
                    None => break,
                }
            }));
        }

        let t0 = Instant::now();
        for _ in 0..BATCHES {
            let left = Arc::new((Mutex::new(JOBS), Condvar::new()));
            {
                let mut g = queue.0.lock().unwrap();
                for k in 0..JOBS {
                    let left = Arc::clone(&left);
                    let raw_job: Job = Box::new(move || {
                        black_box(k.wrapping_mul(31));
                    });
                    g.push(Box::new(move || {
                        raw_job();
                        let mut n = left.0.lock().unwrap();
                        *n -= 1;
                        if *n == 0 {
                            left.1.notify_all();
                        }
                    }));
                }
            }
            queue.1.notify_all();
            loop {
                let job = queue.0.lock().unwrap().pop();
                match job {
                    Some(j) => j(),
                    None => break,
                }
            }
            let mut n = left.0.lock().unwrap();
            while *n > 0 {
                n = left.1.wait(n).unwrap();
            }
        }
        let dt_std = t0.elapsed();
        stop.store(1, Ordering::Release);
        queue.1.notify_all();
        for t in threads {
            t.join().unwrap();
        }

        // WaitOnAddress + Batch-held Arc<AtomicU32> (no per-job Box wrap, no completion Mutex)
        let queue = Arc::new((Mutex::new(Vec::<(Job, Arc<AtomicU32>)>::new()), Condvar::new()));
        let stop = Arc::new(AtomicU32::new(0));
        let mut threads = Vec::new();
        for _ in 0..3 {
            let q = Arc::clone(&queue);
            let s = Arc::clone(&stop);
            threads.push(std::thread::spawn(move || loop {
                let item = {
                    let mut g = q.0.lock().unwrap();
                    loop {
                        if let Some(j) = g.pop() {
                            break Some(j);
                        }
                        if s.load(Ordering::Acquire) != 0 {
                            break None;
                        }
                        g = q.1.wait(g).unwrap();
                    }
                };
                match item {
                    Some((j, left)) => {
                        j();
                        if left.fetch_sub(1, Ordering::AcqRel) == 1 {
                            wake_one_u32(&left);
                        }
                    }
                    None => break,
                }
            }));
        }

        let t0 = Instant::now();
        for _ in 0..BATCHES {
            let left = Arc::new(AtomicU32::new(JOBS as u32));
            {
                let mut g = queue.0.lock().unwrap();
                for k in 0..JOBS {
                    let raw_job: Job = Box::new(move || {
                        black_box(k.wrapping_mul(31));
                    });
                    g.push((raw_job, Arc::clone(&left)));
                }
            }
            queue.1.notify_all();
            loop {
                let item = queue.0.lock().unwrap().pop();
                match item {
                    Some((j, l)) => {
                        j();
                        if l.fetch_sub(1, Ordering::AcqRel) == 1 {
                            wake_one_u32(&l);
                        }
                    }
                    None => break,
                }
            }
            loop {
                let cur = left.load(Ordering::Acquire);
                if cur == 0 {
                    break;
                }
                wait_u32(&left, cur);
            }
        }
        let dt_woa = t0.elapsed();
        stop.store(1, Ordering::Release);
        queue.1.notify_all();
        for t in threads {
            t.join().unwrap();
        }

        println!(
            "  Condvar + per-job Box : {:7.2} ms  ({:6.2} us/batch)",
            dt_std.as_secs_f64() * 1000.0,
            dt_std.as_secs_f64() * 1e6 / BATCHES as f64
        );
        println!(
            "  WaitOnAddress + batch : {:7.2} ms  ({:6.2} us/batch)  [{:.2}x]",
            dt_woa.as_secs_f64() * 1000.0,
            dt_woa.as_secs_f64() * 1e6 / BATCHES as f64,
            dt_std.as_secs_f64() / dt_woa.as_secs_f64()
        );
    }
}

// --- Benchmark 2: fence::set() notify (0-waiter fast path) & queue::stands_at_value() ---

fn bench_fence_and_queue_signals() {
    const N: u64 = 10_000_000;
    println!("\n=== 2. fence::set() notify (0-waiter fast path, {}M calls) ===", N / 1_000_000);
    let val = AtomicU64::new(0);
    let cv = Condvar::new();
    let t0 = Instant::now();
    for i in 1..=N {
        val.store(i, Ordering::Release);
        cv.notify_all();
    }
    let dt_cv = t0.elapsed();

    let val2 = AtomicU64::new(0);
    let waiters = AtomicU32::new(0);
    let t0 = Instant::now();
    for i in 1..=N {
        val2.store(i, Ordering::Release);
        if waiters.load(Ordering::Acquire) != 0 {
            wake_all_u64(&val2);
        }
    }
    let dt_woa = t0.elapsed();
    println!(
        "  Condvar::notify_all       : {:7.2} ms  ({:5.2} ns/op)",
        dt_cv.as_secs_f64() * 1000.0,
        dt_cv.as_nanos() as f64 / N as f64
    );
    println!(
        "  Atomic guard + WakeAll    : {:7.2} ms  ({:5.2} ns/op)  [{:.2}x]",
        dt_woa.as_secs_f64() * 1000.0,
        dt_woa.as_nanos() as f64 / N as f64,
        dt_cv.as_secs_f64() / dt_woa.as_secs_f64()
    );

    println!("\n=== 3. queue::stands_at_value(false) check ({}M calls) ===", N / 1_000_000);
    let state = (Mutex::new(false), Condvar::new());
    let t0 = Instant::now();
    let mut target = false;
    for _ in 0..N {
        let mut now = state.0.lock().unwrap();
        if *now != target {
            *now = target;
        }
        target = black_box(false);
    }
    let dt_m = t0.elapsed();

    let atom = AtomicU8::new(0);
    let t0 = Instant::now();
    for _ in 0..N {
        if atom.load(Ordering::Acquire) != 0 && atom.swap(0, Ordering::AcqRel) == 0 {
            wake_one_u8(&atom);
        }
    }
    let dt_a = t0.elapsed();
    println!(
        "  Mutex<bool> + Condvar     : {:7.2} ms  ({:5.2} ns/op)",
        dt_m.as_secs_f64() * 1000.0,
        dt_m.as_nanos() as f64 / N as f64
    );
    println!(
        "  AtomicU8 + WaitOnAddress  : {:7.2} ms  ({:5.2} ns/op)  [{:.2}x]",
        dt_a.as_secs_f64() * 1000.0,
        dt_a.as_nanos() as f64 / N as f64,
        dt_m.as_secs_f64() / dt_a.as_secs_f64()
    );
}

// --- Benchmark 3: shadow::take_exact() Vec vs SmallVec ---

fn joined_vec(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (from, to) in ranges {
        match out.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ => out.push((from, to)),
        }
    }
    out
}

fn outside_vec(from: usize, to: usize, mut skip: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    skip.sort_unstable();
    let mut out = Vec::new();
    let mut at = from;
    for (a, b) in skip {
        if b <= at {
            continue;
        }
        if a >= to {
            break;
        }
        if a > at {
            out.push((at, a));
        }
        at = at.max(b);
    }
    if at < to {
        out.push((at, to));
    }
    out
}

type SmallRanges = SmallVec<[(usize, usize); 8]>;

fn joined_small(mut ranges: SmallRanges) -> SmallRanges {
    ranges.sort_unstable();
    let mut out = SmallRanges::new();
    for (from, to) in ranges {
        match out.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ => out.push((from, to)),
        }
    }
    out
}

fn outside_sorted_into(from: usize, to: usize, skip_sorted: &[(usize, usize)], out: &mut SmallRanges) {
    let mut at = from;
    for &(a, b) in skip_sorted {
        if b <= at {
            continue;
        }
        if a >= to {
            break;
        }
        if a > at {
            out.push((at, a));
        }
        at = at.max(b);
    }
    if at < to {
        out.push((at, to));
    }
}

fn bench_take_exact_smallvec() {
    const N: usize = 2_000_000;
    let start = 0x1000_0000usize;
    let end = 0x1010_0000usize;
    let input = [(start + 4096, start + 16384), (start + 12288, start + 32768), (start + 65536, start + 81920)];
    let pending = [(start + 20000, start + 24000), (start + 70000, start + 72000)];
    println!("\n=== 4. shadow::take_exact() range pipeline ({}M calls, 3 ranges, 2 busy) ===", N / 1_000_000);

    let t0 = Instant::now();
    let mut acc = 0usize;
    for _ in 0..N {
        let ranges = joined_vec(input.iter().map(|&(a, b)| (a.max(start), b.min(end))).filter(|r| r.0 < r.1).collect());
        let (Some(&(from, _)), Some(&(_, to))) = (ranges.first(), ranges.last()) else { continue };
        let busy: Vec<_> = pending.iter().filter(|&&(a, e)| a < to && e > from).map(|&(a, e)| (a.max(from), e.min(to))).collect();
        let free: Vec<_> = ranges.iter().flat_map(|&(lo, hi)| outside_vec(lo, hi, busy.clone())).collect();
        for &(lo, hi) in &free {
            let plain = vec![(lo, hi)];
            for (a, b) in plain {
                acc = acc.wrapping_add(b - a);
            }
        }
    }
    let dt_vec = t0.elapsed();
    black_box(acc);

    let t0 = Instant::now();
    let mut acc = 0usize;
    for _ in 0..N {
        let mut raw = SmallRanges::new();
        for &(a, b) in &input {
            let (lo, hi) = (a.max(start), b.min(end));
            if lo < hi {
                raw.push((lo, hi));
            }
        }
        let ranges = joined_small(raw);
        let (Some(&(from, _)), Some(&(_, to))) = (ranges.first(), ranges.last()) else { continue };
        let mut busy = SmallRanges::new();
        for &(a, e) in &pending {
            if a < to && e > from {
                busy.push((a.max(from), e.min(to)));
            }
        }
        busy.sort_unstable();
        let mut free = SmallRanges::new();
        for &(lo, hi) in &ranges {
            outside_sorted_into(lo, hi, &busy, &mut free);
        }
        for &(lo, hi) in &free {
            acc = acc.wrapping_add(hi - lo);
        }
    }
    let dt_sv = t0.elapsed();
    black_box(acc);

    println!(
        "  Vec (5+ allocs/call)      : {:7.2} ms  ({:5.1} ns/call)",
        dt_vec.as_secs_f64() * 1000.0,
        dt_vec.as_nanos() as f64 / N as f64
    );
    println!(
        "  SmallVec (0 allocs/call)  : {:7.2} ms  ({:5.1} ns/call)  [{:.2}x]",
        dt_sv.as_secs_f64() * 1000.0,
        dt_sv.as_nanos() as f64 / N as f64,
        dt_vec.as_secs_f64() / dt_sv.as_secs_f64()
    );
}

// --- Benchmark 4: list::barrier() Vec vs SmallVec (4 barriers) ---

#[derive(Clone, Copy)]
struct FakeBarrier([u64; 4]);

fn bench_barrier_smallvec() {
    const N: usize = 5_000_000;
    let src = [FakeBarrier([1, 2, 3, 4]); 4];
    println!("\n=== 5. list::barrier() / barriers::bracket() ({}M calls, 4 barriers) ===", N / 1_000_000);

    let t0 = Instant::now();
    let mut acc = 0u64;
    for _ in 0..N {
        let mut host: Vec<FakeBarrier> = src.iter().copied().collect();
        host.push(FakeBarrier([9; 4]));
        acc = acc.wrapping_add(host[0].0[0] + host.len() as u64);
    }
    let dt_vec = t0.elapsed();
    black_box(acc);

    let t0 = Instant::now();
    let mut acc = 0u64;
    for _ in 0..N {
        let mut host: SmallVec<[FakeBarrier; 8]> = SmallVec::from_slice(&src);
        host.push(FakeBarrier([9; 4]));
        acc = acc.wrapping_add(host[0].0[0] + host.len() as u64);
    }
    let dt_sv = t0.elapsed();
    black_box(acc);

    println!(
        "  Vec<[Barrier]>            : {:7.2} ms  ({:5.1} ns/call)",
        dt_vec.as_secs_f64() * 1000.0,
        dt_vec.as_nanos() as f64 / N as f64
    );
    println!(
        "  SmallVec<[Barrier; 8]>    : {:7.2} ms  ({:5.1} ns/call)  [{:.2}x]",
        dt_sv.as_secs_f64() * 1000.0,
        dt_sv.as_nanos() as f64 / N as f64,
        dt_vec.as_secs_f64() / dt_sv.as_secs_f64()
    );
}

#[test]
#[ignore]
fn benchmark_wait_and_smallvec() {
    bench_wide_barrier();
    bench_fence_and_queue_signals();
    bench_take_exact_smallvec();
    bench_barrier_smallvec();
}
