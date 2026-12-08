//! Head-to-head benchmark comparing `blake3` against `xxhash_rust::xxh3::xxh3_128`
//! on transient in-memory buffer sizes used by `vx-gpu`.
//!
//! cargo test --release -p vx-gpu --test hash_bench -- --ignored --nocapture

use std::hint::black_box;
use std::time::Instant;

const REPEATS: usize = 15;

fn bench_median_us(iters: usize, mut f: impl FnMut()) -> f64 {
    let mut samples = [0f64; REPEATS];
    f();
    for s in &mut samples {
        let t = Instant::now();
        for _ in 0..iters {
            f();
        }
        *s = t.elapsed().as_secs_f64() * 1e6 / iters as f64;
    }
    samples.sort_by(f64::total_cmp);
    samples[REPEATS / 2]
}

#[test]
#[ignore = "benchmark"]
fn xxh3_128_vs_blake3() {
    let cases: &[(&str, usize, usize)] = &[
        ("64 B", 64, 4096),
        ("4 KiB", 4 << 10, 512),
        ("64 KiB", 64 << 10, 128),
        ("1 MiB", 1 << 20, 16),
        ("4 MiB", 4 << 20, 6),
        ("16 MiB", 16 << 20, 3),
    ];
    eprintln!(
        "{:<10} {:>12} {:>12} {:>11} {:>11} {:>8}",
        "size", "blake3 us", "xxh3-128 us", "blake3 GB/s", "xxh3 GB/s", "speedup"
    );
    for &(label, size, iters) in cases {
        let buf: Vec<u8> = (0..size).map(|i| ((i * 31) ^ (i >> 5)) as u8).collect();
        let b_us = bench_median_us(iters, || {
            black_box(blake3::hash(black_box(&buf)));
        });
        let x_us = bench_median_us(iters, || {
            black_box(xxhash_rust::xxh3::xxh3_128(black_box(&buf)));
        });
        let gb = size as f64 / (1024.0 * 1024.0 * 1024.0);
        eprintln!(
            "{:<10} {:>12.3} {:>12.3} {:>11.2} {:>11.2} {:>7.2}x",
            label,
            b_us,
            x_us,
            gb / (b_us * 1e-6),
            gb / (x_us * 1e-6),
            b_us / x_us
        );
    }
}
