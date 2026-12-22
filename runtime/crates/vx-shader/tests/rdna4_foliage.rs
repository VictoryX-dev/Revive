//! Offline translation only. Keep this one test in its own executable so the
//! simulated adapter and process-wide translator settings cannot affect other tests.
//! Based on lalatarkas's foliage check in VGLALALA/vodka-rdna #11 (GPL-3.0-or-later).

use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use vx_shader::{Container, emit};

#[test]
#[ignore = "offline: set VICTORYX_LIST_BENCH_DIR to a private pipeline catalog copy"]
fn rdna4_foliage_preserves_translations_without_quad_mask_reads() {
    let dir =
        PathBuf::from(std::env::var_os("VICTORYX_LIST_BENCH_DIR").expect("catalog directory"));
    let file =
        std::fs::File::open(dir.join("created-shaders.bin")).expect("read-only shader catalog");
    let mut input = BufReader::new(file);
    let mut tag = [0; 8];
    input.read_exact(&mut tag).unwrap();
    assert_eq!(&tag, b"VICPSHD1");

    // Same host facts as the RDNA 4 translation tests in gpu_diff.rs.
    emit::set_host_max_wave(64);
    emit::set_host_nvidia(false);
    emit::set_host_amd(true);
    emit::set_host_rdna2(false);
    emit::set_host_amd_rdna4(true);
    emit::set_host_uses_native_f16(emit::resolve_host_native_f16_device(
        true,
        false,
        false,
        true,
        false,
        emit::host_native_f16_override(),
    ));
    emit::set_host_point_loads(false);
    emit::set_view_heap_limit(999_999);
    emit::set_view_title_limit(1_000_000 - 2 - (1 << 17) - (1 << 18));
    assert!(
        emit::no_live_quads_key().is_some_and(|key| key.starts_with("rdna4-export-except:")),
        "requires native RDNA 4 policy, unset VICTORYX_NO_LIVE_QUADS"
    );

    let mut bytes = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let [
        mut records,
        mut tested,
        mut excluded,
        mut baseline_failed,
        mut failed,
    ] = [0usize; 5];
    let [
        mut fallback,
        mut changed,
        mut effective,
        mut continued,
        mut regressions,
    ] = [0usize; 5];
    let [mut early_bytes, mut new_bytes] = [0usize; 2];
    let start = std::time::Instant::now();
    while !input.fill_buf().unwrap().is_empty() {
        let mut length = [0; 4];
        input
            .read_exact(&mut length)
            .expect("incomplete record length");
        let length = u32::from_le_bytes(length) as usize;
        assert!(length <= 64 * 1024 * 1024, "oversized shader record");
        bytes.resize(length, 0);
        input
            .read_exact(&mut bytes)
            .expect("incomplete shader record");
        records += 1;
        let Ok(container) = Container::parse(&bytes) else {
            continue;
        };
        let digest = blake3::hash(container.raw);
        if !seen.insert(digest) || emit::live_quad_kills(container.raw) == 0 {
            continue;
        }
        let hash = u64::from_be_bytes(digest.as_bytes()[..8].try_into().unwrap());
        let unsafe_program = emit::amd_unsafe_kills_go_on(hash);
        tested += 1;
        excluded += usize::from(unsafe_program);
        let early = emit::translate_leaving_at_kills(container.raw);
        baseline_failed += usize::from(early.is_err());
        let _ = emit::live_quads_lowered();
        let translated = emit::translate(container.raw);
        let [reads, kept] = emit::live_quads_lowered();
        let fell_back = emit::live_quads_fell_back().is_some();
        fallback += usize::from(fell_back);
        let Ok(shader) = translated else {
            failed += 1;
            regressions += usize::from(early.is_ok());
            continue;
        };
        assert!(shader.dxil.starts_with(b"DXBC"));
        assert_eq!(reads, 0, "quad mask read in record {records}");
        if unsafe_program || fell_back {
            assert_eq!(kept, 0, "expected early discard in record {records}");
        }
        effective += usize::from(kept != 0);
        continued += kept as usize;
        if let Ok(baseline) = early {
            early_bytes += baseline.dxil.len();
            new_bytes += shader.dxil.len();
            changed += usize::from(baseline.dxil != shader.dxil);
        }
    }

    // Aggregate counts only. No shader data, identifiers or output files.
    println!(
        "records={records} unique={} tested={tested} excluded={excluded} baseline_failed={baseline_failed} \
         success={} failed={failed} regressions={regressions} fallback={fallback} effective={effective} \
         continued_sites={continued} changed={changed} early_bytes={early_bytes} new_bytes={new_bytes} elapsed_ms={}",
        seen.len(),
        tested - failed,
        start.elapsed().as_millis()
    );
    assert_eq!(regressions, 0, "a previously translated program failed");
    assert!(effective > 0, "no pixel shader exercised the RDNA 4 path");
    assert!(changed > 0, "no translation differed from early discard");
}
