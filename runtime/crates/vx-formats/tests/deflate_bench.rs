//! Head-to-head benchmark comparing `zlib-rs` (streaming inflate) against
//! `vx_formats::deflate` (`libdeflate` whole-buffer inflate and CRC-32).
//!
//! cargo test --release -p vx-formats --test deflate_bench -- --ignored --nocapture

use std::cell::RefCell;
use std::hint::black_box;
use std::time::Instant;

use vx_formats::deflate;

const REPEATS: usize = 15;

fn percentile(sorted: &[f64], p: f64) -> f64 {
    sorted[((sorted.len() - 1) as f64 * p).round() as usize]
}

/// Structured game-data-like payload (~3.5x-4x compression ratio).
fn make_structured(len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    let mut i = 0;
    while i < len {
        // Mix of repeated 64-byte table/vertex records and short entropy runs.
        if (i / 256) % 3 == 0 && i >= 256 {
            let take = 64.min(len - i);
            let src = i - 256;
            out.copy_within(src..src + take, i);
            // Slightly mutate a few bytes like vertex/index deltas.
            out[i] = out[i].wrapping_add((i >> 8) as u8);
            if take > 16 {
                out[i + 16] ^= ((i >> 6) & 0x3f) as u8;
            }
            i += take;
        } else {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            // Biased alphabet typical of bytecode / indices / struct fields.
            out[i] = ((x as u8) & 0x3f).wrapping_add(if (x >> 8) & 3 == 0 { 0 } else { 0x40 });
            i += 1;
        }
    }
    out
}

/// Higher-entropy shader/texture-like payload (~1.5x-1.8x compression ratio).
fn make_medium_entropy(len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    let mut x = 0xd1b5_4a32_d192_ed03u64;
    let mut i = 0;
    while i < len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        if (x & 7) == 0 && i >= 128 {
            let back = 16 + ((x >> 4) as usize % 112);
            let take = (4 + ((x >> 12) as usize % 24)).min(len - i);
            for k in 0..take {
                out[i + k] = out[i - back + (k % back)];
            }
            i += take;
        } else {
            out[i] = (x >> 16) as u8;
            i += 1;
        }
    }
    out
}

/// Exact `zlib-rs` inflate pattern previously used in `vx-hle::modules::dstorage`.
fn zlib_rs_inflate(source: &[u8], out: &mut [u8]) -> usize {
    thread_local! {
        static INFLATE: RefCell<zlib_rs::Inflate> = RefCell::new(zlib_rs::Inflate::new(true, 15));
    }
    INFLATE.with_borrow_mut(|state| {
        state.reset(true);
        let (mut in_pos, mut out_pos) = (0usize, 0usize);
        loop {
            match state
                .decompress(
                    &source[in_pos..],
                    &mut out[out_pos..],
                    zlib_rs::InflateFlush::NoFlush,
                )
                .unwrap()
            {
                zlib_rs::Status::StreamEnd => return state.total_out() as usize,
                zlib_rs::Status::Ok => {
                    in_pos = state.total_in() as usize;
                    out_pos = state.total_out() as usize;
                }
                zlib_rs::Status::BufError => panic!("unexpected BufError"),
            }
        }
    })
}

fn zlib_rs_compress(raw: &[u8], level: i32) -> Vec<u8> {
    let mut buf = vec![0u8; zlib_rs::compress_bound(raw.len())];
    let (out, rc) = zlib_rs::compress_slice(&mut buf, raw, zlib_rs::DeflateConfig::new(level));
    assert_eq!(rc, zlib_rs::ReturnCode::Ok);
    out.to_vec()
}

fn bench_median_us(iters: usize, mut f: impl FnMut()) -> f64 {
    let mut samples = [0f64; REPEATS];
    // Warmup
    f();
    for s in &mut samples {
        let t = Instant::now();
        for _ in 0..iters {
            f();
        }
        *s = t.elapsed().as_secs_f64() * 1e6 / iters as f64;
    }
    samples.sort_by(f64::total_cmp);
    percentile(&samples, 0.5)
}

#[test]
#[ignore = "benchmark"]
fn zlib_rs_vs_libdeflate() {
    let cases: &[(&str, Vec<u8>, usize)] = &[
        ("structured 64 KiB", make_structured(64 << 10), 64),
        ("structured 256 KiB", make_structured(256 << 10), 24),
        ("structured 1 MiB", make_structured(1 << 20), 8),
        ("structured 4 MiB", make_structured(4 << 20), 3),
        ("medium-ent 64 KiB", make_medium_entropy(64 << 10), 64),
        ("medium-ent 256 KiB", make_medium_entropy(256 << 10), 24),
        ("medium-ent 1 MiB", make_medium_entropy(1 << 20), 8),
        ("medium-ent 4 MiB", make_medium_entropy(4 << 20), 3),
    ];

    eprintln!(
        "{:<22} {:>7} {:>12} {:>12} {:>10} {:>10} {:>8}",
        "case (in-place)", "ratio", "zlib-rs us", "libdef us", "zlib MB/s", "libd MB/s", "speedup"
    );
    for (name, raw, iters) in cases {
        let packed = zlib_rs_compress(raw, 6);
        let ratio = raw.len() as f64 / packed.len() as f64;
        let mut out = vec![0u8; raw.len()];

        // Sanity check identical output
        assert_eq!(zlib_rs_inflate(&packed, &mut out), raw.len());
        assert_eq!(&out, raw);
        out.fill(0);
        assert_eq!(deflate::zlib_decompress(&packed, &mut out).unwrap(), raw.len());
        assert_eq!(&out, raw);

        let z_us = bench_median_us(*iters, || {
            black_box(zlib_rs_inflate(black_box(&packed), black_box(&mut out)));
        });
        let l_us = bench_median_us(*iters, || {
            black_box(deflate::zlib_decompress(black_box(&packed), black_box(&mut out)).unwrap());
        });
        let mb = raw.len() as f64 / (1024.0 * 1024.0);
        let z_mbs = mb / (z_us * 1e-6);
        let l_mbs = mb / (l_us * 1e-6);
        eprintln!(
            "{:<22} {:>6.2}x {:>12.1} {:>12.1} {:>10.1} {:>10.1} {:>7.2}x",
            name,
            ratio,
            z_us,
            l_us,
            z_mbs,
            l_mbs,
            z_us / l_us
        );
    }

    eprintln!();
    eprintln!(
        "{:<22} {:>7} {:>12} {:>12} {:>10} {:>10} {:>8}",
        "case (alloc+inflate)", "ratio", "zero+zlib", "uninit+libd", "zlib MB/s", "libd MB/s", "speedup"
    );
    for (name, raw, iters) in cases {
        let packed = zlib_rs_compress(raw, 6);
        let ratio = raw.len() as f64 / packed.len() as f64;
        let z_us = bench_median_us(*iters, || {
            let mut v = vec![0u8; raw.len()];
            let n = zlib_rs_inflate(black_box(&packed), &mut v);
            v.truncate(n);
            black_box(v);
        });
        let l_us = bench_median_us(*iters, || {
            let v = deflate::zlib_decompress_vec(black_box(&packed), raw.len()).unwrap();
            black_box(v);
        });
        let mb = raw.len() as f64 / (1024.0 * 1024.0);
        eprintln!(
            "{:<22} {:>6.2}x {:>12.1} {:>12.1} {:>10.1} {:>10.1} {:>7.2}x",
            name,
            ratio,
            z_us,
            l_us,
            mb / (z_us * 1e-6),
            mb / (l_us * 1e-6),
            z_us / l_us
        );
    }

    eprintln!();
    eprintln!(
        "{:<22} {:>12} {:>12} {:>10} {:>10} {:>8}",
        "CRC-32", "zlib-rs us", "libdef us", "zlib GB/s", "libd GB/s", "speedup"
    );
    for &(label, size, iters) in &[
        ("crc32 64 KiB", 64 << 10, 256),
        ("crc32 1 MiB", 1 << 20, 32),
        ("crc32 4 MiB", 4 << 20, 12),
    ] {
        let buf = make_medium_entropy(size);
        let z_us = bench_median_us(iters, || {
            black_box(zlib_rs::crc32::crc32(0, black_box(&buf)));
        });
        let l_us = bench_median_us(iters, || {
            black_box(deflate::crc32(0, black_box(&buf)));
        });
        let gb = size as f64 / (1024.0 * 1024.0 * 1024.0);
        eprintln!(
            "{:<22} {:>12.2} {:>12.2} {:>10.2} {:>10.2} {:>7.2}x",
            label,
            z_us,
            l_us,
            gb / (z_us * 1e-6),
            gb / (l_us * 1e-6),
            z_us / l_us
        );
    }
}
